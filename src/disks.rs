//! Discos conhecidos: guarda o resultado dos testes e diz como cada disco se comporta.
//!
//! O arquivo tem uma linha por disco, com campos separados por tabulação. O número de série não é
//! gravado, só um hash dele.

use crate::platform::{self, DiskInfo};
use crate::probe::{Speed, measure};
use crate::{Disk, Options};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant, SystemTime};

/// Leitura pequena que demora isto (em microssegundos) só pode ser agulha se movendo.
pub(crate) const SEEK_LATENCY: u64 = 3000;
/// Leituras por segundo e threads a partir das quais um disco é tratado como SSD.
const SSD_READS: u64 = 5000;
const SSD_THREADS: usize = 8;
/// Depois disso o disco é testado de novo: ele pode ter enchido ou mudado de porta USB.
const VALID_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
/// Quanto uma cópia grande espera pelo fim do teste.
const WAIT_MAX: Duration = Duration::from_secs(3);

impl DiskInfo {
    /// Tipo que descreve como o disco se comporta. O sistema não distingue um SSD externo de um
    /// pendrive, e adaptadores USB às vezes informam o tipo errado; a medida desfaz a dúvida.
    pub(crate) fn behavior(&self) -> Disk {
        match self.speed {
            Some(s) if self.kind != Disk::Net => {
                if s.latency >= SEEK_LATENCY {
                    Disk::Hdd
                } else if s.reads >= SSD_READS && s.threads >= SSD_THREADS {
                    Disk::Ssd
                } else {
                    self.kind
                }
            }
            _ => self.kind,
        }
    }
    fn key(&self) -> Option<&str> {
        self.identity.as_ref().map(|i| i.key.as_str())
    }
}

// ---------------------------------------------------------------- arquivo

/// Pasta do BeCopy para o usuário atual.
pub(crate) fn user_dir() -> Option<PathBuf> {
    let dir = |name| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = if cfg!(windows) {
        dir("LOCALAPPDATA")?
    } else {
        dir("XDG_STATE_HOME").or_else(|| Some(dir("HOME")?.join(".local/state")))?
    };
    Some(base.join("becopy"))
}

/// Um disco já testado.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub key: String,
    pub name: String,
    pub speed: Speed,
    pub tested: SystemTime,
}
impl Known {
    fn fresh(&self) -> bool {
        // Data no futuro (relógio acertado depois) conta como vencida.
        self.tested.elapsed().is_ok_and(|t| t < VALID_FOR)
    }
}
/// O que o BeCopy sabe sobre os discos, e se pode testar os novos sozinho.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    pub auto_test: bool,
    pub disks: Vec<Known>,
}
impl Default for Catalog {
    fn default() -> Catalog {
        Catalog { auto_test: true, disks: Vec::new() }
    }
}
impl Catalog {
    /// Onde o arquivo fica para o usuário atual.
    pub fn default_path() -> Option<PathBuf> {
        Some(user_dir()?.join("disks.tsv"))
    }
    /// Lê o arquivo. Se não existir, começa vazio. Linhas que não entende são ignoradas.
    pub fn load(path: &Path) -> io::Result<Catalog> {
        match std::fs::read(path) {
            Ok(b) => Ok(Catalog::decode(&String::from_utf8_lossy(&b))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Catalog::default()),
            Err(e) => Err(e),
        }
    }
    /// Relê o arquivo, aplica `change` e grava. O arquivo é trocado de uma vez, nunca pela metade.
    pub fn update(path: &Path, change: impl FnOnce(&mut Catalog)) -> io::Result<()> {
        let mut c = Catalog::load(path)?;
        change(&mut c);
        write_whole(path, &c.encode())
    }
    pub fn get(&self, disk: &DiskInfo) -> Option<&Known> {
        let key = disk.key()?;
        self.disks.iter().find(|d| d.key == key)
    }
    /// Guarda a medida feita agora, no lugar da anterior.
    pub fn put(&mut self, disk: &DiskInfo, speed: Speed) {
        if let Some(i) = &disk.identity {
            self.disks.retain(|d| d.key != i.key);
            let (key, name) = (i.key.clone(), i.name.clone());
            self.disks.push(Known { key, name, speed, tested: SystemTime::now() });
        }
    }

    fn encode(&self) -> String {
        let mut text = format!("auto-test\t{}\n", if self.auto_test { "on" } else { "off" });
        for d in &self.disks {
            let s = d.speed;
            let tested = d.tested.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_secs());
            let name = d.name.replace(char::is_control, " ");
            text += &format!(
                "disk\t{}\t{tested}\t{}\t{}\t{}\t{}\t{name}\n",
                d.key, s.sequential, s.reads, s.latency, s.threads
            );
        }
        text
    }
    fn decode(text: &str) -> Catalog {
        let mut c = Catalog::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            match f[..] {
                ["auto-test", v] => c.auto_test = v != "off",
                ["disk", key, tested, sequential, reads, latency, threads, name] => {
                    let n = |s: &str| s.parse::<u64>().ok();
                    let known = || {
                        let speed = Speed {
                            sequential: n(sequential)?,
                            reads: n(reads)?,
                            latency: n(latency)?,
                            threads: threads.parse().ok().filter(|t| *t > 0)?,
                        };
                        let tested = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(n(tested)?))?;
                        Some(Known { key: key.into(), name: name.into(), speed, tested })
                    };
                    c.disks.extend(known());
                }
                _ => {}
            }
        }
        c
    }
}

/// Grava um arquivo de texto de uma vez: quem ler nunca vê a metade.
pub(crate) fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    static N: AtomicU32 = AtomicU32::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}-{}.tmp", std::process::id(), N.fetch_add(1, Relaxed)));
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

// ---------------------------------------------------------------- discos ligados

/// Um disco físico ligado à máquina e os volumes que estão nele.
#[derive(Clone, Debug)]
pub struct Connected {
    pub info: DiskInfo,
    pub volumes: Vec<PathBuf>,
}
/// Discos que podem ser testados. Rede e discos sem identificação ficam de fora.
pub fn connected() -> Vec<Connected> {
    let mut all: Vec<Connected> = Vec::new();
    for volume in platform::volumes() {
        let info = platform::disk_info(&volume);
        if info.kind == Disk::Net || info.identity.is_none() {
            continue;
        }
        match all.iter_mut().find(|d| d.info.key() == info.key()) {
            Some(d) => d.volumes.push(volume),
            None => all.push(Connected { info, volumes: vec![volume] }),
        }
    }
    all
}

// ---------------------------------------------------------------- teste em segundo plano

/// Testes que correm enquanto as origens são lidas. Ao ser descartado, manda parar.
pub(crate) struct Learning {
    path: Option<PathBuf>,
    catalog: Catalog,
    tests: Vec<(DiskInfo, Receiver<Option<Speed>>)>,
    stop: Arc<AtomicBool>,
}
impl Learning {
    /// Começa a testar os discos que ainda não conhece. Cada um vem com uma pasta por onde começar
    /// a procurar arquivos.
    pub fn start(options: &Options, disks: &[(&DiskInfo, &Path)]) -> Learning {
        let path = options.known_disks.clone();
        // Se o arquivo não pode ser lido, segue como se nenhum disco fosse conhecido, sem testar.
        let loaded = path.as_deref().and_then(|p| Catalog::load(p).ok());
        let test = options.test_disks && loaded.is_some();
        let mut l =
            Learning { path, catalog: loaded.unwrap_or_default(), tests: Vec::new(), stop: Arc::default() };
        for (disk, folder) in disks.iter().filter(|_| test) {
            let Some(identity) = &disk.identity else { continue };
            if disk.kind == Disk::Net
                || l.catalog.get(disk).is_some_and(Known::fresh)
                || l.tests.iter().any(|t| t.0.key() == disk.key())
            {
                continue;
            }
            let roots = [folder.to_path_buf(), identity.root.clone()];
            let (send, receive) = channel();
            let stop = l.stop.clone();
            // Sem thread disponível, o disco só continua desconhecido.
            let run = move || {
                let _ = send.send(measure(&roots, &stop));
            };
            if std::thread::Builder::new().spawn(run).is_ok() {
                l.tests.push(((*disk).clone(), receive));
            }
        }
        l
    }
    /// Encerra os testes e preenche `speed` nos discos conhecidos. Com `wait`, dá um tempo para
    /// eles terminarem; sem, aproveita só o que já está pronto, porque um teste no meio da cópia
    /// mediria a própria cópia. Devolve os discos testados agora.
    pub fn finish(mut self, wait: bool, cancel: &AtomicBool, disks: [&mut DiskInfo; 2]) -> Vec<DiskInfo> {
        let limit = Instant::now() + if wait { WAIT_MAX } else { Duration::ZERO };
        let mut learned = Vec::new();
        for (mut disk, receive) in std::mem::take(&mut self.tests) {
            let speed = loop {
                match receive.recv_timeout(Duration::from_millis(20)) {
                    Err(RecvTimeoutError::Timeout) if Instant::now() < limit && !cancel.load(Relaxed) => {}
                    r => break r.ok().flatten(),
                }
            };
            if speed.is_some() {
                disk.speed = speed;
                learned.push(disk);
            }
        }
        let save = |c: &mut Catalog| {
            for d in &learned {
                c.put(d, d.speed.expect("só entram discos medidos"));
            }
        };
        if !learned.is_empty() {
            save(&mut self.catalog);
            // Não conseguir gravar não atrapalha a cópia: o disco será testado de novo depois.
            let _ = self.path.as_deref().map(|p| Catalog::update(p, save));
        }
        for d in disks {
            d.speed = self.catalog.get(d).map(|k| k.speed);
        }
        learned
    }
}
impl Drop for Learning {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Identity;

    fn disk(kind: Disk, speed: Option<(u64, u64, usize)>) -> DiskInfo {
        let identity = Identity { key: "abc".into(), name: "Disco\tX".into(), root: "/".into() };
        let speed =
            speed.map(|(reads, latency, threads)| Speed { sequential: 1 << 28, reads, latency, threads });
        DiskInfo { kind, device: None, identity: Some(identity), speed }
    }

    #[test]
    fn measurement_reveals_the_real_kind() {
        let b = |kind, s| disk(kind, Some(s)).behavior();
        assert_eq!(b(Disk::Usb, (40_000, 120, 16)), Disk::Ssd); // SSD externo
        assert_eq!(b(Disk::Usb, (1500, 700, 1)), Disk::Usb); // pendrive
        assert_eq!(b(Disk::Usb, (120, 9000, 4)), Disk::Hdd); // HD externo
        assert_eq!(b(Disk::Hdd, (40_000, 120, 16)), Disk::Ssd); // adaptador que se diz HD
        assert_eq!(b(Disk::Ssd, (3000, 300, 2)), Disk::Ssd);
        assert_eq!(disk(Disk::Usb, None).behavior(), Disk::Usb);
    }

    #[test]
    fn file_round_trip_ignores_bad_lines() {
        let d = disk(Disk::Usb, None);
        let mut c = Catalog { auto_test: false, disks: Vec::new() };
        let speed = Speed { sequential: 5, reads: 6, latency: 7, threads: 8 };
        c.put(&d, Speed { threads: 1, ..speed });
        c.put(&d, speed);
        let text = c.encode() + "disk\tx\t1\nlixo\ndisk\tk\t1\t2\t3\t4\t0\tzero threads\n";
        let back = Catalog::decode(&text);
        assert!(!back.auto_test && back.disks.len() == 1, "{back:?}");
        let k = back.get(&d).unwrap();
        assert!(k.speed == speed && k.name == "Disco X" && k.fresh());
        assert!(!Known { tested: SystemTime::UNIX_EPOCH, ..k.clone() }.fresh());
    }
}

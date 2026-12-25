//! Arquivos de checksum no formato do `sha256sum`: uma linha por arquivo, com o hash e o caminho.

use crate::error::describe;
use crate::progress::Progress;
use crate::text::plural;
use crate::{Disk, Kind, paths, platform};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Algorithm {
    Md5,
    Sha1,
    #[default]
    Sha256,
    Sha512,
}
impl Algorithm {
    pub const ALL: [Algorithm; 4] = [Algorithm::Md5, Algorithm::Sha1, Algorithm::Sha256, Algorithm::Sha512];

    /// Nome nas opções e extensão do arquivo.
    pub fn name(self) -> &'static str {
        match self {
            Algorithm::Md5 => "md5",
            Algorithm::Sha1 => "sha1",
            Algorithm::Sha256 => "sha256",
            Algorithm::Sha512 => "sha512",
        }
    }
    pub fn parse(name: &str) -> Option<Algorithm> {
        Algorithm::ALL.into_iter().find(|a| a.name() == name)
    }
    /// O tamanho do hash já diz qual é o algoritmo.
    fn from_len(digits: usize) -> Option<Algorithm> {
        match digits {
            32 => Some(Algorithm::Md5),
            40 => Some(Algorithm::Sha1),
            64 => Some(Algorithm::Sha256),
            128 => Some(Algorithm::Sha512),
            _ => None,
        }
    }
}

/// Hash calculado aos poucos, na ordem do arquivo.
pub(crate) enum Hasher {
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}
impl Hasher {
    pub fn new(a: Algorithm) -> Hasher {
        match a {
            Algorithm::Md5 => Hasher::Md5(Md5::new()),
            Algorithm::Sha1 => Hasher::Sha1(Sha1::new()),
            Algorithm::Sha256 => Hasher::Sha256(Sha256::new()),
            Algorithm::Sha512 => Hasher::Sha512(Sha512::new()),
        }
    }
    pub fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Md5(h) => h.update(data),
            Hasher::Sha1(h) => h.update(data),
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
        }
    }
    pub fn finish(self) -> String {
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect();
        match self {
            Hasher::Md5(h) => hex(&h.finalize()),
            Hasher::Sha1(h) => hex(&h.finalize()),
            Hasher::Sha256(h) => hex(&h.finalize()),
            Hasher::Sha512(h) => hex(&h.finalize()),
        }
    }
    pub fn of(a: Algorithm, data: &[u8]) -> String {
        let mut h = Hasher::new(a);
        h.update(data);
        h.finish()
    }
}

// ---------------------------------------------------------------- formato

/// Linha do arquivo. Como no coreutils, uma barra invertida no começo avisa que o nome tem
/// caracteres escapados.
fn line(hash: &str, path: &Path) -> String {
    // Barra comum em todos os sistemas, para o arquivo valer em qualquer um.
    let name = path.to_string_lossy();
    let name = if cfg!(windows) { name.replace('\\', "/") } else { name.into_owned() };
    if name.contains(['\\', '\n', '\r']) {
        let name = name.replace('\\', "\\\\").replace('\n', "\\n").replace('\r', "\\r");
        format!("\\{hash} *{name}\n")
    } else {
        format!("{hash} *{name}\n")
    }
}
/// Algoritmo, hash e caminho de uma linha. Aceita os modos texto (dois espaços) e binário (` *`).
fn parse_line(line: &str) -> Option<(Algorithm, String, String)> {
    let (escaped, line) = line.strip_prefix('\\').map_or((false, line), |l| (true, l));
    let (hash, name) = line.split_once(' ')?;
    let algorithm = Algorithm::from_len(hash.len())?;
    if !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let name = name.strip_prefix([' ', '*']).unwrap_or(name);
    if name.is_empty() {
        return None;
    }
    let mut out = String::new();
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' if escaped => match chars.next()? {
                'n' => '\n',
                'r' => '\r',
                other => other,
            },
            c => c,
        });
    }
    Some((algorithm, hash.to_ascii_lowercase(), out))
}
/// Grava a lista em `wanted` ou, se já existir, no primeiro nome numerado livre.
pub(crate) fn write(wanted: &Path, mut sums: Vec<(PathBuf, String)>) -> io::Result<PathBuf> {
    let base = wanted.parent().unwrap_or(wanted);
    sums.sort();
    let text: String =
        sums.iter().map(|(path, hash)| line(hash, path.strip_prefix(base).unwrap_or(path))).collect();
    for n in 1..10_000 {
        let path = if n == 1 { wanted.to_path_buf() } else { paths::numbered(wanted, n) };
        match File::options().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let done = f.write_all(text.as_bytes()).and_then(|()| f.sync_data());
                if done.is_err() {
                    let _ = platform::remove_file(&path);
                }
                return done.map(|()| path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}
/// "fotos" vira "fotos.sha256". A extensão original continua: "a.iso" vira "a.iso.sha256".
pub(crate) fn file_name(of: &Path, a: Algorithm) -> String {
    let name = of.file_name().map_or("becopy".into(), |n| n.to_string_lossy());
    format!("{name}.{}", a.name())
}

// ---------------------------------------------------------------- gerar e conferir

/// Um arquivo a ler, com o hash esperado se for uma conferência.
struct Job {
    path: PathBuf,
    size: u64,
    algorithm: Algorithm,
    expected: Option<String>,
}

/// Calcula o hash de tudo o que há em `roots` e grava em `out`. Sem `out`, o arquivo fica ao lado
/// do primeiro item. Devolve onde gravou, ou `None` se foi cancelado ou não havia o que ler.
pub fn create(
    roots: &[PathBuf],
    out: Option<&Path>,
    algorithm: Algorithm,
    p: &Progress,
) -> io::Result<Option<PathBuf>> {
    let roots = roots.iter().map(|r| paths::full(r)).collect::<io::Result<Vec<_>>>()?;
    let first = roots.first().ok_or(ErrorKind::InvalidInput)?;
    let beside = first.parent().unwrap_or(first);
    let named = if roots.len() == 1 { first } else { beside };
    let out = match out {
        Some(o) => paths::full(o)?,
        None => beside.join(file_name(named, algorithm)),
    };
    let mut jobs = Vec::new();
    for r in &roots {
        list(r, p, &mut |path, size| {
            if path != out {
                jobs.push(Job { path, size, algorithm, expected: None });
            }
        });
    }
    let sums = run(jobs, first, p);
    if sums.is_empty() || p.cancelled() {
        return Ok(None);
    }
    write(&out, sums).map(Some)
}

/// Confere cada arquivo listado em `file`. As diferenças entram no relatório de `p`.
pub fn check(file: &Path, p: &Progress) -> io::Result<()> {
    let file = paths::full(file)?;
    let text = fs::read(&file)?;
    let text = String::from_utf8_lossy(&text);
    let base = file.parent().unwrap_or(&file);
    let (mut jobs, mut odd) = (Vec::new(), 0);
    for l in text.trim_start_matches('\u{feff}').lines() {
        // Linhas que começam com ponto e vírgula são comentários em alguns programas.
        if l.trim().is_empty() || l.starts_with(';') {
            continue;
        }
        let Some((algorithm, hash, name)) = parse_line(l) else {
            odd += 1;
            continue;
        };
        let mut path = base.join(&name);
        if !cfg!(windows) && !paths::exists(&path) {
            path = base.join(name.replace('\\', "/")); // lista feita no Windows
        }
        match fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                p.files_total.fetch_add(1, Relaxed);
                p.bytes_total.fetch_add(m.len(), Relaxed);
                jobs.push(Job { path, size: m.len(), algorithm, expected: Some(hash) });
            }
            Ok(_) => {
                p.files_total.fetch_add(1, Relaxed);
                p.fail(&path, "Não é um arquivo");
            }
            Err(e) => {
                p.files_total.fetch_add(1, Relaxed);
                p.fail(&path, format!("Não foi possível abrir: {}", describe(&e)));
            }
        }
    }
    if odd > 0 {
        if p.files_total.load(Relaxed) == 0 {
            return Err(io::Error::new(ErrorKind::InvalidData, "não é um arquivo de checksum conhecido"));
        }
        let msg = format!("{} não reconhecidas, sem conferir", plural(odd, "linha", "linhas"));
        p.note(&file, msg, Kind::Warning);
    } else if p.files_total.load(Relaxed) == 0 {
        return Err(io::Error::new(ErrorKind::InvalidData, "o arquivo não lista nada"));
    }
    run(jobs, &file, p);
    Ok(())
}

/// Percorre arquivos e pastas sem seguir links.
fn list(root: &Path, p: &Progress, add: &mut dyn FnMut(PathBuf, u64)) {
    let mut queue = vec![root.to_path_buf()];
    while let Some(path) = queue.pop() {
        if p.cancelled() {
            return;
        }
        let found = path.symlink_metadata().and_then(|m| {
            if m.is_dir() {
                for e in fs::read_dir(&path)? {
                    queue.push(e?.path());
                }
            } else if m.is_file() {
                p.files_total.fetch_add(1, Relaxed);
                p.bytes_total.fetch_add(m.len(), Relaxed);
                add(path.clone(), m.len());
            }
            Ok(())
        });
        if let Err(e) = found {
            p.fail(&path, format!("Não foi possível ler: {}", describe(&e)));
        }
    }
}

/// Lê os arquivos com algumas threads. Em HD, com uma só, para a cabeça não ficar pulando.
fn run(jobs: Vec<Job>, sample: &Path, p: &Progress) -> Vec<(PathBuf, String)> {
    let disk = platform::disk_info(paths::nearest(sample)).behavior();
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let threads = if disk == Disk::Hdd { 1 } else { cores.clamp(1, 16) }.min(jobs.len());
    let queue = Mutex::new(jobs.into_iter());
    let sums = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut buf = vec![0; 1 << 20];
                loop {
                    let Some(job) = queue.lock().unwrap().next().filter(|_| p.proceed()) else { return };
                    p.begin(&job.path);
                    match read(&job, &mut buf, p) {
                        Ok(None) => return,
                        Ok(Some(sum)) if job.expected.as_ref().is_none_or(|e| *e == sum) => {
                            p.files_done.fetch_add(1, Relaxed);
                            sums.lock().unwrap().push((job.path, sum));
                        }
                        Ok(Some(_)) => p.fail(&job.path, "Conteúdo diferente do checksum"),
                        Err(e) => p.fail(&job.path, format!("Erro de leitura: {}", describe(&e))),
                    }
                }
            });
        }
    });
    sums.into_inner().unwrap()
}
/// `None` se foi cancelado no meio.
fn read(job: &Job, buf: &mut [u8], p: &Progress) -> io::Result<Option<String>> {
    let file = platform::open_read(&job.path)?;
    let mut hasher = Hasher::new(job.algorithm);
    let mut at = 0;
    loop {
        if !p.proceed() {
            return Ok(None);
        }
        let n = platform::read_full(&file, buf, at)?;
        hasher.update(&buf[..n]);
        // O arquivo pode ter crescido desde a listagem; a barra não passa do total.
        p.bytes_done.fetch_add((n as u64).min(job.size.saturating_sub(at)), Relaxed);
        at += n as u64;
        if n < buf.len() {
            return Ok(Some(hasher.finish()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_hashes() {
        let of = |a| Hasher::of(a, b"abc");
        assert_eq!(of(Algorithm::Md5), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(of(Algorithm::Sha1), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(of(Algorithm::Sha256), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(of(Algorithm::Sha512).starts_with("ddaf35a193617abacc417349ae204131"));
    }

    #[test]
    fn lines_round_trip() {
        let hash = "0".repeat(64);
        for name in ["a b.txt", "pasta/ação.txt", "quebra\nde linha", " começa com espaço"] {
            let (a, h, n) = parse_line(line(&hash, Path::new(name)).trim_end_matches('\n')).unwrap();
            assert_eq!((a, h.as_str(), n.as_str()), (Algorithm::Sha256, hash.as_str(), name));
        }
        // Modo texto e hash em maiúsculas, como outros programas gravam.
        let (a, h, n) = parse_line("900150983CD24FB0D6963F7D28E17F72  x.iso").unwrap();
        assert_eq!(
            (a, h.as_str(), n.as_str()),
            (Algorithm::Md5, "900150983cd24fb0d6963f7d28e17f72", "x.iso")
        );
        assert!(parse_line("nada disso").is_none() && parse_line("12 *a").is_none());
    }
}

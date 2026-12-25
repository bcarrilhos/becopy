//! Entrega as pastas compartilhadas a outros BeCopy. Só lê: não existe pedido que altere algo.
//!
//! Cada conexão tem a própria thread. Mudar a configuração derruba as conexões abertas, para que
//! tirar uma pasta ou trocar a senha valha na hora.

use super::channel::{self, Channel, RECORD_MAX};
use super::config::Config;
use super::discovery::{self, Presence};
use super::{PORT, Refusal, is_local};
use crate::platform;
use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Pedidos do cliente.
pub(crate) const LIST: u8 = 1;
pub(crate) const READ: u8 = 2;
/// Respostas do servidor.
pub(crate) const REFUSED: u8 = 0;
pub(crate) const ITEMS: u8 = 1;
pub(crate) const HEADER: u8 = 2;
pub(crate) const DATA: u8 = 3;
pub(crate) const END: u8 = 4;
/// Maior pedido aceito. Um caminho no Windows tem até 32 mil caracteres.
pub(crate) const REQUEST_MAX: usize = 128 * 1024;

/// Conexões ao mesmo tempo, no total e por computador.
const CONNECTIONS_MAX: usize = 128;
const CONNECTIONS_EACH: usize = 40;
/// Uma conexão parada por este tempo é encerrada.
const IDLE: Duration = Duration::from_secs(120);
/// Senhas erradas que um computador pode tentar antes de esperar [`PENALTY`].
const TRIES: u32 = 16;
const PENALTY: Duration = Duration::from_secs(60);
const READ_SIZE: usize = RECORD_MAX - 1;

#[derive(Default)]
struct Peer {
    connections: usize,
    tries: u32,
    last_try: Option<Instant>,
}
struct State {
    config: Config,
    peers: HashMap<IpAddr, Peer>,
}
struct Shared {
    state: Mutex<State>,
    /// Muda junto com a configuração. Uma conexão de outra geração não é mais atendida.
    generation: AtomicU64,
    sent: AtomicU64,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Reserva um lugar para uma conexão. `None` se já há demais.
    fn enter(self: &Arc<Self>, ip: IpAddr) -> Option<Visit> {
        let mut s = self.lock();
        let total: usize = s.peers.values().map(|p| p.connections).sum();
        // Esquece quem saiu e já cumpriu a espera.
        s.peers.retain(|_, p| p.connections > 0 || p.last_try.is_some_and(|t| t.elapsed() < PENALTY));
        let p = s.peers.entry(ip).or_default();
        if total >= CONNECTIONS_MAX || p.connections >= CONNECTIONS_EACH {
            return None;
        }
        p.connections += 1;
        Some(Visit { shared: self.clone(), ip })
    }
}
/// Uma conexão que ocupa um lugar.
struct Visit {
    shared: Arc<Shared>,
    ip: IpAddr,
}
impl Drop for Visit {
    fn drop(&mut self) {
        if let Some(p) = self.shared.lock().peers.get_mut(&self.ip) {
            p.connections -= 1;
        }
    }
}
impl Visit {
    /// Conta uma tentativa de senha. `false` se já foram demais.
    fn try_password(&self) -> bool {
        let mut s = self.shared.lock();
        let p = s.peers.entry(self.ip).or_default();
        if p.last_try.is_none_or(|t| t.elapsed() >= PENALTY) {
            p.tries = 0;
        }
        if p.tries >= TRIES {
            return false;
        }
        p.tries += 1;
        p.last_try = Some(Instant::now());
        true
    }
    fn password_was_right(&self) {
        if let Some(p) = self.shared.lock().peers.get_mut(&self.ip) {
            p.tries = 0;
            p.last_try = None;
        }
    }
}

/// Uma thread que espera em uma porta.
struct Listener {
    stop: Arc<AtomicBool>,
    port: u16,
    udp: bool,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Listener {
    /// Encerra e devolve a porta. Uma visita própria acorda a espera.
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let awake = if self.udp {
            UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.send_to(b"x", to)).is_ok()
        } else {
            TcpStream::connect_timeout(&to, Duration::from_secs(1)).is_ok()
        };
        if let Some(t) = self.thread.take().filter(|_| awake) {
            let _ = t.join();
        }
    }
}

/// O lado que atende os outros computadores. Começa sem abrir nenhuma porta.
pub struct Service {
    shared: Arc<Shared>,
    port: u16,
    beacon: Option<Listener>,
    files: Option<Listener>,
}
impl Default for Service {
    fn default() -> Service {
        Service::on_port(PORT)
    }
}
impl Service {
    /// Usa outra porta para os arquivos. Zero = uma livre, para testes.
    pub fn on_port(port: u16) -> Service {
        let state = State { config: Config::default(), peers: HashMap::new() };
        let shared = Shared {
            state: Mutex::new(state),
            generation: AtomicU64::new(0),
            sent: AtomicU64::new(0),
        };
        Service { shared: Arc::new(shared), port, beacon: None, files: None }
    }
    /// Passa a valer esta configuração. Em caso de erro, o que não pôde ser aberto fica desligado.
    pub fn apply(&mut self, config: &Config) -> Result<(), String> {
        {
            let mut s = self.shared.lock();
            s.config = config.clone();
            self.shared.generation.fetch_add(1, Relaxed);
        }
        let mut result = Ok(());
        let mut failed = |what: &str, e: io::Error| {
            result = Err(if e.kind() == ErrorKind::AddrInUse {
                format!("{what}: a porta {PORT} já está em uso neste computador")
            } else {
                format!("{what}: {e}")
            });
        };
        if !config.serving {
            self.files = None;
        } else if self.files.is_none() {
            match self.open_files() {
                Ok(l) => self.files = Some(l),
                Err(e) => failed("O servidor de arquivos não abriu", e),
            }
        }
        // O aviso leva a porta dos arquivos, então recomeça a cada mudança.
        self.beacon = None;
        if config.visible {
            match self.open_beacon(config) {
                Ok(l) => self.beacon = Some(l),
                Err(e) => failed("Este computador não ficou visível", e),
            }
        }
        result
    }
    /// Porta em que os arquivos são atendidos, se o servidor estiver ligado.
    pub fn port(&self) -> Option<u16> {
        self.files.as_ref().map(|f| f.port)
    }
    pub fn visible(&self) -> bool {
        self.beacon.is_some()
    }
    /// Computadores ligados a este agora.
    pub fn visitors(&self) -> usize {
        self.shared.lock().peers.values().filter(|p| p.connections > 0).count()
    }
    /// Bytes de arquivos já enviados.
    pub fn sent(&self) -> u64 {
        self.shared.sent.load(Relaxed)
    }

    fn open_beacon(&self, config: &Config) -> io::Result<Listener> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT))?;
        let presence = Presence { port: self.port(), password: config.secret.is_some() };
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread =
            std::thread::Builder::new().spawn(move || discovery::respond(&socket, &stopped, || presence))?;
        Ok(Listener { stop, port: PORT, udp: true, thread: Some(thread) })
    }
    fn open_files(&self) -> io::Result<Listener> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, self.port))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, shared) = (stop.clone(), self.shared.clone());
        let thread = std::thread::Builder::new().spawn(move || {
            while !stopped.load(Relaxed) {
                let Ok((stream, from)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(50)); // sem recursos: espera sobrar
                    continue;
                };
                if stopped.load(Relaxed) || !is_local(from.ip()) {
                    continue;
                }
                let Some(visit) = shared.enter(from.ip()) else { continue };
                // Sem conseguir a thread, a conexão é fechada e o outro lado tenta de novo.
                let _ = std::thread::Builder::new().spawn(move || {
                    let _ = attend(stream, &visit);
                });
            }
        })?;
        Ok(Listener { stop, port, udp: false, thread: Some(thread) })
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.apply(&Config::default());
    }
}

// ---------------------------------------------------------------- uma conexão

fn attend(stream: TcpStream, visit: &Visit) -> io::Result<()> {
    let shared = &visit.shared;
    let (config, generation) = {
        let s = shared.lock();
        (s.config.clone(), shared.generation.load(Relaxed))
    };
    let current = || shared.generation.load(Relaxed) == generation;
    if !config.serving {
        return Ok(());
    }
    let Some(mut c) = channel::accept(stream, config.secret.as_ref(), || visit.try_password())? else {
        return Ok(());
    };
    if config.secret.is_some() {
        visit.password_was_right();
    }
    c.set_patience(IDLE)?;
    let shares = config.shares();
    let mut buffer = vec![0; READ_SIZE];
    loop {
        let (kind, request) = c.receive(REQUEST_MAX)?;
        if !current() {
            return Ok(());
        }
        // Todo pedido tem uma posição (8 bytes) e um caminho.
        let bad = || io::Error::from(ErrorKind::InvalidData);
        let (offset, path) = request.split_first_chunk::<8>().ok_or_else(bad)?;
        let offset = u64::from_le_bytes(*offset);
        let path = std::str::from_utf8(path).map_err(|_| bad())?.to_owned();
        let refusal = match kind {
            LIST => list(&mut c, &shares, &path)?,
            READ => {
                let sent = |n: usize| {
                    shared.sent.fetch_add(n as u64, Relaxed);
                    current()
                };
                read(&mut c, &shares, &path, offset, &mut buffer, sent)?
            }
            _ => return Err(bad()),
        };
        if let Some(r) = refusal {
            c.send(REFUSED, &[r as u8])?;
        }
    }
}

fn refusal(e: &io::Error) -> Refusal {
    match e.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => Refusal::NotFound,
        ErrorKind::PermissionDenied => Refusal::Denied,
        _ => Refusal::Failed,
    }
}

/// Transforma "Fotos/2024/a.jpg" em um caminho dentro da pasta compartilhada "Fotos".
///
/// Duas barreiras: nenhum pedaço pode ser especial, e o caminho real, com os links resolvidos,
/// precisa continuar dentro da pasta.
fn resolve(shares: &[(String, PathBuf)], path: &str) -> Result<PathBuf, Refusal> {
    let mut parts = path.split('/');
    let share = parts.next().unwrap_or_default();
    let root = shares.iter().find(|s| s.0 == share).ok_or(Refusal::NotFound)?;
    let root = root.1.canonicalize().map_err(|e| refusal(&e))?;
    let mut full = root.clone();
    for p in parts {
        let mut c = Path::new(p).components();
        let plain = matches!((c.next(), c.next()), (Some(Component::Normal(n)), None) if n == p);
        // No Windows, dois-pontos leva a um fluxo escondido do arquivo ou a outro disco.
        if !plain || p.contains('\0') || (cfg!(windows) && p.contains(':')) {
            return Err(Refusal::NotFound);
        }
        full.push(p);
    }
    let real = full.canonicalize().map_err(|e| refusal(&e))?;
    if real.starts_with(&root) { Ok(real) } else { Err(Refusal::NotFound) }
}

/// Data em nanossegundos desde 1970. Cabe de 1678 a 2262.
fn nanos(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_nanos()).map_or(i64::MIN, |n| -n),
    }
}
/// Itens de uma pasta em bytes: tipo, tamanho, data, tamanho do nome e nome.
struct Page {
    data: Vec<u8>,
}
impl Page {
    fn add(&mut self, c: &mut Channel, dir: bool, size: u64, modified: i64, name: &str) -> io::Result<()> {
        if self.data.len() + name.len() + 32 >= RECORD_MAX {
            self.flush(c)?;
        }
        self.data.push(dir.into());
        self.data.extend_from_slice(&size.to_le_bytes());
        self.data.extend_from_slice(&modified.to_le_bytes());
        self.data.extend_from_slice(&(name.len() as u16).to_le_bytes());
        self.data.extend_from_slice(name.as_bytes());
        Ok(())
    }
    fn flush(&mut self, c: &mut Channel) -> io::Result<()> {
        if !self.data.is_empty() {
            c.send(ITEMS, &self.data)?;
            self.data.clear();
        }
        Ok(())
    }
}

/// Lista uma pasta. O caminho vazio lista as pastas compartilhadas. No fim vai a quantidade do que
/// ficou de fora: links, dispositivos e nomes que não são texto.
fn list(c: &mut Channel, shares: &[(String, PathBuf)], path: &str) -> io::Result<Option<Refusal>> {
    let mut page = Page { data: Vec::new() };
    let mut omitted = 0u32;
    if path.is_empty() {
        for (name, folder) in shares {
            match folder.metadata() {
                Ok(m) if m.is_dir() => {
                    page.add(c, true, 0, m.modified().map_or(0, nanos), name)?;
                }
                _ => omitted += 1, // pendrive tirado, pasta apagada
            }
        }
    } else {
        let entries = match resolve(shares, path) {
            Ok(p) => std::fs::read_dir(p),
            Err(r) => return Ok(Some(r)),
        };
        let entries = match entries {
            Ok(e) => e,
            Err(e) => return Ok(Some(refusal(&e))),
        };
        for e in entries {
            let item = e.and_then(|e| Ok((e.file_name(), e.metadata()?)));
            match item {
                Ok((name, m)) if m.is_dir() || m.is_file() => match name.to_str() {
                    Some(n) => {
                        let size = if m.is_dir() { 0 } else { m.len() };
                        page.add(c, m.is_dir(), size, m.modified().map_or(0, nanos), n)?;
                    }
                    None => omitted += 1,
                },
                _ => omitted += 1,
            }
        }
    }
    page.flush(c)?;
    c.send(END, &omitted.to_le_bytes())?;
    Ok(None)
}

/// Envia um arquivo a partir de `offset`: tamanho e data, o conteúdo e o fim, que confirma que ele
/// não mudou no meio. `sent` recebe os bytes enviados e diz se é para continuar.
fn read(
    c: &mut Channel,
    shares: &[(String, PathBuf)],
    path: &str,
    offset: u64,
    buffer: &mut [u8],
    sent: impl Fn(usize) -> bool,
) -> io::Result<Option<Refusal>> {
    let open = resolve(shares, path).and_then(|p| {
        let file = platform::open_read(&p).map_err(|e| refusal(&e))?;
        let m = file.metadata().map_err(|e| refusal(&e))?;
        // Um dispositivo ou FIFO poderia prender a leitura para sempre.
        if m.is_file() { Ok((file, m)) } else { Err(Refusal::NotFound) }
    });
    let (mut file, before) = match open {
        Ok(x) => x,
        Err(r) => return Ok(Some(r)),
    };
    let size = before.len();
    let mut header = size.to_le_bytes().to_vec();
    header.extend_from_slice(&before.modified().map_or(0, nanos).to_le_bytes());
    c.send(HEADER, &header)?;
    let mut left = size.saturating_sub(offset);
    if let Err(e) = file.seek(SeekFrom::Start(offset)) {
        return Ok(Some(refusal(&e)));
    }
    while left > 0 {
        let want = buffer.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = match file.read(&mut buffer[..want]) {
            Ok(0) => return Ok(Some(Refusal::Changed)),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Ok(Some(refusal(&e))),
        };
        c.send(DATA, &buffer[..n])?;
        left -= n as u64;
        if !sent(n) {
            return Err(ErrorKind::ConnectionAborted.into());
        }
    }
    let same =
        file.metadata().is_ok_and(|m| m.len() == size && m.modified().ok() == before.modified().ok());
    if !same {
        return Ok(Some(Refusal::Changed));
    }
    c.send(END, &[])?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_never_leave_the_folder() {
        let root = std::env::temp_dir().join(format!("becopy-resolve-{}", std::process::id()));
        let open = root.join("open");
        std::fs::create_dir_all(open.join("sub")).unwrap();
        std::fs::write(open.join("sub/a.txt"), "a").unwrap();
        std::fs::write(root.join("private.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("private.txt"), open.join("link")).unwrap();
        let shares = [("Aberta".to_string(), open.clone())];
        let ok = |p| resolve(&shares, p);
        assert_eq!(ok("Aberta").unwrap(), open.canonicalize().unwrap());
        assert!(ok("Aberta/sub/a.txt").is_ok());
        let private = root.join("private.txt").display().to_string();
        for bad in [
            "",
            "aberta",
            "Outra",
            "Aberta/../private.txt",
            "Aberta/sub/../../private.txt",
            "Aberta/..",
            "Aberta/.",
            "Aberta//sub",
            "Aberta/sub/",
            "Aberta/link",
            "Aberta/..\\private.txt",
            "Aberta/C:\\Windows",
            "Aberta/sub/a.txt:x",
            "Aberta/a\0",
            &format!("Aberta/{private}"),
        ] {
            assert!(ok(bad).is_err(), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wrong_passwords_run_out() {
        let service = Service::on_port(0);
        let ip = IpAddr::from([10, 0, 0, 9]);
        let visit = service.shared.enter(ip).unwrap();
        assert!((0..TRIES).all(|_| visit.try_password()));
        assert!(!visit.try_password());
        // Sair e voltar não zera a conta.
        drop(visit);
        let visit = service.shared.enter(ip).unwrap();
        assert!(!visit.try_password());
        // Outro computador não paga por este.
        assert!(service.shared.enter([10, 0, 0, 8].into()).unwrap().try_password());
    }

    #[test]
    fn dates_before_1970() {
        let t = UNIX_EPOCH - Duration::from_secs(3);
        assert_eq!(nanos(t), -3_000_000_000);
    }
}

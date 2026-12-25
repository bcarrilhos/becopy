//! Linux e Redox OS. O que é só do Linux tem `cfg` próprio e uma alternativa simples ao lado.

use super::*;
use crate::Profile;
use std::fs::{self, FileTimes, Metadata, OpenOptions, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::SystemTime;

/// Links simbólicos são recriados no destino, com o mesmo alvo.
pub(crate) const COPIES_LINKS: bool = true;

pub(crate) fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

// ---------------------------------------------------------------- datas e permissões

/// O que acompanha o conteúdo de um arquivo ou pasta.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attrs {
    pub modified: SystemTime,
    accessed: SystemTime,
    mode: u32,
}
impl Attrs {
    pub fn of(m: &Metadata) -> Attrs {
        let modified = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        // setuid e setgid ficam de fora: o dono do arquivo novo pode ser outro.
        Attrs { modified, accessed: m.accessed().unwrap_or(modified), mode: m.mode() & 0o777 }
    }
    /// Distingue arquivos de mesmo conteúdo que não podem ser vinculados entre si.
    pub fn link_class(&self) -> u32 {
        self.mode
    }
    /// Aplica as datas ao arquivo aberto. Falhar aqui significaria recopiar sempre.
    pub fn apply_times(&self, file: &File) -> io::Result<()> {
        file.set_times(FileTimes::new().set_modified(self.modified).set_accessed(self.accessed))
    }
    /// Aplica as permissões. Discos como FAT não as aceitam, e isso não invalida a cópia.
    pub fn apply_mode(&self, path: &Path) {
        let _ = fs::set_permissions(path, Permissions::from_mode(self.mode));
    }
    pub fn apply_dir(&self, path: &Path) {
        if let Ok(d) = File::open(path) {
            let _ = self.apply_times(&d);
        }
        self.apply_mode(path);
    }
}

/// Copia dono e grupo, se for administrador, e as ACLs. Discos que não têm ACL ficam só com as
/// permissões comuns.
pub(crate) fn copy_security(from: &Path, to: &Path) -> io::Result<()> {
    let m = from.symlink_metadata()?;
    let _ = std::os::unix::fs::lchown(to, Some(m.uid()), Some(m.gid()));
    for name in ACLS {
        if let Some(acl) = read_acl(from, name)? {
            write_acl(to, name, &acl)?;
        }
    }
    Ok(())
}
/// Distingue arquivos com permissões diferentes, que não podem ser vinculados entre si.
pub(crate) fn security_class(path: &Path) -> u32 {
    let mut all = Vec::new();
    if let Ok(m) = path.symlink_metadata() {
        all.extend(m.uid().to_le_bytes());
        all.extend(m.gid().to_le_bytes());
    }
    for name in ACLS {
        all.extend(read_acl(path, name).ok().flatten().unwrap_or_default());
    }
    xxhash_rust::xxh3::xxh3_64(&all) as u32
}
/// ACL do arquivo e, em pastas, a que os itens novos recebem.
const ACLS: [&std::ffi::CStr; 2] = [c"system.posix_acl_access", c"system.posix_acl_default"];
#[cfg(target_os = "linux")]
fn read_acl(path: &Path, name: &std::ffi::CStr) -> io::Result<Option<Vec<u8>>> {
    let path = c_path(path)?;
    let mut buf = vec![0u8; 64 << 10]; // limite do Linux para um atributo
    // SAFETY: textos terminados em zero e tamanho do próprio buffer.
    let n = unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    if let Ok(n) = usize::try_from(n) {
        buf.truncate(n);
        return Ok(Some(buf));
    }
    match io::Error::last_os_error() {
        e if matches!(e.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) => Ok(None),
        e => Err(e),
    }
}
#[cfg(target_os = "linux")]
fn write_acl(path: &Path, name: &std::ffi::CStr, acl: &[u8]) -> io::Result<()> {
    let path = c_path(path)?;
    // SAFETY: como acima; a ACL vive durante a chamada.
    let r = unsafe { libc::lsetxattr(path.as_ptr(), name.as_ptr(), acl.as_ptr().cast(), acl.len(), 0) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
#[cfg(not(target_os = "linux"))]
fn read_acl(_: &Path, _: &std::ffi::CStr) -> io::Result<Option<Vec<u8>>> {
    Ok(None)
}
#[cfg(not(target_os = "linux"))]
fn write_acl(_: &Path, _: &std::ffi::CStr, _: &[u8]) -> io::Result<()> {
    Ok(())
}

pub(crate) fn extra_streams(_: &File, _: &Path) -> Vec<PathBuf> {
    Vec::new()
}
/// Fluxos extras são do NTFS; aqui não há nada a copiar.
pub(crate) fn copy_streams(_: &File, _: &Path, _: &Path) -> bool {
    true
}

// ---------------------------------------------------------------- arquivos

pub(crate) fn open_read(path: &Path) -> io::Result<File> {
    // NONBLOCK: se o arquivo virou um FIFO depois da leitura inicial, abrir não pode travar.
    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)
}
/// Abre para sobrescrever antes de excluir, sem passar por links.
pub(crate) fn open_erase(path: &Path) -> io::Result<File> {
    let open = || OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOFOLLOW).open(path);
    match open() {
        // Um arquivo próprio marcado como somente leitura. `set_permissions` seguiria um link, mas
        // quem chama já viu que é um arquivo comum.
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            fs::set_permissions(path, Permissions::from_mode(0o600))?;
            open()
        }
        r => r,
    }
}
/// Quantos nomes (hardlinks) levam a este arquivo.
pub(crate) fn link_count(file: &File) -> io::Result<u64> {
    file.metadata().map(|m| m.nlink())
}
/// Cria um arquivo que ainda não existe, legível só pelo dono até receber as permissões finais.
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}
pub(crate) fn create_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}
/// Grava tudo no disco e tira do cache, para que a conferência leia o disco de verdade.
pub(crate) fn flush_for_verify(file: &File) -> io::Result<()> {
    file.sync_data()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: o descritor pertence a `file`, que está vivo. É só um aviso ao sistema.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    }
    Ok(())
}
pub(crate) fn open_verify(path: &Path) -> io::Result<File> {
    File::open(path)
}
/// Abre sem o cache do sistema, para medir o disco de verdade. Falha onde isso não existe. Exige
/// buffer, posição e tamanho múltiplos do setor.
pub(crate) fn open_uncached(path: &Path) -> io::Result<File> {
    #[cfg(target_os = "linux")]
    return OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT | libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        Err(ErrorKind::Unsupported.into())
    }
}
/// O conteúdo está mesmo no disco? Trechos vazios são "lidos" sem tocar nele.
pub(crate) fn is_local(m: &Metadata) -> bool {
    !m.is_file() || m.blocks() * 512 >= m.len()
}
pub(crate) fn volume_of(m: &Metadata) -> u64 {
    m.dev()
}
/// Leituras posicionais no mesmo descritor já são paralelas.
pub(crate) fn reopen(_: &File) -> Option<File> {
    None
}
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(buf, offset)
}
pub(crate) fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    file.write_at(buf, offset)
}
/// Reserva o espaço de uma vez, para o arquivo ficar contíguo e a falta de espaço aparecer cedo.
pub(crate) fn reserve(file: &File, size: u64) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let Ok(len) = libc::off64_t::try_from(size) else { return Ok(()) };
        // SAFETY: descritor vivo; KEEP_SIZE reserva sem mudar o tamanho do arquivo.
        let r = unsafe { libc::fallocate64(file.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, 0, len) };
        if r != 0 {
            let e = io::Error::last_os_error();
            if e.kind() == ErrorKind::StorageFull {
                return Err(e);
            }
        }
    }
    let _ = (file, size);
    Ok(())
}

/// Renomeia sem nunca substituir: se `to` existir, devolve `AlreadyExists`.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let (a, b) = (c_path(from)?, c_path(to)?);
        // SAFETY: os dois caminhos terminam em zero e vivem até o fim da chamada.
        let r = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                a.as_ptr(),
                libc::AT_FDCWD,
                b.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        // Kernel ou sistema de arquivos sem suporte: segue para a alternativa.
        if !matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) {
            return Err(e);
        }
    }
    let meta = from.symlink_metadata()?;
    if meta.is_file() {
        // Criar um hardlink falha se o destino existir, então a checagem é atômica.
        match fs::hard_link(from, to) {
            Ok(()) => return fs::remove_file(from),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {}
        }
    }
    // Último recurso, sem garantia contra outro programa criando `to` neste instante.
    if to.symlink_metadata().is_ok() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}
pub(crate) fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path)
}
pub(crate) fn remove_entry(path: &Path, _: &Metadata) -> io::Result<()> {
    fs::remove_file(path)
}
pub(crate) fn remove_dir(path: &Path) -> io::Result<()> {
    fs::remove_dir(path)
}

pub(crate) fn is_disconnected(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(
            libc::ENODEV
                | libc::ENXIO
                | libc::ESTALE
                | libc::ENOTCONN
                | libc::ETIMEDOUT
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
                | libc::ENETDOWN
                | libc::ENETUNREACH
        )
    )
}
/// Aqui um programa não impede os outros de ler um arquivo.
pub(crate) fn is_locked(_: &io::Error) -> bool {
    false
}
/// Instantâneos do disco, para ler arquivos em uso, só são tirados no Windows.
pub(crate) fn local_root(_: &Path) -> Option<PathBuf> {
    None
}
/// Não há auxiliar fora do Windows.
pub fn run_helper() -> bool {
    false
}
pub(crate) struct Shadow;
impl Shadow {
    pub fn create(_: &Path, _: &dyn Fn() -> bool) -> io::Result<Shadow> {
        Err(ErrorKind::Unsupported.into())
    }
    pub fn path(&self, original: &Path) -> Option<PathBuf> {
        Some(original.into())
    }
}

// ---------------------------------------------------------------- discos

pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    path.metadata().map(|m| FileId { volume: m.dev(), file: m.ino() })
}

fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}
/// Identifica o volume de um caminho por algo que não muda ao reconectar: o ponto de montagem com o
/// UUID do disco ou o endereço da rede. O número do aparelho muda.
#[cfg(target_os = "linux")]
pub(crate) fn volume_key(path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let table = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (point, fstype, source) = find_mount(&table, &path)?;
    let id = if source.starts_with("/dev/") {
        // Um disco arrancado pode continuar na lista por um tempo, mas o aparelho some.
        let present = Path::new(&source).exists();
        volume_uuid(&source).or_else(|| present.then(|| source.clone())).unwrap_or_default()
    } else {
        source
    };
    Some(format!("{point} {fstype} {id}"))
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn volume_key(path: &Path) -> Option<String> {
    file_id(path).ok().map(|i| format!("{:x}", i.volume))
}
/// Espaço que o usuário atual pode ocupar.
#[allow(clippy::unnecessary_cast)] // o tipo dos campos muda de um sistema para outro
pub fn free_space(path: &Path) -> Option<u64> {
    let p = c_path(path).ok()?;
    // SAFETY: statvfs só tem inteiros, então zerado é um valor válido.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: caminho terminado em zero e estrutura do tamanho certo.
    let ok = unsafe { libc::statvfs(p.as_ptr(), &mut s) } == 0;
    (ok && s.f_blocks > 0).then(|| s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(target_os = "linux")]
pub fn disk_info(path: &Path) -> DiskInfo {
    let unknown = DiskInfo::new(Disk::Ssd, None);
    let Ok(path) = path.canonicalize() else { return unknown };
    let Ok(table) = fs::read_to_string("/proc/self/mountinfo") else { return unknown };
    let Some((point, fstype, source)) = find_mount(&table, &path) else { return unknown };
    const NETWORK: &[&str] = &[
        "nfs",
        "nfs4",
        "cifs",
        "smb3",
        "smbfs",
        "9p",
        "ceph",
        "glusterfs",
        "afs",
        "fuse.sshfs",
        "fuse.rclone",
    ];
    if NETWORK.contains(&fstype.as_str()) {
        return DiskInfo::new(Disk::Net, Some(source));
    }
    // /dev/mapper/raiz é um link para /dev/dm-0, que é o nome usado em /sys.
    let Some(mut sys) = Path::new(&source)
        .canonicalize()
        .ok()
        .and_then(|d| Path::new("/sys/class/block").join(d.file_name()?).canonicalize().ok())
    else {
        return unknown;
    };
    if sys.join("partition").exists() {
        sys.pop();
    }
    let name = sys.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // Discos virtuais costumam se dizer rotativos sem ser.
    let real = !["vd", "xvd", "loop"].iter().any(|p| name.starts_with(p));
    let rotational = fs::read_to_string(sys.join("queue/rotational")).is_ok_and(|s| s.trim() == "1");
    let kind = if real && rotational {
        Disk::Hdd
    } else if sys.components().any(|c| c.as_os_str().as_bytes().starts_with(b"usb")) {
        Disk::Usb
    } else {
        Disk::Ssd
    };
    let read = |file: &str| {
        let text = fs::read_to_string(sys.join(file)).ok()?;
        Some(text.trim().to_string()).filter(|t| !t.is_empty())
    };
    let usb_serial = || {
        // A pasta do aparelho USB é a primeira, subindo, que tem `idVendor`.
        let device = sys.ancestors().find(|d| d.join("idVendor").exists())?;
        fs::read_to_string(device.join("serial")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let serial = ["device/serial", "device/wwid", "wwid", "serial", "dm/uuid", "md/uuid"]
        .into_iter()
        .find_map(read)
        .or_else(usb_serial)
        .or_else(|| volume_uuid(&source));
    let model = read("device/model").unwrap_or_else(|| name.clone());
    let size = read("size").unwrap_or_default();
    let identity = serial.map(|s| Identity::new(&model, &format!("{s} {size}"), point.into()));
    DiskInfo { identity, ..DiskInfo::new(kind, Some(name)) }
}
/// UUID do sistema de arquivos, para discos que não informam número de série.
#[cfg(target_os = "linux")]
fn volume_uuid(source: &str) -> Option<String> {
    let device = Path::new(source).canonicalize().ok()?;
    fs::read_dir("/dev/disk/by-uuid")
        .ok()?
        .flatten()
        .find(|e| e.path().canonicalize().is_ok_and(|p| p == device))
        .map(|e| e.file_name().to_string_lossy().into_owned())
}
/// Pontos de montagem dos discos locais.
#[cfg(target_os = "linux")]
pub(crate) fn volumes() -> Vec<PathBuf> {
    let table = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut all: Vec<PathBuf> = Vec::new();
    for (point, fstype, source) in table.lines().filter_map(parse_mount) {
        // Imagens montadas (snap, ISO) não são discos.
        let image = source.starts_with("/dev/loop") || ["squashfs", "erofs", "iso9660"].contains(&&*fstype);
        let point = PathBuf::from(point);
        if source.starts_with("/dev/") && !image && point.is_dir() && !all.contains(&point) {
            all.push(point);
        }
    }
    all
}
#[cfg(not(target_os = "linux"))]
pub(crate) fn volumes() -> Vec<PathBuf> {
    Vec::new()
}
/// Ponto de montagem, tipo e origem de uma linha de mountinfo.
#[cfg(target_os = "linux")]
fn parse_mount(line: &str) -> Option<(String, String, String)> {
    let (left, right) = line.split_once(" - ")?;
    let mut right = right.split(' ');
    let point = left.split(' ').nth(4)?.replace("\\040", " ");
    Some((point, right.next()?.into(), right.next()?.into()))
}
/// Ponto, tipo e origem da montagem que contém `path`: a de ponto de montagem mais longo.
#[cfg(target_os = "linux")]
fn find_mount(table: &str, path: &Path) -> Option<(String, String, String)> {
    // Em empate, `max_by_key` fica com a última: montagens posteriores escondem as anteriores.
    table.lines().filter_map(parse_mount).filter(|m| path.starts_with(&m.0)).max_by_key(|m| m.0.len())
}
#[cfg(not(target_os = "linux"))]
pub fn disk_info(_: &Path) -> DiskInfo {
    DiskInfo::new(Disk::Ssd, None)
}

// ---------------------------------------------------------------- máquina

/// `None` quando o sistema não informa; o motor então usa só a velocidade para se ajustar.
pub(crate) fn memory() -> Option<Memory> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| -> Option<u64> {
        let line = text.lines().find_map(|l| l.strip_prefix(name))?;
        line.split_whitespace().next()?.parse::<u64>().ok().map(|kb| kb * 1024)
    };
    Some(Memory { available: field("MemAvailable:")?, total: field("MemTotal:")? })
}
pub(crate) fn cpu_times() -> Option<CpuTimes> {
    let text = fs::read_to_string("/proc/stat").ok()?;
    let v: Vec<u64> =
        text.lines().next()?.strip_prefix("cpu ")?.split_whitespace().flat_map(str::parse).collect();
    // Colunas: user nice system idle iowait irq softirq steal. Esperar o disco não é usar CPU.
    let idle = v.get(3)? + v.get(4).unwrap_or(&0);
    Some(CpuTimes { idle, total: v.iter().take(8).sum() })
}
/// As threads de cópia cedem a vez aos outros programas.
pub(crate) fn lower_priority(profile: Profile) {
    #[cfg(target_os = "linux")]
    // SAFETY: no Linux, PRIO_PROCESS com 0 vale só para a thread atual.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, if profile == Profile::Light { 15 } else { 5 });
    }
    let _ = profile;
}
/// Só o Windows precisa ser avisado para não dormir no meio de uma cópia.
pub(crate) struct KeepAwake;
impl KeepAwake {
    pub fn new() -> KeepAwake {
        KeepAwake
    }
}

/// Faz Ctrl+C marcar [`interrupted`] em vez de encerrar na hora, para dar tempo de limpar.
pub fn catch_interrupt() {
    extern "C" fn handler(_: libc::c_int) {
        // Segundo Ctrl+C: encerra sem esperar.
        if INTERRUPTED.swap(true, Relaxed) {
            // SAFETY: _exit pode ser chamada de dentro de um tratador de sinal.
            unsafe { libc::_exit(130) };
        }
    }
    let f = handler as extern "C" fn(libc::c_int) as *const () as libc::sighandler_t;
    // SAFETY: o tratador só usa operações permitidas em sinais (átomo e _exit).
    unsafe {
        libc::signal(libc::SIGINT, f);
        libc::signal(libc::SIGTERM, f);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn most_specific_mount() {
        let t = "1 0 8:1 / / rw - ext4 /dev/sda1 rw\n\
                 2 1 0:5 / /mnt/meu\\040disco rw shared:1 - nfs srv:/x rw\n";
        let get = |p: &str| find_mount(t, Path::new(p)).unwrap();
        assert_eq!(get("/mnt/meu disco/a"), ("/mnt/meu disco".into(), "nfs".into(), "srv:/x".into()));
        assert_eq!(get("/mnt/meu"), ("/".into(), "ext4".into(), "/dev/sda1".into()));
    }

    #[test]
    fn system_readings() {
        assert!(memory().unwrap().total > 0);
        assert!(cpu_times().unwrap().total > 0);
        assert!(free_space(Path::new("/")).unwrap() > 0);
    }
}

/// Lê uma linha do teclado sem mostrar o que é digitado. Fora de um terminal, só lê a linha.
pub fn read_hidden_line() -> io::Result<String> {
    // SAFETY: a estrutura só tem inteiros e é preenchida antes do uso; o descritor 0 é a entrada.
    let old = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(0, &mut t) == 0).then_some(t)
    };
    if let Some(t) = &old {
        let mut quiet = *t;
        quiet.c_lflag &= !libc::ECHO;
        // SAFETY: estrutura válida, lida logo acima.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, &quiet) };
    }
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    if let Some(t) = &old {
        // SAFETY: devolve o que estava antes.
        unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, t) };
    }
    read.map(|_| line.trim_end_matches(['\r', '\n']).into())
}

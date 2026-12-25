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

/// Fluxos extras são do NTFS; aqui não há nada a copiar.
pub(crate) fn copy_streams(_: &File, _: &Path, _: &Path) -> bool {
    true
}

// ---------------------------------------------------------------- arquivos

pub(crate) fn open_read(path: &Path) -> io::Result<File> {
    // NONBLOCK: se o arquivo virou um FIFO depois da leitura inicial, abrir não pode travar.
    OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)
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
        Some(libc::ENODEV | libc::ENXIO | libc::ESTALE | libc::ENOTCONN | libc::EHOSTDOWN | libc::ENETDOWN)
    )
}

// ---------------------------------------------------------------- discos

pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    path.metadata().map(|m| FileId { volume: m.dev(), file: m.ino() })
}

fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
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
    let unknown = DiskInfo { kind: Disk::Ssd, device: None };
    let Ok(path) = path.canonicalize() else { return unknown };
    let Ok(table) = fs::read_to_string("/proc/self/mountinfo") else { return unknown };
    let Some((fstype, source)) = find_mount(&table, &path) else { return unknown };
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
        return DiskInfo { kind: Disk::Net, device: Some(source) };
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
    DiskInfo { kind, device: Some(name) }
}
/// Tipo e origem da montagem que contém `path`: a de ponto de montagem mais longo.
#[cfg(target_os = "linux")]
fn find_mount(table: &str, path: &Path) -> Option<(String, String)> {
    let mut best: Option<(usize, String, String)> = None;
    for line in table.lines() {
        let Some((left, right)) = line.split_once(" - ") else { continue };
        let (Some(point), mut right) = (left.split(' ').nth(4), right.split(' ')) else { continue };
        let point = point.replace("\\040", " ");
        let (Some(fstype), Some(source)) = (right.next(), right.next()) else { continue };
        // `>=`: montagens posteriores no mesmo ponto escondem as anteriores.
        if path.starts_with(&point) && best.as_ref().is_none_or(|b| point.len() >= b.0) {
            best = Some((point.len(), fstype.into(), source.into()));
        }
    }
    best.map(|b| (b.1, b.2))
}
#[cfg(not(target_os = "linux"))]
pub fn disk_info(_: &Path) -> DiskInfo {
    DiskInfo { kind: Disk::Ssd, device: None }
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
        assert_eq!(get("/mnt/meu disco/a"), ("nfs".into(), "srv:/x".into()));
        assert_eq!(get("/mnt/meu"), ("ext4".into(), "/dev/sda1".into()));
    }

    #[test]
    fn system_readings() {
        assert!(memory().unwrap().total > 0);
        assert!(cpu_times().unwrap().total > 0);
        assert!(free_space(Path::new("/")).unwrap() > 0);
    }
}

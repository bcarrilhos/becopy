//! Windows 10 (1607) ou mais novo.

use super::*;
use crate::Profile;
use std::fs::{self, FileTimes, Metadata, OpenOptions};
use std::mem::{size_of, size_of_val, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileExt, FileTimesExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::SystemTime;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetErrorMode};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::*;
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::*;

/// Criar links exige privilégio no Windows, então eles só aparecem no relatório.
pub(crate) const COPIES_LINKS: bool = false;

pub(crate) fn symlink(_: &Path, _: &Path) -> io::Result<()> {
    Err(ErrorKind::Unsupported.into())
}

/// Caminho para as chamadas diretas ao Windows. Perto do limite de 260 caracteres, usa o prefixo
/// `\\?\`. A biblioteca padrão já faz o mesmo nas chamadas dela.
fn wide(path: &Path) -> Vec<u16> {
    let w: Vec<u16> = path.as_os_str().encode_wide().collect();
    let text = path.as_os_str().to_string_lossy();
    let prefix = if w.len() < 240 || text.starts_with(r"\\?\") {
        ""
    } else if text.starts_with(r"\\") {
        r"\\?\UNC"
    } else {
        r"\\?\"
    };
    // \\servidor\pasta vira \\?\UNC\servidor\pasta: sai uma das duas barras.
    let skip = usize::from(prefix.ends_with("UNC"));
    prefix.encode_utf16().chain(w[skip..].iter().copied()).chain([0]).collect()
}
fn check(ok: i32) -> io::Result<()> {
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

// ---------------------------------------------------------------- datas e atributos

const KEPT: u32 = FILE_ATTRIBUTE_READONLY
    | FILE_ATTRIBUTE_HIDDEN
    | FILE_ATTRIBUTE_SYSTEM
    | FILE_ATTRIBUTE_ARCHIVE
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;

/// O que acompanha o conteúdo de um arquivo ou pasta.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attrs {
    pub modified: SystemTime,
    accessed: SystemTime,
    created: SystemTime,
    attributes: u32,
}
impl Attrs {
    pub fn of(m: &Metadata) -> Attrs {
        let modified = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        Attrs {
            modified,
            accessed: m.accessed().unwrap_or(modified),
            created: m.created().unwrap_or(modified),
            attributes: m.file_attributes() & KEPT,
        }
    }
    /// Distingue arquivos de mesmo conteúdo que não podem ser vinculados entre si.
    pub fn link_class(&self) -> u32 {
        self.attributes & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
    }
    pub fn apply_times(&self, file: &File) -> io::Result<()> {
        file.set_times(
            FileTimes::new()
                .set_modified(self.modified)
                .set_accessed(self.accessed)
                .set_created(self.created),
        )
    }
    pub fn apply_mode(&self, path: &Path) {
        let _ = set_attributes(path, self.attributes);
    }
    pub fn apply_dir(&self, path: &Path) {
        let open = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path);
        if let Ok(d) = open {
            let _ = self.apply_times(&d);
        }
        self.apply_mode(path);
    }
}
fn set_attributes(path: &Path, attributes: u32) -> io::Result<()> {
    let a = if attributes == 0 { FILE_ATTRIBUTE_NORMAL } else { attributes };
    // SAFETY: caminho terminado em zero.
    check(unsafe { SetFileAttributesW(wide(path).as_ptr(), a) })
}

/// Copia os fluxos extras do NTFS, como a marca "baixado da internet". `false` se algum se perdeu.
pub(crate) fn copy_streams(src: &File, from: &Path, to: &Path) -> bool {
    // u64 garante o alinhamento que FILE_STREAM_INFO exige.
    let mut buf = vec![0u64; 8192];
    // SAFETY: o tamanho informado é o do buffer.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            src.as_raw_handle(),
            FileStreamInfo,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf[..]) as u32,
        )
    };
    if ok == 0 {
        return true; // o disco não tem fluxos (FAT, rede)
    }
    let mut all = true;
    let mut p = buf.as_ptr().cast::<u8>();
    loop {
        // SAFETY: o Windows monta a lista dentro do buffer; NextEntryOffset leva à próxima entrada
        // e zero marca a última. O nome vem logo depois da estrutura, com o tamanho em bytes.
        let (name, next) = unsafe {
            let info = &*p.cast::<FILE_STREAM_INFO>();
            let name = (&raw const (*p.cast::<FILE_STREAM_INFO>()).StreamName).cast::<u16>();
            (std::slice::from_raw_parts(name, info.StreamNameLength as usize / 2), info.NextEntryOffset)
        };
        let name = std::ffi::OsString::from_wide(name);
        if !name.is_empty() && name != "::$DATA" {
            let stream = |base: &Path| -> PathBuf {
                let mut s = base.as_os_str().to_os_string();
                s.push(&name);
                s.into()
            };
            let copied = File::open(stream(from)).and_then(|mut a| {
                let mut b = File::create(stream(to))?;
                io::copy(&mut a, &mut b)
            });
            all &= copied.is_ok();
        }
        if next == 0 {
            return all;
        }
        // SAFETY: ver acima.
        p = unsafe { p.add(next as usize) };
    }
}

// ---------------------------------------------------------------- arquivos

const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

pub(crate) fn open_read(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(SHARE).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(path)
}
pub(crate) fn create_new(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(SHARE) // com DELETE, o temporário pode ser renomeado ainda aberto
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
}
pub(crate) fn create_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}
/// A leitura sem cache de [`open_verify`] já obriga o Windows a gravar o que estiver pendente.
pub(crate) fn flush_for_verify(_: &File) -> io::Result<()> {
    Ok(())
}
/// Abre sem o cache do Windows, para ler o disco de verdade. Exige buffer, posição e tamanho
/// múltiplos do setor.
pub(crate) fn open_verify(path: &Path) -> io::Result<File> {
    open_uncached(path).or_else(|_| open_read(path))
}
pub(crate) fn open_uncached(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(SHARE).custom_flags(FILE_FLAG_NO_BUFFERING).open(path)
}
/// O conteúdo está mesmo no disco? Tocar em um arquivo que só existe na nuvem o baixaria, e
/// trechos vazios ou comprimidos dariam uma velocidade falsa.
pub(crate) fn is_local(m: &Metadata) -> bool {
    const CLOUD: u32 =
        FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    const PARTIAL: u32 = FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED;
    let a = m.file_attributes();
    a & CLOUD == 0 && (m.is_dir() || a & PARTIAL == 0)
}
/// Outros volumes só aparecem dentro de uma pasta como links, que a busca já não segue.
pub(crate) fn volume_of(_: &Metadata) -> u64 {
    0
}
/// Outra abertura do mesmo arquivo. O Windows faz uma operação por vez em cada abertura, então
/// ler em paralelo exige uma por thread.
pub(crate) fn reopen(file: &File) -> Option<File> {
    // SAFETY: o handle pertence a `file`, que está vivo.
    let h = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, SHARE, FILE_FLAG_SEQUENTIAL_SCAN) };
    // SAFETY: handle novo e válido, que passa a pertencer ao File.
    (h != INVALID_HANDLE_VALUE && !h.is_null()).then(|| unsafe { File::from_raw_handle(h) })
}
pub(crate) fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(buf, offset)
}
pub(crate) fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    file.seek_write(buf, offset)
}
/// Reserva o espaço de uma vez, para o arquivo ficar contíguo e a falta de espaço aparecer cedo.
pub(crate) fn reserve(file: &File, size: u64) -> io::Result<()> {
    let info = FILE_ALLOCATION_INFO { AllocationSize: size as i64 };
    // SAFETY: estrutura e tamanho combinam com FileAllocationInfo.
    let r = check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileAllocationInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    });
    match r {
        Err(e) if e.kind() == ErrorKind::StorageFull => Err(e),
        _ => Ok(()),
    }
}

/// Renomeia sem nunca substituir: se `to` existir, devolve `AlreadyExists`.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    rename(from, to, 0)
}
pub(crate) fn rename_replace(from: &Path, to: &Path) -> io::Result<()> {
    clear_readonly(to);
    rename(from, to, MOVEFILE_REPLACE_EXISTING)
}
/// O antivírus, a indexação ou outra thread mexendo em um vínculo do mesmo arquivo podem segurá-lo
/// por um instante. Insiste por cerca de 0,3 s antes de desistir.
fn rename(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    let (from, to) = (wide(from), wide(to));
    for wait in [10, 20, 40, 80, 160] {
        // SAFETY: caminhos terminados em zero.
        match check(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) }) {
            Err(e)
                if [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION]
                    .map(|c| Some(c as i32))
                    .contains(&e.raw_os_error()) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(wait));
            }
            r => return r,
        }
    }
    // SAFETY: como acima.
    check(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) })
}

/// O Windows recusa apagar ou substituir o que está marcado como somente leitura.
fn clear_readonly(path: &Path) {
    if let Ok(m) = path.symlink_metadata() {
        let a = m.file_attributes();
        if a & FILE_ATTRIBUTE_READONLY != 0 {
            let _ = set_attributes(path, a & KEPT & !FILE_ATTRIBUTE_READONLY);
        }
    }
}
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    clear_readonly(path);
    fs::remove_file(path)
}
/// Apaga um arquivo ou um link. Links para pasta saem com `remove_dir`, sem tocar no alvo.
pub(crate) fn remove_entry(path: &Path, meta: &Metadata) -> io::Result<()> {
    if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 { remove_dir(path) } else { remove_file(path) }
}
pub(crate) fn remove_dir(path: &Path) -> io::Result<()> {
    clear_readonly(path);
    fs::remove_dir(path)
}

pub(crate) fn is_disconnected(e: &io::Error) -> bool {
    const GONE: &[u32] = &[
        ERROR_NOT_READY,
        ERROR_BAD_NETPATH,
        ERROR_DEV_NOT_EXIST,
        ERROR_UNEXP_NET_ERR,
        ERROR_NETNAME_DELETED,
        ERROR_NO_SUCH_DEVICE,
        ERROR_DEVICE_NOT_CONNECTED,
        ERROR_NETWORK_UNREACHABLE,
    ];
    e.raw_os_error().is_some_and(|c| GONE.contains(&(c as u32)))
}

// ---------------------------------------------------------------- discos

/// Abre só para consultar, sem pedir acesso ao conteúdo.
fn open_query(path: &Path) -> io::Result<File> {
    OpenOptions::new().access_mode(0).share_mode(SHARE).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)
}
pub(crate) fn file_id(path: &Path) -> io::Result<FileId> {
    let f = open_query(path)?;
    // SAFETY: só inteiros, então zerado é válido.
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    // SAFETY: handle vivo e estrutura do tamanho certo.
    check(unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) })?;
    Ok(FileId {
        volume: i.dwVolumeSerialNumber.into(),
        file: u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow),
    })
}
/// Espaço que o usuário atual pode ocupar.
pub fn free_space(path: &Path) -> Option<u64> {
    let mut free = 0;
    // SAFETY: caminho terminado em zero; os outros ponteiros podem ser nulos.
    let ok = unsafe { GetDiskFreeSpaceExW(wide(path).as_ptr(), &mut free, null_mut(), null_mut()) };
    (ok != 0).then_some(free)
}

/// Pergunta ao driver. Nada disso exige administrador.
fn ioctl<I, O>(disk: &File, code: u32, input: Option<&I>) -> Option<O> {
    // SAFETY: usada só com estruturas de inteiros, para as quais zerado é válido.
    let mut out: O = unsafe { zeroed() };
    let mut n = 0;
    // SAFETY: ponteiros e tamanhos vêm das próprias estruturas.
    let ok = unsafe {
        DeviceIoControl(
            disk.as_raw_handle(),
            code,
            input.map_or(null(), |i| (&raw const *i).cast()),
            input.map_or(0, |_| size_of::<I>() as u32),
            (&raw mut out).cast(),
            size_of::<O>() as u32,
            &mut n,
            null_mut(),
        )
    };
    (ok != 0 && n > 0).then_some(out)
}
/// Letras dos discos locais.
pub(crate) fn volumes() -> Vec<PathBuf> {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: sem ponteiros. Evita a janela "insira um disco" em leitores de cartão vazios.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
    // SAFETY: sem argumentos.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", char::from(b'A' + i))))
        .filter(|p| {
            // SAFETY: caminho terminado em zero.
            let kind = unsafe { GetDriveTypeW(wide(p).as_ptr()) };
            [DRIVE_REMOVABLE, DRIVE_FIXED].contains(&kind) && free_space(p).is_some()
        })
        .collect()
}
pub fn disk_info(path: &Path) -> DiskInfo {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_REMOTE: u32 = 4;
    let mut info = DiskInfo::new(Disk::Ssd, None);
    let mut root = [0u16; 1024];
    // SAFETY: tamanho em caracteres, igual ao do vetor.
    if unsafe { GetVolumePathNameW(wide(path).as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return info;
    }
    // SAFETY: a chamada anterior terminou o texto em zero.
    match unsafe { GetDriveTypeW(root.as_ptr()) } {
        DRIVE_REMOTE => return DiskInfo::new(Disk::Net, None),
        DRIVE_REMOVABLE => info.kind = Disk::Usb,
        _ => {}
    }
    let mut guid = [0u16; 64];
    // SAFETY: como acima.
    if unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32) } == 0
    {
        return info;
    }
    let end = guid.iter().position(|c| *c == 0).unwrap_or(guid.len());
    // Sem a barra final, o nome abre o volume em vez da pasta raiz.
    let volume =
        std::ffi::OsString::from_wide(guid[..end].strip_suffix(&[b'\\' as u16]).unwrap_or(&guid[..end]));
    let Ok(disk) = OpenOptions::new().access_mode(0).share_mode(SHARE).open(volume) else { return info };
    if let Some(n) = ioctl::<(), STORAGE_DEVICE_NUMBER>(&disk, IOCTL_STORAGE_GET_DEVICE_NUMBER, None) {
        info.device = Some(format!("disco {}", n.DeviceNumber));
    }
    // SAFETY: só inteiros.
    let mut query: STORAGE_PROPERTY_QUERY = unsafe { zeroed() };
    query.PropertyId = StorageDeviceProperty;
    // Os textos vêm depois da estrutura, no mesmo bloco. u64 garante o alinhamento.
    type Block = [u64; 128];
    if let Some(block) = ioctl::<_, Block>(&disk, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query)) {
        // SAFETY: o bloco é maior que a estrutura, está alinhado e o que faltou ficou zerado.
        let d = unsafe { &*block.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
        if d.BusType == BusTypeUsb {
            info.kind = Disk::Usb;
        }
        let bytes: Vec<u8> = block.iter().flat_map(|w| w.to_ne_bytes()).collect();
        // Posição zero quer dizer que o disco não informou.
        let text = |offset: u32| {
            let rest = bytes.get(offset as usize..).filter(|_| offset > 0).unwrap_or_default();
            let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end]).trim().to_string()
        };
        let model = format!("{} {}", text(d.VendorIdOffset), text(d.ProductIdOffset)).trim().to_string();
        let end = root.iter().position(|c| *c == 0).unwrap_or(root.len());
        let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..end]));
        // Pendrives baratos não têm número de série: vale o do volume.
        let serial = Some(text(d.SerialNumberOffset))
            .filter(|s| !s.is_empty())
            .or_else(|| file_id(&root).ok().map(|i| format!("volume {:x}", i.volume)));
        let model = if model.is_empty() { "Disco sem nome".into() } else { model };
        info.identity = serial.map(|s| Identity::new(&model, &s, root));
    }
    // A "penalidade de busca" é o que separa HD de SSD.
    query.PropertyId = StorageDeviceSeekPenaltyProperty;
    // O campo booleano é lido como byte, para não depender do valor que o driver escreveu.
    #[repr(C)]
    struct SeekPenalty {
        version: u32,
        size: u32,
        incurs: u8,
    }
    const _: () = assert!(size_of::<SeekPenalty>() == size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>());
    if let Some(d) = ioctl::<_, SeekPenalty>(&disk, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query))
        && d.incurs != 0
    {
        info.kind = Disk::Hdd;
    }
    info
}

// ---------------------------------------------------------------- máquina

pub(crate) fn memory() -> Option<Memory> {
    // SAFETY: só inteiros.
    let mut m: MEMORYSTATUSEX = unsafe { zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: dwLength preenchido, como a função exige.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0)
        .then_some(Memory { available: m.ullAvailPhys, total: m.ullTotalPhys })
}
pub(crate) fn cpu_times() -> Option<CpuTimes> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: três ponteiros válidos.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    // O tempo de kernel já inclui o ocioso.
    Some(CpuTimes { idle: t(idle), total: t(kernel) + t(user) })
}
/// As threads de cópia cedem a vez aos outros programas. No perfil Leve, também no disco.
pub(crate) fn lower_priority(profile: Profile) {
    let p =
        if profile == Profile::Light { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_PRIORITY_BELOW_NORMAL };
    // SAFETY: o pseudo-handle da thread atual é sempre válido.
    unsafe { SetThreadPriority(GetCurrentThread(), p) };
}
/// Enquanto existir, o PC não dorme. Vale para a thread que o criou.
pub(crate) struct KeepAwake;
impl KeepAwake {
    pub fn new() -> KeepAwake {
        // SAFETY: sem ponteiros.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        KeepAwake
    }
}
impl Drop for KeepAwake {
    fn drop(&mut self) {
        // SAFETY: sem ponteiros.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Faz Ctrl+C marcar [`interrupted`] em vez de encerrar na hora, para dar tempo de limpar.
pub fn catch_interrupt() {
    unsafe extern "system" fn handler(_: u32) -> i32 {
        // Segundo Ctrl+C: devolve 0 e o Windows encerra.
        i32::from(!INTERRUPTED.swap(true, Relaxed))
    }
    // SAFETY: o tratador só mexe em um átomo.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

/// Lê uma linha do teclado sem mostrar o que é digitado. Fora de um terminal, só lê a linha.
pub fn read_hidden_line() -> io::Result<String> {
    // SAFETY: handle do próprio processo e ponteiro válido.
    let (input, old) = unsafe {
        let h = GetStdHandle(STD_INPUT_HANDLE);
        let mut mode = 0;
        (h, (GetConsoleMode(h, &mut mode) != 0).then_some(mode))
    };
    if let Some(m) = old {
        // SAFETY: como acima.
        unsafe { SetConsoleMode(input, m & !ENABLE_ECHO_INPUT) };
    }
    let mut line = String::new();
    let read = io::stdin().read_line(&mut line);
    if let Some(m) = old {
        // SAFETY: devolve o que estava antes.
        unsafe { SetConsoleMode(input, m) };
    }
    read.map(|_| line.trim_end_matches(['\r', '\n']).into())
}

//! Instantâneos do Windows (Volume Shadow Copy), para ler arquivos que outro programa abriu.
//!
//! Tirar um instantâneo exige administrador, mas ler dele não: valem as permissões de cada arquivo.
//! Por isso a cópia continua com os direitos de sempre, e só um auxiliar pede a elevação. Ele é
//! este mesmo programa, chamado com [`HELPER`], e faz só três coisas:
//!
//! 1. tira o instantâneo do volume pedido e publica o nome dele em um bloco de memória;
//! 2. espera quem pediu soltar um mutex, o que também acontece se aquele processo morrer;
//! 3. exclui o instantâneo que tirou.

use super::windows::{local_root, wide};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::*;
use windows::core::{BSTR, PCWSTR, w};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NO_CONSOLE, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};

/// Primeiro argumento que transforma o programa no auxiliar.
const HELPER: &str = "--shadow-helper";
const SIZE: usize = 1024;
const READY: u32 = 1;
const FAILED: u32 = 2;
/// Tirar um instantâneo leva segundos, mas um disco ocupado pode levar bem mais.
const LIMIT: Duration = Duration::from_secs(180);
const MOMENT: Duration = Duration::from_millis(50);

/// Um instantâneo de um volume. Some quando este valor é descartado.
pub(crate) struct Shadow {
    root: PathBuf,
    device: OsString,
    /// Descartar o canal encerra a thread que segura o mutex.
    _keep: mpsc::Sender<()>,
}
impl Shadow {
    /// Pede o instantâneo do volume `root`. Pode abrir a pergunta de administrador do Windows, que
    /// espera a pessoa responder; `cancelled` interrompe a espera.
    pub fn create(root: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Shadow> {
        let (keep, hold) = mpsc::channel::<()>();
        let (answer, result) = mpsc::channel();
        let target = root.to_path_buf();
        // O mutex pertence à thread que o criou, então uma fica só para isso.
        std::thread::spawn(move || {
            let request = match Request::start(&target) {
                Ok(r) => r,
                Err(e) => return drop(answer.send(Err(e))),
            };
            let device = request.wait();
            let ok = device.is_ok();
            // Se ninguém mais espera a resposta, sair daqui já solta o mutex.
            if answer.send(device).is_ok() && ok {
                let _ = hold.recv();
            }
        });
        loop {
            match result.recv_timeout(MOMENT) {
                Ok(device) => return Ok(Shadow { root: root.into(), device: device?, _keep: keep }),
                Err(mpsc::RecvTimeoutError::Timeout) if !cancelled() => {}
                Err(_) => return Err(ErrorKind::Interrupted.into()),
            }
        }
    }
    /// Onde `original` está dentro do instantâneo.
    pub fn path(&self, original: &Path) -> Option<PathBuf> {
        let rest = original.strip_prefix(&self.root).ok()?;
        let mut p = self.device.clone();
        p.push("\\");
        p.push(rest);
        Some(p.into())
    }
}

fn check(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(io::Error::last_os_error()) }
}
fn text(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn owned(h: HANDLE) -> io::Result<OwnedHandle> {
    check(!h.is_null())?;
    // SAFETY: handle válido recém-aberto, que passa a ter um dono só.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

/// Memória compartilhada: estado, tamanho do texto e o texto.
struct Board {
    view: *mut u32,
    _map: OwnedHandle,
}
impl Board {
    fn open(map: OwnedHandle) -> io::Result<Board> {
        // SAFETY: mapeia o bloco inteiro, que tem SIZE bytes.
        let view = unsafe { MapViewOfFile(map.as_raw_handle(), FILE_MAP_ALL_ACCESS, 0, 0, SIZE) };
        check(!view.Value.is_null())?;
        Ok(Board { view: view.Value.cast(), _map: map })
    }
    fn state(&self) -> &AtomicU32 {
        // SAFETY: o bloco é alinhado, vive tanto quanto `self`, e o estado só é usado como átomo.
        unsafe { AtomicU32::from_ptr(self.view) }
    }
    fn publish(&self, state: u32, message: &str) {
        let message: Vec<u16> = message.encode_utf16().take((SIZE - 8) / 2).collect();
        // SAFETY: cabe no bloco, e o outro lado só lê depois que o estado muda.
        unsafe {
            self.view.add(1).write(message.len() as u32);
            self.view.add(2).cast::<u16>().copy_from_nonoverlapping(message.as_ptr(), message.len());
        }
        self.state().store(state, Ordering::Release);
    }
    fn message(&self) -> OsString {
        // SAFETY: o tamanho é limitado ao bloco, qualquer que seja o valor escrito nele.
        unsafe {
            let n = (self.view.add(1).read() as usize).min((SIZE - 8) / 2);
            OsString::from_wide(std::slice::from_raw_parts(self.view.add(2).cast::<u16>(), n))
        }
    }
}
impl Drop for Board {
    fn drop(&mut self) {
        // SAFETY: endereço devolvido por MapViewOfFile.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast() }) };
    }
}

/// O lado de quem pede.
struct Request {
    board: Board,
    helper: OwnedHandle,
    /// Enquanto esta thread o segurar, o instantâneo fica.
    mutex: OwnedHandle,
}
impl Request {
    fn start(root: &Path) -> io::Result<Request> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let clock = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.subsec_nanos());
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("becopy-shadow-{}-{clock}-{count}", std::process::id());
        // Quem elevar pode ser outra conta: além do dono, administradores também têm acesso.
        let mut access = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 0,
        };
        // SAFETY: textos terminados em zero e estruturas válidas. O descritor é liberado depois de
        // usado pelos dois objetos.
        let (mutex, map) = unsafe {
            let rules = text("D:(A;;GA;;;OW)(A;;GA;;;BA)(A;;GA;;;SY)");
            check(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    rules.as_ptr(),
                    1,
                    &mut access.lpSecurityDescriptor,
                    null_mut(),
                ) != 0,
            )?;
            let mutex = CreateMutexW(&access, 1, text(&format!("Local\\{name}-hold")).as_ptr());
            let map = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &access,
                PAGE_READWRITE,
                0,
                SIZE as u32,
                text(&format!("Local\\{name}")).as_ptr(),
            );
            LocalFree(access.lpSecurityDescriptor);
            (owned(mutex)?, owned(map)?)
        };
        let board = Board::open(map)?;
        let helper = launch(&[HELPER.into(), name.into(), root.as_os_str().into()])?;
        Ok(Request { board, helper, mutex })
    }
    /// Nome do aparelho do instantâneo.
    fn wait(&self) -> io::Result<OsString> {
        let start = Instant::now();
        loop {
            // SAFETY: handle vivo.
            let ended =
                unsafe { WaitForSingleObject(self.helper.as_raw_handle(), MOMENT.as_millis() as u32) } == 0;
            match self.board.state().load(Ordering::Acquire) {
                READY => return Ok(self.board.message()),
                FAILED => return Err(io::Error::other(self.board.message().to_string_lossy().into_owned())),
                _ if ended => return Err(io::Error::other("o auxiliar terminou sem responder")),
                _ if start.elapsed() > LIMIT => return Err(ErrorKind::TimedOut.into()),
                _ => {}
            }
        }
    }
}
impl Drop for Request {
    fn drop(&mut self) {
        // SAFETY: esta é a thread que criou o mutex.
        unsafe { ReleaseMutex(self.mutex.as_raw_handle()) };
    }
}

fn elevated() -> bool {
    let mut token = null_mut();
    let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut n = 0;
    // SAFETY: ponteiros válidos, tamanho da própria estrutura, e o token é fechado.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let ok = GetTokenInformation(token, TokenElevation, (&raw mut info).cast(), size, &mut n);
        CloseHandle(token);
        ok != 0 && info.TokenIsElevated != 0
    }
}
/// Abre este mesmo programa com direitos de administrador. Se a pessoa recusar, devolve erro.
fn launch(args: &[OsString]) -> io::Result<OwnedHandle> {
    let exe = std::env::current_exe()?;
    if elevated() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut c = Command::new(exe);
        c.args(args).creation_flags(CREATE_NO_WINDOW);
        return c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(Into::into);
    }
    let line: Vec<String> = args.iter().map(|a| quote(&a.to_string_lossy())).collect();
    let (verb, file, line) = (text("runas"), wide(&exe), text(&line.join(" ")));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_NO_CONSOLE,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: line.as_ptr(),
        nShow: 0,
        ..Default::default()
    };
    // SAFETY: textos terminados em zero, vivos durante a chamada. O COM é desta thread.
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let done = check(ShellExecuteExW(&mut info) != 0);
        if com.is_ok() {
            CoUninitialize();
        }
        if let Err(e) = done {
            let refused = e.raw_os_error() == Some(ERROR_CANCELLED as i32);
            let why = "a permissão de administrador não foi dada";
            return Err(if refused { io::Error::other(why) } else { e });
        }
    }
    owned(info.hProcess)
}
/// Aspas pela regra do Windows: as barras antes de uma aspa contam em dobro.
fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        if c == '"' {
            out.push_str(&"\\".repeat(slashes + 1));
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
        out.push(c);
    }
    out + &"\\".repeat(slashes) + "\""
}

// ---------------------------------------------------------------- o auxiliar

/// Se o programa foi aberto como auxiliar, faz o trabalho e devolve `true`: é só sair. Deve ser a
/// primeira coisa do `main`.
pub fn run_helper() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != HELPER) {
        return false;
    }
    if let (Some(name), Some(root)) = (args.next(), args.next()) {
        let _ = help(&name.to_string_lossy(), Path::new(&root));
    }
    true
}
fn help(name: &str, root: &Path) -> io::Result<()> {
    let (mutex, map) = {
        let (hold, board) = (text(&format!("Local\\{name}-hold")), text(&format!("Local\\{name}")));
        // SAFETY: textos terminados em zero.
        unsafe {
            (
                owned(OpenMutexW(SYNCHRONIZE, 0, hold.as_ptr()))?,
                owned(OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, board.as_ptr()))?,
            )
        }
    };
    let board = Board::open(map)?;
    // Só a raiz de um volume local. O caminho vem de um processo sem privilégios.
    let volume = local_root(root).filter(|r| r == root);
    let created = match volume {
        Some(v) => Wmi::connect().and_then(|w| w.create(&v).map(|s| (w, s))).map_err(|e| e.message()),
        None => Err("este disco não permite".into()),
    };
    match created {
        Ok((wmi, (id, device))) => {
            board.publish(READY, &device);
            // SAFETY: handle vivo. Volta quando o outro lado solta o mutex ou deixa de existir.
            unsafe { WaitForSingleObject(mutex.as_raw_handle(), INFINITE) };
            wmi.delete(&id).map_err(|e| io::Error::other(e.message()))
        }
        Err(e) => {
            board.publish(FAILED, &e);
            Ok(())
        }
    }
}

/// O serviço que tira instantâneos em qualquer edição do Windows.
struct Wmi(IWbemServices);
impl Wmi {
    fn connect() -> windows::core::Result<Wmi> {
        // SAFETY: COM iniciado nesta thread, que é a única do auxiliar.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            )?;
            let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
            let none = BSTR::new();
            let services =
                locator.ConnectServer(&BSTR::from("ROOT\\CIMV2"), &none, &none, &none, 0, &none, None)?;
            Ok(Wmi(services))
        }
    }
    /// Identificador e aparelho do instantâneo novo.
    fn create(&self, root: &Path) -> windows::core::Result<(String, String)> {
        let class = BSTR::from("Win32_ShadowCopy");
        // SAFETY: objetos COM desta thread; os textos vivem durante cada chamada.
        unsafe {
            let object = self.get(&class)?;
            let mut input = None;
            object.GetMethod(w!("Create"), 0, &mut input, std::ptr::null_mut())?;
            let params = input.ok_or_else(windows::core::Error::empty)?.SpawnInstance(0)?;
            let root = BSTR::from_wide(&root.as_os_str().encode_wide().collect::<Vec<_>>());
            params.Put(w!("Volume"), 0, &VARIANT::from(root), 0)?;
            params.Put(w!("Context"), 0, &VARIANT::from(BSTR::from("ClientAccessible")), 0)?;
            let mut out = None;
            self.0.ExecMethod(
                &class,
                &BSTR::from("Create"),
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                &params,
                Some(&mut out),
                None,
            )?;
            let out = out.ok_or_else(windows::core::Error::empty)?;
            let code = i32::try_from(&value(&out, w!("ReturnValue"))?)?;
            if code != 0 {
                let why = format!("o Windows não conseguiu tirar o instantâneo do disco (código {code})");
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, why));
            }
            let id = string(&value(&out, w!("ShadowID"))?)?;
            let device = self
                .get(&BSTR::from(instance(&id)))
                .and_then(|made| string(&value(&made, w!("DeviceObject"))?));
            match device {
                Ok(d) => Ok((id, d)),
                Err(e) => {
                    let _ = self.delete(&id);
                    Err(e)
                }
            }
        }
    }
    fn get(&self, path: &BSTR) -> windows::core::Result<IWbemClassObject> {
        let mut object = None;
        // SAFETY: como em `create`.
        unsafe { self.0.GetObject(path, WBEM_FLAG_RETURN_WBEM_COMPLETE, None, Some(&mut object), None)? };
        object.ok_or_else(windows::core::Error::empty)
    }
    fn delete(&self, id: &str) -> windows::core::Result<()> {
        // SAFETY: como em `create`.
        unsafe {
            self.0.DeleteInstance(&BSTR::from(instance(id)), WBEM_FLAG_RETURN_WBEM_COMPLETE, None, None)
        }
    }
}
fn string(v: &VARIANT) -> windows::core::Result<String> {
    BSTR::try_from(v).map(|b| String::from_utf16_lossy(&b))
}
fn instance(id: &str) -> String {
    format!("Win32_ShadowCopy.ID=\"{id}\"")
}
fn value(object: &IWbemClassObject, name: PCWSTR) -> windows::core::Result<VARIANT> {
    let mut v = VARIANT::default();
    // SAFETY: nome terminado em zero e destino válido.
    unsafe { object.Get(name, 0, &mut v, None, None)? };
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths_that_end_in_a_slash() {
        assert_eq!(quote(r"C:\"), r#""C:\\""#);
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
    }
}

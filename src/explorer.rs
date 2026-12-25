//! Ligação com o Explorer do Windows: registro da extensão e pedidos que ela manda.
//!
//! A extensão é a DLL do pacote `becopy-explorer`. Tudo fica nas chaves do usuário atual, sem
//! administrador. O Explorer mantém a DLL aberta, então ele carrega uma cópia em
//! `%LOCALAPPDATA%\becopy\explorer`: a pasta do programa continua livre para atualizar ou apagar.

use crate::disks::user_dir;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

/// Identificador COM da extensão. O mesmo valor está em `explorer/src/lib.rs`, como número.
pub const CLSID: &str = "{5C0B6A1E-8F43-4D27-9B1C-6E2A70D3F958}";
/// Nome da DLL ao lado do programa.
pub const LIBRARY: &str = "becopy_explorer.dll";
const CLASSES: &str = r"Software\Classes";
/// Onde o Explorer procura extensões. O "zz" põe o BeCopy por último ao colar e arrastar: entre
/// várias extensões, vale a última que escolhe o item padrão.
const HOOKS: [&str; 4] = [
    r"Directory\shellex\DragDropHandlers\zz-becopy",
    r"Drive\shellex\DragDropHandlers\zz-becopy",
    r"Folder\shellex\DragDropHandlers\zz-becopy",
    r"AllFilesystemObjects\shellex\ContextMenuHandlers\becopy",
];

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn check(code: u32) -> io::Result<()> {
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}
/// Lê um texto. `name` vazio é o valor padrão da chave.
fn read(key: &str, name: &str) -> Option<OsString> {
    let (key, name) = (wide(key), wide(name));
    let mut text = vec![0u16; 2048];
    let mut size = (text.len() * 2) as u32;
    // SAFETY: textos terminados em zero e o tamanho do buffer em bytes.
    let code = unsafe {
        let data = text.as_mut_ptr().cast();
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            data,
            &mut size,
        )
    };
    let text = text.split(|c| *c == 0).next()?;
    (code == ERROR_SUCCESS).then(|| OsString::from_wide(text))
}
fn write(key: &str, name: &str, value: impl AsRef<OsStr>) -> io::Result<()> {
    let (key, name, value) = (wide(key), wide(name), wide(value));
    let size = (value.len() * 2) as u32;
    // SAFETY: textos terminados em zero, com o tamanho em bytes.
    check(unsafe {
        let data = value.as_ptr().cast();
        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data, size)
    })
}
/// Apaga uma chave e as que ficaram vazias acima dela por nossa causa.
fn remove(key: &str) {
    // SAFETY: texto terminado em zero.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) };
    let mut key = key;
    while let Some((parent, _)) = key.rsplit_once('\\') {
        key = parent;
        if key.len() <= CLASSES.len() || !is_empty(key) {
            return;
        }
        // SAFETY: texto terminado em zero.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(key).as_ptr()) };
    }
}
fn is_empty(key: &str) -> bool {
    let (mut h, mut keys, mut values) = (null_mut(), 1, 1);
    // SAFETY: ponteiros válidos; o que não interessa vai nulo.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(key).as_ptr(), 0, KEY_READ, &mut h) != ERROR_SUCCESS {
            return false;
        }
        let (text, n) = (null_mut(), null_mut());
        RegQueryInfoKeyW(h, text, n, null(), &mut keys, n, n, &mut values, n, n, null_mut(), null_mut());
        RegCloseKey(h);
    }
    keys == 0 && values == 0
}
fn class_key() -> String {
    format!(r"{CLASSES}\CLSID\{CLSID}")
}
fn server_key() -> String {
    format!(r"{}\InprocServer32", class_key())
}
/// Avisa o Explorer que as extensões mudaram.
fn announce() {
    // SAFETY: este aviso não leva dados.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as _, SHCNF_IDLIST, null(), null()) };
}

/// O programa que a extensão chama, se ela está registrada.
pub fn program() -> Option<PathBuf> {
    read(&class_key(), "Program").map(PathBuf::from)
}
/// A DLL que o Explorer carrega, se a extensão está registrada.
pub fn library() -> Option<PathBuf> {
    read(&server_key(), "").map(PathBuf::from)
}
/// Registra a extensão que está ao lado deste programa. Repetir só atualiza o que mudou.
pub fn register() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let original = std::fs::read(exe.with_file_name(LIBRARY))?;
    let dir = user_dir().ok_or(io::ErrorKind::NotFound)?.join("explorer");
    std::fs::create_dir_all(&dir)?;
    // O nome muda com o conteúdo: um caminho novo faz o Explorer carregar a versão nova.
    let copy = dir.join(format!("becopy-{:016x}.dll", xxhash_rust::xxh3::xxh3_64(&original)));
    if std::fs::read(&copy).ok().as_ref() != Some(&original) {
        std::fs::write(&copy, original)?;
    }
    if program().as_ref() == Some(&exe) && library().as_ref() == Some(&copy) {
        return Ok(());
    }
    let server = server_key();
    write(&class_key(), "", "BeCopy")?;
    write(&class_key(), "Program", &exe)?;
    write(&server, "", &copy)?;
    write(&server, "ThreadingModel", "Apartment")?;
    for h in HOOKS {
        write(&format!(r"{CLASSES}\{h}"), "", CLSID)?;
    }
    clear(&dir, Some(&copy));
    announce();
    Ok(())
}
/// Desfaz [`register`] por completo. O Explorer volta a copiar sozinho.
pub fn unregister() {
    if library().is_none() && program().is_none() {
        return;
    }
    for h in HOOKS {
        remove(&format!(r"{CLASSES}\{h}"));
    }
    remove(&class_key());
    if let Some(d) = user_dir() {
        clear(&d.join("explorer"), None);
    }
    announce();
}
/// Apaga as DLLs antigas. As que o Explorer ainda tem abertas ficam para a próxima vez.
fn clear(dir: &Path, keep: Option<&Path>) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with("becopy-") && name.ends_with(".dll") && keep != Some(&f.path()) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// Monta um pedido: uma letra e os caminhos, separados por zero. Um caminho nunca contém zero.
pub fn encode<'a>(letter: u8, paths: impl IntoIterator<Item = &'a Path>) -> Vec<u16> {
    let mut all = vec![u16::from(letter)];
    for p in paths {
        all.push(0);
        all.extend(p.as_os_str().encode_wide());
    }
    all
}
/// Desfaz [`encode`].
pub fn decode(text: &[u16]) -> Option<(u8, Vec<PathBuf>)> {
    let mut parts = text.split(|c| *c == 0);
    let letter = u8::try_from(*parts.next()?.first()?).ok()?;
    Some((letter, parts.map(|p| OsString::from_wide(p).into()).collect()))
}
/// Grava um pedido em um arquivo: a linha de comando não comporta milhares de nomes.
pub fn save_request(request: &[u16]) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = user_dir().ok_or(io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(&dir)?;
    let time = std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_millis());
    let name = format!("request-{}-{time}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Relaxed));
    let path = dir.join(name);
    let bytes: Vec<u8> = request.iter().flat_map(|c| c.to_le_bytes()).collect();
    std::fs::write(&path, bytes)?;
    Ok(path)
}
/// Lê e apaga um pedido gravado por [`save_request`].
pub fn take_request(path: &Path) -> io::Result<Vec<u16>> {
    let bytes = std::fs::read(path)?;
    let _ = std::fs::remove_file(path);
    Ok(bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b)).collect())
}

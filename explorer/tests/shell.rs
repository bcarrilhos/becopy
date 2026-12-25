//! A extensão registrada de verdade, chamada como o Explorer chama. Só no Windows.
//!
//! Mexe no registro e na área de transferência do usuário, então só roda quando pedida, depois de
//! `cargo build --release`:
//!
//! ```text
//! cargo test --release -p becopy-explorer -- --ignored --test-threads=1
//! ```
#![cfg(windows)]

use becopy::explorer;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, IBindCtx, IClassFactory, IDataObject,
};
use windows::Win32::UI::Shell::{
    BHID_DataObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, ILCreateFromPathW, IShellExtInit,
    IShellItem, SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::HMENU;
use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, GetMenuDefaultItem, GetMenuItemCount, MF_STRING, SetMenuDefaultItem,
};

const FIRST: u32 = 100;

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(30), "não aconteceu: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
/// O programa aberto na bandeja, com a extensão ligada e uma pasta só para o teste.
struct Installed {
    root: PathBuf,
    gui: PathBuf,
    process: Child,
}
impl Installed {
    fn new(name: &str) -> Installed {
        let root = std::env::temp_dir().join(format!("becopy-{name}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("becopy")).unwrap();
        std::fs::write(root.join("becopy/settings.tsv"), "explorer\ton\nexplorer-menu\ton\npackages\tskip\n")
            .unwrap();
        // SAFETY: os testes rodam um por vez. A extensão, neste processo, usa a mesma pasta.
        unsafe { std::env::set_var("LOCALAPPDATA", &root) };
        let exe = std::env::current_exe().unwrap();
        let gui = exe.ancestors().map(|d| d.join("becopy-gui.exe")).find(|p| p.is_file());
        let gui = gui.filter(|g| g.with_file_name(explorer::LIBRARY).is_file());
        let gui = gui.expect("rode antes: cargo build --release");
        let process = Command::new(&gui).arg("--startup").spawn().unwrap();
        wait_for("registrar", || explorer::program().as_ref() == Some(&gui) && explorer::library().is_some());
        std::thread::sleep(Duration::from_millis(500));
        machine_wide(true);
        Installed { root, gui, process }
    }
    fn write(&self, name: &str) -> PathBuf {
        // O shell só entende a barra do Windows.
        let p = self.root.join(name.replace('/', r"\"));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, name).unwrap();
        p
    }
    fn folder(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
impl Drop for Installed {
    fn drop(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) && self.process.try_wait().unwrap().is_none() {
            let _ = Command::new(&self.gui).arg("--quit").status();
        }
        let _ = self.process.kill();
        machine_wide(false);
        explorer::unregister();
        assert!(explorer::program().is_none() && explorer::library().is_none());
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Um processo elevado, como os do GitHub, ignora extensões registradas só para o usuário. O Explorer
/// não roda elevado. Aqui a classe vai também para a chave da máquina. Sem administrador, falha e não
/// faz falta.
fn machine_wide(on: bool) {
    let key = |root| format!(r"{root}\Software\Classes\CLSID\{}", explorer::CLSID);
    let mut c = Command::new("reg");
    if on {
        c.arg("copy").arg(key("HKCU")).arg(key("HKLM")).args(["/s", "/f"]);
    } else {
        c.arg("delete").arg(key("HKLM")).arg("/f");
    }
    let _ = c.output();
}

/// Chama a DLL registrada, com o item padrão que o Windows teria escolhido. Devolve o item que ficou.
fn drop_on(file: &Path, dest: &Path, default: u32) -> u32 {
    type GetClass = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    let wide: Vec<u16> = explorer::library().unwrap().as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: as mesmas chamadas que o Explorer faz, com objetos vivos até o fim da função.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let library = LoadLibraryW(wide.as_ptr());
        let get: GetClass =
            std::mem::transmute(GetProcAddress(library, c"DllGetClassObject".as_ptr().cast()).unwrap());
        let class = explorer::CLSID.replace(['{', '}', '-'], "");
        let class = GUID::from_u128(u128::from_str_radix(&class, 16).unwrap());
        let mut factory = std::ptr::null_mut();
        get(&class, &IClassFactory::IID, &mut factory).unwrap();
        let init: IShellExtInit = IClassFactory::from_raw(factory).CreateInstance(None).unwrap();

        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(file), None::<&IBindCtx>).unwrap();
        let data: IDataObject = item.BindToHandler(None::<&IBindCtx>, &BHID_DataObject).unwrap();
        init.Initialize(
            Some(ILCreateFromPathW(&HSTRING::from(dest)).cast_const()),
            &data,
            Default::default(),
        )
        .unwrap();
        let menu = CreatePopupMenu();
        for (id, text) in [(1, windows_sys::w!("C")), (2, windows_sys::w!("M")), (3, windows_sys::w!("L"))] {
            AppendMenuW(menu, MF_STRING, id, text);
        }
        SetMenuDefaultItem(menu, default, 0);
        let extension: IContextMenu = init.cast().unwrap();
        let com = HMENU(menu as _);
        assert_eq!(extension.QueryContextMenu(com, 0, FIRST, 200, CMF_NORMAL).0, 2);
        // Registrada em mais de uma chave, é chamada de novo: não pode repetir os itens.
        assert_eq!(extension.QueryContextMenu(com, 0, 300, 400, CMF_NORMAL).0, 0);
        assert_eq!(GetMenuItemCount(menu), 5);
        let chosen = GetMenuDefaultItem(menu, 0, 0);
        if chosen >= FIRST {
            let info = CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd: HWND::default(),
                lpVerb: PCSTR((chosen - FIRST) as usize as _),
                ..Default::default()
            };
            extension.InvokeCommand(&info).unwrap();
        }
        chosen
    }
}

#[test]
#[ignore = "mexe no registro do usuário"]
fn the_extension_hands_files_to_the_program() {
    let t = Installed::new("extension");
    let (file, dest) = (t.write("from/ação.txt"), t.folder("to"));
    // O Windows ia copiar, mas o normal ao arrastar no mesmo disco é mover: na dúvida, fica com ele.
    assert_eq!(drop_on(&file, &dest, 1), 1);
    assert_eq!(drop_on(&file, &dest, 3), 3);
    assert!(file.exists());
    assert_eq!(drop_on(&file, &dest, 2), FIRST + 1);
    wait_for("mover", || dest.join("ação.txt").exists() && !file.exists());
}

/// Copia ou recorta `source` e cola em `dest` com o código do próprio Windows.
fn paste(source: &Path, dest: &Path, cut: bool) {
    let effect = if cut { 2 } else { 5 };
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms
        $list = New-Object System.Collections.Specialized.StringCollection
        [void]$list.Add('{}')
        $data = New-Object System.Windows.Forms.DataObject
        $data.SetFileDropList($list)
        $data.SetData('Preferred DropEffect', [IO.MemoryStream]::new([byte[]]({effect}, 0, 0, 0)))
        [System.Windows.Forms.Clipboard]::SetDataObject($data, $true)
        (New-Object -ComObject Shell.Application).NameSpace('{}').Self.InvokeVerb('paste')
        $end = (Get-Date).AddSeconds(4)
        while ((Get-Date) -lt $end) {{ [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -m 50 }}
        'extensão: ' + ((Get-Process -Id $PID).Modules.ModuleName -like 'becopy-*')",
        source.display(),
        dest.display()
    );
    let done = Command::new("powershell").args(["-NoProfile", "-STA", "-Command", &script]).status().unwrap();
    assert!(done.success());
}

#[test]
#[ignore = "mexe no registro e na área de transferência do usuário"]
fn windows_paste_uses_the_program() {
    let t = Installed::new("paste");
    t.write("from/a.txt");
    t.write("from/node_modules/b.js");
    let (from, copied, moved) = (t.root.join("from"), t.folder("copied"), t.folder("moved"));
    paste(&from, &copied, false);
    wait_for("copiar", || copied.join("from/a.txt").exists());
    // Só o BeCopy deixa os pacotes de fora. O Windows teria copiado tudo.
    assert!(!copied.join("from/node_modules").exists(), "quem copiou foi o Windows");
    assert!(from.join("a.txt").exists());
    paste(&copied.join("from"), &moved, true);
    wait_for("mover", || moved.join("from/a.txt").exists() && !copied.join("from").exists());
}

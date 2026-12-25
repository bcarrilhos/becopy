//! Seletores de arquivo, área de transferência, arrastar e soltar e barra de tarefas.

use crate::win::{self, HWND, POINT};
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows::Win32::Foundation::HWND as ComHwnd;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, FileSaveDialog,
    IFileOpenDialog, IFileSaveDialog, IShellItem, ITaskbarList3, SIGDN_FILESYSPATH, TBPF_INDETERMINATE,
    TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};
use windows::core::{Result, w};
use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// Prepara o COM na thread da interface.
pub fn start() {
    // SAFETY: chamada uma vez, antes de qualquer uso de COM.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

fn path_of(item: &IShellItem) -> Result<PathBuf> {
    // SAFETY: o texto é devolvido ao COM depois de copiado.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const c_void));
        Ok(path.into())
    }
}
/// Seletor de arquivos ou pastas do Windows. Vazio se a pessoa desistir.
pub fn browse(owner: HWND, folders: bool, several: bool) -> Vec<PathBuf> {
    let run = || -> Result<Vec<PathBuf>> {
        // SAFETY: objetos COM usados só nesta thread, já inicializada.
        unsafe {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            let mut o = d.GetOptions()? | FOS_FORCEFILESYSTEM;
            if folders {
                o |= FOS_PICKFOLDERS;
            }
            if several {
                o |= FOS_ALLOWMULTISELECT;
            }
            d.SetOptions(o)?;
            d.Show(Some(ComHwnd(owner)))?;
            let items = d.GetResults()?;
            (0..items.GetCount()?).map(|i| path_of(&items.GetItemAt(i)?)).collect()
        }
    };
    win::in_modal(run).unwrap_or_default()
}
/// Escolhe um arquivo de checksum.
pub fn browse_checksum(owner: HWND) -> Option<PathBuf> {
    let run = || -> Result<PathBuf> {
        // SAFETY: como em `browse`; o filtro vive durante a chamada.
        unsafe {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            d.SetFileTypes(&[
                COMDLG_FILTERSPEC {
                    pszName: w!("Arquivos de checksum"),
                    pszSpec: w!("*.md5;*.sha1;*.sha256;*.sha512;*sums.txt"),
                },
                COMDLG_FILTERSPEC { pszName: w!("Todos os arquivos"), pszSpec: w!("*.*") },
            ])?;
            d.SetOptions(d.GetOptions()? | FOS_FORCEFILESYSTEM)?;
            d.Show(Some(ComHwnd(owner)))?;
            path_of(&d.GetResult()?)
        }
    };
    win::in_modal(run).ok()
}
/// Pergunta onde salvar o relatório.
pub fn save_report(owner: HWND) -> Option<PathBuf> {
    let run = || -> Result<PathBuf> {
        // SAFETY: como em `browse`; o filtro vive durante a chamada.
        unsafe {
            let d: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL)?;
            d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("Planilha CSV"), pszSpec: w!("*.csv") }])?;
            d.SetDefaultExtension(w!("csv"))?;
            d.SetFileName(w!("becopy-relatorio.csv"))?;
            d.Show(Some(ComHwnd(owner)))?;
            path_of(&d.GetResult()?)
        }
    };
    win::in_modal(run).ok()
}

/// Abre uma pasta no Explorer. `false` se ela não existe mais.
pub fn open_folder(owner: HWND, folder: &Path) -> bool {
    // Só pastas: abrir um arquivo o executaria.
    if !folder.is_dir() {
        return false;
    }
    // SAFETY: textos terminados em zero. O retorno acima de 32 significa que deu certo.
    unsafe {
        let (verb, path) = (win::wide("open"), win::wide(folder));
        ShellExecuteW(owner, verb.as_ptr(), path.as_ptr(), null(), null(), SW_SHOWNORMAL) as usize > 32
    }
}

// ---------------------------------------------------------------- arquivos vindos de fora

fn files_of(drop: HDROP) -> Vec<PathBuf> {
    // SAFETY: `drop` é válido; sem buffer, a função devolve o tamanho sem o zero final.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
        (0..count)
            .map(|i| {
                let mut s = vec![0u16; DragQueryFileW(drop, i, null_mut(), 0) as usize + 1];
                let n = DragQueryFileW(drop, i, s.as_mut_ptr(), s.len() as u32);
                OsString::from_wide(&s[..n as usize]).into()
            })
            .collect()
    }
}
/// Trata WM_DROPFILES: o que foi solto e onde, em coordenadas da janela.
pub fn dropped(w: win::WPARAM) -> (Vec<PathBuf>, POINT) {
    let drop = w as HDROP;
    let files = files_of(drop);
    let mut p = POINT::default();
    // SAFETY: em WM_DROPFILES, `w` é um HDROP que o programa deve liberar.
    unsafe {
        DragQueryPoint(drop, &mut p);
        DragFinish(drop);
    }
    (files, p)
}

const CF_HDROP: u32 = 15;
struct Clipboard;
impl Clipboard {
    fn open(owner: HWND) -> Option<Clipboard> {
        // SAFETY: sem ponteiros.
        (unsafe { OpenClipboard(owner) } != 0).then_some(Clipboard)
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: só existe se OpenClipboard deu certo.
        unsafe { CloseClipboard() };
    }
}
/// Arquivos copiados no Explorer, e se foram recortados.
pub fn clipboard_files(owner: HWND) -> Option<(Vec<PathBuf>, bool)> {
    const DROPEFFECT_MOVE: u32 = 2;
    let _open = Clipboard::open(owner)?;
    // SAFETY: os blocos são do Windows e valem enquanto a área de transferência estiver aberta. O
    // formato "Preferred DropEffect" é um inteiro de 4 bytes.
    unsafe {
        let drop = GetClipboardData(CF_HDROP);
        if drop.is_null() {
            return None;
        }
        let files = files_of(drop as HDROP);
        let format = RegisterClipboardFormatW(win::wide("Preferred DropEffect").as_ptr());
        let effect = GetClipboardData(format);
        let mut cut = false;
        if !effect.is_null() {
            let p = GlobalLock(effect as _).cast::<u32>();
            if !p.is_null() {
                cut = p.read_unaligned() & DROPEFFECT_MOVE != 0;
                GlobalUnlock(effect as _);
            }
        }
        (!files.is_empty()).then_some((files, cut))
    }
}
/// Recortar e colar vale uma vez só: esvazia a área de transferência se ela ainda tem `first`.
pub fn forget_cut(owner: HWND, first: &Path) {
    let same = clipboard_files(owner).is_some_and(|(files, cut)| cut && files[0] == first);
    if same && let Some(_open) = Clipboard::open(owner) {
        // SAFETY: a área de transferência está aberta por esta janela.
        unsafe { EmptyClipboard() };
    }
}

// ---------------------------------------------------------------- barra de tarefas

/// Progresso no botão da barra de tarefas.
#[derive(Clone, Copy)]
pub enum Progress {
    None,
    Unknown,
    Paused(f64),
    Running(f64),
}
pub struct Taskbar(Option<ITaskbarList3>);
impl Taskbar {
    pub fn new() -> Taskbar {
        // SAFETY: COM já inicializado nesta thread.
        Taskbar(unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_ALL) }.ok())
    }
    pub fn set(&self, h: HWND, p: Progress) {
        let Some(bar) = &self.0 else { return };
        let (state, value) = match p {
            Progress::None => (TBPF_NOPROGRESS, None),
            Progress::Unknown => (TBPF_INDETERMINATE, None),
            Progress::Paused(v) => (TBPF_PAUSED, Some(v)),
            Progress::Running(v) => (TBPF_NORMAL, Some(v)),
        };
        // SAFETY: objeto COM desta thread; janela inexistente só devolve erro.
        unsafe {
            let _ = bar.SetProgressState(ComHwnd(h), state);
            if let Some(v) = value {
                let _ = bar.SetProgressValue(ComHwnd(h), (v * 1000.0) as u64, 1000);
            }
        }
    }
}

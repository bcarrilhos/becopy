//! O objeto que o Explorer cria a cada colar, arrastar ou clique com o botão direito.

use crate::guarded;
use becopy::explorer;
use becopy::settings::Settings;
use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, MutexGuard};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, HWND};
use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL};
use windows::Win32::System::Ole::ReleaseStgMedium;
use windows::Win32::System::Registry::HKEY;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMINVOKECOMMANDINFO, GPFIDL_DEFAULT, IContextMenu, IContextMenu_Impl, IShellExtInit, IShellExtInit_Impl,
    SHGetPathFromIDListEx,
};
use windows::Win32::UI::WindowsAndMessaging::HMENU;
use windows::core::{HRESULT, PSTR, Ref, Result, implement};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::Shell::{CMF_DEFAULTONLY, DragQueryFileW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetMenuDefaultItem, GetMenuItemCount, GetMenuStringW, InsertMenuW,
    MB_ICONWARNING, MF_BYCOMMAND, MF_BYPOSITION, MF_STRING, MessageBoxW, SetMenuDefaultItem,
};

/// Itens ao arrastar com o botão direito, e ao clicar com ele em arquivos.
const DROP_ITEMS: [&str; 2] = ["Copiar para cá com BeCopy", "Mover para cá com BeCopy"];
const FILE_ITEMS: [&str; 2] = ["Copiar com BeCopy…", "Mover com BeCopy…"];
const CF_HDROP: u16 = 15;
/// Itens do próprio Windows no menu de soltar arquivos.
const WINDOWS_COPY: u32 = 1;
const WINDOWS_MOVE: u32 = 2;
const WINDOWS_LINK: u32 = 3;
/// Valores de "Preferred DropEffect", que diz se os arquivos foram copiados ou recortados.
const EFFECT_COPY: u32 = 1;
const EFFECT_MOVE: u32 = 2;
const EFFECT_LINK: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Copy,
    Move,
}
/// O que os arquivos, o teclado e o menu dizem no momento de soltar ou colar.
#[derive(Clone, Copy, Default)]
struct Drop {
    /// Item padrão antes de o BeCopy mexer.
    default: u32,
    default_is_link: bool,
    effect: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    v: bool,
    same_volume: bool,
}
impl Drop {
    /// Copiar ou mover? `None` deixa com o Windows.
    ///
    /// O Ctrl+V é decidido pela área de transferência: recortar é mover, copiar é copiar. Ao
    /// arrastar, o item padrão do Explorer precisa concordar com o teclado e os discos. Outra
    /// extensão pode já ter trocado esse item. Nesse caso o número é outro, e só vale o que a área de
    /// transferência diz.
    fn decide(&self) -> Option<Action> {
        use Action::{Copy, Move};
        let special = self.alt || (self.ctrl && self.shift);
        let drag = match () {
            _ if special => None,
            _ if self.ctrl => Some(Copy),
            _ if self.shift || self.same_volume => Some(Move),
            _ => Some(Copy),
        };
        let clip = match self.effect & 7 {
            EFFECT_MOVE => Some(Move),
            e if e == EFFECT_COPY || e == EFFECT_COPY | EFFECT_LINK => Some(Copy),
            _ => None,
        };
        if self.default == WINDOWS_LINK || self.default_is_link {
            return None;
        }
        if self.ctrl && self.v && !self.shift && !self.alt && clip.is_some() {
            return clip;
        }
        match self.default {
            WINDOWS_COPY => (clip == Some(Copy) || drag == Some(Copy)).then_some(Copy),
            WINDOWS_MOVE => (clip == Some(Move) || (clip.is_none() && drag == Some(Move))).then_some(Move),
            _ if special || (clip == Some(Move) && self.ctrl) => None,
            _ => clip,
        }
    }
}

thread_local! {
    /// O item que ficou como padrão, e em qual menu.
    static CHOSEN: Cell<(usize, u32)> = const { Cell::new((0, 0)) };
}

/// Sequência: `Initialize` (o que e para onde), `QueryContextMenu` (montar o menu), `InvokeCommand`.
#[implement(IShellExtInit, IContextMenu)]
#[derive(Default)]
pub struct Extension(Mutex<Content>);
/// O que `Initialize` recebeu.
#[derive(Default)]
struct Content {
    files: Vec<PathBuf>,
    /// Pasta de destino. `None` em um clique com o botão direito sobre arquivos.
    dest: Option<PathBuf>,
    effect: u32,
}
impl Extension {
    fn content(&self) -> MutexGuard<'_, Content> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
/// Lê um formato do objeto de dados e entrega o bloco de memória a `f`.
fn with_data<T>(data: &IDataObject, format: u16, f: impl FnOnce(*mut std::ffi::c_void) -> T) -> Option<T> {
    let format = FORMATETC {
        cfFormat: format,
        ptd: null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: o formato pedido garante um HGLOBAL, liberado no fim.
    unsafe {
        let mut medium: STGMEDIUM = data.GetData(&format).ok()?;
        let r = f(medium.u.hGlobal.0);
        ReleaseStgMedium(&mut medium);
        Some(r)
    }
}
fn files_of(data: &IDataObject) -> Option<Vec<PathBuf>> {
    // SAFETY: CF_HDROP é um HDROP. Sem buffer, a função devolve o tamanho sem o zero final.
    with_data(data, CF_HDROP, |drop| unsafe {
        let count = DragQueryFileW(drop as _, u32::MAX, null_mut(), 0);
        (0..count)
            .map(|i| {
                let mut s = vec![0u16; DragQueryFileW(drop as _, i, null_mut(), 0) as usize + 1];
                let n = DragQueryFileW(drop as _, i, s.as_mut_ptr(), s.len() as u32);
                OsString::from_wide(&s[..n as usize]).into()
            })
            .collect()
    })
}
fn effect_of(data: &IDataObject) -> u32 {
    // SAFETY: texto terminado em zero.
    let format = unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) } as u16;
    // SAFETY: só lê se o bloco tem os 4 bytes do inteiro.
    let read = with_data(data, format, |block| unsafe {
        let p = GlobalLock(block as _).cast::<u32>();
        if p.is_null() {
            return 0;
        }
        let value = if GlobalSize(block as _) >= 4 { p.read_unaligned() } else { 0 };
        GlobalUnlock(block as _);
        value
    });
    read.unwrap_or(0)
}

/// Texto de um item, sem a marca do atalho de teclado.
fn label(menu: HMENU, id: u32, by: u32) -> String {
    let mut t = [0u16; 128];
    // SAFETY: o tamanho do buffer vai junto.
    let n = unsafe { GetMenuStringW(menu.0 as _, id, t.as_mut_ptr(), t.len() as i32, by) };
    String::from_utf16_lossy(&t[..n.max(0) as usize]).replace('&', "")
}
fn default_item(menu: HMENU) -> u32 {
    // SAFETY: menu recebido do Explorer.
    unsafe { GetMenuDefaultItem(menu.0 as _, 0, 0) }
}
fn set_default(menu: HMENU, id: u32) {
    CHOSEN.set((menu.0 as usize, id));
    // SAFETY: menu recebido do Explorer.
    unsafe { SetMenuDefaultItem(menu.0 as _, id, 0) };
}
fn is_link(menu: HMENU, id: u32) -> bool {
    let t = label(menu, id, MF_BYCOMMAND).to_lowercase();
    ["atalho", "shortcut", "acceso directo"].iter().any(|w| t.contains(w))
}
fn pressed(key: u16) -> bool {
    // SAFETY: sem ponteiros.
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}
/// Raiz do volume de um caminho.
fn volume(p: &Path) -> Option<String> {
    let mut v = [0u16; 1024];
    // SAFETY: texto terminado em zero e o tamanho do buffer.
    let ok = unsafe { GetVolumePathNameW(wide(p).as_ptr(), v.as_mut_ptr(), v.len() as u32) } != 0;
    let end = v.iter().position(|c| *c == 0)?;
    ok.then(|| String::from_utf16_lossy(&v[..end]).to_lowercase())
}
/// O usuário pode abrir `p` com este acesso?
fn can_open(p: &Path, access: u32) -> bool {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    // SAFETY: texto terminado em zero; o que foi aberto é fechado.
    unsafe {
        let h = CreateFileW(wide(p).as_ptr(), access, share, null(), OPEN_EXISTING, flags, null_mut());
        h != INVALID_HANDLE_VALUE && CloseHandle(h) != 0
    }
}

impl Content {
    /// Se faltar permissão, deixa com o Windows, que sabe pedir a senha de administrador.
    fn allowed(&self, dest: &Path, action: Action) -> bool {
        can_open(dest, FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY)
            && (action == Action::Copy || self.files.first().is_some_and(|f| can_open(f, DELETE)))
    }
    fn action(&self, menu: HMENU, dest: &Path) -> Option<Action> {
        let default = default_item(menu);
        let from = self.files.first().and_then(|f| volume(f));
        let drop = Drop {
            default,
            default_is_link: is_link(menu, default),
            effect: self.effect,
            ctrl: pressed(VK_CONTROL),
            shift: pressed(VK_SHIFT),
            alt: pressed(VK_MENU),
            v: pressed(u16::from(b'V')),
            same_volume: from.is_some() && from == volume(dest),
        };
        drop.decide().filter(|a| self.allowed(dest, *a))
    }
    /// Acrescenta os itens e devolve quantos.
    fn fill(&self, menu: HMENU, index: u32, first: u32, last: u32, flags: u32) -> i32 {
        let files = !self.files.is_empty();
        if !files || last <= first || !explorer::program().is_some_and(|p| p.is_file()) {
            return 0;
        }
        // Registrada em mais de uma chave, a extensão é chamada de novo para o mesmo menu, com outras
        // no meio: não repete os itens, só confirma a escolha.
        // SAFETY: menu recebido do Explorer.
        let count = unsafe { GetMenuItemCount(menu.0 as _) }.max(0) as u32;
        if (0..count).any(|i| label(menu, i, MF_BYPOSITION).contains("BeCopy")) {
            let (chosen_menu, id) = CHOSEN.get();
            if chosen_menu == menu.0 as usize && label(menu, id, MF_BYCOMMAND).contains("BeCopy") {
                set_default(menu, id);
            }
            return 0;
        }
        let settings = Settings::default_path().map(|p| Settings::load(&p)).unwrap_or_default();
        let dest = &self.dest;
        if !settings.explorer_menu && !(dest.is_some() && settings.explorer)
            || dest.is_none() && flags & CMF_DEFAULTONLY != 0
        {
            return 0;
        }
        let action = dest.as_ref().filter(|_| settings.explorer).and_then(|d| self.action(menu, d));
        let items = if dest.is_some() { DROP_ITEMS } else { FILE_ITEMS };
        for (i, text) in (0..).zip(items) {
            // SAFETY: texto terminado em zero.
            unsafe {
                let flags = MF_BYPOSITION | MF_STRING;
                InsertMenuW(menu.0 as _, index + i, flags, (first + i) as usize, wide(text).as_ptr());
            }
        }
        if let Some(a) = action {
            set_default(menu, first + a as u32);
        }
        items.len() as i32
    }
    /// Entrega o pedido ao programa.
    fn send(&self, action: Action) -> Option<()> {
        let (files, dest) = (&self.files, &self.dest);
        let letter = match (dest.is_some(), action) {
            (true, Action::Copy) => b'E',
            (true, Action::Move) => b'F',
            (false, Action::Copy) => b'J',
            (false, Action::Move) => b'K',
        };
        let paths = dest.iter().chain(files.iter()).map(PathBuf::as_path);
        let request = explorer::save_request(&explorer::encode(letter, paths)).ok()?;
        // SAFETY: sem ponteiros. Sem isto, a janela do BeCopy não pode vir para a frente.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
        let program = explorer::program()?;
        if std::process::Command::new(program).arg("--request").arg(&request).spawn().is_err() {
            let _ = std::fs::remove_file(&request);
            return None;
        }
        Some(())
    }
}

impl IShellExtInit_Impl for Extension_Impl {
    fn Initialize(&self, folder: *const ITEMIDLIST, data: Ref<IDataObject>, _: HKEY) -> Result<()> {
        guarded(Err(E_FAIL.into()), || {
            // Sem arquivos de verdade (dentro de um ZIP, em um celular), o Windows cuida.
            let data = data.ok()?;
            let files = files_of(data).filter(|f| !f.is_empty()).ok_or(E_INVALIDARG)?;
            let mut dest = None;
            if !folder.is_null() {
                let mut p = vec![0u16; 4096];
                // SAFETY: `folder` vem do Explorer e o tamanho do buffer vai junto.
                unsafe { SHGetPathFromIDListEx(folder, &mut p, GPFIDL_DEFAULT) }.ok()?;
                let end = p.iter().position(|c| *c == 0).unwrap_or(0);
                dest = Some(OsString::from_wide(&p[..end]).into());
            }
            *self.content() = Content { files, dest, effect: effect_of(data) };
            Ok(())
        })
    }
}
impl IContextMenu_Impl for Extension_Impl {
    fn QueryContextMenu(&self, menu: HMENU, index: u32, first: u32, last: u32, flags: u32) -> HRESULT {
        HRESULT(guarded(0, || self.content().fill(menu, index, first, last, flags)))
    }
    fn InvokeCommand(&self, info: *const CMINVOKECOMMANDINFO) -> Result<()> {
        if info.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: ponteiro conferido acima. Um valor até 65535 é a posição do item, não um texto.
        let (verb, owner) = unsafe { ((*info).lpVerb.0 as usize, (*info).hwnd) };
        let action = [Action::Copy, Action::Move].get(verb).copied().ok_or(E_INVALIDARG)?;
        if guarded(None, || self.content().send(action)).is_some() {
            return Ok(());
        }
        warn(owner);
        Err(E_FAIL.into())
    }
    fn GetCommandString(&self, _: usize, _: u32, _: *const u32, _: PSTR, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}
fn warn(owner: HWND) {
    let text = "Não foi possível abrir o BeCopy. Nada foi copiado.\n\nPara voltar à cópia do Windows, desligue \
                a opção do Explorer no BeCopy.";
    // SAFETY: textos terminados em zero.
    unsafe { MessageBoxW(owner.0 as _, wide(text).as_ptr(), wide("BeCopy").as_ptr(), MB_ICONWARNING) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::{Copy, Move};

    #[test]
    fn decides_like_the_explorer() {
        let copied = EFFECT_COPY | EFFECT_LINK;
        let base = Drop { default: WINDOWS_COPY, ..Default::default() };
        let cases = [
            // Colar pelo menu ou pelo teclado.
            (Drop { effect: copied, ..base }, Some(Copy)),
            (Drop { effect: copied, same_volume: true, ctrl: true, v: true, ..base }, Some(Copy)),
            (Drop { default: WINDOWS_MOVE, effect: EFFECT_MOVE, ..base }, Some(Move)),
            (Drop { effect: EFFECT_MOVE, ctrl: true, v: true, ..base }, Some(Move)),
            // Arrastar entre discos copia, e no mesmo disco move.
            (base, Some(Copy)),
            (Drop { default: WINDOWS_MOVE, same_volume: true, ..base }, Some(Move)),
            (Drop { same_volume: true, ctrl: true, ..base }, Some(Copy)),
            (Drop { default: WINDOWS_MOVE, shift: true, ..base }, Some(Move)),
            // Atalhos ficam com o Windows.
            (Drop { default: WINDOWS_LINK, ..base }, None),
            (Drop { default: 9, default_is_link: true, effect: copied, ..base }, None),
            (Drop { alt: true, ..base }, None),
            (Drop { ctrl: true, shift: true, ..base }, None),
            // O menu não concorda com o teclado: na dúvida, o Windows.
            (Drop { default: WINDOWS_MOVE, ctrl: true, ..base }, None),
            // Outra extensão já trocou o padrão.
            (Drop { default: 50, effect: copied, ..base }, Some(Copy)),
            (Drop { default: 50, effect: EFFECT_MOVE, ..base }, Some(Move)),
            (Drop { default: 50, ..base }, None),
        ];
        for (i, (drop, expected)) in cases.into_iter().enumerate() {
            assert_eq!(drop.decide(), expected, "caso {i}");
        }
    }
}

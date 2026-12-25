//! Ícone ao lado do relógio e o menu dele.

use crate::app::app;
use crate::dialogs;
use crate::main_window::*;
use crate::win::{self, HWND, POINT};
use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;
use std::ptr::null;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Mensagem que o ícone manda para a janela invisível.
pub const TRAY_MESSAGE: u32 = WM_APP;

const OPEN: u16 = 300;
const SHOW: u16 = 301;
const PAUSE: u16 = 302;
const CANCEL: u16 = 303;
const PASTE_INTO: u16 = 304;
const CUSTOMIZE: u16 = 305;
const QUIT: u16 = 306;
/// Pastas favoritas, uma por identificador.
const FAVORITE_FIRST: u16 = 310;
pub const FAVORITES_MAX: usize = 30;

thread_local! {
    static ICON: RefCell<NOTIFYICONDATAW> = RefCell::default();
    static TIP: RefCell<String> = RefCell::default();
}
fn notify(
    action: NOTIFY_ICON_MESSAGE,
    flags: NOTIFY_ICON_DATA_FLAGS,
    set: impl FnOnce(&mut NOTIFYICONDATAW),
) {
    ICON.with_borrow_mut(|d| {
        d.uFlags = flags;
        set(d);
        // SAFETY: estrutura preenchida em `add`, com o tamanho certo.
        unsafe { Shell_NotifyIconW(action, d) };
    });
}
/// Põe o ícone na bandeja. Também usada quando o Explorer reinicia.
pub fn add(hub: HWND) {
    notify(NIM_ADD, NIF_ICON | NIF_MESSAGE | NIF_TIP, |d| {
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = hub;
        d.uID = 1;
        d.uCallbackMessage = TRAY_MESSAGE;
        d.hIcon = crate::app::small_icon();
        win::copy_wide(&mut d.szTip, "BeCopy");
    });
}
pub fn remove() {
    notify(NIM_DELETE, 0, |_| {});
}
/// Notificação do Windows.
pub fn balloon(title: &str, text: &str) {
    notify(NIM_MODIFY, NIF_INFO, |d| {
        win::copy_wide(&mut d.szInfoTitle, title);
        win::copy_wide(&mut d.szInfo, text);
        d.dwInfoFlags = NIIF_NONE;
    });
}
/// Atualiza a dica do ícone, somando todas as operações.
pub fn update_tip() {
    let active: Vec<_> = app().windows().into_iter().filter(|w| w.active()).collect();
    let (done, total) = active.iter().map(|w| w.work()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let part = (100 * done).checked_div(total).map_or(String::new(), |p| format!(" {p}%"));
    let tip = match &active[..] {
        [] => "BeCopy".into(),
        [one] => format!("BeCopy: {}{part}", one.verb()),
        all => format!("BeCopy: {} operações{}{part}", all.len(), if total > 0 { "," } else { "" }),
    };
    if TIP.replace(tip.clone()) != tip {
        notify(NIM_MODIFY, NIF_TIP, |d| win::copy_wide(&mut d.szTip, &tip));
    }
}

pub struct Menu(HMENU);
impl Menu {
    pub fn new() -> Menu {
        // SAFETY: sem argumentos.
        Menu(unsafe { CreatePopupMenu() })
    }
    pub fn item(&self, id: u16, text: &str, checked: bool, enabled: bool) {
        let flags = MF_STRING | if checked { MF_CHECKED } else { 0 } | if enabled { 0 } else { MF_GRAYED };
        // SAFETY: texto terminado em zero.
        unsafe { AppendMenuW(self.0, flags, id.into(), win::wide(text).as_ptr()) };
    }
    pub fn line(&self) {
        // SAFETY: um separador não tem texto.
        unsafe { AppendMenuW(self.0, MF_SEPARATOR, 0, null()) };
    }
    /// Itens com as pastas favoritas, a partir de `first`. O `&` seria entendido como atalho.
    pub fn favorites(&self, first: u16, checked: impl Fn(&str) -> bool) {
        for (id, f) in (first..).zip(&app().settings().favorites).take(FAVORITES_MAX) {
            self.item(id, &f.replace('&', "&&"), checked(f), true);
        }
    }
    /// Mostra o menu e espera a escolha. Zero se a pessoa desistir.
    pub fn choose(self, owner: HWND, p: POINT) -> u16 {
        // Sem trazer a janela para a frente, o menu não some ao clicar fora dele.
        win::to_front(owner);
        // SAFETY: o menu é destruído logo depois de escolhido.
        let id = win::in_modal(|| unsafe {
            let id = TrackPopupMenu(self.0, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, owner, null());
            DestroyMenu(self.0);
            id as u16
        });
        win::post(owner, WM_NULL, 0, 0);
        id
    }
    /// Submenu com os mesmos botões de um grupo da página Opções.
    fn group(&self, text: &str, ids: [u16; 3]) -> Menu {
        let sub = self.sub(text);
        for id in ids {
            let b = app().main().buttons.get(id);
            sub.item(id, &b.text(), b.on.get(), true);
        }
        sub
    }
    fn sub(&self, text: &str) -> Menu {
        let sub = Menu::new();
        // SAFETY: o submenu passa a pertencer a este menu, que o destrói junto.
        unsafe { AppendMenuW(self.0, MF_POPUP, sub.0 as usize, win::wide(text).as_ptr()) };
        sub
    }
}

/// Menu do botão direito, montado conforme o que o usuário escolheu mostrar.
pub fn menu() {
    let (app, settings) = (app(), app().settings());
    let main = app.main();
    main.sync();
    let shown = |i: usize| settings.tray_menu >> i & 1 == 1;
    let m = Menu::new();
    m.item(OPEN, "Abrir o BeCopy", false, true);
    // SAFETY: menu recém-criado.
    unsafe { SetMenuDefaultItem(m.0, OPEN.into(), 0) };
    let active: Vec<_> = app.windows().into_iter().filter(|w| w.active()).collect();
    // Quem espera na fila não tem o que pausar.
    let all_paused = active.iter().filter(|w| !w.waiting()).all(|w| w.paused());
    if !active.is_empty() {
        let many = active.len() > 1;
        let all = if many { " tudo" } else { "" };
        let show =
            if many { format!("Mostrar as {} janelas", active.len()) } else { "Mostrar andamento".into() };
        m.line();
        m.item(SHOW, &show, false, true);
        m.item(PAUSE, &format!("{}{all}", if all_paused { "Continuar" } else { "Pausar" }), false, true);
        m.item(CANCEL, &format!("Cancelar{all}"), false, true);
    }
    if shown(5) {
        m.item(CLEAN_PICK, "Limpar pacotes de uma pasta…", false, true);
    }
    if shown(6) {
        if settings.favorites.is_empty() {
            m.item(PASTE_INTO, TRAY_ITEMS[6], false, true);
        } else {
            let sub = m.sub(TRAY_ITEMS[6].trim_end_matches('…'));
            sub.favorites(FAVORITE_FIRST, |_| false);
            sub.line();
            sub.item(PASTE_INTO, "Escolher outra pasta…", false, true);
        }
    }
    if (0..5).chain(7..9).any(shown) {
        m.line();
    }
    let button = |id| main.buttons.get(id);
    if shown(0) {
        let sub = m.group("Pastas de pacotes", PACKAGES);
        sub.line();
        sub.item(PURGE, "Ao mover, excluir da origem", button(PURGE).on.get(), button(PURGE).enabled());
    }
    if shown(1) {
        m.group(TRAY_ITEMS[1], DEDUP);
    }
    if shown(2) {
        m.group(TRAY_ITEMS[2], PROFILE);
    }
    if shown(3) {
        m.item(VERIFY, TRAY_ITEMS[3], settings.verify, true);
    }
    if shown(4) {
        m.item(AUTO_START, TRAY_ITEMS[4], win::runs_at_startup(), true);
    }
    if shown(8) {
        m.item(QUEUE, TRAY_ITEMS[8], settings.queue, true);
    }
    if shown(7) {
        m.item(EXPLORER, TRAY_ITEMS[7], settings.explorer, button(EXPLORER).enabled());
    }
    m.line();
    m.item(CUSTOMIZE, "Personalizar este menu…", false, true);
    m.item(QUIT, "Sair", false, true);

    let mut p = POINT::default();
    // SAFETY: ponteiro válido.
    unsafe { GetCursorPos(&mut p) };
    match m.choose(app.hub(), p) {
        0 => {}
        OPEN => main.open(None, SW_SHOWNORMAL),
        SHOW => app.show_all(),
        PAUSE => active.iter().filter(|w| w.active()).for_each(|w| w.pause(!all_paused)),
        CANCEL => {
            if active.len() < 2 || crate::app::confirm_cancel(app.hub(), true) {
                active.iter().for_each(|w| w.cancel());
            }
        }
        PASTE_INTO => paste_into(None),
        id if id >= FAVORITE_FIRST => {
            let folder = settings.favorites.get(usize::from(id - FAVORITE_FIRST));
            paste_into(folder.map(Into::into));
        }
        CUSTOMIZE => main.open(Some(PAGE_TRAY), SW_SHOWNORMAL),
        QUIT => app.quit(),
        id => main.command(id),
    }
}
/// Cola os arquivos copiados em uma pasta. Sem `dest`, pergunta qual.
fn paste_into(dest: Option<PathBuf>) {
    let hub = app().hub();
    let Some((files, cut)) = dialogs::clipboard_files(hub) else {
        win::message_box(hub, "Não há arquivos copiados.", MB_ICONINFORMATION);
        return;
    };
    if let Some(dest) = dest.or_else(|| dialogs::browse(hub, true, false).pop()) {
        app().paste(files, dest, cut);
    }
}

//! Janela principal: Nova cópia, Histórico, Rede, Limpar pacotes, Ferramentas, Opções e Menu da
//! bandeja.

use crate::app::{self, app};
use crate::controls::{Buttons, Look};
use crate::dialogs;
use crate::frame::{self, BAR, Frame};
use crate::list::{Column, Content, Event, List};
use crate::network_page::{NetworkPage, SHARE};
use crate::theme::*;
use crate::tray::{FAVORITES_MAX, Menu};
use crate::win::{self, Child, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use becopy::checksum::Algorithm;
use becopy::disks::{self, Catalog, Connected};
use becopy::explorer;
use becopy::history::{Action, Outcome, Record};
use becopy::operation::Request;
use becopy::settings::{Packages, Settings, Startup};
use becopy::text::{bytes, disk, plural};
use becopy::{Dedup, Profile, Speed};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::AtomicBool;
use windows_sys::Win32::Graphics::Gdi::PtInRect;
use windows_sys::Win32::UI::Controls::EM_SETCUEBANNER;
use windows_sys::Win32::UI::Shell::{
    DragAcceptFiles, SHACF_AUTOSUGGEST_FORCE_ON, SHACF_FILESYS_DIRS, SHAutoComplete,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const PAGE_COPY: u16 = 100;
pub const PAGE_CLEAN: u16 = 101;
pub const PAGE_OPTIONS: u16 = 102;
pub const PAGE_TRAY: u16 = 103;
const PAGE_HISTORY: u16 = 240;
const PAGE_NETWORK: u16 = 421;
/// Botão das Opções que abre a página Rede em Compartilhar.
const NETWORK_SETUP: u16 = 422;
const PAGE_TOOLS: u16 = 142;
const PAGES: [(u16, &str); 7] = [
    (PAGE_COPY, "Nova cópia"),
    (PAGE_HISTORY, "Histórico"),
    (PAGE_NETWORK, "Rede"),
    (PAGE_CLEAN, "Limpar pacotes"),
    (PAGE_TOOLS, "Ferramentas"),
    (PAGE_OPTIONS, "Opções"),
    (PAGE_TRAY, "Menu da bandeja"),
];
pub const CLEAN_PICK: u16 = 104;
const FILES: u16 = 105;
const FOLDERS: u16 = 106;
const PASTE: u16 = 107;
const CLEAR: u16 = 108;
const DEST: u16 = 109;
const DEST_PICK: u16 = 110;
pub const COPY: u16 = 111;
pub const MOVE: u16 = 112;
const REPORT: u16 = 113;
const EXCLUDE: u16 = 114;
const RESET: u16 = 115;
pub const PACKAGES: [u16; 3] = [120, 121, 122];
pub const PURGE: u16 = 123;
const BUILDS: u16 = 124;
pub const DEDUP: [u16; 3] = [125, 126, 127];
const INSTALLERS: u16 = 128;
pub const VERIFY: u16 = 129;
pub const PROFILE: [u16; 3] = [130, 131, 132];
pub const AUTO_START: u16 = 133;
const STARTUP: [u16; 3] = [134, 135, 136];
const AUTO_TEST: u16 = 137;
pub const EXPLORER: u16 = 138;
const EXPLORER_DEDUP: u16 = 139;
pub const QUEUE: u16 = 140;
const EXPLORER_MENU: u16 = 141;
const SOURCES: u16 = 241;
const REMOVE: u16 = 242;
const FAVORITES: u16 = 243;
const REVIEW: u16 = 244;
const HISTORY: u16 = 245;
const REPEAT: u16 = 246;
const OPEN_DEST: u16 = 247;
const FORGET: u16 = 248;
const FORGET_ALL: u16 = 249;
const KEEP_HISTORY: u16 = 250;
const SOURCE_COLUMNS: &[Column] = &[Column { width: 0, format: PATH }];
/// Quando, o que e com que resultado.
const HISTORY_COLUMNS: &[Column] = &[
    Column { width: 144, format: LEFT },
    Column { width: 0, format: LEFT },
    Column { width: 200, format: LEFT },
];
/// Itens do menu dos favoritos.
const FAVORITE_TOGGLE: u16 = 1;
const FAVORITE_FIRST: u16 = 10;
const HASH_FILES: u16 = 143;
const HASH_FOLDERS: u16 = 144;
const CHECK: u16 = 145;
const ERASE_FILES: u16 = 146;
const ERASE_FOLDERS: u16 = 147;
const FOLDERS_ONLY: u16 = 148;
const LOCKED: u16 = 149;
const PERMISSIONS: u16 = 150;
const CHECKSUM: [u16; 3] = [151, 152, 153];
const AFTER: u16 = 154;
/// Página Ferramentas: título, explicação e botões de cada uma.
const TOOLS: [(&str, &str, &[u16]); 3] = [
    (
        "Gerar checksums",
        "Grava um arquivo .sha256 ao lado do que você escolher, para provar depois que nada mudou. \
         Outros programas também leem esse formato.",
        &[HASH_FILES, HASH_FOLDERS],
    ),
    (
        "Conferir checksums",
        "Compara os arquivos com uma lista .md5, .sha1, .sha256 ou .sha512, feita aqui ou por outro \
         programa.",
        &[CHECK],
    ),
    (
        "Exclusão segura",
        "Grava dados aleatórios por cima dos arquivos antes de excluir, para dificultar a recuperação. \
         Você confirma antes.",
        &[ERASE_FILES, ERASE_FOLDERS],
    ),
];
/// Largura do campo do comando do fim.
const AFTER_WIDTH: i32 = 280;
const TOOL_HEIGHT: i32 = 136;
/// Itens que podem aparecer no menu da bandeja. A posição é o bit em `Settings::tray_menu`.
const TRAY_FIRST: u16 = 160;
pub const TRAY_ITEMS: [&str; 9] = [
    "Pacotes (node_modules, .venv…)",
    "Arquivos repetidos",
    "Desempenho",
    "Conferir depois de copiar",
    "Iniciar com o Windows",
    "Limpar pacotes de uma pasta",
    "Colar arquivos copiados em…",
    "Usar nas cópias do Explorer",
    "Fila: uma cópia por vez",
];
/// Botões "Testar", um por disco.
const DISK_FIRST: u16 = 180;
const DISKS_MAX: usize = 16;

const SIDE_WIDTH: i32 = 190;
const PAD: i32 = 28;
const ROW: i32 = 54;

/// Linha da página Opções: título, explicação e controles à direita.
struct Row {
    title: String,
    sub: String,
    ids: Vec<u16>,
}
/// Um disco na página Opções.
struct DiskRow {
    disk: Connected,
    state: DiskState,
}
#[derive(Clone, Copy)]
enum DiskState {
    Unknown,
    Waiting,
    Testing,
    Known(Speed, u64),
    Failed,
}
/// Notícia da thread que lista ou testa os discos.
pub enum DiskNews {
    Listed(Vec<Connected>),
    /// O disco com este identificador foi testado.
    Tested(String, Option<Speed>),
}

pub struct MainWindow {
    pub hwnd: Cell<HWND>,
    frame: Frame,
    pub buttons: Buttons,
    pub network: NetworkPage,
    dest: Cell<HWND>,
    exclude: Cell<HWND>,
    /// Comando do fim da cópia.
    after: Cell<HWND>,
    /// A próxima cópia cria só as pastas. Não fica guardado, para não surpreender depois.
    folders_only: Cell<bool>,
    page: Cell<u16>,
    sources: RefCell<Vec<PathBuf>>,
    source_list: OnceCell<List>,
    history_list: OnceCell<List>,
    disks: RefCell<Vec<DiskRow>>,
    listing: Cell<bool>,
    auto_test: Cell<bool>,
    drop_area: Cell<RECT>,
    dest_area: Cell<RECT>,
    history_area: Cell<RECT>,
    exclude_area: Cell<Option<RECT>>,
    after_area: Cell<Option<RECT>>,
    scroll: Cell<i32>,
    content: Cell<i32>,
}
impl MainWindow {
    pub fn new() -> MainWindow {
        MainWindow {
            hwnd: Cell::new(null_mut()),
            frame: Frame::resizable(),
            buttons: Buttons::default(),
            network: NetworkPage::new(),
            dest: Cell::new(null_mut()),
            exclude: Cell::new(null_mut()),
            after: Cell::new(null_mut()),
            folders_only: Cell::new(false),
            page: Cell::new(PAGE_COPY),
            sources: RefCell::default(),
            source_list: OnceCell::new(),
            history_list: OnceCell::new(),
            disks: RefCell::default(),
            listing: Cell::new(false),
            auto_test: Cell::new(true),
            drop_area: Cell::default(),
            dest_area: Cell::default(),
            history_area: Cell::default(),
            exclude_area: Cell::default(),
            after_area: Cell::default(),
            scroll: Cell::new(0),
            content: Cell::new(0),
        }
    }
    /// Cria a janela, escondida, com todos os controles.
    pub fn create(&self) {
        let area = app::work_area();
        // SAFETY: sem ponteiros.
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() } as i32;
        let w = (900 * dpi / 96).min(area.right - area.left);
        let h = (780 * dpi / 96).min(area.bottom - area.top);
        // SAFETY: textos terminados em zero.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                win::wide(app::MAIN_CLASS).as_ptr(),
                win::wide("BeCopy").as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                (area.left + area.right - w) / 2,
                (area.top + area.bottom - h) / 2,
                w,
                h,
                null_mut(),
                null_mut(),
                win::instance(),
                null(),
            )
        };
        if hwnd.is_null() {
            return;
        }
        use_dpi(hwnd);
        let add = |id, text: &str, look, under| self.buttons.add(hwnd, id, text, look, under);
        for (id, text) in PAGES {
            add(id, text, Look::Nav, SIDE);
        }
        add(CLEAN_PICK, "Escolher pasta…", Look::Primary, BACK);
        add(FILES, "Arquivos…", Look::Normal, BACK);
        add(FOLDERS, "Pastas…", Look::Normal, BACK);
        add(PASTE, "Colar", Look::Normal, BACK);
        add(REMOVE, "Tirar", Look::Normal, BACK);
        add(CLEAR, "Limpar", Look::Normal, BACK);
        let _ = self.source_list.set(List::new(hwnd, SOURCES, "Itens a copiar", SOURCE_COLUMNS));
        let _ = self.history_list.set(List::new(hwnd, HISTORY, "Histórico", HISTORY_COLUMNS));
        let edit = |id| {
            let e = win::child(hwnd, &Child { class: "EDIT", text: "", style: ES_AUTOHSCROLL as u32, id });
            win::set_font(e, new_font(14, 400));
            e
        };
        self.dest.set(edit(DEST));
        // SAFETY: controle recém-criado.
        unsafe { SHAutoComplete(self.dest.get(), SHACF_FILESYS_DIRS | SHACF_AUTOSUGGEST_FORCE_ON) };
        add(FAVORITES, "Pastas favoritas", Look::Star, BACK);
        add(DEST_PICK, "Escolher…", Look::Normal, BACK);
        add(COPY, "Copiar", Look::Primary, BACK);
        add(MOVE, "Mover", Look::Normal, BACK);
        add(REVIEW, "Ver e editar a lista de arquivos antes de começar", Look::Check, BACK);
        add(REPEAT, "Fazer de novo…", Look::Normal, BACK);
        add(OPEN_DEST, "Abrir destino", Look::Normal, BACK);
        add(FORGET, "Tirar do histórico", Look::Normal, BACK);
        add(FORGET_ALL, "Limpar histórico", Look::Normal, BACK);
        add(FOLDERS_ONLY, "Só a estrutura de pastas, sem os arquivos", Look::Check, BACK);
        add(REPORT, "Ver relatório…", Look::Normal, BACK);
        add(HASH_FILES, "Arquivos…", Look::Normal, BACK);
        add(HASH_FOLDERS, "Pastas…", Look::Normal, BACK);
        add(CHECK, "Escolher a lista…", Look::Normal, BACK);
        add(ERASE_FILES, "Arquivos…", Look::Normal, BACK).danger.set(true);
        add(ERASE_FOLDERS, "Pastas…", Look::Normal, BACK).danger.set(true);
        let group = |ids: [u16; 3], texts: [&str; 3]| {
            ids.iter().zip(texts).for_each(|(id, t)| drop(add(*id, t, Look::Segment, BACK)));
        };
        let switch = |id, text: &str| drop(add(id, text, Look::Switch, BACK));
        // O texto dos interruptores não aparece, mas é o que os leitores de tela falam.
        switch(EXPLORER, "Usar nas cópias do Explorer");
        group(PACKAGES, ["Perguntar", "Deixar de fora", "Copiar tudo"]);
        switch(PURGE, "Ao mover, excluir os pacotes da origem");
        switch(BUILDS, "Tratar compilados como pacotes");
        group(DEDUP, ["Copiar todos", "Vincular", "Copiar só um"]);
        switch(EXPLORER_DEDUP, "Repetidos também nas cópias do Explorer");
        self.exclude.set(edit(EXCLUDE));
        let hint = win::wide("*.iso; temp");
        win::send(self.exclude.get(), EM_SETCUEBANNER, 1, hint.as_ptr() as LPARAM);
        win::set_text(self.exclude.get(), app().settings().exclude);
        switch(INSTALLERS, "Deixar instaladores de fora");
        switch(VERIFY, "Conferir depois de copiar");
        switch(QUEUE, "Fila de cópias");
        switch(LOCKED, "Copiar arquivos em uso");
        switch(PERMISSIONS, "Copiar as permissões");
        group(CHECKSUM, ["Não", "MD5", "SHA-256"]);
        self.after.set(edit(AFTER));
        let hint = win::wide("C:\\scripts\\fim.bat");
        win::send(self.after.get(), EM_SETCUEBANNER, 1, hint.as_ptr() as LPARAM);
        win::set_text(self.after.get(), app().settings().after);
        group(PROFILE, ["Leve", "Automático", "Máximo"]);
        switch(AUTO_TEST, "Testar os discos novos");
        for id in (DISK_FIRST..).take(DISKS_MAX) {
            add(id, "Testar", Look::Normal, BACK);
        }
        switch(KEEP_HISTORY, "Guardar o histórico das cópias");
        switch(AUTO_START, "Iniciar com o Windows");
        group(STARTUP, ["Na bandeja", "Minimizado", "A janela"]);
        add(NETWORK_SETUP, "Configurar…", Look::Normal, BACK);
        switch(EXPLORER_MENU, "Itens no botão direito do Explorer");
        add(RESET, "Restaurar o padrão", Look::Normal, BACK);
        for (id, text) in (TRAY_FIRST..).zip(TRAY_ITEMS) {
            add(id, text, Look::Check, BACK);
        }
        self.network.create(hwnd);
        app::hide_focus(hwnd);
        // SAFETY: sem ponteiros.
        unsafe { DragAcceptFiles(hwnd, 1) };
        self.hwnd.set(hwnd);
        frame::dark(hwnd);
        self.history_changed();
    }

    /// Abre a janela, se pedido em uma página específica.
    pub fn open(&self, page: Option<u16>, how: SHOW_WINDOW_CMD) {
        if let Some(p) = page {
            self.set_page(p);
        }
        self.refresh();
        let h = self.hwnd.get();
        let restore = win::minimized(h) && how == SW_SHOWNORMAL;
        win::show(h, if restore { SW_RESTORE } else { how });
        if how != SW_SHOWMINNOACTIVE {
            win::to_front(h);
        }
    }
    fn set_page(&self, page: u16) {
        self.page.set(page);
        self.scroll.set(0);
        if page == PAGE_OPTIONS {
            self.list_disks();
        }
        if page == PAGE_NETWORK {
            self.network.opened(false);
        }
    }
    /// Acrescenta itens a "Nova cópia", sem repetir.
    pub fn add_sources(&self, new: Vec<PathBuf>) {
        let key = |p: &PathBuf| p.to_string_lossy().to_lowercase();
        let mut all = self.sources.borrow_mut();
        for p in new {
            if !all.iter().any(|x| key(x) == key(&p)) {
                all.push(p);
            }
        }
        drop(all);
        self.sources_changed();
    }
    fn sources_changed(&self) {
        if let Some(l) = self.source_list.get() {
            l.set_count(self.sources.borrow().len());
            l.select_none();
        }
        self.refresh();
    }
    fn remove_sources(&self) {
        let Some(l) = self.source_list.get() else { return };
        let out: Vec<usize> = l.selected().collect();
        let mut i = 0;
        self.sources.borrow_mut().retain(|_| {
            i += 1;
            out.binary_search(&(i - 1)).is_err()
        });
        self.sources_changed();
    }
    /// O histórico ganhou ou perdeu linhas.
    pub fn history_changed(&self) {
        if let Some(l) = self.history_list.get() {
            l.set_count(app().history().records.len());
            l.select_none();
            self.refresh();
        }
    }
    /// A única operação selecionada no histórico, se for só uma.
    fn chosen_record(&self) -> Option<Record> {
        let l = self.history_list.get().filter(|l| l.selected_count() == 1)?;
        app().history().records.get(l.selected().next()?).cloned()
    }
    /// Leva uma operação do histórico para "Nova cópia". Quem decide copiar é a pessoa.
    fn repeat(&self) {
        let Some(r) = self.chosen_record().filter(Record::repeatable) else { return };
        win::set_text(self.dest.get(), join_destinations(&r.dests));
        *self.sources.borrow_mut() = r.sources;
        self.set_page(PAGE_COPY);
        self.sources_changed();
    }
    fn open_dest(&self) {
        let Some(dest) = self.chosen_record().and_then(|r| r.dests.into_iter().next()) else { return };
        if !dialogs::open_folder(self.hwnd.get(), &dest) {
            let msg = format!("Não foi possível abrir a pasta:\n{}", dest.display());
            win::message_box(self.hwnd.get(), &msg, MB_ICONINFORMATION);
        }
    }
    fn forget_selected(&self) {
        let Some(l) = self.history_list.get() else { return };
        let out: Vec<usize> = l.selected().collect();
        if !out.is_empty() {
            let mut i = 0;
            app().change_history(|h| {
                h.records.retain(|_| {
                    i += 1;
                    out.binary_search(&(i - 1)).is_err()
                });
            });
        }
    }
    fn forget_all(&self) {
        let ask = "Apagar todo o histórico? Os arquivos copiados não são afetados.";
        if win::message_box(self.hwnd.get(), ask, MB_YESNO | MB_ICONQUESTION) == IDYES {
            app().change_history(|h| h.records.clear());
        }
    }
    /// Menu com as pastas favoritas e a opção de guardar ou tirar a que está em "Destino".
    fn favorites_menu(&self) {
        let (settings, dest) = (app().settings(), self.destination());
        let dest = dest.map(|d| d.display().to_string());
        let menu = Menu::new();
        if settings.favorites.is_empty() {
            menu.item(0, "Nenhuma pasta favorita ainda", false, false);
        }
        menu.favorites(FAVORITE_FIRST, |f| dest.as_ref().is_some_and(|d| d.eq_ignore_ascii_case(f)));
        menu.line();
        match &dest {
            Some(d) if settings.is_favorite(d) => {
                menu.item(FAVORITE_TOGGLE, "Tirar o destino atual dos favoritos", false, true);
            }
            _ => {
                let room = dest.is_some() && settings.favorites.len() < FAVORITES_MAX;
                menu.item(FAVORITE_TOGGLE, "Guardar o destino atual nos favoritos", false, room);
            }
        }
        match (menu.choose(self.hwnd.get(), win::below(self.buttons.get(FAVORITES).hwnd)), dest) {
            (FAVORITE_TOGGLE, Some(d)) => app().change(|c| c.toggle_favorite(&d)),
            (id @ FAVORITE_FIRST.., _) => {
                if let Some(f) = settings.favorites.get(usize::from(id - FAVORITE_FIRST)) {
                    win::set_text(self.dest.get(), f);
                }
            }
            _ => {}
        }
    }
    /// "Copiar com BeCopy…" no Explorer: só falta escolher o destino.
    pub fn pick_dest(&self, files: Vec<PathBuf>, move_files: bool) {
        self.sources.borrow_mut().clear();
        self.open(Some(PAGE_COPY), SW_SHOWNORMAL);
        self.add_sources(files);
        if let Some(p) = dialogs::browse(self.hwnd.get(), true, false).first() {
            win::set_text(self.dest.get(), p);
            win::focus(self.buttons.get(if move_files { MOVE } else { COPY }).hwnd);
        }
    }
    pub fn refresh(&self) {
        self.sync();
        self.layout();
    }

    /// Leva as configurações para os controles. Chamar sempre que uma opção mudar.
    pub fn sync(&self) {
        let (b, c) = (&self.buttons, app().settings());
        let starts = win::runs_at_startup();
        let pick = |ids: [u16; 3], chosen: usize| {
            ids.iter().enumerate().for_each(|(i, id)| b.set_on(*id, i == chosen));
        };
        pick(PACKAGES, c.packages as usize);
        pick(DEDUP, c.dedup as usize);
        pick(PROFILE, c.profile as usize);
        pick(STARTUP, c.startup as usize);
        b.set_on(PURGE, c.purge && c.packages == Packages::Skip);
        b.set_on(BUILDS, c.builds);
        b.set_on(INSTALLERS, c.skip_installers);
        b.set_on(VERIFY, c.verify);
        b.set_on(REVIEW, c.review);
        b.set_on(KEEP_HISTORY, c.history);
        let dest = self.destination().map(|d| d.display().to_string());
        b.set_on(FAVORITES, dest.is_some_and(|d| c.is_favorite(&d)));
        b.set_on(LOCKED, c.locked_files);
        b.set_on(PERMISSIONS, c.permissions);
        let sums = [None, Some(Algorithm::Md5), Some(Algorithm::Sha256)];
        // Outro algoritmo, escolhido direto no arquivo de opções, não acende nenhum botão.
        pick(CHECKSUM, sums.iter().position(|a| *a == c.checksum).unwrap_or(sums.len()));
        b.set_on(FOLDERS_ONLY, self.folders_only.get());
        b.set_on(AUTO_TEST, self.auto_test.get());
        b.set_on(AUTO_START, starts);
        b.set_on(EXPLORER, c.explorer);
        b.set_on(EXPLORER_MENU, c.explorer_menu);
        b.set_on(EXPLORER_DEDUP, c.explorer_dedup && c.dedup != Dedup::Off);
        b.set_on(QUEUE, c.queue);
        b.get(EXPLORER).enable(has_extension() || c.explorer);
        b.get(EXPLORER_MENU).enable(has_extension() || c.explorer_menu);
        b.get(EXPLORER_DEDUP).enable(c.dedup != Dedup::Off);
        b.get(PURGE).enable(c.packages == Packages::Skip);
        b.get(BUILDS).enable(c.packages != Packages::Copy);
        STARTUP.iter().for_each(|id| b.get(*id).enable(starts));
        for (i, id) in (TRAY_FIRST..).take(TRAY_ITEMS.len()).enumerate() {
            b.set_on(id, c.tray_menu >> i & 1 == 1);
        }
        for (id, _) in PAGES {
            b.set_on(id, id == self.page.get());
        }
        for (id, d) in (DISK_FIRST..).zip(self.disks.borrow().iter()) {
            let (label, free) = match d.state {
                DiskState::Waiting => ("Na fila", false),
                DiskState::Testing => ("Testando…", false),
                _ => ("Testar", true),
            };
            b.get(id).set_label(label, "");
            b.get(id).enable(free);
        }
        let any = !self.sources.borrow().is_empty();
        let ready = any && !self.destinations().is_empty();
        b.get(COPY).enable(ready);
        b.get(MOVE).enable(ready && !self.folders_only.get());
        b.get(CLEAR).enable(any);
        self.sync_lists();
        win::invalidate(self.hwnd.get());
    }
    /// Botões que dependem da seleção nas listas.
    fn sync_lists(&self) {
        let b = &self.buttons;
        let some = |l: &OnceCell<List>| l.get().is_some_and(|l| l.selected_count() > 0);
        b.get(REMOVE).enable(some(&self.source_list));
        b.get(FORGET).enable(some(&self.history_list));
        let chosen = self.chosen_record();
        b.get(REPEAT).enable(chosen.as_ref().is_some_and(Record::repeatable));
        b.get(OPEN_DEST).enable(chosen.is_some_and(|r| r.action != Action::Clean));
        b.get(FORGET_ALL).enable(!app().history().records.is_empty());
    }
    /// O destino, se for um só. Os favoritos são guardados um a um.
    fn destination(&self) -> Option<PathBuf> {
        <[PathBuf; 1]>::try_from(self.destinations()).ok().map(|[d]| d)
    }
    /// Os destinos escritos no campo, separados por ponto e vírgula.
    fn destinations(&self) -> Vec<PathBuf> {
        split_destinations(&win::text(self.dest.get()), |p| p.is_dir())
    }

    // ------------------------------------------------------------ montagem

    fn rows(&self) -> Vec<Row> {
        let row = |title: &str, sub: &str, ids: &[u16]| Row {
            title: title.into(),
            sub: sub.into(),
            ids: ids.to_vec(),
        };
        let missing = "Falta o arquivo becopy_explorer.dll na pasta do programa";
        let explorer = |sub| if has_extension() { sub } else { missing };
        let mut rows = vec![
            row(
                "Usar nas cópias do Explorer",
                explorer("Ctrl+V e arrastar no Explorer passam a usar o BeCopy"),
                &[EXPLORER],
            ),
            row("Pastas de pacotes", "node_modules, .venv, vendor e similares", &PACKAGES),
            row(
                "Ao mover, excluir os pacotes da origem",
                "Exclusão definitiva dos que ficaram de fora, só se tudo der certo",
                &[PURGE],
            ),
            row(
                "Tratar compilados como pacotes",
                "target, dist, build, bin/obj e .next, só ao lado do arquivo do projeto",
                &[BUILDS],
            ),
            row("Arquivos repetidos", "Se vinculados, editar um altera os outros", &DEDUP),
            row(
                "Repetidos também nas cópias do Explorer",
                "Desligado, o Ctrl+V copia todos os arquivos, como o Windows",
                &[EXPLORER_DEDUP],
            ),
            row(
                "Deixar de fora nas cópias desta janela",
                "Instaladores (.msi, setup.exe) e outros nomes ou curingas",
                &[INSTALLERS],
            ),
            row("Conferir depois de copiar", "Relê o destino e compara. Mover sempre confere", &[VERIFY]),
            row("Fila de cópias", "Uma cópia espera a outra terminar, em vez de disputar o disco", &[QUEUE]),
            row(
                "Copiar arquivos em uso",
                "Se houver algum, o Windows pede permissão de administrador no fim",
                &[LOCKED],
            ),
            row(
                "Copiar as permissões",
                "Quem pode abrir e alterar cada item, só em discos NTFS",
                &[PERMISSIONS],
            ),
            row("Gravar checksums no destino", "Um arquivo com o hash de tudo o que foi copiado", &CHECKSUM),
            row("Ao terminar, executar", "O resultado vai na variável BECOPY_STATUS", &[]),
            row("Desempenho", "Quanto do processador e da memória a cópia pode usar", &PROFILE),
            row(
                "Testar os discos novos",
                "Mede a leitura em segundo plano ao copiar. Não grava nada no disco",
                &[AUTO_TEST],
            ),
        ];
        rows.extend((DISK_FIRST..).zip(self.disks.borrow().iter()).map(|(id, d)| {
            let name = d.disk.info.identity.as_ref().map_or("", |i| &i.name);
            let places: Vec<String> = d.disk.volumes.iter().map(|v| v.display().to_string()).collect();
            Row {
                title: format!("{}  ·  {name}", places.join(" ")),
                sub: format!("{}  ·  {}", disk(d.disk.info.kind), d.state.describe()),
                ids: vec![id],
            }
        }));
        rows.extend([
            row(
                "Guardar o histórico das cópias",
                "Só neste computador: data, itens escolhidos, destino e resultado",
                &[KEEP_HISTORY],
            ),
            row("Rede local", &self.network.summary(), &[NETWORK_SETUP]),
            row("Iniciar com o Windows", "Fica pronto na bandeja desde o login", &[AUTO_START]),
            row(
                "Ao iniciar com o Windows, abrir",
                "Pelo ícone do programa, a janela sempre aparece",
                &STARTUP,
            ),
            row(
                "Itens no botão direito do Explorer",
                explorer("“Copiar com BeCopy…” e “Mover com BeCopy…”"),
                &[EXPLORER_MENU],
            ),
        ]);
        rows
    }
    /// Largura de um controle da página Opções.
    fn control_width(&self, id: u16) -> i32 {
        let b = self.buttons.get(id);
        if b.look == Look::Switch { s(44) } else { b.width() }
    }
    /// Posiciona os controles conforme a página aberta.
    pub fn layout(&self) {
        let hwnd = self.hwnd.get();
        if hwnd.is_null() {
            return;
        }
        use_dpi(hwnd);
        let (b, page) = (&self.buttons, self.page.get());
        let r = win::client(hwnd);
        let (w, h) = (r.right, r.bottom);
        let (side, bar, button) = (s(SIDE_WIDTH), s(BAR), s(32));
        let (left, right) = (side + s(PAD), w - s(PAD));
        let mut y = bar + s(14);
        for (id, _) in PAGES {
            b.place(id, s(8), y, side - s(16), s(34), true);
            y += s(36);
        }

        // Nova cópia
        let on = page == PAGE_COPY;
        let drop_area = rect(left, bar + s(66), right, bar + s(216));
        self.drop_area.set(drop_area);
        let (mut x, mut y) = (left, drop_area.bottom + s(10));
        if let Some(l) = self.source_list.get() {
            if on && l.count() > 0 {
                let k = s(6);
                l.place(rect(left + k, drop_area.top + k, right - k, drop_area.bottom - k));
            } else {
                l.hide();
            }
        }
        for id in [FILES, FOLDERS, PASTE, REMOVE, CLEAR] {
            let bw = b.get(id).width();
            b.place(id, x, y, bw, button, on);
            x += bw + s(6);
        }
        y += s(74);
        let pick = b.get(DEST_PICK).width();
        let dest = rect(left, y, right - pick - button - s(12), y + button);
        b.place(FAVORITES, dest.right + s(4), y, button, button, on);
        self.dest_area.set(dest);
        b.place(DEST_PICK, right - pick, y, pick, button, on);
        let edit = s(20);
        let inside = dest.right - dest.left - s(20);
        win::place(self.dest.get(), left + s(10), y + (button - edit) / 2, inside, edit, on);
        y += s(56);
        b.place(COPY, left, y, s(130), s(38), on);
        b.place(MOVE, left + s(138), y, s(130), s(38), on);
        b.place(REVIEW, left, y + s(48), b.get(REVIEW).width(), s(28), on);
        b.place(FOLDERS_ONLY, left, y + s(78), b.get(FOLDERS_ONLY).width(), s(28), on);

        // Histórico
        let on = page == PAGE_HISTORY;
        self.history_area.set(rect(left, bar + s(60), right, h - s(72)));
        if let Some(l) = self.history_list.get() {
            let r = self.history_area.get();
            if on && l.count() > 0 {
                l.place(rect(r.left + 1, r.top + 1, r.right - 2, r.bottom - 2));
            } else {
                l.hide();
            }
        }
        let mut x = left;
        for id in [REPEAT, OPEN_DEST, FORGET] {
            let bw = b.get(id).width();
            b.place(id, x, h - s(56), bw, button, on);
            x += bw + s(6);
        }
        let bw = b.get(FORGET_ALL).width();
        b.place(FORGET_ALL, right - bw, h - s(56), bw, button, on);

        self.network.layout(page == PAGE_NETWORK, rect(side, bar, w, h));

        // Ferramentas
        let mut top = bar + s(60);
        for (_, _, ids) in TOOLS {
            let mut x = left;
            for id in ids {
                let bw = b.get(*id).width();
                b.place(*id, x, top + s(76), bw, button, page == PAGE_TOOLS);
                x += bw + s(6);
            }
            top += s(TOOL_HEIGHT);
        }

        // Limpar pacotes
        let on = page == PAGE_CLEAN;
        b.place(CLEAN_PICK, left, bar + s(150), b.get(CLEAN_PICK).width(), s(38), on);
        let report = b.get(REPORT).width();
        let on =
            (on || page == PAGE_COPY || page == PAGE_TOOLS) && app().last().is_some_and(|l| l.has_report());
        b.place(REPORT, right - report, h - s(56), report, button, on);

        // Opções
        let on = page == PAGE_OPTIONS;
        let (rows, top, row) = (self.rows(), bar + s(60), s(ROW));
        self.content.set(rows.len() as i32 * row + s(60));
        self.scroll.set(self.scroll.get().clamp(0, (self.content.get() - (h - top)).max(0)));
        let mut y = top - self.scroll.get();
        self.exclude_area.set(None);
        self.after_area.set(None);
        for item in &rows {
            let show = on && y + s(14) >= top && y + row <= h;
            let middle = y + (row - s(30)) / 2;
            let mut x = right;
            for id in item.ids.iter().rev() {
                let bw = self.control_width(*id);
                x -= bw;
                b.place(*id, x, middle, bw, s(30), show);
            }
            if item.ids.is_empty() {
                let area = rect(right - s(AFTER_WIDTH), middle, right, middle + s(30));
                self.after_area.set(show.then_some(area));
                let inside = s(AFTER_WIDTH - 16);
                win::place(self.after.get(), area.left + s(8), middle + s(5), inside, edit, show);
            } else if item.ids[0] == INSTALLERS {
                let area = rect(x - s(162), middle, x - s(12), middle + s(30));
                self.exclude_area.set(show.then_some(area));
                win::place(self.exclude.get(), area.left + s(8), middle + s(5), s(134), edit, show);
            }
            y += row;
        }
        for id in (DISK_FIRST..).take(DISKS_MAX).skip(self.disks.borrow().len()) {
            win::show(b.get(id).hwnd, SW_HIDE);
        }
        let show = on && y + s(14) + button <= h;
        b.place(RESET, left, y + s(14), b.get(RESET).width(), button, show);

        // Menu da bandeja
        let mut y = bar + s(108);
        for id in (TRAY_FIRST..).take(TRAY_ITEMS.len()) {
            b.place(id, left, y, s(420), s(30), page == PAGE_TRAY);
            y += s(36);
        }
        win::invalidate(hwnd);
    }

    // ------------------------------------------------------------ desenho

    /// Desenha o que não é controle.
    fn paint(&self, c: &Canvas, r: RECT) {
        let (side, top) = (s(SIDE_WIDTH), s(BAR));
        let (left, right) = (side + s(PAD), r.right - s(PAD));
        let page = self.page.get();
        let busy = rect(left, r.bottom - s(56), right - s(150), r.bottom - s(24));
        match page {
            PAGE_COPY => {
                self.paint_copy(c, left, right);
                c.text(&app().busy_text(), busy, Font::Text, MUTED, LEFT);
            }
            PAGE_HISTORY => {
                let area = self.history_area.get();
                c.round(area, s(4), FIELD, Some(LINE));
                if app().history().records.is_empty() {
                    c.text("As cópias que terminarem aparecem aqui", area, Font::Text, MUTED, CENTER);
                }
            }
            PAGE_NETWORK => self.network.paint(c, rect(side, top, r.right, r.bottom)),
            PAGE_CLEAN => {
                let help = "Escolha uma pasta para localizar node_modules, .venv, __pycache__, vendor e \
                            similares dentro dela. Você vê a lista e o tamanho antes de confirmar a exclusão.";
                c.text(help, rect(left, top + s(52), right, top + s(100)), Font::Text, MUTED, WRAP);
                c.text(&app().busy_text(), busy, Font::Text, MUTED, LEFT);
            }
            PAGE_OPTIONS => self.paint_options(c, r, left, right),
            PAGE_TOOLS => {
                let mut y = top + s(60);
                for (title, help, _) in TOOLS {
                    c.text(title, rect(left, y, right, y + s(24)), Font::Bold, INK, LEFT);
                    c.text(help, rect(left, y + s(26), right, y + s(68)), Font::Text, MUTED, WRAP);
                    y += s(TOOL_HEIGHT);
                }
                c.text(&app().busy_text(), busy, Font::Text, MUTED, LEFT);
            }
            _ => {
                let help = "Escolha o que aparece ao clicar com o botão direito no ícone ao lado do relógio.";
                c.text(help, rect(left, top + s(52), right, top + s(82)), Font::Text, MUTED, LEFT);
            }
        }
        let title = PAGES.iter().find(|p| p.0 == page).map_or("", |p| p.1);
        c.text(title, rect(left, top + s(16), right, top + s(48)), Font::Head, INK, LEFT);
        c.fill(rect(0, top, side, r.bottom), SIDE);
        c.fill(rect(side - 1, top, side, r.bottom), LINE);
        self.frame.draw(self.hwnd.get(), c, r, "BeCopy");
    }
    fn paint_copy(&self, c: &Canvas, left: i32, right: i32) {
        let area = self.drop_area.get();
        c.round(area, s(8), FIELD, None);
        c.outline(area, EDGE, s(1).max(1), true);
        let sources = self.sources.borrow();
        if sources.is_empty() {
            let above = RECT { bottom: area.bottom - s(22), ..area };
            c.text("Arraste arquivos e pastas para cá", above, Font::Text, INK, CENTER);
            let below = RECT { top: area.top + s(24), ..area };
            c.text("ou use os botões abaixo", below, Font::Small, MUTED, CENTER);
        }
        let dest = self.dest_area.get();
        let label = "Destino. Para copiar para vários ao mesmo tempo, separe com ponto e vírgula";
        c.text(label, rect(left, dest.top - s(26), right, dest.top - s(2)), Font::Small, MUTED, LEFT);
        c.round(dest, s(6), FIELD, Some(LINE));
        let settings = app().settings();
        let packages = ["pergunta antes", "ficam de fora", "copia tudo"][settings.packages as usize];
        let twins = ["copia todos", "vincula", "copia só um"][settings.dedup as usize];
        for (y, t) in [(24, format!("Pacotes: {packages}")), (42, format!("Repetidos: {twins}"))] {
            let y = dest.bottom + s(y);
            c.text(&t, rect(left + s(290), y, right, y + s(19)), Font::Small, MUTED, LEFT);
        }
    }
    fn paint_options(&self, c: &Canvas, r: RECT, left: i32, right: i32) {
        let (top, row) = (s(BAR) + s(60), s(ROW));
        c.clipped(rect(s(SIDE_WIDTH), top - s(4), r.right, r.bottom), || {
            let mut y = top - self.scroll.get();
            for item in self.rows() {
                let mut used: i32 = item.ids.iter().map(|id| self.control_width(*id)).sum();
                match item.ids.first() {
                    None => used = s(AFTER_WIDTH),
                    Some(&INSTALLERS) => used += s(170),
                    _ => {}
                }
                let edge = right - used - s(12);
                // O botão de um disco em teste fica desligado, mas a linha continua valendo.
                let off = |id: &u16| *id < DISK_FIRST && !self.buttons.get(*id).enabled();
                let live = !item.ids.first().is_some_and(off);
                let ink = if live { INK } else { OFF };
                c.text(&item.title, rect(left, y + s(7), edge, y + s(28)), Font::Text, ink, LEFT);
                c.text(&item.sub, rect(left, y + s(27), edge, y + s(46)), Font::Small, MUTED, LEFT);
                c.fill(rect(left, y + row - 1, right, y + row), LINE);
                y += row;
            }
        });
        for area in [self.exclude_area.get(), self.after_area.get()].into_iter().flatten() {
            c.round(area, s(6), FIELD, Some(LINE));
        }
        let (view, content) = (r.bottom - top, self.content.get());
        if content > view {
            let h = s(30).max(view * view / content);
            let y = top + (view - h) * self.scroll.get() / (content - view);
            c.round(rect(r.right - s(9), y, r.right - s(4), y + h), s(2), EDGE, None);
        }
    }

    // ------------------------------------------------------------ discos

    /// Lista os discos em outra thread: um HD parado pode demorar segundos para responder.
    fn list_disks(&self) {
        let testing = self.disks.borrow().iter().any(|d| d.state.busy());
        if !testing && !self.listing.replace(true) {
            app::in_background(|| DiskNews::Listed(disks::connected()));
        }
    }
    pub fn disk_news(&self, news: DiskNews) {
        match news {
            DiskNews::Listed(found) => {
                self.listing.set(false);
                let catalog =
                    Catalog::default_path().and_then(|p| Catalog::load(&p).ok()).unwrap_or_default();
                self.auto_test.set(catalog.auto_test);
                let rows = found.into_iter().take(DISKS_MAX).map(|disk| {
                    let state = catalog.get(&disk.info).map_or(DiskState::Unknown, |k| {
                        let days = k.tested.elapsed().map_or(0, |t| t.as_secs() / 86_400);
                        DiskState::Known(k.speed, days)
                    });
                    DiskRow { disk, state }
                });
                *self.disks.borrow_mut() = rows.collect();
            }
            DiskNews::Tested(key, speed) => {
                for d in self.disks.borrow_mut().iter_mut().filter(|d| d.key() == Some(&key)) {
                    d.state = speed.map_or(DiskState::Failed, |s| DiskState::Known(s, 0));
                }
                self.test_next();
            }
        }
        self.refresh();
    }
    /// Testa um disco por vez, para um não atrapalhar a medida do outro.
    fn test_next(&self) {
        let mut all = self.disks.borrow_mut();
        if all.iter().any(|d| matches!(d.state, DiskState::Testing)) {
            return;
        }
        let Some(d) = all.iter_mut().find(|d| matches!(d.state, DiskState::Waiting)) else { return };
        d.state = DiskState::Testing;
        let (disk, key) = (d.disk.clone(), d.key().cloned().unwrap_or_default());
        app::in_background(move || {
            let speed = becopy::measure(&disk.volumes, &AtomicBool::new(false));
            if let (Some(s), Some(path)) = (speed, Catalog::default_path()) {
                // Sem conseguir gravar, a medida ainda aparece na tela e o disco será testado depois.
                let _ = Catalog::update(&path, |c| c.put(&disk.info, s));
            }
            DiskNews::Tested(key, speed)
        });
    }
    fn set_auto_test(&self, on: bool) {
        let saved = Catalog::default_path().map(|p| Catalog::update(&p, |c| c.auto_test = on));
        if matches!(saved, Some(Ok(()))) {
            self.auto_test.set(on);
        }
    }

    // ------------------------------------------------------------ mensagens

    pub fn message(&self, h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if let Some(r) = self.frame.message(h, m, w, l) {
            return r;
        }
        match m {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                paint(h, |c, r| self.paint(c, r));
                return 0;
            }
            WM_DRAWITEM => {
                use_dpi(h);
                if self.buttons.draw(l) || self.network.draw(l) {
                    return 1;
                }
            }
            WM_CTLCOLOREDIT => return field_colors(w as _),
            WM_NOTIFY => return self.notified(l),
            WM_COMMAND => {
                let (id, event) = (w as u16, (w >> 16) as u32);
                // Enter chega aqui como um clique em IDOK.
                if u32::from(id) == IDOK as u32 && self.page.get() == PAGE_NETWORK {
                    self.network.enter_pressed();
                    return 0;
                }
                if self.network.command(w) {
                    return 0;
                }
                if event == EN_CHANGE && !self.hwnd.get().is_null() {
                    match id {
                        DEST => self.sync(),
                        EXCLUDE => {
                            let text = win::text(self.exclude.get());
                            app().change(|c| c.exclude = text);
                        }
                        AFTER => {
                            let text = win::text(self.after.get());
                            app().change(|c| c.after = text);
                        }
                        _ => {}
                    }
                } else if let Some(id) = self.buttons.clicked(w) {
                    self.command(id);
                }
                return 0;
            }
            WM_SIZE => {
                if w as u32 != SIZE_MINIMIZED {
                    self.layout();
                }
                return 0;
            }
            WM_MOUSEWHEEL => {
                if self.page.get() == PAGE_OPTIONS {
                    let notches = i32::from((w >> 16) as i16);
                    self.scroll.set(self.scroll.get() - notches * s(ROW) / WHEEL_DELTA as i32);
                    self.layout();
                }
                return 0;
            }
            WM_GETMINMAXINFO => {
                use_dpi(h);
                // SAFETY: nesta mensagem, `l` aponta para esta estrutura.
                unsafe { (*(l as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: s(860), y: s(560) } };
                return 0;
            }
            WM_DPICHANGED => {
                app::apply_dpi(h, l);
                for e in [self.dest.get(), self.exclude.get(), self.after.get()] {
                    let old = win::send(e, WM_GETFONT, 0, 0) as win::HFONT;
                    win::set_font(e, new_font(14, 400));
                    delete_font(old);
                }
                [&self.source_list, &self.history_list].iter().filter_map(|l| l.get()).for_each(List::scale);
                self.network.scale();
                self.layout();
                return 0;
            }
            WM_DROPFILES => {
                self.dropped(w);
                return 0;
            }
            WM_CLOSE => {
                win::show(h, SW_HIDE);
                app().tray_notice();
                return 0;
            }
            _ => {}
        }
        win::default_proc(h, m, w, l)
    }
    /// Avisos das listas de itens e do histórico.
    fn notified(&self, l: LPARAM) -> LRESULT {
        if let Some(answer) = self.network.notify(l) {
            return answer;
        }
        let source = |row: usize, _| {
            let all = self.sources.borrow();
            (all.get(row).map_or(String::new(), |p| p.display().to_string()), INK)
        };
        if let Some((answer, event)) = self.source_list.get().and_then(|s| s.notify(l, source)) {
            match event {
                Some(Event::Selected) => self.sync_lists(),
                Some(Event::Delete) => self.remove_sources(),
                _ => {}
            }
            return answer;
        }
        let record = |row: usize, column| {
            let history = app().history();
            history.records.get(row).map_or((String::new(), INK), |r| record_cell(r, column))
        };
        let Some((answer, event)) = self.history_list.get().and_then(|h| h.notify(l, record)) else {
            return 0;
        };
        match event {
            Some(Event::Selected) => self.sync_lists(),
            Some(Event::Open(_)) => self.repeat(),
            Some(Event::Delete) => self.forget_selected(),
            _ => {}
        }
        answer
    }
    /// Arquivos arrastados para a janela. Pastas soltas sobre "Destino" viram o destino.
    fn dropped(&self, w: WPARAM) {
        let (files, p) = dialogs::dropped(w);
        // SAFETY: ponteiro válido.
        let on_dest = unsafe { PtInRect(&self.dest_area.get(), p) } != 0;
        if self.page.get() != PAGE_COPY {
            self.set_page(PAGE_COPY);
            self.layout();
        } else if on_dest && files.iter().all(|f| f.is_dir()) {
            return win::set_text(self.dest.get(), join_destinations(&files));
        }
        self.add_sources(files);
        win::to_front(self.hwnd.get());
    }
    /// Trata o clique em um botão. O menu da bandeja usa os mesmos identificadores.
    pub fn command(&self, id: u16) {
        let h = self.hwnd.get();
        let change = |f: &dyn Fn(&mut Settings)| app().change(|c| f(c));
        match id {
            _ if PAGES.iter().any(|p| p.0 == id) => {
                self.set_page(id);
                self.layout();
            }
            NETWORK_SETUP => {
                self.set_page(PAGE_NETWORK);
                self.network.command(SHARE.into());
            }
            CLEAN_PICK => {
                let roots = dialogs::browse(h, true, true);
                if !roots.is_empty() {
                    app().clean(roots);
                }
            }
            FILES => self.add_sources(dialogs::browse(h, false, true)),
            FOLDERS => self.add_sources(dialogs::browse(h, true, true)),
            PASTE => match dialogs::clipboard_files(app().hub()) {
                Some((files, _)) => self.add_sources(files),
                None => {
                    let msg = "Não há arquivos copiados. Selecione os arquivos no Explorer, use Ctrl+C e \
                               tente de novo.";
                    win::message_box(h, msg, MB_ICONINFORMATION);
                }
            },
            REMOVE => self.remove_sources(),
            CLEAR => {
                self.sources.borrow_mut().clear();
                self.sources_changed();
            }
            FAVORITES => self.favorites_menu(),
            REPEAT => self.repeat(),
            OPEN_DEST => self.open_dest(),
            FORGET => self.forget_selected(),
            FORGET_ALL => self.forget_all(),
            DEST_PICK => {
                let picked = dialogs::browse(h, true, true);
                if !picked.is_empty() {
                    win::set_text(self.dest.get(), join_destinations(&picked));
                }
            }
            COPY | MOVE => {
                let mut dests = self.destinations();
                if dests.is_empty() {
                    return;
                }
                let dest = dests.remove(0);
                let sources = std::mem::take(&mut *self.sources.borrow_mut());
                self.sources_changed();
                if !sources.is_empty() {
                    let review = app().settings().review;
                    let folders_only = self.folders_only.take();
                    app().copy(sources, dest, id == MOVE, review, |o| {
                        o.also = dests;
                        o.folders_only = folders_only;
                    });
                }
            }
            FOLDERS_ONLY => self.folders_only.set(!self.folders_only.get()),
            HASH_FILES | HASH_FOLDERS => {
                let roots = dialogs::browse(h, id == HASH_FOLDERS, true);
                if !roots.is_empty() {
                    app().start_tool(Request::Hash { roots, algorithm: Algorithm::default() });
                }
            }
            CHECK => {
                if let Some(file) = dialogs::browse_checksum(h) {
                    app().start_tool(Request::Check { file });
                }
            }
            ERASE_FILES | ERASE_FOLDERS => {
                let roots = dialogs::browse(h, id == ERASE_FOLDERS, true);
                if !roots.is_empty() {
                    app().start_tool(Request::Erase { roots, passes: 1 });
                }
            }
            REPORT => {
                if let Some(l) = app().last() {
                    l.show(true);
                }
            }
            PURGE => change(&|c| c.purge = !c.purge),
            BUILDS => change(&|c| c.builds = !c.builds),
            INSTALLERS => change(&|c| c.skip_installers = !c.skip_installers),
            VERIFY => change(&|c| c.verify = !c.verify),
            EXPLORER => app().set_explorer(|c| c.explorer = !c.explorer),
            EXPLORER_MENU => app().set_explorer(|c| c.explorer_menu = !c.explorer_menu),
            EXPLORER_DEDUP => change(&|c| c.explorer_dedup = !c.explorer_dedup),
            QUEUE => {
                change(&|c| c.queue = !c.queue);
                if !app().settings().queue {
                    app().windows().iter().filter(|w| w.active()).for_each(|w| w.start_now());
                }
            }
            REVIEW => change(&|c| c.review = !c.review),
            KEEP_HISTORY => change(&|c| c.history = !c.history),
            LOCKED => change(&|c| c.locked_files = !c.locked_files),
            PERMISSIONS => change(&|c| c.permissions = !c.permissions),
            AUTO_START => win::set_runs_at_startup(!win::runs_at_startup()),
            AUTO_TEST => self.set_auto_test(!self.auto_test.get()),
            RESET => self.reset(),
            _ => self.choose(id),
        }
        self.sync();
    }
    /// Botões que fazem parte de um grupo.
    fn choose(&self, id: u16) {
        let at = |ids: [u16; 3]| ids.iter().position(|x| *x == id);
        if let Some(i) = at(PACKAGES) {
            app().change(|c| c.packages = [Packages::Ask, Packages::Skip, Packages::Copy][i]);
        } else if let Some(i) = at(DEDUP) {
            app().change(|c| c.dedup = [Dedup::Off, Dedup::Link, Dedup::Skip][i]);
        } else if let Some(i) = at(PROFILE) {
            let profile = [Profile::Light, Profile::Auto, Profile::Max][i];
            app().change(|c| c.profile = profile);
            app().windows().iter().filter(|w| w.active()).for_each(|w| w.set_profile(profile));
        } else if let Some(i) = at(CHECKSUM) {
            app().change(|c| c.checksum = [None, Some(Algorithm::Md5), Some(Algorithm::Sha256)][i]);
        } else if let Some(i) = at(STARTUP) {
            app().change(|c| c.startup = [Startup::Tray, Startup::Minimized, Startup::Window][i]);
        } else if let Some(i) = id.checked_sub(DISK_FIRST).map(usize::from) {
            if let Some(d) = self.disks.borrow_mut().get_mut(i) {
                d.state = DiskState::Waiting;
            }
            self.test_next();
            self.refresh();
        } else if let Some(i) = id.checked_sub(TRAY_FIRST) {
            app().change(|c| c.tray_menu ^= 1 << i);
        }
    }
    fn reset(&self) {
        let ask = "Voltar todas as opções ao padrão?";
        if win::message_box(self.hwnd.get(), ask, MB_YESNO | MB_ICONQUESTION) == IDYES {
            // O aviso da bandeja não é uma opção: quem já viu não precisa ver de novo. Os favoritos
            // também não.
            app().set_explorer(|c| {
                let favorites = std::mem::take(&mut c.favorites);
                *c = Settings { tray_notice: c.tray_notice, favorites, ..Settings::default() };
            });
            win::set_text(self.exclude.get(), "");
            win::set_text(self.after.get(), "");
            win::set_runs_at_startup(false);
            self.network.reset();
            self.set_auto_test(true);
        }
    }
    /// Pedido de limpeza, para a janela e para a linha de comando.
    pub fn clean_request(roots: Vec<PathBuf>) -> Request {
        Request::Clean { roots, builds: app().settings().builds }
    }
}
/// A DLL da extensão está junto do programa?
fn has_extension() -> bool {
    thread_local!(static FOUND: bool = std::env::current_exe()
        .is_ok_and(|p| p.with_file_name(explorer::LIBRARY).is_file()));
    FOUND.with(|f| *f)
}
/// O que o histórico mostra em uma célula.
fn record_cell(r: &Record, column: usize) -> Content {
    let files = plural(r.files, "arquivo", "arquivos");
    match column {
        0 => (win::when(r.when), MUTED),
        1 => {
            let name = |p: &PathBuf| {
                p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
            };
            let mut what = r.sources.first().map(name).unwrap_or_default();
            if r.source_count > 1 {
                what += &format!(" e mais {}", r.source_count - 1);
            }
            let dest = join_destinations(&r.dests);
            let text = match r.action {
                Action::Copy => format!("Copiou {what} para {dest}"),
                Action::Move => format!("Moveu {what} para {dest}"),
                Action::Fetch => {
                    let from = r.sources.first().and_then(|p| p.iter().next()).unwrap_or_default();
                    format!("Copiou {what} de {} para {dest}", from.display())
                }
                Action::Clean => format!("Limpou pacotes de {what}"),
            };
            (text, INK)
        }
        _ => match r.outcome {
            Outcome::Cancelled => (format!("Cancelado após {files}"), AMBER),
            Outcome::Failed => (format!("{files}, {}", plural(r.failed, "falha", "falhas")), RED),
            Outcome::Done => (format!("{files}, {}", bytes(r.bytes)), GREEN),
        },
    }
}
fn join_destinations(all: &[PathBuf]) -> String {
    all.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("; ")
}
/// Separa os destinos por ponto e vírgula. O Windows aceita esse caractere em nomes, então um texto
/// que já é uma pasta vale inteiro.
fn split_destinations(text: &str, exists: impl Fn(&std::path::Path) -> bool) -> Vec<PathBuf> {
    // Caminhos colados costumam vir entre aspas.
    let clean = |t: &str| {
        let t = t.trim_matches(|c: char| c.is_whitespace() || c == '"');
        // "D:" sozinho seria a pasta atual do disco D.
        let root = if t.len() == 2 && t.ends_with(':') { "\\" } else { "" };
        (!t.is_empty()).then(|| PathBuf::from(format!("{t}{root}")))
    };
    if let Some(whole) = clean(text)
        && exists(&whole)
    {
        return vec![whole];
    }
    text.split(';').filter_map(clean).collect()
}

impl DiskRow {
    fn key(&self) -> Option<&String> {
        self.disk.info.identity.as_ref().map(|i| &i.key)
    }
}
impl DiskState {
    fn busy(self) -> bool {
        matches!(self, DiskState::Waiting | DiskState::Testing)
    }
    fn describe(self) -> String {
        match self {
            DiskState::Unknown => "ainda não testado".into(),
            DiskState::Waiting => "esperando a vez".into(),
            DiskState::Testing => "medindo a leitura, leva poucos segundos".into(),
            DiskState::Failed => "não deu para testar: faltam uns 256 MB em arquivos legíveis".into(),
            DiskState::Known(s, days) => {
                let age =
                    if days == 0 { "hoje".into() } else { format!("há {}", plural(days, "dia", "dias")) };
                let threads = plural(s.threads as u64, "thread", "threads");
                format!("{}/s em sequência, rende até {threads}, testado {age}", bytes(s.sequential))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_destinations_in_one_field() {
        let split = |t: &str| split_destinations(t, |p| p.to_str() == Some(r"C:\a;b"));
        let paths = |all: &[&str]| all.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(split(r#" "C:\um dois" ; D: ;; E:\x "#), paths(&[r"C:\um dois", r"D:\", r"E:\x"]));
        assert_eq!(split(r"C:\a;b"), paths(&[r"C:\a;b"]));
        assert!(split(" ; ").is_empty());
        assert_eq!(split(&join_destinations(&paths(&["a", "b"]))), paths(&["a", "b"]));
    }
}

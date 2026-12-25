//! Página Rede: os computadores com BeCopy, as pastas deles e o que este compartilha.
//!
//! Nada que depende da rede roda na thread da interface. Cada pedido leva um número, e só a resposta
//! do último vale: quem clicou em outra coisa não quer ver a anterior chegar.

use crate::app::{self, app};
use crate::controls::{Buttons, Look};
use crate::dialogs;
use crate::frame::BAR;
use crate::list::{Column, Content, Event, List};
use crate::theme::*;
use crate::win::{self, Child, HWND, LPARAM, LRESULT, RECT, WPARAM};
use becopy::net::client::{Host, Item, Listing, Remote, split_address};
use becopy::net::config::{Config, PASSWORD_MIN, Secret};
use becopy::net::discovery::{self, Computer};
use becopy::net::server::Service;
use becopy::net::{NetError, Source, computer_name};
use becopy::text::{bytes, plural};
use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use windows_sys::Win32::UI::Controls::{EM_SETCUEBANNER, EM_SETPASSWORDCHAR};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const BROWSE: u16 = 400;
pub const SHARE: u16 = 401;
const UP: u16 = 402;
const ADDRESS: u16 = 403;
const OPEN: u16 = 404;
const REFRESH: u16 = 405;
const COMPUTERS: u16 = 406;
const ITEMS: u16 = 407;
const DEST: u16 = 408;
const DEST_PICK: u16 = 409;
const COPY: u16 = 410;
const LOGIN: u16 = 411;
const ENTER: u16 = 412;
const VISIBLE: u16 = 413;
const SERVING: u16 = 414;
const PASSWORD: u16 = 415;
const PASSWORD_SET: u16 = 416;
const PASSWORD_OFF: u16 = 417;
const FOLDERS: u16 = 418;
const FOLDER_ADD: u16 = 419;
const FOLDER_REMOVE: u16 = 420;

const COMPUTER_COLUMNS: &[Column] = &[
    Column { width: 0, format: LEFT },
    Column { width: 190, format: LEFT },
    Column { width: 130, format: LEFT },
];
const ITEM_COLUMNS: &[Column] = &[
    Column { width: 0, format: LEFT },
    Column { width: 100, format: RIGHT },
    Column { width: 160, format: LEFT },
];
const FOLDER_COLUMNS: &[Column] = &[Column { width: 180, format: LEFT }, Column { width: 0, format: PATH }];
const PAD: i32 = 28;
const BUTTON: i32 = 32;
const ROW: i32 = 54;

/// O que está aberto na aba dos computadores.
enum Place {
    Computers,
    /// Espera a senha deste computador para abrir esta pasta.
    Login(Host, String),
    Folder(Arc<Remote>, String),
}
/// Resposta de um pedido feito em outra thread.
pub struct News {
    ticket: u64,
    answer: Answer,
}
enum Answer {
    Found(Vec<Computer>),
    /// Uma pasta aberta ou o motivo de não abrir.
    Opened(Arc<Remote>, String, Result<Listing, NetError>),
    /// Não deu para procurar, ou o computador não foi achado.
    Failed(String),
}

pub struct NetworkPage {
    parent: Cell<HWND>,
    buttons: Buttons,
    sharing: Cell<bool>,
    place: RefCell<Place>,
    computers: RefCell<Vec<Computer>>,
    items: RefCell<Vec<Item>>,
    computer_list: OnceCell<List>,
    item_list: OnceCell<List>,
    folder_list: OnceCell<List>,
    /// Endereço, destino, senha do outro computador e senha deste.
    edits: Cell<[HWND; 4]>,
    /// Onde desenhar a moldura de cada campo visível.
    boxes: RefCell<Vec<RECT>>,
    list_area: Cell<RECT>,
    status: RefCell<(String, bool)>,
    busy: Cell<bool>,
    ticket: Cell<u64>,
    config: RefCell<Config>,
    service: RefCell<Service>,
    /// Por que o servidor não abriu, se não abriu.
    trouble: RefCell<Option<String>>,
}
impl NetworkPage {
    pub fn new() -> NetworkPage {
        NetworkPage {
            parent: Cell::new(null_mut()),
            buttons: Buttons::default(),
            sharing: Cell::new(false),
            place: RefCell::new(Place::Computers),
            computers: RefCell::default(),
            items: RefCell::default(),
            computer_list: OnceCell::new(),
            item_list: OnceCell::new(),
            folder_list: OnceCell::new(),
            edits: Cell::new([null_mut(); 4]),
            boxes: RefCell::default(),
            list_area: Cell::default(),
            status: RefCell::default(),
            busy: Cell::new(false),
            ticket: Cell::new(0),
            config: RefCell::default(),
            service: RefCell::default(),
            trouble: RefCell::default(),
        }
    }
    /// Cria os controles, escondidos, e liga o que a pessoa deixou ligado.
    pub fn create(&self, parent: HWND) {
        self.parent.set(parent);
        let add = |id, text: &str, look| drop(self.buttons.add(parent, id, text, look, BACK));
        add(BROWSE, "Computadores", Look::Segment);
        add(SHARE, "Compartilhar", Look::Segment);
        add(UP, "Voltar", Look::Normal);
        let edit = |id, hint: &str, hidden: bool| {
            let style = ES_AUTOHSCROLL | if hidden { ES_PASSWORD } else { 0 };
            let e = win::child(parent, &Child { class: "EDIT", text: "", style: style as u32, id });
            win::set_font(e, new_font(14, 400));
            if hidden {
                win::send(e, EM_SETPASSWORDCHAR, '•' as WPARAM, 0);
            }
            let hint = win::wide(hint);
            win::send(e, EM_SETCUEBANNER, 1, hint.as_ptr() as LPARAM);
            e
        };
        let address = edit(ADDRESS, "nome.becopy ou endereço IP", false);
        add(OPEN, "Abrir", Look::Normal);
        add(REFRESH, "Procurar", Look::Normal);
        let list = |id, name, columns| List::new(parent, id, name, columns);
        let _ = self.computer_list.set(list(COMPUTERS, "Computadores na rede", COMPUTER_COLUMNS));
        let _ = self.item_list.set(list(ITEMS, "Pastas e arquivos", ITEM_COLUMNS));
        let login = edit(LOGIN, "Senha", true);
        add(ENTER, "Entrar", Look::Primary);
        let dest = edit(DEST, "Pasta que recebe os arquivos", false);
        if let Some(home) = std::env::var_os("USERPROFILE") {
            win::set_text(dest, PathBuf::from(home).join("Downloads"));
        }
        add(DEST_PICK, "Escolher…", Look::Normal);
        add(COPY, "Copiar", Look::Primary);
        add(VISIBLE, "Aparecer para outros BeCopy na rede", Look::Switch);
        add(SERVING, "Servidor de arquivos", Look::Switch);
        let password = edit(PASSWORD, "Nova senha", true);
        add(PASSWORD_SET, "Definir", Look::Normal);
        add(PASSWORD_OFF, "Tirar senha", Look::Normal);
        add(FOLDER_ADD, "Adicionar pasta…", Look::Normal);
        add(FOLDER_REMOVE, "Parar de compartilhar", Look::Normal);
        let _ = self.folder_list.set(list(FOLDERS, "Pastas compartilhadas", FOLDER_COLUMNS));
        self.edits.set([address, dest, login, password]);

        let config = Config::default_path().map(|p| Config::load(&p)).unwrap_or_default();
        self.apply(config);
    }

    // ------------------------------------------------------------ compartilhar

    /// Passa a valer esta configuração, sem gravar.
    fn apply(&self, config: Config) {
        *self.trouble.borrow_mut() = self.service.borrow_mut().apply(&config).err();
        if let Some(l) = self.folder_list.get() {
            l.set_count(config.folders.len());
            l.select_none();
        }
        *self.config.borrow_mut() = config;
        self.sync();
    }
    /// Muda a configuração, aplica e grava.
    fn change(&self, f: impl FnOnce(&mut Config)) {
        let mut c = self.config.borrow().clone();
        f(&mut c);
        self.apply(c);
        let saved = Config::default_path().map(|p| self.config.borrow().save(&p));
        if !matches!(saved, Some(Ok(()))) {
            // Se não gravou, ao abrir de novo valeria a anterior, que pode compartilhar mais.
            let text = "Vale até o BeCopy fechar: não foi possível gravar esta opção.";
            win::message_box(self.parent.get(), text, MB_ICONWARNING);
        }
    }
    fn set_password(&self) {
        let field = self.edits.get()[3];
        let text = win::text(field);
        if text.chars().count() < PASSWORD_MIN {
            let msg = format!("A senha precisa ter pelo menos {PASSWORD_MIN} caracteres.");
            win::message_box(self.parent.get(), &msg, MB_ICONINFORMATION);
            return;
        }
        match Secret::new(&text) {
            Ok(s) => {
                win::set_text(field, "");
                self.change(|c| c.secret = Some(s));
            }
            Err(e) => {
                let msg = format!("Não foi possível definir a senha.\n{e}");
                win::message_box(self.parent.get(), &msg, MB_ICONWARNING);
            }
        }
    }
    fn remove_folders(&self) {
        let Some(l) = self.folder_list.get() else { return };
        let out: Vec<usize> = l.selected().collect();
        let mut i = 0;
        self.change(|c| {
            c.folders.retain(|_| {
                i += 1;
                out.binary_search(&(i - 1)).is_err()
            });
        });
    }
    /// Volta tudo a desligado, sem senha e sem pastas.
    pub fn reset(&self) {
        self.change(|c| *c = Config::default());
    }
    /// Resumo para a página Opções.
    pub fn summary(&self) -> String {
        let c = self.config.borrow();
        let folders = plural(c.folders.len() as u64, "pasta", "pastas");
        match (c.visible, c.serving) {
            (false, false) => "Desligado: este computador não aparece nem compartilha nada".into(),
            (true, false) => format!("Visível como {}, sem compartilhar", computer_name()),
            (true, true) => format!("Visível como {}, compartilhando {folders}", computer_name()),
            (false, true) => format!("Compartilhando {folders}, sem aparecer na lista"),
        }
    }

    // ------------------------------------------------------------ outros computadores

    /// Faz um trabalho em outra thread. A resposta chega em `news`.
    fn ask(&self, doing: &str, work: impl FnOnce() -> Answer + Send + 'static) {
        let ticket = self.ticket.get() + 1;
        self.ticket.set(ticket);
        self.busy.set(true);
        self.say(doing, false);
        app::network_background(move || News { ticket, answer: work() });
        self.sync();
    }
    fn say(&self, text: impl Into<String>, bad: bool) {
        *self.status.borrow_mut() = (text.into(), bad);
        win::invalidate(self.parent.get());
    }
    fn search(&self) {
        self.go(Place::Computers);
        self.ask("Procurando computadores na rede…", || match discovery::search() {
            Ok(found) => Answer::Found(found),
            Err(e) => Answer::Failed(format!("Não foi possível procurar: {e}")),
        });
    }
    fn open_folder(&self, remote: Arc<Remote>, path: String) {
        self.ask("Abrindo…", move || {
            let list = remote.connect().and_then(|mut c| c.list(&path));
            Answer::Opened(remote, path, list)
        });
    }
    /// Abre o que está escrito no campo de endereço.
    fn open_address(&self) {
        let (host, path) = split_address(&win::text(self.edits.get()[0]));
        if host.is_empty() {
            return self.search();
        }
        // Quem já entrou neste computador não precisa da senha de novo.
        let known = match &*self.place.borrow() {
            Place::Folder(r, _) if r.host.name.eq_ignore_ascii_case(&host) => Some(r.clone()),
            _ => None,
        };
        if let Some(r) = known {
            return self.open_folder(r, path);
        }
        self.ask("Procurando este computador…", move || match discovery::resolve(&host) {
            Ok(h) => {
                let remote = Arc::new(Remote::new(h, None));
                let list = remote.connect().and_then(|mut c| c.list(&path));
                Answer::Opened(remote, path, list)
            }
            Err(e) => Answer::Failed(e.message()),
        });
    }
    fn open_computer(&self, row: usize) {
        let Some(c) = self.computers.borrow().get(row).cloned() else { return };
        if !c.sharing {
            return self.say(format!("{} está visível, mas não compartilha arquivos", c.name), false);
        }
        let host = Host { name: c.name, address: c.address };
        if c.password {
            self.go(Place::Login(host, String::new()));
        } else {
            self.open_folder(Arc::new(Remote::new(host, None)), String::new());
        }
    }
    fn open_item(&self, row: usize) {
        let Some(i) = self.items.borrow().get(row).filter(|i| i.dir).map(|i| i.name.clone()) else { return };
        let to = match &*self.place.borrow() {
            Place::Folder(r, path) => (r.clone(), join(path, &i)),
            _ => return,
        };
        self.open_folder(to.0, to.1);
    }
    fn enter(&self) {
        let field = self.edits.get()[2];
        let (host, path) = match &*self.place.borrow() {
            Place::Login(h, p) => (h.clone(), p.clone()),
            _ => return,
        };
        let password = win::text(field);
        win::set_text(field, "");
        self.open_folder(Arc::new(Remote::new(host, Some(password))), path);
    }
    fn up(&self) {
        let to = match &*self.place.borrow() {
            Place::Folder(r, path) if !path.is_empty() => {
                Some((r.clone(), path.rsplit_once('/').map_or("", |p| p.0).to_owned()))
            }
            _ => None,
        };
        match to {
            Some((r, path)) => self.open_folder(r, path),
            None => self.search(),
        }
    }
    /// Muda o que a aba mostra.
    fn go(&self, place: Place) {
        // Uma resposta antiga não pode trocar a tela depois.
        self.ticket.set(self.ticket.get() + 1);
        self.busy.set(false);
        let address = match &place {
            Place::Computers => String::new(),
            Place::Login(h, _) => h.name.clone(),
            Place::Folder(r, path) => join(&r.host.name, path),
        };
        win::set_text(self.edits.get()[0], address);
        let login = matches!(place, Place::Login(..));
        if !matches!(place, Place::Folder(..)) {
            self.items.borrow_mut().clear();
        }
        *self.place.borrow_mut() = place;
        self.say("", false);
        if let Some(l) = self.item_list.get() {
            l.set_count(self.items.borrow().len());
            l.select_none();
            l.scroll_to(0);
        }
        app().main().layout();
        self.sync();
        if login {
            win::focus(self.edits.get()[2]);
        }
    }
    pub fn news(&self, n: News) {
        if n.ticket != self.ticket.get() {
            return;
        }
        self.busy.set(false);
        match n.answer {
            Answer::Found(mut found) => {
                found.retain(|c| !c.is_self());
                let text = match found.len() {
                    0 => "Nenhum outro BeCopy visível nesta rede. No outro computador, ligue em Rede > \
                          Compartilhar"
                        .into(),
                    n => {
                        let n = plural(n as u64, "computador", "computadores");
                        format!("{n}. Clique duas vezes para abrir")
                    }
                };
                if let Some(l) = self.computer_list.get() {
                    l.set_count(found.len());
                    l.select_none();
                }
                *self.computers.borrow_mut() = found;
                self.say(text, false);
                // A lista só aparece quando tem linhas.
                app().main().layout();
            }
            Answer::Failed(e) => self.say(e, true),
            Answer::Opened(remote, path, Ok(list)) => {
                let mut text = plural(list.items.len() as u64, "item", "itens");
                if list.omitted > 0 {
                    text += &format!(
                        ", {} de fora",
                        plural(list.omitted.into(), "indisponível", "indisponíveis")
                    );
                }
                *self.items.borrow_mut() = list.items;
                self.go(Place::Folder(remote, path));
                self.say(text, false);
            }
            Answer::Opened(r, path, Err(e @ (NetError::PasswordNeeded | NetError::WrongPassword))) => {
                self.go(Place::Login(r.host.clone(), path));
                if matches!(e, NetError::WrongPassword) {
                    self.say(e.message(), true);
                }
            }
            Answer::Opened(_, _, Err(e)) => self.say(e.message(), true),
        }
        self.sync();
    }
    /// Copia os itens selecionados para o destino.
    fn copy(&self) {
        let dest = win::text(self.edits.get()[1]);
        let dest = dest.trim().trim_matches('"');
        let Some(l) = self.item_list.get().filter(|_| !dest.is_empty()) else { return };
        let from = match &*self.place.borrow() {
            Place::Folder(r, path) => {
                let items = self.items.borrow();
                let paths = l.selected().filter_map(|i| Some(join(path, &items.get(i)?.name)));
                Source { remote: r.clone(), paths: paths.collect() }
            }
            _ => return,
        };
        if !from.paths.is_empty() {
            app().fetch(from, dest.into());
        }
    }

    // ------------------------------------------------------------ montagem

    /// A página foi aberta. `share` = direto na aba Compartilhar.
    pub fn opened(&self, share: bool) {
        self.sharing.set(share);
        if !share && !self.busy.get() && matches!(*self.place.borrow(), Place::Computers) {
            self.search();
        }
    }
    /// Leva o estado para os botões.
    pub fn sync(&self) {
        let b = &self.buttons;
        let some = |l: &OnceCell<List>| l.get().is_some_and(|l| l.selected_count() > 0);
        let c = self.config.borrow();
        b.set_on(BROWSE, !self.sharing.get());
        b.set_on(SHARE, self.sharing.get());
        b.set_on(VISIBLE, c.visible);
        b.set_on(SERVING, c.serving);
        b.get(PASSWORD_OFF).enable(c.secret.is_some());
        b.get(PASSWORD_SET).set_label(if c.secret.is_some() { "Trocar" } else { "Definir" }, "");
        b.get(PASSWORD_SET).enable(!win::text(self.edits.get()[3]).is_empty());
        b.get(FOLDER_REMOVE).enable(some(&self.folder_list));
        let dest = !win::text(self.edits.get()[1]).trim().is_empty();
        b.get(COPY).enable(dest && !self.busy.get() && some(&self.item_list));
        b.get(ENTER).enable(!self.busy.get() && !win::text(self.edits.get()[2]).is_empty());
        b.get(UP).enable(!matches!(*self.place.borrow(), Place::Computers));
        win::invalidate(self.parent.get());
    }
    /// Posiciona os controles. `on` = a página está aberta.
    pub fn layout(&self, on: bool, r: RECT) {
        let b = &self.buttons;
        self.boxes.borrow_mut().clear();
        for id in b.ids() {
            win::show(b.get(id).hwnd, SW_HIDE);
        }
        self.edits.get().iter().for_each(|e| win::show(*e, SW_HIDE));
        let lists = [&self.computer_list, &self.item_list, &self.folder_list];
        if !on {
            lists.iter().filter_map(|l| l.get()).for_each(List::hide);
            return;
        }
        let left = r.left + s(PAD);
        let right = r.right - s(PAD);
        let put = |id: u16, x: i32, y: i32, w: i32| b.place(id, x, y, w, s(BUTTON), true);
        let width = |id| b.get(id).width();
        let field = |e: HWND, x: i32, y: i32, end: i32| {
            self.boxes.borrow_mut().push(rect(x, y, end, y + s(BUTTON)));
            win::place(e, x + s(10), y + s(6), end - x - s(20), s(20), true);
        };
        let show = |l: &OnceCell<List>, on: bool| {
            if let Some(l) = l.get() {
                let a = self.list_area.get();
                if on && l.count() > 0 {
                    l.place(rect(a.left + 1, a.top + 1, a.right - 2, a.bottom - 2));
                } else {
                    l.hide();
                }
            }
        };
        let [address, dest, login, password] = self.edits.get();
        let mut y = s(BAR) + s(58);
        put(BROWSE, left, y, width(BROWSE));
        put(SHARE, left + width(BROWSE) + s(4), y, width(SHARE));
        y += s(46);
        if self.sharing.get() {
            show(&self.computer_list, false);
            show(&self.item_list, false);
            let middle = |row: i32| y + s(ROW) * row + s(12);
            let switch = s(44);
            for (row, id) in [(0, VISIBLE), (1, SERVING)] {
                b.place(id, right - switch, middle(row), switch, s(30), true);
            }
            let mut x = right - width(PASSWORD_OFF);
            put(PASSWORD_OFF, x, middle(2), width(PASSWORD_OFF));
            x -= width(PASSWORD_SET) + s(6);
            put(PASSWORD_SET, x, middle(2), width(PASSWORD_SET));
            field(password, x - s(170), middle(2), x - s(8));
            let top = y + s(ROW) * 3 + s(36);
            self.list_area.set(rect(left, top, right, (r.bottom - s(72)).max(top + s(60))));
            show(&self.folder_list, true);
            let y = self.list_area.get().bottom + s(12);
            put(FOLDER_ADD, left, y, width(FOLDER_ADD));
            put(FOLDER_REMOVE, left + width(FOLDER_ADD) + s(6), y, width(FOLDER_REMOVE));
            return;
        }
        show(&self.folder_list, false);
        let place = self.place.borrow();
        put(UP, left, y, width(UP));
        let mut x = right - width(REFRESH);
        put(REFRESH, x, y, width(REFRESH));
        x -= width(OPEN) + s(6);
        put(OPEN, x, y, width(OPEN));
        field(address, left + width(UP) + s(8), y, x - s(8));
        let top = y + s(BUTTON) + s(12);
        let folder = matches!(*place, Place::Folder(..));
        let below = if folder { 132 } else { 48 };
        self.list_area.set(rect(left, top, right, (r.bottom - s(below)).max(top + s(60))));
        show(&self.computer_list, matches!(*place, Place::Computers));
        show(&self.item_list, folder);
        if matches!(*place, Place::Login(..)) {
            let y = top + s(56);
            field(login, left + s(20), y, left + s(280));
            put(ENTER, left + s(288), y, width(ENTER));
        }
        if folder {
            let y = r.bottom - s(56);
            let copy = s(110);
            put(COPY, right - copy, y, copy);
            let pick = right - copy - s(8) - width(DEST_PICK);
            put(DEST_PICK, pick, y, width(DEST_PICK));
            field(dest, left, y, pick - s(8));
        }
    }
    /// Acompanha a escala do monitor.
    pub fn scale(&self) {
        for e in self.edits.get() {
            let old = win::send(e, WM_GETFONT, 0, 0) as win::HFONT;
            win::set_font(e, new_font(14, 400));
            delete_font(old);
        }
        let lists = [&self.computer_list, &self.item_list, &self.folder_list];
        lists.iter().filter_map(|l| l.get()).for_each(List::scale);
    }

    // ------------------------------------------------------------ desenho

    pub fn paint(&self, c: &Canvas, r: RECT) {
        let (left, right) = (r.left + s(PAD), r.right - s(PAD));
        let area = self.list_area.get();
        c.round(area, s(4), FIELD, Some(LINE));
        self.boxes.borrow().iter().for_each(|b| c.round(*b, s(6), FIELD, Some(LINE)));
        if self.sharing.get() {
            return self.paint_share(c, left, right);
        }
        let (text, bad) = &*self.status.borrow();
        let color = if *bad { RED } else { MUTED };
        match &*self.place.borrow() {
            Place::Login(h, _) => {
                let line = rect(area.left + s(20), area.top + s(16), area.right - s(20), area.top + s(44));
                c.text(&format!("{} pede uma senha", h.name), line, Font::Text, INK, LEFT);
            }
            // Sem computadores, o motivo ocupa o lugar da lista.
            Place::Computers if self.computers.borrow().is_empty() => {
                let middle = (area.top + area.bottom) / 2;
                let line = rect(area.left + s(60), middle - s(22), area.right - s(60), middle + s(30));
                return c.text(text, line, Font::Text, color, WRAP);
            }
            Place::Folder(..) => {
                let y = area.bottom + s(36);
                c.text("Destino", rect(left, y, right, y + s(20)), Font::Small, MUTED, LEFT);
                if self.items.borrow().is_empty() {
                    c.text("Pasta vazia", area, Font::Text, MUTED, CENTER);
                }
            }
            Place::Computers => {}
        }
        let line = rect(left, area.bottom + s(8), right, area.bottom + s(32));
        c.text(text, line, Font::Small, color, LEFT);
    }
    fn paint_share(&self, c: &Canvas, left: i32, right: i32) {
        let config = self.config.borrow();
        let visible = format!("Os outros BeCopy da rede veem este computador como {}", computer_name());
        let serving = match (config.serving, config.folders.is_empty()) {
            (true, true) => "Ligado, mas falta escolher uma pasta abaixo",
            _ => "Os outros copiam das pastas abaixo, sem poder alterar nada nelas",
        };
        let password = match (&config.secret, config.serving) {
            (Some(_), _) => ("Só entra quem souber a senha", MUTED),
            (None, true) => ("Sem senha: qualquer um na rede pode copiar", AMBER),
            (None, false) => ("Sem senha, qualquer um pode copiar", MUTED),
        };
        let mut y = s(BAR) + s(104);
        let rows = [
            ("Aparecer na rede", &*visible, MUTED, s(60)),
            ("Servidor de arquivos", serving, MUTED, s(60)),
            ("Senha", password.0, password.1, s(400)),
        ];
        for (title, sub, color, used) in rows {
            let end = right - used;
            c.text(title, rect(left, y + s(7), end, y + s(28)), Font::Text, INK, LEFT);
            c.text(sub, rect(left, y + s(27), end, y + s(46)), Font::Small, color, LEFT);
            c.fill(rect(left, y + s(ROW) - 1, right, y + s(ROW)), LINE);
            y += s(ROW);
        }
        let head = rect(left, y + s(10), right, y + s(32));
        match &*self.trouble.borrow() {
            Some(t) => c.text(t, head, Font::Small, RED, LEFT),
            None => c.text("Pastas compartilhadas", head, Font::Small, MUTED, LEFT),
        }
        if config.folders.is_empty() {
            c.text("Nenhuma pasta compartilhada", self.list_area.get(), Font::Text, MUTED, CENTER);
        }
    }

    // ------------------------------------------------------------ mensagens

    /// Trata WM_DRAWITEM. `false` se o controle não é daqui.
    pub fn draw(&self, l: LPARAM) -> bool {
        self.buttons.draw(l)
    }
    /// Trata WM_NOTIFY. `None` se não é de uma lista daqui.
    pub fn notify(&self, l: LPARAM) -> Option<LRESULT> {
        let computer = |row: usize, column: usize| -> Content {
            let all = self.computers.borrow();
            let Some(c) = all.get(row) else { return (String::new(), INK) };
            match column {
                0 => (c.name.clone(), if c.sharing { INK } else { MUTED }),
                1 if !c.sharing => ("sem compartilhar".into(), MUTED),
                1 => (if c.password { "com senha" } else { "aberto" }.into(), GREEN),
                _ => (c.address.ip().to_string(), MUTED),
            }
        };
        if let Some((answer, event)) = self.computer_list.get()?.notify(l, computer) {
            if let Some(Event::Open(row)) = event {
                self.open_computer(row);
            }
            return Some(answer);
        }
        let item = |row: usize, column: usize| -> Content {
            let all = self.items.borrow();
            let Some(i) = all.get(row) else { return (String::new(), INK) };
            match column {
                0 => (i.name.clone(), if i.dir { LINK } else { INK }),
                1 => (if i.dir { "pasta".into() } else { bytes(i.size) }, MUTED),
                _ => {
                    let since = Duration::from_nanos(i.modified.max(0) as u64);
                    (win::when(UNIX_EPOCH + since), MUTED)
                }
            }
        };
        if let Some((answer, event)) = self.item_list.get()?.notify(l, item) {
            match event {
                Some(Event::Selected) => self.sync(),
                Some(Event::Open(row)) => self.open_item(row),
                _ => {}
            }
            return Some(answer);
        }
        let folder = |row: usize, column: usize| -> Content {
            let shares = self.config.borrow().shares();
            let Some((name, path)) = shares.get(row) else { return (String::new(), INK) };
            if column == 0 { (name.clone(), INK) } else { (path.display().to_string(), MUTED) }
        };
        let (answer, event) = self.folder_list.get()?.notify(l, folder)?;
        match event {
            Some(Event::Selected) => self.sync(),
            Some(Event::Delete) => self.remove_folders(),
            _ => {}
        }
        Some(answer)
    }
    /// Trata WM_COMMAND. `false` se não é daqui.
    pub fn command(&self, w: WPARAM) -> bool {
        let (id, event) = (w as u16, (w >> 16) as u32);
        if (BROWSE..=FOLDER_REMOVE).contains(&id) && event == EN_CHANGE {
            // Ao criar os controles, ainda falta metade deles.
            if !self.edits.get()[0].is_null() {
                self.sync();
            }
            return true;
        }
        let Some(id) = self.buttons.clicked(w) else { return false };
        match id {
            BROWSE | SHARE => {
                self.opened(id == SHARE);
                app().main().layout();
            }
            UP => self.up(),
            OPEN => self.open_address(),
            REFRESH => self.search(),
            ENTER => self.enter(),
            DEST_PICK => {
                if let Some(p) = dialogs::browse(self.parent.get(), true, false).first() {
                    win::set_text(self.edits.get()[1], p);
                }
            }
            COPY => self.copy(),
            VISIBLE => self.change(|c| c.visible = !c.visible),
            SERVING => self.change(|c| c.serving = !c.serving),
            PASSWORD_SET => self.set_password(),
            PASSWORD_OFF => self.change(|c| c.secret = None),
            FOLDER_ADD => {
                let new = dialogs::browse(self.parent.get(), true, true);
                if !new.is_empty() {
                    self.change(|c| new.into_iter().for_each(|f| c.add_folder(f)));
                    app().main().layout();
                }
            }
            FOLDER_REMOVE => {
                self.remove_folders();
                app().main().layout();
            }
            _ => {}
        }
        self.sync();
        true
    }
    /// Enter: faz o que o campo com o foco pede.
    pub fn enter_pressed(&self) {
        let [address, dest, login, password] = self.edits.get();
        match win::focused() {
            h if h == address => self.open_address(),
            h if h == dest => self.copy(),
            h if h == login => self.enter(),
            h if h == password => self.set_password(),
            _ => {
                let row = |l: &OnceCell<List>| l.get().and_then(|l| l.selected().next());
                // A posição sai antes: abrir muda `place`.
                let computers = matches!(*self.place.borrow(), Place::Computers);
                if self.sharing.get() {
                } else if computers {
                    row(&self.computer_list).into_iter().for_each(|r| self.open_computer(r));
                } else {
                    row(&self.item_list).into_iter().for_each(|r| self.open_item(r));
                }
            }
        }
        self.sync();
    }
}
fn join(base: &str, name: &str) -> String {
    match (base, name) {
        ("", n) => n.into(),
        (b, "") => b.into(),
        (b, n) => format!("{b}/{n}"),
    }
}

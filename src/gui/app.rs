//! Estado do programa, operações em andamento e instância única.

use crate::copy_window::CopyWindow;
use crate::dialogs::{self, Taskbar};
use crate::main_window::{DiskNews, MainWindow, PAGE_COPY};
use crate::network_page::News;
use crate::theme;
use crate::tray::{self, TRAY_MESSAGE};
use crate::win::{self, HWND, LPARAM, LRESULT, RECT, WPARAM};
use becopy::Options;
use becopy::explorer;
use becopy::history::{History, Record};
use becopy::net::Source;
use becopy::operation::Request;
use becopy::queue::Queue;
use becopy::settings::{Packages, Settings, Startup};
use becopy::text::number;
use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::OsString;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Shutdown::ShutdownBlockReasonCreate;
use windows_sys::Win32::System::SystemInformation::{
    GetTickCount64, OSVERSIONINFOEXW, VER_BUILDNUMBER, VerSetConditionMask, VerifyVersionInfoW,
};
use windows_sys::Win32::System::SystemServices::VER_GREATER_EQUAL;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

pub const MAIN_CLASS: &str = "becopy-main";
pub const COPY_CLASS: &str = "becopy-copy";
const HUB_CLASS: &str = "becopy-hub";
const MUTEX: &str = "becopy-gui-single";
/// Marca dos pedidos entre instâncias, em WM_COPYDATA.
const REQUEST_TAG: usize = 0x4243_0001;
/// Pedido recebido, tratado fora do envio para não prender quem mandou.
const REQUEST_MESSAGE: u32 = WM_APP + 1;
/// `--quit`. Devolve [`BUSY`] se há operação em andamento.
const QUIT_MESSAGE: u32 = WM_APP + 2;
const CLOSE_MESSAGE: u32 = WM_APP + 3;
const DISKS_MESSAGE: u32 = WM_APP + 4;
const NETWORK_MESSAGE: u32 = WM_APP + 5;
const BUSY: LRESULT = 2;
const TIMER: usize = 1;
/// Intervalo entre as tentativas ao esperar outra instância.
const MOMENT: Duration = Duration::from_millis(100);

pub struct App {
    hub: Cell<HWND>,
    main: MainWindow,
    windows: RefCell<Vec<Rc<CopyWindow>>>,
    /// Última operação que terminou, para "Ver relatório", e o resumo dela.
    last: Cell<HWND>,
    last_summary: RefCell<String>,
    settings: RefCell<Settings>,
    queue: Arc<Queue>,
    history: RefCell<History>,
    /// `None` se o arquivo existe e não pôde ser lido: gravar por cima apagaria o que há nele.
    history_path: Option<PathBuf>,
    taskbar: Taskbar,
    /// Mensagem que o Explorer manda ao reiniciar.
    taskbar_created: u32,
}
thread_local!(static APP: OnceCell<&'static App> = const { OnceCell::new() });
/// O estado do programa. Só existe na thread da interface.
pub fn app() -> &'static App {
    APP.with(|a| *a.get().expect("o programa ainda não começou"))
}

impl App {
    pub fn hub(&self) -> HWND {
        self.hub.get()
    }
    pub fn main(&self) -> &MainWindow {
        &self.main
    }
    pub fn taskbar(&self) -> &Taskbar {
        &self.taskbar
    }
    pub fn settings(&self) -> Settings {
        self.settings.borrow().clone()
    }
    /// Muda as preferências e grava. Se não der para gravar, valem até o programa sair.
    pub fn change(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = self.settings();
        f(&mut s);
        if let Some(p) = Settings::default_path() {
            let _ = s.save(&p);
        }
        *self.settings.borrow_mut() = s;
    }
    pub fn history(&self) -> std::cell::Ref<'_, History> {
        self.history.borrow()
    }
    /// Muda o histórico e grava. Se não der para gravar, vale até o programa sair.
    pub fn change_history(&self, f: impl FnOnce(&mut History)) {
        f(&mut self.history.borrow_mut());
        if let Some(p) = &self.history_path {
            let _ = self.history.borrow().save(p);
        }
        self.main.history_changed();
    }
    /// Guarda uma operação que terminou, se a pessoa quer histórico.
    pub fn remember(&self, r: Record) {
        if self.settings.borrow().history {
            self.change_history(|h| h.add(r));
        }
    }
    /// Janelas das operações, inclusive as escondidas.
    pub fn windows(&self) -> Vec<Rc<CopyWindow>> {
        self.windows.borrow().clone()
    }
    fn window(&self, h: HWND) -> Option<Rc<CopyWindow>> {
        self.windows.borrow().iter().find(|w| w.hwnd == h).cloned()
    }
    /// Quantas operações estão em andamento.
    pub fn active(&self) -> usize {
        self.windows.borrow().iter().filter(|w| w.active()).count()
    }
    pub fn last(&self) -> Option<Rc<CopyWindow>> {
        self.window(self.last.get()).filter(|w| !w.active())
    }
    pub fn set_last(&self, h: HWND, summary: String) {
        self.last.set(h);
        *self.last_summary.borrow_mut() = summary;
    }
    pub fn busy_text(&self) -> String {
        match self.active() {
            0 => self.last_summary.borrow().clone(),
            1 => "Uma operação em andamento".into(),
            n => format!("{} operações em andamento, cada uma na sua janela", number(n as u64)),
        }
    }

    fn begin(&self, request: Request, cut: bool) {
        self.sweep();
        let w = Rc::new(CopyWindow::start(&self.queue, request, self.settings().queue, cut));
        self.windows.borrow_mut().push(w);
        start_timer();
        self.main.refresh();
    }
    /// Com `review`, mostra antes a lista de arquivos, para a pessoa editar. `adjust` muda opções que
    /// valem só para esta cópia.
    pub fn copy(
        &self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        move_files: bool,
        review: bool,
        adjust: impl FnOnce(&mut Options),
    ) {
        let settings = self.settings();
        let mut options = settings.options(sources, dest, move_files);
        adjust(&mut options);
        let ask_packages = settings.packages == Packages::Ask;
        self.begin(Request::Copy { options, ask_packages, review }, false);
    }
    /// Cópia que veio do Explorer ou da área de transferência.
    pub fn paste(&self, sources: Vec<PathBuf>, dest: PathBuf, move_files: bool) {
        let settings = self.settings();
        let options = settings.explorer_options(sources, dest, move_files);
        self.begin(
            Request::Copy { options, ask_packages: settings.packages == Packages::Ask, review: false },
            move_files,
        );
    }
    /// Muda as opções do Explorer e registra ou retira a extensão.
    pub fn set_explorer(&self, f: impl FnOnce(&mut Settings)) {
        let old = self.settings();
        self.change(f);
        if let Err(e) = self.register() {
            self.change(|c| (c.explorer, c.explorer_menu) = (old.explorer, old.explorer_menu));
            let text = format!("Não foi possível ligar o BeCopy ao Explorer.\n{e}");
            win::message_box(self.main.hwnd.get(), &text, MB_ICONWARNING);
        }
    }
    fn register(&self) -> std::io::Result<()> {
        let c = self.settings();
        if c.explorer || c.explorer_menu {
            return explorer::register();
        }
        explorer::unregister();
        Ok(())
    }
    /// Copia de outro computador da rede.
    pub fn fetch(&self, from: Source, dest: PathBuf) {
        let settings = self.settings();
        let options = settings.options(Vec::new(), dest, false);
        let ask_packages = settings.packages == Packages::Ask;
        self.begin(Request::Fetch { from, options, ask_packages }, false);
    }
    /// Limpeza de pacotes. Sempre pergunta antes de excluir.
    pub fn clean(&self, roots: Vec<PathBuf>) {
        self.begin(MainWindow::clean_request(roots), false);
    }
    /// Checksums e exclusão segura.
    pub fn start_tool(&self, request: Request) {
        self.begin(request, false);
    }
    pub fn show_all(&self) {
        self.windows().iter().filter(|w| w.active()).for_each(|w| w.show(true));
    }
    /// Libera as janelas que já terminaram e foram fechadas.
    fn sweep(&self) {
        if win::modal() {
            return;
        }
        let gone = |w: &Rc<CopyWindow>| !w.active() && !win::visible(w.hwnd) && w.hwnd != self.last.get();
        // Destruir uma janela manda mensagens, então isso acontece com a lista já livre.
        let old: Vec<_> = self.windows.borrow_mut().extract_if(.., |w| gone(w)).collect();
        drop(old);
    }
    /// Avisa, só na primeira vez, que fechar a janela não encerra o programa.
    pub fn tray_notice(&self) {
        if !self.settings().tray_notice && self.active() == 0 {
            self.change(|c| c.tray_notice = true);
            tray::balloon(
                "O BeCopy continua na bandeja",
                "Clique com o botão direito no ícone para ver as opções ou sair.",
            );
        }
    }
    /// Sai do programa, confirmando se houver operação em andamento.
    pub fn quit(&self) {
        if self.active() == 0 || confirm_cancel(self.hub(), true) {
            win::destroy(self.hub());
        }
    }
    fn tick(&self) {
        for w in self.windows().iter().filter(|w| w.active()) {
            w.pull();
        }
        tray::update_tip();
        self.sweep();
        if self.active() == 0 {
            // SAFETY: sem ponteiros.
            unsafe { KillTimer(self.hub(), TIMER) };
        }
    }
    fn run(&self, c: Launch) {
        match c {
            Launch::Startup => {}
            Launch::Open(files) => {
                let page = (!files.is_empty()).then_some(PAGE_COPY);
                self.main.open(page, SW_SHOWNORMAL);
                self.main.add_sources(files);
            }
            Launch::Copy { sources, dest, move_files } => self.copy(sources, dest, move_files, false, |_| {}),
            Launch::Paste { sources, dest, move_files } => self.paste(sources, dest, move_files),
            Launch::Pick { sources, move_files } => self.main.pick_dest(sources, move_files),
            Launch::Clean(roots) => self.clean(roots),
        }
    }
}

// ---------------------------------------------------------------- ajudas para as janelas

/// Confirmação antes de cancelar. `all` = a pergunta vale para todas.
pub fn confirm_cancel(owner: HWND, all: bool) -> bool {
    let what = if all && app().active() > 1 {
        "Cancelar todas as operações em andamento?"
    } else {
        "Cancelar a operação em andamento?"
    };
    let text = format!("{what}\n\nO que já foi concluído não é desfeito.");
    win::message_box(owner, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
}
pub fn start_timer() {
    // SAFETY: sem função própria, o aviso chega como WM_TIMER.
    unsafe { SetTimer(app().hub(), TIMER, 60, None) };
}
pub fn ticks() -> u64 {
    // SAFETY: sem argumentos.
    unsafe { GetTickCount64() }
}
/// Área da tela sem a barra de tarefas.
pub fn work_area() -> RECT {
    let mut r = RECT::default();
    // SAFETY: esta consulta preenche um RECT.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0) };
    r
}
/// Pisca na barra de tarefas até a janela ser aberta.
pub fn flash(h: HWND) {
    let f = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: h,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    // SAFETY: ponteiro válido, com o tamanho preenchido.
    unsafe { FlashWindowEx(&f) };
}
/// O retângulo de foco só aparece para quem usa o teclado.
pub fn hide_focus(h: HWND) {
    win::send(h, WM_CHANGEUISTATE, (UIS_SET | UISF_HIDEFOCUS << 16) as WPARAM, 0);
}
/// Trata WM_DPICHANGED: usa o tamanho que o Windows sugere para o novo monitor.
pub fn apply_dpi(h: HWND, l: LPARAM) {
    // SAFETY: nesta mensagem, `l` aponta para um RECT.
    let r = unsafe { *(l as *const RECT) };
    win::set_pos(h, r.left, r.top, r.right - r.left, r.bottom - r.top, 0);
    theme::use_dpi(h);
}
pub fn small_icon() -> HICON {
    icon(win::metric(SM_CXSMICON), win::metric(SM_CYSMICON))
}
fn icon(w: i32, h: i32) -> HICON {
    // SAFETY: 1 é o identificador do ícone em assets/becopy-gui.rc.
    unsafe { LoadImageW(win::instance(), 1 as _, IMAGE_ICON, w, h, 0) as HICON }
}
/// Faz um trabalho demorado em outra thread e entrega o resultado na da interface.
pub fn in_background(work: impl FnOnce() -> DiskNews + Send + 'static) {
    background(DISKS_MESSAGE, work);
}
/// O mesmo, para a página Rede.
pub fn network_background(work: impl FnOnce() -> News + Send + 'static) {
    background(NETWORK_MESSAGE, work);
}
/// Cada mensagem leva sempre o mesmo tipo: é por ela que `hub_proc` sabe o que recebeu.
fn background<T: 'static>(message: u32, work: impl FnOnce() -> T + Send + 'static) {
    let hub = app().hub() as usize;
    std::thread::spawn(move || {
        let news = Box::into_raw(Box::new(work()));
        if !win::post(hub as HWND, message, 0, news as LPARAM) {
            // SAFETY: a mensagem não foi, então o conteúdo ainda é nosso.
            drop(unsafe { Box::from_raw(news) });
        }
    });
}

// ---------------------------------------------------------------- procedimentos de janela

unsafe extern "system" fn main_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    app().main().message(h, m, w, l)
}
unsafe extern "system" fn copy_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Sem dono, a janela está sendo criada ou destruída.
    match app().window(h) {
        Some(c) => c.message(h, m, w, l),
        None => win::default_proc(h, m, w, l),
    }
}
/// Janela invisível que vive enquanto o programa roda: recebe a bandeja, os pedidos de outras
/// instâncias e o timer.
unsafe extern "system" fn hub_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let Some(app) = APP.with(|a| a.get().copied()) else { return win::default_proc(h, m, w, l) };
    if m == app.taskbar_created && m != 0 {
        tray::add(h); // o Explorer reiniciou
        return 0;
    }
    match m {
        TRAY_MESSAGE => match l as u16 as u32 {
            WM_RBUTTONUP => tray::menu(),
            WM_LBUTTONUP if app.active() > 0 => app.show_all(),
            WM_LBUTTONUP => app.main().open(None, SW_SHOWNORMAL),
            _ => {}
        },
        WM_COPYDATA => {
            // SAFETY: nesta mensagem, `l` aponta para esta estrutura e os dados valem durante ela.
            let text = unsafe {
                let c = &*(l as *const COPYDATASTRUCT);
                if c.dwData != REQUEST_TAG || c.lpData.is_null() || !c.lpData.cast::<u16>().is_aligned() {
                    return 0;
                }
                std::slice::from_raw_parts(c.lpData.cast::<u16>(), c.cbData as usize / 2).to_vec()
            };
            let text = Box::into_raw(Box::new(text));
            if !win::post(h, REQUEST_MESSAGE, 0, text as LPARAM) {
                // SAFETY: a mensagem não foi, então o conteúdo ainda é nosso.
                drop(unsafe { Box::from_raw(text) });
            }
            return 1;
        }
        REQUEST_MESSAGE => {
            // SAFETY: só o caso WM_COPYDATA manda esta mensagem, com a posse da caixa.
            let text = unsafe { Box::from_raw(l as *mut Vec<u16>) };
            if let Some(c) = Launch::decode(&text) {
                app.run(c);
            }
        }
        DISKS_MESSAGE => {
            // SAFETY: só `in_background` manda esta mensagem, com a posse da caixa.
            app.main().disk_news(*unsafe { Box::from_raw(l as *mut DiskNews) });
        }
        NETWORK_MESSAGE => {
            // SAFETY: só `network_background` manda esta mensagem, com a posse da caixa.
            app.main().network.news(*unsafe { Box::from_raw(l as *mut News) });
        }
        QUIT_MESSAGE => {
            if app.active() > 0 {
                return BUSY;
            }
            win::post(h, CLOSE_MESSAGE, 0, 0);
            return 1;
        }
        CLOSE_MESSAGE => win::destroy(h),
        WM_TIMER => app.tick(),
        WM_QUERYENDSESSION => {
            if app.active() == 0 {
                return 1;
            }
            // SAFETY: texto terminado em zero.
            unsafe { ShutdownBlockReasonCreate(h, win::wide("Há uma cópia em andamento").as_ptr()) };
        }
        WM_DESTROY => {
            tray::remove();
            // Cancela e espera cada operação, para não deixar temporários.
            let all = std::mem::take(&mut *app.windows.borrow_mut());
            all.iter().for_each(|w| w.cancel());
            drop(all);
            // SAFETY: sem ponteiros.
            unsafe { PostQuitMessage(0) };
        }
        _ => return win::default_proc(h, m, w, l),
    }
    0
}

// ---------------------------------------------------------------- linha de comando

/// O que a linha de comando pede.
///
/// ```text
/// (nada) ou ARQUIVOS         abre a janela, com os arquivos em "Nova cópia"
/// --copy DESTINO ORIGEM...   copia
/// --move DESTINO ORIGEM...   move
/// --clean PASTA...           limpa pacotes
/// --request ARQUIVO          pedido gravado pela extensão do Explorer
/// --startup                  usado ao iniciar com o Windows
/// --quit                     encerra a instância aberta, se ela não estiver copiando
/// ```
#[derive(Debug, PartialEq)]
enum Launch {
    Startup,
    Open(Vec<PathBuf>),
    Copy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        move_files: bool,
    },
    /// Ctrl+V ou arrastar no Explorer.
    Paste {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        move_files: bool,
    },
    /// "Copiar com BeCopy…" no Explorer. Falta escolher o destino.
    Pick {
        sources: Vec<PathBuf>,
        move_files: bool,
    },
    Clean(Vec<PathBuf>),
}
impl Launch {
    fn parse(args: Vec<OsString>) -> Launch {
        let option = args.first().map(|a| a.to_string_lossy().into_owned()).unwrap_or_default();
        // A outra instância pode ter outra pasta atual, então os caminhos vão completos.
        let paths = |from: usize| -> Vec<PathBuf> {
            args[from.min(args.len())..].iter().map(|a| std::path::absolute(a).unwrap_or(a.into())).collect()
        };
        match option.as_str() {
            "--startup" => Launch::Startup,
            "--copy" | "--move" if args.len() > 2 => Launch::Copy {
                sources: paths(2),
                dest: paths(1).swap_remove(0),
                move_files: option == "--move",
            },
            "--clean" if args.len() > 1 => Launch::Clean(paths(1)),
            _ => Launch::Open(paths(usize::from(option.starts_with("--")))),
        }
    }
    fn encode(&self) -> Vec<u16> {
        let with = |dest, sources| std::iter::once(dest).chain(sources).collect();
        let (letter, paths): (u8, Vec<&PathBuf>) = match self {
            Launch::Startup => (b'S', Vec::new()),
            Launch::Open(p) => (b'O', p.iter().collect()),
            Launch::Copy { sources, dest, move_files } => {
                (if *move_files { b'M' } else { b'C' }, with(dest, sources))
            }
            Launch::Paste { sources, dest, move_files } => {
                (if *move_files { b'F' } else { b'E' }, with(dest, sources))
            }
            Launch::Pick { sources, move_files } => {
                (if *move_files { b'K' } else { b'J' }, sources.iter().collect())
            }
            Launch::Clean(p) => (b'L', p.iter().collect()),
        };
        explorer::encode(letter, paths.into_iter().map(PathBuf::as_path))
    }
    fn decode(text: &[u16]) -> Option<Launch> {
        let (letter, mut paths) = explorer::decode(text)?;
        match letter {
            b'S' => Some(Launch::Startup),
            b'O' => Some(Launch::Open(paths)),
            b'L' if !paths.is_empty() => Some(Launch::Clean(paths)),
            c @ (b'C' | b'M') if paths.len() > 1 => {
                let dest = paths.remove(0);
                Some(Launch::Copy { sources: paths, dest, move_files: c == b'M' })
            }
            c @ (b'E' | b'F') if paths.len() > 1 => {
                let dest = paths.remove(0);
                Some(Launch::Paste { sources: paths, dest, move_files: c == b'F' })
            }
            c @ (b'J' | b'K') if !paths.is_empty() => {
                Some(Launch::Pick { sources: paths, move_files: c == b'K' })
            }
            _ => None,
        }
    }
}

/// Janela invisível da instância que já está aberta. Se ela ainda está começando, espera.
fn other_hub(wait: bool) -> Option<HWND> {
    // SAFETY: texto terminado em zero.
    let find = || unsafe { FindWindowW(win::wide(HUB_CLASS).as_ptr(), null()) };
    for _ in 0..50 {
        if !find().is_null() || !wait {
            break;
        }
        std::thread::sleep(MOMENT);
    }
    Some(find()).filter(|h| !h.is_null())
}
/// Pede para a instância aberta encerrar e espera.
fn quit_other() -> ExitCode {
    let Some(h) = other_hub(false) else { return ExitCode::SUCCESS };
    if win::send(h, QUIT_MESSAGE, 0, 0) == BUSY {
        return ExitCode::from(BUSY as u8);
    }
    for _ in 0..50 {
        if other_hub(false).is_none() {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(MOMENT);
    }
    ExitCode::from(BUSY as u8)
}
/// Entrega o pedido à instância que já está aberta. `false` se não há outra.
fn hand_over(launch: &Launch) -> bool {
    // SAFETY: texto terminado em zero. O mutex fica aberto até o programa sair.
    let exists = unsafe {
        CreateMutexW(null(), 1, win::wide(MUTEX).as_ptr());
        GetLastError() == ERROR_ALREADY_EXISTS
    };
    let Some(h) = exists.then(|| other_hub(true)).flatten() else { return false };
    if *launch == Launch::Startup {
        return true;
    }
    let text = launch.encode();
    let data =
        COPYDATASTRUCT { dwData: REQUEST_TAG, cbData: (text.len() * 2) as u32, lpData: text.as_ptr() as _ };
    let mut process = 0;
    // SAFETY: ponteiro válido. Sem isto, a outra instância não pode vir para a frente.
    unsafe {
        GetWindowThreadProcessId(h, &mut process);
        AllowSetForegroundWindow(process);
    }
    win::send(h, WM_COPYDATA, 0, &raw const data as LPARAM) != 0
}

/// Menus escuros como os do próprio Windows. Usa funções não documentadas do uxtheme (135 e 136),
/// presentes do Windows 10 1903 em diante; sem elas, os menus ficam claros.
fn dark_menus() {
    let version = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        dwBuildNumber: 18362,
        ..Default::default()
    };
    // SAFETY: as assinaturas são as que o próprio Windows usa nessas versões. O argumento 2 força o
    // tema escuro.
    unsafe {
        let mask = VerSetConditionMask(0, VER_BUILDNUMBER, VER_GREATER_EQUAL as u8);
        if VerifyVersionInfoW(&version as *const _ as *mut _, VER_BUILDNUMBER, mask) == 0 {
            return;
        }
        let dll = LoadLibraryExW(win::wide("uxtheme.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if dll.is_null() {
            return;
        }
        if let (Some(mode), Some(flush)) = (GetProcAddress(dll, 135 as _), GetProcAddress(dll, 136 as _)) {
            let mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(mode);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            mode(2);
            flush();
        }
    }
}
fn register(class: &str, proc: WNDPROC) {
    let name = win::wide(class);
    // SAFETY: nome terminado em zero, vivo durante a chamada.
    unsafe {
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc,
            hInstance: win::instance(),
            lpszClassName: name.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: icon(win::metric(SM_CXICON), win::metric(SM_CYICON)),
            hIconSm: small_icon(),
            ..Default::default()
        });
    }
}

pub fn main() -> ExitCode {
    if becopy::platform::run_helper() {
        return ExitCode::SUCCESS;
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--quit") {
        return quit_other();
    }
    let launch = match &args[..] {
        [option, file] if option == "--request" => {
            let text = explorer::take_request(Path::new(file)).ok();
            let Some(l) = text.and_then(|t| Launch::decode(&t)) else { return ExitCode::FAILURE };
            l
        }
        _ => Launch::parse(args),
    };
    if hand_over(&launch) {
        return ExitCode::SUCCESS;
    }
    dialogs::start();
    dark_menus();
    let drawing = theme::start();
    register(HUB_CLASS, Some(hub_proc));
    register(MAIN_CLASS, Some(main_proc));
    register(COPY_CLASS, Some(copy_proc));
    let history_path = History::default_path();
    let history = history_path.as_deref().map(History::load);
    let history_path = history_path.filter(|_| matches!(history, Some(Ok(_))));
    // Vive até o programa sair: as mensagens do Windows podem chegar a qualquer momento.
    let app = Box::leak(Box::new(App {
        hub: Cell::new(null_mut()),
        main: MainWindow::new(),
        windows: RefCell::default(),
        last: Cell::new(null_mut()),
        last_summary: RefCell::default(),
        settings: RefCell::new(Settings::default_path().map(|p| Settings::load(&p)).unwrap_or_default()),
        queue: Arc::default(),
        history: RefCell::new(history.and_then(Result::ok).unwrap_or_default()),
        history_path,
        taskbar: Taskbar::new(),
        // SAFETY: texto terminado em zero.
        taskbar_created: unsafe { RegisterWindowMessageW(win::wide("TaskbarCreated").as_ptr()) },
    }));
    APP.with(|a| a.set(app).ok());
    // SAFETY: textos terminados em zero.
    let hub = unsafe {
        CreateWindowExW(
            0,
            win::wide(HUB_CLASS).as_ptr(),
            win::wide("BeCopy").as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            win::instance(),
            null(),
        )
    };
    app.hub.set(hub);
    app.main.create();
    if !drawing || hub.is_null() || app.main.hwnd.get().is_null() {
        win::message_box(null_mut(), "Não foi possível abrir o BeCopy. Nada foi copiado.", MB_ICONERROR);
        return ExitCode::FAILURE;
    }
    // O programa pode ter mudado de pasta ou de versão. Se não der, a extensão antiga continua.
    let _ = app.register();
    tray::add(hub);
    if launch == Launch::Startup {
        match app.settings().startup {
            Startup::Tray => {}
            Startup::Minimized => app.main.open(None, SW_SHOWMINNOACTIVE),
            Startup::Window => app.main.open(None, SW_SHOWNORMAL),
        }
    }
    app.run(launch);
    message_loop(app);
    ExitCode::SUCCESS
}
fn message_loop(app: &App) {
    let mut m = MSG::default();
    // SAFETY: ponteiros válidos durante cada chamada.
    unsafe {
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            // Tab, Enter e Esc funcionam como em um diálogo.
            let windows = app.windows();
            let mut all = windows.iter().map(|w| w.hwnd).chain([app.main.hwnd.get()]);
            if !all.any(|h| IsDialogMessageW(h, &m) != 0) {
                TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_survive_the_trip_to_another_instance() {
        let parse = |a: &[&str]| Launch::parse(a.iter().map(OsString::from).collect());
        for args in [
            &[][..],
            &["--startup"],
            &[r"C:\ação.txt", r"D:\b"],
            &["--copy", r"D:\x", r"C:\a", r"C:\b c"],
            &["--move", r"D:\x", r"C:\a"],
            &["--clean", r"C:\a"],
        ] {
            let l = parse(args);
            assert_eq!(Launch::decode(&l.encode()), Some(l));
        }
        let sources = vec![PathBuf::from(r"C:\a b"), r"C:\c".into()];
        for move_files in [false, true] {
            let paste = Launch::Paste { sources: sources.clone(), dest: r"D:\".into(), move_files };
            assert_eq!(Launch::decode(&paste.encode()), Some(paste));
            let pick = Launch::Pick { sources: sources.clone(), move_files };
            assert_eq!(Launch::decode(&pick.encode()), Some(pick));
        }
        assert_eq!(parse(&["--copy", "x"]), Launch::Open(vec![std::path::absolute("x").unwrap()]));
        assert_eq!(Launch::decode(&[]), None);
        assert_eq!(Launch::decode(&[u16::from(b'C'), 0, 65]), None);
    }
}

//! Janela de uma operação: progresso, perguntas e relatório, no estilo da janela do Windows.

use crate::app::{self, app};
use crate::controls::{Buttons, Look};
use crate::dialogs::{self, Progress};
use crate::frame::{self, BAR, Frame};
use crate::theme::*;
use crate::tray;
use crate::win::{self, Child, HFONT, HWND, LPARAM, LRESULT, RECT, WPARAM};
use becopy::operation::{Operation, PackageChoice, Request, Stage, Status};
use becopy::settings::Packages;
use becopy::text::{bytes, disk, duration, number, plural, remaining};
use becopy::{Dedup, Issue, Kind, Policy};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::UI::Controls::SetWindowTheme;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const PAUSE: u16 = 200;
const CANCEL: u16 = 201;
const MORE: u16 = 202;
const PACKAGES_1: u16 = 203;
const PACKAGES_2: u16 = 204;
const PACKAGES_3: u16 = 205;
const ALWAYS: u16 = 206;
const RESUME: u16 = 212;
const RETRY: u16 = 213;
const SAVE: u16 = 214;
const CLOSE: u16 = 215;
const LIST: u16 = 216;
/// Respostas sobre arquivos que já existem, na ordem em que aparecem.
const CONFLICTS: [(u16, Policy, &str, &str); 5] = [
    (207, Policy::Overwrite, "Substituir os arquivos no destino", ""),
    (208, Policy::Skip, "Pular estes arquivos", ""),
    (209, Policy::Different, "Substituir só os diferentes", "Pula os que têm o mesmo tamanho e a mesma data"),
    (210, Policy::Newer, "Substituir só se o da origem for mais novo", ""),
    (211, Policy::KeepBoth, "Manter os dois", "O novo recebe um número no nome"),
];

const WIDTH: i32 = 500;
const MARGIN: i32 = 20;
/// Altura da lista do relatório e de cada linha dos detalhes.
const LIST_HEIGHT: i32 = 170;
const DETAIL: i32 = 22;
/// Cópia rápida nem chega a abrir janela.
const SHOW_AFTER: Duration = Duration::from_millis(500);
/// Linhas mostradas na lista. O relatório salvo tem todas.
const LIST_MAX: usize = 5000;

pub struct CopyWindow {
    pub hwnd: HWND,
    list: HWND,
    list_font: Cell<HFONT>,
    frame: Frame,
    buttons: Buttons,
    operation: RefCell<Operation>,
    status: RefCell<Status>,
    issues: RefCell<Vec<Issue>>,
    /// Falta receber o fim da operação.
    active: Cell<bool>,
    /// Veio de recortar: ao terminar, esvazia a área de transferência.
    cut: bool,
    always: Cell<bool>,
    started: Cell<Instant>,
    /// O que está desenhado agora.
    shown: Cell<Stage>,
    notice: RefCell<Option<String>>,
    chart: Cell<RECT>,
    list_box: Cell<RECT>,
    title: RefCell<String>,
    summary: RefCell<String>,
}
impl Drop for CopyWindow {
    fn drop(&mut self) {
        win::destroy(self.hwnd);
        delete_font(self.list_font.get());
    }
}

impl CopyWindow {
    /// Cria a janela, ainda escondida, e inicia a operação.
    pub fn start(request: Request, cut: bool) -> CopyWindow {
        // SAFETY: textos terminados em zero.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                win::wide(app::COPY_CLASS).as_ptr(),
                win::wide("BeCopy").as_ptr(),
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
                100,
                100,
                WIDTH,
                200,
                null_mut(),
                null_mut(),
                win::instance(),
                null(),
            )
        };
        use_dpi(hwnd);
        let buttons = Buttons::default();
        let add = |id, text: &str, look| buttons.add(hwnd, id, text, look, BACK);
        add(PAUSE, "Pausar", Look::Pause);
        add(CANCEL, "Cancelar", Look::Cancel);
        add(MORE, "Menos detalhes", Look::Nav);
        for id in [PACKAGES_1, PACKAGES_2, PACKAGES_3] {
            add(id, "", Look::Command);
        }
        add(ALWAYS, "Fazer sempre assim (dá para mudar nas Opções)", Look::Check);
        for (id, _, text, sub) in CONFLICTS {
            add(id, text, Look::Command).set_label(text, sub);
        }
        add(RESUME, "Continuar", Look::Primary);
        add(RETRY, "Tentar de novo", Look::Primary);
        add(SAVE, "Salvar relatório…", Look::Normal);
        add(CLOSE, "Fechar", Look::Normal);
        let style = WS_VSCROLL | WS_HSCROLL | (LBS_NOINTEGRALHEIGHT | LBS_NOSEL) as u32;
        let list = win::child(hwnd, &Child { class: "LISTBOX", text: "", style, id: LIST });
        let list_font = new_font(12, 400);
        win::set_font(list, list_font);
        win::send(list, LB_SETHORIZONTALEXTENT, s(1600) as WPARAM, 0);
        // SAFETY: textos terminados em zero.
        unsafe { SetWindowTheme(list, win::wide("DarkMode_Explorer").as_ptr(), null()) };
        app::hide_focus(hwnd);
        frame::dark(hwnd);
        CopyWindow {
            hwnd,
            list,
            list_font: Cell::new(list_font),
            frame: Frame::fixed(),
            buttons,
            operation: RefCell::new(Operation::start(request)),
            status: RefCell::default(),
            issues: RefCell::default(),
            active: Cell::new(true),
            cut,
            always: Cell::new(false),
            started: Cell::new(Instant::now()),
            shown: Cell::new(Stage::Reading),
            notice: RefCell::default(),
            chart: Cell::default(),
            list_box: Cell::default(),
            title: RefCell::default(),
            summary: RefCell::default(),
        }
    }

    pub fn active(&self) -> bool {
        self.active.get()
    }
    pub fn paused(&self) -> bool {
        self.status.borrow().copy.paused
    }
    pub fn pause(&self, on: bool) {
        self.operation.borrow().pause(on);
    }
    pub fn cancel(&self) {
        self.operation.borrow().cancel();
    }
    pub fn set_profile(&self, p: becopy::Profile) {
        self.operation.borrow().set_profile(p);
    }
    pub fn has_report(&self) -> bool {
        !self.issues.borrow().is_empty()
    }
    /// Trabalho feito e total, para a dica da bandeja.
    pub fn work(&self) -> (u64, u64) {
        let s = self.status.borrow();
        (s.copy.work_done, s.copy.work_total)
    }
    /// Copiando, Movendo ou Limpando.
    pub fn verb(&self) -> &'static str {
        match &self.operation.borrow().request {
            r if r.is_clean() => "Limpando",
            Request::Hash { .. } => "Calculando",
            Request::Check { .. } => "Conferindo",
            Request::Erase { .. } => "Excluindo",
            r if r.is_move() => "Movendo",
            _ => "Copiando",
        }
    }
    fn is_clean(&self) -> bool {
        self.operation.borrow().request.is_clean()
    }
    fn is_move(&self) -> bool {
        self.operation.borrow().request.is_move()
    }
    /// Checksums e exclusão segura: o resultado é o que a pessoa quer ver, então a janela não se
    /// fecha sozinha no fim.
    fn is_tool(&self) -> bool {
        use Request::{Check, Erase, Hash};
        matches!(self.operation.borrow().request, Hash { .. } | Check { .. } | Erase { .. })
    }
    /// Com conferência, cada byte é trabalhado duas vezes.
    fn verifies(&self) -> bool {
        matches!(&self.operation.borrow().request,
            Request::Copy { options, .. } if options.verify || options.move_files)
    }

    // ------------------------------------------------------------ montagem

    /// Monta a janela conforme a etapa e ajusta a altura. Devolve a altura.
    fn layout(&self) -> i32 {
        use_dpi(self.hwnd);
        let b = &self.buttons;
        let (w, m) = (s(WIDTH), s(MARGIN));
        let right = w - m;
        let mut y = s(BAR) + s(14);
        let stage = self.status.borrow().stage;
        self.shown.set(stage);
        let mut shown = Vec::new();
        let mut put = |id: u16, x, y, w, h| {
            b.place(id, x, y, w, h, true);
            shown.push(id);
        };
        let width = |id| b.get(id).width();
        let mut list_top = None;
        match stage {
            Stage::AskErase => {
                y += s(112);
                let gone = "Sem volta: não vão para a Lixeira";
                b.get(PACKAGES_1).danger.set(true);
                b.get(PACKAGES_1).set_label("Sobrescrever e excluir", gone);
                b.get(PACKAGES_2).set_label("Não excluir nada", "");
                put(PACKAGES_1, m, y, right - m, s(56));
                put(PACKAGES_2, m, y + s(62), right - m, s(40));
                y += s(118);
            }
            Stage::AskPackages | Stage::AskConflicts => {
                y += s(if stage == Stage::AskPackages { 92 } else { 62 });
                if self.is_clean() {
                    list_top = Some(y);
                    y += s(LIST_HEIGHT + 10);
                }
                let mut command = |id, y: &mut i32| {
                    let h = s(if b.get(id).has_sub() { 56 } else { 40 });
                    put(id, m, *y, right - m, h);
                    *y += h + s(6);
                };
                if stage == Stage::AskConflicts {
                    CONFLICTS.iter().for_each(|c| command(c.0, &mut y));
                    y += s(10);
                } else {
                    let answers = self.package_answers();
                    let (clean, count) = (self.is_clean(), answers.len());
                    for (id, (_, text, sub)) in (PACKAGES_1..).zip(answers) {
                        let danger = id == PACKAGES_1 && (clean || self.is_move());
                        b.get(id).danger.set(danger);
                        b.get(id).set_label(text, sub);
                    }
                    (PACKAGES_1..).take(count).for_each(|id| command(id, &mut y));
                    if clean {
                        y += s(10);
                    } else {
                        y += s(4);
                        put(ALWAYS, m, y, width(ALWAYS), s(28));
                        y += s(42);
                    }
                }
            }
            Stage::Done => {
                y += s(62);
                list_top = Some(y);
                y += s(LIST_HEIGHT + 12);
                let mut x = right;
                let retry = self.operation.borrow().can_retry();
                for id in [CLOSE, SAVE, RETRY] {
                    if id != RETRY || retry {
                        x -= width(id);
                        put(id, x, y, width(id), s(32));
                        x -= s(6);
                    }
                }
                y += s(48);
            }
            Stage::Reading | Stage::Working | Stage::Copying | Stage::Purging => {
                let copying = stage == Stage::Copying;
                let full = app().settings().details && copying;
                put(CANCEL, right - s(30), y + s(24), s(30), s(30));
                if copying || stage == Stage::Working {
                    put(PAUSE, right - s(62), y + s(24), s(30), s(30));
                }
                y += s(64);
                self.chart.set(rect(m, y, right, y + s(if full { 96 } else { 14 })));
                y = self.chart.get().bottom + s(12);
                if self.notice.borrow().is_some() {
                    let waiting = self.status.borrow().copy.reconnecting;
                    b.get(RESUME).set_label(if waiting { "Tentar agora" } else { "Continuar" }, "");
                    put(RESUME, right - width(RESUME), y + s(2), width(RESUME), s(32));
                    y += s(46);
                }
                if full {
                    y += s(DETAIL) * 5 + s(6);
                }
                let more = if app().settings().details { "Menos detalhes" } else { "Mais detalhes" };
                b.get(MORE).set_label(more, "");
                put(MORE, s(10), y + s(5), width(MORE), s(30));
                y += s(40);
            }
        }
        if let Some(top) = list_top {
            let r = rect(m, top, right, top + s(LIST_HEIGHT));
            self.list_box.set(r);
            win::place(self.list, m + 1, top + 1, right - m - 2, s(LIST_HEIGHT) - 2, true);
        } else {
            win::show(self.list, SW_HIDE);
        }
        for id in b.ids() {
            if !shown.contains(&id) {
                win::show(b.get(id).hwnd, SW_HIDE);
            }
        }
        let r = win::client(self.hwnd);
        if (r.right, r.bottom) != (w, y) {
            win::set_pos(self.hwnd, 0, 0, w, y, SWP_NOMOVE);
        }
        win::invalidate(self.hwnd);
        y
    }
    /// Respostas possíveis sobre os pacotes, na ordem dos botões.
    fn package_answers(&self) -> Vec<(PackageChoice, &'static str, &'static str)> {
        use PackageChoice::{Include, Purge, Skip};
        const GONE: &str = "Exclusão definitiva: não vão para a Lixeira";
        const ALL: &str = "Inclui os pacotes, como o Windows faria";
        match (self.is_clean(), self.is_move()) {
            (true, _) => vec![(Purge, "Excluir estas pastas", GONE), (Skip, "Não excluir nada", "")],
            (_, true) => vec![
                (Purge, "Mover sem os pacotes e excluí-los da origem", GONE),
                (Skip, "Mover sem os pacotes", "Os pacotes continuam na origem"),
                (Include, "Mover tudo", ALL),
            ],
            _ => vec![
                (Skip, "Copiar sem os pacotes", "Eles podem ser baixados de novo no destino"),
                (Include, "Copiar tudo", ALL),
            ],
        }
    }
    /// Mostra a janela, com o relatório ou o andamento.
    pub fn show(&self, front: bool) {
        if !win::visible(self.hwnd) {
            let h = self.layout();
            let area = app::work_area();
            // Em cascata, sem cobrir as outras.
            let others = app().windows().iter().filter(|o| win::visible(o.hwnd)).count() as i32;
            let step = s(34) * (others % 7);
            let x = (area.left + area.right - s(WIDTH)) / 2 + step;
            let y = area.top.max((area.top + area.bottom - h) / 2 - s(100)) + step;
            win::set_pos(self.hwnd, x, y, 0, 0, SWP_NOSIZE);
            win::show(self.hwnd, if front { SW_SHOWNORMAL } else { SW_SHOWNOACTIVATE });
        } else if win::minimized(self.hwnd) && front {
            win::show(self.hwnd, SW_RESTORE);
        }
        if front {
            win::to_front(self.hwnd);
        }
    }

    // ------------------------------------------------------------ andamento

    /// Traz as novidades do motor. Chamada pelo timer enquanto a operação está ativa.
    pub fn pull(&self) {
        let ended = self.operation.borrow().finished();
        let status = self.operation.borrow().status();
        let (stage, notice) = (status.stage, status.copy.notice.clone());
        self.buttons.set_on(PAUSE, status.copy.paused);
        *self.status.borrow_mut() = status;
        let question = matches!(stage, Stage::AskPackages | Stage::AskConflicts | Stage::AskErase);
        let asking = question || notice.is_some();
        let changed =
            stage != self.shown.get() || self.notice.replace(notice) != self.status.borrow().copy.notice;
        let visible = win::visible(self.hwnd);
        // A janela aparece na hora se houver uma pergunta, ou depois de meio segundo.
        let due =
            if asking { changed || !visible } else { !visible && self.started.get().elapsed() >= SHOW_AFTER };
        if ended {
            return self.done();
        }
        if due {
            if stage == Stage::AskPackages && self.is_clean() {
                self.fill_list();
            }
            self.layout();
            self.show(true);
            // O foco não começa em uma resposta que exclui arquivos.
            let safe = stage == Stage::AskPackages && !self.is_clean() && !self.is_move();
            win::focus(if safe { self.buttons.get(PACKAGES_1).hwnd } else { self.hwnd });
        } else if visible && changed {
            self.layout();
        } else if visible {
            win::invalidate(self.hwnd);
        }
        let part = self.part();
        let progress = match stage {
            Stage::Reading => Progress::Unknown,
            _ if asking || self.paused() => Progress::Paused(part),
            _ => Progress::Running(part),
        };
        app().taskbar().set(self.hwnd, progress);
        let title = if self.work().1 > 0 { format!("{} - BeCopy", self.percent()) } else { "BeCopy".into() };
        if *self.title.borrow() != title {
            win::set_text(self.hwnd, &title);
            *self.title.borrow_mut() = title;
        }
    }
    /// Quanto já foi feito, de 0 a 1.
    fn part(&self) -> f64 {
        let s = &self.status.borrow().copy;
        let (done, total) =
            if s.work_total > 0 { (s.work_done, s.work_total) } else { (s.files_done, s.files_total) };
        if total == 0 { 0.0 } else { (done as f64 / total as f64).min(1.0) }
    }
    fn percent(&self) -> String {
        format!("{}%", (self.part() * 100.0) as u32)
    }
    /// Busca o relatório e enche a lista. Falhas entram no topo.
    fn fill_list(&self) {
        let mut issues = self.operation.borrow().issues(0);
        issues.sort_by_key(|i| i.kind != Kind::Error);
        win::send(self.list, WM_SETREDRAW, 0, 0);
        win::send(self.list, LB_RESETCONTENT, 0, 0);
        for i in issues.iter().take(LIST_MAX) {
            let line = win::wide(format!("{}  ·  {}  ·  {}", kind_name(i.kind), i.path.display(), i.msg));
            win::send(self.list, LB_ADDSTRING, 0, line.as_ptr() as LPARAM);
        }
        win::send(self.list, WM_SETREDRAW, 1, 0);
        win::invalidate(self.list);
        *self.issues.borrow_mut() = issues;
    }
    /// Encerra: resumo, relatório e janela. Sem problemas, a janela se fecha sozinha.
    fn done(&self) {
        self.fill_list();
        self.active.set(false);
        self.title.borrow_mut().clear();
        win::set_text(self.hwnd, "BeCopy");
        app().taskbar().set(self.hwnd, Progress::None);
        let s = self.status.borrow().clone();
        let summary = match &self.operation.borrow().request {
            Request::Clean { .. } => clean_summary(&s),
            Request::Hash { .. } => tool_summary(&s, "arquivo lido", "arquivos lidos"),
            Request::Check { .. } => tool_summary(&s, "arquivo confere", "arquivos conferem"),
            Request::Erase { .. } => tool_summary(&s, "arquivo excluído", "arquivos excluídos"),
            Request::Copy { options, .. } => {
                if self.cut && !s.copy.cancelled && s.copy.files_failed == 0 {
                    dialogs::forget_cut(app().hub(), &options.sources[0]);
                }
                if options.move_files && s.copy.packages_kept > 0 && !s.copy.cancelled {
                    let kept = plural(s.copy.packages_kept, "pasta ficou", "pastas ficaram");
                    tray::balloon(
                        "Pacotes mantidos na origem",
                        &format!("{kept} na origem. Para excluir, use Limpar pacotes."),
                    );
                }
                copy_summary(&s, options.dedup)
            }
        };
        *self.summary.borrow_mut() = summary.clone();
        app().set_last(self.hwnd, summary);
        let attention = self.issues.borrow().iter().any(|i| matches!(i.kind, Kind::Error | Kind::Warning));
        if (attention || self.is_tool()) && !s.copy.cancelled {
            self.layout();
            self.show(false);
            app::flash(self.hwnd);
        } else {
            win::show(self.hwnd, SW_HIDE);
        }
        app().main().refresh();
    }

    // ------------------------------------------------------------ desenho

    fn paint(&self, c: &Canvas, r: RECT) {
        let status = self.status.borrow();
        let copy = &status.copy;
        let (m, stage) = (s(MARGIN), self.shown.get());
        let (right, y) = (r.right - m, s(BAR) + s(14));
        let line = |y, h| rect(m, y, right, y + s(h));
        let state = if copy.paused {
            format!("Pausado: {}", self.percent())
        } else {
            format!("{} concluído", self.percent())
        };
        let title = match stage {
            Stage::Reading => "Lendo os arquivos",
            Stage::AskPackages => "Pacotes encontrados",
            Stage::AskConflicts => "Substituir ou pular arquivos",
            Stage::Purging => "Excluindo pacotes",
            Stage::AskErase => "Exclusão segura",
            Stage::Working => self.verb(),
            Stage::Done => "Relatório",
            Stage::Copying => &state,
        };
        self.frame.draw(self.hwnd, c, r, title);
        match stage {
            Stage::AskPackages => {
                let p = &status.packages;
                let head = if p.count == 1 {
                    "Encontrei uma pasta de pacotes".into()
                } else {
                    format!("Encontrei {} pastas de pacotes", number(p.count))
                };
                c.text(&head, line(y, 28), Font::Head, INK, LEFT);
                c.text(&p.names, line(y + s(34), 20), Font::Text, LINK, LEFT);
                let mut size = format!("{}, {}", plural(p.files, "arquivo", "arquivos"), bytes(p.bytes));
                if !self.is_clean() {
                    size += &format!(" de um total de {}", bytes(copy.bytes_total));
                }
                c.text(&size, line(y + s(56), 20), Font::Text, MUTED, LEFT);
                if self.is_clean() {
                    c.round(self.list_box.get(), s(4), FIELD, Some(LINE));
                }
            }
            Stage::AskErase => {
                let n = plural(copy.files_total, "arquivo", "arquivos");
                c.text(&format!("Excluir {n}?"), line(y, 28), Font::Head, INK, LEFT);
                let size = format!("{} de conteúdo serão sobrescritos", bytes(copy.bytes_total));
                c.text(&size, line(y + s(34), 20), Font::Text, MUTED, LEFT);
                let note = "Em SSD e pendrive, o próprio disco pode guardar cópias antigas que nenhum \
                            programa alcança.";
                c.text(note, line(y + s(58), 40), Font::Text, AMBER, WRAP);
            }
            Stage::AskConflicts => {
                let n = plural(
                    status.conflicts,
                    "arquivo já existe no destino",
                    "arquivos já existem no destino",
                );
                c.text(&n, line(y, 28), Font::Head, INK, LEFT);
                self.paint_route(c, copy.files_total, y + s(33), right);
            }
            Stage::Done => {
                let failed = self.issues.borrow().iter().filter(|i| i.kind == Kind::Error).count() as u64;
                let head = if failed > 0 {
                    format!("Concluído com {}", plural(failed, "falha", "falhas"))
                } else {
                    "Concluído".into()
                };
                c.text(&head, line(y, 28), Font::Head, if failed > 0 { RED } else { INK }, LEFT);
                c.text(&self.summary.borrow(), line(y + s(33), 20), Font::Text, MUTED, LEFT);
                c.round(self.list_box.get(), s(4), FIELD, Some(LINE));
            }
            _ => {
                let above = match (stage, self.is_clean()) {
                    (Stage::Reading, true) => "Procurando pastas de pacotes",
                    (Stage::Reading, _) => "Lendo tudo antes de começar",
                    (_, true) => "Excluindo as pastas de pacotes",
                    (Stage::Working, _) => match &self.operation.borrow().request {
                        Request::Hash { .. } => "Calculando os checksums",
                        Request::Check { .. } => "Comparando os arquivos com os checksums",
                        _ => "Sobrescrevendo e excluindo",
                    },
                    _ => "Tudo foi movido. Falta excluir os pacotes da origem",
                };
                let big = match stage {
                    Stage::Reading => {
                        let items = plural(copy.files_total, "item", "itens");
                        format!("{items} ({})", bytes(copy.bytes_total))
                    }
                    Stage::Purging => plural(copy.purged_files, "arquivo excluído", "arquivos excluídos"),
                    _ => state,
                };
                if stage == Stage::Copying {
                    self.paint_route(c, copy.files_total, y, right);
                } else {
                    c.text(above, line(y, 20), Font::Text, MUTED, LEFT);
                }
                c.text(&big, rect(m, y + s(24), right - s(70), y + s(54)), Font::Percent, INK, LEFT);
                self.paint_chart(c, &status, !matches!(stage, Stage::Copying | Stage::Working));
                self.paint_details(c, &status, right);
                c.fill(rect(0, r.bottom - s(41), r.right, r.bottom - s(40)), LINE);
            }
        }
    }
    /// "Copiando 1.234 itens de X para Y", com os nomes das pastas em azul.
    fn paint_route(&self, c: &Canvas, files: u64, y: i32, right: i32) {
        let operation = self.operation.borrow();
        let Request::Copy { options, .. } = &operation.request else { return };
        let source = options.sources.first().map_or(Path::new(""), PathBuf::as_path);
        let from = place_name(source.parent().unwrap_or(source));
        let mut to = place_name(&std::path::absolute(&options.dest).unwrap_or(options.dest.clone()));
        if !options.also.is_empty() {
            to += &format!(" e mais {}", options.also.len());
        }
        let start = format!("{} {} de ", self.verb(), plural(files, "item", "itens"));
        let width = |t: &str| c.width(t, Font::Text);
        let mut x = s(MARGIN);
        let room = right - x - width(&start) - width(" para ");
        // Se não couber, a origem cede espaço para o destino, até a metade.
        let from_width = width(&from).min(s(40).max((room / 2).max(room - width(&to))));
        for (text, color, w) in [
            (start.as_str(), MUTED, width(&start)),
            (&from, LINK, from_width),
            (" para ", MUTED, width(" para ")),
            (&to, LINK, width(&to)),
        ] {
            c.text(text, rect(x, y, right.min(x + w + 1), y + s(20)), Font::Text, color, LEFT);
            x += w;
            if x >= right {
                break;
            }
        }
    }
    /// Barra de progresso ou, com detalhes, o gráfico. O eixo x é o progresso, como no Windows.
    fn paint_chart(&self, c: &Canvas, status: &Status, busy: bool) {
        let r = self.chart.get();
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        c.fill(r, FIELD);
        if busy {
            let block = w / 4;
            let x = r.left + (app::ticks() / 4 % (w + block) as u64) as i32 - block;
            c.fill(rect(x.max(r.left), r.top, (x + block).min(r.right), r.bottom), BLUE);
            return;
        }
        let copy = &status.copy;
        let (high, low) = if copy.paused { (AMBER, AMBER_DIM) } else { (GREEN, GREEN_DIM) };
        let part = self.part();
        let done = rect(r.left, r.top, r.left + (f64::from(w) * part) as i32, r.bottom);
        if h <= s(20) {
            c.fill(done, high);
            return;
        }
        c.fill(done, low);
        c.smooth(false);
        let grid = |x1, y1, x2, y2| {
            c.lines_alpha(&[win::POINT { x: x1, y: y1 }, win::POINT { x: x2, y: y2 }], WHITE, 28, 1)
        };
        (1..10).map(|i| r.left + w * i / 10).for_each(|x| grid(x, r.top, x, r.bottom));
        (1..4).map(|i| r.top + h * i / 4).for_each(|y| grid(r.left, y, r.right, y));
        c.smooth(true);
        let top = status.history.iter().map(|p| p.speed).fold(1.0, f32::max) * 1.25;
        let height = |speed: f32| r.bottom as f32 - h as f32 * (speed / top).min(1.0);
        if let [first, _, ..] = status.history[..] {
            let mut x = r.left as f32;
            let mut points = vec![(x, r.bottom as f32), (x, height(first.speed))];
            for p in &status.history {
                x = x.max(r.left as f32 + w as f32 * p.at.min(part as f32));
                points.push((x, height(p.speed)));
            }
            points.push((x, r.bottom as f32));
            c.polygon(&points, high, 190);
        }
        if !copy.paused && copy.speed > 0.0 {
            let y = height(copy.speed as f32) as i32;
            c.fill(rect(r.left, y, r.right, y + 1), INK);
            let speed = if self.verifies() { copy.speed / 2.0 } else { copy.speed };
            let above = y - s(20) >= r.top;
            let (t, b) = if above { (y - s(20), y) } else { (y + s(1), y + s(20)) };
            let label = format!("Velocidade: {}/s", bytes(speed as u64));
            c.text(&label, rect(r.left, t, r.right - s(6), b), Font::Small, INK, RIGHT);
        }
    }
    fn paint_details(&self, c: &Canvas, status: &Status, right: i32) {
        let (m, copy) = (s(MARGIN), &status.copy);
        let mut y = self.chart.get().bottom + s(12);
        if let Some(n) = &*self.notice.borrow() {
            let edge = right - self.buttons.get(RESUME).width() - s(12);
            c.text(n, rect(m, y, edge, y + s(40)), Font::Text, AMBER, WRAP);
            y += s(46);
        }
        if status.stage != Stage::Copying || !app().settings().details {
            return;
        }
        let name = copy.current.as_ref().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy();
        let name = match copy.unlocking {
            0 => name.into_owned(),
            n => format!("Preparando {} em uso", plural(n, "arquivo", "arquivos")),
        };
        let time = match copy.remaining {
            _ if copy.paused => "Pausado".into(),
            Some(t) => remaining(t),
            None => "Calculando…".into(),
        };
        let settled = copy.files_done + copy.files_skipped + copy.files_failed;
        let left = number(copy.files_total.saturating_sub(settled));
        let left = format!("{left} ({})", bytes(copy.bytes_total.saturating_sub(copy.bytes_done)));
        let threads = format!("{}  ·  CPU {}%  ·  memória {}%", copy.threads, copy.cpu, copy.memory);
        let mut disks = status.disks.map_or(String::new(), |(a, b)| format!("{} para {}", disk(a), disk(b)));
        let mut add = |n: u64, one: &str, many: &str| {
            if n > 0 {
                disks += &format!("  ·  {}", plural(n, one, many));
            }
        };
        add(copy.dup_files, "repetido", "repetidos");
        add(copy.excluded, "ignorado", "ignorados");
        let active = app().active() as u64;
        add(if active > 1 { active } else { 0 }, "operação", "operações");
        for (label, value) in [
            ("Nome:", &name),
            ("Tempo restante:", &time),
            ("Itens restantes:", &left),
            ("Threads:", &threads),
            ("Discos:", &disks),
        ] {
            c.text(label, rect(m, y, m + s(124), y + s(DETAIL)), Font::Text, MUTED, LEFT);
            c.text(value, rect(m + s(124), y, right, y + s(DETAIL)), Font::Text, INK, LEFT);
            y += s(DETAIL);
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
                if self.buttons.draw(l) {
                    return 1;
                }
            }
            WM_CTLCOLORLISTBOX => return field_colors(w as _),
            WM_COMMAND => {
                if let Some(id) = self.buttons.clicked(w) {
                    self.command(id);
                } else if w as u16 == IDCANCEL as u16 {
                    win::post(h, WM_CLOSE, 0, 0);
                }
                return 0;
            }
            WM_DPICHANGED => {
                app::apply_dpi(h, l);
                let new = new_font(12, 400);
                win::set_font(self.list, new);
                delete_font(self.list_font.replace(new));
                self.layout();
                return 0;
            }
            WM_CLOSE => {
                if !self.active() {
                    win::show(h, SW_HIDE);
                } else if app::confirm_cancel(h, false) {
                    self.cancel();
                }
                return 0;
            }
            _ => {}
        }
        win::default_proc(h, m, w, l)
    }
    fn command(&self, id: u16) {
        match id {
            PAUSE | RESUME if self.active() => {
                self.pause(id == PAUSE && !self.paused());
                self.pull();
            }
            CANCEL => self.cancel(),
            MORE => {
                app().change(|c| c.details = !c.details);
                self.layout();
            }
            ALWAYS => {
                self.always.set(!self.always.get());
                self.buttons.set_on(ALWAYS, self.always.get());
            }
            PACKAGES_1 | PACKAGES_2 if self.shown.get() == Stage::AskErase => {
                self.operation.borrow().answer_erase(id == PACKAGES_1);
            }
            PACKAGES_1..=PACKAGES_3 => {
                let answers = self.package_answers();
                let Some((choice, ..)) = answers.get((id - PACKAGES_1) as usize) else { return };
                if self.always.get() && !self.is_clean() {
                    app().change(|c| {
                        c.purge = *choice == PackageChoice::Purge;
                        c.packages =
                            if *choice == PackageChoice::Include { Packages::Copy } else { Packages::Skip };
                    });
                    app().main().sync();
                }
                self.operation.borrow().answer_packages(*choice);
            }
            RETRY => {
                if self.operation.borrow_mut().retry() {
                    self.active.set(true);
                    app::start_timer();
                }
            }
            SAVE => self.save_report(),
            CLOSE => win::show(self.hwnd, SW_HIDE),
            _ => {
                if let Some(c) = CONFLICTS.iter().find(|c| c.0 == id) {
                    self.operation.borrow().answer_conflicts(c.1);
                }
            }
        }
    }
    /// Salva o relatório em CSV (UTF-8 com BOM, para o Excel reconhecer os acentos).
    fn save_report(&self) {
        let Some(path) = dialogs::save_report(self.hwnd) else { return };
        let quote = |t: &str| format!("\"{}\"", t.replace('"', "\"\""));
        let mut text = String::from("\u{FEFF}Tipo;Arquivo;Detalhe\r\n");
        for i in self.issues.borrow().iter() {
            let file = i.path.display().to_string();
            text += &format!("{};{};{}\r\n", kind_name(i.kind), quote(&file), quote(&i.msg));
        }
        if let Err(e) = std::fs::write(path, text) {
            let msg = format!("Não foi possível salvar o relatório.\n{e}");
            win::message_box(self.hwnd, &msg, MB_ICONWARNING);
        }
    }
}

/// Nome do tipo de linha do relatório.
fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Error => "Falha",
        Kind::Warning => "Aviso",
        Kind::Excluded => "Pacote ou filtro",
        Kind::Duplicate => "Repetido",
        Kind::Info => "Nota",
    }
}
/// Nome de uma pasta para mostrar. A raiz de um disco não tem nome próprio.
fn place_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || {
            let root = path.to_string_lossy();
            let letter = root.chars().find(char::is_ascii_alphabetic);
            letter.map_or(root.to_string(), |c| format!("Disco {}", c.to_ascii_uppercase()))
        },
        |n| n.to_string_lossy().into_owned(),
    )
}
fn clean_summary(s: &Status) -> String {
    let c = &s.copy;
    if c.cancelled {
        return "Limpeza cancelada".into();
    }
    if c.packages_purged == 0 {
        let found = c.packages_kept > 0 || s.packages.count > 0;
        return if found { "Nenhuma pasta foi excluída" } else { "Nenhuma pasta de pacotes encontrada" }
            .into();
    }
    let gone = plural(c.packages_purged, "pasta de pacotes excluída", "pastas de pacotes excluídas");
    let mut t = format!("{gone}, {}", plural(c.purged_files, "arquivo", "arquivos"));
    if c.packages_kept == 0 {
        t += &format!(", {} liberados", bytes(s.packages.bytes));
    }
    t
}
fn tool_summary(s: &Status, one: &str, many: &str) -> String {
    let c = &s.copy;
    if c.cancelled {
        return "Cancelado".into();
    }
    let mut t = format!("{}, {}", plural(c.files_done, one, many), bytes(c.bytes_done));
    if c.files_failed > 0 {
        t += &format!(" · {}", plural(c.files_failed, "falha", "falhas"));
    }
    t
}
fn copy_summary(s: &Status, dedup: Dedup) -> String {
    let c = &s.copy;
    let files = plural(c.files_done, "arquivo", "arquivos");
    if c.cancelled {
        return format!("Cancelado depois de {files}");
    }
    let mut t = format!("{files}, {} em {}", bytes(c.bytes_done), duration(c.seconds));
    let mut add = |n: u64, one: &str, many: &str| {
        if n > 0 {
            t += &format!(" · {}", plural(n, one, many));
        }
    };
    // Repetidos que não foram copiados também contam como pulados.
    let twins = if dedup == Dedup::Skip { c.dup_files } else { 0 };
    add(c.files_skipped.saturating_sub(twins), "pulado", "pulados");
    add(c.dup_files, "repetido", "repetidos");
    if c.packages_purged > 0 {
        add(c.packages_purged, "pacote excluído da origem", "pacotes excluídos da origem");
    } else {
        add(c.excluded, "ignorado", "ignorados");
    }
    t
}

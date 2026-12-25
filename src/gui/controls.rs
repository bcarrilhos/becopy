//! Botões desenhados pelo programa e o conjunto de botões de cada janela.

use crate::theme::*;
use crate::win::{self, Child, HWND, LPARAM, LRESULT, POINT, WPARAM};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows_sys::Win32::Foundation::COLORREF;
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Aparência de um botão.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Normal,
    Primary,
    /// Parte de um grupo em que só um fica ligado.
    Segment,
    Switch,
    Check,
    /// Item do menu lateral.
    Nav,
    Pause,
    Cancel,
    /// Estrela dos favoritos. Cheia quando ligada.
    Star,
    /// Resposta a uma pergunta, com seta e explicação.
    Command,
}
pub struct Button {
    pub hwnd: HWND,
    pub look: Look,
    pub on: Cell<bool>,
    pub danger: Cell<bool>,
    hot: Cell<bool>,
    text: RefCell<String>,
    sub: RefCell<String>,
    /// Cor do fundo atrás do botão.
    under: COLORREF,
}
impl Button {
    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }
    pub fn has_sub(&self) -> bool {
        !self.sub.borrow().is_empty()
    }
    pub fn set_on(&self, on: bool) {
        if self.on.replace(on) != on {
            win::invalidate(self.hwnd);
        }
    }
    pub fn set_label(&self, text: &str, sub: &str) {
        if *self.text.borrow() != text || *self.sub.borrow() != sub {
            *self.text.borrow_mut() = text.into();
            *self.sub.borrow_mut() = sub.into();
            win::set_text(self.hwnd, text);
            win::invalidate(self.hwnd);
        }
    }
    /// Largura necessária para o texto.
    pub fn width(&self) -> i32 {
        let font = if self.look == Look::Primary { Font::Bold } else { Font::Text };
        text_width(&self.text.borrow(), font) + s(if self.look == Look::Check { 30 } else { 28 })
    }
    pub fn enabled(&self) -> bool {
        win::enabled(self.hwnd)
    }
    pub fn enable(&self, on: bool) {
        win::enable(self.hwnd, on);
    }
}

/// Os botões de uma janela, pelo identificador.
#[derive(Default)]
pub struct Buttons(RefCell<Vec<(u16, Rc<Button>)>>);
impl Buttons {
    pub fn find(&self, id: u16) -> Option<Rc<Button>> {
        self.0.borrow().iter().find(|b| b.0 == id).map(|b| b.1.clone())
    }
    /// Um botão que o programa sabe que existe.
    pub fn get(&self, id: u16) -> Rc<Button> {
        self.find(id).unwrap_or_else(|| panic!("botão {id} não foi criado"))
    }
    pub fn ids(&self) -> Vec<u16> {
        self.0.borrow().iter().map(|b| b.0).collect()
    }
    pub fn add(&self, parent: HWND, id: u16, text: &str, look: Look, under: COLORREF) -> Rc<Button> {
        let hwnd = win::child(parent, &Child { class: "BUTTON", text, style: BS_OWNERDRAW as u32, id });
        let b = Rc::new(Button {
            hwnd,
            look,
            on: Cell::new(false),
            danger: Cell::new(false),
            hot: Cell::new(false),
            text: RefCell::new(text.into()),
            sub: RefCell::default(),
            under,
        });
        // SAFETY: o endereço de um Rc não muda, e a janela é destruída antes dos botões dela.
        unsafe { SetWindowSubclass(hwnd, Some(button_proc), id.into(), Rc::as_ptr(&b) as usize) };
        self.0.borrow_mut().push((id, b.clone()));
        b
    }
    pub fn place(&self, id: u16, x: i32, y: i32, w: i32, h: i32, show: bool) {
        win::place(self.get(id).hwnd, x, y, w, h, show);
    }
    pub fn set_on(&self, id: u16, on: bool) {
        self.get(id).set_on(on);
    }
    /// Trata WM_DRAWITEM. `false` se o controle não é um botão daqui.
    pub fn draw(&self, l: LPARAM) -> bool {
        // SAFETY: em WM_DRAWITEM, o Windows garante o ponteiro durante a mensagem.
        let d = unsafe { &*(l as *const DRAWITEMSTRUCT) };
        let Some(b) = self.find(d.CtlID as u16) else { return false };
        buffered(d.hDC, d.rcItem, b.under, |c| draw_button(c, &b, d));
        true
    }
    /// Botão clicado, a partir de WM_COMMAND. Só vale se estiver habilitado.
    pub fn clicked(&self, w: WPARAM) -> Option<u16> {
        let (id, event) = (w as u16, (w >> 16) as u32);
        let clicked = event == BN_CLICKED || event == BN_DBLCLK;
        self.find(id).filter(|b| clicked && b.enabled()).map(|_| id)
    }
}

/// Acrescenta o destaque ao passar o mouse, que o botão nativo não informa.
unsafe extern "system" fn button_proc(
    h: HWND,
    m: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    button: usize,
) -> LRESULT {
    // SAFETY: ver `Buttons::add`.
    let b = unsafe { &*(button as *const Button) };
    match m {
        WM_MOUSEMOVE if !b.hot.get() => {
            b.hot.set(true);
            win::track_leave(h, false);
            win::invalidate(h);
        }
        WM_MOUSELEAVE => {
            b.hot.set(false);
            win::invalidate(h);
        }
        WM_ERASEBKGND => return 1,
        _ => {}
    }
    // SAFETY: repassa os mesmos argumentos.
    unsafe { DefSubclassProc(h, m, w, l) }
}

fn draw_button(c: &Canvas, b: &Button, d: &DRAWITEMSTRUCT) {
    let state = |flag| d.itemState & flag != 0;
    let (down, off, on, hot) = (state(ODS_SELECTED), state(ODS_DISABLED), b.on.get(), b.hot.get());
    let focus = state(ODS_FOCUS) && !state(ODS_NOFOCUSRECT);
    let ink = match (off, b.danger.get()) {
        (true, _) => OFF,
        (_, true) => RED,
        _ => INK,
    };
    let text = b.text.borrow();
    let r = d.rcItem;
    let (w, h) = (r.right, r.bottom);
    let at = |x, y| POINT { x, y };
    match b.look {
        Look::Switch => {
            let (th, tw) = (s(20), s(36));
            let y = (h - th) / 2;
            let track = match (on, off) {
                (true, true) => EDGE,
                (true, false) => BLUE,
                _ => SELECTED,
            };
            c.round(rect(w - tw, y, w, y + th), th / 2, track, (!on).then_some(EDGE));
            let k = s(14);
            let x = if on { w - k - s(3) } else { w - tw + s(3) };
            let knob = match (off, on) {
                (true, _) => MUTED,
                (_, true) => WHITE,
                _ => INK,
            };
            c.circle(x, y + (th - k) / 2, k, knob);
        }
        Look::Check => {
            let k = s(18);
            let y = (h - k) / 2;
            let edge = match (on, hot) {
                (true, _) => BLUE,
                (_, true) => MUTED,
                _ => EDGE,
            };
            c.round(rect(0, y, k, y + k), s(4), if on { BLUE } else { FIELD }, Some(edge));
            if on {
                let p = |x: i32, dy: i32| at(k * x / 100, y + k * dy / 100);
                c.lines(&[p(25, 52), p(43, 70), p(76, 32)], WHITE, s(2));
            }
            c.text(&text, rect(k + s(8), 0, w, h), Font::Text, ink, LEFT);
        }
        Look::Nav => {
            if on || hot {
                c.round(r, s(6), if on { SELECTED } else { HOVER }, None);
            }
            c.text(&text, rect(s(12), 0, w, h), Font::Text, if on { INK } else { NAV_INK }, LEFT);
        }
        Look::Pause | Look::Cancel => {
            if hot || down {
                c.round(r, s(5), if down { SELECTED } else { HOVER }, None);
            }
            let (x, y, k) = (w / 2, h / 2, s(5));
            if b.look == Look::Cancel {
                c.line(x - k, y - k, x + k, y + k, ink, s(2));
                c.line(x - k, y + k, x + k, y - k, ink, s(2));
            } else if on {
                // Pausado: o botão vira "continuar".
                let p = |x: i32, y: i32| (x as f32, y as f32);
                let i = s(1);
                c.polygon(&[p(x - k + i, y - k - i), p(x + k + i, y), p(x - k + i, y + k + i)], ink, 255);
            } else {
                c.line(x - s(3), y - k, x - s(3), y + k, ink, s(2));
                c.line(x + s(3), y - k, x + s(3), y + k, ink, s(2));
            }
        }
        Look::Star => {
            if hot || down {
                c.round(r, s(5), if down { SELECTED } else { HOVER }, None);
            }
            // Dez pontas alternadas entre o raio de fora e o de dentro, a partir de cima.
            let (x, y, size) = (w as f32 / 2.0, h as f32 / 2.0, s(9) as f32);
            let tip = |i: i32| {
                let angle = (i as f32 * 36.0 - 90.0).to_radians();
                let radius = if i % 2 == 0 { size } else { size * 0.42 };
                (x + radius * angle.cos(), y + radius * angle.sin())
            };
            if on {
                c.polygon(&(0..10).map(tip).collect::<Vec<_>>(), AMBER, 255);
            } else {
                let edge: Vec<POINT> = (0..=10).map(tip).map(|p| at(p.0 as i32, p.1 as i32)).collect();
                c.lines(&edge, if hot { INK } else { MUTED }, 1);
            }
        }
        Look::Command => {
            let lit = hot || focus;
            let back = match (down, lit) {
                (true, _) => SELECTED,
                (_, true) => HOVER,
                _ => FIELD,
            };
            c.round(r, s(6), back, Some(if lit { EDGE } else { LINE }));
            let sub = b.sub.borrow();
            let danger = b.danger.get();
            let (x, y) = (s(16), s(if sub.is_empty() { 20 } else { 19 }));
            let arrow = if danger { RED } else { LINK };
            c.line(x, y, x + s(12), y, arrow, s(2));
            c.lines(&[at(x + s(7), y - s(5)), at(x + s(12), y), at(x + s(7), y + s(5))], arrow, s(2));
            let (left, right) = (s(42), w - s(10));
            if sub.is_empty() {
                c.text(&text, rect(left, 0, right, s(40)), Font::Text, INK, LEFT);
            } else {
                c.text(&text, rect(left, s(8), right, s(30)), Font::Text, INK, LEFT);
                let color = if danger { RED } else { MUTED };
                c.text(&sub, rect(left, s(29), right, s(48)), Font::Small, color, LEFT);
            }
        }
        Look::Normal | Look::Primary | Look::Segment => {
            let (primary, segment) = (b.look == Look::Primary, b.look == Look::Segment);
            let back = if primary {
                match (off, down || hot) {
                    (true, _) => HOVER,
                    (_, true) => BLUE_HOT,
                    _ => BLUE,
                }
            } else {
                match ((segment && on) || (!segment && down), hot) {
                    (true, _) => SELECTED,
                    (_, true) => HOVER,
                    _ => FIELD,
                }
            };
            let edge = (!primary).then_some(if on { EDGE } else { LINE });
            c.round(r, s(if segment { 4 } else { 6 }), back, edge);
            if segment && on {
                c.fill(rect(s(10), h - s(3), w - s(10), h - s(1)), BLUE);
            }
            let color = match (primary, segment && !on) {
                _ if off => OFF,
                (true, _) => WHITE,
                (_, true) => MUTED,
                _ => ink,
            };
            let font = if primary { Font::Bold } else { Font::Text };
            c.text(&text, r, font, color, CENTER);
        }
    }
    if focus && b.look != Look::Command {
        c.outline(rect(1, 1, w - 1, h - 1), LINK, s(1), false);
    }
}

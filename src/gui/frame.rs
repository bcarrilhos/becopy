//! Moldura sem borda: a barra superior com os botões da janela é desenhada pelo programa.

use crate::theme::*;
use crate::win::{self, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use std::cell::Cell;
use std::mem::size_of;
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows_sys::Win32::UI::Controls::MARGINS;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Altura da barra superior e largura de cada botão dela.
pub const BAR: i32 = 40;
const BUTTON: i32 = 46;

pub struct Frame {
    /// Botões da direita para a esquerda, pelos códigos de WM_NCHITTEST.
    buttons: &'static [u32],
    /// Botão sob o mouse. Zero = nenhum.
    hot: Cell<u32>,
}
impl Frame {
    /// Janela que muda de tamanho.
    pub fn resizable() -> Frame {
        Frame { buttons: &[HTCLOSE, HTMAXBUTTON, HTMINBUTTON], hot: Cell::new(0) }
    }
    pub fn fixed() -> Frame {
        Frame { buttons: &[HTCLOSE, HTMINBUTTON], hot: Cell::new(0) }
    }
    fn is_resizable(&self) -> bool {
        self.buttons.contains(&HTMAXBUTTON)
    }
    fn set_hot(&self, h: HWND, hit: u32) {
        if self.hot.replace(hit) != hit {
            win::invalidate_rect(h, rect(0, 0, win::client(h).right, s(BAR)));
        }
    }
    /// Em que parte da janela está este ponto.
    fn hit(&self, h: HWND, p: POINT) -> u32 {
        use_dpi(h);
        let r = win::client(h);
        if self.is_resizable() && !win::maximized(h) {
            let edge = s(6);
            let (left, right) = (p.x < edge, p.x >= r.right - edge);
            match (p.y < edge, p.y >= r.bottom - edge) {
                (true, _) if left => return HTTOPLEFT,
                (true, _) if right => return HTTOPRIGHT,
                (true, _) => return HTTOP,
                (_, true) if left => return HTBOTTOMLEFT,
                (_, true) if right => return HTBOTTOMRIGHT,
                (_, true) => return HTBOTTOM,
                _ if left => return HTLEFT,
                _ if right => return HTRIGHT,
                _ => {}
            }
        }
        if p.y >= s(BAR) {
            return HTCLIENT;
        }
        let i = (r.right - p.x).max(0) / s(BUTTON);
        self.buttons.get(i as usize).copied().unwrap_or(HTCAPTION)
    }

    /// Trata as mensagens da moldura. `None` se a mensagem deve seguir adiante.
    pub fn message(&self, h: HWND, m: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
        let button = Some(w as u32).filter(|b| self.buttons.contains(b));
        match m {
            WM_NCCALCSIZE if w != 0 => {
                if win::maximized(h) {
                    // Maximizada, a janela passa da tela pela largura da moldura.
                    let k = win::metric(SM_CXSIZEFRAME) + win::metric(SM_CXPADDEDBORDER);
                    // SAFETY: com `w` diferente de zero, `l` aponta para esta estrutura.
                    let r = unsafe { &mut (*(l as *mut NCCALCSIZE_PARAMS)).rgrc[0] };
                    *r = rect(r.left + k, r.top + k, r.right - k, r.bottom - k);
                }
                Some(0)
            }
            WM_NCHITTEST => Some(self.hit(h, win::to_client(h, l)) as LRESULT),
            WM_NCMOUSEMOVE => {
                self.set_hot(h, button.unwrap_or(0));
                if button.is_some() {
                    win::track_leave(h, true);
                }
                None
            }
            WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
                self.set_hot(h, 0);
                None
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => button.map(|_| 0),
            WM_NCLBUTTONUP => {
                match button? {
                    HTCLOSE => {
                        win::post(h, WM_CLOSE, 0, 0);
                    }
                    HTMINBUTTON => win::show(h, SW_MINIMIZE),
                    _ => win::show(h, if win::maximized(h) { SW_RESTORE } else { SW_MAXIMIZE }),
                }
                self.set_hot(h, 0);
                Some(0)
            }
            // Sem isto, a barra clássica pisca por cima da desenhada.
            WM_NCACTIVATE => Some(1),
            _ => None,
        }
    }

    pub fn draw(&self, h: HWND, c: &Canvas, r: RECT, title: &str) {
        c.fill(rect(0, 0, r.right, s(BAR)), BACK);
        c.logo(s(16), s(14), s(3));
        c.text(title, rect(s(42), 0, r.right - s(145), s(BAR)), Font::Text, INK, LEFT);
        for (i, b) in (0..).zip(self.buttons) {
            let area = rect(r.right - s(BUTTON) * (i + 1), 0, r.right - s(BUTTON) * i, s(BAR));
            let hot = self.hot.get() == *b;
            if hot {
                c.fill(area, if *b == HTCLOSE { CLOSE_HOT } else { SELECTED });
            }
            let ink = if hot { WHITE } else { GLYPH };
            let (x, y, k) = ((area.left + area.right) / 2, s(BAR) / 2, s(5));
            c.smooth(*b == HTCLOSE);
            match *b {
                HTCLOSE => {
                    c.line(x - k, y - k, x + k, y + k, ink, 1);
                    c.line(x - k, y + k, x + k, y - k, ink, 1);
                }
                HTMINBUTTON => c.line(x - k, y, x + k, y, ink, 1),
                _ if win::maximized(h) => {
                    let d = s(2);
                    c.outline(rect(x - k, y - k + d, x + k - d + 1, y + k + 1), ink, 1, false);
                    c.line(x - k + d, y - k, x + k, y - k, ink, 1);
                    c.line(x + k, y - k, x + k, y + k - d, ink, 1);
                }
                _ => c.outline(rect(x - k, y - k, x + k + 1, y + k + 1), ink, 1, false),
            }
            c.smooth(true);
        }
        c.fill(rect(0, s(BAR) - 1, r.right, s(BAR)), LINE);
    }
}

/// Borda e sombra escuras do Windows em volta da janela sem moldura.
pub fn dark(h: HWND) {
    let set = |what, value: u32| {
        // SAFETY: os dois atributos são de 4 bytes. Um Windows que não os conheça só recusa.
        unsafe {
            DwmSetWindowAttribute(h, what as _, (&raw const value).cast(), size_of::<u32>() as u32);
        }
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set(DWMWA_BORDER_COLOR, EDGE);
    let shadow = MARGINS { cyTopHeight: 1, ..Default::default() };
    // SAFETY: ponteiro válido.
    unsafe { DwmExtendFrameIntoClientArea(h, &shadow) };
    win::set_pos(h, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE);
}

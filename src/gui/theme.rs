//! Aparência: cores, fontes, escala e funções de desenho.

use crate::win::{HFONT, HWND, POINT, RECT, client, wide};
use std::cell::Cell;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{COLORREF, LPARAM};
use windows_sys::Win32::Graphics::Gdi::*;
pub use windows_sys::Win32::Graphics::Gdi::{DRAW_TEXT_FORMAT, HDC};
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

const fn rgb(c: u32) -> COLORREF {
    // O Windows guarda na ordem azul, verde, vermelho.
    (c & 0xFF) << 16 | c & 0xFF00 | c >> 16
}
pub const BACK: COLORREF = rgb(0x1A1A1A);
pub const SIDE: COLORREF = rgb(0x212121);
pub const FIELD: COLORREF = rgb(0x242424);
pub const HOVER: COLORREF = rgb(0x2E2E2E);
pub const SELECTED: COLORREF = rgb(0x3A3A3A);
pub const LINE: COLORREF = rgb(0x333333);
pub const EDGE: COLORREF = rgb(0x484848);
pub const INK: COLORREF = rgb(0xECECEC);
pub const NAV_INK: COLORREF = rgb(0xD0D0D0);
pub const MUTED: COLORREF = rgb(0xA3A3A3);
pub const OFF: COLORREF = rgb(0x6E6E6E);
pub const WHITE: COLORREF = rgb(0xFFFFFF);
pub const BLUE: COLORREF = rgb(0x1F78E0);
pub const BLUE_HOT: COLORREF = rgb(0x3A8CEC);
pub const LINK: COLORREF = rgb(0x7CB7F5);
pub const GREEN: COLORREF = rgb(0x3FB96B);
pub const GREEN_DIM: COLORREF = rgb(0x1E4A30);
pub const AMBER: COLORREF = rgb(0xE5B04A);
pub const AMBER_DIM: COLORREF = rgb(0x574520);
pub const RED: COLORREF = rgb(0xF07168);
pub const CLOSE_HOT: COLORREF = rgb(0xC42B1C);
pub const GLYPH: COLORREF = rgb(0xC8C8C8);

#[derive(Clone, Copy)]
pub enum Font {
    Text,
    Bold,
    Small,
    Head,
    Percent,
}
/// Tamanho e peso de cada fonte, na ordem de [`Font`].
const FONTS: [(i32, i32); 5] = [(14, 400), (14, 600), (12, 400), (18, 600), (22, 400)];

thread_local! {
    static DPI: Cell<i32> = const { Cell::new(0) };
    static LOADED: Cell<[HFONT; 5]> = const { Cell::new([null_mut(); 5]) };
}
/// Converte uma medida do layout (96 dpi) para a escala do monitor.
pub fn s(v: i32) -> i32 {
    (v * DPI.get().max(96) + v.signum() * 48) / 96
}
/// Ajusta escala e fontes ao monitor da janela. Chamada antes de medir ou desenhar.
pub fn use_dpi(h: HWND) {
    // SAFETY: sem ponteiros. Zero se a janela não existe.
    let dpi = match unsafe { GetDpiForWindow(h) } {
        0 => 96,
        d => d as i32,
    };
    if dpi != DPI.get() {
        DPI.set(dpi);
        let old = LOADED.replace(FONTS.map(|(size, weight)| new_font(size, weight)));
        old.into_iter().for_each(delete_font);
    }
}
pub fn delete_font(f: HFONT) {
    if !f.is_null() {
        // SAFETY: fonte criada por `new_font`, fora de uso.
        unsafe { DeleteObject(f) };
    }
}
/// Fonte própria, para controles nativos. Quem cria apaga.
pub fn new_font(size: i32, weight: i32) -> HFONT {
    // SAFETY: nome terminado em zero.
    unsafe {
        CreateFontW(
            -s(size),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            CLEARTYPE_QUALITY.into(),
            0,
            wide(face()).as_ptr(),
        )
    }
}
/// Segoe UI Variable no Windows 11, Segoe UI nos demais.
fn face() -> &'static str {
    const NEW: &str = "Segoe UI Variable Text";
    unsafe extern "system" fn seen(_: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, found: LPARAM) -> i32 {
        // SAFETY: `found` aponta para o Cell de `face`, vivo durante a enumeração.
        unsafe { (*(found as *const Cell<bool>)).set(true) };
        0
    }
    thread_local!(static FOUND: Cell<Option<bool>> = const { Cell::new(None) });
    let found = FOUND.get().unwrap_or_else(|| {
        let found = Cell::new(false);
        let mut l = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        crate::win::copy_wide(&mut l.lfFaceName, NEW);
        // SAFETY: ponteiros válidos durante a chamada; o DC da tela é devolvido.
        unsafe {
            let dc = GetDC(null_mut());
            EnumFontFamiliesExW(dc, &l, Some(seen), &raw const found as LPARAM, 0);
            ReleaseDC(null_mut(), dc);
        }
        FOUND.set(Some(found.get()));
        found.get()
    });
    if found { NEW } else { "Segoe UI" }
}

/// Liga o GDI+. Fica ligado até o programa sair.
pub fn start() -> bool {
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    let mut token = 0;
    // SAFETY: ponteiros válidos; sem saída, porque a thread do GDI+ não foi dispensada.
    unsafe { GdiplusStartup(&mut token, &input, null_mut()) == 0 }
}

pub const LEFT: DRAW_TEXT_FORMAT = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
pub const RIGHT: DRAW_TEXT_FORMAT = DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
pub const CENTER: DRAW_TEXT_FORMAT = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
/// Encurta o meio de um caminho, para o nome do arquivo continuar visível.
pub const PATH: DRAW_TEXT_FORMAT = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_PATH_ELLIPSIS;
pub const WRAP: DRAW_TEXT_FORMAT = DT_LEFT | DT_WORDBREAK;

pub fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT { left, top, right, bottom }
}
fn argb(c: COLORREF, alpha: u32) -> u32 {
    alpha << 24 | (c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF
}

/// Onde se desenha. As cores são as deste módulo e as medidas, em pixels.
pub struct Canvas {
    dc: HDC,
    graphics: *mut GpGraphics,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: criado em `Canvas::new` e usado só aqui.
        unsafe { GdipDeleteGraphics(self.graphics) };
    }
}
impl Canvas {
    fn new(dc: HDC) -> Canvas {
        let mut graphics = null_mut();
        // SAFETY: o DC vive mais que o Canvas. Se falhar, fica nulo, e o GDI+ recusa as chamadas.
        unsafe { GdipCreateFromHDC(dc, &mut graphics) };
        let c = Canvas { dc, graphics };
        c.smooth(true);
        c
    }
    pub fn smooth(&self, on: bool) {
        let mode = if on { SmoothingModeAntiAlias } else { SmoothingModeNone };
        // SAFETY: `graphics` é válido ou nulo.
        unsafe { GdipSetSmoothingMode(self.graphics, mode) };
    }
    /// Retângulo liso.
    pub fn fill(&self, r: RECT, c: COLORREF) {
        // SAFETY: DC válido; o pincel é do sistema.
        unsafe {
            SetDCBrushColor(self.dc, c);
            FillRect(self.dc, &r, GetStockObject(DC_BRUSH));
        }
    }
    /// Retângulo de cantos arredondados, com borda opcional.
    pub fn round(&self, r: RECT, radius: i32, fill: COLORREF, border: Option<COLORREF>) {
        let (x, y) = (r.left as f32, r.top as f32);
        let (w, h) = ((r.right - r.left - 1) as f32, (r.bottom - r.top - 1) as f32);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let d = (radius as f32 * 2.0).min(w.min(h)).max(1.0);
        let mut path = null_mut();
        // SAFETY: o caminho é criado e apagado aqui.
        unsafe {
            GdipCreatePath(FillModeAlternate, &mut path);
            for (x, y, start) in
                [(x, y, 180.0), (x + w - d, y, 270.0), (x + w - d, y + h - d, 0.0), (x, y + h - d, 90.0)]
            {
                GdipAddPathArc(path, x, y, d, d, start, 90.0);
            }
            GdipClosePathFigure(path);
            self.with_brush(fill, 255, |b| GdipFillPath(self.graphics, b, path));
            if let Some(c) = border {
                self.with_pen(c, 255, 1.0, |p| GdipDrawPath(self.graphics, p, path));
            }
            GdipDeletePath(path);
        }
    }
    fn with_brush<T>(&self, c: COLORREF, alpha: u32, f: impl FnOnce(*mut GpBrush) -> T) {
        let mut b = null_mut();
        // SAFETY: o pincel vive só durante `f`.
        unsafe {
            GdipCreateSolidFill(argb(c, alpha), &mut b);
            f(b.cast());
            GdipDeleteBrush(b.cast());
        }
    }
    fn with_pen<T>(&self, c: COLORREF, alpha: u32, width: f32, f: impl FnOnce(*mut GpPen) -> T) {
        let mut p = null_mut();
        // SAFETY: a caneta vive só durante `f`.
        unsafe {
            GdipCreatePen1(argb(c, alpha), width, UnitWorld, &mut p);
            f(p);
            GdipDeletePen(p);
        }
    }
    /// Linha quebrada que passa por todos os pontos.
    pub fn lines(&self, points: &[POINT], c: COLORREF, width: i32) {
        self.lines_alpha(points, c, 255, width);
    }
    pub fn lines_alpha(&self, points: &[POINT], c: COLORREF, alpha: u32, width: i32) {
        let p: Vec<PointF> = points.iter().map(|p| PointF { X: p.x as f32, Y: p.y as f32 }).collect();
        // SAFETY: ponteiro e quantidade vêm do mesmo vetor.
        self.with_pen(c, alpha, width as f32, |pen| unsafe {
            GdipDrawLines(self.graphics, pen, p.as_ptr(), p.len() as i32)
        });
    }
    pub fn line(&self, x1: i32, y1: i32, x2: i32, y2: i32, c: COLORREF, width: i32) {
        self.lines(&[POINT { x: x1, y: y1 }, POINT { x: x2, y: y2 }], c, width);
    }
    /// Contorno de um retângulo.
    pub fn outline(&self, r: RECT, c: COLORREF, width: i32, dashed: bool) {
        let (w, h) = ((r.right - r.left - 1) as f32, (r.bottom - r.top - 1) as f32);
        // SAFETY: a caneta é válida durante o fechamento.
        self.with_pen(c, 255, width as f32, |pen| unsafe {
            if dashed {
                GdipSetPenDashStyle(pen, DashStyleDash);
            }
            GdipDrawRectangle(self.graphics, pen, r.left as f32, r.top as f32, w, h)
        });
    }
    pub fn circle(&self, x: i32, y: i32, size: i32, c: COLORREF) {
        // SAFETY: o pincel é válido durante o fechamento.
        self.with_brush(c, 255, |b| unsafe {
            GdipFillEllipse(self.graphics, b, x as f32, y as f32, size as f32, size as f32)
        });
    }
    pub fn polygon(&self, points: &[(f32, f32)], c: COLORREF, alpha: u32) {
        let p: Vec<PointF> = points.iter().map(|p| PointF { X: p.0, Y: p.1 }).collect();
        // SAFETY: ponteiro e quantidade vêm do mesmo vetor.
        self.with_brush(c, alpha, |b| unsafe {
            GdipFillPolygon(self.graphics, b, p.as_ptr(), p.len() as i32, FillModeAlternate)
        });
    }
    pub fn text(&self, t: &str, mut r: RECT, f: Font, c: COLORREF, format: DRAW_TEXT_FORMAT) {
        let w: Vec<u16> = t.encode_utf16().collect();
        if w.is_empty() {
            return;
        }
        // SAFETY: o texto vai com o tamanho; as reticências não são gravadas nele.
        unsafe {
            SelectObject(self.dc, LOADED.get()[f as usize]);
            SetTextColor(self.dc, c);
            SetBkMode(self.dc, TRANSPARENT as _);
            DrawTextW(self.dc, w.as_ptr(), w.len() as i32, &mut r, format | DT_NOPREFIX);
        }
    }
    /// Largura do texto em pixels.
    pub fn width(&self, t: &str, f: Font) -> i32 {
        measure(self.dc, t, f)
    }
    /// Desenha sem sair do retângulo.
    pub fn clipped(&self, r: RECT, draw: impl FnOnce()) {
        // SAFETY: o estado do DC é devolvido depois.
        unsafe {
            SaveDC(self.dc);
            IntersectClipRect(self.dc, r.left, r.top, r.right, r.bottom);
            draw();
            RestoreDC(self.dc, -1);
        }
    }
    /// As três faixas do logotipo. `u` = unidade de tamanho.
    pub fn logo(&self, x: i32, y: i32, u: i32) {
        for (i, c) in (0..).zip([LINK, BLUE, INK]) {
            let (left, top) = (x + u * (2 - i), y + i * u * 5 / 3);
            self.round(rect(left, top, left + u * 4, top + u * 5 / 4), (u / 3).max(1), c, None);
        }
    }
}
fn measure(dc: HDC, t: &str, f: Font) -> i32 {
    let w: Vec<u16> = t.encode_utf16().collect();
    let mut size = Default::default();
    // SAFETY: o texto vai com o tamanho.
    unsafe {
        SelectObject(dc, LOADED.get()[f as usize]);
        GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut size);
    }
    size.cx
}
/// Largura do texto, fora de um desenho.
pub fn text_width(t: &str, f: Font) -> i32 {
    // SAFETY: o DC da tela é devolvido.
    unsafe {
        let dc = GetDC(null_mut());
        let w = measure(dc, t, f);
        ReleaseDC(null_mut(), dc);
        w
    }
}

/// Desenha direto em um DC do Windows.
pub fn on_dc(dc: HDC, draw: impl FnOnce(&Canvas)) {
    draw(&Canvas::new(dc));
}
/// Desenha em memória e copia de uma vez, para não piscar.
pub fn buffered(out: HDC, r: RECT, back: COLORREF, draw: impl FnOnce(&Canvas)) {
    // SAFETY: tudo o que é criado aqui é desfeito aqui, na ordem inversa.
    unsafe {
        let dc = CreateCompatibleDC(out);
        let bitmap = CreateCompatibleBitmap(out, r.right.max(1), r.bottom.max(1));
        let old = SelectObject(dc, bitmap);
        {
            let c = Canvas::new(dc);
            c.fill(r, back);
            draw(&c);
        }
        BitBlt(out, 0, 0, r.right, r.bottom, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }
}
/// Trata WM_PAINT.
pub fn paint(h: HWND, draw: impl FnOnce(&Canvas, RECT)) {
    let mut p = PAINTSTRUCT::default();
    use_dpi(h);
    let r = client(h);
    // SAFETY: BeginPaint e EndPaint em par, com a mesma estrutura.
    unsafe {
        let dc = BeginPaint(h, &mut p);
        buffered(dc, r, BACK, |c| draw(c, r));
        EndPaint(h, &p);
    }
}
/// Cores das caixas de texto e listas. Devolve o pincel do fundo.
pub fn field_colors(dc: HDC) -> isize {
    // SAFETY: DC recebido do Windows em WM_CTLCOLOR*; o pincel é do sistema.
    unsafe {
        SetTextColor(dc, INK);
        SetBkColor(dc, FIELD);
        SetDCBrushColor(dc, FIELD);
        GetStockObject(DC_BRUSH) as isize
    }
}

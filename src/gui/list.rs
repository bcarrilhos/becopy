//! Lista com colunas e linhas desenhadas pelo programa.
//!
//! É o controle nativo do Windows em modo virtual: ele cuida da rolagem, do teclado, da seleção e dos
//! leitores de tela, e pede o texto só das linhas que aparecem. Assim, um milhão de arquivos custa o
//! mesmo que dez.

use crate::theme::*;
use crate::win::{self, Child, HFONT, HWND, LPARAM, LRESULT, RECT};
use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::COLORREF;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, VK_A, VK_CONTROL, VK_DELETE, VK_SPACE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SW_HIDE, WS_VSCROLL, WindowFromPoint};

/// Altura de uma linha.
pub const ROW: i32 = 24;
/// Espaço entre a borda da coluna e o texto.
const GAP: i32 = 8;

/// Uma coluna. A de largura zero fica com o espaço que sobrar.
#[derive(Clone, Copy)]
pub struct Column {
    pub width: i32,
    pub format: DRAW_TEXT_FORMAT,
}
/// Texto e cor de uma célula.
pub type Content = (String, COLORREF);

/// O que aconteceu na lista.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A seleção mudou.
    Selected,
    /// Clique duplo em uma linha.
    Open(usize),
    Delete,
    Space,
}

pub struct List {
    pub hwnd: HWND,
    columns: &'static [Column],
    font: Cell<HFONT>,
    /// Uma imagem vazia: é ela que define a altura das linhas.
    spacer: Cell<HIMAGELIST>,
    count: Cell<usize>,
    /// Largura útil para a qual as colunas foram calculadas.
    fitted: Cell<i32>,
    widths: RefCell<Vec<i32>>,
}
impl Drop for List {
    fn drop(&mut self) {
        // A janela é destruída antes, junto com a dona dela.
        delete_font(self.font.get());
        // SAFETY: lista de imagens criada em `scale`, já sem uso.
        unsafe { ImageList_Destroy(self.spacer.get()) };
    }
}
impl List {
    /// Cria a lista, escondida. `name` é o que os leitores de tela falam.
    pub fn new(parent: HWND, id: u16, name: &str, columns: &'static [Column]) -> List {
        let style = WS_VSCROLL | LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SHOWSELALWAYS;
        let hwnd = win::child(parent, &Child { class: "SysListView32", text: name, style, id });
        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        win::send(hwnd, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, extended as LPARAM);
        win::send(hwnd, LVM_SETBKCOLOR, 0, FIELD as LPARAM);
        for i in 0..columns.len() {
            let c = LVCOLUMNW { mask: LVCF_WIDTH, cx: 10, ..Default::default() };
            win::send(hwnd, LVM_INSERTCOLUMNW, i, &raw const c as LPARAM);
        }
        // SAFETY: textos terminados em zero.
        unsafe { SetWindowTheme(hwnd, win::wide("DarkMode_Explorer").as_ptr(), null()) };
        let list = List {
            hwnd,
            columns,
            font: Cell::new(null_mut()),
            spacer: Cell::new(0 as _),
            count: Cell::new(0),
            fitted: Cell::new(0),
            widths: RefCell::new(vec![0; columns.len()]),
        };
        list.scale();
        list
    }
    /// Acompanha a escala do monitor. Chamar depois de `use_dpi`, quando ela mudar.
    pub fn scale(&self) {
        let font = new_font(14, 400);
        win::set_font(self.hwnd, font);
        delete_font(self.font.replace(font));
        // SAFETY: sem ponteiros. A lista anterior só é destruída depois de trocada.
        unsafe {
            let spacer = ImageList_Create(1, s(ROW), ILC_COLOR, 1, 1);
            win::send(self.hwnd, LVM_SETIMAGELIST, LVSIL_SMALL as usize, spacer as LPARAM);
            ImageList_Destroy(self.spacer.replace(spacer));
        }
        self.fitted.set(0);
    }
    pub fn place(&self, r: RECT) {
        win::place(self.hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
        self.fit();
    }
    pub fn hide(&self) {
        win::show(self.hwnd, SW_HIDE);
    }
    /// Reparte a largura, que muda quando a barra de rolagem aparece.
    fn fit(&self) {
        let room = win::client(self.hwnd).right;
        if self.fitted.replace(room) == room {
            return;
        }
        let fixed: i32 = self.columns.iter().map(|c| s(c.width)).sum();
        let width = |c: &Column| if c.width == 0 { (room - fixed).max(s(60)) } else { s(c.width) };
        let widths: Vec<i32> = self.columns.iter().map(width).collect();
        *self.widths.borrow_mut() = widths.clone();
        for (i, w) in widths.into_iter().enumerate() {
            win::send(self.hwnd, LVM_SETCOLUMNWIDTH, i, w as LPARAM);
        }
        win::invalidate(self.hwnd);
    }
    /// Muda a quantidade de linhas, sem mexer na rolagem.
    pub fn set_count(&self, n: usize) {
        self.count.set(n);
        win::send(self.hwnd, LVM_SETITEMCOUNT, n, LVSICF_NOSCROLL as LPARAM);
        self.fit();
        win::invalidate(self.hwnd);
    }
    pub fn count(&self) -> usize {
        self.count.get()
    }
    pub fn selected_count(&self) -> usize {
        win::send(self.hwnd, LVM_GETSELECTEDCOUNT, 0, 0) as usize
    }
    /// Linhas selecionadas, de cima para baixo.
    pub fn selected(&self) -> impl Iterator<Item = usize> + '_ {
        let next = move |from: LRESULT| {
            let i = win::send(self.hwnd, LVM_GETNEXTITEM, from as usize, LVNI_SELECTED as LPARAM);
            (i >= 0).then_some(i)
        };
        std::iter::successors(next(-1), move |i| next(*i)).map(|i| i as usize)
    }
    fn set_selected(&self, on: bool) {
        let state = if on { LVIS_SELECTED } else { 0 };
        let item = LVITEMW { state, stateMask: LVIS_SELECTED, ..Default::default() };
        // -1 = todas as linhas.
        win::send(self.hwnd, LVM_SETITEMSTATE, usize::MAX, &raw const item as LPARAM);
    }
    pub fn select_none(&self) {
        self.set_selected(false);
    }
    pub fn scroll_to(&self, i: usize) {
        if self.count() > 0 {
            win::send(self.hwnd, LVM_ENSUREVISIBLE, i.min(self.count() - 1), 0);
        }
    }
    /// O mouse está sobre a lista?
    pub fn hovered(&self) -> bool {
        let mut p = win::POINT::default();
        // SAFETY: ponteiro válido.
        unsafe { GetCursorPos(&mut p) != 0 && WindowFromPoint(p) == self.hwnd }
    }

    /// Trata WM_NOTIFY. `None` se a mensagem não é desta lista. `cell` diz o que mostrar em cada
    /// linha e coluna.
    pub fn notify(
        &self,
        l: LPARAM,
        cell: impl Fn(usize, usize) -> Content,
    ) -> Option<(LRESULT, Option<Event>)> {
        // SAFETY: em WM_NOTIFY, `l` aponta para um NMHDR, que é o começo da estrutura de cada aviso.
        let head = unsafe { &*(l as *const NMHDR) };
        if head.hwndFrom != self.hwnd {
            return None;
        }
        let nothing = Some((0, None));
        match head.code {
            NM_CUSTOMDRAW => {
                // SAFETY: neste aviso, a estrutura é esta.
                let d = unsafe { &(*(l as *const NMLVCUSTOMDRAW)).nmcd };
                let answer = match d.dwDrawStage {
                    CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT,
                    CDDS_ITEMPREPAINT => {
                        self.draw(d.hdc, d.dwItemSpec, cell);
                        CDRF_SKIPDEFAULT
                    }
                    CDDS_POSTPAINT => {
                        self.clear_below(d.hdc);
                        CDRF_DODEFAULT
                    }
                    _ => CDRF_DODEFAULT,
                };
                Some((answer as LRESULT, None))
            }
            LVN_GETDISPINFOW => {
                // SAFETY: neste aviso, a estrutura é esta, e o texto cabe em `cchTextMax`.
                unsafe {
                    let item = &mut (*(l as *mut NMLVDISPINFOW)).item;
                    let room = item.cchTextMax as usize;
                    let row = item.iItem as usize;
                    if item.mask & LVIF_TEXT != 0 && !item.pszText.is_null() && room > 0 && row < self.count()
                    {
                        let text = cell(row, item.iSubItem as usize).0;
                        win::copy_wide(std::slice::from_raw_parts_mut(item.pszText, room), &text);
                    }
                }
                nothing
            }
            LVN_ITEMCHANGED | LVN_ODSTATECHANGED => Some((0, Some(Event::Selected))),
            // Digitar não procura: o Windows entenderia 0 como "achei na primeira linha".
            LVN_ODFINDITEMW => Some((-1, None)),
            NM_DBLCLK => {
                // SAFETY: neste aviso, a estrutura é esta.
                let row = unsafe { (*(l as *const NMITEMACTIVATE)).iItem };
                let row = usize::try_from(row).ok().filter(|r| *r < self.count());
                Some((0, row.map(Event::Open)))
            }
            LVN_KEYDOWN => {
                // SAFETY: neste aviso, a estrutura é esta. O estado da tecla não usa ponteiros.
                let (key, control) =
                    unsafe { ((*(l as *const NMLVKEYDOWN)).wVKey, GetKeyState(VK_CONTROL.into()) < 0) };
                match key {
                    VK_A if control => self.set_selected(true),
                    VK_DELETE => return Some((0, Some(Event::Delete))),
                    VK_SPACE => return Some((0, Some(Event::Space))),
                    _ => {}
                }
                nothing
            }
            _ => nothing,
        }
    }
    /// Cobre os riscos entre as colunas, que o tema escuro do Windows 11 desenha depois da última linha.
    fn clear_below(&self, dc: HDC) {
        let mut r = win::client(self.hwnd);
        if let Some(last) = self.count().checked_sub(1) {
            let mut row = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
            win::send(self.hwnd, LVM_GETITEMRECT, last, &raw mut row as LPARAM);
            r.top = row.bottom;
        }
        if r.top < r.bottom {
            on_dc(dc, |c| c.fill(r, FIELD));
        }
    }
    fn draw(&self, dc: HDC, row: usize, cell: impl Fn(usize, usize) -> Content) {
        if row >= self.count() {
            return;
        }
        use_dpi(self.hwnd);
        let mut r = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
        win::send(self.hwnd, LVM_GETITEMRECT, row, &raw mut r as LPARAM);
        let mask = LVIS_SELECTED | LVIS_FOCUSED;
        let state = win::send(self.hwnd, LVM_GETITEMSTATE, row, mask as LPARAM) as u32;
        let selected = state & LVIS_SELECTED != 0;
        on_dc(dc, |c| {
            c.fill(r, if selected { SELECTED } else { FIELD });
            // SAFETY: sem argumentos.
            if state & LVIS_FOCUSED != 0 && !selected && unsafe { GetFocus() } == self.hwnd {
                c.outline(r, EDGE, 1, false);
            }
            let mut x = r.left;
            for (i, w) in self.widths.borrow().iter().enumerate() {
                let (text, color) = cell(row, i);
                let area = rect(x + s(GAP), r.top, x + w - s(GAP), r.bottom);
                c.text(&text, area, Font::Text, color, self.columns[i].format);
                x += w;
            }
        });
    }
}

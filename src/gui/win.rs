//! Chamadas do Windows embrulhadas em funções seguras.
//!
//! Um `HWND` que já não existe só faz a chamada falhar, então as funções daqui aceitam qualquer um.
//! Todas devem ser chamadas na thread da interface.

use std::cell::Cell;
use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
pub use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
pub use windows_sys::Win32::Graphics::Gdi::HFONT;
use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, IsWindowEnabled, SetFocus, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
    TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Texto terminado em zero, como o Windows espera.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().filter(|c| *c != 0).chain([0]).collect()
}
/// Copia para um campo de tamanho fixo, cortando o que não couber.
pub fn copy_wide(to: &mut [u16], s: &str) {
    let mut text: Vec<u16> = s.encode_utf16().take(to.len() - 1).collect();
    text.resize(to.len(), 0);
    to.copy_from_slice(&text);
}

pub fn instance() -> windows_sys::Win32::Foundation::HINSTANCE {
    // SAFETY: nulo pede o próprio executável.
    unsafe { GetModuleHandleW(null()) }
}
pub fn send(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: quem chama passa em `l` um ponteiro que vale durante a chamada, ou um número.
    unsafe { SendMessageW(h, m, w, l) }
}
pub fn post(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> bool {
    // SAFETY: como em `send`; ponteiros só são enviados com a posse do conteúdo.
    unsafe { PostMessageW(h, m, w, l) != 0 }
}
pub fn default_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: repassa os mesmos argumentos que o Windows entregou.
    unsafe { DefWindowProcW(h, m, w, l) }
}
pub fn client(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: ponteiro válido.
    unsafe { GetClientRect(h, &mut r) };
    r
}
pub fn to_client(h: HWND, l: LPARAM) -> POINT {
    let mut p = point(l);
    // SAFETY: ponteiro válido.
    unsafe { ScreenToClient(h, &mut p) };
    p
}
/// Posição do mouse guardada em um LPARAM. As coordenadas podem ser negativas.
pub fn point(l: LPARAM) -> POINT {
    POINT { x: i32::from(l as u16 as i16), y: i32::from((l >> 16) as u16 as i16) }
}
pub fn invalidate(h: HWND) {
    // SAFETY: nulo pede a janela inteira.
    unsafe { InvalidateRect(h, null(), 0) };
}
pub fn invalidate_rect(h: HWND, r: RECT) {
    // SAFETY: ponteiro válido.
    unsafe { InvalidateRect(h, &r, 0) };
}
pub fn show(h: HWND, how: SHOW_WINDOW_CMD) {
    // SAFETY: sem ponteiros.
    unsafe { ShowWindow(h, how) };
}
pub fn visible(h: HWND) -> bool {
    // SAFETY: sem ponteiros.
    unsafe { IsWindowVisible(h) != 0 }
}
pub fn minimized(h: HWND) -> bool {
    // SAFETY: sem ponteiros.
    unsafe { IsIconic(h) != 0 }
}
pub fn maximized(h: HWND) -> bool {
    // SAFETY: sem ponteiros.
    unsafe { IsZoomed(h) != 0 }
}
pub fn to_front(h: HWND) {
    // SAFETY: sem ponteiros.
    unsafe { SetForegroundWindow(h) };
}
pub fn focus(h: HWND) {
    // SAFETY: sem ponteiros.
    unsafe { SetFocus(h) };
}
pub fn focused() -> HWND {
    // SAFETY: sem argumentos.
    unsafe { GetFocus() }
}
pub fn enable(h: HWND, on: bool) {
    // SAFETY: sem ponteiros.
    unsafe { EnableWindow(h, on.into()) };
}
pub fn enabled(h: HWND) -> bool {
    // SAFETY: sem ponteiros.
    unsafe { IsWindowEnabled(h) != 0 }
}
pub fn destroy(h: HWND) {
    // SAFETY: sem ponteiros.
    unsafe { DestroyWindow(h) };
}
/// Muda posição e tamanho, sem mexer na ordem das janelas nem no foco.
pub fn set_pos(h: HWND, x: i32, y: i32, w: i32, hh: i32, flags: SET_WINDOW_POS_FLAGS) {
    // SAFETY: sem ponteiros.
    unsafe { SetWindowPos(h, null_mut(), x, y, w, hh, flags | SWP_NOZORDER | SWP_NOACTIVATE) };
}
/// Posiciona um controle e o mostra ou esconde.
pub fn place(h: HWND, x: i32, y: i32, w: i32, hh: i32, visible: bool) {
    set_pos(h, x, y, w, hh, SWP_NOCOPYBITS | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
}
/// Pede para avisar quando o mouse sair da janela.
pub fn track_leave(h: HWND, frame: bool) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE | if frame { TME_NONCLIENT } else { 0 },
        hwndTrack: h,
        dwHoverTime: 0,
    };
    // SAFETY: ponteiro válido, com o tamanho preenchido.
    unsafe { TrackMouseEvent(&mut t) };
}
/// Canto inferior esquerdo de um controle, em coordenadas da tela.
pub fn below(h: HWND) -> POINT {
    let mut r = RECT::default();
    // SAFETY: ponteiro válido.
    unsafe { GetWindowRect(h, &mut r) };
    POINT { x: r.left, y: r.bottom }
}
pub fn text(h: HWND) -> String {
    // SAFETY: o tamanho informado é o do vetor.
    unsafe {
        let mut s = vec![0u16; GetWindowTextLengthW(h) as usize + 1];
        let n = GetWindowTextW(h, s.as_mut_ptr(), s.len() as i32);
        String::from_utf16_lossy(&s[..n as usize])
    }
}
pub fn set_text(h: HWND, s: impl AsRef<OsStr>) {
    // SAFETY: texto terminado em zero.
    unsafe { SetWindowTextW(h, wide(s).as_ptr()) };
}
pub fn set_font(h: HWND, f: HFONT) {
    send(h, WM_SETFONT, f as WPARAM, 1);
}
pub fn metric(i: SYSTEM_METRICS_INDEX) -> i32 {
    // SAFETY: sem ponteiros.
    unsafe { GetSystemMetrics(i) }
}

pub struct Child<'a> {
    pub class: &'a str,
    pub text: &'a str,
    pub style: WINDOW_STYLE,
    pub id: u16,
}
/// Cria um controle escondido e sem posição.
pub fn child(parent: HWND, c: &Child) -> HWND {
    // SAFETY: textos terminados em zero; o menu de uma janela filha é o identificador dela.
    unsafe {
        CreateWindowExW(
            0,
            wide(c.class).as_ptr(),
            wide(c.text).as_ptr(),
            WS_CHILD | WS_TABSTOP | c.style,
            0,
            0,
            10,
            10,
            parent,
            c.id as usize as HMENU,
            instance(),
            null(),
        )
    }
}

thread_local! {
    static MODAL: Cell<u32> = const { Cell::new(0) };
}
/// Há um diálogo aberto? Enquanto houver, as janelas de operação não podem ser destruídas.
pub fn modal() -> bool {
    MODAL.get() > 0
}
/// Roda algo que abre um diálogo. As mensagens das outras janelas continuam sendo tratadas.
pub fn in_modal<T>(f: impl FnOnce() -> T) -> T {
    MODAL.set(MODAL.get() + 1);
    let r = f();
    MODAL.set(MODAL.get() - 1);
    r
}
pub fn message_box(owner: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    // SAFETY: textos terminados em zero.
    in_modal(|| unsafe { MessageBoxW(owner, wide(text).as_ptr(), wide("BeCopy").as_ptr(), style) })
}

/// Data e hora no fuso da máquina: "hoje, 14:05", "ontem, 09:30" ou "03/12/2026, 18:20".
pub fn when(t: SystemTime) -> String {
    let local = |t: SystemTime| {
        // O Windows conta em intervalos de 100 ns a partir de 1601.
        let since = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let ticks = since.saturating_mul(10_000_000).saturating_add(116_444_736_000_000_000);
        let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        // SAFETY: ponteiros válidos; nulo pede o fuso atual.
        unsafe {
            FileTimeToSystemTime(&file, &mut utc);
            SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local);
        }
        local
    };
    let (d, now) = (local(t), SystemTime::now());
    let same = |t: SystemTime| {
        let o = local(t);
        (o.wYear, o.wMonth, o.wDay) == (d.wYear, d.wMonth, d.wDay)
    };
    let day = if same(now) {
        "hoje".into()
    } else if same(now - Duration::from_secs(24 * 3600)) {
        "ontem".into()
    } else {
        format!("{:02}/{:02}/{}", d.wDay, d.wMonth, d.wYear)
    };
    format!("{day}, {:02}:{:02}", d.wHour, d.wMinute)
}

// ---------------------------------------------------------------- registro

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "becopy-gui";

/// O programa inicia com o Windows?
pub fn runs_at_startup() -> bool {
    // SAFETY: textos terminados em zero; sem buffer, a função só diz se o valor existe.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(RUN).as_ptr(),
            wide(RUN_NAME).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            null_mut(),
        ) == 0
    }
}
pub fn set_runs_at_startup(on: bool) {
    let (key, name) = (wide(RUN), wide(RUN_NAME));
    let Ok(exe) = std::env::current_exe() else { return };
    let command = wide(format!("\"{}\" --startup", exe.display()));
    // SAFETY: textos terminados em zero, com o tamanho em bytes.
    unsafe {
        if on {
            let size = size_of::<u16>() * command.len();
            let data = command.as_ptr().cast();
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data, size as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
        }
    }
}

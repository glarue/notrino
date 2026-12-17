//! The Windows panel host shared by ../slint-panel and ../gpui-panel (each includes this file with `#[path]`), so all
//! three stacks get exactly the same Win32 treatment. See ../README-WINDOWS.md.
//!
//! - Tool window (`WS_EX_TOOLWINDOW`, not `WS_EX_APPWINDOW`): no taskbar button and not in Alt+Tab.
//! - Topmost, centered on the primary monitor's work area, DWM corner rounding and border off (the card draws its own
//!   rounded corners).
//! - Show: remember `GetForegroundWindow()`, show without activating, `SetForegroundWindow(panel)` (one
//!   `AttachThreadInput` retry), `SetFocus(panel)`. Hide: `SetForegroundWindow(remembered)`, then `SW_HIDE`.
//! - Shown and hidden only with `SetWindowPos`/`ShowWindow`, never through the framework (winit rewrites
//!   `GWL_EXSTYLE` on its own flag changes and would drop `WS_EX_TOOLWINDOW` and `WS_EX_TOPMOST`).

#![allow(dead_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::zeroed;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCaretBlinkTime, GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    IsWindow, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
};

thread_local! {
    static PANEL: Cell<HWND> = const { Cell::new(null_mut()) };
    /// The foreground window before the latest show: it gets the foreground back on hide.
    static PREV: Cell<HWND> = const { Cell::new(null_mut()) };
}

/// The panel's HWND (null until `restyle`).
pub fn hwnd() -> HWND {
    PANEL.with(|p| p.get())
}

/// `logs` next to the exe: the panels write `<stack>.jsonl` there and the harness (in the same folder) reads it.
pub fn logs_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("logs")))
        .unwrap_or_else(|| PathBuf::from("logs"))
}

/// The caret's whole visible-hidden cycle by Slint 1.18.1's rule on Windows (`cursor_flash_cycle` in
/// i-slint-backend-winit): `GetCaretBlinkTime()` is the half cycle; INFINITE means no blink, 0 means 1000 ms.
pub fn caret_blink_cycle() -> Duration {
    match unsafe { GetCaretBlinkTime() } {
        u32::MAX => Duration::ZERO,
        0 => Duration::from_millis(1000),
        ms => Duration::from_millis(ms as u64 * 2),
    }
}

pub fn exstyle(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

/// Makes `hwnd` the panel: tool window (no taskbar button, not in Alt+Tab), no DWM corner rounding or border. Leaves
/// its visibility alone. Returns the ex-style before and after.
pub fn restyle(hwnd: HWND) -> (u32, u32) {
    PANEL.with(|p| p.set(hwnd));
    unsafe {
        let ex = exstyle(hwnd);
        let new = (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
        if new != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
        }
        let corners = DWMWCP_DONOTROUND;
        DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE as u32, &corners as *const _ as *const c_void, 4);
        let border = DWMWA_COLOR_NONE;
        DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR as u32, &border as *const _ as *const c_void, 4);
        (ex, exstyle(hwnd))
    }
}

/// Hand-check experiments for the artifacts around GPUI's corners (GPUI's pop-up is an overlapped window whose title
/// bar is hidden, so DWM still draws a frame shadow and a top edge). Off unless the flag is given; call before
/// `set_client_size`. Returns the `ready` fields that record them.
/// - `--popup-style`: swap the caption and frame styles for `WS_POPUP` (`SWP_FRAMECHANGED`), so there's no frame.
/// - `--no-frame-render`: `DWMWA_NCRENDERING_POLICY = DWMNCRP_DISABLED`, so DWM draws no frame, border or shadow.
#[allow(dead_code)]
pub fn frame_experiments(hwnd: HWND) -> String {
    let popup = std::env::args().any(|a| a == "--popup-style");
    let no_frame_render = std::env::args().any(|a| a == "--no-frame-render");
    unsafe {
        if no_frame_render {
            let policy = DWMNCRP_DISABLED;
            DwmSetWindowAttribute(hwnd, DWMWA_NCRENDERING_POLICY as u32, &policy as *const _ as *const c_void, 4);
        }
        if popup {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            SetWindowLongPtrW(hwnd, GWL_STYLE, ((style & !WS_OVERLAPPEDWINDOW) | WS_POPUP) as isize);
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    format!(",\"popup_style\":{popup},\"no_frame_render\":{no_frame_render}")
}

/// `SW_HIDE` without the foreground handoff (at startup).
pub fn hide_quietly(hwnd: HWND) {
    unsafe { ShowWindow(hwnd, SW_HIDE) };
}

fn work_area() -> RECT {
    let mut wa: RECT = unsafe { zeroed() };
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut RECT as *mut c_void, 0) };
    wa
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r: RECT = unsafe { zeroed() };
    unsafe { GetClientRect(hwnd, &mut r) };
    (r.right - r.left, r.bottom - r.top)
}

/// The primary monitor's effective DPI (96 = 100%).
pub fn primary_dpi() -> u32 {
    let mon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let (mut x, mut y) = (96u32, 96u32);
    if unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut x, &mut y) } != 0 {
        return 96;
    }
    x
}

/// Gives the window a client area of `w`x`h` logical px at the primary monitor's scale, keeping whatever frame the
/// framework gives it, and moves it to the panel position (while hidden). For GPUI, whose window created hidden keeps
/// Windows' default size until GPUI itself places it (it never does here).
pub fn set_client_size(hwnd: HWND, w: i32, h: i32) {
    let dpi = primary_dpi() as i32;
    let (cw, ch) = (w * dpi / 96, h * dpi / 96);
    for _ in 0..2 {
        let r = window_rect(hwnd);
        let (fw, fh) = client_size(hwnd);
        let (ww, wh) = (cw + (r.right - r.left - fw), ch + (r.bottom - r.top - fh));
        let (x, y) = centered(ww, wh);
        unsafe { SetWindowPos(hwnd, null_mut(), x, y, ww, wh, SWP_NOACTIVATE | SWP_NOZORDER) };
        if client_size(hwnd) == (cw, ch) {
            break;
        }
    }
}

fn centered(w: i32, h: i32) -> (i32, i32) {
    let wa = work_area();
    (wa.left + (wa.right - wa.left - w) / 2, wa.top + (wa.bottom - wa.top - h) / 2)
}

/// What a show did, for the `shown` event.
pub struct Shown {
    /// The panel is the foreground window after the show.
    pub foreground: bool,
    /// The first `SetForegroundWindow` failed and the `AttachThreadInput` retry ran.
    pub retried: bool,
    pub exstyle: u32,
}

impl Shown {
    /// The `shown` event's extra fields (starts with a comma).
    pub fn json(&self) -> String {
        format!(
            ",\"foreground\":{},\"fg_retry\":{},\"toolwindow\":{},\"topmost\":{},\"appwindow\":{}",
            self.foreground,
            self.retried,
            self.exstyle & WS_EX_TOOLWINDOW != 0,
            self.exstyle & WS_EX_TOPMOST != 0,
            self.exstyle & WS_EX_APPWINDOW != 0
        )
    }
}

/// Topmost, centered on the primary monitor's work area, shown without activation, then made foreground and focused.
pub fn show(hwnd: HWND) -> Shown {
    unsafe {
        let fg = GetForegroundWindow();
        if !fg.is_null() && fg != hwnd {
            PREV.with(|p| p.set(fg));
        }
        let r = window_rect(hwnd);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let (x, y) = centered(w, h);
        SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        // Moving onto a monitor of another DPI resizes the window (WM_DPICHANGED): center it again.
        let r2 = window_rect(hwnd);
        if (r2.right - r2.left, r2.bottom - r2.top) != (w, h) {
            let (x, y) = centered(r2.right - r2.left, r2.bottom - r2.top);
            SetWindowPos(hwnd, HWND_TOPMOST, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let mut retried = false;
        if SetForegroundWindow(hwnd) == 0 {
            retried = true;
            let fg_tid = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
            let me = GetCurrentThreadId();
            let attached = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, 1) != 0;
            SetForegroundWindow(hwnd);
            if attached {
                AttachThreadInput(me, fg_tid, 0);
            }
        }
        SetFocus(hwnd);
        Shown { foreground: GetForegroundWindow() == hwnd, retried, exstyle: exstyle(hwnd) }
    }
}

/// The foreground goes back to the window that had it before the show, then the panel hides.
pub fn hide(hwnd: HWND) {
    unsafe {
        let prev = PREV.with(|p| p.get());
        if !prev.is_null() && IsWindow(prev) != 0 {
            SetForegroundWindow(prev);
        }
        ShowWindow(hwnd, SW_HIDE);
    }
}

/// The `ready` event's Windows fields (starts with a comma): the window's styles and client size in px.
pub fn ready_json(hwnd: HWND) -> String {
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 };
    let (w, h) = client_size(hwnd);
    format!(",\"style\":\"{style:#x}\",\"exstyle\":\"{:#x}\",\"client_px\":[{w},{h}],\"dpi\":{}", exstyle(hwnd), primary_dpi())
}

/// A string as a JSON string literal.
pub fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

//! Windows' panel host: restyles GPUI's hidden pop-up into the panel, and carries out the shell host's calls on it
//! (`PanelOps`). From the bench's shared Win32 host (which passed the Windows hand checklist), with the review's picks:
//! a frameless tool window with no taskbar button, square corners and no shadow (pick 14), opaque (pick 13: no blur
//! behind the card). Windows has no non-activating panel, so a show takes the foreground and the keyboard, and a hide
//! hands them back.
//!
//! GPUI's pop-up (gpui_platform_windows 0.3.0) is `WS_EX_TOOLWINDOW | WS_EX_TOPMOST` with style 0, to which Windows
//! adds a caption; GPUI hides it by keeping the top edge in `WM_NCCALCSIZE`, but DWM still draws a frame (the white
//! lines at the top corners and the ghost at the bottom on the bench). `WS_POPUP` leaves no frame at all: the window
//! rect is the client rect. Created hidden, the window keeps Windows' default size until GPUI's `activate()` places
//! it, which is never called here (it also injects a fake Alt press): `show_at` places and sizes it.
//!
//! The panel grows and shrinks at its top. Windows shows the new rect and GPUI's new picture separately, so the picture
//! is held to the window's bottom edge (`hold_bottom`): between the two it is where it was, not out of place.
//!
//! Units: every rect in and out is in placement units (`win_units`: each edge × 96 / the monitor's dpi, GPUI's
//! logical pixels); Win32 takes physical pixels, converted on one monitor (`px_on`, `units_on`).
//!
//! Main thread, and outside any GPUI update: Win32 sends the window's messages (activation, size, DPI) to GPUI's
//! window procedure synchronously, and GPUI updates the app there.
//!
//! The styles, the units, the focus record (`FocusBook`) and the rule for a late activation (`stale`) are pure and
//! tested on every system; the Win32 calls (`native`) build only on Windows.
use notrino_app::placement::{display_for_rect, Display, Rect};
use notrino_app::platform::win_units::{cursor_first, display_of, point_units, to_px, Monitor};

#[cfg(windows)]
pub use native::{screens, PanelHost};

/// Win32's style bits (WinUser.h), copied so the pure functions build and test everywhere (Windows checks them
/// against windows-sys's at compile time).
const WS_POPUP: u32 = 0x8000_0000;
const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_APPWINDOW: u32 = 0x0004_0000;
/// 100 %: Windows' base DPI.
const BASE_DPI: u32 = 96;

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    assert!(WS_POPUP == wm::WS_POPUP && WS_OVERLAPPEDWINDOW == wm::WS_OVERLAPPEDWINDOW);
    assert!(WS_EX_TOPMOST == wm::WS_EX_TOPMOST && WS_EX_TOOLWINDOW == wm::WS_EX_TOOLWINDOW && WS_EX_APPWINDOW == wm::WS_EX_APPWINDOW);
};

/// The window style with the caption and frame (`WS_OVERLAPPEDWINDOW`'s bits) swapped for a pop-up's.
pub fn popup_style(style: u32) -> u32 {
    (style & !WS_OVERLAPPEDWINDOW) | WS_POPUP
}

/// The ex-style of a tool window (no taskbar button, not in Alt+Tab) that is topmost only when `floating`.
pub fn ex_style(ex: u32, floating: bool) -> u32 {
    let tool = (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW;
    if floating {
        tool | WS_EX_TOPMOST
    } else {
        tool & !WS_EX_TOPMOST
    }
}

/// `frame`, in the placement units of monitor `m`, in physical pixels [x, y, w, h]: its offset from the monitor's
/// placement origin (`display_of`), scaled by `to_px`, from the monitor's pixel origin. (Scaling the frame's own x and y
/// would miss by the rounding of the monitor's origin.)
pub fn px_on(frame: Rect, m: &Monitor) -> [i32; 4] {
    let origin = display_of(m).full;
    let [dx, dy, w, h] = to_px(Rect { x: frame.x - origin.x, y: frame.y - origin.y, ..frame }, m.dpi);
    [m.full[0] + dx, m.full[1] + dy, w, h]
}

/// A window rect in physical pixels [left, top, right, bottom] on monitor `m`, in that monitor's placement units:
/// `px_on`'s inverse, each length × 96 / dpi rounded to nearest, so a frame shown with `px_on` reads back as itself
/// (at 100 % and up).
pub fn units_on(r: [i32; 4], m: &Monitor) -> Rect {
    let origin = display_of(m).full;
    let dpi = f64::from(if m.dpi == 0 { BASE_DPI } else { m.dpi });
    let u = |v: i32| (f64::from(v) * f64::from(BASE_DPI) / dpi).round() as i32;
    let [left, top, right, bottom] = r;
    Rect { x: origin.x + u(left - m.full[0]), y: origin.y + u(top - m.full[1]), w: u(right - left), h: u(bottom - top) }
}

/// `px_on`, for a window that is at `now` (px: left, top, right, bottom) and changes its frame: when `frame` leaves the
/// bottom edge where it is, that edge keeps its pixel. A top and a height rounded apart would move it by one at 125, 150
/// and 175 %, and all the panel shows with it. Two frames whose bottoms are a unit apart count as the same here.
pub fn px_from(now: [i32; 4], frame: Rect, m: &Monitor) -> [i32; 4] {
    let [x, y, w, h] = px_on(frame, m);
    let at = units_on(now, m);
    let stays = near(at.y + at.h, frame.y + frame.h);
    [x, if stays { now[3] - h } else { y }, w, h]
}

/// Within the unit that rounding takes.
fn near(a: i32, b: i32) -> bool {
    (a - b).abs() <= 1
}

/// Whether a window that reads back as `applied` took the frame `asked` of it, give or take what `px_from` rounds.
pub fn took(applied: Rect, asked: Rect) -> bool {
    (applied.x, applied.w, applied.h) == (asked.x, asked.w, asked.h) && near(applied.y, asked.y)
}

/// The displays (`display_of`) and the cursor (`point_units`) from one cursor reading, `cursor_px` in physical pixels:
/// the monitor that holds it first (`cursor_first`), so the display a show is placed on is the one the cursor's units
/// were taken on. Without a reading, the monitors as they came and no cursor.
pub fn screens_at(monitors: Vec<Monitor>, cursor_px: Option<(i32, i32)>) -> (Vec<Display>, Option<(f64, f64)>) {
    let Some(p) = cursor_px else { return (monitors.iter().map(display_of).collect(), None) };
    let monitors = cursor_first(monitors, p);
    let cursor = monitors.first().map(|m| point_units(m, p));
    (monitors.iter().map(display_of).collect(), cursor)
}

/// The monitor to show `frame` (placement units) on: the one that holds its center, else the one it overlaps most, else
/// the first. Two monitors of different scales can both hold the center in placement units: then the first listed, so
/// `monitors()`' order (the cursor's monitor first) settles only that.
pub fn monitor_for(frame: Rect, mut monitors: Vec<Monitor>) -> Option<Monitor> {
    let displays: Vec<Display> = monitors.iter().map(display_of).collect();
    let i = display_for_rect(&displays, &frame).unwrap_or(0);
    (i < monitors.len()).then(|| monitors.swap_remove(i))
}

/// What the panel's window told of its activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Resigned,
    BecameKey,
}

/// The activation is out of date by the time it is delivered: a resign with the panel in front again, or a became-key
/// with it not in front. The Shell acts on either without asking again, so it is dropped: a hide's own resign,
/// delivered after the next show, would hide the fresh panel (Hide on click-away).
pub fn stale(a: Activation, panel_in_front: bool) -> bool {
    match a {
        Activation::Resigned => panel_in_front,
        Activation::BecameKey => !panel_in_front,
    }
}

/// Which window gets the foreground back after a hide. Window handles as `usize`, 0 for none.
#[derive(Default)]
pub struct FocusBook {
    /// The foreground window before the latest show or `record_front`, when it wasn't the panel.
    prev: usize,
    /// The latest hide handed the foreground back to `prev`: `restore` has nothing to do.
    handed_back: bool,
}

impl FocusBook {
    /// Before a show: keeps `foreground` unless it is 0 or the panel. Clears the last hide's hand-back.
    pub fn remember(&mut self, foreground: usize, panel: usize) {
        if foreground != 0 && foreground != panel {
            self.prev = foreground;
        }
        self.handed_back = false;
    }

    /// At a hide: the window to hand the foreground to, only when the panel has it and that window is alive. After a
    /// click-away the panel hasn't the foreground: nothing is handed back.
    pub fn at_hide(&self, foreground: usize, panel: usize, prev_alive: bool) -> Option<usize> {
        (foreground == panel && self.prev != 0 && prev_alive).then_some(self.prev)
    }

    /// Whether Windows took the hand-back `at_hide` asked for.
    pub fn handed(&mut self, ok: bool) {
        self.handed_back = ok;
    }

    /// `restore_front`: the window to bring forward. None after a hand-back or when it is gone. Used once.
    pub fn restore(&mut self, prev_alive: bool) -> Option<usize> {
        let FocusBook { prev, handed_back } = std::mem::take(self);
        (prev != 0 && !handed_back && prev_alive).then_some(prev)
    }
}

#[cfg(windows)]
mod native {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use gpui_renderer_d3d11::{hold_edge, Edge};
    use notrino_app::dlog;
    use notrino_app::placement::{Display, Rect};
    use notrino_app::platform::win_units::Monitor;
    use notrino_app::platform::Backdrop;
    use notrino_app::window::{self, DockPolicy, Level};
    use notrino_core::WindowBehavior;
    use raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    };
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::Input::Ime::{
        ImmGetContext, ImmNotifyIME, ImmReleaseContext, CPS_CANCEL, CPS_COMPLETE, NI_COMPOSITIONSTR, NOTIFY_IME_INDEX,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
        SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST, HWND_TOP,
        HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNA,
    };

    use super::{ex_style, monitor_for, popup_style, px_from, px_on, screens_at, took, units_on};
    use super::{FocusBook, BASE_DPI, WS_EX_TOPMOST};
    use crate::panel::ops::PanelOps;

    /// The panel's window, and which window gets the foreground back. The book is never borrowed across a Win32 call
    /// that sends messages.
    pub struct PanelHost {
        hwnd: HWND,
        focus: RefCell<FocusBook>,
    }

    /// The displays and the cursor for a show, from one cursor reading (`screens_at`). `monitors()` reads the cursor
    /// too, for its own order; the order is set again here by this reading, so the list and the cursor agree.
    pub fn screens() -> (Vec<Display>, Option<(f64, f64)>) {
        screens_at(notrino_app::platform::windows::monitors(), cursor_px())
    }

    /// The mouse position in physical pixels (`GetCursorPos`); `None` when Windows won't say.
    fn cursor_px() -> Option<(i32, i32)> {
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: a POINT for the call to fill.
        let ok = unsafe { GetCursorPos(&mut p) } != 0;
        ok.then_some((p.x, p.y))
    }

    /// Whether `window` (a handle as `FocusBook` keeps it) is still a window; 0 isn't.
    fn alive(window: usize) -> bool {
        // SAFETY: a plain query, on any value.
        unsafe { IsWindow(window as HWND) != 0 }
    }

    fn style_of(hwnd: HWND) -> u32 {
        // SAFETY: GPUI's live window, on its thread. A style is 32 bits.
        unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
    }

    fn ex_style_of(hwnd: HWND) -> u32 {
        // SAFETY: as `style_of`.
        unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
    }

    /// The window rect in physical pixels [left, top, right, bottom].
    fn window_rect(hwnd: HWND) -> [i32; 4] {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: a RECT for the call to fill.
        unsafe { GetWindowRect(hwnd, &mut r) };
        [r.left, r.top, r.right, r.bottom]
    }

    /// One 4-byte DWM attribute. Windows 10 has neither of the panel's and refuses them (logged at debug).
    fn dwm_set<T>(hwnd: HWND, attribute: i32, value: &T) {
        let (ptr, size) = ((value as *const T).cast::<c_void>(), std::mem::size_of::<T>() as u32);
        // SAFETY: `ptr` is the attribute's value, `size` bytes, alive for the call.
        let hr = unsafe { DwmSetWindowAttribute(hwnd, attribute as u32, ptr, size) };
        if hr != 0 {
            dlog!("DwmSetWindowAttribute({attribute}) refused: {hr:#x}");
        }
    }

    /// The tool-window bits (`ex_style`), DWM's corners square and its border none. The topmost bit is left as it is:
    /// only `SetWindowPos` moves a window between the topmost band and the rest (`apply_level`).
    fn restyle(hwnd: HWND) {
        let ex = ex_style_of(hwnd);
        let new = ex_style(ex, (ex & WS_EX_TOPMOST) != 0);
        if new != ex {
            // SAFETY: GPUI's live window, on its thread.
            unsafe { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize) };
        }
        dwm_set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_DONOTROUND);
        dwm_set(hwnd, DWMWA_BORDER_COLOR, &DWMWA_COLOR_NONE);
    }

    /// `WS_POPUP` for the caption and frame (`popup_style`), then `SWP_FRAMECHANGED` so Windows takes the frame away
    /// now: no white lines at the top corners, no ghost of the frame, no shadow (pick 14). A frame change Windows
    /// refused, or a style that didn't take (read back: not `WS_POPUP`, or a caption or frame bit left), is logged.
    fn make_popup(hwnd: HWND) {
        let style = popup_style(style_of(hwnd));
        // SAFETY: GPUI's live window, on its thread; nothing moves, sizes, activates or changes z-order.
        let changed = unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            SetWindowPos(hwnd, null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)
        };
        if changed == 0 {
            log::warn!("panel: Windows refused the frame change (SetWindowPos): {}", std::io::Error::last_os_error());
        }
        let applied = style_of(hwnd);
        if applied != popup_style(applied) {
            log::warn!("panel: style {applied:#x} after the restyle, wanted {style:#x} (WS_POPUP, no caption or frame)");
        }
    }

    /// The picture stays at the window's bottom edge, the one a resize of the panel leaves in place, while the window and
    /// the picture differ in size (GPUI holds it to the top otherwise). Logged when it can't: a resize then may show the
    /// old picture out of place for a frame.
    fn hold_bottom(hwnd: HWND) {
        if let Err(e) = hold_edge(hwnd as isize, Edge::Bottom) {
            log::warn!("panel: its picture isn't held to the bottom edge: {e:#}");
        }
    }

    /// The window behavior's band: topmost only when floating (GPUI's pop-up starts topmost), without moving or
    /// activating the window. A window whose ex-style then isn't `ex_style`'s is logged.
    fn apply_level(hwnd: HWND, b: WindowBehavior) {
        let floating = window::level(b) == Level::Floating;
        let after = if floating { HWND_TOPMOST } else { HWND_NOTOPMOST };
        // SAFETY: GPUI's live window, on its thread.
        unsafe { SetWindowPos(hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        let ex = ex_style_of(hwnd);
        if ex != ex_style(ex, floating) {
            log::warn!("panel: ex-style {ex:#x} for {b:?}, wanted {:#x}", ex_style(ex, floating));
        }
    }

    /// `SetForegroundWindow(hwnd)`, and once more with this thread's input attached to the foreground window's thread
    /// when Windows refuses the first (the foreground lock). True when `hwnd` is the foreground window after.
    fn bring_forward(hwnd: HWND) -> bool {
        // SAFETY: plain Win32 calls on window handles and thread ids; a gone window makes them fail, nothing more. The
        // input attachment is undone before returning.
        unsafe {
            if SetForegroundWindow(hwnd) == 0 {
                let fg_thread = GetWindowThreadProcessId(GetForegroundWindow(), null_mut());
                let me = GetCurrentThreadId();
                let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0;
                SetForegroundWindow(hwnd);
                if attached {
                    AttachThreadInput(me, fg_thread, 0);
                }
            }
            GetForegroundWindow() == hwnd
        }
    }

    impl PanelHost {
        /// Restyles GPUI's hidden pop-up into the panel: a tool window with square corners and no DWM border
        /// (`restyle`), a pop-up with no frame (`make_popup`), its picture held to the bottom edge (`hold_bottom`), in
        /// the behavior's band (`set_behavior`). It stays hidden; nothing calls GPUI's `activate()`. Once, outside any
        /// GPUI update, with the window's raw handle (`RawWindowHandle::Win32`).
        /// None, logged, when the handle isn't a Win32 window (the launch then runs without a panel).
        pub fn attach(handle: RawWindowHandle, b: WindowBehavior) -> Option<PanelHost> {
            let RawWindowHandle::Win32(h) = handle else {
                log::error!("the panel's window isn't a Win32 window: no native panel");
                return None;
            };
            let hwnd = h.hwnd.get() as HWND;
            restyle(hwnd);
            make_popup(hwnd);
            hold_bottom(hwnd);
            let host = PanelHost { hwnd, focus: RefCell::default() };
            host.set_behavior(b);
            dlog!("panel attached: style {:#x}, ex-style {:#x}, rect {:?}", style_of(hwnd), ex_style_of(hwnd), window_rect(hwnd));
            Some(host)
        }

        /// Remembers the foreground window (`FocusBook::remember`).
        fn remember_front(&self) {
            // SAFETY: a plain query.
            let fg = unsafe { GetForegroundWindow() };
            self.focus.borrow_mut().remember(fg as usize, self.hwnd as usize);
        }

        /// The keyboard to the panel: the foreground (`bring_forward`) and the focus. Logged when Windows refused the
        /// foreground: typing then goes elsewhere.
        fn take_keyboard(&self, what: &str) {
            let foreground = bring_forward(self.hwnd);
            // SAFETY: GPUI's live window, on its thread.
            unsafe { SetFocus(self.hwnd) };
            if !foreground {
                log::warn!("panel: {what} didn't get the foreground (Windows refused it): typing goes to the window in front");
            }
        }

        /// The window's DPI at the virtual desktop's origin: units with no monitor's offset, when no monitor is known.
        fn no_monitor(&self) -> Monitor {
            // SAFETY: a plain query; 0 for a gone window, which `win_units` reads as 100 %.
            let dpi = unsafe { GetDpiForWindow(self.hwnd) };
            Monitor { id: String::new(), full: [0; 4], work: [0; 4], dpi }
        }

        /// The monitor the window is on (`MonitorFromWindow`: the one it overlaps most, else the nearest): its pixel
        /// rects and effective DPI.
        fn monitor(&self) -> Monitor {
            const NONE: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, rcMonitor: NONE, rcWork: NONE, dwFlags: 0 };
            let (mut dpi, mut dpi_y) = (0u32, 0u32);
            // SAFETY: GPUI's live window; a MONITORINFO with its size set and two u32s, alive for the calls.
            let (read, dpi_read) = unsafe {
                let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let read = !mon.is_null() && GetMonitorInfoW(mon, &mut info) != 0;
                (read, read && GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) == 0)
            };
            if !read {
                return self.no_monitor();
            }
            let edges = |r: RECT| [r.left, r.top, r.right, r.bottom];
            let dpi = if dpi_read && dpi > 0 { dpi } else { BASE_DPI };
            Monitor { id: String::new(), full: edges(info.rcMonitor), work: edges(info.rcWork), dpi }
        }

        /// Moves and sizes the window to [x, y, w, h] in px, at the front of its band, not activated. A move onto a
        /// monitor of another DPI changes the window's DPI, and GPUI then takes Windows' suggested rect
        /// (`WM_DPICHANGED`, scaled from the old size): the rect is applied again, now at the new DPI.
        fn place(&self, at: [i32; 4]) {
            let [x, y, w, h] = at;
            for _ in 0..2 {
                // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
                unsafe { SetWindowPos(self.hwnd, HWND_TOP, x, y, w, h, SWP_NOACTIVATE) };
                if self.is_at(at) {
                    return;
                }
                dlog!("{:?} px after the move to {at:?}", window_rect(self.hwnd));
            }
        }

        fn is_at(&self, [x, y, w, h]: [i32; 4]) -> bool {
            window_rect(self.hwnd) == [x, y, x + w, y + h]
        }

        /// Logs what Windows applied for `asked`: at debug when it took it (`took`), as a warning when it didn't.
        fn check(&self, what: &str, asked: Rect) {
            let applied = self.frame();
            if took(applied, asked) {
                dlog!("{what} asked {asked:?}, applied {applied:?}");
            } else {
                log::warn!("panel: {what} asked for {asked:?}, Windows applied {applied:?} ({:?} px)", window_rect(self.hwnd));
            }
        }

        /// Tells the window's input context to cancel or complete (`how`) its composition. It may send GPUI's window
        /// `WM_IME_COMPOSITION` before it returns. One with no composition refuses, at debug; a window with no input
        /// context (no input method) is let be.
        fn end_composition(&self, how: NOTIFY_IME_INDEX, what: &str) {
            // SAFETY: GPUI's live window, on its thread, outside any GPUI update; the context is released before this
            // returns.
            unsafe {
                let ime = ImmGetContext(self.hwnd);
                if ime.is_null() {
                    return;
                }
                if ImmNotifyIME(ime, NI_COMPOSITIONSTR, how, 0) == 0 {
                    dlog!("the input method had no composition to {what}");
                }
                ImmReleaseContext(self.hwnd, ime);
            }
        }
    }

    impl PanelOps for PanelHost {
        /// On the monitor that holds the frame's center (`monitor_for`): moved and sized while still hidden (`place`),
        /// then shown, not activated. `ShowWindow` sends `WM_SHOWWINDOW` before the window appears, and GPUI draws the
        /// new show in it: a hidden window is painted by nothing else, and would come up with the last show's picture.
        /// (`SetWindowPos` shows a window without that message.) A window DPI that still isn't the monitor's is logged.
        /// Then the keyboard (the window that had the foreground is remembered first).
        fn show_at(&self, frame: Rect) {
            self.remember_front();
            let m = monitor_for(frame, notrino_app::platform::windows::monitors()).unwrap_or_else(|| self.no_monitor());
            let at = px_on(frame, &m);
            self.place(at);
            // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
            unsafe { ShowWindow(self.hwnd, SW_SHOWNA) };
            // Windows may have kept the DPI change for the show.
            if !self.is_at(at) {
                self.place(at);
            }
            // A missed `WM_DPICHANGED` leaves GPUI at the old scale while the units still match (`check`): said here.
            // SAFETY: a plain query.
            let window_dpi = unsafe { GetDpiForWindow(self.hwnd) };
            let monitor_dpi = if m.dpi == 0 { BASE_DPI } else { m.dpi };
            if window_dpi != monitor_dpi {
                log::warn!("panel: shown at {window_dpi} dpi on a monitor of {monitor_dpi} dpi (no WM_DPICHANGED?)");
            }
            self.check("show_at", frame);
            self.take_keyboard("show");
        }

        /// The foreground and the keyboard again, where it is.
        fn raise(&self) {
            self.take_keyboard("raise");
        }

        /// When the panel has the foreground, it goes back to the window that had it before the show
        /// (`FocusBook::at_hide`), then the panel hides.
        fn hide(&self) {
            let prev = self.focus.borrow().prev;
            // SAFETY: a plain query.
            let fg = unsafe { GetForegroundWindow() };
            let to = self.focus.borrow().at_hide(fg as usize, self.hwnd as usize, alive(prev));
            if let Some(to) = to {
                // SAFETY: a plain Win32 call on a window handle; a window gone meanwhile makes it fail, nothing more.
                let ok = unsafe { SetForegroundWindow(to as HWND) } != 0;
                self.focus.borrow_mut().handed(ok);
            }
            // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }

        /// The window rect in the placement units of the monitor it is on.
        fn frame(&self) -> Rect {
            units_on(window_rect(self.hwnd), &self.monitor())
        }

        /// One `SetWindowPos` with the new position and size together, on the monitor the window is on, the bottom edge
        /// on its pixel (`px_from`). GPUI's window procedure takes the size inside it (`WM_SIZE`: its renderer and
        /// viewport) and draws at its next frame; until then the old picture stays at the bottom edge (`hold_bottom`).
        fn resize(&self, frame: Rect) {
            let [x, y, w, h] = px_from(window_rect(self.hwnd), frame, &self.monitor());
            // SAFETY: GPUI's live window, on its thread, outside any GPUI update.
            unsafe { SetWindowPos(self.hwnd, null_mut(), x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER) };
            self.check("resize", frame);
        }

        fn resize_draws(&self) -> bool {
            false
        }

        /// Windows shows a window's rect and its picture separately: nothing puts them in one frame.
        fn together(&self, f: &mut dyn FnMut()) {
            f();
        }

        fn is_key(&self) -> bool {
            // SAFETY: a plain query.
            unsafe { GetForegroundWindow() == self.hwnd }
        }

        fn set_behavior(&self, b: WindowBehavior) {
            apply_level(self.hwnd, b);
        }

        /// No Dock on Windows.
        fn set_dock(&self, _: DockPolicy) {}

        fn record_front(&self) {
            self.remember_front();
        }

        /// False when the last hide handed the foreground back already; otherwise it goes back to the remembered window
        /// (if that is still a window), and true. The record is used once.
        fn restore_front(&self) -> bool {
            let prev = self.focus.borrow().prev;
            let to = self.focus.borrow_mut().restore(alive(prev));
            let Some(to) = to else { return false };
            bring_forward(to as HWND);
            true
        }

        /// The panel is opaque on Windows (pick 13): no blur behind the card.
        fn set_backdrop(&self, _: Backdrop) {}

        /// Nothing to frame: no blur.
        fn set_card_rect(&self, _: f64, _: f64, _: f64) {}

        /// No shadow (pick 14).
        fn update_shadow(&self) {}

        /// The input method drops what it composes (`CPS_CANCEL`).
        fn discard_composition(&self) {
            self.end_composition(CPS_CANCEL, "cancel");
        }

        /// GPUI's window commits nothing at a press, as the Mac's view does: the input method commits what it
        /// composes (`CPS_COMPLETE`), and its result reaches the field as `WM_IME_COMPOSITION`.
        fn complete_composition(&self) {
            self.end_composition(CPS_COMPLETE, "complete");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn attach_to_a_handle_of_the_wrong_kind_is_none() {
        use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};
        let view = std::ptr::NonNull::<std::ffi::c_void>::dangling();
        let h = RawWindowHandle::AppKit(AppKitWindowHandle::new(view));
        assert!(PanelHost::attach(h, notrino_core::WindowBehavior::default()).is_none());
    }

    #[test]
    fn the_popup_style_has_no_caption_or_frame() {
        const WS_POPUP: u32 = 0x8000_0000;
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;
        assert_eq!(popup_style(WS_OVERLAPPEDWINDOW | WS_VISIBLE), WS_POPUP | WS_VISIBLE);
        assert_eq!(popup_style(0), WS_POPUP);
    }

    #[test]
    fn the_panel_is_a_tool_window_and_topmost_only_when_floating() {
        const WS_EX_TOPMOST: u32 = 0x0000_0008;
        const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
        const WS_EX_APPWINDOW: u32 = 0x0004_0000;
        assert_eq!(ex_style(WS_EX_APPWINDOW | WS_EX_TOPMOST, false), WS_EX_TOOLWINDOW);
        assert_eq!(ex_style(0, true), WS_EX_TOOLWINDOW | WS_EX_TOPMOST);
    }

    /// A 150 % monitor whose left edge is on no whole placement unit: 1921 × 96 / 144 = 1280.67, rounded down to 1280.
    fn at_150() -> Monitor {
        Monitor { id: "b".into(), full: [1921, 0, 5761, 2160], work: [1921, 0, 5761, 2112], dpi: 144 }
    }

    #[test]
    fn a_frame_is_shown_in_pixels_from_its_monitors_own_origin() {
        // 100 units in from the monitor's placement origin is 150 px in from its pixel origin, 1921 (scaling 1380 itself
        // would give 2070).
        assert_eq!(px_on(Rect { x: 1380, y: 40, w: 640, h: 220 }, &at_150()), [2071, 60, 960, 330]);
        // At 100 %, pixels are units.
        let a = Monitor { id: "a".into(), full: [0, 0, 1920, 1080], work: [0, 0, 1920, 1040], dpi: 96 };
        assert_eq!(px_on(Rect { x: 10, y: 20, w: 640, h: 220 }, &a), [10, 20, 640, 220]);
    }

    #[test]
    fn a_window_rect_reads_back_in_the_units_it_was_shown_in() {
        assert_eq!(units_on([2071, 60, 3031, 390], &at_150()), Rect { x: 1380, y: 40, w: 640, h: 220 });
        // At every scale Windows offers from 100 % up, on monitors left of and above the primary too, a frame shown with
        // `px_on` reads back as itself.
        for dpi in [96, 120, 144, 168, 192, 216, 240, 288] {
            for full in [[0, 0, 3840, 2160], [1921, 0, 5761, 2160], [-2881, -7, 1, 1613]] {
                let m = Monitor { id: String::new(), full, work: full, dpi };
                let o = display_of(&m).full;
                for (dx, dy, w, h) in [(0, 0, 640, 220), (13, 7, 641, 221), (101, 333, 639, 419), (-3, -1, 1, 3)] {
                    let frame = Rect { x: o.x + dx, y: o.y + dy, w, h };
                    let [px, py, pw, ph] = px_on(frame, &m);
                    assert_eq!(units_on([px, py, px + pw, py + ph], &m), frame, "dpi {dpi}, monitor {full:?}");
                }
            }
        }
    }

    /// The card's own heights, a row at a time and back, at the scales where a top and a height round apart.
    #[test]
    fn the_bottom_edge_keeps_its_pixel_as_the_panel_grows_and_shrinks() {
        let up = [240, 249, 270, 291, 312, 333, 354, 375, 393];
        let heights = || up.iter().chain(up.iter().rev()).chain(&[393, 240, 315, 240]).copied();
        for dpi in [96, 120, 144, 168, 192] {
            for full in [[0, 0, 3840, 2160], [1921, 0, 5761, 2160], [-2881, -7, 1, 1613]] {
                let m = Monitor { id: String::new(), full, work: full, dpi };
                let o = display_of(&m).full;
                for bottom in 733..=748 {
                    let at = |h: i32| Rect { x: o.x + 101, y: o.y + bottom - h, w: 640, h };
                    let edges = |[x, y, w, h]: [i32; 4]| [x, y, x + w, y + h];
                    let mut now = edges(px_on(at(240), &m));
                    let (left, right, edge) = (now[0], now[2], now[3]);
                    for h in heights() {
                        now = edges(px_from(now, at(h), &m));
                        assert_eq!((now[0], now[2], now[3]), (left, right, edge), "{h} high to {bottom}, dpi {dpi}, monitor {full:?}");
                        assert_eq!(now[3] - now[1], to_px(at(h), dpi)[3]);
                        assert!(took(units_on(now, &m), at(h)), "{:?} for {:?}", units_on(now, &m), at(h));
                    }
                }
            }
        }
    }

    #[test]
    fn a_frame_that_moves_the_bottom_edge_goes_where_it_says() {
        let m = at_150();
        let now = [2071, 60, 3031, 420];
        assert_eq!(units_on(now, &m), Rect { x: 1380, y: 40, w: 640, h: 240 });
        for frame in [Rect { x: 1380, y: 40, w: 640, h: 440 }, Rect { x: 1400, y: 90, w: 640, h: 240 }] {
            assert_eq!(px_from(now, frame, &m), px_on(frame, &m));
        }
        assert!(!took(Rect { x: 0, y: 0, w: 640, h: 240 }, Rect { x: 0, y: 2, w: 640, h: 240 }));
        assert!(!took(Rect { x: 0, y: 0, w: 640, h: 240 }, Rect { x: 0, y: 0, w: 640, h: 241 }));
    }

    /// The mouse moved to another monitor between the placement and the show: the panel still goes where it was placed.
    /// Two monitors of different scales can both hold the center in placement units; then the first listed is taken.
    #[test]
    fn a_frame_is_shown_on_the_monitor_that_holds_its_center() {
        let a = Monitor { id: "a".into(), full: [0, 0, 1920, 1080], work: [0, 0, 1920, 1040], dpi: 96 };
        let b = Monitor { id: "b".into(), full: [1920, 0, 5760, 2160], work: [1920, 0, 5760, 2120], dpi: 144 };
        let on = |frame: Rect, monitors: [&Monitor; 2]| monitor_for(frame, monitors.map(Clone::clone).to_vec()).map(|m| m.id);
        // b is 1280 to 3840 in placement units: the center, 2560, is on b alone; 640 is on a alone.
        let (b_only, a_only) = (Rect { x: 2240, y: 400, w: 640, h: 220 }, Rect { x: 320, y: 400, w: 640, h: 220 });
        assert_eq!(on(b_only, [&a, &b]).as_deref(), Some("b"));
        assert_eq!(on(a_only, [&b, &a]).as_deref(), Some("a"));
        // 1600 is on both.
        let both = Rect { x: 1280, y: 400, w: 640, h: 220 };
        assert_eq!(on(both, [&a, &b]).as_deref(), Some("a"));
        assert_eq!(on(both, [&b, &a]).as_deref(), Some("b"));
        // On no monitor: the first; and none without any.
        assert_eq!(on(Rect { x: 9000, y: 9000, w: 640, h: 220 }, [&b, &a]).as_deref(), Some("b"));
        assert_eq!(monitor_for(both, Vec::new()), None);
    }

    #[test]
    fn a_resign_is_dropped_with_the_panel_in_front_and_a_became_key_with_it_behind() {
        assert!(stale(Activation::Resigned, true));
        assert!(stale(Activation::BecameKey, false));
        assert!(!stale(Activation::Resigned, false));
        assert!(!stale(Activation::BecameKey, true));
    }

    #[test]
    fn a_hide_hands_back_only_from_the_panel_in_front_to_a_live_window() {
        let mut book = FocusBook::default();
        assert_eq!(book.at_hide(3, 3, true), None, "nothing remembered");
        book.remember(7, 3);
        assert_eq!(book.at_hide(3, 3, true), Some(7));
        assert_eq!(book.at_hide(9, 3, true), None);
        assert_eq!(book.at_hide(3, 3, false), None);
        // The panel itself, or no window at all, isn't worth remembering.
        book.remember(3, 3);
        assert_eq!(book.at_hide(3, 3, true), Some(7));
        book.remember(0, 3);
        assert_eq!(book.at_hide(3, 3, true), Some(7));
    }

    #[test]
    fn restore_gives_the_window_back_once_and_never_after_a_hand_back() {
        let mut book = FocusBook::default();
        book.remember(7, 3);
        assert_eq!(book.restore(true), Some(7));
        assert_eq!(book.restore(true), None);
        book.remember(7, 3);
        book.handed(true);
        assert_eq!(book.restore(true), None);
        book.remember(7, 3);
        assert_eq!(book.restore(false), None);
        // A hand-back Windows refused is none, and a new show clears the last hide's.
        book.remember(7, 3);
        book.handed(false);
        assert_eq!(book.restore(true), Some(7));
        book.remember(7, 3);
        book.handed(true);
        book.remember(3, 3);
        assert_eq!(book.restore(true), Some(7));
    }

    /// `monitors()` ordered the list by its own cursor reading (on a); the cursor has moved to b since. One reading
    /// orders the list and gives the cursor's units, so the display under the cursor is b.
    #[test]
    fn the_displays_and_the_cursor_come_from_one_reading() {
        let a = Monitor { id: "a".into(), full: [0, 0, 1920, 1080], work: [0, 0, 1920, 1040], dpi: 96 };
        let b = Monitor { id: "b".into(), full: [1920, 0, 5760, 2160], work: [1920, 0, 5760, 2120], dpi: 144 };
        let ids = |ds: &[Display]| ds.iter().map(|d| d.id.clone()).collect::<Vec<_>>();
        let (displays, cursor) = screens_at(vec![a.clone(), b.clone()], Some((2100, 500)));
        assert_eq!(ids(&displays), ["b", "a"]);
        assert_eq!(cursor, Some((1400.0, 500.0 * 96.0 / 144.0)));
        // In placement units b starts at 1280, inside a: the first display that holds the cursor is the one under it.
        assert_eq!(notrino_app::placement::under_cursor(&displays, cursor.unwrap()).map(|d| d.id.as_str()), Some("b"));
        // No reading: the list as it came, and no cursor.
        let (displays, cursor) = screens_at(vec![a, b], None);
        assert_eq!(ids(&displays), ["a", "b"]);
        assert_eq!(cursor, None);
    }
}

//! Windows stub with the same API as macos_window. Compiles; the real host is a later task.
use notrino_core::WindowBehavior;

use super::{Backdrop, FocusRestore};
use crate::panel::frame_ctl::WindowOps;
use crate::placement::{Display, Rect};
use crate::window::DockPolicy;
use crate::PanelWindow;

pub struct PanelHost;

impl PanelHost {
    pub fn attach(_ui: &PanelWindow, _b: WindowBehavior) -> PanelHost {
        unimplemented!("panel host is macOS-only for now")
    }
    pub fn show_at(&self, _frame: Rect) {
        unimplemented!()
    }
    pub fn raise(&self) {
        unimplemented!()
    }
    pub fn frame(&self) -> Rect {
        unimplemented!()
    }
    pub fn enable_present_with_transaction(&self) -> bool {
        false
    }
    pub fn hide(&self) {
        unimplemented!()
    }
    pub fn set_behavior(&self, _b: WindowBehavior) {
        unimplemented!()
    }
    pub fn is_key(&self) -> bool {
        unimplemented!()
    }
    pub fn observe_focus(&self, _on_resign: impl Fn() + Clone + 'static, _on_key: impl Fn() + 'static) {
        unimplemented!()
    }
    pub fn set_dock(&self, _p: DockPolicy) {
        unimplemented!()
    }
    /// A no-op: the card's tint alone shows. TODO(windows-host): `Blur` maps to DWM Acrylic, the system backdrop
    /// `DWMSBT_TRANSIENTWINDOW` (`DwmSetWindowAttribute` with `DWMWA_SYSTEMBACKDROP_TYPE`). A DWM system backdrop fills the
    /// whole window, the headroom included, so the Windows host needs a card-sized window while it shows (no headroom)
    /// or another technique that keeps the blur to the card.
    pub fn set_backdrop(&self, _b: Backdrop) {}
    /// A no-op until the backdrop exists (see `set_backdrop`).
    pub fn set_card_rect(&self, _card_top: f64, _card_h: f64, _width: f64) {}
}

impl WindowOps for PanelHost {
    fn frame(&self) -> Rect {
        PanelHost::frame(self)
    }
    fn resize(&self, _frame: Rect, _after: Box<dyn FnOnce()>) {
        unimplemented!()
    }
    /// The real host starts the drag with `ReleaseCapture` + `SendMessageW(WM_NCLBUTTONDOWN, HTCAPTION)` (R8).
    fn begin_drag(&self) -> bool {
        false
    }
    fn adopt_frame(&self) {}
    fn invalidate_shadow(&self) {}
    fn work_area(&self, _card: Rect) -> Option<Rect> {
        None
    }
    fn conceal(&self) {}
    fn order_out(&self) {
        unimplemented!()
    }
}

/// The picture viewer's host, with the macOS host's API and no OS calls: `AppHost` shows and hides the Slint window
/// itself here.
pub struct ViewerHost;

impl ViewerHost {
    /// Keeps nothing of `w`.
    pub fn attach(_w: &slint::Window) -> ViewerHost {
        ViewerHost
    }
    /// Does nothing.
    pub fn show_at(&self, _frame: Rect) {}
    /// Does nothing.
    pub fn set_frame(&self, _frame: Rect) {}
    /// Does nothing.
    pub fn hide(&self) {}
    /// Always false.
    pub fn is_key(&self) -> bool {
        false
    }
    /// Never calls `f`.
    pub fn observe_resign(&self, _f: impl Fn(bool) + 'static) {}
}

pub fn displays() -> Vec<Display> {
    Vec::new()
}

/// Click count of the mouse event being handled.
pub fn click_count() -> i64 {
    0
}

pub fn cursor() -> Option<(f64, f64)> {
    None
}

#[derive(Default)]
pub struct Focus;

impl Focus {
    pub fn record_frontmost(&mut self) {}
    pub fn recorded_pid(&self) -> Option<i32> {
        None
    }
}

impl FocusRestore for Focus {
    fn record(&mut self) {}
    fn restore(&mut self) -> bool {
        false
    }
}

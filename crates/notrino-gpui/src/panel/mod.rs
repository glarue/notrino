//! The panel: its GPUI window (`open`) and view, the editor in it (`editor`) with its spelling, menu and Markdown styles,
//! the popup at its caret (`popup`), what it keeps of the text (`compose_ctl`), the pictures coming in (`intake`) and
//! their chips (`chips`), the window's growth (`room`), the trace's frame events, the two seams the shell host drives it
//! through (`ops`), and the native window on this system (`host`).
pub mod chips;
pub mod compose_ctl;
pub mod editor;
pub mod footer;
pub mod frames;
pub mod host;
pub mod intake;
pub mod links;
pub mod menu;
pub mod ops;
pub mod popup;
pub mod prompt;
pub mod room;
pub mod spelling;
pub mod styling;
pub mod view;

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{px, size, App, AppContext as _, AsyncApp, Bounds, Context, Entity, Task, Window, WindowBackgroundAppearance};
use gpui::{WindowBounds, WindowHandle, WindowKind, WindowOptions};
use gpui_component::Root;
use notrino_app::placement::Rect;
use notrino_app::shell::Input;

use crate::host::PANEL_BASE_H;
use compose_ctl::ComposeCtl;
use ops::PanelUi;
use view::{PanelDeps, PanelView};

pub const PANEL_W: f32 = 640.0; // placement::COMPACT_W
pub const CARD_RADIUS: f32 = 12.0;

/// The panel's window and its view.
pub struct Panel {
    pub window: WindowHandle<Root>,
    pub view: Entity<PanelView>,
}

/// The panel's window: a pop-up with no title bar that takes no focus and isn't shown, can't be moved, resized or
/// minimized, and is see-through, 640 × `PANEL_BASE_H`, centered; the native host restyles and places it.
pub fn window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(PANEL_W), px(PANEL_BASE_H as f32)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        // GPUI spaces out the frames of an inactive window, in Low Power Mode and on a hot machine. The panel stays up
        // beside the app you click into; and a frame refused right after a key's would be the one a resize or a show
        // draws at once, leaving the old picture in the new window. The panel draws only when something changes.
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        ..Default::default()
    }
}

/// Opens the panel's window (`window_options`), hidden, over `deps`. `raise` is where the view sends its inputs
/// (`Queue::push` through `defer_native`). GPUI opens a window on the loop's next turn, so the panel comes back as a task.
///
/// Its title is the app's name (the smoke checks find the panel by it). The window follows the system's light and dark
/// for its life.
pub fn open(cx: &mut App, deps: PanelDeps, raise: Rc<dyn Fn(Input)>) -> Task<gpui::Result<Panel>> {
    crate::keys::bind_panel(cx);
    let options = window_options(cx);
    let made = Rc::new(RefCell::new(None));
    let m = made.clone();
    let opening = cx.open_window(options, move |window, cx| {
        window.set_window_title(notrino_app::APP_NAME);
        let view = cx.new(|cx| PanelView::new(raise, deps, window, cx));
        // The view keeps the observer for its life, which is the window's.
        let follow = crate::theme::follow_system(window);
        view.update(cx, |v, _| v.keep(follow));
        *m.borrow_mut() = Some(view.clone());
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |_| {
        let window = opening.await?;
        let view = made.borrow_mut().take().ok_or_else(|| std::io::Error::other("the panel's window built no view"))?;
        Ok(Panel { window, view })
    })
}

/// `PanelUi` over the window: each call updates the view through an `AsyncApp` handle. The shell host calls it outside
/// any GPUI update (from the job task's turn); a call that finds the app busy, or the window gone, is dropped, with a
/// warning. What keeps the text is the compose controller's, and it still answers then: with the last text it was
/// handed.
pub struct PanelUiHandle {
    cx: AsyncApp,
    window: WindowHandle<Root>,
    view: Entity<PanelView>,
    ctl: Rc<ComposeCtl>,
}

impl PanelUiHandle {
    pub fn new(panel: &Panel, cx: &App) -> PanelUiHandle {
        let ctl = panel.view.read(cx).ctl().clone();
        PanelUiHandle { cx: cx.to_async(), window: panel.window, view: panel.view.clone(), ctl }
    }

    fn update<R>(&self, what: &str, f: impl FnOnce(&mut PanelView, &mut Window, &mut Context<PanelView>) -> R) -> Option<R> {
        let (view, mut cx) = (self.view.clone(), self.cx.clone());
        match self.window.update(&mut cx, |_, window, cx| view.update(cx, |v, cx| f(v, window, cx))) {
            Ok(r) => Some(r),
            Err(e) => {
                log::warn!("panel: {what} didn't reach the view: {e:#}");
                None
            }
        }
    }

    /// The editor's committed text, or the controller's last when the view can't be reached.
    fn text(&self, what: &str) -> String {
        self.update(what, |v, _, cx| v.text(cx)).unwrap_or_else(|| self.ctl.compose().text.clone())
    }
}

impl PanelUi for PanelUiHandle {
    fn fresh_show(&self, card: Rect, work: Rect) {
        self.update("fresh_show", |v, window, cx| v.fresh_show(card, work, window, cx));
    }

    fn focus_field(&self) {
        self.update("focus_field", |v, window, cx| v.focus_field(window, cx));
    }

    /// The editor has nothing to bring back.
    fn returned(&self) {}

    /// When the view can't be reached, the controller still hides, with the last text it was handed.
    fn hidden(&self) {
        if self.update("hidden", |v, window, cx| v.hidden(window, cx)).is_none() {
            let text = self.ctl.compose().text.clone();
            self.ctl.hidden(&text);
        }
    }

    /// The editor's text is the current draft before the panel lets go of it (`ComposeCtl::release`).
    fn release(&self) -> bool {
        let text = self.text("release");
        self.ctl.release(&text)
    }

    /// The saves that came back and haven't landed yet land now (`ComposeCtl::land_came_back`).
    fn land_came_back(&self) {
        self.ctl.land_came_back();
    }

    fn attaching(&self) -> bool {
        self.ctl.compose().attaching()
    }

    fn flush_drafts(&self) -> usize {
        let text = self.text("flush_drafts");
        self.ctl.flush_drafts(&text)
    }

    fn text_kept_nowhere(&self) -> bool {
        self.ctl.text_kept_nowhere()
    }

    fn request_shot(&self) {
        self.ctl.request_shot();
    }

    fn shown(&self, front: Option<i32>) {
        self.ctl.shown(front);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn the_panel_window_is_never_slowed_while_inactive(cx: &mut TestAppContext) {
        let o = cx.update(|cx| window_options(cx));
        assert_eq!(o.inactive_frame_interval, None);
        assert_eq!((o.low_power_frame_interval, o.thermal_frame_interval), (None, None), "nor to save power, nor by heat");
        assert_eq!(o.kind, WindowKind::PopUp);
        assert_eq!((o.focus, o.show, o.is_movable), (false, false, false));
    }
}

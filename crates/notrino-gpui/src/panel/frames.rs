//! The trace's events from the panel's view (the log contract in `notrino_app::trace`): `focused` once per show, when
//! the window is active and the field has GPUI's focus; `frame`, the first frame painted after it; `text` on each
//! edit; `typed_frame`, the first frame painted after one. The frames come from a zero-sized canvas the view paints
//! last: its paint arms a `cx.defer`, which runs at the end of the update that draws and presents that frame. The
//! same paint records the viewport's size for a resize probe that is out.
//!
//! Nothing here is computed while the trace is off (`on`).
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gpui::{App, Pixels, Size};
use notrino_app::trace;

/// Whether the trace is on. Always in a build with the shared crate's `test-support` (its test seam,
/// `trace::take_logged`, captures every event); in the app, only under `NOTRINO_TRACE=1`.
pub fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = FORCED.get() {
        return on;
    }
    notrino_app::TEST_SUPPORT || trace::enabled()
}

#[cfg(test)]
thread_local! {
    static FORCED: Cell<Option<bool>> = const { Cell::new(None) };
}

/// `on` answers this on this thread, whatever the build and the environment say; `None`: as before.
#[cfg(test)]
pub fn force(on: Option<bool>) {
    FORCED.set(on);
}

/// The viewport sizes of the frames painted while a probe listens, in whole pixels.
type Sizes = RefCell<Vec<(i32, i32)>>;
pub type Paints = Rc<Sizes>;

/// One view's frame events.
#[derive(Default)]
pub struct Frames {
    /// `focused` was logged for this show.
    focused: Cell<bool>,
    /// The next frame painted logs `frame`.
    await_frame: Cell<bool>,
    /// The next frame painted logs `typed_frame` with this length.
    typed: Cell<Option<usize>>,
    /// The probes listening for paints; one stops when its list is dropped.
    probes: RefCell<Vec<Weak<Sizes>>>,
}

impl Frames {
    /// A new show: `focused` may be logged again.
    pub fn new_show(&self) {
        self.focused.set(false);
        self.await_frame.set(false);
    }

    /// The field has GPUI's focus in the active window: logs `focused` the first time in this show, and arms `frame`.
    /// True when it did (the caller asks for a frame).
    pub fn focused(&self) -> bool {
        if !on() || self.focused.replace(true) {
            return false;
        }
        trace::log("focused");
        self.await_frame.set(true);
        true
    }

    /// The field's text changed to `text`: logs `text` and arms `typed_frame`. The caller checks `on` first, so the
    /// text isn't even read while the trace is off.
    pub fn edited(&self, text: &str) {
        trace::log_text(text);
        self.typed.set(Some(text.chars().count()));
    }

    /// From now until the returned list is dropped, every frame painted adds its viewport size to it.
    pub fn listen(&self) -> Paints {
        let paints = Paints::default();
        self.probes.borrow_mut().push(Rc::downgrade(&paints));
        paints
    }

    /// A frame is being painted at `viewport`: the probes listening record it, and the armed events are logged once
    /// the update that draws it ends.
    pub fn painted(&self, viewport: Size<Pixels>, cx: &mut App) {
        if !on() {
            return;
        }
        let size = (f32::from(viewport.width).round() as i32, f32::from(viewport.height).round() as i32);
        self.probes.borrow_mut().retain(|p| p.upgrade().map(|p| p.borrow_mut().push(size)).is_some());
        let frame = self.await_frame.replace(false);
        let typed = self.typed.take();
        if frame || typed.is_some() {
            cx.defer(move |_| {
                if frame {
                    trace::log("frame");
                }
                if let Some(len) = typed {
                    trace::log_typed_frame(len);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_the_trace_off_nothing_is_logged_or_armed() {
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        force(Some(false));
        let frames = Frames::default();
        assert_eq!((frames.focused(), frames.focused()), (false, false));
        assert!(!frames.await_frame.get(), "`frame` isn't armed");
        assert!(trace::take_logged_by(me).is_empty());
        force(None);
        assert!(frames.focused(), "on again: this show's `focused` was still to come");
    }
}

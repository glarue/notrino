//! The trace's events from the panel's view (the log contract in `notrino_app::trace`): `focused` once per show, when
//! the window is active and the field has GPUI's focus; `frame`, the first frame painted after it; `text` on each
//! edit and each restore; `typed_frame`, the first frame painted after one. The frames come from a zero-sized canvas
//! the view paints last: its paint arms a `cx.defer`, which runs at the end of the update that draws and presents that
//! frame. A frame drawn only to measure (`unshown`) counts for none of them.
//!
//! Nothing here is computed while the trace is off (`on`).
use std::cell::Cell;

use gpui::App;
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

thread_local! {
    static UNSHOWN: Cell<bool> = const { Cell::new(false) };
}

/// Draws a frame with `draw` that isn't presented: another is painted before anything of it shows.
pub fn unshown(draw: impl FnOnce()) {
    UNSHOWN.set(true);
    draw();
    UNSHOWN.set(false);
}

/// One view's frame events.
#[derive(Default)]
pub struct Frames {
    /// `focused` was logged for this show.
    focused: Cell<bool>,
    /// The next frame painted logs `frame`.
    await_frame: Cell<bool>,
    /// The next frame painted logs `typed_frame` with this length.
    typed: Cell<Option<usize>>,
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

    /// The committed text changed to `text`: logs `text` and arms `typed_frame`. The caller checks `on` first, so the
    /// text isn't even read while the trace is off.
    pub fn edited(&self, text: &str) {
        trace::log_text(text);
        self.typed.set(Some(text.chars().count()));
    }

    /// A frame is being painted: the armed events are logged once the update that draws it ends.
    pub fn painted(&self, cx: &mut App) {
        if !on() || UNSHOWN.get() {
            return;
        }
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

    #[gpui::test]
    fn a_frame_that_isnt_shown_leaves_the_events_to_the_next(cx: &mut gpui::TestAppContext) {
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        let frames = Frames::default();
        frames.edited("ab");
        let logged = |cx: &mut gpui::TestAppContext, paint: &dyn Fn(&mut App)| {
            cx.update(|cx| paint(cx));
            trace::take_logged_by(me).iter().filter(|e| e["ev"] == "typed_frame").count()
        };
        assert_eq!(logged(cx, &|cx| unshown(|| frames.painted(cx))), 0);
        assert_eq!(logged(cx, &|cx| frames.painted(cx)), 1);
        assert_eq!(logged(cx, &|cx| frames.painted(cx)), 0);
    }
}

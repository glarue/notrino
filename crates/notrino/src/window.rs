//! Pure window policy: the panel's level and hide on resign, the Dock policy, which frames AppKit may not constrain.
//! No OS calls. (The window's size and place are `FrameCtl`'s and `placement`'s.)
use notrino_core::WindowBehavior;

use crate::theme::color::Rgba;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Normal,
    Floating,
}

pub fn level(b: WindowBehavior) -> Level {
    if b == WindowBehavior::AlwaysOnTop {
        Level::Floating
    } else {
        Level::Normal
    }
}

pub fn hide_on_resign(b: WindowBehavior) -> bool {
    b == WindowBehavior::HideOnClickAway
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockPolicy {
    Regular,
    Accessory,
}

/// A Dock icon (and a place in ⌘Tab) while any window is on screen: the panel, Settings, the browse window or About.
pub fn dock_policy(panel_shown: bool, settings_shown: bool, browse_shown: bool, about_shown: bool) -> DockPolicy {
    if panel_shown || settings_shown || browse_shown || about_shown {
        DockPolicy::Regular
    } else {
        DockPolicy::Accessory
    }
}

/// What a titled window's frame (its title bar and edges) wears: Dark Aqua or Aqua (the title and the traffic lights),
/// and the color under a transparent title bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chrome {
    pub dark: bool,
    pub background: Rgba,
}

/// A window frame in AppKit's coordinates (origin bottom-left, y up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

impl Frame {
    fn matches(self, o: Frame) -> bool {
        same(self.x, o.x) && same(self.y, o.y) && same(self.w, o.w) && same(self.h, o.h)
    }
}

/// Whether AppKit's frame constraint must leave `proposed` alone: it is the frame we asked for (`requested`), or the
/// window still sits on that frame and `proposed` only grows its height from the same origin (the title bar a borderless
/// window gets for a moment while winit's `is_zoomed` runs). Anything else (a drag, a display change) is constrained.
pub fn keep_frame(proposed: Frame, current: Frame, requested: Option<Frame>) -> bool {
    let Some(req) = requested else { return false };
    proposed.matches(req) || (current.matches(req) && same(proposed.x, current.x) && same(proposed.y, current.y) && same(proposed.w, current.w) && proposed.h > current.h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_floats_only_when_always_on_top() {
        assert_eq!(level(WindowBehavior::Normal), Level::Normal);
        assert_eq!(level(WindowBehavior::HideOnClickAway), Level::Normal);
        assert_eq!(level(WindowBehavior::AlwaysOnTop), Level::Floating);
    }

    #[test]
    fn hide_on_resign_only_for_click_away() {
        assert!(hide_on_resign(WindowBehavior::HideOnClickAway));
        assert!(!hide_on_resign(WindowBehavior::Normal));
        assert!(!hide_on_resign(WindowBehavior::AlwaysOnTop));
    }

    #[test]
    fn the_dock_icon_shows_while_any_window_does() {
        for panel in [false, true] {
            for settings in [false, true] {
                for browse in [false, true] {
                    for about in [false, true] {
                        let want = if panel || settings || browse || about { DockPolicy::Regular } else { DockPolicy::Accessory };
                        assert_eq!(dock_policy(panel, settings, browse, about), want, "panel {panel}, settings {settings}, browse {browse}, about {about}");
                    }
                }
            }
        }
    }

    const REQ: Frame = Frame { x: 544.0, y: 864.0, w: 640.0, h: 220.0 };

    #[test]
    fn keep_frame_keeps_our_frame_and_the_title_bar_transient() {
        assert!(keep_frame(REQ, Frame { y: 444.0, h: 640.0, ..REQ }, Some(REQ)), "our own setFrame:");
        // is_zoomed: AppKit proposes the frame 32 pt taller from the same origin, then the frame back.
        assert!(keep_frame(Frame { h: 252.0, ..REQ }, REQ, Some(REQ)));
        assert!(keep_frame(REQ, Frame { h: 252.0, ..REQ }, Some(REQ)));
    }

    #[test]
    fn keep_frame_leaves_drags_and_strangers_to_appkit() {
        assert!(!keep_frame(REQ, REQ, None), "nothing asked yet");
        let dragged = Frame { y: 900.0, ..REQ };
        assert!(!keep_frame(dragged, REQ, Some(REQ)), "a drag from our frame");
        assert!(!keep_frame(Frame { h: 252.0, ..dragged }, dragged, Some(REQ)), "the transient after a drag");
        assert!(!keep_frame(Frame { h: 200.0, ..REQ }, REQ, Some(REQ)), "not a growth");
    }

    #[test]
    fn keep_frame_keeps_the_transient_after_a_drag_once_the_frame_is_adopted() {
        // A drag at the work-area top, then `adopt_frame`: the dragged frame is the requested one now.
        let dragged = Frame { y: 900.0, ..REQ };
        assert!(keep_frame(Frame { h: 252.0, ..dragged }, dragged, Some(dragged)), "the is_zoomed transient");
        assert!(keep_frame(dragged, Frame { h: 252.0, ..dragged }, Some(dragged)), "and back");
        assert!(!keep_frame(Frame { y: 950.0, ..dragged }, dragged, Some(dragged)), "the next drag still goes to AppKit");
    }
}

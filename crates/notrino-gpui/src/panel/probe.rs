//! The resize probe's arithmetic and its verdict. Pure: the view asks the window to resize and records the frames it
//! paints; this says where the window goes and whether the resize was clean.
use notrino_app::placement::Rect;

use super::PROBE_GROW;

/// What one probe resize did.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub asked: (i32, i32),
    pub window: (i32, i32),
    pub first_paint: Option<(i32, i32)>,
    pub stale_paints: usize,
    pub clean: bool,
}

/// `asked`: the size the window was told to take. `window`: its size when the probe settled. `paints`: the viewport
/// size of every frame painted from the ask until then. Clean: the window took the size, at least one frame was
/// painted, and none was painted at another size.
pub fn judge(asked: (i32, i32), window: (i32, i32), paints: &[(i32, i32)]) -> Verdict {
    let stale_paints = paints.iter().filter(|p| **p != asked).count();
    Verdict {
        asked,
        window,
        first_paint: paints.first().copied(),
        stale_paints,
        clean: window == asked && !paints.is_empty() && stale_paints == 0,
    }
}

/// Where a probe press sends the window from `from`: `grow` adds `PROBE_GROW` above it, the other press takes it away.
/// The bottom edge stays.
pub fn step(from: Rect, grow: bool) -> Rect {
    let d = if grow { PROBE_GROW } else { -PROBE_GROW };
    Rect { y: from.y - d, h: from.h + d, ..from }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resize_whose_paints_are_all_the_new_size_is_clean() {
        let v = judge((640, 420), (640, 420), &[(640, 420), (640, 420)]);
        assert!(v.clean);
        assert_eq!((v.first_paint, v.stale_paints), (Some((640, 420)), 0));
    }

    #[test]
    fn a_paint_at_the_old_size_after_the_ask_is_a_wrong_frame() {
        let v = judge((640, 420), (640, 420), &[(640, 220), (640, 420)]);
        assert!(!v.clean);
        assert_eq!((v.first_paint, v.stale_paints), (Some((640, 220)), 1));
    }

    #[test]
    fn a_window_that_did_not_take_the_size_or_painted_nothing_is_not_clean() {
        assert!(!judge((640, 420), (640, 220), &[(640, 220)]).clean);
        assert!(!judge((640, 420), (640, 420), &[]).clean);
    }

    #[test]
    fn a_probe_grows_the_window_upward_and_the_next_press_shrinks_it_back() {
        let base = Rect { x: 100, y: 500, w: 640, h: 220 };
        let grown = step(base, true);
        assert_eq!(grown, Rect { x: 100, y: 300, w: 640, h: 420 });
        assert_eq!(grown.y + grown.h, base.y + base.h, "the bottom edge stays");
        assert_eq!(step(grown, false), base);
    }
}

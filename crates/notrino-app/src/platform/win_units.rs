//! Windows' monitors in placement units, and back. Pure, so it is built and tested on every system; only Windows
//! (`platform::windows`) feeds it real monitors.

use crate::placement::{Display, Rect};

/// A monitor as Win32 reports it: its device name, its full and work rects in physical pixels
/// ([left, top, right, bottom]), and its effective DPI (96 = 100 %).
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: String,
    pub full: [i32; 4],
    pub work: [i32; 4],
    pub dpi: u32,
}

/// 100 %: Windows' base DPI, where a physical pixel is a placement unit.
const BASE_DPI: u32 = 96;

/// `dpi`, or 100 % for a monitor that reports none (0), so nothing divides by it.
fn known(dpi: u32) -> u32 {
    if dpi == 0 {
        BASE_DPI
    } else {
        dpi
    }
}

/// `v` physical pixels at `dpi`, in placement units, rounded down (toward negative infinity, for an origin left of or
/// above the primary monitor too).
fn down(v: i32, dpi: u32) -> i32 {
    (i64::from(v) * i64::from(BASE_DPI)).div_euclid(i64::from(dpi)) as i32
}

/// A [left, top, right, bottom] rect in physical pixels at `dpi`, in placement units (`display_of`'s rounding).
fn units(r: [i32; 4], dpi: u32) -> Rect {
    let [left, top, right, bottom] = r;
    Rect { x: down(left, dpi), y: down(top, dpi), w: down(right - left, dpi), h: down(bottom - top, dpi) }
}

/// The monitor in placement units: each edge × 96 / dpi, the origin rounded down and the size rounded down, so the
/// rect never passes the monitor's edge. `scale` is dpi / 96.
pub fn display_of(m: &Monitor) -> Display {
    let dpi = known(m.dpi);
    Display { id: m.id.clone(), full: units(m.full, dpi), work: units(m.work, dpi), scale: f64::from(dpi) / f64::from(BASE_DPI) }
}

/// A placement rect on a monitor of `dpi`, in physical pixels [x, y, w, h], each × dpi / 96, rounded to nearest.
pub fn to_px(r: Rect, dpi: u32) -> [i32; 4] {
    let dpi = f64::from(known(dpi));
    let px = |v: i32| (f64::from(v) * dpi / f64::from(BASE_DPI)).round() as i32;
    [px(r.x), px(r.y), px(r.w), px(r.h)]
}

/// A point in physical pixels on `m`, in that monitor's placement units. One that `m` holds is inside its display's
/// full rect: that rect is rounded down (`display_of`), so the last pixels can come out on its far edge or past it, and
/// are then put just inside.
pub fn point_units(m: &Monitor, px: (i32, i32)) -> (f64, f64) {
    let dpi = f64::from(known(m.dpi));
    let unit = |v: i32| f64::from(v) * f64::from(BASE_DPI) / dpi;
    let (x, y) = (unit(px.0), unit(px.1));
    if !holds(m, px) {
        return (x, y);
    }
    let full = display_of(m).full;
    let before = |edge: i32| f64::from(edge).next_down();
    (x.min(before(full.x + full.w)), y.min(before(full.y + full.h)))
}

/// Whether `m`'s full rect holds the physical point `px` (its right and bottom edges are the next monitor's).
fn holds(m: &Monitor, (x, y): (i32, i32)) -> bool {
    let [left, top, right, bottom] = m.full;
    (left..right).contains(&x) && (top..bottom).contains(&y)
}

/// `monitors` with the one that holds `cursor_px` first (order kept otherwise, and when none holds it). Two monitors
/// of different scales can overlap in placement units; `placement::display_at` takes the first that holds a point.
pub fn cursor_first(mut monitors: Vec<Monitor>, cursor_px: (i32, i32)) -> Vec<Monitor> {
    if let Some(i) = monitors.iter().position(|m| holds(m, cursor_px)) {
        monitors[..=i].rotate_right(1);
    }
    monitors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_monitor_at_150_percent_is_reported_in_logical_units() {
        let m = Monitor { id: r"\\.\DISPLAY1".into(), full: [0, 0, 5120, 2160], work: [0, 0, 5120, 2088], dpi: 144 };
        let d = display_of(&m);
        assert_eq!(d.id, r"\\.\DISPLAY1");
        assert_eq!(d.full, Rect { x: 0, y: 0, w: 3413, h: 1440 });
        assert_eq!(d.work, Rect { x: 0, y: 0, w: 3413, h: 1392 });
        assert_eq!(d.scale, 1.5);
    }

    #[test]
    fn a_placed_card_comes_back_in_physical_pixels() {
        assert_eq!(to_px(Rect { x: 1386, y: 400, w: 640, h: 220 }, 144), [2079, 600, 960, 330]);
        assert_eq!(to_px(Rect { x: 10, y: 20, w: 640, h: 220 }, 96), [10, 20, 640, 220]);
    }

    /// A 100 % monitor with a 150 % one to its right: in placement units the second starts at 1280, inside the first.
    #[test]
    fn the_monitor_under_the_cursor_is_listed_first() {
        let a = Monitor { id: "a".into(), full: [0, 0, 1920, 1080], work: [0, 0, 1920, 1040], dpi: 96 };
        let b = Monitor { id: "b".into(), full: [1920, 0, 5760, 2160], work: [1920, 0, 5760, 2120], dpi: 144 };
        let ids = |v: &[Monitor]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let on_b = cursor_first(vec![a.clone(), b.clone()], (2100, 500));
        assert_eq!(ids(&on_b), ["b", "a"]);
        assert_eq!(point_units(&b, (2100, 500)), (1400.0, 500.0 * 96.0 / 144.0));
        let displays: Vec<_> = on_b.iter().map(display_of).collect();
        let at = crate::placement::under_cursor(&displays, point_units(&b, (2100, 500))).unwrap();
        assert_eq!(at.id, "b");
        assert_eq!(ids(&cursor_first(vec![a, b], (-50, -50))), ["a", "b"]);
    }

    #[test]
    fn a_cursor_on_a_displays_last_pixel_is_inside_it() {
        let monitor = |full: [i32; 4], dpi| Monitor { id: "m".into(), full, work: full, dpi };
        let inside = |m: &Monitor, px| {
            let (x, y) = point_units(m, px);
            assert_eq!(crate::placement::display_at(&[display_of(m)], x, y), Some(0), "{px:?} on {m:?} is ({x}, {y})");
        };
        inside(&monitor([0, 0, 3840, 2160], 144), (3839, 2159));
        // A width of no whole number of units (2560 px at 150 % are 1706.67, reported as 1706), and an origin on none
        // (1921 px are 1280.67, reported as 1280).
        inside(&monitor([0, 0, 2560, 1440], 144), (2559, 1439));
        inside(&monitor([1921, 0, 5761, 2160], 144), (5760, 2159));
        inside(&monitor([-2881, -7, 1, 1613], 144), (0, 1612));
        // Every other point keeps its fraction.
        assert_eq!(point_units(&monitor([0, 0, 2560, 1440], 144), (2558, 1)), (2558.0 * 96.0 / 144.0, 96.0 / 144.0));
        // A point on another monitor isn't pulled into this one.
        assert_eq!(point_units(&monitor([0, 0, 1920, 1080], 96), (2100, 500)), (2100.0, 500.0));
    }
}

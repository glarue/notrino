//! Where the panel appears: pure position maths, the remembered-position store, and the
//! managed state the show path reads (a cached map; no disk I/O on show).
//!
//! Units: macOS = logical points (one global y-down space shared by all displays; tao's "physical" values are
//! logical * the scale of the display/window they belong to, so they don't compare across displays and are
//! always converted with [`rect_units`]). Windows = logical pixels: each monitor's physical edges × 96 / its dpi
//! ([`crate::platform::win_units`]), so monitors of different scales can overlap (the one under the cursor is listed
//! first). The Slint app's own window rects on Windows are still physical pixels (`rect_units` with `logical` false).
//!
//! Scheme: per display (keyed by [`crate::platform::displays`] ids) we store the panel's horizontal center as a
//! fraction of the display's work-area width (`cx`) and its BOTTOM edge as a fraction of the work-area height
//! (`by`). The bottom edge is what the panel keeps fixed while it grows upward, so a remembered spot anchors
//! the same way growth does. Fractions survive resolution changes; the result is clamped into the work area
//! (menu bar / dock / taskbar excluded).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use notrino_core::PanelPosition;
use serde::{Deserialize, Serialize};

/// Compact panel size in logical px (what every show starts at). The Slint card's natural compact height: the 26 px top band + the
/// 14 px bottom padding + the 167 px editor + the 33 px footer (R7; `app::key_tests::compact_card_is_compact_h` pins it).
pub const COMPACT_H: f64 = 240.0;
pub const COMPACT_W: f64 = 640.0;

/// Rectangle in placement units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// A connected display: stable id, full frame, and visible frame (work area), in placement units, and its backing scale.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub id: String,
    pub full: Rect,
    pub work: Rect,
    /// Device pixels per placement unit: `NSScreen.backingScaleFactor` on the Mac, dpi / 96 on Windows
    /// (`win_units::display_of`).
    pub scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub cx: f64,
    pub by: f64,
}

pub type PositionMap = BTreeMap<String, Saved>;

/// Converts a tao pixel value to placement units (see module docs).
pub fn to_units(v: f64, scale: f64, logical: bool) -> f64 {
    if logical && scale > 0.0 {
        v / scale
    } else {
        v
    }
}

/// A rect in tao pixel values of something living at `scale` (a monitor or a window), in placement units.
pub fn rect_units(pos: (i32, i32), size: (u32, u32), scale: f64, logical: bool) -> Rect {
    let u = |v: f64| to_units(v, scale, logical).round() as i32;
    Rect { x: u(pos.0 as f64), y: u(pos.1 as f64), w: u(size.0 as f64), h: u(size.1 as f64) }
}

/// Index of the display whose full frame contains the point.
pub fn display_at(displays: &[Display], x: f64, y: f64) -> Option<usize> {
    displays.iter().position(|d| {
        let f = &d.full;
        x >= f.x as f64 && x < (f.x + f.w) as f64 && y >= f.y as f64 && y < (f.y + f.h) as f64
    })
}

/// Index of the display containing the window rect's center, else the one it overlaps most.
pub fn display_for_rect(displays: &[Display], r: &Rect) -> Option<usize> {
    if let Some(i) = display_at(displays, r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0) {
        return Some(i);
    }
    let overlap = |d: &Display| {
        let f = &d.full;
        let w = (r.x + r.w).min(f.x + f.w) - r.x.max(f.x);
        let h = (r.y + r.h).min(f.y + f.h) - r.y.max(f.y);
        if w > 0 && h > 0 {
            w as i64 * h as i64
        } else {
            0
        }
    };
    displays.iter().enumerate().map(|(i, d)| (i, overlap(d))).filter(|(_, o)| *o > 0).max_by_key(|(_, o)| *o).map(|(i, _)| i)
}

/// Default spot: centered both ways in the display's work area (below the menu bar, above the Dock). `h` = window
/// height.
pub fn default_pos(work: &Rect, w: i32, h: i32) -> (i32, i32) {
    (work.x + (work.w - w) / 2, work.y + (work.h - h) / 2)
}

/// Default spot for a window of height `cur_h` whose compact height is `compact_h`: same bottom edge as
/// the compact default, so a grown panel recenters without its bottom jumping.
pub fn recenter_pos(work: &Rect, w: i32, cur_h: i32, compact_h: i32) -> (i32, i32) {
    let (x, y) = default_pos(work, w, compact_h);
    (x, y + compact_h - cur_h)
}

/// Moves the window rect `w`x`h` at (`x`,`y`) fully inside `work` (pins to the top-left if it can't fit).
pub fn clamp(work: &Rect, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let cx = x.min(work.x + work.w - w).max(work.x);
    let cy = y.min(work.y + work.h - h).max(work.y);
    (cx, cy)
}

/// The display `r` (a window's outer rect) is on, and its top-left: what the state file keeps of the Settings window.
/// `None` with no displays.
pub fn spot_of(displays: &[Display], r: &Rect) -> Option<crate::statefile::WinSpot> {
    let d = &displays[display_for_rect(displays, r)?];
    Some(crate::statefile::WinSpot { display: d.id.clone(), x: r.x, y: r.y })
}

/// Where a saved spot puts a window of `w`x`h`: its top-left, clamped into the work area of the display `s` names.
/// `None` when that display is not connected (the caller centers).
pub fn restore_spot(displays: &[Display], s: &crate::statefile::WinSpot, w: i32, h: i32) -> Option<(i32, i32)> {
    let d = displays.iter().find(|d| d.id == s.display)?;
    Some(clamp(&d.work, s.x, s.y, w, h))
}

/// The display `r` (a window's outer rect) is on, and the rect: what the state file keeps of the browse window. `None`
/// with no displays.
pub fn frame_of(displays: &[Display], r: &Rect) -> Option<crate::statefile::WinFrame> {
    let d = &displays[display_for_rect(displays, r)?];
    Some(crate::statefile::WinFrame { display: d.id.clone(), x: r.x, y: r.y, w: r.w, h: r.h })
}

/// Where a saved frame puts a window no smaller than `min` (outer, placement units): on the display `f` names, its size
/// cut to that display's work area (never below `min`), then moved inside it (pinned top-left where even `min` doesn't
/// fit). `None` when that display is not connected (the caller centers a default-size window: `center_under_cursor`).
pub fn restore_frame(displays: &[Display], f: &crate::statefile::WinFrame, min: (i32, i32)) -> Option<Rect> {
    let d = displays.iter().find(|d| d.id == f.display)?;
    let (w, h) = (f.w.min(d.work.w).max(min.0), f.h.min(d.work.h).max(min.1));
    let (x, y) = clamp(&d.work, f.x, f.y, w, h);
    Some(Rect { x, y, w, h })
}

/// Room above a card (screen rect `card`, or window-local `card` of a window at `win`): its top edge less the work-area
/// top of the display it is on. `None` with no displays; never negative.
pub fn room_above(displays: &[Display], win: (i32, i32), card: Rect) -> Option<i32> {
    let on = card_on_screen(win, card);
    let d = &displays[display_for_rect(displays, &on)?];
    Some((on.y - d.work.y).max(0))
}

/// Room below a card (screen rect `card`): the work-area bottom of the display it is on, less the card's bottom edge.
/// `None` with no displays; never negative.
pub fn room_below(displays: &[Display], card: Rect) -> Option<i32> {
    let d = &displays[display_for_rect(displays, &card)?];
    Some((d.work.y + d.work.h - (card.y + card.h)).max(0))
}

/// Fractions to store for a window at (`x`,`y`) of size `w`x`h` on `work`.
pub fn to_saved(work: &Rect, x: i32, y: i32, w: i32, h: i32) -> Saved {
    let (ww, wh) = (work.w.max(1) as f64, work.h.max(1) as f64);
    Saved { cx: ((x - work.x) as f64 + w as f64 / 2.0) / ww, by: ((y - work.y) as f64 + h as f64) / wh }
}

/// Top-left for a stored position at window size `w`x`h`, clamped into `work`.
pub fn from_saved(work: &Rect, s: &Saved, w: i32, h: i32) -> (i32, i32) {
    let x = work.x as f64 + s.cx * work.w as f64 - w as f64 / 2.0;
    let y = work.y as f64 + s.by * work.h as f64 - h as f64;
    clamp(work, x.round() as i32, y.round() as i32, w, h)
}

/// Where a show puts the window on `target` (the display chosen for this show, i.e. under the cursor).
/// `Center`, or `Remember` without an entry for `target` (never dragged there, or the display it was
/// remembered on is gone), gives the default spot.
pub fn choose(setting: PanelPosition, saved: &PositionMap, target: &Display, w: i32, h: i32) -> (i32, i32) {
    if setting == PanelPosition::Remember {
        if let Some(s) = saved.get(&target.id) {
            return from_saved(&target.work, s, w, h);
        }
    }
    default_pos(&target.work, w, h)
}

/// The card's rest rect (width [`COMPACT_W`], height `h`) for a show, and the work area of its display. The display is
/// the one under `cursor` (else the first). The spot is [`choose`], clamped into the work area.
pub fn place_card(displays: &[Display], cursor: (f64, f64), saved: &PositionMap, setting: PanelPosition, h: i32) -> Option<(Rect, Rect)> {
    let d = under_cursor(displays, cursor)?;
    let w = COMPACT_W as i32;
    let (x, y) = choose(setting, saved, d, w, h);
    let (x, y) = clamp(&d.work, x, y, w, h);
    Some((Rect { x, y, w, h }, d.work))
}

/// Top-left for a `w`x`h` window opening without a spot of its own (the Settings window's first open): the default
/// spot on the display under `cursor` (else the first), clamped into its work area. `None` with no displays.
pub fn center_under_cursor(displays: &[Display], cursor: (f64, f64), w: i32, h: i32) -> Option<(i32, i32)> {
    let d = under_cursor(displays, cursor)?;
    let (x, y) = default_pos(&d.work, w, h);
    Some(clamp(&d.work, x, y, w, h))
}

/// The display under `cursor`, else the first one.
pub fn under_cursor(displays: &[Display], cursor: (f64, f64)) -> Option<&Display> {
    display_at(displays, cursor.0, cursor.1).map(|i| &displays[i]).or(displays.first())
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    displays: PositionMap,
}

/// App state in the config home (`notrino_core::config::home`), next to `state-notrino.toml` (not a user setting).
pub fn default_path() -> PathBuf {
    notrino_core::config::home().join("positions.toml")
}

pub fn load(path: &Path) -> PositionMap {
    std::fs::read_to_string(path).ok().and_then(|s| toml::from_str::<File>(&s).ok()).map(|f| f.displays).unwrap_or_default()
}

pub fn save(path: &Path, map: &PositionMap) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let s = toml::to_string(&File { displays: map.clone() }).map_err(std::io::Error::other)?;
    let tmp = path.with_file_name(format!(".positions.toml.{}.tmp", std::process::id()));
    std::fs::write(&tmp, s).and_then(|_| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A second recenter within this long of the first is the same gesture (mousedown with a click count of two,
/// then the double-click event), as in the WebKit panel's `drag.ts`.
pub const RECENTER_DEDUPE_MS: u64 = 600;

/// The card's rect on screen (placement units) for a window at `win` whose card is `card` (window-local).
pub fn card_on_screen(win: (i32, i32), card: Rect) -> Rect {
    Rect { x: win.0 + card.x, y: win.1 + card.y, w: card.w, h: card.h }
}

/// Where a recenter puts the panel.
#[derive(Debug, PartialEq, Eq)]
pub struct Recenter {
    /// New window top-left.
    pub window: (i32, i32),
    /// The card's screen rect once there (what gets remembered).
    pub card: Rect,
    /// Index into the displays given: the one the card is on now (the first if it is on none).
    pub display: usize,
}

/// Recenter for a window at `win` with the card at `card` (window-local): the card goes to the compact
/// default's spot on its display (same bottom edge), kept inside the work area.
pub fn recenter_target(displays: &[Display], win: (i32, i32), card: Rect) -> Option<Recenter> {
    let now = card_on_screen(win, card);
    let i = display_for_rect(displays, &now).or(if displays.is_empty() { None } else { Some(0) })?;
    let d = &displays[i];
    let (x, y) = recenter_pos(&d.work, card.w, card.h, COMPACT_H as i32);
    let (x, y) = clamp(&d.work, x, y, card.w, card.h);
    Some(Recenter { window: (x - card.x, y - card.y), card: Rect { x, y, ..card }, display: i })
}

/// Serializes the background writers.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Managed state: the setting (`set_mode` changes it live) and the cached map.
pub struct Placement {
    pub mode: PanelPosition,
    map: Mutex<PositionMap>,
    path: PathBuf,
}

impl Placement {
    pub fn new(mode: PanelPosition, path: PathBuf) -> Self {
        let map = if mode == PanelPosition::Remember { load(&path) } else { PositionMap::new() };
        Placement { mode, map: Mutex::new(map), path }
    }

    /// Switches the mode (the Settings window). Switching to Remember loads the saved spots, as a launch in it would.
    pub fn set_mode(&mut self, mode: PanelPosition) {
        if mode == PanelPosition::Remember && self.mode != mode {
            *self.map.lock().unwrap_or_else(|e| e.into_inner()) = load(&self.path);
        }
        self.mode = mode;
    }

    pub fn remembers(&self) -> bool {
        self.mode == PanelPosition::Remember
    }

    /// Show path: reads the cache only.
    pub fn choose(&self, target: &Display, w: i32, h: i32) -> (i32, i32) {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        choose(self.mode, &map, target, w, h)
    }

    /// A copy of the cached map (the show path reads this, never the file: a write may still be in flight).
    pub fn saved(&self) -> PositionMap {
        self.map.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Remembers the card at `card` (window-local) of the window at `win`, on the display it is on. It is the
    /// card's bottom-center that is stored, not the 640 px window's: the transparent headroom is not the panel.
    /// False when nothing was stored (`Center` mode, or no display).
    pub fn record_card(&self, displays: &[Display], win: (i32, i32), card: Rect) -> bool {
        self.record_screen_rect(displays, card_on_screen(win, card))
    }

    /// As [`Self::record_card`], for a card rect already in screen units.
    pub fn record_screen_rect(&self, displays: &[Display], r: Rect) -> bool {
        if !self.remembers() {
            return false;
        }
        let Some(i) = display_for_rect(displays, &r) else { return false };
        self.record(&displays[i], r.x, r.y, r.w, r.h);
        true
    }

    /// Stores the window's position for `display` and writes the file on a background thread.
    pub fn record(&self, display: &Display, x: i32, y: i32, w: i32, h: i32) {
        if !self.remembers() {
            return;
        }
        let s = to_saved(&display.work, x, y, w, h);
        let snapshot = {
            let mut m = self.map.lock().unwrap_or_else(|e| e.into_inner());
            m.insert(display.id.clone(), s);
            m.clone()
        };
        let path = self.path.clone();
        std::thread::spawn(move || {
            let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _ = save(&path, &snapshot);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_window_spot_comes_back_clamped_onto_its_display() {
        use crate::statefile::WinSpot;
        let a = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        let b = Display { id: "b".into(), full: r(1920, 0, 1280, 800), work: r(1920, 25, 1280, 775), scale: 1.0 };
        let s = spot_of(&[a.clone(), b.clone()], &r(2000, 100, 860, 628)).unwrap();
        assert_eq!(s, WinSpot { display: "b".into(), x: 2000, y: 100 });
        assert_eq!(restore_spot(&[a.clone(), b.clone()], &s, 860, 628), Some((2000, 100)));
        assert_eq!(restore_spot(&[a.clone()], &s, 860, 628), None, "its display is gone: the caller centers");
        let small = Display { full: r(1920, 0, 1024, 725), work: r(1920, 25, 1024, 700), ..b };
        assert_eq!(restore_spot(&[a.clone(), small], &s, 860, 628), Some((2000, 97)), "a smaller display: pulled back inside");
        assert_eq!(restore_spot(&[a], &WinSpot { display: "a".into(), x: -500, y: 5000 }, 860, 628), Some((0, 382)), "a hand-edited spot");
        assert_eq!(spot_of(&[], &r(0, 0, 860, 628)), None);
    }

    /// A saved frame comes back on its display, cut to its work area and moved inside it, never below the least size;
    /// one whose display is gone comes back as nothing (the caller centers).
    #[test]
    fn a_frame_from_a_missing_display_opens_centered_and_one_too_large_is_cut_to_the_work_area() {
        use crate::statefile::WinFrame;
        let a = Display { id: "A".into(), full: r(0, 0, 1440, 925), work: r(0, 25, 1440, 900), scale: 1.0 };
        let b = Display { id: "B".into(), full: r(1440, 0, 1920, 1080), work: r(1440, 25, 1920, 985), scale: 1.0 };
        let min = (720, 480);
        let f = |display: &str, x, y, w, h| WinFrame { display: display.into(), x, y, w, h };
        assert_eq!(restore_frame(&[a.clone()], &f("B", 1500, 100, 1040, 748), min), None, "display B is gone");
        assert_eq!(restore_frame(&[a.clone(), b.clone()], &f("B", 1500, 100, 1040, 748), min), Some(r(1500, 100, 1040, 748)));
        assert_eq!(restore_frame(&[a.clone()], &f("A", -40, 0, 3000, 2000), min), Some(a.work), "cut to the work area");
        assert_eq!(restore_frame(&[a.clone()], &f("A", 1000, 300, 1040, 748), min), Some(r(400, 177, 1040, 748)), "off the right edge: moved inside");
        assert_eq!(restore_frame(&[a.clone()], &f("A", 100, 100, 300, 200), min), Some(r(100, 100, 720, 480)), "never below the least size");
        let tiny = Display { id: "T".into(), full: r(0, 0, 640, 425), work: r(0, 25, 640, 400), scale: 1.0 };
        assert_eq!(restore_frame(&[tiny], &f("T", 50, 50, 1040, 748), min), Some(r(0, 25, 720, 480)), "a display smaller than that: pinned top-left");
        let kept = frame_of(&[a.clone(), b.clone()], &r(1500, 100, 1040, 748)).unwrap();
        assert_eq!(kept, f("B", 1500, 100, 1040, 748), "what a hide keeps of a window on B");
        assert_eq!(frame_of(&[], &r(0, 0, 1040, 748)), None);
    }

    #[test]
    fn switching_to_remember_loads_the_saved_spots() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.toml");
        let d = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        save(&path, &PositionMap::from([(d.id.clone(), to_saved(&d.work, 100, 720, 640, 220))])).unwrap();
        let mut pl = Placement::new(PanelPosition::Center, path);
        assert!(pl.saved().is_empty() && !pl.remembers());
        pl.set_mode(PanelPosition::Remember);
        assert!(pl.remembers());
        assert_eq!(pl.choose(&d, 640, 220), (100, 720));
    }

    #[test]
    fn drag_end_records_card_bottom_center() {
        let dir = tempfile::tempdir().unwrap();
        let pl = Placement::new(PanelPosition::Remember, dir.path().join("p.toml"));
        let d = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        // The 640x640 window is at (100, 300); the card is its bottom 220 px: screen rect (100, 720, 640, 220).
        assert!(pl.record_card(&[d.clone()], (100, 300), r(0, 420, 640, 220)));
        // choose() at the compact size must give back the card's top-left, (100, 720).
        assert_eq!(pl.choose(&d, 640, 220), (100, 720));
        // Recording the 640 px window instead would have stored its bottom-center (y = 940 is the same here, but
        // the saved fraction is of the card's own bottom edge). A taller card keeps that bottom: 180 px higher.
        assert_eq!(pl.choose(&d, 640, 400), (100, 540));
    }

    #[test]
    fn center_mode_does_not_record() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("p.toml");
        let pl = Placement::new(PanelPosition::Center, p.clone());
        let d = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        assert!(!pl.record_card(&[d.clone()], (100, 300), r(0, 420, 640, 220)));
        assert!(pl.saved().is_empty());
        assert_eq!(pl.choose(&d, 640, 220), default_pos(&d.work, 640, 220));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!p.exists(), "nothing written");
    }

    #[test]
    fn record_card_picks_the_display_the_card_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let pl = Placement::new(PanelPosition::Remember, dir.path().join("p.toml"));
        let a = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        let b = Display { id: "b".into(), full: r(1920, 0, 1920, 1080), work: r(1920, 25, 1920, 985), scale: 1.0 };
        // The window straddles both displays but the card is wholly on b.
        assert!(pl.record_card(&[a, b], (1700, 300), r(220, 420, 640, 220)));
        let m = pl.saved();
        assert!(m.contains_key("b") && !m.contains_key("a"), "{m:?}");
    }

    #[test]
    fn recenter_target_is_the_default_spot_for_the_card() {
        let d = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        // Card 400 px high, window dragged to (50, 10): recentered, the card keeps the compact default's bottom edge.
        let t = recenter_target(&[d], (50, 10), r(0, 240, 640, 400)).unwrap();
        let compact = COMPACT_H as i32;
        let (dx, dy) = default_pos(&r(0, 25, 1920, 985), 640, compact);
        assert_eq!(dy + compact - 400, 237);
        assert_eq!(t.card, r(dx, 237, 640, 400));
        assert_eq!(t.window, (dx, 237 - 240));
        assert_eq!(t.display, 0);
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    fn disp(id: &str, x: i32) -> Display {
        // 1920x1080 at (x,0); a 25px menu bar and 70px dock are excluded from the work area.
        Display { id: id.into(), full: r(x, 0, 1920, 1080), work: r(x, 25, 1920, 985), scale: 1.0 }
    }

    /// Centered both ways in the work area: below the menu bar, above the Dock.
    #[test]
    fn default_is_centered_in_the_work_area() {
        assert_eq!(default_pos(&r(0, 25, 1920, 985), 640, 220), (640, 407));
        assert_eq!(default_pos(&r(1920, 25, 1920, 985), 640, 220), (2560, 407));
        // The space above the window equals the space below it.
        let (_, y) = default_pos(&r(0, 25, 1920, 985), 640, 221);
        assert_eq!((y - 25, 1010 - (y + 221)), (382, 382));
    }

    #[test]
    fn recenter_keeps_default_bottom() {
        let work = r(0, 25, 1920, 985);
        let (_, y0) = default_pos(&work, 640, 220);
        let (x, y) = recenter_pos(&work, 640, 600, 220);
        assert_eq!((x, y + 600), (640, y0 + 220));
    }

    #[test]
    fn clamp_into_work_area() {
        let w = r(0, 25, 1920, 985);
        assert_eq!(clamp(&w, 100, 100, 640, 220), (100, 100));
        assert_eq!(clamp(&w, -50, 0, 640, 220), (0, 25), "left and under the menu bar");
        assert_eq!(clamp(&w, 1800, 900, 640, 220), (1280, 790), "right and into the dock");
        assert_eq!(clamp(&w, 0, 0, 3000, 2000), (0, 25), "bigger than the area pins top-left");
    }

    #[test]
    fn saved_roundtrips_and_anchors_bottom() {
        let d = disp("A", 0);
        let s = to_saved(&d.work, 400, 500, 640, 220);
        assert_eq!(from_saved(&d.work, &s, 640, 220), (400, 500));
        // Same bottom edge for a different height (growth rule): top moves, bottom stays.
        let (x, y) = from_saved(&d.work, &s, 640, 400);
        assert_eq!((x, y + 400), (400, 500 + 220));
    }

    #[test]
    fn resolution_change_scales_and_clamps() {
        let big = disp("A", 0);
        let s = to_saved(&big.work, 1200, 700, 640, 220); // right, low
        let small = r(0, 25, 1280, 695);
        let (x, y) = from_saved(&small, &s, 640, 220);
        assert!(x >= 0 && x + 640 <= 1280 && y >= 25 && y + 220 <= 720, "{x},{y}");
        assert!(x > 400, "stays on the right side proportionally");
    }

    #[test]
    fn center_ignores_stored() {
        let d = disp("A", 0);
        let mut m = PositionMap::new();
        m.insert("A".into(), to_saved(&d.work, 10, 100, 640, 220));
        assert_eq!(choose(PanelPosition::Center, &m, &d, 640, 220), (640, 407), "centered in the work area");
    }

    #[test]
    fn remember_uses_stored_per_display() {
        let (a, b) = (disp("A", 0), disp("B", 1920));
        let mut m = PositionMap::new();
        m.insert("A".into(), to_saved(&a.work, 100, 300, 640, 220));
        m.insert("B".into(), to_saved(&b.work, 1920 + 900, 500, 640, 220));
        assert_eq!(choose(PanelPosition::Remember, &m, &a, 640, 220), (100, 300));
        assert_eq!(choose(PanelPosition::Remember, &m, &b, 640, 220), (2820, 500));
    }

    #[test]
    fn remember_falls_back_when_display_gone_or_never_used() {
        let (a, b) = (disp("A", 0), disp("B", 1920));
        let mut m = PositionMap::new();
        m.insert("B".into(), to_saved(&b.work, 2820, 500, 640, 220));
        // Only A is connected now: no entry for A, so centered on A.
        assert_eq!(choose(PanelPosition::Remember, &m, &a, 640, 220), default_pos(&a.work, 640, 220));
        assert_eq!(choose(PanelPosition::Remember, &PositionMap::new(), &a, 640, 220), default_pos(&a.work, 640, 220));
    }

    #[test]
    fn remember_clamps_stale_entry() {
        let d = disp("A", 0);
        let mut m = PositionMap::new();
        m.insert("A".into(), Saved { cx: 5.0, by: -3.0 });
        assert_eq!(choose(PanelPosition::Remember, &m, &d, 640, 220), (1280, 25));
    }

    #[test]
    fn store_roundtrip_and_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("Notrino").join("positions.toml");
        assert!(load(&p).is_empty());
        let mut m = PositionMap::new();
        m.insert("3F2A-UUID".into(), Saved { cx: 0.25, by: 0.5 });
        save(&p, &m).unwrap();
        assert_eq!(load(&p), m);
        std::fs::write(&p, "not = [toml").unwrap();
        assert!(load(&p).is_empty());
    }

    #[test]
    fn placement_center_never_records() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("positions.toml");
        let d = disp("A", 0);
        let pl = Placement::new(PanelPosition::Center, p.clone());
        pl.record(&d, 100, 100, 640, 220);
        assert_eq!(pl.choose(&d, 640, 220), default_pos(&d.work, 640, 220));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!p.exists());
    }

    #[test]
    fn placement_remember_records_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("positions.toml");
        let d = disp("A", 0);
        let pl = Placement::new(PanelPosition::Remember, p.clone());
        pl.record(&d, 321, 322, 640, 220);
        assert_eq!(pl.choose(&d, 640, 220), (321, 322));
        for _ in 0..100 {
            if p.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(Placement::new(PanelPosition::Remember, p).choose(&d, 640, 220), (321, 322), "survives restart");
    }

    // ---- mixed-scale geometry (macOS logical points) ----

    /// Laptop 3024x1964 px at scale 2 = 1512x982 pt at the origin (menu bar 25 pt); external 1920x1080 at scale 1.
    fn laptop() -> Display {
        Display { id: "L".into(), full: rect_units((0, 0), (3024, 1964), 2.0, true), work: rect_units((0, 50), (3024, 1914), 2.0, true), scale: 2.0 }
    }
    fn external(pos_pt: (i32, i32)) -> Display {
        let rc = rect_units(pos_pt, (1920, 1080), 1.0, true);
        Display { id: "E".into(), full: rc, work: rc, scale: 1.0 }
    }

    #[test]
    fn a_display_carries_its_backing_scale() {
        assert_eq!(laptop().scale, 2.0);
        assert_eq!(disp("a", 0).scale, 1.0);
    }

    #[test]
    fn units_are_logical_on_macos_physical_on_windows() {
        assert_eq!(rect_units((200, 100), (1280, 640), 2.0, true), r(100, 50, 640, 320));
        assert_eq!(rect_units((200, 100), (1280, 640), 2.0, false), r(200, 100, 1280, 640));
    }

    #[test]
    fn mixed_scale_side_by_side() {
        let ds = [laptop(), external((1512, 0))];
        assert_eq!(ds[0].full, r(0, 0, 1512, 982));
        // Window on the laptop: tao reports physical = logical * 2.
        let on_laptop = rect_units((200, 200), (1280, 440), 2.0, true);
        assert_eq!(display_for_rect(&ds, &on_laptop), Some(0));
        // Window on the external (scale 1): physical = logical.
        let on_ext = rect_units((2000, 200), (640, 220), 1.0, true);
        assert_eq!(display_for_rect(&ds, &on_ext), Some(1));
        // A laptop window at physical x=1700 is logical 850: still the laptop (comparing raw would pick the external).
        let late = rect_units((1700, 200), (1280, 440), 2.0, true);
        assert_eq!(display_for_rect(&ds, &late), Some(0));
        assert_eq!(display_at(&ds, 1600.0, 500.0), Some(1));
        assert_eq!(display_at(&ds, 5000.0, 5.0), None);
    }

    #[test]
    fn mixed_scale_stacked() {
        // External above the laptop: its logical origin is (0,-1080).
        let ds = [laptop(), external((0, -1080))];
        let on_ext = rect_units((300, -600), (640, 220), 1.0, true);
        assert_eq!(display_for_rect(&ds, &on_ext), Some(1));
        let on_laptop = rect_units((600, 400), (1280, 440), 2.0, true);
        assert_eq!(display_for_rect(&ds, &on_laptop), Some(0));
        assert_eq!(display_at(&ds, 100.0, -1.0), Some(1));
        assert_eq!(display_at(&ds, 100.0, 0.0), Some(0));
    }

    #[test]
    fn remembered_spot_per_display_across_scales() {
        let ds = [laptop(), external((1512, 0))];
        let mut m = PositionMap::new();
        m.insert("E".into(), to_saved(&ds[1].work, 1512 + 700, 400, 640, 220));
        assert_eq!(choose(PanelPosition::Remember, &m, &ds[1], 640, 220), (2212, 400));
        // Laptop has no entry: the default spot in logical points, centered in its 1512x957 work area under the menu bar.
        assert_eq!(choose(PanelPosition::Remember, &m, &ds[0], 640, 220), (436, 25 + (957 - 220) / 2));
    }

    #[test]
    fn rect_off_every_display_has_no_match() {
        let ds = [laptop(), external((1512, 0))];
        assert_eq!(display_for_rect(&ds, &r(5000, 5000, 100, 100)), None);
        // Center off-screen but mostly overlapping the external.
        assert_eq!(display_for_rect(&ds, &r(3300, 100, 400, 220)), Some(1));
    }

    #[test]
    fn room_is_the_card_top_below_the_work_area_top() {
        let a = disp("A", 0);
        assert_eq!(room_above(&[a.clone()], (100, 0), r(0, 300, 640, 220)), Some(275), "25 px menu bar excluded");
        assert_eq!(room_above(&[a.clone()], (100, 0), r(0, 10, 640, 220)), Some(0), "never negative");
        assert_eq!(room_above(&[], (0, 0), r(0, 300, 640, 220)), None);
    }

    #[test]
    fn room_on_a_secondary_display_and_one_above_the_primary() {
        let a = disp("A", 0);
        let b = disp("B", 1920);
        // Card (window at 1700,300 + card 220,420) is wholly on B: B's work top is also 25.
        assert_eq!(room_above(&[a.clone(), b.clone()], (1700, 300), r(220, 420, 640, 220)), Some(695));
        // A display stacked above the primary: full y -1080..0, no menu bar.
        let up = Display { id: "U".into(), full: r(0, -1080, 1920, 1080), work: r(0, -1080, 1920, 1080), scale: 1.0 };
        // Card top at -500: 580 below U's work top. Measured on U, not on the primary.
        assert_eq!(room_above(&[a, up], (100, -920), r(0, 420, 640, 220)), Some(580));
    }

    #[test]
    fn from_saved_reaches_the_work_top() {
        let w = r(0, 25, 1920, 985);
        assert_eq!(from_saved(&w, &Saved { cx: 0.5, by: 0.1 }, 640, 220), (640, 25));
        assert_eq!(from_saved(&w, &Saved { cx: 0.5, by: 0.9 }, 640, 220).1, 25 + (0.9 * 985.0_f64).round() as i32 - 220);
    }

    #[test]
    fn recenter_never_floors() {
        let d = Display { id: "a".into(), full: r(0, 0, 1920, 1080), work: r(0, 25, 1920, 985), scale: 1.0 };
        let compact = COMPACT_H as i32;
        let (dx, dy) = default_pos(&r(0, 25, 1920, 985), 640, compact);
        let t = recenter_target(&[d], (50, 10), r(0, 240, 640, 400)).unwrap();
        assert_eq!(dy + compact - 400, 237);
        assert_eq!(t.card, r(dx, 237, 640, 400), "the default spot's bottom edge, nothing more");
        // Clamped into the work area when that spot would leave it.
        let s = Display { id: "S".into(), full: r(0, 0, 1920, 300), work: r(0, 25, 1920, 275), scale: 1.0 };
        let t = recenter_target(&[s], (0, 0), r(0, 0, 640, 400)).unwrap();
        assert_eq!(t.card.y, 25);
    }

    #[test]
    fn place_card_stays_in_work_area_top_and_bottom() {
        let ds = [disp("a", 0)];
        let mut saved = PositionMap::new();
        saved.insert("a".into(), Saved { cx: 0.5, by: 0.0 });
        let (c, work) = place_card(&ds, (10.0, 10.0), &saved, PanelPosition::Remember, 220).unwrap();
        assert_eq!((c.y, c.w, c.h), (25, 640, 220));
        assert_eq!(work, ds[0].work);
        saved.insert("a".into(), Saved { cx: 0.5, by: 1.0 });
        let (c, _) = place_card(&ds, (10.0, 10.0), &saved, PanelPosition::Remember, 220).unwrap();
        assert_eq!(c.y + c.h, 1010, "work bottom: the dock is excluded");
        assert!(place_card(&[], (0.0, 0.0), &saved, PanelPosition::Center, 220).is_none());
    }

    /// The Settings window's first open (860 × 628 with its title bar): centered in the work area of the display under
    /// the cursor, else the first display's; pinned top-left where it can't fit; nowhere without displays.
    #[test]
    fn a_window_centers_in_the_work_area_under_the_cursor() {
        let ds = [disp("A", 0), disp("B", 1920)];
        assert_eq!(center_under_cursor(&ds, (2500.0, 900.0), 860, 628), Some((1920 + 530, 25 + 178)), "on B");
        assert_eq!(center_under_cursor(&ds, (100.0, 100.0), 860, 628), Some((530, 203)), "on A");
        assert_eq!(center_under_cursor(&ds, (-500.0, 9000.0), 860, 628), Some((530, 203)), "under no display: the first");
        let small = Display { id: "S".into(), full: r(0, 0, 800, 600), work: r(0, 25, 800, 505), scale: 1.0 };
        assert_eq!(center_under_cursor(&[small], (10.0, 10.0), 860, 628), Some((0, 25)), "too big: top-left of the work area");
        assert_eq!(center_under_cursor(&[], (0.0, 0.0), 860, 628), None);
    }

    #[test]
    fn room_below_is_work_bottom_less_card_bottom() {
        let a = disp("A", 0);
        assert_eq!(room_below(&[a.clone()], r(0, 300, 640, 220)), Some(1010 - 520));
        assert_eq!(room_below(&[a.clone()], r(0, 900, 640, 220)), Some(0), "never negative");
        assert_eq!(room_below(&[], r(0, 300, 640, 220)), None);
    }
}

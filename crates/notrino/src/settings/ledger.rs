//! The Ledger: every setting on one scrolling page. Rust lays it out (`layout`), Slint draws it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use super::registry::{def, groups, Group, Kind, SettingDef};
use crate::motion::config::SettingsCfg;
use crate::motion::prim::Spring;
use crate::{LedgerSection, SettingRow, SettingsWindow};

/// A section header's height, px.
pub const HEADER_H: f32 = 52.0;
/// The space between two sections, px.
pub const SECTION_GAP: f32 = 18.0;
/// A one-line row (a 24 px control between the editor's 10 px paddings), px.
pub const ROW_H: f32 = 44.0;
/// A help line under the label adds this, px ...
pub const HELP_H: f32 = 9.0;
/// ... and its second line this, px.
pub const HELP_LINE_H: f32 = 14.0;
/// The rows whose help wraps to a second line at the Ledger's (fixed) width; every other help is one line.
const TWO_LINE_HELP: [&str; 9] = [
    "hotkey",
    "hotkey_screenshot",
    "root",
    "precapture",
    "appearance.editing",
    "max_list_h",
    "appearance.opacity",
    "deleted_days",
    "note_opens_at",
];
/// A palette row (its 48 px cards between the paddings), px.
pub const PALETTE_H: f32 = 68.0;
/// An open color editor adds this (its map, then its hex and format, its numbers and its swatches, on four lines), px.
pub const COLOR_EDITOR_H: f32 = 256.0;
/// A warning line (or a color row's "Adjusted for readability") adds this, px.
pub const WARN_H: f32 = 21.0;
/// The relaunch line ("Takes effect after relaunch" and its button) adds this, px.
pub const RELAUNCH_H: f32 = 30.0;
/// The most a row's slot exceeds its editor's laid-out height, px: a switch, slider or color well is 20 px, the
/// controls `ROW_H` is sized for 24.
pub const ROW_SLACK: f32 = 4.0;
/// The most the About card may exceed its content, px. The card is as tall as its content lays out
/// (`SettingsWindow.about-card-h`, in whatever font the platform has), so a test holds it to this.
pub const ABOUT_SLACK: f32 = 8.0;
/// `row_target` leaves this much of the section above the row, under the sticky header, px.
const ROW_LEAD: f32 = 8.0;
/// A jump lands once it is this close to its target, px ...
const LAND_PX: f64 = 0.5;
/// ... and this slow, px/s.
const LAND_V: f64 = 5.0;

/// How many lines `def`'s help wraps to in the Ledger (0 without help). The window's width is fixed, so this is too; a
/// test pins it against the laid-out text (and holds every help to two lines).
pub fn help_lines(def: &SettingDef) -> usize {
    if def.help.is_empty() {
        0
    } else if TWO_LINE_HELP.contains(&def.id) {
        2
    } else {
        1
    }
}

/// The height of `def`'s row: `ROW_H` (a palette row `PALETTE_H`), plus `HELP_H` for its help's first line and
/// `HELP_LINE_H` for a second (`help_lines`), `COLOR_EDITOR_H` for an open color editor, `WARN_H` with a warning or an
/// adjusted color's note (an open color editor keeps that line without one, so its map never moves under a drag), and
/// `RELAUNCH_H` with the relaunch line. Each part is the editor's own laid-out height (a test pins them).
pub fn row_h(def: &SettingDef, expanded: bool, warn: bool, relaunch: bool) -> f32 {
    let mut h = if matches!(def.kind, Kind::Palette) { PALETTE_H } else { ROW_H };
    if let Some(more) = help_lines(def).checked_sub(1) {
        h += HELP_H + more as f32 * HELP_LINE_H;
    }
    let open_color = expanded && matches!(def.kind, Kind::Color(_));
    if open_color {
        h += COLOR_EDITOR_H;
    }
    if warn || open_color {
        h += WARN_H;
    }
    if relaunch {
        h += RELAUNCH_H;
    }
    h
}

/// One group's section: its header, then its rows.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    /// Index into `registry::groups()`.
    pub group: usize,
    pub y: f32,
    pub h: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// The groups' sections, then About's.
    pub sections: Vec<Section>,
    /// Each row's top, in the Ledger's content.
    pub row_y: Vec<f32>,
    /// About's top, in the Ledger's content: its section ends the content.
    pub about_y: f32,
    pub content_h: f32,
}

/// About's index in `registry::groups()`.
pub fn about_group() -> usize {
    groups().iter().position(|g| g.group == Group::About).unwrap_or_default()
}

/// Lays out `rows` (each its group index and height, grouped in order): a section per run of one group, `HEADER_H`
/// plus its rows, `SECTION_GAP` apart, the first at 0; then About's section (no rows: `HEADER_H` plus its card,
/// `about_h`), `SECTION_GAP` below the last.
pub fn layout(rows: &[(usize, f32)], about_h: f32) -> Layout {
    let mut l = Layout { row_y: Vec::with_capacity(rows.len()), ..Default::default() };
    let mut y = 0.0;
    for &(group, h) in rows {
        if l.sections.last().is_none_or(|s| s.group != group) {
            if let Some(s) = l.sections.last() {
                y = s.y + s.h + SECTION_GAP;
            }
            l.sections.push(Section { group, y, h: HEADER_H });
            y += HEADER_H;
        }
        l.row_y.push(y);
        y += h;
        if let Some(s) = l.sections.last_mut() {
            s.h += h;
        }
    }
    l.about_y = l.sections.last().map_or(0.0, |s| s.y + s.h + SECTION_GAP);
    l.sections.push(Section { group: about_group(), y: l.about_y, h: HEADER_H + about_h });
    l.content_h = l.about_y + HEADER_H + about_h;
    l
}

/// `y` within the scroll range of a `view_h` viewport.
fn clamp_scroll(l: &Layout, y: f32, view_h: f32) -> f32 {
    y.clamp(0.0, (l.content_h - view_h).max(0.0))
}

/// The scroll that puts `section`'s header at the top.
pub fn section_target(l: &Layout, section: usize, view_h: f32) -> f32 {
    clamp_scroll(l, l.sections.get(section).map_or(0.0, |s| s.y), view_h)
}

/// The scroll that puts `row` just under its section's sticky header.
pub fn row_target(l: &Layout, row: usize, view_h: f32) -> f32 {
    clamp_scroll(l, l.row_y.get(row).map_or(0.0, |y| y - HEADER_H - ROW_LEAD), view_h)
}

/// The index jump: the scroll position on a spring toward a section.
#[derive(Clone, Copy, Debug, Default)]
pub struct Jump {
    x: f64,
    v: f64,
    to: f64,
    active: bool,
}

impl Jump {
    /// From `from` toward `to`. A jump already running keeps its velocity.
    pub fn start(&mut self, from: f64, to: f64) {
        if !self.active {
            self.v = 0.0;
        }
        (self.x, self.to, self.active) = (from, to, true);
    }

    /// Aims a running jump at `to` instead, keeping its position and velocity.
    pub fn retarget(&mut self, to: f64) {
        self.to = to;
    }

    pub fn cancel(&mut self) {
        self.active = false;
    }

    pub fn active(&self) -> bool {
        self.active
    }

    /// The next scroll position, `dt_ms` on; `None` once landed. It lands exactly on the target, within `LAND_PX` and
    /// under `LAND_V`.
    pub fn tick(&mut self, dt_ms: f64, s: Spring) -> Option<f64> {
        if !self.active {
            return None;
        }
        s.step(&mut self.x, &mut self.v, self.to, dt_ms);
        if (self.x - self.to).abs() < LAND_PX && self.v.abs() < LAND_V {
            (self.x, self.v, self.active) = (self.to, 0.0, false);
        }
        Some(self.x)
    }
}

/// A group's icon, compiled in (`ui/icons/settings-<icon>.svg`).
fn icon(name: &str) -> Image {
    let svg: &[u8] = match name {
        "general" => include_bytes!("../../ui/icons/settings-general.svg"),
        "capture" => include_bytes!("../../ui/icons/settings-capture.svg"),
        "appearance" => include_bytes!("../../ui/icons/settings-appearance.svg"),
        "motion" => include_bytes!("../../ui/icons/settings-motion.svg"),
        "advanced" => include_bytes!("../../ui/icons/settings-advanced.svg"),
        "about" => include_bytes!("../../ui/icons/settings-about.svg"),
        _ => return Image::default(),
    };
    Image::load_from_svg_data(svg).unwrap_or_default()
}

/// Updates `m` to `v` in place: changed rows only, so the editors keep their state (a model swap rebuilds them). Rows
/// holding models compare equal only once `keep_models` has run on them.
fn sync<T: Clone + PartialEq + 'static>(m: &VecModel<T>, v: Vec<T>) {
    if m.row_count() != v.len() {
        m.set_vec(v);
        return;
    }
    for (i, x) in v.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&x) {
            m.set_row_data(i, x);
        }
    }
}

/// Gives `new` each of `old`'s models whose rows are the same. A `ModelRc` compares by identity and `rows()` builds
/// fresh ones, so without this every row with a model would differ every time: `sync` would push it, and an open color
/// editor would put the stored color back over text half typed in it.
fn keep_models(old: &SettingRow, new: &mut SettingRow) {
    fn keep<T: Clone + PartialEq + 'static>(old: &ModelRc<T>, new: &mut ModelRc<T>) {
        if old.row_count() == new.row_count() && old.iter().eq(new.iter()) {
            *new = old.clone();
        }
    }
    keep(&old.choices, &mut new.choices);
    keep(&old.rgb, &mut new.rgb);
    keep(&old.hsl, &mut new.hsl);
    keep(&old.swatches, &mut new.swatches);
}

/// What a jump is headed for, so a new layout can move its target.
#[derive(Clone, Copy, Debug)]
enum Aim {
    Section(usize),
    Row(usize),
}

/// Drives the Ledger of a `SettingsWindow`: its layout, the index jumps, and what the preview pins.
pub struct LedgerCtl {
    ui: slint::Weak<SettingsWindow>,
    rows: Rc<VecModel<SettingRow>>,
    sections: Rc<VecModel<LedgerSection>>,
    row_y: Rc<VecModel<f32>>,
    icons: Vec<Image>,
    layout: RefCell<Layout>,
    jump: Cell<Jump>,
    aim: Cell<Option<Aim>>,
    /// The window's rendering notifier ticks jumps (without one, a jump lands at once).
    ticked: Cell<bool>,
    /// The test clock, when set (the test ticks jumps with `frame`).
    clock: Cell<Option<f64>>,
    /// The time of the last tick (or the jump's start), ms.
    last: Cell<f64>,
    reduce: Cell<bool>,
    spring: RefCell<Box<dyn Fn() -> Spring>>,
}

impl LedgerCtl {
    /// Takes over the window's rows, sections and index: `index-clicked` jumps, `user-scrolled` cancels a jump, and
    /// each frame (`BeforeRendering`) ticks one.
    pub fn new(ui: &SettingsWindow) -> Rc<Self> {
        let lc = Rc::new(LedgerCtl {
            ui: ui.as_weak(),
            rows: Rc::new(VecModel::default()),
            sections: Rc::new(VecModel::default()),
            row_y: Rc::new(VecModel::default()),
            icons: groups().iter().map(|g| icon(g.icon)).collect(),
            layout: RefCell::default(),
            jump: Cell::default(),
            aim: Cell::new(None),
            ticked: Cell::new(false),
            clock: Cell::new(None),
            last: Cell::new(0.0),
            reduce: Cell::new(false),
            spring: RefCell::new(Box::new(|| SettingsCfg::default().jump())),
        });
        ui.set_rows(ModelRc::from(lc.rows.clone()));
        ui.set_sections(ModelRc::from(lc.sections.clone()));
        ui.set_row_y(ModelRc::from(lc.row_y.clone()));
        ui.set_header_h(HEADER_H);
        let w = Rc::downgrade(&lc);
        ui.on_index_clicked(move |i| with(&w, |l| l.jump_to_section(i.max(0) as usize)));
        let w = Rc::downgrade(&lc);
        ui.on_user_scrolled(move || with(&w, |l| l.cancel()));
        let w = Rc::downgrade(&lc);
        let notified = ui.window().set_rendering_notifier(move |state, _| {
            if let slint::RenderingState::BeforeRendering = state {
                with(&w, |l| l.frame());
            }
        });
        match notified {
            Ok(()) => lc.ticked.set(true),
            // The testing backend has none; tests tick with `frame` on a test clock.
            Err(e) => log::warn!("settings rendering notifier unavailable ({e}); index jumps land at once"),
        }
        lc
    }

    /// Shows `rows`: sets each row's `h`, lays them out with About's card as tall as its content
    /// (`SettingsWindow.about-card-h`), and pins the preview to the expanded row's zone. A shorter Ledger pulls the
    /// scroll back into range, and a running jump keeps heading for its section or row.
    pub fn show(&self, mut rows: Vec<SettingRow>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let heights: Vec<(usize, f32)> = rows
            .iter()
            .map(|r| {
                let h = def(&r.id).map_or(ROW_H, |d| row_h(d, r.expanded, !r.warn.is_empty() || r.adjusted, r.relaunch));
                (r.group.max(0) as usize, h)
            })
            .collect();
        for (r, &(_, h)) in rows.iter_mut().zip(&heights) {
            r.h = h;
        }
        let l = layout(&heights, ui.get_about_card_h());
        let mut first = 0;
        let sections = l
            .sections
            .iter()
            .map(|s| {
                let count = heights[first..].iter().take_while(|(g, _)| *g == s.group).count();
                let g = &groups()[s.group];
                let sec = LedgerSection {
                    title: g.title.into(),
                    description: g.description.into(),
                    icon: self.icons[s.group].clone(),
                    y: s.y,
                    h: s.h,
                    first: first as i32,
                    count: count as i32,
                };
                first += count;
                sec
            })
            .collect();
        for (i, r) in rows.iter_mut().enumerate() {
            if let Some(old) = self.rows.row_data(i) {
                keep_models(&old, r);
            }
        }
        let pin = rows.iter().find(|r| r.expanded).map_or(0, |r| r.zone);
        sync(&self.row_y, l.row_y.clone());
        sync(&self.sections, sections);
        sync(&self.rows, rows);
        ui.set_content_h(l.content_h);
        ui.set_about_y(l.about_y);
        ui.set_pin_zone(pin);
        // The Flickable never pulls a bound `content-y` back in range itself (it skips one with a binding, and the
        // two-way binding is one).
        let scroll = ui.get_ledger_scroll();
        let at = clamp_scroll(&l, scroll, ui.get_ledger_view_h());
        if at != scroll {
            put(&ui, at);
        }
        *self.layout.borrow_mut() = l;
        let mut j = self.jump.get();
        if let (true, Some(aim)) = (j.active(), self.aim.get()) {
            j.retarget(f64::from(self.target(&ui, aim)));
            self.jump.set(j);
        }
    }

    /// Scrolls to `y` (down is positive) at once, within the scroll range, and stops a running jump.
    pub fn scroll_to(&self, y: f32) {
        self.cancel();
        let Some(ui) = self.ui.upgrade() else { return };
        put(&ui, clamp_scroll(&self.layout.borrow(), y, ui.get_ledger_view_h()));
    }

    /// Puts the list at its top at once, stops a running jump, and unmarks the last index click (`index-pick` -1), so
    /// the first section is the one marked.
    pub fn to_top(&self) {
        self.scroll_to(0.0);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_index_pick(-1);
        }
    }

    /// The last layout `show` made.
    pub fn layout(&self) -> Layout {
        self.layout.borrow().clone()
    }

    /// Springs to section `i`'s header and marks it in the index.
    pub fn jump_to_section(&self, i: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        if i >= self.layout.borrow().sections.len() {
            return;
        }
        ui.set_index_pick(i as i32);
        self.go(&ui, Aim::Section(i));
    }

    /// Springs to the row `id`, just under its section's header (S3b-2d's "All settings →").
    pub fn jump_to_row(&self, id: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(i) = self.rows.iter().position(|r| r.id == id) else { return };
        let section = {
            let l = self.layout.borrow();
            let y = l.row_y.get(i).copied().unwrap_or_default();
            l.sections.iter().rposition(|s| s.y <= y)
        };
        ui.set_index_pick(section.map_or(-1, |s| s as i32));
        self.go(&ui, Aim::Row(i));
    }

    /// The scroll `aim` is at in the current layout.
    fn target(&self, ui: &SettingsWindow, aim: Aim) -> f32 {
        let (l, view_h) = (self.layout.borrow(), ui.get_ledger_view_h());
        match aim {
            Aim::Section(i) => section_target(&l, i, view_h),
            Aim::Row(i) => row_target(&l, i, view_h),
        }
    }

    /// Springs to `aim`; lands at once under Reduce motion, or when nothing ticks the frames.
    fn go(&self, ui: &SettingsWindow, aim: Aim) {
        let to = self.target(ui, aim);
        let mut j = self.jump.get();
        if self.reduce.get() || !(self.ticked.get() || self.clock.get().is_some()) {
            j.cancel();
            self.aim.set(None);
            put(ui, to);
        } else {
            j.start(f64::from(ui.get_ledger_scroll()), f64::from(to));
            self.aim.set(Some(aim));
            self.last.set(self.now());
            ui.window().request_redraw();
        }
        self.jump.set(j);
    }

    /// Stops a running jump where it is (the user scrolled); the index mark follows the scroll again.
    pub fn cancel(&self) {
        let mut j = self.jump.get();
        j.cancel();
        self.jump.set(j);
        self.aim.set(None);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_index_pick(-1);
        }
    }

    /// One tick of a running jump; asks for the next frame while it runs. Its overshoot stops at either end of the
    /// content (no blank space past it).
    pub fn frame(&self) {
        let mut j = self.jump.get();
        if !j.active() {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let now = self.now();
        let dt = (now - self.last.replace(now)).max(0.0);
        let spring = (self.spring.borrow())();
        if let Some(x) = j.tick(dt, spring) {
            put(&ui, clamp_scroll(&self.layout.borrow(), x as f32, ui.get_ledger_view_h()));
        }
        self.jump.set(j);
        if j.active() {
            ui.window().request_redraw();
        } else {
            self.aim.set(None);
        }
    }

    /// Where the jump spring comes from (the live motion config); read at every tick.
    pub fn set_spring_source(&self, f: impl Fn() -> Spring + 'static) {
        *self.spring.borrow_mut() = Box::new(f);
    }

    /// Reduce motion: a jump lands at once.
    pub fn set_reduce(&self, on: bool) {
        self.reduce.set(on);
    }

    /// A fixed clock (tests), ms; `None` is the real one.
    pub fn set_clock(&self, t: Option<f64>) {
        self.clock.set(t);
    }

    fn now(&self) -> f64 {
        self.clock.get().unwrap_or_else(crate::motion::now_ms)
    }
}

/// Puts the list at scroll `y` (down is positive): the one place that knows `content-y` is its negative.
fn put(ui: &SettingsWindow, y: f32) {
    ui.set_ledger_viewport_y(-y);
}

/// Runs `f` on the ctl behind `w`, if it is still alive.
fn with(w: &Weak<LedgerCtl>, f: impl FnOnce(&LedgerCtl)) {
    if let Some(l) = w.upgrade() {
        f(&l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::config::SettingsCfg;
    use crate::settings::registry::{self, Zone};
    use crate::settings::rows::rows;
    use crate::settings::rows::tests::{el, win};
    use crate::settings::SettingsStore;
    use crate::SettingsWindow;
    #[cfg(target_os = "macos")]
    use i_slint_backend_testing::ElementHandle;
    use slint::ComponentHandle;
    use std::rc::Rc;
    use tempfile::TempDir;

    /// Task 6's window plus a `LedgerCtl` showing every row, on a fixed clock, back at 860 × 600.
    fn ledger_win() -> (TempDir, SettingsStore, SettingsWindow, Rc<LedgerCtl>) {
        let (d, st, w, _log, lc) = win();
        lc.set_clock(Some(0.0));
        w.window().set_size(slint::LogicalSize::new(860.0, 600.0));
        (d, st, w, lc)
    }

    #[test]
    fn layout_stacks_sections_with_headers_and_gaps() {
        let l = layout(&[(0, 44.0), (0, 60.0), (1, 44.0)], 100.0);
        assert_eq!(l.row_y, [52.0, 96.0, 226.0]);
        assert_eq!((l.sections[0].y, l.sections[0].h, l.sections[1].y, l.sections[1].h), (0.0, 156.0, 174.0, 96.0));
        let about = &l.sections[2];
        assert_eq!((l.sections.len(), about.group, about.y, about.h), (3, about_group(), 288.0, HEADER_H + 100.0), "About, a gap below the last");
        assert_eq!(registry::groups()[about_group()].group, registry::Group::About);
        assert_eq!((l.about_y, l.content_h), (288.0, 288.0 + HEADER_H + 100.0), "About ends the content");
        let empty = layout(&[], 100.0);
        assert_eq!((empty.sections.len(), empty.about_y, empty.content_h), (1, 0.0, HEADER_H + 100.0));
    }

    #[test]
    fn targets_clamp_to_the_scroll_range() {
        let l = layout(&[(0, 44.0), (0, 60.0), (1, 44.0)], 100.0);
        // The sections end at 270, About after them.
        assert_eq!(section_target(&l, 1, 200.0 + SECTION_GAP + HEADER_H + 100.0), 70.0);
        assert_eq!(section_target(&l, 1, 1000.0), 0.0);
        assert_eq!(row_target(&l, 1, 100.0), 36.0);
        assert_eq!(row_target(&l, 0, 100.0), 0.0);
    }

    #[test]
    fn the_jump_overshoots_a_little_and_lands_exactly() {
        let (mut j, s) = (Jump::default(), SettingsCfg::default().jump());
        j.start(0.0, 300.0);
        let (mut peak, mut last, mut ticks) = (0.0f64, 0.0, 0);
        while let Some(x) = j.tick(8.0, s) {
            peak = peak.max(x);
            last = x;
            ticks += 1;
            assert!(ticks < 150, "settles within 1.2 s");
        }
        assert!(peak > 300.0 && peak < 320.0, "springy, not bouncy: {peak}");
        assert_eq!(last, 300.0);
        assert!(!j.active());
    }

    #[test]
    fn rust_and_slint_agree_on_the_layout() {
        let (_d, _st, w, lc) = ledger_win();
        // The General section fills the 600 px window's first screen, so Capture's header is looked up after a small
        // scroll (General's, pinned, has not moved).
        let g = el(&w, "General section").unwrap().absolute_position().y;
        lc.scroll_to(100.0);
        let c = el(&w, "Capture section").unwrap().absolute_position().y;
        assert_eq!(c - g, lc.layout().sections[1].y - 100.0);
        lc.scroll_to(w.get_content_h() - w.get_ledger_view_h());
        let e = el(&w, "Reveal").unwrap(); // the bottom row's control, looked up once it is scrolled into the clip
        let bottom = e.absolute_position().y + e.size().height;
        assert!(bottom <= w.window().size().to_logical(1.0).height, "the last row is reachable: {bottom}");
    }

    #[test]
    fn a_section_header_sticks_until_the_next_one_pushes_it() {
        let (_d, _st, w, lc) = ledger_win();
        let l = lc.layout();
        let top = el(&w, "General section").unwrap().absolute_position().y;
        lc.scroll_to(l.sections[1].y + 30.0);
        assert!((el(&w, "Capture section").unwrap().absolute_position().y - top).abs() < 0.5);
        lc.scroll_to(l.sections[1].y - 60.0); // General's header is pushed up 10 px by Capture's
        assert!(el(&w, "General section").unwrap().absolute_position().y < top);
    }

    #[test]
    fn an_index_click_springs_to_the_section_and_reduce_motion_jumps() {
        let (_d, _st, w, lc) = ledger_win();
        let want = section_target(&lc.layout(), 2, w.get_ledger_view_h());
        el(&w, "Jump to Appearance").unwrap().invoke_accessible_default_action();
        assert!(w.get_ledger_scroll() < want, "still on its way");
        for t in 1..=200 {
            lc.set_clock(Some(t as f64 * 8.0));
            lc.frame();
        }
        assert_eq!(w.get_ledger_scroll(), want);
        lc.set_reduce(true);
        el(&w, "Jump to General").unwrap().invoke_accessible_default_action();
        assert_eq!(w.get_ledger_scroll(), 0.0);
    }

    #[test]
    fn a_user_scroll_cancels_a_jump() {
        let (_d, _st, w, lc) = ledger_win();
        lc.jump_to_section(4);
        w.invoke_user_scrolled();
        let at = w.get_ledger_scroll();
        lc.set_clock(Some(500.0));
        lc.frame();
        assert_eq!(w.get_ledger_scroll(), at);
    }

    /// The Flickable's `content-y` is two-way bound to `ledger-viewport-y`: a wheel scroll moves the list, keeps
    /// `ledger-scroll` on it, cancels a running jump, and Rust can still move the list afterwards.
    #[test]
    fn a_wheel_scroll_keeps_the_list_bound_and_cancels_a_jump() {
        use slint::platform::WindowEvent;
        let (_d, _st, w, lc) = ledger_win();
        lc.scroll_to(300.0);
        let probe = |w: &SettingsWindow| el(w, "Capture as the panel opens").unwrap().absolute_position().y;
        let at = probe(&w);
        lc.jump_to_section(4);
        let position = slint::LogicalPosition::new(400.0, 300.0);
        w.window().dispatch_event(WindowEvent::PointerMoved { position });
        w.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -100.0 });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1000));
        let s = w.get_ledger_scroll();
        assert!(s > 300.0, "the wheel scrolled the list: {s}");
        assert!((probe(&w) - (at - (s - 300.0))).abs() < 0.5, "ledger-scroll tracks the list");
        lc.set_clock(Some(500.0));
        lc.frame();
        assert_eq!(w.get_ledger_scroll(), s, "the wheel canceled the jump");
        lc.scroll_to(220.0);
        assert!((probe(&w) - (at + 80.0)).abs() < 0.5, "Rust still moves the list after a user scroll");
        assert_eq!(w.get_ledger_scroll(), 220.0);
    }

    #[test]
    fn the_preview_outlines_every_zone_a_row_can_name() {
        let (_d, _st, w, _lc) = ledger_win();
        for d in registry::visible().filter(|d| d.zone != Zone::None) {
            w.set_pin_zone(d.zone as i32);
            assert_eq!(w.get_preview_zone(), d.zone as i32);
            assert!(el(&w, &format!("Affects: {}", d.zone.name())).is_some(), "{}", d.id);
        }
        w.set_pin_zone(0);
        assert!(el(&w, "Affects: the card").is_none());
    }

    #[test]
    fn hovering_a_row_previews_its_zone() {
        use slint::platform::WindowEvent;
        let (_d, st, w, lc) = ledger_win();
        let i = rows(&st, None, None).iter().position(|r| r.id == "color.tag").unwrap();
        lc.scroll_to(lc.layout().row_y[i] - 100.0);
        let tag = el(&w, "Draft pill color").unwrap();
        let p = tag.absolute_position();
        // A real mouse sends a stream of moves; the first one into a new item only sets up hover.
        let position = slint::LogicalPosition::new(p.x - 200.0, p.y + 4.0);
        w.window().dispatch_event(WindowEvent::PointerMoved { position });
        w.window().dispatch_event(WindowEvent::PointerMoved { position });
        assert_eq!(w.get_preview_zone(), Zone::Tag as i32);
    }

    /// Clicking an index item marks it, even when the jump is clamped short of its section; a user scroll hands the
    /// mark back to the section holding the viewport top.
    #[test]
    fn the_index_marks_the_section_at_the_top_or_the_one_jumped_to() {
        let (_d, _st, w, lc) = ledger_win();
        let marked = |w: &SettingsWindow, t: &str| {
            el(w, &format!("Jump to {t}")).unwrap().accessible_checked() == Some(true)
        };
        assert!(marked(&w, "General") && !marked(&w, "Capture"));
        lc.set_reduce(true);
        el(&w, "Jump to Advanced").unwrap().invoke_accessible_default_action();
        assert!(marked(&w, "Advanced") && !marked(&w, "General"));
        w.invoke_user_scrolled();
        lc.scroll_to(lc.layout().sections[1].y + 1.0);
        assert!(marked(&w, "Capture") && !marked(&w, "Advanced"));
    }

    /// A row whose content shrinks (a color editor closing) never leaves the list scrolled past its end.
    #[test]
    fn a_shorter_ledger_pulls_the_scroll_back_into_range() {
        let (_d, st, w, lc) = ledger_win();
        lc.show(rows(&st, Some("color.accent"), None));
        lc.scroll_to(w.get_content_h() - w.get_ledger_view_h());
        lc.show(rows(&st, None, None));
        assert_eq!(w.get_ledger_scroll(), w.get_content_h() - w.get_ledger_view_h());
        assert_eq!(w.get_pin_zone(), 0);
        lc.show(rows(&st, Some("color.accent"), None));
        assert_eq!(w.get_pin_zone(), Zone::SelectedRow as i32, "the expanded row's zone is pinned");
    }

    /// Each help wraps to the line count `help_lines` gives its row (never more than two) and is never elided.
    #[cfg(target_os = "macos")]
    fn helps_fit(rs: &[crate::SettingRow], eds: &[ElementHandle]) {
        let helps: Vec<(&crate::SettingRow, ElementHandle)> = rs
            .iter()
            .zip(eds)
            .filter_map(|(r, e)| e.query_descendants().match_id("SettingEditor::help").find_first().map(|h| (r, h)))
            .collect();
        assert_eq!(helps.len(), registry::visible().filter(|d| !d.help.is_empty()).count(), "every help is shown");
        let line = helps.iter().map(|(_, h)| h.size().height).fold(f32::MAX, f32::min);
        for (r, h) in &helps {
            let lines = (h.size().height / line).round();
            let d = registry::def(&r.id).unwrap();
            assert!(lines <= 2.0, "{}: its help needs {lines} lines", r.id);
            assert_eq!(lines as usize, help_lines(d), "{}: help {:?} is {lines} lines", r.id, d.help);
        }
    }

    /// Every row fits its slot: `row_h` is the editor's laid-out height plus at most `ROW_SLACK`, and nothing in it is
    /// wider than the Ledger gives it, for every kind and state (help, an overridden color's Revert, an open color
    /// editor, a shortcut's widest glyphs with its Revert or Clear, a shortcut being recorded, a long notes folder with
    /// its relaunch line, a warning on any row).
    // macOS only: `help_lines` counts each help's lines as macOS's system font wraps it.
    #[cfg(target_os = "macos")]
    #[test]
    fn every_row_fits_its_slot() {
        use crate::SettingKind;
        let (_d, st, w, lc) = ledger_win();
        w.window().set_size(slint::LogicalSize::new(860.0, 4400.0)); // every row inside the clip
        let states = [(false, false, false), (true, false, false), (false, true, true), (true, true, true)];
        for (expanded, warn, overridden) in states {
            let mut rs = rows(&st, None, None);
            for r in rs.iter_mut() {
                if r.kind == SettingKind::Color {
                    r.expanded = expanded;
                    r.overridden = overridden;
                    if expanded {
                        // An open row carries its swatches (only the open row is given them).
                        let open = rows(&st, Some(r.id.as_str()), None);
                        r.swatches = open.into_iter().find(|o| o.id == r.id).unwrap().swatches;
                    }
                }
                if r.kind == SettingKind::Hotkey {
                    r.recording = expanded;
                }
                if r.kind == SettingKind::Hotkey && overridden {
                    r.overridden = true;
                    r.display = "⌃⌥⇧⌘⇟".into();
                    if r.can_clear {
                        r.value = "CmdOrCtrl+Ctrl+Alt+Shift+PageDown".into();
                    }
                }
                if r.kind == SettingKind::Folder && overridden {
                    r.relaunch = true;
                    r.display = "~/Library/Mobile Documents/com~apple~CloudDocs/Notes".into();
                }
                // A color row's note is "Adjusted for readability"; every other kind keeps a warning.
                if warn && r.kind == SettingKind::Color {
                    r.adjusted = true;
                    r.warn = "".into();
                } else if warn {
                    r.warn = match r.kind {
                        SettingKind::Folder => "~/Library/Mobile Documents/com~apple~CloudDocs/Notes isn't available; using ~/Notrino until it's back",
                        _ => "Low contrast: text on a match 1.2:1 (needs 4.5)",
                    }
                    .into();
                }
            }
            lc.show(rs);
            let rs: Vec<_> = slint::Model::iter(&w.get_rows()).collect();
            let eds: Vec<_> = ElementHandle::find_by_element_id(&w, "SettingsWindow::editor").collect();
            assert_eq!(eds.len(), rs.len());
            if !expanded && !warn {
                helps_fit(&rs, &eds);
            }
            // The folder's note is longer than its row: one line, elided, and spoken in full (a `Text`'s label is its
            // whole text).
            let warn_line = |e: &ElementHandle, r: &crate::SettingRow| {
                let full = format!("⚠ {}", r.warn);
                e.query_descendants().find_all().into_iter().find(|p| p.accessible_label().as_deref() == Some(full.as_str()))
            };
            if warn {
                let i = rs.iter().position(|r| r.kind == SettingKind::Folder).unwrap();
                let j = rs.iter().position(|r| r.kind == SettingKind::Toggle).unwrap();
                let folder = warn_line(&eds[i], &rs[i]).expect("the folder's note carries its full text");
                let short = warn_line(&eds[j], &rs[j]).expect("a short warning carries its text");
                assert_eq!(folder.size().height, short.size().height, "the folder's note is one line");
                let k = rs.iter().position(|r| r.kind == SettingKind::Color).unwrap();
                let parts = eds[k].query_descendants().find_all();
                let note = parts.iter().find(|p| p.accessible_label().as_deref() == Some("Adjusted for readability"));
                let note = note.expect("an adjusted color row says so");
                assert_eq!(note.size().height, short.size().height, "the adjusted note is one line, as a warning is");
            }
            for (r, e) in rs.iter().zip(&eds) {
                let natural = e.size().height;
                let (left, right) = (e.absolute_position().x, e.absolute_position().x + e.size().width);
                let state = format!("{} (expanded {expanded}, warn {warn})", r.id);
                assert!(r.h >= natural && r.h - natural <= ROW_SLACK, "{state}: h {} for {natural}", r.h);
                for part in e.query_descendants().find_all() {
                    let (x, wd) = (part.absolute_position().x, part.size().width);
                    let what = part.accessible_label().unwrap_or_default();
                    let inside = x >= left - 0.5 && x + wd <= right + 0.5;
                    assert!(inside, "{state}: {what:?} spans {x}..{} in {left}..{right}", x + wd);
                }
            }
        }
    }

    /// A pinned header covers the row under it: a click there changes nothing and hovering it previews nothing, while
    /// the wheel still scrolls the list.
    #[test]
    fn a_pinned_header_takes_the_pointer_from_the_row_under_it() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let (_d, _st, w, lc) = ledger_win();
        let changed = Rc::new(std::cell::Cell::new(0));
        let c = changed.clone();
        w.on_setting_changed(move |_, _| c.set(c.get() + 1));
        // Capture's rows in view first (the 600 px window ends above them), then the toggle's center in the list's terms.
        lc.scroll_to(lc.layout().sections[1].y);
        let toggle = el(&w, "Capture as the panel opens").unwrap();
        let center = w.get_ledger_scroll() + toggle.absolute_position().y + toggle.size().height / 2.0;
        // The list's top is the window's; Capture's header pins over its first 52 px.
        lc.scroll_to(center - HEADER_H / 2.0);
        let (s1, at) = (lc.layout().sections[1].clone(), w.get_ledger_scroll());
        assert!(at >= s1.y && at <= s1.y + s1.h - HEADER_H, "Capture's header is pinned at {at}");
        let toggle = el(&w, "Capture as the panel opens").unwrap();
        let p = toggle.absolute_position();
        let (x, y) = (p.x + toggle.size().width / 2.0, p.y + toggle.size().height / 2.0);
        assert!((y - HEADER_H / 2.0).abs() < 1.0, "the toggle is under the pinned header: {y}");
        let position = slint::LogicalPosition::new(x, y);
        w.window().dispatch_event(WindowEvent::PointerMoved { position });
        w.window().dispatch_event(WindowEvent::PointerMoved { position });
        toggle.mock_single_click(PointerEventButton::Left);
        assert_eq!(changed.get(), 0, "the hidden toggle did not switch");
        assert_eq!(w.get_preview_zone(), 0, "the hidden row is not previewed");
        let at = w.get_ledger_scroll();
        w.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -60.0 });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1000));
        assert!(w.get_ledger_scroll() > at, "the wheel over a header still scrolls");
    }

    /// The spring's overshoot never scrolls past either end of the content.
    #[test]
    fn a_jump_never_shows_space_past_the_content() {
        let (_d, _st, w, lc) = ledger_win();
        let max = w.get_content_h() - w.get_ledger_view_h();
        lc.jump_to_section(lc.layout().sections.len() - 1); // About: its target is the end of the range
        for t in 1..=200 {
            lc.set_clock(Some(t as f64 * 8.0));
            lc.frame();
            assert!(w.get_ledger_scroll() <= max, "past the end: {} > {max}", w.get_ledger_scroll());
        }
        assert_eq!(w.get_ledger_scroll(), max);
        lc.jump_to_section(0);
        for t in 201..=400 {
            lc.set_clock(Some(t as f64 * 8.0));
            lc.frame();
            assert!(w.get_ledger_scroll() >= 0.0, "past the top: {}", w.get_ledger_scroll());
        }
        assert_eq!(w.get_ledger_scroll(), 0.0);
    }

    /// With nothing to tick it (no rendering notifier and no test clock), a jump lands at once.
    #[test]
    fn without_frames_a_jump_lands_at_once() {
        let (_d, _st, w, lc) = ledger_win();
        lc.set_clock(None); // the testing backend has no rendering notifier
        lc.jump_to_section(2);
        assert_eq!(w.get_ledger_scroll(), section_target(&lc.layout(), 2, w.get_ledger_view_h()));
    }

    /// A refresh during a jump (a row opening above its target) moves the target with the layout.
    #[test]
    fn a_refresh_during_a_jump_retargets_it() {
        let (_d, st, w, lc) = ledger_win();
        lc.jump_to_section(4);
        for t in 1..=5 {
            lc.set_clock(Some(t as f64 * 8.0));
            lc.frame();
        }
        let before = section_target(&lc.layout(), 4, w.get_ledger_view_h());
        lc.show(rows(&st, Some("color.accent"), None));
        let want = section_target(&lc.layout(), 4, w.get_ledger_view_h());
        assert!(want > before, "the open color editor moved Advanced down");
        for t in 6..=200 {
            lc.set_clock(Some(t as f64 * 8.0));
            lc.frame();
        }
        assert_eq!(w.get_ledger_scroll(), want);
    }

    /// `scroll_to` takes a scroll (down is positive), clamps it to the range and stops a running jump.
    #[test]
    fn scroll_to_clamps_and_stops_a_jump() {
        let (_d, _st, w, lc) = ledger_win();
        let max = w.get_content_h() - w.get_ledger_view_h();
        lc.scroll_to(max + 500.0);
        assert_eq!((w.get_ledger_scroll(), w.get_ledger_viewport_y()), (max, -max));
        lc.jump_to_section(0);
        lc.scroll_to(100.0);
        lc.set_clock(Some(500.0));
        lc.frame();
        assert_eq!(w.get_ledger_scroll(), 100.0);
        lc.scroll_to(-20.0);
        assert_eq!(w.get_ledger_scroll(), 0.0);
    }

    /// motion.toml's damping floor still lands a jump from across the Ledger, in about 3 s.
    #[test]
    fn an_undamped_spring_from_the_file_still_lands() {
        let s = SettingsCfg { jump_damp: 0.0, ..Default::default() }.jump();
        let mut j = Jump::default();
        j.start(0.0, 1500.0);
        let mut ticks = 0;
        while j.tick(8.0, s).is_some() {
            ticks += 1;
            assert!(ticks < 500, "lands within 4 s");
        }
    }

    /// "All settings →" (S3b-2d): a row lands just under its section's header, and the index marks that section.
    #[test]
    fn a_jump_to_a_row_puts_it_under_its_header() {
        let (_d, st, w, lc) = ledger_win();
        lc.set_reduce(true);
        lc.jump_to_row("color.tag");
        let i = rows(&st, None, None).iter().position(|r| r.id == "color.tag").unwrap();
        assert_eq!(w.get_ledger_scroll(), row_target(&lc.layout(), i, w.get_ledger_view_h()));
        assert_eq!(el(&w, "Jump to Appearance").unwrap().accessible_checked(), Some(true));
    }
}

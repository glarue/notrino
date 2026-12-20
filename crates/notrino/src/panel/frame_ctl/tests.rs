//! `FrameCtl` against a fake host: the real `Ctl` wiring, a real `PanelWindow`, a driven history clock.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::ComponentHandle;

use super::*;
use crate::app::key_tests::{chord, typed, wired};
use crate::app::{Ctl, DragHooks};
use crate::motion::scroll::{Phase, ScrollEv};
use crate::service;

const WORK: Rect = Rect { x: 0, y: 25, w: 1920, h: 1055 };

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The size lands inside `resize`, then `after` runs.
    Immediate,
    /// Queued until `flush()`.
    Deferred,
    /// Queued; `flush()` runs `after` with the old size still in Slint (`Resized` came late).
    Stale,
}

type Queued = VecDeque<(Rect, Box<dyn FnOnce()>)>;

struct FakeOps {
    ui: slint::Weak<PanelWindow>,
    mode: Cell<Mode>,
    frame: Cell<Rect>,
    log: RefCell<Vec<&'static str>>,
    resizes: RefCell<Vec<Rect>>,
    /// `(drawer-h, base-granted)` at the moment of each `resize`.
    at_resize: RefCell<Vec<(f32, f32)>>,
    /// The search region's (animated) height at the moment of each `resize`.
    regions: RefCell<Vec<f32>>,
    /// `base-shown` at the moment of each `resize` (below 0: the card follows its content, no glide).
    bases: RefCell<Vec<f32>>,
    queue: RefCell<Queued>,
    shadows: Cell<usize>,
    outs: Cell<usize>,
    /// `begin_drag` calls (each starts a drag).
    drags: Cell<usize>,
    /// `adopt_frame` calls.
    adopts: Cell<usize>,
}

impl FakeOps {
    fn report(&self, frame: Rect, after: Box<dyn FnOnce()>, stale: bool) {
        self.frame.set(frame);
        if !stale {
            set_size(&self.ui.upgrade().unwrap(), frame);
        }
        self.log.borrow_mut().push("size_reported");
        after();
        self.log.borrow_mut().push("after");
    }

    fn flush(&self) {
        let stale = self.mode.get() == Mode::Stale;
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some((frame, after)) = next else { break };
            self.report(frame, after, stale);
        }
    }
}

impl WindowOps for FakeOps {
    fn frame(&self) -> Rect {
        self.frame.get()
    }
    fn resize(&self, frame: Rect, after: Box<dyn FnOnce()>) {
        let ui = self.ui.upgrade().unwrap();
        self.log.borrow_mut().push("resize");
        self.resizes.borrow_mut().push(frame);
        self.at_resize.borrow_mut().push((ui.get_drawer_h(), ui.get_base_granted()));
        self.regions.borrow_mut().push(ui.get_search_region_h());
        self.bases.borrow_mut().push(ui.get_base_shown());
        match self.mode.get() {
            Mode::Immediate => self.report(frame, after, false),
            Mode::Deferred | Mode::Stale => self.queue.borrow_mut().push_back((frame, after)),
        }
    }
    fn begin_drag(&self) -> bool {
        self.drags.set(self.drags.get() + 1);
        true
    }
    fn adopt_frame(&self) {
        self.adopts.set(self.adopts.get() + 1);
    }
    fn invalidate_shadow(&self) {
        self.shadows.set(self.shadows.get() + 1);
    }
    fn work_area(&self, _: Rect) -> Option<Rect> {
        Some(WORK)
    }
    fn conceal(&self) {
        self.log.borrow_mut().push("conceal");
    }
    fn order_out(&self) {
        self.log.borrow_mut().push("order_out");
        self.outs.set(self.outs.get() + 1);
    }
}

fn set_size(ui: &PanelWindow, r: Rect) {
    ui.window().set_size(slint::LogicalSize::new(r.w as f32, r.h as f32));
}

struct Rig {
    _d: tempfile::TempDir,
    ui: PanelWindow,
    ctl: Rc<Ctl>,
    /// The app's `FrameCtl`, or one built from a test config.
    frame: Rc<FrameCtl>,
    ops: Rc<FakeOps>,
    t: Cell<f64>,
}

/// `Ctl` wired as in the app, with 30 notes, the fake host attached and the card placed at `rest`.
fn rig(mode: Mode, rest: impl FnOnce(&PanelWindow) -> Rect) -> Rig {
    rig_with(mode, rest, None)
}

/// As `rig`, with `notes` notes in the history (a short list, or none).
fn rig_notes(mode: Mode, rest: impl FnOnce(&PanelWindow) -> Rect, notes: i64) -> Rig {
    rig_full(mode, rest, None, notes)
}

/// As `rig`, with a `FrameCtl` built from `cfg` in place of the app's.
fn rig_with(mode: Mode, rest: impl FnOnce(&PanelWindow) -> Rect, cfg: Option<MotionConfig>) -> Rig {
    rig_full(mode, rest, cfg, 30)
}

fn rig_full(mode: Mode, rest: impl FnOnce(&PanelWindow) -> Rect, cfg: Option<MotionConfig>, notes: i64) -> Rig {
    let (d, ui, ctl) = wired();
    let frame = match cfg {
        None => ctl.frame.clone(),
        Some(cfg) => {
            // Rewired as `Ctl::connect` does for its own; the history holds the live config, as in the app.
            ctl.history.set_config(&cfg);
            let frame = FrameCtl::new(ui.as_weak(), &cfg, ctl.history.clone());
            let f = frame.clone();
            ctl.history.set_active_changed(move |a| f.drawer_active(a));
            let f = frame.clone();
            ui.on_base_want_changed(move |w| f.on_base_want(w as f64));
            let f = frame.clone();
            ui.on_search_want_changed(move |w| f.on_search_want(w as f64));
            let f = frame.clone();
            ui.on_search_target_changed(move |_| f.wake_results());
            ctl.nav.set_frame(frame.clone());
            frame
        }
    };
    let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(40);
    for i in 0..notes {
        let r = service::save_logic(&ctl.st, &format!("note {i}"), None, false, &[], base + chrono::Duration::seconds(i)).unwrap();
        service::index_saved(&ctl.st, &r.rel);
    }
    let rest = rest(&ui);
    let ops = Rc::new(FakeOps {
        ui: ui.as_weak(),
        mode: Cell::new(mode),
        frame: Cell::new(rest),
        log: RefCell::default(),
        resizes: RefCell::default(),
        at_resize: RefCell::default(),
        regions: RefCell::default(),
        bases: RefCell::default(),
        queue: RefCell::default(),
        shadows: Cell::new(0),
        outs: Cell::new(0),
        drags: Cell::new(0),
        adopts: Cell::new(0),
    });
    set_size(&ui, rest);
    frame.attach(ops.clone());
    ctl.history.set_reduce_motion(false);
    ctl.history.on_show();
    let r = Rig { _d: d, ui, ctl, frame, ops, t: Cell::new(1000.0) };
    r.ctl.history.set_clock(Some(r.t.get()));
    r.frame.placed(rest, WORK);
    r
}

/// As `rig`, with `results_ceiling = "flip"` (the side picked once at ⌘F; the default is "flip-live").
fn rig_flip(mode: Mode, rest: impl FnOnce(&PanelWindow) -> Rect) -> Rig {
    let cfg = MotionConfig { views: crate::motion::config::ViewsCfg { results_ceiling: "flip".into(), ..Default::default() }, ..Default::default() };
    rig_with(mode, rest, Some(cfg))
}

/// A rest card at `y` with the UI's natural compact height (`placement::COMPACT_H`).
fn natural(y: i32) -> impl FnOnce(&PanelWindow) -> Rect {
    move |ui| Rect { x: 640, y, w: 640, h: ui.get_base_want().ceil() as i32 }
}

fn at(y: i32, h: i32) -> impl FnOnce(&PanelWindow) -> Rect {
    move |_| Rect { x: 640, y, w: 640, h }
}

impl Rig {
    /// One frame as the app runs it: timers and change handlers, `before_render`, the history tick, `after_render`.
    fn frame(&self) {
        self.t.set(self.t.get() + 8.0);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(8));
        self.frame.before_render();
        self.ctl.history.set_clock(Some(self.t.get()));
        self.ctl.history.tick_at(self.t.get());
        self.frame.after_render();
    }

    fn run(&self, ms: f64) {
        let end = self.t.get() + ms;
        while self.t.get() < end {
            self.frame();
        }
    }

    fn alt_up(&self) {
        chord(self.ui.window(), &[Key::Alt], Key::UpArrow);
    }

    fn esc(&self) {
        chord(self.ui.window(), &[], Key::Escape);
    }

    fn window_h(&self) -> f32 {
        self.ui.window().size().to_logical(self.ui.window().scale_factor()).height
    }

    fn log(&self) -> Vec<&'static str> {
        self.ops.log.borrow().clone()
    }

    fn last_resize(&self) -> Rect {
        *self.ops.resizes.borrow().last().expect("a resize")
    }

    fn card_bottom(&self) -> f32 {
        self.ui.get_card_top() + self.ui.get_card_h()
    }

    /// Opens the drawer fully (and lets the window catch up).
    fn open_drawer(&self) {
        self.alt_up();
        self.ops.flush();
        self.run(1500.0);
        assert!(self.ctl.history.is_open());
    }

    fn close_drawer(&self) {
        self.esc();
        self.run(1500.0);
        self.ops.flush();
        self.run(16.0);
        assert!(!self.ctl.history.is_open());
    }

    fn open_note(&self) {
        let r = service::save_logic(&self.ctl.st, "a note", None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
        service::index_saved(&self.ctl.st, &r.rel);
        let n = service::recent_logic(&self.ctl.st, None, 1).unwrap().remove(0);
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        assert!(self.ctl.nav.open_note(t, n.first_line.clone(), Some(n.created.clone()), false));
    }

    /// Opens a note whose body is a picture and a long run: the note view shows a column that wants 420.
    fn open_column_note(&self) {
        let body = format!("top\n![s](n.assets/s.png)\n{}end", "line\n".repeat(60));
        let r = service::save_logic(&self.ctl.st, &body, None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
        service::index_saved(&self.ctl.st, &r.rel);
        let n = service::recent_logic(&self.ctl.st, None, 1).unwrap().remove(0);
        let dir = self.ctl.st.store.root().join(&n.rel_path).parent().unwrap().join("n.assets");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbaImage::from_pixel(40, 20, image::Rgba([90, 120, 150, 255])).save(dir.join("s.png")).unwrap();
        let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        assert!(self.ctl.nav.open_note(t, n.first_line.clone(), Some(n.created.clone()), false));
        assert!(self.ui.get_column_mode());
    }

    fn cmd_f(&self) {
        chord(self.ui.window(), &[Key::Control], "f");
    }

    /// Runs `q` at once (no debounce wait).
    fn search(&self, q: &str) {
        let s = &self.ctl.search;
        s.set_clock(Some(0.0));
        s.on_query(q.into());
        s.tick_at(100.0);
        self.run(300.0);
    }

    /// The first `n` hits for `note` (of 20), at once, and one frame (the region has not moved yet).
    fn search_rows(&self, n: usize) {
        let st = self.ctl.st.clone();
        self.ctl.search.set_searcher(move |q| service::search_logic(&st, q, 20).map(|mut v| {
            v.truncate(n);
            v
        }));
        let s = &self.ctl.search;
        s.set_clock(Some(0.0));
        s.on_query(if n.is_multiple_of(2) { "note" } else { "note " }.into()); // a new query each time
        s.tick_at(100.0);
        self.frame();
    }

    /// The results region's height once it has come to rest (frames until it sits on its target; at most 3 s).
    fn region_settled(&self) -> f32 {
        self.settle();
        self.ui.get_search_region_h()
    }

    /// Frames until the results region rests on its target and the window has caught up (at most 3 s).
    fn settle(&self) {
        let end = self.t.get() + 3000.0;
        let mut still = 0;
        let mut last = (-1.0, Rect { x: 0, y: 0, w: 0, h: 0 });
        while self.t.get() < end {
            self.frame();
            let now = (self.ui.get_search_region_h(), self.ops.frame());
            still = if now == last && now.0 == self.ui.get_search_region_target() { still + 1 } else { 0 };
            last = now;
            if still >= 3 {
                return;
            }
        }
        panic!("the results region did not come to rest: {} -> {}", last.0, self.ui.get_search_region_target());
    }

    /// Notes tagged `#tag0`..`#tag9`: `#ta` fills the popup (8 rows).
    fn seed_tags(&self) {
        let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(100);
        for i in 0..10 {
            let r = service::save_logic(&self.ctl.st, &format!("x #tag{i}"), None, false, &[], base + chrono::Duration::seconds(i)).unwrap();
            service::index_saved(&self.ctl.st, &r.rel);
        }
    }

    fn grown(&self) -> usize {
        self.ops.resizes.borrow().len()
    }

    /// Hides as the app does once the content is closed: the fake host orders out when the collapse is done.
    fn collapse(&self) {
        let ops = self.ops.clone();
        self.frame.collapse_then(move || ops.order_out());
    }
}

fn mock(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
}

/// The element's opacity once its fade has run; 0 when it is not in the tree.
fn shown(ui: &PanelWindow, label: &str) -> f32 {
    mock(200);
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().map_or(0.0, |e| e.computed_opacity())
}

fn element(ui: &PanelWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no element {label:?}"))
}

const FADE: u64 = 120;
const SEARCH_WANT: i32 = 34 + 420;

#[test]
fn drawer_activity_grows_window_before_drawer_shows() {
    let r = rig(Mode::Deferred, at(500, 228));
    r.alt_up();
    for _ in 0..10 {
        r.frame();
        assert_eq!(r.ui.get_drawer_h(), 0.0, "the drawer waits for the window");
    }
    assert_eq!(*r.ops.resizes.borrow(), [Rect { x: 640, y: 80, w: 640, h: 648 }]);
    r.ops.flush();
    r.run(1500.0);
    assert!(r.ui.get_drawer_h() > 0.0);
}

#[test]
fn drawer_closed_idle_shrinks_to_rest() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    assert_ne!(r.ops.frame(), rest, "grown while open");
    r.close_drawer();
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.window_h(), rest.h as f32);
}

#[test]
fn ceiling_push_moves_card_by_overflow() {
    let r = rig(Mode::Immediate, natural(125)); // room_above 100
    let h = r.frame.rest().h;
    r.open_drawer();
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 25, w: 640, h: h + 420 });
    assert_eq!(r.ui.get_drawer_h(), 420.0);
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), (h + 420) as f32, "the card's bottom pushed down by the overflow");
}

#[test]
fn a_new_max_list_height_regrants_the_open_drawer() {
    let r = rig(Mode::Immediate, natural(500));
    let h = r.frame.rest().h;
    r.open_drawer();
    assert_eq!(r.ops.frame().h, h + 420);
    let mut s = r.ctl.st.settings.get();
    s.max_list_h = 300;
    r.ctl.apply_settings(&s);
    r.ops.flush();
    r.run(100.0);
    assert_eq!(r.ops.frame().h, h + 300, "the drawer's room follows the setting");
    assert_eq!(r.ui.get_list_view_h(), 300.0);
}

#[test]
fn history_flip_acts_as_push() {
    let cfg = MotionConfig { edge: crate::motion::config::EdgeCfg { ceiling: "flip".into(), ..Default::default() }, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(125), Some(cfg));
    let h = r.frame.rest().h;
    r.open_drawer();
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 25, w: 640, h: h + 420 }, "pushed, not flipped below");
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn shorten_never_moves_card() {
    let cfg = MotionConfig { edge: crate::motion::config::EdgeCfg { ceiling: "shorten".into(), ..Default::default() }, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(125), Some(cfg));
    let h = r.frame.rest().h;
    r.open_drawer();
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 25, w: 640, h: h + 100 });
    assert_eq!(r.ui.get_list_view_h(), 100.0);
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.ui.get_push_limit(), 0.0);
}

#[test]
fn push_returns_to_rest_and_records_rest() {
    let r = rig(Mode::Immediate, natural(125));
    let rest = r.frame.rest();
    r.open_drawer();
    assert_eq!(r.frame.rest(), rest, "the rest is not the pushed card");
    r.close_drawer();
    assert_eq!(r.frame.rest(), rest);
    assert_eq!(r.ops.frame(), rest);
    assert_eq!(r.ui.get_card_top(), 0.0);
}

/// How far the UI shows the card pushed down: its bottom below the rest card's.
fn shown_push(r: &Rig) -> f32 {
    r.card_bottom() - r.ui.get_rest_bottom()
}

/// Opens the drawer by key, checking `check(drawer_h, list_view_h)` on every frame until it is fully open (at most 250
/// frames).
fn open_under_the_bar(r: &Rig, mut check: impl FnMut(f64, f64)) {
    r.alt_up();
    r.ops.flush();
    for _ in 0..250 {
        r.frame();
        let (d, view) = (r.ui.get_drawer_h() as f64, r.ui.get_list_view_h() as f64);
        check(d, view);
        if view > 0.0 && d == view {
            return;
        }
    }
    panic!("the drawer did not open in 250 frames: {} of {}", r.ui.get_drawer_h(), r.ui.get_list_view_h());
}

#[test]
fn the_card_eases_into_the_push_and_matches_the_twin() {
    let r = rig(Mode::Immediate, natural(125)); // room above 100, push limit 320
    let mut early = false;
    open_under_the_bar(&r, |d, view| {
        let (got, twin) = (shown_push(&r), crate::sizer::push_knee(d, d, view, 100.0, 320.0, 64.0) as f32);
        assert!((got - twin).abs() < 0.01, "drawer {d}: the card shows {got} pushed, the twin {twin}");
        assert!(r.ui.get_card_top() >= 0.0, "drawer {d}: card-top {}", r.ui.get_card_top());
        early |= got > 0.0 && d < 100.0;
    });
    assert!(early, "the card starts down before the edge reaches the bar");
    assert_eq!((r.ui.get_card_top(), shown_push(&r)), (0.0, 320.0), "at rest, where the hard clamp puts it");
}

#[test]
fn the_knee_narrows_for_a_list_that_ends_just_past_the_bar() {
    // A 116 px list under a bar 100 px above the card: the drawer ends 16 px past the bar, so the knee narrows to 32.
    let r = rig(Mode::Immediate, natural(125));
    let mut s = r.ctl.st.settings.get();
    s.max_list_h = 116;
    r.ctl.apply_settings(&s);
    r.ops.flush();
    r.run(100.0);
    let (mut narrowed, mut early) = (false, false);
    open_under_the_bar(&r, |d, view| {
        let (got, twin) = (shown_push(&r), crate::sizer::push_knee(d, d, view, 100.0, 320.0, 64.0) as f32);
        assert!((got - twin).abs() < 0.01, "drawer {d} of {view}: the card shows {got} pushed, the twin {twin}");
        narrowed |= (got - crate::sizer::push(d, 100.0, 320.0) as f32).abs() > 0.01;
        early |= got > 0.0 && d < 100.0;
    });
    assert_eq!(r.ui.get_list_view_h(), 116.0);
    assert!(narrowed && early, "the narrowed knee eased the push before the bar");
    assert_eq!((r.ui.get_card_top(), shown_push(&r)), (0.0, 16.0), "at rest, where the hard clamp puts it");
}

#[test]
fn knee_zero_is_the_hard_handoff() {
    let edge = crate::motion::config::EdgeCfg { push_knee_px: 0.0, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(125), Some(MotionConfig { edge, ..Default::default() }));
    let mut crossed = false;
    open_under_the_bar(&r, |d, _| {
        let (got, hard) = (shown_push(&r), crate::sizer::push(d, 100.0, 320.0) as f32);
        assert!((got - hard).abs() < 0.01, "drawer {d}: the card shows {got} pushed, the hard clamp {hard}");
        crossed |= d > 72.0 && d < 100.0;
    });
    assert!(crossed, "some frame fell where a 64 px knee would already push");
    assert_eq!((r.ui.get_card_top(), shown_push(&r)), (0.0, 320.0));
}

#[test]
fn base_growth_keeps_bottom_anchor() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    let before = r.ui.get_base_h();
    r.ui.set_text("line\n".repeat(40).into());
    r.run(16.0);
    let want = r.ui.get_base_want();
    assert!(want > before, "{want} > {before}");
    let grown = r.last_resize();
    assert_eq!(grown.y + grown.h, rest.y + rest.h, "same bottom");
    assert_eq!(grown.y, rest.y - (want - before) as i32, "the top moves up by the growth");
    assert_eq!(r.ui.get_base_h(), before, "the card waits for the window");
    r.ops.flush();
    assert_eq!(r.ui.get_base_h(), want);
    assert_eq!(r.frame.rest(), grown);
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn base_growth_near_the_work_top_shifts_the_rest_down_and_back() {
    let r = rig(Mode::Immediate, natural(60)); // 35 px of room above
    let rest = r.frame.rest();
    r.ui.set_text("line\n".repeat(40).into());
    r.run(16.0);
    let grown = r.frame.rest();
    assert_eq!(grown.y, WORK.y, "the top stays inside the work area");
    assert!(grown.y + grown.h > rest.y + rest.h, "the rest shifted down");
    r.ui.set_text("".into());
    r.run(16.0);
    assert_eq!(r.frame.rest(), rest, "and returns to its anchor");
}

#[test]
fn grow_resizes_before_any_content_flip() {
    let r = rig(Mode::Deferred, natural(500));
    let base = r.ui.get_base_h();
    let fits = |r: &Rig| r.card_bottom() <= r.window_h() + 0.01 && r.ui.get_card_top() >= 0.0;

    // The drawer.
    r.alt_up();
    r.run(80.0);
    assert_eq!(r.log(), ["resize"]);
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    assert_eq!(r.ui.get_base_h(), base);
    assert!(fits(&r));
    r.ops.flush();
    assert_eq!(r.log(), ["resize", "size_reported", "after"]);
    r.run(1500.0);
    assert!(r.ui.get_drawer_h() > 0.0, "the drawer shows once the window grew");
    assert!(fits(&r));
    r.close_drawer();
    r.ops.log.borrow_mut().clear();

    // A note: its mode bar grows the rest card.
    r.open_note();
    r.run(80.0);
    assert!(r.ui.get_base_want() > base);
    assert_eq!(r.log(), ["resize"]);
    assert_eq!(r.ui.get_base_h(), base, "the editor gives the bar its room until the window grows");
    assert!(fits(&r));
    r.ops.flush();
    assert_eq!(r.log(), ["resize", "size_reported", "after"]);
    assert_eq!(r.ui.get_base_h(), base, "a note's height glides in, from where the card was");
    assert!(fits(&r));
    // Once the window has it, the card glides up to the note's height, never past what fits.
    let mut last = base;
    for _ in 0..200 {
        r.frame();
        let h = r.ui.get_base_h();
        assert!(h >= last, "one way: {last} -> {h}");
        assert!(fits(&r));
        last = h;
        if r.ui.get_base_shown() < 0.0 {
            break;
        }
    }
    assert!(last > base, "it moved");
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
    r.ops.log.borrow_mut().clear();

    // Typing until a line no longer fits the editor's minimum: at once, no glide.
    let shown = r.ui.get_base_h();
    for _ in 0..20 {
        typed(r.ui.window(), "line\n");
        r.run(16.0);
        if !r.log().is_empty() {
            break;
        }
    }
    assert!(r.ui.get_base_want() > shown);
    assert_eq!(r.log(), ["resize"]);
    assert_eq!(r.ui.get_base_h(), shown);
    assert!(fits(&r));
    r.ops.flush();
    assert_eq!(r.log(), ["resize", "size_reported", "after"]);
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
    assert!(fits(&r));
}

#[test]
fn shrink_closes_content_before_resize() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    r.close_drawer();
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.ops.at_resize.borrow().last().unwrap().0, 0.0, "the drawer was shut when the window shrank");

    r.ui.set_text("line\n".repeat(40).into());
    r.run(16.0);
    assert!(r.ui.get_base_h() > rest.h as f32);
    r.ui.set_text("".into());
    r.run(16.0);
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.ops.at_resize.borrow().last().unwrap().1, r.ui.get_base_want(), "base-granted lowered before the resize");
}

#[test]
fn after_waits_for_size_report() {
    let r = rig(Mode::Stale, natural(500));
    r.alt_up();
    r.run(16.0);
    let grown = r.last_resize();
    r.ops.flush();
    assert_eq!(r.log(), ["resize", "size_reported", "after"]);
    r.run(200.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "Slint still has the old size");
    set_size(&r.ui, grown);
    r.frame.before_render();
    r.run(1500.0);
    assert!(r.ui.get_drawer_h() > 0.0);
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn card_top_never_negative_while_ungranted() {
    let r = rig(Mode::Deferred, natural(500));
    let ev = |dy, phase| ScrollEv { t: r.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false };
    r.ctl.history.on_scroll(ev(2.0, Phase::Began));
    for _ in 0..30 {
        r.frame();
        r.ctl.history.on_scroll(ev(6.0, Phase::Changed));
        assert!(r.ui.get_card_top() >= 0.0, "card-top {}", r.ui.get_card_top());
        assert!(r.card_bottom() <= r.window_h() + 0.01);
    }
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    assert_eq!(r.log(), ["resize"], "the pull claimed the room");
    r.ops.flush();
    for _ in 0..30 {
        r.frame();
        r.ctl.history.on_scroll(ev(6.0, Phase::Changed));
        assert!(r.ui.get_card_top() >= 0.0, "card-top {}", r.ui.get_card_top());
    }
    assert!(r.ui.get_drawer_h() > 0.0);
}

#[test]
fn shadow_invalidated_only_when_grown_card_moves() {
    let r = rig(Mode::Immediate, natural(500));
    r.run(100.0);
    assert_eq!(r.ops.shadows.get(), 0, "at rest");
    r.alt_up();
    let mut moved_frames = 0;
    let mut last = r.ui.get_drawer_h();
    for _ in 0..60 {
        let before = r.ops.shadows.get();
        r.frame();
        let h = r.ui.get_drawer_h();
        if h != last {
            moved_frames += 1;
            assert!(r.ops.shadows.get() > before, "drawer-h {last} -> {h}");
        }
        last = h;
    }
    assert!(moved_frames > 5, "{moved_frames}");
    r.run(1500.0);
    let settled = r.ops.shadows.get();
    r.run(200.0);
    assert_eq!(r.ops.shadows.get(), settled, "nothing moves once open");
}

#[test]
fn headroom_action_table() {
    use HeadroomAction::*;
    for (menu, drawer, search) in [(false, false, false), (true, true, true)] {
        assert_eq!(headroom_action(true, menu, drawer, search, false), ClosePopup);
    }
    assert_eq!(headroom_action(false, true, true, true, false), CloseMenu);
    assert_eq!(headroom_action(false, false, true, false, false), CloseDrawer);
    assert_eq!(headroom_action(false, false, true, true, false), CloseDrawer);
    assert_eq!(headroom_action(false, false, false, true, false), Back);
    assert_eq!(headroom_action(false, false, false, false, false), Nothing);
    for bits in 0..16u8 {
        let b = |i: u8| bits & (1 << i) != 0;
        assert_eq!(headroom_action(b(0), b(1), b(2), b(3), true), Hide);
    }
}

#[test]
fn headroom_click_reaches_rust_only_outside_the_card() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = crate::app::key_tests::panel();
    let clicks = Rc::new(Cell::new(0));
    let c = clicks.clone();
    ui.on_headroom_clicked(move || c.set(c.get() + 1));
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(640.0, 640.0));
    let press = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    };
    let card_top = 640.0 - ui.get_card_h();
    assert_eq!(ui.get_card_top(), card_top);
    press(300.0, 100.0);
    assert_eq!(clicks.get(), 1, "the headroom");
    press(300.0, card_top + 40.0); // the editor
    press(300.0, card_top + 3.0); // the padding ring
    assert_eq!(clicks.get(), 1, "never from inside the card");
}

#[test]
fn the_top_band_and_the_mark_still_drag_the_panel() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = crate::app::key_tests::panel();
    let drags = Rc::new(Cell::new(0));
    let d = drags.clone();
    ui.on_drag_start(move || d.set(d.get() + 1));
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(640.0, 640.0));
    let card_top = 640.0 - ui.get_card_h();
    let press = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    };
    press(300.0, card_top + 3.0); // the top ring, as before
    assert_eq!(drags.get(), 1, "the ring drags");
    press(620.0, card_top + 20.0); // the new band's lower rows, where the mark sits at the right
    assert_eq!(drags.get(), 2, "the mark's band drags");
}

#[test]
fn headroom_click_closes_the_drawer_and_backs_out_of_search() {
    let r = rig(Mode::Immediate, natural(500));
    // Normal, as on the Mac: under Hide on click-away (Windows' default) a headroom click hides instead.
    let mut s = r.ctl.st.settings.get();
    s.window_behavior = notrino_core::WindowBehavior::Normal;
    r.ctl.apply_settings(&s);
    r.open_drawer();
    r.ui.invoke_headroom_clicked();
    r.run(1500.0);
    assert!(!r.ctl.history.is_open());
    chord(r.ui.window(), &[Key::Control], "f");
    assert_eq!(r.ui.get_view(), 2);
    r.ui.invoke_headroom_clicked();
    assert_eq!(r.ui.get_view(), 0, "Back");
}

#[test]
fn unattached_keeps_mode_p() {
    let (_d, ui, ctl) = wired();
    let card = Rect { x: 0, y: 500, w: 640, h: 228 };
    ctl.frame.placed(card, WORK);
    ctl.frame.drawer_active(true);
    ctl.frame.on_base_want(400.0);
    ctl.frame.headroom_clicked();
    ctl.frame.before_render();
    ctl.frame.after_render();
    ctl.frame.popup_overhang(50.0, 20.0);
    assert!(ui.get_popup_granted(), "popups are not gated");
    let ran = Rc::new(Cell::new(0));
    let r = ran.clone();
    ctl.frame.open_search(move || r.set(r.get() + 1));
    let r = ran.clone();
    ctl.frame.grow_for_menu(200.0, move || r.set(r.get() + 1));
    assert_eq!(ran.get(), 2, "search and the spelling menu open at once");
    ctl.frame.search_closed();
    ctl.frame.menu_closed();
    assert_eq!(ctl.frame.rest(), Rect { x: 0, y: 0, w: 0, h: 0 });
    let mode_p = |ui: &PanelWindow| ui.get_card_top() == ui.window().size().height as f32 - ui.get_card_h();
    assert!(mode_p(&ui), "card-top {} card-h {}", ui.get_card_top(), ui.get_card_h());
    assert_eq!(ui.get_base_h(), ui.get_base_want());
    ctl.history.set_reduce_motion(true);
    ctl.history.on_show();
    ctl.history.set_clock(Some(1000.0));
    chord(ui.window(), &[Key::Alt], Key::UpArrow);
    ctl.history.tick_at(1500.0);
    assert!(ui.get_drawer_h() > 0.0, "the drawer is not gated");
    assert!(mode_p(&ui), "card-top {} card-h {}", ui.get_card_top(), ui.get_card_h());
}

// ---- search ----

const BAR: i32 = 34;
const ROW: i32 = 26;
/// An empty search: the bar, and the hint line under it in the results region (one row).
const EMPTY: i32 = BAR + ROW;

#[test]
fn search_opens_above_when_room() {
    let r = rig(Mode::Immediate, at(600, 228));
    r.cmd_f();
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 600 - EMPTY, w: 640, h: 228 + EMPTY }, "the bar and the hint: nothing typed yet");
    assert!(!r.ui.get_search_below());
    assert_eq!(r.ui.get_view(), 2);
    assert_eq!(r.ui.get_search_want_max(), SEARCH_WANT as f32);
    assert_eq!(r.ui.get_search_want_h(), EMPTY as f32);
    assert_eq!(r.ui.get_search_room(), EMPTY as f32);
    r.search("note");
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 600 - SEARCH_WANT, w: 640, h: 228 + SEARCH_WANT }, "grown with the results");
    assert_eq!(r.ui.get_search_room(), SEARCH_WANT as f32);
    r.settle();
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn empty_search_claims_the_bar_and_the_hint() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest }, "above: the bar and the hint");
    assert_eq!(r.region_settled(), ROW as f32, "the hint's row");
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
}

#[test]
fn empty_search_below_claims_the_bar_and_the_hint() {
    let r = rig_flip(Mode::Immediate, natural(125)); // room_above 100: below
    let rest = r.frame.rest();
    r.cmd_f();
    assert!(r.ui.get_search_below());
    assert_eq!(r.ops.frame(), Rect { h: rest.h + EMPTY, ..rest }, "below: the bar and the hint");
    assert_eq!(r.region_settled(), ROW as f32, "the hint's row");
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
}

/// `#` (or `-`, `"`, a space) searches nothing yet: the hint stays, and so do the region and the window.
#[test]
fn a_hint_opener_keeps_the_empty_search_room() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.settle();
    let n = r.grown();
    typed(r.ui.window(), "#");
    assert_eq!(r.ui.get_search_query(), "#");
    assert_eq!(r.ui.get_search_region_target(), ROW as f32, "the target never dips");
    assert_eq!(r.region_settled(), ROW as f32, "the hint's row");
    mock(FADE * 3);
    r.run(300.0);
    assert_eq!(r.grown(), n, "no shrink scheduled or applied");
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest });
}

#[test]
fn search_flips_below_near_ceiling() {
    let r = rig_flip(Mode::Immediate, natural(125)); // room_above 100
    let rest = r.frame.rest();
    r.cmd_f();
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 125, w: 640, h: rest.h + EMPTY });
    assert!(r.ui.get_search_below());
    assert_eq!(r.ui.get_card_top(), 0.0, "the card stays on the rest, the results grow down");
    r.search("note");
    assert_eq!(r.ops.frame(), Rect { x: 640, y: 125, w: 640, h: rest.h + SEARCH_WANT }, "grown down with the results");
    r.run(300.0);
    assert_eq!(r.ctl.search.selected_hit(), Some(0));
    use i_slint_backend_testing::{AccessibleRole, ElementQuery};
    let rows = ElementQuery::from_root(&r.ui).match_descendants().match_accessible_role(AccessibleRole::ListItem).find_all();
    let rows: Vec<_> = rows.into_iter().filter(|e| e.accessible_item_selectable() == Some(true)).collect();
    assert!(rows.len() > 1, "{} rows", rows.len());
    let best = rows.iter().find(|e| e.accessible_item_selected() == Some(true)).expect("the best hit is selected");
    let top = rows.iter().map(|e| e.absolute_position().y).fold(f32::MAX, f32::min);
    assert_eq!(best.absolute_position().y, top, "the best hit is the top row");
    let results_top = r.ui.get_card_top() + r.ui.get_base_h() + 34.0;
    assert_eq!(best.absolute_position().y, results_top, "right under the bar, which is under compose");
    assert!(element(&r.ui, "Search notes").absolute_position().y < results_top);
    assert!(r.card_bottom() <= r.window_h() + 0.01);
}

#[test]
fn results_shorten_when_neither_side_fits() {
    let r = rig(Mode::Immediate, at(225, 228));
    let work = Rect { x: 0, y: 25, w: 1920, h: 600 };
    r.frame.placed(r.frame.rest(), work);
    let (above, below) = (225 - 25, 625 - (225 + 228));
    r.cmd_f();
    assert_eq!(r.ui.get_search_room(), EMPTY as f32, "the bar and the hint");
    assert!(!r.ui.get_search_below(), "above, shortened");
    r.search("note");
    assert_eq!(r.ui.get_search_room(), above.max(below) as f32);
    assert!(!r.ui.get_search_below());
    let f = r.ops.frame();
    assert_eq!(f.y, work.y, "shortened at the work area's top");
    assert!(f.y >= work.y && f.y + f.h <= work.y + work.h, "{f:?} inside {work:?}");
    r.settle();
    assert_eq!(r.ui.get_card_top(), 0.0, "never pushed");
    assert_eq!(r.ui.get_view(), 2);
}

#[test]
fn flipped_down_key_moves_to_older() {
    let r = rig_flip(Mode::Immediate, natural(125));
    r.cmd_f();
    assert!(r.ui.get_search_below());
    r.search("note");
    assert_eq!(r.ctl.search.selected_hit(), Some(0));
    chord(r.ui.window(), &[], Key::DownArrow);
    assert_eq!(r.ctl.search.selected_hit(), Some(1));
    chord(r.ui.window(), &[], Key::UpArrow);
    assert_eq!(r.ctl.search.selected_hit(), Some(0));
}

#[test]
fn results_growth_resizes_before_rows_show() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.ops.flush();
    r.run(16.0);
    assert_eq!(r.ui.get_view(), 2);
    r.ops.log.borrow_mut().clear();
    r.search_rows(5);
    assert_eq!(r.log(), ["resize"], "the results claim their room");
    assert_eq!(r.last_resize(), Rect { y: rest.y - BAR - 5 * ROW, h: rest.h + BAR + 5 * ROW, ..rest });
    assert_eq!(r.region_settled(), ROW as f32, "the region waits for the window: still the hint's row");
    assert!(r.card_bottom() <= r.window_h() + 0.01);
    r.ops.flush();
    assert_eq!(r.region_settled(), (5 * ROW) as f32, "shown once the window grew");
    assert!(r.card_bottom() <= r.window_h() + 0.01 && r.ui.get_card_top() >= 0.0);
}

#[test]
fn results_shrink_hides_rows_before_resize() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(12);
    assert_eq!(r.region_settled(), (12 * ROW) as f32);
    let n = r.grown();
    r.search_rows(3);
    assert_eq!(r.ctl.search.selected_hit(), Some(0));
    assert_eq!(r.grown(), n, "no shrink while the region settles down");
    r.settle();
    assert_eq!(r.grown(), n + 1);
    assert_eq!(r.last_resize(), Rect { y: rest.y - BAR - 3 * ROW, h: rest.h + BAR + 3 * ROW, ..rest });
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), (3 * ROW) as f32, "the region was down when the window shrank");
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
}

#[test]
fn results_growth_cancels_a_pending_shrink() {
    let r = rig(Mode::Immediate, natural(500));
    r.cmd_f();
    r.search_rows(12);
    let (n, big) = (r.grown(), r.ops.frame());
    r.search_rows(3);
    r.search_rows(12);
    mock(FADE * 3);
    assert_eq!(r.grown(), n, "back to the claimed height: no resize");
    assert_eq!(r.ops.frame(), big);
    assert_eq!(r.region_settled(), (12 * ROW) as f32);
}

#[test]
fn results_near_ceiling_push_card_down_as_they_populate() {
    let cfg = MotionConfig { views: crate::motion::config::ViewsCfg { results_ceiling: "push".into(), ..Default::default() }, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(125), Some(cfg)); // room_above 100
    let rest = r.frame.rest();
    let rest_bottom = (rest.y + rest.h) as f32;
    let card_bottom = |r: &Rig| r.ops.frame().y as f32 + r.card_bottom(); // on screen
    r.cmd_f();
    assert!(!r.ui.get_search_below());
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest }, "the bar and the hint fit: no push");
    r.search_rows(2);
    assert_eq!(r.ops.frame(), Rect { y: rest.y - BAR - 2 * ROW, h: rest.h + BAR + 2 * ROW, ..rest }, "still fits");
    r.settle();
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(card_bottom(&r), rest_bottom, "not pushed");

    r.search_rows(10); // 34 + 260 = 294: 194 past the room above
    let f = r.ops.frame();
    assert_eq!(f.y, WORK.y, "the frame's top stays at the work area's top");
    assert_eq!(f.h, rest.h + BAR + 10 * ROW);
    let fits = |r: &Rig| r.ui.get_card_top() >= 0.0 && r.card_bottom() <= r.window_h() + 0.01;
    for _ in 0..40 {
        r.frame();
        assert!(fits(&r), "card-top {} bottom {} window {}", r.ui.get_card_top(), r.card_bottom(), r.window_h());
    }
    r.settle();
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
    assert_eq!(r.ui.get_push_limit(), (BAR + 10 * ROW - 100) as f32);
    assert_eq!(card_bottom(&r), rest_bottom + (BAR + 10 * ROW - 100) as f32, "the card moved down by the overflow");

    r.search_rows(2);
    for _ in 0..40 {
        r.frame();
        assert!(fits(&r), "card-top {} bottom {} window {}", r.ui.get_card_top(), r.card_bottom(), r.window_h());
    }
    r.settle();
    assert_eq!(r.ops.frame(), Rect { y: rest.y - BAR - 2 * ROW, h: rest.h + BAR + 2 * ROW, ..rest }, "back up");
    assert_eq!(card_bottom(&r), rest_bottom, "the card glided back to its rest");
    assert_eq!(r.ui.get_push_limit(), 0.0);
    r.esc();
    r.settle();
    assert_eq!(r.ops.frame(), rest);
    assert_eq!(r.ui.get_card_top(), 0.0);
}

/// Graham's hand test: ⌘F mid-screen, nothing typed, drag up to the menu bar; then the results push the card down.
#[test]
fn empty_search_drags_to_the_top_then_results_push() {
    let r = rig_flip(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    assert!(!r.ui.get_search_below(), "mid-screen: above");
    let f = r.ops.frame();
    r.ops.frame.set(Rect { y: WORK.y, ..f });
    r.frame.moved();
    assert_eq!(r.frame.rest(), Rect { y: WORK.y + EMPTY, ..rest }, "the window reaches the menu bar");
    let n = r.grown();
    assert_eq!(n, 1, "no resize from the drag");
    r.search_rows(10);
    let f = r.ops.frame();
    assert_eq!(f.y, WORK.y);
    assert_eq!(f.h, rest.h + BAR + 10 * ROW);
    r.settle();
    assert_eq!(f.y as f32 + r.card_bottom(), (WORK.y + BAR + rest.h + 10 * ROW) as f32, "pushed down by the overflow");
    assert_eq!(r.ui.get_push_limit(), (BAR + 10 * ROW - EMPTY) as f32, "the overflow past the room the drag left above");
}

#[test]
fn result_count_change_resizes_once_not_per_frame() {
    let r = rig(Mode::Immediate, natural(500));
    r.cmd_f();
    let n = r.grown();
    r.search_rows(2); // one row is the hint's height: no new target
    let mut heights = vec![];
    for _ in 0..30 {
        r.frame();
        heights.push(r.ui.get_search_region_h());
    }
    r.search_rows(14);
    for _ in 0..30 {
        r.frame();
        heights.push(r.ui.get_search_region_h());
    }
    heights.dedup();
    assert!(heights.len() > 6, "the region animates: {heights:?}");
    assert_eq!(r.grown(), n + 2, "one resize per target height");
    r.search_rows(14);
    r.run(300.0);
    assert_eq!(r.grown(), n + 2, "same height: no resize");
}

/// The grammar (Graham): the window grows silently first, then the region opens on the settle spring and the card
/// yields on that same motion (one height drives both); it never shows more than the window has room for.
#[test]
fn results_open_on_the_spring_and_the_card_moves_with_them() {
    let cfg = MotionConfig { views: crate::motion::config::ViewsCfg { results_ceiling: "push".into(), ..Default::default() }, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(125), Some(cfg)); // room_above 100
    let rest = r.frame.rest();
    let rest_bottom = (rest.y + rest.h) as f32;
    r.cmd_f();
    r.settle();
    r.search_rows(12);
    assert_eq!(r.ops.frame().h, rest.h + BAR + 12 * ROW, "the window asked first, at its full height");
    let (mut seen, mut frames) = (vec![], 0);
    while frames < 375 {
        r.frame();
        frames += 1;
        let h = r.ui.get_search_region_h();
        assert!(h <= r.ui.get_search_room() - BAR as f32 + 0.01, "{h} past the room {}", r.ui.get_search_room());
        assert!(h <= (12 * ROW) as f32, "no overshoot: {h}");
        assert_eq!(r.ui.get_card_h(), r.ui.get_compose_h() + BAR as f32 + h, "the card is the region plus the bar and compose");
        let pushed = (BAR as f32 + h - 100.0).max(0.0);
        let screen_bottom = r.ops.frame().y as f32 + r.card_bottom();
        assert!((screen_bottom - (rest_bottom + pushed)).abs() < 0.01, "the card yields with the region: {screen_bottom} vs {}", rest_bottom + pushed);
        seen.push(h);
        if h == (12 * ROW) as f32 {
            break;
        }
    }
    assert_eq!(*seen.last().unwrap(), (12 * ROW) as f32, "reached the target: {seen:?}");
    assert!(seen.windows(2).all(|w| w[1] >= w[0]), "it opens, it does not wobble: {seen:?}");
    assert!(seen.len() > 15, "a settle over frames, not the old 120 ms ease: {} frames", seen.len());
    let half = seen.iter().position(|&h| h >= (6 * ROW) as f32).unwrap();
    assert!(half < seen.len() / 2, "eases out: half way in {half} of {} frames", seen.len());
}

#[test]
fn window_shrink_waits_for_the_region_to_rest() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(12);
    assert_eq!(r.region_settled(), (12 * ROW) as f32);
    let n = r.grown();
    r.search_rows(3);
    r.run((FADE + 21) as f64);
    assert!(r.ui.get_search_region_h() > (3 * ROW) as f32 + 1.0, "still settling past the old fade + 20 ms");
    assert_eq!(r.grown(), n, "so the window has not shrunk");
    let mut frames = 0;
    while r.grown() == n {
        assert!(r.ui.get_search_region_h() > (3 * ROW) as f32, "the shrink follows the rest in the same frame");
        r.frame();
        frames += 1;
        assert!(frames < 400, "never shrank");
    }
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), (3 * ROW) as f32, "at rest when the window let go");
    assert_eq!(r.last_resize(), Rect { y: rest.y - BAR - 3 * ROW, h: rest.h + BAR + 3 * ROW, ..rest });
}

/// Graham tunes live: a slow spring inside the advertised ranges takes seconds, and the window still waits for it
/// (the cap follows the rules) instead of cutting the settle short.
#[test]
fn a_slow_spring_is_not_cut_short_by_the_cap() {
    let views = crate::motion::config::ViewsCfg { results_stiff: 50.0, results_damp: 60.0, ..Default::default() };
    let r = rig_with(Mode::Immediate, natural(500), Some(MotionConfig { views: views.clone(), ..Default::default() }));
    r.ctl.history.set_config(&MotionConfig { views, ..Default::default() });
    r.cmd_f();
    r.search_rows(12);
    let mut frames = 0;
    while r.ui.get_search_region_h() < (12 * ROW) as f32 {
        r.frame();
        frames += 1;
        assert!(frames < 2500, "never opened: {}", r.ui.get_search_region_h());
    }
    assert!(frames as f64 * 8.0 > 1500.0, "slow: {frames} frames");
    let n = r.grown();
    r.search_rows(3);
    let mut last = r.ui.get_search_region_h();
    let mut frames = 0;
    while r.grown() == n {
        r.frame();
        frames += 1;
        let h = r.ui.get_search_region_h();
        assert!(last - h < 10.0, "no snap mid-settle: {last} -> {h} at frame {frames}");
        last = h;
        assert!(frames < 2500, "never shrank");
    }
    assert!(frames as f64 * 8.0 > 1500.0, "it took longer than the old fixed cap: {frames} frames");
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), (3 * ROW) as f32, "at rest when the window let go");
}

/// The first frame after a wake moves (a nominal frame step, not dt = 0).
#[test]
fn the_first_frame_moves_the_region() {
    let r = rig(Mode::Immediate, natural(500));
    r.cmd_f();
    r.settle();
    r.search_rows(5);
    assert!(r.ui.get_search_region_h() > 0.0, "moved on the frame that saw the new target");
}

#[test]
fn a_region_that_never_rests_lets_the_window_go_after_the_cap() {
    let r = rig(Mode::Immediate, natural(500));
    r.cmd_f();
    r.search_rows(12);
    r.settle();
    let n = r.grown();
    r.search_rows(3);
    let cap = r.frame.rest_cap().as_millis() as u64;
    assert!(cap >= 1500, "{cap}");
    mock(cap - 10);
    assert_eq!(r.grown(), n, "no frames: still waiting on the region");
    mock(20);
    assert_eq!(r.grown(), n + 1, "the safety cap");
    assert!(r.ui.get_search_region_h() <= r.ui.get_search_region_cap(), "the lowered room clamps the region at once");
}

#[test]
fn reduce_motion_snaps_the_region() {
    let r = rig(Mode::Immediate, natural(500));
    r.ctl.history.set_reduce_motion(true);
    r.cmd_f();
    r.search_rows(12);
    r.frame();
    assert_eq!(r.ui.get_search_region_h(), (12 * ROW) as f32, "no spring");
    let n = r.grown();
    r.search_rows(3);
    r.frame();
    assert_eq!(r.ui.get_search_region_h(), (3 * ROW) as f32);
    assert_eq!(r.grown(), n + 1, "at rest at once, so the window lets go at once");
}

#[test]
fn results_settle_reloads_live() {
    let r = rig(Mode::Immediate, natural(500));
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("motion.toml");
    r.ctl.history.enable_tune(p.clone());
    std::fs::write(&p, "[views]\nresults_settle = \"ease\"\nresults_ease_ms = 80\n").unwrap();
    r.ctl.history.tune_poll();
    r.cmd_f();
    r.search_rows(10);
    r.run(40.0);
    let h = r.ui.get_search_region_h();
    assert!(h > 0.0 && h < (10 * ROW) as f32, "{h}");
    r.run(56.0);
    assert_eq!(r.ui.get_search_region_h(), (10 * ROW) as f32, "eased in its 80 ms");
}

#[test]
fn search_close_shrinks_after_fade() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.search("note");
    assert_ne!(r.ops.frame(), rest);
    let n = r.grown();
    r.esc();
    assert_eq!(r.ui.get_view(), 0);
    mock(FADE + 21);
    assert_eq!(r.grown(), n, "no frames drawn: the region has not settled closed, the window keeps its room");
    let mut frames = 0;
    while r.grown() == n {
        assert!(r.ui.get_search_region_h() > 0.0 || frames < 2, "released one frame after the region closed");
        r.frame();
        frames += 1;
        assert!(frames < 400, "never released");
    }
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), 0.0, "the region had closed when the window let go");
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.ui.get_card_top(), 0.0);
    r.run(500.0);
    mock(FADE * 3);
    assert_eq!(r.grown(), n + 1, "the cleared results add no resize");
}

#[test]
fn reopening_search_during_the_fade_keeps_the_room() {
    let r = rig(Mode::Immediate, natural(500));
    r.cmd_f();
    let n = r.grown();
    r.esc();
    mock(FADE / 2);
    r.cmd_f();
    assert_eq!(r.ui.get_view(), 2, "opens at once: the window still has the room");
    mock(FADE * 2);
    assert_eq!(r.grown(), n, "the release was cancelled");
}

#[test]
fn reopening_search_during_the_fade_keeps_the_results_room_until_it_has_faded() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(12);
    r.run(300.0);
    let (n, big) = (r.grown(), r.ops.frame());
    r.esc();
    mock(FADE / 2);
    r.cmd_f();
    assert_eq!(r.ui.get_view(), 2);
    r.run(16.0);
    assert_eq!((r.grown(), r.ops.frame()), (n, big), "the old results are still settling closed");
    r.settle();
    assert_eq!(r.grown(), n + 1);
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest }, "then the bar and the hint");
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), ROW as f32, "settled to the hint's row");
}

/// Review focus 5: ⌘F while the drawer is still settling closed. `cover` shuts the settling drawer at once, so its
/// room goes with it (content first), and the window keeps what search claims until search releases it.
#[test]
fn search_over_closing_drawer_keeps_frame_until_both_release() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    r.esc();
    r.run(24.0);
    assert!(r.ui.get_drawer_h() > 0.0, "still closing");
    r.cmd_f();
    assert_eq!(r.ui.get_view(), 2);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "covered: shut");
    assert_eq!(r.ops.at_resize.borrow().last().unwrap().0, 0.0, "the drawer was shut when the window shrank");
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest }, "the room of the bar and the hint");
    r.search_rows(20);
    assert_eq!(r.ops.frame(), Rect { y: rest.y - SEARCH_WANT, h: rest.h + SEARCH_WANT, ..rest }, "the results' room");
    r.run(1500.0);
    assert!(!r.ctl.history.is_open());
    assert_eq!(r.ops.frame(), Rect { y: rest.y - SEARCH_WANT, h: rest.h + SEARCH_WANT, ..rest }, "search keeps its room");
    r.esc();
    r.settle();
    assert_eq!(r.ops.frame(), rest);
}

#[test]
fn search_opens_once_the_window_has_grown() {
    let r = rig_flip(Mode::Deferred, natural(125));
    r.cmd_f();
    r.run(16.0);
    assert_eq!(r.ui.get_view(), 0, "search waits for the window");
    assert!(!r.ui.get_search_below());
    assert_eq!(r.ui.get_search_room(), 0.0);
    r.ops.flush();
    assert_eq!(r.ui.get_view(), 2);
    assert!(r.ui.get_search_below());
    assert_eq!(r.ui.get_search_room(), EMPTY as f32);
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn hide_with_search_waiting_never_opens_it() {
    let r = rig(Mode::Deferred, natural(500));
    r.cmd_f();
    assert_eq!(r.ui.get_view(), 0, "search waits for the window");
    r.ctl.nav.on_hide();
    r.ops.flush();
    r.run(16.0);
    assert_eq!(r.ui.get_view(), 0);
    assert_eq!(r.ctl.nav.levels(), 1);
}

// ---- popups ----

#[test]
fn tag_popup_grows_above_and_shrinks_after_fade() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    r.seed_tags();
    typed(r.ui.window(), "#ta");
    r.run(16.0);
    assert!(r.ui.get_tag_popup_open());
    let over = r.ui.get_popup_over_top();
    assert!(over > 100.0 && r.ui.get_popup_over_bottom() == 0.0, "above the caret: {over}");
    assert_eq!(*r.ops.resizes.borrow(), [Rect { x: 640, y: rest.y - over.ceil() as i32, w: 640, h: rest.h + over.ceil() as i32 }]);
    assert!(!r.ui.get_popup_granted());
    assert_eq!(shown(&r.ui, "Tag suggestions"), 0.0, "the popup waits for the window");
    r.ops.flush();
    assert!(r.ui.get_popup_granted());
    assert_eq!(shown(&r.ui, "Tag suggestions"), 1.0);
    let pop = element(&r.ui, "Tag suggestions").absolute_position().y;
    assert!(pop >= 0.0, "inside the grown window: {pop}");

    r.esc();
    assert!(!r.ui.get_tag_popup_open());
    let n = r.grown();
    mock(FADE + 19);
    assert_eq!(r.grown(), n, "the popup is still fading");
    mock(2);
    assert_eq!(r.last_resize(), rest);
    assert_eq!(shown(&r.ui, "Tag suggestions"), 0.0, "invisible when the window shrank");
    assert!(!r.ui.get_popup_granted());
    r.ops.flush();
    assert_eq!(r.ui.get_card_top(), 0.0);
}

#[test]
fn tag_popup_below_caret_needs_no_growth() {
    let r = rig(Mode::Immediate, natural(500));
    let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(10);
    let s = service::save_logic(&r.ctl.st, "a #work", None, false, &[], base).unwrap();
    service::index_saved(&r.ctl.st, &s.rel);
    typed(r.ui.window(), "#wo");
    r.run(16.0);
    assert!(r.ui.get_tag_popup_open());
    assert_eq!((r.ui.get_popup_over_top(), r.ui.get_popup_over_bottom()), (0.0, 0.0));
    assert!(r.ops.resizes.borrow().is_empty(), "no growth");
    assert_eq!(shown(&r.ui, "Tag suggestions"), 1.0, "shows at once");
    let caret = r.ui.global::<crate::EditorBridge>().get_caret_y();
    assert!(element(&r.ui, "Tag suggestions").absolute_position().y > caret, "below the caret");
}

#[test]
fn tag_popup_opens_below_without_room_above() {
    let r = rig(Mode::Immediate, natural(25)); // the card at the top of the work area
    let rest = r.frame.rest();
    r.seed_tags();
    typed(r.ui.window(), "#ta");
    r.run(16.0);
    assert_eq!(r.ui.get_popup_over_top(), 0.0);
    let over = r.ui.get_popup_over_bottom();
    assert!(over > 0.0, "below, past the card's bottom");
    assert_eq!(r.ops.frame(), Rect { x: 640, y: rest.y, w: 640, h: rest.h + over.ceil() as i32 });
    assert_eq!(shown(&r.ui, "Tag suggestions"), 1.0);
    let pop = element(&r.ui, "Tag suggestions");
    assert!(pop.absolute_position().y + pop.size().height <= r.window_h(), "inside the grown window");
}

#[test]
fn a_granted_popup_that_needs_more_room_waits_again() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    r.frame.popup_overhang(50.0, 0.0);
    assert!(!r.ui.get_popup_granted());
    r.ops.flush();
    assert!(r.ui.get_popup_granted());
    r.frame.popup_overhang(30.0, 0.0);
    assert!(r.ui.get_popup_granted(), "less room: still granted");
    r.ops.flush();
    r.frame.popup_overhang(100.0, 0.0);
    assert!(!r.ui.get_popup_granted(), "more room: waits for the window");
    assert_eq!(r.last_resize(), Rect { x: 640, y: rest.y - 100, w: 640, h: rest.h + 100 });
    r.ops.flush();
    assert!(r.ui.get_popup_granted());
}

/// The ⋯ menu is shorter than the space above its button, so it never reaches past the compact card: it shows at
/// once, above the button, wherever the card is.
fn overflow_menu_fits_the_card(y: i32) {
    let r = rig(Mode::Immediate, natural(y));
    element(&r.ui, "More actions").invoke_accessible_default_action();
    r.run(16.0);
    assert!(r.ui.get_overflow_open());
    assert_eq!((r.ui.get_popup_over_top(), r.ui.get_popup_over_bottom()), (0.0, 0.0));
    assert!(r.ops.resizes.borrow().is_empty(), "no growth");
    assert_eq!(shown(&r.ui, "Menu"), 1.0);
    let (menu, btn) = (element(&r.ui, "Menu"), element(&r.ui, "More actions"));
    assert_eq!(menu.absolute_position().y + menu.size().height + 4.0, btn.absolute_position().y, "right above the button");
}

#[test]
fn overflow_menu_needs_no_growth() {
    overflow_menu_fits_the_card(500);
}

#[test]
fn overflow_menu_stays_above_without_room_above() {
    overflow_menu_fits_the_card(25);
}

// ---- the spelling menu ----

#[test]
fn spell_menu_shows_only_after_growth() {
    use slint::LogicalPosition;
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    typed(r.ui.window(), "Ths is ok");
    let pos = LogicalPosition::new(30.0, r.ui.get_card_top() + 32.0);
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: pos });
    w.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
    w.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
    r.run(16.0);
    assert_eq!(r.ui.global::<crate::EditorBridge>().get_menu_word(), "Ths");
    assert!(!r.ui.get_menu_open(), "the menu waits for the window");
    let h = r.ui.get_spell_menu_h().ceil() as i32;
    assert_eq!(*r.ops.resizes.borrow(), [Rect { x: 640, y: rest.y - h, w: 640, h: rest.h + h }]);
    r.ops.flush();
    assert!(r.ui.get_menu_open());

    chord(r.ui.window(), &[], Key::Escape);
    mock(0);
    assert!(!r.ui.get_menu_open());
    assert_eq!(r.last_resize(), rest, "released at once");
}

// ---- hide collapse, moves ----

/// At rest the window leaves the screen at once, still ordered in, and orders out once a frame is drawn after the
/// hide: what the hide clears is in that frame, so the next show never flashes the text it left with.
#[test]
fn collapse_at_rest_vanishes_at_once_and_orders_out_after_one_draw() {
    let r = rig(Mode::Immediate, natural(500));
    r.run(16.0);
    r.ops.log.borrow_mut().clear();
    r.collapse();
    assert_eq!(r.log(), ["conceal"], "off the screen at once");
    assert_eq!(r.ops.outs.get(), 0, "still ordered in, so the cleared panel draws");
    assert!(r.ops.resizes.borrow().is_empty());
    r.frame.after_render();
    assert_eq!(r.log(), ["conceal", "order_out"]);
    r.frame.after_render();
    mock(200);
    assert_eq!(r.ops.outs.get(), 1, "once");
}

/// Esc or a save with text, at rest: the window orders out only once a frame has been drawn with the editor the hide
/// cleared, so the next show starts from that frame and never flashes the text the panel left with.
#[test]
fn a_hide_with_text_orders_out_after_the_cleared_editor_is_drawn() {
    let r = rig(Mode::Immediate, natural(500));
    r.run(16.0);
    r.ui.set_text("a small note".into());
    let (ops, ui, seen) = (r.ops.clone(), r.ui.as_weak(), Rc::new(RefCell::new(None)));
    let s = seen.clone();
    r.ctl.hidden(move || {
        *s.borrow_mut() = ui.upgrade().map(|ui| ui.get_text().to_string());
        ops.order_out();
    });
    assert_eq!(r.ops.outs.get(), 0, "not before a frame is drawn");
    r.run(16.0);
    assert_eq!(r.ops.outs.get(), 1);
    assert_eq!(seen.borrow().as_deref(), Some(""), "the last frame drawn shows the cleared editor");
}

#[test]
fn collapse_at_rest_falls_back_after_100ms() {
    let r = rig(Mode::Immediate, natural(500));
    r.run(16.0);
    r.collapse();
    mock(99);
    assert_eq!(r.ops.outs.get(), 0);
    mock(1);
    assert_eq!(r.ops.outs.get(), 1);
}

#[test]
fn collapse_from_open_drawer_shrinks_then_orders_out_after_one_draw() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    r.ops.log.borrow_mut().clear();
    r.collapse();
    assert_eq!(r.log(), ["conceal", "resize", "size_reported", "after"], "off the screen before the shrink");
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.ops.outs.get(), 0, "the shrink is drawn first");
    r.frame.after_render();
    assert_eq!(r.ops.outs.get(), 1);
    r.frame.after_render();
    mock(200);
    assert_eq!(r.ops.outs.get(), 1, "once");
}

#[test]
fn collapse_falls_back_after_100ms() {
    let r = rig(Mode::Immediate, natural(500));
    r.open_drawer();
    r.collapse();
    mock(99);
    assert_eq!(r.ops.outs.get(), 0);
    mock(1);
    assert_eq!(r.ops.outs.get(), 1);
}

#[test]
fn show_during_collapse_cancels_order_out() {
    let r = rig(Mode::Immediate, natural(500));
    r.open_drawer();
    r.collapse();
    r.frame.cancel_collapse();
    r.frame.after_render();
    mock(100);
    r.frame.after_render();
    assert_eq!(r.ops.outs.get(), 0);
}

/// The app's hide: the history's `on_hide` releases the drawer (a shrink in flight on the real host), then the
/// collapse. One shrink, and the order out waits for it to land and draw.
#[test]
fn hide_from_open_drawer_orders_out_once_after_the_shrink_lands() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    r.ops.log.borrow_mut().clear();
    r.ctl.history.on_hide();
    r.collapse();
    r.frame.after_render();
    assert_eq!(r.log(), ["resize", "conceal"], "one shrink, in flight, and off the screen before it lands");
    assert_eq!(r.ops.outs.get(), 0, "not before the shrink lands");
    r.ops.flush();
    r.frame.before_render();
    r.frame.after_render();
    assert_eq!(r.log(), ["resize", "conceal", "size_reported", "after", "order_out"]);
    assert_eq!(r.last_resize(), rest);
    mock(200);
    assert_eq!(r.ops.outs.get(), 1);
}

#[test]
fn moved_shifts_rest_and_claims() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_drawer();
    let f = r.ops.frame();
    let n = r.grown();
    r.ops.frame.set(Rect { y: f.y + 100, ..f });
    r.frame.moved();
    assert_eq!(r.ops.adopts.get(), 1, "the dragged frame is the host's own now");
    assert_eq!(r.frame.rest(), Rect { y: rest.y + 100, ..rest });
    assert_eq!(r.grown(), n, "the drawer still fits: no resize");
    r.close_drawer();
    assert_eq!(r.last_resize(), Rect { y: rest.y + 100, ..rest });
    assert_eq!(r.ui.get_card_top(), 0.0);
}

/// A placement that lands on the host's current frame while another resize is in flight: the in-flight resize must
/// not win, and the content waits for the window.
#[test]
fn placed_during_an_in_flight_resize_supersedes_it() {
    let r = rig(Mode::Deferred, at(500, 228));
    let rest = r.frame.rest();
    r.frame.on_base_want(300.0);
    assert_eq!(r.log(), ["resize"]);
    r.frame.placed(rest, WORK);
    assert_eq!(r.ui.get_base_granted(), 228.0);
    r.ops.flush();
    assert_eq!(r.ops.frame(), rest, "the window ends on the placed rest");
    assert_eq!(r.last_resize(), rest);
    assert_eq!(r.window_h(), rest.h as f32);
}

/// Drag hooks that count: `clicks` is the click count each press reads, `records` the rests remembered.
struct Hooked {
    clicks: Rc<Cell<i64>>,
    recenters: Rc<Cell<usize>>,
    records: Rc<RefCell<Vec<Rect>>>,
}

fn hook(r: &Rig) -> Hooked {
    let h = Hooked { clicks: Rc::new(Cell::new(1)), recenters: Rc::default(), records: Rc::default() };
    let (c, n, rec, frame) = (h.clicks.clone(), h.recenters.clone(), h.records.clone(), r.frame.clone());
    r.ctl.set_drag_hooks(DragHooks {
        click_count: Rc::new(move || c.get()),
        recenter: Rc::new(move || n.set(n.get() + 1)),
        record: Rc::new(move || rec.borrow_mut().push(frame.rest())),
    });
    h
}

#[test]
fn double_click_recenters_without_dragging() {
    let r = rig(Mode::Immediate, natural(500));
    let h = hook(&r);
    let (w, at) = (r.ui.window(), slint::LogicalPosition::new(12.0, 100.0)); // the ring's left strip
    w.dispatch_event(WindowEvent::PointerMoved { position: at });
    for clicks in [1, 2] {
        h.clicks.set(clicks);
        w.dispatch_event(WindowEvent::PointerPressed { position: at, button: PointerEventButton::Left });
        w.dispatch_event(WindowEvent::PointerReleased { position: at, button: PointerEventButton::Left });
    }
    mock(1);
    assert_eq!(r.ops.drags.get(), 1, "the first down drags, as WebKit did");
    assert_eq!(h.recenters.get(), 1, "the second down and Slint's double-click recenter once");
    assert!(h.records.borrow().is_empty(), "nothing moved: nothing remembered");
}

#[test]
fn drag_end_records_rest_once() {
    let r = rig(Mode::Immediate, natural(500));
    let h = hook(&r);
    let rest = r.frame.rest();
    let f = r.ops.frame();
    r.ops.frame.set(Rect { x: f.x + 50, y: f.y + 40, ..f }); // AppKit moved the window
    r.ui.invoke_drag_end();
    assert!(h.records.borrow().is_empty(), "the frame lands after the up is handled");
    mock(1);
    assert_eq!(*h.records.borrow(), [Rect { x: rest.x + 50, y: rest.y + 40, ..rest }]);
    assert_eq!(r.ops.adopts.get(), 1);
    r.ui.invoke_drag_end();
    mock(1);
    assert_eq!(h.records.borrow().len(), 1, "an end without a move records nothing");
}

/// A drag of a window grown by the ceiling push: the window keeps the spot it was dragged to (no re-grant back to the
/// old frame), the card stays where it is in it, and closing shrinks to the moved rest, which is what gets remembered.
#[test]
fn dragging_a_pushed_window_keeps_the_moved_frame() {
    let r = rig(Mode::Immediate, natural(125));
    let h = hook(&r);
    let rest = r.frame.rest();
    assert_eq!((rest.y, rest.y + rest.h), (125, 365));
    r.open_drawer();
    let f = r.ops.frame();
    assert_eq!((f.y, f.y + f.h), (25, 685), "pushed: the window reaches the work-area top");
    let (card_top, n) = (r.ui.get_card_top(), r.grown());
    r.ops.frame.set(Rect { y: f.y + 100, ..f }); // AppKit dragged it down 100
    r.ui.invoke_drag_end();
    mock(1);
    assert_eq!(r.grown(), n, "no resize back to the old frame");
    assert_eq!(r.ops.frame(), Rect { y: f.y + 100, ..f });
    assert_eq!(r.ui.get_card_top(), card_top, "the card keeps its place in the moved window");
    let moved = Rect { y: rest.y + 100, ..rest };
    assert_eq!(r.frame.rest(), moved);
    assert_eq!(*h.records.borrow(), [moved], "the moved rest is remembered");
    r.close_drawer();
    assert_eq!(r.last_resize(), moved, "closing shrinks to the moved rest");
    assert_eq!(r.ui.get_card_top(), 0.0);
}

/// A drag that leaves the frame past the work area (AppKit only keeps the top in): the claims are granted again there.
#[test]
fn a_drag_past_the_work_area_grants_the_claims_again() {
    let r = rig(Mode::Immediate, natural(125));
    r.open_drawer();
    let (f, n) = (r.ops.frame(), r.grown());
    r.ops.frame.set(Rect { y: f.y + 500, ..f }); // bottom 1173, past the work area's 1080
    r.frame.moved();
    assert_eq!(r.grown(), n + 1, "one resize into the work area");
    let g = r.last_resize();
    let rest = r.frame.rest();
    assert!(g.y >= WORK.y && g.y + g.h <= WORK.y + WORK.h, "{g:?}");
    assert!(g.y <= rest.y && g.y + g.h >= rest.y + rest.h, "the frame still covers the moved rest {rest:?}: {g:?}");
}

// ---- results_ceiling = "flip-live" ----

/// `flip-live` (the default), the rest card with 200 px above it and about 600 below.
fn flip_live(mode: Mode) -> Rig {
    flip_live_at(mode, crate::motion::config::ViewsCfg::default().flip_speed)
}

/// As `flip_live`, its flip `flip_speed` times faster.
fn flip_live_at(mode: Mode, flip_speed: f64) -> Rig {
    let views = crate::motion::config::ViewsCfg { results_ceiling: "flip-live".into(), flip_speed, ..Default::default() };
    let r = rig_with(mode, natural(225), Some(MotionConfig { views, ..Default::default() }));
    assert_eq!(r.frame.rest().y - WORK.y, 200);
    r
}

impl Rig {
    /// The same query now gives `n` hits, run again at once (the selection keeps its place, the input is untouched),
    /// and one frame.
    fn more_rows(&self, n: usize) {
        let st = self.ctl.st.clone();
        self.ctl.search.set_searcher(move |q| service::search_logic(&st, q, 20).map(|mut v| {
            v.truncate(n);
            v
        }));
        self.ctl.search.rerun();
        self.frame();
    }

    /// Frames until the results sit below the card (at most 3 s); the card never leaves the window meanwhile.
    fn until_below(&self) {
        let mut frames = 0;
        while !self.ui.get_search_below() {
            self.frame();
            frames += 1;
            assert!(frames < 375, "never flipped");
            assert!(self.ui.get_card_top() >= -0.01 && self.card_bottom() <= self.window_h() + 0.01, "card {} + {} in {}", self.ui.get_card_top(), self.ui.get_card_h(), self.window_h());
        }
    }
}

#[test]
fn flip_live_opens_above_then_flips_once_on_overflow() {
    let r = flip_live(Mode::Immediate);
    let rest = r.frame.rest();
    r.cmd_f();
    assert!(!r.ui.get_search_below(), "opens above (\"flip\" would open below here: 454 does not fit in 200)");
    r.search_rows(5); // 34 + 130 = 164: fits
    assert_eq!(r.region_settled(), (5 * ROW) as f32);
    assert!(!r.ui.get_search_below());
    assert_eq!(r.ops.frame(), Rect { y: rest.y - BAR - 5 * ROW, h: rest.h + BAR + 5 * ROW, ..rest });
    let n = r.grown();
    r.more_rows(10); // 34 + 260 = 294: past the room above
    assert_eq!(r.grown(), n + 1);
    assert_eq!(r.last_resize(), Rect { y: rest.y - BAR - 5 * ROW, h: rest.h + BAR + 5 * ROW + BAR + 10 * ROW, ..rest }, "grows down, keeps the old side");
    assert!(r.ui.get_search_flip(), "the old side fades out");
    assert!(!r.ui.get_search_below());
    r.until_below();
    assert!(!r.ui.get_search_flip(), "and fades in below");
    assert_eq!(r.grown(), n + 2, "then the old side's room goes");
    assert_eq!(r.last_resize(), Rect { h: rest.h + BAR + 10 * ROW, ..rest });
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), 0.0, "the old side had settled closed");
    assert_eq!(r.region_settled(), (10 * ROW) as f32, "the results open below");
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
    assert_eq!(r.ui.get_push_limit(), 0.0, "never pushed");
    r.more_rows(14);
    r.settle();
    assert!(r.ui.get_search_below());
    assert_eq!(r.ops.frame(), Rect { h: rest.h + BAR + 14 * ROW, ..rest }, "grows down");
    assert_eq!(r.grown(), n + 3, "no second flip");
}

#[test]
fn flip_live_never_flips_back_in_a_session() {
    let r = flip_live(Mode::Immediate);
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(5);
    r.settle();
    r.more_rows(10);
    r.until_below();
    r.settle();
    r.more_rows(2); // fits above again
    r.settle();
    assert!(r.ui.get_search_below(), "stays below");
    assert!(!r.ui.get_search_flip());
    assert_eq!(r.ops.frame(), Rect { h: rest.h + BAR + 2 * ROW, ..rest });
    assert_eq!(r.region_settled(), (2 * ROW) as f32);
    r.more_rows(1);
    r.settle();
    assert!(r.ui.get_search_below());
    r.esc();
    r.run(1500.0);
    assert_eq!(r.ops.frame(), rest);
    r.cmd_f();
    assert!(!r.ui.get_search_below(), "a new search opens above again");
    assert_eq!(r.ops.frame(), Rect { y: rest.y - EMPTY, h: rest.h + EMPTY, ..rest });
}

#[test]
fn flip_live_keeps_focus_text_and_caret() {
    let r = flip_live(Mode::Immediate);
    r.cmd_f();
    r.run(16.0);
    typed(r.ui.window(), "note");
    chord(r.ui.window(), &[], Key::LeftArrow);
    r.search_rows(5);
    r.settle();
    assert_eq!(r.ui.get_search_query(), "note");
    r.more_rows(10);
    r.until_below();
    r.settle();
    assert_eq!(r.ui.get_search_query(), "note", "the text survives");
    typed(r.ui.window(), "x");
    assert_eq!(r.ui.get_search_query(), "notxe", "the input kept the focus and the caret");
}

#[test]
fn flip_live_orders_resize_before_content() {
    let r = flip_live(Mode::Deferred);
    let rest = r.frame.rest();
    r.cmd_f();
    r.ops.flush();
    r.run(16.0);
    r.search_rows(5);
    r.ops.flush();
    r.settle();
    assert_eq!(r.ui.get_search_region_h(), (5 * ROW) as f32);
    r.ops.log.borrow_mut().clear();
    r.more_rows(10);
    assert_eq!(r.log(), ["resize"], "the window first");
    assert_eq!(r.last_resize(), Rect { y: rest.y - BAR - 5 * ROW, h: rest.h + BAR + 5 * ROW + BAR + 10 * ROW, ..rest });
    r.run(300.0);
    assert!(!r.ui.get_search_flip() && !r.ui.get_search_below(), "nothing flips before the window has grown");
    assert_eq!(r.ui.get_search_region_h(), (5 * ROW) as f32, "the old side stays as it is");
    r.ops.flush();
    assert!(r.ui.get_search_flip(), "the old side fades out once the window has grown");
    assert!(!r.ui.get_search_below());
    let n = r.grown();
    let mut frames = 0;
    while r.grown() == n {
        r.frame();
        frames += 1;
        assert!(frames < 400, "the old side's room never went");
        assert!(r.ui.get_card_top() >= -0.01 && r.card_bottom() <= r.window_h() + 0.01);
    }
    assert!(frames as u64 * 8 >= FADE, "not before the fade: {frames} frames");
    assert_eq!(*r.ops.regions.borrow().last().unwrap(), 0.0, "the old side had settled closed");
    assert_eq!(r.last_resize(), Rect { h: rest.h + BAR + 10 * ROW, ..rest });
    r.run(100.0);
    assert!(!r.ui.get_search_below() && r.ui.get_search_flip(), "the new side waits for the window too");
    assert_eq!(r.ui.get_search_region_h(), 0.0);
    r.ops.flush();
    assert!(r.ui.get_search_below() && !r.ui.get_search_flip());
    assert_eq!(r.region_settled(), (10 * ROW) as f32);
    assert_eq!(r.ui.get_card_top(), 0.0);
    assert_eq!(r.card_bottom(), r.window_h());
}

#[test]
fn flip_live_keeps_selection() {
    let r = flip_live(Mode::Immediate);
    r.cmd_f();
    r.search_rows(5);
    r.settle();
    chord(r.ui.window(), &[], Key::UpArrow);
    chord(r.ui.window(), &[], Key::UpArrow);
    assert_eq!(r.ctl.search.selected_hit(), Some(2), "above: ↑ goes to older hits");
    r.more_rows(10);
    r.until_below();
    r.settle();
    assert_eq!(r.ctl.search.selected_hit(), Some(2), "the same hit");
    use i_slint_backend_testing::{AccessibleRole, ElementQuery};
    let rows = ElementQuery::from_root(&r.ui).match_descendants().match_accessible_role(AccessibleRole::ListItem).find_all();
    let sel: Vec<_> = rows.into_iter().filter(|e| e.accessible_item_selectable() == Some(true) && e.accessible_item_selected() == Some(true)).collect();
    let results_top = r.ui.get_card_top() + r.ui.get_base_h() + BAR as f32;
    let ys: Vec<f32> = sel.iter().map(|e| e.absolute_position().y).collect();
    assert!(!ys.is_empty() && ys.iter().all(|&y| y == results_top + (2 * ROW) as f32), "one row, third from the bar, below it: {ys:?}");
    chord(r.ui.window(), &[], Key::DownArrow);
    assert_eq!(r.ctl.search.selected_hit(), Some(3), "below: ↓ goes to older hits");
}

#[test]
fn closing_search_mid_flip_releases_everything() {
    let r = flip_live(Mode::Immediate);
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(5);
    r.settle();
    r.more_rows(10);
    assert!(r.ui.get_search_flip());
    r.esc();
    r.run(1500.0);
    assert_eq!(r.ops.frame(), rest);
    assert!(!r.ui.get_search_flip() && !r.ui.get_search_below());
    r.cmd_f();
    assert!(!r.ui.get_search_below() && !r.ui.get_search_flip(), "the next search opens above, visible");
}

/// `results_ceiling` is read when search opens, from the live config: a tune reload applies on the next ⌘F.
#[test]
fn results_ceiling_switches_live_on_the_next_open() {
    let r = rig(Mode::Immediate, natural(225));
    r.cmd_f();
    assert!(!r.ui.get_search_below(), "\"flip-live\" (the default) opens above");
    r.esc();
    r.run(1500.0);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("motion.toml");
    r.ctl.history.enable_tune(p.clone());
    std::fs::write(&p, "[views]\nresults_ceiling = \"flip\"\n").unwrap();
    r.ctl.history.tune_poll();
    r.cmd_f();
    assert!(r.ui.get_search_below(), "\"flip\": 454 does not fit in 200, so below");
}

/// The card's edges on screen `(top, bottom)`.
fn card_edges(r: &Rig) -> (f32, f32) {
    let top = r.ops.frame().y as f32 + r.ui.get_card_top();
    (top, top + r.ui.get_card_h())
}

/// No frame moves an edge further than a spring step does: a 34 px bar jump would fail.
const STEP: f32 = 20.0;

/// At the normal speed (a sped-up flip's spring steps come near a bar's height, so they could hide a jump).
#[test]
fn flip_live_moves_the_card_edges_on_the_motion() {
    let r = flip_live_at(Mode::Immediate, 1.0);
    r.cmd_f();
    r.search_rows(5);
    r.settle();
    let mut last = card_edges(&r);
    r.more_rows(10);
    let mut frames = 0;
    while !(r.ui.get_search_below() && r.ui.get_search_region_h() == (10 * ROW) as f32 && r.ui.get_card_h() == r.ui.get_compose_h() + (BAR + 10 * ROW) as f32) {
        let e = card_edges(&r);
        assert!((e.0 - last.0).abs() <= STEP && (e.1 - last.1).abs() <= STEP, "frame {frames}: edges {last:?} -> {e:?}");
        last = e;
        r.frame();
        frames += 1;
        assert!(frames < 600, "never settled below");
    }
    let e = card_edges(&r);
    assert!((e.0 - last.0).abs() <= STEP && (e.1 - last.1).abs() <= STEP, "{last:?} -> {e:?}");
    let rest = r.frame.rest();
    assert_eq!(e, (rest.y as f32, (rest.y + rest.h + BAR + 10 * ROW) as f32), "compose on its rest, bar and results below");
    r.run(100.0);
    assert_eq!(r.ui.get_card_h(), r.ui.get_compose_h() + (BAR + 10 * ROW) as f32, "the bar has its slot back");
}

#[test]
fn flip_live_narrowed_mid_flip_does_not_snap_the_old_side() {
    let r = flip_live(Mode::Immediate);
    let rest = r.frame.rest();
    r.cmd_f();
    r.search_rows(5);
    r.settle();
    r.more_rows(10);
    r.frame();
    let mut last = r.ui.get_search_region_h();
    assert!(last > (4 * ROW) as f32, "{last}");
    r.more_rows(2); // fewer hits while the old side fades
    let mut frames = 0;
    while !r.ui.get_search_below() {
        let h = r.ui.get_search_region_h();
        assert!(last - h <= STEP, "the old side settles, no snap: {last} -> {h}");
        last = h;
        r.frame();
        frames += 1;
        assert!(frames < 400, "never flipped");
    }
    assert_eq!(r.region_settled(), (2 * ROW) as f32);
    assert_eq!(r.ops.frame(), Rect { h: rest.h + BAR + 2 * ROW, ..rest });
}

// ---- [views] flip_speed ----

impl Rig {
    /// `[views] flip_speed`, live (as a tune reload sets it; the rest of the config as the rig's).
    fn set_flip_speed(&self, flip_speed: f64) {
        let views = crate::motion::config::ViewsCfg { results_ceiling: "flip-live".into(), flip_speed, ..Default::default() };
        self.ctl.history.set_config(&MotionConfig { views, ..Default::default() });
    }

    /// Closes search and lets the window go back to its rest.
    fn close_search(&self) {
        let rest = self.frame.rest();
        self.esc();
        self.run(1500.0);
        assert_eq!(self.ops.frame(), rest);
    }

    /// ⌘F, 5 hits above, then 10 flip below: ms until the new side has first come to rest (the region on its target,
    /// the bar back in its slot, the normal rules back); every region height seen on the way. Search stays open.
    fn timed_flip(&self) -> (f64, Vec<f32>) {
        self.cmd_f();
        self.search_rows(5);
        self.settle();
        assert!(!self.ui.get_search_below());
        let t0 = self.t.get();
        self.more_rows(10);
        assert!(self.ui.get_search_flip(), "flipping");
        let mut seen = vec![];
        loop {
            self.frame();
            let h = self.ui.get_search_region_h();
            assert!(h.is_finite(), "{h}");
            seen.push(h);
            if self.ui.get_search_below() && !self.frame.flip_fast.get() {
                break;
            }
            assert!(self.t.get() - t0 < 5000.0, "the flip never came to rest below");
        }
        assert_eq!(self.ui.get_search_region_h(), (10 * ROW) as f32, "at rest on the new side");
        assert_eq!(self.ui.get_card_h(), self.ui.get_compose_h() + (BAR + 10 * ROW) as f32, "the bar has its slot back");
        (self.t.get() - t0, seen)
    }

    /// `timed_flip` at `flip_speed`, then search closed again.
    fn timed_flip_at(&self, flip_speed: f64) -> (f64, Vec<f32>) {
        self.set_flip_speed(flip_speed);
        let out = self.timed_flip();
        self.close_search();
        out
    }
}

/// The flip takes about 0.65 s (1 s at the old `results_damp = 29`); at `flip_speed = 2` it reaches the new side's
/// rest in clearly less time.
#[test]
fn flip_speed_two_flips_clearly_faster_than_one() {
    let r = flip_live(Mode::Immediate);
    let (slow, _) = r.timed_flip_at(1.0);
    let (fast, _) = r.timed_flip_at(2.0);
    assert!(slow > 500.0, "the old flip: {slow} ms");
    assert!(fast < slow * 0.7, "flip_speed 2: {fast} ms vs {slow} ms");
}

/// Below 1 is 1 (never slower than the normal settle); a huge value is capped and still comes to rest, smoothly.
#[test]
fn flip_speed_is_bounded() {
    let r = flip_live(Mode::Immediate);
    let (one, _) = r.timed_flip_at(1.0);
    for s in [0.0, 0.25, -3.0, f64::NAN] {
        let (t, _) = r.timed_flip_at(s);
        assert_eq!(t, one, "flip_speed {s} acts as 1");
    }
    for s in [1e9, f64::INFINITY] {
        let (t, seen) = r.timed_flip_at(s);
        assert!(t < one * 0.5, "flip_speed {s}: {t} ms");
        assert!(seen.iter().all(|&h| (0.0..=(10 * ROW) as f32).contains(&h)), "no blow-up: {seen:?}");
    }
}

/// The normal rules return once the new side rests: a later change settles as it would without a flip.
#[test]
fn after_the_flip_the_results_settle_on_the_normal_rules() {
    let r = flip_live_at(Mode::Immediate, 4.0);
    r.timed_flip();
    assert!(!r.frame.flip_fast.get());
    r.more_rows(14);
    r.settle();
    assert_eq!(r.frame.results.borrow().rules(), MotionConfig::default().views.results_rules());
    assert!(!r.frame.flip_fast.get());
}

/// `flip_speed` touches nothing but the flip: results opening and closing without one move frame for frame alike.
#[test]
fn flip_speed_leaves_other_results_motion_alone() {
    let r = rig(Mode::Immediate, natural(500));
    let run = |ceiling: &str, flip_speed: f64| {
        let views = crate::motion::config::ViewsCfg { results_ceiling: ceiling.into(), flip_speed, ..Default::default() };
        r.ctl.history.set_config(&MotionConfig { views, ..Default::default() });
        r.cmd_f();
        r.settle();
        let mut seen = vec![];
        for n in [12, 3, 8] {
            r.search_rows(n);
            for _ in 0..150 {
                r.frame();
                seen.push(r.ui.get_search_region_h());
            }
            assert_eq!(r.ui.get_search_region_h(), (n as i32 * ROW) as f32);
        }
        assert!(!r.ui.get_search_below() && !r.frame.flip_fast.get());
        r.close_search();
        seen
    };
    for ceiling in ["flip-live", "push", "flip"] {
        let normal = run(ceiling, 1.0);
        assert!(normal.iter().any(|&h| h > 0.0 && h < (12 * ROW) as f32), "it settles over frames");
        assert_eq!(run(ceiling, 4.0), normal, "{ceiling}");
    }
}

#[test]
fn a_tall_column_shifts_the_card_down_and_still_reaches_the_limit() {
    // Little room above the card: growing past it shifts the card down (`rest_in_work`), never caps the view.
    let r = rig(Mode::Deferred, at(WORK.y + 60, 228));
    r.open_note();
    r.run(80.0);
    r.ops.flush();
    r.run(16.0);
    let plain = r.ui.get_base_want();
    r.open_column_note();
    r.run(80.0);
    r.ops.flush();
    r.run(16.0);
    assert_eq!(r.ui.get_base_want() - plain, 420.0 - 167.0, "the view reaches 420 (from the editor minimum)");
    let rest = r.frame.rest();
    assert!(rest.y >= WORK.y && rest.y + rest.h <= WORK.y + WORK.h, "the card stays in the work area: {rest:?}");
    assert_eq!(rest.h, r.ui.get_base_want().ceil() as i32, "the rest card is the whole view: nothing capped it");
}

// ---- a note's open and close glide ----

impl Rig {
    /// Esc on the note on top: back to the level it opened over (Compose, or the list, which comes back open).
    fn close_note(&self) {
        assert_eq!(self.ui.get_view(), 3, "a note on top");
        self.esc();
        assert_ne!(self.ui.get_view(), 3, "the note closed");
    }

    /// `ms` of frames as the app draws them, the host landing any resize first; the card's screen edges after each.
    fn edges_over(&self, ms: f64) -> Vec<(f32, f32)> {
        let end = self.t.get() + ms;
        let mut seen = vec![];
        while self.t.get() < end {
            self.ops.flush();
            self.frame();
            seen.push(card_edges(self));
        }
        seen
    }
}

/// Every step of `xs` goes the way of its net change (0.5 px of slack); the largest step.
fn one_way(xs: &[f32], what: &str) -> f32 {
    let net = xs.last().unwrap() - xs[0];
    let mut largest = 0.0f32;
    for (i, w) in xs.windows(2).enumerate() {
        let d = w[1] - w[0];
        let back = if net.abs() < 0.5 { d.abs() } else { -d * net.signum() };
        assert!(back <= 0.5, "{what} steps back at frame {i}: {} -> {} (net {net}): {xs:?}", w[0], w[1]);
        largest = largest.max(d.abs());
    }
    largest
}

fn tops(edges: &[(f32, f32)]) -> Vec<f32> {
    edges.iter().map(|e| e.0).collect()
}

fn bottoms(edges: &[(f32, f32)]) -> Vec<f32> {
    edges.iter().map(|e| e.1).collect()
}

/// The pop: the note's height used to land in one frame, then the closing list took its own height back over 340 ms.
#[test]
fn a_note_opened_from_the_open_list_glides_one_way() {
    let r = rig(Mode::Deferred, natural(500));
    r.open_drawer();
    let mut edges = vec![card_edges(&r)];
    r.open_column_note();
    edges.extend(r.edges_over(1500.0));
    let top = tops(&edges);
    let step = one_way(&top, "the top");
    assert!(step <= 40.0, "no pop: a step of {step} px: {top:?}");
    assert!(top.last().unwrap() > &top[0], "the card ends shorter than note and list: {top:?}");
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
}

/// Near the menu bar the note's growth pushes the card down while the list closes: both edges glide.
#[test]
fn near_the_menu_bar_both_edges_glide() {
    let r = rig(Mode::Deferred, natural(125));
    r.open_drawer();
    let mut edges = vec![card_edges(&r)];
    r.open_column_note();
    edges.extend(r.edges_over(1500.0));
    let (top, bottom) = (tops(&edges), bottoms(&edges));
    let step = one_way(&top, "the top").max(one_way(&bottom, "the bottom"));
    assert!(step <= 40.0, "no pop: a step of {step} px: {edges:?}");
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
}

/// After `close_note`: `ms` of frames, checking the window holds the card on each. The tops seen (from before the
/// close), and the last frame on which the card still glided (`base-shown` 0 or more).
fn close_and_watch(r: &Rig, ms: f64) -> (Vec<f32>, Option<usize>) {
    let mut top = vec![card_edges(r).0];
    let mut gliding = None;
    r.close_note();
    let end = r.t.get() + ms;
    let mut i = 0;
    while r.t.get() < end {
        r.ops.flush();
        r.frame();
        i += 1;
        assert!(r.ops.frame().h as f32 >= r.ui.get_card_h() - 0.01, "frame {i}: the window holds the card: {} < {}", r.ops.frame().h, r.ui.get_card_h());
        if r.ui.get_base_shown() >= 0.0 {
            gliding = Some(i);
        }
        top.push(card_edges(r).0);
    }
    (top, gliding)
}

/// Esc on a note opened from the list: the note's height glides down while the list reopens over it, one way, and the
/// window lets the note's room go only once the glide has come to rest.
#[test]
fn closing_the_note_glides_down_then_lets_the_window_go() {
    let r = rig(Mode::Deferred, natural(500));
    r.open_drawer();
    let (open, open_frame) = (card_edges(&r), r.ops.frame());
    r.open_column_note();
    r.edges_over(1500.0);
    let n = r.grown();
    let (top, gliding) = close_and_watch(&r, 1500.0);
    assert_eq!(r.ui.get_view(), 1, "back on the list");
    let step = one_way(&top, "the top");
    assert!(step <= 40.0, "no jump: a step of {step} px: {top:?}");
    assert_eq!(card_edges(&r), open, "note closed, list open: the card as it was");
    assert!(gliding.is_some(), "the note's height glided down");
    let bases = r.ops.bases.borrow();
    assert!(bases.len() > n, "the window changed");
    assert_eq!(*bases.last().unwrap(), r.ui.get_base_want(), "the last resize came once the glide had rested on the new height: {bases:?}");
    assert_eq!(r.ui.get_base_shown(), -1.0, "and once it landed, the card follows its content");
    assert_eq!(r.last_resize(), open_frame, "the window as it was with the list open");
}

/// Near the menu bar the closing note's rest moves (`rest_in_work` shifted it down): the window lets go with a resize
/// that lands a frame later (the app queues it), and no frame in between shows the card off its place.
#[test]
fn closing_the_note_near_the_menu_bar_glides_both_edges_one_way() {
    let r = rig(Mode::Deferred, natural(125));
    r.open_drawer();
    let open = card_edges(&r);
    r.open_column_note();
    r.edges_over(1500.0);
    let mut edges = vec![card_edges(&r)];
    r.close_note();
    edges.extend(r.edges_over(1500.0));
    let (top, bottom) = (tops(&edges), bottoms(&edges));
    let step = one_way(&top, "the top").max(one_way(&bottom, "the bottom"));
    assert!(step <= 40.0, "no jump: a step of {step} px: {edges:?}");
    assert_eq!(card_edges(&r), open, "note closed, list open: the card as it was");
    assert_eq!(r.ui.get_base_shown(), -1.0, "the card follows its content again");
}

/// The card's edges on screen after each of `ms` of frames, checking the window holds the card on each.
fn edges_held(r: &Rig, ms: f64) -> Vec<(f32, f32)> {
    let end = r.t.get() + ms;
    let mut seen = vec![];
    while r.t.get() < end {
        r.ops.flush();
        r.frame();
        let (top, h) = (r.ui.get_card_top(), r.ui.get_card_h());
        assert!(top >= -0.01 && top + h <= r.window_h() + 0.01, "frame {}: the window holds the card: {top} + {h} in {}", seen.len(), r.window_h());
        seen.push(card_edges(r));
    }
    seen
}

/// Near the menu bar (room above 100) with `notes` notes, the list open or not: the column note gains more than the
/// room above, so its rest shifts down (`rest_in_work`). What one open and one Esc show: the card's edges from before
/// each, and the card and the window before the open.
struct NearTheBar {
    opening: Vec<(f32, f32)>,
    closing: Vec<(f32, f32)>,
    before: ((f32, f32), Rect),
    r: Rig,
}

fn near_the_bar(notes: i64, list: bool) -> NearTheBar {
    let r = rig_notes(Mode::Deferred, natural(125), notes);
    if list {
        r.open_drawer();
    }
    let before = (card_edges(&r), r.ops.frame());
    let mut opening = vec![card_edges(&r)];
    r.open_column_note();
    opening.extend(edges_held(&r, 1500.0));
    let rest = r.frame.rest();
    assert_eq!((rest.y, r.ui.get_base_h()), (WORK.y, r.ui.get_base_want()), "the rest is on the menu bar, the note's height reached");
    assert!(rest.y + rest.h > 125 + 240, "the note's rest shifted down: {rest:?}");
    let mut closing = vec![card_edges(&r)];
    r.close_note();
    closing.extend(edges_held(&r, 1500.0));
    NearTheBar { opening, closing, before, r }
}

/// Both edges one way, no step past 40 px.
fn glides_one_way(edges: &[(f32, f32)], what: &str) {
    let (top, bottom) = (tops(edges), bottoms(edges));
    let step = one_way(&top, &format!("{what}: the top")).max(one_way(&bottom, &format!("{what}: the bottom")));
    assert!(step <= 40.0, "{what}: no pop: a step of {step} px: {edges:?}");
}

/// The rest's shift down used to land in one frame while only the height glided: the bottom popped by it, and the top
/// popped down and glided back up (a full list's push hid it).
#[test]
fn near_the_menu_bar_a_short_list_opens_a_note_one_way() {
    let n = near_the_bar(3, true);
    glides_one_way(&n.opening, "opening");
}

#[test]
fn near_the_menu_bar_a_short_list_closes_a_note_one_way() {
    let n = near_the_bar(3, true);
    glides_one_way(&n.closing, "closing");
    assert_eq!(n.r.ui.get_view(), 1, "back on the list");
    assert_eq!((card_edges(&n.r), n.r.ops.frame()), n.before, "the card and the window as they were with the list open");
    assert_eq!(n.r.ui.get_base_shown(), -1.0, "the card follows its content again");
}

#[test]
fn near_the_menu_bar_with_no_list_a_note_opens_one_way() {
    let n = near_the_bar(30, false);
    glides_one_way(&n.opening, "opening");
}

#[test]
fn near_the_menu_bar_with_no_list_a_note_closes_one_way() {
    let n = near_the_bar(30, false);
    glides_one_way(&n.closing, "closing");
    assert_eq!(n.r.ui.get_view(), 0, "back on Compose");
    assert_eq!((card_edges(&n.r), n.r.ops.frame()), n.before, "the card and the window as they were");
    assert_eq!(n.r.ui.get_base_shown(), -1.0, "the card follows its content again");
}

/// Esc on a note opened over Compose (no list): the card glides down to the compose card, then the window lets go.
#[test]
fn closing_a_note_back_to_compose_glides_down_then_lets_the_window_go() {
    let r = rig(Mode::Deferred, natural(500));
    let rest = r.frame.rest();
    r.open_column_note();
    r.edges_over(1500.0);
    let n = r.grown();
    let (top, gliding) = close_and_watch(&r, 1500.0);
    assert_eq!(r.ui.get_view(), 0, "back on Compose");
    let step = one_way(&top, "the top");
    assert!(step <= 40.0, "no jump: a step of {step} px: {top:?}");
    assert_eq!(*top.last().unwrap(), rest.y as f32, "back on the rest");
    let gliding = gliding.expect("the note's height glided down");
    assert!(gliding > 5, "over frames: rested at frame {gliding}");
    assert_eq!(r.grown(), n + 1, "one resize, the shrink");
    assert_eq!(*r.ops.bases.borrow().last().unwrap(), r.ui.get_base_want(), "it came once the glide had rested on the new height");
    assert_eq!(r.ui.get_base_shown(), -1.0, "and once it landed, the card follows its content");
    assert_eq!(r.last_resize(), rest);
}

#[test]
fn a_glide_that_never_rests_lets_the_window_go_after_the_cap() {
    let r = rig(Mode::Immediate, natural(500));
    let rest = r.frame.rest();
    r.open_column_note();
    r.run(1500.0);
    let n = r.grown();
    r.close_note();
    mock(1); // the change lands: the card starts to glide down, holding the window
    assert!(r.ui.get_base_shown() >= 0.0, "gliding");
    let cap = r.frame.glide_cap().as_millis() as u64;
    assert!(cap >= 1500, "{cap}");
    mock(cap - 10);
    assert_eq!(r.grown(), n, "no frames: still waiting on the glide");
    mock(20);
    assert_eq!(r.grown(), n + 1, "the safety cap");
    assert_eq!((r.last_resize(), r.ui.get_base_shown()), (rest, -1.0));
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
}

#[test]
fn an_unused_glide_is_dropped() {
    let r = rig(Mode::Deferred, natural(500));
    r.frame.glide_next_base();
    r.frame();
    r.ui.set_text("line\n".repeat(40).into());
    r.run(16.0);
    r.ops.flush();
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want(), "typing grows the card at once");
}

#[test]
fn a_second_note_mid_glide_retargets_without_a_jump() {
    let r = rig(Mode::Deferred, natural(500));
    r.open_drawer();
    let mut edges = vec![card_edges(&r)];
    r.open_column_note();
    edges.extend(r.edges_over(100.0));
    r.open_note();
    edges.extend(r.edges_over(1500.0));
    let top = tops(&edges);
    let step = top.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    assert!(step <= 40.0, "no jump: a step of {step} px: {top:?}");
    assert_eq!(r.ui.get_base_h(), r.ui.get_base_want());
    assert_eq!(r.ops.frame(), r.frame.rest(), "the window let the column's room go");
}

#[test]
fn reduce_motion_snaps_the_glide() {
    let r = rig(Mode::Deferred, natural(500));
    r.ctl.history.set_reduce_override(Some(true));
    r.open_drawer();
    r.open_column_note();
    for i in 0..10 {
        let landing = !r.ops.queue.borrow().is_empty();
        r.ops.flush();
        r.frame();
        if landing && r.ops.frame().h as f32 >= r.ui.get_base_want() {
            assert_eq!(r.ui.get_base_h(), r.ui.get_base_want(), "the first frame after the resize: no glide");
            return;
        }
        assert!(i < 9, "the note's room never landed");
    }
}

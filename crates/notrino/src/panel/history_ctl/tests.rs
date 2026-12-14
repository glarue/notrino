//! Headless wiring tests: real `PanelWindow`, real `AppState`, a driven clock.
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc};

use super::*;
use crate::panel::nav::NavKey;
use crate::panel::nav_ctl::NavCtl;
use crate::motion::scroll::Phase;
use crate::panel::history::{History, RowKind};
use crate::service;

struct Rig {
    _d: tempfile::TempDir,
    st: Arc<AppState>,
    ui: PanelWindow,
    h: Rc<HistoryCtl>,
    nav: Rc<NavCtl>,
    esc: Rc<Cell<u32>>,
    haptics: Rc<Cell<u32>>,
    t: Cell<f64>,
}

fn rig(notes: usize) -> Rig {
    i_slint_backend_testing::init_no_event_loop();
    let d = tempfile::tempdir().unwrap();
    let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
    let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(notes as i64 + 5);
    for i in 0..notes {
        let r = service::save_logic(&st, &format!("note {i}"), None, false, &[], base + chrono::Duration::seconds(i as i64)).unwrap();
        service::index_saved(&st, &r.rel);
    }
    let ui = crate::app::key_tests::panel();
    let esc = Rc::new(Cell::new(0));
    let e = esc.clone();
    ui.on_escape(move || e.set(e.get() + 1));
    let h = HistoryCtl::new(st.clone(), ui.as_weak(), &MotionConfig::default());
    h.connect(&ui);
    let haptics = Rc::new(Cell::new(0));
    let hp = haptics.clone();
    h.set_haptic(move || hp.set(hp.get() + 1));
    h.set_reduce_motion(false);
    let nav = NavCtl::new(st.clone(), ui.as_weak(), h.clone());
    nav.connect(&ui);
    ui.show().unwrap();
    ui.invoke_focus_panel();
    h.on_show();
    let r = Rig { _d: d, st, ui, h, nav, esc, haptics, t: Cell::new(1000.0) };
    r.h.set_clock(Some(r.t.get()));
    r
}

/// The defaults with the preset keys on; they ship off.
fn keyed() -> MotionConfig {
    let mut cfg = MotionConfig::default();
    cfg.indicator.preset_keys = true;
    cfg
}

impl Rig {
    /// Advances the clock in 8 ms frames, ticking each one.
    fn run(&self, ms: f64) {
        self.run_each(ms, &|_| {});
    }

    /// `run`, calling `each` after every frame.
    fn run_each(&self, ms: f64, each: &dyn Fn(&Rig)) {
        let end = self.t.get() + ms;
        while self.t.get() < end {
            self.t.set(self.t.get() + 8.0);
            self.h.set_clock(Some(self.t.get()));
            self.h.tick_at(self.t.get());
            each(self);
        }
    }

    fn chord(&self, mods: &[Key], key: impl Into<slint::SharedString>) {
        let w = self.ui.window();
        let key: slint::SharedString = key.into();
        for m in mods {
            w.dispatch_event(WindowEvent::KeyPressed { text: (*m).into() });
        }
        w.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text: key });
        for m in mods.iter().rev() {
            w.dispatch_event(WindowEvent::KeyReleased { text: (*m).into() });
        }
    }

    fn key(&self, k: Key) {
        self.chord(&[], k);
    }

    /// A phased finger pull of `total` px over `dur` ms, then (optionally) the lift.
    fn pull(&self, sg: f64, total: f64, dur: f64, lift: bool) {
        self.pull_each(sg, total, dur, lift, &|_| {});
    }

    /// `pull`, calling `each` after every frame.
    fn pull_each(&self, sg: f64, total: f64, dur: f64, lift: bool, each: &dyn Fn(&Rig)) {
        let n = (dur / 8.0).round().max(1.0) as usize;
        self.h.on_scroll(self.finger(2.0 * sg, Phase::Began));
        for _ in 0..n {
            self.run_each(8.0, each);
            self.h.on_scroll(self.finger(sg * (total - 2.0) / n as f64, Phase::Changed));
        }
        if lift {
            self.run_each(8.0, each);
            self.h.on_scroll(self.finger(0.0, Phase::Ended));
        }
    }

    /// A finger scroll event now, as `pull` sends them.
    fn finger(&self, dy: f64, phase: Phase) -> ScrollEv {
        ScrollEv { t: self.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false }
    }

    fn row_count(&self) -> usize {
        self.ui.get_rows().row_count()
    }

    /// True while the UI is still bound to the controller's one rows model.
    fn same_model(&self) -> bool {
        self.ui.get_rows() == ModelRc::from(self.h.rows.clone())
    }

    fn writes(&self) -> usize {
        self.h.model_writes.get()
    }

    fn selected_slots(&self) -> Vec<usize> {
        let m = self.ui.get_rows();
        (0..m.row_count()).filter(|&i| m.row_data(i).unwrap().selected).collect()
    }
}

#[test]
fn alt_up_opens_and_esc_closes_without_hiding() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    assert!(r.h.is_open(), "⌥↑ opened the drawer");
    r.run(1200.0);
    assert!(r.ui.get_drawer_h() > 100.0, "settled open: {}", r.ui.get_drawer_h());
    assert!(r.row_count() > 0);
    r.key(Key::Escape);
    assert!(!r.h.is_open(), "Esc closed it");
    assert_eq!(r.esc.get(), 0, "and did not reach the shell");
    r.run(1200.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    r.key(Key::Escape);
    assert_eq!(r.esc.get(), 1, "the second Esc hides");
}

#[test]
fn rows_freed_on_close() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(600.0);
    assert!(r.h.rows_loaded() > 0 && r.row_count() > 0);
    r.key(Key::Escape);
    r.run(1500.0);
    assert_eq!(r.h.rows_loaded(), 0, "History::rows() is empty");
    assert_eq!(r.row_count(), 0, "the rows model is empty");
    assert!(r.same_model(), "emptied in place, not replaced");
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    // And it fills again on the next open.
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(600.0);
    assert!(r.row_count() > 0 && r.same_model());
}

#[test]
fn a_selection_change_touches_two_rows_and_keeps_the_model() {
    let r = rig(60);
    assert!(r.same_model(), "bound once at connect");
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert!(r.same_model());
    assert_eq!(r.selected_slots().len(), 1);
    let (w0, sel0) = (r.writes(), r.selected_slots());
    r.key(Key::UpArrow);
    r.run(200.0);
    assert!(r.same_model(), "the same model instance: no repeater rebuild");
    let sel1 = r.selected_slots();
    assert_eq!(sel1.len(), 1);
    assert_ne!(sel0, sel1, "the selection moved");
    // The old row is deselected and the new one selected; a day header may also slide in at the top, but nothing else is rewritten.
    let writes = r.writes() - w0;
    assert!((2..=3).contains(&writes), "touched {writes} rows");
    // Plain selection (no scroll needed): exactly the two rows.
    let w1 = r.writes();
    r.key(Key::DownArrow);
    r.run(200.0);
    assert_eq!(r.writes() - w1, 2, "old and new selected rows only");
    assert!(r.same_model());
}

#[test]
fn windowing_slides_without_replacing_the_model() {
    let r = rig(120);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    let len = r.row_count();
    assert_eq!(len, 48, "a fixed slot pool, not the whole list ({} rows)", r.h.rows_loaded());
    assert!(r.h.rows_loaded() > len);
    // Scroll toward older rows a notch at a time: about one row slides out and one in per notch. (A notch where a page
    // lands re-keys every slot, so it is left out of the count.)
    let ev = |dy: f64| ScrollEv { t: r.t.get(), dy, phase: Phase::None, mom: Phase::None, precise: true, alt: false };
    let (mut moved, mut writes, mut paged) = (0.0, 0, 0);
    for _ in 0..30 {
        let (before, w0) = (r.h.snapshot(), r.writes());
        r.h.on_scroll(ev(26.0));
        r.run(120.0);
        let after = r.h.snapshot();
        assert!(r.same_model());
        assert_eq!(r.row_count(), len, "pool size is constant while it slides");
        if after.content_h == before.content_h {
            moved += (before.top - after.top) / 26.0;
            writes += r.writes() - w0;
        } else {
            paged += 1;
        }
    }
    assert!(moved >= 12.0, "it scrolled: {moved} rows ({paged} page loads)");
    assert!(writes as f64 <= moved * 1.5 + 3.0, "{writes} row writes for {moved} rows scrolled");
    // Every shown row sits at its own absolute y, and the rows in the model are distinct.
    let m = r.ui.get_rows();
    let ys: std::collections::HashSet<_> = (0..m.row_count()).map(|i| m.row_data(i).unwrap().y as i64).collect();
    assert_eq!(ys.len(), m.row_count());
}

#[test]
fn clicks_resolve_through_the_slot_map_after_the_window_slid() {
    let r = rig(120);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    let ev = |dy: f64| ScrollEv { t: r.t.get(), dy, phase: Phase::None, mom: Phase::None, precise: true, alt: false };
    for _ in 0..8 {
        r.h.on_scroll(ev(80.0));
        r.run(100.0);
    }
    let m = r.ui.get_rows();
    let slot = (0..m.row_count()).find(|&i| m.row_data(i).unwrap().kind == 1 && m.row_data(i).unwrap().text.as_str() != r.h.snapshot().selected_text.as_deref().unwrap_or("")).unwrap();
    let want = m.row_data(slot).unwrap().text.to_string();
    r.h.on_row_clicked(slot as i32);
    assert_eq!(r.h.snapshot().selected_text.as_deref(), Some(want.as_str()), "slot {slot}");
}

#[test]
fn page_append_anchors_list_top() {
    let r = rig(120);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    let first = r.h.snapshot();
    assert!(first.content_h > 1000.0, "first page loaded: {first:?}");
    // Scroll toward older rows until a page lands; the list top must jump by the added height, not stay put.
    let ev = |dy: f64, phase| ScrollEv { t: r.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false };
    r.h.on_scroll(ev(2.0, Phase::Began));
    let mut paged = None;
    for _ in 0..200 {
        r.run(8.0);
        let before = r.h.snapshot();
        r.h.on_scroll(ev(8.0, Phase::Changed));
        r.run(8.0);
        let after = r.h.snapshot();
        if after.content_h > before.content_h + 1.0 {
            paged = Some((before, after));
            break;
        }
    }
    let (before, after) = paged.expect("a page was requested near the oldest edge");
    let added = after.content_h - before.content_h;
    assert!((added - 50.0 * 26.0).abs() < 60.0, "a page of 50 rows landed above: {added}");
    let shift = after.top - before.top;
    assert!((shift - added).abs() < 40.0, "list top anchored: moved {shift}, content grew {added}");
}

#[test]
fn up_at_the_oldest_loaded_row_pages_and_selects_the_next() {
    let r = rig(120);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(600.0);
    assert_eq!(r.h.snapshot().selected_text.as_deref(), Some("note 119"), "⌥↑ selects the newest");
    for _ in 0..49 {
        r.key(Key::UpArrow);
    }
    assert_eq!(r.h.snapshot().selected_text.as_deref(), Some("note 70"), "the oldest of the first page");
    r.key(Key::UpArrow);
    assert_eq!(r.h.snapshot().selected_text.as_deref(), Some("note 69"), "the page loaded and the selection moved onto it");
}

#[test]
fn down_from_the_newest_row_closes() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(600.0);
    r.key(Key::DownArrow);
    assert!(!r.h.is_open());
    assert_eq!(r.esc.get(), 0);
}

#[test]
fn hide_mid_gesture_then_show_starts_clean() {
    let r = rig(5);
    r.pull(1.0, 90.0, 200.0, false);
    assert!(r.h.snapshot().pulling, "a pull is live");
    assert!(r.ui.get_drawer_h() > 0.0);
    r.h.on_hide();
    r.h.on_show();
    r.run(16.0);
    assert!(!r.h.is_open());
    assert!(!r.h.snapshot().pulling, "no pull pending");
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    assert_eq!(r.row_count(), 0);
    assert_eq!(r.h.rows_loaded(), 0);
    assert!(r.ui.get_ink().iter().all(|i| i.a <= 0.0 || i.w <= 0.0), "indicator gone");
    assert!(!r.ui.get_chev_visible());
}

#[test]
fn hide_mid_settle_then_show_starts_closed() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(60.0);
    assert!(r.ui.get_drawer_h() > 0.0 && (r.ui.get_drawer_h() as f64) < r.h.snapshot().content_h.max(1.0));
    r.h.on_hide();
    r.h.on_show();
    r.run(16.0);
    assert!(!r.h.is_open());
    assert_eq!((r.ui.get_drawer_h(), r.row_count(), r.h.rows_loaded()), (0.0, 0, 0));
}

#[test]
fn pull_needs_the_editor_at_its_top() {
    let r = rig(5);
    r.ui.set_text("line\n".repeat(60).into());
    r.ui.invoke_set_selection(r.ui.get_text().len() as i32, r.ui.get_text().len() as i32);
    assert!(!r.ui.get_editor_at_top());
    r.pull(1.0, 300.0, 200.0, true);
    r.run(800.0);
    assert!(!r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), 0.0, "scrolling up scrolled the editor, not the drawer");
}

#[test]
fn a_deliberate_pull_opens_and_the_armed_edge_clicks_once() {
    let r = rig(5);
    r.pull(1.0, 160.0, 300.0, true);
    r.run(1500.0);
    assert!(r.h.is_open());
    assert!(r.ui.get_drawer_h() > 100.0);
    assert_eq!(r.haptics.get(), 1, "one haptic when the pull armed");
}

#[test]
fn reduce_motion_jumps_open_and_fades_the_list() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(8.0);
    let full = r.ui.get_list_view_h();
    assert!(full > 100.0 && r.ui.get_drawer_h() == full, "g jumped to 1: {} of {}", r.ui.get_drawer_h(), full);
    assert!(r.ui.get_list_alpha() < 1.0, "the list is still fading in");
    r.run(200.0);
    assert_eq!(r.ui.get_list_alpha(), 1.0);
    r.key(Key::Escape);
    r.run(8.0);
    assert_eq!(r.ui.get_drawer_h(), full, "the close fades the list out first");
    r.run(160.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "then the drawer drops");
}

/// Reduce Motion: Esc fades the list out where it was, at the drawer's height, then the drawer drops.
#[test]
fn reduce_motion_close_fades_then_drops() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.h.set_view_cap(100.0); // shorter than the list, so ↑ scrolls it off its newest row
    let log = Rc::new(std::cell::RefCell::new(Vec::new()));
    let l = log.clone();
    r.h.set_active_changed(move |a| l.borrow_mut().push(a));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    let full = r.ui.get_list_view_h();
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha()), (full, 1.0));
    for _ in 0..4 {
        r.key(Key::UpArrow);
    }
    let s = r.h.snapshot();
    assert!(s.top < s.content_h - full as f64 - 1.0, "the list is scrolled off its newest row: {s:?}");
    let top = r.ui.get_list_top();
    r.key(Key::Escape);
    assert!(!r.h.is_open(), "closed at once");
    r.run(8.0);
    assert_eq!(r.ui.get_drawer_h(), full, "the drawer keeps its height");
    assert_eq!(r.ui.get_list_top(), top, "the list stays where it was, not at the newest row");
    r.run(56.0); // 64 ms in
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_top()), (full, top));
    let a = r.ui.get_list_alpha();
    assert!(0.3 < a && a < 0.7, "halfway faded: {a}");
    assert!(r.row_count() > 0, "the rows stay loaded");
    assert_eq!(*log.borrow(), [true], "the window keeps its room");
    r.run(72.0); // 136 ms in
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha(), r.row_count()), (0.0, 1.0, 0), "dropped, rows freed");
    assert_eq!(*log.borrow(), [true, false]);
}

#[test]
fn reduce_close_fade_off_cuts_as_before() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.h.set_config(&MotionConfig::parse("[settle]\nreduce_close_fade = false\n").unwrap());
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    assert!(r.ui.get_drawer_h() > 100.0);
    r.key(Key::Escape);
    r.run(8.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "a cut");
    // With the fade on, a cover's close stays a cut: search or a note comes up over a shut drawer.
    r.h.set_config(&MotionConfig::default());
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    assert!(r.ui.get_drawer_h() > 100.0);
    r.h.cover();
    r.run(8.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "covered: a cut");
}

#[test]
fn a_pull_close_under_reduce_motion_fades_from_where_it_was() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    let full = r.ui.get_list_view_h();
    r.pull(-1.0, 130.0, 100.0, true);
    let lift = r.ui.get_drawer_h();
    assert!(lift > 10.0 && lift < full - 10.0, "the pull moved the edge: {lift} of {full}");
    r.run(8.0);
    assert!(!r.h.is_open(), "the pull closed the drawer");
    for _ in 0..12 {
        let h = r.ui.get_drawer_h();
        assert!((h - lift).abs() <= 1.0, "held at the lift's height while the list fades: {h} vs {lift}");
        r.run(8.0);
    }
    r.run(80.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0);
}

/// Review Focus 3.
#[test]
fn reopening_during_the_close_fade_shows_the_list_again() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    let full = r.ui.get_list_view_h();
    r.key(Key::Escape);
    r.run(40.0);
    let shown = r.ui.get_list_alpha();
    assert!(shown < 1.0, "mid-fade: {shown}");
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(8.0);
    assert!(r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), full);
    assert!(r.ui.get_list_alpha() >= shown, "fades back in from what was shown, no flash: {} < {shown}", r.ui.get_list_alpha());
    r.run(200.0);
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha()), (full, 1.0), "the old fade never drops it");
}

#[test]
fn closing_during_the_open_fade_fades_from_what_was_shown() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(40.0);
    let shown = r.ui.get_list_alpha();
    assert!(0.0 < shown && shown < 1.0, "mid fade-in: {shown}");
    r.key(Key::Escape);
    assert!(r.ui.get_list_alpha() <= shown, "no jump to full: {} > {shown}", r.ui.get_list_alpha());
    r.run(8.0);
    assert!(r.ui.get_list_alpha() < shown, "fading out: {} >= {shown}", r.ui.get_list_alpha());
    r.run(200.0);
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha()), (0.0, 1.0));
}

#[test]
fn covering_during_the_close_fade_cuts_it() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    r.key(Key::Escape);
    r.run(40.0);
    assert!(r.ui.get_drawer_h() > 0.0, "mid-fade");
    r.h.cover();
    assert_eq!(r.ui.get_drawer_h(), 0.0, "search or a note comes up over a shut drawer");
    r.run(8.0);
    assert_eq!((r.ui.get_drawer_h(), r.h.snapshot().g), (0.0, 0.0));
}

/// Review Focus 3.
#[test]
fn pulling_during_the_close_fade_ends_it() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    let full = r.ui.get_list_view_h();
    r.key(Key::Escape);
    r.run(40.0);
    assert!(r.ui.get_drawer_h() == full && r.ui.get_list_alpha() < 1.0, "mid-fade");
    r.pull(1.0, 40.0, 40.0, false);
    assert!(r.h.snapshot().pulling);
    let h = r.ui.get_drawer_h();
    assert!(h > 0.0 && h < full - 10.0, "the drawer follows the pull, not the held height: {h} of {full}");
    assert_eq!(r.ui.get_list_alpha(), 1.0, "the list is shown whole");
}

#[test]
fn an_early_esc_drops_as_soon_as_the_list_is_gone() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(16.0);
    let full = r.ui.get_list_view_h();
    let shown = r.ui.get_list_alpha();
    assert!(0.1 < shown && shown < 0.2, "barely faded in: {shown}");
    r.key(Key::Escape);
    r.run(8.0);
    assert_eq!(r.ui.get_drawer_h(), full, "still fading out");
    r.run(16.0); // 24 ms in: past `shown` x 120 ms, at the open fade's rate
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha()), (0.0, 1.0), "no blank drawer held for the full fade");
}

/// Review Focus 5: an endless fade is clamped to 400 ms, so both fades end and the clock goes idle.
#[test]
fn an_endless_fade_setting_still_ends() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.h.set_config(&MotionConfig::parse("[settle]\nreduce_fade_ms = inf\n").unwrap());
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(500.0);
    assert_eq!(r.ui.get_list_alpha(), 1.0, "faded in");
    r.key(Key::Escape);
    r.run(500.0);
    assert_eq!((r.ui.get_drawer_h(), r.ui.get_list_alpha()), (0.0, 1.0), "faded out and dropped");
    assert!(!r.h.s.borrow().busy, "no more frames");
}

#[test]
fn publish_feeds_label_print_from_the_config() {
    let r = rig(5);
    r.run(8.0);
    assert_eq!(r.ui.get_label_print(), 6.0);
    for (v, want) in [(0.0, 0.0), (30.0, 24.0)] {
        r.h.set_config(&MotionConfig::parse(&format!("[settle]\nlabel_print_px = {v:?}\n")).unwrap());
        r.run(8.0);
        assert_eq!(r.ui.get_label_print(), want, "label_print_px = {v}");
    }
}

/// At a fractional scale the snap rounds a whole list height down by under a device pixel: that is seated.
#[test]
fn a_sub_pixel_gap_at_rest_prints_the_label_whole() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(30);
    r.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.25 });
    r.h.set_view_cap(301.0); // 376.25 device px rounds to 376: 300.8
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    let gap = r.ui.get_list_view_h() - r.ui.get_drawer_h();
    assert!(gap > 0.0 && gap < 0.8, "a sub-pixel gap at rest: {gap}");
    let text = ElementHandle::find_by_element_id(&r.ui, "HistoryList::sticky-text").next().expect("the pinned label");
    assert_eq!(text.computed_opacity(), 1.0, "the band and the label print whole");
}

/// Review Focus 3.
#[test]
fn hiding_during_the_close_fade_starts_clean() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(200.0);
    r.key(Key::Escape);
    r.run(40.0);
    assert!(r.ui.get_drawer_h() > 0.0 && r.ui.get_list_alpha() < 1.0, "mid-fade");
    r.h.on_hide();
    r.h.on_show();
    let state = |r: &Rig| (r.ui.get_drawer_h(), r.ui.get_list_alpha(), r.row_count(), r.h.snapshot().g);
    assert_eq!(state(&r), (0.0, 1.0, 0, 0.0));
    for _ in 0..25 {
        r.run(8.0);
        assert_eq!(state(&r), (0.0, 1.0, 0, 0.0), "nothing of the fade comes back");
    }
}

#[test]
fn reduce_motion_pull_open_does_not_flash() {
    let r = rig(5);
    r.h.set_reduce_motion(true);
    r.pull(1.0, 160.0, 300.0, true);
    assert!(r.ui.get_list_alpha() >= 1.0, "visible during the pull");
    for _ in 0..60 {
        r.run(8.0);
        assert_eq!(r.ui.get_list_alpha(), 1.0, "never dips to 0 and fades back");
    }
    assert!(r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), r.ui.get_list_view_h());
}

#[test]
fn a_tune_reload_does_not_undo_a_user_setting() {
    let r = rig(0);
    r.h.set_overrides(Overrides { results_ceiling: Some("push"), ..Default::default() });
    r.h.set_config(&MotionConfig::default());
    assert_eq!(r.h.results_ceiling(), Some(crate::sizer::ResultsCeiling::Push));
}

#[test]
fn the_settings_jump_follows_a_tune_reload() {
    let r = rig(0);
    assert_eq!(r.h.settings_jump(), Some(crate::motion::config::SettingsCfg::default().jump()));
    r.h.set_overrides(Overrides { haptic: Some(false), ..Default::default() });
    r.h.set_config(&MotionConfig::parse("[settings]\njump_stiff = 300\njump_damp = 20\n").unwrap());
    assert_eq!(r.h.settings_jump(), Some(crate::motion::prim::Spring { k: 300.0, c: 20.0 }));
}

#[test]
fn reduce_override_sticks_across_shows() {
    let r = rig(0);
    r.h.set_reduce_override(Some(true));
    r.h.on_show();
    assert!(r.h.reduce_motion());
}

#[test]
fn tune_save_writes_the_file_values_not_the_user_overrides() {
    let r = rig(0);
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("motion.toml");
    r.h.enable_tune(path.clone());
    r.h.set_overrides(Overrides { results_ceiling: Some("push"), haptic: Some(false), scrub_multiplier: Some(3.0), max_list_h: 300.0 });
    assert!(r.h.tune_key(0));
    assert_eq!(MotionConfig::parse(&std::fs::read_to_string(&path).unwrap()).unwrap(), MotionConfig::default(), "motion.toml stays the dev file");
    assert_eq!(r.h.config().views.results_ceiling, "push", "the live config keeps the override");
}

#[test]
fn enter_and_down_without_a_selection_reach_the_editor() {
    let r = rig(5);
    r.pull(1.0, 160.0, 300.0, true);
    r.run(1200.0);
    assert!(r.h.is_open() && r.h.snapshot().selected_text.is_none(), "a trackpad open leaves no selection");
    assert!(!r.nav.on_key(NavKey::Enter, false), "Return is the editor's");
    assert!(!r.nav.on_key(NavKey::Down, false), "so is down");
    assert!(r.h.is_open());
    // ↑ selects the newest; now Enter is consumed (a plain note: no-op) and down is ours.
    assert!(r.nav.on_key(NavKey::Up, false));
    assert!(r.h.snapshot().selected_text.is_some());
    assert!(r.nav.on_key(NavKey::Enter, false));
}

#[test]
fn empty_history_opens_to_its_own_height_with_the_empty_state() {
    let r = rig(0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert!(r.ui.get_drawer_h() > 20.0);
    assert!(r.ui.get_empty_history());
    let _ = &r.st;
}

#[test]
fn reveal_keeps_the_selection_clear_of_the_sticky_header() {
    // Below the viewport: scroll just enough to show the row's end.
    assert_eq!(reveal_top(0.0, 420.0, 500.0, 26.0), 106.0);
    // Above it, or under the 24 px sticky header: the header's height stays clear.
    assert_eq!(reveal_top(300.0, 420.0, 100.0, 26.0), 76.0);
    assert_eq!(reveal_top(100.0, 420.0, 110.0, 26.0), 86.0, "a row right at the top is pushed below the header");
    assert_eq!(reveal_top(300.0, 420.0, 10.0, 26.0), 0.0, "never above the oldest edge");
    // Already comfortably visible: unchanged.
    assert_eq!(reveal_top(100.0, 420.0, 300.0, 26.0), 100.0);
}

// ---- Task 8: scrub callout ----

#[test]
fn scrub_label_tracks_center_row() {
    let r = rig(0);
    let base = chrono::Local::now().fixed_offset();
    for d in 0..6 {
        let at = base - chrono::Duration::days(d);
        let n = service::save_logic(&r.st, &format!("day {d}"), None, false, &[], at).unwrap();
        service::index_saved(&r.st, &n.rel);
    }
    let mut h = History::new();
    h.set_first_page(service::recent_logic(&r.st, None, 50).unwrap(), vec![], 50, base);
    let heads: Vec<_> = h.rows().iter().filter(|x| x.kind == RowKind::Header).map(|x| (x.y, x.label.clone())).collect();
    assert_eq!(heads.len(), 6);
    let view = 120.0;
    for (y, label) in &heads {
        // The viewport centered 10 px into the day: that day's label.
        assert_eq!(&scrub_label(&h, y + 10.0 - view / 2.0, view), label);
    }
    let all: std::collections::HashSet<_> = heads.iter().map(|(_, l)| l.clone()).collect();
    assert_eq!(all.len(), 6, "each day has its own label");
    assert_eq!(scrub_label(&History::new(), 0.0, view), "", "nothing loaded: no label");
    // The callout rides with the scroll position: top of the viewport at the oldest edge, bottom at the newest.
    assert_eq!(scrub_y(0.0, 300.0, 420.0), 0.0);
    assert_eq!(scrub_y(300.0, 300.0, 420.0), 420.0 - SCRUB_H);
    assert_eq!(scrub_y(150.0, 300.0, 420.0), (420.0 - SCRUB_H) / 2.0);
    assert_eq!(scrub_y(5.0, 0.0, 100.0), 0.0, "nothing to scroll: no divide by zero");
}

#[test]
fn scrub_fades_after_delay() {
    // Pure: full until the delay, then linear over fade_ms, then gone.
    assert_eq!(scrub_alpha(1000.0, 1000.0, 400.0, 200.0), 1.0);
    assert_eq!(scrub_alpha(1400.0, 1000.0, 400.0, 200.0), 1.0);
    assert!((scrub_alpha(1500.0, 1000.0, 400.0, 200.0) - 0.5).abs() < 1e-6);
    assert_eq!(scrub_alpha(1600.0, 1000.0, 400.0, 200.0), 0.0);
    assert_eq!(scrub_alpha(1100.0, 1000.0, 400.0, 0.0), 1.0, "zero fade is a cut at the delay");
    assert_eq!(scrub_alpha(1401.0, 1000.0, 400.0, 0.0), 0.0);

    // Wired: ⌥-scrolling the open list shows the callout; it holds, then fades.
    let r = rig(60);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert_eq!(r.ui.get_scrub_alpha(), 0.0, "no scrub yet");
    let ev = |dy| ScrollEv { t: r.t.get(), dy, phase: Phase::None, mom: Phase::None, precise: true, alt: true };
    r.h.on_scroll(ev(-60.0));
    r.run(16.0);
    assert_eq!(r.ui.get_scrub_alpha(), 1.0);
    assert!(!r.ui.get_scrub_label().is_empty());
    r.run(300.0);
    assert_eq!(r.ui.get_scrub_alpha(), 1.0, "held through the delay");
    r.run(200.0);
    let mid = r.ui.get_scrub_alpha();
    assert!(mid > 0.0 && mid < 1.0, "fading: {mid}");
    r.run(300.0);
    assert_eq!(r.ui.get_scrub_alpha(), 0.0);
    // Without ⌥ nothing shows.
    r.h.on_scroll(ScrollEv { alt: false, ..ev(-60.0) });
    r.run(16.0);
    assert_eq!(r.ui.get_scrub_alpha(), 0.0);
}

// ---- Task 8: tune mode ----

fn write_toml(p: &std::path::Path, text: &str, secs: u64) {
    std::fs::write(p, text).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_000_000 + secs)).unwrap();
}

#[test]
fn tune_mode_reloads_flags_bad_files_saves_and_toggles_the_hud() {
    let r = rig(5);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("Notrino").join("motion.toml");
    // Not in tune mode: keys are not consumed, nothing is written, the HUD never shows.
    assert!(!r.h.tune_key(0) && !r.h.tune_key(1));
    assert!(!p.exists() && !r.ui.get_tune_hud_visible());

    r.h.enable_tune(p.clone());
    assert!(r.h.tune_key(0), "⌘S is ours in tune mode");
    assert!(p.exists(), "⌘S created the directory and wrote the live config");
    let saved = std::fs::read_to_string(&p).unwrap();
    assert_eq!(saved, MotionConfig::default().render());

    write_toml(&p, "[edge]\ncommit_px = 90.0\n", 1);
    r.h.tune_poll();
    assert_eq!(r.h.config().edge.commit_px, 90.0, "hot reload applied");
    assert!(!r.ui.get_tune_hud_visible());

    write_toml(&p, "[edge]\ncommit_px = \n", 2);
    r.h.tune_poll();
    assert_eq!(r.h.config().edge.commit_px, 90.0, "bad file keeps the previous values");
    assert!(r.ui.get_tune_hud_visible(), "and says so even with the HUD off");
    assert!(r.ui.get_tune_hud().contains("motion.toml error — kept previous values"));
    write_toml(&p, "[edge]\ncommit_px = 80.0\n", 3);
    r.h.tune_poll();
    assert_eq!(r.h.config().edge.commit_px, 80.0);
    assert!(!r.ui.get_tune_hud_visible(), "a good file clears the error");

    // ⌘D: a one-line HUD with the last reason and progress.
    r.h.tune_key(1);
    r.pull(1.0, 60.0, 100.0, false);
    r.run(16.0);
    assert!(r.ui.get_tune_hud_visible());
    let hud = r.ui.get_tune_hud().to_string();
    assert!(hud.contains("pulling") && hud.contains('%'), "{hud}");
    r.h.tune_key(1);
    assert!(!r.ui.get_tune_hud_visible());
}

#[test]
fn tune_save_refuses_a_broken_file_and_clears_the_error_after_a_good_write() {
    let r = rig(5);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("Notrino").join("motion.toml");
    r.h.enable_tune(p.clone());
    r.h.tune_key(0);
    write_toml(&p, "[edge]\ncommit_px = \n", 1);
    r.h.tune_poll();
    assert!(r.ui.get_tune_hud_visible(), "red after the parse error");
    // ⌘S must not clobber the half-edited file with the live values.
    assert!(r.h.tune_key(0));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "[edge]\ncommit_px = \n");
    assert_eq!(r.ui.get_tune_hud().as_str(), "motion.toml has errors — fix or delete it before ⌘S");
    assert!(r.ui.get_tune_hud_visible());
    // Fixing the file clears it; a successful ⌘S writes and leaves no error.
    write_toml(&p, "[edge]\ncommit_px = 90.0\n", 2);
    r.h.tune_poll();
    assert!(!r.ui.get_tune_hud_visible());
    r.h.tune_key(0);
    assert_eq!(std::fs::read_to_string(&p).unwrap(), r.h.config().render());
    assert!(!r.ui.get_tune_hud_visible(), "no stale error after a good write");
    // A missing file is fine to create.
    std::fs::remove_file(&p).unwrap();
    r.h.tune_key(0);
    assert!(p.exists());
}

#[test]
fn tune_hud_reports_ignored_keys_and_unknown_names() {
    let r = rig(5);
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("motion.toml");
    r.h.enable_tune(p.clone());
    write_toml(&p, "[edge]\ncommit_pxx = 90.0\ngain = 2.0\n[settle]\nkind = \"sprng\"\n", 1);
    r.h.tune_poll();
    assert_eq!(r.h.config().edge.gain, 2.0, "the good keys still apply");
    assert!(r.ui.get_tune_hud_visible(), "shown even with the HUD off");
    let hud = r.ui.get_tune_hud().to_string();
    assert!(hud.contains("edge.commit_pxx") && hud.contains("+1 more"), "{hud}");
    write_toml(&p, "[edge]\ngain = 2.0\n", 2);
    r.h.tune_poll();
    assert!(!r.ui.get_tune_hud_visible(), "a clean file clears the notice");
}

// ---- Task 8: recording ----

#[test]
fn scroll_events_reach_the_recorder() {
    let r = rig(5);
    let d = tempfile::tempdir().unwrap();
    r.h.set_recorder(Some(crate::motion::record::Recorder::new(d.path().to_path_buf())));
    r.pull(1.0, 60.0, 100.0, true);
    r.h.set_recorder(None); // dropping flushes
    let files: Vec<_> = std::fs::read_dir(d.path()).unwrap().collect();
    assert_eq!(files.len(), 1);
}

// ---- Task 8: carried fixes (R19) ----

#[test]
fn momentum_never_loads_the_list() {
    let r = rig(5);
    let mom = |dy| ScrollEv { t: r.t.get(), dy, phase: Phase::None, mom: Phase::Changed, precise: true, alt: false };
    for _ in 0..10 {
        r.run(8.0);
        r.h.on_scroll(mom(20.0));
    }
    r.run(100.0);
    assert_eq!(r.h.rows_loaded(), 0, "a momentum tail does not load rows");
    // A finger start does.
    r.h.on_scroll(ScrollEv { t: r.t.get(), dy: 2.0, phase: Phase::Began, mom: Phase::None, precise: true, alt: false });
    assert!(r.h.rows_loaded() > 0);
}

#[test]
fn a_failing_page_load_stops_asking() {
    let r = rig(60);
    let calls = Rc::new(Cell::new(0));
    let c = calls.clone();
    r.h.set_pager(move |_| {
        c.set(c.get() + 1);
        Err(crate::error::AppError::new(crate::error::Op::Index, crate::error::Cause::Other).because("disk on fire"))
    });
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    for _ in 0..60 {
        r.chord(&[Key::Alt], Key::UpArrow); // walk to the oldest loaded row, then on
    }
    r.run(500.0);
    assert_eq!(calls.get(), 1, "one failed attempt, then no retry");
    // Scrolling to the top (PageWanted from the machine) does not retry either.
    let ev = |dy| ScrollEv { t: r.t.get(), dy, phase: Phase::None, mom: Phase::None, precise: true, alt: false };
    for _ in 0..20 {
        r.h.on_scroll(ev(80.0));
        r.run(16.0);
    }
    r.run(500.0);
    assert_eq!(calls.get(), 1);
    // The failed read counted against the index: two more failures in a row raise its line.
    r.st.health.failed(crate::health::Area::Index);
    assert_eq!(r.st.health.line(), None);
    r.st.health.failed(crate::health::Area::Index);
    assert_eq!(r.st.health.line().as_deref(), Some("Search isn't up to date · Nōtrino keeps retrying"));
}

#[test]
fn enter_on_a_plain_note_is_a_no_op_not_a_newline() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.ui.set_text("half-written".into());
    r.ui.invoke_set_selection(3, 3);
    assert!(r.h.is_open());
    r.key(Key::Return);
    assert_eq!(r.ui.get_text(), "half-written", "no newline typed into the editor");
    assert!(r.h.is_open(), "and nothing else happened");
}

#[test]
fn a_zero_dy_began_then_a_changed_pull_still_loads() {
    let r = rig(5);
    let ev = |dy, phase| ScrollEv { t: r.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false };
    r.h.on_scroll(ev(0.0, Phase::Began));
    assert_eq!(r.h.rows_loaded(), 0, "nothing pulled yet");
    r.run(8.0);
    r.h.on_scroll(ev(12.0, Phase::Changed));
    assert!(r.h.rows_loaded() > 0, "the first Changed with dy > 0 loads the list");
}

fn selected_visible(r: &Rig) -> bool {
    let s = r.h.s.borrow();
    let y = s.hist.selected().map(|row| row.y).expect("a selection");
    y >= s.top - 0.5 && y + ROW_H <= s.top + s.view_h + 0.5
}

#[test]
fn view_cap_caps_the_drawer_viewport() {
    let r = rig(30);
    r.h.set_view_cap(250.0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    assert!(r.h.is_open());
    assert_eq!(r.ui.get_list_view_h(), 250.0);
    assert!(r.ui.get_drawer_h() <= 250.0 + 0.01, "{}", r.ui.get_drawer_h());
    assert!(selected_visible(&r));
}

#[test]
fn a_large_cap_changes_nothing() {
    let r = rig(30);
    r.h.set_view_cap(5000.0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    let uncapped = {
        let s = r.h.s.borrow();
        s.hist.content_h().min(s.cfg.edge.view_px)
    };
    assert_eq!(r.ui.get_list_view_h() as f64, uncapped);
    assert_eq!(r.ui.get_drawer_h(), r.ui.get_list_view_h());
}

#[test]
fn shrinking_the_cap_keeps_a_visible_selection_visible() {
    let r = rig(30);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    let full = r.ui.get_list_view_h();
    assert!(full > 250.0);
    for _ in 0..4 {
        r.key(Key::UpArrow); // select older rows
        r.run(200.0);
    }
    assert!(selected_visible(&r));
    r.h.set_view_cap(120.0);
    r.run(400.0);
    assert_eq!(r.ui.get_list_view_h(), 120.0);
    assert!(r.h.is_open());
    assert!(selected_visible(&r), "top {} view {}", r.h.snapshot().top, r.ui.get_list_view_h());
    r.h.set_view_cap(f64::INFINITY); // and it grows back
    r.run(400.0);
    assert_eq!(r.ui.get_list_view_h(), full);
}

#[test]
fn the_drawer_gate_caps_drawer_h_and_lowering_it_applies_at_once() {
    let r = rig(30);
    r.h.set_drawer_gate(0.0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    assert!(r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), 0.0, "gated shut: the list does not show");
    r.h.set_drawer_gate(100.0);
    r.run(16.0);
    assert_eq!(r.ui.get_drawer_h(), 100.0);
    r.h.set_drawer_gate(40.0);
    assert_eq!(r.ui.get_drawer_h(), 40.0, "no frame needed to lower it");
    r.h.set_drawer_gate(f64::INFINITY);
    r.run(16.0);
    assert_eq!(r.ui.get_drawer_h(), r.ui.get_list_view_h());
}

/// ⌥↑ while the window has no room yet: the settle waits for it, then starts from the edge (not 48 ms in).
#[test]
fn a_gated_key_open_starts_from_the_edge() {
    let r = rig(30);
    r.h.set_drawer_gate(0.0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(40.0);
    assert_eq!(r.h.snapshot().g, 0.0, "the settle waits while the gate is shut");
    r.h.set_drawer_gate(f64::INFINITY);
    r.run(8.0);
    let h = r.ui.get_drawer_h();
    assert!(h > 0.0 && h < 10.0, "one frame from the edge: {h} px");
}

/// ⌥↑, then 8 ms frames until the drawer is fully open: (ms from the key, every `drawer_h` on the way).
fn open_frames(r: &Rig) -> (f64, Vec<f32>) {
    let t0 = r.t.get();
    r.chord(&[Key::Alt], Key::UpArrow);
    let mut hs = vec![r.ui.get_drawer_h()];
    while r.ui.get_drawer_h() != r.ui.get_list_view_h() {
        r.run(8.0);
        hs.push(r.ui.get_drawer_h());
        assert!(r.t.get() - t0 < 2000.0, "never fully open: {hs:?}");
    }
    (r.t.get() - t0, hs)
}

#[test]
fn an_open_lands_on_whole_pixels_and_sooner() {
    let r = rig(30);
    let (t, hs) = open_frames(&r);
    assert!(hs.iter().all(|h| h.fract() == 0.0), "the test window's scale is 1: {hs:?}");
    // 336: the rig's key tick is the machine's first, so the idle-tick rule leaves it.
    assert!((300.0..=350.0).contains(&t), "{t} ms");
}

/// Each frame's step of `drawer_h`, px: (the steps of the last 50 ms without the last one, the last one).
fn tail_steps(hs: &[f32]) -> (Vec<f64>, f64) {
    let steps: Vec<f64> = hs.windows(2).map(|w| f64::from(w[1] - w[0])).collect();
    let n = steps.len();
    (steps[n - 7..n - 1].to_vec(), steps[n - 1])
}

/// The old values through `set_config` (a tune reload): the old length, the old crawl and the old tick.
#[test]
fn the_old_settle_values_restore_the_old_length() {
    let r = rig(30);
    r.h.set_config(&MotionConfig::parse("[settle]\ndamping = 29\nrest_px = 0\nland_px_s = 0\nsnap_px = false\n").unwrap());
    let (t, hs) = open_frames(&r);
    assert!((480.0..=535.0).contains(&t), "{t} ms (520 on the 8 ms grid)");
    let (tail, last) = tail_steps(&hs);
    assert!(tail.iter().any(|&s| s < 0.3), "crawls: {tail:?}");
    assert!(last >= 1.5, "ticks into place: {last} px");
}

/// A fresh machine (every show) takes its landing from the config: the last 50 ms move at `land_px_s`.
#[test]
fn a_fresh_machine_takes_the_landing_from_the_config() {
    let r = rig(30);
    r.h.set_config(&MotionConfig::parse("[settle]\ndamping = 29\nsnap_px = false\n").unwrap());
    r.h.on_show();
    let (_, hs) = open_frames(&r);
    let (tail, last) = tail_steps(&hs);
    assert!(tail.iter().all(|s| (0.45..=0.55).contains(s)), "60 px/s in 8 ms frames, 0.48 px: {tail:?}");
    assert!(last <= 0.6, "no tick: {last} px");
}

/// At a fractional scale the snap can round up: it never publishes more than the gate or the list's height.
#[test]
fn the_snap_never_passes_the_gate_or_the_list() {
    let r = rig(30);
    r.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    r.h.set_drawer_gate(101.0); // 151.5 device px rounds to 152: 101.33
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    assert!(r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), 101.0, "at the gate");
    r.h.set_drawer_gate(f64::INFINITY);
    r.h.set_view_cap(101.0);
    r.run(1500.0);
    assert_eq!(r.ui.get_list_view_h(), 101.0);
    assert_eq!(r.ui.get_drawer_h(), 101.0, "at the list's height");
}

#[test]
fn snap_px_off_publishes_fractions() {
    let r = rig(30);
    r.h.set_config(&MotionConfig::parse("[settle]\nsnap_px = false\n").unwrap());
    let (_, hs) = open_frames(&r);
    assert!(hs.iter().any(|h| h.fract() != 0.0), "{hs:?}");
}

#[test]
fn active_changed_follows_pull_open_and_settle() {
    let r = rig(30);
    let log = Rc::new(std::cell::RefCell::new(Vec::new()));
    let l = log.clone();
    r.h.set_active_changed(move |a| l.borrow_mut().push(a));
    r.chord(&[Key::Alt], Key::UpArrow);
    assert_eq!(*log.borrow(), [true], "active from the key, before any frame");
    r.run(1500.0);
    r.key(Key::Escape);
    assert_eq!(*log.borrow(), [true], "closing is still active");
    r.run(1500.0);
    assert_eq!(*log.borrow(), [true, false], "idle once fully shut");
    // A pull that springs back is active too, though it never opens.
    r.pull(1.0, 30.0, 80.0, true);
    r.run(1500.0);
    assert!(!r.h.is_open());
    assert_eq!(*log.borrow(), [true, false, true, false]);
}

// ---- File safety: stable ids ----

#[test]
fn a_draft_mark_survives_an_outside_edit_of_a_note_without_front_matter() {
    let r = rig(0);
    let p = r.st.store.root().join("plain.md");
    std::fs::write(&p, "plain words\n").unwrap();
    service::index_saved(&r.st, std::path::Path::new("plain.md"));
    let n = service::recent_logic(&r.st, None, 5).unwrap().remove(0);
    let t = service::NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
    assert!(matches!(service::keep_draft_logic(&r.st, "half", Some(&t), Some(notrino_core::drafts::DraftMode::Edit), Some("h"), chrono::Local::now().fixed_offset()), service::Kept::Folder));
    // The outside edit lands seconds later: an id taken from the modified time would change with it.
    let before = std::fs::metadata(&p).unwrap().modified().unwrap();
    std::fs::write(&p, "plain words, edited outside\n").unwrap();
    std::fs::File::options().write(true).open(&p).unwrap().set_modified(before + std::time::Duration::from_secs(5)).unwrap();
    service::index_saved(&r.st, std::path::Path::new("plain.md"));
    r.h.open(false);
    assert!(r.h.s.borrow().hist.rows().iter().any(|row| row.key == format!("n:{}", n.id) && row.draft_mark));
}

// ---- File safety: outside changes ----

/// The selected row's key and its offset from the list top.
fn selected_at(r: &Rig) -> (String, f64) {
    let s = r.h.s.borrow();
    let row = s.hist.selected().unwrap();
    (row.key.clone(), row.y - s.top)
}

/// A note saved `ago` seconds back and indexed, without the panel hearing of it (as the watcher would index it).
fn outside(r: &Rig, text: &str, ago: i64) {
    let s = service::save_logic(&r.st, text, None, false, &[], chrono::Local::now().fixed_offset() - chrono::Duration::seconds(ago)).unwrap();
    service::index_saved(&r.st, &s.rel);
}

/// Opens the list on the newest row and steps two rows older.
fn open_and_select(r: &Rig) {
    r.h.open(true);
    r.run(500.0);
    r.key(Key::UpArrow);
    r.key(Key::UpArrow);
    r.run(300.0);
}

#[test]
fn an_outside_change_reloads_the_open_list_and_keeps_the_selected_row_in_place() {
    // Taller than the viewport, so the list top has room to hold the row.
    let r = rig(30);
    open_and_select(&r);
    let (key, off) = selected_at(&r);
    let n = r.h.rows_loaded();
    // Older than every rig note, so it lands above the selection and moves its `y`.
    outside(&r, "outside", 60);
    r.h.notes_changed();
    r.run(300.0);
    let (key2, off2) = selected_at(&r);
    assert_eq!((key2, r.h.rows_loaded()), (key, n + 1));
    assert!((off2 - off).abs() < 0.5, "{off} → {off2}");
    assert!(r.h.is_open());
}

/// A list shorter than the viewport has no room to scroll: the drawer grows instead, and the selected row keeps its
/// distance from the compose card (the list's bottom edge).
#[test]
fn an_outside_change_in_a_short_list_keeps_the_selected_row_over_the_card() {
    let r = rig(12);
    open_and_select(&r);
    let from_bottom = |r: &Rig| {
        let s = r.h.s.borrow();
        s.top + s.view_h - s.hist.selected().unwrap().y
    };
    let (key, d) = (selected_at(&r).0, from_bottom(&r));
    let n = r.h.rows_loaded();
    outside(&r, "outside", 30);
    r.h.notes_changed();
    r.run(300.0);
    assert_eq!((selected_at(&r).0, r.h.rows_loaded()), (key, n + 1));
    assert!((from_bottom(&r) - d).abs() < 0.5, "{d} → {}", from_bottom(&r));
}

#[test]
fn an_outside_change_with_the_list_shut_loads_nothing() {
    let r = rig(3);
    r.h.notes_changed();
    assert_eq!(r.h.rows_loaded(), 0);
}

/// Under a note or search the kept rows reload too: uncovering shows the new row with the selection where it was.
#[test]
fn an_outside_change_under_a_cover_reloads_the_kept_rows() {
    let r = rig(30);
    open_and_select(&r);
    let (key, off) = selected_at(&r);
    let n = r.h.rows_loaded();
    r.h.cover();
    r.run(1200.0);
    outside(&r, "outside", 60);
    r.h.notes_changed();
    assert_eq!(r.h.rows_loaded(), n + 1, "reloaded while covered");
    r.h.uncover();
    r.run(1200.0);
    let (key2, off2) = selected_at(&r);
    assert_eq!(key2, key);
    assert!((off2 - off).abs() < 0.5, "{off} → {off2}");
}

#[test]
fn an_outside_removal_of_the_selected_note_keeps_the_list_open() {
    let r = rig(12);
    open_and_select(&r);
    let n = r.h.rows_loaded();
    let rel = r.h.s.borrow().hist.selected_note().unwrap().rel_path.clone();
    std::fs::remove_file(r.st.store.root().join(&rel)).unwrap();
    r.st.index().remove(std::path::Path::new(&rel)).unwrap();
    r.h.notes_changed();
    r.run(300.0);
    assert!(r.h.is_open());
    assert_eq!(r.h.rows_loaded(), n - 1);
    assert!(r.h.s.borrow().hist.selected().is_none());
}

// ---- the indicator's drawing ----

/// The motion defaults with the indicator under preset `name` ("shutter" | "dash" | "custom"), or a former preset's
/// `custom` config (`former_preset`: "today", "tight-split", "tight-leash", "shutter-vertex").
fn preset(r: &Rig, name: &str) {
    let mut cfg = keyed();
    match name {
        "shutter" | "dash" | PRESET_CUSTOM => cfg.indicator.preset = name.into(),
        _ => cfg.indicator = crate::motion::config::former_preset(name),
    }
    cfg.indicator.preset_keys = true;
    r.h.set_config(&cfg);
}

/// `f` on a fresh `rig(notes)` with the indicator under preset `name`, in a thread of its own: a thread holds one
/// Slint platform, so one rig.
fn fresh<T: Send + 'static>(notes: usize, name: &'static str, f: impl FnOnce(&Rig) -> T + Send + 'static) -> T {
    std::thread::spawn(move || {
        let r = rig(notes);
        preset(&r, name);
        f(&r)
    })
    .join()
    .expect("the rig's thread")
}

#[test]
fn today_publishes_what_it_always_did() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(5);
    preset(&r, "today");
    let check = |r: &Rig| {
        assert!(!r.ui.get_chev_butt(), "square ends");
        assert!(!r.ui.get_chev_dot(), "no point");
        assert!(r.ui.get_ink().row_count() <= 2, "at most the line's two halves: {}", r.ui.get_ink().row_count());
        assert_eq!(ElementHandle::find_by_element_id(&r.ui, "Indicator::dot").count(), 0, "no point drawn");
    };
    r.pull_each(1.0, 130.0, 300.0, false, &check);
    r.run_each(200.0, &check);
    assert!(r.ui.get_chev_visible(), "armed: the chevron shows");
}

#[test]
fn tight_publishes_butt_caps() {
    let r = rig(5);
    preset(&r, "tight-split");
    let seen = Cell::new(false);
    let check = |r: &Rig| {
        if r.ui.get_chev_visible() {
            seen.set(true);
            assert!(r.ui.get_chev_butt(), "flat ends while the chevron shows");
        }
    };
    r.pull_each(1.0, 130.0, 300.0, false, &check);
    r.run_each(200.0, &check);
    assert!(seen.get(), "the chevron showed");
}

#[test]
fn shutter_publishes_three_pieces_then_the_fold() {
    let (pieces, chev) = fresh(5, "shutter", |r| {
        r.pull(1.0, 95.0, 300.0, false);
        r.run(200.0);
        (r.ui.get_ink().row_count(), r.ui.get_chev_visible())
    });
    assert_eq!(pieces, 3, "the Keystone: two flanks and the bar");
    assert!(!chev, "not armed");

    let (visible, len, angle, butt) = fresh(5, "shutter", |r| {
        r.pull(1.0, 130.0, 300.0, false);
        r.run(200.0);
        (r.ui.get_chev_visible(), r.ui.get_chev_len(), r.ui.get_chev_angle(), r.ui.get_chev_butt())
    });
    assert!(visible, "armed");
    assert_eq!((len, angle), (1.0, 35.0), "folded whole");
    assert!(butt, "flat ends");
}

#[test]
fn dash_reaches_the_ui() {
    let (pieces, alphas, chev) = fresh(5, "dash", |r| {
        r.pull(1.0, 100.0, 300.0, false);
        r.run(200.0);
        let ink = r.ui.get_ink();
        (ink.row_count(), ink.iter().map(|i| i.a).collect::<Vec<_>>(), r.ui.get_chev_visible())
    });
    assert_eq!(pieces, 27, "13 dashes a side and the center one");
    assert!(alphas.iter().all(|a| (a - 0.55).abs() < 1e-6), "the line's alpha: {alphas:?}");
    assert!(!chev, "not armed");

    let (armed, ended, busy) = fresh(5, "dash", |r| {
        r.pull(1.0, 130.0, 300.0, false);
        r.run(200.0);
        let ui = &r.ui;
        let armed = (ui.get_ink().row_count(), ui.get_chev_visible(), ui.get_chev_angle(), ui.get_chev_butt());
        r.h.on_scroll(r.finger(0.0, Phase::Ended));
        r.run(900.0);
        let ended = (r.h.is_open(), r.ui.get_ink().iter().any(|i| i.a > 0.0), r.ui.get_chev_visible());
        r.run(1500.0);
        (armed, ended, r.h.s.borrow().busy)
    });
    assert_eq!(armed, (0, true, 35.0, true), "armed: (pieces, chevron, angle, flat ends)");
    assert_eq!(ended, (true, false, false), "committed: (open, ink, chevron)");
    assert!(!busy, "the clock stopped");
}

#[test]
fn the_vertex_point_is_drawn_while_armed() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(5);
    preset(&r, "shutter-vertex");
    r.pull(1.0, 130.0, 300.0, false);
    r.run(200.0);
    assert!(r.ui.get_chev_dot(), "armed: the point is on");
    let dots: Vec<_> = ElementHandle::find_by_element_id(&r.ui, "Indicator::dot").collect();
    assert_eq!(dots.len(), 1, "one point");
    let (at, size) = (dots[0].absolute_position(), dots[0].size());
    assert_eq!((size.width, size.height), (5.0, 5.0), "1.33 × the 4 px stroke, in whole px at scale 1");
    let ind = ElementHandle::find_by_element_type_name(&r.ui, "Indicator").next().expect("the indicator");
    let (hinge, card) = (ind.absolute_position(), ind.size());
    let mid = at.x + size.width / 2.0;
    assert!((mid - (hinge.x + card.width / 2.0)).abs() < 1e-3, "centered on the card: {mid} in {card:?} at {hinge:?}");
    // the apex of the Path `Indicator` draws (an open ^, so up from the hinge)
    let ui = &r.ui;
    let apex = -(ui.get_chev_w() / 2.0) * ui.get_chev_len() * ui.get_chev_angle().to_radians().sin() / 2.0 - ui.get_chev_lift();
    assert!(apex < -1.0 && (ui.get_chev_dot_y() - apex).abs() < 1e-4, "published on the apex: {} vs {apex}", ui.get_chev_dot_y());
    let y = at.y + size.height / 2.0 - hinge.y;
    assert!((y - apex).abs() < 1e-3, "drawn on the apex: {y} vs {apex}");

    r.h.on_scroll(r.finger(-40.0, Phase::Changed));
    r.run(16.0);
    assert!(!r.ui.get_chev_dot(), "disarmed: the point is off");
    assert_eq!(ElementHandle::find_by_element_id(&r.ui, "Indicator::dot").count(), 0, "and gone");
}

#[test]
fn reduce_motion_reaches_the_indicator() {
    let line_a = |reduce: bool| {
        fresh(5, "shutter", move |r| {
            r.h.set_reduce_motion(reduce);
            r.pull(1.0, 104.0, 300.0, false); // arms on its last event
            r.run(16.0);
            r.ui.get_ink().row_data(0).expect("a line piece").a
        })
    };
    let faded = line_a(true);
    assert!(faded > 0.0 && faded < 0.5, "Reduce Motion: the line fades instead of parting: {faded}");
    let parted = line_a(false);
    assert!((parted - 0.55).abs() < 1e-6, "the halves part at full strength: {parted}");
}

/// Review Focus 3 (Task 5's review): a hide drops the point with the rest of the chevron.
#[test]
fn a_hide_clears_the_chevron_point() {
    let r = rig(5);
    preset(&r, "shutter-vertex");
    r.pull(1.0, 130.0, 300.0, false);
    r.run(200.0);
    assert!(r.ui.get_chev_dot() && r.ui.get_chev_butt() && r.ui.get_chev_dot_d() > 0.0, "armed: the point and flat ends");
    r.h.on_hide();
    assert!(!r.ui.get_chev_dot() && !r.ui.get_chev_butt(), "no point, square ends");
    assert_eq!((r.ui.get_chev_dot_y(), r.ui.get_chev_dot_d()), (0.0, 0.0));
}

/// Task 5's review: `reset` hands Reduce Motion to the indicator even when the two disagree.
#[test]
fn a_reshow_hands_reduce_motion_to_the_indicator() {
    let r = rig(5);
    preset(&r, "shutter");
    r.h.set_reduce_motion(true);
    r.h.s.borrow_mut().ind.set_reduce(false); // out of sync
    r.h.on_hide();
    r.h.on_show();
    r.pull(1.0, 104.0, 300.0, false); // arms on its last event
    r.run(16.0);
    let a = r.ui.get_ink().row_data(0).expect("a line piece").a;
    assert!(a > 0.0 && a < 0.5, "Reduce Motion: the line fades instead of parting: {a}");
}

// ---- the live preset switch ----

/// ⌘⇧ on macOS, Ctrl+Shift on Windows: Slint reports both as `control`.
const P: &[Key] = &[Key::Control, Key::Shift];

fn tip_alpha(r: &Rig) -> f32 {
    r.ui.get_preset_label_alpha()
}

#[test]
fn cmd_shift_p_cycles_the_presets_and_o_goes_back() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(5);
    r.h.set_config(&keyed());
    assert_eq!(r.h.preset(), "shutter", "the default");
    assert_eq!(tip_alpha(&r), 0.0);
    assert_eq!(ElementHandle::find_by_element_id(&r.ui, "PanelWindow::preset-tip").count(), 0, "no tip");
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "dash", "at once");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Dash  2/2");
    assert_eq!(tip_alpha(&r), 1.0);
    assert_eq!(r.h.config().indicator.pattern, "dash", "the running config is the preset's");
    let tips: Vec<_> = ElementHandle::find_by_element_id(&r.ui, "PanelWindow::preset-tip").collect();
    assert_eq!(tips.len(), 1, "the tip shows");
    let compose = ElementHandle::find_by_element_id(&r.ui, "PanelWindow::compose").next().expect("compose");
    let (tip, at, h) = (tips[0].absolute_position(), compose.absolute_position(), tips[0].size().height);
    // The 22 px tip sits 8 px in from compose's top left; its text starts 8 px in and is centered on it.
    assert_eq!((tip.x - at.x, tip.y + h / 2.0 - at.y), (16.0, 8.0 + 11.0), "at compose's top left");
    r.chord(P, "P");
    assert_eq!(r.h.preset(), "shutter", "wraps around");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Shutter  1/2");
    assert_eq!(r.h.config().indicator.pattern, "solid", "Shutter's line is solid after the dashes");
    r.chord(P, "o");
    assert_eq!(r.h.preset(), "dash", "back, wrapping");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Dash  2/2");
    assert_eq!(r.h.config().indicator.preset, "dash");
    r.chord(P, "O");
    assert_eq!(r.h.preset(), "shutter");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Shutter  1/2");
}

#[test]
fn the_label_shows_then_fades_and_the_clock_stops() {
    let r = rig(5);
    r.h.set_config(&keyed());
    r.chord(P, "p");
    assert!(r.h.s.borrow().wake, "the press wakes the clock");
    r.run(1192.0);
    assert_eq!(tip_alpha(&r), 1.0, "shown for 1.2 s");
    assert!(r.h.s.borrow().busy, "the clock runs while it shows");
    r.run(104.0);
    let a = tip_alpha(&r);
    assert!(a > 0.0 && a < 1.0, "fading: {a}");
    r.run(120.0);
    assert_eq!(tip_alpha(&r), 0.0, "gone after 200 ms more");
    // A second press while it shows restarts the 1200 ms.
    r.chord(P, "p");
    r.run(1000.0);
    r.chord(P, "p");
    r.run(1192.0);
    assert_eq!(tip_alpha(&r), 1.0, "restarted");
    r.run(224.0);
    assert_eq!(tip_alpha(&r), 0.0);
    r.run(100.0);
    assert_eq!(tip_alpha(&r), 0.0, "stays gone");
    assert!(!r.h.s.borrow().busy, "the clock stopped");
    // A hide while it shows: the next show starts without it, on the same preset.
    r.chord(P, "p");
    r.run(100.0);
    let picked = r.h.preset();
    r.h.on_hide();
    r.h.on_show();
    assert_eq!(tip_alpha(&r), 0.0, "no frozen tip");
    r.run(16.0);
    assert_eq!(tip_alpha(&r), 0.0, "and it does not come back on the next frame");
    assert_eq!(r.h.preset(), picked, "the pick lasts until the app quits");
}

#[test]
fn the_file_names_the_launch_preset_and_a_reload_drops_the_pick() {
    let r = rig(5);
    let file = |name: &str| {
        let mut cfg = keyed();
        cfg.indicator.preset = name.into();
        cfg
    };
    r.h.set_config(&file("dash"));
    assert_eq!(r.h.preset(), "dash");
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "shutter");
    r.h.set_config(&file("dash"));
    assert_eq!(r.h.preset(), "dash", "a reload drops the pick");
    r.chord(P, "p");
    r.h.set_overrides(Overrides::default());
    assert_eq!(r.h.preset(), "shutter", "a settings change keeps it");

    r.h.set_config(&file(PRESET_CUSTOM));
    assert_eq!(r.h.preset(), PRESET_CUSTOM);
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "shutter", "custom is last in a cycle of 3");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Shutter  1/3");
    r.chord(P, "o");
    assert_eq!(r.h.preset(), PRESET_CUSTOM);
    assert_eq!(r.ui.get_preset_label(), "Indicator: Custom (motion.toml)  3/3");

    // Dash's old name runs Dash and steps from Dash's place.
    r.h.set_config(&file("perforation"));
    assert_eq!(r.h.config().indicator.resolved().pattern, "dash", "runs as Dash");
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "shutter", "the step after Dash");
    assert_eq!(r.ui.get_preset_label(), "Indicator: Shutter  1/2");

    // A former or unknown name runs the default, and the cycle starts there.
    let shutter = IndicatorCfg { preset_keys: true, ..IndicatorCfg::default() }.resolved();
    for name in ["today", "bogus"] {
        r.h.set_config(&file(name));
        assert_eq!(r.h.preset(), name);
        assert_eq!(IndicatorCfg { preset: "shutter".into(), ..r.h.config().indicator.resolved() }, shutter, "{name} runs as Shutter");
        r.chord(P, "p");
        assert_eq!(r.h.preset(), "dash", "{name}: the cycle starts at Shutter");
    }
}

/// Review Focus 5.
#[test]
fn the_preset_keys_type_nothing_and_leave_italic_alone() {
    use crate::app::key_tests::typed;
    let r = rig(5);
    r.h.set_config(&keyed());
    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let l = log.clone();
    r.ui.on_wrap(move |m, _| l.borrow_mut().push(format!("wrap{m}")));
    typed(r.ui.window(), "abc");
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "dash");
    r.chord(P, "o");
    assert_eq!(r.h.preset(), "shutter");
    assert_eq!(r.ui.get_text(), "abc", "nothing typed");
    assert!(log.borrow().is_empty(), "nothing wrapped: {:?}", log.borrow());
    r.run(16.0);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "the drawer stays shut");

    // The open history.
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(900.0);
    assert!(r.h.is_open());
    let sel = r.h.snapshot().selected_text;
    r.chord(P, "p");
    r.run(16.0);
    assert_eq!(r.h.preset(), "dash");
    assert!(r.h.is_open(), "the drawer stays open");
    assert_eq!(r.h.snapshot().selected_text, sel, "the selection stays");
    assert_eq!(r.ui.get_text(), "abc");
    r.chord(&[Key::Control], "i");
    assert_eq!(*log.borrow(), ["wrap*"], "⌘I still italicizes");

    // Search.
    r.key(Key::Escape);
    r.run(900.0);
    r.ui.set_view(2);
    r.ui.invoke_focus_panel();
    typed(r.ui.window(), "ab");
    assert_eq!(r.ui.get_search_query(), "ab");
    r.chord(P, "p");
    assert_eq!(r.h.preset(), "shutter");
    assert_eq!(r.ui.get_search_query(), "ab", "nothing typed into search");
    assert_eq!(r.ui.get_view(), 2, "search stays");
}

/// Review Focus 5.
#[test]
fn preset_keys_off_leaves_the_keys_alone() {
    let r = rig(5);
    let mut cfg = MotionConfig::default();
    cfg.indicator.preset_keys = false;
    r.h.set_config(&cfg);
    assert!(!r.h.preset_key(1) && !r.h.preset_key(-1));
    r.chord(P, "p");
    r.chord(P, "o");
    assert_eq!(r.h.preset(), "shutter");
    assert_eq!(tip_alpha(&r), 0.0);
    assert_eq!(r.ui.get_preset_label(), "");
}

/// Review Focus 2.
#[test]
fn switching_presets_mid_pull_ends_clean() {
    let r = rig(5);
    let gone = |r: &Rig| {
        assert!(r.ui.get_ink().iter().all(|i| i.a <= 0.0), "no ink left");
        assert!(!r.ui.get_chev_visible() && !r.ui.get_chev_dot(), "no chevron, no point");
    };
    // Open: armed, finger down.
    r.pull(1.0, 130.0, 300.0, false);
    assert!(r.ui.get_chev_visible(), "armed");
    for _ in 0..5 {
        r.chord(P, "p");
        r.run(16.0);
        assert!(r.ui.get_chev_visible() && r.ui.get_chev_dir() == 1, "{}: the chevron stays", r.h.preset());
    }
    r.h.on_scroll(r.finger(0.0, Phase::Ended));
    r.run(900.0);
    assert!(r.h.is_open());
    gone(&r);
    r.run(1500.0);
    assert!(!r.h.s.borrow().busy, "the clock stopped");

    // Close, from the open drawer at its newest row.
    r.pull(-1.0, 130.0, 300.0, false);
    assert!(r.ui.get_chev_visible() && r.ui.get_chev_dir() == -1, "armed to close");
    for _ in 0..5 {
        r.chord(P, "p");
        r.run(16.0);
        assert!(r.ui.get_chev_visible() && r.ui.get_chev_dir() == -1, "{}: the chevron stays", r.h.preset());
    }
    r.h.on_scroll(r.finger(0.0, Phase::Ended));
    r.run(900.0);
    assert!(!r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), 0.0);
    gone(&r);
    r.run(1500.0);
    assert!(!r.h.s.borrow().busy, "the clock stopped");
}

/// Review Focus 2: the lift under each preset, switched to mid-pull from today's keys (`custom` over the defaults),
/// commits and stops the clock, open and close.
#[test]
fn a_commit_under_each_named_preset_stops_the_clock() {
    let r = rig(5);
    let gone = |r: &Rig, what: &str| {
        assert!(r.ui.get_ink().iter().all(|i| i.a <= 0.0), "{what}: no ink left");
        assert!(!r.ui.get_chev_visible() && !r.ui.get_chev_dot(), "{what}: no chevron, no point");
        r.run(1500.0);
        assert!(!r.h.s.borrow().busy, "{what}: the clock stopped");
    };
    for (k, name) in INDICATOR_PRESETS.into_iter().enumerate() {
        preset(&r, PRESET_CUSTOM);
        r.pull(1.0, 130.0, 300.0, false);
        for _ in 0..=k {
            r.chord(P, "p"); // custom is last: the first press is the first preset
        }
        assert_eq!(r.h.preset(), name);
        r.run(16.0);
        assert!(r.ui.get_chev_visible(), "{name}: armed");
        r.h.on_scroll(r.finger(0.0, Phase::Ended));
        r.run(900.0);
        assert!(r.h.is_open(), "{name}: opened");
        gone(&r, &format!("{name} open"));

        r.pull(-1.0, 130.0, 300.0, false);
        assert!(r.ui.get_chev_visible() && r.ui.get_chev_dir() == -1, "{name}: armed to close");
        r.h.on_scroll(r.finger(0.0, Phase::Ended));
        r.run(900.0);
        assert!(!r.h.is_open() && r.ui.get_drawer_h() == 0.0, "{name}: closed");
        gone(&r, &format!("{name} close"));
    }
}

/// ⌘S under a named preset writes the file's own values and its preset, never the pick or the preset's values: the
/// dump reloads without an override line, and `custom` afterwards still runs the file's own follow spring, a pick
/// and back included.
#[test]
fn tune_save_under_a_named_preset_writes_the_files_values_and_never_the_pick() {
    let r = rig(0);
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("motion.toml");
    r.h.enable_tune(path.clone());
    for (k, c) in [(1200.0, 70.0), (900.0, 55.0)] {
        let mut file = keyed();
        file.indicator.preset = "shutter".into();
        (file.indicator.follow_stiffness, file.indicator.follow_damping) = (k, c);
        r.h.set_config(&file);
        r.chord(P, "p");
        assert_eq!(r.h.preset(), "dash");
        assert!(r.h.tune_key(0));
        assert_eq!(r.h.preset(), "dash", "{k}: the pick stays");
        let saved = std::fs::read_to_string(&path).unwrap();
        let parsed = MotionConfig::parse(&saved).unwrap();
        assert_eq!(parsed, file, "{k}: the file's own values and its preset");
        let w = MotionConfig::diagnose(&saved);
        if k == 1200.0 {
            assert_eq!(w, Vec::<String>::new(), "the dump reloads without an override line");
        } else {
            assert!(w.len() == 1 && w[0].contains("overrides follow_stiffness, follow_damping (use"), "only the hand-set spring: {w:?}");
        }

        // The reload as custom, then Shutter and back (⌘⇧P, ⌘⇧O).
        let mut custom = parsed.clone();
        custom.indicator.preset = PRESET_CUSTOM.into();
        r.h.set_config(&custom);
        r.chord(P, "p");
        assert_eq!(r.h.preset(), "shutter");
        r.chord(P, "o");
        assert_eq!(r.h.preset(), PRESET_CUSTOM);
        let running = r.h.config().indicator.resolved();
        assert_eq!(((running.follow_stiffness, running.follow_damping), running.retract()), ((k, c), (k, c)), "the file's own follow spring");
    }
}

/// The tags of a Slint row as `(text, hue)`.
fn tag_pairs(m: ModelRc<crate::TagRef>) -> Vec<(String, i32)> {
    m.iter().map(|t| (t.text.to_string(), t.hue)).collect()
}

#[test]
fn a_history_row_carries_each_tag_with_its_hue() {
    use crate::theme::tags::tag_hue;
    let row = Row {
        kind: RowKind::Note,
        key: "n:1".into(),
        y: 0.0,
        h: 26.0,
        time: "09:00".into(),
        text: "a note".into(),
        md: "a note".into(),
        tags: vec!["work".into(), "Idea/x".into()],
        shot: false,
        picture: false,
        draft_mark: false,
        label: String::new(),
        count: 0,
        selected: false,
    };
    let want = vec![("work".to_string(), tag_hue("work") as i32), ("Idea/x".to_string(), tag_hue("idea") as i32)];
    assert_eq!(tag_pairs(to_hrow(&row, &ink8()).tags), want);
}

// ---- rows drawn styled ----

/// The colors a theme hands the rows: eight distinct tag colors and the link's.
fn ink8() -> lines::Ink {
    lines::Ink { tags: std::array::from_fn(|i| format!("#{:02x}4080", 0x20 * i)), link: "#2060c0".into() }
}

/// A note row whose first line's Markdown is `md`, tagged `tags`.
fn md_row(md: &str, tags: &[&str]) -> Row {
    Row {
        kind: RowKind::Note,
        key: "n:1".into(),
        y: 0.0,
        h: ROW_H,
        time: "09:00".into(),
        text: md.into(),
        md: md.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        shot: false,
        picture: false,
        draft_mark: false,
        label: String::new(),
        count: 0,
        selected: false,
    }
}

/// The text a styled line shows.
fn raw(st: &slint::StyledText) -> String {
    i_slint_core::styled_text::get_raw_text(st).into_owned()
}

fn tag_texts(m: &ModelRc<crate::TagRef>) -> Vec<String> {
    m.iter().map(|t| t.text.to_string()).collect()
}

#[test]
fn a_row_draws_its_markdown_styled() {
    let h = to_hrow(&md_row("**bold text** test", &[]), &ink8());
    assert!(h.rich);
    assert_eq!(raw(&h.styled), "bold text test");
}

/// A tag the row shows inline drops its pill when the whole line fits (`fit-tags`); every pill stays for a line that
/// is cut (`tags`).
#[test]
fn a_row_hides_the_pill_of_a_tag_it_shows() {
    let h = to_hrow(&md_row("Call the framer about the #art prints", &["art", "work"]), &ink8());
    assert!(h.rich);
    assert_eq!(raw(&h.styled), "Call the framer about the #art prints");
    assert_eq!((tag_texts(&h.fit_tags), tag_texts(&h.tags)), (vec!["work".to_string()], vec!["art".to_string(), "work".to_string()]));
}

/// A line Slint reads back as other text (two emphases back to back), or one whose text could pass for the markup's
/// links, draws plain and keeps every pill.
#[test]
fn a_row_slint_refuses_draws_plain() {
    for md in ["_a_*b* #art", "#art ](<notrino x"] {
        let h = to_hrow(&md_row(md, &["art"]), &ink8());
        assert!(!h.rich, "{md}");
        assert_eq!(h.styled, slint::StyledText::default(), "{md}");
        assert_eq!(tag_texts(&h.fit_tags), tag_texts(&h.tags), "{md}");
    }
}

/// A row's link is its text in the link color, not a link: a click on it is the row's.
#[test]
fn a_rows_link_is_colored_text() {
    let h = to_hrow(&md_row("Read [Slint docs](https://slint.dev) first", &[]), &ink8());
    assert!(h.rich);
    assert_eq!(raw(&h.styled), "Read Slint docs first");
    assert!(!format!("{:?}", h.styled).contains("slint.dev"), "no link: {:?}", h.styled);
    let colored = slint::StyledText::from_markdown(r##"Read <font color="#2060c0">Slint docs</font> first"##).unwrap();
    assert_eq!(h.styled, colored);
}

/// A theme switch while rows show recolors them at once (no frame runs between), and the same ink again writes nothing.
#[test]
fn a_theme_switch_recolors_the_rows() {
    let r = rig(0);
    outside(&r, "Call the framer about the #art prints", 30);
    r.h.set_ink(ink8());
    r.h.open(false);
    r.run(1200.0);
    let shown = |r: &Rig| {
        let m = r.ui.get_rows();
        (0..m.row_count()).filter_map(|i| m.row_data(i)).filter(|h| h.kind == 1).map(|h| (h.rich, h.styled)).collect::<Vec<_>>()
    };
    let before = shown(&r);
    assert_eq!(before.iter().map(|(rich, st)| (*rich, raw(st))).collect::<Vec<_>>(), [(true, "Call the framer about the #art prints".to_string())]);
    let dark = lines::Ink { tags: std::array::from_fn(|i| format!("#{:02x}c0e0", 0x20 * i)), link: "#80b0ff".into() };
    r.h.set_ink(dark.clone());
    let after = shown(&r);
    assert_ne!(after, before, "recolored at once");
    assert_eq!(after.iter().map(|(rich, st)| (*rich, raw(st))).collect::<Vec<_>>(), [(true, "Call the framer about the #art prints".to_string())]);
    let writes = r.writes();
    r.h.set_ink(dark);
    assert_eq!(r.writes(), writes, "the same ink again writes nothing");
}

/// Phase 2's stall test (spec §1): Recent reloading as the notes change, with a write held on the index; the note
/// saved since the list opened is in it, three rows. Its numbers are in `docs/notes/responsiveness.md`.
#[test]
fn stall_index_recent_reload() {
    let r = rig(2);
    r.h.open(false);
    outside(&r, "a third note", 60);
    let st = &*r.st;
    crate::stall::on_window("index_recent_reload", || st.hold_index_write(), || r.h.notes_changed());
    let texts: Vec<String> = r.h.s.borrow().hist.rows().iter().filter(|w| w.kind == RowKind::Note).map(|w| w.text.clone()).collect();
    assert_eq!(texts, ["a third note", "note 0", "note 1"]);
}

/// A row's glyphs: a "Screenshot" camera, then a "Picture", each shown only for a kind the note has.
#[test]
fn a_row_with_both_kinds_shows_both_glyphs() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(1);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1500.0);
    let at = |label: &str| ElementHandle::find_by_accessible_label(&r.ui, label).next().map(|e| e.absolute_position().x);
    assert_eq!((at("Screenshot"), at("Picture")), (None, None), "a note with neither shows neither");
    let note = (0..r.h.rows.row_count()).find(|&i| r.h.rows.row_data(i).unwrap().kind == 1).expect("the note's row");
    let set = |shot: bool, picture: bool| {
        let mut row = r.h.rows.row_data(note).unwrap();
        (row.shot, row.picture) = (shot, picture);
        r.h.rows.set_row_data(note, row);
        r.run(50.0);
    };
    set(true, true);
    let (cam, pic) = (at("Screenshot").expect("the camera"), at("Picture").expect("the picture"));
    assert!(cam < pic, "camera first: {cam} then {pic}");
    set(true, false);
    assert!(at("Screenshot").is_some() && at("Picture").is_none(), "a shot-only row has no picture glyph");
    set(false, true);
    assert!(at("Screenshot").is_none() && at("Picture").is_some());
}

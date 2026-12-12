//! Router tests: real `PanelWindow`, real `AppState`, a driven clock.
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use slint::platform::{Key, WindowEvent};
use slint::ComponentHandle;

use super::*;
use crate::motion::config::MotionConfig;
use crate::motion::scroll::{Phase, ScrollEv};
use crate::service;

fn note(r: &Rig) -> Rc<NoteCtl> {
    NoteCtl::new(r.st.clone(), r.ui.as_weak())
}

struct Rig {
    _d: tempfile::TempDir,
    ui: PanelWindow,
    h: Rc<HistoryCtl>,
    st: Arc<AppState>,
    nav: Rc<NavCtl>,
    esc: Rc<Cell<u32>>,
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
    h.set_reduce_motion(false);
    let nav = NavCtl::new(st.clone(), ui.as_weak(), h.clone());
    nav.connect(&ui);
    ui.show().unwrap();
    ui.invoke_focus_panel();
    h.on_show();
    let r = Rig { _d: d, ui, h, st, nav, esc, t: Cell::new(1000.0) };
    r.h.set_clock(Some(r.t.get()));
    r
}

fn search(r: &Rig) -> Rc<SearchCtl> {
    let s = SearchCtl::new(r.st.clone(), r.ui.as_weak());
    s.connect(&r.ui);
    s
}

impl Rig {
    fn run(&self, ms: f64) {
        let end = self.t.get() + ms;
        while self.t.get() < end {
            self.t.set(self.t.get() + 8.0);
            self.h.set_clock(Some(self.t.get()));
            self.h.tick_at(self.t.get());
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

    fn pull(&self, total: f64) {
        let ev = |dy: f64, phase| ScrollEv { t: self.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false };
        self.h.on_scroll(ev(2.0, Phase::Began));
        for _ in 0..20 {
            self.run(8.0);
            self.h.on_scroll(ev((total - 2.0) / 20.0, Phase::Changed));
        }
        self.run(8.0);
        self.h.on_scroll(ev(0.0, Phase::Ended));
    }
}

#[test]
fn gesture_open_pushes_history_level() {
    let r = rig(5);
    assert_eq!(r.nav.top_view(), 0);
    r.h.open(false);
    r.run(200.0);
    assert_eq!(r.nav.top_view(), 1);
    r.h.close();
    r.run(200.0);
    assert_eq!(r.nav.top_view(), 0, "closing by any route pops History");
}

#[test]
fn cover_keeps_rows_and_selection() {
    let r = rig(60);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.chord(&[], Key::UpArrow);
    r.chord(&[], Key::UpArrow);
    r.run(600.0);
    let sel = r.h.snapshot().selected_text.clone();
    assert!(sel.is_some());
    let (top, loaded) = (r.h.snapshot().top, r.h.rows_loaded());
    r.h.cover();
    r.run(1200.0);
    assert!(!r.h.is_open());
    assert_eq!(r.h.rows_loaded(), loaded, "rows kept while covered");
    assert_eq!(r.nav.top_view(), 1, "covering is not a pop");
    r.h.uncover();
    r.run(1200.0);
    assert!(r.h.is_open());
    assert_eq!(r.h.snapshot().selected_text, sel);
    assert_eq!(r.h.snapshot().top, top);
    assert_eq!(r.h.rows_loaded(), loaded);
}

#[test]
fn gestures_dead_while_covered() {
    let r = rig(5);
    r.h.cover();
    r.pull(120.0);
    r.run(1200.0);
    assert!(!r.h.is_open());
    r.h.uncover();
    r.pull(120.0);
    r.run(1200.0);
    assert!(r.h.is_open(), "alive again once uncovered");
}

#[test]
fn esc_from_compose_hides() {
    let r = rig(3);
    assert!(!r.nav.on_key(NavKey::Esc, false), "Shell hides");
    assert_eq!(r.nav.levels(), 1);
    r.chord(&[], Key::Escape);
    assert_eq!(r.esc.get(), 1);
}

#[test]
fn existing_history_keys_unchanged() {
    let r = rig(5);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert!(r.h.is_open());
    assert_eq!(r.nav.top_view(), 1);
    assert!(r.h.snapshot().selected_text.as_deref().unwrap().contains("note 4"));
    r.chord(&[], Key::UpArrow);
    r.run(100.0);
    assert!(r.h.snapshot().selected_text.as_deref().unwrap().contains("note 3"));
    r.chord(&[], Key::DownArrow);
    r.run(100.0);
    assert!(r.h.snapshot().selected_text.as_deref().unwrap().contains("note 4"));
    r.chord(&[], Key::Escape);
    r.run(1200.0);
    assert!(!r.h.is_open());
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.esc.get(), 0, "Esc closed the drawer, not the panel");
}

#[test]
fn open_search_and_note_are_noops_until_injected() {
    let r = rig(3);
    assert!(r.nav.on_key(NavKey::CmdF, false), "consumed");
    assert_eq!(r.nav.top_view(), 0);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.chord(&[], Key::Return);
    assert_eq!(r.nav.top_view(), 1, "Enter on a note row with no note view: nothing");
    assert!(r.h.is_open());
}

#[test]
fn hook_open_note_from_history_covers_and_back_uncovers() {
    let r = rig(3);
    r.nav.set_note(note(&r));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.chord(&[], Key::Return);
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 3);
    assert!(!r.h.is_open(), "drawer closed under the note");
    assert!(r.h.is_covered());
    assert!(!r.nav.on_key(NavKey::Up, false), "keys in a note are the note's: Pass -> not consumed");
}

#[test]
fn back_from_note_reopens_history() {
    let r = rig(3);
    r.nav.set_note(note(&r));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.chord(&[], Key::Return);
    r.run(1200.0);
    assert!(r.nav.on_key(NavKey::Esc, false));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1);
    assert!(r.h.is_open());
}

#[test]
fn search_from_compose_and_esc_back() {
    let r = rig(3);
    r.nav.set_search(search(&r));
    assert!(r.nav.on_key(NavKey::CmdF, false));
    assert_eq!(r.nav.top_view(), 2);
    assert_eq!(r.ui.get_view(), 2);
    assert!(r.nav.on_key(NavKey::CmdF, false), "⌘F in search is consumed (already there)");
    assert!(r.nav.on_key(NavKey::Esc, false));
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.ui.get_view(), 0);
}

#[test]
fn history_keys_dead_in_search() {
    let r = rig(3);
    r.nav.set_search(search(&r));
    r.nav.on_key(NavKey::CmdF, false);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert!(!r.h.is_open(), "⌥↑ is not history in search");
}

#[test]
fn history_open_then_search_then_back_restores_drawer() {
    let r = rig(3);
    r.nav.set_search(search(&r));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.nav.on_key(NavKey::CmdF, false);
    r.run(1200.0);
    assert!(!r.h.is_open());
    assert_eq!(r.nav.top_view(), 2);
    r.nav.on_key(NavKey::Esc, false);
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1);
    assert!(r.h.is_open());
}

#[test]
fn on_hide_pops_to_compose() {
    let r = rig(3);
    r.nav.set_search(search(&r));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.nav.on_key(NavKey::CmdF, false);
    r.h.on_hide();
    r.nav.on_hide();
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.nav.levels(), 1);
    assert_eq!(r.ui.get_view(), 0);
}

#[test]
fn save_while_note_on_top_is_consumed_noop() {
    let r = rig(3);
    r.nav.set_note(note(&r));
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    r.chord(&[], Key::Return);
    r.run(100.0);
    r.ui.set_text("typed".into());
    assert!(r.nav.on_key(NavKey::CmdEnter, false));
}

#[test]
fn saved_closes_history_level() {
    let r = rig(3);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1);
    r.h.on_saved();
    assert_eq!(r.nav.top_view(), 0);
}

#[test]
fn cmd_n_resets_to_compose() {
    let r = rig(3);
    r.nav.set_search(search(&r));
    r.nav.on_key(NavKey::CmdF, false);
    assert!(r.nav.on_key(NavKey::CmdN, false));
    assert_eq!(r.nav.top_view(), 0);
}

#[test]
fn a_repeated_esc_never_reaches_the_router() {
    let r = rig(3);
    r.chord(&[Key::Alt], Key::UpArrow);
    r.run(1200.0);
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    w.dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Escape.into() });
    w.dispatch_event(WindowEvent::KeyPressRepeated { text: Key::Escape.into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    r.run(1200.0);
    assert!(!r.h.is_open());
    assert_eq!(r.esc.get(), 0, "one press closed one level; the held key did not hide the panel");
}

#[test]
fn cover_during_an_in_flight_pull_settles_the_drawer_shut() {
    let r = rig(5);
    r.nav.set_search(search(&r));
    let ev = |dy: f64, phase| ScrollEv { t: r.t.get(), dy, phase, mom: Phase::None, precise: true, alt: false };
    r.h.on_scroll(ev(2.0, Phase::Began));
    for _ in 0..12 {
        r.run(8.0);
        r.h.on_scroll(ev(6.0, Phase::Changed));
    }
    r.run(8.0);
    assert!(r.ui.get_drawer_h() > 0.0, "a pull is in flight, the drawer is partly out");
    assert!(!r.h.is_open());
    assert!(r.nav.on_key(NavKey::CmdF, false));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 2);
    assert_eq!(r.ui.get_drawer_h(), 0.0, "no stuck partial drawer under search");
    assert!(r.nav.on_key(NavKey::Esc, false));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 0, "the pull never committed: Back lands on Compose");
    assert!(!r.h.is_open());
    assert_eq!(r.ui.get_drawer_h(), 0.0);
}

// ---- File safety: outside changes ----

#[test]
fn notes_changed_reruns_an_open_search() {
    use slint::Model;
    let r = rig(0);
    let s = search(&r);
    r.nav.set_search(s.clone());
    let save = |text: &str, ago: i64| {
        let x = service::save_logic(&r.st, text, None, false, &[], chrono::Local::now().fixed_offset() - chrono::Duration::seconds(ago)).unwrap();
        service::index_saved(&r.st, &x.rel);
    };
    save("budget one", 10);
    assert!(r.nav.on_key(NavKey::CmdF, false));
    s.set_clock(Some(1000.0));
    s.on_query("budget".into());
    s.tick_at(1060.0);
    assert_eq!(r.ui.get_search_rows().row_count(), 1);
    save("budget two", 5);
    r.nav.notes_changed();
    assert_eq!(r.ui.get_search_rows().row_count(), 2);
}

/// Opens the note whose first line is `first` over the current level, to edit or to append to (`append`); its ref.
fn open(r: &Rig, first: &str, append: bool) -> NoteRefDto {
    let row = service::recent_logic(&r.st, None, 50).unwrap().into_iter().find(|n| n.first_line == first).unwrap();
    let target = NoteRefDto { id: row.id, rel_path: row.rel_path };
    assert!(r.nav.open_note(target.clone(), row.first_line, Some(row.created), append));
    target
}

#[test]
fn leave_for_trash_lands_on_a_bare_compose_and_keeps_no_drafts() {
    let r = rig(1);
    let n = note(&r);
    r.nav.set_note(n.clone());
    let target = open(&r, "note 0", false);
    r.ui.set_text("note 0 typed".into());
    r.nav.note_edited("note 0 typed");
    n.flush_autosave(); // the note's autosave holds the typing as the current draft
    let current = r.st.drafts_dir().join("draft.md");
    assert!(std::fs::read_to_string(&current).unwrap().contains("note 0 typed"));
    assert_eq!(r.nav.trashable().map(|l| l.target), Some(target.clone()));
    let left = r.nav.leave_for_trash().expect("an edit is on top");
    assert_eq!(left.target, target);
    assert_eq!((r.nav.top_view(), r.nav.levels()), (0, 1));
    assert_eq!(r.ui.get_text(), "", "the compose text is back in the editor");
    assert!(service::list_drafts_logic(&r.st).unwrap().is_empty(), "the typing went with the note");
    assert!(!current.exists(), "the compose text took the current draft back");
}

#[test]
fn leave_for_trash_is_a_no_op_outside_an_edit() {
    let r = rig(1);
    r.nav.set_note(note(&r));
    assert!(r.nav.trashable().is_none());
    assert!(r.nav.leave_for_trash().is_none(), "at Compose");
    assert_eq!(r.nav.top_view(), 0);
    open(&r, "note 0", true);
    assert!(r.nav.trashable().is_none());
    assert!(r.nav.leave_for_trash().is_none(), "appending");
    assert_eq!((r.nav.top_view(), r.nav.levels()), (3, 2));
}

#[test]
fn the_confirm_prompt_replaces_the_menu_and_esc_closes_it() {
    let r = rig(1);
    r.nav.set_note(note(&r));
    open(&r, "note 0", false);
    r.nav.toggle_menu();
    assert!(r.nav.menu_open() && r.ui.get_overflow_open());
    r.nav.open_confirm();
    assert!(r.nav.confirm_open() && r.ui.get_confirm_open());
    assert!(!r.nav.menu_open() && !r.ui.get_overflow_open(), "the menu closed");
    assert!(r.nav.on_key(NavKey::Esc, false));
    assert!(!r.nav.confirm_open() && !r.ui.get_confirm_open());
    assert_eq!((r.nav.top_view(), r.nav.levels()), (3, 2), "the note stays");
}

#[test]
fn the_full_line_toggles_replaces_the_menu_and_esc_closes_it() {
    let r = rig(1);
    r.nav.toggle_menu();
    r.nav.toggle_line();
    assert!(r.nav.line_open() && r.ui.get_line_open());
    assert!(!r.nav.menu_open() && !r.ui.get_overflow_open(), "the menu closed");
    r.nav.toggle_line();
    assert!(!r.nav.line_open() && !r.ui.get_line_open(), "a second click closes it");
    r.nav.toggle_line();
    assert!(r.nav.on_key(NavKey::Esc, false));
    assert!(!r.nav.line_open() && !r.ui.get_line_open());
    assert_eq!((r.nav.top_view(), r.esc.get()), (0, 0), "the panel stays");
}

//! Search view tests: real `PanelWindow`, real `AppState`, a driven clock.
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use chrono::TimeZone;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc};

use super::*;
use crate::motion::config::MotionConfig;
use crate::panel::history_ctl::HistoryCtl;
use crate::panel::nav::NavKey;
use crate::panel::nav_ctl::NavCtl;
use crate::panel::note_ctl::NoteCtl;
use crate::service;

struct Rig {
    _d: tempfile::TempDir,
    st: Arc<AppState>,
    ui: PanelWindow,
    s: Rc<SearchCtl>,
    nav: Rc<NavCtl>,
    esc: Rc<Cell<u32>>,
    t: f64,
}

/// `texts` are saved oldest first, one second apart, ending a few seconds ago.
fn rig(texts: &[&str]) -> Rig {
    i_slint_backend_testing::init_no_event_loop();
    let d = tempfile::tempdir().unwrap();
    let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
    let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(texts.len() as i64 + 5);
    for (i, t) in texts.iter().enumerate() {
        let r = service::save_logic(&st, t, None, false, &[], base + chrono::Duration::seconds(i as i64)).unwrap();
        service::index_saved(&st, &r.rel);
    }
    let ui = crate::app::key_tests::panel();
    let esc = Rc::new(Cell::new(0));
    let e = esc.clone();
    ui.on_escape(move || e.set(e.get() + 1));
    let cfg = MotionConfig::default();
    let h = HistoryCtl::new(st.clone(), ui.as_weak(), &cfg);
    h.connect(&ui);
    h.set_reduce_motion(false);
    let nav = NavCtl::new(st.clone(), ui.as_weak(), h.clone());
    nav.connect(&ui);
    let s = SearchCtl::new(st.clone(), ui.as_weak());
    s.connect(&ui);
    nav.set_search(s.clone());
    ui.show().unwrap();
    ui.invoke_focus_panel();
    h.on_show();
    s.set_clock(Some(1000.0));
    Rig { _d: d, st, ui, s, nav, esc, t: 1000.0 }
}

impl Rig {
    fn rows(&self) -> usize {
        self.ui.get_search_rows().row_count()
    }

    fn row(&self, i: usize) -> SRow {
        self.ui.get_search_rows().row_data(i).unwrap()
    }

    /// Types `q`, waits out the debounce.
    fn search(&mut self, q: &str) {
        self.s.on_query(q.to_string());
        self.t += 60.0;
        self.s.tick_at(self.t);
        self.s.set_clock(Some(self.t));
    }

    fn open(&self) {
        assert!(self.nav.on_key(NavKey::CmdF, false));
    }

    fn chord(&self, key: impl Into<slint::SharedString>) {
        let w = self.ui.window();
        let key: slint::SharedString = key.into();
        w.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        w.dispatch_event(WindowEvent::KeyReleased { text: key });
    }
}

const NOTES: [&str; 3] = ["budget alpha", "budget beta", "budget gamma"];

#[test]
fn query_runs_without_a_wait() {
    let r = rig(&NOTES);
    r.open();
    r.s.on_query("bud".into());
    r.s.tick_at(1000.0);
    assert_eq!(r.rows(), 3, "the same clock reading is enough");
}

#[test]
fn draft_marks_come_from_the_cache_and_refresh_on_rerun() {
    let mut r = rig(&["xx budget yy"]);
    r.open();
    r.search("budget");
    assert!(!r.row(0).draft_mark);
    let hit = service::search_logic(&r.st, "budget", 20).unwrap().remove(0);
    let target = service::NoteRefDto { id: hit.note.id.clone(), rel_path: hit.note.rel_path.clone() };
    assert!(matches!(service::keep_draft_logic(&r.st, "half edit", Some(&target), Some(notrino_core::drafts::DraftMode::Edit), Some("h"), chrono::Local::now().fixed_offset()), service::Kept::Folder));
    r.s.on_query("budget ".into());
    r.s.tick_at(r.t + 1.0);
    assert!(!r.row(0).draft_mark, "a publish does not read the disk");
    r.s.rerun();
    assert!(r.row(0).draft_mark);
}

#[test]
fn refresh_drafts_updates_marks_in_place() {
    let mut r = rig(&["xx budget yy"]);
    r.open();
    r.search("budget");
    let hit = service::search_logic(&r.st, "budget", 20).unwrap().remove(0);
    let target = service::NoteRefDto { id: hit.note.id.clone(), rel_path: hit.note.rel_path.clone() };
    assert!(matches!(service::keep_draft_logic(&r.st, "half edit", Some(&target), Some(notrino_core::drafts::DraftMode::Edit), Some("h"), chrono::Local::now().fixed_offset()), service::Kept::Folder));
    r.s.refresh_drafts();
    assert!(r.row(0).draft_mark);
}

#[test]
fn keystroke_with_unchanged_hits_keeps_the_rows() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    let parts = r.row(0).parts;
    let n = parts.row_count();
    parts.as_any().downcast_ref::<VecModel<SPart>>().unwrap().push(SPart { text: "sentinel".into(), hit: false });
    r.s.on_query("budg".into());
    assert_eq!(r.row(0).parts.row_count(), n + 1, "the row was not rebuilt");
    assert_eq!(r.s.selected_hit(), None);
    assert!(!(0..r.rows()).any(|i| r.row(i).selected), "stale hits stay, unselected");
    assert_eq!(r.rows(), 3);
}

#[test]
fn previous_hits_stay_while_typing() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    let n = r.rows();
    assert_eq!(n, 3);
    r.s.on_query("budg".into());
    r.s.tick_at(r.t + 30.0);
    assert_eq!(r.rows(), n);
}

#[test]
fn blank_query_clears_immediately() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    assert_eq!(r.rows(), 3);
    r.s.on_query("  ".into());
    assert_eq!(r.rows(), 0, "no tick needed");
    assert_eq!(r.ui.get_search_empty_text(), SEARCH_HINT, "nothing to search: the hint is back");
    assert!(r.s.selected_row().is_none());
    assert_eq!(r.ui.get_search_h(), 26.0);
}

#[test]
fn bare_hash_query_is_blank() {
    let mut r = rig(&["a #work", "budget"]);
    r.open();
    for q in ["#", "# "] {
        r.search(q);
        assert_eq!(r.rows(), 0, "{q:?}");
        assert_eq!(r.ui.get_search_empty_text(), SEARCH_HINT, "{q:?}: blank, the hint, not \"No matches\"");
    }
}

#[test]
fn stale_hits_do_not_open() {
    let mut r = rig(&NOTES);
    r.nav.set_note(NoteCtl::new(r.st.clone(), r.ui.as_weak()));
    r.open();
    r.search("bud");
    assert!(r.s.selected_row().is_some());
    r.s.on_query("budget x".into());
    assert!(r.s.selected_row().is_none());
    r.chord(Key::Return);
    assert_eq!(r.nav.top_view(), 2, "Enter on stale hits opens nothing");
}

#[test]
fn best_hit_at_bottom_and_selected() {
    let mut r = rig(&["budget old", "other", "budget budget budget best"]);
    r.open();
    r.search("budget");
    assert_eq!(r.rows(), 2);
    assert_eq!(r.s.selected_hit(), Some(0));
    assert!(r.row(1).selected && !r.row(0).selected, "row 0 is the lowest-ranked, the best hit is the last row");
    let (_, title, _) = r.s.selected_row().unwrap();
    assert_eq!(service::search_logic(&r.st, "budget", 20).unwrap()[0].note.first_line, title);
}

#[test]
fn model_updated_in_place() {
    let mut r = rig(&NOTES);
    r.open();
    let before = r.ui.get_search_rows();
    r.search("bud");
    r.search("gamma");
    assert_eq!(r.rows(), 1);
    assert!(r.ui.get_search_rows() == before, "same model object");
    assert!(r.ui.get_search_rows() == ModelRc::from(r.s.rows.clone()));
}

#[test]
fn no_matches_text() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("zzzz");
    assert_eq!(r.ui.get_search_empty_text(), "No matches");
    assert!(!r.ui.get_search_error());
    assert_eq!(r.ui.get_search_h(), 26.0, "one row of room for the text");
}

#[test]
fn error_text() {
    let mut r = rig(&NOTES);
    r.open();
    r.s.set_searcher(|_| Err(crate::error::AppError::new(crate::error::Op::Index, crate::error::Cause::Other).because("boom")));
    r.search("bud");
    assert_eq!(r.ui.get_search_empty_text(), "Search isn't up to date · Nōtrino keeps retrying", "the policy wording, never the error");
    assert!(r.ui.get_search_error());
    assert_eq!(r.rows(), 0);
    assert!(r.s.selected_row().is_none());
    // The failed read counted against the index: two more failures in a row raise its line.
    r.st.health.failed(crate::health::Area::Index);
    assert_eq!(r.st.health.line(), None);
    r.st.health.failed(crate::health::Area::Index);
    assert_eq!(r.st.health.line().as_deref(), Some("Search isn't up to date · Nōtrino keeps retrying"));
}

#[test]
fn the_hint_stays_until_the_query_searches_something() {
    let mut r = rig(&NOTES);
    r.open();
    assert_eq!((r.ui.get_search_empty_text().as_str(), r.ui.get_search_h(), r.ui.get_search_error()), (SEARCH_HINT, 26.0, false));
    for q in ["", " ", "#", "-", "\"", "# -"] {
        r.s.on_query(q.into());
        assert_eq!((r.ui.get_search_empty_text().as_str(), r.ui.get_search_h()), (SEARCH_HINT, 26.0), "{q:?}: nothing to search yet");
    }
    for q in ["#w", "a"] {
        r.s.on_query(q.into());
        assert_eq!(r.ui.get_search_empty_text(), "", "{q:?}: searches something, gone");
    }
    r.search("bud");
    assert_eq!(r.rows(), 3);
    r.s.on_query(String::new());
    assert_eq!((r.rows(), r.ui.get_search_empty_text().as_str()), (0, SEARCH_HINT));
}

#[test]
fn an_operator_query_runs_and_marks_only_its_words() {
    let mut r = rig(&["budget alpha #work", "budget beta"]);
    r.open();
    r.search("budget -#work ");
    assert_eq!(r.rows(), 1);
    let hits: Vec<String> = r.row(0).parts.iter().filter(|p| p.hit).map(|p| p.text.to_string()).collect();
    assert_eq!(hits, ["budget"]);
}

#[test]
fn esc_returns_to_previous_level_with_compose_text_untouched() {
    let mut r = rig(&NOTES);
    r.ui.set_text("half typed".into());
    r.open();
    assert_eq!(r.ui.get_view(), 2);
    r.search("bud");
    r.chord(Key::Escape);
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.ui.get_view(), 0);
    assert_eq!(r.ui.get_text(), "half typed");
    assert_eq!(r.esc.get(), 0, "Esc left search, it did not hide the panel");
    assert_eq!(r.rows(), 0, "leaving resets the hits");
    assert_eq!(r.ui.get_search_query(), "");
}

#[test]
fn enter_resets_a_previous_search() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    r.s.leave();
    r.s.enter();
    assert_eq!((r.rows(), r.ui.get_search_query().as_str(), r.ui.get_search_h()), (0, "", 26.0), "the hint's one row");
    assert!(r.s.selected_row().is_none());
}

#[test]
fn up_on_oldest_hit_stays() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    assert_eq!(r.s.selected_hit(), Some(0));
    r.s.move_sel(false);
    assert_eq!(r.s.selected_hit(), Some(0), "↓ at the best hit stays");
    r.s.move_sel(true);
    r.s.move_sel(true);
    assert_eq!(r.s.selected_hit(), Some(2));
    r.s.move_sel(true);
    assert_eq!(r.s.selected_hit(), Some(2), "↑ on the oldest hit stays (P4)");
    assert!(r.row(0).selected, "the oldest hit is the top row");
    r.s.move_sel(false);
    assert_eq!(r.s.selected_hit(), Some(1));
}

#[test]
fn arrow_keys_route_through_the_router() {
    let mut r = rig(&NOTES);
    r.open();
    r.search("bud");
    r.chord(Key::UpArrow);
    assert_eq!(r.s.selected_hit(), Some(1));
    r.chord(Key::DownArrow);
    assert_eq!(r.s.selected_hit(), Some(0));
}

#[test]
fn enter_on_a_hit_routes_open_note() {
    let mut r = rig(&NOTES);
    r.nav.set_note(NoteCtl::new(r.st.clone(), r.ui.as_weak()));
    r.open();
    r.search("bud");
    r.chord(Key::Return);
    assert_eq!(r.nav.top_view(), 3, "OpenNote reached the router");
}

#[test]
fn row_click_selects_and_opens() {
    let mut r = rig(&NOTES);
    r.nav.set_note(NoteCtl::new(r.st.clone(), r.ui.as_weak()));
    r.open();
    r.search("bud");
    r.ui.invoke_search_row_clicked(0);
    assert_eq!(r.s.selected_hit(), Some(2));
    assert_eq!(r.nav.top_view(), 3);
}

/// Two hits, one tagged `#work`; the note view is wired so a row click would open it. The results region is at its
/// height and faded in, so the rows are hittable.
fn tagged_rig() -> Rig {
    let mut r = rig(&["lunch #work", "lunch #home"]);
    r.nav.set_note(NoteCtl::new(r.st.clone(), r.ui.as_weak()));
    r.open();
    r.search("lunch");
    r.ui.set_search_region_h(r.ui.get_search_h());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1000));
    r
}

/// The center of the element labeled `label`, in window coordinates.
fn center_of(r: &Rig, label: &str) -> slint::LogicalPosition {
    let e = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&r.ui, label).next().unwrap_or_else(|| panic!("no element {label:?}"));
    let (p, s) = (e.absolute_position(), e.size());
    slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
}

/// Moves the pointer to `pos` and presses the left button there.
fn press(r: &Rig, pos: slint::LogicalPosition) {
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: pos });
    w.dispatch_event(WindowEvent::PointerPressed { position: pos, button: slint::platform::PointerEventButton::Left });
}

fn release(r: &Rig, pos: slint::LogicalPosition) {
    r.ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: slint::platform::PointerEventButton::Left });
}

#[test]
fn tag_pill_click_runs_the_tag_search_not_the_row() {
    let r = tagged_rig();
    let pos = center_of(&r, "Tag work");
    press(&r, pos);
    release(&r, pos);
    assert_eq!(r.ui.get_search_query(), "#work ");
    assert_eq!(r.nav.top_view(), 2, "the row did not open");
    r.s.tick_at(r.t);
    assert_eq!(r.rows(), 1);
}

#[test]
fn tag_pill_cmd_click_adds_to_the_query() {
    let r = tagged_rig();
    r.ui.invoke_search_tag_clicked("work".into(), true);
    assert_eq!(r.ui.get_search_query(), "lunch #work ");
    assert_eq!(r.ui.get_search_caret(), "lunch #work ".len() as i32, "the caret is at the end");
    assert_eq!(r.nav.top_view(), 2);
}

#[test]
fn tag_pill_reads_cmd_as_the_press_goes_down() {
    let r = tagged_rig();
    let pos = center_of(&r, "Tag work");
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    press(&r, pos);
    w.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    release(&r, pos);
    assert_eq!(r.ui.get_search_query(), "lunch #work ", "⌘ was down at the press: added, not replaced");
    assert_eq!(r.nav.top_view(), 2);
}

#[test]
fn search_edited_runs_the_query() {
    let r = rig(&NOTES);
    r.open();
    r.ui.invoke_search_edited("bud".into());
    r.s.tick_at(1060.0);
    assert_eq!(r.rows(), 3);
}

#[test]
fn leaving_cancels_the_debounce() {
    let r = rig(&NOTES);
    r.open();
    r.s.on_query("bud".into());
    r.s.leave();
    r.s.tick_at(2000.0);
    assert_eq!(r.rows(), 0);
}

#[test]
fn row_fields() {
    let mut r = rig(&[]);
    let off = *chrono::Local::now().offset();
    let at = off.with_ymd_and_hms(2026, 11, 7, 21, 46, 0).unwrap().fixed_offset();
    let a = service::save_logic(&r.st, "budget one #work", None, false, &[], at).unwrap();
    service::index_saved(&r.st, &a.rel);
    r.open();
    r.search("budget");
    let hit = service::search_logic(&r.st, "budget", 20).unwrap().remove(0);
    let row = r.row(0);
    assert_eq!(row.time, "Nov 7 21:46");
    assert_eq!(row.tags.iter().map(|t| t.text.to_string()).collect::<Vec<_>>(), ["work"]);
    assert!(!row.ocr && !row.draft_mark);
    assert_eq!(row.parts.row_data(0).unwrap().text.as_str(), "budget");
    assert!(row.parts.row_data(0).unwrap().hit);
    assert_eq!(hit.note.first_line, "budget one #work");
}

#[test]
fn snippet_parts_and_draft_mark() {
    let mut r = rig(&["xx budget yy"]);
    let hit = service::search_logic(&r.st, "budget", 20).unwrap().remove(0);
    let target = service::NoteRefDto { id: hit.note.id.clone(), rel_path: hit.note.rel_path.clone() };
    assert!(matches!(
        service::keep_draft_logic(&r.st, "half edit", Some(&target), Some(notrino_core::drafts::DraftMode::Edit), Some("h"), chrono::Local::now().fixed_offset()),
        service::Kept::Folder
    ));
    r.open();
    r.search("budget");
    let row = r.row(0);
    assert!(row.draft_mark);
    let parts: Vec<(String, bool)> = (0..row.parts.row_count()).map(|i| row.parts.row_data(i).unwrap()).map(|p| (p.text.to_string(), p.hit)).collect();
    assert!(parts.iter().any(|(t, h)| *h && t == "budget"), "{parts:?}");
}

#[test]
fn snippet_with_line_breaks_publishes_single_line_parts() {
    let mut r = rig(&["alpha\nbeta budget\r\n\tgamma\ndelta"]);
    r.search("budget");
    let row = r.row(0);
    let parts: Vec<(String, bool)> = row.parts.iter().map(|p| (p.text.to_string(), p.hit)).collect();
    assert!(!parts.is_empty());
    assert!(parts.iter().all(|(t, _)| !t.chars().any(|c| c.is_control())), "{parts:?}");
    assert!(parts.iter().any(|(t, h)| *h && t == "budget"), "{parts:?}");
}

#[test]
fn a_copy_hit_says_so_after_its_snippet() {
    let mut r = rig(&[]);
    let id = ulid::Ulid::new();
    for f in ["n.md", "n copy.md"] {
        std::fs::write(r.st.store.root().join(f), format!("---\nid: {id}\n---\nsame budget\n")).unwrap();
        service::index_saved(&r.st, std::path::Path::new(f));
    }
    r.open();
    r.search("budget");
    let texts: Vec<String> = (0..r.rows()).map(|i| r.row(i).parts.iter().map(|p| p.text.to_string()).collect()).collect();
    let mut texts = texts;
    texts.sort();
    assert_eq!(texts, ["same budget", "same budget · copy"]);
}

#[test]
fn a_conflicted_hit_says_conflict() {
    let mut r = rig(&["solitary budget"]);
    let rel = std::path::PathBuf::from(service::recent_logic(&r.st, None, 5).unwrap().remove(0).rel_path);
    crate::sync::leave_a_choice(&r.st, &rel, "solitary");
    service::index_saved(&r.st, &rel);
    r.open();
    r.search("budget");
    let texts: Vec<String> = (0..r.rows()).map(|i| r.row(i).parts.iter().map(|p| p.text.to_string()).collect()).collect();
    assert_eq!(texts, ["walrus budget · conflict"], "the hit follows the note's file");
}

#[test]
fn search_bar_has_copy() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(&NOTES);
    assert!(ElementHandle::find_by_accessible_label(&r.ui, "Exit search").next().is_none(), "not in compose");
    r.open();
    assert!(ElementHandle::find_by_accessible_label(&r.ui, "Search notes").next().is_some());
    assert!(ElementHandle::find_by_accessible_label(&r.ui, "Exit search").next().is_some());
}

#[test]
fn exit_button_sends_esc() {
    use i_slint_backend_testing::ElementHandle;
    let r = rig(&NOTES);
    r.open();
    let b = ElementHandle::find_by_accessible_label(&r.ui, "Exit search").next().unwrap();
    b.invoke_accessible_default_action();
    assert_eq!(r.nav.top_view(), 0);
}

#[test]
fn prefix_hit_highlights_only_matched_part() {
    let mut r = rig(&["the fifth note"]);
    r.search("fi");
    let parts: Vec<(String, bool)> = r.row(0).parts.iter().map(|p| (p.text.to_string(), p.hit)).collect();
    assert!(parts.contains(&("fi".to_string(), true)), "{parts:?}");
    assert!(parts.contains(&("fth note".to_string(), false)), "{parts:?}");
    assert!(!parts.iter().any(|(t, h)| *h && t.contains("fth")), "{parts:?}");
}

#[test]
fn search_room_caps_the_results_region() {
    let texts: Vec<String> = (0..20).map(|i| format!("budget {i:02}")).collect();
    let refs: Vec<&str> = texts.iter().map(|s| s.as_str()).collect();
    let mut r = rig(&refs);
    // The region is stepped by `FrameCtl` on the frame clock (unattached here: no window sizing).
    let cfg = MotionConfig::default();
    let clock = HistoryCtl::new(r.st.clone(), r.ui.as_weak(), &cfg);
    let frame = crate::panel::frame_ctl::FrameCtl::new(r.ui.as_weak(), &cfg, clock.clone());
    let t = Cell::new(0.0);
    let frames = |n: usize| {
        for _ in 0..n {
            t.set(t.get() + 8.0);
            clock.set_clock(Some(t.get()));
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(8));
            frame.before_render();
        }
    };
    r.ui.set_search_room(250.0);
    r.open();
    r.search("budget");
    assert_eq!(r.rows(), 20);
    frames(200);
    let stack = r.ui.get_card_h() - r.ui.get_compose_h(); // results region + search bar
    assert!(stack <= 250.0 + 0.01, "{stack}");
    assert!(stack > 200.0, "capped, not collapsed: {stack}");
    r.ui.set_search_room(100000.0);
    frames(200);
    assert!((r.ui.get_card_h() - r.ui.get_compose_h()) > 400.0, "uncapped: up to 420 + the bar");
}

#[test]
fn max_h_caps_the_results_height() {
    let mut r = rig(&["budget a", "budget b", "budget c", "budget d", "budget e"]);
    r.open();
    r.search("budget");
    assert_eq!((r.rows(), r.ui.get_search_h()), (5, 130.0));
    r.s.set_max_h(52.0);
    assert_eq!(r.ui.get_search_h(), 52.0, "applies at once");
    r.search("budge");
    assert_eq!((r.rows(), r.ui.get_search_h()), (5, 52.0), "and to the next hits");
}

#[test]
fn a_search_row_carries_each_tag_with_its_hue() {
    use crate::theme::tags::tag_hue;
    let mut r = rig(&[]);
    let a = service::save_logic(&r.st, "budget one #work #Idea/x", None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
    service::index_saved(&r.st, &a.rel);
    r.open();
    r.search("budget");
    let got: Vec<(String, i32)> = r.row(0).tags.iter().map(|t| (t.text.to_string(), t.hue)).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    for (text, hue) in &got {
        assert_eq!(*hue, tag_hue(text) as i32);
    }
    assert!(got.iter().any(|(t, _)| t == "work"));
}

/// The notes a delete waits on are no hits: the searcher's answer is cut, and a query that's up publishes again.
#[test]
fn a_hidden_note_is_no_hit() {
    let mut r = rig(&NOTES);
    let all = service::search_logic(&r.st, "budget", LIMIT).unwrap();
    assert_eq!(all.len(), 3);
    let gone = all[0].note.rel_path.clone();
    let answer = all.clone();
    r.s.set_searcher(move |_| Ok(answer.clone()));
    r.open();
    r.search("budget");
    assert_eq!(r.rows(), 3);
    r.s.set_hidden([gone.clone()].into_iter().collect());
    assert_eq!(r.rows(), 2, "a query that's up publishes again");
    r.search("budget alpha");
    assert_eq!(r.rows(), 2);
    assert!(r.s.selected_hit().is_some_and(|i| i < 2), "the selection counts the kept hits");
    r.s.set_hidden(Default::default());
    assert_eq!(r.rows(), 3);
}

#[test]
fn a_tag_search_marks_the_tag_in_text_and_pill() {
    let mut r = rig(&["lunch #plan #work with the team"]);
    r.open();
    r.search("#work");
    let row = r.row(0);
    let pills: Vec<(String, bool)> = row.tags.iter().map(|t| (t.text.trim_start_matches('#').to_string(), t.hit)).collect();
    assert_eq!(pills, [("work".to_string(), true), ("plan".to_string(), false)]);
    assert!(row.parts.iter().any(|p| p.hit && p.text == "#work"), "{:?}", row.parts.iter().collect::<Vec<_>>());
}

#[test]
fn a_partial_tag_is_marked_whole() {
    let mut r = rig(&["plan the #workshop day"]);
    r.open();
    r.search("#wo");
    let row = r.row(0);
    assert!(row.parts.iter().any(|p| p.hit && p.text == "#workshop"), "{:?}", row.parts.iter().collect::<Vec<_>>());
    let first = row.tags.row_data(0).unwrap();
    assert_eq!((first.text.trim_start_matches('#'), first.hit), ("workshop", true));
}

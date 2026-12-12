//! Note view tests: real `PanelWindow`, real `AppState`, the real router.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::ElementHandle;
use notrino_core::drafts::DraftMode;
use slint::platform::WindowEvent;
use slint::ComponentHandle;

use super::*;
use crate::motion::config::MotionConfig;
use crate::panel::history_ctl::HistoryCtl;
use crate::panel::nav::NavKey;
use crate::panel::nav_ctl::{Landing, NavCtl};
use crate::panel::search_ctl::SearchCtl;
use crate::error::Notice;
use crate::service::{self, NoteRefDto, NoteSummaryDto, Resolve};
use notrino_core::AfterSave;

pub(crate) struct Rig {
    pub(crate) d: tempfile::TempDir,
    pub(crate) st: Arc<AppState>,
    pub(crate) ui: PanelWindow,
    pub(crate) nav: Rc<NavCtl>,
    pub(crate) note: Rc<NoteCtl>,
    /// What the notifier got, in order.
    pub(crate) notices: Rc<RefCell<Vec<Notice>>>,
    pub(crate) h: Rc<HistoryCtl>,
    pub(crate) t: std::cell::Cell<f64>,
    /// The note saves sent (`NoteCtl::set_on_late`), until `land` lands them.
    pub(crate) lates: Rc<RefCell<Vec<NoteSent>>>,
    /// Told once a landed save's note is in the index (`NoteCtl::set_indexed`).
    indexed: std::sync::mpsc::Receiver<()>,
}

/// `texts` are saved oldest first, one second apart.
pub(crate) fn rig(texts: &[&str]) -> Rig {
    rig_with(texts, AfterSave::Close)
}

pub(crate) fn rig_with(texts: &[&str], after: AfterSave) -> Rig {
    rig_prep(texts, after, |_| {})
}

/// `rig_with`, with `prep` run on the app state first.
pub(crate) fn rig_prep(texts: &[&str], after: AfterSave, prep: impl FnOnce(&mut AppState)) -> Rig {
    i_slint_backend_testing::init_no_event_loop();
    let d = tempfile::tempdir().unwrap();
    let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), after_save_earlier: after, ..Default::default() }).unwrap();
    prep(&mut st);
    let st = Arc::new(st);
    let base = chrono::Local::now().fixed_offset() - chrono::Duration::seconds(texts.len() as i64 + 5);
    for (i, t) in texts.iter().enumerate() {
        let r = service::save_logic(&st, t, None, false, &[], base + chrono::Duration::seconds(i as i64)).unwrap();
        service::index_saved(&st, &r.rel);
    }
    let ui = crate::app::key_tests::panel();
    let h = HistoryCtl::new(st.clone(), ui.as_weak(), &MotionConfig::default());
    h.connect(&ui);
    let nav = NavCtl::new(st.clone(), ui.as_weak(), h.clone());
    nav.connect(&ui);
    let note = NoteCtl::new(st.clone(), ui.as_weak());
    let notices = Rc::new(RefCell::new(Vec::new()));
    let n = notices.clone();
    note.set_notifier(move |m| n.borrow_mut().push(m));
    let lates = Rc::new(RefCell::new(Vec::new()));
    let l = lates.clone();
    note.set_on_late(move |s| l.borrow_mut().push(s));
    let (told, indexed) = std::sync::mpsc::channel();
    note.set_indexed(Arc::new(move || {
        let _ = told.send(());
    }));
    nav.set_note(note.clone());
    ui.show().unwrap();
    ui.invoke_focus_panel();
    h.on_show();
    h.set_reduce_motion(false);
    let r = Rig { d, st, ui, nav, note, notices, h, t: std::cell::Cell::new(1000.0), lates, indexed };
    r.h.set_clock(Some(r.t.get()));
    r
}

impl Rig {
    /// The `i`-th newest note.
    pub(crate) fn summary(&self, i: usize) -> NoteSummaryDto {
        service::recent_logic(&self.st, None, 50).unwrap().remove(i)
    }

    pub(crate) fn target(&self, i: usize) -> NoteRefDto {
        let s = self.summary(i);
        NoteRefDto { id: s.id, rel_path: s.rel_path }
    }

    pub(crate) fn open(&self, i: usize, append: bool) -> bool {
        let s = self.summary(i);
        self.nav.open_note(NoteRefDto { id: s.id, rel_path: s.rel_path }, s.first_line, Some(s.created), append)
    }

    pub(crate) fn key(&self, k: NavKey) -> bool {
        self.nav.on_key(k, false)
    }

    pub(crate) fn typed(&self, s: &str) {
        let w = self.ui.window();
        for ch in s.chars() {
            w.dispatch_event(WindowEvent::KeyPressed { text: ch.to_string().into() });
            w.dispatch_event(WindowEvent::KeyReleased { text: ch.to_string().into() });
        }
    }

    pub(crate) fn text(&self) -> String {
        self.ui.get_text().to_string()
    }

    pub(crate) fn drafts(&self) -> Vec<service::DraftDto> {
        service::list_drafts_logic(&self.st).unwrap()
    }

    pub(crate) fn has_label(&self, l: &str) -> bool {
        ElementHandle::find_by_accessible_label(&self.ui, l).next().is_some()
    }

    pub(crate) fn run(&self, ms: f64) {
        let end = self.t.get() + ms;
        while self.t.get() < end {
            self.t.set(self.t.get() + 8.0);
            self.h.set_clock(Some(self.t.get()));
            self.h.tick_at(self.t.get());
        }
    }

    /// Opens the drawer and picks the `i`-th newest note with Enter, as a user would.
    pub(crate) fn pick_from_history(&self, append: bool) {
        self.h.open(true);
        self.run(1200.0);
        assert_eq!(self.nav.top_view(), 1);
        assert!(self.nav.on_key(NavKey::Enter, append));
        self.run(1200.0);
        assert_eq!(self.nav.top_view(), 3);
    }

    /// Replaces the editor text as typing would (the Save button follows).
    pub(crate) fn set(&self, t: &str) {
        self.ui.set_text(t.into());
        self.nav.note_edited(t);
    }

    pub(crate) fn file(&self, i: usize) -> String {
        std::fs::read_to_string(self.d.path().join(self.target(i).rel_path)).unwrap()
    }

    /// The texts of what the notifier got.
    pub(crate) fn texts(&self) -> Vec<String> {
        self.notices.borrow().iter().map(|n| n.text().to_string()).collect()
    }

    /// Lands the note saves sent, in order, as the app does (`Ctl::note_late_saved`): each waited for, landed by the
    /// router, its notice delivered through the notifier. Once the notes it wrote are in the index (off this thread),
    /// the lists show them, as the app's indexed hook has them (`NavCtl::notes_changed`).
    pub(crate) fn land(&self) {
        let sent: Vec<NoteSent> = self.lates.borrow_mut().drain(..).collect();
        let mut wrote = 0;
        for s in sent {
            let r = s.late.wait();
            wrote += usize::from(matches!(r, Ok(Wrote::Done(..))));
            if let Some(n) = self.nav.note_late_saved(s.seq, r).notice {
                self.note.notify(n);
                self.note.flush_notices();
            }
        }
        for _ in 0..wrote {
            self.indexed.recv_timeout(std::time::Duration::from_secs(10)).expect("indexed");
        }
        if wrote > 0 {
            self.nav.notes_changed();
        }
    }

    pub(crate) fn hash(&self, i: usize) -> String {
        let t = self.target(i);
        service::open_note_by_id_logic(&self.st, &t.rel_path, Some(&t.id)).unwrap().base_hash
    }
}

#[test]
fn enter_edit_loads_body_and_parks_compose() {
    let r = rig(&["note one"]);
    r.ui.set_text("draft".into());
    assert!(r.open(0, false));
    assert_eq!(r.nav.top_view(), 3);
    assert!(r.text().contains("note one"), "the editor holds the body: {:?}", r.text());
    assert_eq!(r.ui.get_note_mode(), 0);
    assert_eq!(r.ui.get_save_label(), "Save edit");
    assert!(!r.ui.get_read_only());
    assert!(r.ui.get_note_editable());
    assert!(r.key(NavKey::Esc));
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.text(), "draft", "Esc restores the parked compose text");
    assert_eq!(r.ui.get_save_label(), "Save");
}

#[test]
fn append_starts_blank() {
    let r = rig(&["note one"]);
    r.ui.set_text("draft".into());
    assert!(r.open(0, true));
    assert_eq!(r.text(), "");
    assert_eq!(r.ui.get_note_mode(), 1);
    assert_eq!(r.ui.get_save_label(), "Append");
    assert!(!r.ui.get_read_only());
    r.key(NavKey::Esc);
    assert_eq!(r.text(), "draft");
}

#[test]
fn switch_keeps_each_buffer() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.typed("EDITED");
    let edit = r.text();
    assert!(edit.contains("EDITED"));
    assert!(r.key(NavKey::CmdE));
    assert_eq!(r.ui.get_note_mode(), 1);
    assert_eq!(r.text(), "", "append starts blank");
    r.typed("APPENDED");
    let append = r.text();
    assert!(r.key(NavKey::CmdE));
    assert_eq!(r.ui.get_note_mode(), 0);
    assert_eq!(r.text(), edit, "the edit text came back");
    r.key(NavKey::CmdE);
    assert_eq!(r.text(), append, "and so did the append text");
}

#[test]
fn switching_to_edit_from_an_append_open_loads_the_body() {
    let r = rig(&["note one"]);
    r.open(0, true);
    assert!(r.key(NavKey::CmdE));
    assert!(r.text().contains("note one"));
    assert_eq!(r.ui.get_save_label(), "Save edit");
    assert!(r.ui.get_can_save(), "the loaded edit can be saved");
}

#[test]
fn readonly_note_offers_append_only() {
    let r = rig(&[]);
    std::fs::write(r.d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
    let t = NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
    assert!(r.nav.open_note(t, "bad".into(), None, false));
    assert!(r.ui.get_read_only());
    assert!(!r.ui.get_note_editable());
    assert!(r.text().contains("body text"));
    assert!(r.has_label("Can't edit: invalid front matter"));
    assert!(r.has_label("Switch to append ⌘E"));
    r.key(NavKey::CmdE);
    assert_eq!(r.ui.get_note_mode(), 1);
    assert!(!r.ui.get_read_only());
    assert!(!r.has_label("Switch to edit ⌘E"), "never offered back");
    r.key(NavKey::CmdE);
    assert_eq!(r.ui.get_note_mode(), 1, "stays in append");
}

#[test]
fn leave_unchanged_edit_writes_no_draft() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.key(NavKey::Esc);
    assert!(r.drafts().is_empty());
    r.open(0, false);
    r.key(NavKey::CmdE); // a blank append buffer
    r.key(NavKey::Esc);
    assert!(r.drafts().is_empty(), "blank append leaves nothing either");
}

#[test]
fn leave_changed_edit_writes_edit_draft_with_hash() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.typed("✎");
    r.key(NavKey::Esc);
    let d = r.drafts();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].mode, DraftMode::Edit);
    assert_eq!(d[0].target.as_ref().unwrap().id, r.target(0).id);
    assert_eq!(d[0].base_hash.as_deref(), Some(r.hash(0).as_str()));
    assert!(d[0].text.contains('✎'));
    // Esc never writes the note.
    let on_disk = std::fs::read_to_string(r.d.path().join(&r.target(0).rel_path)).unwrap();
    assert!(!on_disk.contains('✎'));
}

#[test]
fn leave_keeps_both_buffers() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.typed("E");
    r.key(NavKey::CmdE);
    r.typed("A");
    r.key(NavKey::Esc);
    let modes: Vec<_> = r.drafts().iter().map(|d| d.mode).collect();
    assert_eq!(modes.len(), 2);
    assert!(modes.contains(&DraftMode::Edit) && modes.contains(&DraftMode::Append));
}

#[test]
fn cmd_n_from_a_note_leaves_drafts_and_restores_compose() {
    let r = rig(&["note one"]);
    r.ui.set_text("parked".into());
    r.open(0, false);
    r.typed("X");
    assert!(r.key(NavKey::CmdN));
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.text(), "parked");
    assert_eq!(r.drafts().len(), 1);
}

#[test]
fn hide_from_a_note_leaves_drafts_and_restores_compose() {
    let r = rig(&["note one"]);
    r.ui.set_text("x".into());
    r.open(0, false);
    r.typed("E");
    r.nav.on_hide();
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.text(), "x");
    let d = r.drafts();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].mode, DraftMode::Edit);
}

#[test]
fn autosave_follows_autosave_args() {
    let r = rig(&["note one"]);
    let draft = || std::fs::read_to_string(r.st.drafts_dir().join("draft.md")).ok();
    r.open(0, false);
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert!(draft().is_none(), "an unchanged edit writes nothing");
    r.typed("X");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert!(draft().unwrap().contains('X'), "a changed edit is the current draft");
    r.key(NavKey::CmdE);
    r.typed("  ");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert!(draft().unwrap().contains('X'), "a blank append writes nothing: the edit draft stays");
    // Leaving puts the (blank) compose text back as the current draft: blank clears it.
    r.key(NavKey::Esc);
    assert!(draft().is_none(), "{:?}", draft());
}

/// A note draft the drafts folder takes clears a draft line (`draft_ok`); an autosave it refuses raises its line. A
/// leave draft it refuses (its `drafts` is a file) waits in memory with no line in the panel (the icon warns of it), and
/// clears nothing, even though the compose text's write that follows lands.
#[test]
fn a_note_draft_the_folder_refuses_raises_its_line_and_one_it_takes_clears_it() {
    let r = rig(&["note one"]);
    let oks = Rc::new(std::cell::Cell::new(0));
    let o = oks.clone();
    r.note.set_draft_ok(move || o.set(o.get() + 1));
    r.open(0, false);
    r.typed("X");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert_eq!((oks.get(), r.notices.borrow().len()), (1, 0), "the autosave landed");
    r.st.refuse_drafts();
    r.typed("Y");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert_eq!(*r.notices.borrow(), [Notice::DraftBlocked("Draft couldn't be saved anywhere · text kept here".into())]);
    assert_eq!(oks.get(), 1);
    r.st.allow_drafts();
    r.typed("Z");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    assert_eq!(oks.get(), 2, "taken again: the line goes");
    let drafts = r.st.drafts_dir().join("drafts");
    let _ = std::fs::remove_dir_all(&drafts);
    std::fs::write(&drafts, "a file where the drafts go").unwrap();
    r.key(NavKey::Esc);
    assert_eq!(r.notices.borrow().len(), 1, "no new line: {:?}", r.texts());
    assert_eq!(oks.get(), 2, "a refused write in the same step clears nothing");
    assert_eq!(r.st.unsaved.lock().unwrap().len(), 1, "the edit draft waits in memory");
}

/// Ruling 23: the drafts folder can't keep the note's text as a dismissed draft at ⌘↩ (its `drafts` folder is a file).
/// The save goes all the same, but the note stays with its text and the draft line until it lands; the keep waits in
/// memory, which `wrote` tells the app (its icon warns of it). Landed, the append's text leaves the editor, once in the
/// note.
#[test]
fn a_note_save_whose_draft_the_drafts_folder_refuses_stays_until_it_lands() {
    let r = rig(&["note one"]);
    let wrote = Rc::new(std::cell::Cell::new(0));
    let w = wrote.clone();
    r.note.set_wrote(move || w.set(w.get() + 1));
    r.ui.set_text("compose text".into());
    r.open(0, true);
    r.set("a later thought");
    let dir = r.st.drafts_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("drafts"), "in the way").unwrap();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    assert_eq!((r.nav.top_view(), r.text().as_str()), (3, "a later thought"));
    assert_eq!(r.texts(), ["Draft couldn't be saved anywhere · text kept here"]);
    assert_eq!(r.st.unsaved.lock().unwrap().len(), 1);
    assert!(wrote.get() > 0);
    r.land();
    let t = r.texts();
    assert!(t.len() == 2 && t[1].starts_with("Added to "), "{t:?}");
    assert_eq!((r.nav.top_view(), r.text().as_str()), (3, ""), "nothing to append again");
    assert_eq!(r.file(0).matches("a later thought").count(), 1);
}

/// Review M2: a save that closes the panel, whose `leave` can write the parked compose text as the current draft
/// nowhere (`draft.md` is a folder). That text is leaving the screen (it is kept as a dismissed draft), so no line
/// goes into the panel for the next show.
#[test]
fn a_closing_save_whose_parked_text_has_no_current_draft_raises_no_line() {
    let r = rig(&["note one"]);
    r.ui.set_text("compose text".into());
    r.open(0, true);
    r.set("a later thought");
    std::fs::create_dir_all(r.st.drafts_dir().join("draft.md")).unwrap();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert!(r.texts().iter().all(|t| t != "Draft couldn't be saved anywhere · text kept here"), "{:?}", r.texts());
    assert!(r.drafts().iter().any(|d| d.text.trim() == "compose text"), "kept as a dismissed draft");
    assert_eq!(r.file(0).matches("a later thought").count(), 1);
}

/// Leaving a note whose draft the drafts folder can't keep (its `drafts` folder is a file), with a blank compose text:
/// the keep waits in memory, and the blank compose text never clears the note's current draft, the note text's only copy
/// on disk.
#[test]
fn a_blank_compose_text_never_clears_the_draft_of_a_note_keep_that_failed() {
    let r = rig(&["note one"]);
    assert!(r.open(0, true));
    r.set("a later thought");
    r.note.flush_autosave();
    let dir = r.st.drafts_dir();
    let current = || std::fs::read_to_string(dir.join("draft.md")).unwrap_or_default();
    assert!(current().contains("a later thought"), "{:?}", current());
    std::fs::write(dir.join("drafts"), "in the way").unwrap();
    assert!(r.key(NavKey::Esc));
    assert_eq!(r.st.unsaved.lock().unwrap().len(), 1);
    assert!(current().contains("a later thought"), "{:?}", current());
}

/// Leaving a note with a blank compose text while the drafts folder refuses writes clears the current draft, which it
/// can't: no line, since there is no draft to keep, and no `draft_ok` either.
#[test]
fn leaving_with_a_blank_compose_text_while_drafts_are_refused_raises_no_line() {
    let r = rig(&["note one"]);
    let oks = Rc::new(std::cell::Cell::new(0));
    let o = oks.clone();
    r.note.set_draft_ok(move || o.set(o.get() + 1));
    r.open(0, false);
    r.st.refuse_drafts();
    r.key(NavKey::Esc);
    r.st.allow_drafts();
    assert_eq!((r.notices.borrow().len(), oks.get()), (0, 0), "{:?}", r.texts());
    assert_eq!(r.nav.top_view(), 0);
}

#[test]
fn leave_reissues_the_compose_autosave() {
    let r = rig(&["note one"]);
    r.ui.set_text("keep me".into());
    r.open(0, false);
    r.typed("X");
    r.nav.note_edited(&r.text());
    r.note.flush_autosave();
    r.key(NavKey::Esc);
    let cur = std::fs::read_to_string(r.st.drafts_dir().join("draft.md")).unwrap();
    assert!(cur.contains("keep me") && !cur.contains('X'), "{cur:?}");
}

fn keep(r: &Rig, text: &str, target: &NoteRefDto, mode: DraftMode, hash: Option<&str>) -> String {
    assert!(matches!(service::keep_draft_logic(&r.st, text, Some(target), Some(mode), hash, chrono::Local::now().fixed_offset()), service::Kept::Folder));
    r.drafts()[0].id.clone()
}

#[test]
fn restore_edit_draft_with_changed_hash_shows_conflict() {
    let r = rig(&["note one"]);
    let id = keep(&r, "my edit", &r.target(0), DraftMode::Edit, Some("stale-hash"));
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert_eq!(r.nav.top_view(), 3);
    assert!(r.ui.get_note_conflict());
    assert_eq!(r.text(), "my edit");
    assert!(!r.ui.get_can_save(), "a conflict blocks the save");
    assert!(r.has_label("Note changed since you opened it"));
    assert!(r.drafts().is_empty(), "the draft was taken");
}

#[test]
fn restore_edit_draft_with_matching_hash_is_clean() {
    let r = rig(&["note one"]);
    let h = r.hash(0);
    let id = keep(&r, "my edit", &r.target(0), DraftMode::Edit, Some(&h));
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert!(!r.ui.get_note_conflict());
    assert_eq!(r.text(), "my edit");
    assert!(r.ui.get_can_save());
    // The text differs from the body (loaded is kept): leaving writes the draft again.
    r.key(NavKey::Esc);
    assert_eq!(r.drafts().len(), 1);
}

#[test]
fn restore_edit_draft_without_a_hash_is_a_conflict() {
    let r = rig(&["note one"]);
    let id = keep(&r, "my edit", &r.target(0), DraftMode::Edit, None);
    assert!(r.nav.open_draft(&id).is_some());
    assert!(r.ui.get_note_conflict(), "never a silent re-base");
}

#[test]
fn restore_append_draft_opens_append_with_its_text() {
    let r = rig(&["note one"]);
    let id = keep(&r, "later thought", &r.target(0), DraftMode::Append, None);
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert_eq!(r.ui.get_note_mode(), 1);
    assert_eq!(r.text(), "later thought");
    assert!(r.ui.get_can_save());
}

/// Only a new note's draft holds pictures: one for an edit or an append that held some would lose them in the restore,
/// and a debug build says so.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a draft for an edit or an append holds pictures")]
fn an_append_draft_with_pictures_is_caught() {
    let r = rig(&["note one"]);
    let t = r.target(0);
    let target = notrino_core::note::NoteRef { id: ulid::Ulid::from_string(&t.id).unwrap(), rel_path: t.rel_path.into() };
    let pasted = PictureSource::Pasted { bytes: Arc::new(b"png".to_vec()), ext: "png".into() };
    let d = r.st.drafts.push("later", Some(&target), DraftMode::Append, None, None, &[pasted], chrono::Local::now().fixed_offset());
    r.nav.open_draft(&d.unwrap().unwrap().id.to_string());
}

#[test]
fn restore_edit_draft_of_a_deleted_note_goes_to_compose() {
    let r = rig(&["note one"]);
    let t = r.target(0);
    let id = keep(&r, "my edit", &t, DraftMode::Edit, Some("h"));
    std::fs::remove_file(r.d.path().join(&t.rel_path)).unwrap();
    r.ui.set_text("busy".into());
    // As `Ctl::restore_draft` does first: the compose text is the notes folder's current draft.
    assert!(matches!(service::draft_autosave_logic(&r.st, "busy", None, None, None), service::Kept::Folder));
    let l = r.nav.open_draft(&id);
    assert!(matches!(l, Some(Landing::Compose(_))));
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.text(), "my edit");
    assert_eq!(*r.notices.borrow(), [Notice::Degraded("That note was deleted · saving makes a new note".into())]);
    let d = r.drafts();
    assert_eq!(d.len(), 1, "the restore set the busy compose text aside");
    assert_eq!(d[0].mode, DraftMode::New);
    assert_eq!(d[0].text, "busy");
}

/// A full history (`keep` 3): leaving a restored note discards the compose text's set-aside entry before it keeps the
/// note's draft, so no other draft is pruned to make room for the one about to go.
#[test]
fn leaving_a_restored_note_with_a_full_history_keeps_the_oldest_draft() {
    let r = rig(&["note one"]);
    r.st.drafts.set_limits(3, 7);
    let now = chrono::Local::now().fixed_offset();
    for (text, ago) in [("old1", 10), ("old2", 9)] {
        r.st.drafts.push(text, None, DraftMode::New, None, None, &[], now - chrono::Duration::minutes(ago)).unwrap();
    }
    let id = keep(&r, "later thought", &r.target(0), DraftMode::Append, None);
    r.ui.set_text("typing".into());
    // As `Ctl::restore_draft` does first: the compose text is the notes folder's current draft.
    assert!(matches!(service::draft_autosave_logic(&r.st, "typing", None, None, None), service::Kept::Folder));
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    let texts = || r.drafts().into_iter().map(|d| d.text).collect::<Vec<_>>();
    assert_eq!(texts(), ["typing", "old2", "old1"]);
    assert!(r.key(NavKey::Esc));
    assert_eq!(r.text(), "typing");
    assert_eq!(texts(), ["later thought", "old2", "old1"]);
}

/// A note that can't be read (not a deleted one) leaves its draft in the list: nothing is restored, the line says so,
/// and it never says the note was deleted.
#[cfg(unix)]
#[test]
fn a_draft_whose_note_cant_be_read_is_not_restored() {
    use std::os::unix::fs::PermissionsExt;
    let r = rig(&["note one"]);
    let t = r.target(0);
    let id = keep(&r, "my edit", &t, DraftMode::Edit, Some("h"));
    let file = r.d.path().join(&t.rel_path);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("skipped: file modes aren't enforced here (root?)");
        return;
    }
    let l = r.nav.open_draft(&id);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(l, Some(Landing::Refused)));
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(*r.notices.borrow(), [Notice::Blocked("Draft couldn't be restored · it stays in the list".into())]);
    assert_eq!(r.drafts().len(), 1);
}

/// The notes folder's writes are held up (held here) as a note draft is restored: the restore never waits on them. Its
/// note's read goes behind them on the I/O worker (`Pending`), nothing restored yet; once it lands, the note opens with
/// the draft, and it leaves the list.
#[test]
fn a_note_draft_restore_never_waits_on_the_notes_folders_writes() {
    let r = rig_prep(&["note one"], AfterSave::Close, |st| st.timeouts.draft = std::time::Duration::from_millis(20));
    let (tx, rx) = std::sync::mpsc::channel::<crate::panel::nav_ctl::NavDelivery>();
    let tx = std::sync::Mutex::new(tx);
    r.nav.set_hop(Arc::new(move |d| {
        let _ = tx.lock().unwrap().send(d);
    }));
    let t = notrino_core::note::NoteRef { id: r.target(0).id.parse().unwrap(), rel_path: r.target(0).rel_path.into() };
    let id = r.st.drafts.push("later thought", Some(&t), DraftMode::Append, None, None, &[], chrono::Local::now().fixed_offset()).unwrap().unwrap().id.to_string();
    let hold = r.st.io.hold();
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Pending)));
    assert_eq!((r.nav.top_view(), r.drafts().len()), (0, 1), "nothing restored yet");
    drop(hold);
    let landed = rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the note's read landed");
    landed(&r.nav);
    assert_eq!((r.nav.top_view(), r.text().as_str()), (3, "later thought"));
    assert!(r.notices.borrow().is_empty(), "{:?}", r.texts());
    assert!(r.drafts().is_empty());
}

#[test]
fn open_failure_toasts_and_steps_back() {
    let r = rig(&["note one"]);
    r.ui.set_text("draft".into());
    let t = NoteRefDto { id: "01JMISSING0000000000000000".into(), rel_path: "nope.md".into() };
    assert!(!r.nav.open_note(t, "x".into(), None, false));
    assert_eq!(*r.notices.borrow(), [Notice::Blocked("Can't open that note · it was moved or deleted".into())]);
    assert_eq!(r.nav.top_view(), 0);
    assert_eq!(r.text(), "draft");
    assert!(r.drafts().is_empty());
}

#[test]
fn mode_bar_copy() {
    let r = rig(&["note one"]);
    assert!(!r.has_label("← Back"), "no mode bar in compose");
    r.open(0, false);
    assert!(r.has_label("← Back"));
    r.typed("x"); // reading ends: the chip shows
    assert!(r.has_label("Editing"));
    assert!(r.has_label("Switch to append ⌘E"));
    let hm = crate::panel::note_ctl::hhmm(&r.summary(0).created).unwrap();
    r.key(NavKey::CmdE);
    assert!(r.has_label(&format!("Appending to {hm}")));
    assert!(r.has_label("Switch to edit ⌘E"));
    assert!(!r.has_label("Editing"));
}

#[test]
fn back_control_is_esc() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.ui.invoke_nav_key(3, false);
    assert_eq!(r.nav.top_view(), 0);
}

#[test]
fn keys_in_a_note_pass_through_but_cmd_return_is_consumed() {
    let r = rig(&["note one"]);
    r.open(0, false);
    assert!(!r.key(NavKey::Up));
    assert!(r.key(NavKey::CmdEnter), "the router consumes ⌘↩ in a note (`Ctl::save` runs the save)");
    assert_eq!(r.nav.top_view(), 3);
}

/// The real notifier renders, which reads the nav stack: it must never run under a nav borrow.
#[test]
fn notices_may_reach_back_into_the_router() {
    let r = rig(&["note one"]);
    let nav = r.nav.clone();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    r.note.set_notifier(move |m| {
        s.borrow_mut().push((m.text().to_string(), nav.top_view()));
    });
    // Open failure.
    let t = NoteRefDto { id: "01JMISSING0000000000000000".into(), rel_path: "nope.md".into() };
    assert!(!r.nav.open_note(t, "x".into(), None, false));
    // First visit to edit fails after an append open: the note vanished.
    let t = r.target(0);
    r.open(0, true);
    std::fs::remove_file(r.d.path().join(&t.rel_path)).unwrap();
    r.key(NavKey::CmdE);
    let seen = seen.borrow();
    assert_eq!(seen.len(), 2, "{seen:?}");
    let gone = "Can't open that note · it was moved or deleted".to_string();
    assert_eq!(seen[0], (gone.clone(), 0));
    assert_eq!(seen[1], (gone, 3));
}

#[test]
fn edit_save_writes_and_toasts_saved() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.set("rewritten body");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(r.nav.top_view(), 0, "the note level is popped at once");
    assert!(r.notices.borrow().is_empty(), "nothing said until it lands");
    r.land();
    assert!(r.file(0).contains("rewritten body"));
    assert_eq!(*r.notices.borrow(), [Notice::Success("Saved".into())]);
    assert!(r.drafts().is_empty(), "the draft kept of its text went as it landed");
}

#[test]
fn append_save_toasts_added_to() {
    let r = rig(&["note one"]);
    r.open(0, true);
    r.set("a later thought");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    r.land();
    let f = r.file(0);
    assert!(f.contains("note one") && f.contains("a later thought"), "{f}");
    let t = r.notices.borrow();
    assert_eq!(t.len(), 1);
    assert!(matches!(&t[0], Notice::Success(s) if s.starts_with("Added to ")), "{t:?}");
}

/// An edit whose note changed elsewhere so that they can't merge: the save meets it on the worker, writes nothing, and
/// says so; the level let go of the text at once, and the draft kept of it stays. No bar: the note is gone from view.
#[test]
fn conflict_writes_nothing_and_keeps_the_draft() {
    let r = rig(&["note one"]);
    r.open(0, false);
    let path = r.d.path().join(r.target(0).rel_path);
    std::fs::write(&path, "---\nid: x\n---\nexternal change\n").unwrap();
    let ext = std::fs::read(&path).unwrap();
    r.set("my text");
    assert!(r.ui.get_can_save());
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    r.land();
    assert_eq!(std::fs::read(&path).unwrap(), ext, "nothing was written");
    assert_eq!(*r.notices.borrow(), [Notice::Blocked(crate::toast::EDIT_CONFLICT_HIDDEN.into())]);
    let d = r.drafts();
    assert!(d.len() == 1 && d[0].mode == DraftMode::Edit && d[0].text == "my text", "{d:?}");
    assert_eq!(r.nav.top_view(), 0);
}

/// The file changed under an open edit, so that they can't merge: the notes folder's change shows the bar
/// (`NavCtl::notes_changed`).
fn conflicted(r: &Rig) -> std::path::PathBuf {
    r.open(0, false);
    let path = r.d.path().join(r.target(0).rel_path);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("note one", "external change")).unwrap();
    r.set("my text");
    r.nav.notes_changed();
    assert!(r.ui.get_note_conflict());
    path
}

#[test]
fn conflict_overwrite_replaces() {
    let r = rig(&["note one"]);
    let path = conflicted(&r);
    assert_eq!(r.nav.save_note(Resolve::Overwrite), Some(SaveOutcome::Hide));
    r.land();
    let f = std::fs::read_to_string(path).unwrap();
    assert!(f.contains("my text") && !f.contains("external change"), "{f}");
    assert_eq!(*r.notices.borrow(), [Notice::Success("Saved".into())]);
}

#[test]
fn conflict_keep_both_creates_new_and_keeps_original() {
    let r = rig(&["note one"]);
    let path = conflicted(&r);
    assert_eq!(r.nav.save_note(Resolve::KeepBoth), Some(SaveOutcome::Hide));
    r.land();
    let f = std::fs::read_to_string(path).unwrap();
    assert!(f.contains("external change") && !f.contains("my text"), "the original is untouched: {f}");
    // The Hide path indexes on a detached thread, so assert on the files, not the index.
    let mut bodies = Vec::new();
    let mut dirs = vec![r.d.path().to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|x| x == "md") {
                bodies.push(std::fs::read_to_string(p).unwrap());
            }
        }
    }
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(bodies.iter().any(|b| b.contains("my text")));
    assert_eq!(*r.notices.borrow(), [Notice::Success("Saved as a new note".into())]);
}

/// The notes folder stops answering (held here) during an append: nothing waits for it. The level lets go at once, a
/// draft holding its text, and nothing is said yet. Landing later, it says so once, and the draft goes.
#[test]
fn a_note_save_that_stalls_lets_go_and_lands_later_once() {
    let r = rig(&["note one"]);
    r.open(0, true);
    r.set("a later thought");
    let hold = r.st.io.hold();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(r.nav.top_view(), 0);
    assert!(r.notices.borrow().is_empty(), "{:?}", r.texts());
    let d = r.drafts();
    assert!(d.len() == 1 && d[0].mode == DraftMode::Append && d[0].text == "a later thought", "{d:?}");
    drop(hold);
    r.land();
    let t = r.texts();
    assert!(t.len() == 1 && t[0].starts_with("Added to "), "{t:?}");
    assert!(r.drafts().is_empty());
    assert_eq!(r.file(0).matches("a later thought").count(), 1);
}

/// M2: a save the note stayed for, its draft refused and waiting in memory (`AppState::unsaved`), lands: the note has
/// the text, so the draft waiting for it is dropped. Once the drafts folder takes drafts again, none repeats the note.
#[test]
fn a_landed_save_drops_its_draft_waiting_in_memory() {
    let r = rig(&["note one"]);
    r.open(0, true);
    r.set("a later thought");
    let dir = r.st.drafts_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("drafts"), "in the way").unwrap();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    assert_eq!(r.st.unsaved.lock().unwrap().len(), 1);
    r.land();
    assert!(r.st.unsaved.lock().unwrap().is_empty(), "the note has it");
    std::fs::remove_file(dir.join("drafts")).unwrap();
    assert_eq!(service::retry_unsaved(&r.st), 0);
    assert!(r.drafts().iter().all(|d| d.text != "a later thought"), "{:?}", r.drafts());
}

/// M3: an edit the note stayed for (its draft refused) lands as a conflict it can't merge. `left`: the note was left
/// before it landed; else what was typed since is still in it.
fn staying_edit_lands_as_a_conflict(left: bool) -> Rig {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.st.refuse_drafts();
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("note one", "external change")).unwrap();
    r.set("my text");
    let hold = r.st.io.hold();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    if left {
        assert!(r.key(NavKey::Esc));
    } else {
        r.set("my text, and more");
    }
    r.notices.borrow_mut().clear();
    drop(hold);
    r.land();
    r.st.allow_drafts();
    r
}

/// M3: with the same note still on top in edit mode, the bar shows, though its text changed meanwhile.
#[test]
fn a_staying_edit_that_lands_as_a_conflict_shows_the_bar() {
    let r = staying_edit_lands_as_a_conflict(false);
    assert!(r.ui.get_note_conflict(), "the bar");
    assert_eq!(r.text(), "my text, and more");
}

/// M3: with the note left, the panel says it wasn't saved.
#[test]
fn a_staying_edit_that_lands_as_a_conflict_after_its_note_left_says_so() {
    let r = staying_edit_lands_as_a_conflict(true);
    assert_eq!(*r.notices.borrow(), [Notice::Blocked(crate::toast::EDIT_CONFLICT_HIDDEN.into())]);
}

/// Review M4: an append the note stayed for (the drafts folder refused its draft) lands with its text still in the
/// editor, as it was saved: the editor is cleared, as an append that lets go leaves nothing to append again. Text
/// changed meanwhile stays.
#[test]
fn a_late_append_clears_its_text_left_unchanged_in_the_editor() {
    let r = rig(&["note one"]);
    r.open(0, true);
    r.st.refuse_drafts();
    let late_append = |typed: &str, then: Option<&str>| {
        r.set(typed);
        let hold = r.st.io.hold();
        assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
        if let Some(t) = then {
            r.set(t);
        }
        drop(hold);
        r.land();
    };
    late_append("a later thought", None);
    assert_eq!((r.text().as_str(), r.ui.get_can_save()), ("", false));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay), "nothing to append again");
    assert_eq!(r.file(0).matches("a later thought").count(), 1);
    late_append("second", Some("second, and more"));
    assert_eq!((r.text().as_str(), r.nav.top_view()), ("second, and more", 3), "changed meanwhile: it stays");
    r.st.allow_drafts();
}

/// An append carrying a picture is out (on the copy thread), then lands: its text is cleared and its picture goes too, so
/// there is nothing to append again (no second copy of the picture).
#[test]
fn a_late_append_takes_its_pictures_out_of_the_editor() {
    let r = rig(&["note one"]);
    let src = tempfile::tempdir().unwrap();
    std::fs::write(src.path().join("a.heic"), b"heic").unwrap();
    let p = notrino_core::store::PictureSource::File(src.path().join("a.heic"));
    r.open(0, true);
    r.note.set_pictures(vec![p.clone()]);
    r.set("a later thought");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    let sent = r.lates.borrow_mut().pop().unwrap();
    assert!(sent.attaching);
    let landed = r.nav.note_late_saved(sent.seq, sent.late.wait());
    assert_eq!(landed.appended, [p], "for the caller to take out of compose");
    assert_eq!((r.text().as_str(), r.ui.get_can_save()), ("", false));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay), "nothing to append again");
    let f = r.file(0);
    assert!(f.matches("a.heic)").count() == 1 && !f.contains("a-2.heic"), "one line, one copy: {f}");
}

#[test]
fn a_note_save_error_reaches_the_notifier_as_a_typed_notice() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.set("");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    assert_eq!(*r.notices.borrow(), [Notice::Blocked("Can't save an empty note".into())]);
    assert_eq!(r.nav.top_view(), 3);
    assert!(r.file(0).contains("note one"));
}

#[test]
fn edit_save_never_attaches_the_auto_screenshot() {
    let r = rig(&["note one"]);
    r.open(0, false);
    r.note.set_shot_attached(true);
    r.set("rewritten");
    r.nav.save_note(Resolve::None);
    r.land();
    assert_eq!(r.texts(), ["Saved"], "a requested shot would have been dropped: ' · no screenshot'");
}

#[test]
fn append_save_attaches_a_pending_shot_request() {
    let r = rig(&["note one"]);
    r.open(0, true);
    r.note.set_shot_attached(true);
    r.set("with a shot");
    r.nav.save_note(Resolve::None);
    r.land();
    let n = r.notices.borrow();
    assert!(matches!(&n[0], Notice::Degraded(t) if t.ends_with(" · no screenshot")), "no capture was pending, so it was requested and dropped: {n:?}");
}

/// An append takes the compose pictures: their lines go after the appended text. With only pictures it can save. It
/// runs on the copy thread, and nothing waits for it: the note stays, attaching them (no line that the notes folder
/// isn't responding), until it lands.
#[test]
fn append_save_attaches_the_compose_pictures() {
    let r = rig(&["note one"]);
    let src = tempfile::tempdir().unwrap();
    let p = src.path().join("a.heic");
    std::fs::write(&p, b"heic").unwrap();
    r.open(0, true);
    r.set("");
    assert!(!r.ui.get_can_save());
    r.note.set_pictures(vec![notrino_core::store::PictureSource::File(p)]);
    r.set("");
    assert!(r.ui.get_can_save(), "a picture alone makes an append saveable");
    r.set("with a picture");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Stay));
    assert!(r.note.attaching() && r.notices.borrow().is_empty());
    r.land();
    assert!(!r.note.attaching());
    let f = r.file(0);
    let stem = std::path::Path::new(&r.target(0).rel_path).file_stem().unwrap().to_string_lossy().into_owned();
    assert!(f.trim_end().ends_with(&format!("with a picture\n\n![]({stem}.assets/a.heic)")), "{f}");
}

/// An append that takes the screenshot queues its note for OCR, as a compose save does.
#[test]
fn an_append_with_a_screenshot_is_read_on_the_ocr_worker() {
    let r = rig_prep(&["note one"], AfterSave::Close, |st| {
        st.capturer = Arc::new(crate::capture::fakes::FakeCapture::granted());
        st.ocr = Arc::new(crate::capture::fakes::FakeOcr("marigold".into()));
    });
    assert!(r.st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(r.st.clone())).is_ok());
    r.st.shots.capture(&*r.st.capturer, false, chrono::Local::now().fixed_offset()).unwrap();
    r.open(0, true);
    r.note.set_shot_attached(true);
    r.set("with a shot");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    r.st.ocr_jobs.get().unwrap().settle();
    let n = r.st.store.read(std::path::Path::new(&r.target(0).rel_path)).unwrap();
    assert!(r.st.store.ocr_text(&n).contains("marigold"));
}

#[test]
fn save_keeps_the_other_modes_draft_and_restores_compose() {
    let r = rig(&["note one"]);
    r.ui.set_text("compose text".into());
    r.open(0, false);
    r.key(NavKey::CmdE);
    r.set("appended words");
    r.key(NavKey::CmdE);
    r.set("edited body");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    assert_eq!(r.text(), "", "cleared before the hide: the compose text is already a draft, so dismiss toasts nothing");
    r.land();
    let d = r.drafts();
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(d.iter().any(|d| d.mode == DraftMode::Append && d.text == "appended words"));
    assert!(d.iter().any(|d| d.mode == DraftMode::New && d.text == "compose text"));
}

#[test]
fn save_notices_may_reach_back_into_the_router() {
    let r = rig(&["note one"]);
    let nav = r.nav.clone();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let s = seen.clone();
    r.note.set_notifier(move |m| s.borrow_mut().push((m.text().to_string(), nav.top_view())));
    r.open(0, false);
    r.set("");
    r.nav.save_note(Resolve::None);
    r.set("changed");
    r.nav.save_note(Resolve::None);
    r.land();
    let seen = seen.borrow();
    assert_eq!(seen[0], ("Can't save an empty note".to_string(), 3));
    assert_eq!(seen[1], ("Saved".to_string(), 0), "delivered after the pop, with no borrow held");
}

#[test]
fn after_save_list_returns_to_history_with_selection() {
    let r = rig_with(&["older note", "newer note"], AfterSave::List);
    r.ui.set_text("compose text".into());
    r.pick_from_history(false);
    assert!(r.h.is_covered() && !r.h.is_open());
    r.set("edited newer");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::BackToList));
    r.land();
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1);
    assert!(r.h.is_open() && !r.h.is_covered(), "the drawer is back, uncovered");
    assert_eq!(r.nav.levels(), 2);
    let sel = r.h.snapshot().selected_text.expect("the saved note is selected");
    assert!(sel.contains("edited newer"), "{sel}");
    assert_eq!(r.text(), "compose text", "the parked compose text is back");
    assert_eq!(r.texts(), ["Saved"]);
    // Nav and drawer agree: Esc closes the drawer, a second Esc is the panel's.
    assert!(r.key(NavKey::Esc));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 0);
    assert!(!r.h.is_open());
    assert_eq!(r.nav.levels(), 1);
    assert!(!r.key(NavKey::Esc), "Esc in Compose hides the panel");
}

#[test]
fn after_save_list_from_search_reruns_the_search() {
    let r = rig_with(&["alpha one", "beta two"], AfterSave::List);
    let s = SearchCtl::new(r.st.clone(), r.ui.as_weak());
    s.connect(&r.ui);
    s.set_clock(Some(5000.0));
    r.nav.set_search(s.clone());
    assert!(r.key(NavKey::CmdF));
    s.on_query("alpha".into());
    s.tick_at(6000.0);
    assert_eq!(s.selected_hit(), Some(0));
    assert!(r.key(NavKey::Enter));
    assert_eq!(r.nav.top_view(), 3);
    r.set("gamma zeta");
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::BackToList));
    assert_eq!(r.nav.top_view(), 2, "back on search");
    r.land();
    assert_eq!(slint::Model::row_count(&r.ui.get_search_rows()), 0, "the edited note no longer matches");
    assert!(r.key(NavKey::Esc));
    assert_eq!(r.nav.top_view(), 0);
    assert!(!r.h.is_covered());
}

#[test]
fn after_save_list_from_a_restored_draft_stays_in_compose() {
    let r = rig_with(&["note one"], AfterSave::List);
    let id = keep(&r, "later thought", &r.target(0), DraftMode::Append, None);
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert!(r.h.is_covered());
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::BackToList));
    assert_eq!(r.nav.top_view(), 0);
    assert!(!r.h.is_covered() && !r.h.is_open(), "uncovered, drawer shut");
    assert_eq!(r.nav.levels(), 1);
    assert!(!r.key(NavKey::Esc), "Esc in Compose hides");
}

#[test]
fn save_outside_a_note_does_nothing() {
    let r = rig(&["note one"]);
    assert_eq!(r.nav.save_note(Resolve::None), None);
}

#[test]
fn caret_lands_at_the_end_when_the_editor_text_is_swapped() {
    let r = rig(&["note one"]);
    r.ui.set_text("hello".into());
    assert!(r.open(0, false));
    r.typed("XYZ");
    let t = r.text();
    assert!(t.starts_with("note one") && t.ends_with("XYZ"), "{t:?}");
    assert_eq!(r.ui.get_sel_end() as usize, t.len());
    // Leaving puts the parked compose text back with the caret at its end.
    r.key(NavKey::Esc);
    assert_eq!(r.text(), "hello");
    assert_eq!((r.ui.get_sel_start(), r.ui.get_sel_end()), (5, 5));
}

#[test]
fn caret_is_at_the_end_after_cmd_e() {
    let r = rig(&["note one"]);
    assert!(r.open(0, true));
    r.typed("abc");
    r.key(NavKey::CmdE); // the edit body
    let t = r.text();
    assert!(t.starts_with("note one"), "{t:?}");
    assert_eq!(r.ui.get_sel_end() as usize, t.len());
    r.key(NavKey::CmdE); // back to the append buffer
    assert_eq!((r.text().as_str(), r.ui.get_sel_end()), ("abc", 3));
}

#[test]
fn a_screenshot_alone_can_be_appended() {
    let r = rig(&["note one"]);
    r.note.set_shot_attached(true);
    assert!(r.open(0, true));
    assert_eq!(r.text(), "");
    assert!(r.ui.get_can_save(), "a screenshot-only append saves");
}

#[test]
fn restored_edit_draft_of_a_readonly_note_survives_leaving() {
    let r = rig(&[]);
    std::fs::write(r.d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
    let t = NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
    let id = keep(&r, "my edit", &t, DraftMode::Edit, Some("h"));
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert_eq!(r.text(), "my edit");
    assert!(r.drafts().is_empty(), "taken");
    assert!(r.key(NavKey::Esc));
    let d = r.drafts();
    assert_eq!(d.len(), 1, "the edit text is not lost: {d:?}");
    assert_eq!((d[0].mode, d[0].text.as_str()), (DraftMode::Edit, "my edit"));
}

#[test]
fn cmd_e_closes_the_tag_popup() {
    let r = rig(&["note one"]);
    assert!(r.open(0, true));
    r.nav.set_tag_popup(true);
    assert!(r.ui.get_tag_popup_open());
    assert!(r.key(NavKey::CmdE));
    assert!(!r.nav.tag_popup_open());
    assert!(!r.ui.get_tag_popup_open(), "the popup does not float over the new buffer");
}

#[test]
fn the_append_chip_shows_capture_local_time() {
    assert_eq!(crate::panel::note_ctl::hhmm("2026-11-08T09:15:00+09:00").as_deref(), Some("09:15"));
}

// ---- pictures attached while a note is edited (`NoteCtl::attach_pictures`)

use crate::panel::column_ctl::Landing::{AfterCaret, Boundary};
use slint::Model as _;

/// A 40 x 20 PNG named `name` in `dir`, a folder outside the notes.
fn picture_in(dir: &std::path::Path, name: &str) -> PictureSource {
    let p = dir.join(name);
    // Its pixels hold its name: two pictures with the same bytes would be one file.
    std::fs::write(&p, crate::thumbs::test_png_marked(40, 20, name.as_bytes())).unwrap();
    PictureSource::File(p)
}

/// The line of the picture `name` copied into the (only) note's `.assets` folder.
fn copied(r: &Rig, name: &str) -> String {
    let rel = r.target(0).rel_path;
    let stem = std::path::Path::new(&rel).file_stem().unwrap().to_string_lossy().into_owned();
    format!("![]({stem}.assets/{name})")
}

/// Lays the column out and runs what runs between events.
fn settle(r: &Rig) {
    let _ = r.ui.get_column_content_h();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::ZERO);
}

/// The single editor hands the note over to a column once the copy lands: its text, the keyboard where its caret was,
/// and the picture's line after the caret's line.
#[test]
fn attaching_in_the_single_editor_moves_the_note_into_the_column() {
    let r = rig(&["abc"]);
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    assert!(r.open(0, false));
    assert!(!r.note.column().active(), "no pictures: the single editor");
    r.ui.invoke_set_selection(1, 1);
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], AfterCaret);
    assert!(!r.note.column().active(), "nothing until the copy lands");
    copies.land(&r.note);
    settle(&r);
    assert!(r.note.column().active() && r.ui.get_column_mode());
    assert_eq!(r.note.column().joined(), format!("abc\n{}", copied(&r, "p.png")));
    assert_eq!(r.text(), r.note.column().joined(), "the editor text mirrors it");
    assert!(r.ui.get_can_save());
    assert_eq!(r.ui.get_pieces().row_data(1).map(|p| p.kind), Some(1), "a picture");
}

/// A picture aimed at a line boundary lands there while the column is as it was; typing while a copy runs is kept, and
/// the picture then lands after the caret's line instead.
#[test]
fn a_copy_that_lands_after_the_column_changed_goes_after_the_caret() {
    let r = rig(&["a\nb\n![s](n.assets/s.png)\nc"]);
    let note = r.d.path().join(r.target(0).rel_path);
    std::fs::create_dir_all(note.with_file_name("n.assets")).unwrap();
    std::fs::write(note.with_file_name("n.assets").join("s.png"), crate::thumbs::test_png(40, 20)).unwrap();
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    assert!(r.open(0, false));
    settle(&r);
    let c = r.note.column();
    assert!(c.active());
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], Boundary((0, 1)));
    copies.land(&r.note);
    settle(&r);
    let p = copied(&r, "p.png");
    assert_eq!(c.joined(), format!("a\n{p}\nb\n![s](n.assets/s.png)\nc"), "where it was aimed");
    r.nav.attach_pictures(vec![picture_in(src.path(), "q.png")], Boundary((0, 1)));
    r.ui.invoke_focus_run(4, 1);
    settle(&r);
    r.typed("d");
    copies.land(&r.note);
    settle(&r);
    let q = copied(&r, "q.png");
    assert_eq!(c.joined(), format!("a\n{p}\nb\n![s](n.assets/s.png)\ncd\n{q}"), "the typing kept, the picture after it");
    assert_eq!(r.text(), c.joined());
}

/// A picture that couldn't be copied raises its notice and puts no line in; the others land.
#[test]
fn a_failed_copy_shows_its_notice_and_inserts_nothing_for_it() {
    let r = rig(&["abc"]);
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    let gone = PictureSource::File(src.path().join("gone.png"));
    assert!(r.open(0, false));
    r.nav.attach_pictures(vec![gone.clone()], AfterCaret);
    copies.land(&r.note);
    settle(&r);
    assert_eq!(r.texts(), ["Couldn't attach gone.png · it's gone"]);
    assert!(!r.note.column().active(), "nothing landed: the single editor keeps the note");
    assert_eq!(r.text(), "abc");
    r.nav.attach_pictures(vec![gone, picture_in(src.path(), "p.png")], AfterCaret);
    copies.land(&r.note);
    settle(&r);
    assert_eq!(r.texts().len(), 2);
    assert_eq!(r.texts()[1], "Couldn't attach gone.png · it's gone");
    assert_eq!(r.note.column().joined(), format!("abc\n{}", copied(&r, "p.png")));
}

/// Only an edit of a note that can be edited takes pictures here: an append (compose's chips take them) and a note
/// whose front matter can't be read copy nothing.
#[test]
fn an_append_or_a_note_that_cant_be_edited_takes_no_picture_here() {
    let r = rig(&["abc"]);
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], AfterCaret);
    assert!(r.open(0, true));
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], AfterCaret);
    std::fs::write(r.d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
    let t = NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
    r.key(NavKey::Esc);
    assert!(r.nav.open_note(t, "bad".into(), None, false));
    assert!(r.ui.get_read_only());
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], AfterCaret);
    assert_eq!(copies.len(), 0, "nothing was copied");
}

/// A copy that lands once the note being edited can't be edited any more attaches nothing: its file is taken back, and
/// the notice says the picture wasn't attached.
#[test]
fn a_copy_into_a_note_that_turned_read_only_is_taken_back() {
    let r = rig(&["abc"]);
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    assert!(r.open(0, false));
    r.nav.attach_pictures(vec![picture_in(src.path(), "p.png")], AfterCaret);
    r.ui.set_read_only(true);
    copies.land(&r.note);
    assert_eq!(r.text(), "abc", "nothing went in");
    assert!(!r.note.column().active());
    assert_eq!(r.texts(), ["Didn't attach p.png · the note was closed"]);
    assert_eq!(copies.len(), 1, "taking it back runs on the copy thread");
    copies.land(&r.note);
    let copy = r.d.path().join(r.target(0).rel_path).with_extension("assets").join("p.png");
    assert!(!copy.exists(), "the copy is gone");
}

/// A copy that lands after its note left the editor (a save, Esc) attaches nothing: its file is taken back, the
/// original stays, and the notice says why.
#[test]
fn a_copy_that_lands_after_its_note_left_is_taken_back() {
    let r = rig(&["abc"]);
    let copies = crate::attach::Held::new(&r.st);
    r.note.set_copier(copies.copier());
    let src = tempfile::tempdir().unwrap();
    r.ui.set_text("draft".into());
    assert!(r.open(0, false));
    let original = picture_in(src.path(), "p.png");
    r.nav.attach_pictures(vec![original.clone()], AfterCaret);
    assert!(r.key(NavKey::Esc));
    copies.land(&r.note);
    let copy = r.d.path().join(r.target(0).rel_path).with_extension("assets").join("p.png");
    assert!(copy.is_file(), "copied, then");
    assert_eq!(r.texts(), ["Didn't attach p.png · the note was closed"]);
    assert_eq!(r.text(), "draft", "compose's text is untouched");
    assert!(!r.note.column().active());
    assert_eq!(copies.len(), 1, "taking it back runs on the copy thread too");
    copies.land(&r.note);
    assert!(!copy.exists(), "the copy is gone");
    let PictureSource::File(original) = original else { unreachable!() };
    assert!(original.is_file(), "the original stays");
    assert!(!std::fs::read_to_string(r.d.path().join(r.target(0).rel_path)).unwrap().contains("p.png"), "the note is as it was");
}

// ---- an open note follows its file (spec "Open notes")

/// The note's file on disk.
fn note_path(r: &Rig) -> std::path::PathBuf {
    r.d.path().join(r.target(0).rel_path)
}

/// The line of `text` byte `at` is on.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count()
}

/// An edit with nothing typed follows its file as it changes outside: the editor shows the new text, the caret on the
/// line it was on, and the next save is against the file as it is now.
#[test]
fn an_open_note_reloads_in_place_when_clean() {
    let r = rig(&["note one\nline two\nline three"]);
    r.open(0, false);
    let at = r.text().find("line two").unwrap() + 4;
    r.ui.invoke_set_selection(at as i32, at as i32);
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("note one", "note one, theirs")).unwrap();
    r.nav.notes_changed();
    let shown = r.text();
    assert!(shown.contains("note one, theirs\nline two\nline three"), "{shown:?}");
    assert!(!r.ui.get_note_conflict());
    let caret = r.ui.get_sel_end() as usize;
    assert_eq!(line_of(&shown, caret), 1, "the caret stays on its line");
    r.set(&shown.replace("line three", "line 3"));
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    let f = std::fs::read_to_string(&path).unwrap();
    assert!(f.contains("note one, theirs") && f.contains("line 3"), "{f}");
}

/// Edits not saved yet merge with the file's: the editor shows both, the edit draft holds them, and the note on disk
/// is left as the outside change wrote it until the user saves.
#[test]
fn unsaved_edits_merge_and_go_to_the_draft_not_the_note() {
    let r = rig(&["note one\nline two\nline three"]);
    let draft = || std::fs::read_to_string(r.st.drafts_dir().join("draft.md")).ok();
    r.open(0, false);
    r.set(&r.text().replace("line three", "line three, mine"));
    let path = note_path(&r);
    let theirs = std::fs::read_to_string(&path).unwrap().replace("note one", "note one, theirs");
    std::fs::write(&path, &theirs).unwrap();
    r.nav.notes_changed();
    let shown = r.text();
    assert!(shown.contains("note one, theirs\nline two\nline three, mine"), "{shown:?}");
    assert!(!r.ui.get_note_conflict());
    assert!(r.ui.get_can_save());
    r.note.flush_autosave();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs, "nothing is saved");
    let d = draft().expect("the edit draft");
    assert!(d.contains("note one, theirs\nline two\nline three, mine"), "{d:?}");
    // Saving stays explicit, and lands against the file as it is now.
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    let f = std::fs::read_to_string(&path).unwrap();
    assert!(f.contains("note one, theirs\nline two\nline three, mine"), "{f}");
}

/// A save that finds an append made outside since the note opened merges it with the edit in its job and saves that:
/// no bar, only its notice.
#[test]
fn a_save_that_meets_an_outside_append_merges_instead_of_showing_the_bar() {
    let r = rig(&["note one\nline two\nline three"]);
    r.open(0, false);
    r.set(&r.text().replace("note one", "note one, mine"));
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{}\n\n*+ 2026-11-23 10:42*\ntheirs\n", was.trim_end())).unwrap();
    assert_eq!(r.nav.save_note(Resolve::None), Some(SaveOutcome::Hide));
    r.land();
    let f = std::fs::read_to_string(&path).unwrap();
    assert!(f.contains("note one, mine\nline two\nline three") && f.contains("*+ 2026-11-23 10:42*\ntheirs"), "{f}");
    assert!(!r.ui.get_note_conflict());
    assert_eq!(*r.notices.borrow(), [Notice::Success("Saved".into())]);
}

/// The disk check decides a write from `read_disk` (the merged text it autosaves), so where a moved note lives now is
/// asked of the index's writer (`service::open_note_for_write`), never the reader: with the writer held, the read
/// waits for it. (A save's merge runs in its job, through `service::save_edit_merging`.)
#[test]
fn read_disk_asks_the_writer_where_a_moved_note_lives() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = rig(&["note one"]);
    r.open(0, false);
    let n = r.nav.trashable().expect("the note, open in edit mode");
    std::fs::create_dir_all(r.d.path().join("elsewhere")).unwrap();
    std::fs::rename(note_path(&r), r.d.path().join("elsewhere/moved.md")).unwrap();
    service::index_saved(&r.st, std::path::Path::new("elsewhere/moved.md"));
    let (st, released) = (&*r.st, &AtomicBool::new(false));
    let (read, waited) = std::thread::scope(|sc| {
        let (held, stalled) = std::sync::mpsc::channel();
        sc.spawn(move || {
            let hold = st.hold_index_write();
            held.send(()).unwrap();
            std::thread::sleep(crate::stall::BOUND);
            released.store(true, Ordering::SeqCst);
            drop(hold);
        });
        stalled.recv().unwrap();
        let read = r.note.read_disk(&n);
        (read, released.load(Ordering::SeqCst))
    });
    assert!(waited, "the lookup didn't wait for the writer");
    assert_eq!(read.expect("the moved note").note.rel_path, "elsewhere/moved.md");
}

/// Resolve… on the bar sends the editor's text to be held as a copy beside the note; as it lands (here, as
/// `Ctl::resolve_landed` lands it), the note shows as it is on disk with the bar gone, and the Conflicts page opens at
/// the note.
#[test]
fn resolve_writes_a_held_copy_and_opens_conflicts() {
    let r = rig(&["note one"]);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let o = opened.clone();
    r.note.set_resolved(move |p: &std::path::Path| o.borrow_mut().push(p.to_path_buf()));
    r.open(0, false);
    let rel = r.target(0).rel_path;
    let path = note_path(&r);
    let theirs = std::fs::read_to_string(&path).unwrap().replace("note one", "external change");
    std::fs::write(&path, &theirs).unwrap();
    r.set("my text");
    r.nav.notes_changed(); // the notes folder's change shows the bar
    assert!(r.ui.get_note_conflict());
    assert!(r.has_label("Resolve…"));
    let (target, sent) = r.nav.resolve_note().expect("the hold sent");
    sent.wait().expect("held");
    r.nav.resolve_landed(&target, &r.note.resolve_landed().expect("the text sent"));
    r.note.show_conflicts(&notrino_core::links::from_slash_path(&target.rel_path));
    let held: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().contains("(notrino conflict "))
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(std::fs::read_to_string(&held[0]).unwrap().contains("my text"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs, "the note isn't touched");
    assert!(r.text().contains("external change") && !r.text().contains("my text"), "{:?}", r.text());
    assert!(!r.ui.get_note_conflict());
    assert!(r.ui.get_can_save());
    assert_eq!(*opened.borrow(), [notrino_core::links::from_slash_path(&rel)]);
}

/// A merge the sync engine writes over the open note reaches it as an outside change does: the sync worker tells the
/// app (`Ctl::sync_ran`), the router hears the notes changed, and the editor shows the merged text.
#[test]
fn an_engine_merge_reaches_the_open_note() {
    use notrino_core::fsutil::hex_hash;
    use notrino_core::history::Source;
    use notrino_core::note::note_key;
    let r = rig(&["note one"]);
    r.st.history.set_seeded(0);
    let rel = notrino_core::links::from_slash_path(&r.target(0).rel_path);
    let path = r.d.path().join(&rel);
    let s = std::fs::read_to_string(&path).unwrap();
    let s = if s.ends_with('\n') { s } else { format!("{s}\n") };
    let (x, y) = (format!("{s}\n*+ 2026-11-23 10:47*\nwalrus\n"), format!("{s}\n*+ 2026-11-23 10:42*\nkestrel\n"));
    // The shared version `s`, which the history saw; the note is `x`, and its copy `y` this computer wrote over `s`:
    // each a Nōtrino append to `s`, so the two merge.
    let key = note_key(&rel, &s);
    r.st.history.observed(key, &rel, &s, Source::Seen, 1_000).unwrap();
    r.st.history.wrote(key, &rel, &y, Some(&hex_hash(s.as_bytes())), false, 1_001).unwrap();
    std::fs::write(&path, &x).unwrap();
    let stem = rel.file_stem().unwrap().to_string_lossy().into_owned();
    let copy = rel.with_file_name(format!("{stem}.sync-conflict-20261123-104200-ABCDEFG.md"));
    std::fs::write(r.d.path().join(&copy), &y).unwrap();
    r.open(0, false);
    assert!(r.text().contains("walrus") && !r.text().contains("kestrel"), "{:?}", r.text());
    let now = chrono::Local::now().fixed_offset();
    r.st.syncer.found(crate::sync::found_in(&r.st, &[copy]), now.timestamp_millis());
    let ran = r.st.syncer.run(now);
    assert!(ran.written.contains(&rel), "{ran:?}");
    r.nav.notes_changed();
    let t = r.text();
    assert!(t.contains("walrus") && t.contains("kestrel"), "{t:?}");
    assert!(!r.ui.get_note_conflict());
}

/// A note with a copy waiting for a choice says so in its view, whatever the engine's run left in its file.
#[test]
fn the_two_devices_bar_shows_for_a_note_with_a_choice() {
    let r = rig(&["note one"]);
    let rel = notrino_core::links::from_slash_path(&r.target(0).rel_path);
    r.open(0, false);
    assert!(!r.has_label("Changed on two devices"));
    crate::sync::leave_a_choice(&r.st, &rel, "note one");
    r.nav.notes_changed();
    assert!(r.has_label("Changed on two devices"));
    assert!(r.has_label("Resolve…"));
    assert!(!r.ui.get_note_conflict());
}

// ---- a note still in the cloud (spec "Notes still in the cloud")

/// The store's stand-in check, from now on: every file is still in the cloud while the returned flag is set.
fn in_the_cloud(r: &Rig) -> Arc<std::sync::atomic::AtomicBool> {
    let cloud = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let c = cloud.clone();
    r.st.store.set_stand_in_check(Arc::new(move |_: &std::path::Path| c.load(std::sync::atomic::Ordering::SeqCst)));
    cloud
}

fn click(r: &Rig, label: &str) {
    ElementHandle::find_by_accessible_label(&r.ui, label).next().unwrap_or_else(|| panic!("no {label:?}")).invoke_accessible_default_action();
}

/// Opening a note still in the cloud never reads it: its text area says it's downloading, and the fetch worker is asked
/// for it. Once it's here, the note fills in and can be edited.
#[test]
fn a_note_still_in_the_cloud_shows_downloading_then_fills_in() {
    use crate::fetch::{Fetched, Fetcher};
    let r = rig(&["note one"]);
    let rel = notrino_core::links::from_slash_path(&r.target(0).rel_path);
    let cloud = in_the_cloud(&r);
    // The fetch worker: its read downloads the note; what it's done with comes out of `rx`.
    let (tx, rx) = std::sync::mpsc::channel();
    let c = cloud.clone();
    let read = move |abs: &std::path::Path| {
        c.store(false, std::sync::atomic::Ordering::SeqCst);
        std::fs::read(abs)
    };
    let f = Fetcher::start_with(&r.st, read, std::time::Duration::from_secs(10), move |f| {
        let _ = tx.send(f);
    });
    assert!(r.st.fetch_jobs.set(f).is_ok());
    assert!(r.open(0, false));
    assert_eq!(r.ui.get_note_status(), "Downloading…");
    assert!(r.has_label("Downloading…"));
    assert!(!r.has_label("Try Again"));
    assert_eq!(r.text(), "");
    assert!(r.ui.get_read_only() && !r.ui.get_can_save());
    let fetched = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the fetch worker was asked for the note");
    assert_eq!(fetched, Fetched { rel, ok: true });
    r.nav.fetched(&fetched);
    assert_eq!(r.ui.get_note_status(), "");
    assert!(!r.has_label("Downloading…"));
    assert!(r.text().contains("note one"), "{:?}", r.text());
    assert!(!r.ui.get_read_only() && r.ui.get_can_save());
}

/// A note that couldn't download says so, with Try Again, which asks again: still in the cloud, it's downloading again;
/// here by then, it fills in. Another file's fetch changes nothing.
#[test]
fn a_failed_download_offers_try_again() {
    use crate::fetch::Fetched;
    let r = rig(&["note one"]);
    let rel = notrino_core::links::from_slash_path(&r.target(0).rel_path);
    let cloud = in_the_cloud(&r);
    assert!(r.open(0, false));
    r.nav.fetched(&Fetched { rel: "other.md".into(), ok: false });
    assert_eq!(r.ui.get_note_status(), "Downloading…");
    r.nav.fetched(&Fetched { rel: rel.clone(), ok: false });
    assert_eq!(r.ui.get_note_status(), "Can't download this note right now");
    assert!(r.has_label("Can't download this note right now"));
    assert!(r.has_label("Try Again"));
    assert!(r.ui.get_read_only() && !r.ui.get_can_save());
    click(&r, "Try Again");
    assert_eq!(r.ui.get_note_status(), "Downloading…");
    assert!(!r.has_label("Try Again"));
    r.nav.fetched(&Fetched { rel: rel.clone(), ok: false });
    assert!(r.has_label("Try Again"));
    cloud.store(false, std::sync::atomic::Ordering::SeqCst);
    click(&r, "Try Again");
    assert_eq!(r.ui.get_note_status(), "");
    assert!(r.text().contains("note one"), "{:?}", r.text());
    assert!(r.ui.get_can_save());
}

/// Restoring a draft for a note still in the cloud never reads it: the fetch worker is asked for the note
/// (`Why::Open`), the line says it's downloading, and the draft stays in the list. Once the note is here, restoring
/// works as ever.
#[test]
fn restoring_a_draft_for_a_note_in_the_cloud_never_reads_it() {
    use crate::fetch::{Fetched, Fetcher};
    let r = rig(&["note one"]);
    let rel = notrino_core::links::from_slash_path(&r.target(0).rel_path);
    let h = r.hash(0);
    let id = keep(&r, "my edit", &r.target(0), DraftMode::Edit, Some(&h));
    let cloud = in_the_cloud(&r);
    // The fetch worker: its read downloads the note; what it's done with comes out of `rx`.
    let (tx, rx) = std::sync::mpsc::channel();
    let c = cloud.clone();
    let read = move |_: &std::path::Path| {
        c.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    };
    let f = Fetcher::start_with(&r.st, read, std::time::Duration::from_secs(10), move |f| {
        let _ = tx.send(f);
    });
    assert!(r.st.fetch_jobs.set(f).is_ok());
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Refused)));
    assert_eq!(r.nav.top_view(), 0, "no note opens");
    assert_eq!(*r.notices.borrow(), [Notice::Degraded("Downloading…".into())]);
    assert_eq!(r.drafts().len(), 1, "the draft stays in the list");
    let fetched = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("the fetch worker was asked for the note");
    assert_eq!(fetched, Fetched { rel, ok: true });
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert_eq!(r.text(), "my edit");
    assert!(r.drafts().is_empty(), "the draft was taken");
}

// ---- an opened note reads formatted until it is edited (spec "Reading view")

/// Presses and lets go of `k` in the window, with ⌘ held when `cmd`, as the keyboard does.
fn press(r: &Rig, k: impl Into<slint::SharedString>, cmd: bool) {
    use slint::platform::Key;
    let (w, k) = (r.ui.window(), k.into());
    if cmd {
        w.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    }
    w.dispatch_event(WindowEvent::KeyPressed { text: k.clone() });
    w.dispatch_event(WindowEvent::KeyReleased { text: k });
    if cmd {
        w.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    }
}

/// The reading view's lines.
fn reading_lines(r: &Rig) -> Vec<crate::BLine> {
    use slint::Model;
    r.ui.get_reading_lines().iter().collect()
}

/// The note on top as its file has it, without its front matter: what the editor opens with.
fn body(r: &Rig) -> String {
    let t = r.target(0);
    service::open_note_by_id_logic(&r.st, &t.rel_path, Some(&t.id)).unwrap().body
}

/// Where the element labeled `label` is in the window, top to bottom; `None` while it isn't drawn (a query never finds
/// an element clipped away).
fn span(r: &Rig, label: &str) -> Option<(f32, f32)> {
    let e = ElementHandle::find_by_accessible_label(&r.ui, label).next()?;
    Some((e.absolute_position().y, e.absolute_position().y + e.size().height))
}

/// The reading view's line `label` shows whole, inside the view (which clips what is past its edges).
fn in_view(r: &Rig, label: &str) -> bool {
    assert!(reading_lines(r).iter().any(|l| l.text == label), "no line {label:?}");
    let view = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView").next().expect("the reading view");
    let (top, bottom) = (view.absolute_position().y, view.absolute_position().y + view.size().height);
    let label = label.to_string();
    // In the view: the bar's title, the same words as the first line, isn't the line.
    let line = view.query_descendants().match_predicate(move |e| e.accessible_label().is_some_and(|l| l == label.as_str())).find_first();
    line.is_some_and(|e| e.absolute_position().y >= top && e.absolute_position().y + e.size().height <= bottom)
}

/// Sixty short paragraphs: taller than the editor.
fn long_note() -> String {
    (0..60).map(|i| format!("para {i}")).collect::<Vec<_>>().join("\n\n")
}

#[test]
fn a_note_opened_from_the_list_reads_formatted() {
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    r.pick_from_history(false);
    assert!(r.ui.get_note_reading());
    let lines = reading_lines(&r);
    assert_eq!(lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Cabin weekend", "Pack it"]);
    assert!(r.ui.get_reading_titled(), "its first line is bold");
    assert!(lines[1].rich, "**Pack** is drawn bold, its markers hidden");
    assert_eq!(r.text(), body(&r), "the editor holds the note's text");
}

#[test]
fn a_typed_key_ends_reading_and_types_at_the_end() {
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    let was = r.text();
    // An arrow doesn't end reading, nor reach the editor under the view: its caret stays at the end, nothing selected.
    press(&r, slint::platform::Key::LeftArrow, false);
    scroll_key(&r, slint::platform::Key::LeftArrow, true);
    assert_eq!((r.ui.get_sel_start() as usize, r.ui.get_sel_end() as usize), (was.len(), was.len()), "the caret stays");
    r.typed("x");
    assert!(!r.ui.get_note_reading());
    assert_eq!(r.text(), format!("{was}x"), "the key typed at the end");
}

#[test]
fn an_arrow_does_not_end_reading_and_esc_goes_back() {
    use slint::platform::Key;
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    r.pick_from_history(false);
    let was = r.text();
    for k in [Key::UpArrow, Key::DownArrow, Key::LeftArrow, Key::RightArrow, Key::Home, Key::End, Key::PageUp, Key::PageDown, Key::Shift, Key::Alt] {
        press(&r, k, false);
        assert!(r.ui.get_note_reading(), "{k:?} leaves it reading");
    }
    press(&r, "c", true);
    assert!(r.ui.get_note_reading(), "⌘C leaves it reading");
    assert_eq!(r.text(), was, "nothing typed");
    press(&r, Key::Escape, false);
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1, "back to the list, as today");
    assert!(!r.ui.get_note_reading());
}

#[test]
fn the_bar_has_no_chip_while_reading() {
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    r.open(0, false);
    assert!(r.has_label("← Back") && r.has_label("Switch to append ⌘E"), "Back and the switch link show");
    assert!(!r.has_label("Editing"), "no chip while reading");
    r.typed("x");
    assert!(r.has_label("Editing"), "the chip shows once editing starts");
}

#[test]
fn a_draft_a_switch_or_append_shows_plain() {
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    // A restored draft, even one holding the note's own text.
    let id = keep(&r, &body(&r), &r.target(0), DraftMode::Edit, Some(&r.hash(0)));
    assert!(matches!(r.nav.open_draft(&id), Some(Landing::Note(_))));
    assert_eq!(r.text(), body(&r));
    assert!(!r.ui.get_note_reading(), "a restored draft shows plain");
    r.key(NavKey::Esc);
    // ⌘E to Append and back: the kept edit text shows plain.
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    assert!(r.key(NavKey::CmdE));
    assert!(!r.ui.get_note_reading(), "an append shows plain");
    assert!(r.key(NavKey::CmdE));
    assert_eq!(r.ui.get_note_mode(), 0);
    assert!(!r.ui.get_note_reading(), "back in edit, it shows plain");
    r.key(NavKey::Esc);
    // An append open.
    r.open(0, true);
    assert!(!r.ui.get_note_reading(), "an append open shows plain");
}

#[test]
fn a_reload_while_reading_ends_it() {
    let r = rig(&["Cabin weekend\n**Pack** it"]);
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("**Pack** it", "**Pack** it up")).unwrap();
    r.nav.notes_changed();
    assert!(!r.ui.get_note_reading(), "the reload shows plain");
    assert_eq!(r.text(), body(&r), "the editor holds the new text");
    assert!(r.text().contains("**Pack** it up"), "{:?}", r.text());
}

#[test]
fn an_empty_note_never_reads() {
    let r = rig(&["placeholder"]);
    let path = note_path(&r);
    let was = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, was.replace("placeholder", "")).unwrap();
    r.open(0, false);
    assert_eq!(r.nav.top_view(), 3);
    assert_eq!(r.text().trim(), "");
    assert!(!r.ui.get_note_reading());
}

#[test]
fn a_long_note_reads_from_the_end_by_default() {
    let r = rig(&[&long_note()]);
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    assert!(r.ui.get_reading_from_end());
    assert!(in_view(&r, "para 59"), "the last line shows");
    assert!(!in_view(&r, "para 1"), "the first lines are scrolled away");
}

/// A list of twelve items under its title fits the plain editor, whose lines are shorter than a list's formatted ones:
/// it isn't long, so it reads from its top, its title whole, though `note_opens_at` is "end".
#[test]
fn a_note_that_fits_the_editor_reads_from_its_top() {
    let list = format!("Shopping\n{}", (1..=12).map(|i| format!("- item {i}")).collect::<Vec<_>>().join("\n"));
    let r = rig(&[&list]);
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    assert!(r.ui.get_reading_from_end(), "the setting is \"end\"");
    assert!(r.ui.get_editor_at_top(), "the plain editor, its caret at the end, shows it whole");
    assert!(in_view(&r, "Shopping"), "its first line shows whole");
}

#[test]
fn note_opens_at_top_reads_from_the_top() {
    let r = rig(&[&long_note()]);
    r.st.set_settings(notrino_core::Settings { note_opens_at: notrino_core::NoteOpensAt::Top, ..r.st.settings.get() });
    r.open(0, false);
    assert!(r.ui.get_note_reading());
    assert!(!r.ui.get_reading_from_end());
    assert!(in_view(&r, "para 1"), "the first lines show");
    assert!(!in_view(&r, "para 59"), "the last line is below");
    let was = r.text();
    r.typed("x");
    assert!(!r.ui.get_note_reading());
    assert_eq!(r.text(), format!("{was}x"), "a key still types at the end");
}

/// The middle of the element labeled `label`, `dx` in from its left edge.
fn at(r: &Rig, label: &str, dx: f32) -> slint::LogicalPosition {
    let e = ElementHandle::find_by_accessible_label(&r.ui, label).next().unwrap_or_else(|| panic!("no {label:?}"));
    slint::LogicalPosition::new(e.absolute_position().x + dx, e.absolute_position().y + e.size().height / 2.0)
}

/// A left click at `position` in the window, a second after the last (so it is never a double click's second).
fn click_at(r: &Rig, position: slint::LogicalPosition) {
    use slint::platform::PointerEventButton::Left;
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1000));
    let w = r.ui.window();
    w.dispatch_event(WindowEvent::PointerMoved { position });
    w.dispatch_event(WindowEvent::PointerPressed { position, button: Left });
    w.dispatch_event(WindowEvent::PointerReleased { position, button: Left });
}

/// Where the editor's caret is, once a click ended reading: a char boundary of its text, nothing selected.
fn caret(r: &Rig) -> usize {
    assert!(!r.ui.get_note_reading(), "the click ended reading");
    let at = r.ui.get_sel_end() as usize;
    assert_eq!(r.ui.get_sel_start() as usize, at, "nothing selected");
    assert!(r.text().is_char_boundary(at), "{at} splits a character of {:?}", r.text());
    at
}

/// A click in a formatted note ends reading with the caret on the character clicked, in the Markdown under it. The
/// line's text sees the press first (it records where it landed), the area under the line takes it, and the editor under
/// the view never gets it.
#[test]
fn a_click_ends_reading_with_the_caret_where_it_landed() {
    let r = rig(&["a\n\n**Pack the blue tent** now"]);
    r.open(0, false);
    let (was, body) = (r.text(), body(&r));
    assert!(r.ui.get_note_reading());
    // About a third of the way into the line's text.
    click_at(&r, at(&r, "Pack the blue tent now", 50.0));
    let at = caret(&r);
    let pack = body.find("Pack").unwrap();
    assert!((pack + 1..=body.find("tent").unwrap() + 4).contains(&at), "{at}: in {:?}", &body[pack..]);
    assert_eq!(r.text(), was, "nothing typed");
}

#[test]
fn a_click_past_a_lines_end_lands_at_its_end() {
    let r = rig(&["a\n\n**Pack** the tent\n\nmore"]);
    r.open(0, false);
    let body = body(&r);
    let w = ElementHandle::find_by_accessible_label(&r.ui, "Pack the tent").next().expect("the line").size().width;
    click_at(&r, at(&r, "Pack the tent", w - 2.0));
    assert_eq!(caret(&r), body.find("tent").unwrap() + 4);
}

#[test]
fn a_click_below_the_last_line_lands_at_the_end() {
    let r = rig(&["Cabin weekend\n**Pack** the tent"]);
    r.open(0, false);
    let was = r.text();
    // The hidden editor's caret off the end (no key moves it while reading: it is put there).
    r.ui.invoke_set_selection(0, 0);
    assert_eq!(r.ui.get_sel_end(), 0);
    let below = span(&r, "Pack the tent").expect("the last line").1 + 30.0;
    assert!(below < span(&r, "Save edit").expect("the footer").0, "still in the reading view");
    click_at(&r, slint::LogicalPosition::new(at(&r, "Pack the tent", 10.0).x, below));
    assert_eq!(caret(&r), was.len());
}

/// The gap between two lines goes to the nearer one: no character was clicked, so its start.
#[test]
fn a_click_between_two_lines_lands_on_the_nearer_one() {
    let r = rig(&["a\n\n**Pack** the tent\n\nmore"]);
    let body = body(&r);
    let x = |r: &Rig| at(r, "Pack the tent", 10.0).x;
    r.open(0, false);
    click_at(&r, slint::LogicalPosition::new(x(&r), span(&r, "Pack the tent").expect("the line").1 + 1.0));
    assert_eq!(caret(&r), body.find("Pack").unwrap(), "just under a line: its start, past its marker");
    r.key(NavKey::Esc);
    r.open(0, false);
    click_at(&r, slint::LogicalPosition::new(x(&r), span(&r, "more").expect("the last line").0 - 1.0));
    assert_eq!(caret(&r), body.find("more").unwrap(), "just over the next line: its start");
}

/// A press on a link is the link's (`reading-link-clicked`): the area under the line never sees it, and the note goes on
/// reading. (A link to no note, which acts on nothing.)
#[test]
fn a_click_on_a_link_does_not_start_editing() {
    let r = rig(&["a\n\nsee [[Nowhere]] now"]);
    r.open(0, false);
    let was = r.text();
    assert!(reading_lines(&r).iter().any(|l| l.text == "see Nowhere now" && l.rich), "the link is drawn");
    // On "Nowhere", past "see ".
    click_at(&r, at(&r, "see Nowhere now", 45.0));
    assert!(r.ui.get_note_reading(), "still reading");
    assert_eq!(r.text(), was, "nothing typed");
}

/// A line Slint refuses (`lines::styled`) is drawn plain, as a `Text`, whose press lands on its character too.
#[test]
fn a_click_on_a_line_drawn_plain_still_lands_on_its_character() {
    let r = rig(&["a\n\nrun `](<notrino` now please\n\nmore"]);
    r.open(0, false);
    let body = body(&r);
    let label = "run ](<notrino now please";
    assert!(!reading_lines(&r).iter().find(|l| l.text == label).expect("the line").rich, "drawn plain");
    // About a third of the way into the line's text.
    click_at(&r, at(&r, label, 50.0));
    let at = caret(&r);
    let (start, end) = (body.find("run").unwrap(), body.find("please").unwrap() + 6);
    assert!((start + 1..end).contains(&at), "{at}: inside {:?}, past its start", &body[start..end]);
}

/// Text of multi-byte characters (é, 🙂, CJK): a click anywhere along the line puts the caret on one of its characters,
/// never on a marker or inside a character, and further along the further right the click.
#[test]
fn a_click_in_multi_byte_text_lands_on_a_character() {
    let r = rig(&["a\n\nCafé **🙂 晴れの日** ok"]);
    let body = body(&r);
    let label = "Café 🙂 晴れの日 ok";
    let start = body.find("Café").unwrap();
    let mut carets = Vec::new();
    for dx in (0..16).map(|i| 1.0 + 8.0 * i as f32) {
        r.open(0, false);
        assert!(r.ui.get_note_reading());
        click_at(&r, at(&r, label, dx));
        let at = caret(&r);
        assert!((start..=body.len()).contains(&at), "{dx}: {at} is outside the line");
        if let Some(ch) = body[at..].chars().next() {
            assert!(label.contains(ch), "{dx}: {at} is on {ch:?}, not on a character the line shows");
        }
        carets.push(at);
        r.key(NavKey::Esc);
    }
    assert_eq!(carets[0], start, "the first character");
    assert!(carets.windows(2).all(|w| w[0] <= w[1]), "further right, further along: {carets:?}");
    let mut distinct = carets.clone();
    distinct.dedup();
    assert!(distinct.len() >= 6, "each click on its own character: {carets:?}");
}

/// The wheel scrolls a long formatted note, which stays formatted.
#[test]
fn the_wheel_scrolls_a_reading_note() {
    let r = rig(&[&long_note()]);
    r.open(0, false);
    assert!(in_view(&r, "para 59"));
    let position = at(&r, "para 59", 10.0);
    r.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: 600.0 });
    assert!(!in_view(&r, "para 59"), "scrolled up from the end");
    assert!(r.ui.get_note_reading());
}

/// Presses and lets go of `k` in the window, with ⇧ held when `shift`, as the keyboard does; then the turn ends (the
/// reading view takes a scroll it was asked for).
pub(crate) fn scroll_key(r: &Rig, k: slint::platform::Key, shift: bool) {
    use slint::platform::Key;
    let w = r.ui.window();
    if shift {
        w.dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
    }
    w.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
    if shift {
        w.dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
    }
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::ZERO);
}

/// How far down the reading view is scrolled: from its top to the top of what it shows (the area under its lines is as
/// tall as its content).
fn scrolled(r: &Rig) -> f32 {
    let view = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView").next().expect("the reading view");
    let under = view.query_descendants().match_id("ReadingView::under").find_first().expect("the area under the lines");
    view.absolute_position().y - under.absolute_position().y
}

/// `a` is `b`, to a hundredth of a pixel.
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

/// While `r`'s note reads (it opened at its end, more than a page and two lines long), keys scroll it as the editor
/// would, ⇧ held or not, and it goes on reading: Home to its top, ↓ about a line, Page Down a page (the view's height
/// less a line), Page Up and ↑ back, End to its end (its line `last` whole), and no further. None reaches the editor or
/// the column under the view.
pub(crate) fn keys_scroll(r: &Rig, last: &str) {
    use slint::platform::Key;
    let end = scrolled(r);
    assert!(end > 0.0 && in_view(r, last), "it opened at its end: {end}");
    scroll_key(r, Key::Home, false);
    assert!(near(scrolled(r), 0.0), "Home: its top, not {}", scrolled(r));
    scroll_key(r, Key::DownArrow, false);
    let line = scrolled(r);
    assert!((18.0..=26.0).contains(&line), "↓: about a line, not {line}");
    scroll_key(r, Key::DownArrow, true);
    assert!(near(scrolled(r), 2.0 * line), "⇧↓ as ↓, not {}", scrolled(r));
    let page = ElementHandle::find_by_element_type_name(&r.ui, "ReadingView").next().unwrap().size().height - line;
    scroll_key(r, Key::PageDown, false);
    assert!(near(scrolled(r), 2.0 * line + page), "Page Down: a page, not {}", scrolled(r));
    scroll_key(r, Key::PageUp, true);
    assert!(near(scrolled(r), 2.0 * line), "⇧Page Up: back a page, not {}", scrolled(r));
    scroll_key(r, Key::UpArrow, true);
    scroll_key(r, Key::UpArrow, false);
    assert!(near(scrolled(r), 0.0), "↑ ⇧↑: back two lines, not {}", scrolled(r));
    scroll_key(r, Key::UpArrow, false);
    assert!(near(scrolled(r), 0.0), "no further than its top");
    scroll_key(r, Key::End, true);
    assert!(near(scrolled(r), end) && in_view(r, last), "⇧End: its end, not {}", scrolled(r));
    scroll_key(r, Key::PageDown, false);
    assert!(near(scrolled(r), end), "no further than its end");
    assert!(r.ui.get_note_reading(), "still reading");
}

/// Keys scroll a long formatted note; none reaches the editor under it, whose caret stays at the end with nothing
/// selected (⌘C copies nothing), so the key that ends reading types there and replaces nothing.
#[test]
fn keys_scroll_a_reading_note() {
    let r = rig(&[&long_note()]);
    r.open(0, false);
    let was = r.text();
    keys_scroll(&r, "para 59");
    assert_eq!(r.text(), was);
    assert_eq!((r.ui.get_sel_start() as usize, r.ui.get_sel_end() as usize), (was.len(), was.len()), "nothing selected");
    scroll_key(&r, slint::platform::Key::DownArrow, true);
    r.typed("x");
    assert!(!r.ui.get_note_reading());
    assert_eq!(r.text(), format!("{was}x"), "typed at the end, nothing replaced");
}

/// Eight tag colors, each hue's distinct, in a shade of `v`.
fn ink(v: u8) -> crate::lines::Ink {
    crate::lines::Ink { tags: std::array::from_fn(|i| format!("#{:02x}{v:02x}80", 0x20 * i)), link: "#2060c0".into() }
}

#[test]
fn a_theme_switch_recolors_a_reading_note() {
    let r = rig(&["Call the framer\nabout the #art prints"]);
    r.note.set_ink(ink(0x40));
    r.open(0, false);
    let art = |r: &Rig| reading_lines(r).into_iter().find(|l| l.text.contains("#art")).expect("the #art line");
    let before = art(&r);
    assert!(before.rich, "the tag is drawn in its color");
    r.note.set_ink(ink(0xc0));
    let after = art(&r);
    assert!(after.rich);
    assert_ne!(after.styled, before.styled, "recolored at once");
}

// ---- links and tags act while reading (spec "Links and tags while reading")

/// The web addresses the router's url hook got, in order: no test opens the browser.
fn urls(r: &Rig) -> Rc<RefCell<Vec<String>>> {
    let urls = Rc::new(RefCell::new(Vec::new()));
    let u = urls.clone();
    r.nav.set_url_hook(move |url| u.borrow_mut().push(url.to_owned()));
    urls
}

/// The Browse links the router sent on (`NavCtl::set_on_browse_link`), in order.
fn browse_links(r: &Rig) -> Rc<RefCell<Vec<crate::panel::reading::BrowseLink>>> {
    let links = Rc::new(RefCell::new(Vec::new()));
    let l = links.clone();
    r.nav.set_on_browse_link(move |link| l.borrow_mut().push(link));
    links
}

/// Saves `text` as the newest note, indexed, the list showing it: its path from the root (slash-separated).
fn add(r: &Rig, text: &str) -> String {
    let saved = service::save_logic(&r.st, text, None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
    service::index_saved(&r.st, &saved.rel);
    r.nav.notes_changed();
    notrino_core::links::slash_path(&saved.rel)
}

/// Writes the note `rel` (slash-separated) saying `body`, made on Nov 3, 2026, and indexes it.
fn put(r: &Rig, rel: &str, body: &str) {
    let path = r.d.path().join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("---\ncreated: 2026-11-03T09:00:00+01:00\n---\n{body}")).unwrap();
    service::index_saved(&r.st, std::path::Path::new(rel));
}

/// The name a wikilink gives the note at `rel`: its file's stem.
fn name_of(rel: &str) -> String {
    std::path::Path::new(rel).file_stem().unwrap().to_string_lossy().into_owned()
}

/// A click on a link in the note being read: its target, as the markup has it (`blocks::link_target`).
fn follow(r: &Rig, link: &str) {
    r.ui.invoke_reading_link_clicked(link.into());
}

/// Sixty short paragraphs, `{word} 0` to `{word} 59`: taller than the editor.
fn paras(word: &str) -> String {
    (0..60).map(|i| format!("{word} {i}")).collect::<Vec<_>>().join("\n\n")
}

/// The wheel turned `dy` over the reading view's line `label`.
fn wheel(r: &Rig, label: &str, dy: f32) {
    let position = at(r, label, 10.0);
    r.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: dy });
}

#[test]
fn a_web_link_while_reading_opens_the_browser_and_keeps_reading() {
    let r = rig(&["Cabin weekend\nsee [the site](https://example.com)"]);
    let urls = urls(&r);
    r.open(0, false);
    let was = r.text();
    follow(&r, "https://example.com");
    assert_eq!(*urls.borrow(), ["https://example.com"]);
    assert!(r.ui.get_note_reading(), "still reading");
    assert_eq!((r.nav.top_view(), r.text()), (3, was));
}

#[test]
fn a_note_link_with_one_match_opens_that_note() {
    let r = rig(&["Bee hive\nabout the bees"]);
    let bee = r.target(0).rel_path;
    let ant = add(&r, &format!("Ant hill\nsee [[{}]]", name_of(&bee)));
    let links = browse_links(&r);
    r.pick_from_history(false);
    assert_eq!(r.nav.note_path(), Some(ant));
    assert!(r.ui.get_note_reading());
    follow(&r, &format!("notrino-link:w:{}", name_of(&bee)));
    assert_eq!(r.nav.note_path(), Some(bee), "the note it links to opens");
    assert_eq!(r.nav.levels(), 3, "in the linking note's place");
    assert!(r.ui.get_note_reading(), "read formatted, as a note opened from the list is");
    assert!(r.text().contains("about the bees"), "{:?}", r.text());
    assert!(links.borrow().is_empty(), "Browse isn't asked");
    assert!(r.key(NavKey::Esc));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1, "Back: the list, as today");
}

/// A link to a note opens it at its end (`note_opens_at`), wherever the note it was clicked in was scrolled to.
#[test]
fn a_linked_note_opens_at_its_end_wherever_the_last_was_scrolled() {
    let r = rig(&[&paras("bee")]);
    let bee = name_of(&r.target(0).rel_path);
    add(&r, &format!("{}\n\nsee [[{bee}]]", paras("ant")));
    r.open(0, false);
    wheel(&r, "ant 59", 600.0);
    assert!(!in_view(&r, "ant 59"), "scrolled up from the end");
    follow(&r, &format!("notrino-link:w:{bee}"));
    assert!(r.ui.get_note_reading());
    assert!(in_view(&r, "bee 59"), "the linked note opens at its end");
}

/// With `note_opens_at` "top", a linked note opens at its top, wherever the note it was clicked in was scrolled to.
#[test]
fn with_note_opens_at_top_a_linked_note_opens_at_its_top() {
    let r = rig(&[&paras("bee")]);
    r.st.set_settings(notrino_core::Settings { note_opens_at: notrino_core::NoteOpensAt::Top, ..r.st.settings.get() });
    let bee = name_of(&r.target(0).rel_path);
    add(&r, &format!("{}\n\nsee [[{bee}]]", paras("ant")));
    r.open(0, false);
    wheel(&r, "ant 1", -600.0);
    assert!(!in_view(&r, "ant 1"), "scrolled down from the top");
    follow(&r, &format!("notrino-link:w:{bee}"));
    assert!(r.ui.get_note_reading());
    assert!(in_view(&r, "bee 1"), "the linked note opens at its top");
}

/// A link several notes match goes to Browse (which lists them), with the note it is in; a link to a page goes to
/// Browse at the page. The note goes on reading.
#[test]
fn an_ambiguous_or_page_link_goes_to_browse_and_keeps_reading() {
    use crate::panel::reading::BrowseLink;
    let r = rig(&["placeholder"]);
    put(&r, "x/dup.md", "one");
    put(&r, "y/dup.md", "two");
    let ant = add(&r, "Ant hill\nsee [[dup]] and [work](notrino://tag/work)");
    let links = browse_links(&r);
    r.open(0, false);
    let was = r.text();
    follow(&r, "notrino-link:w:dup");
    follow(&r, "notrino-link:m:notrino://tag/work");
    let note = notrino_core::links::from_slash_path(&ant);
    let page = notrino_core::pages::PageUri::Tag("work".into());
    assert_eq!(*links.borrow(), [BrowseLink::Ambiguous { note, link: "notrino-link:w:dup".into() }, BrowseLink::Page(page)]);
    assert!(r.ui.get_note_reading(), "still reading");
    assert_eq!((r.nav.note_path(), r.text()), (Some(ant), was));
}

#[test]
fn a_tag_while_reading_searches_it_and_esc_goes_back() {
    let r = rig(&["Call the framer\nabout the #art prints"]);
    let s = SearchCtl::new(r.st.clone(), r.ui.as_weak());
    s.connect(&r.ui);
    s.set_clock(Some(5000.0));
    r.nav.set_search(s.clone());
    // From the list: the note closes, and search opens over the list, as ⌘F opens it.
    r.pick_from_history(false);
    assert!(r.ui.get_note_reading());
    follow(&r, "notrino-tag:art");
    assert_eq!(r.nav.top_view(), 2, "search, the note closed");
    assert_eq!(r.ui.get_search_query(), "#art ");
    assert!(!r.ui.get_note_reading());
    assert!(r.key(NavKey::Esc));
    r.run(1200.0);
    assert_eq!(r.nav.top_view(), 1, "Esc: the list");
    assert!(r.key(NavKey::Esc));
    r.run(1200.0);
    // From a search: the search takes the tag's query.
    assert!(r.key(NavKey::CmdF));
    s.on_query("framer".into());
    s.tick_at(6000.0);
    assert!(r.key(NavKey::Enter));
    assert!(r.ui.get_note_reading());
    follow(&r, "notrino-tag:art");
    assert_eq!(r.nav.top_view(), 2);
    assert_eq!(r.ui.get_search_query(), "#art ");
    assert!(r.key(NavKey::Esc));
    assert_eq!(r.nav.top_view(), 0, "Esc leaves search, as a search's Esc does");
}

/// A press on a link records where it landed, as a press on any text does; the link takes the record, so a press beside
/// that line afterwards lands at the line's start, not on the link.
#[test]
fn a_press_beside_a_line_after_its_link_lands_at_its_start() {
    let r = rig(&["a\n\nsee [[Nowhere]] now\n\nmore"]);
    r.open(0, false);
    let body = body(&r);
    // On "Nowhere", past "see ".
    click_at(&r, at(&r, "see Nowhere now", 45.0));
    assert!(r.ui.get_note_reading(), "the link took it");
    let x = at(&r, "see Nowhere now", 10.0).x;
    click_at(&r, slint::LogicalPosition::new(x, span(&r, "see Nowhere now").expect("the line").1 + 1.0));
    assert_eq!(caret(&r), body.find("see").unwrap(), "the line's start");
}

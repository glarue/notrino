//! Discarding a draft reopened from the list (`Compose::discardable`), once the prompt said yes. The box goes back to the
//! drafts folder as an entry the lists leave out (`Compose::park_for_discard`) and empties, and the discard waits for its
//! Undo for `UNDO_DELETE_MS` in the panel's one waiting slot (`Unstarted::start`; `PanelTrash`, `Pending::Draft`).
//! Undo lists the entry again (`relist`), for the UI to restore into an empty box. The wait over
//! (`Compose::due_trash`), a hide, a quit, or another delete or discard commits it (`commit`): the entry is deleted with
//! its pictures, on the calling thread (drafts are this computer's; nothing waits on the notes folder). While it waits,
//! the drafts limit never counts its entry (`Drafts::park`).

use std::time::{Duration, Instant};

use crate::appstate::AppState;
use crate::error::Notice;
use crate::panel::compose::{Compose, PanelTrash, Pending};
use crate::service;
use crate::trash_wait::{self, UNDO_DELETE_MS};

/// What `discard` did.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // one per discard, taken apart at once
#[must_use = "a parked draft waits only once it is started, and the one it replaced is still to commit"]
pub enum Discarded {
    /// The box is parked and empty. The caller commits `replaced`, the delete or discard that was waiting (its line is
    /// taken already), then starts this one's wait.
    Parked { replaced: Option<PanelTrash>, waiting: Unstarted },
    /// The box held nothing.
    Nothing,
    /// The drafts folder refused the park and nothing changed: the box keeps the draft, and a delete or discard waiting
    /// still waits. The line that says so.
    Refused(Notice),
}

/// A discard parked, whose wait for its Undo hasn't started: it has no deadline, and only `start` gives it one.
#[derive(Debug)]
#[must_use = "until it is started, the parked draft is out of the list with no Undo"]
pub struct Unstarted {
    id: ulid::Ulid,
    line: String,
    full: String,
}

impl Unstarted {
    /// The discard waits in `c` for its Undo until `UNDO_DELETE_MS` from this moment, however long its park and the
    /// commit before it took. One waiting still comes back, for the caller to commit (`Compose::start_trash`).
    pub fn start(self, c: &mut Compose) -> Option<PanelTrash> {
        let until = Instant::now() + Duration::from_millis(UNDO_DELETE_MS);
        c.start_trash(PanelTrash { what: Pending::Draft { id: self.id }, line: self.line, full: self.full, until })
    }
}

/// Discards what `c`'s box holds: parked first, and only then emptied. Its line names the draft (cut, and whole for the
/// line's bubble).
pub fn discard(c: &mut Compose, st: &AppState) -> Discarded {
    let text = c.text.clone();
    match c.park_for_discard(st) {
        Ok(Some(id)) => {
            let (line, full) = (trash_wait::discarded_line(&text, false), trash_wait::discarded_line(&text, true));
            Discarded::Parked { replaced: c.take_trash(), waiting: Unstarted { id, line, full } }
        }
        Ok(None) => Discarded::Nothing,
        Err(e) => {
            log::warn!("{e}");
            Discarded::Refused(Notice::DraftBlocked(e.message()))
        }
    }
}

/// The discard waiting for its Undo, taken with its line: the id of the entry it parked. `None`, and nothing taken, when
/// none waits or a note's delete does.
pub fn take(c: &mut Compose) -> Option<ulid::Ulid> {
    let Pending::Draft { id } = c.waiting_trash()?.what else { return None };
    c.take_trash();
    Some(id)
}

/// Commits the discard of the draft `id` (its line taken already): its entry is deleted, pictures and screenshot with it,
/// as the drafts limit deletes one (drafts never go to the Trash). It unparks only its own entry: a later discard's stays
/// parked.
pub fn commit(c: &mut Compose, st: &AppState, id: ulid::Ulid) {
    service::unpark_draft_logic(st, id);
    service::discard_draft_logic(st, id);
    c.refresh_drafts(st);
}

/// An Undo of the discard of the draft `id` (its line taken already): its entry is in the list again.
pub fn relist(c: &mut Compose, st: &AppState, id: ulid::Ulid) {
    service::unpark_draft_logic(st, id);
    c.refresh_drafts(st);
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use notrino_core::drafts::DraftMode;
    use notrino_core::store::PictureSource;
    use notrino_core::Settings;

    use super::*;
    use crate::panel::compose::{LineAction, Reopen};
    use crate::service::NoteRefDto;

    const WAIT: Duration = Duration::from_millis(UNDO_DELETE_MS);

    fn state() -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, st)
    }

    fn pasted() -> PictureSource {
        PictureSource::Pasted { bytes: Arc::new(b"pasted png".to_vec()), ext: "png".into() }
    }

    /// Keeps the draft `text` with `pictures`, and reopens it from the list into `c`'s empty box.
    fn reopen(c: &mut Compose, st: &AppState, text: &str, pictures: &[PictureSource]) {
        let kept = st.drafts.push(text, None, DraftMode::New, None, None, pictures, chrono::Local::now().fixed_offset()).unwrap();
        assert!(c.restore_draft(st, Some(&kept.expect("a draft").id.to_string())));
        assert!(c.discardable());
    }

    /// Discards the box, which must park; the discard replaced, and the new one's id once it waits.
    fn parked(c: &mut Compose, st: &AppState) -> (Option<PanelTrash>, ulid::Ulid) {
        let Discarded::Parked { replaced, waiting } = discard(c, st) else { panic!("parked") };
        let id = waiting.id;
        assert!(waiting.start(c).is_none(), "the slot is free");
        (replaced, id)
    }

    fn draft_id(t: &PanelTrash) -> ulid::Ulid {
        match t.what {
            Pending::Draft { id } => id,
            Pending::Note { .. } => panic!("a note's delete"),
        }
    }

    /// The drafts the lists show, by their text.
    fn listed(st: &AppState) -> Vec<String> {
        service::list_drafts_logic(st).unwrap().into_iter().map(|d| d.text.trim().to_string()).collect()
    }

    /// The dismissed drafts on disk, a parked one among them.
    fn on_disk(st: &AppState) -> Vec<String> {
        st.drafts.list().unwrap().into_iter().map(|d| d.text.trim().to_string()).collect()
    }

    fn entry(st: &AppState, id: ulid::Ulid) -> std::path::PathBuf {
        st.drafts_dir().join("drafts").join(id.to_string())
    }

    #[test]
    fn a_discard_parks_the_box_and_waits_eight_seconds() {
        let (_d, st) = state();
        let mut c = Compose::default();
        assert!(matches!(discard(&mut c, &st), Discarded::Nothing), "an empty box");
        reopen(&mut c, &st, "my draft", &[pasted()]);
        let Discarded::Parked { replaced, waiting } = discard(&mut c, &st) else { panic!("parked") };
        assert!(replaced.is_none());
        assert_eq!((waiting.line.as_str(), waiting.full.as_str()), ("Discarded \"my draft\"", "Discarded \"my draft\""));
        assert_eq!(st.drafts.parked(), Some(waiting.id));
        assert!(c.text.is_empty() && c.pictures.is_empty() && !c.discardable() && !c.needs_tick(), "the box is empty");
        assert!(listed(&st).is_empty(), "out of the list");
        assert_eq!(on_disk(&st), ["my draft"], "on disk while it waits");
        let before = Instant::now();
        assert!(waiting.start(&mut c).is_none());
        let until = c.waiting_trash().unwrap().until;
        assert!((before + Duration::from_secs(8)..=Instant::now() + Duration::from_secs(8)).contains(&until));
        assert_eq!((c.line(), c.line_button()), (Some("Discarded \"my draft\""), Some(LineAction::Undo)));
        assert!(c.can_restore() && !c.has_drafts, "Restore draft is its Undo");
        assert!(c.due_trash(until - Duration::from_millis(1)).is_none(), "still waiting");
        assert!(c.due_trash(until).is_some());
    }

    /// A park that takes long takes nothing from the wait: it is held here for 300 ms, at its first step (the drafts
    /// waiting in memory, tried again), and the 8 s run from after it.
    #[test]
    fn a_slow_park_still_leaves_the_full_eight_seconds() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[]);
        let (held, is_held) = std::sync::mpsc::channel();
        let let_go = std::thread::scope(|s| {
            let holder = s.spawn(|| {
                let _hold = st.unsaved.lock().unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                Instant::now()
            });
            is_held.recv().unwrap();
            assert!(parked(&mut c, &st).0.is_none());
            holder.join().unwrap()
        });
        assert!(c.waiting_trash().unwrap().until >= let_go + WAIT);
    }

    /// The line names the draft by its first line with text, cut, and whole for the line's bubble; one of only a picture
    /// is "the draft".
    #[test]
    fn the_line_names_the_draft_cut_and_in_full() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let name = "a first line that is a good deal longer than forty characters";
        reopen(&mut c, &st, &format!("\n{name}\nmore"), &[]);
        let Discarded::Parked { waiting, .. } = discard(&mut c, &st) else { panic!("parked") };
        assert_eq!(waiting.line, "Discarded \"a first line that is a good deal longer…\"");
        assert_eq!(waiting.full, format!("Discarded \"{name}\""));
        reopen(&mut c, &st, "", &[pasted()]);
        let Discarded::Parked { waiting, .. } = discard(&mut c, &st) else { panic!("parked") };
        assert_eq!((waiting.line.as_str(), waiting.full.as_str()), ("Discarded the draft", "Discarded the draft"));
    }

    /// Refused, the box keeps the draft and its pictures, still to discard; a discard waiting before it still waits, out
    /// of the list, with its Undo.
    #[test]
    fn a_discard_the_folder_refuses_changes_nothing() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "first draft", &[]);
        let (_, first) = parked(&mut c, &st);
        reopen(&mut c, &st, "second draft", &[pasted()]);
        st.refuse_drafts();
        let Discarded::Refused(n) = discard(&mut c, &st) else { panic!("refused") };
        st.allow_drafts();
        assert_eq!(n, Notice::DraftBlocked("Draft couldn't be saved anywhere · text kept here".into()));
        assert_eq!((c.text.trim(), &c.pictures[..]), ("second draft", &[pasted()][..]));
        assert!(c.discardable());
        assert_eq!(c.waiting_trash().map(draft_id), Some(first), "the first still waits");
        assert_eq!(st.drafts.parked(), Some(first));
        assert_eq!((listed(&st), on_disk(&st)), (vec![], vec!["first draft".to_string()]));
    }

    #[test]
    fn a_second_discard_hands_back_the_first_to_commit() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "first draft", &[]);
        let (none, first) = parked(&mut c, &st);
        assert!(none.is_none());
        reopen(&mut c, &st, "second draft", &[]);
        let (replaced, second) = parked(&mut c, &st);
        assert_eq!(replaced.as_ref().map(draft_id), Some(first));
        assert_eq!(on_disk(&st).len(), 2, "nothing is deleted before the commit");
        commit(&mut c, &st, first);
        assert_eq!(on_disk(&st), ["second draft"]);
        assert_eq!(st.drafts.parked(), Some(second), "the first's commit leaves the second parked");
        assert!(listed(&st).is_empty() && !c.has_drafts, "out of the list while it waits");
        assert_eq!(c.line(), Some("Discarded \"second draft\""));
    }

    #[test]
    fn commit_deletes_the_entry_and_its_pictures() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[pasted()]);
        st.drafts.push("another", None, DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        let (_, id) = parked(&mut c, &st);
        let files = std::fs::read_dir(entry(&st, id)).unwrap().count();
        assert!(files >= 2, "its text and its picture: {files}");
        assert_eq!(take(&mut c), Some(id));
        c.has_drafts = false;
        commit(&mut c, &st, id);
        assert!(!entry(&st, id).exists());
        assert_eq!(st.drafts.parked(), None);
        assert_eq!(on_disk(&st), ["another"], "only the discarded draft");
        assert!(c.has_drafts, "the list is read again");
        assert_eq!(c.line(), None);
    }

    #[test]
    fn relist_puts_the_entry_back_in_the_list() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[pasted()]);
        let (_, id) = parked(&mut c, &st);
        assert!(listed(&st).is_empty() && !c.has_drafts);
        assert_eq!(take(&mut c), Some(id));
        relist(&mut c, &st, id);
        assert_eq!(listed(&st), ["my draft"]);
        assert!(c.has_drafts, "Restore draft has it");
        assert_eq!(st.drafts.parked(), None);
        // Restored into the empty box: with its picture, a reopened draft again.
        assert!(c.restore_draft(&st, Some(&id.to_string())));
        assert_eq!((c.text.trim(), &c.pictures[..]), ("my draft", &[pasted()][..]));
        assert!(c.discardable());
    }

    /// Taking the discard leaves a note's delete waiting.
    #[test]
    fn only_a_discard_is_taken() {
        let (d, st) = state();
        let mut c = Compose::default();
        assert_eq!(take(&mut c), None, "none waits");
        std::fs::write(d.path().join("a.md"), "Trip notes\n").unwrap();
        let wait = trash_wait::begin(&st, Path::new("a.md"), "Trip notes".into()).unwrap();
        let target = NoteRefDto { id: ulid::Ulid::new().to_string(), rel_path: "a.md".into() };
        let what = Pending::Note { wait, reopen: Reopen { target, title: "Trip notes".into(), created: None } };
        assert!(c.start_trash(PanelTrash { what, line: "Deleted".into(), full: "Deleted".into(), until: Instant::now() + WAIT }).is_none());
        assert_eq!(take(&mut c), None);
        assert_eq!(c.line(), Some("Deleted"), "it still waits");
    }
}

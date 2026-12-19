//! The delete that waits for its Undo, the part both windows share: the names and lines of the Undo and Kept notices
//! (and the panel's confirm prompt; and the prompt and line of its discard of a reopened draft), the waiting delete
//! itself (`WaitingTrash`: the note's path, its name, and its file's stamp as the delete began), and how it commits
//! (`trash_note_logic`: the note, then its pictures no other note shows), on the I/O worker as a save runs
//! (`commit_run`) or here on this thread (`commit_now`). What a window does around it (hiding the note's row, the line
//! with its Undo button, the clock) is its own; what it tells the other window as its delete begins and ends is
//! `TrashNews`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::appstate::AppState;
use crate::error::{AppError, Cause, Notice, Op};
use crate::note_actions::{has_open_conflict, stamp_of, trash_note_logic, Stamp, Trashed};
use crate::service::{self, Sent};

/// How long a delete waits for its Undo before it commits.
pub const UNDO_DELETE_MS: u64 = 8_000;
/// How many characters of a note's first line the Undo and Kept lines name it by, before `…`.
pub const NAME_CHARS: usize = 40;
/// The line for a note with a sync conflict still to settle.
pub const SETTLE_FIRST: &str = "Settle its sync conflict first";

/// A delete waiting for its Undo: the note's path from the root, its name (`note_name`), and its file's stamp as the
/// delete began (the commit keeps a note that changed since).
#[derive(Debug)]
pub struct WaitingTrash {
    pub rel: PathBuf,
    pub name: String,
    pub seen: Stamp,
}

/// What one window's delete did, for the other window (`BrowseCtl::other_trash`, `Ctl::other_trash`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashNews {
    /// A delete began: the note leaves the other window's lists. `id`: the note's ULID string (browse's row key,
    /// `NoteRefDto::id`); `rel`: its slash path.
    Began { id: String, rel: String },
    /// It ended. `gone`: the note left the folder (`Trashed::Done | Gone`) and the other window reloads; else it came
    /// back (Undo, Kept, a failure, a panel reopen) and shows again.
    Ended { id: String, rel: String, gone: bool },
}

/// Why a delete didn't begin.
#[derive(Debug)]
pub enum Refused {
    /// The note has a sync conflict still to settle.
    Conflict,
    /// The note's file can't be stat'ed.
    Unreadable(AppError),
}

/// The whole name of the note at `rel` whose first line of text is `first_line` (the confirm prompt's): the line
/// trimmed, however long; the file's stem when there is no line or it is blank (a screenshot only, a note still in the
/// cloud).
pub fn full_name(first_line: Option<&str>, rel: &Path) -> String {
    match first_line.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.to_owned(),
        None => rel.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
    }
}

/// `name` as the Undo and Kept lines give it: whole when it fits, else cut to `NAME_CHARS` with `…` (no space before).
pub fn cut_name(name: &str) -> String {
    if name.chars().count() <= NAME_CHARS {
        return name.to_owned();
    }
    let cut: String = name.chars().take(NAME_CHARS).collect();
    format!("{}…", cut.trim_end())
}

/// The name the Undo and Kept lines give the note: its `full_name`, cut (`cut_name`).
pub fn note_name(first_line: Option<&str>, rel: &Path) -> String {
    cut_name(&full_name(first_line, rel))
}

/// The name of the draft whose text is `text`: its first non-blank line, trimmed; `None` when it has no text (only
/// pictures or a screenshot).
pub fn draft_name(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|l| !l.is_empty())
}

/// The panel's prompt to discard the draft whose text is `text`: it names the draft whole (`draft_name`), or calls it
/// "the draft" when it has no text.
pub fn discard_question(text: &str) -> String {
    match draft_name(text) {
        Some(name) => format!("Discard \"{name}\"?"),
        None => "Discard the draft?".to_owned(),
    }
}

/// The line of a discard waiting for its Undo, for the draft whose text is `text`: its name cut (`cut_name`), or whole
/// for the bubble a click on the line opens (`whole`); "the draft" when it has no text.
pub fn discarded_line(text: &str, whole: bool) -> String {
    match draft_name(text) {
        Some(name) if whole => format!("Discarded \"{name}\""),
        Some(name) => format!("Discarded \"{}\"", cut_name(name)),
        None => "Discarded the draft".to_owned(),
    }
}

/// How many notes link to a note (`back`, its "← N"), as the Undo line and the confirm prompt say it; empty for none.
pub fn links_line(back: u32) -> String {
    match back {
        0 => String::new(),
        1 => "1 note links to it".to_owned(),
        n => format!("{n} notes link to it"),
    }
}

/// The line of a delete waiting for its Undo: the note's name, and how many notes link to it (`links_line`).
pub fn deleted_line(name: &str, back: u32) -> String {
    match links_line(back) {
        links if links.is_empty() => format!("Deleted \"{name}\""),
        links => format!("Deleted \"{name}\" · {links}"),
    }
}

/// Where a deleted note goes, as the panel's prompt says it, by the `deleted_days` setting `days`: Recently Deleted for
/// that many days, or the Trash at 0.
pub fn where_line(days: u32) -> String {
    match days {
        0 => "It goes to the Trash".to_owned(),
        1 => "It stays in Recently Deleted for 1 day".to_owned(),
        n => format!("It stays in Recently Deleted for {n} days"),
    }
}

/// The line of a delete that found its note changed.
pub fn kept_line(name: &str) -> String {
    format!("Kept \"{name}\": it changed")
}

/// Starts a delete of the note at `rel`, named `name`: its file is stat'ed (its stamp, never its bytes). Refused for a
/// note with a sync conflict still to settle, and for a file that can't be stat'ed.
pub fn begin(st: &AppState, rel: &Path, name: String) -> Result<WaitingTrash, Refused> {
    if has_open_conflict(st, rel) {
        return Err(Refused::Conflict);
    }
    let abs = st.store.root().join(rel);
    let Some(seen) = stamp_of(&abs) else {
        return Err(Refused::Unreadable(AppError::new(Op::TrashNote, Cause::Gone).at(&abs)));
    };
    Ok(WaitingTrash { rel: rel.to_owned(), name, seen })
}

/// Sends the commit of `w` to the I/O worker as a save is sent (`send_save_as`, as `Op::TrashNote`), and nothing waits
/// for it: its outcome lands through the `Sent`. A write that never started (an earlier one is stalled) is `Err`. One
/// that ran logs `trash-committed` (`committed_event`).
pub fn commit_run(st: &Arc<AppState>, w: &WaitingTrash) -> Result<Sent<Result<Trashed, AppError>>, AppError> {
    let (job_st, rel, seen) = (st.clone(), w.rel.clone(), w.seen);
    let job = move || {
        let r = trash_note_logic(&job_st, &rel, &seen);
        committed_event(&rel, &r);
        Ok::<_, AppError>(r)
    };
    service::send_save_as(st, Op::TrashNote, job)
}

/// Commits `w` here, on this thread, so it lands before the window or the app goes; its outcome (its notice:
/// `outcome`; the note left the folder: `gone`). Logs `trash-committed` (`committed_event`).
pub fn commit_now(st: &AppState, w: &WaitingTrash) -> Result<Trashed, AppError> {
    let r = trash_note_logic(st, &w.rel, &w.seen);
    committed_event(&w.rel, &r);
    r
}

/// The trace event `trash-committed` (the smoke run waits on it): the note at `rel` (from the root, as a slash path), and
/// what its committed delete `r` did: `done`, `gone`, `kept` or `failed`.
fn committed_event(rel: &Path, r: &Result<Trashed, AppError>) {
    crate::trace::log_with("trash-committed", || {
        let outcome = match r {
            Ok(Trashed::Done) => "done",
            Ok(Trashed::Gone) => "gone",
            Ok(Trashed::Kept) => "kept",
            Err(_) => "failed",
        };
        serde_json::json!({ "path": service::path_str(rel), "outcome": outcome })
    });
}

/// The committed delete `r` left the note out of the folder: done, or the note was already gone.
pub fn gone(r: &Result<Trashed, AppError>) -> bool {
    matches!(r, Ok(Trashed::Done | Trashed::Gone))
}

/// The notice a committed delete of the note named `name` calls for: none when it is done or the note was already gone.
pub fn outcome(name: &str, r: &Result<Trashed, AppError>) -> Option<Notice> {
    match r {
        Ok(Trashed::Done | Trashed::Gone) => None,
        Ok(Trashed::Kept) => Some(Notice::Degraded(kept_line(name))),
        Err(e) => Some(Notice::Blocked(e.message())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Undo line counts the notes that link to the note, singular for one.
    #[test]
    fn the_deleted_line_counts_links() {
        assert_eq!(deleted_line("trip", 0), "Deleted \"trip\"");
        assert_eq!(deleted_line("trip", 1), "Deleted \"trip\" · 1 note links to it");
        assert_eq!(deleted_line("trip", 3), "Deleted \"trip\" · 3 notes link to it");
        assert_eq!(kept_line("trip"), "Kept \"trip\": it changed");
    }

    /// The prompt's line on where the note goes: Recently Deleted for the setting's days (one day singular), or the
    /// Trash at 0.
    #[test]
    fn where_line_says_where_it_goes() {
        assert_eq!(where_line(30), "It stays in Recently Deleted for 30 days");
        assert_eq!(where_line(1), "It stays in Recently Deleted for 1 day");
        assert_eq!(where_line(0), "It goes to the Trash");
    }

    /// A name is the first line trimmed and cut with `…` (no space before it), or the file's stem.
    #[test]
    fn a_name_is_cut_or_falls_back_to_the_stem() {
        let rel = Path::new("2026/11/0941-trip-notes.md");
        assert_eq!(note_name(Some("  Trip notes "), rel), "Trip notes");
        let long = "A very long first line that goes on and on past forty characters";
        assert_eq!(note_name(Some(long), rel), "A very long first line that goes on and…");
        let spaced = "a long first line ending in spaces here        and more";
        assert_eq!(note_name(Some(spaced), rel), "a long first line ending in spaces here…");
        assert_eq!(note_name(Some("   "), rel), "0941-trip-notes");
        assert_eq!(note_name(None, rel), "0941-trip-notes");
    }

    /// The prompt's name is the first line trimmed and whole, however long, or the file's stem; `note_name` still cuts.
    #[test]
    fn full_name_is_uncut_and_falls_back_to_the_stem() {
        let rel = Path::new("2026/11/0941-trip-notes.md");
        let long = "A first line of trip notes that runs on for sixty characters";
        assert_eq!(long.chars().count(), 60);
        assert_eq!(full_name(Some(&format!("  {long} ")), rel), long);
        assert_eq!(full_name(Some("  "), rel), "0941-trip-notes");
        assert_eq!(full_name(None, rel), "0941-trip-notes");
        assert_eq!(note_name(Some(long), rel), "A first line of trip notes that runs on…");
    }

    /// A draft is named by its first non-blank line, trimmed; one with no text has no name.
    #[test]
    fn a_draft_is_named_by_its_first_non_blank_line() {
        assert_eq!(draft_name("\n  Book club  \nmore"), Some("Book club"));
        assert_eq!(draft_name(" \n"), None);
    }

    /// The discard's prompt names the draft whole; its line cuts the name at `NAME_CHARS` unless asked whole; a draft
    /// with no text is "the draft".
    #[test]
    fn the_discard_prompt_and_line_name_the_draft() {
        assert_eq!(discard_question("Book club"), "Discard \"Book club\"?");
        assert_eq!(discard_question(""), "Discard the draft?");
        let long = "a".repeat(50);
        assert_eq!(discarded_line(&long, false), format!("Discarded \"{}…\"", "a".repeat(40)));
        assert_eq!(discarded_line(&long, true), format!("Discarded \"{long}\""));
        assert_eq!(discarded_line("", false), "Discarded the draft");
    }

    /// The links line counts the notes that link to the note, singular for one, and is empty for none.
    #[test]
    fn links_line_counts() {
        assert_eq!(links_line(0), "");
        assert_eq!(links_line(1), "1 note links to it");
        assert_eq!(links_line(3), "3 notes link to it");
    }

    /// A temp notes folder holding the note `n.md`.
    fn state() -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("n.md"), "Trip notes\nday one\n").unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, st)
    }

    /// A note with a conflict to settle, and a file that isn't there, are refused; a plain note begins with its stamp.
    #[test]
    fn begin_refuses_a_conflict_and_a_missing_file() {
        let (d, st) = state();
        let n = Path::new("n.md");
        let w = begin(&st, n, "x".into()).unwrap();
        assert_eq!((w.rel.as_path(), w.name.as_str()), (n, "x"));
        assert_eq!(w.seen, stamp_of(&d.path().join(n)).unwrap());
        let gone = Path::new("nope.md");
        let want = AppError::new(Op::TrashNote, Cause::Gone).at(d.path().join(gone)).message();
        match begin(&st, gone, "x".into()) {
            Err(Refused::Unreadable(e)) => assert_eq!(e.message(), want),
            other => panic!("{other:?}"),
        }
        crate::sync::leave_a_choice(&st, n, "one");
        assert!(matches!(begin(&st, n, "x".into()), Err(Refused::Conflict)));
    }

    /// A committed delete logs `trash-committed` with the note's slash path and what became of it: done, kept (it
    /// changed since), gone (it was missing), failed (not a note's path). On the I/O worker (`commit_run`) too.
    #[test]
    fn a_committed_delete_writes_its_outcome() {
        let d = tempfile::tempdir().unwrap();
        let tag = ulid::Ulid::new();
        let rel = |what: &str| PathBuf::from(format!("{what}-{tag}.md"));
        for what in ["done", "kept", "gone", "run"] {
            std::fs::write(d.path().join(rel(what)), "Trip notes\n").unwrap();
        }
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let waiting = |what: &str| begin(&st, &rel(what), what.into()).unwrap();
        let (done, kept, gone, run) = (waiting("done"), waiting("kept"), waiting("gone"), waiting("run"));
        std::fs::write(d.path().join(rel("kept")), "Trip notes, edited since\n").unwrap();
        std::fs::remove_file(d.path().join(rel("gone"))).unwrap();
        let failed = WaitingTrash { rel: PathBuf::from(format!("failed-{tag}.txt")), name: "failed".into(), seen: done.seen };
        for w in [&done, &kept, &gone, &failed] {
            let _ = commit_now(&st, w);
        }
        let r = commit_run(&st, &run).expect("sent").wait();
        assert!(matches!(r, Ok(Ok(Trashed::Done))), "{r:?}");
        let logged = crate::trace::take_logged();
        let outcomes = |w: &WaitingTrash| -> Vec<String> {
            let path = service::path_str(&w.rel);
            let mine = logged.iter().filter(|e| e["ev"] == "trash-committed" && e["path"] == path.as_str());
            mine.map(|e| e["outcome"].as_str().unwrap_or("?").to_owned()).collect()
        };
        assert_eq!(outcomes(&done), ["done"]);
        assert_eq!(outcomes(&kept), ["kept"]);
        assert_eq!(outcomes(&gone), ["gone"]);
        assert_eq!(outcomes(&failed), ["failed"]);
        assert_eq!(outcomes(&run), ["done"]);
    }

    /// Done and gone say nothing; kept and failed say so.
    #[test]
    fn outcomes_become_notices() {
        assert_eq!(outcome("trip", &Ok(Trashed::Done)), None);
        assert_eq!(outcome("trip", &Ok(Trashed::Gone)), None);
        assert_eq!(outcome("trip", &Ok(Trashed::Kept)), Some(Notice::Degraded("Kept \"trip\": it changed".into())));
        let e = AppError::new(Op::TrashNote, Cause::Other).at("/x");
        let want = Notice::Blocked(e.message());
        assert_eq!(outcome("trip", &Err(e)), Some(want));
    }
}

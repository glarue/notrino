//! The Recently Deleted page's buttons on `BrowseCtl`. Restore (`RESTORE`) puts its row's note back in the notes folder
//! (`recently_deleted::restore_logic`) on the I/O worker, as a save goes (`service::send_save_as`, as `Op::Restore`):
//! it moves files, so never on this thread. As it lands (`restored`): the line says `Restored "<name>"` with Show,
//! which opens the note's Day page at it (a copy held beside the same note: the Conflicts page at the note); the page
//! and the sidebar load again; and the app hears of it, the window open or not (`set_notes_written`: the panel shows
//! the note again). An entry that's gone says so on a red line, and the page loads again without it. A note still in
//! the cloud whose path is taken waits: the line says to try again, and the fetch worker is asked for it. Any other
//! failure is `Op::Restore`'s red line. A row's Restore runs once (`restoring`): a double click, or a click while its
//! restore runs or once it's done and the page hasn't loaded again, does nothing; one that failed can be tried again.
//!
//! Delete Now (`DELETE_NOW`) sends its row's entry folder to the Trash with no prompt
//! (`recently_deleted::delete_now_logic`), on the I/O worker as `Op::EmptyDeleted`; as it lands (`sent_to_trash`), the
//! page and the sidebar load again, and a failure is its red line. The ⋯ menu's "Empty Recently Deleted…" asks first
//! (`ask_empty`: the window's `TrashConfirm`, Return yes and Esc no), and its yes sends every entry there
//! (`recently_deleted::empty_logic`) on the copy thread (`service::copy_run`, as `Op::EmptyDeleted`):
//! however long it takes, nothing waits for it, and other saves aren't held up. As it lands (`emptied`), the page and
//! the sidebar load again; some moved and some not, the line says how many of each (`emptied_notice`); none moved, a
//! failure is its red line.
//!
//! Empty and a Restore never act on the same entry at once. While Empty runs (`emptying`, from the prompt's yes until
//! it lands), Restore and Delete Now do nothing, and Empty doesn't ask again. Empty leaves the entry of each row taken
//! by a Restore (`restoring`) as it is.

use std::collections::HashSet;
use std::path::PathBuf;

use notrino_core::deleted::Restored;

use super::page::Changes;
use super::trash::LineAction;
use super::{BrowseCtl, Hop};
use crate::browse::deleted;
use crate::browse::nav::Page;
use crate::error::{AppError, Cause, Notice, Op, GONE_FROM_RECENTLY_DELETED};
use crate::fetch::Why;
use crate::recently_deleted::{self, DeletedItem, Emptied};
use crate::{service, trash_wait};

/// A Recently Deleted row's buttons, by the action `deleted-action` sends.
const RESTORE: i32 = 0;
const DELETE_NOW: i32 = 1;

/// The line for a note still in the cloud whose path is taken: it's asked for, to be read once it's here.
pub(crate) const STILL_DOWNLOADING: &str = "It's still downloading · try Restore again in a moment";

impl BrowseCtl {
    /// A button on the Recently Deleted row `key`: Restore (`RESTORE`), Delete Now (`DELETE_NOW`).
    pub(super) fn deleted_action(&self, key: &str, action: i32) {
        match action {
            RESTORE => self.restore_deleted(key),
            DELETE_NOW => self.delete_now(key),
            _ => {}
        }
    }

    /// Delete Now on the row `key`, while the page is on show and Empty isn't running (`emptying`): its entry folder
    /// goes to the Trash on the I/O worker (`recently_deleted::delete_now_logic`), with no prompt, and nothing waits
    /// for it; it lands as `sent_to_trash` (`settle`: not landed in time, the stalled line shows until it does).
    fn delete_now(&self, key: &str) {
        if self.emptying.get() || self.shown.borrow().as_ref() != Some(&Page::Deleted) {
            return;
        }
        let Some(w) = deleted::item(self.model.borrow().deleted(), key).map(|i| i.waiting.clone()) else { return };
        let st = self.st.clone();
        let delete = move || Ok(recently_deleted::delete_now_logic(&st, &w));
        let run = service::send_save_as(&self.st, Op::EmptyDeleted, delete);
        // Recently Deleted's entries only: nothing the panel lists.
        self.settle(Op::EmptyDeleted, Changes::NoNotes, run, BrowseCtl::sent_to_trash);
    }

    /// The ⋯ menu's "Empty Recently Deleted…" on the page on show: the prompt opens at `x`, `y` in the window, asking
    /// to move the notes it lists (`empty_question`). Nothing listed, or Empty running already (`emptying`), nothing
    /// asked.
    pub(super) fn ask_empty(&self, x: f32, y: f32) {
        let n = self.model.borrow().deleted().len();
        let Some(w) = self.win.upgrade().filter(|_| n > 0 && !self.emptying.get()) else { return };
        w.set_confirm_title(empty_question(n).into());
        w.set_confirm_open(true);
        w.invoke_show_confirm(x, y);
    }

    /// The prompt answered (Return or "Move to Trash": yes; Esc, Cancel or a click outside it: no): it closes, and a
    /// yes, on the page still on show, sends every entry to the Trash on the copy thread
    /// (`recently_deleted::empty_logic`, `service::copy_run`), but the entries of the rows taken by a Restore
    /// (`restoring`): nothing waits for it, and no line shows while it runs (`empty_runs`). It lands through the hop,
    /// from the copy thread however soon it ends (`CopyRun::run_then`), as `emptied`. One that never started (a write
    /// the notes folder hasn't answered still runs) says so at once.
    pub(super) fn empty_answered(&self, yes: bool) {
        let Some(w) = self.win.upgrade().filter(|w| w.get_confirm_open()) else { return };
        w.set_confirm_open(false);
        if !yes || self.emptying.get() || self.shown.borrow().as_ref() != Some(&Page::Deleted) {
            return;
        }
        let st = self.st.clone();
        let skip: HashSet<PathBuf> = self.restoring.borrow().values().cloned().collect();
        let empty = move || recently_deleted::empty_logic(&st, &skip);
        match service::copy_run(&self.st, Op::EmptyDeleted) {
            Err(e) => self.emptied(Err(e)),
            Ok(copy) => copy.run_then(empty, self.empty_runs()),
        }
    }

    /// Empty runs on the copy thread, its result to go to what this gives: until it lands, Restore, Delete Now and
    /// Empty do nothing (`emptying`). It lands through the hop, as `emptied`. A result that never comes (its job dropped
    /// unrun) still lets them go, through the hop too (`EmptyLanding`).
    pub(super) fn empty_runs(&self) -> impl FnOnce(Result<Emptied, AppError>) + Send + 'static {
        self.emptying.set(true);
        let landing = EmptyLanding { hop: Some(self.hop()) };
        move |r| landing.land(r)
    }

    /// Empty landed with `r`. All that was there moved: no line. Some moved and some not: the line says how many of
    /// each (`emptied_notice`, a degraded notice, for its time). None moved: `Op::EmptyDeleted`'s red line. Either line
    /// is kept through the reload (`kept`), and a stalled line of Delete Now's goes. Then the page on show and the
    /// sidebar load again, for what did go. While the window is hidden, the line goes where notices go then
    /// (`hidden_notice`), and the next show loads afresh. Either way, Empty no longer runs (`emptying`).
    fn emptied(&self, r: Result<Emptied, AppError>) {
        self.emptying.set(false);
        let notice = match r {
            Ok(done) => emptied_notice(done),
            Err(e) => Some(Notice::Blocked(e.message())),
        };
        if !self.open.get() {
            if let Some(n) = notice {
                let f = self.hidden_notice.borrow().clone();
                f(n);
            }
            return;
        }
        if self.kept.get() == Some(Op::EmptyDeleted) {
            self.clear_status();
        }
        match notice {
            Some(Notice::Blocked(line)) => self.set_kept_status(&line, Op::EmptyDeleted),
            Some(n) => {
                self.timed_status(&n);
                self.kept.set(Some(Op::EmptyDeleted));
            }
            None => {}
        }
        self.reload_on_show();
    }

    /// The prompt closes unanswered (the page left, the window hidden): nothing moves.
    pub(super) fn close_confirm(&self) {
        if let Some(w) = self.win.upgrade() {
            w.set_confirm_open(false);
        }
    }

    /// Delete Now landed with `r`: a stalled line it raised goes; a failure is `Op::EmptyDeleted`'s red line (kept
    /// through the reload); either way the page and the sidebar load again, for what did go.
    fn sent_to_trash(&self, r: Result<(), AppError>) {
        if self.kept.get() == Some(Op::EmptyDeleted) {
            self.clear_status();
        }
        if let Err(e) = r {
            self.set_kept_status(&e.message(), Op::EmptyDeleted);
        }
        self.reload_on_show();
    }

    /// Restore on the row `key`, while the page is on show, Empty isn't running (`emptying`) and the row isn't taken
    /// already (`restoring`: its restore runs, or is done and the page still lists it): its note goes back on the I/O
    /// worker (`recently_deleted::restore_logic`), and nothing waits for it. It lands through the hop
    /// (`restore_landed`), one refused as it was sent (an earlier write is stalled) at once; not landed in time, the
    /// stalled line shows (kept) until it does (`land_sent`).
    fn restore_deleted(&self, key: &str) {
        if self.emptying.get() || self.shown.borrow().as_ref() != Some(&Page::Deleted) {
            return;
        }
        let item = deleted::item(self.model.borrow().deleted(), key).cloned();
        let Some(item) = item else { return };
        if self.restoring.borrow().contains_key(key) {
            return;
        }
        self.restoring.borrow_mut().insert(key.to_owned(), item.waiting.entry.clone());
        let st = self.st.clone();
        let w = item.waiting.clone();
        let run = service::send_save_as(&self.st, Op::Restore, move || Ok(recently_deleted::restore_logic(&st, &w)));
        let key = key.to_owned();
        self.land_sent(Op::Restore, run, move |b, r| b.restore_landed(&key, &item, r.and_then(|r| r)));
    }

    /// The restore on the row `key` landed with `r` (one that never started too). Failed, the row can be restored
    /// again; done, it stays taken until a load of the page no longer lists it (`restores_listed`), and the app hears
    /// of it, the window open or not (`tell_notes_written`: the panel shows the note again). On a window still open,
    /// `restored` tells of it.
    fn restore_landed(&self, key: &str, item: &DeletedItem, r: Result<Restored, AppError>) {
        let done = r.is_ok();
        if !done {
            self.restoring.borrow_mut().remove(key);
        }
        if self.is_open() {
            self.restored(item, r);
        }
        if done {
            self.tell_notes_written();
        }
    }

    /// Recently Deleted loaded: a row taken by a Restore (`restoring`) that the page no longer lists is let go (its
    /// restore is done, or its entry went behind the page); one still listed stays taken. On any other page, nothing
    /// changes.
    pub(super) fn restores_listed(&self) {
        if self.shown.borrow().as_ref() != Some(&Page::Deleted) {
            return;
        }
        let m = self.model.borrow();
        self.restoring.borrow_mut().retain(|k, _| deleted::item(m.deleted(), k).is_some());
    }

    /// The restore of `item` landed with `r`. Restored: the line says so, with Show (`LineAction::Open` at its new
    /// path; held beside the same note, `LineAction::Show`: the Conflicts page at the note), and the page and the
    /// sidebar load again (the app hears of it from `restore_landed`). Gone: the red line says so (kept through the
    /// reload), and the page loads again. Still in the cloud: the line says to try again (kept), and the fetch worker
    /// is asked for it. Any other failure: `Op::Restore`'s red line (kept).
    fn restored(&self, item: &DeletedItem, r: Result<Restored, AppError>) {
        if self.kept.get() == Some(Op::Restore) {
            self.clear_status();
        }
        match r {
            Ok(done) => {
                let name = trash_wait::note_name(Some(&item.name), &item.waiting.rel);
                let action = match done {
                    Restored::Back(rel) | Restored::Renamed(rel) => LineAction::Open(rel),
                    Restored::Held(_) => LineAction::Show(item.waiting.rel.clone()),
                };
                self.set_line(&format!("Restored \"{name}\""), false, action);
                self.reload_on_show();
            }
            Err(e) if e.cause == Cause::Gone => {
                self.set_kept_status(GONE_FROM_RECENTLY_DELETED, Op::Restore);
                self.reload_on_show();
            }
            Err(e) if e.in_cloud() => {
                self.set_status(STILL_DOWNLOADING, false);
                self.kept.set(Some(Op::Restore));
                if let (Some(f), Some(rel)) = (self.st.fetch_jobs.get(), item.from_root(self.st.store.root())) {
                    f.want(rel, Why::Open);
                }
            }
            Err(e) => self.set_kept_status(&e.message(), Op::Restore),
        }
    }
}

/// Where Empty's result goes from the copy thread: it lands as `emptied`, through the hop (`land`). Dropped without
/// one (its job never ran), it still lets Restore, Delete Now and Empty go (`emptying`), through the hop too.
struct EmptyLanding {
    /// `None` once it landed.
    hop: Option<Hop>,
}

impl EmptyLanding {
    fn land(mut self, r: Result<Emptied, AppError>) {
        if let Some(hop) = self.hop.take() {
            hop(Box::new(move |b: &BrowseCtl| b.emptied(r)));
        }
    }
}

impl Drop for EmptyLanding {
    fn drop(&mut self) {
        if let Some(hop) = self.hop.take() {
            hop(Box::new(|b: &BrowseCtl| b.emptying.set(false)));
        }
    }
}

/// The line for Empty's `done`: none when nothing failed; else `Moved 2 to the Trash · 1 couldn't be moved`, a degraded
/// notice.
pub(crate) fn emptied_notice(done: Emptied) -> Option<Notice> {
    (done.failed > 0).then(|| Notice::Degraded(format!("Moved {} to the Trash · {} couldn't be moved", done.moved, done.failed)))
}

/// The Empty prompt's question for `n` notes: `Move 2 notes to the Trash?`, `Move 1 note to the Trash?`.
pub(crate) fn empty_question(n: usize) -> String {
    match n {
        1 => "Move 1 note to the Trash?".to_owned(),
        n => format!("Move {n} notes to the Trash?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing failed: no line. Some failed: how many moved and how many couldn't, the numbers as they are.
    #[test]
    fn the_emptied_line_counts_both() {
        assert_eq!(emptied_notice(Emptied { moved: 3, failed: 0 }), None);
        assert_eq!(emptied_notice(Emptied { moved: 0, failed: 0 }), None);
        let line = |moved, failed| emptied_notice(Emptied { moved, failed }).map(|n| n.text().to_owned());
        assert_eq!(line(1, 1).as_deref(), Some("Moved 1 to the Trash · 1 couldn't be moved"));
        assert_eq!(line(12, 3).as_deref(), Some("Moved 12 to the Trash · 3 couldn't be moved"));
        assert!(matches!(emptied_notice(Emptied { moved: 2, failed: 1 }), Some(Notice::Degraded(_))));
    }
}

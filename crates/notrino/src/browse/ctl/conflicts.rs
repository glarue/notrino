//! The Conflicts page's buttons on `BrowseCtl`, and going to the page at a note (`open_conflicts`). A region's pick
//! changes only the page's picks. Save, Undo and a duplicate's buttons send the sync engine's action to the I/O worker,
//! as a save is sent (`service::send_save_as`, as `Op::Settle`): it reads notes, so never on this thread. Then the sync
//! worker is poked (its run reports what the action wrote) and the page loads again. A note that changed since the page
//! loaded (`SyncError::Changed`), or a copy or merge no longer there, writes nothing: the page loads again, without
//! that note's picks.

use std::path::PathBuf;

use chrono::{DateTime, FixedOffset, Local};
use notrino_core::syncer::{SyncError, Syncer};

use super::page::Changes;
use super::{BrowseCtl, Load};
use crate::browse::conflicts;
use crate::browse::model::RowKind;
use crate::browse::nav::{Anchor, Page};
use crate::error::{AppError, Op};
use crate::service;

/// A duplicate's buttons, by the action `duplicate-action` sends.
const MERGE: i32 = 0;
const KEEP_SEPARATE: i32 = 1;
const TRASH: i32 = 2;

impl BrowseCtl {
    /// Goes to the Conflicts page from outside it (Resolve… on a conflict bar, here or in the panel), as a link goes
    /// (`open_link`: at once while the window shows, else at its next fresh show), the row of `note`'s first copy
    /// selected and at the top once the page lists it (`find_conflict`). A copy Resolve… just held is listed after the
    /// sync worker's next run: the page may come without it, and find it as it loads again after that run.
    pub fn open_conflicts(&self, note: Option<PathBuf>) {
        *self.conflict_want.borrow_mut() = note;
        self.open_link(Page::Conflicts);
        self.find_conflict();
    }

    /// While the Conflicts page is on show: the first `ConflictNote` row of the note `open_conflicts` asked for is
    /// selected and brought to the top, once the page lists it; then nothing is asked for any more.
    pub(super) fn find_conflict(&self) {
        if self.shown.borrow().as_ref() != Some(&Page::Conflicts) || !self.on_show() {
            return;
        }
        let Some(note) = self.conflict_want.borrow().clone() else { return };
        let key = {
            let m = self.model.borrow();
            let row = m.rows().iter().find(|r| r.kind == RowKind::ConflictNote && r.rel_path.as_deref() == Some(note.as_path()));
            row.map(|r| r.key.clone())
        };
        let Some(key) = key else { return };
        *self.conflict_want.borrow_mut() = None;
        self.select(Some(&key));
        self.restore(&Anchor { key: Some(key), offset: 0.0 });
    }

    /// A region's button on the row `key`: 0 "Keep this", 1 "Keep other", 2 "Keep both". Only the page's picks change.
    pub(super) fn conflict_pick(&self, key: &str, button: i32) {
        self.change(|m| m.set_pick(key, button));
    }

    /// Save on the row `key`, once every region of its copy is picked: the choice, as the page loaded it, is written
    /// over its note with the picks, and the copy goes to the Trash (`Syncer::save_choice`).
    pub(super) fn conflict_save(&self, key: &str) {
        let save = {
            let m = self.model.borrow();
            let (d, picks) = m.conflicts();
            conflicts::to_save(d, picks, key)
        };
        let Some((choice, picks)) = save else { return };
        let note = choice.note.clone();
        self.settle_on_page(Some(note), move |sync, now| sync.save_choice(&choice.copy, &choice, &picks, now));
    }

    /// A duplicate's button on the row `key`: Merge (`MERGE`, as if it were a copy: an unclean result waits for a
    /// choice), Keep as separate note (`KEEP_SEPARATE`: a new id) or Move to Trash (`TRASH`).
    pub(super) fn duplicate_action(&self, key: &str, action: i32) {
        let dup = conflicts::duplicate(self.model.borrow().conflicts().0, key);
        let Some((dup, note)) = dup else { return };
        match action {
            MERGE => self.settle_on_page(None, move |sync, now| sync.merge_duplicate(&note, &dup, now).map(drop)),
            KEEP_SEPARATE => self.settle_on_page(None, move |sync, _| sync.keep_separate(&dup)),
            TRASH => self.settle_on_page(None, move |sync, _| sync.trash_duplicate(&dup)),
            _ => {}
        }
    }

    /// Undo on the row `key`, while it can put its note back: the note goes back to its own text, and the copy it was
    /// merged with is held, to wait for a choice from the sync worker's next run (`Syncer::undo`).
    pub(super) fn merged_undo(&self, key: &str) {
        let merge = conflicts::undoable(self.model.borrow().conflicts().0, key);
        let Some((id, note)) = merge else { return };
        self.settle_on_page(Some(note), move |sync, now| sync.undo(id, now).map(drop));
    }

    /// Runs the engine's action `act` on the I/O worker, at the time it runs, then pokes the sync worker; nothing waits
    /// for it. As it lands (`settle`): done, the Conflicts page loads again (`settled_on_page`); failed, the line says
    /// why. Not landed in time, the stalled line shows until it does. `note` is the note whose picks go when the action
    /// finds it changed or gone.
    fn settle_on_page(
        &self,
        note: Option<PathBuf>,
        act: impl FnOnce(&Syncer, DateTime<FixedOffset>) -> Result<(), SyncError> + Send + 'static,
    ) {
        if self.shown.borrow().as_ref() != Some(&Page::Conflicts) {
            return;
        }
        let st = self.st.clone();
        let run = service::send_save_as(&self.st, Op::Settle, move || {
            let r = act(&st.syncer, Local::now().fixed_offset());
            if let Some(w) = st.sync_jobs.get() {
                w.poke();
            }
            match r {
                Ok(()) => Ok(true),
                Err(SyncError::Changed | SyncError::Gone) => Ok(false),
                Err(SyncError::Store(e)) => Err(AppError::from_store(Op::Settle, e, None)),
                Err(SyncError::Io(e)) => Err(AppError::from_io(Op::Settle, e, None)),
            }
        });
        self.settle(Op::Settle, Changes::Notes, run, move |b, done| b.settled_on_page(if done { None } else { note }));
    }

    /// An action landed: its line goes (the stalled one, a failed try's; never another write's), the picks of `stale`
    /// (the note the action found changed or gone) go, and the Conflicts page loads again from where it is, while it
    /// is on show.
    fn settled_on_page(&self, stale: Option<PathBuf>) {
        if self.kept.get() == Some(Op::Settle) {
            self.clear_status();
        }
        if self.shown.borrow().as_ref() != Some(&Page::Conflicts) || !self.on_show() {
            return;
        }
        if let Some(note) = stale {
            self.change(|m| m.clear_picks(&note));
        }
        let seek = self.refresh_seek();
        self.request_page(Page::Conflicts, seek, Load::Refresh, false);
    }
}

//! Adding a tag to, or removing one from, every note a page lists, on `BrowseCtl`. "Add tag to all N…" and "Remove tag
//! from all N…" (the ⋯ menu of a Search, Tag, App, Project or Day page, the add alone on Untagged) open the tag field
//! (`add.rs`); a remove on a Tag page opens on that tag, selected. The loader counts the page's notes and their tags
//! once (`Request::BulkCount`), and the line under the field says what Return would do: "Adds #work to 202 notes · 12
//! have it already", "Removes #work from 37 notes". The change runs `bulk_tag_logic` on the copy thread (`Op::BulkTag`)
//! over the page's notes as gathered there once it starts, one note at a time, each one write under the note's lock,
//! as a tag rename does (`rename.rs`): the window never waits for it, its line counts the notes done ("Tagging… 40 of
//! 214": `bulk_tick`), and the ⋯ menu's bulk items are off until it lands. Then the line says how many notes changed
//! and how many couldn't be, with Undo for `UNDO_BULK_MS` (⌘Z too while its line is up and
//! nothing is edited): it runs the same way over the notes the change changed, each with the edit that takes it back
//! (`BulkDone::undo`), and its line says "Undone in 202 notes". Another line with a button, another bulk change, or the
//! window hiding drops it; nothing on disk changes then. A change the notes folder stops partway says why, with the
//! Undo of the notes it changed; an Undo refused at start or stopped partway comes back, with its own line, for the
//! notes it didn't undo. A click on Undo that waits for the edit's save stops the Undo's time until it runs.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use notrino_core::note::{NoteRef, TagEdit};
use notrino_core::tags::valid_tag_name;

use super::add::FieldFor;
use super::rename::{notes, COUNTING};
use super::trash::LineAction;
use super::BrowseCtl;
use crate::appstate::AppState;
use crate::browse::loader::{self, BulkCounts, Request};
use crate::error::{AppError, Notice, Op};
use crate::note_actions::{bulk_tag_logic, edit_tags_in, BulkDone, RenameProgress, Stopped};
use crate::service;

/// How long a bulk change's Undo is offered (Graham, 2026-12-04: 5 s; a delete's is `UNDO_DELETE_MS`).
pub(crate) const UNDO_BULK_MS: u64 = 5_000;

/// The bulk change running on the copy thread: its count, and the word its line starts with.
pub(super) struct Running {
    progress: Arc<RenameProgress>,
    word: &'static str,
}

/// What a landed run was: a change, with the edit it made and the tag as its lines name it; or a change's Undo, with
/// the edits it makes (kept until it lands: one that never ran, or ran no telling how far, has them all left).
pub(super) enum Ran {
    Change { edit: TagEdit, display: String },
    Undo { edits: Arc<[(NoteRef, TagEdit)]> },
}

impl Ran {
    /// What its errors are: `Op::BulkTag`'s for a change, `Op::UndoBulkTag`'s for an Undo.
    fn op(&self) -> Op {
        match self {
            Ran::Change { .. } => Op::BulkTag,
            Ran::Undo { .. } => Op::UndoBulkTag,
        }
    }

    /// The run ended in `error` before it could say how far it got: refused at start, or it panicked. A change has no
    /// Undo to offer; an Undo has every edit left.
    fn never_ran(&self, error: AppError) -> Stopped<BulkDone> {
        let undo = match self {
            Ran::Change { .. } => Vec::new(),
            Ran::Undo { edits } => edits.to_vec(),
        };
        Stopped { done: BulkDone { undo, ..BulkDone::default() }, error }
    }
}

/// A bulk change's Undo while it waits: each note with the edit that takes it back, and when it lapses. `asked`: Undo
/// was clicked and waits for the edit's save (`undo_bulk`), its time stopped meanwhile (`bulk_undo_tick`).
pub(super) struct PendingUndo {
    edits: Vec<(NoteRef, TagEdit)>,
    until_ms: u64,
    asked: bool,
}

/// The line under the field for adding `display` to a page of `total` notes, `have` of which have it already.
fn add_line(display: &str, total: usize, have: usize) -> String {
    let adds = format!("Adds #{display} to {}", notes(total.saturating_sub(have)));
    match have {
        0 => adds,
        1 => format!("{adds} · 1 has it already"),
        n => format!("{adds} · {n} have it already"),
    }
}

/// The line under the field for removing `display` from the `n` notes of the page that have it.
fn remove_line(display: &str, n: usize) -> String {
    format!("Removes #{display} from {}", notes(n))
}

/// The line a landed change leaves: how many notes it changed, and how many couldn't be (a degraded notice, which
/// lasts longer).
fn done_notice(edit: &TagEdit, display: &str, changed: usize, skipped: usize) -> Notice {
    let done = match edit {
        TagEdit::Add(_) => format!("Added #{display} to {}", notes(changed)),
        _ => format!("Removed #{display} from {}", notes(changed)),
    };
    match skipped {
        0 => Notice::Success(done),
        n => Notice::Degraded(format!("{done} · {n} couldn't be changed")),
    }
}

/// The line a landed Undo leaves, as a change's does (`done_notice`).
fn undone_notice(changed: usize, skipped: usize) -> Notice {
    let done = format!("Undone in {}", notes(changed));
    match skipped {
        0 => Notice::Success(done),
        n => Notice::Degraded(format!("{done} · {n} couldn't be changed")),
    }
}

impl BrowseCtl {
    /// The tag field opens at `x`, `y` in the window to add a tag to every note the page on show lists, or to remove
    /// one (`remove`): a remove on a Tag page holds its tag as the page names it, selected; else it is empty. The
    /// loader is asked once what the page's notes are (`Request::BulkCount`); until it answers, the line says
    /// "Counting…" and the button is off. Nothing while another page is on its way (it would replace the page the
    /// field counted).
    pub(super) fn open_bulk(&self, remove: bool, x: f32, y: f32) {
        if !self.on_show() {
            return;
        }
        let Some(page) = self.shown.borrow().clone() else { return };
        let text = if remove { self.model.borrow().tag_display().map(str::to_owned) } else { None };
        let gen = self.bulk_gen.get() + 1;
        self.bulk_gen.set(gen);
        let for_ = if remove { FieldFor::BulkRemove } else { FieldFor::BulkAdd };
        self.open_tag_field(for_, text.as_deref().unwrap_or(""), x, y);
        self.loader.request(Request::BulkCount { gen, page, today: self.today() });
    }

    /// The loader's count for the newest request (an older one's is dropped), while the tag field is open for a bulk
    /// change: the field keeps it, and its line, suggestions and button follow it (`tag_field_edited`). A failed count
    /// (the loader logs it) leaves no line and the button off.
    pub(super) fn bulk_counted(&self, gen: u64, counts: Result<BulkCounts, AppError>) {
        if gen != self.bulk_gen.get() {
            return;
        }
        {
            let mut field = self.field.borrow_mut();
            let Some(f) = field.as_mut().filter(|f| f.for_.bulk()) else { return };
            match counts {
                Ok(c) => f.counts = Some(c),
                Err(_) => f.count_failed = true,
            }
        }
        if let Some(w) = self.win.upgrade() {
            self.tag_field_edited(&w.get_tag_field_text());
        }
    }

    /// The field's line and whether its button is on, for `name` (`field_name`). Until the count lands, "Counting…"
    /// and off; with no count (it failed) or a name that is no tag (`valid_tag_name`), no line and off. An add says how
    /// many notes it would change and how many have the tag already (in any case), on while one doesn't; a remove, how
    /// many notes have that exact tag, on while one does.
    pub(super) fn bulk_field(&self, for_: &FieldFor, name: &str) -> (String, bool) {
        let field = self.field.borrow();
        let Some(f) = field.as_ref() else { return (String::new(), false) };
        let Some(counts) = &f.counts else {
            let line = if f.count_failed { String::new() } else { COUNTING.to_owned() };
            return (line, false);
        };
        if !valid_tag_name(name) {
            return (String::new(), false);
        }
        let key = name.to_lowercase();
        let tag = counts.tags.iter().find(|t| t.key == key);
        match for_ {
            FieldFor::BulkRemove => {
                tag.map_or((String::new(), false), |t| (remove_line(&t.display, t.count as usize), true))
            }
            _ => {
                let have = tag.map_or(0, |t| t.count as usize);
                (add_line(name, counts.total, have), have < counts.total)
            }
        }
    }

    /// `edit` (a tag added or removed) to every note the page on show lists, `display` naming the tag on its lines: the
    /// block being edited is finished first (`commit_then`; until it is, nothing changes), the Undo of an earlier change
    /// still waiting goes (`drop_bulk_undo`), and a delete waiting for its Undo commits now (`commit_trash`, as before a
    /// rename: rewriting its note would change its stamp, and the delete would keep it). Then, on the copy thread, the
    /// page's notes are gathered (`loader::page_refs`: a note that joins the page after isn't touched) and
    /// `bulk_tag_logic` runs over them (`run_bulk`). `total`: the notes the field counted, for the line until the run
    /// counts them itself.
    pub(super) fn bulk_tag(&self, edit: TagEdit, display: String, total: usize) {
        let (edit_again, display_again) = (edit.clone(), display.clone());
        if !self.commit_then(move |b| b.bulk_tag(edit_again, display_again, total)) {
            return;
        }
        self.drop_bulk_undo();
        if let Some(p) = self.take_trash() {
            self.commit_trash(p);
        }
        let Some(page) = self.shown.borrow().clone() else { return };
        let (today, job_edit) = (self.today(), edit.clone());
        self.run_bulk("Tagging…", total, Ran::Change { edit, display }, move |st, p| {
            // The page's own error would name a page load: the change is what failed.
            let notes = loader::page_refs(st, &page, today).map_err(|mut e| {
                e.op = Op::BulkTag;
                e
            })?;
            bulk_tag_logic(st, &notes, &job_edit, p)
        });
    }

    /// From `tick`: while a bulk change runs, the status line counts the notes it has done ("Tagging… 40 of 214"), kept
    /// through reloads nobody asked for (`kept`). It takes a free line or the stalled one, never another write's.
    pub(super) fn bulk_tick(&self) {
        let Some((p, word)) = self.bulk.borrow().as_ref().map(|r| (r.progress.clone(), r.word)) else { return };
        if !(self.kept.get() == Some(Op::BulkTag) || self.stalled.get() || self.line_text.borrow().is_empty()) {
            return;
        }
        let line = format!("{word} {} of {}", p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        self.set_status(&line, false);
        self.stalled.set(false);
        self.kept.set(Some(Op::BulkTag));
    }

    /// A bulk change runs on the copy thread: the ⋯ menu's bulk items are off.
    pub(super) fn bulk_running(&self) -> bool {
        self.bulk.borrow().is_some()
    }

    /// Undo (the line's button, or ⌘Z while its line is up and nothing is edited): the landed change waiting for it is
    /// taken back in the notes it changed, and nowhere else. As before the change (`bulk_tag`), the block being edited
    /// is finished first (until it is, nothing changes; while its save is out, the Undo waits for it with its time
    /// stopped: `asked`) and a delete waiting commits now. Then the Undo and its line go, and on the copy thread each
    /// note gets its own edit back (`edit_tags_in`, as `Op::UndoBulkTag`: one that changed since is skipped or left, as
    /// the change's run skips), counted under "Undoing…" (`run_bulk`). The edits are kept until it lands: refused at
    /// start or stopped partway, it comes back for the notes it didn't undo (`bulk_landed`). False when none waits, and
    /// while a bulk run is on.
    pub(super) fn undo_bulk(&self) -> bool {
        if self.bulk_undo.borrow().is_none() || self.bulk_running() {
            return false;
        }
        if !self.commit_then(|b| _ = b.undo_bulk()) {
            // Its replay waits for the save (else the edit stays: a conflict, a refused save): its time stops.
            if self.replay.borrow().is_some() {
                if let Some(u) = self.bulk_undo.borrow_mut().as_mut() {
                    u.asked = true;
                }
            }
            return true;
        }
        let Some(PendingUndo { edits, .. }) = self.bulk_undo.borrow_mut().take() else { return false };
        self.end_bulk_line();
        if let Some(p) = self.take_trash() {
            self.commit_trash(p);
        }
        let edits: Arc<[(NoteRef, TagEdit)]> = edits.into();
        let job_edits = edits.clone();
        self.run_bulk("Undoing…", edits.len(), Ran::Undo { edits }, move |st, p| {
            match edit_tags_in(st, &job_edits, Op::UndoBulkTag, p) {
                Ok(run) => Ok(BulkDone { changed: run.changed.len(), skipped: run.skipped, undo: Vec::new() }),
                // Stopped partway: the edits it didn't make wait as the Undo again (`TagRun::left`).
                Err(s) => Err(s.map(|run| BulkDone { changed: run.changed.len(), skipped: run.skipped, undo: run.left })),
            }
        });
        true
    }

    /// From `tick`: a change's Undo whose time is over goes (`drop_bulk_undo`). While it waits for the edit's save
    /// (`asked`), and an action still waits for that save (`commit_then`'s replay), its time stands still; once none
    /// does (it was dropped: typing went on, the save failed), its full time starts again now.
    pub(super) fn bulk_undo_tick(&self, now_ms: u64) {
        let waits = self.replay.borrow().is_some();
        let due = {
            let mut undo = self.bulk_undo.borrow_mut();
            let Some(u) = undo.as_mut() else { return };
            if u.asked && waits {
                return;
            }
            if u.asked {
                u.asked = false;
                u.until_ms = now_ms.saturating_add(UNDO_BULK_MS);
            }
            now_ms >= u.until_ms
        };
        if due {
            self.drop_bulk_undo();
        }
    }

    /// The change's Undo and its line go; nothing on disk changes.
    pub(super) fn drop_bulk_undo(&self) {
        if self.bulk_undo.borrow_mut().take().is_some() {
            self.end_bulk_line();
        }
    }

    /// The change's Undo is the line with a button up: ⌘Z is its (`act`).
    pub(super) fn bulk_line_up(&self) -> bool {
        self.button_line.borrow().as_ref().is_some_and(|b| b.action == LineAction::UndoBulk)
    }

    /// The change's Undo line, while it is the line with a button, ends (`end_button`).
    fn end_bulk_line(&self) {
        if self.bulk_line_up() {
            self.end_button();
        }
    }

    /// Sends `job` to the copy thread as `ran`'s op (`copy_run`), and nothing waits for it. There it
    /// starts once the I/O worker has run what was sent to it before (`wait_for_io_sent`: a delete committed first).
    /// It counts the notes it has done under `word`, out of `total` until it counts them itself (`bulk_tick`: a short
    /// run lands first, with no count shown), the ⋯ menu's bulk items off meanwhile; it lands through the hop
    /// (`bulk_landed`). One that never started (a write the notes folder hasn't answered still runs) lands at once with
    /// its error, as one that panicked does once it lands (`Ran::never_ran`).
    fn run_bulk(
        &self,
        word: &'static str,
        total: usize,
        ran: Ran,
        job: impl FnOnce(&AppState, &RenameProgress) -> Result<BulkDone, Stopped<BulkDone>> + Send + 'static,
    ) {
        let progress = Arc::new(RenameProgress::default());
        progress.total.store(total, Ordering::Relaxed);
        let (st, p) = (self.st.clone(), progress.clone());
        let run = move || {
            // A delete committed just before (`bulk_tag`) runs on the I/O worker: it goes first.
            service::wait_for_io_sent(&st);
            Ok(job(&st, &p))
        };
        match service::copy_run(&self.st, ran.op()) {
            Err(e) => {
                let r = Err(ran.never_ran(e));
                self.bulk_landed(ran, r);
            }
            Ok(copy) => {
                *self.bulk.borrow_mut() = Some(Running { progress: progress.clone(), word });
                self.put_rows();
                let hop = self.hop();
                // Landing from the copy thread however soon it ends (`run_then`).
                copy.run_then(run, move |r| {
                    hop(Box::new(move |b: &BrowseCtl| {
                        // Its own run: another may have been sent after it.
                        let mut bulk = b.bulk.borrow_mut();
                        if bulk.as_ref().is_some_and(|q| Arc::ptr_eq(&q.progress, &progress)) {
                            bulk.take();
                        }
                        drop(bulk);
                        if b.is_open() {
                            b.put_rows();
                        }
                        let r = r.unwrap_or_else(|e| Err(ran.never_ran(e)));
                        b.bulk_landed(ran, r);
                    }))
                });
            }
        }
    }

    /// A bulk run landed: the page on show loads again where it is, and the sidebar with it (`notes_changed`). A change
    /// that changed a note says how many it changed and how many couldn't be, red when one couldn't, with Undo
    /// (`offer_undo`); its count, under that line, goes first. Otherwise (no note changed, or the Undo landed: "Undone
    /// in 202 notes") the line says so as a notice, success or degraded, for its time (`timed_status`). Failed, the
    /// blocked line says why: with Undo when there is something to undo, a change's for the notes it changed before it
    /// stopped (its blocked line under it, there once the Undo goes), an Undo's for the notes it didn't undo (its count
    /// under it goes: its words say to Undo again); else alone. Each is kept through the reload (`kept`). While the
    /// window is hidden, the line goes where notices go then (`hidden_notice`), with no Undo. A run that changed a
    /// note, stopped partway or not, tells the app first, the window open or not (`tell_notes_written`).
    fn bulk_landed(&self, ran: Ran, r: Result<BulkDone, Stopped<BulkDone>>) {
        let notice = |d: &BulkDone| match &ran {
            Ran::Change { edit, display } => done_notice(edit, display, d.changed, d.skipped),
            Ran::Undo { .. } => undone_notice(d.changed, d.skipped),
        };
        if r.as_ref().map_or_else(|s| s.done.changed, |d| d.changed) > 0 {
            self.tell_notes_written();
        }
        if !self.open.get() {
            let f = self.hidden_notice.borrow().clone();
            return f(r.map_or_else(|s| Notice::Blocked(s.error.message()), |d| notice(&d)));
        }
        self.notes_changed();
        match r {
            Ok(d) if matches!(ran, Ran::Change { .. }) && !d.undo.is_empty() => {
                let line = notice(&d);
                if self.kept.get() == Some(Op::BulkTag) {
                    self.clear_status();
                }
                self.offer_undo(d.undo, line.text(), d.skipped > 0);
            }
            Ok(d) => {
                // Not the editor's line (`notice`): typing, entering a block or a save landing leaves it.
                self.timed_status(&notice(&d));
                self.kept.set(Some(Op::BulkTag));
            }
            Err(Stopped { done, error }) if !done.undo.is_empty() => {
                let line = error.message();
                if matches!(ran, Ran::Change { .. }) {
                    self.set_kept_status(&line, Op::BulkTag);
                } else if self.kept.get() == Some(Op::BulkTag) {
                    self.clear_status();
                }
                self.offer_undo(done.undo, &line, true);
            }
            Err(s) => self.set_kept_status(&s.error.message(), Op::BulkTag),
        }
    }

    /// `edits` wait as the change's Undo until `UNDO_BULK_MS` from now, on the line `text` (red when `error`) with
    /// Undo (`set_line`).
    fn offer_undo(&self, edits: Vec<(NoteRef, TagEdit)>, text: &str, error: bool) {
        let until_ms = self.now_ms().saturating_add(UNDO_BULK_MS);
        *self.bulk_undo.borrow_mut() = Some(PendingUndo { edits, until_ms, asked: false });
        self.set_line(text, error, LineAction::UndoBulk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_count_notes() {
        assert_eq!(add_line("work", 214, 0), "Adds #work to 214 notes");
        assert_eq!(add_line("work", 214, 12), "Adds #work to 202 notes · 12 have it already");
        assert_eq!(add_line("work", 2, 1), "Adds #work to 1 note · 1 has it already");
        assert_eq!(remove_line("work", 37), "Removes #work from 37 notes");
        let add = TagEdit::Add("work".into());
        assert_eq!(done_notice(&add, "work", 202, 0), Notice::Success("Added #work to 202 notes".into()));
        assert_eq!(done_notice(&add, "work", 202, 3), Notice::Degraded("Added #work to 202 notes · 3 couldn't be changed".into()));
        assert_eq!(done_notice(&TagEdit::Remove("work".into()), "Work", 1, 0), Notice::Success("Removed #Work from 1 note".into()));
        assert_eq!(undone_notice(202, 0), Notice::Success("Undone in 202 notes".into()));
        assert_eq!(undone_notice(1, 0), Notice::Success("Undone in 1 note".into()));
        assert_eq!(undone_notice(202, 3), Notice::Degraded("Undone in 202 notes · 3 couldn't be changed".into()));
    }
}

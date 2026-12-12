//! Editing a block where it sits, on `BrowseCtl`. Enter or a double click opens the selected note in the note column
//! (the panel's `ColumnCtl`, in `BlockEditor` over the block's row): the whole note, its runs and pictures. The session
//! (`edit::EditSession`) autosaves it once the column is quiet: the save is sent to the I/O worker and nothing waits
//! for it; it lands through the hop (`run_job`, `land_came_back`), and only the saved note's row is read again
//! (`Request::Row`); the page never reloads for its own write. A conflict shows the bar, a failed save the blocked line
//! (a note's save is tried again by itself, its text kept as a draft until one lands), and a save out past its limit
//! the stalled line until it lands. Entering and leaving keep the block's top where it was in the view; as the column
//! grows the page keeps the caret in view. An edit is never lost: whatever leaves the block saves it first, and does
//! nothing more until that save lands with the text on disk, then does it again (`commit_then`); the window's close
//! waits for it (`release_browse`), and its hide or a quit keeps what isn't on disk yet as a draft (`flush_for_exit`).
//! A picture attached to the block (a drop, a paste, a pick) is copied in off the main thread and its line goes into
//! the column when it lands (`attach_pictures`); a note not created yet is created with it at once. The note follows
//! its file as it changes on disk (`follow_disk`): the column takes the change, merged with what was typed, and a save
//! that meets a change merges it on the worker (`service::save_block_merging`); the bar's Resolve… holds the column's
//! text as a copy for the Conflicts page (`resolve_held`).

use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use chrono::NaiveDate;
use notrino_core::drafts::DraftMode;
use notrino_core::index::DayKind;
use notrino_core::links::{from_slash_path, slash_path};
use notrino_core::note::append_markers;
use notrino_core::pages::PageUri;
use notrino_core::pictures::Piece;
use notrino_core::store::{AttachOutcome, PictureSource};

use crate::appstate::AppState;
use crate::attach::{Landed, ATTACHING};
use slint::{ComponentHandle, Model};

use super::{with, BrowseCtl, Load, CARET_LINE, CARET_MARGIN, EDIT_MAX_SHARE, EDIT_MIN_H};
use crate::browse::deleted;
use crate::browse::edit::{self, EditSession, Phase, SaveJob, Target};
use crate::browse::loader::Request;
use crate::browse::model::{LoadedNote, RowKind};
use crate::attach;
use crate::browse::nav::{Anchor, Page};
use crate::error::{AppError, Notice, Op};
use crate::fetch::{Fetched, Why, CANT_DOWNLOAD, DOWNLOADING};
use crate::follow::{same_line, DiskChange};
use crate::panel::column_ctl::{self, ColumnCtl, ColumnHost, Landing};
use crate::service::{self, BlockOpen, BlockOpenError, BlockRead, BlockSave, Resolve, NO_HASH, READ_ONLY_BLOCK};
use crate::shell::Input;
use crate::{BrowseWindow, EditorBridge};

/// The column's height limit, as the panel's note view has one: a picture shows at most 75% of it tall, `PICTURE_CAP`,
/// as on the page.
pub(super) const COLUMN_MAX: f32 = 320.0;

/// What asked to leave the edit while its note was being created with pictures or its pictures were being copied in
/// (`attaching`), done once they have all landed (`attach_settled`); or while the column's save was out, done once it
/// lands (`edit_landed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AfterCreate {
    /// The edit leaves (Esc, ⌘↩).
    Leave,
    /// The window's close (⌘W, its close button), asked again.
    Close,
}

/// How `commit_as` meets an edit whose note is being created with pictures, or whose pictures are being copied in
/// (`attaching`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhileAttaching {
    /// An action that does more than finish the edit (another page, another row, find): refused, under `ATTACHING`.
    Refuse,
    /// Finishing the edit (Esc, ⌘↩, the window's close): done once they have landed, under `ATTACHING` meanwhile.
    Defer(AfterCreate),
    /// A caller in the background (a page swapped by sync, a reply): refused with no line.
    Quiet,
    /// The window's hide or a quit, which end the edit whatever is out: refused with no line only while the note is
    /// being created; copies still out are taken back when they land (`pictures_copied`).
    Exit,
}

/// What `commit_as` did with the edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Committed {
    /// It has left (or there was none): its text is on disk, or blank, or as it opened.
    Left,
    /// Its save was sent now, or was out already: what waits for it (`after_create`, the replay) is done once it lands
    /// with the text on disk (`edit_landed`).
    Waits,
    /// It stays, and nothing waits: a conflict, or its note being created with pictures or its pictures copied in.
    Stays,
}

/// The user's action, asked while the block's save was out, done again once it lands (`commit_then`).
pub(super) type Replay = Box<dyn FnOnce(&BrowseCtl)>;

/// A block's save that finished on the I/O worker and hasn't landed yet (`run_job`, `land_came_back`): the edit it was
/// for (`BrowseCtl::edits`), the text it sent and when (`now_ms`), and what came of it.
pub(super) struct CameBack {
    edit: u64,
    sent: String,
    sent_ms: u64,
    r: Result<BlockSave, AppError>,
}

/// The draft an edit's text was kept as (`keep_edit_draft`): which edit (`BrowseCtl::edits`), the column's text it
/// holds, its entry (`None`: nowhere on disk) and whether it is safe (`Kept::safe`).
pub(super) struct EditDraft {
    edit: u64,
    text: String,
    at: Option<ulid::Ulid>,
    safe: bool,
}

/// `column`, its pictures opening in their default app through the loader (`Request::Preview`: off the main thread):
/// Open in Preview, and opening full size while no viewer is set (`BrowseCtl::set_viewer`).
pub(super) fn with_preview(column: Rc<ColumnCtl>, me: Weak<BrowseCtl>) -> Rc<ColumnCtl> {
    column.set_preview(move |p: &Path| with(&me, |b| b.loader.request(Request::Preview { path: p.to_path_buf() })));
    column
}

impl BrowseCtl {
    /// The column's callbacks on the window (`column_ctl::connect`, with this window as its host: the `#` popup and the
    /// link picker keep their keys while open, and the picture menu has room), what changes its text, and the editor's
    /// own callbacks.
    pub(super) fn connect_column(self: &Rc<Self>, w: &BrowseWindow) {
        let (me, changed, win, pw) = (Rc::downgrade(self), Rc::downgrade(self), w.as_weak(), w.as_weak());
        column_ctl::connect(
            w,
            ColumnHost {
                column: Rc::new(move || me.upgrade().map(|b| b.column.clone())),
                popup_open: Rc::new(move || pw.upgrade().is_some_and(|w| w.get_pick_open())),
                changed: Rc::new(move |_, typed| with(&changed, |b| b.column_changed(typed))),
                menu: Rc::new(move || {
                    if let Some(w) = win.upgrade() {
                        w.invoke_show_picture_menu();
                    }
                }),
            },
        );
        // Undo, redo and the changes to the pieces: the same path as typing, but the popup opens for none.
        let me = Rc::downgrade(self);
        self.column.set_on_change(move |_| with(&me, |b| b.column_changed(false)));
        let me = Rc::downgrade(self);
        w.on_edit_caret_moved(move |y| with(&me, |b| b.edit_caret_moved(y)));
        let me = Rc::downgrade(self);
        w.on_conflict_overwrite(move || with(&me, |b| b.resolve(Resolve::Overwrite)));
        let me = Rc::downgrade(self);
        w.on_conflict_keep_both(move || with(&me, |b| b.resolve(Resolve::KeepBoth)));
        let me = Rc::downgrade(self);
        w.on_conflict_resolve(move || with(&me, BrowseCtl::resolve_held));
        // "Attach Picture…" (⌘⇧A) and a paste in the column: the block being edited takes the pictures.
        let me = Rc::downgrade(self);
        w.global::<EditorBridge>().on_attach_picture(move || with(&me, BrowseCtl::attach_picture));
        let me = Rc::downgrade(self);
        w.global::<EditorBridge>().on_paste_pictures(move || me.upgrade().is_some_and(|b| b.paste_pictures()));
    }

    /// Enter or a double click on the selected block (a dense row selected is one): its note opens in the column, the
    /// whole note, cut lines included, the keyboard at its end (an appended block's: at the end of that day's section,
    /// in a column of a fixed height). The block's top stays where it was. The block already edited takes the keyboard
    /// back; another one being edited is finished first (`commit_then`), and until it is, nothing changes. The note's
    /// read, its stand-in check too (`service::read_block_logic`), goes to the I/O worker (`service::send_read`), and
    /// nothing waits for it: the block opens as it lands (`block_read`), while it's still the one to open (`opens`), and
    /// it's dropped otherwise. Not landed by `timeouts.draft`, the line says the notes folder isn't responding; a read
    /// refused as it is sent (an earlier job is out past its limit) says so at once.
    pub(crate) fn edit_selected(&self) {
        let Some(w) = self.win.upgrade() else { return };
        // Another page is on its way to replace these rows: an editor opened on one would be left without its row.
        if !self.on_show() {
            return;
        }
        let row = {
            let m = self.model.borrow();
            let r = m.selected().filter(|r| matches!(r.kind, RowKind::Block | RowKind::Dense));
            r.and_then(|r| Some((r.key.clone(), r.rel_path.clone()?)))
        };
        let Some((key, rel)) = row else { return };
        if self.session.borrow().as_ref().is_some_and(|s| s.key() == key) {
            return self.focus_column(&w);
        }
        if !self.commit_then(|b| b.edit_selected()) {
            return;
        }
        let (st, path, id) = (self.st.clone(), slash_path(&rel), key.clone());
        let limit = self.st.timeouts.draft;
        let late = match service::send_read(&self.st, Op::OpenNote, limit, move || Ok(service::read_block_logic(&st, &path, &id))) {
            Ok(late) => late,
            Err(e) => return self.editor_status(&e.message()),
        };
        let (edits, me, k) = (self.edits.get(), self.me.clone(), key.clone());
        service::when_stalled(late.arrived(), limit, move || {
            if let Some(b) = me.upgrade().filter(|b| b.opens(&k, edits)) {
                b.editor_status(&b.stalled(Op::OpenNote, Some(limit)));
            }
        });
        let hop = self.hop();
        late.then(move |r| hop(Box::new(move |b: &BrowseCtl| b.block_read(&key, rel, edits, r))));
    }

    /// The block `key`, asked to open when the window had begun `edits` edits (`edit_selected`), is still the one to open:
    /// the window shows, the page on show is the current one, the block is selected on it, and no edit has begun since.
    fn opens(&self, key: &str, edits: u64) -> bool {
        let selected = self.model.borrow().selected().is_some_and(|r| r.key == key);
        self.is_open() && self.on_show() && selected && self.edits.get() == edits && !self.editing()
    }

    /// The read of the block `key`, at `rel`, asked when the window had begun `edits` edits (`edit_selected`), landed
    /// with `r`: while it's still the one to open (`opens`), the block opens in the column (`open_block`), or for a note
    /// still in the cloud, which wasn't read, the fetch worker is asked for it (`download`); a note that won't open says
    /// why on the status line. Otherwise it's dropped, as a late open always was: the next Enter asks again. Either way
    /// the line saying the notes folder isn't responding goes, unless another job is still out past its limit.
    fn block_read(&self, key: &str, rel: PathBuf, edits: u64, r: Result<Result<BlockRead, BlockOpenError>, AppError>) {
        let late = self.stalled(Op::OpenNote, Some(self.st.timeouts.draft));
        if self.editor_line.get() && *self.line_text.borrow() == late && !self.st.io.stalled() {
            self.clear_status();
        }
        if !self.opens(key, edits) {
            return log::info!("a block's read landed after it was left: dropped");
        }
        let Some(w) = self.win.upgrade() else { return };
        match r.unwrap_or_else(|e| Err(BlockOpenError::Failed(e))) {
            Ok(BlockRead::Open(open)) => self.open_block(&w, key.to_owned(), open),
            Ok(BlockRead::InCloud) => self.download(rel),
            Err(BlockOpenError::ReadOnly) => self.editor_status(READ_ONLY_BLOCK),
            Err(BlockOpenError::Failed(e)) => self.editor_status(&e.message()),
        }
    }

    /// The block `key`, read as `open` (`block_read`), opens in the column: the whole note, the keyboard at its end (an
    /// appended block's: at the end of that day's section, in a column of a fixed height), its top where it was.
    fn open_block(&self, w: &BrowseWindow, key: String, open: BlockOpen) {
        let appended = self.model.borrow().note(&key).filter(|n| n.page.kind == DayKind::Appended).map(|n| n.page.day);
        let fixed = match appended {
            Some(_) => {
                let shown = self.row_geo(&key).map_or(0.0, |(_, h)| h);
                shown.min(EDIT_MAX_SHARE * self.view().1).max(EDIT_MIN_H)
            }
            None => 0.0,
        };
        let caret = appended.and_then(|day| section_end(&open.body, day));
        let rel = from_slash_path(&open.target.rel_path);
        let session = EditSession::existing(key, open.target, open.base_hash, &open.body, Some(open.stamp));
        self.begin_edit(w, session, &open.body, &rel, fixed, caret);
    }

    /// Enter on a note still in the cloud (`edit_selected`): its read would wait for it to download, so the fetch
    /// worker is asked for it (`Why::Open`), and the line says it's downloading until that's done (`fetched`). Once
    /// it's here, the page shows it as the notes change, and Enter opens it.
    fn download(&self, rel: PathBuf) {
        if let Some(f) = self.st.fetch_jobs.get() {
            f.want(rel.clone(), Why::Open);
        }
        *self.fetching.borrow_mut() = Some(rel);
        self.set_status(DOWNLOADING, false);
    }

    /// A note in Recently Deleted selected that's still in the cloud (no text: never read): the fetch worker is asked
    /// for it (`Why::Open`), by its path from the notes folder (`.notrino/trash/<entry>/<path>`), once while it stays
    /// selected (a reload keeps the selection, and asks nothing). Once it's here, `fetched` loads the page again.
    pub(super) fn want_deleted(&self) {
        let now = {
            let m = self.model.borrow();
            let row = m.selected().filter(|r| r.kind == RowKind::Deleted);
            let cloud = row.and_then(|r| deleted::item(m.deleted(), &r.key)).filter(|d| d.text.is_none());
            cloud.and_then(|d| Some((deleted::key_of(d), d.from_root(self.st.store.root())?)))
        };
        let Some((key, rel)) = now else {
            *self.deleted_want.borrow_mut() = None;
            return;
        };
        if self.deleted_want.borrow().as_deref() == Some(key.as_str()) {
            return;
        }
        *self.deleted_want.borrow_mut() = Some(key);
        if let Some(f) = self.st.fetch_jobs.get() {
            f.want(rel, Why::Open);
        }
    }

    /// The fetch worker is done with `f.rel`. A note Recently Deleted lists, on show, that arrived: the page loads
    /// again, and shows its text. When it's the note Enter asked for (`download`), and the line still says it's
    /// downloading, the line goes once it's here, or says it can't download.
    pub(crate) fn fetched(&self, f: &Fetched) {
        self.deleted_fetched(f);
        if self.fetching.borrow().as_ref() != Some(&f.rel) {
            return;
        }
        *self.fetching.borrow_mut() = None;
        if *self.line_text.borrow() != DOWNLOADING {
            return;
        }
        if f.ok {
            self.clear_status();
        } else {
            self.set_status(CANT_DOWNLOAD, true);
        }
    }

    /// `fetched` for Recently Deleted: a note it lists, on show, that arrived loads the page again from where it is.
    fn deleted_fetched(&self, f: &Fetched) {
        if !f.ok || !self.open.get() || self.shown.borrow().as_ref() != Some(&Page::Deleted) || !self.on_show() {
            return;
        }
        let root = self.st.store.root();
        let listed = self.model.borrow().deleted().iter().any(|d| d.from_root(root).as_ref() == Some(&f.rel));
        if listed {
            let seek = self.refresh_seek();
            self.request_page(Page::Deleted, seek, Load::Refresh, false);
        }
    }

    /// Opens the column on `session` over its row (`EditSession::key`), every way into an edit (`edit_selected`,
    /// `add_here`): `body`, the note at `rel` (one not created yet: a path in the folder it will be made in), the keyboard
    /// at byte `caret` of it (`None`: its end), `fixed` its height (0: it grows). The row is selected and is the editor's
    /// place, its top kept where it is in the view; a line the editor kept up goes, and a conflict's Show line
    /// (`end_show`: the edit's own lines must show). A late save of an earlier edit, and a note asked for before this
    /// one began (`open_note`), are dropped.
    pub(super) fn begin_edit(
        &self,
        w: &BrowseWindow,
        session: EditSession,
        body: &str,
        rel: &Path,
        fixed: f32,
        caret: Option<usize>,
    ) {
        if self.editor_line.get() {
            self.clear_status();
        }
        self.end_show();
        let key = session.key().to_owned();
        let top = self.top_of(&key);
        *self.session.borrow_mut() = Some(session);
        self.edits.set(self.edits.get() + 1);
        // An earlier edit's draft stays where it was kept.
        *self.draft.borrow_mut() = None;
        self.note_gen.set(self.note_gen.get() + 1);
        {
            let mut m = self.model.borrow_mut();
            m.set_editing(Some(&key));
            m.select(Some(&key));
        }
        w.set_edit_fixed_height(fixed);
        w.set_edit_conflict(false);
        self.put_rows();
        self.column.enter_whole(w, body, rel);
        if let Some(at) = caret {
            self.column.put_at(w, at);
        }
        self.entry.set(self.column.keyboard(w).map(|(f, _, at)| (f, at)));
        self.restore(&top);
    }

    /// Finishes the edit for the user's action `replay`, a call that asks for that action again. The column's text is
    /// saved when it isn't on disk yet (blank, the note is left as it is on disk: an emptied note isn't emptied on
    /// disk, and a new one with nothing typed is dropped), then the column leaves, the session ends and the page has
    /// the keyboard, the block's top where it was. A note left without a save has its row read again: it showed the
    /// note as the editor opened it, and the file may have changed outside since (a save reads its row anyway:
    /// `save_landed`). True once the edit has left (or with none): the caller goes on. False, the edit left as it is,
    /// and the caller does nothing more: its save was sent now, and nothing waits for it, or one was out already; a
    /// conflict (its bar shows); a save refused or failed (its line). When a save was sent or was out, `replay` runs
    /// once it lands with the text on disk and the column holding just that (`edit_landed`); it is set before the send,
    /// so a save that lands as it is sent finds it. One at a time: the newer wins, whether it is another action or an
    /// Esc or ⌘↩ (`commit_or_defer`); the window's close wins over it. It is dropped when nothing was sent, when the
    /// save fails or meets a conflict, when the column changes before it lands, and when the edit ends. Everything that
    /// leaves the block (another block, a page, back and forward, find, the density, a pin, a tag, a delete, a rename)
    /// asks this first. While the note is being created with its pictures, or the edit's pictures are being copied in
    /// (`attaching`), it is false too: that is no stall, and the user's action is refused under `ATTACHING`
    /// (`WhileAttaching::Refuse`); finishing the edit waits for them instead (`commit_or_defer`), and a caller in the
    /// background is refused quietly (`commit_quietly`).
    pub(super) fn commit_then(&self, replay: impl FnOnce(&BrowseCtl) + 'static) -> bool {
        *self.replay.borrow_mut() = Some(Box::new(replay));
        let done = self.commit_as(WhileAttaching::Refuse);
        if done != Committed::Waits {
            self.replay.take();
        } else if self.after_create.get() == Some(AfterCreate::Leave) {
            // The newer wins: an Esc that waited for the same save is dropped (the window's close isn't).
            self.after_create.set(None);
        }
        done == Committed::Left
    }

    /// `commit_then` with nothing to do again (tests).
    #[cfg(test)]
    pub(crate) fn commit(&self) -> bool {
        self.commit_as(WhileAttaching::Refuse) == Committed::Left
    }

    /// `commit_then` for a caller in the background: while the note is being created with its pictures, or the edit's
    /// pictures are being copied in, refused with no line. It is never done again: while the column's save is out it is
    /// false, and that save is followed by another of the column's text when it differs (`save_again`).
    pub(super) fn commit_quietly(&self) -> bool {
        self.commit_as(WhileAttaching::Quiet) == Committed::Left
    }

    /// `commit_then` for what only finishes the edit (Esc, ⌘↩: `AfterCreate::Leave`; the window's close: `Close`):
    /// while the column's save is out, or the note is being created with its pictures, or the edit's pictures are being
    /// copied in, it is done once they have landed (`edit_landed`, `attach_settled`).
    pub(super) fn commit_or_defer(&self, after: AfterCreate) -> bool {
        self.commit_as(WhileAttaching::Defer(after)) == Committed::Left
    }

    fn commit_as(&self, how: WhileAttaching) -> Committed {
        enum Next {
            Leave,
            Out,
            Conflict,
            Save(SaveJob),
        }
        let held = match how {
            WhileAttaching::Exit => self.creating.get(),
            _ => self.attaching(),
        };
        if held {
            self.held_by_attaching(how);
            return Committed::Stays;
        }
        let text = self.column.joined();
        let (next, note) = {
            let mut s = self.session.borrow_mut();
            let Some(s) = s.as_mut() else { return Committed::Left };
            let next = if *s.phase() == Phase::Saving {
                Next::Out
            } else if !s.dirty(&text) || text.trim().is_empty() {
                Next::Leave
            } else {
                s.begin_save(&text, Resolve::None).map_or(Next::Conflict, Next::Save)
            };
            let note = match s.target() {
                Target::Note { note, .. } => Some(from_slash_path(&note.rel_path)),
                Target::New { .. } => None,
            };
            (next, note)
        };
        let unsaved = matches!(next, Next::Leave);
        let done = match next {
            Next::Leave => Committed::Left,
            // No line: it isn't late (its own stalled line shows once it is: `run_job`).
            Next::Out => {
                if how != WhileAttaching::Exit {
                    self.save_again.set(true);
                }
                self.wait_for_save(how);
                Committed::Waits
            }
            Next::Conflict => Committed::Stays,
            Next::Save(job) => {
                // Before the send: a save that lands as it is sent finds what waits for it.
                self.wait_for_save(how);
                let edit = self.edits.get();
                // A note carrying a failed creation's pictures is created on the copy thread now (`create_off_main`).
                self.run_job(job, text, self.now_ms());
                self.after_send(edit)
            }
        };
        if done != Committed::Left && self.attaching() {
            self.held_by_attaching(how);
        }
        if done == Committed::Left {
            self.leave();
            if let Some(rel) = note.filter(|_| unsaved) {
                self.request_row(rel);
            }
        }
        done
    }

    /// Where edit `edit` stands once its save was sent (`commit_as`): `Waits` while the save is out. A save that landed
    /// as it was sent (a test rig's inline worker; the app's land through its event loop) has settled already: what
    /// waited for it was done then, and when that left the edit (or began another), the caller does nothing more
    /// (`Waits`, nothing left waiting). With nothing that waited, an edit as it was, its text on disk, leaves now
    /// (`Left`); one whose save failed or met a conflict `Stays`.
    fn after_send(&self, edit: u64) -> Committed {
        let (text, same) = (self.column.joined(), self.edits.get() == edit);
        let now = self.session.borrow().as_ref().filter(|_| same).map(|s| (s.phase().clone(), s.dirty(&text)));
        match now {
            None | Some((Phase::Saving, _)) => Committed::Waits,
            Some((Phase::Idle, false)) => Committed::Left,
            Some(_) => Committed::Stays,
        }
    }

    /// What finishes the edit (`WhileAttaching::Defer`) waits for the column's save to land (`edit_landed`): a close
    /// wins over a leave, and the newer of it and the user's action (`replay`, `commit_then`) wins, so an action that
    /// waited is dropped. Nothing else waits.
    fn wait_for_save(&self, how: WhileAttaching) {
        if let WhileAttaching::Defer(after) = how {
            self.replay.take();
            if self.after_create.get() != Some(AfterCreate::Close) {
                self.after_create.set(Some(after));
            }
        }
    }

    /// The window's close (⌘W, its close button) asks this first (`Host::release_browse`): the block being edited is
    /// finished (`commit_or_defer`). False when it hasn't left: the window stays up. Its text couldn't be saved (its
    /// line says why); or its save is out, or the note is being created with its pictures, or the edit's pictures are
    /// being copied in, and the close is asked again once they have all landed (`edit_landed`, `attach_settled`). True
    /// when the window isn't open.
    pub(crate) fn release_browse(&self) -> bool {
        if !self.open.get() {
            return true;
        }
        self.commit_or_defer(AfterCreate::Close)
    }

    /// The edit's note is being created with pictures (`create_off_main`), or copies of the edit's pictures are still
    /// out (`copies_out`: those attached to its note, and those its creation queued for the pictures that waited).
    fn attaching(&self) -> bool {
        self.creating.get() || self.copies_out.get() > 0
    }

    /// What `commit_as` does while `attaching`, as `how` says: `ATTACHING` up for the user's action (and what finishes
    /// the edit is kept for `attach_settled`; a close wins over a leave), nothing for a caller in the background or the
    /// window's hide.
    fn held_by_attaching(&self, how: WhileAttaching) {
        match how {
            WhileAttaching::Quiet | WhileAttaching::Exit => return,
            WhileAttaching::Defer(after) => {
                if self.after_create.get() != Some(AfterCreate::Close) {
                    self.after_create.set(Some(after));
                }
            }
            WhileAttaching::Refuse => {}
        }
        self.set_status(ATTACHING, false);
    }

    /// Once the edit's note was created with its pictures and every copy of its pictures has landed (or failed):
    /// `ATTACHING` goes, and what finished the edit meanwhile is handed back (`finish`): done now, as if it came after,
    /// or, when that sends the column's save, once that lands.
    fn attach_settled(&self) {
        if self.attaching() {
            return;
        }
        if *self.line_text.borrow() == ATTACHING {
            self.clear_status();
        }
        if let Some(after) = self.after_create.take() {
            self.finish(after);
        }
    }

    /// `after`, what finishes the edit, is done now (`commit_or_defer`): the edit leaves, and the window's close is
    /// asked again; or the save that sends waits for it (it is set again), and settles it as it lands.
    fn finish(&self, after: AfterCreate) {
        if self.commit_or_defer(after) && after == AfterCreate::Close {
            self.send(Input::BrowseClosed);
        }
    }

    /// Before the window hides (`closed`) or the app quits (`app::flush_before_exit`): a delete waiting for its Undo
    /// commits, here on the main thread (`trash_now`). The block being edited is finished (`commit_as`, whatever copies
    /// of its pictures are still out: they are taken back when they land): with its text not on disk (its save sent now
    /// or out already, a creation still out among them, a conflict, a failure) it is kept as a draft
    /// (`keep_edit_draft`; once: a failed save kept it already), which a save landing with just that text takes back
    /// (`save_landed`). Either way the edit ends. True when nothing is left only in memory. A creation that failed
    /// isn't tried again (the policy: never automatically): its text goes straight to a draft.
    pub(crate) fn flush_for_exit(&self) -> bool {
        self.trash_now();
        let failed_create = self.session.borrow().as_ref().is_some_and(|s| {
            matches!(s.target(), Target::New { .. }) && matches!(s.phase(), Phase::Blocked(_))
        });
        if !failed_create && self.commit_as(WhileAttaching::Exit) == Committed::Left {
            return true;
        }
        let text = self.column.joined();
        let session = self.session.borrow().as_ref().map(|s| (s.target().clone(), *s.phase() == Phase::Saving));
        let Some((target, saving)) = session else { return true };
        if saving {
            // P34: a fallback write beats a clean state. The draft goes if the save lands with just its text.
            log::warn!("an edit kept as a draft while its save is still out: a note and a draft may both hold its text");
        }
        let safe = self.keep_edit_draft(&text, &target);
        self.leave();
        safe
    }

    /// Keeps `text`, the column's, as the draft of the edit open now (`target`'s: an edit of the note at the hash it was
    /// opened at, or a new note; one written about the page on show, which a draft can't pin, with a link to the page
    /// two lines down: `edit::with_link`) in the drafts folder, else in memory (`keep_draft_at_logic`; in memory,
    /// `AppState::unsaved`, the policy's last resort: the panel's warning for drafts waiting takes over).
    /// True unless it is only in memory. Kept once: when this edit's draft holds `text` already, nothing is written; one
    /// holding older text is taken back once the new one is on disk.
    fn keep_edit_draft(&self, text: &str, target: &Target) -> bool {
        let edit = self.edits.get();
        if let Some(d) = self.draft.borrow().as_ref().filter(|d| d.edit == edit && d.text == text) {
            return d.safe;
        }
        let now = chrono::Local::now().fixed_offset();
        let (kept, at) = match target {
            Target::Note { note, base_hash } => {
                service::keep_draft_at_logic(&self.st, text, Some(note), Some(DraftMode::Edit), Some(base_hash), None, now)
            }
            Target::New { pins, .. } => {
                let about = pins.first().and_then(|p| PageUri::parse(p));
                let title = || self.model.borrow().header().title;
                let linked = about.map(|uri| edit::with_link(text, &edit::page_link(&uri, &title())));
                let kept_text = linked.as_deref().unwrap_or(text);
                service::keep_draft_at_logic(&self.st, kept_text, None, Some(DraftMode::New), None, None, now)
            }
        };
        if !kept.safe() {
            log::error!("an edit on a browse page ({} bytes) could be written nowhere: it waits in memory", text.len());
        }
        let on_disk = at.is_some();
        let new = EditDraft { edit, text: text.to_owned(), at, safe: kept.safe() };
        let old = self.draft.replace(Some(new)).filter(|o| o.edit == edit);
        if let Some(old) = old.and_then(|o| o.at).filter(|_| on_disk) {
            service::discard_draft_logic(&self.st, old);
        }
        kept.safe()
    }

    /// A save of the edit open now wrote `sent`, read back as written: the draft its text was kept as goes, when the
    /// edit is still open (its column holds what comes next) or the draft holds just `sent`. One kept only in memory
    /// stays (a duplicate at worst).
    fn drop_edit_draft(&self, sent: &str) {
        let live = self.session.borrow().is_some();
        let edit = self.edits.get();
        let goes = self.draft.borrow().as_ref().is_some_and(|d| d.edit == edit && (live || d.text == sent));
        if !goes {
            return;
        }
        if let Some(at) = self.draft.take().and_then(|d| d.at) {
            service::discard_draft_logic(&self.st, at);
        }
    }

    /// The column leaves, the session ends and the page has the keyboard; the block's top stays where it is. A line the
    /// editor kept up goes (a notice stays its time). Nothing waits for its save any more.
    fn leave(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let key = self.model.borrow().editing().map(str::to_owned);
        let top = key.as_deref().map_or_else(|| self.anchor(), |k| self.top_of(k));
        self.close_pick();
        self.column.leave(&w);
        let unattached = self.session.borrow_mut().take().map(|mut s| s.take_unattached()).unwrap_or_default();
        self.creating.set(false);
        self.copies_out.set(0);
        self.after_create.set(None);
        self.replay.take();
        self.save_again.set(false);
        self.entry.set(None);
        self.model.borrow_mut().set_editing(None);
        w.set_edit_conflict(false);
        w.set_edit_fixed_height(0.0);
        self.put_rows();
        self.restore(&top);
        if self.editor_line.get() && self.status_until.get().is_none() {
            self.clear_status();
        }
        // Pictures for a note this edit never made (`EditSession::take_unattached`).
        if let Some(n) = attach::uncopied_notice(&unattached) {
            log::warn!("{} pictures for a note this edit never made: not attached", unattached.len());
            self.notice(&n);
        }
        w.invoke_focus_root();
    }

    /// The column's text changed (`typed`; else an undo, a redo, a picture moved, resized or removed, a link edited, a
    /// pick accepted): the debounce starts again, and a line the editor put up goes (a failed save's: the save after
    /// this is the retry), but the stalled line while its save is still out. The user went on editing: an action that
    /// waited for the save is dropped (`commit_then`), and so is the edit's finish that waited for it (Esc, ⌘↩, the
    /// window's close: `commit_or_defer`); one waiting for pictures still coming in stays (their lines change the
    /// column as they land). The `#` popup and the link picker follow (`update_pick`).
    fn column_changed(&self, typed: bool) {
        let saving = {
            let mut s = self.session.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            s.on_edit(self.now_ms());
            *s.phase() == Phase::Saving
        };
        self.replay.take();
        if !self.attaching() {
            self.after_create.set(None);
        }
        if self.editor_line.get() && !saving {
            self.clear_status();
        }
        self.update_pick(typed);
    }

    /// From `tick`: a notice whose time is up goes, and the block being edited is saved once it is due (quiet for the
    /// debounce since it was edited, with something to save).
    pub(super) fn edit_tick(&self, now_ms: u64) {
        if self.status_until.get().is_some_and(|t| now_ms >= t) {
            self.clear_status();
        }
        if !self.editing() {
            return;
        }
        let text = self.column.joined();
        let job = {
            let mut s = self.session.borrow_mut();
            let Some(s) = s.as_mut() else { return };
            if !s.due(&text, now_ms) {
                return;
            }
            s.begin_save(&text, Resolve::None)
        };
        if let Some(job) = job {
            self.run_job(job, text, now_ms);
        }
    }

    /// The conflict bar's Overwrite or Keep both: the column's text is saved, resolved so.
    fn resolve(&self, resolve: Resolve) {
        let text = self.column.joined();
        let job = self.session.borrow_mut().as_mut().and_then(|s| s.begin_save(&text, resolve));
        if let Some(job) = job {
            self.run_job(job, text, self.now_ms());
        }
    }

    /// Resolve… on the bar: the column's text is written as a held copy beside the note, and the note read again as its
    /// file is now, on the I/O worker, sent as a save is (`service::hold_logic`, which pokes the sync worker; then
    /// `open_block_logic`), and nothing waits for it (`land_sent`: not landed in time, the stalled line says so). Until
    /// it lands the text sent is kept (`holding`), and Resolve… does nothing. As it lands, on a window still open, the
    /// column shows the file, the bar gone, unless text was typed since (`held`), and the Conflicts page opens at the
    /// note; held, open or not, the app hears of it (`tell_notes_written`). Nothing unless a conflict shows.
    fn resolve_held(&self) {
        if self.holding.borrow().is_some() {
            return;
        }
        let note = match self.session.borrow().as_ref() {
            Some(s) if *s.phase() == Phase::Conflict => match s.target() {
                Target::Note { note, .. } => note.clone(),
                Target::New { .. } => return,
            },
            _ => return,
        };
        let (st, text, edit) = (self.st.clone(), self.column.joined(), self.edits.get());
        let held = text.clone();
        let run = service::send_save_as(&self.st, Op::Settle, move || {
            let rel = from_slash_path(&note.rel_path);
            service::hold_logic(&st, &rel, &held, chrono::Local::now().fixed_offset())?;
            let open = service::open_block_logic(&st, &note.rel_path, &note.id)
                .inspect_err(|e| log::warn!("Resolve… held the text, then couldn't read its note: {e:?}"))
                .ok();
            Ok((rel, open))
        });
        if run.is_ok() {
            *self.holding.borrow_mut() = Some(text);
        }
        self.land_sent(Op::Settle, run, move |b, r| {
            // Out no more, whatever came of it and wherever the window is.
            let sent = b.holding.borrow_mut().take();
            let done = r.is_ok();
            if b.is_open() {
                b.settled(Op::Settle, r, |b, (rel, open)| b.held(edit, &rel, open.as_ref(), sent.as_deref()));
            }
            if done {
                b.tell_notes_written();
            }
        });
    }

    /// Resolve… held the text `sent` of edit `edit`, the note at `rel`, which reads as `open` now (`None`: it couldn't
    /// be read): the stalled line of a hold that landed late goes; while that edit is open, still in its conflict, and
    /// its column still holds `sent`, the column shows the file, the bar gone (`EditSession::reload`). Text typed since
    /// is in no copy: the column keeps it, under the bar, for Overwrite, Keep both or another Resolve…. An Overwrite or
    /// Keep both pressed since ended the conflict: its save has the column's text, which stays. Then the Conflicts page
    /// opens at the note (`open_conflicts`), which finishes the edit, with nothing left to save (with text typed since,
    /// the edit can't be finished under its bar, and the page stays; with a save out, once it lands).
    fn held(&self, edit: u64, rel: &Path, open: Option<&BlockOpen>, sent: Option<&str>) {
        if self.kept.get() == Some(Op::Settle) {
            self.clear_status();
        }
        let in_conflict = self.session.borrow().as_ref().is_some_and(|s| *s.phase() == Phase::Conflict);
        let untouched = self.edits.get() == edit && in_conflict && sent == Some(self.column.joined().as_str());
        if let (Some(open), true) = (open, untouched) {
            if let Some(s) = self.session.borrow_mut().as_mut() {
                s.reload(&open.body, &open.base_hash, Some(open.stamp));
            }
            if let Some(w) = self.win.upgrade() {
                w.set_edit_conflict(false);
                self.show_in_place(&w, &open.body, &open.target.rel_path);
            }
        }
        self.open_conflicts(Some(rel.to_path_buf()));
    }

    /// The notes changed (`notes_changed`): the note being edited follows its file (spec "Open notes"). On the I/O
    /// worker, and nothing waits for it (`service::follow_block_logic`), its file is stat'ed, its metadata only: still at
    /// the stamp the session read it at, nothing is read; otherwise it's read again, and as that lands it's taken as the
    /// panel takes it (`disk_read`, `apply_disk`): the column shows the file's text, or its merge with what was typed,
    /// which autosave then saves; edits that don't merge show the bar. Nothing while a save is out or the bar shows (the
    /// save meets the change; the bar is up already), nor for a note not created yet. A read refused as it is sent (an
    /// earlier job is out past its limit) is only logged: the next save meets what changed.
    pub(super) fn follow_disk(&self) {
        let (note, stamp, base) = match self.session.borrow().as_ref() {
            Some(s) if matches!(s.phase(), Phase::Idle | Phase::Blocked(_)) => match s.target() {
                Target::Note { note, base_hash } => (note.clone(), s.stamp(), base_hash.clone()),
                Target::New { .. } => return,
            },
            _ => return,
        };
        // No line depends on it: it counts toward a stall no sooner than a save does.
        let (st, edit, limit) = (self.st.clone(), self.edits.get(), self.st.timeouts.save);
        let late = match service::send_read(&self.st, Op::OpenNote, limit, move || Ok(service::follow_block_logic(&st, &note, stamp))) {
            Ok(late) => late,
            Err(e) => return log::info!("the note being edited wasn't read to follow its file: {e}"),
        };
        let hop = self.hop();
        late.then(move |r| hop(Box::new(move |b: &BrowseCtl| b.disk_read(edit, &base, r))));
    }

    /// The note being edited as its file is now, `r`, read for edit `edit` while its base hash was `base`
    /// (`follow_disk`), landed: the edit follows it (`apply_disk`) while that edit is still open, idle or blocked, on the
    /// same base. Otherwise it's dropped, and so is a read that found nothing to follow (the file as it was, a stand-in, a
    /// note that couldn't be read): the next save meets what changed.
    fn disk_read(&self, edit: u64, base: &str, r: Result<Option<BlockOpen>, AppError>) {
        let open = match r {
            Ok(Some(open)) => open,
            Ok(None) => return,
            Err(e) => return log::info!("the note being edited couldn't be read to follow its file: {e}"),
        };
        let same = self.session.borrow().as_ref().is_some_and(|s| {
            let on_base = matches!(s.target(), Target::Note { base_hash, .. } if base_hash == base);
            matches!(s.phase(), Phase::Idle | Phase::Blocked(_)) && on_base
        });
        if self.edits.get() != edit || !same {
            return log::info!("the note being edited was read to follow its file after the edit moved on: dropped");
        }
        self.apply_disk(&open);
    }

    /// `open`, the note being edited as its file is now, goes to the session (`EditSession::disk_changed`), and the
    /// window follows: the column shows the text it gives, on the line the keyboard was on (`show_in_place`), or the bar
    /// shows. Returns what it gave; `None` with no edit.
    fn apply_disk(&self, open: &BlockOpen) -> Option<DiskChange> {
        let text = self.column.joined();
        let stamp = Some(open.stamp);
        let change = self.session.borrow_mut().as_mut()?.disk_changed(&text, &open.body, &open.base_hash, stamp);
        if let Some(w) = self.win.upgrade() {
            match &change {
                DiskChange::Reload(t) | DiskChange::Merged(t) => self.show_in_place(&w, t, &open.target.rel_path),
                DiskChange::Same => {}
                DiskChange::Conflict => w.set_edit_conflict(true),
            }
        }
        Some(change)
    }

    /// The column shows `text`, which the user didn't type, in place of its own, still the note at `rel`: the keyboard on
    /// the line it was on and at its place in it (`follow::same_line`). Where entering put the keyboard moves with it,
    /// so the page stays where it is.
    fn show_in_place(&self, w: &BrowseWindow, text: &str, rel: &str) {
        let old = self.column.joined();
        let at = same_line(&old, self.column.caret_at(w).unwrap_or(old.len()), text);
        self.column.enter_whole(w, text, &from_slash_path(rel));
        self.column.put_at(w, at);
        if self.entry.get().is_some() {
            self.entry.set(self.column.keyboard(w).map(|(f, _, at)| (f, at)));
        }
    }

    /// Sends `job`, the save of `sent`, to the I/O worker (`service::send_save`), and nothing waits for it: as it
    /// finishes, its result comes back (`came_back`) and lands through the hop, for the edit it was for
    /// (`land_came_back`). A save with no resolve asked that meets a change on disk merges it there
    /// (`service::save_block_merging`). One refused as it is sent (an earlier write is out past its limit) lands at
    /// once, as a failure. Not landed `timeouts.save` after it was sent, the stalled line shows while that edit is
    /// still open and still saving, until it lands. A creation that carries pictures runs on the copy thread instead
    /// (`create_off_main`). It is sent at `now_ms`.
    fn run_job(&self, job: SaveJob, sent: String, now_ms: u64) {
        let job = match job {
            SaveJob::Create { body, pins, pictures } if !pictures.is_empty() => {
                return self.create_off_main(body, pins, pictures, sent);
            }
            job => job,
        };
        let (st, now) = (self.st.clone(), chrono::Local::now().fixed_offset());
        let run = service::send_save(&self.st, move || match job {
            SaveJob::Edit { target, base_hash, opened, body, resolve: Resolve::None } => {
                service::save_block_merging(&st, &target, &base_hash, opened.as_deref(), &body, now)
            }
            SaveJob::Edit { target, base_hash, body, resolve, .. } => service::save_block_logic(&st, &target, &base_hash, &body, resolve, now),
            SaveJob::Create { body, pins, pictures } => service::add_note_logic(&st, &body, &pins, &pictures, now).map(BlockSave::Saved),
        });
        let out = match run {
            Ok(out) => out,
            Err(e) => return self.edit_landed(&sent, Err(e), now_ms),
        };
        let (edit, me, limit) = (self.edits.get(), self.me.clone(), self.st.timeouts.save);
        service::when_stalled(out.arrived(), limit, move || {
            let Some(b) = me.upgrade() else { return };
            let saving = b.session.borrow().as_ref().is_some_and(|s| *s.phase() == Phase::Saving);
            if b.edits.get() == edit && saving {
                b.editor_status(&b.stalled(Op::SaveNote, Some(limit)));
            }
        });
        let (came_back, hop) = (self.came_back.clone(), self.hop());
        out.then(move |r| {
            came_back.lock().unwrap_or_else(|e| e.into_inner()).push(CameBack { edit, sent, sent_ms: now_ms, r });
            hop(Box::new(|b: &BrowseCtl| b.land_came_back()));
        });
    }

    /// Lands the block saves that finished and haven't landed yet (`run_job`), oldest first, each for the edit it was
    /// for (`edit_landed`), now and never before it was sent (a test's clock stands still); one for an edit since ended
    /// still takes back the draft its text was kept as. Then, when one wrote a note, for whatever edit and the window
    /// open or not, the app hears of it, once (`tell_notes_written`). The hop runs it as each finishes, and Quit once
    /// the worker is drained (`app::flush_before_exit`): no event loop runs the hop then.
    pub(crate) fn land_came_back(&self) {
        let landed = std::mem::take(&mut *self.came_back.lock().unwrap_or_else(|e| e.into_inner()));
        let written = landed.iter().any(|c| wrote(&c.r));
        for c in landed {
            if self.edits.get() == c.edit {
                self.edit_landed(&c.sent, c.r, self.now_ms().max(c.sent_ms));
            }
        }
        if written {
            self.tell_notes_written();
        }
    }

    /// The save of `sent` landed with `r` at `now_ms` (`save_landed`); then what waited for it. With the text on disk
    /// and the column holding just that, what asked to leave meanwhile is done (`settle_waiting`). With the column
    /// changed since (by a commit that found the save out: typing drops what waited), what waits is asked again at once
    /// (`settle_waiting`): it sends the column's text and waits for that, or, the column blank, leaves now. With
    /// nothing waiting, the column's text is saved again at once when a commit found the save out (`save_again`); else
    /// autosave saves it. A save that failed, or a conflict (the bar), drops what waited: the edit stays (the edit's
    /// finish, while pictures are still coming in, waits for them).
    fn edit_landed(&self, sent: &str, r: Result<BlockSave, AppError>, now_ms: u64) {
        let on_disk = self.save_landed(sent, r, now_ms);
        let again = self.save_again.take();
        let text = self.column.joined();
        let state = self.session.borrow().as_ref().map(|s| (s.phase().clone(), s.dirty(&text)));
        match state {
            Some((Phase::Idle, false)) if on_disk => self.settle_waiting(),
            Some((Phase::Idle, true)) if on_disk => {
                if self.after_create.get().is_some() || self.replay.borrow().is_some() {
                    self.settle_waiting();
                } else if again {
                    let job = self.session.borrow_mut().as_mut().and_then(|s| s.begin_save(&text, Resolve::None));
                    if let Some(job) = job {
                        self.run_job(job, text, now_ms);
                    }
                }
            }
            _ => {
                self.replay.take();
                if !self.attaching() {
                    self.after_create.set(None);
                }
            }
        }
    }

    /// The column's save landed with its text on disk: what asked to leave while it was out is done now, as if it came
    /// after: the edit's own finish (`after_create`: Esc, ⌘↩, the window's close), else the user's action
    /// (`commit_then`'s replay). Each asks the commit again, which leaves, or sends the column's text and waits again.
    fn settle_waiting(&self) {
        if let Some(after) = self.after_create.take() {
            self.replay.take();
            self.finish(after);
        } else if let Some(replay) = self.replay.take() {
            replay(self);
        }
    }

    /// A note created from `sent` (`body`) with `pictures`, pinned to `pins`, on the copy thread (`copier`): copying
    /// them may take long (a large RAW, a file in iCloud), and the window never waits for it. The session stays
    /// `Saving` until it lands (`create_landed`, for the edit it was for); meanwhile that is no stall (`attaching`).
    /// Made, for whatever edit, the app hears of it (`tell_notes_written`).
    fn create_off_main(&self, body: String, pins: Vec<String>, pictures: Vec<PictureSource>, sent: String) {
        let (edit, now) = (self.edits.get(), chrono::Local::now().fixed_offset());
        let job = move |st: &AppState| -> Landed<BrowseCtl> {
            let r = service::add_note_logic(st, &body, &pins, &pictures, now).map(BlockSave::Saved);
            Box::new(move |b: &BrowseCtl| {
                let made = wrote(&r);
                if b.edits.get() == edit {
                    b.create_landed(&sent, r);
                }
                if made {
                    b.tell_notes_written();
                }
            })
        };
        self.creating.set(true);
        let copy = self.copier.borrow().clone();
        copy(Box::new(job));
    }

    /// A creation with pictures (`create_off_main`) of `sent` landed with `r`: the session takes it (`save_landed`; the
    /// copies it queues for the pictures that waited are the creation's: `creating` holds until it returns). Failed, the
    /// edit stays, as after a failed save, and nothing waits to finish it. Then `attach_settled`.
    fn create_landed(&self, sent: &str, r: Result<BlockSave, AppError>) {
        let made = self.save_landed(sent, r, self.now_ms());
        self.creating.set(false);
        if !made {
            self.after_create.set(None);
        }
        self.attach_settled();
    }

    /// The save of `sent` finished with `r`: the session takes it, and the window follows. Written, the line the editor
    /// put up goes (a notice takes its place for its time: a copy kept, a note made anew, pictures a creation left
    /// out), the draft the text was kept as goes (`drop_edit_draft`), and the rows of the notes written are read again
    /// (a copy kept, the note left as it was too); a note created with pictures is on disk as written, their lines after
    /// `sent`, and the column takes that (`edit::created_text`); pictures that waited for it are copied in after them.
    /// One that merged with a change on disk (`BlockSave::Merged`, on the worker) is taken as a save of `sent`, then
    /// the column follows the note as written (`apply_disk`): text typed since merges in, and the bar shows when it
    /// can't. A conflict (it didn't merge) shows the bar; a failure (at `now_ms`) the blocked line, until the next
    /// keystroke or the retry (`due`), and a note's text is kept as a draft meanwhile (`keep_edit_draft`); a failed
    /// creation keeps its pictures for the next (`EditSession::failed`). A failure after the edit ended is only logged:
    /// its text was kept as a draft then (`flush_for_exit`). True when `sent` (or what merged) is on disk now.
    fn save_landed(&self, sent: &str, r: Result<BlockSave, AppError>, now_ms: u64) -> bool {
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                let message = e.message();
                let target = self.session.borrow_mut().as_mut().map(|s| {
                    s.failed(message.clone(), now_ms);
                    s.target().clone()
                });
                match target {
                    // The edit ended (the window hid, the app quits) and kept its text as a draft: no line, no editor.
                    None => log::warn!("a save that landed late failed after its edit ended (its draft stays): {e}"),
                    Some(t) => {
                        if matches!(t, Target::Note { .. }) {
                            self.keep_edit_draft(&self.column.joined(), &t);
                        }
                        self.editor_status(&message);
                    }
                }
                return false;
            }
        };
        if let BlockSave::Saved(s) | BlockSave::KeptBoth(s) | BlockSave::Recreated { saved: s, .. } | BlockSave::Merged { saved: s, .. } = &r {
            if s.base_hash != NO_HASH {
                self.drop_edit_draft(sent);
            }
        }
        let created = match &r {
            BlockSave::Saved(s) => s.written.as_ref().map(|written| (written.clone(), s.rel.clone())),
            _ => None,
        };
        let (old, waiting) = {
            let mut s = self.session.borrow_mut();
            let Some(s) = s.as_mut() else { return false };
            let old = match s.target() {
                Target::Note { note, .. } => Some(from_slash_path(&note.rel_path)),
                Target::New { .. } => None,
            };
            // A new note's id (a copy kept, a note made anew): the editor follows its row when it arrives.
            s.saved(created.as_ref().map_or(sent, |(written, _)| written.as_str()), &r);
            // Made: what waited for it goes in now.
            let waiting = if matches!(s.target(), Target::Note { .. }) { s.take_waiting() } else { Vec::new() };
            (old, waiting)
        };
        if let Some(w) = self.win.upgrade() {
            w.set_edit_conflict(matches!(r, BlockSave::Conflict));
            if let Some((written, rel)) = &created {
                let text = edit::created_text(sent, written, &self.column.joined());
                self.column.enter_whole(&w, &text, rel);
            }
        }
        if let BlockSave::Merged { open, .. } = &r {
            self.apply_disk(open);
        }
        let left_out = match &r {
            BlockSave::Saved(s) => attach::failed_notice(&s.pictures_failed),
            _ => None,
        };
        match service::block_notice(&r).or(left_out) {
            Some(n) => self.notice(&n),
            None if self.editor_line.get() => self.clear_status(),
            None => {}
        }
        // After the column took what was written: their lines go after the creation's own.
        self.attach_pictures(waiting, Landing::AfterCaret);
        let written: Vec<PathBuf> = match &r {
            BlockSave::Conflict => return false,
            BlockSave::Saved(s) | BlockSave::Recreated { saved: s, .. } | BlockSave::Merged { saved: s, .. } => vec![s.rel.clone()],
            BlockSave::KeptBoth(s) => [Some(s.rel.clone()), old].into_iter().flatten().collect(),
        };
        for rel in written {
            self.request_row(rel);
        }
        true
    }

    /// Pictures attached to the block being edited (a drop, a paste, a pick); nothing unless one is. A note on disk has
    /// them copied into its `.assets` folder on the copy thread (`copier`), and their lines go into the column when the
    /// copy lands, as one undo step (`pictures_copied`). A note not created yet is created now with them, on the copy
    /// thread too, their lines after the text typed so far, even none (`EditSession::create_with`), and the column takes
    /// what was written (`save_landed`). While its creation is out, they wait for it, and once it lands they are copied
    /// in as here, after the caret's line; a failed creation keeps them for the next; if the edit ends before a creation
    /// lands, they say they weren't attached (`leave`). Until every copy has landed, the edit is `attaching`.
    pub fn attach_pictures(&self, sources: Vec<PictureSource>, at: Landing) {
        if sources.is_empty() {
            return;
        }
        let target = self.session.borrow().as_ref().map(|s| s.target().clone());
        match target {
            None => {}
            Some(Target::New { .. }) => {
                let text = self.column.joined();
                let job = self.session.borrow_mut().as_mut().and_then(|s| s.create_with(&text, sources));
                // While its creation is out, none: they wait for it (`save_landed`).
                if let Some(job) = job {
                    self.run_job(job, text, self.now_ms());
                }
            }
            Some(Target::Note { note, .. }) => {
                let (edit, generation) = (self.edits.get(), self.column.generation());
                let rel = from_slash_path(&note.rel_path);
                let names: Vec<String> = sources.iter().map(PictureSource::name).collect();
                let job = move |st: &AppState| -> Landed<BrowseCtl> {
                    let o = attach::copy_pictures(st, &rel, &sources);
                    Box::new(move |b: &BrowseCtl| b.pictures_copied(edit, generation, at, &names, o))
                };
                self.copies_out.set(self.copies_out.get() + 1);
                let copy = self.copier.borrow().clone();
                copy(Box::new(job));
            }
        }
    }

    /// Pictures can come in (picked or pasted): a block is being edited, in a note that can be edited.
    fn takes_pictures(&self) -> bool {
        self.editing() && self.win.upgrade().is_some_and(|w| !w.get_read_only())
    }

    /// "Attach Picture…" (⌘⇧A) while a block is being edited: the system's open dialog, a sheet on the window. The
    /// pictures among the files picked are attached to that edit once it closes (`take_files`).
    pub(super) fn attach_picture(&self) {
        let Some(w) = self.win.upgrade().filter(|_| self.takes_pictures()) else { return };
        let (me, edit) = (self.me.clone(), self.edits.get());
        let pick = self.ways_in.borrow().pick.clone();
        pick(w.window(), Box::new(move |files| with(&me, |b| b.take_files(edit, files, Landing::AfterCaret))));
    }

    /// ⌘V in the block being edited: the pictures on the pasteboard (`attach::choose_paste`) are attached after the
    /// caret's line, and true. False leaves the paste to the column, as ever (text, files that aren't pictures), and so
    /// does no edit.
    pub(super) fn paste_pictures(&self) -> bool {
        if !self.takes_pictures() {
            return false;
        }
        let read = self.ways_in.borrow().paste.clone();
        match attach::choose_paste(read()) {
            None => false,
            Some(attach::Incoming::Files(files)) => {
                self.take_files(self.edits.get(), files, Landing::AfterCaret);
                true
            }
            Some(attach::Incoming::Pasted(p)) => {
                self.attach_pictures(vec![p], Landing::AfterCaret);
                true
            }
        }
    }

    /// Files dropped on the window from Finder while a block is being edited, in a note that can be: the pictures among
    /// them are attached `at` the line boundary their drop line showed last, else after the caret's line, and the rest
    /// counted in a notice (`take_files`). Otherwise nothing.
    pub fn drop_files(&self, files: Vec<PathBuf>, at: Landing) {
        if self.takes_pictures() {
            self.take_files(self.edits.get(), files, at);
        }
    }

    /// Files picked, pasted or dropped for edit `edit`: the pictures among them are attached `at` a line boundary or
    /// after the caret's line (`attach_pictures`), and the rest counted in a notice (`attach::sort_files`). Once that
    /// edit has ended, none are, and the notice says the note was closed (`not_attached`).
    fn take_files(&self, edit: u64, files: Vec<PathBuf>, at: Landing) {
        let (kept, skipped) = attach::sort_files(files);
        let sources: Vec<PictureSource> = kept.into_iter().map(PictureSource::File).collect();
        if self.edits.get() != edit || !self.takes_pictures() {
            let names: Vec<String> = sources.iter().map(PictureSource::name).collect();
            if let Some(n) = attach::closed_notice(&names) {
                self.not_attached(&n);
            }
            return;
        }
        if let Some(n) = attach::skipped_notice(skipped) {
            self.notice(&n);
        }
        self.attach_pictures(sources, at);
    }

    /// A notice about pictures that weren't attached: on the status line while the window shows, else where notices go
    /// while it is hidden (`hidden_notice`: the menu-bar icon, in the app).
    fn not_attached(&self, n: &Notice) {
        if self.open.get() {
            self.notice(n);
        } else {
            let f = self.hidden_notice.borrow().clone();
            f(n.clone());
        }
    }

    /// The pictures `names` attached during edit `edit` (`attach_pictures`) were copied into its note, aimed `at` while
    /// the column was at `generation`: their lines go in at `at` when the column is as it was, else after the caret's
    /// line (`Landing::AfterCaret`: typing went on meanwhile, and is kept). Those that couldn't be copied raise their
    /// notice. Once that edit ended, or its note can't be edited any more, none attach: the copies are taken back
    /// (`attach::remove_copies`, on the copy thread), and the notice says the note was closed (`not_attached`: on the
    /// icon while the window is hidden). The edit's copies count down to `attach_settled`.
    fn pictures_copied(&self, edit: u64, generation: u64, at: Landing, names: &[String], o: AttachOutcome) {
        let live = self.edits.get() == edit && self.editing();
        let put_in = |w: &BrowseWindow| {
            let at = if self.column.generation() == generation { at } else { Landing::AfterCaret };
            self.column.insert_lines(w, at, &o.lines)
        };
        let attached = live && (o.lines.is_empty() || self.win.upgrade().is_some_and(|w| put_in(&w)));
        if attached {
            // After the lines: the change they make takes the editor's line down.
            if let Some(n) = attach::failed_notice(&o.failed) {
                self.notice(&n);
            }
        } else {
            log::info!("{} pictures copied after their edit ended, or its note stopped taking them: taken back", o.copies.len());
            if !o.copies.is_empty() {
                let copy = self.copier.borrow().clone();
                copy(Box::new(move |st: &AppState| -> Landed<BrowseCtl> {
                    attach::remove_copies(st, &o.copies);
                    Box::new(|_: &BrowseCtl| {})
                }));
            }
            if let Some(n) = attach::closed_notice(names) {
                self.not_attached(&n);
            }
        }
        if live {
            self.copies_out.set(self.copies_out.get().saturating_sub(1));
            self.attach_settled();
        }
    }

    /// Asks the loader for the note at `rel`'s row on the page on show (`Request::Row`).
    fn request_row(&self, rel: PathBuf) {
        let Some(page) = self.shown.borrow().clone() else { return };
        let (gen, today, tag_on) = (self.row_gen.get(), self.today(), self.banner_tag_on.get());
        self.loader.request(Request::Row { gen, rel, page, today, tag_on });
    }

    /// A note's row read again after a save, for the page on show (one for another page, or asked for before the window
    /// last closed, is dropped): the page swaps it in, marks it as having left, or puts it where it would list it
    /// (`replace_note`). The note being edited, new to the page (a copy kept, a note made anew), takes the editor: its
    /// row comes where the editor's top was. One the page doesn't list is kept in the editor's place, as having left
    /// (`hold_left`), until the next page: the text goes on showing where it was typed.
    pub(super) fn row_arrived(&self, gen: u64, page: &Page, note: Result<Option<LoadedNote>, AppError>, on_page: bool) {
        if gen != self.row_gen.get() || self.shown.borrow().as_ref() != Some(page) {
            return;
        }
        // An index error is logged by the loader; the row stays as it is.
        let Ok(Some(note)) = note else { return };
        let key = note.page.note.id.to_string();
        let editing = self.model.borrow().editing().map(str::to_owned);
        let mut top = editing.as_deref().map_or_else(|| self.anchor(), |k| self.top_of(k));
        let follows = editing.as_deref() != Some(key.as_str()) && self.session.borrow().as_ref().is_some_and(|s| s.key() == key);
        {
            let mut m = self.model.borrow_mut();
            match editing.as_deref() {
                Some(at) if follows && !on_page && m.index_of(&key).is_none() => m.hold_left(note, at),
                _ => m.replace_note(note, on_page),
            }
            if follows && m.index_of(&key).is_some() {
                m.set_editing(Some(&key));
                m.select(Some(&key));
                if editing.is_some() {
                    top.key = Some(key);
                }
            }
        }
        self.put_rows();
        self.restore(&top);
    }

    /// The caret's top moved to `y` in the stream: the page scrolls the least that keeps its line `CARET_MARGIN` inside
    /// the view, its place kept by the editor's row. Not for a column of a fixed height (it scrolls itself, and the page
    /// doesn't), nor for the caret where entering put it, until it first moves.
    fn edit_caret_moved(&self, y: f32) {
        let Some(w) = self.win.upgrade() else { return };
        if !self.editing() || w.get_edit_fixed_height() > 0.0 {
            return;
        }
        if let Some(entry) = self.entry.get() {
            if self.column.keyboard(&w).map(|(f, _, at)| (f, at)) == Some(entry) {
                return;
            }
            self.entry.set(None);
        }
        let (vy, vh) = self.view();
        let to = if y < vy + CARET_MARGIN {
            y - CARET_MARGIN
        } else if y + CARET_LINE > vy + vh - CARET_MARGIN {
            y + CARET_LINE + CARET_MARGIN - vh
        } else {
            return;
        };
        let key = self.model.borrow().editing().map(str::to_owned);
        match key.and_then(|k| Some((self.row_geo(&k)?.0, k))) {
            Some((row_y, k)) => self.restore(&Anchor { key: Some(k), offset: to - row_y }),
            None => self.set_view(to),
        }
    }

    /// ⌘] or ⌘[: the lines the selection touches in the run that has the keyboard are indented, or outdented, the caret
    /// kept in its line (`edit::indent`): one undo step. Nothing while a picture is selected.
    pub(super) fn indent(&self, outdent: bool) {
        let Some(w) = self.win.upgrade() else { return };
        let Some((i, text)) = self.column.focused_text(&w) else { return };
        let Some((_, anchor, caret)) = self.column.keyboard(&w) else { return };
        let Some((new, at)) = edit::indent(&text, (anchor, caret), outdent) else { return };
        self.column.apply(&w, |c| match c.pieces.get_mut(i) {
            Some(Piece::Text(t)) if *t == text => {
                *t = new;
                Some((i, at))
            }
            _ => None,
        });
    }

    /// The keyboard back to the column: the run that last had it, its caret where it was (else its last row).
    pub(super) fn focus_column(&self, w: &BrowseWindow) {
        let i = self.column.focused(w).or_else(|| w.get_pieces().row_count().checked_sub(1));
        if let Some(i) = i {
            w.invoke_focus_run(i32::try_from(i).unwrap_or(i32::MAX), -1);
        }
    }

    /// The place that keeps row `key`'s top where it is in the view (the place as it is, while that row isn't laid out).
    fn top_of(&self, key: &str) -> Anchor {
        match self.row_geo(key) {
            Some((y, _)) => Anchor { key: Some(key.to_owned()), offset: self.view().0 - y },
            None => self.anchor(),
        }
    }

    /// Row `key`'s place in the stream (y, height), as it reported it.
    fn row_geo(&self, key: &str) -> Option<(f32, f32)> {
        let s = self.stream.borrow();
        s.built.iter().position(|b| b.row.key == key).and_then(|i| s.geo[i])
    }

    /// A line the editor puts up and keeps (a failed save, a stalled one, a note that won't open): a reload nobody asked
    /// for leaves it, and the next keystroke takes it down.
    fn editor_status(&self, text: &str) {
        self.set_kept_status(text, Op::SaveNote);
        self.editor_line.set(true);
    }

    /// A save's notice, for its time (`timed_status`), the editor's: its next keystroke, entering a block or a save
    /// landing takes it down.
    fn notice(&self, n: &Notice) {
        self.timed_status(n);
        self.editor_line.set(true);
    }

    /// The notes folder didn't answer `op` (`late`: within that long; `None`: an earlier write still runs).
    fn stalled(&self, op: Op, late: Option<std::time::Duration>) -> String {
        service::stalled(op, self.st.store.root(), late).message()
    }
}

/// Where the caret goes in an appended block's note: the end of `day`'s last section (the start of the next marker line
/// after it, or the body's end), less trailing white space. `None` when the body has no marker for `day` (the file
/// changed since the page was read).
fn section_end(body: &str, day: NaiveDate) -> Option<usize> {
    let marks = append_markers(body);
    let last = marks.iter().rposition(|(_, d)| *d == day)?;
    let end = marks.get(last + 1).map_or(body.len(), |(line, _)| line.start);
    Some(body[..end].trim_end().len())
}

/// A block's save, or a creation, that landed with `r` wrote a note (a copy kept, what merged, a note made anew among
/// them); a conflict or a failure wrote none.
fn wrote(r: &Result<BlockSave, AppError>) -> bool {
    matches!(r, Ok(s) if !matches!(s, BlockSave::Conflict))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caret goes to the end of the day's last section, before white space and the next day's marker.
    #[test]
    fn an_appended_section_ends_before_the_next_marker() {
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        let body = "start\n\n*+ 2026-11-05 10:15*\nfirst\n\n*+ 2026-11-05 12:00*\nsecond \n\n*+ 2026-11-07 09:00*\nlater\n";
        let at = section_end(body, d(5)).unwrap();
        assert_eq!(&body[..at], "start\n\n*+ 2026-11-05 10:15*\nfirst\n\n*+ 2026-11-05 12:00*\nsecond");
        assert_eq!(section_end(body, d(7)), Some(body.len() - 1));
        assert_eq!(section_end(body, d(6)), None);
        let empty = "a\n\n*+ 2026-11-05 10:15*\n\n";
        assert_eq!(section_end(empty, d(5)), Some(empty.trim_end().len()), "an empty section: after its marker");
    }
}

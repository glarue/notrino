//! The note view: what the editor holds while a `Level::Note` is on top, the edit and append buffers, the leave
//! drafts and the draft autosave. `NoteLevel` (in the nav stack) and `Bufs` stay the single source of note state;
//! this controller only reads and writes them and pushes the `note-*` properties. Main-thread only.
//!
//! The editor is shared with Compose: entering a note parks the compose text here, and `leave` hands it back.
//! `NoteCtl::leave` is the only writer of note drafts; the compose text is kept by `dismiss_logic` on hide.
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak as RcWeak};
use std::sync::Arc;

use chrono::DateTime;
use i_slint_core::styled_text::take_press_offset;
use notrino_core::dates::FileMeta;
use notrino_core::drafts::DraftMode;
use notrino_core::links::{from_slash_path, RawLink};
use notrino_core::store::{AttachOutcome, PictureSource};
use notrino_core::{AfterSave, NoteOpensAt};
use slint::{ModelRc, VecModel, Weak};

use crate::appstate::AppState;
use crate::attach::{CopyJob, Copier, Landed};
use crate::error::{AppError, Notice, Op};
use crate::fetch::{Fetched, Why, CANT_DOWNLOAD, DOWNLOADING};
use crate::follow::{follow, same_line, DiskChange};
use crate::io_worker::Late;
use crate::lines::Ink;
use crate::panel::column_ctl::{ColumnCtl, Landing};
use crate::panel::compose::AUTOSAVE_DELAY;
use crate::panel::reading::{caret_for, lines, link_to, LinkTo, Reading};
use crate::panel::route::SaveButton;
use crate::panel::stack::{self, leave_drafts, unchanged, Bufs, DraftReq, Fetch, Mode, NoteLevel};
use crate::service::{self, Kept, NoteRead, OpenNoteDto, Resolve, SaveShot, Sent};
use crate::PanelWindow;

/// What waits for `flush_notices`, in the order it happened.
enum Queued {
    Notice(Notice),
    /// Draft writes landed on disk: a draft line goes.
    DraftOk,
    /// Draft writes ran: the drafts waiting in memory may have changed (`wrote`).
    Wrote,
}

/// Where Resolve… goes with its note (`NoteCtl::set_resolved`).
type Resolved = Rc<dyn Fn(&Path)>;

/// What a draft write that `kept` reports was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftWrite {
    /// The current draft: text that stays in an editor. One kept nowhere raises its line there.
    Current,
    /// A dismissed draft (`keep_draft_logic`), its text no longer on screen. One kept nowhere waits in memory
    /// (`AppState::unsaved`): the menu-bar icon warns of it (`wrote`), never the panel.
    Keep,
}

/// An edit draft whose note is gone lands in Compose with this (degraded) notice.
pub const TARGET_GONE: &str = "That note was deleted · saving makes a new note";

/// What a note save did.
#[derive(Debug)]
pub enum Wrote {
    /// The save's notice, the written note's id and its path.
    Done(Option<Notice>, String, std::path::PathBuf),
    Conflict,
}

/// A note save that is out (`NoteCtl::save`): its result arrives later.
pub type LateSave = Late<Result<Wrote, AppError>>;

/// A note save sent (`NoteCtl::save`), for the caller to land (`NoteCtl::late_saved`) once it comes back.
pub struct NoteSent {
    /// Which save it is (`NoteCtl::save` numbers them).
    pub seq: u64,
    /// Its result, to come.
    pub late: LateSave,
    /// An append carrying pictures, on the copy thread: it says it is attaching them, never that the notes folder isn't
    /// responding.
    pub attaching: bool,
}

/// What a note save's landing (`NoteCtl::late_saved`) leaves for the caller to say and do.
#[derive(Debug, Default)]
pub struct NoteLanded {
    /// The notice it raises, if any: the save's own, or its failure's.
    pub notice: Option<Notice>,
    /// The note level let go of its text (it popped, its text a kept draft): with the panel hidden, the notice goes to
    /// the menu-bar icon whatever its kind.
    pub let_go: bool,
    /// The compose pictures an append wrote: they leave compose.
    pub appended: Vec<PictureSource>,
    /// It was an append carrying pictures (`attaching`).
    pub attached: bool,
    /// The dismissed draft kept of its text, which a screenshot a failed save hands back joins.
    pub kept: Option<ulid::Ulid>,
    /// That draft holds the screenshot it took: the one a failed save hands back is a copy.
    pub shot_kept: bool,
}

/// A note save that is out (`NoteCtl::save`), until it lands (`NoteCtl::late_saved`).
struct NoteOut {
    seq: u64,
    /// The id of the note it saves into, its mode then, and the text it saves.
    id: String,
    mode: Mode,
    text: String,
    /// The compose pictures an append carries (on the copy thread: `attaching`).
    pictures: Vec<PictureSource>,
    /// The note level stayed with its text: an append carrying pictures, or a save whose draft the drafts folder refused.
    stays: bool,
    /// The dismissed draft kept of its text before the level let go of it, which its landing takes back once saved.
    kept: Option<ulid::Ulid>,
    /// That draft holds the screenshot it took (an append's: `SaveShot::Taken`).
    shot_kept: bool,
}

/// What a note save asks of the router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Saved, and the setting says close: the panel hides.
    Hide,
    /// Saved, and the setting says show the list: the note level pops.
    BackToList,
    /// Nothing was saved (a conflict, an error, nothing to save): the note stays open.
    Stay,
}

/// Capture-local `HH:MM` of an RFC 3339 time, in the offset it carries (the "Appending to HH:MM" chip).
pub fn hhmm(created: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(created).ok().map(|t| t.format("%H:%M").to_string())
}

/// What the debounced autosave writes for a note (`autosaveArgs`): an edit only when it changed (and could be
/// edited at all), an append only when non-blank.
pub fn autosave_args(n: &NoteLevel, text: &str) -> Option<DraftReq> {
    match n.mode {
        Mode::Edit => {
            let h = n.base_hash.as_ref().filter(|_| n.editable)?;
            (!unchanged(text, n.loaded.as_deref())).then(|| DraftReq { text: text.to_string(), target: Some(n.target.clone()), mode: DraftMode::Edit, base_hash: Some(h.clone()) })
        }
        Mode::Append => (!text.trim().is_empty()).then(|| DraftReq { text: text.to_string(), target: Some(n.target.clone()), mode: DraftMode::Append, base_hash: None }),
    }
}

pub struct NoteCtl {
    st: Arc<AppState>,
    ui: Weak<PanelWindow>,
    me: RcWeak<NoteCtl>,
    /// The text of the mode that is not on screen (and, on leave, of both).
    bufs: RefCell<Bufs>,
    /// The compose text, while a note is open.
    parked: RefCell<String>,
    /// The dismissed draft a restore made of the parked compose text (`set_aside`): `leave` discards it once that text
    /// is the current draft again.
    set_aside: Cell<Option<ulid::Ulid>>,
    pending: RefCell<Option<DraftReq>>,
    timer: slint::Timer,
    notifier: RefCell<Rc<dyn Fn(Notice)>>,
    /// Runs when the draft writes of a step all landed on disk (`Compose::draft_ok` in the app).
    draft_ok: RefCell<Rc<dyn Fn()>>,
    /// Runs after a step's draft writes are delivered, wherever they landed (`Ctl::sync_waiting` in the app).
    wrote: RefCell<Rc<dyn Fn()>>,
    /// Runs once a save's note is in the index, on the thread that indexed it (`Ctl`'s notes hook in the app).
    indexed: RefCell<service::Indexed>,
    /// Notices (and `draft_ok`s) raised while the router may hold a borrow of the nav stack; `flush_notices` delivers
    /// them after.
    queued: RefCell<Vec<Queued>>,
    text_set: RefCell<Rc<dyn Fn()>>,
    /// A screenshot is attached to the editor (compose's 📷); an append takes it, an edit never does.
    shot: Cell<bool>,
    /// The pictures attached in compose (its chips); an append takes them, an edit never does.
    pictures: RefCell<Vec<PictureSource>>,
    /// The id of the note the last successful save wrote.
    saved_id: RefCell<Option<String>>,
    /// Where a save sent goes (`save`): the app lands its result (`late_saved`) through the event loop, or at Quit; tests
    /// keep it.
    on_late: RefCell<Rc<dyn Fn(NoteSent)>>,
    /// The saves that are out, in the order sent (`save`, `late_saved`).
    outs: RefCell<Vec<NoteOut>>,
    /// The number the last save sent was given.
    seq: Cell<u64>,
    /// Compose's screenshot a save claimed as it is still being taken (`Compose::claim_capture`): the next append takes
    /// it (`set_claim`), and waits for it on the worker.
    claim: RefCell<Option<Arc<crate::capture::Asked>>>,
    /// Column mode: an edit whose body has pictures shows as a column of runs and pictures, mirrored into the editor.
    column: Rc<ColumnCtl>,
    /// Runs the copies of the pictures attached to the note being edited on the copy thread, and what each gives back
    /// here (`attach_pictures`): `attach::on_copy_thread` in the app, once it set it (`set_copier`).
    copier: RefCell<Copier<NoteCtl>>,
    /// Bumped whenever the editor is given another text to show (`show`, `leave`): a copy that lands after it puts no
    /// line in.
    shows: Cell<u64>,
    /// A screenshot's line went into the note being edited (`attach_pictures`): the edit's save queues the note for OCR.
    /// Reset as a note is entered.
    shot_in: Cell<bool>,
    /// Where Resolve… goes once the editor's text is held: the Conflicts page, at the note (`Ctl::open_conflicts` in the
    /// app; tests record).
    resolved: RefCell<Resolved>,
    /// The editor's text a Resolve… hold out was sent with, until it lands (`resolve`, `resolve_landed`): another
    /// Resolve… meanwhile does nothing.
    resolving: RefCell<Option<String>>,
    /// The note on show, read formatted (`start_reading`) until an edit starts or the editor is given other text
    /// (`end_reading`).
    reading: RefCell<Option<Reading>>,
    /// The colors a reading note's inline tags wear (`set_ink`).
    ink: RefCell<Ink>,
}

impl NoteCtl {
    pub fn new(st: Arc<AppState>, ui: Weak<PanelWindow>) -> Rc<Self> {
        Rc::new_cyclic(|me| NoteCtl {
            st: st.clone(),
            ui,
            me: me.clone(),
            bufs: RefCell::default(),
            parked: RefCell::default(),
            set_aside: Cell::new(None),
            pending: RefCell::default(),
            timer: slint::Timer::default(),
            notifier: RefCell::new(Rc::new(|_| {})),
            draft_ok: RefCell::new(Rc::new(|| {})),
            wrote: RefCell::new(Rc::new(|| {})),
            indexed: RefCell::new(Arc::new(|| {})),
            queued: RefCell::default(),
            text_set: RefCell::new(Rc::new(|| {})),
            shot: Cell::new(false),
            pictures: RefCell::default(),
            saved_id: RefCell::default(),
            on_late: RefCell::new(Rc::new(|sent: NoteSent| {
                sent.late.then(|r| match r {
                    Ok(_) => log::info!("a note save landed with nowhere to go"),
                    Err(e) => log::warn!("a note save failed with nowhere to go: {e}"),
                })
            })),
            outs: RefCell::default(),
            seq: Cell::new(0),
            claim: RefCell::new(None),
            column: {
                let column = ColumnCtl::new(st);
                // A note read as a column: its pictures follow the column's.
                let me = me.clone();
                column.set_on_pictures(move || {
                    if let Some(c) = me.upgrade() {
                        c.pictures_changed();
                    }
                });
                column
            },
            copier: RefCell::new(Rc::new(|_| log::debug!("a picture copy with nowhere to run"))),
            shows: Cell::new(0),
            shot_in: Cell::new(false),
            resolved: RefCell::new(Rc::new(|p: &Path| log::info!("Resolve… held {} with no Conflicts page to open", p.display()))),
            resolving: RefCell::new(None),
            reading: RefCell::new(None),
            ink: RefCell::default(),
        })
    }

    /// The column the note view shows a note with pictures in.
    pub fn column(&self) -> Rc<ColumnCtl> {
        self.column.clone()
    }

    /// The user came back to the shown panel: a picture whose file went away meanwhile turns into its line of text.
    pub fn on_return(&self) {
        if let Some(ui) = self.ui.upgrade() {
            self.column.recheck(&ui);
        }
    }

    /// What runs a copy job on the copy thread and what it gives back here on the main thread (the app:
    /// `attach::on_copy_thread`, through the event loop; tests: held until they run it).
    pub fn set_copier(&self, f: impl Fn(CopyJob<NoteCtl>) + 'static) {
        *self.copier.borrow_mut() = Rc::new(f);
    }

    /// Where a note save sent goes (the app: through the event loop, or Quit, to `late_saved`).
    pub fn set_on_late(&self, f: impl Fn(NoteSent) + 'static) {
        *self.on_late.borrow_mut() = Rc::new(f);
    }

    /// Where notices go (`Ctl::notify` in the app; tests capture them).
    pub fn set_notifier(&self, f: impl Fn(Notice) + 'static) {
        *self.notifier.borrow_mut() = Rc::new(f);
    }

    /// What runs when a step's draft writes all landed on disk (`Compose::draft_ok` in the app).
    pub fn set_draft_ok(&self, f: impl Fn() + 'static) {
        *self.draft_ok.borrow_mut() = Rc::new(f);
    }

    /// What runs after a step's draft writes are delivered, wherever they landed: a write retries the drafts waiting in
    /// memory and may add one (`Ctl::sync_waiting` in the app).
    pub fn set_wrote(&self, f: impl Fn() + 'static) {
        *self.wrote.borrow_mut() = Rc::new(f);
    }

    /// Where Resolve… goes once the editor's text is held: the Conflicts page opens at the note (`Ctl::open_conflicts`
    /// in the app).
    pub fn set_resolved(&self, f: impl Fn(&Path) + 'static) {
        *self.resolved.borrow_mut() = Rc::new(f);
    }

    /// Opens the Conflicts page at `note`, whose text Resolve… held (`resolve`). Never call under a nav borrow: it may
    /// show the browse window.
    pub fn show_conflicts(&self, note: &Path) {
        let f = self.resolved.borrow().clone();
        f(note);
    }

    /// What runs once a save's note is in the index, on the thread that indexed it (the app: the browse window reloads
    /// its page).
    pub fn set_indexed(&self, f: service::Indexed) {
        *self.indexed.borrow_mut() = f;
    }

    /// Indexes `rel`, which a save wrote, off the window's thread, then runs the indexed hook there
    /// (`service::index_and_tell`): the lists show it once the index has it.
    fn index(&self, rel: std::path::PathBuf) {
        service::index_and_tell(&self.st, rel, false, self.indexed.borrow().clone());
    }

    /// The note just entered came from a restore that set the parked compose text aside as dismissed draft `id` (it was
    /// the current draft): `leave` discards that entry once the text is the current draft again, so it is there once.
    pub fn set_aside(&self, id: Option<ulid::Ulid>) {
        self.set_aside.set(id);
    }

    /// Whether the compose screenshot is attached (an append saves it; an edit never does).
    pub fn set_shot_attached(&self, v: bool) {
        self.shot.set(v);
    }

    /// Compose's screenshot still being taken that the next append takes (`Compose::claim_capture`): the append waits
    /// for it on the worker. `take_claim` gives it back unless an append sent took it.
    pub fn set_claim(&self, asked: Option<Arc<crate::capture::Asked>>) {
        *self.claim.borrow_mut() = asked;
    }

    /// The claimed screenshot `set_claim` gave, if no append sent took it: the caller gives it back to the show
    /// (`Compose::unclaim_capture`).
    pub fn take_claim(&self) -> Option<Arc<crate::capture::Asked>> {
        self.claim.borrow_mut().take()
    }

    /// The pictures attached in compose (an append saves them after its text; an edit never does).
    pub fn set_pictures(&self, ps: Vec<PictureSource>) {
        *self.pictures.borrow_mut() = ps;
    }

    /// Counts what the editor was given to show (`show`, `leave`): it differs once the note on show is another, or gone.
    pub fn shows(&self) -> u64 {
        self.shows.get()
    }

    /// Compose's pictures changed (`set_pictures`): the Save of `n`, the note on show, follows them (an append saves
    /// them even with no text).
    pub fn attached_changed(&self, n: &NoteLevel) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_can_save(stack::note_can_save(n, ui.get_text().trim().is_empty(), self.attached()));
        }
    }

    /// Something is attached that an append saves even without text: the screenshot, or a picture.
    fn attached(&self) -> bool {
        self.shot.get() || !self.pictures.borrow().is_empty()
    }

    /// The id of the note the last successful save wrote (a kept-both save: the new note).
    pub fn saved_id(&self) -> Option<String> {
        self.saved_id.borrow().clone()
    }

    /// Called after the editor text was replaced from code (the squiggles and undo groups must follow).
    pub fn set_on_text_set(&self, f: impl Fn() + 'static) {
        *self.text_set.borrow_mut() = Rc::new(f);
    }

    /// Queues a notice. The notifier may reach back into the router (render reads the nav stack), so it never runs
    /// inside `enter_with` / `switch`, which the router calls under a nav borrow: the router calls `flush_notices`.
    pub fn notify(&self, n: Notice) {
        self.queued.borrow_mut().push(Queued::Notice(n));
    }

    /// Logs `e` and queues its notice, if it has one.
    pub fn raise(&self, e: &AppError) {
        log::warn!("{e}");
        if let Some(n) = e.notice() {
            self.notify(n);
        }
    }

    /// Where one step's draft writes landed, each with the text it wrote and what it was: each the drafts folder refused
    /// is logged and queues its draft line; when it took them all, `draft_ok` is queued instead (so a write that lands
    /// never clears the line of one beside it that didn't). Two raise no line, only the log: a blank text's write, which
    /// is only a clear (there is no draft to keep), and a keep, which waits in memory for the icon to warn of. Neither
    /// clears a line either. Then `wrote` is queued, whatever happened.
    pub fn kept(&self, writes: &[(Kept, &str, DraftWrite)]) {
        let mut all = true;
        for (k, text, write) in writes {
            if let Kept::Nowhere(e) = k {
                all = false;
                if text.trim().is_empty() {
                    log::warn!("clearing the current draft: {e}");
                } else if *write == DraftWrite::Keep {
                    log::warn!("{e}");
                } else {
                    self.raise(e);
                }
            }
        }
        if all {
            self.queued.borrow_mut().push(Queued::DraftOk);
        }
        self.queued.borrow_mut().push(Queued::Wrote);
    }

    /// Delivers queued notices, `draft_ok`s and `wrote`s, in order. Call with no nav borrow held.
    pub fn flush_notices(&self) {
        let q = std::mem::take(&mut *self.queued.borrow_mut());
        let (f, ok, wrote) = (self.notifier.borrow().clone(), self.draft_ok.borrow().clone(), self.wrote.borrow().clone());
        for x in q {
            match x {
                Queued::Notice(n) => f(n),
                Queued::DraftOk => ok(),
                Queued::Wrote => wrote(),
            }
        }
    }

    /// Sends the editor `text` to be saved into the note on top (`saveInNote`), on the I/O worker
    /// (`service::send_save`), and returns at once: nothing waits for it. An append goes through `save_shot_in` (the
    /// compose screenshot, if attached, taken now: `SaveShot::Taken`; one still being taken that was claimed for it,
    /// waited for on the worker: `set_claim`), an edit through `save_edit_merging` (never with a screenshot; one a
    /// screenshot went into, `shot_in`, queues its note for OCR once written, as an append with a screenshot does): an
    /// edit that meets a change on disk merges with it there, and one that can't is a conflict that writes nothing. A
    /// note it creates has this show's app context, taken now.
    ///
    /// Refused (an earlier write is out past its limit), with nothing to save (no text, and for an append no screenshot
    /// either), or an edit with no hash: its line is raised (none for the hash), and the note stays (`Stay`). Sent, a
    /// dismissed draft holds the text (and an append's taken screenshot) before the level lets go of it
    /// (`keep_draft_at_logic`; this save takes it back once saved), the save goes to `on_late` with its number, and the
    /// setting picks the outcome (`Hide`, `BackToList`): the caller leaves and pops the level. When the drafts folder
    /// refuses that draft, the note stays with its text and the draft line until the save lands (`Stay`). An append
    /// carrying pictures runs on the copy thread instead (`service::run_save_on_copy_thread`: copying them may take
    /// long): it stays too, `attaching` until it lands; the caller says so.
    pub fn save(&self, n: &mut NoteLevel, text: &str, resolve: Resolve) -> SaveOutcome {
        let now = chrono::Local::now().fixed_offset();
        let pictures = self.pictures.borrow().clone();
        if n.mode == Mode::Append && !pictures.is_empty() {
            return self.save_attaching(n, text, pictures, now);
        }
        // Nothing to save is refused at once, as the save would refuse it: it never lets go of the note.
        let nothing = text.trim().is_empty() && (n.mode == Mode::Edit || !(self.shot.get() || self.claim.borrow().is_some()));
        if nothing && (n.mode == Mode::Append || n.base_hash.is_some()) {
            self.raise(&AppError::new(Op::SaveNote, crate::error::Cause::Empty));
            return SaveOutcome::Stay;
        }
        let (st, target, sent, ctx) = (self.st.clone(), n.target.clone(), text.to_string(), self.st.show_ctx.current());
        let (mut taken, mut claimed) = (None, false);
        let run = match n.mode {
            Mode::Append => {
                let claim = self.claim.borrow().clone();
                let shot = if self.shot.get() {
                    taken = self.st.shots.take_gen(std::time::Duration::ZERO);
                    SaveShot::Taken(taken.clone())
                } else if let Some(asked) = claim {
                    claimed = true;
                    SaveShot::Claimed(asked)
                } else {
                    SaveShot::None
                };
                // A screenshot it wrote is queued for OCR where it ran.
                service::send_save(&self.st, move || {
                    service::save_shot_in(&st, &sent, Some(&target), shot, &[], ctx.as_ref(), now).inspect(|s| crate::ocrjob::queue_saved(&st, s)).map(|s| {
                        let notice = crate::attach::failed_notice(&s.pictures_failed).unwrap_or_else(|| service::save_toast(&s.result));
                        Wrote::Done(Some(notice), s.result.note.id, s.rel)
                    })
                })
            }
            Mode::Edit => {
                let Some(h) = n.base_hash.clone() else { return SaveOutcome::Stay };
                // A screenshot that went in is queued for OCR where it ran, as an append's is.
                let (opened, shot_in) = (n.loaded.clone(), self.shot_in.get());
                service::send_save(&self.st, move || {
                    let saved = service::save_edit_merging(&st, &target, &h, opened.as_deref(), &sent, false, resolve, now, ctx.as_ref());
                    if let (true, Ok(service::EditSaved { rel: Some(rel), .. })) = (shot_in, &saved) {
                        crate::ocrjob::queue_note(&st, rel);
                    }
                    saved.map(|s| match (&s.result.note, &s.rel) {
                        (Some(note), Some(rel)) => Wrote::Done(service::edit_toast(&s.result), note.id.clone(), rel.clone()),
                        _ => Wrote::Conflict, // `EditKind::Conflict`: nothing was written
                    })
                })
            }
        };
        let late = match run {
            Ok(late) => late,
            Err(e) => {
                if let Some((s, gen)) = taken {
                    let _ = self.st.shots.put_back(s, gen);
                }
                self.raise(&e);
                return SaveOutcome::Stay;
            }
        };
        // The text is never only in the save: a dismissed draft holds it before the level lets go of it, with the
        // screenshot an append took, so that outlives a failure or a quit too.
        let (mode, hash) = match n.mode {
            Mode::Edit => (DraftMode::Edit, n.base_hash.as_deref()),
            Mode::Append => (DraftMode::Append, None),
        };
        let png = taken.as_ref().map(|(s, _)| &s.png[..]);
        let (kept, entry) = service::keep_draft_at_logic(&self.st, text, Some(&n.target), Some(mode), hash, png, now);
        let stays = !kept.safe();
        self.kept(&[(kept, text, DraftWrite::Current)]);
        if claimed {
            self.claim.borrow_mut().take(); // the save has it
        }
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let shot_kept = entry.is_some() && png.is_some();
        let out = NoteOut { seq, id: n.target.id.clone(), mode: n.mode, text: text.to_string(), pictures: Vec::new(), stays, kept: entry, shot_kept };
        self.outs.borrow_mut().push(out);
        *self.saved_id.borrow_mut() = Some(n.target.id.clone());
        let f = self.on_late.borrow().clone();
        f(NoteSent { seq, late, attaching: false });
        if stays {
            return SaveOutcome::Stay;
        }
        match self.st.settings.get().after_save_earlier {
            AfterSave::List => SaveOutcome::BackToList,
            _ => SaveOutcome::Hide,
        }
    }

    /// `save` of an append carrying `pictures` (compose's): on the copy thread, with the compose screenshot taken as it
    /// runs. Refused, its line is raised. Either way the note stays; sent, it is `attaching` until it lands.
    fn save_attaching(&self, n: &NoteLevel, text: &str, pictures: Vec<PictureSource>, now: chrono::DateTime<chrono::FixedOffset>) -> SaveOutcome {
        let (st, target, sent, shot, carried) = (self.st.clone(), n.target.clone(), text.to_string(), self.shot.get(), pictures.clone());
        // A screenshot it wrote is queued for OCR where it ran, so an append that finishes late queues it too.
        let job = move || {
            service::save_logic(&st, &sent, Some(&target), shot, &carried, now).inspect(|s| crate::ocrjob::queue_saved(&st, s)).map(|s| {
                let notice = crate::attach::failed_notice(&s.pictures_failed).unwrap_or_else(|| service::save_toast(&s.result));
                Wrote::Done(Some(notice), s.result.note.id, s.rel)
            })
        };
        let late = match service::run_save_on_copy_thread(&self.st, job) {
            Ok(late) => late,
            // The copy thread never runs it (the notes folder stalls).
            Err(e) => {
                self.raise(&e);
                return SaveOutcome::Stay;
            }
        };
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let out = NoteOut { seq, id: n.target.id.clone(), mode: n.mode, text: text.to_string(), pictures, stays: true, kept: None, shot_kept: false };
        self.outs.borrow_mut().push(out);
        let f = self.on_late.borrow().clone();
        f(NoteSent { seq, late, attaching: true });
        SaveOutcome::Stay
    }

    /// An append carrying pictures is out on the copy thread (`save`): its result goes to `late_saved`.
    pub fn attaching(&self) -> bool {
        self.outs.borrow().iter().any(|o| !o.pictures.is_empty())
    }

    /// The dismissed draft kept of what note save `seq` saves, while it is out, if one was (`save`).
    pub fn kept_of(&self, seq: u64) -> Option<ulid::Ulid> {
        self.outs.borrow().iter().find(|o| o.seq == seq).and_then(|o| o.kept)
    }

    /// Note save `seq` came back with `r`: it lands here, the note on top `on_top` (none while compose or a list is).
    /// Saved, what it wrote is indexed off the window's thread, and the draft kept of its text goes (none, or gone
    /// already when a restore took it meanwhile); one the drafts folder refused, waiting in memory, goes too
    /// (`service::forget_unsaved`). An append the note level stayed for (one carrying pictures, or one
    /// whose draft the drafts folder refused), still on top in append mode with the text it saved in the editor, has
    /// that text cleared, as an append that lets go leaves nothing to append again; text changed meanwhile stays. The
    /// pictures an append carried are in its note now: they leave the editor (pictures attached since stay), and go
    /// back to the caller to take out of compose too.
    ///
    /// Failed, the draft stays. An edit that met a change it couldn't merge with wrote nothing: when the note stayed for
    /// it and is still on top in edit mode, the conflict bar shows (what was typed since stays); otherwise the notice
    /// says so (`toast::EDIT_CONFLICT_HIDDEN`). What the landing says is the caller's to deliver (`NoteLanded`): its
    /// notice, which for a failure whose text a kept draft holds is `AppError::restore_notice` (for an append, with the
    /// screenshot it took: the one it hands back is a copy, `shot_kept`); else the error's own. Call under no borrow of
    /// the note view; the caller flushes.
    pub fn late_saved(&self, seq: u64, r: Result<Wrote, AppError>, on_top: Option<&mut NoteLevel>) -> NoteLanded {
        let at = self.outs.borrow().iter().position(|o| o.seq == seq);
        let Some(o) = at.map(|at| self.outs.borrow_mut().remove(at)) else {
            log::warn!("note save {seq} landed, but none such is out");
            return NoteLanded::default();
        };
        let mut landed = NoteLanded { let_go: !o.stays, attached: !o.pictures.is_empty(), kept: o.kept, shot_kept: o.shot_kept, ..NoteLanded::default() };
        let on_top = on_top.filter(|n| n.target.id == o.id && n.mode == o.mode);
        match r {
            Ok(Wrote::Done(notice, _, rel)) => {
                landed.notice = notice;
                self.index(rel);
                if let Some(id) = o.kept {
                    service::discard_draft_logic(&self.st, id);
                }
                // Kept nowhere as it went, its draft waits in memory: the note has the text now.
                if o.stays && o.pictures.is_empty() {
                    let mode = if o.mode == Mode::Edit { DraftMode::Edit } else { DraftMode::Append };
                    service::forget_unsaved(&self.st, &o.text, &o.id, mode);
                    self.queued.borrow_mut().push(Queued::Wrote);
                }
                if o.mode == Mode::Append {
                    crate::panel::compose::drop_saved(&mut self.pictures.borrow_mut(), &o.pictures);
                    if let Some(n) = on_top.filter(|_| o.stays) {
                        if self.editor_text() == o.text {
                            self.set_editor_text("");
                            self.on_edit(n, "");
                        } else if let Some(ui) = self.ui.upgrade() {
                            ui.set_can_save(stack::note_can_save(n, ui.get_text().trim().is_empty(), self.attached()));
                        }
                    }
                    landed.appended = o.pictures;
                }
            }
            // The note it stayed for, still on top: the bar shows (what was typed since stays in the editor).
            Ok(Wrote::Conflict) if o.stays && on_top.is_some() => {
                if let Some(n) = on_top {
                    n.conflict = true;
                    self.publish(Some(n));
                }
            }
            Ok(Wrote::Conflict) => landed.notice = Some(Notice::Blocked(crate::toast::EDIT_CONFLICT_HIDDEN.into())),
            Err(e) => {
                log::warn!("{e}");
                // The way back only while a kept draft holds what it saves: else the line the open panel shows.
                landed.notice = if o.kept.is_some() { Some(e.restore_notice()) } else { e.notice() };
            }
        }
        landed
    }

    /// Replaces the editor text (a change the user did not type); the caret goes to the end, as `setText` does. While a
    /// column shows the note, the column takes it (and leaves for a text without pictures).
    pub fn set_editor_text(&self, t: &str) {
        self.end_reading();
        if let Some(ui) = self.ui.upgrade() {
            if !(self.column.active() && self.column.set_body(&ui, t)) {
                ui.set_text(t.into());
                ui.invoke_set_selection(t.len() as i32, t.len() as i32);
            }
        }
        let f = self.text_set.borrow().clone();
        f();
    }

    /// What the editor shows for `n`, the one seam for entering, switching and restoring: an edit whose body has pictures
    /// shows as a column (the editor text mirrors it); anything else in the single editor.
    fn show(&self, n: &NoteLevel, text: &str) {
        self.end_reading();
        self.shows.set(self.shows.get() + 1);
        if let Some(ui) = self.ui.upgrade() {
            if n.mode == Mode::Edit && self.column.enter(&ui, text, std::path::Path::new(&n.target.rel_path)) {
                let f = self.text_set.borrow().clone();
                f();
                return;
            }
            self.column.leave(&ui);
        }
        self.set_editor_text(text);
    }

    /// Pictures attached while `n`, the note on top, is edited (a drop, a paste, a pick): copied into its `.assets`
    /// folder on the copy thread (`copier`), their lines go into the column when the copy lands, as one undo step
    /// (`pictures_copied`). Aimed `at` a line boundary of the column, or after the caret's line; with the single editor
    /// on show, after the caret's line. Nothing for an append (compose's chips take its pictures), a note that can't be
    /// edited, or no pictures.
    pub fn attach_pictures(&self, n: &NoteLevel, sources: Vec<PictureSource>, at: Landing) {
        if n.mode != Mode::Edit || !n.editable || n.base_hash.is_none() || sources.is_empty() {
            return;
        }
        let (shows, generation) = (self.shows.get(), self.column.generation());
        let at = if self.column.active() { at } else { Landing::AfterCaret };
        let rel = from_slash_path(&n.target.rel_path);
        let names: Vec<String> = sources.iter().map(PictureSource::name).collect();
        let shot = sources.iter().any(|s| matches!(s, PictureSource::Screenshot { .. }));
        let job = move |st: &AppState| -> Landed<NoteCtl> {
            let o = crate::attach::copy_pictures(st, &rel, &sources);
            Box::new(move |c: &NoteCtl| {
                if c.pictures_copied(shows, generation, at, rel, &names, o) && shot {
                    c.shot_in.set(true);
                }
            })
        };
        let copy = self.copier.borrow().clone();
        copy(Box::new(job));
    }

    /// The pictures `names` attached while the editor showed `shows` (`attach_pictures`) were copied into the note at
    /// `rel`, aimed `at` while the column was at `generation`: their lines go in at `at` when the column is as it was,
    /// else after the caret's line (`Landing::AfterCaret`: typing went on meanwhile, and is kept). The single editor
    /// first hands the note over to a column (`enter_whole`), the keyboard where its caret was (`sel-end`). Those that
    /// couldn't be copied raise their notice. Once the editor shows something else, or the note can't be edited any
    /// more, none attach: the copies are taken back (`attach::remove_copies`, on the copy thread), and the notice says
    /// the note was closed. True when lines went in. Never call under a nav borrow.
    fn pictures_copied(&self, shows: u64, generation: u64, at: Landing, rel: PathBuf, names: &[String], o: AttachOutcome) -> bool {
        let put_in = |ui: &PanelWindow| {
            if ui.get_read_only() {
                return false;
            }
            if !self.column.active() {
                self.end_reading();
                let caret = usize::try_from(ui.get_sel_end()).unwrap_or(0);
                self.column.enter_whole(ui, &ui.get_text(), &rel);
                self.column.put_at(ui, caret);
                let f = self.text_set.borrow().clone();
                f();
            }
            let at = if self.column.generation() == generation { at } else { Landing::AfterCaret };
            self.column.insert_lines(ui, at, &o.lines)
        };
        let attached = self.shows.get() == shows && (o.lines.is_empty() || self.ui.upgrade().is_some_and(|ui| put_in(&ui)));
        let went_in = attached && !o.lines.is_empty();
        let notice = if attached {
            crate::attach::failed_notice(&o.failed)
        } else {
            log::info!("{} pictures copied after their note left the editor, or stopped taking them: taken back", o.copies.len());
            if !o.copies.is_empty() {
                let copy = self.copier.borrow().clone();
                copy(Box::new(move |st: &AppState| -> Landed<NoteCtl> {
                    crate::attach::remove_copies(st, &o.copies);
                    Box::new(|_: &NoteCtl| {})
                }));
            }
            crate::attach::closed_notice(names)
        };
        if let Some(n) = notice {
            self.notify(n);
        }
        self.flush_notices();
        went_in
    }

    fn editor_text(&self) -> String {
        self.ui.upgrade().map(|u| u.get_text().to_string()).unwrap_or_default()
    }

    /// A note level was pushed: park the compose text, show `text` (a restored draft's; an append's is empty), publish.
    /// Nothing is read here: an edit's read landed before (`enter_read`). True: the note view shows the note.
    pub fn enter_with(&self, n: &mut NoteLevel, parked_compose: String, text: String) -> bool {
        self.cancel_autosave();
        *self.bufs.borrow_mut() = Bufs::default();
        *self.parked.borrow_mut() = parked_compose;
        self.set_aside.set(None); // a restore sets it after
        self.shot_in.set(false);
        self.show(n, &text);
        self.publish(Some(n));
        true
    }

    /// `enter_with` for an edit whose read landed (`NavCtl::open_note`, on the I/O worker: `service::read_note_logic`):
    /// `Read` fills the level as `take` does (its path, hash, body as opened and stamp) and the editor shows the body,
    /// read formatted (`start_reading`); `InCloud`, a file still in the cloud that wasn't read, leaves the level
    /// downloading (`downloading`), the editor empty until the file arrives (`fetched`). True: the note view shows the
    /// note.
    pub fn enter_read(&self, n: &mut NoteLevel, parked: String, read: NoteRead) -> bool {
        let (text, read) = match read {
            NoteRead::Read(o) => {
                n.fetch = None;
                take(n, &o);
                (o.body, true)
            }
            NoteRead::InCloud => {
                self.downloading(n);
                (String::new(), false)
            }
        };
        let entered = self.enter_with(n, parked, text);
        if read {
            self.start_reading(n);
        }
        entered
    }

    /// The body the editor was just given as the note's file has it (`enter_read`: an edit opened from the list or
    /// search) reads formatted, parsed once, whole: the reading view over the single editor, or over the column of a
    /// note with pictures (`ColumnCtl::reading`: its pictures at their places, as the column shows them), at the end of
    /// a long note or at its top (`note_opens_at`). Never for one that can't be edited (its body is the whole file), nor
    /// for one with no text to read. Each is a new view (`reading-opens`), so it opens there even when the note before
    /// it (a note link's) was read and scrolled.
    fn start_reading(&self, n: &NoteLevel) {
        if !n.editable {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let read = if self.column.active() { self.column.reading() } else { Reading::of(&ui.get_text()) };
        let Some(r) = read else { return };
        ui.set_reading_lines(self.reading_lines(&r));
        ui.set_reading_titled(r.titled);
        ui.set_reading_from_end(self.st.settings.get().note_opens_at == NoteOpensAt::End);
        ui.set_reading_opens(ui.get_reading_opens().wrapping_add(1));
        ui.set_note_reading(true);
        *self.reading.borrow_mut() = Some(r);
        // A press over a text elsewhere, taken by nothing, can't pass for one on this note's lines (`edit_at_click`).
        let _ = take_press_offset();
    }

    /// `r`'s lines as the reading view draws them: inline tags in the theme's ink, pictures as the column shows them.
    fn reading_lines(&self, r: &Reading) -> ModelRc<crate::BLine> {
        ModelRc::new(VecModel::from(lines(r, &self.ink.borrow(), &self.column.picture_lines())))
    }

    /// The column's pictures changed with its text the same (`ColumnCtl::set_on_pictures`): a note read as a column
    /// follows. A thumbnail that arrived shows (at the picture's own size, when it had a placeholder's); a picture that
    /// turned into its line of text (its file unreadable, or gone) has the note read again from the column, that line
    /// among its text.
    fn pictures_changed(&self) {
        use slint::Model;
        let Some(ui) = self.ui.upgrade() else { return };
        let pictures = self.column.picture_lines();
        let mut reading = self.reading.borrow_mut();
        let Some(r) = reading.as_mut() else { return };
        let at: Vec<usize> = r.picture_rows().collect();
        if at.len() == pictures.len() {
            let lines = ui.get_reading_lines();
            for (k, line) in at.into_iter().zip(pictures) {
                lines.set_row_data(k, line);
            }
        } else if let Some(again) = self.column.reading() {
            *r = again;
            ui.set_reading_lines(self.reading_lines(r));
            ui.set_reading_titled(r.titled);
        }
    }

    /// Reading ends, if it was on: the editor shows, its text and caret as they were. What was read, if anything.
    fn end_reading(&self) -> Option<Reading> {
        let r = self.reading.borrow_mut().take()?;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_note_reading(false);
            ui.set_reading_lines(ModelRc::default());
        }
        Some(r)
    }

    /// A key that edits while reading (`reading-key`): reading ends with the caret at the note's end, where typing went
    /// as it opened, the keyboard in the editor (a column's last run). The key goes on to act there.
    pub fn edit_at_end(&self) {
        let Some(r) = self.end_reading() else { return };
        self.put_caret(r.body_len);
    }

    /// Files from Finder came over the panel (`FileDrops`): reading ends, the editor or the column showing with its
    /// caret where it was, so the drop line they follow is on the note as it shows, and they land where it showed.
    pub fn files_over(&self) {
        self.end_reading();
    }

    /// A press in the reading view no link took (`reading-line-clicked`, as the button goes down), or a click on a
    /// picture: on line `row`, or below the last line (-1). Its line's text, if it was over one, has just recorded where
    /// (`take_press_offset`): reading ends with the caret on the character pressed (`caret_for`), the keyboard in the
    /// editor (a column's run that holds it: `put_caret`).
    pub fn edit_at_click(&self, row: i32) {
        let press = take_press_offset();
        let Some(r) = self.end_reading() else { return };
        let press = press.as_ref().map(|p| (p.text.as_str(), p.offset));
        self.put_caret(caret_for(&r.rows, usize::try_from(row).ok(), press, r.body_len));
    }

    /// A link in the note being read, at `rel` from the root (`reading-link-clicked`): what it does
    /// (`reading::link_to`, the editor holding the note's body, its link to a note resolved by `resolve`); `None` when
    /// nothing reads. Reading goes on. The press on it recorded where it landed, as a press on any text does: that
    /// record goes, so a press beside its line later (which records nothing) can't pass for one on the link
    /// (`edit_at_click`).
    pub(crate) fn link_clicked(&self, rel: &Path, link: &str, resolve: impl FnOnce(&RawLink) -> Option<notrino_core::links::Resolved>) -> Option<LinkTo> {
        let _ = take_press_offset();
        self.reading.borrow().as_ref()?;
        link_to(rel, &self.editor_text(), link, resolve)
    }

    /// The editor's caret at byte `at` of its text, nothing selected: while a column shows the note, the keyboard in
    /// the run that holds that byte (`ColumnCtl::put_at`: in a picture's line, the start of the run after it; none asked
    /// for when it is there already, as where the column opened it, so the key that ended reading types there and the
    /// caret stays after it).
    fn put_caret(&self, at: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !self.column.put_at(&ui, at) {
            let at = i32::try_from(at).unwrap_or(i32::MAX);
            ui.invoke_set_selection(at, at);
        }
    }

    /// The colors a reading note's inline tags wear, from the panel's theme (`Ctl::put_ink`): new ones recolor the note
    /// being read at once.
    pub(crate) fn set_ink(&self, ink: Ink) {
        if *self.ink.borrow() == ink {
            return;
        }
        *self.ink.borrow_mut() = ink;
        if let (Some(r), Some(ui)) = (self.reading.borrow().as_ref(), self.ui.upgrade()) {
            ui.set_reading_lines(self.reading_lines(r));
        }
    }

    /// The colors `set_ink` gave (a test's view of them).
    #[cfg(test)]
    pub(crate) fn ink(&self) -> Ink {
        self.ink.borrow().clone()
    }

    /// Reads the note's body and hash into the level, here on the window's thread (Append→Edit, the fill after a
    /// download, Resolve…'s landing: once per action, and rare; an open's read is on the I/O worker: `enter_read`). A
    /// moved note is followed. A file still in the cloud is never read here: the level is downloading (`downloading`),
    /// and the text is empty until it arrives (`fetched`).
    fn load(&self, n: &mut NoteLevel) -> Result<String, AppError> {
        if self.st.store.is_stand_in(&self.st.store.root().join(from_slash_path(&n.target.rel_path))) {
            self.downloading(n);
            return Ok(String::new());
        }
        n.fetch = None;
        let o = service::open_note_by_id_logic(&self.st, &n.target.rel_path, Some(&n.target.id))?;
        take(n, &o);
        Ok(o.body)
    }

    /// The file of `n` is still in the cloud: the level forgets what it read before (no hash, nothing loaded, so nothing
    /// saves over it) and is downloading (`Fetch::Downloading`), and the fetch worker is asked for the file
    /// (`Why::Open`).
    fn downloading(&self, n: &mut NoteLevel) {
        n.fetch = Some(Fetch::Downloading);
        (n.base_hash, n.loaded, n.stamp) = (None, None, None);
        if let Some(f) = self.st.fetch_jobs.get() {
            f.want(from_slash_path(&n.target.rel_path), Why::Open);
        }
    }

    /// The fetch worker is done with `f.rel`. When that is the file `n` waits for (`Fetch`), an edit shows the note as
    /// it opens (`load`, `show`), or says it couldn't download (`Fetch::Failed`, with Try Again). A file that arrived
    /// but still reads as in the cloud counts as one that didn't: it isn't asked for over and over. An append only
    /// stops waiting (switching to edit loads the note). A line raised is queued: the caller flushes.
    pub fn fetched(&self, n: &mut NoteLevel, f: &Fetched) {
        if n.fetch.is_none() || from_slash_path(&n.target.rel_path) != f.rel {
            return;
        }
        if !f.ok || self.st.store.is_stand_in(&self.st.store.root().join(&f.rel)) {
            n.fetch = Some(Fetch::Failed);
        } else if n.mode == Mode::Edit {
            self.fill(n);
        } else {
            n.fetch = None;
        }
        self.publish(Some(n));
    }

    /// Try Again on `n`, an edit whose note couldn't download (`Fetch::Failed`): it's asked for again as it opens
    /// (`load`). Still in the cloud, it's downloading again; here by now, it shows.
    pub fn try_again(&self, n: &mut NoteLevel) {
        if n.mode != Mode::Edit || n.fetch != Some(Fetch::Failed) {
            return;
        }
        self.fill(n);
        self.publish(Some(n));
    }

    /// The editor shows `n` as it opens (`load`, `show`); a note that can't be read raises its line.
    fn fill(&self, n: &mut NoteLevel) {
        match self.load(n) {
            Ok(body) => self.show(n, &body),
            Err(e) => self.raise(&e),
        }
    }

    /// The note of `n` as its file is now, read as `load` reads it (synchronous: P6). `None`, and nothing read, while
    /// the file is a stand-in still in the cloud; also when it can't be read, or can't be edited any more: the note is
    /// left as it is, and a save says why. What it reads decides a write (the merged text `check_disk` autosaves), so a
    /// moved note is followed through the index's writer (`service::open_note_for_write`).
    fn read_disk(&self, n: &NoteLevel) -> Option<OpenNoteDto> {
        if self.st.store.is_stand_in(&self.st.store.root().join(from_slash_path(&n.target.rel_path))) {
            return None;
        }
        match service::open_note_for_write(&self.st, &n.target.rel_path, Some(&n.target.id)) {
            Ok(o) if o.editable => Some(o),
            Ok(_) => {
                log::info!("an open note's file can't be edited any more: left as it is");
                None
            }
            Err(e) => {
                log::info!("an open note's file couldn't be read to follow it: {e}");
                None
            }
        }
    }

    /// The notes folder changed (`NavCtl::notes_changed`) while `n`, an edit with a hash and no conflict, is on top. Its
    /// file is stat'ed: still at the stamp it was read at, nothing happens. Otherwise it is read again (`read_disk`) and
    /// followed from the body the editor opened with (`follow::follow`):
    /// - `Same`: only the hash and the stamp move to the file's.
    /// - `Reload`: the editor shows the file's body, which is the one it opened with now, on the same line
    ///   (`show_in_place`).
    /// - `Merged`: the same, but the editor shows the merged text, which goes to the edit draft (`on_edit`). Nothing is
    ///   saved: that stays the user's to do.
    /// - `Conflict`: the bar shows.
    ///
    /// A file gone or moved is left for the save to find.
    pub fn check_disk(&self, n: &mut NoteLevel) {
        let abs = self.st.store.root().join(from_slash_path(&n.target.rel_path));
        let Ok(meta) = std::fs::metadata(&abs) else { return };
        let stamp = FileMeta::of(&meta).ok().map(|m| m.stamp());
        if stamp.is_some() && stamp == n.stamp {
            return;
        }
        let Some(opened) = n.loaded.clone() else { return };
        let Some(o) = self.read_disk(n) else { return };
        match follow(&opened, &self.editor_text(), &o.body) {
            DiskChange::Same => take(n, &o),
            DiskChange::Reload(t) => {
                take(n, &o);
                self.show_in_place(n, &t);
            }
            DiskChange::Merged(t) => {
                take(n, &o);
                self.show_in_place(n, &t);
                self.on_edit(n, &t);
            }
            DiskChange::Conflict => n.conflict = true,
        }
        self.publish(Some(n));
    }

    /// Resolve… on the conflict bar of `n`, an edit: the editor's text is sent to be written as a held copy beside the
    /// note (`service::hold_logic`, on the I/O worker, sent as a save is; it pokes the sync worker, whose next run
    /// makes the copy a choice), and nothing waits for it: the caller lands it (`Ctl::resolve_landed`, then
    /// `resolved`). Until it lands the text sent is kept (`resolving`). `None` when nothing was sent: no conflict
    /// shows, a hold is out already, or the send was refused (an earlier write is stalled), whose line is raised.
    pub fn resolve(&self, n: &NoteLevel) -> Option<Sent<PathBuf>> {
        if n.mode != Mode::Edit || !n.conflict || self.resolving.borrow().is_some() {
            return None;
        }
        let (st, rel, text) = (self.st.clone(), from_slash_path(&n.target.rel_path), self.editor_text());
        let held = text.clone();
        match service::send_save_as(&self.st, Op::Settle, move || service::hold_logic(&st, &rel, &held, chrono::Local::now().fixed_offset())) {
            Ok(sent) => {
                *self.resolving.borrow_mut() = Some(text);
                Some(sent)
            }
            Err(e) => {
                self.raise(&e);
                None
            }
        }
    }

    /// Resolve…'s hold landed, whatever its outcome: it is out no more (another Resolve… may go). The text it was sent
    /// with.
    pub fn resolve_landed(&self) -> Option<String> {
        self.resolving.borrow_mut().take()
    }

    /// Resolve…'s hold of `n`, sent with the editor's text `sent`, landed, held: its text is in the held copy now, so
    /// the note shows as its file is now (`load`, `show_in_place`), the bar gone. Nothing unless `n` is an edit with
    /// its conflict still up, and nothing either when the editor's text isn't `sent` any more: what was typed since is
    /// in no copy, so the editor and the bar stay, and the autosave keeps it.
    pub fn resolved(&self, n: &mut NoteLevel, sent: &str) {
        if n.mode != Mode::Edit || !n.conflict || self.editor_text() != sent {
            return;
        }
        // The autosave of its text has nothing left to keep.
        self.cancel_autosave();
        n.conflict = false;
        match self.load(n) {
            Ok(body) => self.show_in_place(n, &body),
            Err(e) => self.raise(&e),
        }
        self.publish(Some(n));
    }

    /// Shows `text`, which the user didn't type, in place of the text the editor shows for `n`, the same note, in edit
    /// mode: as a column when it has pictures (as `show`), the caret on the line it was on and at its place in it
    /// (`follow::same_line`), so the view stays where it was. It is still the same note on show: a picture copy on its
    /// way still lands (`shows` stays).
    fn show_in_place(&self, n: &NoteLevel, text: &str) {
        self.end_reading();
        if let Some(ui) = self.ui.upgrade() {
            let (old, caret) = if self.column.active() {
                (self.column.joined(), self.column.caret_at(&ui))
            } else {
                (ui.get_text().to_string(), usize::try_from(ui.get_sel_end()).ok())
            };
            let at = same_line(&old, caret.unwrap_or(old.len()), text);
            if self.column.enter(&ui, text, Path::new(&n.target.rel_path)) {
                self.column.put_at(&ui, at);
            } else {
                self.column.leave(&ui);
                ui.set_text(text.into());
                let at = i32::try_from(at).unwrap_or(i32::MAX);
                ui.invoke_set_selection(at, at);
            }
        }
        let f = self.text_set.borrow().clone();
        f();
    }

    /// The mode just flipped (`Nav::switch_mode`, so `n.mode` is the new one): keep what was on screen, show the
    /// other buffer, or the body for a first visit to edit.
    pub fn switch(&self, n: &mut NoteLevel) {
        self.cancel_autosave();
        let (old, cur) = (if n.mode == Mode::Edit { Mode::Append } else { Mode::Edit }, self.editor_text());
        // An edit body that never arrived is not text worth keeping.
        if old == Mode::Append || n.base_hash.is_some() {
            let mut b = self.bufs.borrow_mut();
            match old {
                Mode::Edit => b.edit = Some(cur),
                Mode::Append => b.append = Some(cur),
            }
        }
        let kept = {
            let b = self.bufs.borrow();
            match n.mode {
                Mode::Edit => b.edit.clone(),
                Mode::Append => b.append.clone(),
            }
        };
        let text = match (kept, n.mode) {
            (Some(t), _) => t,
            (None, Mode::Append) => String::new(),
            (None, Mode::Edit) => match n.loaded.clone() {
                Some(b) => b,
                None => self.load(n).unwrap_or_else(|e| {
                    self.raise(&e);
                    String::new()
                }),
            },
        };
        self.show(n, &text);
        self.publish(Some(n));
    }

    /// Typing in a note: the draft autosave follows 300 ms after the last edit. An edit no key ended reading for (an
    /// input method's text) ends it here: the editor shows the text it holds now.
    pub fn on_edit(&self, n: &NoteLevel, text: &str) {
        self.end_reading();
        match autosave_args(n, text) {
            Some(a) => {
                *self.pending.borrow_mut() = Some(a);
                let me = self.me.clone();
                self.timer.start(slint::TimerMode::SingleShot, AUTOSAVE_DELAY, move || {
                    if let Some(c) = me.upgrade() {
                        c.flush_autosave();
                    }
                });
            }
            None => self.cancel_autosave(),
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_can_save(stack::note_can_save(n, text.trim().is_empty(), self.attached()));
        }
    }

    /// Hands the pending autosave to the draft writer (`service::hand_draft_logic`), which writes it off the window's
    /// thread and reports where it landed through the panel (`Ctl::draft_written`). An inline writer (test rigs) has
    /// written it already: what that raised is delivered now (`kept`). Runs from its timer, never under a nav borrow.
    pub fn flush_autosave(&self) {
        self.timer.stop();
        let p = self.pending.borrow_mut().take();
        if let Some(p) = p {
            if let Some(k) = service::hand_draft_logic(&self.st, &p.text, p.target.as_ref(), Some(p.mode), p.base_hash.as_deref()) {
                self.kept(&[(k, &p.text, DraftWrite::Current)]);
                self.flush_notices();
            }
        }
    }

    /// Before a hide: writes the editor text as the note's current draft now, as its autosave would (due or not: the
    /// drafts folder may have refused the last one), and queues where it landed (`kept`); the caller flushes. When the
    /// note has nothing of its own to write (an unchanged edit, a blank append, a note that can't be edited), the parked
    /// compose text is written as the current draft instead, as `leave` will: the hide must not leave it only in
    /// memory. True when what was written is on disk, or there is nothing to keep. Never leaves the note: the hide
    /// does, after.
    pub fn release(&self, n: &NoteLevel) -> bool {
        self.cancel_autosave();
        let (k, text) = match autosave_args(n, &self.editor_text()) {
            Some(a) => (service::draft_autosave_logic(&self.st, &a.text, a.target.as_ref(), Some(a.mode), a.base_hash.as_deref()), a.text),
            None => {
                let parked = self.parked.borrow().clone();
                if parked.trim().is_empty() {
                    return true;
                }
                (service::draft_autosave_logic(&self.st, &parked, None, None, None), parked)
            }
        };
        let kept = k.safe() || text.trim().is_empty();
        self.kept(&[(k, &text, DraftWrite::Current)]);
        kept
    }

    fn cancel_autosave(&self) {
        self.timer.stop();
        *self.pending.borrow_mut() = None;
    }

    /// Leaves the note: the editor text goes into its mode's buffer, `leave_drafts` writes the drafts (the one
    /// writer of note drafts; `saved` is the mode whose text was just written), the compose text becomes the
    /// current draft again. When the drafts folder took that, the entry a restore set it aside as (`set_aside`) goes;
    /// otherwise it stays (a duplicate at worst). Where they landed is queued (`kept`); the caller
    /// flushes. `closing`: the compose text is leaving the screen too (a save that hides the panel keeps it as a
    /// dismissed draft), so its current draft's write is reported as a keep's: one kept nowhere raises no panel line.
    /// Returns the compose text to put back in the editor: the column is off by then.
    pub fn leave(&self, n: &NoteLevel, saved: Option<Mode>, closing: bool) -> String {
        self.leave_keeping(n, saved, closing, true)
    }

    /// Leaves a note on its way to the Trash: as `leave(n, None, false)`, but its buffers (both modes' typing) are
    /// dropped, not kept as drafts. The compose text still takes back the current draft, so the typing the note's
    /// autosave put there goes too. Returns the compose text to put back in the editor.
    pub fn leave_discarding(&self, n: &NoteLevel) -> String {
        self.leave_keeping(n, None, false, false)
    }

    /// `leave`'s body; `keep_drafts` false writes no drafts for the note's buffers (`leave_discarding`).
    fn leave_keeping(&self, n: &NoteLevel, saved: Option<Mode>, closing: bool, keep_drafts: bool) -> String {
        self.end_reading();
        self.cancel_autosave();
        self.shows.set(self.shows.get() + 1);
        let cur = self.editor_text();
        if let Some(ui) = self.ui.upgrade() {
            self.column.leave(&ui);
        }
        let bufs = {
            let mut b = self.bufs.borrow_mut();
            match n.mode {
                Mode::Edit => b.edit = Some(cur),
                Mode::Append => b.append = Some(cur),
            }
            std::mem::take(&mut *b)
        };
        let now = chrono::Local::now().fixed_offset();
        let parked = std::mem::take(&mut *self.parked.borrow_mut());
        let set_aside = self.set_aside.take();
        // The note's autosave owned the current draft; the compose text takes it back (blank clears it), and once it is
        // on disk, the entry a restore set it aside as goes.
        let current = || {
            let k = service::draft_autosave_logic(&self.st, &parked, None, None, None);
            if let (Kept::Folder, Some(id)) = (&k, set_aside) {
                service::discard_draft_logic(&self.st, id);
            }
            k
        };
        // Text goes before the note's keeps: its set-aside entry leaves the list first, so a full history never prunes
        // another draft to make room for one about to go. A blank one (a clear) goes after them: while a keep that
        // failed waits in memory, the note's current draft (maybe its only copy on disk) is never cleared.
        let first = (!parked.trim().is_empty()).then(&current);
        let drafts = if keep_drafts { leave_drafts(n, &bufs, saved) } else { Vec::new() };
        let mut kept: Vec<(Kept, &str, DraftWrite)> = drafts
            .iter()
            .map(|d| (service::keep_draft_logic(&self.st, &d.text, d.target.as_ref(), Some(d.mode), d.base_hash.as_deref(), now), d.text.as_str(), DraftWrite::Keep))
            .collect();
        let current = first.unwrap_or_else(current);
        kept.push((current, &parked, if closing { DraftWrite::Keep } else { DraftWrite::Current }));
        self.kept(&kept);
        self.publish(None);
        parked
    }

    /// Whether a copy of `n` waits for the user's choice (the bar `Changed on two devices`). An in-memory read.
    pub fn publish_two_devices(&self, ui: &PanelWindow, n: Option<&NoteLevel>) {
        let held = n.is_some_and(|n| self.st.syncer.has_choice(&from_slash_path(&n.target.rel_path)));
        ui.set_note_two_devices(held);
    }

    /// Pushes the `note-*` properties for `n`, or the compose defaults for `None` (the trash button then is the panel's:
    /// `Ctl::render`).
    pub fn publish(&self, n: Option<&NoteLevel>) {
        let Some(ui) = self.ui.upgrade() else { return };
        match n {
            Some(n) => {
                ui.set_note_mode(if n.mode == Mode::Edit { 0 } else { 1 });
                ui.set_note_title(if n.title.is_empty() { "(empty)".into() } else { n.title.as_str().into() });
                ui.set_note_time(n.created.as_deref().and_then(hhmm).unwrap_or_default().into());
                ui.set_note_editable(n.editable);
                ui.set_note_conflict(n.conflict);
                let fetch = n.fetch.filter(|_| n.mode == Mode::Edit);
                ui.set_note_status(match fetch {
                    Some(Fetch::Downloading) => DOWNLOADING.into(),
                    Some(Fetch::Failed) => CANT_DOWNLOAD.into(),
                    None => "".into(),
                });
                ui.set_note_retry(fetch == Some(Fetch::Failed));
                // The footer's trash button: for a note open in edit mode, on once its text is here.
                ui.set_trash_visible(n.mode == Mode::Edit);
                ui.set_trash_enabled(n.mode == Mode::Edit && n.fetch.is_none());
                self.publish_two_devices(&ui, Some(n));
                ui.set_read_only(n.mode == Mode::Edit && (!n.editable || n.base_hash.is_none()));
                ui.set_save_label(if n.mode == Mode::Edit { SaveButton::Edit } else { SaveButton::Append }.label().into());
                ui.set_can_save(stack::note_can_save(n, ui.get_text().trim().is_empty(), self.attached()));
            }
            None => {
                ui.set_note_mode(0);
                ui.set_note_title("".into());
                ui.set_note_time("".into());
                ui.set_note_editable(true);
                ui.set_note_conflict(false);
                ui.set_note_status("".into());
                ui.set_note_retry(false);
                // The trash button with no note on top is `Ctl::render`'s: a reopened draft's Discard, or none.
                self.publish_two_devices(&ui, None);
                ui.set_read_only(false);
                ui.set_save_label(SaveButton::New.label().into());
            }
        }
    }
}

/// `n` is the note `o` read: its path (a moved note was followed), whether it can be edited, its hash, its body as
/// opened and its file's stamp.
fn take(n: &mut NoteLevel, o: &OpenNoteDto) {
    n.target.rel_path = o.note.rel_path.clone();
    n.editable = o.editable;
    n.base_hash = o.editable.then(|| o.base_hash.clone());
    n.loaded = Some(o.body.clone());
    n.stamp = Some(o.stamp);
}

#[cfg(test)]
pub(crate) mod tests;

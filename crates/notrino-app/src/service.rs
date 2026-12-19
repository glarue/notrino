//! Service logic over notrino-core (no UI framework types). DTOs are camelCase, ULIDs are strings, dates RFC 3339.
//! Errors are typed: every `*_logic` returns an [`AppError`] (a capture, its [`CaptureError`]).
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Local, SecondsFormat};
use notrino_core::drafts::{Draft, DraftMode, Drafts, Restored};
use notrino_core::fsutil::is_note_file;
use notrino_core::index::{AppCount, IndexError, NoteSummary, SearchContext, SearchHit, TagCount};
use notrino_core::note::{parse_note_lenient, AppContext, NoteRef, ParsedNote, PictureKinds};
use notrino_core::pages::PageUri;
use notrino_core::reconcile::{place_read, read_ocr, same_stamps};
use notrino_core::store::{NewAttachment, PictureSource, StoreError};
use crate::capture::PendingShot;
use crate::error::{AppError, Cause, Notice, Op};
use crate::health::Area;
use crate::io_worker::{Arrived, Busy, Late, Promise};
use crate::platform::CaptureError;

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::appstate::{AppState, LastSave};

/// The most notes one `recent_logic` or `search_logic` call returns.
pub const MAX_LIMIT: u32 = 1000;

fn rfc(dt: &DateTime<FixedOffset>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// `p` as a slash path.
pub(crate) fn path_str(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// The notes with a copy waiting for the user's choice, as the rel-path strings the panel's rows hold. An in-memory
/// read of the sync engine.
pub fn conflicted_rels(st: &AppState) -> std::collections::HashSet<String> {
    st.syncer.conflicted_notes().iter().map(|p| path_str(p)).collect()
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NoteRefDto {
    pub id: String,
    pub rel_path: String,
}

impl From<&NoteRef> for NoteRefDto {
    fn from(r: &NoteRef) -> Self {
        NoteRefDto { id: r.id.to_string(), rel_path: path_str(&r.rel_path) }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteSummaryDto {
    pub id: String,
    pub rel_path: String,
    pub created: String,
    pub first_line: String,
    /// `first_line` with its inline Markdown kept.
    pub first_line_md: String,
    pub tags: Vec<String>,
    pub has_attachments: bool,
    /// Which kinds of picture the note has.
    #[serde(skip)]
    pub picture_kinds: PictureKinds,
    /// Listed under its path's id: its front matter claims an id that a file with a shorter path holds.
    pub copy: bool,
    /// Listed from a stand-in's name and dates: its text is still in the cloud (`NoteSummary::downloading`).
    pub downloading: bool,
}

impl From<&NoteSummary> for NoteSummaryDto {
    fn from(n: &NoteSummary) -> Self {
        NoteSummaryDto {
            id: n.id.to_string(),
            rel_path: path_str(&n.rel_path),
            created: rfc(&n.created),
            first_line: n.first_line.clone(),
            first_line_md: n.first_line_md.clone(),
            tags: n.tags.clone(),
            has_attachments: n.has_attachments,
            picture_kinds: n.picture_kinds,
            copy: n.copy,
            downloading: n.downloading,
        }
    }
}

impl From<&ParsedNote> for NoteSummaryDto {
    fn from(n: &ParsedNote) -> Self {
        let mut tags: Vec<_> = n.tags.iter().collect();
        tags.sort_by(|a, b| a.key.cmp(&b.key));
        NoteSummaryDto {
            id: n.id.to_string(),
            rel_path: path_str(&n.rel_path),
            created: rfc(&n.created),
            first_line: n.first_line.clone(),
            first_line_md: n.first_line_md.clone(),
            tags: tags.into_iter().map(|t| t.display.clone()).collect(),
            has_attachments: !n.attachments.is_empty(),
            picture_kinds: n.picture_kinds,
            copy: false,
            downloading: n.downloading,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchHitDto {
    pub note: NoteSummaryDto,
    /// Matches wrapped in \u{2} ... \u{3}.
    pub snippet: String,
    pub in_ocr: bool,
    /// The note's tags (as displayed) that a `#` filter of the query matched, in the note's order.
    pub tag_hits: Vec<String>,
}

impl From<&SearchHit> for SearchHitDto {
    fn from(h: &SearchHit) -> Self {
        SearchHitDto { note: (&h.note).into(), snippet: h.snippet.clone(), in_ocr: h.in_ocr, tag_hits: h.tag_hits.clone() }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct NoteDto {
    pub id: String,
    pub rel_path: String,
    pub created: String,
    pub tags: Vec<String>,
    pub body: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DraftDto {
    pub id: String,
    pub text: String,
    pub target: Option<NoteRefDto>,
    pub dismissed_at: String,
    pub mode: notrino_core::drafts::DraftMode,
    pub base_hash: Option<String>,
    pub has_screenshot: bool,
    /// It has pictures of its own (`Draft::pictures`).
    pub has_pictures: bool,
    /// Only set by `take_draft`.
    pub screenshot: Option<ShotDto>,
    /// Only set by `take_draft`: its pictures, in order, pasted ones with their bytes.
    #[serde(skip)]
    pub pictures: Vec<PictureSource>,
    /// Only set by `take_draft`: the dismissed draft the restore made of the current draft it replaced, if any.
    pub set_aside: Option<String>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ShotDto {
    pub thumb: String,
    pub captured: String,
}

impl From<&PendingShot> for ShotDto {
    fn from(s: &PendingShot) -> Self {
        ShotDto { thumb: s.thumb.clone(), captured: rfc(&s.captured) }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SettingsDto {
    pub screenshot_default: bool,
    pub ocr_enabled: bool,
    pub after_save_earlier: notrino_core::AfterSave,
    pub panel_position: notrino_core::PanelPosition,
}

impl From<&Draft> for DraftDto {
    fn from(d: &Draft) -> Self {
        DraftDto {
            id: d.id.to_string(),
            text: d.text.clone(),
            target: d.target.as_ref().map(Into::into),
            mode: d.mode,
            base_hash: d.base_hash.clone(),
            dismissed_at: rfc(&d.dismissed_at),
            has_screenshot: d.has_screenshot,
            has_pictures: !d.pictures.is_empty(),
            screenshot: None,
            pictures: Vec::new(),
            set_aside: None,
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TagCountDto {
    pub display: String,
    pub key: String,
    pub count: u32,
}

impl From<&TagCount> for TagCountDto {
    fn from(t: &TagCount) -> Self {
        TagCountDto { display: t.display.clone(), key: t.key.clone(), count: t.count }
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SaveKind {
    Created,
    Appended,
    FallbackCreated,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SaveResultDto {
    pub kind: SaveKind,
    pub note: NoteSummaryDto,
    /// A screenshot was requested but none was available; the text saved without it.
    pub screenshot_dropped: bool,
}

/// Pagination cursor for `recent`: the last row of the previous page.
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CursorDto {
    pub created: String,
    pub id: String,
}

fn parse_id(s: &str) -> Result<Ulid, String> {
    Ulid::from_string(s.trim()).map_err(|_| format!("bad id: {s}"))
}

pub(crate) fn to_note_ref(t: &NoteRefDto) -> Option<NoteRef> {
    Some(NoteRef { id: Ulid::from_string(t.id.trim()).ok()?, rel_path: PathBuf::from(&t.rel_path) })
}

/// A relative `.md` path with only normal components (no `..`, no absolute paths).
fn safe_rel(rel: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(rel);
    let ok = !p.as_os_str().is_empty()
        && p.components().all(|c| matches!(c, Component::Normal(_)))
        && is_note_file(&p);
    if ok { Ok(p) } else { Err(format!("invalid note path: {rel}")) }
}

fn clamp(limit: u32) -> usize {
    limit.min(MAX_LIMIT) as usize
}

/// The id the target's file claims, when the index lists the target as a copy of it (`Index::copy_of`).
/// Asked only after a save was refused for the id, so a save never waits for the index otherwise.
pub(crate) fn copy_of(st: &AppState, target: &NoteRef) -> Option<Ulid> {
    st.with_index(|ix| ix.copy_of(target.id, &target.rel_path)).ok().flatten()
}

fn save_kind(st: &AppState, text: &str, shots: &[NewAttachment], target: Option<&NoteRefDto>, ctx: Option<&AppContext>, now: DateTime<FixedOffset>) -> Result<(SaveKind, NoteRef), StoreError> {
    let create = |kind| st.store.create(text, shots, ctx, now).map(|r| (kind, r));
    let Some(target) = target.and_then(to_note_ref) else {
        return create(if target.is_some() { SaveKind::FallbackCreated } else { SaveKind::Created });
    };
    let retry = |e: StoreError| -> Result<(SaveKind, NoteRef), StoreError> {
        match e {
            StoreError::TargetMissing => {
                // Moved/renamed outside the app: the index may know where it went.
                let moved = st.with_index(|ix| ix.path_for_id(target.id)).ok().flatten();
                match moved.filter(|p| *p != target.rel_path) {
                    Some(p) => match st.store.append(&NoteRef { id: target.id, rel_path: p }, text, shots, now) {
                        Ok(r) => Ok((SaveKind::Appended, r)),
                        Err(e @ StoreError::Io(_)) => Err(e),
                        Err(_) => create(SaveKind::FallbackCreated),
                    },
                    None => create(SaveKind::FallbackCreated),
                }
            }
            // A copy (it claims the id another file holds) is listed under its path's id.
            StoreError::IdMismatch => match copy_of(st, &target) {
                Some(of) => match st.store.append_to_copy(&target, of, text, shots, now) {
                    Ok(r) => Ok((SaveKind::Appended, r)),
                    Err(e @ StoreError::Io(_)) => Err(e),
                    Err(_) => create(SaveKind::FallbackCreated),
                },
                None => create(SaveKind::FallbackCreated),
            },
            StoreError::BadFrontMatter | StoreError::InvalidPath => create(SaveKind::FallbackCreated),
            StoreError::EmptyNote | StoreError::Conflict | StoreError::InCloud | StoreError::Io(_) => Err(e),
        }
    };
    match st.store.append(&target, text, shots, now) {
        Ok(r) => Ok((SaveKind::Appended, r)),
        Err(e) => retry(e),
    }
}

const DUPLICATE_WINDOW: Duration = Duration::from_secs(1);
/// How long a save waits for a screenshot still being captured.
const SHOT_WAIT: Duration = Duration::from_millis(1500);

/// Result of `save_logic`; `duplicate` means an identical save just completed and was returned as-is.
#[derive(Debug)]
pub struct Saved {
    pub result: SaveResultDto,
    pub duplicate: bool,
    /// Path to (re)index once the panel is out of the way.
    pub rel: PathBuf,
    /// A screenshot was written into the note: it waits for OCR (`ocrjob::queue_saved`).
    pub shot: bool,
    /// The pictures left out because by the save their file was gone or couldn't be read, each by its name and the kind
    /// of error looking it up or opening it gave (`attach::failed_notice`).
    pub pictures_failed: Vec<(String, std::io::ErrorKind)>,
}

/// Sends the save `job`, which carries pictures, to the copy thread (`AppState::copies`), and waits for none of it:
/// copying them may take long (a large RAW, a file on a share or not yet downloaded from iCloud), and the window never
/// freezes for it. Its result lands through the `Sent` once it ran (a panic as an error), as a save sent to the I/O
/// worker does (`send_save`). It never counts toward the worker's `stalled()`. While an earlier write is out past its
/// limit on the I/O worker, it never starts, as `send_save`'s doesn't: it is `Err`, the stalled error.
pub fn run_save_on_copy_thread<T: Send + 'static>(st: &AppState, job: impl FnOnce() -> Result<T, AppError> + Send + 'static) -> Result<Sent<T>, AppError> {
    Ok(copy_run(st, Op::SaveNote)?.run(job))
}

/// The copy thread, for the write `op` names (a tag renamed in every note, `Op::RenameTag`: however long it takes, the
/// window never waits and other saves aren't held up), as `run_save_on_copy_thread` sends a save there: `Err`, `op`'s
/// stalled error, while an earlier write is out past its limit on the I/O worker. One that panics is `op`'s error.
pub fn copy_run(st: &AppState, op: Op) -> Result<CopyRun<'_>, AppError> {
    if st.io.stalled() {
        return Err(stalled(op, st.store.root(), None));
    }
    Ok(CopyRun { st, op })
}

/// A write let onto the copy thread (`copy_run`), to send with `run` or `run_then`.
#[must_use = "nothing runs until it's sent with `run` or `run_then`"]
pub struct CopyRun<'a> {
    st: &'a AppState,
    op: Op,
}

impl CopyRun<'_> {
    /// Sends `job`: its result comes through the `Sent` (`Late::then` runs at once, here, for a job already done).
    pub fn run<T: Send + 'static>(self, job: impl FnOnce() -> Result<T, AppError> + Send + 'static) -> Sent<T> {
        let (late, promise) = Late::promised();
        self.keep(job, promise);
        late
    }

    /// Sends `job`, its result handed to `land` on the copy thread however soon it ends: `land` is in place before the
    /// job is sent, so it never runs here. A window that sends its landing on through its hop has it come from the copy
    /// thread every time. A job dropped unrun drops `land` unrun.
    pub fn run_then<T: Send + 'static>(self, job: impl FnOnce() -> Result<T, AppError> + Send + 'static, land: impl FnOnce(Result<T, AppError>) + Send + 'static) {
        let (late, promise) = Late::promised();
        late.then(land);
        self.keep(job, promise);
    }

    /// Sends `job` to the copy thread, its result (`op`'s error if it panics) kept in `promise`.
    fn keep<T: Send + 'static>(self, job: impl FnOnce() -> Result<T, AppError> + Send + 'static, promise: Promise<Result<T, AppError>>) {
        let (op, at) = (self.op, self.st.store.root().to_path_buf());
        self.st.copies.send(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            promise.keep(r.unwrap_or_else(|_| Err(AppError::new(op, Cause::Other).at(at).because("the write panicked"))));
        });
    }
}

/// Waits, on the thread it runs on (the copy thread; never the window's), until the I/O worker has run every job sent
/// to it before now: it runs them in order, so a marker sent after them runs once they have. At most `timeouts.save`,
/// as Quit's drain; past it, or while the worker is stalled (the marker refused), it logs and goes on. A write over
/// many notes on the copy thread (a tag rename, a bulk tag change) waits so first: a delete its window committed just
/// before has then run, and the write never finds that note (rewritten first, the delete would keep it).
pub fn wait_for_io_sent(st: &AppState) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let marker = st.io.send(Duration::MAX, move || {
        let _ = tx.send(());
    });
    if marker.is_err() || rx.recv_timeout(st.timeouts.save).is_err() {
        log::warn!("the notes folder's earlier writes hadn't run within {} ms: going on", st.timeouts.save.as_millis());
    }
}

/// The notes folder didn't answer a write: it ran past the timeout `late` (it goes on, on the I/O worker), or (`None`)
/// an earlier write that did still runs, so this one never started.
pub fn stalled(op: Op, at: impl Into<PathBuf>, late: Option<Duration>) -> AppError {
    let why = match late {
        Some(t) => format!("no answer within {} ms", t.as_millis()),
        None => "an earlier write is still waiting for the notes folder".to_string(),
    };
    AppError::new(op, Cause::Stalled).at(at).because(why)
}

/// A write sent to the I/O worker (`send_save`): its result lands through `then`.
pub type Sent<T = Saved> = Late<Result<T, AppError>>;

/// Sends the save `job` to the I/O worker (`AppState::io`) and returns at once: nothing waits for it, and its result
/// lands through the `Sent`. While an earlier write is out past its limit, the save never starts: it is `Err`, the
/// stalled error. Out past `timeouts.save` itself, it stalls the worker until it lands; its caller's stalled line shows
/// meanwhile (`when_stalled`).
pub fn send_save<T: Send + 'static>(st: &AppState, job: impl FnOnce() -> Result<T, AppError> + Send + 'static) -> Result<Sent<T>, AppError> {
    send_save_as(st, Op::SaveNote, job)
}

/// `send_save` for the write `op` names: one that never starts is `op`'s `Stalled`, and one that panics lands as
/// `op`'s error.
pub fn send_save_as<T: Send + 'static>(st: &AppState, op: Op, job: impl FnOnce() -> Result<T, AppError> + Send + 'static) -> Result<Sent<T>, AppError> {
    let job = move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        r.unwrap_or_else(|_| Err(AppError::new(op, Cause::Other).because("the write panicked")))
    };
    st.io.send(st.timeouts.save, job).map_err(|Busy| stalled(op, st.store.root(), None))
}

/// Sends the read `job` of an open (a note opened in the panel or in Browse, a draft's note read to restore it) or of
/// a follow (the note Browse edits read again to follow its file) to the I/O worker, after the writes sent before it,
/// and returns at once: nothing waits for it, and its result lands through the `Sent`. Out past `limit`, it stalls the
/// worker until it lands, as a write does: an open's is `timeouts.draft`, past which its caller says the notes folder
/// isn't responding; a follow's, which says nothing, is `timeouts.save`, so it never counts sooner than a save. While
/// an earlier job is out past its limit, it never starts: it is `Err`, `op`'s `Stalled`. One that panics lands as
/// `op`'s error.
pub fn send_read<T: Send + 'static>(st: &AppState, op: Op, limit: Duration, job: impl FnOnce() -> Result<T, AppError> + Send + 'static) -> Result<Sent<T>, AppError> {
    let job = move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        r.unwrap_or_else(|_| Err(AppError::new(op, Cause::Other).because("the read panicked")))
    };
    st.io.send(limit, job).map_err(|Busy| stalled(op, st.store.root(), None))
}

/// A stalled line waiting to show (`when_stalled`): due at `due` unless its job has arrived by then.
struct Listed {
    arrived: Arrived,
    due: Option<Instant>,
    show: Box<dyn FnOnce()>,
}

/// The window's thread's stalled lines (`when_stalled`).
#[derive(Default)]
struct Stalls {
    /// Those still listed.
    listed: Vec<Listed>,
    /// What runs as one is listed: the app's poll timer starts (`on_stall_listed`).
    on_listed: Option<std::rc::Rc<dyn Fn()>>,
}

thread_local! {
    static STALLS: std::cell::RefCell<Stalls> = std::cell::RefCell::new(Stalls::default());
}

/// On the window's thread: `show` (the caller's stalled line) is listed as due `after` from when the job `arrived`
/// tells of was sent; `poll_stalled` runs it then unless the job has arrived. A job that has arrived already lists
/// nothing.
pub fn when_stalled(arrived: Arrived, after: Duration, show: impl FnOnce() + 'static) {
    if arrived.get() {
        return;
    }
    let due = arrived.sent().checked_add(after);
    let wake = STALLS.with(|s| {
        let mut s = s.borrow_mut();
        s.listed.push(Listed { arrived, due, show: Box::new(show) });
        s.on_listed.clone()
    });
    if let Some(f) = wake {
        f();
    }
}

/// On the window's thread: runs each listed stalled line that is due by now (real time) and whose job hasn't arrived,
/// and forgets it and those whose job arrived. The app's poll timer calls it every 100 ms while one is listed; test
/// rigs call it themselves.
pub fn poll_stalled() {
    let now = Instant::now();
    let due: Vec<Listed> = STALLS.with(|s| {
        let mut s = s.borrow_mut();
        let (due, wait) = std::mem::take(&mut s.listed).into_iter().filter(|l| !l.arrived.get()).partition(|l| l.due.is_some_and(|d| d <= now));
        s.listed = wait;
        due
    });
    // No borrow held: a line may list another.
    for l in due {
        (l.show)();
    }
}

/// A stalled line is still listed on this thread (`when_stalled`): the app's poll timer runs until none is.
pub fn stalls_listed() -> bool {
    STALLS.with(|s| !s.borrow().listed.is_empty())
}

/// What runs on this thread each time a stalled line is listed (`when_stalled`): the app starts its poll timer.
pub fn on_stall_listed(f: impl Fn() + 'static) {
    STALLS.with(|s| s.borrow_mut().on_listed = Some(std::rc::Rc::new(f)));
}

/// Write + clear draft, without touching the index or any window (testable without Tauri).
/// The result never depends on the index, so a long-running rebuild can't delay the save.
/// Saves are serialized; an identical text+target+attachments arriving within DUPLICATE_WINDOW of a
/// completed save returns that save's result instead of writing again.
///
/// `pictures` are copied into the note after the screenshot, their lines at the end in the order given. A file that
/// is no longer a regular file by now, or can't be opened for reading, is left out and listed in
/// `Saved::pictures_failed`; the note saves with the rest.
pub fn save_logic(st: &AppState, text: &str, target: Option<&NoteRefDto>, screenshot: bool, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> Result<Saved, AppError> {
    let shot = if screenshot { SaveShot::Pending } else { SaveShot::None };
    save_shot_logic(st, text, target, shot, pictures, now)
}

/// The screenshot a save writes (`save_shot_logic`).
#[derive(Debug)]
pub enum SaveShot {
    /// None was asked for.
    None,
    /// The pending one (`AppState::shots`), taken as the save runs: it waits briefly for a capture still in flight.
    Pending,
    /// One taken from there before the save went out, with the generation it was taken under (`Shots::take_gen`), or
    /// `None` when there was none to take: a save that may wait on the copy thread takes it as it goes, so a hide
    /// meanwhile can neither keep it in a draft nor drop it.
    Taken(Option<(PendingShot, u64)>),
    /// The one compose asked for, still being taken as the save went, which the save claimed (`Shots::claim`): it
    /// waits briefly for it (`Asked::take`). It is never pending again: a save that fails carries it back with the
    /// error (the next show's screenshots are that show's own).
    Claimed(Arc<crate::capture::Asked>),
}

/// `save_logic`, with its screenshot from where `shot` says. One taken already goes back as a pending one would stay:
/// pending again when the save repeats the last, or fails while its show lasts; carried back with the error once that
/// show is over. A save that is `Ok` (a repeat of the last one too) logs the trace event `saved` (`saved_event`).
pub fn save_shot_logic(st: &AppState, text: &str, target: Option<&NoteRefDto>, shot: SaveShot, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> Result<Saved, AppError> {
    save_shot_in(st, text, target, shot, pictures, st.show_ctx.current().as_ref(), now)
}

/// `save_shot_logic`, a note it creates with the app context `ctx`: the one the panel's show had as the save was sent.
/// A save sent from the panel may run after the hide that follows it has let that show's context go.
pub fn save_shot_in(st: &AppState, text: &str, target: Option<&NoteRefDto>, shot: SaveShot, pictures: &[PictureSource], ctx: Option<&AppContext>, now: DateTime<FixedOffset>) -> Result<Saved, AppError> {
    save_shot(st, text, target, shot, pictures, ctx, now).inspect(|s| saved_event(&s.rel))
}

/// The trace event `saved`: the note at `rel` (from the root) is on disk, as a save left it (the smoke run waits on it).
fn saved_event(rel: &Path) {
    crate::trace::log_with("saved", || serde_json::json!({ "path": path_str(rel) }));
}

/// `save_shot_logic`, without its trace event.
fn save_shot(st: &AppState, text: &str, target: Option<&NoteRefDto>, shot: SaveShot, pictures: &[PictureSource], ctx: Option<&AppContext>, now: DateTime<FixedOffset>) -> Result<Saved, AppError> {
    let screenshot = !matches!(shot, SaveShot::None);
    if text.trim().is_empty() && !screenshot && pictures.is_empty() {
        return Err(empty_note());
    }
    let mut gate = st.save_gate.lock().unwrap_or_else(|e| e.into_inner());
    let key = target.map(|t| (t.id.clone(), t.rel_path.clone()));
    if let Some(last) = gate.as_ref() {
        let same = last.text == text && last.screenshot == screenshot && last.pictures == pictures && last.target == key;
        if same && last.at.elapsed() < DUPLICATE_WINDOW {
            if let SaveShot::Taken(Some((s, gen))) = shot {
                let _ = st.shots.put_back(s, gen); // a show that is over has no use for it
            }
            let rel = PathBuf::from(&last.result.note.rel_path);
            return Ok(Saved { result: last.result.clone(), duplicate: true, rel, shot: false, pictures_failed: Vec::new() });
        }
    }
    // Waits (briefly) for a capture still in flight; the shot is put back if the save fails, pending again under the
    // generation it was taken in (`None`: a claimed one, carried back with the error).
    let shot: Option<(PendingShot, Option<u64>)> = match shot {
        SaveShot::None => None,
        SaveShot::Pending => st.shots.take_gen(SHOT_WAIT).map(|(s, gen)| (s, Some(gen))),
        SaveShot::Taken(taken) => taken.map(|(s, gen)| (s, Some(gen))),
        SaveShot::Claimed(asked) => asked.take(SHOT_WAIT).map(|s| (s, None)),
    };
    #[cfg(any(test, feature = "test-support"))]
    st.after_shot_taken();
    let (present, pictures_failed) = still_there(pictures);
    if text.trim().is_empty() && shot.is_none() && present.is_empty() {
        return Err(empty_note());
    }
    let attachments: Vec<NewAttachment> = shot
        .iter()
        .map(|(s, _)| NewAttachment::Screenshot { png: s.png.clone(), captured: s.captured })
        .chain(present.into_iter().map(NewAttachment::Picture))
        .collect();
    let (kind, r) = match save_kind(st, text, &attachments, target, ctx, now) {
        Ok(v) => v,
        Err(e) => {
            // Pending again; or, when the show it was taken in is over (or it was claimed), carried back with the error.
            let back = shot.and_then(|(s, gen)| match gen {
                Some(gen) => st.shots.put_back(s, gen),
                None => Some(s),
            });
            return Err(AppError::from_store(Op::SaveNote, e, Some(&save_path(st, target))).with_shot(back));
        }
    };
    let screenshot_dropped = screenshot && shot.is_none();
    // The note is on disk from here on: never return Err (a retry would duplicate it).
    // The id the save went to: a copy's file claims another id, but the list knows it by its path's.
    let note = match st.parse_file(&r.rel_path) {
        Ok(parsed) => NoteSummaryDto { id: r.id.to_string(), ..NoteSummaryDto::from(&parsed) },
        Err(e) => {
            log::warn!("read back {}: {e}", r.rel_path.display());
            let approx = parse_note_lenient(&r.rel_path, text, now);
            NoteSummaryDto { id: r.id.to_string(), ..NoteSummaryDto::from(&approx) }
        }
    };
    clear_current(st, Some(text));
    let result = SaveResultDto { kind, note, screenshot_dropped };
    *gate = Some(LastSave { text: text.to_string(), screenshot, pictures: pictures.to_vec(), target: key, at: Instant::now(), result: result.clone() });
    Ok(Saved { result, duplicate: false, rel: r.rel_path, shot: shot.is_some(), pictures_failed })
}

/// Splits `pictures` into those still there to copy and, by name and error kind, the files that can't be: no longer
/// regular files (deleted or moved since they were attached), or that can't be opened for reading (no permission).
/// Pasted data is always there.
fn still_there(pictures: &[PictureSource]) -> (Vec<PictureSource>, Vec<(String, std::io::ErrorKind)>) {
    let mut present = Vec::new();
    let mut failed = Vec::new();
    for p in pictures {
        let gone = match p {
            // Checked before the open: a FIFO's open would block.
            PictureSource::File(path) => match std::fs::metadata(path) {
                Ok(m) if m.is_file() => std::fs::File::open(path).err().map(|e| e.kind()),
                Ok(_) => Some(std::io::ErrorKind::InvalidInput),
                Err(e) => Some(e.kind()),
            },
            PictureSource::Pasted { .. } | PictureSource::Screenshot { .. } => None,
        };
        match gone {
            Some(kind) => failed.push((p.name(), kind)),
            None => present.push(p.clone()),
        }
    }
    (present, failed)
}

/// What runs once a save's note is in the index (`index_and_tell`), on the thread that indexed it: in the app, the browse
/// window reloads its page.
pub type Indexed = Arc<dyn Fn() + Send + Sync>;

/// `index_saved`, then `told`: on a thread of its own (off the hide path), or here, before it returns, when `now` (a
/// list is about to read the note).
pub fn index_and_tell(st: &Arc<AppState>, rel: PathBuf, now: bool, told: Indexed) {
    let st = st.clone();
    let run = move || {
        index_saved(&st, &rel);
        told();
    };
    if now {
        run();
    } else {
        std::thread::spawn(run);
    }
}

/// How many times `index_saved` reads a note that changes between its read and the index lock before it leaves it to
/// the watcher.
pub const INDEX_SAVED_TRIES: usize = 3;

/// Reads `rel` and upserts it, with its OCR text as reconcile takes it (`reconcile::read_ocr`: an OCR sidecar still in
/// the cloud is never read, and the row's OCR text stays). The reads happen with the index lock free; under it the
/// upsert lands only when the note and its OCR files still have the stamps read (`reconcile::same_stamps`), so a later
/// save's index, or the OCR job's, is never overwritten by an older read. Otherwise it reads again, `INDEX_SAVED_TRIES`
/// times in all, then logs and leaves the note to the watcher, whose event indexes it: that is no failure. An upsert
/// that fails, or a read that fails other than for a note that is gone (deleted since), is logged and counts against
/// the index (`Area::Index`); the next reconcile (a watcher batch, a wake, the next launch) tries again. One that works
/// clears the count.
pub fn index_saved(st: &AppState, rel: &Path) {
    for _ in 0..INDEX_SAVED_TRIES {
        let n = match st.parse_file(rel) {
            Ok(n) => n,
            Err(e) => {
                log::warn!("index read {}: {e}", rel.display());
                if e.kind() != std::io::ErrorKind::NotFound {
                    st.health.failed(Area::Index);
                }
                return;
            }
        };
        let ocr = read_ocr(&st.store, &n);
        #[cfg(any(test, feature = "test-support"))]
        st.after_index_read();
        let landed = st.with_index(|ix| {
            if !same_stamps(&st.store, &n, &ocr) {
                return Ok(false);
            }
            let (n, text, pending) = place_read(ix, n.clone(), ocr.clone())?;
            ix.upsert_pending(&n, &text, pending).map(|_| true)
        });
        match landed {
            Ok(true) => {
                st.health.ok(Area::Index);
                return;
            }
            Ok(false) => {}
            Err(e) => {
                log::warn!("index upsert failed: {e}");
                st.health.failed(Area::Index);
                return;
            }
        }
    }
    log::info!("index {}: changed while read {INDEX_SAVED_TRIES} times, left to the watcher", rel.display());
}

/// The notice a save raises: "Saved" (`Notice::Saved`) / "Added to 10:15" (the target note's capture-local time)
/// succeed; a save that landed elsewhere, or without the screenshot asked for, is degraded.
pub fn save_toast(r: &SaveResultDto) -> Notice {
    let notice = match r.kind {
        SaveKind::Created => Notice::Saved,
        SaveKind::Appended => Notice::Success(match DateTime::parse_from_rfc3339(&r.note.created) {
            Ok(c) => format!("Added to {}", c.format("%H:%M")),
            Err(_) => "Added to note".into(),
        }),
        SaveKind::FallbackCreated => Notice::Degraded("Couldn't append · saved as a new note".into()),
    };
    without_screenshot(notice, r.screenshot_dropped)
}

/// A screenshot was asked for and none was saved: the notice says so, and is degraded.
fn without_screenshot(n: Notice, dropped: bool) -> Notice {
    if dropped { Notice::Degraded(format!("{} · no screenshot", n.text())) } else { n }
}

/// A save with nothing to save: the text is blank and no screenshot came with it.
fn empty_note() -> AppError {
    AppError::from_store(Op::SaveNote, StoreError::EmptyNote, None)
}

/// Where a failed save was writing: the target note, else the notes folder.
fn save_path(st: &AppState, target: Option<&NoteRefDto>) -> PathBuf {
    match target {
        Some(t) => st.store.root().join(&t.rel_path),
        None => st.store.root().to_path_buf(),
    }
}

// ---- Editing an earlier note (Plan 2.5) ----

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EditKind {
    Saved,
    Conflict,
    KeptBoth,
    FallbackCreated,
}

#[derive(Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Resolve {
    #[default]
    None,
    Overwrite,
    KeepBoth,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct EditResultDto {
    pub kind: EditKind,
    /// None only for `conflict`.
    pub note: Option<NoteSummaryDto>,
    pub screenshot_dropped: bool,
    /// Fallback only: the target was gone (not just unusable). Toast wording only; not on the wire.
    #[serde(skip)]
    pub target_missing: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct OpenNoteDto {
    pub note: NoteSummaryDto,
    pub body: String,
    pub base_hash: String,
    pub editable: bool,
    /// The file's stat, taken before its bytes were read (`ParsedNote::stamp`).
    #[serde(skip)]
    pub stamp: notrino_core::dates::Stamp,
}

#[derive(Debug)]
pub struct EditSaved {
    pub result: EditResultDto,
    pub duplicate: bool,
    /// Path to (re)index; None for a conflict (nothing written).
    pub rel: Option<PathBuf>,
    /// The text written, when it isn't the text the save was given: the save met a change on disk, and what merged
    /// with it was written instead (`save_edit_merging`).
    pub merged: Option<String>,
}

/// Body + hash for editing. Invalid front matter opens read-only (`editable: false`, empty hash).
#[cfg(any(test, feature = "test-support"))]
pub fn open_note_logic(st: &AppState, rel_path: &str) -> Result<OpenNoteDto, AppError> {
    open_note_by_id_logic(st, rel_path, None)
}

/// Like `open_note_logic`; when the path is gone and `id` is given, follow the note to where the index says it lives now.
/// A note missing because the whole notes folder is gone (`NoteStore::check_root`) is `Unavailable`, not `Gone`. The
/// window's open: the index is asked through its reader (`with_reader`).
pub fn open_note_by_id_logic(st: &AppState, rel_path: &str, id: Option<&str>) -> Result<OpenNoteDto, AppError> {
    open_following(st, rel_path, id, |id| st.with_reader(|ix| ix.path_for_id(id)))
}

/// What the panel's read of a note found (`read_note_logic`).
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // one per open, moved once, to its landing
pub enum NoteRead {
    /// Its file is a stand-in still in the cloud: nothing was read, as reading it would wait for it to download.
    InCloud,
    /// The note as its file is now.
    Read(OpenNoteDto),
}

/// The panel's read of the note at `rel_path` whose id is `id`, to open it (`NavCtl::open_note`) or to restore a draft
/// of it (`NavCtl::open_draft`). It runs on the I/O worker. A file still in the cloud is never read (`InCloud`);
/// otherwise the note is read as `open_note_by_id_logic` reads it, a moved note followed through the index's reader.
pub fn read_note_logic(st: &AppState, rel_path: &str, id: &str) -> Result<NoteRead, AppError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(kind) = READ_FAILS.with(std::cell::Cell::take) {
        return Err(AppError::from_io(Op::OpenNote, kind.into(), None));
    }
    if st.store.is_stand_in(&st.store.root().join(notrino_core::links::from_slash_path(rel_path))) {
        return Ok(NoteRead::InCloud);
    }
    open_note_by_id_logic(st, rel_path, Some(id)).map(NoteRead::Read)
}

/// `open_note_by_id_logic` for a read that decides a write (`NoteCtl::read_disk`: a save's merge, the merged text the
/// disk check autosaves; `open_block_logic`; a save's merge on the worker, `read_to_merge`): where the note lives now
/// is asked of the index's writer (`with_index`), never the reader.
pub fn open_note_for_write(st: &AppState, rel_path: &str, id: Option<&str>) -> Result<OpenNoteDto, AppError> {
    open_following(st, rel_path, id, |id| st.with_index(|ix| ix.path_for_id(id)))
}

/// Opens the note at `rel_path`; when its path is gone and `id` is given, at the path `path_for_id` gives for it.
fn open_following(st: &AppState, rel_path: &str, id: Option<&str>, path_for_id: impl Fn(Ulid) -> Result<Option<PathBuf>, IndexError>) -> Result<OpenNoteDto, AppError> {
    let unsafe_path = |e: String| AppError::new(Op::OpenNote, Cause::Other).because(e);
    let fail = |rel: &Path, e: StoreError| {
        let at = st.store.root().join(rel);
        if let (StoreError::TargetMissing, Err(root)) = (&e, st.store.check_root()) {
            return AppError::from_io(Op::OpenNote, root, Some(&at));
        }
        AppError::from_store(Op::OpenNote, e, Some(&at))
    };
    let rel = safe_rel(rel_path).map_err(unsafe_path)?;
    let res = open_at(st, &rel);
    if let (Err(StoreError::TargetMissing), Some(id)) = (&res, id) {
        if let Some(p) = parse_id(id).ok().and_then(|id| path_for_id(id).ok().flatten()).filter(|p| *p != rel) {
            let moved = safe_rel(&p.to_string_lossy()).map_err(unsafe_path)?;
            return open_at(st, &moved).map_err(|e| fail(&moved, e));
        }
    }
    res.map_err(|e| fail(&rel, e))
}

fn open_at(st: &AppState, rel: &Path) -> Result<OpenNoteDto, StoreError> {
    let rel = rel.to_path_buf();
    match st.store.read_for_edit(&rel) {
        Ok((n, base_hash)) => Ok(OpenNoteDto { note: (&n).into(), body: n.body.clone(), base_hash, editable: true, stamp: n.stamp }),
        Err(StoreError::BadFrontMatter) => {
            let n = st.parse_file(&rel).map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
            Ok(OpenNoteDto { note: (&n).into(), body: n.body.clone(), base_hash: String::new(), editable: false, stamp: n.stamp })
        }
        Err(e) => Err(e),
    }
}

/// Where the note with `target`'s id lives now (the index knows if it was moved).
fn moved_rel(st: &AppState, target: &NoteRef) -> Option<PathBuf> {
    st.with_index(|ix| ix.path_for_id(target.id)).ok().flatten().filter(|p| *p != target.rel_path)
}

/// Front-matter tags of the note that its own body doesn't carry inline.
fn fm_only_tags(st: &AppState, rel: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(st.store.root().join(rel)) else { return Vec::new() };
    let Ok(doc) = notrino_core::frontmatter::parse(&text) else { return Vec::new() };
    let Some(fm) = doc.fm else { return Vec::new() };
    let inline: Vec<String> = notrino_core::tags::extract_tags(&doc.body).into_iter().map(|t| t.key).collect();
    fm.get_tags().into_iter().filter(|t| !inline.contains(&t.to_lowercase())).collect()
}

/// Core of `save_edit`: replace the body if the file is unchanged since `base_hash`; resolve
/// a conflict by overwriting or keeping both; a vanished target falls back to a new note.
/// Never Err once a note is on disk. A note it creates has the panel's app context (`AppState::show_ctx`).
pub fn save_edit_logic(
    st: &AppState,
    target: Option<&NoteRefDto>,
    base_hash: &str,
    body: &str,
    screenshot: bool,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
) -> Result<EditSaved, AppError> {
    save_edit_with(st, target, base_hash, body, screenshot, resolve, now, st.show_ctx.current().as_ref())
}

/// `save_edit_logic`, with the one retry of a save that meets a change on disk (`EditKind::Conflict`, no resolve
/// asked): the note is read as its file is now (`read_to_merge`), and `text` merges with it from `opened`, the body the
/// editor started from (`follow::merged_for_save`). What merged is saved once more, against the file's hash, and
/// `EditSaved::merged` holds it when it isn't `text`. The conflict stands when they don't merge, when the note can't
/// be read, with no `opened` (what is on disk isn't known), or when the second save meets another change. It runs on
/// the I/O worker, so the window never reads or merges: browse's block save (`save_block_merging`) and the panel's
/// edit both come here. A note it creates (Keep both, a fallback) has the app context `ctx`: the panel passes the one
/// its show had as the save was sent (a hide may let that show's context go before the job runs).
#[allow(clippy::too_many_arguments)]
pub fn save_edit_merging(
    st: &AppState,
    target: &NoteRefDto,
    base_hash: &str,
    opened: Option<&str>,
    text: &str,
    shot: bool,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
    ctx: Option<&AppContext>,
) -> Result<EditSaved, AppError> {
    save_merging_with(st, target, base_hash, opened, text, shot, resolve, now, ctx)
}

/// `save_edit_merging`; a note it creates has the app context `ctx`, or none.
#[allow(clippy::too_many_arguments)]
fn save_merging_with(
    st: &AppState,
    target: &NoteRefDto,
    base_hash: &str,
    opened: Option<&str>,
    text: &str,
    shot: bool,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
    ctx: Option<&AppContext>,
) -> Result<EditSaved, AppError> {
    let first = save_edit_with(st, Some(target), base_hash, text, shot, resolve, now, ctx)?;
    if first.result.kind != EditKind::Conflict || resolve != Resolve::None {
        return Ok(first);
    }
    let Some(opened) = opened else { return Ok(first) };
    let Some(disk) = read_to_merge(st, target) else { return Ok(first) };
    // A browse column opens without the file's BOM (`open_block_logic`), so it merges with the body without it.
    let body = match disk.body.strip_prefix('\u{feff}') {
        Some(rest) if !opened.starts_with('\u{feff}') => rest,
        _ => disk.body.as_str(),
    };
    let Some(merged) = crate::follow::merged_for_save(opened, text, body) else { return Ok(first) };
    let at = NoteRefDto { id: target.id.clone(), rel_path: disk.note.rel_path.clone() };
    let again = save_edit_with(st, Some(&at), &disk.base_hash, &merged, shot, Resolve::None, now, ctx)?;
    let wrote = again.result.kind != EditKind::Conflict && merged != text;
    Ok(EditSaved { merged: wrote.then_some(merged), ..again })
}

/// The note `target` as its file is now, for a save that met a change on disk to merge with (`save_edit_merging`).
/// What it reads decides the write that follows, so a moved note is followed through the index's writer
/// (`open_note_for_write`), never the reader. `None`, and nothing read, while its file is a stand-in still in the
/// cloud; also when it can't be read, or can't be edited any more: the conflict stands.
fn read_to_merge(st: &AppState, target: &NoteRefDto) -> Option<OpenNoteDto> {
    if st.store.is_stand_in(&st.store.root().join(notrino_core::links::from_slash_path(&target.rel_path))) {
        return None;
    }
    match open_note_for_write(st, &target.rel_path, Some(&target.id)) {
        Ok(o) if o.editable => Some(o),
        Ok(_) => {
            log::info!("a note whose save met a change on disk can't be edited any more: the conflict stands");
            None
        }
        Err(e) => {
            log::info!("a note whose save met a change on disk couldn't be read to merge: {e}");
            None
        }
    }
}

/// `save_edit_logic`; a note it creates has the app context `ctx`, or none. A save that is `Ok` with a note (not a
/// conflict; a repeat of the last one too) logs `saved` (`saved_event`), for `save_block_logic` too.
#[allow(clippy::too_many_arguments)]
fn save_edit_with(
    st: &AppState,
    target: Option<&NoteRefDto>,
    base_hash: &str,
    body: &str,
    screenshot: bool,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
    ctx: Option<&AppContext>,
) -> Result<EditSaved, AppError> {
    let r = save_edit(st, target, base_hash, body, screenshot, resolve, now, ctx);
    if let Ok(EditSaved { rel: Some(rel), .. }) = &r {
        saved_event(rel);
    }
    r
}

/// `save_edit_with`, without its trace event.
#[allow(clippy::too_many_arguments)]
fn save_edit(
    st: &AppState,
    target: Option<&NoteRefDto>,
    base_hash: &str,
    body: &str,
    screenshot: bool,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
    ctx: Option<&AppContext>,
) -> Result<EditSaved, AppError> {
    if body.trim().is_empty() && !screenshot {
        return Err(empty_note());
    }
    let mut gate = st.edit_gate.lock().unwrap_or_else(|e| e.into_inner());
    let key = (
        target.map(|t| t.id.clone()).unwrap_or_default(),
        target.map(|t| t.rel_path.clone()).unwrap_or_default(),
        base_hash.to_string(),
        body.to_string(),
        screenshot,
        format!("{resolve:?}"),
    );
    // A double press must not turn into a conflict against our own first write.
    if let Some(last) = gate.as_ref() {
        if last.key == key && last.at.elapsed() < DUPLICATE_WINDOW {
            return Ok(EditSaved { result: last.result.clone(), duplicate: true, rel: Some(last.rel.clone()), merged: None });
        }
    }
    let shot = if screenshot { st.shots.take_gen(SHOT_WAIT) } else { None };
    if body.trim().is_empty() && shot.is_none() {
        return Err(empty_note());
    }
    let shots: Vec<NewAttachment> = shot.iter().map(|(s, _)| NewAttachment::Screenshot { png: s.png.clone(), captured: s.captured }).collect();
    let tref = target.and_then(to_note_ref);
    let create = |kind: EditKind, extra: &[String]| -> Result<(EditKind, NoteRef), StoreError> {
        st.store.create_tagged(body, &shots, ctx, extra, now).map(|r| (kind, r))
    };
    let replace = |t: &NoteRef| -> Result<NoteRef, StoreError> {
        if resolve == Resolve::Overwrite {
            st.store.replace_body_force(t, body, &shots, now)
        } else {
            st.store.replace_body(t, base_hash, body, &shots, now)
        }
    };
    let hash = (resolve != Resolve::Overwrite).then_some(base_hash);
    let replace_copy = |t: &NoteRef, of: Ulid| st.store.replace_body_of_copy(t, of, hash, body, &shots, now);
    let missing = std::cell::Cell::new(false);
    let outcome: Result<(EditKind, NoteRef), StoreError> = match &tref {
        None => create(EditKind::FallbackCreated, &[]),
        Some(t) if resolve == Resolve::KeepBoth => {
            let rel = if st.store.root().join(&t.rel_path).is_file() { Some(t.rel_path.clone()) } else { moved_rel(st, t) };
            let extra = rel.map(|r| fm_only_tags(st, &r)).unwrap_or_default();
            create(EditKind::KeptBoth, &extra)
        }
        Some(t) => match replace(t) {
            Ok(r) => Ok((EditKind::Saved, r)),
            Err(StoreError::TargetMissing) => match moved_rel(st, t) {
                Some(p) => match replace(&NoteRef { id: t.id, rel_path: p }) {
                    Ok(r) => Ok((EditKind::Saved, r)),
                    Err(StoreError::Conflict) => Err(StoreError::Conflict),
                    Err(StoreError::Io(e)) => Err(StoreError::Io(e)),
                    Err(StoreError::EmptyNote) => Err(StoreError::EmptyNote),
                    Err(e) => {
                        missing.set(matches!(e, StoreError::TargetMissing));
                        create(EditKind::FallbackCreated, &[])
                    }
                },
                None => {
                    missing.set(true);
                    create(EditKind::FallbackCreated, &[])
                }
            },
            // A copy (it claims the id another file holds) is listed under its path's id.
            Err(StoreError::IdMismatch) => match copy_of(st, t) {
                Some(of) => match replace_copy(t, of) {
                    Ok(r) => Ok((EditKind::Saved, r)),
                    Err(e @ (StoreError::Conflict | StoreError::Io(_) | StoreError::EmptyNote)) => Err(e),
                    Err(e) => {
                        missing.set(matches!(e, StoreError::TargetMissing));
                        create(EditKind::FallbackCreated, &[])
                    }
                },
                None => create(EditKind::FallbackCreated, &[]),
            },
            Err(StoreError::BadFrontMatter | StoreError::InvalidPath) => create(EditKind::FallbackCreated, &[]),
            Err(e) => Err(e),
        },
    };
    // Pending again; or, when the show it was taken in is over, back to the caller.
    let put_back = |shot: Option<(PendingShot, _)>| shot.and_then(|(s, gen)| st.shots.put_back(s, gen));
    let (kind, r) = match outcome {
        Ok(v) => v,
        Err(StoreError::Conflict) => {
            if put_back(shot).is_some() {
                log::warn!("an edit's screenshot is dropped: the show it was taken in is over");
            }
            let result = EditResultDto { kind: EditKind::Conflict, note: None, screenshot_dropped: false, target_missing: false };
            return Ok(EditSaved { result, duplicate: false, rel: None, merged: None });
        }
        Err(e) => {
            let back = put_back(shot);
            return Err(AppError::from_store(Op::SaveNote, e, Some(&save_path(st, target))).with_shot(back));
        }
    };
    let screenshot_dropped = screenshot && shot.is_none();
    // The note is on disk from here on: never return Err.
    // The id the save went to: a copy's file claims another id, but the list knows it by its path's.
    let note = match st.parse_file(&r.rel_path) {
        Ok(parsed) => NoteSummaryDto { id: r.id.to_string(), ..NoteSummaryDto::from(&parsed) },
        Err(e) => {
            log::warn!("read back {}: {e}", r.rel_path.display());
            let approx = parse_note_lenient(&r.rel_path, body, now);
            NoteSummaryDto { id: r.id.to_string(), ..NoteSummaryDto::from(&approx) }
        }
    };
    clear_current(st, Some(body));
    let result = EditResultDto { kind, note: Some(note), screenshot_dropped, target_missing: missing.get() };
    *gate = Some(crate::appstate::LastEdit { key, at: Instant::now(), result: result.clone(), rel: r.rel_path.clone() });
    Ok(EditSaved { result, duplicate: false, rel: Some(r.rel_path), merged: None })
}

/// The notice an edit save raises; none for a conflict (its bar says so).
pub fn edit_toast(r: &EditResultDto) -> Option<Notice> {
    edit_notice(r.kind, r.target_missing).map(|n| without_screenshot(n, r.screenshot_dropped))
}

/// The notice an edit save of `kind` raises (`target_missing`: a fallback's target was gone); none for a conflict.
fn edit_notice(kind: EditKind, target_missing: bool) -> Option<Notice> {
    Some(match kind {
        EditKind::Saved => Notice::Saved,
        EditKind::KeptBoth => Notice::Success("Saved as a new note".into()),
        EditKind::FallbackCreated if target_missing => Notice::Degraded("Note was deleted · saved as a new note".into()),
        EditKind::FallbackCreated => Notice::Degraded("Couldn't update that note · saved as a new note".into()),
        EditKind::Conflict => return None,
    })
}

// ---- A note edited on a browse page (browse plan 4) ----

/// A base hash no file has: a save against it reports a conflict instead of overwriting. The hash after a save whose
/// read-back isn't the text saved (an outside save landed in between).
pub const NO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// A note written from a browse page: the note, the path to index, and the base hash its next save needs.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockSaved {
    pub note: NoteRefDto,
    pub rel: PathBuf,
    pub base_hash: String,
    /// A note created with pictures (`add_note_logic`): its body as written, their lines after the text sent. `None`
    /// for any other save, and when it couldn't be read back.
    pub written: Option<String>,
    /// The pictures a creation left out because their file was gone or couldn't be read, each by its name and the kind
    /// of error (`attach::failed_notice`).
    pub pictures_failed: Vec<(String, std::io::ErrorKind)>,
}

/// What saving a block did.
#[derive(Clone, Debug, PartialEq)]
pub enum BlockSave {
    /// The note's body was replaced (or, wrapped by the caller, a new note was created).
    Saved(BlockSaved),
    /// The file changed since the base hash: nothing was written.
    Conflict,
    /// A conflict resolved by saving the text as a new note; the other file is as it was.
    KeptBoth(BlockSaved),
    /// The note couldn't be updated and the text was saved as a new note; `target_missing`: its file was gone.
    Recreated { saved: BlockSaved, target_missing: bool },
    /// The file had changed elsewhere, the text merged with it cleanly, and what merged was written
    /// (`save_block_merging`): `open` is the note as written, its body what merged.
    Merged { saved: BlockSaved, open: BlockOpen },
}

/// A note opened for editing on a browse page: its body and the hash its first save checks the file against.
#[derive(Clone, Debug, PartialEq)]
pub struct BlockOpen {
    /// The id the page knows it by (a copy's is its path's), at the path opened (where a moved note is now).
    pub target: NoteRefDto,
    pub body: String,
    pub base_hash: String,
    /// Its file's stamp when it was read.
    pub stamp: notrino_core::dates::Stamp,
}

/// Why a note didn't open for editing.
#[derive(Debug)]
pub enum BlockOpenError {
    /// Its front matter can't be read: editing it could lose what's there (`READ_ONLY_BLOCK`).
    ReadOnly,
    /// It couldn't be read (`Op::OpenNote`).
    Failed(AppError),
}

/// What the browse window says when a note won't open for editing (`BlockOpenError::ReadOnly`).
pub const READ_ONLY_BLOCK: &str = "Can't edit this note here · its front matter has errors";

/// Opens the note at `rel_path`, whose id on the page is `id`, for editing; a note moved since is followed by its id,
/// through the index's writer (`open_note_for_write`), as browse decides writes from it (the edit's autosave of what it
/// follows, `resolve_held`). It runs on the I/O worker. The body comes without a leading BOM: a file with no front
/// matter has its BOM in the body, and the first save moves it before the fence it adds, so the column must not hold it
/// (the read-back would differ, and a later save would write it after the fence too).
pub fn open_block_logic(st: &AppState, rel_path: &str, id: &str) -> Result<BlockOpen, BlockOpenError> {
    let opened = open_note_for_write(st, rel_path, Some(id)).map_err(BlockOpenError::Failed)?;
    if !opened.editable {
        return Err(BlockOpenError::ReadOnly);
    }
    let target = NoteRefDto { id: id.to_string(), rel_path: opened.note.rel_path };
    let body = match opened.body.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => opened.body,
    };
    Ok(BlockOpen { target, body, base_hash: opened.base_hash, stamp: opened.stamp })
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Makes the next `read_note_logic` run on this thread fail with this kind (a test's share that stopped answering:
    /// `TimedOut`). A test rig's inline worker runs the read on the test's thread.
    pub static READ_FAILS: std::cell::Cell<Option<std::io::ErrorKind>> = const { std::cell::Cell::new(None) };
}

/// What Browse's read of a note to edit found (`read_block_logic`).
#[derive(Debug)]
pub enum BlockRead {
    /// Its file is a stand-in still in the cloud: nothing was read, as reading it would wait for it to download.
    InCloud,
    /// The note, open for editing.
    Open(BlockOpen),
}

/// Browse's read of the note at `rel_path`, whose id on the page is `id`, to edit it (`BrowseCtl::edit_selected`). It
/// runs on the I/O worker. A file still in the cloud is never read (`InCloud`); otherwise the note is opened as
/// `open_block_logic` opens it.
pub fn read_block_logic(st: &AppState, rel_path: &str, id: &str) -> Result<BlockRead, BlockOpenError> {
    if st.store.is_stand_in(&st.store.root().join(notrino_core::links::from_slash_path(rel_path))) {
        return Ok(BlockRead::InCloud);
    }
    open_block_logic(st, rel_path, id).map(BlockRead::Open)
}

/// The note Browse edits, `note`, as its file is now, for the edit to follow it (`BrowseCtl::follow_disk`). It runs on
/// the I/O worker. Its file is stat'ed, its metadata only: still at `stamp`, the stamp the edit read it at, it is
/// `None`. So is a stand-in still in the cloud (never read), and a note that can't be read now: the next save meets
/// what changed. Otherwise it is read as `open_block_logic` reads it.
pub fn follow_block_logic(st: &AppState, note: &NoteRefDto, stamp: Option<notrino_core::dates::Stamp>) -> Option<BlockOpen> {
    let abs = st.store.root().join(notrino_core::links::from_slash_path(&note.rel_path));
    notrino_core::fsutil::folder_gate(&abs);
    let now = std::fs::metadata(&abs).ok().and_then(|m| notrino_core::dates::FileMeta::of(&m).ok()).map(|m| m.stamp());
    if now.is_some() && now == stamp {
        return None;
    }
    if st.store.is_stand_in(&abs) {
        return None;
    }
    open_block_logic(st, &note.rel_path, &note.id)
        .inspect_err(|e| log::info!("the note being edited couldn't be read to follow its file: {e:?}"))
        .ok()
}

/// Resolve… on a conflict bar: `body`, the editor's text, is written as a held copy of the note at `rel`
/// (`Syncer::hold_body`; the note isn't touched), then the sync worker is poked, so its next run makes the copy a choice
/// on the Conflicts page. Returns the held copy's path. Reads and writes notes: on the I/O worker.
pub fn hold_logic(st: &AppState, rel: &Path, body: &str, now: DateTime<FixedOffset>) -> Result<PathBuf, AppError> {
    let at = st.store.root().join(rel);
    let held = st.syncer.hold_body(rel, body, now).map_err(|e| match e {
        notrino_core::syncer::SyncError::Store(e) => AppError::from_store(Op::Settle, e, Some(&at)),
        notrino_core::syncer::SyncError::Io(e) => AppError::from_io(Op::Settle, e, Some(&at)),
        e => AppError::new(Op::Settle, Cause::Other).at(at.clone()).because(e),
    })?;
    if let Some(w) = st.sync_jobs.get() {
        w.poke();
    }
    Ok(held)
}

/// Saves `body`, the column's joined text, over `target` if its file still hashes to `base_hash`: the panel's save path
/// (`save_edit_logic`: the hash and stamp checks, a copy, a moved or vanished target, the duplicate gate), with no app
/// context on a note it creates. Its picture lines set the front matter's attachments, as from the panel (a picture
/// line removed leaves its file on disk). A note written is indexed, and comes back with the hash its next save needs.
/// As from the panel, the panel's current draft is cleared when it holds exactly `body`: that text is on disk.
/// A note that mixes line endings is written in its first line's ending throughout (`note::replace_body_text_with`;
/// browse spec §8, "Line endings").
pub fn save_block_logic(
    st: &AppState,
    target: &NoteRefDto,
    base_hash: &str,
    body: &str,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
) -> Result<BlockSave, AppError> {
    save_block_then(st, target, base_hash, body, resolve, now, || ())
}

/// `save_block_logic` for the column's autosave (no resolve asked), on the I/O worker: a save that meets a change on
/// disk merges it first, from `opened`, the body the column opened with (`save_edit_merging`, no screenshot), and what
/// merged comes back as `BlockSave::Merged`, the note as written. It is a `Conflict` only when it doesn't merge.
pub fn save_block_merging(
    st: &AppState,
    target: &NoteRefDto,
    base_hash: &str,
    opened: Option<&str>,
    body: &str,
    now: DateTime<FixedOffset>,
) -> Result<BlockSave, AppError> {
    let saved = save_merging_with(st, target, base_hash, opened, body, false, Resolve::None, now, None)?;
    Ok(block_save(st, saved, body, || ()))
}

/// `save_block_logic`, running `written` once a note is written, before it is read back (where a test's outside save
/// lands).
fn save_block_then(
    st: &AppState,
    target: &NoteRefDto,
    base_hash: &str,
    body: &str,
    resolve: Resolve,
    now: DateTime<FixedOffset>,
    written: impl FnOnce(),
) -> Result<BlockSave, AppError> {
    let saved = save_edit_with(st, Some(target), base_hash, body, false, resolve, now, None)?;
    Ok(block_save(st, saved, body, written))
}

/// What a block's save of `body` did (`saved`): a note written is read back and indexed (`block_saved`), `written`
/// running first. One written with what merged (`EditSaved::merged`) is `Merged`, and the note as written goes with it;
/// one that couldn't be read back is `Saved`, its `NO_HASH` making the next save a conflict.
fn block_save(st: &AppState, saved: EditSaved, body: &str, written: impl FnOnce()) -> BlockSave {
    let EditSaved { result, rel, merged, .. } = saved;
    let text = merged.as_deref().unwrap_or(body);
    let saved = |note: NoteSummaryDto, rel: PathBuf| {
        written();
        read_back(st, NoteRefDto { id: note.id, rel_path: note.rel_path }, rel, text)
    };
    match (result.kind, result.note, rel) {
        (EditKind::Saved, Some(n), Some(r)) => match (saved(n, r), merged) {
            ((s, Some(stamp)), Some(body)) => {
                let open = BlockOpen { target: s.note.clone(), body, base_hash: s.base_hash.clone(), stamp };
                BlockSave::Merged { saved: s, open }
            }
            ((s, _), _) => BlockSave::Saved(s),
        },
        (EditKind::KeptBoth, Some(n), Some(r)) => BlockSave::KeptBoth(saved(n, r).0),
        (EditKind::FallbackCreated, Some(n), Some(r)) => BlockSave::Recreated { saved: saved(n, r).0, target_missing: result.target_missing },
        // A conflict: nothing was written.
        _ => BlockSave::Conflict,
    }
}

/// A note just written with `body`, indexed, with the hash its next save checks against: the file's, when it reads back
/// as `body` (line endings aside); else `NO_HASH` (an outside save landed since ours, or it can't be read), so the next
/// save reports a conflict instead of overwriting what's there.
fn block_saved(st: &AppState, note: NoteRefDto, rel: PathBuf, body: &str) -> BlockSaved {
    read_back(st, note, rel, body).0
}

/// `block_saved`, with the file's stamp as it was read back (`None`: it couldn't be).
fn read_back(st: &AppState, note: NoteRefDto, rel: PathBuf, body: &str) -> (BlockSaved, Option<notrino_core::dates::Stamp>) {
    let lf = |t: &str| t.replace("\r\n", "\n");
    let (base_hash, stamp) = match st.store.read_for_edit(&rel) {
        Ok((n, hash)) if lf(&n.body) == lf(body) => (hash, Some(n.stamp)),
        Ok((n, _)) => (NO_HASH.to_string(), Some(n.stamp)),
        Err(e) => {
            log::warn!("read back {}: {e}", rel.display());
            (NO_HASH.to_string(), None)
        }
    };
    index_saved(st, &rel);
    (BlockSaved { note, rel, base_hash, written: None, pictures_failed: Vec::new() }, stamp)
}

/// A note just created with pictures, indexed: its body as written (read back: the store put their lines after the
/// text, under names of its own), and that file's hash; with no body, `NO_HASH`, when it can't be read.
fn created_with_pictures(st: &AppState, note: NoteRefDto, rel: PathBuf) -> BlockSaved {
    let (written, base_hash) = match st.store.read_for_edit(&rel) {
        Ok((n, hash)) => (Some(n.body), hash),
        Err(e) => {
            log::warn!("read back {}: {e}", rel.display());
            (None, NO_HASH.to_string())
        }
    };
    index_saved(st, &rel);
    BlockSaved { note, rel, base_hash, written, pictures_failed: Vec::new() }
}

/// The notice a block save raises: none for a save (autosave is silent, a merged one too) or a conflict (the bar says
/// so); otherwise as from the panel (`edit_toast`).
pub fn block_notice(r: &BlockSave) -> Option<Notice> {
    match r {
        BlockSave::Saved(_) | BlockSave::Merged { .. } | BlockSave::Conflict => None,
        BlockSave::KeptBoth(_) => edit_notice(EditKind::KeptBoth, false),
        BlockSave::Recreated { target_missing, .. } => edit_notice(EditKind::FallbackCreated, *target_missing),
    }
}

/// Creates a note with `body` written on a browse page, pinned to the pages `pins`: no screenshot and no app context
/// (the panel's is not this note's). It leaves the panel's drafts alone. Indexed, with the hash its next save needs.
/// `pictures` are copied in, their lines after the text in the order given (`BlockSaved::written`), even when it is
/// blank; one whose file is no longer a regular file, or can't be opened for reading, is left out
/// (`BlockSaved::pictures_failed`), and the note is made with the rest.
pub fn add_note_logic(st: &AppState, body: &str, pins: &[String], pictures: &[PictureSource], now: DateTime<FixedOffset>) -> Result<BlockSaved, AppError> {
    let (present, pictures_failed) = still_there(pictures);
    let attachments: Vec<NewAttachment> = present.into_iter().map(NewAttachment::Picture).collect();
    let r = st.store.create_pinned(body, &attachments, &[], pins, now);
    let r = r.map_err(|e| AppError::from_store(Op::SaveNote, e, Some(&save_path(st, None))))?;
    let saved = if attachments.is_empty() {
        block_saved(st, (&r).into(), r.rel_path, body)
    } else {
        created_with_pictures(st, (&r).into(), r.rel_path)
    };
    Ok(BlockSaved { pictures_failed, ..saved })
}

/// Pins `target` to `page` (`on`) or unpins it: only its `notrino_pins` changes. True when the file changed (then it is
/// indexed); a pin already there, or an unpin of one that isn't, writes nothing. A file the store refuses as another
/// note's is asked about once more as the copy the index lists it as (`copy_of`).
pub fn set_pin_logic(st: &AppState, target: &NoteRefDto, page: &PageUri, on: bool) -> Result<bool, AppError> {
    let at = st.store.root().join(&target.rel_path);
    let bad_id = || AppError::new(Op::PinNote, Cause::Other).at(&at).because(format!("bad id: {}", target.id));
    let t = to_note_ref(target).ok_or_else(bad_id)?;
    let uri = page.to_uri();
    let changed = match st.store.set_pin(&t, None, &uri, on) {
        Err(StoreError::IdMismatch) => match copy_of(st, &t) {
            Some(of) => st.store.set_pin(&t, Some(of), &uri, on),
            None => Err(StoreError::IdMismatch),
        },
        r => r,
    }
    .map_err(|e| AppError::from_store(Op::PinNote, e, Some(&at)))?;
    if changed {
        index_saved(st, &t.rel_path);
    }
    Ok(changed)
}

/// Where a draft write landed.
#[derive(Debug)]
pub enum Kept {
    /// In this computer's drafts (`AppState::drafts`).
    Folder,
    /// The drafts folder refused it (op `KeepDraftNowhere`).
    Nowhere(AppError),
}

impl Kept {
    /// The draft is on disk.
    pub fn safe(&self) -> bool {
        !matches!(self, Kept::Nowhere(_))
    }

    /// The draft line to raise; none when the draft is on disk.
    pub fn notice(&self) -> Option<Notice> {
        match self {
            Kept::Folder => None,
            Kept::Nowhere(e) => e.notice(),
        }
    }
}

/// A dismissed draft the drafts folder refused (`keep_draft_logic`): it waits in `AppState::unsaved`, and every draft
/// write tries it again first (`retry_unsaved`). Mode and hash as `draft_params` resolved them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsaved {
    pub text: String,
    pub target: Option<NoteRefDto>,
    pub mode: DraftMode,
    pub base_hash: Option<String>,
}

/// What `dismiss_logic` did: where the draft landed, and the dismissed entry it made, if it made one.
#[derive(Debug)]
pub struct Dismissed {
    pub kept: Kept,
    pub entry: Option<Ulid>,
}

/// Runs the draft write `write` on this computer's drafts (`AppState::drafts`), on the calling thread: they are in its
/// data folder, never in the notes folder, so a write never waits on a folder that stops answering. The value is the
/// write's; one the drafts folder refuses is `Kept::Nowhere`, with its error.
fn keep<T>(st: &AppState, write: impl FnOnce(&Drafts) -> std::io::Result<T>) -> (Kept, Option<T>) {
    match write(&st.drafts) {
        Ok(v) => (Kept::Folder, Some(v)),
        Err(e) => (Kept::Nowhere(AppError::from_io(Op::KeepDraftNowhere, e, Some(&st.drafts_dir()))), None),
    }
}

/// Drafts wait in memory (`AppState::unsaved`): the current draft may be their last copy on disk (one `leave` wrote
/// before its keep failed), so nothing clears or blanks it until they are written. A current draft left behind becomes
/// history at the next launch: a duplicate at worst, never a loss.
fn waiting(st: &AppState) -> bool {
    !st.unsaved.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
}

/// Clears the current draft, unless drafts are `waiting`. A save passes the text it `saved`: only a current draft holding
/// that text goes, never newer text typed while the save ran (a late one: `IoWorker`). A failure is only logged (there
/// is no text to lose).
fn clear_current(st: &AppState, saved: Option<&str>) {
    if waiting(st) {
        log::info!("the current draft stays: drafts wait in memory");
        return;
    }
    let cleared = match saved {
        Some(t) => st.drafts.clear_current_if(t).map(drop),
        None => st.drafts.clear_current(),
    };
    if let Err(e) = cleared {
        log::warn!("clearing the current draft in {}: {e}", st.drafts_dir().display());
    }
}

/// Writes the drafts waiting in memory (`AppState::unsaved`), oldest first, each dismissed now; returns how many still
/// wait. The list is never held locked while they are written (a save on the I/O worker may be looking at it meanwhile:
/// `waiting`): they are copied out, and those written leave it after, so they count as waiting until then. One retry runs
/// at a time: one called meanwhile leaves them to it, writing nothing. A draft that left the list meanwhile
/// (`forget_unsaved`) stays out: each written takes out one entry equal to it, if one is still there.
pub fn retry_unsaved(st: &AppState) -> usize {
    let list = || st.unsaved.lock().unwrap_or_else(|e| e.into_inner());
    let _one = match st.unsaved_retry.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return list().len(),
    };
    let pending = list().clone();
    if pending.is_empty() {
        return 0;
    }
    let now = Local::now().fixed_offset();
    let written: Vec<Unsaved> = pending
        .into_iter()
        .filter(|u| {
            let target = u.target.as_ref().and_then(to_note_ref);
            keep(st, |d| d.push(&u.text, target.as_ref(), u.mode, u.base_hash.as_deref(), None, &[], now)).0.safe()
        })
        .collect();
    let mut q = list();
    for u in &written {
        if let Some(at) = q.iter().position(|w| w == u) {
            q.remove(at);
        }
    }
    q.len()
}

/// The draft of `text` waiting in memory (`AppState::unsaved`) for the note `target_id`, in `mode`, isn't needed any
/// more: the note has the text now. It leaves the list, even while a retry runs (the draft writer's may, at any time:
/// `retry_unsaved` takes out only what it wrote, by value). A retry already writing it may still write it: a duplicate
/// at worst, never a wait. True when it left. It takes only the list's lock, never the retry's.
pub fn forget_unsaved(st: &AppState, text: &str, target_id: &str, mode: DraftMode) -> bool {
    let mut q = st.unsaved.lock().unwrap_or_else(|e| e.into_inner());
    let at = q.iter().position(|u| u.text == text && u.mode == mode && u.target.as_ref().is_some_and(|t| t.id == target_id));
    at.map(|at| q.remove(at)).is_some()
}

fn index_err(e: IndexError) -> AppError {
    AppError::new(Op::Index, Cause::Other).because(e)
}

/// Keeps `text` as a dismissed draft without hiding the panel or touching the current draft. One the drafts folder
/// refuses waits in memory (`AppState::unsaved`) for the next draft write. Blank text keeps nothing.
pub fn keep_draft_logic(
    st: &AppState,
    text: &str,
    target: Option<&NoteRefDto>,
    mode: Option<DraftMode>,
    base_hash: Option<&str>,
    now: DateTime<FixedOffset>,
) -> Kept {
    keep_draft_at_logic(st, text, target, mode, base_hash, None, now).0
}

/// `keep_draft_logic`, with `screenshot` (an append's: the one its save took), and the entry it wrote, so it can be
/// taken back (`discard_draft_logic`): `None` when no entry was written (blank text and no screenshot, or kept only in
/// memory). Only text waits in memory: a screenshot the drafts folder refuses isn't kept there.
pub fn keep_draft_at_logic(
    st: &AppState,
    text: &str,
    target: Option<&NoteRefDto>,
    mode: Option<DraftMode>,
    base_hash: Option<&str>,
    screenshot: Option<&[u8]>,
    now: DateTime<FixedOffset>,
) -> (Kept, Option<Ulid>) {
    retry_unsaved(st);
    let (mode, hash) = draft_params(mode, target, base_hash);
    let tref = target.and_then(to_note_ref);
    let (kept, d) = keep(st, |d| d.push(text, tref.as_ref(), mode, hash.as_deref(), screenshot, &[], now));
    if !kept.safe() && !text.trim().is_empty() {
        let u = Unsaved { text: text.to_string(), target: target.cloned(), mode, base_hash: hash };
        st.unsaved.lock().unwrap_or_else(|e| e.into_inner()).push(u);
    }
    (kept, d.flatten().map(|d| d.id))
}

/// Stores the final editor text (if given) as the current draft, then dismisses it with `screenshot` and `pictures`.
/// With `text`, the save and the dismiss happen under one drafts lock, so a late autosave can't slip in between and
/// replace the final text. Blank text without a screenshot or pictures has nothing to keep: it clears the current draft,
/// and a failure there is only logged. While drafts are `waiting`, the current draft is left alone: the dismissed entry
/// is made directly. One the drafts folder refuses is `Kept::Nowhere`, and is not kept in memory here: the caller holds
/// the text.
#[allow(clippy::too_many_arguments)]
pub fn dismiss_logic(
    st: &AppState,
    text: Option<&str>,
    target: Option<&NoteRefDto>,
    mode: Option<DraftMode>,
    base_hash: Option<&str>,
    screenshot: Option<&[u8]>,
    pictures: &[PictureSource],
    now: DateTime<FixedOffset>,
) -> Dismissed {
    retry_unsaved(st);
    let (mode, hash) = draft_params(mode, target, base_hash);
    let tref = target.and_then(to_note_ref);
    let (kept, d) = match text {
        Some(t) if t.trim().is_empty() && screenshot.is_none() && pictures.is_empty() => {
            clear_current(st, None);
            return Dismissed { kept: Kept::Folder, entry: None };
        }
        Some(t) if waiting(st) => keep(st, |d| d.push(t, tref.as_ref(), mode, hash.as_deref(), screenshot, pictures, now)),
        Some(t) => keep(st, |d| d.save_and_dismiss(t, tref.as_ref(), mode, hash.as_deref(), screenshot, pictures, now)),
        None => keep(st, |d| d.dismiss_current(now)),
    };
    Dismissed { kept, entry: d.flatten().map(|d| d.id) }
}

/// Mode and base hash to store with a draft. An absent mode follows the target (Append with
/// one, New without), Edit/Append without a target degrade to New, an empty hash is none, and
/// only Edit keeps a hash.
pub fn draft_params(mode: Option<DraftMode>, target: Option<&NoteRefDto>, base_hash: Option<&str>) -> (DraftMode, Option<String>) {
    let mode = match (mode, target) {
        (_, None) => DraftMode::New,
        (None, Some(_)) => DraftMode::Append,
        (Some(m), Some(_)) => m,
    };
    let hash = base_hash.map(str::trim).filter(|h| !h.is_empty() && mode == DraftMode::Edit).map(str::to_string);
    (mode, hash)
}

/// `before` as the index's keyset (created, id).
fn keyset(before: Option<&CursorDto>) -> Result<Option<(DateTime<FixedOffset>, Ulid)>, AppError> {
    let bad_cursor = |e: String| AppError::new(Op::Index, Cause::Other).because(e);
    match before {
        Some(c) => {
            let t = DateTime::parse_from_rfc3339(&c.created).map_err(|_| bad_cursor(format!("bad cursor time: {}", c.created)))?;
            Ok(Some((t, parse_id(&c.id).map_err(bad_cursor)?)))
        }
        None => Ok(None),
    }
}

/// One page of notes, newest first, strictly older than `before` (keyset on created + id).
pub fn recent_logic(st: &AppState, before: Option<&CursorDto>, limit: u32) -> Result<Vec<NoteSummaryDto>, AppError> {
    let before = keyset(before)?;
    let v = st.with_reader(|ix| ix.recent(before, clamp(limit))).map_err(index_err)?;
    Ok(v.iter().map(Into::into).collect())
}

/// What a search reads `today`, `yesterday` and `project:` against: the local day, and the project rules as last read
/// (`projects::current`).
pub fn search_context(st: &AppState) -> SearchContext {
    SearchContext { today: Local::now().date_naive(), projects: crate::projects::current(st).rules.clone() }
}

/// Full-text search with operators (`Index::search_in`, `search_context`); a blank query returns nothing without
/// touching the index.
pub fn search_logic(st: &AppState, query: &str, limit: u32) -> Result<Vec<SearchHitDto>, AppError> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    let ctx = search_context(st);
    let v = st.with_reader(|ix| ix.search_in(query, &ctx, clamp(limit))).map_err(index_err)?;
    Ok(v.iter().map(Into::into).collect())
}

/// The notes whose label (first line, else file stem) holds `needle`'s characters in order (`Index::labels_like`),
/// newest first, strictly older than `before` (as `recent_logic`), at most `limit`; a blank needle returns nothing
/// without touching the index.
pub fn labels_logic(st: &AppState, needle: &str, before: Option<&CursorDto>, limit: u32) -> Result<Vec<NoteSummaryDto>, AppError> {
    if needle.trim().is_empty() {
        return Ok(vec![]);
    }
    let before = keyset(before)?;
    let v = st.with_reader(|ix| ix.labels_like(needle, before, clamp(limit))).map_err(index_err)?;
    Ok(v.iter().map(Into::into).collect())
}

/// All tags with note counts, in the index's order.
pub fn tags_logic(st: &AppState) -> Result<Vec<TagCountDto>, AppError> {
    let v = st.with_reader(|ix| ix.tags()).map_err(index_err)?;
    Ok(v.iter().map(Into::into).collect())
}

/// The apps notes were captured in, with their note counts.
pub fn apps_logic(st: &AppState) -> Result<Vec<AppCount>, AppError> {
    st.with_reader(|ix| ix.apps()).map_err(index_err)
}

/// Dismissed drafts, newest first (as the store lists them), without the parked one (`Drafts::parked`).
pub fn list_drafts_logic(st: &AppState) -> Result<Vec<DraftDto>, AppError> {
    let v = st.drafts.list().map_err(|e| AppError::from_io(Op::ListDrafts, e, Some(&st.drafts_dir())))?;
    let parked = st.drafts.parked();
    Ok(v.iter().filter(|d| Some(d.id) != parked).map(Into::into).collect())
}

/// Sets `text` aside as a dismissed entry the lists leave out and the drafts limit never counts (`Drafts::park`: the
/// store keeps its id until it is unparked, taken or restored), clearing the current draft, without pruning. Blank text
/// with no screenshot and no pictures parks nothing (`Ok(None)`). One the drafts folder refuses is `Err`, and nothing
/// is parked: the caller holds the text. Not kept across a relaunch: the entry is listed again then.
pub fn park_draft_logic(st: &AppState, text: &str, screenshot: Option<&[u8]>, pictures: &[PictureSource], now: DateTime<FixedOffset>) -> Result<Option<Ulid>, AppError> {
    retry_unsaved(st);
    let d = st.drafts.park(text, screenshot, pictures, now).map_err(|e| AppError::from_io(Op::KeepDraftNowhere, e, Some(&st.drafts_dir())))?;
    Ok(d.map(|d| d.id))
}

/// The parked entry (`park_draft_logic`) is listed again, if it is `id`'s: a later park replaced it otherwise, and that
/// one stays hidden. True when it was (`Drafts::unpark`).
pub fn unpark_draft_logic(st: &AppState, id: Ulid) -> bool {
    st.drafts.unpark(id)
}

/// Autosaves the editor text as the current draft. Blank text clears the current draft instead, and says where the
/// clear landed as a write would. While drafts are `waiting` it clears nothing (`Nowhere`). A blank text's outcome raises
/// no line and clears none: its callers only log a failure (there is no draft to keep).
pub fn draft_autosave_logic(st: &AppState, text: &str, target: Option<&NoteRefDto>, mode: Option<DraftMode>, base_hash: Option<&str>) -> Kept {
    retry_unsaved(st);
    if text.trim().is_empty() {
        if waiting(st) {
            let why = "the current draft stays while drafts wait in memory";
            return Kept::Nowhere(AppError::new(Op::KeepDraftNowhere, Cause::Other).at(st.drafts_dir()).because(why));
        }
        return keep(st, |d| d.clear_current()).0;
    }
    let (mode, hash) = draft_params(mode, target, base_hash);
    let tref = target.and_then(to_note_ref);
    keep(st, |d| d.save_current(text, tref.as_ref(), mode, hash.as_deref())).0
}

/// The 300 ms draft autosave (`Compose::tick`, the note view's timer): hands the editor text over as the current draft
/// (`Drafts::hand_current`) and wakes the draft writer (`AppState::draft_writer`), which writes it off the window's
/// thread (`write_handed_logic`). Nothing here touches the disk. Blank text hands a clear instead, or nothing while
/// drafts wait in memory (`waiting`: the current draft may be their last copy on disk), which is logged, as
/// `draft_autosave_logic` says it. Where the write landed is the writer's to report (`DraftWriter::set_report`): `None`
/// here. An inline writer (test rigs) has written it before this returns, and gives it back here instead.
pub fn hand_draft_logic(st: &AppState, text: &str, target: Option<&NoteRefDto>, mode: Option<DraftMode>, base_hash: Option<&str>) -> Option<Kept> {
    if text.trim().is_empty() {
        if waiting(st) {
            let e = AppError::new(Op::KeepDraftNowhere, Cause::Other).at(st.drafts_dir()).because("the current draft stays while drafts wait in memory");
            log::warn!("clearing the current draft: {e}");
            return None;
        }
        st.drafts.hand_clear();
    } else {
        let (mode, hash) = draft_params(mode, target, base_hash);
        let tref = target.and_then(to_note_ref);
        st.drafts.hand_current(text, tref.as_ref(), mode, hash.as_deref());
    }
    st.draft_writer.hand(st)
}

/// On the draft writer: the drafts waiting in memory get another try first (`retry_unsaved`), as before any draft
/// write, then what was handed (`hand_draft_logic`) is written (`Drafts::write_handed`). Where it landed; `None` when
/// nothing was handed (a newer write took its place, or a read of the current draft wrote it first).
pub fn write_handed_logic(st: &AppState) -> Option<Kept> {
    retry_unsaved(st);
    match keep(st, |d| d.write_handed()) {
        (Kept::Folder, Some(false)) => None,
        (kept, _) => Some(kept),
    }
}

/// Restores a dismissed draft (`Drafts::restore`): it becomes the current draft before its entry goes, and a current
/// draft with other text is set aside as an entry first (`set_aside`). A draft screenshot becomes the pending shot
/// (thumbnail regenerated); its pictures come in `DraftDto::pictures`. One the drafts folder refuses is its error, op
/// `RestoreDraft`.
pub fn take_draft_logic(st: &AppState, id: Ulid, now: DateTime<FixedOffset>) -> Result<Option<DraftDto>, AppError> {
    let r = st.drafts.restore(id, now).map_err(|e| AppError::from_io(Op::RestoreDraft, e, Some(&st.drafts_dir())))?;
    Ok(r.map(|Restored { draft: d, png, pictures, set_aside }| {
        let mut dto = DraftDto { set_aside: set_aside.map(|id| id.to_string()), pictures, ..DraftDto::from(&d) };
        if let Some(png) = png {
            match PendingShot::from_png(png, d.dismissed_at.min(now)) {
                Ok(shot) => {
                    dto.screenshot = Some(ShotDto::from(&shot));
                    st.shots.set(shot);
                }
                Err(e) => log::warn!("draft screenshot unreadable: {e}"),
            }
        }
        dto
    }))
}

/// Discards dismissed draft `id` from the list: a restore's set-aside entry once its text is the current draft again,
/// or a kept draft whose text is in its note now. A failure is only logged: the entry stays (a duplicate at worst).
pub fn discard_draft_logic(st: &AppState, id: Ulid) {
    if let Err(e) = st.drafts.take(id) {
        log::warn!("the draft {id} stays in the list: {e}");
    }
}

pub fn capture_logic(st: &AppState, retake: bool, now: DateTime<FixedOffset>) -> Result<ShotDto, CaptureError> {
    st.shots.capture(&*st.capturer, retake, now).map(|s| ShotDto::from(&s))
}

/// `capture_logic` of the screenshot compose asked for, `asked`: once a save claims it, it is that save's
/// (`Shots::capture_asked`).
pub fn capture_asked_logic(st: &AppState, asked: &crate::capture::Asked, retake: bool, now: DateTime<FixedOffset>) -> Result<ShotDto, CaptureError> {
    st.shots.capture_asked(asked, &*st.capturer, retake, now).map(|s| ShotDto::from(&s))
}

/// A screenshot for the note being edited: compose's pending shot is left alone (`Shots::capture_apart`).
pub fn capture_for_note(st: &AppState, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
    st.shots.capture_apart(&*st.capturer, now)
}

pub fn settings_dto(st: &AppState) -> SettingsDto {
    let s = st.settings.get();
    SettingsDto {
        screenshot_default: s.screenshot_default,
        ocr_enabled: s.ocr_enabled,
        after_save_earlier: s.after_save_earlier,
        panel_position: s.panel_position,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_core::projects::{ProjectRule, ProjectSet};

    #[test]
    fn safe_rel_rejects_escapes() {
        assert!(safe_rel("2026/11/08/a.md").is_ok());
        assert!(safe_rel("../a.md").is_err());
        assert!(safe_rel("/etc/a.md").is_err());
        assert!(safe_rel("a.txt").is_err());
        assert!(safe_rel("").is_err());
    }

    #[test]
    fn dto_shapes() {
        let k = serde_json::to_value(SaveKind::FallbackCreated).unwrap();
        assert_eq!(k, "fallbackCreated");
        let r = NoteRefDto { id: Ulid::nil().to_string(), rel_path: "a.md".into() };
        let v = serde_json::to_value(&r).unwrap();
        assert!(v.get("relPath").is_some());
        let c: CursorDto = serde_json::from_str(r#"{"created":"2026-11-08T09:00:00-08:00","id":"01ARZ3NDEKTSV4RRFFQ69G5FAV"}"#).unwrap();
        assert_eq!(c.id.len(), 26);
    }

    fn state() -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        let settings = notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() };
        let st = AppState::open(settings).unwrap();
        (d, st)
    }

    #[test]
    fn a_parked_draft_is_left_out_of_the_list_until_unparked() {
        let (_d, st) = state();
        st.drafts.push("older", None, DraftMode::New, None, None, &[], now() - chrono::Duration::seconds(5)).unwrap();
        let id = park_draft_logic(&st, "x", None, &[], now()).unwrap().unwrap();
        let texts = |st: &AppState| list_drafts_logic(st).unwrap().iter().map(|d| d.text.trim().to_string()).collect::<Vec<_>>();
        assert_eq!(texts(&st), ["older"]);
        assert_eq!(st.drafts.list().unwrap().len(), 2);
        assert!(!unpark_draft_logic(&st, Ulid::new()), "another id leaves it parked");
        assert_eq!(texts(&st), ["older"]);
        assert!(unpark_draft_logic(&st, id));
        assert_eq!(list_drafts_logic(&st).unwrap().len(), 2);
        assert!(!unpark_draft_logic(&st, id));
    }

    #[test]
    fn a_park_the_folder_refuses_is_keep_draft_nowhere() {
        let (_d, st) = state();
        st.refuse_drafts();
        let e = park_draft_logic(&st, "x", None, &[], now()).unwrap_err();
        assert_eq!(e.message(), "Draft couldn't be saved anywhere · text kept here");
        assert_eq!(st.drafts.parked(), None);
        st.allow_drafts();
        assert!(list_drafts_logic(&st).unwrap().is_empty(), "nothing kept");
    }

    fn md_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                let p = e.path();
                if e.file_name().to_string_lossy().starts_with('.') {
                    0
                } else if p.is_dir() {
                    md_files(&p)
                } else {
                    usize::from(p.extension().is_some_and(|x| x == "md"))
                }
            })
            .sum()
    }

    fn now() -> DateTime<FixedOffset> {
        Local::now().fixed_offset()
    }

    /// The index file damaged under the running app (a disk error, another program writing into it): history,
    /// search and tags each get the rebuilt index, not an error.
    #[test]
    fn queries_recover_from_an_index_damaged_while_running() {
        type Query = fn(&AppState) -> Result<usize, AppError>;
        let queries: [(&str, Query); 3] = [
            ("recent", |st| recent_logic(st, None, 50).map(|v| v.len())),
            ("search", |st| search_logic(st, "okapi", 50).map(|v| v.len())),
            ("tags", |st| tags_logic(st).map(|v| v.len())),
        ];
        for (name, query) in queries {
            let (d, st) = state();
            for i in 0..30 {
                std::fs::write(d.path().join(format!("n{i:02}.md")), format!("okapi {i} #work")).unwrap();
            }
            st.index().rebuild(&st.store).unwrap();
            let want = query(&st).unwrap();
            crate::appstate::damage_index(st.index_path.as_deref().unwrap());
            assert_eq!(query(&st).unwrap_or_else(|e| panic!("{name}: {e}")), want, "{name}");
            assert!(st.index_reset.load(std::sync::atomic::Ordering::SeqCst), "{name}: rebuilt");
        }
    }

    #[test]
    fn save_does_not_wait_for_index() {
        let (d, st) = state();
        let held = st.index(); // e.g. the launch rebuild holding the lock
        let r = save_logic(&st, "while rebuilding", None, false, &[], now()).unwrap();
        drop(held);
        assert_eq!(r.result.kind, SaveKind::Created);
        assert_eq!(md_files(d.path()), 1);
    }

    #[test]
    fn search_finds_saved_note_with_markers() {
        let (_d, st) = state();
        let r = save_logic(&st, "budget review", None, false, &[], now()).unwrap();
        index_saved(&st, &r.rel);
        let hits = search_logic(&st, "budg", 20).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("\u{2}budget\u{3}"), "{:?}", hits[0].snippet);
    }

    #[test]
    fn search_logic_knows_the_projects() {
        let (_d, st) = state();
        let r = save_logic(&st, "plans #jot", None, false, &[], now()).unwrap();
        index_saved(&st, &r.rel);
        let rule = ProjectRule { slug: "jot".into(), name: "Jot".into(), matches: "jot".into(), bundles: vec![], tag: Some("jot".into()) };
        *st.projects.write().unwrap() = Some(Arc::new(ProjectSet { rules: vec![rule], ..Default::default() }));
        assert_eq!(search_logic(&st, "project:jot on:today", 20).unwrap().len(), 1);
        assert!(search_logic(&st, "project:other", 20).unwrap().is_empty());
    }

    #[test]
    fn search_blank_query_is_empty() {
        let (_d, st) = state();
        let held = st.index(); // would deadlock if the index were touched
        assert!(search_logic(&st, "  ", 20).unwrap().is_empty());
        drop(held);
    }

    /// A blank needle lists nothing, as a blank search does.
    #[test]
    fn labels_logic_with_a_blank_needle_is_empty() {
        let (_d, st) = state();
        let r = save_logic(&st, "budget review", None, false, &[], now()).unwrap();
        index_saved(&st, &r.rel);
        assert_eq!(labels_logic(&st, "bdg", None, 10).unwrap().len(), 1);
        for blank in ["", " ", "\t"] {
            assert!(labels_logic(&st, blank, None, 10).unwrap().is_empty(), "{blank:?}");
        }
    }

    #[test]
    fn tags_logic_counts() {
        let (_d, st) = state();
        let base = now();
        for (i, t) in ["a #work", "b #work", "c #home"].iter().enumerate() {
            let r = save_logic(&st, t, None, false, &[], base + chrono::Duration::seconds(i as i64)).unwrap();
            index_saved(&st, &r.rel);
        }
        let tags = tags_logic(&st).unwrap();
        assert_eq!(tags.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), ["work", "home"]);
        assert_eq!(tags.iter().map(|t| t.count).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn save_rejects_empty() {
        let (_d, st) = state();
        assert!(save_logic(&st, "  \n", None, false, &[], now()).is_err());
    }

    #[test]
    fn an_empty_save_is_blocked_with_its_own_words() {
        use crate::error::{Cause, Kind, Op};
        let (_d, st) = state();
        let e = save_logic(&st, "  \n", None, false, &[], now()).unwrap_err();
        assert_eq!((e.op, e.cause, e.kind()), (Op::SaveNote, Cause::Empty, Kind::Blocked));
        assert_eq!(e.message(), "Can't save an empty note");
    }

    #[test]
    fn save_notices_follow_the_policy() {
        let note = NoteSummaryDto {
            id: Ulid::nil().to_string(),
            rel_path: "a.md".into(),
            created: "2026-11-08T09:05:00+00:00".into(),
            first_line: "a".into(),
            first_line_md: "a".into(),
            tags: vec![],
            has_attachments: false,
            picture_kinds: Default::default(),
            copy: false,
            downloading: false,
        };
        let hm = DateTime::parse_from_rfc3339(&note.created).unwrap().format("%H:%M").to_string();
        let (ok, meh) = (|t: &str| Notice::Success(t.into()), |t: &str| Notice::Degraded(t.into()));
        let save = |kind, screenshot_dropped| save_toast(&SaveResultDto { kind, note: note.clone(), screenshot_dropped });
        assert_eq!(save(SaveKind::Created, false), Notice::Saved);
        assert_eq!(save(SaveKind::Appended, false), ok(&format!("Added to {hm}")));
        assert_eq!(save(SaveKind::FallbackCreated, false), meh("Couldn't append · saved as a new note"));
        assert_eq!(save(SaveKind::Created, true), meh("Saved · no screenshot"));
        assert_eq!(save(SaveKind::FallbackCreated, true), meh("Couldn't append · saved as a new note · no screenshot"));
        let edit = |kind, target_missing, screenshot_dropped| {
            edit_toast(&EditResultDto { kind, note: Some(note.clone()), screenshot_dropped, target_missing })
        };
        assert_eq!(edit(EditKind::Saved, false, false), Some(Notice::Saved));
        assert_eq!(edit(EditKind::KeptBoth, false, false), Some(ok("Saved as a new note")));
        assert_eq!(edit(EditKind::FallbackCreated, true, false), Some(meh("Note was deleted · saved as a new note")));
        assert_eq!(edit(EditKind::FallbackCreated, false, false), Some(meh("Couldn't update that note · saved as a new note")));
        assert_eq!(edit(EditKind::KeptBoth, false, true), Some(meh("Saved as a new note · no screenshot")));
        assert_eq!(edit(EditKind::Conflict, false, false), None);
    }

    #[test]
    fn opening_a_missing_note_is_gone() {
        use crate::error::{Cause, Op};
        let (_d, st) = state();
        let e = open_note_by_id_logic(&st, "nope.md", None).unwrap_err();
        assert_eq!((e.op, e.cause), (Op::OpenNote, Cause::Gone));
        assert_eq!(e.notice(), Some(Notice::Blocked("Can't open that note · it was moved or deleted".into())));
    }

    /// The app on `<tempdir>/notes`, so the notes folder can be renamed away. Unix only: its index file is open in it,
    /// and Windows won't rename a folder with a file open in it.
    #[cfg(unix)]
    fn notes_state() -> (tempfile::TempDir, PathBuf, AppState) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        let st = AppState::open(notrino_core::Settings { root: root.clone(), ..Default::default() }).unwrap();
        (d, root, st)
    }

    #[cfg(unix)]
    #[test]
    fn saving_after_the_folder_was_renamed_is_blocked_and_makes_nothing() {
        use crate::error::{Cause, Kind};
        let (d, root, st) = notes_state();
        let first = save_logic(&st, "first", None, false, &[], now()).unwrap();
        std::fs::rename(&root, d.path().join("moved")).unwrap();
        let target = NoteRefDto { id: first.result.note.id.clone(), rel_path: first.result.note.rel_path.clone() };
        for (what, to) in [("new", None), ("append", Some(&target))] {
            let e = save_logic(&st, &format!("after {what}"), to, false, &[], now()).unwrap_err();
            assert_eq!((e.cause, e.kind()), (Cause::Unavailable, Kind::Blocked), "{what}: {e}");
            assert_eq!(e.message(), "Notes folder isn't available · text kept here", "{what}");
        }
        assert!(!root.exists(), "the notes folder is never made again");
    }

    /// Copies the folder `from` to `to` (made here): files and folders.
    #[cfg(unix)]
    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if e.file_type().unwrap().is_dir() {
                copy_tree(&src, &dst);
            } else {
                std::fs::copy(&src, &dst).unwrap();
            }
        }
    }

    /// A remount can give the notes folder a new device number; a copy put back at its path stands in for that here.
    /// Its id file (written at open) names it, so saves and draft writes go on without a relaunch. Another folder at
    /// the path, without the id, stays unavailable.
    #[cfg(unix)]
    #[test]
    fn saving_after_the_folder_is_remounted_goes_on() {
        let (d, root, st) = notes_state();
        save_logic(&st, "first", None, false, &[], now()).unwrap();
        let away = d.path().join("away");
        std::fs::rename(&root, &away).unwrap();
        copy_tree(&away, &root);
        let saved = save_logic(&st, "after the remount", None, false, &[], now()).unwrap();
        assert!(root.join(&saved.rel).is_file());
        assert!(matches!(draft_autosave_logic(&st, "typing", None, None, None), Kept::Folder));
        std::fs::rename(&root, d.path().join("copy")).unwrap();
        std::fs::create_dir_all(root.join(notrino_core::hidden::DIR)).unwrap();
        let e = save_logic(&st, "into another folder", None, false, &[], now()).unwrap_err();
        assert_eq!(e.message(), "Notes folder isn't available · text kept here");
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_note_while_the_folder_is_gone_says_the_folder_is_unavailable() {
        use crate::error::{Cause, Op};
        let (d, root, st) = notes_state();
        let saved = save_logic(&st, "first", None, false, &[], now()).unwrap();
        index_saved(&st, &saved.rel);
        std::fs::rename(&root, d.path().join("moved")).unwrap();
        let note = &saved.result.note;
        for id in [None, Some(note.id.as_str())] {
            let e = open_note_by_id_logic(&st, &note.rel_path, id).unwrap_err();
            assert_eq!((e.op, e.cause), (Op::OpenNote, Cause::Unavailable), "{id:?}: {e}");
            assert_eq!(e.notice(), Some(Notice::Blocked("Notes folder isn't available · try again when it's back".into())));
        }
        assert!(!root.exists());
    }

    /// This computer's drafts folder refuses writes (read-only here): a keep waits in memory, a dismiss is kept nowhere,
    /// and the next draft write once it takes them writes what waits. Run as root, the mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn a_draft_the_data_folder_refuses_waits_in_memory() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, st) = state();
        let dir = st.data_home.join("drafts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let enforced = std::fs::write(dir.join("probe"), "").is_err();
        let kept = keep_draft_logic(&st, "typing", None, None, None, now());
        let dismissed = dismiss_logic(&st, Some("more"), None, None, None, None, &[], now());
        let unsaved: Vec<String> = st.unsaved.lock().unwrap().iter().map(|u| u.text.clone()).collect();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        if !enforced {
            return;
        }
        let Kept::Nowhere(e) = &kept else { panic!("{kept:?}") };
        assert_eq!(e.op, Op::KeepDraftNowhere, "{e}");
        assert_eq!(kept.notice(), Some(Notice::DraftBlocked("Draft couldn't be saved anywhere · text kept here".into())));
        assert!(matches!(dismissed.kept, Kept::Nowhere(_)) && dismissed.entry.is_none(), "{dismissed:?}");
        assert_eq!(unsaved, ["typing"]);
        assert_eq!(retry_unsaved(&st), 0, "written once the folder takes it");
        let texts: Vec<String> = st.drafts.list().unwrap().iter().map(|d| d.text.trim().to_string()).collect();
        assert_eq!(texts, ["typing"]);
    }

    /// Any draft write tries the drafts waiting in memory first, once the drafts folder takes them.
    #[test]
    fn a_draft_write_tries_the_drafts_waiting_in_memory_first() {
        let (_d, st) = state();
        st.refuse_drafts();
        let kept = keep_draft_logic(&st, "half edit", None, None, None, now());
        assert!(!kept.safe(), "{kept:?}");
        assert!(matches!(keep_draft_logic(&st, "second", None, None, None, now()), Kept::Nowhere(_)));
        assert_eq!(st.unsaved.lock().unwrap().len(), 2);
        st.allow_drafts();
        assert!(matches!(draft_autosave_logic(&st, "typing", None, None, None), Kept::Folder));
        assert!(st.unsaved.lock().unwrap().is_empty());
        let mut texts: Vec<String> = st.drafts.list().unwrap().iter().map(|d| d.text.trim().to_string()).collect();
        texts.sort();
        assert_eq!(texts, ["half edit", "second"]);
    }

    /// The draft writer (`AppState::draft_writer`, started here) tries the drafts waiting in memory first, as any draft
    /// write does, then writes what was handed.
    #[test]
    fn the_writer_tries_the_drafts_waiting_in_memory_first() {
        let (_d, st) = state();
        let st = Arc::new(st);
        st.draft_writer.start(&st);
        st.refuse_drafts();
        assert!(!keep_draft_logic(&st, "x", None, None, None, now()).safe());
        st.allow_drafts();
        assert!(hand_draft_logic(&st, "y", None, None, None).is_none(), "the writer's thread writes it");
        assert!(st.draft_writer.flush(Duration::from_millis(1500)));
        assert!(st.unsaved.lock().unwrap().is_empty());
        let texts: Vec<String> = st.drafts.list().unwrap().iter().map(|d| d.text.trim().to_string()).collect();
        assert_eq!(texts, ["x"]);
        assert!(std::fs::read_to_string(st.drafts_dir().join("draft.md")).unwrap().contains('y'));
    }

    /// Blank text while drafts wait in memory hands nothing, not even a clear: the current draft may be their last copy
    /// on disk.
    #[test]
    fn a_blank_handover_while_drafts_wait_hands_nothing() {
        let (_d, st) = state();
        st.drafts.save_current("typing", None, DraftMode::New, None).unwrap();
        st.refuse_drafts();
        assert!(!keep_draft_logic(&st, "kept", None, None, None, now()).safe());
        st.allow_drafts();
        assert!(hand_draft_logic(&st, " ", None, None, None).is_none());
        assert!(!st.drafts.write_handed().unwrap(), "nothing was handed");
        assert_eq!(st.unsaved.lock().unwrap().len(), 1, "and the writer never ran");
        assert!(std::fs::read_to_string(st.drafts_dir().join("draft.md")).unwrap().contains("typing"));
    }

    /// A save that lands drops the draft of its text waiting in memory even while a retry of them runs (its lock held
    /// here, as the draft writer's retry holds it): nothing then waits for text the note has.
    #[test]
    fn a_waiting_draft_the_note_has_is_forgotten_during_a_retry() {
        let (_d, st) = state();
        let id = Ulid::new().to_string();
        let target = NoteRefDto { id: id.clone(), rel_path: "a.md".into() };
        let u = Unsaved { text: "sent".into(), target: Some(target), mode: DraftMode::Edit, base_hash: None };
        st.unsaved.lock().unwrap().push(u);
        let retry = st.unsaved_retry.lock().unwrap();
        assert!(forget_unsaved(&st, "sent", &id, DraftMode::Edit));
        drop(retry);
        assert!(st.unsaved.lock().unwrap().is_empty());
    }

    /// Draft writes run on the calling thread, in this computer's data folder: a notes folder that stops answering (held
    /// here) never holds them up, and nothing of them goes to the I/O worker.
    #[test]
    fn draft_writes_never_wait_on_the_notes_folder() {
        let (_d, mut st) = state();
        st.timeouts.draft = Duration::from_millis(20);
        let hold = st.io.hold();
        assert!(matches!(draft_autosave_logic(&st, "typing", None, None, None), Kept::Folder));
        let r = dismiss_logic(&st, Some("typing more"), None, None, None, None, &[], now());
        assert!(matches!(r.kept, Kept::Folder), "{r:?}");
        let id = r.entry.expect("an entry");
        assert_eq!(take_draft_logic(&st, id, now()).unwrap().unwrap().text.trim(), "typing more");
        let kept = keep_draft_at_logic(&st, "kept", None, None, None, None, now());
        discard_draft_logic(&st, kept.1.expect("an entry"));
        assert!(st.drafts.list().unwrap().is_empty());
        assert_eq!(st.io.queued(), 0, "nothing went to the worker");
        drop(hold);
    }

    /// A sent write that panics lands as its op's error, cause `Other`; the worker goes on.
    #[test]
    fn a_save_job_that_panics_lands_as_an_error() {
        let (_d, mut st) = state();
        st.io = crate::io_worker::IoWorker::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let sent = send_save_as(&st, Op::TagNote, || -> Result<(), AppError> { panic!("a write that panics") }).unwrap();
        sent.then(move |r| tx.send(r).unwrap());
        let e = rx.recv_timeout(Duration::from_secs(10)).expect("it lands").unwrap_err();
        assert_eq!((e.op, e.cause), (Op::TagNote, Cause::Other));
        assert_eq!(send_save(&st, || Ok(5)).unwrap().wait().unwrap(), 5, "the worker goes on");
    }

    /// Waiting for the writes sent earlier is bounded: with the worker not answering (held here), it gives up after
    /// `timeouts.save` and goes on, and it goes on while the worker is stalled (its marker refused).
    #[test]
    fn waiting_for_earlier_writes_gives_up_at_its_limit() {
        let (_d, mut st) = state();
        st.timeouts.save = Duration::from_millis(20);
        let hold = st.io.hold();
        let _first = send_save(&st, || Ok(1)).unwrap();
        let t = Instant::now();
        wait_for_io_sent(&st);
        assert!(t.elapsed() >= Duration::from_millis(20), "it waited");
        assert!(st.io.stalled());
        wait_for_io_sent(&st);
        drop(hold);
        st.io.settle();
    }

    /// While a write is out past its limit, a new one is refused at once with its op's stalled error, and never runs.
    #[test]
    fn a_save_refused_while_stalled_is_the_ops_stalled_error() {
        let (_d, mut st) = state();
        st.timeouts.save = Duration::from_millis(20);
        let hold = st.io.hold();
        let first = send_save(&st, || Ok(1)).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let r = ran.clone();
        let job = move || {
            r.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        let Err(e) = send_save_as(&st, Op::PinNote, job) else { panic!("not refused") };
        assert_eq!((e.op, e.cause), (Op::PinNote, Cause::Stalled));
        assert_eq!(e.message(), "Notes folder isn't responding · note not pinned");
        drop(hold);
        assert_eq!(first.wait().unwrap(), 1);
        st.io.settle();
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// `poll_stalled` runs a listed line once it is due and its job hasn't arrived; one whose job arrived is forgotten,
    /// and one not due yet waits for a later poll.
    #[test]
    fn poll_stalled_shows_only_what_is_due_and_not_arrived() {
        use crate::io_worker::Late;
        let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let show = |name: &'static str| {
            let s = shown.clone();
            move || s.borrow_mut().push(name)
        };
        let (due, _p1) = Late::<()>::promised();
        let (landed, p2) = Late::<()>::promised();
        let (later, _p3) = Late::<()>::promised();
        when_stalled(due.arrived(), Duration::ZERO, show("due"));
        when_stalled(landed.arrived(), Duration::ZERO, show("landed"));
        when_stalled(later.arrived(), Duration::from_millis(200), show("later"));
        p2.keep(());
        std::thread::sleep(Duration::from_millis(5));
        poll_stalled();
        assert_eq!(*shown.borrow(), ["due"]);
        assert!(stalls_listed(), "the later one waits");
        poll_stalled();
        assert_eq!(*shown.borrow(), ["due"], "each shows once");
        std::thread::sleep(Duration::from_millis(200));
        poll_stalled();
        assert_eq!(*shown.borrow(), ["due", "later"]);
        assert!(!stalls_listed());
    }

    #[test]
    fn a_save_clears_the_current_draft_holding_its_text() {
        let (d, st) = state();
        st.drafts.save_current("typing", None, DraftMode::New, None).unwrap();
        save_logic(&st, "typing", None, false, &[], now()).unwrap();
        assert_eq!(st.drafts.count().unwrap(), 0);
        // Only a current draft holding the text saved: newer text typed while a save ran stays.
        st.drafts.save_current("typed on", None, DraftMode::New, None).unwrap();
        let first = save_logic(&st, "first", None, false, &[], now()).unwrap();
        assert_eq!(st.drafts.count().unwrap(), 1, "another text's current draft stays");
        let t = NoteRefDto { id: first.result.note.id.clone(), rel_path: first.result.note.rel_path.clone() };
        let hash = open_note_logic(&st, &t.rel_path).unwrap().base_hash;
        st.drafts.save_current("first, edited", Some(&to_note_ref(&t).unwrap()), DraftMode::Edit, Some(&hash)).unwrap();
        save_edit_logic(&st, Some(&t), &hash, "first, edited", false, Resolve::None, now()).unwrap();
        assert_eq!(st.drafts.count().unwrap(), 0, "an edit save too");
        assert_eq!(md_files(d.path()), 2);
    }

    #[test]
    fn duplicate_save_is_suppressed() {
        let (d, st) = state();
        let a = save_logic(&st, "hello #x", None, false, &[], now()).unwrap();
        let b = save_logic(&st, "hello #x", None, false, &[], now()).unwrap();
        assert!(!a.duplicate && b.duplicate);
        assert_eq!(a.result.note.id, b.result.note.id);
        assert_eq!(a.result.kind, SaveKind::Created);
        assert_eq!(md_files(d.path()), 1);
        let c = save_logic(&st, "other", None, false, &[], now()).unwrap();
        assert!(!c.duplicate);
        assert_eq!(md_files(d.path()), 2);
    }

    #[test]
    fn concurrent_saves_serialize() {
        let (d, st) = state();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| save_logic(&st, "same text", None, false, &[], now()).unwrap());
            }
        });
        assert_eq!(md_files(d.path()), 1);
    }

    #[test]
    fn recent_logic_pages_by_cursor() {
        let (_d, st) = state();
        let base = now();
        for i in 0..120 {
            let r = save_logic(&st, &format!("note {i}"), None, false, &[], base + chrono::Duration::seconds(i)).unwrap();
            index_saved(&st, &r.rel);
        }
        let mut seen = std::collections::HashSet::new();
        let mut cur: Option<CursorDto> = None;
        let mut sizes = vec![];
        let mut last_created = String::new();
        loop {
            let page = recent_logic(&st, cur.as_ref(), 50).unwrap();
            if page.is_empty() {
                break;
            }
            sizes.push(page.len());
            for n in &page {
                assert!(seen.insert(n.id.clone()), "duplicate");
                assert!(last_created.is_empty() || n.created <= last_created, "newest first");
                last_created = n.created.clone();
            }
            let l = page.last().unwrap();
            cur = Some(CursorDto { created: l.created.clone(), id: l.id.clone() });
        }
        assert_eq!(sizes, vec![50, 50, 20]);
        let first = recent_logic(&st, None, 3).unwrap();
        assert_eq!(first[0].first_line, "note 119");
    }

    #[test]
    fn a_refused_append_falls_back_and_leaves_the_file_alone() {
        let (d, st) = state();
        let src = "---\ntags: \"a,\nb: c\"\n---\nx\n";
        std::fs::create_dir_all(d.path().join("Inbox")).unwrap();
        std::fs::write(d.path().join("Inbox/odd.md"), src).unwrap();
        let id = st.parse_file(Path::new("Inbox/odd.md")).unwrap().id;
        let t = NoteRefDto { id: id.to_string(), rel_path: "Inbox/odd.md".into() };
        let r = save_logic(&st, "more #new", Some(&t), false, &[], now()).unwrap();
        assert_eq!(r.result.kind, SaveKind::FallbackCreated);
        assert_eq!(std::fs::read_to_string(d.path().join("Inbox/odd.md")).unwrap(), src);
    }

    #[test]
    fn an_append_to_a_note_that_is_not_utf8_becomes_a_new_note() {
        let (d, st) = state();
        let bytes = b"---\ntags: [a]\n---\nLatin-1 caf\xe9\n".to_vec();
        std::fs::write(d.path().join("odd.md"), &bytes).unwrap();
        let t = NoteRefDto { id: notrino_core::note::derived_id(Path::new("odd.md")).to_string(), rel_path: "odd.md".into() };
        let r = save_logic(&st, "keep me", Some(&t), false, &[], now()).unwrap();
        assert_eq!(r.result.kind, SaveKind::FallbackCreated);
        assert_eq!(std::fs::read(d.path().join("odd.md")).unwrap(), bytes, "the file is left alone");
        assert!(std::fs::read_to_string(d.path().join(&r.rel)).unwrap().contains("keep me"), "the text is saved");
    }

    #[test]
    fn append_and_fallback() {
        let (d, st) = state();
        let a = save_logic(&st, "first", None, false, &[], now()).unwrap().result;
        let t = NoteRefDto { id: a.note.id.clone(), rel_path: a.note.rel_path.clone() };
        let b = save_logic(&st, "more", Some(&t), false, &[], now()).unwrap().result;
        assert_eq!(b.kind, SaveKind::Appended);
        assert_eq!(b.note.id, a.note.id);
        let gone = NoteRefDto { id: Ulid::new().to_string(), rel_path: "2020/01/01/nope.md".into() };
        let c = save_logic(&st, "orphan", Some(&gone), false, &[], now()).unwrap();
        assert_eq!(c.result.kind, SaveKind::FallbackCreated);
        assert_eq!(md_files(d.path()), 2);
        assert!(st.index().recent(None, 10).unwrap().is_empty(), "save_logic must not touch the index");
        index_saved(&st, Path::new(&a.note.rel_path));
        index_saved(&st, &c.rel);
        assert_eq!(st.index().recent(None, 10).unwrap().len(), 2);
    }

    #[test]
    fn save_toast_wording() {
        let (_d, st) = state();
        let a = save_logic(&st, "first", None, false, &[], now()).unwrap().result;
        assert_eq!(save_toast(&a), Notice::Saved);
        let t = NoteRefDto { id: a.note.id.clone(), rel_path: a.note.rel_path.clone() };
        let b = save_logic(&st, "more", Some(&t), false, &[], now()).unwrap().result;
        let created = DateTime::parse_from_rfc3339(&a.note.created).unwrap().with_timezone(&Local);
        assert_eq!(save_toast(&b), Notice::Success(format!("Added to {}", created.format("%H:%M"))));
        let fb = SaveResultDto { kind: SaveKind::FallbackCreated, ..b };
        assert_eq!(save_toast(&fb), Notice::Degraded("Couldn't append · saved as a new note".into()));
    }

    #[test]
    fn dismiss_with_final_text_keeps_it() {
        let (_d, st) = state();
        st.drafts.save_current("stale", None, notrino_core::drafts::DraftMode::New, None).unwrap();
        assert!(dismiss_logic(&st, Some("final text"), None, None, None, None, &[], now()).entry.is_some());
        let drafts = st.drafts.list().unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].text.trim(), "final text");
        // Whitespace-only final text clears instead of keeping a draft.
        st.drafts.save_current("stale", None, notrino_core::drafts::DraftMode::New, None).unwrap();
        assert!(dismiss_logic(&st, Some("   "), None, None, None, None, &[], now()).entry.is_none());
        // No text given: dismisses whatever was autosaved.
        st.drafts.save_current("autosaved", None, notrino_core::drafts::DraftMode::New, None).unwrap();
        assert!(dismiss_logic(&st, None, None, None, None, None, &[], now()).entry.is_some());
    }

    fn shot_state() -> (tempfile::TempDir, AppState) {
        let (d, mut st) = state();
        st.capturer = std::sync::Arc::new(crate::capture::fakes::FakeCapture::granted());
        st.ocr = std::sync::Arc::new(crate::capture::fakes::FakeOcr("marigold".into()));
        (d, st)
    }

    fn grab(st: &AppState) {
        st.shots.capture(&*st.capturer, false, now()).unwrap();
    }

    #[test]
    fn save_with_screenshot_attaches() {
        let (d, st) = shot_state();
        grab(&st);
        let r = save_logic(&st, "look at this", None, true, &[], now()).unwrap();
        assert!(!r.result.screenshot_dropped);
        let n = st.store.read(&r.rel).unwrap();
        assert_eq!(n.attachments.len(), 1);
        let png = std::fs::read(st.store.attachment_path(&r.rel, &n.attachments[0].file).unwrap()).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert!(r.result.note.has_attachments);
        assert!(st.shots.take(Duration::ZERO).is_none(), "consumed");
        assert_eq!(md_files(d.path()), 1);
    }

    #[test]
    fn save_with_screenshot_none_available_saves_text() {
        let (_d, st) = shot_state();
        let r = save_logic(&st, "just text", None, true, &[], now()).unwrap();
        assert!(r.result.screenshot_dropped);
        assert!(st.store.read(&r.rel).unwrap().attachments.is_empty());
        assert_eq!(save_toast(&r.result), Notice::Degraded("Saved · no screenshot".into()));
    }

    #[test]
    fn screenshot_only_save() {
        let (_d, st) = shot_state();
        grab(&st);
        let r = save_logic(&st, "", None, true, &[], now()).unwrap();
        assert_eq!(r.result.kind, SaveKind::Created);
        assert_eq!(st.store.read(&r.rel).unwrap().attachments.len(), 1);
        // A double-press is the duplicate guard's business; with nothing to save it's an error.
        assert!(save_logic(&st, "", None, true, &[], now()).unwrap().duplicate);
        let (_d2, st2) = shot_state();
        assert!(save_logic(&st2, "", None, true, &[], now()).is_err());
        assert!(save_logic(&st, "", None, false, &[], now()).is_err());
    }

    // Unix only: it removes the notes folder with the rig's index open in it; Windows can't remove a file still open.
    #[cfg(unix)]
    #[test]
    fn failed_save_returns_shot() {
        let (_d, st) = shot_state();
        grab(&st);
        std::fs::remove_dir_all(st.store.root()).unwrap();
        std::fs::write(st.store.root(), b"file in the way").unwrap();
        assert!(save_logic(&st, "x", None, true, &[], now()).is_err());
        assert!(st.shots.take(Duration::ZERO).is_some());
    }

    /// A save given its screenshot taken already writes that one; one that repeats the last puts it back, pending, as a
    /// screenshot a save never took stays.
    #[test]
    fn a_save_given_its_screenshot_writes_it_and_a_repeat_puts_it_back() {
        let (_d, st) = shot_state();
        grab(&st);
        let first = save_shot_logic(&st, "x", None, SaveShot::Taken(st.shots.take_gen(Duration::ZERO)), &[], now()).unwrap();
        assert!(first.shot && !first.result.screenshot_dropped);
        grab(&st);
        let again = save_shot_logic(&st, "x", None, SaveShot::Taken(st.shots.take_gen(Duration::ZERO)), &[], now()).unwrap();
        assert!(again.duplicate);
        assert!(st.shots.take(Duration::ZERO).is_some(), "pending again");
    }

    #[test]
    fn duplicate_key_includes_screenshot() {
        let (d, st) = shot_state();
        let a = save_logic(&st, "same", None, false, &[], now()).unwrap();
        grab(&st);
        let b = save_logic(&st, "same", None, true, &[], now()).unwrap();
        assert!(!a.duplicate && !b.duplicate);
        assert_eq!(md_files(d.path()), 2);
    }

    /// The same text with other pictures is a new save, never a repeat of the last; the same pictures again within the
    /// window are.
    #[test]
    fn duplicate_key_includes_pictures() {
        let (d, st) = state();
        let pasted = |b: &[u8]| PictureSource::Pasted { bytes: Arc::new(b.to_vec()), ext: "png".into() };
        let a = save_logic(&st, "same", None, false, &[], now()).unwrap();
        let b = save_logic(&st, "same", None, false, &[pasted(b"one")], now()).unwrap();
        let c = save_logic(&st, "same", None, false, &[pasted(b"two")], now()).unwrap();
        assert!(!a.duplicate && !b.duplicate && !c.duplicate);
        assert!(save_logic(&st, "same", None, false, &[pasted(b"two")], now()).unwrap().duplicate);
        assert_eq!(md_files(d.path()), 3);
    }

    #[test]
    fn dismiss_with_screenshot_then_take_draft_restores_pending() {
        let (_d, st) = shot_state();
        grab(&st);
        let png = st.shots.take(Duration::ZERO).unwrap().png.clone();
        assert!(dismiss_logic(&st, Some("draft"), None, None, None, Some(&png), &[], now()).entry.is_some());
        let list = st.drafts.list().unwrap();
        assert!(DraftDto::from(&list[0]).has_screenshot);
        let dto = take_draft_logic(&st, list[0].id, now()).unwrap().unwrap();
        assert!(dto.screenshot.unwrap().thumb.starts_with("data:image/png;base64,"));
        assert!(st.shots.take(Duration::ZERO).is_some());
    }

    #[test]
    fn capture_logic_maps_errors() {
        let (_d, mut st) = shot_state();
        let mut c = crate::capture::fakes::FakeCapture::granted();
        *c.perm.lock().unwrap() = crate::platform::Permission::Denied;
        c.after_request = crate::platform::Permission::Denied;
        st.capturer = std::sync::Arc::new(c);
        assert_eq!(capture_logic(&st, false, now()).unwrap_err(), CaptureError::NeedsPermission);
    }

    #[test]
    fn new_note_gets_app_context_append_does_not() {
        let (d, st) = state();
        st.show_ctx.begin(1);
        st.show_ctx.set(1, notrino_core::note::AppContext { app: "PyCharm".into(), bundle: Some("com.jetbrains.pycharm".into()), window: None });
        let a = save_logic(&st, "first", None, false, &[], now()).unwrap();
        let t = NoteRefDto { id: a.result.note.id.clone(), rel_path: a.result.note.rel_path.clone() };
        let first = std::fs::read_to_string(d.path().join(&a.result.note.rel_path)).unwrap();
        assert!(first.contains("app_context:") && first.contains("PyCharm"), "{first}");
        st.show_ctx.begin(2);
        st.show_ctx.set(2, notrino_core::note::AppContext { app: "Safari".into(), bundle: None, window: None });
        save_logic(&st, "more", Some(&t), false, &[], now()).unwrap();
        let after = std::fs::read_to_string(d.path().join(&a.result.note.rel_path)).unwrap();
        assert!(after.contains("PyCharm") && !after.contains("Safari"), "{after}");
    }

    #[test]
    fn save_before_lookup_completes_has_no_stale_context() {
        let (d, st) = state();
        st.show_ctx.begin(1);
        st.show_ctx.set(1, notrino_core::note::AppContext { app: "Old".into(), bundle: None, window: None });
        st.show_ctx.begin(2); // new show; lookup not finished yet
        let a = save_logic(&st, "quick", None, false, &[], now()).unwrap();
        let f = std::fs::read_to_string(d.path().join(&a.result.note.rel_path)).unwrap();
        assert!(!f.contains("app_context") && !f.contains("Old"), "{f}");
    }

    // ---- Plan 2.5 Task 3: open_note / save_edit ----

    fn made(st: &AppState, body: &str) -> (NoteRefDto, String) {
        let r = save_logic(st, body, None, false, &[], now()).unwrap();
        index_saved(st, &r.rel);
        let rel = r.result.note.rel_path.clone();
        (NoteRefDto { id: r.result.note.id.clone(), rel_path: rel.clone() }, rel)
    }

    fn edit(st: &AppState, t: &NoteRefDto, hash: &str, body: &str, shot: bool, resolve: Resolve) -> Result<EditSaved, AppError> {
        save_edit_logic(st, Some(t), hash, body, shot, resolve, now())
    }

    #[test]
    fn open_note_returns_body_and_hash() {
        let (_d, st) = state();
        let (_t, rel) = made(&st, "hello #x\nsecond");
        let o = open_note_logic(&st, &rel).unwrap();
        assert!(o.editable);
        assert!(o.body.contains("second"));
        assert_eq!(o.base_hash.len(), 64);
        assert_eq!(o.note.rel_path, rel);
        let v = serde_json::to_value(&o).unwrap();
        assert!(v.get("baseHash").is_some() && v["note"].get("relPath").is_some());
    }

    #[test]
    fn open_note_invalid_front_matter_not_editable() {
        let (d, st) = state();
        std::fs::write(d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let o = open_note_logic(&st, "bad.md").unwrap();
        assert!(!o.editable);
        assert!(o.body.contains("body text"));
        assert!(open_note_logic(&st, "../x.md").is_err());
        assert!(open_note_logic(&st, "nope.md").is_err());
    }

    #[test]
    fn save_edit_saved_updates_body() {
        let (d, st) = state();
        let (t, rel) = made(&st, "old body #a");
        let o = open_note_logic(&st, &rel).unwrap();
        let r = edit(&st, &t, &o.base_hash, "new body #b", false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        assert_eq!(r.result.note.as_ref().unwrap().id, t.id);
        let f = std::fs::read_to_string(d.path().join(&rel)).unwrap();
        assert!(f.contains("new body #b") && !f.contains("old body"), "{f}");
        assert_eq!(serde_json::to_value(EditKind::KeptBoth).unwrap(), "kept_both");
        assert_eq!(serde_json::to_value(EditKind::FallbackCreated).unwrap(), "fallback_created");
    }

    #[test]
    fn save_edit_conflict_writes_nothing_and_returns_conflict() {
        let (d, st) = state();
        let (t, rel) = made(&st, "old");
        let o = open_note_logic(&st, &rel).unwrap();
        save_logic(&st, "elsewhere", Some(&t), false, &[], now()).unwrap(); // changes the file
        let before = std::fs::read(d.path().join(&rel)).unwrap();
        let r = edit(&st, &t, &o.base_hash, "mine", false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::Conflict);
        assert!(r.result.note.is_none());
        assert_eq!(std::fs::read(d.path().join(&rel)).unwrap(), before);
        assert_eq!(md_files(d.path()), 1);
    }

    #[test]
    fn save_edit_overwrite_after_conflict() {
        let (d, st) = state();
        let (t, rel) = made(&st, "old");
        let o = open_note_logic(&st, &rel).unwrap();
        save_logic(&st, "elsewhere", Some(&t), false, &[], now()).unwrap();
        assert_eq!(edit(&st, &t, &o.base_hash, "mine", false, Resolve::None).unwrap().result.kind, EditKind::Conflict);
        save_logic(&st, "landed after the conflict", Some(&t), false, &[], now()).unwrap();
        let r = edit(&st, &t, &o.base_hash, "mine", false, Resolve::Overwrite).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        let f = std::fs::read_to_string(d.path().join(&rel)).unwrap();
        assert!(f.contains("mine") && !f.contains("elsewhere") && !f.contains("landed after"), "{f}");
    }

    #[test]
    fn save_edit_keep_both_creates_note_with_fm_only_tags() {
        let (d, st) = state();
        let (t, rel) = made(&st, "orig #inline");
        // add a front-matter-only tag by hand
        let p = d.path().join(&rel);
        let f = std::fs::read_to_string(&p).unwrap();
        assert!(f.contains("tags: [inline]"), "{f}");
        std::fs::write(&p, f.replacen("tags: [inline]", "tags: [inline, ext]", 1)).unwrap();
        let o = open_note_logic(&st, &rel).unwrap();
        std::fs::write(&p, std::fs::read_to_string(&p).unwrap() + "\nsync edit\n").unwrap();
        let before = std::fs::read(&p).unwrap();
        st.show_ctx.begin(1);
        st.show_ctx.set(1, notrino_core::note::AppContext { app: "PyCharm".into(), bundle: None, window: None });
        let r = edit(&st, &t, &o.base_hash, "my text #mine", false, Resolve::KeepBoth).unwrap();
        assert_eq!(r.result.kind, EditKind::KeptBoth);
        let n = r.result.note.unwrap();
        assert_ne!(n.id, t.id);
        assert_eq!(std::fs::read(&p).unwrap(), before, "original untouched");
        assert_eq!(md_files(d.path()), 2);
        let nf = std::fs::read_to_string(d.path().join(&n.rel_path)).unwrap();
        let fm_end = nf[3..].find("---").unwrap();
        let fm = &nf[..fm_end + 3];
        assert!(fm.contains("ext") && fm.contains("mine") && !fm.contains("inline"), "{nf}");
        assert!(!nf[fm_end + 6..].contains("ext,") && !nf[fm_end + 6..].contains("#ext"), "body must not carry the tag: {nf}");
        assert!(fm.contains("app_context:") && fm.contains("PyCharm"), "the panel's new note has its show's app: {nf}");
    }

    #[test]
    fn save_edit_missing_target_fallback_created() {
        let (d, st) = state();
        let (t, rel) = made(&st, "doomed");
        let o = open_note_logic(&st, &rel).unwrap();
        std::fs::remove_file(d.path().join(&rel)).unwrap();
        let r = edit(&st, &t, &o.base_hash, "rescued text", false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::FallbackCreated);
        let n = r.result.note.clone().unwrap();
        assert!(std::fs::read_to_string(d.path().join(&n.rel_path)).unwrap().contains("rescued text"));
        assert_eq!(edit_toast(&r.result), Some(Notice::Degraded("Note was deleted · saved as a new note".into())));
    }

    #[test]
    fn save_edit_moved_note_found_by_id() {
        let (d, st) = state();
        let (t, rel) = made(&st, "movable");
        let o = open_note_logic(&st, &rel).unwrap();
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md")); // what the watcher does
        let r = edit(&st, &t, &o.base_hash, "edited after move", false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved, "{:?}", r.result);
        assert_eq!(r.result.note.unwrap().rel_path, "elsewhere/moved.md");
        assert_eq!(md_files(d.path()), 1);
    }

    #[test]
    fn open_note_follows_moved_note_by_id() {
        let (d, st) = state();
        let (t, rel) = made(&st, "movable body");
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        assert!(open_note_logic(&st, &rel).is_err(), "no id: no fallback");
        let o = open_note_by_id_logic(&st, &rel, Some(&t.id)).unwrap();
        assert_eq!(o.note.rel_path, "elsewhere/moved.md");
        assert!(o.body.contains("movable body"));
        std::fs::remove_file(d.path().join("elsewhere/moved.md")).unwrap();
        assert!(open_note_by_id_logic(&st, &rel, Some(&t.id)).is_err());
    }

    #[test]
    fn edit_toast_fallback_wording_by_cause() {
        let (d, st) = state();
        let (t, rel) = made(&st, "doomed");
        let o = open_note_logic(&st, &rel).unwrap();
        // Unusable target (id on disk differs): not "deleted".
        let (t2, rel2) = made(&st, "other");
        let o2 = open_note_logic(&st, &rel2).unwrap();
        let wrong = NoteRefDto { id: t.id.clone(), rel_path: rel2 };
        let _ = t2;
        let r = edit(&st, &wrong, &o2.base_hash, "rescued one", false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::FallbackCreated);
        assert_eq!(edit_toast(&r.result), Some(Notice::Degraded("Couldn't update that note · saved as a new note".into())));
        // Deleted target.
        std::fs::remove_file(d.path().join(&rel)).unwrap();
        let r = edit(&st, &t, &o.base_hash, "rescued two", false, Resolve::None).unwrap();
        assert_eq!(edit_toast(&r.result), Some(Notice::Degraded("Note was deleted · saved as a new note".into())));
    }

    #[test]
    fn save_edit_with_screenshot() {
        let (_d, st) = shot_state();
        let (t, rel) = made(&st, "text");
        let o = open_note_logic(&st, &rel).unwrap();
        grab(&st);
        let r = edit(&st, &t, &o.base_hash, "text edited", true, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        assert!(!r.result.screenshot_dropped && r.result.note.unwrap().has_attachments);
        assert_eq!(st.store.read(Path::new(&rel)).unwrap().attachments.len(), 1);
        assert!(st.shots.take(Duration::ZERO).is_none());
        // none available: text saves, flagged
        let o2 = open_note_logic(&st, &rel).unwrap();
        let r2 = edit(&st, &t, &o2.base_hash, "text edited again", true, Resolve::None).unwrap();
        assert!(r2.result.screenshot_dropped);
        // conflict puts the shot back
        grab(&st);
        let c = edit(&st, &t, &o.base_hash, "stale", true, Resolve::None).unwrap();
        assert_eq!(c.result.kind, EditKind::Conflict);
        assert!(st.shots.take(Duration::ZERO).is_some(), "shot kept after conflict");
    }

    #[test]
    fn double_edit_save_is_a_duplicate_not_a_conflict() {
        let (_d, st) = state();
        let (t, rel) = made(&st, "x");
        let o = open_note_logic(&st, &rel).unwrap();
        let a = edit(&st, &t, &o.base_hash, "y", false, Resolve::None).unwrap();
        let b = edit(&st, &t, &o.base_hash, "y", false, Resolve::None).unwrap();
        assert!(!a.duplicate && b.duplicate);
        assert_eq!(b.result.kind, EditKind::Saved);
    }

    #[test]
    fn dismiss_edit_draft_keeps_mode_and_hash() {
        use notrino_core::drafts::DraftMode;
        let (_d, st) = state();
        let t = NoteRefDto { id: Ulid::new().to_string(), rel_path: "a.md".into() };
        assert!(dismiss_logic(&st, Some("edited"), Some(&t), Some(DraftMode::Edit), Some("abc123"), None, &[], now()).entry.is_some());
        let d = st.drafts.list().unwrap().remove(0);
        assert_eq!((d.mode, d.base_hash.as_deref()), (DraftMode::Edit, Some("abc123")));
        let dto = serde_json::to_value(DraftDto::from(&d)).unwrap();
        assert_eq!((dto["mode"].as_str(), dto["baseHash"].as_str()), (Some("edit"), Some("abc123")));
        // degenerate input
        assert_eq!(draft_params(Some(DraftMode::Edit), None, Some("h")), (DraftMode::New, None));
        assert_eq!(draft_params(Some(DraftMode::Edit), Some(&t), Some("")), (DraftMode::Edit, None));
        assert_eq!(draft_params(None, Some(&t), None), (DraftMode::Append, None));
        assert_eq!(draft_params(None, None, None), (DraftMode::New, None));
        // autosave carries them too
        st.drafts.dismiss_current(now()).unwrap();
        assert!(matches!(draft_autosave_logic(&st, "mid-edit", Some(&t), Some(DraftMode::Edit), Some("abc123")), Kept::Folder));
        assert!(dismiss_logic(&st, None, None, None, None, None, &[], now()).entry.is_some());
        let d = st.drafts.list().unwrap().remove(0);
        assert_eq!((d.mode, d.base_hash.as_deref()), (DraftMode::Edit, Some("abc123")));
    }

    #[test]
    fn keep_draft_does_not_touch_current_draft() {
        let (_d, st) = state();
        st.drafts.save_current("parked compose", None, DraftMode::New, None).unwrap();
        assert!(matches!(keep_draft_logic(&st, "left note", None, None, None, now()), Kept::Folder));
        let list = st.drafts.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text.trim(), "left note");
        // the parked compose text is still the current draft
        assert!(dismiss_logic(&st, None, None, None, None, None, &[], now() + chrono::Duration::seconds(1)).entry.is_some());
        assert!(st.drafts.list().unwrap().iter().any(|d| d.text.trim() == "parked compose"));
    }

    #[test]
    fn keep_draft_blank_is_noop() {
        let (_d, st) = state();
        st.drafts.save_current("parked", None, DraftMode::New, None).unwrap();
        assert!(matches!(keep_draft_logic(&st, "  \n", None, None, None, now()), Kept::Folder));
        assert!(st.drafts.list().unwrap().is_empty());
        assert!(dismiss_logic(&st, None, None, None, None, None, &[], now()).entry.is_some(), "current draft intact");
    }

    #[test]
    fn a_save_to_a_listed_copy_lands_in_the_copy() {
        let (d, st) = state();
        let id = Ulid::new();
        for f in ["n.md", "n copy.md"] {
            std::fs::write(d.path().join(f), format!("---\nid: {id}\n---\nsame\n")).unwrap();
            index_saved(&st, Path::new(f));
        }
        let copy = recent_logic(&st, None, 10).unwrap().into_iter().find(|n| n.rel_path == "n copy.md").unwrap();
        assert!(copy.copy);
        let t = NoteRefDto { id: copy.id.clone(), rel_path: copy.rel_path.clone() };
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
        let r = save_logic(&st, "appended", Some(&t), false, &[], now()).unwrap();
        assert_eq!((r.result.kind, r.result.note.id.as_str(), r.result.note.rel_path.as_str()), (SaveKind::Appended, copy.id.as_str(), "n copy.md"));
        assert!(read("n copy.md").contains("appended") && !read("n.md").contains("appended"));
        let o = open_note_logic(&st, "n copy.md").unwrap();
        let e = edit(&st, &t, &o.base_hash, "rewritten", false, Resolve::None).unwrap();
        let n = e.result.note.unwrap();
        assert_eq!((e.result.kind, n.id.as_str(), n.rel_path.as_str()), (EditKind::Saved, copy.id.as_str(), "n copy.md"));
        assert!(read("n copy.md").contains("rewritten") && !read("n.md").contains("rewritten"));
        assert_eq!(md_files(d.path()), 2);
    }

    #[test]
    fn a_renamed_note_and_the_new_file_at_its_old_path_each_take_their_own_saves() {
        let (d, st) = state();
        let id = notrino_core::note::derived_id(Path::new("Untitled.md"));
        std::fs::write(d.path().join("Idea.md"), format!("---\nid: {id}\n---\nthe original\n")).unwrap();
        std::fs::write(d.path().join("Untitled.md"), "a fresh note\n").unwrap();
        for f in ["Idea.md", "Untitled.md"] {
            index_saved(&st, Path::new(f));
        }
        let rows = recent_logic(&st, None, 10).unwrap();
        let target = |f: &str| rows.iter().find(|n| n.rel_path == f).map(|n| NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() }).unwrap();
        let read = |f: &str| std::fs::read_to_string(d.path().join(f)).unwrap();
        for (f, words) in [("Idea.md", "to the idea"), ("Untitled.md", "to the fresh one")] {
            let r = save_logic(&st, words, Some(&target(f)), false, &[], now()).unwrap();
            assert_eq!((r.result.kind, r.result.note.rel_path.as_str(), r.result.note.id.clone()), (SaveKind::Appended, f, target(f).id));
        }
        assert!(read("Idea.md").contains("to the idea") && !read("Idea.md").contains("to the fresh one"));
        assert!(read("Untitled.md").contains("to the fresh one") && !read("Untitled.md").contains("to the idea"));
        assert_eq!(md_files(d.path()), 2);
    }

    #[test]
    fn a_path_id_against_another_id_on_disk_makes_a_new_note() {
        // The file had no front matter when it was listed; now it is another note. Nothing lands in it.
        let (d, st) = state();
        std::fs::write(d.path().join("plain.md"), "plain words\n").unwrap();
        index_saved(&st, Path::new("plain.md"));
        let n = recent_logic(&st, None, 10).unwrap().remove(0);
        let t = NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() };
        let o = open_note_logic(&st, "plain.md").unwrap();
        let other = format!("---\nid: {}\n---\nsomeone else\n", Ulid::new());
        std::fs::write(d.path().join("plain.md"), &other).unwrap();
        let r = save_logic(&st, "appended", Some(&t), false, &[], now()).unwrap();
        assert_eq!(r.result.kind, SaveKind::FallbackCreated);
        index_saved(&st, Path::new("plain.md"));
        let e = edit(&st, &t, &o.base_hash, "rewritten", false, Resolve::Overwrite).unwrap();
        assert_eq!(e.result.kind, EditKind::FallbackCreated);
        assert_eq!(std::fs::read_to_string(d.path().join("plain.md")).unwrap(), other);
        assert_eq!(md_files(d.path()), 3);
    }

    #[test]
    fn keep_draft_edit_mode_roundtrips_through_list_drafts() {
        let (_d, st) = state();
        let t = NoteRefDto { id: Ulid::new().to_string(), rel_path: "a.md".into() };
        assert!(matches!(keep_draft_logic(&st, "half edit", Some(&t), Some(DraftMode::Edit), Some("h4sh"), now()), Kept::Folder));
        let v = serde_json::to_value(DraftDto::from(&st.drafts.list().unwrap()[0])).unwrap();
        assert_eq!((v["mode"].as_str(), v["baseHash"].as_str()), (Some("edit"), Some("h4sh")));
        assert_eq!(v["target"]["relPath"], "a.md");
    }

    #[test]
    fn settings_get_has_after_save() {
        let (_d, st) = state();
        let v = serde_json::to_value(settings_dto(&st)).unwrap();
        assert_eq!(v["afterSaveEarlier"], "close");
        st.set_settings(notrino_core::Settings { after_save_earlier: notrino_core::AfterSave::List, ..st.settings.get() });
        assert_eq!(serde_json::to_value(settings_dto(&st)).unwrap()["afterSaveEarlier"], "list");
        assert_eq!(v["panelPosition"], "center");
        st.set_settings(notrino_core::Settings { panel_position: notrino_core::PanelPosition::Remember, ..st.settings.get() });
        assert_eq!(serde_json::to_value(settings_dto(&st)).unwrap()["panelPosition"], "remember");
    }

    /// The best of three tries, so a moment's load from the tests running alongside isn't read as slowness (one save
    /// took 494 ms in a full run, 2026-11-21). 200 ms is the budget for an optimized build (open 5 ms, save 20 ms,
    /// 2026-12-02). Unoptimized, the same work runs about 9 times slower (save 184 ms alone, 212 ms in a full run),
    /// so a test build's limit is 1 s: still under the budget once scaled, with room for the load.
    #[test]
    fn open_and_save_1mb_under_200ms() {
        let (_d, st) = state();
        let line = "lorem ipsum dolor sit amet consectetur #tag adipiscing elit\n";
        let big = line.repeat(1_000_000 / line.len());
        let (t, rel) = made(&st, &big);
        let (mut open, mut save) = (Duration::MAX, Duration::MAX);
        for i in 0..3 {
            let t0 = Instant::now();
            let o = open_note_logic(&st, &rel).unwrap();
            open = open.min(t0.elapsed());
            assert!(o.body.len() >= 990_000);
            let t1 = Instant::now();
            let r = edit(&st, &t, &o.base_hash, &format!("{}tail {i}", o.body), false, Resolve::None).unwrap();
            save = save.min(t1.elapsed());
            assert_eq!(r.result.kind, EditKind::Saved);
        }
        let limit = crate::stall::time_limit(if cfg!(debug_assertions) { 1000 } else { 200 });
        assert!(open < limit, "open {open:?} (limit {limit:?})");
        assert!(save < limit, "save {save:?} (limit {limit:?})");
    }

    /// A saved note the index can't read, `STREAK` times in a row, raises the index's line; once it can be read, the
    /// upsert works and the line goes. Run as root, the mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_note_counts_against_the_index() {
        use crate::health::STREAK;
        use std::os::unix::fs::PermissionsExt;
        let (d, st) = state();
        let r = save_logic(&st, "okapi", None, false, &[], Local::now().fixed_offset()).unwrap();
        let path = d.path().join(&r.rel);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let enforced = std::fs::read(&path).is_err();
        let lines: Vec<Option<String>> = (0..STREAK)
            .map(|_| {
                index_saved(&st, &r.rel);
                st.health.line()
            })
            .collect();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        if !enforced {
            return;
        }
        let index = AppError::new(Op::Index, Cause::Other).message();
        assert_eq!(lines, [None, None, Some(index)]);
        index_saved(&st, &r.rel);
        assert_eq!(st.health.line(), None, "indexed: the line goes");
        assert_eq!(search_logic(&st, "okapi", 5).unwrap().len(), 1);
    }

    /// A note deleted before it was indexed is neither a failure nor a success: the streak stands as it was.
    #[test]
    fn a_deleted_note_is_not_an_index_failure() {
        use crate::health::{Area, STREAK};
        let (d, st) = state();
        let r = save_logic(&st, "okapi", None, false, &[], Local::now().fixed_offset()).unwrap();
        std::fs::remove_file(d.path().join(&r.rel)).unwrap();
        for _ in 0..STREAK {
            index_saved(&st, &r.rel);
        }
        assert_eq!(st.health.line(), None, "not a failure");
        (1..STREAK).for_each(|_| st.health.failed(Area::Index));
        index_saved(&st, &r.rel);
        st.health.failed(Area::Index);
        assert!(st.health.line().is_some(), "nor a success: the streak went on");
    }

    // ---- Browse plan 4 Task 4: block services ----

    fn read_rel(d: &tempfile::TempDir, rel: impl AsRef<Path>) -> String {
        std::fs::read_to_string(d.path().join(rel)).unwrap()
    }

    fn disk_hash(st: &AppState, rel: impl AsRef<Path>) -> String {
        st.store.read_for_edit(rel.as_ref()).unwrap().1
    }

    fn with_app(st: &AppState) {
        st.show_ctx.begin(1);
        st.show_ctx.set(1, notrino_core::note::AppContext { app: "PyCharm".into(), bundle: None, window: None });
    }

    #[test]
    fn a_block_opens_with_its_body_and_hash_and_follows_a_moved_note() {
        let (d, st) = state();
        let (t, rel) = made(&st, "block body");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        assert_eq!(o.target, t);
        assert!(o.body.contains("block body"), "{}", o.body);
        assert_eq!(o.base_hash, disk_hash(&st, &rel));
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        let m = open_block_logic(&st, &rel, &t.id).unwrap();
        assert_eq!(m.target, NoteRefDto { id: t.id.clone(), rel_path: "elsewhere/moved.md".into() });
        assert!(m.body.contains("block body"));
        assert_eq!(m.base_hash, disk_hash(&st, "elsewhere/moved.md"));
        std::fs::remove_file(d.path().join("elsewhere/moved.md")).unwrap();
        match open_block_logic(&st, &rel, &t.id) {
            Err(BlockOpenError::Failed(e)) => {
                assert_eq!((e.op, e.message().as_str()), (Op::OpenNote, "Can't open that note · it was moved or deleted"))
            }
            other => panic!("{other:?}"),
        }
    }

    /// Browse decides writes from a block open (the autosave of what it follows, `resolve_held`), so where a moved note
    /// lives now is asked of the index's writer (`open_note_for_write`), never the reader: with the writer held, the
    /// open waits for it.
    #[test]
    fn a_block_open_asks_the_writer_where_a_moved_note_lives() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (d, st) = state();
        let (t, rel) = made(&st, "block body");
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        let (st, released) = (&st, &AtomicBool::new(false));
        let (open, waited) = std::thread::scope(|sc| {
            let (held, stalled) = std::sync::mpsc::channel();
            sc.spawn(move || {
                let hold = st.hold_index_write();
                held.send(()).unwrap();
                std::thread::sleep(crate::stall::BOUND);
                released.store(true, Ordering::SeqCst);
                drop(hold);
            });
            stalled.recv().unwrap();
            let open = open_block_logic(st, &rel, &t.id);
            (open, released.load(Ordering::SeqCst))
        });
        assert!(waited, "the lookup didn't wait for the writer");
        assert_eq!(open.unwrap().target.rel_path, "elsewhere/moved.md");
    }

    #[test]
    fn a_note_with_broken_front_matter_does_not_open_for_editing() {
        let (d, st) = state();
        let bytes = "---\nid: [unclosed\n---\nbody text\n";
        std::fs::write(d.path().join("bad.md"), bytes).unwrap();
        index_saved(&st, Path::new("bad.md"));
        let id = notrino_core::note::derived_id(Path::new("bad.md")).to_string();
        assert!(matches!(open_block_logic(&st, "bad.md", &id), Err(BlockOpenError::ReadOnly)));
        assert_eq!(std::fs::read(d.path().join("bad.md")).unwrap(), bytes.as_bytes());
        assert_eq!(READ_ONLY_BLOCK, "Can't edit this note here · its front matter has errors");
    }

    #[test]
    fn saving_a_block_returns_the_hash_the_next_save_needs() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        let b = save_block_logic(&st, &o.target, &o.base_hash, "b", Resolve::None, now()).unwrap();
        let BlockSave::Saved(sb) = &b else { panic!("{b:?}") };
        assert_eq!((&sb.note, &sb.rel), (&t, &PathBuf::from(&rel)));
        assert_eq!(sb.base_hash, disk_hash(&st, &rel));
        assert_eq!(block_notice(&b), None, "autosave is silent");
        let c = save_block_logic(&st, &sb.note, &sb.base_hash, "c", Resolve::None, now()).unwrap();
        let BlockSave::Saved(sc) = &c else { panic!("{c:?}") };
        assert!(read_rel(&d, &rel).ends_with("\nc"), "{}", read_rel(&d, &rel));
        assert_eq!(sc.base_hash, disk_hash(&st, &rel));
        let row = recent_logic(&st, None, 10).unwrap().into_iter().find(|n| n.id == t.id).unwrap();
        assert_eq!(row.first_line, "c", "indexed");
        // A note Obsidian wrote with CRLF line endings keeps them; the read-back is still ours.
        std::fs::write(d.path().join("w.md"), "---\r\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\r\n---\r\none\r\n").unwrap();
        index_saved(&st, Path::new("w.md"));
        let o = open_block_logic(&st, "w.md", "01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap();
        let w = save_block_logic(&st, &o.target, &o.base_hash, "one\ntwo\n", Resolve::None, now()).unwrap();
        let BlockSave::Saved(sw) = &w else { panic!("{w:?}") };
        assert!(read_rel(&d, "w.md").ends_with("one\r\ntwo\r\n"), "{:?}", read_rel(&d, "w.md"));
        assert_eq!(sw.base_hash, disk_hash(&st, "w.md"));
    }

    #[test]
    fn a_save_over_an_outside_change_is_a_conflict_and_writes_nothing() {
        let (d, st) = state();
        let (t, rel) = made(&st, "old");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        let p = d.path().join(&rel);
        std::fs::write(&p, read_rel(&d, &rel) + "\nfrom obsidian\n").unwrap();
        let before = std::fs::read(&p).unwrap();
        let r = save_block_logic(&st, &o.target, &o.base_hash, "mine", Resolve::None, now()).unwrap();
        assert_eq!(r, BlockSave::Conflict);
        assert_eq!(block_notice(&r), None, "the bar speaks for a conflict");
        assert_eq!(save_block_logic(&st, &o.target, NO_HASH, "mine too", Resolve::None, now()).unwrap(), BlockSave::Conflict);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert_eq!(md_files(d.path()), 1);
        // Keep both: a new note with the text, and none of the panel's app context.
        with_app(&st);
        let k = save_block_logic(&st, &o.target, &o.base_hash, "mine", Resolve::KeepBoth, now()).unwrap();
        let BlockSave::KeptBoth(s) = &k else { panic!("{k:?}") };
        assert_eq!(block_notice(&k), Some(Notice::Success("Saved as a new note".into())));
        assert_ne!(s.note.id, t.id);
        let nf = read_rel(&d, &s.rel);
        assert!(nf.contains("mine") && !nf.contains("app_context") && !nf.contains("PyCharm"), "{nf}");
        assert_eq!(s.base_hash, disk_hash(&st, &s.rel));
        assert_eq!(std::fs::read(&p).unwrap(), before, "the other file is as it was");
    }

    /// The note `rel`, whose body is `opened`, written outside with `body` in its place: its front matter as it is.
    fn written_outside(d: &tempfile::TempDir, rel: &str, opened: &str, body: &str) {
        let file = read_rel(d, rel);
        let fm = file.strip_suffix(opened).unwrap_or_else(|| panic!("{file:?} ends with {opened:?}"));
        std::fs::write(d.path().join(rel), format!("{fm}{body}")).unwrap();
    }

    /// A block's save that meets a change made elsewhere merges it on the worker, from the body the column opened with:
    /// what merged is written against the file's hash, and comes back as the note as written.
    #[test]
    fn a_block_save_that_meets_a_change_merges_on_the_worker() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a\nb\nc\n");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        assert_eq!(o.body, "a\nb\nc\n");
        written_outside(&d, &rel, &o.body, "a2\nb\nc\n");
        let r = save_block_merging(&st, &o.target, &o.base_hash, Some(&o.body), "a\nb\nc2\n", now()).unwrap();
        let BlockSave::Merged { saved, open } = &r else { panic!("{r:?}") };
        let (n, hash) = st.store.read_for_edit(Path::new(&rel)).unwrap();
        assert_eq!(n.body, "a2\nb\nc2\n");
        assert_eq!(open.body, n.body, "the note as written");
        assert_eq!((&saved.base_hash, &open.base_hash), (&hash, &hash));
        assert_eq!((&saved.note, &open.target, &saved.rel), (&t, &t, &PathBuf::from(&rel)));
        assert_eq!(open.stamp, n.stamp);
        assert_eq!(block_notice(&r), None, "autosave is silent");
        let row = recent_logic(&st, None, 10).unwrap().into_iter().find(|x| x.id == t.id).unwrap();
        assert_eq!(row.first_line, "a2", "indexed");
        assert_eq!(md_files(d.path()), 1);
    }

    /// Edits to the same line don't merge: the conflict stands, and nothing is written. Nor with no body to merge from
    /// (what is on disk isn't known).
    #[test]
    fn a_block_save_that_cant_merge_is_a_conflict_and_writes_nothing() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a\nb\nc\n");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        written_outside(&d, &rel, &o.body, "a2\nb\nc\n");
        let before = read_rel(&d, &rel);
        let r = save_block_merging(&st, &o.target, &o.base_hash, Some(&o.body), "a3\nb\nc\n", now()).unwrap();
        assert_eq!(r, BlockSave::Conflict);
        let r = save_block_merging(&st, &o.target, &o.base_hash, None, "a\nb\nc2\n", now()).unwrap();
        assert_eq!(r, BlockSave::Conflict);
        assert_eq!(read_rel(&d, &rel), before);
        assert_eq!(md_files(d.path()), 1);
    }

    /// The panel's edit that meets a change made elsewhere merges with it in the save job (`save_edit_merging`, as the
    /// block save does): it is `Saved`, the file has both changes, and `merged` holds what was written.
    #[test]
    fn an_edit_that_meets_a_change_merges_on_the_worker() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a\nb\nc\n");
        let o = open_note_by_id_logic(&st, &rel, Some(&t.id)).unwrap();
        written_outside(&d, &rel, &o.body, "a2\nb\nc\n");
        let r = save_edit_merging(&st, &t, &o.base_hash, Some(&o.body), "a\nb\nc2\n", false, Resolve::None, now(), None).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        assert_eq!(r.merged.as_deref(), Some("a2\nb\nc2\n"));
        assert_eq!(st.store.read_for_edit(Path::new(&rel)).unwrap().0.body, "a2\nb\nc2\n");
        assert_eq!(md_files(d.path()), 1);
    }

    /// Edits of the same line don't merge: the save is a conflict, and nothing is written.
    #[test]
    fn an_edit_that_cant_merge_is_a_conflict_and_writes_nothing() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a\nb\nc\n");
        let o = open_note_by_id_logic(&st, &rel, Some(&t.id)).unwrap();
        written_outside(&d, &rel, &o.body, "a2\nb\nc\n");
        let before = read_rel(&d, &rel);
        let r = save_edit_merging(&st, &t, &o.base_hash, Some(&o.body), "a3\nb\nc\n", false, Resolve::None, now(), None).unwrap();
        assert_eq!((r.result.kind, r.rel), (EditKind::Conflict, None));
        assert_eq!(read_rel(&d, &rel), before);
        assert_eq!(md_files(d.path()), 1);
    }

    /// The merge's read decides the write that follows it, so where a moved note lives now is asked of the index's
    /// writer (`open_note_for_write`), never the reader: with the writer held, the job's read waits for it.
    #[test]
    fn a_merge_jobs_lookup_is_on_the_writer() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (d, st) = state();
        let (t, rel) = made(&st, "block body");
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        let (st, released) = (&st, &AtomicBool::new(false));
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
            let read = read_to_merge(st, &t);
            (read, released.load(Ordering::SeqCst))
        });
        assert!(waited, "the lookup didn't wait for the writer");
        assert_eq!(read.expect("read").note.rel_path, "elsewhere/moved.md");
    }

    #[test]
    fn an_outside_save_right_after_ours_makes_the_next_save_a_conflict() {
        let (d, st) = state();
        let (t, rel) = made(&st, "a");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        let outside = d.path().join(&rel);
        let r = save_block_then(&st, &o.target, &o.base_hash, "ours", Resolve::None, now(), move || {
            let text = std::fs::read_to_string(&outside).unwrap();
            std::fs::write(&outside, text.replace("ours", "theirs")).unwrap();
        })
        .unwrap();
        let BlockSave::Saved(s) = &r else { panic!("{r:?}") };
        assert_eq!(s.base_hash, NO_HASH);
        let next = save_block_logic(&st, &s.note, &s.base_hash, "ours again", Resolve::None, now()).unwrap();
        assert_eq!(next, BlockSave::Conflict);
        assert!(read_rel(&d, &rel).ends_with("\ntheirs"), "{}", read_rel(&d, &rel));
    }

    #[test]
    fn a_block_whose_file_is_gone_is_saved_as_a_new_note_and_says_so() {
        let (d, st) = state();
        let (t, rel) = made(&st, "doomed");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        std::fs::remove_file(d.path().join(&rel)).unwrap();
        with_app(&st);
        let r = save_block_logic(&st, &o.target, &o.base_hash, "rescued text", Resolve::None, now()).unwrap();
        let BlockSave::Recreated { saved, target_missing: true } = &r else { panic!("{r:?}") };
        assert_eq!(block_notice(&r), Some(Notice::Degraded("Note was deleted · saved as a new note".into())));
        assert_ne!(saved.note.id, t.id);
        let nf = read_rel(&d, &saved.rel);
        assert!(nf.contains("rescued text") && !nf.contains("app_context"), "{nf}");
        assert_eq!(saved.base_hash, disk_hash(&st, &saved.rel));
        assert!(recent_logic(&st, None, 10).unwrap().iter().any(|n| n.id == saved.note.id), "indexed");
        // The other notices.
        let other = BlockSave::Recreated { saved: saved.clone(), target_missing: false };
        assert_eq!(block_notice(&other), Some(Notice::Degraded("Couldn't update that note · saved as a new note".into())));
        assert_eq!(block_notice(&BlockSave::Saved(saved.clone())), None);
        assert_eq!(block_notice(&BlockSave::Conflict), None);
    }

    /// A note moved (Finder, Obsidian, sync) between its opening and its save: the save follows it by its id, and the
    /// result names where it is now, where the next save lands.
    #[test]
    fn a_block_moved_after_it_opened_is_saved_where_it_is_now() {
        let (d, st) = state();
        let (t, rel) = made(&st, "movable");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        let r = save_block_logic(&st, &o.target, &o.base_hash, "edited after the move", Resolve::None, now()).unwrap();
        let BlockSave::Saved(s) = &r else { panic!("{r:?}") };
        assert_eq!(s.note, NoteRefDto { id: t.id.clone(), rel_path: "elsewhere/moved.md".into() });
        assert_eq!(s.rel, PathBuf::from("elsewhere/moved.md"));
        assert_eq!(s.base_hash, disk_hash(&st, "elsewhere/moved.md"));
        let next = save_block_logic(&st, &s.note, &s.base_hash, "and again", Resolve::None, now()).unwrap();
        let BlockSave::Saved(n) = &next else { panic!("{next:?}") };
        assert_eq!((&n.note, &n.rel), (&s.note, &s.rel));
        assert!(read_rel(&d, "elsewhere/moved.md").ends_with("\nand again"), "{}", read_rel(&d, "elsewhere/moved.md"));
        assert_eq!(md_files(d.path()), 1);
    }

    const BOM_NOTE: &str = "\u{feff}# Heading\nplain words\n";

    /// The file's one BOM, at its start (before the fence the first save adds).
    fn one_bom_at_the_start(f: &str) {
        assert!(f.starts_with("\u{feff}---\n") && f.matches('\u{feff}').count() == 1, "{f:?}");
    }

    /// A note with a BOM and no front matter (Notepad's): the column gets its body without the BOM, the first save moves
    /// the BOM before the fence it adds, and the read-back is ours, so the next save is no conflict and no second BOM.
    #[test]
    fn a_plain_note_with_a_bom_opens_without_it_and_keeps_one_bom() {
        let (d, st) = state();
        std::fs::write(d.path().join("bom.md"), BOM_NOTE).unwrap();
        index_saved(&st, Path::new("bom.md"));
        let id = notrino_core::note::derived_id(Path::new("bom.md")).to_string();
        let o = open_block_logic(&st, "bom.md", &id).unwrap();
        assert_eq!(o.body, "# Heading\nplain words\n");
        let a = save_block_logic(&st, &o.target, &o.base_hash, "# Heading\nedited\n", Resolve::None, now()).unwrap();
        let BlockSave::Saved(sa) = &a else { panic!("{a:?}") };
        assert_eq!(sa.base_hash, disk_hash(&st, "bom.md"));
        let b = save_block_logic(&st, &sa.note, &sa.base_hash, "# Heading\nedited twice\n", Resolve::None, now()).unwrap();
        let BlockSave::Saved(sb) = &b else { panic!("{b:?}") };
        assert_eq!(sb.base_hash, disk_hash(&st, "bom.md"));
        let f = read_rel(&d, "bom.md");
        one_bom_at_the_start(&f);
        assert!(f.ends_with("---\n# Heading\nedited twice\n"), "{f:?}");
    }

    /// The panel's own path on the same note (`open_note_by_id_logic`, then `save_edit_logic`): its column holds the BOM,
    /// and the save still leaves one, at the start; opened again, the body has none.
    #[test]
    fn the_panel_saves_a_plain_note_with_a_bom_with_one_bom() {
        let (d, st) = state();
        std::fs::write(d.path().join("bom.md"), BOM_NOTE).unwrap();
        index_saved(&st, Path::new("bom.md"));
        let id = notrino_core::note::derived_id(Path::new("bom.md")).to_string();
        let t = NoteRefDto { id: id.clone(), rel_path: "bom.md".into() };
        let o = open_note_by_id_logic(&st, "bom.md", Some(&id)).unwrap();
        assert!(o.body.starts_with('\u{feff}'), "the panel's column holds the BOM: {:?}", o.body);
        let r = edit(&st, &t, &o.base_hash, &o.body.replace("plain words", "edited"), false, Resolve::None).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        one_bom_at_the_start(&read_rel(&d, "bom.md"));
        let o2 = open_note_by_id_logic(&st, "bom.md", Some(&id)).unwrap();
        assert_eq!(o2.body, "# Heading\nedited\n");
        let r2 = edit(&st, &t, &o2.base_hash, "# Heading\nedited twice\n", false, Resolve::None).unwrap();
        assert_eq!(r2.result.kind, EditKind::Saved);
        one_bom_at_the_start(&read_rel(&d, "bom.md"));
    }

    #[test]
    fn editing_a_copy_writes_that_file() {
        let (d, st) = state();
        let id = Ulid::new();
        for f in ["n.md", "n copy.md"] {
            std::fs::write(d.path().join(f), format!("---\nid: {id}\n---\nsame\n")).unwrap();
            index_saved(&st, Path::new(f));
        }
        let copy = recent_logic(&st, None, 10).unwrap().into_iter().find(|n| n.rel_path == "n copy.md").unwrap();
        assert!(copy.copy);
        let o = open_block_logic(&st, "n copy.md", &copy.id).unwrap();
        assert_eq!(o.target, NoteRefDto { id: copy.id.clone(), rel_path: "n copy.md".into() }, "the list's id, not the claimed one");
        let holder = std::fs::read(d.path().join("n.md")).unwrap();
        let r = save_block_logic(&st, &o.target, &o.base_hash, "rewritten", Resolve::None, now()).unwrap();
        let BlockSave::Saved(s) = &r else { panic!("{r:?}") };
        assert_eq!(s.note, o.target);
        assert_eq!(s.base_hash, disk_hash(&st, "n copy.md"));
        assert!(read_rel(&d, "n copy.md").ends_with("\nrewritten"));
        assert_eq!(std::fs::read(d.path().join("n.md")).unwrap(), holder);
        assert_eq!(md_files(d.path()), 2);
    }

    #[test]
    fn a_note_added_from_a_page_has_no_app_context_and_carries_its_pins() {
        let (d, st) = state();
        with_app(&st);
        st.drafts.save_current("added here", None, DraftMode::New, None).unwrap();
        let page = notrino_core::pages::PageUri::Tag("work".into());
        let s = add_note_logic(&st, "added here", &[page.to_uri()], &[], now()).unwrap();
        let nf = read_rel(&d, &s.rel);
        assert!(nf.contains("added here") && !nf.contains("app_context") && !nf.contains("PyCharm"), "{nf}");
        assert_eq!(st.store.read(&s.rel).unwrap().pins, ["notrino://tag/work"]);
        assert_eq!(s.note.rel_path, path_str(&s.rel));
        assert_eq!(s.base_hash, disk_hash(&st, &s.rel));
        assert_eq!(st.with_index(|ix| ix.pinned(&page)).unwrap(), std::slice::from_ref(&s.rel), "indexed");
        let current = st.drafts.dismiss_current(now()).unwrap();
        assert_eq!(current.map(|d| d.text.trim().to_string()).as_deref(), Some("added here"), "the panel's draft is untouched");
        let e = add_note_logic(&st, "  \n", &[], &[], now()).unwrap_err();
        assert_eq!((e.op, e.message().as_str()), (Op::SaveNote, "Can't save an empty note"));
    }

    /// A note added from a page with pictures has their lines after its text; one whose file is gone is left out and
    /// listed. What was written comes back, with its file's hash.
    #[test]
    fn a_note_added_with_pictures_comes_back_as_written() {
        let (d, st) = state();
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("p.png"), b"png").unwrap();
        let pictures = [PictureSource::File(src.path().join("gone.png")), PictureSource::File(src.path().join("p.png"))];
        let s = add_note_logic(&st, "hi\n", &[], &pictures, now()).unwrap();
        let stem = s.rel.file_stem().unwrap().to_string_lossy().into_owned();
        let written = format!("hi\n\n![]({stem}.assets/p.png)");
        assert_eq!(s.written.as_deref(), Some(written.as_str()));
        assert_eq!(st.store.read(&s.rel).unwrap().body, written);
        assert_eq!(s.pictures_failed, [("gone.png".to_string(), std::io::ErrorKind::NotFound)]);
        assert_eq!(s.base_hash, disk_hash(&st, &s.rel));
        assert!(read_rel(&d, &s.rel).contains("attachments:"), "listed in its front matter");
        let plain = add_note_logic(&st, "plain", &[], &[], now()).unwrap();
        assert_eq!((plain.written, plain.pictures_failed), (None, vec![]));
    }

    #[test]
    fn pinning_updates_the_file_and_the_index_and_unpinning_reverses_it() {
        let (d, st) = state();
        let (t, rel) = made(&st, "pin me");
        let page = notrino_core::pages::PageUri::Tag("work".into());
        let pinned = |st: &AppState| st.with_index(|ix| ix.pinned(&page)).unwrap();
        assert!(set_pin_logic(&st, &t, &page, true).unwrap());
        assert!(read_rel(&d, &rel).contains("notrino_pins: [notrino://tag/work]"), "{}", read_rel(&d, &rel));
        assert_eq!(pinned(&st), [PathBuf::from(&rel)]);
        let before = std::fs::read(d.path().join(&rel)).unwrap();
        assert!(!set_pin_logic(&st, &t, &page, true).unwrap(), "already pinned: nothing written");
        assert_eq!(std::fs::read(d.path().join(&rel)).unwrap(), before);
        assert!(set_pin_logic(&st, &t, &page, false).unwrap());
        assert!(!read_rel(&d, &rel).contains("notrino://tag/work"), "{}", read_rel(&d, &rel));
        assert!(pinned(&st).is_empty());
        // A copy is pinned in its own file.
        let id = Ulid::new();
        for f in ["n.md", "n copy.md"] {
            std::fs::write(d.path().join(f), format!("---\nid: {id}\n---\nsame\n")).unwrap();
            index_saved(&st, Path::new(f));
        }
        let copy = recent_logic(&st, None, 10).unwrap().into_iter().find(|n| n.rel_path == "n copy.md").unwrap();
        let ct = NoteRefDto { id: copy.id.clone(), rel_path: copy.rel_path.clone() };
        let holder = std::fs::read(d.path().join("n.md")).unwrap();
        assert!(set_pin_logic(&st, &ct, &page, true).unwrap());
        assert!(read_rel(&d, "n copy.md").contains("notrino://tag/work"));
        assert_eq!(std::fs::read(d.path().join("n.md")).unwrap(), holder);
        assert_eq!(pinned(&st), [PathBuf::from("n copy.md")]);
        // A note that is gone is not pinned, in the policy's words.
        std::fs::remove_file(d.path().join(&rel)).unwrap();
        let e = set_pin_logic(&st, &t, &page, true).unwrap_err();
        assert_eq!((e.op, e.message().as_str()), (Op::PinNote, "That note was moved or deleted · not pinned"));
    }

    /// A save reindexes its note under the index lock, maybe on the UI thread: an OCR sidecar still in the cloud is
    /// never read there, and the OCR text the note's row holds stays, so search still finds it.
    #[test]
    fn saving_a_note_whose_ocr_sidecar_is_in_the_cloud_keeps_its_search_text() {
        let (d, st) = state();
        let at = chrono::Local::now().fixed_offset();
        let shot = NewAttachment::Screenshot { png: Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = st.store.create("a screenshot", &[shot], None, at).unwrap();
        let n = st.store.read(&r.rel_path).unwrap();
        let side = d.path().join(r.rel_path.parent().unwrap()).join(n.attachments[0].ocr.as_ref().unwrap());
        std::fs::write(&side, "an okapi in the picture").unwrap();
        index_saved(&st, &r.rel_path);
        let found = |q: &str| search_logic(&st, q, 5).unwrap().len();
        assert_eq!(found("okapi"), 1);
        // The sidecar is in the cloud now: a read would wait for it, and would find other text.
        std::fs::write(&side, "a walrus").unwrap();
        let name = side.file_name().unwrap().to_owned();
        st.store.set_stand_in_check(Arc::new(move |abs: &Path| abs.file_name() == Some(name.as_os_str())));
        index_saved(&st, &r.rel_path);
        assert_eq!((found("okapi"), found("walrus")), (1, 0));
    }

    /// Sets the hook `index_saved` runs between its read and its lock (`AppState::index_read_hook`).
    fn on_index_read(st: &AppState, f: impl FnMut() + Send + 'static) {
        *st.index_read_hook.lock().unwrap() = Some(Box::new(f));
    }

    /// A save lands between `index_saved`'s read and its lock: what it read is never written. It reads again, and the
    /// index holds the newer text.
    #[test]
    fn index_saved_never_writes_a_stale_parse() {
        let (d, st) = state();
        let (_t, rel) = made(&st, "first okapi");
        let path = d.path().join(&rel);
        let mut newer = Some(std::fs::read_to_string(&path).unwrap().replace("first okapi", "second zebra"));
        on_index_read(&st, move || {
            if let Some(text) = newer.take() {
                std::fs::write(&path, text).unwrap();
            }
        });
        index_saved(&st, Path::new(&rel));
        let found = |q: &str| search_logic(&st, q, 5).unwrap().len();
        assert_eq!((found("zebra"), found("okapi")), (1, 0));
    }

    /// A note that changes between every read and the lock is read 3 times, then left to the watcher: its row is as it
    /// was, and that is no failure of the index.
    #[test]
    fn index_saved_gives_up_after_3_parses() {
        let (d, st) = state();
        let (_t, rel) = made(&st, "first okapi");
        let path = d.path().join(&rel);
        let text = std::fs::read_to_string(&path).unwrap();
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ran = runs.clone();
        on_index_read(&st, move || {
            let k = ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            std::fs::write(&path, format!("{text}{}", " zebra".repeat(k))).unwrap(); // a new size each time
        });
        // Two failures in a row: one more would raise the line.
        st.health.failed(Area::Index);
        st.health.failed(Area::Index);
        index_saved(&st, Path::new(&rel));
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 3);
        let found = |q: &str| search_logic(&st, q, 5).unwrap().len();
        assert_eq!((found("okapi"), found("zebra")), (1, 0), "the row is as it was");
        assert_eq!(st.health.line(), None, "giving up is no failure");
    }

    /// The OCR job writes a sidecar and indexes the note (`index_saved`) between a save's `index_saved` read and its
    /// lock. The note's own stamp doesn't change: the sidecar's does, and the older OCR text the save read is never
    /// written over the job's.
    #[test]
    fn index_saved_never_writes_ocr_text_older_than_the_ocr_jobs() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let at = now();
        let shot = NewAttachment::Screenshot { png: Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = st.store.create("a screenshot", &[shot], None, at).unwrap();
        let (job, rel, mut once) = (Arc::downgrade(&st), r.rel_path.clone(), true);
        on_index_read(&st, move || {
            let Some(job) = job.upgrade().filter(|_| std::mem::take(&mut once)) else { return };
            let n = job.store.read(&rel).unwrap();
            job.store.write_ocr(&rel, &n.attachments[0], "an okapi in the picture").unwrap();
            index_saved(&job, &rel);
        });
        index_saved(&st, &r.rel_path);
        assert_eq!(search_logic(&st, "okapi", 5).unwrap().len(), 1);
        assert!(st.with_index(|ix| ix.ocr_pending()).unwrap().is_empty());
    }

    // ---- the trace events the smoke run waits on

    /// The `saved` events logged for the note at `rel` since this thread last looked.
    fn saved_events(rel: impl AsRef<Path>) -> usize {
        let path = path_str(rel.as_ref());
        crate::trace::take_logged().iter().filter(|e| e["ev"] == "saved" && e["path"] == path.as_str()).count()
    }

    /// A save logs `saved`, with the note's slash path from the root; one that is refused logs nothing.
    #[test]
    fn a_save_writes_saved_with_its_path() {
        let (_d, st) = state();
        let r = save_logic(&st, "saved trace okapi", None, false, &[], now()).unwrap();
        assert!(!r.duplicate);
        assert_eq!(saved_events(&r.rel), 1);
        assert!(save_logic(&st, "  ", None, false, &[], now()).is_err());
        assert!(crate::trace::take_logged().iter().all(|e| e["ev"] != "saved" || e["path"] != path_str(&r.rel).as_str()));
    }

    /// An edit's save logs `saved` with the note's path; a conflict wrote nothing, and logs nothing.
    #[test]
    fn an_edit_save_writes_saved() {
        let (_d, st) = state();
        let (t, rel) = made(&st, "edit trace kestrel");
        let hash = open_note_logic(&st, &rel).unwrap().base_hash;
        assert_eq!(saved_events(&rel), 1, "the note's own save");
        let r = save_edit_logic(&st, Some(&t), &hash, "edit trace kestrel, edited", false, Resolve::None, now()).unwrap();
        assert_eq!(r.result.kind, EditKind::Saved);
        assert_eq!(saved_events(&rel), 1);
        let c = save_edit_logic(&st, Some(&t), &hash, "edit trace kestrel, again", false, Resolve::None, now()).unwrap();
        assert_eq!(c.result.kind, EditKind::Conflict);
        assert_eq!(saved_events(&rel), 0);
    }

    /// A block's save (browse) logs `saved` with the note's path, once.
    #[test]
    fn a_block_save_writes_saved() {
        let (_d, st) = state();
        let (t, rel) = made(&st, "block trace wombat");
        let o = open_block_logic(&st, &rel, &t.id).unwrap();
        assert_eq!(saved_events(&rel), 1, "the note's own save");
        let b = save_block_logic(&st, &o.target, &o.base_hash, "block trace wombat, edited", Resolve::None, now()).unwrap();
        assert!(matches!(b, BlockSave::Saved(_)), "{b:?}");
        assert_eq!(saved_events(&rel), 1);
    }

    // ---- Phase 2's stall tests (spec §1): each is ignored until the task that fixes its stall; their numbers are in
    // `docs/notes/responsiveness.md`.

    /// `state()` with three notes saved and indexed, the first about a zebra; its ref and path.
    fn stall_state() -> (tempfile::TempDir, AppState, NoteRefDto, String) {
        let (d, st) = state();
        let (t, rel) = made(&st, "zebra crossing #walk");
        made(&st, "okapi tracks #walk");
        made(&st, "a third note #field");
        (d, st, t, rel)
    }

    #[test]
    fn stall_index_search() {
        let (_d, st, _t, rel) = stall_state();
        let hits = crate::stall::off_thread("index_search", || st.hold_index_write(), || search_logic(&st, "zebra", 20)).unwrap();
        assert_eq!(hits.iter().map(|h| h.note.rel_path.as_str()).collect::<Vec<_>>(), [rel.as_str()], "the committed note");
    }

    #[test]
    fn stall_index_recent() {
        let (_d, st, _t, _rel) = stall_state();
        let (recent, tags) = crate::stall::off_thread("index_recent", || st.hold_index_write(), || (recent_logic(&st, None, 50), tags_logic(&st)));
        assert_eq!(recent.unwrap().len(), 3);
        assert!(!tags.unwrap().is_empty());
    }

    #[test]
    fn stall_index_link_sources() {
        let (_d, st, _t, _rel) = stall_state();
        let call = || (crate::linkpick::load_sources(&st).map(|s| s.notes.len()), labels_logic(&st, "zb", None, 20));
        let (sources, labels) = crate::stall::off_thread("index_link_sources", || st.hold_index_write(), call);
        assert_eq!(sources.unwrap(), 3);
        assert_eq!(labels.unwrap().len(), 1);
    }

    #[test]
    fn stall_index_tags() {
        let (_d, st, _t, _rel) = stall_state();
        let tags = crate::stall::off_thread("index_tags", || st.hold_index_write(), || tags_logic(&st)).unwrap();
        assert!(!tags.is_empty());
    }

    #[test]
    fn stall_index_open_by_id() {
        let (d, st, t, rel) = stall_state();
        std::fs::create_dir_all(d.path().join("elsewhere")).unwrap();
        std::fs::rename(d.path().join(&rel), d.path().join("elsewhere/moved.md")).unwrap();
        index_saved(&st, Path::new("elsewhere/moved.md"));
        let o = crate::stall::off_thread("index_open_by_id", || st.hold_index_write(), || open_note_by_id_logic(&st, &rel, Some(&t.id)));
        assert_eq!(o.unwrap().note.rel_path, "elsewhere/moved.md");
    }

    /// §3: `index_saved` reads the note with the index lock free. The notes folder is held; once `index_saved` is stuck
    /// in it, the lock is tried.
    #[test]
    fn stall_index_free_while_index_saved_reads() {
        let (_d, st, _t, rel) = stall_state();
        let hold = st.hold_notes_folder();
        let (stuck, free) = std::thread::scope(|sc| {
            let run = sc.spawn(|| index_saved(&st, Path::new(&rel)));
            let stuck = notrino_core::seams::stuck_in_folder(st.store.root());
            let free = st.index_lock().try_lock().is_ok();
            drop(hold);
            run.join().unwrap();
            (stuck, free)
        });
        println!("stall index_free_while_index_saved_reads: {}", if free { "free" } else { "held" });
        assert!(stuck, "index_saved never reached the notes folder");
        assert!(free, "the index lock was held while index_saved was stuck in the notes folder");
    }
}

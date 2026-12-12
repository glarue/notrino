//! The sync engine: it settles the copies a sync program keeps of a note. X is the file at the note's name, Y its
//! copy: a file beside it, or one of iCloud's hidden conflict versions (`Syncer::changed`). An identical copy goes at
//! once, and a held copy waits for a choice. Otherwise known ancestors keep the newer, or a three-way merge
//! (`merge::merge_note`) is written over X and Y is put away (a file to the Trash, iCloud's versions resolved); when
//! both sides changed the same lines, it waits for the user's choice with both untouched. A copy this computer wrote
//! merges at once; one from another device waits `WAIT_MS` first. A file still in the cloud is never read here, and
//! copies present at the first run are held.
//!
//! The engine also does what the Conflicts page and the note views ask: it saves a choice, undoes an automatic merge,
//! writes an editor's text as a held copy, and merges, keeps or trashes a duplicate.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, FixedOffset, Local};
use ulid::Ulid;

use crate::dates::FileMeta;
use crate::fsutil::hex_hash;
use crate::history::{History, MergeRecord, Source, MERGES_KEEP_DAYS};
use crate::frontmatter::{self, Document};
use crate::merge::{compare_note, merge_note_based, Conflict, Inputs, Merged, Pick, Written};
use crate::note::{note_key, replace_body_text};
use crate::store::{NoteStore, StoreError};

/// How long a copy this computer didn't write waits before it's merged: the device that wrote it merges it first.
/// Also how long a copy whose note is gone waits before it's renamed back: the note may be away only for a moment.
pub const WAIT_MS: i64 = 120_000;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What the engine asks of the system: the Trash, iCloud's hidden conflict versions, and whether the notes folder is in
/// iCloud.
pub trait SyncHooks: Send + Sync {
    /// Moves the file or folder at `abs` to the Trash.
    fn trash(&self, abs: &Path) -> io::Result<()>;
    /// iCloud's unresolved conflict versions of the note at `abs`.
    fn hidden_versions(&self, _abs: &Path) -> Vec<HiddenVersion> {
        Vec::new()
    }
    /// Marks the listed conflict versions of the note at `abs` resolved, and removes them. Any other version is left
    /// alone.
    fn resolve_hidden(&self, _abs: &Path, _versions: &[HiddenVersion]) -> io::Result<()> {
        Ok(())
    }
    /// Whether the folder at `abs` is in iCloud, whose hidden versions the engine knows only while the app runs.
    fn in_icloud(&self, _abs: &Path) -> bool {
        false
    }
}

/// One of iCloud's hidden conflict versions of a note: the id the hooks know it by again (`SyncHooks::resolve_hidden`),
/// its text, and when it was modified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenVersion {
    pub id: String,
    pub text: String,
    pub modified: Option<DateTime<FixedOffset>>,
}

/// Where a copy is: a file (its path from the notes folder), or iCloud's hidden version `n` of a note.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CopyRef {
    File(PathBuf),
    Hidden { note: PathBuf, n: u32 },
}

/// How a copy was recognized: by its name alone (`copies::CopyName::Definite`, and iCloud's hidden versions), by the
/// same front-matter `id` under a copy-like name, or as Nōtrino's own held copy, which waits for a choice unless it's
/// identical to the note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Definite,
    SameId,
    Held,
}

/// A copy of the note `note` (both paths from the notes folder).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub note: PathBuf,
    pub copy: CopyRef,
    pub kind: Kind,
}

/// A copy that waits for the user's choice: the note, its copy, the regions to choose between, the hashes of the
/// note's bytes and the copy's they were read from, which sides this computer wrote, and when each was modified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub note: PathBuf,
    pub copy: CopyRef,
    pub conflict: Conflict,
    pub x_hash: String,
    pub y_hash: String,
    pub x_here: bool,
    pub y_here: bool,
    pub x_modified: Option<DateTime<FixedOffset>>,
    pub y_modified: Option<DateTime<FixedOffset>>,
}

/// What a `run` did: the notes written, by it (merged, or renamed back) or by the engine's actions since the last run
/// (own writes the watcher skips, to index again); the notes newly waiting for a choice (each once); the files it found
/// still in the cloud (to fetch); and whether anything changed: a file written, renamed or trashed, or the choices
/// (`Syncer::choices`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ran {
    pub written: Vec<PathBuf>,
    pub new_choices: Vec<PathBuf>,
    pub fetch: Vec<PathBuf>,
    pub changed: bool,
}

/// Why one of the engine's actions did nothing, or did only part of it.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// The note changed since the choice was made, or since the merge: nothing was written.
    #[error("the note changed since")]
    Changed,
    /// The note, the copy, the choice or the merge isn't there any more.
    #[error("the note or its copy is gone")]
    Gone,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A store error as an action reports it: a note that changed is `Changed`, one that's gone `Gone`.
fn store_error(e: StoreError) -> SyncError {
    match e {
        StoreError::Conflict => SyncError::Changed,
        StoreError::TargetMissing => SyncError::Gone,
        e => SyncError::Store(e),
    }
}

/// A read's error as an action reports it: a file that isn't there is `Gone`.
fn read_error(e: io::Error) -> SyncError {
    if e.kind() == io::ErrorKind::NotFound {
        SyncError::Gone
    } else {
        SyncError::Io(e)
    }
}

/// Whether `text` has front matter that reads, as every note the app writes has.
fn front_matter_reads(text: &str) -> bool {
    matches!(frontmatter::parse(text), Ok(Document { fm: Some(_), .. }))
}

/// The file at `abs` as text, for an action: bytes that aren't UTF-8 are refused as a save refuses them.
fn read_text(abs: &Path) -> Result<String, SyncError> {
    String::from_utf8(fs::read(abs).map_err(read_error)?).map_err(|_| SyncError::Store(StoreError::BadFrontMatter))
}

/// An automatic merge, under "Merged automatically": its record's id (`Syncer::undo`), the note, when, and whether Undo
/// can still put the note back, which it can while the note's bytes are the merge's result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergedItem {
    pub id: i64,
    pub note: PathBuf,
    pub at_ms: i64,
    pub undoable: bool,
}

/// What `Syncer::merge_duplicate` did: merged the duplicate into the note, or made it a held copy that waits for a
/// choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupOutcome {
    Merged,
    NeedsChoice,
}

/// How many times a merge starts again from the reading when the note changes under its write, before it waits for
/// the next run.
const RESTARTS: usize = 3;

/// When a known copy is tried next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// At the next run.
    Ready,
    /// Once this time (ms) comes: a copy this computer didn't write, waiting out `WAIT_MS`.
    Waiting(i64),
    /// Once it's found again, or its note changes: a choice, a side in the cloud, or bytes that aren't UTF-8.
    Left,
}

impl Status {
    fn due(self, now_ms: i64) -> bool {
        match self {
            Status::Ready => true,
            Status::Waiting(at) => at <= now_ms,
            Status::Left => false,
        }
    }
}

/// A known copy: its note, how it was recognized, when it was first seen, when it's tried next, the choice it waits
/// for if any, the sighting it was last found at (`State::sightings`), and, for iCloud's hidden version, the version.
struct Known {
    note: PathBuf,
    kind: Kind,
    first_ms: i64,
    status: Status,
    choice: Option<Choice>,
    sighting: u64,
    version: Option<HiddenVersion>,
}

/// The copies known, by where each is; a count of the sightings, by which a run tells a copy found again while it
/// was tried; whether the choices changed outside a run and the notes the actions wrote, both for the next run's
/// `Ran`; the last number given to a hidden version (`CopyRef::Hidden`); and, by note, the hidden versions settled
/// since the note's were last resolved, which are never taken for new ones (by `HiddenVersion::id`).
#[derive(Default)]
struct State {
    copies: BTreeMap<CopyRef, Known>,
    sightings: u64,
    changed: bool,
    written: Vec<PathBuf>,
    hidden: u32,
    settled: BTreeMap<PathBuf, Vec<HiddenVersion>>,
}

/// Whether `v` is one of `settled`, by its id.
fn settled_already(settled: &[HiddenVersion], v: &HiddenVersion) -> bool {
    settled.iter().any(|s| s.id == v.id)
}

impl State {
    /// The copy `f`, seen at `now_ms`: tried at the next run, its wait running from its first sighting.
    fn see(&mut self, f: Found, now_ms: i64) {
        self.sightings += 1;
        let sighting = self.sightings;
        match self.copies.get_mut(&f.copy) {
            Some(k) => (k.note, k.kind, k.status, k.sighting) = (f.note, f.kind, Status::Ready, sighting),
            None => {
                let k = Known { note: f.note, kind: f.kind, first_ms: now_ms, status: Status::Ready, choice: None, sighting, version: None };
                self.copies.insert(f.copy, k);
            }
        }
    }

    /// The known copy `copy`, tried again at the next run, as if it were found again: its wait runs from its first
    /// sighting still.
    fn again(&mut self, copy: &CopyRef) {
        self.sightings += 1;
        let sighting = self.sightings;
        if let Some(k) = self.copies.get_mut(copy) {
            (k.status, k.sighting) = (Status::Ready, sighting);
        }
    }

    /// Forgets the copy `copy`. When it waited for a choice, the choices changed.
    fn forget(&mut self, copy: &CopyRef) {
        if let Some(k) = self.copies.remove(copy) {
            self.changed |= k.choice.is_some();
        }
    }

    /// iCloud's hidden versions of `note`, as reported now: one known already (by its id, text and time) is tried
    /// again, one settled already stays settled, a new one is a copy from `now_ms` (`add_hidden`), and one no longer
    /// reported is forgotten.
    fn hidden(&mut self, note: &Path, versions: Vec<HiddenVersion>, now_ms: i64) {
        let mut unseen: Vec<CopyRef> =
            self.copies.keys().filter(|c| matches!(c, CopyRef::Hidden { note: n, .. } if n == note)).cloned().collect();
        let settled = self.settled.remove(note).unwrap_or_default();
        let mut still: Vec<HiddenVersion> = Vec::new();
        for v in versions {
            if let Some(i) = unseen.iter().position(|c| self.copies[c].version.as_ref() == Some(&v)) {
                let copy = unseen.swap_remove(i);
                self.again(&copy);
                continue;
            }
            if settled_already(&settled, &v) {
                still.push(v);
                continue;
            }
            self.add_hidden(note, v, now_ms);
        }
        for copy in &unseen {
            self.forget(copy);
        }
        if !still.is_empty() {
            self.settled.insert(note.to_path_buf(), still);
        }
    }

    /// iCloud's hidden version `v` of `note`, new: a copy by name alone from `now_ms`, tried at the next run.
    fn add_hidden(&mut self, note: &Path, v: HiddenVersion, now_ms: i64) {
        self.hidden += 1;
        let copy = CopyRef::Hidden { note: note.to_path_buf(), n: self.hidden };
        self.see(Found { note: note.to_path_buf(), copy: copy.clone(), kind: Kind::Definite }, now_ms);
        if let Some(k) = self.copies.get_mut(&copy) {
            k.version = Some(v);
        }
    }
}

/// A copy a run tries, as it was known when the run took it.
struct Taken {
    note: PathBuf,
    copy: CopyRef,
    kind: Kind,
    first_ms: i64,
    sighting: u64,
    version: Option<HiddenVersion>,
}

/// A copy being tried: X, the note at its name, absolute; and Y's file, from the notes folder and absolute, or `None`
/// for iCloud's hidden version, whose text the engine keeps (`Taken::version`).
struct Pair<'a> {
    t: &'a Taken,
    x_abs: PathBuf,
    file: Option<(&'a Path, PathBuf)>,
}

impl Pair<'_> {
    /// The path Y goes by: its file's, or, for a hidden version, its note's. Its versions are told under it
    /// (`History::told`).
    fn y_path(&self) -> &Path {
        match &self.file {
            Some((copy, _)) => copy,
            None => &self.t.note,
        }
    }
}

/// Both sides as read, their hashes, and the note's history key (`note_key` of X).
struct Sides {
    key: Ulid,
    x: String,
    y: String,
    hx: String,
    hy: String,
}

impl Sides {
    /// The note `note`'s two sides, read.
    fn new(note: &Path, x: String, y: String) -> Sides {
        Sides { key: note_key(note, &x), hx: hex_hash(x.as_bytes()), hy: hex_hash(y.as_bytes()), x, y }
    }
}

/// What the history knows of a pair, before any merge.
enum Ancestry {
    /// X holds Y already: Y is X's ancestor, or X is this very copy's merge (one the copy outlived).
    InX,
    /// X is Y's ancestor: Y is written over it as it is.
    Newer,
}

/// What became of a copy a run tried.
enum Outcome {
    /// Settled (merged, put away or renamed back) or gone: forgotten.
    Forget,
    /// Tried again at the next run.
    Again,
    /// Not due before this time (ms).
    Wait(i64),
    /// Left as it is until it's found again: a side in the cloud, or bytes that aren't UTF-8.
    Left,
    /// Waits for the user's choice, until it's found again.
    Choose(Choice),
}

/// A run as it goes: what it did, and the X versions its writes replaced, by note key. Such a version carries one
/// side's edits only, so none is a base for the run's later copies of that note.
#[derive(Default)]
struct Pass {
    ran: Ran,
    replaced: Vec<(Ulid, String)>,
}

/// The engine, on one notes folder: the copies it knows of, and what it settles them with.
pub struct Syncer {
    store: Arc<NoteStore>,
    history: Arc<History>,
    hooks: Arc<dyn SyncHooks>,
    /// Held only to take and record copies, never across a read, a write, a trash or a merge.
    state: Mutex<State>,
    /// Held through a run and through each action on a copy or a merge: a pair is settled by one at a time.
    running: Mutex<()>,
}

impl Syncer {
    pub fn new(store: Arc<NoteStore>, history: Arc<History>, hooks: Arc<dyn SyncHooks>) -> Syncer {
        Syncer { store, history, hooks, state: Mutex::default(), running: Mutex::default() }
    }

    /// Poison-tolerant: a panic elsewhere must not stop the engine.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `running`, poison-tolerant.
    fn one_at_a_time(&self) -> MutexGuard<'_, ()> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// First run only (`history.seeded()` false): records every note's text `Seen`, holds every copy present, and
    /// notes when (`History::seeded_at`): iCloud's hidden versions from before then are held too.
    /// A note still in the cloud isn't read: its text is recorded when it arrives. A note that can't be read, or isn't
    /// UTF-8 text, is logged and left out.
    pub fn seed(&self, notes: &[PathBuf], copies: &[Found], now_ms: i64) {
        if self.history.seeded() {
            return;
        }
        for rel in notes {
            let abs = self.store.root().join(rel);
            if self.store.is_stand_in(&abs) {
                continue;
            }
            let bytes = match fs::read(&abs) {
                Ok(bytes) => bytes,
                Err(e) => {
                    log::warn!("history: seeding {}: {e}", rel.display());
                    continue;
                }
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                log::warn!("history: seeding {}: it isn't UTF-8 text", rel.display());
                continue;
            };
            if let Err(e) = self.history.observed(note_key(rel, text), rel, text, Source::Seen, now_ms) {
                log::warn!("history: seeding {}: {e}", rel.display());
            }
        }
        for f in copies {
            if let CopyRef::File(copy) = &f.copy {
                self.history.hold(copy);
            }
        }
        self.history.set_seeded(now_ms);
    }

    /// Copies seen now (a watcher batch); the first sighting starts each one's wait.
    pub fn found(&self, items: Vec<Found>, now_ms: i64) {
        let mut st = self.lock();
        for f in items {
            st.see(f, now_ms);
        }
    }

    /// The complete set from a full scan: copies not in it are forgotten. A scan sees files only, so iCloud's hidden
    /// versions stay.
    pub fn full(&self, items: Vec<Found>, now_ms: i64) {
        let listed: HashSet<CopyRef> = items.iter().map(|f| f.copy.clone()).collect();
        let mut st = self.lock();
        let State { copies, changed, .. } = &mut *st;
        copies.retain(|copy, k| {
            let keep = !matches!(copy, CopyRef::File(_)) || listed.contains(copy);
            *changed |= !keep && k.choice.is_some();
            keep
        });
        for f in items {
            st.see(f, now_ms);
        }
    }

    /// Notes that changed (a watcher batch's): each copy of them the engine knows is tried again at the next run, its
    /// wait running from its first sighting still, so a note that arrived from the cloud merges, and a choice is made
    /// again from the note as it is now. iCloud's hidden versions of each, asked of the hooks, are its copies from now
    /// on, by name alone; one no longer reported is forgotten.
    pub fn changed(&self, notes: &[PathBuf], now_ms: i64) {
        let root = self.store.root();
        // Asked with the lock released: the hooks read the versions.
        let reported: Vec<Vec<HiddenVersion>> = notes.iter().map(|note| self.hooks.hidden_versions(&root.join(note))).collect();
        let mut st = self.lock();
        for (note, versions) in notes.iter().zip(reported) {
            st.hidden(note, versions, now_ms);
        }
        let notes: HashSet<&PathBuf> = notes.iter().collect();
        let again: Vec<CopyRef> = st.copies.iter().filter(|(_, k)| notes.contains(&k.note)).map(|(copy, _)| copy.clone()).collect();
        for copy in &again {
            st.again(copy);
        }
    }

    /// Settles every copy that is due at `now`, in note-then-copy order.
    pub fn run(&self, now: DateTime<FixedOffset>) -> Ran {
        let _one = self.one_at_a_time();
        let now_ms = now.timestamp_millis();
        let mut pass = Pass::default();
        let mut todo: Vec<Taken> = {
            let mut st = self.lock();
            pass.ran.changed = std::mem::take(&mut st.changed);
            pass.ran.written = std::mem::take(&mut st.written);
            st.copies
                .iter()
                .filter(|(_, k)| k.status.due(now_ms))
                .map(|(copy, k)| Taken {
                    note: k.note.clone(),
                    copy: copy.clone(),
                    kind: k.kind,
                    first_ms: k.first_ms,
                    sighting: k.sighting,
                    version: k.version.clone(),
                })
                .collect()
        };
        todo.sort_by(|a, b| (&a.note, &a.copy).cmp(&(&b.note, &b.copy)));
        for t in &todo {
            let outcome = self.settle(t, now_ms, &mut pass);
            self.record(t, outcome, &mut pass.ran);
        }
        pass.ran
    }

    /// Whether the notes folder is in iCloud, as the hooks say (`SyncHooks::in_icloud`).
    pub fn in_icloud(&self) -> bool {
        self.hooks.in_icloud(self.store.root())
    }

    /// When the next copy waiting out `WAIT_MS` comes due. Copies to try again wait for the next run, whenever it is.
    pub fn next_due_ms(&self) -> Option<i64> {
        let st = self.lock();
        st.copies.values().filter_map(|k| if let Status::Waiting(at) = k.status { Some(at) } else { None }).min()
    }

    /// The copies waiting for a choice, in note-then-copy order.
    pub fn choices(&self) -> Vec<Choice> {
        let mut all: Vec<Choice> = self.lock().copies.values().filter_map(|k| k.choice.clone()).collect();
        all.sort_by(|a, b| (&a.note, &a.copy).cmp(&(&b.note, &b.copy)));
        all
    }

    /// How many copies wait for a choice (`choices`, counted without taking them).
    pub fn choice_count(&self) -> usize {
        self.lock().copies.values().filter(|k| k.choice.is_some()).count()
    }

    /// Whether a copy of the note `note` waits for a choice.
    pub fn has_choice(&self, note: &Path) -> bool {
        self.lock().copies.values().any(|k| k.choice.as_ref().is_some_and(|c| c.note == note))
    }

    /// The notes with a copy waiting for a choice.
    pub fn conflicted_notes(&self) -> HashSet<PathBuf> {
        self.lock().copies.values().filter_map(|k| k.choice.as_ref().map(|c| c.note.clone())).collect()
    }

    /// Saves the choice that `copy` waits for, as `seen` showed it: `seen.conflict.assemble(picks)` is written over the
    /// note, checked against the choice's `x_hash`, then the copy is put away (`put_away`: a file to the Trash, iCloud's
    /// versions resolved once all are settled) and forgotten. `Changed`, and nothing is written, when the choice was
    /// made again from other bytes since `seen` (its `x_hash` or `y_hash` differs), when the picks don't fit `seen`'s
    /// regions, when they'd leave front matter that doesn't read where X's side (each region's x) has front matter that
    /// does, or when the note moved since (the choice is then made again at the next run). `Gone` when no choice
    /// waits. When the copy can't be put away, the note holds the choice already and the copy is tried again at the
    /// next run.
    pub fn save_choice(&self, copy: &CopyRef, seen: &Choice, picks: &[Pick], now: DateTime<FixedOffset>) -> Result<(), SyncError> {
        let _one = self.one_at_a_time();
        let c = self.lock().copies.get(copy).and_then(|k| k.choice.clone()).ok_or(SyncError::Gone)?;
        if (&c.x_hash, &c.y_hash) != (&seen.x_hash, &seen.y_hash) {
            return Err(SyncError::Changed);
        }
        let text = seen.conflict.assemble(picks).ok_or(SyncError::Changed)?;
        // Both sides of a key kept, say: the note would read as one with no front matter.
        let as_x = seen.conflict.assemble(&vec![Pick::X; seen.conflict.choices()]);
        if as_x.is_some_and(|x| front_matter_reads(&x)) && !front_matter_reads(&text) {
            return Err(SyncError::Changed);
        }
        match self.put_note(&c.note, &c.x_hash, &text) {
            Ok(true) => self.wrote(&c.note),
            Ok(false) => {}
            Err(e) => {
                if matches!(e, SyncError::Changed) {
                    self.lock().again(copy);
                }
                return Err(e);
            }
        }
        if let Err(e) = self.put_away(&c.note, copy, now.timestamp_millis()) {
            self.lock().again(copy);
            return Err(e.into());
        }
        self.lock().forget(copy);
        Ok(())
    }

    /// The automatic merges from the last `MERGES_KEEP_DAYS`, newest first. Each is `undoable` while the note still
    /// hashes to the merge's result; a note still in the cloud isn't read, and isn't undoable until it arrives.
    pub fn merged(&self, now_ms: i64) -> Vec<MergedItem> {
        let merges = self.history.merges_since(now_ms - MERGES_KEEP_DAYS * DAY_MS);
        merges
            .into_iter()
            .map(|m| {
                let undoable = self.holds(&m.rel_path, &m.result);
                MergedItem { id: m.id, note: m.rel_path, at_ms: m.at_ms, undoable }
            })
            .collect()
    }

    /// Undoes the merge `id`: Y is written as a held copy of the note, which waits for a choice from the next run;
    /// then the note goes back to X, and the merge's record goes. Returns the held copy's path. `Changed` once the note
    /// moved from the merge's result, and nothing is written; `Gone` when the merge or the note is.
    pub fn undo(&self, id: i64, now: DateTime<FixedOffset>) -> Result<PathBuf, SyncError> {
        let _one = self.one_at_a_time();
        let m = self.history.merge(id).ok_or(SyncError::Gone)?;
        let (Some(x), Some(y)) = (self.history.text(&m.x), self.history.text(&m.y)) else { return Err(SyncError::Gone) };
        let abs = self.store.resolve(&m.rel_path)?;
        if hex_hash(&fs::read(&abs).map_err(read_error)?) != m.result {
            return Err(SyncError::Changed);
        }
        // Y is kept in its held copy before the note lets go of it.
        let held = self.store.write_held_copy(&m.rel_path, &y, now).map_err(store_error)?;
        let wrote = match self.put_note(&m.rel_path, &m.result, &x) {
            Ok(wrote) => wrote,
            Err(e) => {
                // The note changed meanwhile and still holds the merge: nothing is undone, so the held copy goes.
                if let Err(e) = fs::remove_file(self.store.root().join(&held)) {
                    log::warn!("sync: removing {} after an undo that didn't land: {e}", held.display());
                }
                return Err(e);
            }
        };
        self.history.drop_merge(id);
        self.hold(&m.rel_path, &held, &y, now.timestamp_millis());
        if wrote {
            self.wrote(&m.rel_path);
        }
        Ok(held)
    }

    /// Resolve…: the note's current file with its body replaced by `body` (`note::replace_body_text`) is written as a
    /// held copy beside it, which waits for a choice from the next run. The note isn't touched. The text is this
    /// computer's: the history records it `Here` over the note's current version, its parent, so its side reads "This
    /// computer" and it's never a first version or a base. Returns the held copy's path.
    pub fn hold_body(&self, note: &Path, body: &str, now: DateTime<FixedOffset>) -> Result<PathBuf, SyncError> {
        let abs = self.store.resolve(note)?;
        let meta = FileMeta::of(&fs::metadata(&abs).map_err(read_error)?)?;
        let text = read_text(&abs)?;
        let held_text = replace_body_text(&text, body, &now, note, meta).map_err(|_| SyncError::Store(StoreError::BadFrontMatter))?;
        let held = self.store.write_held_copy(note, &held_text, now).map_err(store_error)?;
        let parent = hex_hash(text.as_bytes());
        if let Err(e) = self.history.wrote(note_key(note, &held_text), note, &held_text, Some(&parent), false, now.timestamp_millis()) {
            log::warn!("history: holding {}: {e}", held.display());
        }
        self.hold(note, &held, &held_text, now.timestamp_millis());
        Ok(held)
    }

    /// Merges the duplicate `dup` into the note `note` as if it were a copy: identical bytes and known ancestors settle
    /// at once, and a clean merge is written over the note and listed, for Undo; then the duplicate goes to the Trash.
    /// A merge that isn't clean leaves the note as it is and renames the duplicate to a held copy of it
    /// (`NoteStore::rename_to_held`), which waits for a choice from the next run.
    pub fn merge_duplicate(&self, note: &Path, dup: &Path, now: DateTime<FixedOffset>) -> Result<DupOutcome, SyncError> {
        if note == dup {
            return Err(SyncError::Store(StoreError::InvalidPath));
        }
        let _one = self.one_at_a_time();
        let (x_abs, y_abs) = (self.store.resolve(note)?, self.store.resolve(dup)?);
        let s = Sides::new(note, read_text(&x_abs)?, read_text(&y_abs)?);
        let now_ms = now.timestamp_millis();
        // What's written over the note, and the base it was merged against; none when the note holds the duplicate.
        let merged = if s.x == s.y {
            None
        } else {
            match self.ancestry(&s) {
                Some(Ancestry::InX) => None,
                Some(Ancestry::Newer) => Some((s.y.clone(), None)),
                None => match self.merge(&s, self.written(&s), &[]) {
                    Ok(merged) => Some(merged),
                    Err(_) => {
                        let held = self.store.rename_to_held(dup, note, now).map_err(store_error)?;
                        self.hold(note, &held, &s.y, now_ms);
                        return Ok(DupOutcome::NeedsChoice);
                    }
                },
            }
        };
        if let Some((result, base)) = merged {
            if self.put_note(note, &s.hx, &result)? {
                self.wrote(note);
            }
            self.record_merge(note, &s, base.as_deref(), &result, now_ms);
        }
        self.hooks.trash(&y_abs)?;
        self.lock().changed = true;
        Ok(DupOutcome::Merged)
    }

    /// Keeps the duplicate `dup` as a note of its own: it gets a new front-matter `id` (`NoteStore::give_new_id`).
    pub fn keep_separate(&self, dup: &Path) -> Result<(), SyncError> {
        let kept = self.store.give_new_id(dup).map_err(store_error)?;
        self.wrote(&kept.rel_path);
        Ok(())
    }

    /// Moves the duplicate `dup` to the Trash. `Gone` when it isn't there.
    pub fn trash_duplicate(&self, dup: &Path) -> Result<(), SyncError> {
        let abs = self.store.resolve(dup)?;
        if !abs.exists() && !self.store.is_stand_in(&abs) {
            return Err(SyncError::Gone);
        }
        self.hooks.trash(&abs)?;
        self.lock().changed = true;
        Ok(())
    }

    /// Moves the file or folder at `abs` to the Trash, as `trash_duplicate` does the duplicate: through the hooks (the
    /// Conflicts page's Trash). Nothing is checked first.
    pub fn trash_file(&self, abs: &Path) -> io::Result<()> {
        self.hooks.trash(abs)?;
        self.lock().changed = true;
        Ok(())
    }

    /// Writes `text` over the note when its bytes still hash to `expect` (else `Changed`), as a merge this computer
    /// wrote (`NoteStore::write_merged`). Text the note holds already isn't written again. True when the file was
    /// written.
    fn put_note(&self, note: &Path, expect: &str, text: &str) -> Result<bool, SyncError> {
        if hex_hash(text.as_bytes()) == expect {
            let abs = self.store.resolve(note)?;
            return if hex_hash(&fs::read(&abs).map_err(read_error)?) == expect { Ok(false) } else { Err(SyncError::Changed) };
        }
        self.store.write_merged(note, expect, text).map_err(store_error)?;
        Ok(true)
    }

    /// Whether the note's bytes hash to `hash`. A note still in the cloud isn't read: it's taken as changed.
    fn holds(&self, note: &Path, hash: &str) -> bool {
        let Ok(abs) = self.store.resolve(note) else { return false };
        !self.store.is_stand_in(&abs) && fs::read(&abs).is_ok_and(|bytes| hex_hash(&bytes) == hash)
    }

    /// The held copy `held` of `note`, which this computer just wrote with `text`: already told of, so it doesn't toast,
    /// and a choice from the next run.
    fn hold(&self, note: &Path, held: &Path, text: &str, now_ms: i64) {
        self.history.tell(held, &hex_hash(text.as_bytes()));
        let found = Found { note: note.to_path_buf(), copy: CopyRef::File(held.to_path_buf()), kind: Kind::Held };
        self.lock().see(found, now_ms);
    }

    /// The note `note`, written by an action: named in the next run's `Ran::written`, to index again.
    fn wrote(&self, note: &Path) {
        let mut st = self.lock();
        if !st.written.iter().any(|n| n == note) {
            st.written.push(note.to_path_buf());
        }
        st.changed = true;
    }

    /// Records what became of the copy `t`, unless it was forgotten meanwhile (`full`). One found again meanwhile is
    /// tried again at the next run, whatever this one found. A choice stays as it was when nothing could be read.
    fn record(&self, t: &Taken, outcome: Outcome, ran: &mut Ran) {
        let mut st = self.lock();
        let Some(k) = st.copies.get_mut(&t.copy) else { return };
        let again = k.sighting != t.sighting;
        let status = match outcome {
            Outcome::Forget if !again => {
                ran.changed |= k.choice.is_some();
                st.copies.remove(&t.copy);
                return;
            }
            Outcome::Forget | Outcome::Again => Status::Ready,
            Outcome::Left => Status::Left,
            Outcome::Wait(at) => {
                ran.changed |= k.choice.take().is_some();
                Status::Waiting(at)
            }
            Outcome::Choose(c) => {
                ran.changed |= k.choice.as_ref() != Some(&c);
                k.choice = Some(c);
                Status::Left
            }
        };
        k.status = if again { Status::Ready } else { status };
    }

    /// Tries the copy `t`: when a side is missing or in the cloud, that's all; otherwise both are read and settled
    /// (`attempt`), from the reading again while the note changes under the merge's write, up to `RESTARTS` times.
    ///
    /// A copy whose note is gone is renamed back to the note once it has been known for `WAIT_MS` with the note still
    /// gone: a sync program may move the note aside only for a moment. One present at the first run (`History::is_held`)
    /// is left alone, as it was before syncing came.
    fn settle(&self, t: &Taken, now_ms: i64, pass: &mut Pass) -> Outcome {
        let root = self.store.root();
        let x_abs = root.join(&t.note);
        // A file in the cloud is there, even when only its iCloud stub is.
        let there = |abs: &Path| abs.exists() || self.store.is_stand_in(abs);
        let file = match &t.copy {
            CopyRef::File(copy) => {
                let y_abs = root.join(copy);
                if !there(&y_abs) {
                    return Outcome::Forget;
                }
                Some((copy.as_path(), y_abs))
            }
            CopyRef::Hidden { .. } => None,
        };
        if !there(&x_abs) {
            // iCloud's hidden versions go with their note.
            let Some((copy, y_abs)) = &file else { return Outcome::Forget };
            // An orphan from before the first run: never a note again, nor a choice.
            if self.history.is_held(copy) {
                return Outcome::Forget;
            }
            // A copy in the cloud is fetched first: its stub can't be renamed.
            if self.store.is_stand_in(y_abs) {
                pass.ran.fetch.push(copy.to_path_buf());
                return Outcome::Left;
            }
            // A deletion lost to an edit: the copy becomes the note again, where something shows it. A same-id
            // copy's note is the index's to elect.
            if t.kind == Kind::SameId {
                return Outcome::Again;
            }
            let due = t.first_ms + WAIT_MS;
            if now_ms < due {
                return Outcome::Wait(due);
            }
            return match self.store.rename_copy_back(copy, &t.note) {
                Ok(()) => {
                    pass.ran.written.push(t.note.clone());
                    pass.ran.changed = true;
                    Outcome::Forget
                }
                Err(e) => {
                    log::warn!("sync: renaming {} back to {}: {e}", copy.display(), t.note.display());
                    Outcome::Again
                }
            };
        }
        let mut in_cloud = Vec::new();
        if self.store.is_stand_in(&x_abs) {
            in_cloud.push(t.note.clone());
        }
        if let Some((copy, y_abs)) = &file {
            if self.store.is_stand_in(y_abs) {
                in_cloud.push(copy.to_path_buf());
            }
        }
        if !in_cloud.is_empty() {
            pass.ran.fetch.extend(in_cloud);
            return Outcome::Left;
        }
        let pair = Pair { t, x_abs, file };
        for _ in 0..=RESTARTS {
            if let Some(outcome) = self.attempt(&pair, now_ms, pass) {
                return outcome;
            }
        }
        log::warn!("sync: {} kept changing during its merge: tried again at the next run", t.note.display());
        Outcome::Again
    }

    /// Settles a pair from both sides read now: an identical copy goes, a held copy waits for a choice (the two sides
    /// side by side, `merge::compare_note`), the history's ancestry keeps the newer at once, and a copy due merges.
    /// `None` when the note changed under the merge's write, to read again.
    fn attempt(&self, p: &Pair<'_>, now_ms: i64, pass: &mut Pass) -> Option<Outcome> {
        let y = match (&p.file, &p.t.version) {
            (Some((_, y_abs)), _) => fs::read(y_abs),
            (None, Some(v)) => Ok(v.text.clone().into_bytes()),
            // A hidden version without its text has nothing to settle.
            (None, None) => return Some(Outcome::Forget),
        };
        let (x, y) = match (fs::read(&p.x_abs), y) {
            (Ok(x), Ok(y)) => (x, y),
            (Err(e), _) | (_, Err(e)) => {
                log::warn!("sync: reading {} and its copy: {e}", p.t.note.display());
                return Some(Outcome::Again);
            }
        };
        let (Ok(x), Ok(y)) = (String::from_utf8(x), String::from_utf8(y)) else {
            log::warn!("sync: {} or its copy {} isn't UTF-8 text: both left as they are", p.t.note.display(), p.y_path().display());
            return Some(Outcome::Left);
        };
        let s = Sides::new(&p.t.note, x, y);
        // An identical copy carries no text of its own: it goes, held or not.
        if s.x == s.y {
            return Some(self.finish(p, now_ms, &mut pass.ran));
        }
        let held = match &p.file {
            Some((copy, _)) => self.history.is_held(copy),
            None => self.before_first_run(p.t.version.as_ref()),
        };
        if p.t.kind == Kind::Held || held {
            self.tell(p, &s, &mut pass.ran);
            return Some(Outcome::Choose(self.choice(p, &s, compare_note(&s.x, &s.y))));
        }
        match self.ancestry(&s) {
            Some(Ancestry::InX) => return Some(self.finish(p, now_ms, &mut pass.ran)),
            Some(Ancestry::Newer) => return self.write(p, &s, None, &s.y, now_ms, pass),
            None => {}
        }
        let written = self.written(&s);
        let due = if written.y { p.t.first_ms } else { p.t.first_ms + WAIT_MS };
        if now_ms < due {
            return Some(Outcome::Wait(due));
        }
        let replaced: Vec<&str> = pass.replaced.iter().filter(|(key, _)| *key == s.key).map(|(_, hash)| hash.as_str()).collect();
        match self.merge(&s, written, &replaced) {
            Ok((text, base)) => self.write(p, &s, base.as_deref(), &text, now_ms, pass),
            Err(conflict) => {
                self.tell(p, &s, &mut pass.ran);
                Some(Outcome::Choose(self.choice(p, &s, conflict)))
            }
        }
    }

    /// What the history knows of the pair: X holds this very copy's merge already, or one side descends from the other
    /// through this computer's writes. When each is the other's ancestor (bytes repeated in the history), neither is
    /// the newer, and nothing is known.
    fn ancestry(&self, s: &Sides) -> Option<Ancestry> {
        if self.merged_already(s) {
            return Some(Ancestry::InX);
        }
        match (self.history.is_ancestor(s.key, &s.hy, &s.hx), self.history.is_ancestor(s.key, &s.hx, &s.hy)) {
            (true, false) => Some(Ancestry::InX),
            (false, true) => Some(Ancestry::Newer),
            _ => None,
        }
    }

    /// Which sides this computer wrote.
    fn written(&self, s: &Sides) -> Written {
        Written { x: self.history.written_here(s.key, &s.hx), y: self.history.written_here(s.key, &s.hy) }
    }

    /// Merges the pair against the history's best base (`merge::merge_note`), none of the versions `replaced` among the
    /// candidates: the merged text and that base, if any; or the regions that wait for a choice.
    fn merge(&self, s: &Sides, written: Written, replaced: &[&str]) -> Result<(String, Option<String>), Conflict> {
        let exclude: Vec<&str> = [s.hx.as_str(), s.hy.as_str()].into_iter().chain(replaced.iter().copied()).collect();
        let candidates = self.history.candidates(s.key, &exclude);
        let shared = self.history.shared_lines(s.key);
        match merge_note_based(&Inputs { x: &s.x, y: &s.y, candidates: &candidates, written, shared: &shared }) {
            (Merged::Clean(text), base) => Ok((text, base.map(|c| c.text.clone()))),
            (Merged::Conflicted(conflict), _) => Err(conflict),
        }
    }

    /// Writes `result`, merged from both sides against `base` (none when Y simply follows X), over the note, then puts
    /// the copy away and records the merge. A result that is X as it is isn't written: the file would change for
    /// nothing; one written is a version the run's later merges of the note never take as their base (`Pass`). `None`
    /// when the note changed since it was read.
    fn write(&self, p: &Pair<'_>, s: &Sides, base: Option<&str>, result: &str, now_ms: i64, pass: &mut Pass) -> Option<Outcome> {
        if result != s.x {
            match self.store.write_merged(&p.t.note, &s.hx, result) {
                Ok(()) => {}
                Err(StoreError::Conflict) => return None,
                Err(e) => {
                    log::warn!("sync: writing {}: {e}", p.t.note.display());
                    return Some(Outcome::Again);
                }
            }
            pass.ran.written.push(p.t.note.clone());
            pass.ran.changed = true;
            pass.replaced.push((s.key, s.hx.clone()));
        }
        let outcome = self.finish(p, now_ms, &mut pass.ran);
        self.record_merge(&p.t.note, s, base, result, now_ms);
        Some(outcome)
    }

    /// Records the merge of the note's two sides into `result`, for "Merged automatically" and Undo, its texts kept.
    fn record_merge(&self, note: &Path, s: &Sides, base: Option<&str>, result: &str, now_ms: i64) {
        let keep = |text: &str| self.history.keep_text(text);
        let m = MergeRecord { id: 0, key: s.key, rel_path: note.to_path_buf(), at_ms: now_ms, x: keep(&s.x), y: keep(&s.y), base: base.map(keep), result: keep(result) };
        if let Err(e) = self.history.add_merge(&m) {
            log::warn!("history: recording the merge of {}: {e}", note.display());
        }
    }

    /// Puts the settled copy away (`put_away`). When that fails, the copy is tried again at the next run, which finds
    /// the note already holds its merge (`merged_already`).
    fn finish(&self, p: &Pair<'_>, now_ms: i64, ran: &mut Ran) -> Outcome {
        match self.put_away(&p.t.note, &p.t.copy, now_ms) {
            Ok(()) => {
                ran.changed = true;
                Outcome::Forget
            }
            Err(e) => {
                match &p.file {
                    Some((_, y_abs)) => log::warn!("sync: moving {} to the Trash: {e}", y_abs.display()),
                    None => log::warn!("sync: resolving iCloud's versions of {}: {e}", p.t.note.display()),
                }
                Outcome::Again
            }
        }
    }

    /// Puts away a settled copy of `note`: a file goes to the Trash (one gone already is away); iCloud's hidden version
    /// is settled (`settle_hidden`).
    fn put_away(&self, note: &Path, copy: &CopyRef, now_ms: i64) -> io::Result<()> {
        match copy {
            CopyRef::File(rel) => {
                let abs = self.store.root().join(rel);
                self.hooks.trash(&abs).or_else(|e| if abs.exists() || self.store.is_stand_in(&abs) { Err(e) } else { Ok(()) })
            }
            CopyRef::Hidden { .. } => self.settle_hidden(note, copy, now_ms),
        }
    }

    /// iCloud's hidden version `copy` of `note` is settled: it's kept as settled until the note's versions are resolved.
    /// They're resolved together, once none known is pending and every version iCloud reports now, asked again, is
    /// settled; the resolve marks resolved and removes only the settled ones, so a version that came after the ask is
    /// left alone. A version the engine hasn't seen is a copy from `now_ms` (`State::add_hidden`), settled before the
    /// resolve.
    fn settle_hidden(&self, note: &Path, copy: &CopyRef, now_ms: i64) -> io::Result<()> {
        {
            let mut st = self.lock();
            if let Some(v) = st.copies.get(copy).and_then(|k| k.version.clone()) {
                let settled = st.settled.entry(note.to_path_buf()).or_default();
                if !settled_already(settled, &v) {
                    settled.push(v);
                }
            }
            if st.copies.keys().any(|c| c != copy && matches!(c, CopyRef::Hidden { note: n, .. } if n == note)) {
                return Ok(());
            }
        }
        let abs = self.store.root().join(note);
        // Asked with the lock released: the hooks read the versions.
        let reported = self.hooks.hidden_versions(&abs);
        let settled = {
            let mut st = self.lock();
            let settled = st.settled.get(note).cloned().unwrap_or_default();
            let unseen: Vec<HiddenVersion> = reported.into_iter().filter(|v| !settled_already(&settled, v)).collect();
            if !unseen.is_empty() {
                for v in unseen {
                    st.add_hidden(note, v, now_ms);
                }
                return Ok(());
            }
            settled
        };
        self.hooks.resolve_hidden(&abs, &settled)?;
        self.lock().settled.remove(note);
        Ok(())
    }

    /// Whether iCloud's hidden version `v` may be from before the first run: modified before it (`History::seeded_at`),
    /// or with no time. Like a copy present at the first run, it waits for a choice.
    fn before_first_run(&self, v: Option<&HiddenVersion>) -> bool {
        match (v.map(|v| v.modified), self.history.seeded_at()) {
            (Some(None), _) => true,
            (Some(Some(modified)), Some(at)) => modified.timestamp_millis() < at,
            _ => false,
        }
    }

    /// Whether the note holds a merge of this very copy already: one the copy outlived.
    fn merged_already(&self, s: &Sides) -> bool {
        self.history.merges_since(i64::MIN).iter().any(|m| m.key == s.key && m.y == s.hy && m.result == s.hx)
    }

    /// A new choice is told of once per copy and version (`History::told`): its note goes in `new_choices`, once a run.
    fn tell(&self, p: &Pair<'_>, s: &Sides, ran: &mut Ran) {
        if self.history.told(p.y_path(), &s.hy) {
            return;
        }
        self.history.tell(p.y_path(), &s.hy);
        if !ran.new_choices.contains(&p.t.note) {
            ran.new_choices.push(p.t.note.clone());
        }
    }

    /// The pair as a choice between `conflict`'s regions.
    fn choice(&self, p: &Pair<'_>, s: &Sides, conflict: Conflict) -> Choice {
        let modified = |abs: &Path| fs::metadata(abs).and_then(|m| m.modified()).ok().map(|t| DateTime::<Local>::from(t).fixed_offset());
        let y_modified = match &p.file {
            Some((_, y_abs)) => modified(y_abs),
            None => p.t.version.as_ref().and_then(|v| v.modified),
        };
        Choice {
            note: p.t.note.clone(),
            copy: p.t.copy.clone(),
            conflict,
            x_hash: s.hx.clone(),
            y_hash: s.hy.clone(),
            x_here: self.history.written_here(s.key, &s.hx),
            y_here: self.history.written_here(s.key, &s.hy),
            x_modified: modified(&p.x_abs),
            y_modified,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copies::{copy_name, held_copy_name, CopyName};
    use crate::fsutil::{content_hash, is_note_file};
    use crate::merge::Region;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    const NOTE: &str = "n.md";
    const COPY: &str = "n.sync-conflict-20261123-104200-ABCDEFG.md";
    /// When the history saw the versions a test starts from: before anything the test does.
    const SEEN_MS: i64 = 1_000;

    /// `secs` after 10:42 on 2026-11-23.
    fn at(secs: i64) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-11-23T10:42:00-08:00").unwrap() + chrono::Duration::seconds(secs)
    }

    fn ms(secs: i64) -> i64 {
        at(secs).timestamp_millis()
    }

    /// Hooks whose Trash is a second temp folder, each call recorded; `fail_next` makes the next one fail. iCloud's
    /// hidden versions are kept by their note's absolute path, and resolving a note's takes away the ones listed; each
    /// resolve is recorded, with the ids it was given. `arriving` is a version iCloud adds to the note just after the
    /// next ask for its versions.
    struct FakeHooks {
        bin: tempfile::TempDir,
        trashed: Mutex<Vec<PathBuf>>,
        fail_next: AtomicBool,
        versions: Mutex<HashMap<PathBuf, Vec<HiddenVersion>>>,
        arriving: Mutex<Option<HiddenVersion>>,
        resolved: Mutex<Vec<(PathBuf, Vec<String>)>>,
    }

    impl SyncHooks for FakeHooks {
        fn trash(&self, abs: &Path) -> io::Result<()> {
            if self.fail_next.swap(false, SeqCst) {
                return Err(io::Error::other("the Trash is away"));
            }
            let mut trashed = self.trashed.lock().unwrap();
            let name = format!("{}-{}", trashed.len(), abs.file_name().unwrap().to_string_lossy());
            fs::rename(abs, self.bin.path().join(name))?;
            trashed.push(abs.to_path_buf());
            Ok(())
        }

        fn hidden_versions(&self, abs: &Path) -> Vec<HiddenVersion> {
            let mut versions = self.versions.lock().unwrap();
            let now = versions.get(abs).cloned().unwrap_or_default();
            if let Some(v) = self.arriving.lock().unwrap().take() {
                versions.entry(abs.to_path_buf()).or_default().push(v);
            }
            now
        }

        fn resolve_hidden(&self, abs: &Path, listed: &[HiddenVersion]) -> io::Result<()> {
            if let Some(versions) = self.versions.lock().unwrap().get_mut(abs) {
                versions.retain(|v| !listed.iter().any(|l| l.id == v.id));
            }
            let ids = listed.iter().map(|v| v.id.clone()).collect();
            self.resolved.lock().unwrap().push((abs.to_path_buf(), ids));
            Ok(())
        }
    }

    /// Runs `f`, and returns what it gave with the messages it logged at `warn` or above on this thread. The first call
    /// sets a logger that keeps each thread's messages while it is asked to.
    fn warnings_from<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
        use std::cell::RefCell;
        thread_local! {
            static KEPT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
        }
        struct Keeper;
        impl log::Log for Keeper {
            fn enabled(&self, m: &log::Metadata) -> bool {
                m.level() <= log::Level::Warn
            }
            fn log(&self, r: &log::Record) {
                if self.enabled(r.metadata()) {
                    KEPT.with(|k| k.borrow_mut().as_mut().map(|v| v.push(r.args().to_string())));
                }
            }
            fn flush(&self) {}
        }
        static SET: std::sync::Once = std::sync::Once::new();
        SET.call_once(|| {
            if log::set_logger(&Keeper).is_ok() {
                log::set_max_level(log::LevelFilter::Warn);
            }
        });
        KEPT.with(|k| *k.borrow_mut() = Some(Vec::new()));
        let r = f();
        (r, KEPT.with(|k| k.borrow_mut().take().unwrap_or_default()))
    }

    /// A notes folder with a store recording in an in-memory history, and an engine on both with `FakeHooks`. Nothing
    /// is in the cloud until a test says so.
    struct Fx {
        dir: tempfile::TempDir,
        store: Arc<NoteStore>,
        history: Arc<History>,
        hooks: Arc<FakeHooks>,
        syncer: Syncer,
        id: Ulid,
    }

    impl Fx {
        fn new() -> Fx {
            let dir = tempfile::tempdir().unwrap();
            let history = Arc::new(History::in_memory());
            let store = Arc::new(NoteStore::open(dir.path()).unwrap().with_history(history.clone()));
            store.set_stand_in_check(Arc::new(|_: &Path| false));
            let hooks = Arc::new(FakeHooks {
                bin: tempfile::tempdir().unwrap(),
                trashed: Mutex::default(),
                fail_next: AtomicBool::new(false),
                versions: Mutex::default(),
                arriving: Mutex::default(),
                resolved: Mutex::default(),
            });
            let syncer = Syncer::new(store.clone(), history.clone(), hooks.clone());
            Fx { dir, store, history, hooks, syncer, id: Ulid::new() }
        }

        /// Another engine on the same folder and history: the app after a restart.
        fn restarted(&self) -> Syncer {
            Syncer::new(self.store.clone(), self.history.clone(), self.hooks.clone())
        }

        /// The note's text: its front matter, then `body`.
        fn note(&self, body: &str) -> String {
            format!("---\nid: {}\n---\n{body}", self.id)
        }

        fn abs(&self, rel: impl AsRef<Path>) -> PathBuf {
            self.dir.path().join(rel)
        }

        fn write(&self, rel: impl AsRef<Path>, text: &str) {
            fs::write(self.abs(rel), text).unwrap();
        }

        fn read(&self, rel: impl AsRef<Path>) -> String {
            fs::read_to_string(self.abs(rel)).unwrap()
        }

        fn exists(&self, rel: impl AsRef<Path>) -> bool {
            self.abs(rel).exists()
        }

        /// iCloud's hidden versions of the note, as the hooks report them from now on: the texts, the first modified at
        /// `at(0)` with the id `version 0`, the next at `at(1)` with `version 1`, and so on.
        fn hide(&self, texts: Vec<String>) {
            let versions = texts
                .into_iter()
                .zip(0..)
                .map(|(text, secs)| HiddenVersion { id: format!("version {secs}"), text, modified: Some(at(secs)) })
                .collect();
            self.hooks.versions.lock().unwrap().insert(self.abs(NOTE), versions);
        }

        /// The notes resolved, one per resolve.
        fn resolved(&self) -> Vec<PathBuf> {
            self.hooks.resolved.lock().unwrap().iter().map(|(note, _)| note.clone()).collect()
        }

        /// The ids each resolve was given.
        fn resolved_ids(&self) -> Vec<Vec<String>> {
            self.hooks.resolved.lock().unwrap().iter().map(|(_, ids)| ids.clone()).collect()
        }

        /// `text` as a version another device had: the first run's pass saw it.
        fn seen(&self, text: &str) {
            self.history.observed(self.id, Path::new(NOTE), text, Source::Seen, SEEN_MS).unwrap();
        }

        /// `text` as a version this computer wrote over `parent`.
        fn here(&self, text: &str, parent: &str) {
            let parent = hex_hash(parent.as_bytes());
            self.history.wrote(self.id, Path::new(NOTE), text, Some(&parent), false, SEEN_MS + 1).unwrap();
        }

        fn trashed(&self) -> Vec<PathBuf> {
            self.hooks.trashed.lock().unwrap().clone()
        }

        fn text(&self, hash: &str) -> String {
            self.history.text(hash).unwrap()
        }
    }

    /// The copy at `copy`, found by its name alone.
    fn definite(copy: &str) -> Found {
        let Some(CopyName::Definite { note }) = copy_name(Path::new(copy)) else { panic!("{copy} is no conflict copy") };
        Found { note, copy: CopyRef::File(copy.into()), kind: Kind::Definite }
    }

    fn paths(rels: &[&str]) -> Vec<PathBuf> {
        rels.iter().map(PathBuf::from).collect()
    }

    /// The shared version S, seen; the note X, S plus another device's line at its end; its copy Y at `COPY`, S plus
    /// this computer's line after its first, written here when `y_here`: a pair that merges cleanly. Returns (S, X, Y).
    fn diverged(fx: &Fx, y_here: bool) -> (String, String, String) {
        diverged_at(fx, COPY, y_here)
    }

    /// `diverged` with Y at `copy`.
    fn diverged_at(fx: &Fx, copy: &str, y_here: bool) -> (String, String, String) {
        let s = fx.note("one\ntwo\n");
        let (x, y) = (fx.note("one\ntwo\nfrom there\n"), fx.note("one\nfrom here\ntwo\n"));
        fx.seen(&s);
        if y_here {
            fx.here(&y, &s);
        }
        fx.write(NOTE, &x);
        fx.write(copy, &y);
        (s, x, y)
    }

    /// The shared version S, seen; the note X and its copy Y at `copy`, each changing S's second line, Y written here:
    /// a pair that waits for a choice. Returns (X, Y).
    fn conflicted(fx: &Fx, copy: &str) -> (String, String) {
        let s = fx.note("one\ntwo\nthree\n");
        let (x, y) = (fx.note("one\ntwo from there\nthree\n"), fx.note("one\ntwo from here\nthree\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.write(NOTE, &x);
        fx.write(copy, &y);
        (x, y)
    }

    /// `diverged`'s two lines, merged.
    fn both(fx: &Fx) -> String {
        fx.note("one\nfrom here\ntwo\nfrom there\n")
    }

    #[test]
    fn a_copy_this_computer_wrote_merges_at_once() {
        let fx = Fx::new();
        let (s, x, y) = diverged(&fx, true);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran, Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), both(&fx));
        assert!(!fx.exists(COPY));
        assert_eq!(fx.trashed(), [fx.abs(COPY)]);
        let merges = fx.history.merges_since(0);
        assert_eq!(merges.len(), 1);
        let m = &merges[0];
        assert_eq!((m.key, m.rel_path.as_path(), m.at_ms), (fx.id, Path::new(NOTE), ms(0)));
        let base = m.base.as_deref().map(|b| fx.text(b));
        assert_eq!((fx.text(&m.x), fx.text(&m.y), base, fx.text(&m.result)), (x.clone(), y, Some(s), both(&fx)));
        let last = fx.history.records(fx.id).pop().unwrap();
        assert_eq!(last, (Source::Merged, hex_hash(both(&fx).as_bytes()), Some(hex_hash(x.as_bytes()))));
        assert!(fx.syncer.choices().is_empty());
        assert_eq!(fx.syncer.next_due_ms(), None);
    }

    #[test]
    fn a_copy_from_elsewhere_waits_two_minutes() {
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, false);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran::default());
        fx.syncer.found(vec![definite(COPY)], ms(60)); // seen again: the wait runs from the first sighting
        assert_eq!(fx.syncer.run(at(119)), Ran::default());
        assert_eq!((fx.read(NOTE), fx.read(COPY)), (x, y));
        assert_eq!(fx.syncer.next_due_ms(), Some(ms(120)));
        let ran = fx.syncer.run(at(120));
        assert_eq!(ran.written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), both(&fx));
        assert!(!fx.exists(COPY));
    }

    #[test]
    fn a_copy_gone_before_its_wait_ends_is_forgotten() {
        let fx = Fx::new();
        let (_, x, _) = diverged(&fx, false);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        fs::remove_file(fx.abs(COPY)).unwrap(); // the device that wrote it merged it first
        assert_eq!(fx.syncer.run(at(120)), Ran::default());
        assert_eq!(fx.read(NOTE), x);
        assert_eq!(fx.syncer.next_due_ms(), None, "forgotten");
        assert!(fx.trashed().is_empty());
    }

    #[test]
    fn identical_copies_are_trashed_at_once() {
        let fx = Fx::new();
        let x = fx.note("one\n");
        fx.write(NOTE, &x);
        fx.write(COPY, &x); // the history knows neither: this computer didn't write them
        fx.syncer.found(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran, Ran { changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), x);
        assert_eq!(fx.trashed(), [fx.abs(COPY)]);
        assert!(fx.history.merges_since(0).is_empty());
    }

    #[test]
    fn a_known_ancestor_keeps_the_newer() {
        // Y is X's ancestor: this computer wrote X over it. Y is from elsewhere and goes at once all the same.
        let fx = Fx::new();
        let (old, new) = (fx.note("one\n"), fx.note("one\ntwo\n"));
        fx.seen(&old);
        fx.here(&new, &old);
        fx.write(NOTE, &new);
        fx.write(COPY, &old);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran { changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), new);
        assert!(!fx.exists(COPY));
        assert!(fx.history.merges_since(0).is_empty());

        // X is Y's ancestor: Y is written over it, and recorded as a merge with no base.
        let fx = Fx::new();
        let (old, new) = (fx.note("one\n"), fx.note("one\ntwo\n"));
        fx.seen(&old);
        fx.here(&new, &old);
        fx.write(NOTE, &old);
        fx.write(COPY, &new);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), new);
        assert!(!fx.exists(COPY));
        let m = fx.history.merges_since(0).pop().unwrap();
        assert_eq!((fx.text(&m.x), fx.text(&m.y), m.base, fx.text(&m.result)), (old, new.clone(), None, new));
    }

    /// Ancestry isn't strict when bytes repeat: here X was written, then Y over it, then X again, so each is the
    /// other's ancestor. Neither is taken as the newer: they merge against the base, and Y's line stays.
    #[test]
    fn ancestors_both_ways_are_merged() {
        let fx = Fx::new();
        let s = fx.note("one\n");
        let (x, y) = (fx.note("one\ntwo\n"), fx.note("one\ntwo\nthree\n"));
        fx.seen(&s);
        fx.here(&x, &s);
        fx.here(&y, &x);
        fx.here(&x, &y);
        let (hx, hy) = (hex_hash(x.as_bytes()), hex_hash(y.as_bytes()));
        assert!(fx.history.is_ancestor(fx.id, &hx, &hy) && fx.history.is_ancestor(fx.id, &hy, &hx));
        fx.write(NOTE, &x);
        fx.write(COPY, &y);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), y);
        assert!(!fx.exists(COPY));
        let m = fx.history.merges_since(0).pop().unwrap();
        assert_eq!(m.base, Some(hex_hash(s.as_bytes())), "a merge, not a fast-forward");
    }

    #[test]
    fn a_conflicted_pair_is_a_choice_told_once() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\nthree\n");
        let (x, y) = (fx.note("one\ntwo from there\nthree\n"), fx.note("one\ntwo from here\nthree\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.write(NOTE, &x);
        fx.write(COPY, &y);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran, Ran { new_choices: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!((fx.read(NOTE), fx.read(COPY)), (x.clone(), y.clone()), "both files untouched");
        assert!(fx.trashed().is_empty());
        let choices = fx.syncer.choices();
        assert_eq!(choices.len(), 1);
        let c = &choices[0];
        assert_eq!((c.note.as_path(), &c.copy), (Path::new(NOTE), &CopyRef::File(COPY.into())));
        assert_eq!((c.x_hash.clone(), c.x_here, c.y_here), (hex_hash(x.as_bytes()), false, true));
        assert_eq!(c.conflict.choices(), 1);
        assert!(c.x_modified.is_some() && c.y_modified.is_some());
        assert!(fx.syncer.has_choice(Path::new(NOTE)) && !fx.syncer.has_choice(Path::new("m.md")));
        assert_eq!(fx.syncer.conflicted_notes(), HashSet::from([PathBuf::from(NOTE)]));
        assert_eq!(fx.syncer.choice_count(), 1);

        assert_eq!(fx.syncer.run(at(300)), Ran::default(), "nothing new");
        let again = fx.restarted();
        again.found(vec![definite(COPY)], ms(600));
        let ran = again.run(at(600));
        assert!(ran.new_choices.is_empty(), "told once, across a restart");
        assert_eq!(again.choices(), choices);
        // A full scan without it: forgotten, which changes the choices.
        again.full(Vec::new(), ms(900));
        assert!(again.choices().is_empty() && again.conflicted_notes().is_empty());
        assert_eq!(again.choice_count(), 0);
        assert_eq!(again.run(at(900)), Ran { changed: true, ..Ran::default() });
    }

    #[test]
    fn copies_present_at_the_first_run_wait_for_a_choice() {
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true); // a pair that would merge cleanly at once
        assert!(!fx.history.seeded());
        fx.syncer.seed(&paths(&[NOTE]), &[definite(COPY)], ms(0));
        assert!(fx.history.seeded());
        assert!(fx.history.candidates(fx.id, &[]).iter().any(|c| c.text == x), "the note's text, seen");
        fx.syncer.full(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(3600));
        assert_eq!(ran, Ran { new_choices: paths(&[NOTE]), changed: true, ..Ran::default() }, "told once");
        assert_eq!((fx.read(NOTE), fx.read(COPY)), (x, y));
        assert_eq!(fx.syncer.choices().len(), 1);
        let again = fx.restarted();
        again.full(vec![definite(COPY)], ms(7200));
        assert!(again.run(at(7200)).new_choices.is_empty(), "not again, across a restart");
        // Only the first run: a copy present at a later one isn't held.
        let later = "n.sync-conflict-20261124-090000-ZZZZZZZ.md";
        fx.syncer.seed(&paths(&[NOTE]), &[definite(later)], ms(60));
        assert!(fx.history.is_held(Path::new(COPY)) && !fx.history.is_held(Path::new(later)));
    }

    #[test]
    fn a_held_copy_is_never_merged() {
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true);
        // Nōtrino's held copy by its name, and a sync program's copy the history holds.
        let held = "n (notrino conflict 2026-11-23 104205).md";
        fx.write(held, &y);
        fx.history.hold(Path::new(COPY));
        let named = Found { note: NOTE.into(), copy: CopyRef::File(held.into()), kind: Kind::Held };
        fx.syncer.found(vec![definite(COPY), named], ms(0));
        let ran = fx.syncer.run(at(3600));
        assert_eq!(ran, Ran { new_choices: paths(&[NOTE]), changed: true, ..Ran::default() }, "each told once, the note named once");
        assert_eq!((fx.read(NOTE), fx.read(COPY), fx.read(held)), (x.clone(), y.clone(), y.clone()));
        let choices = fx.syncer.choices();
        let copies: Vec<&CopyRef> = choices.iter().map(|c| &c.copy).collect();
        assert_eq!(copies, [&CopyRef::File(held.into()), &CopyRef::File(COPY.into())], "in copy-name order");
        assert!(choices.iter().all(|c| c.conflict == compare_note(&x, &y)));
        assert!([held, COPY].iter().all(|c| fx.history.told(Path::new(c), &hex_hash(y.as_bytes()))));
        let again = fx.restarted();
        again.found(vec![definite(COPY), Found { note: NOTE.into(), copy: CopyRef::File(held.into()), kind: Kind::Held }], ms(7200));
        assert!(again.run(at(7200)).new_choices.is_empty(), "not again, across a restart");
    }

    /// A held copy whose note is gone becomes the note again, as a sync program's copy does: nothing shows a file
    /// that isn't a note. It waits `WAIT_MS` first, in case the note is away only for a moment.
    #[test]
    fn a_held_copy_whose_note_is_gone_is_renamed_back() {
        let fx = Fx::new();
        let held = "n (notrino conflict 2026-11-23 104205).md";
        let y = fx.note("kept for a choice\n");
        fx.write(held, &y);
        let found = Found { note: NOTE.into(), copy: CopyRef::File(held.into()), kind: Kind::Held };
        fx.syncer.found(vec![found], ms(0));
        assert_eq!(fx.syncer.run(at(119)), Ran::default(), "not before its wait");
        assert_eq!(fx.syncer.run(at(120)), Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), y);
        assert!(!fx.exists(held));
        assert!(fx.syncer.choices().is_empty() && fx.trashed().is_empty());
    }

    #[test]
    fn a_definite_copy_whose_note_is_gone_is_renamed_back() {
        let fx = Fx::new();
        let y = fx.note("edited here\n");
        fx.write(COPY, &y);
        // A same-id copy whose note went stays as it is: the index elects another holder.
        fx.write("m 2.md", &y);
        let same = Found { note: "m.md".into(), copy: CopyRef::File("m 2.md".into()), kind: Kind::SameId };
        fx.syncer.found(vec![definite(COPY), same], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran::default(), "it waits `WAIT_MS` first");
        let ran = fx.syncer.run(at(120));
        assert_eq!(ran, Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), y);
        assert!(!fx.exists(COPY));
        assert!(fx.exists("m 2.md") && !fx.exists("m.md"));
        assert!(fx.trashed().is_empty());
    }

    #[test]
    fn the_merge_starts_again_when_the_note_changes_mid_merge() {
        let fx = Fx::new();
        diverged(&fx, true);
        let (p, mut once) = (fx.abs(NOTE), true);
        fx.store.set_between_read_and_write(move || {
            if std::mem::take(&mut once) {
                let text = fs::read_to_string(&p).unwrap();
                fs::write(&p, text + "late line\n").unwrap();
            }
        });
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), fx.note("one\nfrom here\ntwo\nfrom there\nlate line\n"));
        assert!(!fx.exists(COPY));
    }

    #[test]
    fn two_copies_of_one_note_merge_one_after_another() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\n");
        fx.seen(&s);
        let (a, b) = ("n.sync-conflict-20261123-104200-AAAAAAA.md", "n.sync-conflict-20261123-104300-BBBBBBB.md");
        for (copy, body) in [(a, "from A\none\ntwo\n"), (b, "one\nfrom B\ntwo\n")] {
            let text = fx.note(body);
            fx.here(&text, &s);
            fx.write(copy, &text);
        }
        fx.write(NOTE, &fx.note("one\ntwo\nfrom there\n"));
        fx.syncer.found(vec![definite(b), definite(a)], ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran.written, paths(&[NOTE, NOTE]));
        assert_eq!(fx.read(NOTE), fx.note("from A\none\nfrom B\ntwo\nfrom there\n"), "B merged into A's result");
        assert_eq!(fx.trashed(), [fx.abs(a), fx.abs(b)]);
        assert_eq!(fx.history.merges_since(0).len(), 2);
    }

    #[test]
    fn a_copy_of_a_copy_merges_into_the_note() {
        let fx = Fx::new();
        diverged(&fx, true);
        let twice = "n.sync-conflict-20261123-104200-ABCDEFG.sync-conflict-20261123-104500-HIJKLMN.md";
        fs::rename(fx.abs(COPY), fx.abs(twice)).unwrap();
        let found = definite(twice);
        assert_eq!(found.note, PathBuf::from(NOTE));
        fx.syncer.found(vec![found], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), both(&fx));
        assert_eq!(fx.trashed(), [fx.abs(twice)]);
    }

    /// A note still in the cloud is never read here: it's asked for (`Ran::fetch`), and merged once it's found again.
    /// The file can't be read while it's in the cloud, so a read would find nothing to fetch.
    #[cfg(unix)]
    #[test]
    fn a_copy_whose_note_is_in_the_cloud_waits_for_it() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true);
        let in_cloud = Arc::new(AtomicBool::new(true));
        let flag = in_cloud.clone();
        fx.store.set_stand_in_check(Arc::new(move |abs: &Path| flag.load(SeqCst) && abs.ends_with(NOTE)));
        fs::set_permissions(fx.abs(NOTE), fs::Permissions::from_mode(0o000)).unwrap();
        fx.syncer.found(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(0));
        let again = fx.syncer.run(at(1));
        fs::set_permissions(fx.abs(NOTE), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ran, Ran { fetch: paths(&[NOTE]), ..Ran::default() });
        assert_eq!(again, Ran::default(), "asked for once, until it's found again");
        assert_eq!((fx.read(NOTE), fx.read(COPY)), (x, y));
        in_cloud.store(false, SeqCst);
        fx.syncer.found(vec![definite(COPY)], ms(30));
        assert_eq!(fx.syncer.run(at(30)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), both(&fx));
        assert!(!fx.exists(COPY));
    }

    /// A copy the Trash refused stays known: the next run finds the note already holds the merge, and trashes the copy
    /// without merging again.
    #[test]
    fn a_copy_the_trash_refused_goes_at_the_next_run() {
        let fx = Fx::new();
        diverged(&fx, true);
        fx.hooks.fail_next.store(true, SeqCst);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert!(fx.exists(COPY));
        assert_eq!(fx.syncer.run(at(1)), Ran { changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), both(&fx));
        assert!(!fx.exists(COPY));
        assert_eq!(fx.history.merges_since(0).len(), 1);
    }

    /// An identical copy carries no text of its own, so it goes at once, even when it was present at the first run
    /// and is held.
    #[test]
    fn an_identical_first_run_copy_is_trashed() {
        let fx = Fx::new();
        let x = fx.note("one\n");
        fx.write(NOTE, &x);
        fx.write(COPY, &x);
        fx.syncer.seed(&paths(&[NOTE]), &[definite(COPY)], ms(0));
        fx.syncer.full(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran { changed: true, ..Ran::default() }, "no choice, nothing told");
        assert_eq!(fx.trashed(), [fx.abs(COPY)]);
        assert_eq!(fx.read(NOTE), x);
        assert!(fx.syncer.choices().is_empty());
    }

    /// A merge that keeps X as it is isn't written: the note isn't touched, and no merged version is recorded. The copy
    /// goes, and the merge is listed for Undo.
    #[test]
    fn a_merge_that_changes_nothing_leaves_the_note_alone() {
        let fx = Fx::new();
        // No history: Y's lines are all in X, in order, so the merge keeps X.
        let (x, y) = (fx.note("one\ntwo\nthree\n"), fx.note("one\nthree\n"));
        fx.write(NOTE, &x);
        fx.write(COPY, &y);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran::default(), "a copy from elsewhere waits");
        assert_eq!(fx.syncer.run(at(120)), Ran { changed: true, ..Ran::default() }, "nothing written");
        assert_eq!(fx.read(NOTE), x);
        assert_eq!(fx.trashed(), [fx.abs(COPY)]);
        assert!(fx.history.records(fx.id).is_empty(), "no version recorded");
        let m = fx.history.merges_since(0).pop().unwrap();
        assert_eq!((fx.text(&m.x), fx.text(&m.y), fx.text(&m.result)), (x.clone(), y, x));
    }

    /// A copy whose note is gone, there only as an iCloud stub, is fetched first: renaming the stub back would fail at
    /// every run. Once it has arrived, it becomes the note again.
    #[test]
    fn a_stub_only_copy_whose_note_is_gone_is_fetched() {
        let fx = Fx::new();
        fx.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with(COPY)));
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran { fetch: paths(&[COPY]), ..Ran::default() });
        assert_eq!(fx.syncer.run(at(1)), Ran::default(), "asked for once, until it's found again");
        let y = fx.note("edited here\n");
        fx.write(COPY, &y);
        fx.store.set_stand_in_check(Arc::new(|_: &Path| false));
        fx.syncer.found(vec![definite(COPY)], ms(30));
        assert_eq!(fx.syncer.run(at(30)), Ran::default(), "it waits `WAIT_MS` from its first sighting");
        assert_eq!(fx.syncer.run(at(120)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), y);
        assert!(!fx.exists(COPY));
    }

    /// The first run's pass logs each note it can't record: one it can't read, and one that isn't UTF-8 text.
    #[cfg(unix)]
    #[test]
    fn seeding_logs_each_note_it_skips() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new();
        let a = fx.note("readable\n");
        fx.write("a.md", &a);
        fs::write(fx.abs("b.md"), [0xff, 0xfe, b'\n']).unwrap();
        fx.write("c.md", "locked\n");
        fs::set_permissions(fx.abs("c.md"), fs::Permissions::from_mode(0o000)).unwrap();
        let ((), warnings) = warnings_from(|| fx.syncer.seed(&paths(&["a.md", "b.md", "c.md"]), &[], ms(0)));
        fs::set_permissions(fx.abs("c.md"), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("b.md") && warnings[1].contains("c.md"), "{warnings:?}");
        assert_eq!(fx.history.records(fx.id), [(Source::Seen, hex_hash(a.as_bytes()), None)]);
        assert!(fx.history.seeded());
    }

    /// A copy left waiting while its note was in the cloud is tried again once the note changes (it arrived): no new
    /// sighting of the copy is needed.
    #[cfg(unix)]
    #[test]
    fn a_copy_waiting_on_a_note_in_the_cloud_merges_once_the_note_arrives() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new();
        diverged(&fx, true);
        let in_cloud = Arc::new(AtomicBool::new(true));
        let flag = in_cloud.clone();
        fx.store.set_stand_in_check(Arc::new(move |abs: &Path| flag.load(SeqCst) && abs.ends_with(NOTE)));
        fs::set_permissions(fx.abs(NOTE), fs::Permissions::from_mode(0o000)).unwrap();
        fx.syncer.found(vec![definite(COPY)], ms(0));
        let ran = fx.syncer.run(at(0));
        fs::set_permissions(fx.abs(NOTE), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ran, Ran { fetch: paths(&[NOTE]), ..Ran::default() });
        in_cloud.store(false, SeqCst);
        fx.syncer.changed(&paths(&[NOTE]), ms(30));
        assert_eq!(fx.syncer.run(at(30)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), both(&fx));
        assert!(!fx.exists(COPY));
    }

    /// A choice made from the note's bytes is made again once the note changes: it's told once all the same, and a
    /// save then lands over the note as it is now.
    #[test]
    fn a_choice_is_rebuilt_when_its_note_changes() {
        let fx = Fx::new();
        conflicted(&fx, COPY);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).new_choices, paths(&[NOTE]));
        let later = fx.note("one\ntwo from there\nthree\nlater\n");
        fx.write(NOTE, &later);
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        assert_eq!(fx.syncer.run(at(60)), Ran { changed: true, ..Ran::default() }, "made again, not told again");
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.x_hash, hex_hash(later.as_bytes()));
        fx.syncer.save_choice(&c.copy, &c, &[Pick::Y], at(61)).unwrap();
        assert_eq!(fx.read(NOTE), fx.note("one\ntwo from here\nthree\nlater\n"));
    }

    #[test]
    fn saving_a_choice_writes_the_picks_and_trashes_the_copy() {
        let fx = Fx::new();
        let (x, _) = conflicted(&fx, COPY);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        let c = fx.syncer.choices().pop().unwrap();
        assert!(matches!(fx.syncer.save_choice(&c.copy, &c, &[], at(60)), Err(SyncError::Changed)), "one pick per region");
        assert_eq!(fx.read(NOTE), x);
        fx.syncer.save_choice(&c.copy, &c, &[Pick::XThenY], at(60)).unwrap();
        let chosen = fx.note("one\ntwo from there\ntwo from here\nthree\n");
        assert_eq!(fx.read(NOTE), chosen);
        assert!(!fx.exists(COPY));
        assert_eq!(fx.trashed(), [fx.abs(COPY)]);
        assert!(fx.syncer.choices().is_empty() && !fx.syncer.has_choice(Path::new(NOTE)));
        let last = fx.history.records(fx.id).pop().unwrap();
        assert_eq!(last, (Source::Merged, hex_hash(chosen.as_bytes()), Some(hex_hash(x.as_bytes()))));
        assert!(fx.history.merges_since(0).is_empty(), "a choice isn't an automatic merge");
        // The next run names the note, an own write the watcher skips, so it's indexed again.
        assert_eq!(fx.syncer.run(at(61)), Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert!(matches!(fx.syncer.save_choice(&c.copy, &c, &[Pick::X], at(62)), Err(SyncError::Gone)));
    }

    #[test]
    fn a_choice_saved_after_the_note_changed_is_refused() {
        let fx = Fx::new();
        let (_, y) = conflicted(&fx, COPY);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        let c = fx.syncer.choices().pop().unwrap();
        let later = fx.note("one\ntwo from there\nthree\nlater\n");
        fx.write(NOTE, &later);
        assert!(matches!(fx.syncer.save_choice(&c.copy, &c, &[Pick::Y], at(60)), Err(SyncError::Changed)));
        assert_eq!((fx.read(NOTE), fx.read(COPY)), (later.clone(), y));
        assert!(fx.trashed().is_empty());
        // The choice is made again from the note as it is now.
        assert!(fx.syncer.run(at(61)).new_choices.is_empty());
        assert_eq!(fx.syncer.choices()[0].x_hash, hex_hash(later.as_bytes()));
    }

    #[test]
    fn undo_puts_the_note_back_and_holds_the_copy() {
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        let items = fx.syncer.merged(ms(60));
        assert_eq!(items.len(), 1);
        let id = items[0].id;
        assert_eq!(items, [MergedItem { id, note: NOTE.into(), at_ms: ms(0), undoable: true }]);
        let held = fx.syncer.undo(id, at(60)).unwrap();
        assert_eq!(held, held_copy_name(Path::new(NOTE), at(60)));
        assert_eq!((fx.read(NOTE), fx.read(&held)), (x.clone(), y.clone()));
        assert!(fx.syncer.merged(ms(60)).is_empty() && fx.history.merge(id).is_none());
        assert!(matches!(fx.syncer.undo(id, at(61)), Err(SyncError::Gone)), "undone once");
        let ran = fx.syncer.run(at(61));
        assert_eq!(ran, Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() }, "no toast: this computer held it");
        let choices = fx.syncer.choices();
        assert_eq!(choices.len(), 1);
        assert_eq!((&choices[0].copy, &choices[0].conflict), (&CopyRef::File(held), &compare_note(&x, &y)));
    }

    #[test]
    fn undo_is_off_once_the_note_changed() {
        let fx = Fx::new();
        diverged(&fx, true);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        let edited = fx.note("one\nfrom here\ntwo\nfrom there\nedited\n");
        fx.write(NOTE, &edited);
        let items = fx.syncer.merged(ms(60));
        assert_eq!(items.len(), 1);
        assert!(!items[0].undoable);
        assert!(matches!(fx.syncer.undo(items[0].id, at(60)), Err(SyncError::Changed)));
        assert_eq!(fx.read(NOTE), edited);
        assert!(!fx.exists(held_copy_name(Path::new(NOTE), at(60))), "no held copy");
        assert_eq!(fx.syncer.merged(ms(60)), items, "still listed");
    }

    #[test]
    fn merged_items_last_seven_days() {
        let fx = Fx::new();
        let (x, other) = (fx.note("merged\n"), fx.note("changed since\n"));
        fx.write(NOTE, &x);
        let day = 24 * 60 * 60 * 1000;
        let record = |at_ms: i64, result: &str| {
            let keep = |text: &str| fx.history.keep_text(text);
            let m = MergeRecord { id: 0, key: fx.id, rel_path: NOTE.into(), at_ms, x: keep("x"), y: keep("y"), base: None, result: keep(result) };
            fx.history.add_merge(&m).unwrap()
        };
        record(ms(0) - 8 * day, &x);
        let week = record(ms(0) - 7 * day, &other);
        let hour = record(ms(0) - 3_600_000, &x);
        assert_eq!(
            fx.syncer.merged(ms(0)),
            [
                MergedItem { id: hour, note: NOTE.into(), at_ms: ms(0) - 3_600_000, undoable: true },
                MergedItem { id: week, note: NOTE.into(), at_ms: ms(0) - 7 * day, undoable: false },
            ]
        );
    }

    #[test]
    fn hold_body_writes_a_held_copy_beside_the_note() {
        let fx = Fx::new();
        let x = format!("---\nid: {}\ntags: [work]\n---\nold body\n", fx.id);
        fx.write(NOTE, &x);
        let held = fx.syncer.hold_body(Path::new(NOTE), "my edit\n", at(5)).unwrap();
        assert_eq!(held, held_copy_name(Path::new(NOTE), at(5)));
        assert_eq!(copy_name(&held), Some(CopyName::Held { note: NOTE.into() }));
        assert!(!is_note_file(&held));
        let text = fx.read(&held);
        let doc = frontmatter::parse(&text).unwrap();
        let fm = doc.fm.unwrap();
        assert_eq!((fm.get_str("id"), fm.get_tags(), doc.body.as_str()), (Some(fx.id.to_string()), vec!["work".to_string()], "my edit\n"));
        assert!(fx.store.is_own_write(&held, &content_hash(text.as_bytes())));
        assert_eq!(fx.read(NOTE), x, "the note is left as it is");
        let ran = fx.syncer.run(at(6));
        assert!(ran.new_choices.is_empty(), "no toast: this computer held it");
        assert_eq!(fx.syncer.choices().iter().map(|c| c.copy.clone()).collect::<Vec<_>>(), [CopyRef::File(held)]);
        // Another in the same second takes the next second's name.
        assert_eq!(fx.syncer.hold_body(Path::new(NOTE), "again\n", at(5)).unwrap(), held_copy_name(Path::new(NOTE), at(6)));
    }

    #[test]
    fn a_duplicate_that_merges_cleanly() {
        let fx = Fx::new();
        let dup = "n copy.md";
        let (_, x, y) = diverged_at(&fx, dup, true);
        assert_eq!(fx.syncer.merge_duplicate(Path::new(NOTE), Path::new(dup), at(0)).unwrap(), DupOutcome::Merged);
        assert_eq!(fx.read(NOTE), both(&fx));
        assert_eq!(fx.trashed(), [fx.abs(dup)]);
        let m = fx.history.merges_since(0).pop().unwrap();
        assert_eq!((fx.text(&m.x), fx.text(&m.y), fx.text(&m.result)), (x, y, both(&fx)), "listed, for Undo");
        assert_eq!(fx.syncer.run(at(1)), Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
    }

    /// Phase 2's count (§6): a merge chooses its base once, so with many candidates at most 20 are diffed in full.
    #[test]
    fn a_merge_chooses_its_base_once() {
        let fx = Fx::new();
        let dup = "n copy.md";
        diverged_at(&fx, dup, true);
        for i in 0..30 {
            fx.seen(&fx.note(&format!("unrelated {i}\n")));
        }
        crate::merge::FULL_DIFFS.with(|n| n.set(0));
        assert_eq!(fx.syncer.merge_duplicate(Path::new(NOTE), Path::new(dup), at(0)).unwrap(), DupOutcome::Merged);
        let diffs = crate::merge::FULL_DIFFS.with(|n| n.get());
        assert!((1..=20).contains(&diffs), "{diffs} candidates diffed in full");
    }

    #[test]
    fn a_duplicate_that_conflicts_becomes_a_held_copy() {
        let fx = Fx::new();
        let dup = "n copy.md";
        let (x, y) = conflicted(&fx, dup);
        assert_eq!(fx.syncer.merge_duplicate(Path::new(NOTE), Path::new(dup), at(0)).unwrap(), DupOutcome::NeedsChoice);
        let held = held_copy_name(Path::new(NOTE), at(0));
        assert!(!fx.exists(dup));
        assert_eq!((fx.read(NOTE), fx.read(&held)), (x, y));
        assert!(fx.trashed().is_empty() && fx.history.merges_since(0).is_empty());
        let ran = fx.syncer.run(at(1));
        assert!(ran.new_choices.is_empty(), "no toast: this computer held it");
        assert_eq!(fx.syncer.choices().iter().map(|c| c.copy.clone()).collect::<Vec<_>>(), [CopyRef::File(held)]);
    }

    #[test]
    fn keeping_a_duplicate_separate_gives_it_a_new_id() {
        let fx = Fx::new();
        let dup = "n copy.md";
        let x = fx.note("one\n");
        let y = format!("---\nid: {}\ncreated: 2026-11-20T09:00\n---\none\ntwo\n", fx.id);
        fx.write(NOTE, &x);
        fx.write(dup, &y);
        fx.syncer.keep_separate(Path::new(dup)).unwrap();
        let kept = fx.read(dup);
        let id = note_key(Path::new(dup), &kept);
        assert_ne!(id, fx.id);
        assert_eq!(kept, y.replace(&fx.id.to_string(), &id.to_string()), "only the id changes");
        assert_eq!(fx.read(NOTE), x);
        assert_eq!(fx.history.records(id).pop().unwrap().0, Source::Here);
        assert!(fx.store.is_own_write(Path::new(dup), &content_hash(kept.as_bytes())));
        assert_eq!(fx.syncer.run(at(0)), Ran { written: paths(&[dup]), changed: true, ..Ran::default() });
    }

    #[test]
    fn trashing_a_duplicate() {
        let fx = Fx::new();
        let dup = "n copy.md";
        fx.write(NOTE, &fx.note("one\n"));
        fx.write(dup, &fx.note("one\n"));
        fx.syncer.trash_duplicate(Path::new(dup)).unwrap();
        assert_eq!(fx.trashed(), [fx.abs(dup)]);
        assert!(fx.exists(NOTE));
        assert!(matches!(fx.syncer.trash_duplicate(Path::new(dup)), Err(SyncError::Gone)));
    }

    #[test]
    fn trash_file_goes_through_the_hooks() {
        let fx = Fx::new();
        fx.write(NOTE, &fx.note("one\n"));
        fx.syncer.trash_file(&fx.abs(NOTE)).unwrap();
        assert_eq!(fx.trashed(), [fx.abs(NOTE)]);
        assert!(!fx.exists(NOTE));
    }

    /// iCloud's hidden version of a note is a copy like a file: merged into the note, then the note's versions are
    /// resolved.
    #[test]
    fn icloud_versions_are_merged_and_resolved() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\n");
        let (x, y) = (fx.note("one\ntwo\nfrom there\n"), fx.note("one\nfrom here\ntwo\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.write(NOTE, &x);
        fx.hide(vec![y.clone()]);
        fx.syncer.changed(&paths(&[NOTE]), ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran { written: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), both(&fx));
        assert_eq!(fx.resolved(), [fx.abs(NOTE)]);
        assert!(fx.trashed().is_empty() && fx.syncer.choices().is_empty());
        let m = fx.history.merges_since(0).pop().unwrap();
        assert_eq!((fx.text(&m.x), fx.text(&m.y)), (x, y));
        // Resolved, they're gone: nothing more to do.
        fx.syncer.changed(&paths(&[NOTE]), ms(1));
        assert_eq!(fx.syncer.run(at(1)), Ran::default());
        assert_eq!(fx.resolved().len(), 1);
    }

    /// A note's hidden versions are resolved only once every one of them is settled: one that waits for a choice keeps
    /// them all until its choice is saved.
    #[test]
    fn two_icloud_versions_resolve_only_after_both_settle() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\nthree\n");
        let x = fx.note("one\ntwo from there\nthree\n");
        // The first adds a line and merges; the second changed the line X changed, and asks.
        let (added, changed) = (fx.note("one\ntwo\nthree\nfour\n"), fx.note("one\ntwo from here\nthree\n"));
        fx.seen(&s);
        fx.here(&added, &s);
        fx.here(&changed, &s);
        fx.write(NOTE, &x);
        fx.hide(vec![added, changed]);
        fx.syncer.changed(&paths(&[NOTE]), ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran, Ran { written: paths(&[NOTE]), new_choices: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), fx.note("one\ntwo from there\nthree\nfour\n"), "the first merged");
        assert!(fx.resolved().is_empty(), "the second waits for a choice");
        let c = fx.syncer.choices().pop().unwrap();
        assert!(matches!(&c.copy, CopyRef::Hidden { note, .. } if note == Path::new(NOTE)));
        assert_eq!((c.y_here, c.y_modified), (true, Some(at(1))));
        // Found again as the note changes, they're the same two: nothing is resolved, and nobody is told again.
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        assert!(fx.syncer.run(at(60)).new_choices.is_empty());
        assert!(fx.resolved().is_empty());
        assert_eq!(fx.syncer.choices(), std::slice::from_ref(&c));
        fx.syncer.save_choice(&c.copy, &c, &[Pick::Y], at(120)).unwrap();
        assert_eq!(fx.read(NOTE), fx.note("one\ntwo from here\nthree\nfour\n"));
        assert_eq!(fx.resolved(), [fx.abs(NOTE)]);
        assert!(fx.syncer.choices().is_empty());
    }

    /// A hidden version the hooks no longer report (resolved elsewhere) is forgotten, its choice with it.
    #[test]
    fn an_icloud_version_no_longer_reported_is_forgotten() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\nthree\n");
        let (x, y) = (fx.note("one\ntwo from there\nthree\n"), fx.note("one\ntwo from here\nthree\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.write(NOTE, &x);
        fx.hide(vec![y]);
        fx.syncer.changed(&paths(&[NOTE]), ms(0));
        assert_eq!(fx.syncer.run(at(0)).new_choices, paths(&[NOTE]));
        fx.hide(Vec::new());
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        assert!(fx.syncer.choices().is_empty());
        assert_eq!(fx.syncer.run(at(60)), Ran { changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), x);
        assert!(fx.resolved().is_empty());
    }

    /// Two copies of one note in one run: the first merges, and the second, which changed the line the note changed,
    /// waits for a choice. The note the first merge replaced is no base for it, so nothing is dropped.
    #[test]
    fn a_second_copy_that_changed_the_same_line_asks() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\nthree\n");
        fx.seen(&s);
        let (a, b) = ("n.sync-conflict-20261123-104200-AAAAAAA.md", "n.sync-conflict-20261123-104300-BBBBBBB.md");
        let (added, changed) = (fx.note("one\ntwo\nthree\nfour\n"), fx.note("one\ntwo from here\nthree\n"));
        for (copy, text) in [(a, &added), (b, &changed)] {
            fx.here(text, &s);
            fx.write(copy, text);
        }
        fx.write(NOTE, &fx.note("one\ntwo from there\nthree\n"));
        fx.syncer.found(vec![definite(a), definite(b)], ms(0));
        let ran = fx.syncer.run(at(0));
        assert_eq!(ran, Ran { written: paths(&[NOTE]), new_choices: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), fx.note("one\ntwo from there\nthree\nfour\n"));
        assert!(!fx.exists(a));
        assert_eq!(fx.read(b), changed);
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.copy, CopyRef::File(b.into()));
        let lines: Vec<&String> = c
            .conflict
            .regions
            .iter()
            .flat_map(|r| match r {
                Region::Same(l) => l.iter().collect::<Vec<_>>(),
                Region::Choice { x, y } => x.iter().chain(y).collect(),
            })
            .collect();
        for line in ["two from there", "two from here", "four"] {
            assert!(lines.iter().any(|l| *l == line), "{line} is missing: {c:?}");
        }
    }

    /// The note a merge replaced carries only one side's edits: no later copy of the note in the same run takes it as
    /// its base, even where it would merge the same.
    #[test]
    fn a_merge_never_takes_the_note_an_earlier_merge_replaced_as_base() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\nthree\n");
        fx.seen(&s);
        let (a, b) = ("n.sync-conflict-20261123-104200-AAAAAAA.md", "n.sync-conflict-20261123-104300-BBBBBBB.md");
        let (four, five) = (fx.note("one\ntwo\nthree\nfour\n"), fx.note("five\none\ntwo!\nthree\n"));
        for (copy, text) in [(a, &four), (b, &five)] {
            fx.here(text, &s);
            fx.write(copy, text);
        }
        let x = fx.note("one\ntwo!\nthree\n");
        fx.write(NOTE, &x);
        fx.syncer.found(vec![definite(a), definite(b)], ms(0));
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE, NOTE]));
        assert_eq!(fx.read(NOTE), fx.note("five\none\ntwo!\nthree\nfour\n"));
        // Newest first: the second merge's base is the shared version, not the note the first replaced.
        let merges = fx.history.merges_since(0);
        assert_eq!(merges.len(), 2);
        assert_eq!(merges[0].x, hex_hash(fx.note("one\ntwo!\nthree\nfour\n").as_bytes()));
        assert_eq!(merges[0].base, Some(hex_hash(s.as_bytes())));
    }

    /// A held copy this computer writes is this computer's text: recorded `Here` over the note as it is, so its side
    /// of the choice reads "This computer", and it's never a base.
    #[test]
    fn a_resolve_held_copy_is_labeled_this_computer() {
        let fx = Fx::new();
        let x = fx.note("changed on the other device\n");
        fx.write(NOTE, &x);
        let held = fx.syncer.hold_body(Path::new(NOTE), "my edit\n", at(5)).unwrap();
        let text = fx.read(&held);
        assert_eq!(fx.history.records(fx.id).pop().unwrap(), (Source::Here, hex_hash(text.as_bytes()), Some(hex_hash(x.as_bytes()))));
        assert!(fx.history.candidates(fx.id, &[]).iter().all(|c| c.text != text), "never a base");
        fx.syncer.run(at(6));
        let c = fx.syncer.choices().pop().unwrap();
        assert!(c.y_here && !c.x_here, "{c:?}");
    }

    /// A version iCloud reports only after the last `changed` isn't resolved away unread: asked again before the
    /// resolve, it's a copy like the rest, and the resolve waits until it's settled too.
    #[test]
    fn a_version_that_came_after_the_last_check_isnt_resolved_away() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\n");
        let (x, y, z) = (fx.note("one\ntwo\nfrom there\n"), fx.note("one\nfrom here\ntwo\n"), fx.note("zero\none\ntwo\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.here(&z, &s);
        fx.write(NOTE, &x);
        fx.hide(vec![y.clone()]);
        fx.syncer.changed(&paths(&[NOTE]), ms(0));
        fx.hide(vec![y, z]);
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert!(fx.resolved().is_empty(), "the new version isn't settled yet");
        assert_eq!(fx.syncer.run(at(1)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), fx.note("zero\none\nfrom here\ntwo\nfrom there\n"), "both merged");
        assert_eq!(fx.resolved(), [fx.abs(NOTE)]);
    }

    /// The resolve takes only the versions the engine settled: one iCloud adds after the engine's last ask, before the
    /// resolve, is left alone, and is a copy like the rest once it's reported.
    #[test]
    fn a_version_not_in_the_list_is_not_resolved() {
        let fx = Fx::new();
        let s = fx.note("one\ntwo\n");
        let (x, y, z) = (fx.note("one\ntwo\nfrom there\n"), fx.note("one\nfrom here\ntwo\n"), fx.note("zero\none\ntwo\n"));
        fx.seen(&s);
        fx.here(&y, &s);
        fx.here(&z, &s);
        fx.write(NOTE, &x);
        fx.hide(vec![y]);
        fx.syncer.changed(&paths(&[NOTE]), ms(0));
        let late = HiddenVersion { id: "late".into(), text: z, modified: Some(at(1)) };
        *fx.hooks.arriving.lock().unwrap() = Some(late.clone());
        assert_eq!(fx.syncer.run(at(0)).written, paths(&[NOTE]));
        assert_eq!(fx.resolved(), [fx.abs(NOTE)]);
        assert_eq!(fx.resolved_ids(), [["version 0"]], "only the settled one");
        assert_eq!(fx.hooks.hidden_versions(&fx.abs(NOTE)), [late], "left alone");
        fx.syncer.changed(&paths(&[NOTE]), ms(1));
        assert_eq!(fx.syncer.run(at(1)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), fx.note("zero\none\nfrom here\ntwo\nfrom there\n"), "both merged");
        assert_eq!(fx.resolved(), [fx.abs(NOTE), fx.abs(NOTE)]);
        assert_eq!(fx.resolved_ids(), [["version 0"], ["late"]]);
        assert!(fx.hooks.hidden_versions(&fx.abs(NOTE)).is_empty());
    }

    /// Picks are saved only onto the choice they were made on: once it's made again from other bytes, the old picks
    /// are refused, and nothing is written.
    #[test]
    fn a_choice_rebuilt_after_it_was_shown_refuses_the_old_picks() {
        let fx = Fx::new();
        conflicted(&fx, COPY);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        let shown = fx.syncer.choices().pop().unwrap();
        assert_eq!(shown.y_hash, hex_hash(fx.read(COPY).as_bytes()));
        let later = fx.note("one\ntwo from there\nthree\nlater\n");
        fx.write(NOTE, &later);
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        fx.syncer.run(at(60));
        let now = fx.syncer.choices().pop().unwrap();
        assert_ne!(now.x_hash, shown.x_hash);
        assert!(matches!(fx.syncer.save_choice(&shown.copy, &shown, &[Pick::Y], at(61)), Err(SyncError::Changed)));
        assert_eq!(fx.read(NOTE), later);
        assert!(fx.exists(COPY));
        fx.syncer.save_choice(&now.copy, &now, &[Pick::Y], at(62)).unwrap();
        assert_eq!(fx.read(NOTE), fx.note("one\ntwo from here\nthree\nlater\n"));
    }

    /// A hidden version from before the first run is held as a copy present then is: it waits for a choice, told once,
    /// even where it would merge.
    #[test]
    fn an_icloud_version_from_before_the_first_run_waits_for_a_choice() {
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true); // a pair that would merge cleanly at once
        fs::remove_file(fx.abs(COPY)).unwrap();
        fx.syncer.seed(&paths(&[NOTE]), &[], ms(0));
        assert_eq!(fx.history.seeded_at(), Some(ms(0)));
        let versions = vec![HiddenVersion { id: "old".into(), text: y.clone(), modified: Some(at(-60)) }];
        fx.hooks.versions.lock().unwrap().insert(fx.abs(NOTE), versions);
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        assert_eq!(fx.syncer.run(at(60)), Ran { new_choices: paths(&[NOTE]), changed: true, ..Ran::default() });
        assert_eq!(fx.read(NOTE), x);
        assert!(fx.resolved().is_empty());
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.conflict, compare_note(&x, &y));
        fx.syncer.changed(&paths(&[NOTE]), ms(120));
        assert!(fx.syncer.run(at(120)).new_choices.is_empty(), "told once");
        // One with no time may be as old: held too.
        let fx = Fx::new();
        let (_, x, y) = diverged(&fx, true);
        fs::remove_file(fx.abs(COPY)).unwrap();
        fx.syncer.seed(&paths(&[NOTE]), &[], ms(0));
        fx.hooks.versions.lock().unwrap().insert(fx.abs(NOTE), vec![HiddenVersion { id: "untimed".into(), text: y, modified: None }]);
        fx.syncer.changed(&paths(&[NOTE]), ms(60));
        assert_eq!(fx.syncer.run(at(60)).new_choices, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), x);
    }

    /// A sync program may move the note aside for a moment and put its new version in place. A copy whose note is
    /// away then isn't renamed back at once: only once it has been known for `WAIT_MS` with the note still gone. Here
    /// the note is back before that, and the copy merges into it.
    #[test]
    fn a_copy_whose_note_is_briefly_absent_is_not_renamed_back() {
        let fx = Fx::new();
        let (_, x, _) = diverged(&fx, true);
        let aside = "n.md.sb-aside";
        fs::rename(fx.abs(NOTE), fx.abs(aside)).unwrap();
        fx.syncer.found(vec![definite(COPY)], ms(0));
        assert_eq!(fx.syncer.run(at(0)), Ran::default(), "not renamed back yet");
        assert!(fx.exists(COPY) && !fx.exists(NOTE));
        assert_eq!(fx.syncer.next_due_ms(), Some(ms(120)));
        fs::rename(fx.abs(aside), fx.abs(NOTE)).unwrap();
        fx.syncer.changed(&paths(&[NOTE]), ms(5));
        assert_eq!(fx.syncer.run(at(5)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), both(&fx), "merged into the note, not over it");
        assert_ne!(fx.read(NOTE), x);
        assert!(!fx.exists(COPY));
    }

    /// A copy present at the first run whose note is gone is left as it was before syncing came: not renamed into a
    /// note, and not a choice. A copy that came later is renamed back once it has waited.
    #[test]
    fn an_orphan_copy_present_at_the_first_run_is_left_alone() {
        let fx = Fx::new();
        let y = fx.note("an old copy\n");
        fx.write(COPY, &y);
        fx.syncer.seed(&[], &[definite(COPY)], ms(0));
        for secs in [0, 120, 3600] {
            fx.syncer.full(vec![definite(COPY)], ms(secs));
            assert_eq!(fx.syncer.run(at(secs)), Ran::default());
        }
        assert_eq!(fx.read(COPY), y);
        assert!(!fx.exists(NOTE) && fx.syncer.choices().is_empty() && fx.trashed().is_empty());
        let later = "n.sync-conflict-20261124-090000-ZZZZZZZ.md";
        fx.write(later, &y);
        fx.syncer.found(vec![definite(later)], ms(3600));
        assert_eq!(fx.syncer.run(at(3600 + 120)).written, paths(&[NOTE]));
        assert_eq!(fx.read(NOTE), y);
        assert!(fx.exists(COPY) && !fx.exists(later));
    }

    /// Resolve…'s held copy is stamped `updated` as it's written, so its front matter always differs from the note's
    /// there. The choice merges the two front matters as a merge does (`updated` takes the later): nothing is asked
    /// about them, only about the bodies, and keeping both bodies writes a note that reads.
    #[test]
    fn a_resolve_copy_asks_nothing_about_updated() {
        let fx = Fx::new();
        let x = format!("---\nid: {}\nupdated: 2026-11-20T09:00:00-08:00\n---\nold body\n", fx.id);
        fx.write(NOTE, &x);
        let held = fx.syncer.hold_body(Path::new(NOTE), "my edit\n", at(5)).unwrap();
        let stamped = frontmatter::parse(&fx.read(&held)).unwrap().fm.unwrap().get_str("updated").unwrap();
        fx.syncer.run(at(6));
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.copy, CopyRef::File(held));
        let asked: Vec<&String> = c
            .conflict
            .regions
            .iter()
            .flat_map(|r| match r {
                Region::Choice { x, y } => x.iter().chain(y).collect(),
                Region::Same(_) => Vec::new(),
            })
            .collect();
        assert_eq!(asked, ["old body", "my edit"], "{c:?}");
        fx.syncer.save_choice(&c.copy, &c, &[Pick::XThenY], at(7)).unwrap();
        let doc = frontmatter::parse(&fx.read(NOTE)).unwrap();
        assert_eq!((doc.fm.unwrap().get_str("updated"), doc.body.as_str()), (Some(stamped), "old body\nmy edit\n"));
    }

    /// Picks that would leave the note's front matter unreadable aren't saved: here the copy's front matter doesn't
    /// read, so the choice compares the whole texts, and keeping both titles, or the copy's, would break the note's.
    /// `Changed`, so the page loads again; nothing is written, and the choice stays.
    #[test]
    fn save_choice_refuses_a_broken_front_matter() {
        let fx = Fx::new();
        let held = "n (notrino conflict 2026-11-23 104205).md";
        let x = format!("---\nid: {}\ntitle: A\n---\nbody\n", fx.id);
        let y = format!("---\nid: {}\ntitle: [B\n---\nbody\n", fx.id);
        fx.write(NOTE, &x);
        fx.write(held, &y);
        fx.syncer.found(vec![Found { note: NOTE.into(), copy: CopyRef::File(held.into()), kind: Kind::Held }], ms(0));
        fx.syncer.run(at(0));
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.conflict.choices(), 1, "{c:?}");
        for picks in [Pick::XThenY, Pick::Y] {
            assert!(matches!(fx.syncer.save_choice(&c.copy, &c, &[picks], at(1)), Err(SyncError::Changed)), "{picks:?}");
            assert_eq!((fx.read(NOTE), fx.read(held)), (x.clone(), y.clone()));
            assert_eq!(fx.syncer.choices(), std::slice::from_ref(&c));
        }
        fx.syncer.save_choice(&c.copy, &c, &[Pick::X], at(2)).unwrap();
        assert_eq!(fx.read(NOTE), x);
        assert!(!fx.exists(held));
    }

    /// Undo's held copy is the other device's text when the other device wrote it: nothing new is recorded, so its
    /// side doesn't read "This computer".
    #[test]
    fn an_undone_merge_keeps_the_other_devices_label() {
        let fx = Fx::new();
        let (_, _, y) = diverged(&fx, false);
        fx.syncer.found(vec![definite(COPY)], ms(0));
        fx.syncer.run(at(0));
        assert_eq!(fx.syncer.run(at(120)).written, paths(&[NOTE]));
        let id = fx.syncer.merged(ms(180))[0].id;
        fx.syncer.undo(id, at(180)).unwrap();
        let hy = hex_hash(y.as_bytes());
        assert!(!fx.history.written_here(fx.id, &hy));
        fx.syncer.run(at(181));
        let c = fx.syncer.choices().pop().unwrap();
        assert_eq!(c.y_hash, hy);
        assert!(!c.y_here, "{c:?}");
    }
}

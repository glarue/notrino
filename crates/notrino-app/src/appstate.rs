//! Process-wide state shared by IPC commands and the watcher.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Instant;

use chrono::Local;
use notrino_core::drafts::{move_all, Drafts};
use notrino_core::fsutil::{clear_temp_leftovers, RootGuard, LEFTOVER_MIN_AGE};
use notrino_core::history::History;
use notrino_core::index::{Index, IndexError};
use notrino_core::local;
use notrino_core::note::ParsedNote;
use notrino_core::projects::ProjectSet;
use notrino_core::store::{NoteStore, StoreError};
use notrino_core::syncer::{SyncHooks, Syncer};
use notrino_core::watcher::WatchHandle;
use notrino_core::{cache, config, Settings};
#[cfg(any(test, feature = "test-support"))]
use notrino_core::hidden;

use crate::service::{SaveResultDto, Unsaved};
use crate::capture::{ShowContext, Shots};
use crate::folder::{self, tilde, Unopenable};
use crate::health::{Area, Health};
use crate::io_worker::{IoWorker, Timeouts};
use crate::ocrjob::OcrQueue;
use crate::platform::{self, ScreenCapture, TextRecognizer};
use crate::statefile;
use crate::fetch::Fetcher;
use crate::sync::SyncWorker;

/// No notes folder could be opened at launch: each folder tried, in the order tried (the configured one first), with
/// why. `Display` is the log form.
#[derive(Debug)]
pub struct LaunchError {
    pub tried: Vec<(PathBuf, Unopenable)>,
}

impl LaunchError {
    /// The launch alert's text: the configured folder and why, without the OS error (that is in the log).
    pub fn alert_text(&self, home: Option<&Path>) -> String {
        match self.tried.first() {
            Some((root, why)) => format!("The notes folder {} {} · no other folder could be opened", tilde(root, home), why.short()),
            None => "No notes folder could be opened".into(),
        }
    }
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no notes folder could be opened")?;
        for (i, (root, why)) in self.tried.iter().enumerate() {
            write!(f, "{} {} {why}", if i == 0 { ":" } else { ";" }, root.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for LaunchError {}

/// The live settings: the settings window replaces them on the main thread; the OCR and capture threads read them.
/// Poison-tolerant, like `AppState::index`.
pub struct SettingsCell(RwLock<Settings>);

impl SettingsCell {
    pub fn new(s: Settings) -> Self {
        SettingsCell(RwLock::new(s))
    }

    /// A copy of the current settings.
    pub fn get(&self) -> Settings {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set(&self, s: Settings) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = s;
    }
}

/// How far a rebuild of the index is, in files read of the files to read (`reconcile::reconcile_with`): the launch
/// catch-up (`watch::catch_up`) filling an index `launch` left new or emptied by a schema bump (`Rebuild::Later`), or
/// one with `watch::PROGRESS_FROM` files or more to read; and a damaged index being rebuilt (`reset_if_corrupt`), at
/// `(0, 0)` throughout. A catch-up of a current index with fewer to read shows nothing here. Those write it; any thread
/// may read it.
#[derive(Debug, Default)]
pub struct IndexProgress {
    done: AtomicUsize,
    total: AtomicUsize,
    running: AtomicBool,
    /// Each value `set` was given, in order: what the tests read back (`seen`).
    #[cfg(any(test, feature = "test-support"))]
    log: Mutex<Vec<Option<(usize, usize)>>>,
}

impl IndexProgress {
    /// `(done, total)` while the rebuild runs, from the `(0, 0)` `launch` sets until the catch-up knows the files to
    /// read; `None` when no rebuild is running.
    pub fn get(&self) -> Option<(usize, usize)> {
        if !self.running.load(Ordering::SeqCst) {
            return None;
        }
        let total = self.total.load(Ordering::SeqCst);
        // `done` and `total` are read apart: `done` may be a later step's, so it is never shown past `total`.
        Some((self.done.load(Ordering::SeqCst).min(total), total))
    }

    pub fn set(&self, v: Option<(usize, usize)>) {
        #[cfg(any(test, feature = "test-support"))]
        self.log.lock().unwrap_or_else(|e| e.into_inner()).push(v);
        match v {
            Some((done, total)) => {
                self.done.store(done, Ordering::SeqCst);
                self.total.store(total, Ordering::SeqCst);
                self.running.store(true, Ordering::SeqCst);
            }
            None => self.running.store(false, Ordering::SeqCst),
        }
    }

    /// Each value `set` was given so far, in order.
    #[cfg(test)]
    pub(crate) fn seen(&self) -> Vec<Option<(usize, usize)>> {
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Sets the progress it holds to `None` when dropped, once armed: a rebuild's progress never outlives it, a panic
/// included, and progress its owner didn't set (another rebuild's, shown meanwhile) is never cleared.
pub(crate) struct ClearProgress<'a> {
    progress: &'a IndexProgress,
    armed: std::cell::Cell<bool>,
}

impl<'a> ClearProgress<'a> {
    pub(crate) fn new(progress: &'a IndexProgress, armed: bool) -> Self {
        ClearProgress { progress, armed: std::cell::Cell::new(armed) }
    }

    /// Its owner set the progress: it is cleared on drop.
    pub(crate) fn arm(&self) {
        self.armed.set(true);
    }
}

impl Drop for ClearProgress<'_> {
    fn drop(&mut self) {
        if self.armed.get() {
            self.progress.set(None);
        }
    }
}

pub struct AppState {
    /// Change them with `set_settings`, which also updates what depends on them here.
    pub settings: SettingsCell,
    pub store: Arc<NoteStore>,
    index: Arc<Mutex<Index>>,
    /// A read-only connection on the index file (`Index::open_reader`), for the reads the window waits on
    /// (`with_reader`): a write held on `index` never holds it up. `None` while the index is in memory, while a reset
    /// rebuilds it, or when it couldn't be opened (logged): those reads then go through `index`. Lock order: `index`,
    /// then this.
    reader: Mutex<Option<Index>>,
    /// The index file, in the per-machine cache (`cache::index_path`), never in the notes folder. `None` when the cache
    /// folder couldn't be made: there is no file, and the index is in memory.
    pub index_path: Option<PathBuf>,
    /// Thumbnails of the pictures in notes, cached in the folder that holds the index file (`<cache home>/<key>/thumbs`).
    /// Without an index file there is no folder: pictures are still decoded, just not cached.
    pub thumbs: crate::thumbs::ThumbCache,
    /// Set once `reset_if_corrupt` has acted: it rebuilds at most once per run.
    pub index_reset: AtomicBool,
    /// How far the launch catch-up is in filling an index `launch` left new or emptied (`Rebuild::Later`).
    pub index_progress: IndexProgress,
    /// The index is in memory for this run (the file couldn't be opened at launch, or there is none: `index_path`): the
    /// file, if any, is left alone.
    pub index_in_memory: bool,
    /// This computer's drafts, in its data folder (`drafts_dir`): no sync program shares them, and they never wait on
    /// the notes folder.
    pub drafts: Arc<Drafts>,
    /// This computer's own data folder (`local::data_home`), which no sync program shares.
    pub data_home: PathBuf,
    /// This computer's id (`local::computer_id`).
    pub computer: ulid::Ulid,
    /// This computer's history of the notes folder's versions (`<data>/history/<folder key>.sqlite`), or one in memory
    /// for this run when that file can't be opened. The store records into it.
    pub history: Arc<History>,
    /// Dismissed drafts the data folder refused, oldest first: every draft write tries them again first
    /// (`service::retry_unsaved`).
    pub unsaved: Mutex<Vec<Unsaved>>,
    /// Held by the one retry of `unsaved` running (`service::retry_unsaved`).
    pub unsaved_retry: Mutex<()>,
    /// Where the 300 ms draft autosaves are written (`service::hand_draft_logic`): its own thread once `app::run` starts
    /// it, never the window's. Until then (and in tests, unless one starts it) a hand writes on the caller's thread
    /// (`DraftWriter::inline`).
    pub draft_writer: crate::draft_writer::DraftWriter,
    /// Where the notes folder's writes run (saves): sent, and landing later; one out past its limit in `timeouts`
    /// stalls it.
    pub io: IoWorker,
    /// Where pictures attached while a note is edited are copied, apart from `io` and waited for by nobody.
    pub copies: crate::attach::CopyThread,
    /// How long a save, and opening a note to edit it in the browse window, wait for the notes folder (`io`).
    pub timeouts: Timeouts,
    /// The notes folder's hidden folder in use (older versions kept the drafts there): `.notrino`, or an older version's
    /// `.jot` when the top level is read-only (`hidden::prepare`).
    pub hidden: PathBuf,
    opens: AtomicU32,
    pub watch: Mutex<Option<WatchHandle>>,
    /// The project rule files as last read (`projects::reload`, never on the main thread): `None` until a reload has read
    /// them (`projects::loaded`).
    pub projects: RwLock<Option<Arc<ProjectSet>>>,
    /// `projects::reload`'s own: held through each reload, so reloads run one at a time (an older read never replaces a
    /// newer one), and holding the rule files it logged as skipped this run, so each is logged once.
    pub projects_reload: Mutex<HashSet<PathBuf>>,
    /// Serializes save_note and remembers the last save for duplicate suppression.
    pub save_gate: Mutex<Option<LastSave>>,
    /// Serializes save_edit and remembers the last edit for duplicate suppression.
    pub edit_gate: Mutex<Option<LastEdit>>,
    /// The pending screenshot for this panel show.
    pub shots: Shots,
    /// app_context of the app frontmost at the last show (stored on new notes only).
    pub show_ctx: ShowContext,
    pub capturer: Arc<dyn ScreenCapture>,
    pub ocr: Arc<dyn TextRecognizer>,
    /// The OCR worker (`OcrQueue::start`), set by `app::run` once the state is shared; unset in most tests, where a
    /// save queues nothing.
    pub ocr_jobs: OnceLock<OcrQueue>,
    /// The sync engine on the notes folder: it settles the copies a sync program keeps of a note.
    pub syncer: Arc<Syncer>,
    /// The sync worker (`SyncWorker::start`), set by `app::run` once the state is shared; unset in most tests, where
    /// nothing feeds the engine.
    pub sync_jobs: OnceLock<SyncWorker>,
    /// The fetch worker (`Fetcher::start`), set by `app::run` once the state is shared; unset in most tests, where
    /// nothing in the cloud is asked for.
    pub fetch_jobs: OnceLock<Fetcher>,
    /// The configured notes folder, when launch couldn't open it and fell back (`store.root()` is the one in use;
    /// `settings` still has the configured one).
    pub unavailable_root: Option<PathBuf>,
    /// The settings file was not valid TOML: this launch runs on defaults (with the last good notes folder).
    pub settings_unreadable: bool,
    /// The state file (`statefile`); `None` (`open`, the tests' way in) persists nothing. Written through
    /// `update_state`.
    pub state_path: Option<PathBuf>,
    /// The failures in a row of the background work (index, OCR, state file), for the line in Settings.
    pub health: Health,
    /// `open`'s data folder, a temporary one outside the notes folder; removed with the state.
    #[cfg(any(test, feature = "test-support"))]
    data_temp: Option<tempfile::TempDir>,
    /// Runs once in the next save, right after it took the pending screenshot: a test blocks it there, as a notes folder
    /// that stops answering mid-save does (`after_shot_taken`).
    #[cfg(any(test, feature = "test-support"))]
    pub shot_taken_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs in each try of `service::index_saved`, between its read of the note and the index lock: a test's save or
    /// OCR result lands there (`after_index_read`).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) index_read_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

pub struct LastEdit {
    pub key: (String, String, String, String, bool, String),
    pub at: Instant,
    pub result: crate::service::EditResultDto,
    pub rel: PathBuf,
}

pub struct LastSave {
    pub text: String,
    pub screenshot: bool,
    /// The pictures it attached: a save with other pictures is never a repeat.
    pub pictures: Vec<notrino_core::store::PictureSource>,
    pub target: Option<(String, String)>,
    pub at: Instant,
    pub result: SaveResultDto,
}

/// Deletes the index file at `path` and the journal files SQLite keeps beside it, so a new index never
/// meets an old journal.
fn remove_index_files(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(p);
    }
}

/// Where older versions kept the drafts the notes folder refused, in the data folder (`AppState::take_fallback_drafts`).
const FALLBACK_DRAFTS: &str = "fallback-drafts";

/// Adds `line` to the end of the file at `path` (made when missing), on a line of its own.
fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write;
    let ends_open = std::fs::read(path).is_ok_and(|b| b.last().is_some_and(|&c| c != b'\n'));
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    f.write_all(format!("{}{line}\n", if ends_open { "\n" } else { "" }).as_bytes())
}

/// How `open_index` opened the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opened {
    /// The file that was there.
    Existing,
    /// A new file: there was none, or a damaged one was replaced.
    Fresh,
    /// In memory, empty, for this run: the file can't be opened (another app holds it busy, the disk is full or
    /// read-only, an I/O error, a damaged file that can't be replaced), or there is no file (the cache folder couldn't
    /// be made).
    InMemory,
}

/// Who fills an index `open_at` finds new, emptied by a schema bump (`Index::open`), or empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rebuild {
    /// `open_at`, on the calling thread: the tests' `open`, whose index is full once the state exists.
    #[cfg_attr(not(any(test, feature = "test-support")), allow(dead_code))] // only the tests' `open` builds at once
    Now,
    /// The launch catch-up (`watch::catch_up`), on its worker, in batches: `launch`, which must not keep the app from
    /// starting while thousands of notes are read. `index_progress` shows how far it is, from `(0, 0)`.
    Later,
}

/// Marks the index closed cleanly (`Index::mark_closed_clean`), so the next launch skips its `quick_check`. A failure
/// is logged and ignored: the next launch then checks. An index busy with another thread's work is skipped the same way.
pub fn mark_index_closed(st: &AppState) {
    // Never waits: a rebuild can hold the lock for long, and Quit must not wait on it.
    let ix = match st.index_lock().try_lock() {
        Ok(ix) => ix,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            log::info!("index busy at quit; not marked closed, the next launch checks it");
            return;
        }
    };
    if let Err(e) = ix.mark_closed_clean() {
        log::warn!("index not marked closed: {e}");
    }
}

/// Opens the index at `path`. The index is a rebuildable cache: a damaged one is deleted with its journal and made
/// again, once. Any other failure (another app holding it busy past the busy timeout, a full or read-only disk, an I/O
/// error, a damaged one that can't be made again) leaves the files as they are, and this run gets an empty index in
/// memory instead: an index problem never moves the app to another notes folder. The `Err` is only for an index in
/// memory that can't be made.
fn open_index(path: &Path) -> Result<(Index, Opened), Unopenable> {
    let how = if path.exists() { Opened::Existing } else { Opened::Fresh };
    let e = match Index::open(path) {
        Ok(ix) => return Ok((ix, how)),
        Err(e) if e.is_corrupt() => {
            log::warn!("the index was damaged ({e}); recreating it");
            remove_index_files(path);
            match Index::open(path) {
                Ok(ix) => return Ok((ix, Opened::Fresh)),
                Err(e) => e,
            }
        }
        Err(e) => e,
    };
    let why = if e.is_busy() { "is busy" } else { "can't be opened" };
    log::warn!("the index {why} ({e}); using one in memory for this run");
    in_memory()
}

/// An empty index in memory for this run. The `Err` is only for one that can't be made.
fn in_memory() -> Result<(Index, Opened), Unopenable> {
    Index::open(Path::new(":memory:")).map(|ix| (ix, Opened::InMemory)).map_err(|e| Unopenable::Index(Box::new(e)))
}

/// The reader on the index file at `path` (`Index::open_reader`), opened after the writer; `None` when it can't be
/// opened, logged: the window's reads then go through the writer.
fn open_reader(path: &Path) -> Option<Index> {
    Index::open_reader(path).map_err(|e| log::warn!("the index's reader couldn't be opened ({e}); reads go through the writer")).ok()
}

/// The settings, or when the file couldn't be read, the defaults with the notes folder the last good launch used (an
/// absolute `last_good`, else the default folder); the flag says it was unreadable.
pub fn settings_or_last_good(loaded: Result<Settings, config::ConfigError>, last_good: Option<&Path>) -> (Settings, bool) {
    match loaded {
        Ok(s) => (s, false),
        Err(e) => {
            log::warn!("settings unreadable ({e}); using defaults");
            let mut s = Settings::default();
            if let Some(root) = last_good.filter(|p| p.is_absolute()) {
                s.root = root.to_path_buf();
            }
            (s, true)
        }
    }
}

impl AppState {
    /// The app's state from the config home. `main` has copied `jot/` to `Notrino/` (`config::migrate_home`) before
    /// this, and before the instance lock, so every config path read here and in `app::run` is the one this launch keeps.
    pub fn init() -> Result<AppState, LaunchError> {
        let state_path = statefile::default_path();
        let (settings, unreadable) = settings_or_last_good(Settings::load(&Settings::default_path()), statefile::load(&state_path).last_good_root.as_deref());
        let mut st = Self::launch(settings, &state_path, &Settings::default().root, &cache::home(), &local::data_home())?;
        st.settings_unreadable = unreadable;
        Ok(st)
    }

    /// Whether the menu-bar icon must show whatever its switch says: a launch fallback or unreadable settings.
    pub fn forces_icon(&self) -> bool {
        self.unavailable_root.is_some() || self.settings_unreadable
    }

    /// Opens the configured notes folder, else the last one that opened, else `default_root` (made when missing),
    /// with the state file at `state_path`, the index cache under `cache_home` and the drafts in `data_home`, this
    /// computer's data folder (its id is there too). Each folder tried goes through `folder::check`, which moves an older
    /// version's `.jot` into `.notrino`; before that, one other than `default_root` that `folder::looks_unmounted` (an
    /// external volume's empty mountpoint) is missing, and nothing is made in it. A fallback says so in the log and in
    /// `unavailable_root`, and leaves both `settings` and the state file's last good folder as they were; the configured
    /// folder opening becomes the last good one. When none opens, the `Err` has each folder tried, with why. Then the
    /// drafts folder is made ready (`prepare_drafts`), the folder in use's own drafts move in once
    /// (`take_folder_drafts`), so do the ones older versions kept in `fallback-drafts` (`take_fallback_drafts`), and the
    /// current draft, if any, is recovered as a dismissed one. An index that is new, emptied by a schema bump, or empty
    /// is left for the launch catch-up to fill (`Rebuild::Later`): until it has, the index lists nothing. The sync
    /// engine's hooks are the system's (`platform::OsHooks`), or a sandboxed run's scratch trash
    /// (`sandbox::launch_hooks`); a test build's are `sync::TestHooks`.
    pub fn launch(settings: Settings, state_path: &Path, default_root: &Path, cache_home: &Path, data_home: &Path) -> Result<AppState, LaunchError> {
        let state = statefile::load(state_path);
        let wanted = settings.root.clone();
        // A relative path (a hand edit) would name a folder under the working directory: ignored.
        let last_good = state.last_good_root.as_deref().filter(|p| p.is_absolute());
        // Each folder that failed, with why, in the order tried: the configured folder first.
        let mut failed: Vec<(PathBuf, Unopenable)> = Vec::new();
        let opened = folder::open_first(&wanted, last_good, default_root, |root| {
            // The default folder is made when missing, so it is never taken for an unmounted volume's stub.
            let create = root == default_root;
            let stub = !create && folder::looks_unmounted(root, cache_home);
            if stub { Err(Unopenable::Missing) } else { folder::check(root, create) }
                .and_then(|hidden| {
                    // A test's state never reaches the Trash or iCloud; a sandboxed run's trashes go to its folder.
                    #[cfg(not(any(test, feature = "test-support")))]
                    let hooks: Arc<dyn SyncHooks> = crate::sandbox::launch_hooks(crate::sandbox::trash_dir(), || Arc::new(platform::OsHooks));
                    #[cfg(any(test, feature = "test-support"))]
                    let hooks: Arc<dyn SyncHooks> = Arc::new(crate::sync::TestHooks::new());
                    Self::open_at(root, &hidden, cache_home, data_home, settings.clone(), state.opens, Rebuild::Later, hooks)
                })
                .map_err(|why| failed.push((root.to_path_buf(), why)))
        });
        let Ok(opened) = opened else {
            return Err(LaunchError { tried: failed });
        };
        let mut st = opened.value;
        match opened.unavailable {
            Some(_) => {
                if let Some((_, why)) = failed.first() {
                    log::warn!("notes folder {}: {why}; using {}", wanted.display(), opened.root.display());
                }
            }
            None => {
                if let Err(e) = statefile::update(state_path, |s| s.last_good_root = Some(wanted.clone())) {
                    log::warn!("state file {}: {e}", state_path.display());
                }
            }
        }
        st.unavailable_root = opened.unavailable;
        st.state_path = Some(state_path.to_path_buf());
        let now = Local::now().fixed_offset();
        st.prepare_drafts();
        st.take_folder_drafts(now);
        st.take_fallback_drafts(now);
        // A current draft left at quit (or just moved in) becomes the newest dismissed one: nothing loads it into the
        // editor, and the first hide would clear it.
        if let Err(e) = st.drafts.recover_on_launch(now) {
            log::warn!("draft recovery failed: {e}");
        }
        Ok(st)
    }

    /// This computer's drafts folder, in its data folder: `<data>/drafts`.
    pub fn drafts_dir(&self) -> PathBuf {
        self.data_home.join(local::DRAFTS)
    }

    /// Makes the drafts folder (`drafts_dir`), so it can be shown before the first draft is written, and clears the temp
    /// files a crash left at least `LEFTOVER_MIN_AGE` ago from it and from each dismissed draft's folder in it. A folder
    /// that can't be made is logged: each draft write tries again.
    fn prepare_drafts(&self) {
        let dir = self.drafts_dir();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::warn!("drafts folder {}: {e}", dir.display());
        }
        clear_temp_leftovers(&dir, LEFTOVER_MIN_AGE);
        let dismissed = std::fs::read_dir(dir.join("drafts")).into_iter().flatten().flatten();
        for folder in dismissed.filter(|e| e.file_type().is_ok_and(|k| k.is_dir())) {
            clear_temp_leftovers(&folder.path(), LEFTOVER_MIN_AGE);
        }
    }

    /// Moves the drafts in the hidden folder in use (an older version's, even a launch fallback's) into this computer's
    /// drafts, once per notes folder on this computer: its key (`cache::folder_key`) then becomes a line of
    /// `<data>/drafts-moved`, and the next launch on it looks no further. A failure is logged, and the next launch tries
    /// again (what moved stays moved: `move_all` never doubles a draft). Drafts an older build writes there later stay.
    fn take_folder_drafts(&self, now: chrono::DateTime<chrono::FixedOffset>) {
        let (moved, key) = (self.data_home.join(local::DRAFTS_MOVED), cache::folder_key(self.store.root()));
        if std::fs::read_to_string(&moved).is_ok_and(|t| t.lines().any(|l| l.trim() == key)) {
            return;
        }
        match move_all(&self.hidden, &self.drafts_dir(), now) {
            Ok(n) => {
                if n > 0 {
                    log::info!("{n} drafts moved from {} into {}", self.hidden.display(), self.drafts_dir().display());
                }
                if let Err(e) = append_line(&moved, &key) {
                    log::warn!("{}: {e}; the drafts in {} are looked for again at the next launch", moved.display(), self.hidden.display());
                }
            }
            Err(e) => log::warn!("drafts not moved from {} yet: {e}", self.hidden.display()),
        }
    }

    /// Moves the drafts older versions kept in `<data>/fallback-drafts` (those the notes folder refused) into this
    /// computer's drafts, then removes that folder when the move left it empty. Without it (the usual case) nothing is
    /// looked at. A failure is logged; the next launch tries again.
    fn take_fallback_drafts(&self, now: chrono::DateTime<chrono::FixedOffset>) {
        let old = self.data_home.join(FALLBACK_DRAFTS);
        if !old.is_dir() {
            return;
        }
        match move_all(&old, &self.drafts_dir(), now) {
            Ok(n) => {
                if n > 0 {
                    log::info!("{n} drafts moved from {} into {}", old.display(), self.drafts_dir().display());
                }
                let _ = std::fs::remove_dir(old.join("drafts"));
                if let Err(e) = std::fs::remove_dir(&old) {
                    log::warn!("{} kept: {e}", old.display());
                }
            }
            Err(e) => log::warn!("drafts not moved from {} yet: {e}", old.display()),
        }
    }

    /// The app on `settings.root`, persisting nothing (no state file): the tests' way in. An index that needs it is built
    /// before this returns (`Rebuild::Now`), as before the launch catch-up filled it. Its hidden folder is
    /// `hidden::prepare`'s, its index cache is under `<root>/.notrino/cache`, never the real cache, and its data folder
    /// (the drafts are there) is a temporary folder outside the notes folder that the state owns. Nothing moves in.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open(settings: Settings) -> Result<AppState, Unopenable> {
        let root = settings.root.clone();
        let hidden = hidden::prepare(&root, Local::now().fixed_offset()).map_err(Unopenable::NotWritable)?;
        let home = tempfile::tempdir().map_err(Unopenable::NotWritable)?;
        let hooks = Arc::new(crate::sync::TestHooks::new());
        let mut st = Self::open_at(&root, &hidden, &root.join(hidden::DIR).join("cache"), home.path(), settings, 0, Rebuild::Now, hooks)?;
        st.data_temp = Some(home);
        Ok(st)
    }

    /// For tests: every draft write is refused from now on (`Kept::Nowhere`): the drafts folder goes aside and a file
    /// stands where it was, until `allow_drafts` puts it back.
    #[cfg(any(test, feature = "test-support"))]
    pub fn refuse_drafts(&self) {
        let dir = self.drafts_dir();
        if dir.is_dir() {
            std::fs::rename(&dir, self.data_home.join("drafts-aside")).unwrap();
        }
        std::fs::write(&dir, "in the way").unwrap();
    }

    /// For tests: draft writes land again, in the drafts folder as `refuse_drafts` found it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn allow_drafts(&self) {
        let (dir, aside) = (self.drafts_dir(), self.data_home.join("drafts-aside"));
        std::fs::remove_file(&dir).unwrap();
        if aside.is_dir() {
            std::fs::rename(&aside, &dir).unwrap();
        }
    }

    /// Runs the hook a test set for this point in a save (`shot_taken_hook`), once.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn after_shot_taken(&self) {
        let hook = self.shot_taken_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(f) = hook {
            f();
        }
    }

    /// Runs the hook a test set between `index_saved`'s read and its lock (`index_read_hook`), each time. It is taken out
    /// while it runs: an `index_saved` it calls runs none.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn after_index_read(&self) {
        let hook = self.index_read_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut f) = hook {
            f();
            self.index_read_hook.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(f);
        }
    }

    /// For the stall tests: holds the index's writer as a rescan's commit does, until the hold drops: its lock, with a
    /// write open on it (`Index::begin_held_write`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_index_write(&self) -> IndexHeld<'_> {
        let ix = self.index();
        ix.begin_held_write().expect("a write held on the index");
        IndexHeld(ix)
    }

    /// For the stall tests: the notes folder stops answering until the hold drops (`fsutil::hold_folder`).
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_notes_folder(&self) -> notrino_core::fsutil::FolderHold {
        notrino_core::fsutil::hold_folder(self.store.root())
    }

    /// The app on the notes folder `root`, which may not be `settings.root` (a fallback): `settings` is stored as it is.
    /// The folder's id file (`RootGuard::mark`) is in `hidden`; the drafts are in `data_home`'s `drafts` folder, and the
    /// computer id and the version history (`history`) beside it; the index in the cache under `cache_home`
    /// (`cache::index_path`); a cache folder that can't be made gives an index in memory for this run, as an index file
    /// that can't be opened does; the `Err` is for one in memory that can't be made either. A history file that can't be
    /// opened gives one in memory for this run too. `rebuild` says who fills an index that is new, emptied by a schema
    /// bump, or empty. The sync engine (`syncer`) asks `hooks` for the Trash and iCloud's hidden versions.
    #[allow(clippy::too_many_arguments)]
    fn open_at(root: &Path, hidden: &Path, cache_home: &Path, data_home: &Path, settings: Settings, opens: u32, rebuild: Rebuild, hooks: Arc<dyn SyncHooks>) -> Result<AppState, Unopenable> {
        // The store's guard on the folder as it is now: a write never lands in, or makes again, one renamed away or
        // replaced.
        let unopenable = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => Unopenable::Missing,
            _ => Unopenable::NotWritable(e),
        };
        let guard = RootGuard::new(root).map_err(unopenable)?;
        let computer = local::computer_id(data_home).map_err(Unopenable::NotWritable)?;
        // The folder's id, so both know it again when a remount gives it a new device number. Without it they hold to
        // the device and inode alone: a remount then blocks writes until the next launch.
        if let Err(e) = guard.mark(hidden, computer) {
            log::warn!("notes folder id in {}: {e}; a remount of the folder will need a relaunch", hidden.display());
        }
        let store = NoteStore::open_with_guard(guard).map_err(|e| match e {
            StoreError::Io(e) => unopenable(e),
            e => Unopenable::NotWritable(std::io::Error::other(e)),
        })?;
        let history_path = data_home.join(local::HISTORY).join(format!("{}.sqlite", cache::folder_key(root)));
        let history = Arc::new(History::open(&history_path).unwrap_or_else(|e| {
            log::warn!("history {}: {e}; using a history in memory for this run", history_path.display());
            History::in_memory()
        }));
        let store = store.with_history(history.clone());
        let (index_path, opened) = match cache::index_path(cache_home, root) {
            Ok(p) => {
                let opened = open_index(&p)?;
                (Some(p), opened)
            }
            Err(e) => {
                log::warn!("index cache: {e}; using an index in memory for this run");
                (None, in_memory()?)
            }
        };
        let (mut index, how) = opened;
        // Fresh db, one whose schema was reset by Index::open, or an empty one: it is filled from the files, here for
        // `Now` (an index in memory excepted), else by the launch catch-up (`watch::catch_up`), which shows its progress
        // from `(0, 0)`. Otherwise the launch catch-up reconciles edits made while we weren't running.
        let empty = index.recent(None, 1).map(|v| v.is_empty()).unwrap_or(true);
        let unfilled = how == Opened::Fresh || empty;
        let index_progress = IndexProgress::default();
        // Damage the open didn't see shows here, or in the catch-up; it is dealt with once the state exists
        // (`reset_if_corrupt`).
        let mut failed = None;
        match rebuild {
            Rebuild::Later if unfilled => index_progress.set(Some((0, 0))),
            Rebuild::Now if unfilled && how != Opened::InMemory => match index.rebuild_report(&store) {
                Ok(r) if !r.skipped.is_empty() => log::warn!("{} files couldn't be read", r.skipped.len()),
                Ok(_) => {}
                Err(e) => {
                    log::warn!("index rebuild failed: {e}");
                    failed = Some(e);
                }
            },
            _ => {}
        }
        let reader = index_path.as_deref().filter(|_| how != Opened::InMemory).and_then(open_reader);
        let drafts = Drafts::new(&data_home.join(local::DRAFTS), settings.drafts_keep, settings.drafts_days);
        let thumbs = crate::thumbs::ThumbCache::with_dir(index_path.as_deref().and_then(Path::parent).map(|p| p.join("thumbs")), crate::thumbs::THUMB_CACHE_BYTES);
        let store = Arc::new(store);
        let syncer = Arc::new(Syncer::new(store.clone(), history.clone(), hooks));
        let st = AppState {
            settings: SettingsCell::new(settings),
            store,
            index: Arc::new(Mutex::new(index)),
            reader: Mutex::new(reader),
            index_path,
            thumbs,
            index_reset: AtomicBool::new(false),
            index_progress,
            index_in_memory: how == Opened::InMemory,
            drafts: Arc::new(drafts),
            data_home: data_home.to_path_buf(),
            computer,
            history,
            unsaved: Mutex::new(Vec::new()),
            unsaved_retry: Mutex::new(()),
            draft_writer: crate::draft_writer::DraftWriter::inline(),
            // Tests: a write sent with nothing held lands before the send returns (`IoWorker::inline`).
            #[cfg(not(any(test, feature = "test-support")))]
            io: IoWorker::new(),
            #[cfg(any(test, feature = "test-support"))]
            io: IoWorker::inline(),
            copies: Default::default(),
            timeouts: Timeouts::default(),
            hidden: hidden.to_path_buf(),
            opens: AtomicU32::new(opens),
            watch: Mutex::new(None),
            projects: RwLock::new(None),
            projects_reload: Mutex::new(HashSet::new()),
            save_gate: Mutex::new(None),
            edit_gate: Mutex::new(None),
            shots: Shots::default(),
            show_ctx: ShowContext::default(),
            capturer: platform::screen_capture(),
            ocr: platform::text_recognizer(),
            ocr_jobs: OnceLock::new(),
            syncer,
            sync_jobs: OnceLock::new(),
            fetch_jobs: OnceLock::new(),
            unavailable_root: None,
            settings_unreadable: false,
            state_path: None,
            health: Health::default(),
            #[cfg(any(test, feature = "test-support"))]
            data_temp: None,
            #[cfg(any(test, feature = "test-support"))]
            shot_taken_hook: Mutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            index_read_hook: Mutex::new(None),
        };
        st.store.set_picture_table(st.index.clone());
        if let Some(e) = failed {
            st.reset_if_corrupt(&e);
        }
        Ok(st)
    }

    /// Stores new settings and applies the draft limits (the panel's share is `Ctl::apply_settings`).
    pub fn set_settings(&self, s: Settings) {
        self.drafts.set_limits(s.drafts_keep, s.drafts_days);
        self.settings.set(s);
    }

    /// Poison-tolerant: a panic elsewhere must not wedge every later command.
    pub fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// When `e` says the index file is damaged (`is_corrupt`), and only once per run: under the index lock, deletes
    /// the file and its journal, opens a new one and rebuilds it from the notes, on the calling thread. True when it
    /// rebuilt. A new file that can't be made leaves an index in memory for the rest of the run; an index already in
    /// memory (`index_in_memory`) is rebuilt in memory, and the file, which another app holds, is left alone. With no
    /// cache folder there is no file (`index_path` is `None`): it is rebuilt in memory too. The reader closes before
    /// the file is deleted, and a new one opens on the new file once the rebuild ends; meanwhile `with_reader` reads
    /// through the writer, waiting on its lock.
    ///
    /// The rebuild shows as progress, `(0, 0)` until it ends, done or failed. Progress already shown (the launch fill's,
    /// whose reconcile found the damage) is its owner's: it is neither replaced nor cleared here.
    pub fn reset_if_corrupt(&self, e: &IndexError) -> bool {
        if !e.is_corrupt() || self.index_reset.swap(true, Ordering::SeqCst) {
            return false;
        }
        let shown = ClearProgress::new(&self.index_progress, false);
        if self.index_progress.get().is_none() {
            self.index_progress.set(Some((0, 0)));
            shown.arm();
        }
        let mut ix = self.index();
        // The old connections go first, the reader before the writer: they never touch the new file's journal, a file
        // still open can't be deleted everywhere, and a reader left on the deleted file would read what it held.
        *self.reader_slot() = None;
        match Index::open(Path::new(":memory:")) {
            Ok(blank) => drop(std::mem::replace(&mut *ix, blank)),
            Err(e) => log::warn!("index in memory: {e}"),
        }
        let mut file = None;
        if let (false, Some(path)) = (self.index_in_memory, &self.index_path) {
            remove_index_files(path);
            match Index::open(path) {
                Ok(fresh) => {
                    *ix = fresh;
                    file = Some(path);
                }
                Err(e) => log::warn!("the index couldn't be made again ({e}); keeping it in memory"),
            }
        }
        let rebuilt = match ix.rebuild_report(&self.store) {
            Ok(r) => {
                log::warn!("the index was damaged; rebuilt it ({} notes)", r.upserted);
                true
            }
            Err(e) => {
                log::warn!("index rebuild failed: {e}");
                false
            }
        };
        if let Some(path) = file {
            *self.reader_slot() = open_reader(path);
        }
        rebuilt
    }

    /// `f` on the index, under its lock. When it fails because the index is damaged, the lock is let go, the index
    /// is rebuilt (`reset_if_corrupt`, once per run) and `f` runs once more.
    pub fn with_index<T>(&self, f: impl Fn(&mut Index) -> Result<T, IndexError>) -> Result<T, IndexError> {
        let r = f(&mut self.index());
        match r {
            Err(e) if self.reset_if_corrupt(&e) => f(&mut self.index()),
            r => r,
        }
    }

    /// `f` on the reader, under its own lock: a write held on the index never holds it up. These are the reads the
    /// window waits on; writes, and any read that decides a write, go through `with_index`. Without a reader (an index
    /// in memory, a reset rebuilding it, a reader that couldn't open) `f` runs on the writer, through `with_index`.
    /// When `f` fails because the index is damaged, the reader's lock is let go, the index is rebuilt
    /// (`reset_if_corrupt`, once per run) and `f` runs once more, on the new reader or else the writer. The reader's
    /// lock is never held while the writer's is taken.
    pub fn with_reader<T>(&self, f: impl Fn(&Index) -> Result<T, IndexError>) -> Result<T, IndexError> {
        match self.on_reader(&f) {
            None => self.with_index(|ix| f(ix)),
            Some(Err(e)) if self.reset_if_corrupt(&e) => self.on_reader(&f).unwrap_or_else(|| f(&self.index())),
            Some(r) => r,
        }
    }

    /// `f` on the reader, its lock let go before this returns; `None` without a reader.
    fn on_reader<T>(&self, f: &impl Fn(&Index) -> Result<T, IndexError>) -> Option<Result<T, IndexError>> {
        self.reader_slot().as_ref().map(f)
    }

    /// The reader's slot, under its lock. Poison-tolerant, like `index`.
    fn reader_slot(&self) -> MutexGuard<'_, Option<Index>> {
        self.reader.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The index's lock itself, for `notrino_core::reconcile`, which takes it once per batch.
    pub fn index_lock(&self) -> &Mutex<Index> {
        &self.index
    }

    /// Increments the panel-open counter in memory and returns the new value; persisting it (with a state file)
    /// happens on a background thread so the show path never waits on disk.
    pub fn bump_opens(self: &Arc<Self>) -> u32 {
        let n = self.opens.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        if self.state_path.is_some() {
            let st = self.clone();
            std::thread::spawn(move || st.persist_opens());
        }
        n
    }

    /// Stores the current open count in the state file (`update_state`). The count is read under the state file's
    /// lock, so the last writer stores the latest one; a count already stored writes nothing.
    fn persist_opens(&self) -> bool {
        self.update_state(|s| s.opens = self.opens.load(Ordering::Relaxed))
    }

    /// Runs `f` on the state file's state and writes it back when it changed (`statefile::update` on `state_path`).
    /// True unless the write failed; without a state file nothing is written. A failure is logged and counts against
    /// the state file (`Area::StateFile`); a write that works clears its count. Every state write once the state exists
    /// goes through here (`launch`'s own, before, only log).
    pub fn update_state(&self, f: impl FnOnce(&mut statefile::State)) -> bool {
        let Some(path) = self.state_path.as_deref() else { return true };
        match statefile::update(path, f) {
            Ok(wrote) => {
                if wrote {
                    self.health.ok(Area::StateFile);
                }
                true
            }
            Err(e) => {
                log::warn!("state file {}: {e}", path.display());
                self.health.failed(Area::StateFile);
                false
            }
        }
    }

    /// Reads `rel` from disk and parses it leniently (invalid front matter still indexes), as the index's
    /// catch-up does (`reconcile::read_note`).
    pub fn parse_file(&self, rel: &Path) -> std::io::Result<ParsedNote> {
        notrino_core::reconcile::read_note(&self.store, rel)
    }

    /// Marks show `gen` live (synchronously, so stale contexts cannot attach) and returns the shots generation.
    pub fn show_ctx_begin(&self, gen: u64) -> u64 {
        self.show_ctx.begin(gen);
        self.shots.gen()
    }
}

/// Whether the menu-bar icon shows: when the settings ask for it, and whatever they say while Open Nōtrino isn't
/// working (`open_error`: the icon is then the only way in) or something else needs it for the session (`forced`: the
/// app fell back to another notes folder at launch, so its toast is seen).
pub fn tray_wanted(s: &Settings, open_error: bool, forced: bool) -> bool {
    s.menu_bar_icon || open_error || forced
}

/// The index's writer held by a test (`AppState::hold_index_write`): its lock, with a write open on it, until this
/// drops; the write is then rolled back (`Index::end_held_write`).
#[cfg(any(test, feature = "test-support"))]
#[must_use = "the hold ends when it drops"]
pub struct IndexHeld<'a>(MutexGuard<'a, Index>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for IndexHeld<'_> {
    fn drop(&mut self) {
        self.0.end_held_write();
    }
}

/// Damages the index file at `path` under the connections that have it open (the writer and the reader): every page
/// after the first is overwritten, and they all read the file again. Under WAL a connection reads a page from the file
/// only when the log doesn't hold it, and keeps the pages it read until another connection commits. So the log is
/// emptied into the file first (`Index::checkpoint_file`), and a write to the first page alone comes last
/// (`Index::touch_first_page`).
#[cfg(test)]
pub(crate) fn damage_index(path: &Path) {
    use std::io::{Seek, SeekFrom, Write};
    Index::checkpoint_file(path).unwrap();
    let len = std::fs::metadata(path).unwrap().len();
    assert!(len > 4096, "{len}");
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(4096)).unwrap();
    f.write_all(&vec![0x55; (len - 4096) as usize]).unwrap();
    drop(f);
    Index::touch_first_page(path).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_core::drafts::DraftMode;

    #[test]
    fn the_store_records_pictures_in_the_index() {
        let notes = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: notes.path().to_path_buf(), ..Default::default() }).unwrap();
        let r = st.store.create("hi", &[], None, Local::now().fixed_offset()).unwrap();
        let p = src.path().join("a.png");
        std::fs::write(&p, b"PIC").unwrap();
        st.store.attach_pictures(&r.rel_path, &[notrino_core::store::PictureSource::File(p)]).unwrap();
        let rows = st.index().pictures_with_hash(&notrino_core::fsutil::content_hash(b"PIC")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rel_path, r.rel_path.with_extension("assets").join("a.png"));
    }

    #[test]
    fn persist_opens_writes_latest_count() {
        let d = tempfile::tempdir().unwrap();
        let notes = tempfile::tempdir().unwrap();
        let path = d.path().join("Notrino").join("state-notrino.toml");
        let good = PathBuf::from("/Users/g/Notes");
        statefile::update(&path, |s| s.last_good_root = Some(good.clone())).unwrap();
        let mut st = AppState::open(Settings { root: notes.path().to_path_buf(), ..Default::default() }).unwrap();
        st.state_path = Some(path.clone());
        st.opens.store(41, Ordering::Relaxed);
        assert!(st.persist_opens());
        st.opens.store(42, Ordering::Relaxed);
        assert!(st.persist_opens());
        assert!(st.persist_opens()); // no-op: already stored
        let s = statefile::load(&path);
        assert_eq!((s.opens, s.last_good_root), (42, Some(good)), "the other fields survive");
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["state-notrino.toml"], "no temp file left");
    }

    /// A state file that can't be written (its folder is a file): each write says so, and `STREAK` in a row raise the
    /// state file's line; a write that works clears it.
    #[test]
    fn a_failed_state_write_counts_against_the_state_file() {
        use crate::error::{AppError, Cause, Op};
        use crate::health::STREAK;
        let (d, notes) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let blocker = d.path().join("Notrino");
        std::fs::write(&blocker, "a file where the folder goes").unwrap();
        let mut st = AppState::open(Settings { root: notes.path().to_path_buf(), ..Default::default() }).unwrap();
        st.state_path = Some(blocker.join("state-notrino.toml"));
        for n in 1..=STREAK {
            assert_eq!(st.health.line(), None, "{n}");
            assert!(!st.update_state(|s| s.opens = n), "{n}");
        }
        assert_eq!(st.health.line(), Some(AppError::new(Op::StateFile, Cause::Other).message()));
        st.state_path = Some(d.path().join("state-notrino.toml"));
        assert!(st.update_state(|s| s.opens = 9));
        assert_eq!((st.health.line(), statefile::load(st.state_path.as_ref().unwrap()).opens), (None, 9));
    }

    /// Makes `d/good` and returns `(d/gone, d/good, d/state-notrino.toml, d/Notes)`.
    fn dirs(d: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let good = d.join("good");
        std::fs::create_dir(&good).unwrap();
        (d.join("gone"), good, d.join("state-notrino.toml"), d.join("Notes"))
    }

    #[test]
    fn a_settings_file_that_isnt_toml_keeps_the_last_good_folder() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.toml");
        std::fs::write(&f, "= = broken").unwrap();
        let good = d.path().join("Notes"); // absolute on every system (`/Users/g/Notes` isn't on Windows)
        let (s, unreadable) = settings_or_last_good(Settings::load(&f), Some(good.as_path()));
        assert_eq!((s.root, unreadable), (good, true));
    }

    #[test]
    fn a_relative_last_good_folder_is_not_used() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("settings.toml");
        std::fs::write(&f, "= = broken").unwrap();
        let (s, unreadable) = settings_or_last_good(Settings::load(&f), Some(Path::new("Notes")));
        assert_eq!((s.root, unreadable), (Settings::default().root, true));
        let (s, unreadable) = settings_or_last_good(Ok(Settings::default()), Some(Path::new("/x")));
        assert_eq!((s.root, unreadable), (Settings::default().root, false));
    }

    #[test]
    fn an_unreadable_settings_file_forces_the_icon() {
        let d = tempfile::tempdir().unwrap();
        let (_, good, _, _) = dirs(d.path());
        let mut st = launch_in(d.path(), &good);
        assert!(!st.forces_icon());
        st.settings_unreadable = true;
        assert!(st.forces_icon());
        let off = Settings { menu_bar_icon: false, ..Default::default() };
        assert!(tray_wanted(&off, false, st.forces_icon()));
    }

    #[test]
    fn a_missing_folder_falls_back_to_the_last_good_one_and_keeps_the_setting() {
        let d = tempfile::tempdir().unwrap();
        let (gone, good, state, dflt) = dirs(d.path());
        statefile::update(&state, |s| s.last_good_root = Some(good.clone())).unwrap();
        let st = AppState::launch(Settings { root: gone.clone(), ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        assert_eq!((st.store.root(), st.settings.get().root, st.unavailable_root.clone()), (good.as_path(), gone.clone(), Some(gone.clone())));
        assert!(!gone.exists() && !dflt.exists());
        assert_eq!(statefile::load(&state).last_good_root, Some(good.clone()));
        std::fs::remove_dir_all(&good).unwrap();
        let st = AppState::launch(Settings { root: gone.clone(), ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        assert_eq!(st.store.root(), dflt.as_path());
        assert_eq!(statefile::load(&state).last_good_root, Some(good), "a fallback is never recorded as good");
    }

    #[test]
    fn a_folder_that_opens_is_the_last_good_one_and_the_default_is_made_on_a_first_run() {
        let d = tempfile::tempdir().unwrap();
        let (_gone, good, state, dflt) = dirs(d.path());
        statefile::update(&state, |s| s.opens = 12).unwrap();
        let st = AppState::launch(Settings { root: dflt.clone(), ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        assert!(dflt.is_dir() && st.unavailable_root.is_none());
        assert_eq!(st.opens.load(Ordering::Relaxed), 12, "the open count comes back");
        assert_eq!(statefile::load(&state).last_good_root, Some(dflt.clone()));
        AppState::launch(Settings { root: good.clone(), ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        assert_eq!(statefile::load(&state).last_good_root, Some(good));
    }

    /// A relative last good folder (a hand edit) is never tried: here it would name `good` from the working directory.
    #[cfg(unix)]
    #[test]
    fn a_relative_last_good_folder_is_ignored() {
        let d = tempfile::tempdir().unwrap();
        let (gone, good, state, dflt) = dirs(d.path());
        let up = std::env::current_dir().unwrap().components().count();
        let rel: PathBuf = std::iter::repeat("..").take(up).collect::<PathBuf>().join(good.strip_prefix("/").unwrap());
        assert!(rel.is_relative() && rel.is_dir(), "{}", rel.display());
        statefile::update(&state, |s| s.last_good_root = Some(rel)).unwrap();
        let st = AppState::launch(Settings { root: gone, ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        assert_eq!(st.store.root(), dflt.as_path());
    }

    #[test]
    fn the_launch_alert_names_the_folder_and_why_without_os_text() {
        let e = LaunchError { tried: vec![(PathBuf::from("/Users/g/Notes"), Unopenable::NotWritable(std::io::Error::from_raw_os_error(13)))] };
        assert_eq!(e.alert_text(Some(Path::new("/Users/g"))), "The notes folder ~/Notes can't be written to · no other folder could be opened");
    }

    #[test]
    fn a_failed_launch_logs_each_folder_tried() {
        let e = LaunchError {
            tried: vec![
                (PathBuf::from("/Volumes/USB/Notes"), Unopenable::NotWritable(std::io::Error::from_raw_os_error(13))),
                (PathBuf::from("/Users/g/Notrino"), Unopenable::NotAFolder),
            ],
        };
        let s = e.to_string();
        assert!(s.contains("/Volumes/USB/Notes") && s.contains("/Users/g/Notrino") && s.contains("os error 13"), "{s}");
        assert!(s.contains("isn't a folder"), "{s}");
    }

    /// When no folder opens, the `Err` has each folder tried, in launch's order (configured, last good, default),
    /// with why.
    #[test]
    fn a_launch_that_opens_nothing_has_every_folder_tried_in_order() {
        let d = tempfile::tempdir().unwrap();
        let (gone, good, state, dflt) = dirs(d.path());
        statefile::update(&state, |s| s.last_good_root = Some(good.clone())).unwrap();
        std::fs::remove_dir(&good).unwrap();
        std::fs::write(&dflt, "a file where the default folder goes").unwrap();
        let Err(e) = AppState::launch(Settings { root: gone.clone(), ..Default::default() }, &state, &dflt, &d.path().join("cache"), &d.path().join("data")) else {
            panic!("nothing should open");
        };
        let tried: Vec<_> = e.tried.iter().map(|(p, why)| (p.clone(), why.short())).collect();
        assert_eq!(tried, [(gone, "is missing"), (good, "is missing"), (dflt, "isn't a folder")]);
    }

    /// An index that can't be opened (here a folder where the file goes: SQLite can't open it) never moves the app to
    /// another notes folder: the chosen one opens, with an index in memory for this run. A notes folder whose hidden
    /// folder can't be made (`.notrino` is a file) still falls back.
    #[test]
    fn an_index_that_cannot_open_keeps_the_folder_with_one_in_memory() {
        let d = tempfile::tempdir().unwrap();
        let (_gone, good, state, dflt) = dirs(d.path());
        let cache = d.path().join("cache");
        statefile::update(&state, |s| s.last_good_root = Some(good.clone())).unwrap();
        let bad = d.path().join("bad");
        std::fs::create_dir(&bad).unwrap();
        std::fs::write(bad.join(hidden::DIR), "a file").unwrap();
        let st = AppState::launch(Settings { root: bad.clone(), ..Default::default() }, &state, &dflt, &cache, &d.path().join("data")).unwrap();
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (good.as_path(), Some(bad.as_path())));
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        let ix = cache::index_path(&cache, &vault).unwrap();
        std::fs::create_dir(&ix).unwrap();
        std::fs::write(vault.join("a.md"), "okapi").unwrap();
        let st = AppState::launch(Settings { root: vault.clone(), ..Default::default() }, &state, &dflt, &cache, &d.path().join("data")).unwrap();
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (vault.as_path(), None));
        assert!(st.index_in_memory && ix.is_dir(), "in memory; the path left as it was");
        let st = Arc::new(st);
        crate::watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        assert_eq!(st.with_index(|ix| ix.recent(None, 5)).unwrap().len(), 1, "the catch-up fills it");
    }

    /// A cache home that can't be made (a file where its folder goes) never moves the app to another notes folder
    /// either: the chosen one opens, with an index in memory for this run that the launch catch-up fills.
    #[test]
    fn an_index_cache_that_cannot_be_made_keeps_the_folder_with_one_in_memory() {
        let d = tempfile::tempdir().unwrap();
        let (_gone, good, state, dflt) = dirs(d.path());
        statefile::update(&state, |s| s.last_good_root = Some(good.clone())).unwrap();
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "okapi").unwrap();
        let blocked = d.path().join("cache");
        std::fs::write(&blocked, "a file").unwrap();
        let st = AppState::launch(Settings { root: vault.clone(), ..Default::default() }, &state, &dflt, &blocked, &d.path().join("data")).unwrap();
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (vault.as_path(), None), "the same folder");
        assert!(st.index_in_memory && !dflt.exists(), "in memory; no fallback was made");
        assert_eq!(st.index_path, None, "no cache folder, so no file");
        assert_eq!(std::fs::read_to_string(&blocked).unwrap(), "a file", "the file is left as it was");
        let st = Arc::new(st);
        crate::watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        assert_eq!(st.with_index(|ix| ix.recent(None, 5)).unwrap().len(), 1, "the catch-up fills it");
        assert!(st.reset_if_corrupt(&corrupt()), "damage rebuilds it in memory, with no file to remove");
        assert_eq!(st.with_index(|ix| ix.recent(None, 5)).unwrap().len(), 1);
    }

    /// Pushes "kept" and saves "typing" as the current draft in the hidden folder `hidden`.
    fn seed(hidden: &Path) {
        let d = Drafts::new(hidden, 10, 7);
        d.push("kept", None, DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        d.save_current("typing", None, DraftMode::New, None).unwrap();
    }

    /// The texts of the dismissed drafts in the hidden folder `hidden`, sorted.
    fn texts(hidden: &Path) -> Vec<String> {
        let mut v: Vec<String> = Drafts::new(hidden, 10, 7).list().unwrap().iter().map(|x| x.text.trim().to_string()).collect();
        v.sort();
        v
    }

    /// Launches on `root`, with the state file, default folder and cache home in `d`.
    fn launch_in(d: &Path, root: &Path) -> AppState {
        AppState::launch(Settings { root: root.into(), ..Default::default() }, &d.join("state-notrino.toml"), &d.join("Notes"), &d.join("cache"), &d.join("data")).unwrap()
    }

    /// Makes `d/vault` with three notes in it, and returns it.
    fn three_notes(d: &Path) -> PathBuf {
        let vault = d.join("vault");
        std::fs::create_dir(&vault).unwrap();
        for n in ["a", "b", "c"] {
            std::fs::write(vault.join(format!("{n}.md")), format!("note {n}")).unwrap();
        }
        vault
    }

    #[test]
    fn a_parked_draft_is_listed_after_a_relaunch() {
        let d = tempfile::tempdir().unwrap();
        let vault = three_notes(d.path());
        let st = launch_in(d.path(), &vault);
        let now = chrono::Local::now().fixed_offset();
        crate::service::park_draft_logic(&st, "x", None, &[], now).unwrap().unwrap();
        assert!(crate::service::list_drafts_logic(&st).unwrap().is_empty());
        drop(st);
        let st = launch_in(d.path(), &vault);
        let texts: Vec<_> = crate::service::list_drafts_logic(&st).unwrap().iter().map(|d| d.text.trim().to_string()).collect();
        assert_eq!(texts, ["x"]);
    }

    fn listed(st: &AppState) -> usize {
        crate::service::recent_logic(st, None, 10).unwrap().len()
    }

    /// A new index, or one a schema bump emptied, isn't filled on the launching thread: the launch catch-up fills it,
    /// with its progress shown from `(0, 0)` until it ends.
    #[test]
    fn a_launch_leaves_an_emptied_index_for_the_catch_up() {
        let d = tempfile::tempdir().unwrap();
        let st = launch_in(d.path(), &three_notes(d.path()));
        assert_eq!((listed(&st), st.index_progress.get()), (0, Some((0, 0))));
        assert!(crate::watch::catch_up(&st));
        assert_eq!((listed(&st), st.index_progress.get()), (3, None));
        assert_eq!(st.index_progress.seen(), [Some((0, 0)), Some((0, 3)), Some((3, 3)), None], "each step shown");
    }

    /// An index that is current is no rebuild: no progress at launch, nor through its catch-up, which here reads a note
    /// written while the app was closed.
    #[test]
    fn a_launch_with_a_current_index_reports_no_rebuild() {
        let d = tempfile::tempdir().unwrap();
        let vault = three_notes(d.path());
        let st = launch_in(d.path(), &vault);
        assert!(crate::watch::catch_up(&st));
        drop(st);
        std::fs::write(vault.join("d.md"), "note d").unwrap();
        let st = launch_in(d.path(), &vault);
        assert_eq!((st.index_progress.get(), listed(&st)), (None, 3), "the index the first launch filled");
        assert!(crate::watch::catch_up(&st));
        assert_eq!(listed(&st), 4);
        assert_eq!(st.index_progress.get(), None);
        assert!(st.index_progress.seen().iter().all(Option::is_none), "{:?}", st.index_progress.seen());
    }

    /// An index file that is there but empty, as a schema bump leaves it (`Index::open` drops its tables), is left for
    /// the catch-up as a new one is.
    #[test]
    fn an_existing_empty_index_is_left_for_the_catch_up_too() {
        let d = tempfile::tempdir().unwrap();
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        drop(launch_in(d.path(), &vault));
        assert!(cache::index_path(&d.path().join("cache"), &vault).unwrap().is_file(), "an empty index file");
        for n in ["a", "b", "c"] {
            std::fs::write(vault.join(format!("{n}.md")), format!("note {n}")).unwrap();
        }
        let st = launch_in(d.path(), &vault);
        assert_eq!((listed(&st), st.index_progress.get()), (0, Some((0, 0))));
        assert!(crate::watch::catch_up(&st));
        assert_eq!((listed(&st), st.index_progress.get()), (3, None));
    }

    #[test]
    fn launch_uses_this_computers_data_home() {
        let d = tempfile::tempdir().unwrap();
        let vault = three_notes(d.path());
        let st = launch_in(d.path(), &vault);
        let data = d.path().join("data");
        let id = std::fs::read_to_string(data.join("computer-id")).unwrap();
        assert_eq!(st.computer.to_string(), id.trim());
        assert_eq!(st.data_home, data);
        assert!(vault.join(".notrino").join(format!("folder-id-{}", st.computer)).exists());
    }

    #[test]
    fn launch_moves_the_folders_jot_and_keeps_its_drafts() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        seed(&root.join(hidden::LEGACY_DIR));
        let st = launch_in(d.path(), &root);
        assert_eq!(st.hidden, root.join(hidden::DIR));
        assert!(!root.join(hidden::LEGACY_DIR).exists());
        assert_eq!(listed_drafts(&st), ["kept", "typing"]);
    }

    #[test]
    fn the_index_lives_in_the_cache_not_the_notes_folder() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "okapi").unwrap();
        let st = launch_in(d.path(), &root);
        let p = cache::index_path(&d.path().join("cache"), &root).unwrap();
        assert!(p.is_file() && st.index_path.as_ref() == Some(&p) && !st.index_in_memory, "{:?}", st.index_path);
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    walk(&e.path(), found);
                } else if e.file_name() == cache::INDEX_FILE {
                    found.push(e.path());
                }
            }
        }
        let mut found = vec![];
        walk(&root, &mut found);
        assert!(found.is_empty(), "{found:?}");
    }

    /// The names in the folder `p`, sorted.
    fn names(p: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(p).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// An external notes volume that isn't mounted leaves its mountpoint behind, an empty folder. A folder this Mac
    /// opened before (the cache names it) that now holds nothing but other dot entries, and no hidden folder, is taken
    /// for that stub: it is missing, launch goes on to its next folder, and nothing is made in it.
    #[test]
    fn an_empty_folder_this_mac_used_is_treated_as_unmounted() {
        let d = tempfile::tempdir().unwrap();
        let (_gone, good, state, dflt) = dirs(d.path());
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "okapi").unwrap();
        drop(launch_in(d.path(), &vault));
        assert!(cache::seen(&d.path().join("cache"), &vault), "the cache names it");
        std::fs::remove_dir_all(vault.join(hidden::DIR)).unwrap();
        std::fs::remove_file(vault.join("a.md")).unwrap();
        std::fs::write(vault.join(".DS_Store"), "").unwrap();
        statefile::update(&state, |s| s.last_good_root = Some(good.clone())).unwrap();
        let st = launch_in(d.path(), &vault);
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (good.as_path(), Some(vault.as_path())));
        assert_eq!(names(&vault), [".DS_Store"], "nothing made in it");
        assert_eq!(statefile::load(&state).last_good_root, Some(good.clone()));
        std::fs::remove_dir_all(&good).unwrap();
        std::fs::write(&dflt, "a file where the default folder goes").unwrap();
        let cache = d.path().join("cache");
        let Err(e) = AppState::launch(Settings { root: vault.clone(), ..Default::default() }, &state, &dflt, &cache, &d.path().join("data")) else {
            panic!("nothing should open");
        };
        let tried: Vec<_> = e.tried.iter().map(|(p, why)| (p.clone(), why.short())).collect();
        assert_eq!(tried, [(vault.clone(), "is missing"), (good, "is missing"), (dflt, "isn't a folder")]);
        assert_eq!(names(&vault), [".DS_Store"], "still nothing made in it");
    }

    /// A folder this Mac never opened (the cache doesn't name it) is a new notes folder, however empty.
    #[test]
    fn a_new_empty_folder_is_set_up() {
        let d = tempfile::tempdir().unwrap();
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join(".DS_Store"), "").unwrap();
        assert!(!cache::seen(&d.path().join("cache"), &vault));
        let st = launch_in(d.path(), &vault);
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (vault.as_path(), None));
        assert!(vault.join(hidden::DIR).is_dir());
    }

    /// A folder this Mac opened that lost its hidden folder but still has notes is no stub: it opens, with its hidden
    /// folder made again.
    #[test]
    fn a_known_folder_with_notes_is_set_up_without_its_hidden_folder() {
        let d = tempfile::tempdir().unwrap();
        let vault = d.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "okapi").unwrap();
        drop(launch_in(d.path(), &vault));
        assert!(cache::seen(&d.path().join("cache"), &vault));
        std::fs::remove_dir_all(vault.join(hidden::DIR)).unwrap();
        let st = launch_in(d.path(), &vault);
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (vault.as_path(), None));
        assert!(vault.join(hidden::DIR).is_dir());
    }

    /// The default folder is the one launch makes when it is missing, so it is set up even when it looks unmounted:
    /// with it the last folder tried, skipping it would open nothing.
    #[test]
    fn the_default_folder_is_set_up_even_when_it_looks_unmounted() {
        let d = tempfile::tempdir().unwrap();
        let dflt = d.path().join("Notes");
        drop(launch_in(d.path(), &dflt));
        std::fs::remove_dir_all(dflt.join(hidden::DIR)).unwrap();
        assert!(folder::looks_unmounted(&dflt, &d.path().join("cache")));
        let st = launch_in(d.path(), &dflt);
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (dflt.as_path(), None));
        assert!(dflt.join(hidden::DIR).is_dir());
    }

    /// A notes folder whose top level is read-only but whose `.jot` (from before the rename) can be written keeps
    /// using its `.jot`: no `.notrino` can be made beside it. Run as root, the mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn a_read_only_top_level_with_a_writable_jot_still_opens() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        seed(&root.join(hidden::LEGACY_DIR));
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = std::fs::write(root.join("probe"), "").is_err();
        let opened = enforced.then(|| {
            let (state, dflt, cache) = (d.path().join("state-notrino.toml"), d.path().join("Notes"), d.path().join("cache"));
            AppState::launch(Settings { root: root.clone(), ..Default::default() }, &state, &dflt, &cache, &d.path().join("data"))
                .map(|st| (st.unavailable_root.clone(), st.hidden.clone(), listed_drafts(&st)))
        });
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Some(opened) = opened else { return };
        let (unavailable, used, texts) = opened.unwrap();
        assert_eq!((unavailable, used), (None, root.join(hidden::LEGACY_DIR)));
        assert!(texts.iter().any(|t| t == "kept"), "{texts:?}");
    }

    /// Launches on `d/notes` with `text` as its current draft, and returns the app.
    fn launch_with_current(d: &Path, text: &str) -> AppState {
        let root = d.join("notes");
        Drafts::new(&root.join(hidden::DIR), 10, 7).save_current(text, None, DraftMode::New, None).unwrap();
        AppState::launch(Settings { root, ..Default::default() }, &d.join("state-notrino.toml"), &d.join("Notes"), &d.join("cache"), &d.join("data")).unwrap()
    }

    #[test]
    fn a_current_draft_left_at_quit_is_in_the_history_after_launch() {
        let d = tempfile::tempdir().unwrap();
        let st = launch_with_current(d.path(), "left over");
        assert!(!d.path().join("notes").join(hidden::DIR).join("draft.md").exists());
        assert_eq!(st.drafts.list().unwrap().iter().map(|x| x.text.trim().to_string()).collect::<Vec<_>>(), ["left over"]);
    }

    #[test]
    fn a_blank_current_draft_is_just_removed_at_launch() {
        let d = tempfile::tempdir().unwrap();
        let st = launch_with_current(d.path(), "  \n");
        assert!(!d.path().join("notes").join(hidden::DIR).join("draft.md").exists());
        assert_eq!(st.drafts.count().unwrap(), 0);
    }

    /// The texts of `st`'s drafts (dismissed, a current one recovered at launch among them), sorted.
    fn listed_drafts(st: &AppState) -> Vec<String> {
        let mut v: Vec<String> = st.drafts.list().unwrap().iter().map(|x| x.text.trim().to_string()).collect();
        v.sort();
        v
    }

    /// The lines of `<d>/data/drafts-moved`.
    fn moved_keys(d: &Path) -> Vec<String> {
        std::fs::read_to_string(d.join("data").join("drafts-moved")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    #[test]
    fn the_history_lives_in_the_data_home() {
        let notes = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: notes.path().to_path_buf(), ..Default::default() }).unwrap();
        let file = st.data_home.join(local::HISTORY).join(format!("{}.sqlite", cache::folder_key(notes.path())));
        assert!(file.is_file(), "{}", file.display());
        assert!(st.store.history().is_some_and(|h| Arc::ptr_eq(h, &st.history)), "the store records into it");
    }

    #[test]
    fn drafts_live_in_the_data_home() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        std::fs::create_dir(&root).unwrap();
        let st = launch_in(d.path(), &root);
        st.drafts.save_current("t", None, DraftMode::New, None).unwrap();
        let current = std::fs::read_to_string(d.path().join("data").join("drafts").join("draft.md")).unwrap();
        assert!(current.trim_end().ends_with('t'), "{current:?}");
        assert!(!root.join(hidden::DIR).join("draft.md").exists());
    }

    #[test]
    fn folder_drafts_move_once_per_folder() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        seed(&root.join(hidden::DIR));
        let st = launch_in(d.path(), &root);
        assert_eq!(listed_drafts(&st), ["kept", "typing"], "the current one recovered as a dismissed one");
        assert_eq!(moved_keys(d.path()), [cache::folder_key(&root)]);
        assert!(texts(&root.join(hidden::DIR)).is_empty() && !root.join(hidden::DIR).join("draft.md").exists(), "none left");
        drop(st);
        let later = Drafts::new(&root.join(hidden::DIR), 10, 7);
        later.push("an old build's", None, DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        let st = launch_in(d.path(), &root);
        assert_eq!(texts(&root.join(hidden::DIR)), ["an old build's"], "it stays in the notes folder");
        assert_eq!(listed_drafts(&st), ["kept", "typing"]);
        assert_eq!(moved_keys(d.path()), [cache::folder_key(&root)], "recorded once");
    }

    #[test]
    fn a_second_notes_folder_moves_its_own_drafts() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        seed(&a.join(hidden::DIR));
        Drafts::new(&b.join(hidden::DIR), 10, 7).push("from b", None, DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        drop(launch_in(d.path(), &a));
        let st = launch_in(d.path(), &b);
        assert_eq!(listed_drafts(&st), ["from b", "kept", "typing"]);
        assert!(texts(&b.join(hidden::DIR)).is_empty());
        assert_eq!(moved_keys(d.path()), [cache::folder_key(&a), cache::folder_key(&b)]);
    }

    #[test]
    fn fallback_drafts_join_the_data_home() {
        let d = tempfile::tempdir().unwrap();
        let (root, fallback) = (d.path().join("notes"), d.path().join("data").join("fallback-drafts"));
        std::fs::create_dir(&root).unwrap();
        seed(&fallback);
        let st = launch_in(d.path(), &root);
        assert_eq!(listed_drafts(&st), ["kept", "typing"]);
        assert!(!fallback.exists(), "its folder is gone");
    }

    /// A move that fails (here the dismissed drafts' folder in the data folder is a file) leaves them in
    /// `fallback-drafts` for the next launch, which moves them once it can.
    #[test]
    fn fallback_drafts_that_cannot_move_wait_for_the_next_launch() {
        let d = tempfile::tempdir().unwrap();
        let (root, fallback, in_the_way) = (d.path().join("notes"), d.path().join("data").join("fallback-drafts"), d.path().join("data").join("drafts").join("drafts"));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir_all(in_the_way.parent().unwrap()).unwrap();
        std::fs::write(&in_the_way, "in the way").unwrap();
        Drafts::new(&fallback, 10, 7).push("kept", None, DraftMode::New, None, None, &[], chrono::Local::now().fixed_offset()).unwrap();
        drop(launch_in(d.path(), &root));
        assert_eq!(texts(&fallback), ["kept"], "still there");
        std::fs::remove_file(&in_the_way).unwrap();
        assert_eq!(listed_drafts(&launch_in(d.path(), &root)), ["kept"]);
        assert!(!fallback.exists());
    }

    /// A folder whose drafts can't all move (here its dismissed drafts' folder is read-only, so a moved one's folder
    /// can't go) is tried again at the next launch, and no draft is ever doubled: the first launch has the dismissed
    /// one's copy, the current one waits in the notes folder and nothing is recorded; the next finishes, each draft
    /// there once. Run as root, the mode is not enforced: no check.
    #[cfg(unix)]
    #[test]
    fn a_folder_move_that_fails_is_tried_again_and_doubles_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("notes");
        let hidden = root.join(hidden::DIR);
        seed(&hidden);
        let locked = hidden.join("drafts");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let enforced = std::fs::create_dir(locked.join("probe")).is_err();
        let first = launch_in(d.path(), &root).drafts.count().unwrap();
        let (keys, current) = (moved_keys(d.path()), std::fs::read_to_string(hidden.join("draft.md")));
        let next = listed_drafts(&launch_in(d.path(), &root));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(first, 1, "the dismissed one's copy");
        assert!(keys.is_empty(), "tried again at the next launch");
        assert!(current.unwrap().contains("typing"), "the current one waits in the notes folder");
        assert_eq!(next, ["kept", "typing"], "each once");
        assert_eq!(moved_keys(d.path()), [cache::folder_key(&root)]);
        assert!(texts(&hidden).is_empty() && !hidden.join("draft.md").exists());
    }

    #[test]
    fn set_settings_is_seen_by_readers_on_other_threads() {
        let d = tempfile::tempdir().unwrap();
        let st = std::sync::Arc::new(AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let mut s = st.settings.get();
        s.ocr_enabled = false;
        st.set_settings(s);
        let st2 = st.clone();
        assert!(!std::thread::spawn(move || st2.settings.get().ocr_enabled).join().unwrap());
    }

    #[test]
    fn set_settings_applies_the_draft_limits() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let now = chrono::Local::now().fixed_offset();
        for t in ["a", "b", "c"] {
            st.drafts.save_current(t, None, notrino_core::drafts::DraftMode::New, None).unwrap();
            st.drafts.dismiss_current(now).unwrap();
        }
        st.set_settings(Settings { drafts_keep: 1, ..st.settings.get() });
        st.drafts.prune(now).unwrap();
        assert_eq!(st.drafts.list().unwrap().len(), 1);
    }

    /// A damaged index is recreated without the journal files beside it: an old journal never meets
    /// the new file. The new file keeps a log of its own (WAL): the `-wal` and `-shm` beside it are its own.
    #[test]
    fn a_damaged_index_is_recreated_without_its_old_journal() {
        let d = tempfile::tempdir().unwrap();
        let p = cache::index_path(&d.path().join("cache"), d.path()).unwrap();
        std::fs::write(&p, vec![0x55; 8192]).unwrap();
        let side = |s: &str| p.with_file_name(format!("{}{s}", cache::INDEX_FILE));
        for s in ["-journal", "-wal", "-shm"] {
            std::fs::write(side(s), vec![0x55; 4096]).unwrap();
        }
        let (ix, how) = open_index(&p).unwrap();
        assert_eq!(how, Opened::Fresh);
        assert!(ix.recent(None, 1).unwrap().is_empty());
        assert!(!side("-journal").exists());
        for s in ["-wal", "-shm"] {
            assert_ne!(std::fs::read(side(s)).unwrap(), vec![0x55; 4096], "{s}");
        }
    }

    fn corrupt() -> IndexError {
        IndexError::Corrupt("test".into()) // notrino has no rusqlite dependency; `is_corrupt` covers `Corrupt(_)`
    }

    #[test]
    fn a_corrupt_index_found_by_a_query_is_rebuilt_once() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.md"), "one").unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        std::fs::write(d.path().join("b.md"), "two").unwrap(); // only a rebuild finds it
        let calls = std::cell::Cell::new(0);
        let n = st
            .with_index(|ix| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err(corrupt())
                } else {
                    ix.recent(None, 10)
                }
            })
            .unwrap();
        assert_eq!((n.len(), calls.get()), (2, 2));
        assert!(st.with_index(|_| Err::<(), _>(corrupt())).is_err(), "once per run");
    }

    /// An error that isn't damage (a busy index, a full disk) is returned as it is: no rebuild, and the one
    /// rebuild a run gets is still there for real damage.
    #[test]
    fn an_error_that_is_not_damage_rebuilds_nothing() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        std::fs::write(d.path().join("a.md"), "one").unwrap();
        let calls = std::cell::Cell::new(0);
        let r = st.with_index(|_| {
            calls.set(calls.get() + 1);
            Err::<(), _>(IndexError::Io(std::io::Error::other("database is locked")))
        });
        assert!(r.is_err() && calls.get() == 1);
        assert!(st.with_index(|ix| ix.recent(None, 10)).unwrap().is_empty(), "not rebuilt");
        assert!(st.reset_if_corrupt(&corrupt()), "the run's one rebuild is still there");
        assert_eq!(st.with_index(|ix| ix.recent(None, 10)).unwrap().len(), 1);
    }

    /// A damaged index being rebuilt shows its progress from `(0, 0)` until the rebuild ends, done or failed. One already
    /// shown (the launch fill's) is left to its owner: neither replaced nor cleared.
    #[test]
    fn a_reset_index_shows_progress_while_it_rebuilds() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.md"), "one").unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        assert!(st.reset_if_corrupt(&corrupt()));
        assert_eq!(st.index_progress.seen(), [Some((0, 0)), None], "done");

        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        st.index_progress.set(Some((40, 200)));
        assert!(st.reset_if_corrupt(&corrupt()));
        assert_eq!((st.index_progress.get(), st.index_progress.seen()), (Some((40, 200)), vec![Some((40, 200))]), "the fill's own");

        // A rebuild that fails: the notes folder is gone. `launch` keeps the index outside it, so nothing makes it again.
        let d = tempfile::tempdir().unwrap();
        let (vault, dflt) = (d.path().join("vault"), d.path().join("Notes"));
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "one").unwrap();
        let s = Settings { root: vault.clone(), ..Default::default() };
        let st = AppState::launch(s, &d.path().join("state-notrino.toml"), &dflt, &d.path().join("cache"), &d.path().join("data")).unwrap();
        st.index_progress.set(None); // as once the launch fill is done
        std::fs::remove_dir_all(&vault).unwrap();
        assert!(!st.reset_if_corrupt(&corrupt()));
        assert_eq!(st.index_progress.seen()[2..], [Some((0, 0)), None], "failed");
    }

    /// 30 notes in `d`, indexed by an app that is then dropped; returns the index file.
    fn thirty_indexed(d: &Path) -> PathBuf {
        for i in 0..30 {
            std::fs::write(d.join(format!("n{i:02}.md")), format!("note {i}")).unwrap();
        }
        let st = AppState::open(Settings { root: d.to_path_buf(), ..Default::default() }).unwrap();
        assert_eq!(st.with_index(|ix| ix.recent(None, 50)).unwrap().len(), 30);
        assert_eq!(st.index_progress.get(), None, "`open` builds it at once: no rebuild left running");
        st.index_path.clone().unwrap()
    }

    #[test]
    fn a_damaged_index_file_is_recreated_at_launch() {
        let d = tempfile::tempdir().unwrap();
        damage_index(&thirty_indexed(d.path()));
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        assert_eq!(st.with_index(|ix| ix.recent(None, 50)).unwrap().len(), 30);
    }

    /// A write the writer commits shows in the reader's next read, which needs nothing of the writer.
    #[test]
    fn with_reader_sees_a_committed_write() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        assert!(st.with_reader(|ix| ix.search("okapi", 10)).unwrap().is_empty());
        std::fs::write(d.path().join("a.md"), "okapi").unwrap();
        crate::service::index_saved(&st, Path::new("a.md"));
        let held = st.index(); // would deadlock if the read went through the writer
        let hits = st.with_reader(|ix| ix.search("okapi", 10)).map(|h| h.len());
        drop(held);
        assert_eq!(hits.unwrap(), 1);
    }

    /// An index in memory has no file for a reader: `with_reader` reads what the writer holds.
    #[test]
    fn with_reader_falls_back_to_the_writer_over_an_index_in_memory() {
        let d = tempfile::tempdir().unwrap();
        let vault = three_notes(d.path());
        let blocked = d.path().join("cache");
        std::fs::write(&blocked, "a file").unwrap(); // no cache folder: the index is in memory
        let s = Settings { root: vault, ..Default::default() };
        let st = Arc::new(AppState::launch(s, &d.path().join("state-notrino.toml"), &d.path().join("Notes"), &blocked, &d.path().join("data")).unwrap());
        assert!(st.index_in_memory);
        crate::watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        let rels = |v: Vec<notrino_core::index::NoteSummary>| v.into_iter().map(|n| n.rel_path).collect::<Vec<_>>();
        let read = rels(st.with_reader(|ix| ix.recent(None, 5)).unwrap());
        assert_eq!(read.len(), 3);
        assert_eq!(read, rels(st.index().recent(None, 5).unwrap()));
    }

    /// The reader meeting a damaged index rebuilds it once (`reset_if_corrupt`) and reads again, on a reader opened on
    /// the new file: it sees the rebuilt index, and needs nothing of the writer.
    #[test]
    fn a_reset_reopens_the_reader_on_the_rebuilt_index() {
        let d = tempfile::tempdir().unwrap();
        let p = thirty_indexed(d.path());
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        std::fs::write(d.path().join("late.md"), "zebra").unwrap(); // only a rebuild finds it
        damage_index(&p);
        let calls = std::cell::Cell::new(0);
        let hits = st.with_reader(|ix| {
            calls.set(calls.get() + 1);
            ix.search("zebra", 10)
        });
        assert_eq!((hits.unwrap().len(), calls.get()), (1, 2), "one reset, then the rebuilt index");
        assert!(st.index_reset.load(Ordering::SeqCst));
        let held = st.index(); // would deadlock if the read went through the writer
        let listed = st.with_reader(|ix| ix.recent(None, 50)).map(|v| v.len());
        drop(held);
        assert_eq!(listed.unwrap(), 31);
    }

    /// A reset whose new file can't be made (a folder where it goes) leaves the index in memory, and no reader: the
    /// window's reads go through the writer, to the rebuilt index.
    #[test]
    fn a_reset_that_falls_back_to_memory_reads_through_the_writer() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.md"), "one").unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        std::fs::write(d.path().join("b.md"), "two").unwrap(); // only a rebuild finds it
        let p = st.index_path.clone().unwrap();
        // Windows can't delete a file still open: there the connections go first, as the reset's own do. Elsewhere the
        // reader stays on the deleted file, so a reset that kept it would read from there, not from the rebuilt index.
        if cfg!(windows) {
            *st.reader_slot() = None;
            *st.index() = Index::open(Path::new(":memory:")).unwrap();
        }
        remove_index_files(&p);
        std::fs::create_dir(&p).unwrap();
        assert!(st.reset_if_corrupt(&corrupt()));
        assert_eq!(st.with_reader(|ix| ix.recent(None, 10)).unwrap().len(), 2);
    }

    /// The `sqlite3` tool holding the index at `p` in an exclusive transaction with a write in it (the old Tauri app in
    /// a long write): its log (`-wal`) is on disk and nobody else can write. Dropping it rolls back. `None` without the
    /// tool.
    #[cfg(unix)]
    struct Held(std::process::Child, std::process::ChildStdin);

    #[cfg(unix)]
    impl Held {
        fn new(p: &Path) -> Option<Held> {
            use std::io::{BufRead, BufReader, Write};
            use std::process::{Command, Stdio};
            let Ok(mut child) = Command::new("sqlite3").arg(p).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn() else {
                eprintln!("no sqlite3 tool: skipped");
                return None;
            };
            let mut sql = child.stdin.take().unwrap();
            sql.write_all(b"BEGIN EXCLUSIVE;\nDELETE FROM notes;\nSELECT 'held';\n").unwrap();
            sql.flush().unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "held");
            Some(Held(child, sql))
        }
    }

    #[cfg(unix)]
    impl Drop for Held {
        fn drop(&mut self) {
            use std::io::Write;
            let _ = self.1.write_all(b"ROLLBACK;\n.quit\n");
            let _ = self.1.flush();
            let _ = self.0.wait();
        }
    }

    /// An index another app holds busy is no damage: past the busy timeout this run gets an index in memory, the file
    /// and its log are left alone, and it opens whole once the other app is done.
    #[cfg(unix)]
    #[test]
    fn a_busy_index_is_never_deleted() {
        let d = tempfile::tempdir().unwrap();
        let p = thirty_indexed(d.path());
        let Some(held) = Held::new(&p) else { return };
        let log = p.with_file_name(format!("{}-wal", cache::INDEX_FILE));
        assert!(log.exists());
        let r = open_index(&p).map(|(_, how)| how).ok();
        let kept = (log.exists(), p.exists());
        drop(held);
        assert_eq!(r, Some(Opened::InMemory), "busy is not damage");
        assert_eq!(kept, (true, true), "the index and its log are left alone");
        let (ix, how) = open_index(&p).unwrap();
        assert_eq!(how, Opened::Existing);
        assert_eq!(ix.recent(None, 50).unwrap().len(), 30);
    }

    /// A busy index at launch never moves the app to another notes folder: the chosen one opens, with an index in
    /// memory for this run that the launch catch-up fills, and the file on disk is left as it was.
    #[cfg(unix)]
    #[test]
    fn a_busy_index_keeps_the_notes_folder_with_an_index_in_memory() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("vault"); // not `Notes`, the default, in any case
        std::fs::create_dir(&root).unwrap();
        let p = thirty_indexed(&root);
        let Some(held) = Held::new(&p) else { return };
        let (state, dflt) = (d.path().join("state-notrino.toml"), d.path().join("Notes"));
        // `open`'s cache home, so the launch meets the held file.
        let cache = root.join(hidden::DIR).join("cache");
        let st = AppState::launch(Settings { root: root.clone(), ..Default::default() }, &state, &dflt, &cache, &d.path().join("data")).unwrap();
        assert_eq!((st.store.root(), st.unavailable_root.as_deref()), (root.as_path(), None), "the same folder");
        assert!(st.index_in_memory && st.index_path.as_ref() == Some(&p), "the held file, in memory for this run");
        assert!(!dflt.exists(), "no fallback was made");
        let st = Arc::new(st);
        crate::watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        std::fs::write(root.join("new.md"), "okapi").unwrap();
        crate::service::index_saved(&st, Path::new("new.md"));
        assert_eq!(st.with_index(|ix| ix.recent(None, 50)).unwrap().len(), 31, "a working index");
        drop(held);
        let (ix, _) = open_index(&p).unwrap();
        assert_eq!(ix.recent(None, 50).unwrap().len(), 30, "the file on disk is as it was");
    }

    /// `parse_file` reads through notrino-core's read helper: a FIFO named like a note is refused, not
    /// read (the read would block until something writes to it).
    #[cfg(target_os = "macos")]
    #[test]
    fn parse_file_refuses_a_fifo() {
        let d = tempfile::tempdir().unwrap();
        let st = std::sync::Arc::new(AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let fifo = std::ffi::CString::new(d.path().join("fifo.md").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let st2 = st.clone();
        std::thread::spawn(move || tx.send(st2.parse_file(Path::new("fifo.md")).is_err()));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(2)), Ok(true));
    }

    /// The quit marks the index closed, so the next launch skips its check.
    #[test]
    fn marking_the_index_closed_skips_the_next_check() {
        let d = tempfile::tempdir().unwrap();
        let st = launch_in(d.path(), &three_notes(d.path()));
        assert!(!st.with_index(|ix| Ok(ix.is_marked_closed())).unwrap());
        mark_index_closed(&st);
        assert!(st.with_index(|ix| Ok(ix.is_marked_closed())).unwrap());
    }

    /// A quit that finds the index busy doesn't wait for it and doesn't mark it.
    #[test]
    fn marking_the_index_closed_skips_a_busy_index() {
        let d = tempfile::tempdir().unwrap();
        let st = launch_in(d.path(), &three_notes(d.path()));
        let held = st.index();
        mark_index_closed(&st);
        drop(held);
        assert!(!st.with_index(|ix| Ok(ix.is_marked_closed())).unwrap());
    }
}

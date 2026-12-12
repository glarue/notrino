//! The sync worker: one thread, `notrino-sync`, that runs the sync engine (`AppState::syncer`). The watcher's batches,
//! the full scans (the launch catch-up, the rescans) and the launch's ask for iCloud's hidden versions feed it. It runs
//! the engine after each, and whenever the next copy that waits out its time comes due. Nothing runs before the
//! history is seeded, at the first full scan: copies there when syncing starts wait for a choice. What a run wrote is
//! an own write the watcher skips, so it's indexed here; a side of a merge still in the cloud goes to the fetch worker
//! (`fetch`); then `notify` hears of any run that changed something.

use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Weak};
use std::thread;
use std::time::Duration;

use chrono::Local;
use notrino_core::copies::{copy_name, CopyName};
use notrino_core::fsutil::is_note_file;
use notrino_core::index::IndexError;
use notrino_core::syncer::{CopyRef, Found, Kind, Ran};
use notrino_core::watcher::Change;

use crate::appstate::AppState;
use crate::fetch::Why;
use crate::watch::{self, RESCAN_EVERY};

/// The menu-bar toast for a note that newly waits for a choice.
pub const NEEDS_CHOICE: &str = "A note needs your choice";

/// How many notes one ask for iCloud's hidden versions takes (`SyncWorker::sweep`), between runs.
const SWEEP_CHUNK: usize = 100;

/// How long the thread rests after a pass that panicked, so a copy that is due again can't spin it.
const AFTER_PANIC: Duration = Duration::from_secs(5);

/// One message for the worker.
enum Msg {
    Found(Vec<Found>),
    Full(Vec<Found>),
    Changed(Vec<PathBuf>),
    Sweep(Vec<PathBuf>),
    Poke,
    /// Answered once the run after the messages sent before it is done (`SyncWorker::settle`).
    #[cfg(test)]
    Settle(mpsc::Sender<()>),
}

/// The sync worker's handle: what it sends goes to the thread `notrino-sync`, which runs the engine after each message,
/// in the order sent. The thread holds the state weakly (the state holds the worker: `AppState::sync_jobs`) and ends
/// once the worker is dropped.
pub struct SyncWorker {
    tx: mpsc::Sender<Msg>,
}

impl SyncWorker {
    /// Thread "notrino-sync", holding a `Weak<AppState>`; `notify` runs on that thread after a run that changed anything.
    pub fn start(st: &Arc<AppState>, notify: impl Fn(&Ran) + Send + 'static) -> SyncWorker {
        let (tx, rx) = mpsc::channel();
        let weak = Arc::downgrade(st);
        // As the OCR worker's: a process that can't start a thread can't run the app.
        thread::Builder::new().name("notrino-sync".into()).spawn(move || serve(&weak, &rx, &notify)).expect("start the sync thread");
        SyncWorker { tx }
    }

    /// Copies seen now, a watcher batch's (`Syncer::found`).
    pub fn found(&self, found: Vec<Found>) {
        self.send(Msg::Found(found));
    }

    /// The complete set of copies a full scan found (`Syncer::full`). The first ever seeds the history first
    /// (`take_full`).
    pub fn full(&self, found: Vec<Found>) {
        self.send(Msg::Full(found));
    }

    /// Notes that changed (`Syncer::changed`): the copies of each are tried again, and iCloud's hidden versions asked.
    pub fn changed(&self, notes: Vec<PathBuf>) {
        self.send(Msg::Changed(notes));
    }

    /// A run now, with nothing new: after one of the engine's actions, whose writes the run reports.
    pub fn poke(&self) {
        self.send(Msg::Poke);
    }

    /// Asks each of `notes` for iCloud's hidden versions (`Syncer::changed`), `SWEEP_CHUNK` notes before each run, so
    /// the other messages are served in between.
    fn sweep(&self, notes: Vec<PathBuf>) {
        self.send(Msg::Sweep(notes));
    }

    /// The thread ends only with the app: a message it can't take any more has nothing left to do.
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
    }

    /// Waits until the messages sent before have been taken, and the run after them is done.
    #[cfg(test)]
    pub fn settle(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Msg::Settle(tx));
        rx.recv_timeout(Duration::from_secs(60)).expect("the sync worker settles");
    }
}

/// The worker's loop: it waits for a message, or until the next copy comes due (`wait_for`), then takes every message
/// sent meanwhile, asks the next chunk of the sweep (`SyncWorker::sweep`), runs the engine and does what follows
/// (`after_run`). Until the history is seeded (`take_full`) it only takes the messages: the engine learns of copies and
/// notes, and nothing is settled or asked; it waits `RESCAN_EVERY` then, as a due copy won't run. The state isn't held
/// while it waits. A panic is logged, and the thread rests `AFTER_PANIC` before going on.
fn serve(weak: &Weak<AppState>, rx: &mpsc::Receiver<Msg>, notify: &dyn Fn(&Ran)) {
    let mut asking: VecDeque<PathBuf> = VecDeque::new();
    loop {
        let wait = match weak.upgrade() {
            None => return,
            Some(st) if !st.history.seeded() => RESCAN_EVERY,
            Some(_) if !asking.is_empty() => Duration::ZERO,
            Some(st) => wait_for(st.syncer.next_due_ms(), Local::now().timestamp_millis()),
        };
        let mut msgs = match rx.recv_timeout(wait) {
            Ok(m) => vec![m],
            Err(mpsc::RecvTimeoutError::Timeout) => Vec::new(),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        msgs.extend(rx.try_iter());
        let Some(st) = weak.upgrade() else { return };
        #[cfg(test)]
        let mut settles = Vec::new();
        let ran = panic::catch_unwind(AssertUnwindSafe(|| {
            let now = Local::now().fixed_offset();
            let now_ms = now.timestamp_millis();
            for m in msgs {
                match m {
                    Msg::Found(found) => st.syncer.found(found, now_ms),
                    Msg::Full(found) => take_full(&st, found, now_ms),
                    Msg::Changed(notes) => st.syncer.changed(&notes, now_ms),
                    Msg::Sweep(notes) => asking.extend(notes),
                    Msg::Poke => {}
                    #[cfg(test)]
                    Msg::Settle(done) => settles.push(done),
                }
            }
            if !st.history.seeded() {
                return;
            }
            if !asking.is_empty() {
                let chunk: Vec<PathBuf> = asking.drain(..asking.len().min(SWEEP_CHUNK)).collect();
                st.syncer.changed(&chunk, now_ms);
            }
            after_run(&st, &st.syncer.run(now), notify);
        }));
        if ran.is_err() {
            log::error!("a sync run panicked");
            thread::sleep(AFTER_PANIC);
        }
        #[cfg(test)]
        for done in settles {
            let _ = done.send(());
        }
    }
}

/// A full scan's copies, the complete set (`Syncer::full`). The first ever seeds the history first (`Syncer::seed`),
/// from every note the index lists, holding these copies: those already there when syncing starts wait for a choice.
/// When the index can't list its notes, none of it is taken: the next full scan tries again, and nothing runs till then.
fn take_full(st: &AppState, found: Vec<Found>, now_ms: i64) {
    if !st.history.seeded() {
        match note_paths(st) {
            Ok(notes) => st.syncer.seed(&notes, &found, now_ms),
            Err(e) => {
                log::warn!("sync: the index can't list the notes ({e}): the history is seeded at the next full scan");
                return;
            }
        }
    }
    st.syncer.full(found, now_ms);
}

/// What follows a run: the notes it wrote, own writes the watcher skips, are indexed again; the files it found still
/// in the cloud go to the fetch worker, if there is one (`Why::Merge`: the merge runs once they arrive); and `notify`
/// hears of a run that changed anything.
fn after_run(st: &AppState, ran: &Ran, notify: &dyn Fn(&Ran)) {
    if !ran.written.is_empty() {
        let changes: Vec<Change> = ran.written.iter().cloned().map(Change::Upserted).collect();
        watch::apply(st, &changes);
    }
    if let Some(f) = st.fetch_jobs.get() {
        for rel in &ran.fetch {
            f.want(rel.clone(), Why::Merge);
        }
    }
    if ran.changed {
        notify(ran);
    }
}

/// Every note the index lists, sorted.
fn note_paths(st: &AppState) -> Result<Vec<PathBuf>, IndexError> {
    let mut notes: Vec<PathBuf> = st.index().stamps()?.into_keys().collect();
    notes.sort();
    Ok(notes)
}

/// `Found`s for these copy paths (`copies::copy_name`), plus every same-id copy the index lists (`conflict_copies`).
/// A path whose name isn't a copy's is left out. When the index can't list its copies, only the paths' are given.
pub fn found_in(st: &AppState, copy_paths: &[PathBuf]) -> Vec<Found> {
    let mut found: Vec<Found> = copy_paths
        .iter()
        .filter_map(|copy| {
            let (note, kind) = match copy_name(copy)? {
                CopyName::Definite { note } => (note, Kind::Definite),
                CopyName::Held { note } => (note, Kind::Held),
            };
            Some(Found { note, copy: CopyRef::File(copy.clone()), kind })
        })
        .collect();
    let same_id = st.index().conflict_copies();
    match same_id {
        Ok(pairs) => found.extend(pairs.into_iter().map(|(copy, note)| Found { note, copy: CopyRef::File(copy), kind: Kind::SameId })),
        Err(e) => log::warn!("sync: listing the same-id copies: {e}"),
    }
    found
}

/// How long the thread sleeps: until `next_due`, at most `watch::RESCAN_EVERY`, never negative.
pub fn wait_for(next_due_ms: Option<i64>, now_ms: i64) -> Duration {
    let Some(due) = next_due_ms else { return RESCAN_EVERY };
    let ms = u64::try_from(due.saturating_sub(now_ms)).unwrap_or(0);
    Duration::from_millis(ms).min(RESCAN_EVERY)
}

/// A watcher batch's share (`watch::on_batch`), for the worker if there is one: the copies it names are found, with
/// every same-id copy the index lists (`found_in`), and the notes it upserted are asked again (`SyncWorker::changed`), so
/// a copy waiting on a note that just arrived merges, and iCloud's hidden versions of each are read. Only notes of the
/// folder (`is_note_file`): a file in a hidden folder (a note waiting in Recently Deleted) never reaches the engine. A
/// batch with neither has nothing for it.
pub fn heard(st: &AppState, changes: &[Change]) {
    let Some(w) = st.sync_jobs.get() else { return };
    let (mut copies, mut notes) = (Vec::new(), Vec::new());
    for c in changes {
        match c {
            Change::Copy(p) => copies.push(p.clone()),
            Change::Upserted(p) if is_note_file(p) => notes.push(p.clone()),
            Change::Upserted(_) | Change::Removed(_) | Change::Rescan => {}
        }
    }
    if copies.is_empty() && notes.is_empty() {
        return;
    }
    let found = found_in(st, &copies);
    if !found.is_empty() {
        w.found(found);
    }
    if !notes.is_empty() {
        w.changed(notes);
    }
}

/// A full scan's copies (`Report::copies`: a rescan's, the launch catch-up's), with every same-id copy the index
/// lists, to the worker if there is one, as the complete set (`SyncWorker::full`).
pub fn scanned(st: &AppState, copies: &[PathBuf]) {
    if let Some(w) = st.sync_jobs.get() {
        w.full(found_in(st, copies));
    }
}

/// The launch work's share, once its catch-up has run: the history is pruned (`History::prune`). When the catch-up
/// scanned the folder, `copies` is what it found: the worker gets them (`scanned`; the first full set ever seeds the
/// history). Then, for a notes folder in iCloud (`Syncer::in_icloud`), every note is asked for iCloud's hidden
/// versions (`SyncWorker::sweep`), which the engine knows only while the app runs: after a catch-up that worked, or
/// with a history seeded already, so the asks come after the seeding.
pub fn at_launch(st: &AppState, copies: Option<&[PathBuf]>) {
    st.history.prune(Local::now().timestamp_millis());
    if let Some(copies) = copies {
        scanned(st, copies);
    }
    let Some(w) = st.sync_jobs.get() else { return };
    // A full set just sent seeds the history before the worker takes the sweep.
    let seeded = copies.is_some() || st.history.seeded();
    if !seeded || !st.syncer.in_icloud() {
        return;
    }
    match note_paths(st) {
        Ok(notes) => w.sweep(notes),
        Err(e) => log::warn!("sync: the index can't list the notes ({e}): iCloud's hidden versions are asked as notes change"),
    }
}

/// Tests: leaves the note at `rel` (its text holds `word`) with a copy waiting for the user's choice. The note and its
/// copy both changed `word`'s line since the version the history saw, so they don't merge. The engine ran once.
#[cfg(test)]
pub(crate) fn leave_a_choice(st: &AppState, rel: &std::path::Path, word: &str) {
    use notrino_core::fsutil::hex_hash;
    use notrino_core::note::note_key;
    st.history.set_seeded(0);
    let path = st.store.root().join(rel);
    let s = std::fs::read_to_string(&path).unwrap();
    let (x, y) = (s.replace(word, "walrus"), s.replace(word, "kestrel"));
    let key = note_key(rel, &s);
    st.history.observed(key, rel, &s, notrino_core::history::Source::Seen, 1_000).unwrap();
    st.history.wrote(key, rel, &y, Some(&hex_hash(s.as_bytes())), false, 1_001).unwrap();
    std::fs::write(&path, &x).unwrap();
    let stem = rel.file_stem().unwrap().to_string_lossy().into_owned();
    let copy = rel.with_file_name(format!("{stem}.sync-conflict-20261123-104200-ABCDEFG.md"));
    std::fs::write(st.store.root().join(&copy), &y).unwrap();
    let now = Local::now().fixed_offset();
    st.syncer.found(found_in(st, &[copy]), now.timestamp_millis());
    st.syncer.run(now);
    assert!(st.syncer.has_choice(rel), "the copy waits for a choice");
}

/// The tests' hooks (the test states' `AppState::open` and `AppState::launch`): the Trash is a temp folder they own,
/// each file in it numbered in the order trashed. The notes folder is in iCloud only when `icloud` says so, and no note
/// has hidden versions; each note asked for them is recorded in `asked` (absolute paths).
#[cfg(test)]
pub(crate) struct TestHooks {
    bin: tempfile::TempDir,
    trashed: std::sync::atomic::AtomicUsize,
    pub(crate) icloud: std::sync::atomic::AtomicBool,
    pub(crate) asked: std::sync::Mutex<Vec<PathBuf>>,
}

#[cfg(test)]
impl TestHooks {
    pub(crate) fn new() -> TestHooks {
        let bin = tempfile::tempdir().expect("a temp folder for the Trash");
        TestHooks { bin, trashed: Default::default(), icloud: Default::default(), asked: Default::default() }
    }

    /// The names of the files in the Trash, in the order trashed.
    pub(crate) fn in_trash(&self) -> Vec<String> {
        let mut named: Vec<(usize, String)> = std::fs::read_dir(self.bin.path())
            .expect("the Trash's folder")
            .filter_map(|e| {
                let name = e.ok()?.file_name().to_string_lossy().into_owned();
                let (n, rest) = name.split_once('-')?;
                Some((n.parse().ok()?, rest.to_owned()))
            })
            .collect();
        named.sort();
        named.into_iter().map(|(_, name)| name).collect()
    }
}

#[cfg(test)]
impl notrino_core::syncer::SyncHooks for TestHooks {
    fn trash(&self, abs: &std::path::Path) -> std::io::Result<()> {
        let n = self.trashed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let name = abs.file_name().unwrap_or_default().to_string_lossy();
        std::fs::rename(abs, self.bin.path().join(format!("{n}-{name}")))
    }

    fn hidden_versions(&self, abs: &std::path::Path) -> Vec<notrino_core::syncer::HiddenVersion> {
        self.asked.lock().unwrap().push(abs.to_path_buf());
        Vec::new()
    }

    fn in_icloud(&self, _abs: &std::path::Path) -> bool {
        self.icloud.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::key_tests::{captured, wired_with};
    use crate::service;
    use notrino_core::fsutil::hex_hash;
    use notrino_core::history::Source;
    use notrino_core::note::note_key;
    use std::path::Path;

    const NOTE: &str = "n.md";
    const COPY: &str = "n.sync-conflict-20261123-104200-ABCDEFG.md";

    /// A note's text: front matter with one id for every test's note, then `body`.
    fn note(body: &str) -> String {
        format!("---\nid: 01JD5Q2Z3N4X6Y7W8V9T0S1R2Q\n---\n{body}")
    }

    /// The shared version `s`, which the history saw; the note `x` at `NOTE`; and its copy `y` at `COPY`, which this
    /// computer wrote over `s` (its `Here` text, so it's due at once).
    fn pair(st: &AppState, s: &str, x: &str, y: &str) {
        pair_at(st, COPY, s, x, y);
    }

    /// `pair`, with the copy at `copy`.
    fn pair_at(st: &AppState, copy: &str, s: &str, x: &str, y: &str) {
        let key = note_key(Path::new(NOTE), s);
        st.history.observed(key, Path::new(NOTE), s, Source::Seen, 1_000).unwrap();
        st.history.wrote(key, Path::new(NOTE), y, Some(&hex_hash(s.as_bytes())), false, 1_001).unwrap();
        std::fs::write(st.store.root().join(NOTE), x).unwrap();
        std::fs::write(st.store.root().join(copy), y).unwrap();
    }

    /// The app on a temp folder, shared as `app::run` shares it.
    fn state() -> (tempfile::TempDir, Arc<AppState>) {
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        (d, st)
    }

    /// The worker on `st`, kept in `st.sync_jobs` as the app keeps it: each `Ran` its notify hears comes out of the
    /// receiver.
    fn worker(st: &Arc<AppState>) -> mpsc::Receiver<Ran> {
        let (tx, rx) = mpsc::channel();
        let w = SyncWorker::start(st, move |r: &Ran| {
            let _ = tx.send(Ran { written: r.written.clone(), new_choices: r.new_choices.clone(), fetch: r.fetch.clone(), changed: r.changed });
        });
        assert!(st.sync_jobs.set(w).is_ok());
        rx
    }

    fn jobs(st: &AppState) -> &SyncWorker {
        st.sync_jobs.get().unwrap()
    }

    /// What the watcher hears when a copy lands beside the note it changed: the note and its copy.
    fn landed() -> [Change; 2] {
        [Change::Upserted(NOTE.into()), Change::Copy(COPY.into())]
    }

    fn found(st: &AppState, q: &str) -> usize {
        service::search_logic(st, q, 5).unwrap().len()
    }

    #[test]
    fn wait_for_sleeps_until_the_next_due_copy() {
        let now = 1_763_923_200_000;
        assert_eq!(wait_for(Some(now + 5000), now), Duration::from_secs(5));
        assert_eq!(wait_for(None, now), RESCAN_EVERY);
        assert_eq!(wait_for(Some(now - 5000), now), Duration::ZERO, "a past due time");
        assert_eq!(wait_for(Some(now + 3_600_000), now), RESCAN_EVERY, "at most a rescan's wait");
    }

    /// A merge the engine writes is an own write the watcher skips: the worker indexes it, then tells the app.
    #[test]
    fn a_merge_reaches_the_index_and_the_ui() {
        let (s, x, y) = (note("one\ntwo\n"), note("one\ntwo\nwalrus\n"), note("one\nkestrel\ntwo\n"));
        let (d, _ui, ctl) = wired_with(|st| {
            st.history.set_seeded(0);
            pair(st, &s, &x, &y);
        });
        let st = ctl.st.clone();
        let rx = worker(&st);
        watch::on_batch(&st, &landed(), || {});
        let ran = rx.recv_timeout(Duration::from_secs(5)).expect("the worker told the app");
        assert!(ran.written.contains(&PathBuf::from(NOTE)), "{ran:?}");
        assert_eq!((found(&st, "walrus"), found(&st, "kestrel")), (1, 1), "the index holds both lines");
        assert!(!d.path().join(COPY).exists(), "the copy went to the Trash");
        ctl.sync_ran(!ran.new_choices.is_empty());
        assert!(captured().is_empty(), "a merge is silent");
    }

    /// A full scan hands the worker the copies it found, which the watcher never reported: a copy found once the
    /// history is seeded merges.
    #[test]
    fn a_full_scan_finds_a_copy_the_watcher_missed() {
        let (d, st) = state();
        st.history.set_seeded(0);
        pair(&st, &note("one\ntwo\n"), &note("one\ntwo\nwalrus\n"), &note("one\nkestrel\ntwo\n"));
        let rx = worker(&st);
        assert!(watch::apply(&st, &[Change::Rescan]));
        let ran = rx.recv_timeout(Duration::from_secs(5)).expect("the worker told the app");
        assert_eq!(ran.written, [PathBuf::from(NOTE)]);
        assert_eq!((found(&st, "walrus"), found(&st, "kestrel")), (1, 1));
        assert!(!d.path().join(COPY).exists());
    }

    /// A side of a merge still in the cloud goes to the fetch worker, never read here; once it's here, the merge runs.
    #[test]
    fn a_merge_waits_for_its_note_to_download() {
        use crate::fetch::{Fetched, Fetcher};
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let (d, st) = state();
        st.history.set_seeded(0);
        pair(&st, &note("one\ntwo\n"), &note("one\ntwo\nwalrus\n"), &note("one\nkestrel\ntwo\n"));
        let cloud = Arc::new(AtomicBool::new(true));
        let c = cloud.clone();
        st.store.set_stand_in_check(Arc::new(move |abs: &Path| c.load(SeqCst) && abs.ends_with(NOTE)));
        let (tx, fetched) = mpsc::channel();
        let read = move |abs: &Path| {
            cloud.store(false, SeqCst);
            std::fs::read(abs)
        };
        let f = Fetcher::start_with(&st, read, Duration::from_secs(10), move |f| {
            let _ = tx.send(f);
        });
        assert!(st.fetch_jobs.set(f).is_ok());
        let rx = worker(&st);
        watch::on_batch(&st, &landed(), || {});
        assert_eq!(fetched.recv_timeout(Duration::from_secs(10)).unwrap(), Fetched { rel: NOTE.into(), ok: true });
        let mut runs = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(10)).ok());
        let merged = runs.find(|r| r.written.contains(&PathBuf::from(NOTE)));
        assert!(merged.is_some(), "the merge ran once the note was here");
        assert_eq!((found(&st, "walrus"), found(&st, "kestrel")), (1, 1));
        assert!(!d.path().join(COPY).exists());
    }

    /// A pair that waits for a choice toasts once: a later run that finds it again says nothing.
    #[test]
    fn a_new_choice_toasts_once() {
        let s = note("one\ntwo\nthree\n");
        let (x, y) = (note("one\ntwo from there\nthree\n"), note("one\ntwo from here\nthree\n"));
        let (_d, _ui, ctl) = wired_with(|st| {
            st.history.set_seeded(0);
            pair(st, &s, &x, &y);
        });
        let st = ctl.st.clone();
        let rx = worker(&st);
        let toasts = || captured().iter().filter(|t| *t == NEEDS_CHOICE).count();
        watch::on_batch(&st, &landed(), || {});
        jobs(&st).settle();
        for ran in rx.try_iter() {
            ctl.sync_ran(!ran.new_choices.is_empty());
        }
        assert_eq!((st.syncer.choices().len(), toasts()), (1, 1), "{:?}", captured());
        // The watcher hears the pair again: it's found again, and nothing new is told.
        watch::on_batch(&st, &landed(), || {});
        jobs(&st).settle();
        let again: Vec<Ran> = rx.try_iter().collect();
        assert!(again.iter().all(|r| r.new_choices.is_empty()), "{again:?}");
        for ran in again {
            ctl.sync_ran(!ran.new_choices.is_empty());
        }
        assert_eq!((st.syncer.choices().len(), toasts()), (1, 1), "{:?}", captured());
    }

    /// Nothing is settled before the history is seeded, not even a copy that's due at once: a batch that upserts a
    /// note lists every same-id copy, and the copy waits. The first full scan seeds the history, which holds the copy
    /// as one there when syncing started: it waits for a choice.
    #[test]
    fn nothing_settles_before_the_history_is_seeded() {
        const SAME: &str = "n 2.md";
        let (s, x, y) = (note("one\ntwo\n"), note("one\ntwo\nwalrus\n"), note("one\nkestrel\ntwo\n"));
        let (d, st) = state();
        pair_at(&st, SAME, &s, &x, &y);
        let rx = worker(&st);
        watch::on_batch(&st, &[Change::Upserted(NOTE.into()), Change::Upserted(SAME.into())], || {});
        assert_eq!(found_in(&st, &[]).len(), 1, "the index lists the same-id copy");
        jobs(&st).settle();
        jobs(&st).poke();
        jobs(&st).settle();
        assert!(!st.history.seeded());
        let read = |rel: &str| std::fs::read_to_string(d.path().join(rel)).unwrap();
        assert_eq!((read(NOTE), read(SAME)), (x.clone(), y.clone()), "nothing merged");
        assert!(st.syncer.choices().is_empty() && rx.try_recv().is_err());
        watch::apply(&st, &[Change::Rescan]);
        jobs(&st).settle();
        assert!(st.history.seeded());
        let choices = st.syncer.choices();
        assert_eq!(choices.iter().map(|c| (c.note.as_path(), &c.copy)).collect::<Vec<_>>(), [(Path::new(NOTE), &CopyRef::File(SAME.into()))]);
        assert_eq!((read(NOTE), read(SAME)), (x, y), "both untouched");
    }

    /// At launch, a notes folder in iCloud has every note asked for iCloud's hidden versions, which the engine knows
    /// only while the app runs; one elsewhere has none asked.
    #[test]
    fn launch_in_icloud_asks_every_note_for_its_hidden_versions() {
        for icloud in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
            let hooks = Arc::new(TestHooks::new());
            hooks.icloud.store(icloud, std::sync::atomic::Ordering::SeqCst);
            st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
            let st = Arc::new(st);
            for n in ["a.md", "b.md"] {
                std::fs::write(d.path().join(n), note(n)).unwrap();
            }
            let _rx = worker(&st);
            watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
            jobs(&st).settle();
            let asked = hooks.asked.lock().unwrap().clone();
            let all = [d.path().join("a.md"), d.path().join("b.md")];
            assert_eq!(asked, if icloud { all.to_vec() } else { Vec::new() }, "in iCloud: {icloud}");
        }
    }

    /// A batch's notes are asked again only when they're notes of the folder (`is_note_file`): a file in a hidden folder
    /// (a note waiting in Recently Deleted, `.notrino/trash/…` or `.jot/trash/…`) never reaches the engine.
    #[test]
    fn heard_passes_on_notes_alone() {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let hooks = Arc::new(TestHooks::new());
        st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
        let st = Arc::new(st);
        let _rx = worker(&st);
        let waiting = [".notrino/trash/2026-11-30T094112Z-k3f9qa/n.md", ".jot/trash/2026-11-30T094112Z-k3f9qa/n.md", "a/.x/n.md"];
        let mut changes: Vec<Change> = waiting.iter().map(|p| Change::Upserted(p.into())).collect();
        changes.push(Change::Upserted(NOTE.into()));
        heard(&st, &changes);
        jobs(&st).settle();
        assert_eq!(*hooks.asked.lock().unwrap(), [d.path().join(NOTE)]);
        heard(&st, &changes[..waiting.len()]);
        jobs(&st).settle();
        assert_eq!(hooks.asked.lock().unwrap().len(), 1, "nothing more");
    }

    /// The launch work seeds the history once: a copy already in the folder then waits for a choice.
    #[test]
    fn launch_seeds_the_history_once() {
        let (d, st) = state();
        std::fs::write(d.path().join(NOTE), note("one\ntwo from there\n")).unwrap();
        std::fs::write(d.path().join(COPY), note("one\ntwo from here\n")).unwrap();
        let _rx = worker(&st);
        assert!(!st.history.seeded());
        watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        jobs(&st).settle();
        assert!(st.history.seeded());
        let at = st.history.seeded_at();
        let choices = st.syncer.choices();
        assert_eq!(choices.iter().map(|c| (c.note.as_path(), &c.copy)).collect::<Vec<_>>(), [(Path::new(NOTE), &CopyRef::File(COPY.into()))]);
        watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        jobs(&st).settle();
        assert_eq!(st.history.seeded_at(), at, "seeded once");
        assert_eq!(st.syncer.choices(), choices);
    }
}

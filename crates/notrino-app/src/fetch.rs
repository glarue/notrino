//! The fetch worker: one thread, `notrino-fetch`, that downloads the files still in the cloud that are needed, one at a
//! time: a note being opened (`Why::Open`), a side of a merge the sync engine waits to make (`Why::Merge`), and the
//! notes never indexed here, newest first (`Why::Index`, from each full scan's `Report::fetch`). Reading a stand-in
//! makes the system download it; an iCloud stub (macOS 13) is asked to download instead, and waited for. Each read runs
//! on its own short-lived thread: one not done within the timeout (`FETCH_TIMEOUT`) is given up, and that file isn't
//! asked for again until the next full scan (`Fetcher::rescanned`) or the next open, so one stuck file can't hold up
//! the rest. While four reads given up on still run, the next waits up to the timeout for one to end, and else fails. A
//! file that arrived is reconciled as the watcher's change would be (`watch::apply`), the sync worker hears of it
//! (`sync::heard`), and `done` is told, as it is of one that didn't arrive.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use notrino_core::cloud;
use notrino_core::copies::copy_name;
use notrino_core::watcher::Change;

use crate::appstate::AppState;
use crate::watch;

/// How long a fetch may take before it is given up (the spec's 30 s).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// What the text area, the rows and the blocks say of a note still in the cloud.
pub const DOWNLOADING: &str = "Downloading…";
/// What the text area (and Browse's line) says of a note whose fetch was given up, or failed.
pub const CANT_DOWNLOAD: &str = "Can't download this note right now";

/// How often an iCloud stub is looked at again while it downloads.
const POLL: Duration = Duration::from_millis(500);

/// The most reads given up on that may still be running: past that, the worker waits for one to end before the next.
const MAX_ABANDONED: usize = 4;

/// Why a file is wanted, the most pressing first: the worker fetches by this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Why {
    /// A note being opened, in the panel or Browse.
    Open,
    /// A side of a merge the sync engine waits to make (`Ran::fetch`).
    Merge,
    /// A note never indexed here, listed `downloading` (`Report::fetch`).
    Index,
}

/// One fetch done: the file at `rel` (from the notes folder's root) is on this computer now (`ok`; one gone since
/// counts too, as there is nothing left in the cloud), or it was given up, or its read failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fetched {
    pub rel: PathBuf,
    pub ok: bool,
}

/// What reads a file, downloading it: `std::fs::read`, in the app.
type Read = Arc<dyn Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync>;

/// One message for the worker.
enum Msg {
    Want(PathBuf, Why),
    Rescanned(Vec<PathBuf>),
    /// Answered once every file asked for before it is done with (`Fetcher::settle`).
    #[cfg(any(test, feature = "test-support"))]
    Settle(mpsc::Sender<()>),
}

/// The fetch worker's handle: what it's asked goes to the thread `notrino-fetch`. The thread holds the state weakly
/// (the state holds the fetcher: `AppState::fetch_jobs`) and ends once the fetcher is dropped.
pub struct Fetcher {
    tx: mpsc::Sender<Msg>,
}

impl Fetcher {
    /// Thread "notrino-fetch": reads with `std::fs::read`, giving up after `FETCH_TIMEOUT`. `done` runs on that thread
    /// after each fetch.
    pub fn start(st: &Arc<AppState>, done: impl Fn(Fetched) + Send + 'static) -> Fetcher {
        Fetcher::start_with(st, |p: &Path| fs::read(p), FETCH_TIMEOUT, done)
    }

    /// For tests: another reader and timeout.
    pub fn start_with(
        st: &Arc<AppState>,
        read: impl Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync + 'static,
        timeout: Duration,
        done: impl Fn(Fetched) + Send + 'static,
    ) -> Fetcher {
        let (tx, rx) = mpsc::channel();
        let weak = Arc::downgrade(st);
        let read: Read = Arc::new(read);
        // As the sync worker's: a process that can't start a thread can't run the app.
        thread::Builder::new()
            .name("notrino-fetch".into())
            .spawn(move || serve(&weak, &rx, &read, timeout, &done))
            .expect("start the fetch thread");
        Fetcher { tx }
    }

    /// Asks for the file at `rel` (from the root) for `why`. A path already waiting is asked once, for the more
    /// pressing of the two. One whose fetch failed is asked again only by an open, or after the next full scan
    /// (`rescanned`).
    pub fn want(&self, rel: PathBuf, why: Why) {
        self.send(Msg::Want(rel, why));
    }

    /// A full scan ran (the launch catch-up, a rescan, a refresh): every fetch that failed may be asked again, and
    /// `fetch`, its notes never indexed here (`Report::fetch`), are asked for (`Why::Index`).
    pub fn rescanned(&self, fetch: Vec<PathBuf>) {
        self.send(Msg::Rescanned(fetch));
    }

    /// The thread ends only with the app: a message it can't take any more has nothing left to do.
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
    }

    /// Waits until every file asked for before is done with.
    #[cfg(any(test, feature = "test-support"))]
    pub fn settle(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Msg::Settle(tx));
        rx.recv_timeout(Duration::from_secs(60)).expect("the fetch worker settles");
    }
}

/// A full scan's share (`Report::fetch`: the launch catch-up's, a rescan's, a refresh's), for the fetcher if there is
/// one (`Fetcher::rescanned`). A watcher batch's reconcile reports its stand-ins on every event: those wait for the
/// next full scan.
pub fn scanned(st: &AppState, fetch: &[PathBuf]) {
    if let Some(f) = st.fetch_jobs.get() {
        f.rescanned(fetch.to_vec());
    }
}

/// What waits to be fetched, and what failed.
#[derive(Default)]
struct Queue {
    /// Each path once: why it's wanted, and when its file (or its iCloud stub) was modified (`None`: unknown, last).
    wanted: HashMap<PathBuf, (Why, Option<SystemTime>)>,
    /// The paths whose fetch failed: asked again only by an open, or after the next full scan.
    failed: HashSet<PathBuf>,
}

impl Queue {
    /// `rel` is wanted for `why` (`Fetcher::want`); `root` is the notes folder's.
    fn want(&mut self, root: &Path, rel: PathBuf, why: Why) {
        if why == Why::Open {
            self.failed.remove(&rel);
        } else if self.failed.contains(&rel) {
            return;
        }
        match self.wanted.get_mut(&rel) {
            Some((was, _)) => *was = (*was).min(why),
            None => {
                let modified = modified(&root.join(&rel));
                self.wanted.insert(rel, (why, modified));
            }
        }
    }

    /// A full scan ran (`Fetcher::rescanned`).
    fn rescanned(&mut self, root: &Path, fetch: Vec<PathBuf>) {
        self.failed.clear();
        for rel in fetch {
            self.want(root, rel, Why::Index);
        }
    }

    /// The next to fetch, taken off the queue: by `Why`, then the newest modified first (then by path, so it's stable).
    fn next(&mut self) -> Option<PathBuf> {
        let rel = self
            .wanted
            .iter()
            .min_by(|(pa, (wa, ma)), (pb, (wb, mb))| wa.cmp(wb).then(mb.cmp(ma)).then(pa.cmp(pb)))
            .map(|(rel, _)| rel.clone())?;
        self.wanted.remove(&rel);
        Some(rel)
    }
}

/// When the file at `abs` was modified, or its iCloud stub when only that is there. Metadata only.
fn modified(abs: &Path) -> Option<SystemTime> {
    let meta = match fs::metadata(abs) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::symlink_metadata(cloud::icloud_stub(abs)?),
        meta => meta,
    };
    meta.ok()?.modified().ok()
}

/// The worker's loop: it waits for a message while nothing is wanted, takes every message sent meanwhile, and fetches
/// the next file (`Queue::next`), on and on. The state isn't held while it waits. A fetch that panicked counts as
/// failed.
fn serve(weak: &Weak<AppState>, rx: &mpsc::Receiver<Msg>, read: &Read, timeout: Duration, done: &dyn Fn(Fetched)) {
    let mut queue = Queue::default();
    let reads = Arc::new(Reads::default());
    #[cfg(any(test, feature = "test-support"))]
    let mut settles: Vec<mpsc::Sender<()>> = Vec::new();
    loop {
        let first = if queue.wanted.is_empty() {
            #[cfg(any(test, feature = "test-support"))]
            for s in settles.drain(..) {
                let _ = s.send(());
            }
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        } else {
            None
        };
        let Some(st) = weak.upgrade() else { return };
        for m in first.into_iter().chain(rx.try_iter()) {
            match m {
                Msg::Want(rel, why) => queue.want(st.store.root(), rel, why),
                Msg::Rescanned(fetch) => queue.rescanned(st.store.root(), fetch),
                #[cfg(any(test, feature = "test-support"))]
                Msg::Settle(s) => settles.push(s),
            }
        }
        let Some(rel) = queue.next() else { continue };
        let ok = panic::catch_unwind(AssertUnwindSafe(|| {
            let ok = fetch(&st, &rel, read, timeout, &reads);
            if ok {
                arrived(&st, &rel);
            }
            ok
        }))
        .unwrap_or_else(|_| {
            log::error!("fetching {} panicked", rel.display());
            false
        });
        if !ok {
            queue.failed.insert(rel.clone());
        }
        drop(st);
        done(Fetched { rel, ok });
    }
}

/// Downloads the file at `rel`: true once it's on this computer. One that isn't a stand-in (any more) is: there is
/// nothing to download. An iCloud stub (macOS 13) is asked to download (`platform::start_download`), then looked at
/// every `POLL` until the file is here; any other stand-in is read (`read_within`). Past `timeout`, it's given up.
fn fetch(st: &AppState, rel: &Path, read: &Read, timeout: Duration, reads: &Arc<Reads>) -> bool {
    let abs = st.store.root().join(rel);
    if !st.store.is_stand_in(&abs) {
        return true;
    }
    let stub = fs::symlink_metadata(&abs).is_err() && cloud::icloud_stub(&abs).is_some_and(|s| fs::symlink_metadata(s).is_ok());
    if stub {
        if !crate::platform::start_download(&abs) {
            log::warn!("fetch: the system wasn't asked to download {}", rel.display());
        }
        let until = Instant::now() + timeout;
        while st.store.is_stand_in(&abs) {
            let now = Instant::now();
            if now >= until {
                log::warn!("fetch: {} didn't download within {}s: given up", rel.display(), timeout.as_secs());
                return false;
            }
            thread::sleep(POLL.min(until - now));
        }
        return true;
    }
    match read_within(read, &abs, timeout, reads) {
        // A read that worked but left a stand-in downloaded nothing: asked again, it would be read again and again.
        Some(Ok(())) if st.store.is_stand_in(&abs) => {
            log::warn!("fetch: {} was read but is still in the cloud", rel.display());
            false
        }
        Some(Ok(())) => true,
        Some(Err(e)) => {
            log::warn!("fetch: reading {}: {e}", rel.display());
            false
        }
        None => {
            log::warn!("fetch: {} didn't download within {}s: given up", rel.display(), timeout.as_secs());
            false
        }
    }
}

/// Reads `abs` (`read`) on a thread of its own, waiting up to `timeout` for it: `None` when it took longer. A read
/// given up on ends by itself; while `MAX_ABANDONED` of them are still running, this waits up to `timeout` for one to
/// end first, and fails (`TimedOut`) without reading when none does.
fn read_within(read: &Read, abs: &Path, timeout: Duration, reads: &Arc<Reads>) -> Option<io::Result<()>> {
    let Some(running) = reads.begin(timeout) else {
        return Some(Err(io::Error::new(io::ErrorKind::TimedOut, "reads given up on are still running")));
    };
    let (tx, rx) = mpsc::channel();
    let (read, path) = (read.clone(), abs.to_path_buf());
    let spawned = thread::Builder::new().name("notrino-fetch-read".into()).spawn(move || {
        let _running = running;
        let _ = tx.send(read(&path).map(drop));
    });
    // A thread that couldn't start dropped its closure, and the count with it.
    if let Err(e) = spawned {
        return Some(Err(e));
    }
    match rx.recv_timeout(timeout) {
        Ok(r) => Some(r),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(Err(io::Error::other("the read panicked"))),
    }
}

/// The reads running on their own threads (`read_within`), counted.
#[derive(Default)]
struct Reads {
    running: Mutex<usize>,
    ended: Condvar,
}

impl Reads {
    /// One more read: first, while `MAX_ABANDONED` are still running, waits up to `timeout` for one to end (`None`
    /// when none did). Counted until the returned guard is dropped.
    fn begin(self: &Arc<Self>, timeout: Duration) -> Option<Running> {
        let until = Instant::now() + timeout;
        let mut n = self.running.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= MAX_ABANDONED {
            let now = Instant::now();
            if now >= until {
                return None;
            }
            n = self.ended.wait_timeout(n, until - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        *n += 1;
        Some(Running(self.clone()))
    }
}

/// One read counted in `Reads`, until dropped.
struct Running(Arc<Reads>);

impl Drop for Running {
    fn drop(&mut self) {
        let mut n = self.0.running.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        self.0.ended.notify_all();
    }
}

/// The file at `rel` arrived: it is reconciled as the watcher's change would be (`watch::apply`: a note is indexed; a
/// copy is the sync engine's alone), and the sync worker hears of it (`sync::heard`), so a merge that waited for it
/// runs. A file in a hidden folder (a note waiting in Recently Deleted, `<hidden>/trash/…`, which browse asks for) is
/// neither, as the watcher has it: nothing is reconciled, and the sync worker never hears of it.
fn arrived(st: &AppState, rel: &Path) {
    if rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
        return;
    }
    let change = if copy_name(rel).is_some() { Change::Copy(rel.to_path_buf()) } else { Change::Upserted(rel.to_path_buf()) };
    let changes = [change];
    watch::apply(st, &changes);
    crate::sync::heard(st, &changes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service;
    use crate::watch;
    use notrino_core::watcher::Change;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Mutex;
    use std::time::SystemTime;

    /// The notes (relative paths) the store's stand-in check says are still in the cloud.
    type Cloud = Arc<Mutex<HashSet<PathBuf>>>;

    /// A test's read, for `Fetcher::start_with`.
    type ReadFn = Box<dyn Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync>;

    /// How long a test waits for the worker.
    const WAIT: Duration = Duration::from_secs(10);

    /// The app on a temp folder holding `notes` (each file's text is its name), all of them still in the cloud: the
    /// store's stand-in check says yes to the paths in the returned set alone.
    fn state(notes: &[&str]) -> (tempfile::TempDir, Arc<AppState>, Cloud) {
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        let cloud: Cloud = Arc::default();
        for n in notes {
            std::fs::write(d.path().join(n), format!("{n}\n")).unwrap();
            cloud.lock().unwrap().insert(PathBuf::from(n));
        }
        let (held, root) = (cloud.clone(), st.store.root().to_path_buf());
        st.store.set_stand_in_check(Arc::new(move |abs: &Path| abs.strip_prefix(&root).is_ok_and(|rel| held.lock().unwrap().contains(rel))));
        (d, st, cloud)
    }

    /// A fetcher on `st` with `read` and `timeout`: each `Fetched` comes out of the receiver.
    fn fetcher(
        st: &Arc<AppState>,
        read: impl Fn(&Path) -> io::Result<Vec<u8>> + Send + Sync + 'static,
        timeout: Duration,
    ) -> (Fetcher, mpsc::Receiver<Fetched>) {
        let (tx, rx) = mpsc::channel();
        let f = Fetcher::start_with(st, read, timeout, move |f| {
            let _ = tx.send(f);
        });
        (f, rx)
    }

    /// A read (`gated`), and its gate: `started` hears when the read of `gate.md` begins, which then waits for `open`
    /// to send (or go).
    struct Gated {
        read: ReadFn,
        started: mpsc::Receiver<()>,
        open: mpsc::Sender<()>,
    }

    /// A read that records each path it's given (relative to `st`'s root) in `reads`, takes it out of `cloud` (it
    /// downloaded) and reads it; a read of `gate.md` waits at the gate first.
    fn gated(st: &AppState, cloud: &Cloud, reads: &Arc<Mutex<Vec<PathBuf>>>) -> Gated {
        let (started_tx, started) = mpsc::channel();
        let (open, gate) = mpsc::channel::<()>();
        let (started_tx, gate) = (Mutex::new(started_tx), Mutex::new(gate));
        let (root, cloud, reads) = (st.store.root().to_path_buf(), cloud.clone(), reads.clone());
        let read = move |abs: &Path| {
            let rel = abs.strip_prefix(&root).unwrap().to_path_buf();
            if rel == Path::new("gate.md") {
                let _ = started_tx.lock().unwrap().send(());
                let _ = gate.lock().unwrap().recv();
            }
            reads.lock().unwrap().push(rel.clone());
            cloud.lock().unwrap().remove(&rel);
            std::fs::read(abs)
        };
        Gated { read: Box::new(read), started, open }
    }

    fn paths(ps: &[&str]) -> Vec<PathBuf> {
        ps.iter().map(PathBuf::from).collect()
    }

    fn fetched(rel: &str, ok: bool) -> Fetched {
        Fetched { rel: rel.into(), ok }
    }

    fn set_modified(p: &Path, ago: Duration) {
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(SystemTime::now() - ago).unwrap();
    }

    fn found(st: &AppState, q: &str) -> usize {
        service::search_logic(st, q, 5).unwrap().len()
    }

    /// One fetch at a time: an open first, then a merge's side, then the notes never indexed here, newest first.
    #[test]
    fn opens_go_first() {
        let (d, st, cloud) = state(&["gate.md", "old.md", "new.md", "merge.md", "open.md"]);
        set_modified(&d.path().join("old.md"), Duration::from_secs(3600));
        let reads = Arc::new(Mutex::new(Vec::new()));
        let Gated { read, started, open } = gated(&st, &cloud, &reads);
        let (f, rx) = fetcher(&st, read, WAIT);
        f.want("gate.md".into(), Why::Index);
        started.recv_timeout(WAIT).expect("the worker reads the gate");
        f.want("old.md".into(), Why::Index);
        f.want("new.md".into(), Why::Index);
        f.want("merge.md".into(), Why::Merge);
        f.want("open.md".into(), Why::Open);
        open.send(()).unwrap();
        f.settle();
        assert_eq!(*reads.lock().unwrap(), paths(&["gate.md", "open.md", "merge.md", "new.md", "old.md"]));
        let done: Vec<Fetched> = rx.try_iter().collect();
        assert_eq!(done.len(), 5);
        assert!(done.iter().all(|f| f.ok), "{done:?}");
    }

    /// A read that takes longer than the timeout is given up: its note says it couldn't, and the next goes on. (B is
    /// here already, so no read of it races the short timeout on a busy machine.)
    #[test]
    fn a_stuck_fetch_is_dropped_and_the_rest_go_on() {
        let (d, st, _cloud) = state(&["a.md"]);
        std::fs::write(d.path().join("b.md"), "b\n").unwrap();
        // A's read waits until the test ends.
        let (_unstick, stuck) = mpsc::channel::<()>();
        let stuck = Mutex::new(stuck);
        let read = move |_: &Path| {
            let _ = stuck.lock().unwrap().recv();
            Err(io::Error::other("stuck"))
        };
        let (f, rx) = fetcher(&st, read, Duration::from_millis(50));
        f.want("a.md".into(), Why::Open);
        f.want("b.md".into(), Why::Index);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("a.md", false));
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("b.md", true));
    }

    /// At most four reads given up on may still be running. The next fetch waits for one of them to end, at most the
    /// timeout: an open behind them then fails without a read, and once one has ended, it's read.
    #[test]
    fn an_open_behind_four_stuck_reads_fails_after_the_timeout() {
        let names = ["a.md", "b.md", "c.md", "d.md", "open.md"];
        let (_d, st, _cloud) = state(&names);
        let started = Arc::new(AtomicUsize::new(0));
        // Each read waits for one send (they take turns at the receiver), or for the test's end.
        let (unstick, stuck) = mpsc::channel::<()>();
        let stuck = Mutex::new(stuck);
        let s = started.clone();
        let read = move |_: &Path| {
            s.fetch_add(1, SeqCst);
            let _ = stuck.lock().unwrap().recv();
            Err(io::Error::other("stuck"))
        };
        let (f, rx) = fetcher(&st, read, Duration::from_millis(200));
        for n in &names[..4] {
            f.want(n.into(), Why::Index);
        }
        for _ in 0..4 {
            assert!(!rx.recv_timeout(WAIT).unwrap().ok);
        }
        f.want("open.md".into(), Why::Open);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("open.md", false));
        let until = Instant::now() + WAIT;
        while started.load(SeqCst) < 4 {
            assert!(Instant::now() < until, "four reads start");
            thread::sleep(Duration::from_millis(1));
        }
        f.settle();
        assert_eq!(started.load(SeqCst), 4, "no read started for the open");
        // One of the four ends: the open is read (and gets stuck in its turn).
        unstick.send(()).unwrap();
        f.want("open.md".into(), Why::Open);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("open.md", false));
        assert_eq!(started.load(SeqCst), 5);
    }

    /// A note listed `downloading` is indexed once it's fetched: search finds its text.
    #[test]
    fn a_fetched_note_is_indexed() {
        let (d, st, cloud) = state(&[]);
        std::fs::write(d.path().join("n.md"), "an okapi in the cloud\n").unwrap();
        cloud.lock().unwrap().insert("n.md".into());
        assert!(watch::apply(&st, &[Change::Rescan]));
        assert!(service::recent_logic(&st, None, 5).unwrap()[0].downloading);
        assert_eq!(found(&st, "okapi"), 0);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let Gated { read, .. } = gated(&st, &cloud, &reads);
        let (f, rx) = fetcher(&st, read, WAIT);
        f.want("n.md".into(), Why::Index);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("n.md", true));
        assert_eq!(found(&st, "okapi"), 1);
        assert!(!service::recent_logic(&st, None, 5).unwrap()[0].downloading);
    }

    /// A path asked for again while it waits is fetched once, first by the most pressing reason it was asked for.
    #[test]
    fn a_path_wanted_twice_is_fetched_once() {
        let (d, st, cloud) = state(&["gate.md", "a.md", "b.md"]);
        set_modified(&d.path().join("a.md"), Duration::from_secs(3600));
        let reads = Arc::new(Mutex::new(Vec::new()));
        let Gated { read, started, open } = gated(&st, &cloud, &reads);
        let (f, rx) = fetcher(&st, read, WAIT);
        f.want("gate.md".into(), Why::Index);
        started.recv_timeout(WAIT).expect("the worker reads the gate");
        f.want("a.md".into(), Why::Index);
        f.want("b.md".into(), Why::Index);
        f.want("a.md".into(), Why::Index);
        f.want("a.md".into(), Why::Open);
        f.want("b.md".into(), Why::Merge);
        open.send(()).unwrap();
        f.settle();
        assert_eq!(*reads.lock().unwrap(), paths(&["gate.md", "a.md", "b.md"]), "a is opened, though b is newer");
        let done: Vec<Fetched> = rx.try_iter().collect();
        assert_eq!(done, [fetched("gate.md", true), fetched("a.md", true), fetched("b.md", true)]);
    }

    /// A fetch that failed isn't asked again by a watcher batch or a merge, only by the next full rescan, or at once by
    /// an open.
    #[test]
    fn a_failed_fetch_waits_for_the_next_rescan_unless_opened() {
        let (_d, st, _cloud) = state(&["a.md"]);
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let (f, rx) = fetcher(
            &st,
            move |_: &Path| {
                t.fetch_add(1, SeqCst);
                Err(io::Error::other("offline"))
            },
            WAIT,
        );
        assert!(st.fetch_jobs.set(f).is_ok());
        let f = st.fetch_jobs.get().unwrap();
        // The full scan lists it `downloading`, and asks for it.
        watch::apply(&st, &[Change::Rescan]);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("a.md", false));
        // A watcher batch that names it (its reconcile reports it too), and asks for it to merge or index, wait.
        watch::apply(&st, &[Change::Upserted("a.md".into())]);
        f.want("a.md".into(), Why::Merge);
        f.want("a.md".into(), Why::Index);
        f.settle();
        assert_eq!(tries.load(SeqCst), 1);
        assert!(rx.try_recv().is_err());
        // The next full rescan asks again.
        watch::apply(&st, &[Change::Rescan]);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("a.md", false));
        assert_eq!(tries.load(SeqCst), 2);
        // An open asks at once.
        f.want("a.md".into(), Why::Open);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), fetched("a.md", false));
        assert_eq!(tries.load(SeqCst), 3);
    }

    /// A note waiting in Recently Deleted (`.notrino/trash/<entry>/<path>`: browse asks for it once it's selected) that
    /// arrives is no note of the folder: nothing is indexed, and the sync worker never hears of it, so none of iCloud's
    /// versions of it is asked for or waits for a choice. `done` still hears of it (browse loads its page again).
    #[test]
    fn a_waiting_note_that_arrives_is_never_synced() {
        use crate::sync::{SyncWorker, TestHooks};
        use notrino_core::deleted::{self, Pictures};
        let d = tempfile::tempdir().unwrap();
        let root = d.path().to_path_buf();
        let mut st = AppState::open(notrino_core::Settings { root: root.clone(), ..Default::default() }).unwrap();
        let hooks = Arc::new(TestHooks::new());
        st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
        let st = Arc::new(st);
        st.history.set_seeded(0);
        assert!(st.sync_jobs.set(SyncWorker::start(&st, |_| {})).is_ok());
        std::fs::write(root.join("n.md"), "---\nid: 01JD5Q2Z3N4X6Y7W8V9T0S1R2Q\n---\nwalrus\n").unwrap();
        let entry = deleted::move_in(&root, &st.hidden, Path::new("n.md"), &Pictures::None, chrono::Utc::now()).unwrap();
        let rel = entry.strip_prefix(&root).unwrap().join("n.md");
        assert!(rel.starts_with(".notrino/trash"));
        let cloud: Cloud = Arc::new(Mutex::new(HashSet::from([rel.clone()])));
        let (held, at) = (cloud.clone(), root.clone());
        st.store.set_stand_in_check(Arc::new(move |abs: &Path| abs.strip_prefix(&at).is_ok_and(|r| held.lock().unwrap().contains(r))));
        let gone = cloud.clone();
        let (f, rx) = fetcher(
            &st,
            move |abs: &Path| {
                gone.lock().unwrap().clear();
                std::fs::read(abs)
            },
            WAIT,
        );
        f.want(rel.clone(), Why::Open);
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), Fetched { rel: rel.clone(), ok: true }, "arrived, and told");
        st.sync_jobs.get().unwrap().settle();
        let asked = hooks.asked.lock().unwrap().clone();
        assert!(!asked.contains(&root.join(&rel)), "iCloud's versions of it are never asked for: {asked:?}");
        assert!(asked.is_empty(), "{asked:?}");
        assert_eq!(st.syncer.choice_count(), 0);
        assert_eq!(found(&st, "walrus"), 0, "never indexed");
    }
}

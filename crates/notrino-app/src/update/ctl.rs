//! `UpdateCtl`: the updater on the UI thread. While the `check_updates` setting is on, it checks the feed about a
//! minute after launch and then whenever a day has passed since the last check (`update::due`, by the wall clock),
//! looking every `TICK`, an update ready or not; "Check for Updates…" checks at any time. A check that finds a newer
//! version downloads it, and the update is then ready for a restart (`restart`): it is handed to the updater, and
//! Nōtrino quits as Quit does. The next launch settles that restart (`record::launch_outcome`): an update that didn't
//! apply shows as Failed, and isn't fetched again by an automatic check that day. The backend's checks and downloads
//! run on a worker thread, and what they give lands back here through the event loop (`UiLoop::post`).
//! Each change of status goes to whoever listens (`on_change`), worded for the About card by `status_line`
//! (`UpdateCtl::line`, which also says why a move to Applications failed) and `status_action`, for the panel's footer
//! once by `take_ready_hint`.

use std::cell::{Cell, RefCell};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use super::mover::{self, Moved, MoveOps};
use super::place::Placement;
use super::{due, record, Backend, Status, FIRST_CHECK_DELAY, TICK};
use crate::appstate::AppState;
use crate::uiloop::{TimerGuard, Ui};

/// The reason a backend call gives when it panicked.
const STOPPED: &str = "the updater stopped unexpectedly";

/// Why Restart did nothing: there was nothing to restart into.
const NOTHING_READY: &str = "no update is ready";

/// What a job on the worker gave.
enum Done {
    /// The newer version on the feed, if any; `by_hand` for Check for Updates, else an automatic check.
    Checked { by_hand: bool, found: Result<Option<String>, String> },
    /// The download of this version.
    Downloaded(String, Result<(), String>),
}

/// The wall clock (`SystemTime::now`, or a test's).
type Clock = Rc<dyn Fn() -> SystemTime>;
type Listener = Rc<dyn Fn(&Status)>;

/// The Failed reason for an update that didn't apply (the old version started again).
fn didnt_apply(version: &str) -> String {
    format!("the update to {version} didn't apply")
}

/// The panel footer's line for a ready update (`UpdateCtl::take_ready_hint`).
pub fn ready_hint(version: &str) -> String {
    format!("{} {version} is ready", crate::DISPLAY_NAME)
}

thread_local! {
    /// The `UpdateCtl`s on this thread (the app's one, on the UI thread), for what the worker gives to land in
    /// (`land_all`).
    static LIVE: RefCell<Vec<Weak<UpdateCtl>>> = const { RefCell::new(Vec::new()) };
}

/// The About card's button for a status (`action`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Check for Updates: `UpdateCtl::check_now`.
    Check,
    /// Move to Applications: `UpdateCtl::move_to_applications`.
    MoveToApplications,
    /// Restart to Update: `UpdateCtl::restart`.
    Restart,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Check => "Check for Updates",
            Action::MoveToApplications => "Move to Applications",
            Action::Restart => "Restart to Update",
        }
    }
}

/// The button the About card shows for `s`, if any: Check for Updates when a check can start, Move to Applications
/// where a move would let updates apply, Restart to Update once an update is ready.
pub fn action(s: &Status) -> Option<Action> {
    match s {
        Status::Idle | Status::UpToDate { .. } | Status::Failed(_) => Some(Action::Check),
        Status::Paused(Placement::DiskImage | Placement::Translocated { .. }) => Some(Action::MoveToApplications),
        Status::Ready(_) => Some(Action::Restart),
        Status::Off | Status::Paused(Placement::ReadOnly | Placement::Writable) | Status::Checking | Status::Downloading(_) => None,
    }
}

/// The About card's button label for `s` (`action`); empty for none.
pub fn status_action(s: &Status) -> &'static str {
    action(s).map_or("", Action::label)
}

/// The About card's status line for `s`; empty in Idle. A check's time is local `HH:MM`, as the panel shows times. A
/// translocated app is named by the folder its original is in ("Downloads"), unless that is an Applications folder
/// (`in_applications`), where it is installed already and only macOS's temporary copy of it runs.
pub fn status_line(s: &Status) -> String {
    let name = crate::DISPLAY_NAME;
    match s {
        Status::Off => "Updates are off in development builds.".into(),
        Status::Paused(Placement::DiskImage) => format!("Updates are paused: {name} is running from the disk image."),
        Status::Paused(Placement::Translocated { original }) if in_applications(original, notrino_core::places::home_dir().as_deref()) => {
            format!("Updates are paused: macOS is running {name} from a temporary copy.")
        }
        Status::Paused(Placement::Translocated { original }) => {
            let folder = original.parent().map(|p| p.file_name().map_or_else(|| p.display().to_string(), |f| f.to_string_lossy().into_owned()));
            format!("Updates are paused: {name} is running from {}.", folder.unwrap_or_default())
        }
        Status::Paused(Placement::ReadOnly) => format!("Updates are paused: {name} can't change its own folder."),
        // Never made: a writable app isn't paused.
        Status::Paused(Placement::Writable) | Status::Idle => String::new(),
        Status::Checking => "Checking for updates…".into(),
        Status::UpToDate { at } => format!("Up to date · checked at {}", chrono::DateTime::<chrono::Local>::from(*at).format("%H:%M")),
        Status::Downloading(v) => format!("Downloading {name} {v}…"),
        Status::Ready(v) => format!("{name} {v} is ready."),
        Status::Failed(why) => format!("Couldn't update: {why}"),
    }
}

/// The About card's line after a move to Applications failed, `why` its short reason (`mover::WHY_COPY` and the rest).
pub fn move_failed_line(why: &str) -> String {
    format!("Couldn't move {}: {why}", crate::DISPLAY_NAME)
}

/// Whether `original` is in `/Applications` or `~/Applications` (`home`'s), or in a folder in either. Compared by path
/// component after `.` and `..` are resolved, ignoring case as APFS does by default. A home folder's name is a macOS
/// short name, ASCII only, so its spelling can differ in case alone.
fn in_applications(original: &Path, home: Option<&Path>) -> bool {
    let normal = |p: &Path| {
        let mut v: Vec<String> = Vec::new();
        for c in p.components() {
            match c {
                Component::Normal(n) => v.push(n.to_string_lossy().to_lowercase()),
                Component::ParentDir => {
                    v.pop();
                }
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
            }
        }
        v
    };
    let o = normal(original);
    let inside = |folder: &Path| {
        let f = normal(folder);
        o.len() > f.len() && o.starts_with(&f)
    };
    inside(Path::new(super::mover::APPLICATIONS)) || home.is_some_and(|h| inside(&h.join("Applications")))
}

/// The updater, on the UI thread; the app host owns it beside `SettingsCtl`. Without a backend (a development build)
/// it is `Off`, and where Nōtrino can't replace itself `Paused`: neither ever asks the feed.
pub struct UpdateCtl {
    me: Weak<UpdateCtl>,
    backend: Option<Arc<dyn Backend>>,
    /// The record's file (`record::path`, beside `settings.toml`).
    record_path: PathBuf,
    status: RefCell<Status>,
    /// The update ready when the check out now started, if one was: that check leaves it ready unless it brings a newer
    /// one.
    ready_before: RefCell<Option<String>>,
    /// The version whose line the panel was given (`take_ready_hint`): once per version.
    hinted: RefCell<Option<String>>,
    /// What Restart runs once the update is handed off, and Move to Applications once the moved copy started: the app's
    /// Quit (`set_quit_hook`).
    quit: RefCell<Rc<dyn Fn()>>,
    /// Restart handed the update off; the quit is on its way.
    handed_off: Cell<bool>,
    /// What Move to Applications moves: the running bundle, through these ops (`set_mover`). None outside a bundle.
    mover: RefCell<Option<(PathBuf, Rc<dyn MoveOps>)>>,
    /// Move to Applications started the moved copy; the quit is on its way.
    moved: Cell<bool>,
    /// Why the last Move to Applications failed: the line says so (`line`) until the status changes or the next move.
    move_failed: RefCell<Option<String>>,
    /// The `check_updates` setting.
    auto: Cell<bool>,
    clock: Clock,
    /// The wall-clock time this launch started (`start`), for `due`. Not an `Instant`: those stand still while the Mac
    /// sleeps, which would make every wake look like a new launch.
    started: Cell<SystemTime>,
    /// When this run last asked the feed, answered or not: a failed check waits for the next due time too.
    asked: Cell<Option<SystemTime>>,
    /// The event loop: the timers below run on it, and what the worker gives lands through it.
    ui: Ui,
    /// The first look, `FIRST_CHECK_DELAY` after `start` ...
    first: RefCell<Option<TimerGuard>>,
    /// ... then one every `TICK`.
    ticker: RefCell<Option<TimerGuard>>,
    listeners: RefCell<Vec<Listener>>,
    /// What the worker gave, waiting to land here.
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    /// The worker running the job that is out, if any.
    worker: RefCell<Option<JoinHandle<()>>>,
}

impl UpdateCtl {
    /// The updater over `backend` (none: a development build) for an app at `placement`, its record at
    /// `record_path`, with the `check_updates` setting `auto`, `current` the running version, on the event loop `ui`.
    /// With a backend, it settles the restart the record hands off to, if any (`settle_launch`). Nothing else runs until
    /// `start`.
    pub fn new(backend: Option<Arc<dyn Backend>>, placement: Placement, record_path: PathBuf, auto: bool, current: &str, ui: Ui) -> Rc<Self> {
        Self::with_clock(backend, placement, record_path, auto, Rc::new(SystemTime::now), current, ui)
    }

    /// `new`, reading the wall clock through `clock`.
    pub(crate) fn with_clock(backend: Option<Arc<dyn Backend>>, placement: Placement, record_path: PathBuf, auto: bool, clock: Clock, current: &str, ui: Ui) -> Rc<Self> {
        let failed = backend.as_ref().and_then(|_| settle_launch(&record_path, current, &local_day(clock())));
        let status = match (&backend, placement, failed) {
            (None, ..) => Status::Off,
            (Some(_), Placement::Writable, None) => Status::Idle,
            (Some(_), Placement::Writable, Some(version)) => Status::Failed(didnt_apply(&version)),
            (Some(_), p, _) => Status::Paused(p),
        };
        let (tx, rx) = mpsc::channel();
        let now = clock();
        let u = Rc::new_cyclic(|me| UpdateCtl {
            me: me.clone(),
            backend,
            record_path,
            status: RefCell::new(status),
            ready_before: RefCell::new(None),
            hinted: RefCell::new(None),
            quit: RefCell::new(Rc::new(|| log::error!("the update was handed off, but nothing quits"))),
            handed_off: Cell::new(false),
            mover: RefCell::new(None),
            moved: Cell::new(false),
            move_failed: RefCell::new(None),
            auto: Cell::new(auto),
            clock,
            started: Cell::new(now),
            asked: Cell::new(None),
            ui,
            first: RefCell::new(None),
            ticker: RefCell::new(None),
            listeners: RefCell::new(Vec::new()),
            tx,
            rx,
            worker: RefCell::new(None),
        });
        LIVE.with(|l| {
            let mut l = l.borrow_mut();
            l.retain(|w| w.strong_count() > 0);
            l.push(Rc::downgrade(&u));
        });
        u
    }

    /// Launch, by the wall clock: the first look for a due check comes `FIRST_CHECK_DELAY` after it, then one every
    /// `TICK`.
    pub fn start(&self) {
        self.started.set((self.clock)());
        let w = self.me.clone();
        self.first.replace(Some(self.ui.timer(false, FIRST_CHECK_DELAY, Box::new(move || with(&w, UpdateCtl::tick)))));
        let w = self.me.clone();
        self.ticker.replace(Some(self.ui.timer(true, TICK, Box::new(move || with(&w, UpdateCtl::tick)))));
    }

    /// The `check_updates` setting changed: checks run on their own only while it is on.
    pub fn set_auto(&self, on: bool) {
        self.auto.set(on);
    }

    /// What Restart runs once the update is handed off, and Move to Applications once the moved copy started: the app's
    /// Quit, through its queue.
    pub fn set_quit_hook(&self, f: impl Fn() + 'static) {
        *self.quit.borrow_mut() = Rc::new(f);
    }

    /// What Move to Applications moves: the running bundle `bundle`, through `ops`.
    pub fn set_mover(&self, bundle: PathBuf, ops: Rc<dyn MoveOps>) {
        *self.mover.borrow_mut() = Some((bundle, ops));
    }

    /// Check for Updates: checks now, setting or not. Nothing while a check or download is out, nor while updates are
    /// off or paused.
    pub fn check_now(&self) {
        match self.status() {
            Status::Off | Status::Paused(_) | Status::Checking | Status::Downloading(_) => {}
            Status::Idle | Status::UpToDate { .. } | Status::Ready(_) | Status::Failed(_) => self.check(true),
        }
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    /// The About card's line now: `status_line`, or, while paused after a move to Applications failed, why it failed
    /// (`move_failed_line`).
    pub fn line(&self) -> String {
        let s = self.status();
        match (&s, self.move_failed.borrow().as_deref()) {
            (Status::Paused(_), Some(why)) => move_failed_line(why),
            _ => status_line(&s),
        }
    }

    /// Runs `f` with each new status.
    pub fn on_change(&self, f: impl Fn(&Status) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(f));
    }

    /// The About card's button: what `action` says the status offers.
    pub fn act(&self) {
        match action(&self.status()) {
            Some(Action::Check) => self.check_now(),
            Some(Action::MoveToApplications) => self.move_to_applications(),
            Some(Action::Restart) => {
                let _ = self.restart(); // a failure shows as Failed
            }
            None => {}
        }
    }

    /// Move to Applications, offered while updates pause on the disk image or translocated (the About card, the
    /// menu-bar menu): copies the app into Applications, clears its quarantine and starts the copy there
    /// (`mover::move_to_applications`, from the bundle `set_mover` gave), then quits as Quit does (`set_quit_hook`), so
    /// that updates can apply. On the UI thread: the replace question is a native alert.
    ///
    /// A move the user cancels, or one that fails, quits nothing, and updates stay paused; a failure is logged, and the
    /// line says why it failed (`line`) until the status changes or the next move, which listeners are told. A press
    /// after a done move does nothing (its quit is on the way), nor does one anywhere else or without a bundle.
    pub fn move_to_applications(&self) {
        if self.moved.get() {
            return;
        }
        let Status::Paused(running @ (Placement::DiskImage | Placement::Translocated { .. })) = self.status() else {
            log::info!("Move to Applications with nothing to move: {:?}", self.status());
            return;
        };
        let Some((bundle, ops)) = self.mover.borrow().clone() else {
            log::warn!("Move to Applications without a bundle to move");
            return;
        };
        let had_note = self.move_failed.take().is_some();
        let moved = guarded(|| mover::move_to_applications(&running, &bundle, &*ops));
        let note = match &moved {
            Ok(Moved::Done(dest)) => {
                log::info!("moved to {}; quitting", dest.display());
                None
            }
            Ok(Moved::Cancelled) => {
                log::info!("Move to Applications cancelled: the app already there stays");
                None
            }
            Err(why) => {
                log::warn!("couldn't move {} to Applications: {why}", crate::DISPLAY_NAME);
                Some(why.clone())
            }
        };
        let line_changed = had_note || note.is_some();
        self.move_failed.replace(note);
        if line_changed {
            self.notify();
        }
        if matches!(moved, Ok(Moved::Done(_))) {
            self.moved.set(true);
            let quit = self.quit.borrow().clone();
            quit();
        }
    }

    /// Restart to Update, offered once an update is ready (the About card, the menu-bar menu, the panel's line):
    /// 1. writes the version to the record (`updating_to`, which the next launch settles: `settle_launch`);
    /// 2. hands the update to the updater (`Backend::hand_off`), which applies it once Nōtrino exits and starts the new
    ///    version with `--relaunched` (`instance::RELAUNCHED_ARG`);
    /// 3. once handed off, quits as Quit does (`set_quit_hook`).
    ///
    /// A hand-off that fails quits nothing: the record forgets the version, and the status is Failed with why; so is a
    /// record that can't be written, before any hand-off (a failed update would go unnoticed). A press after a good
    /// hand-off does nothing (its quit is on the way), and one with no update ready is an error that changes nothing.
    pub fn restart(&self) -> Result<(), String> {
        if self.handed_off.get() {
            return Ok(());
        }
        let (Status::Ready(version), Some(b)) = (self.status(), self.backend.clone()) else {
            log::info!("Restart to Update with no update ready: nothing to do");
            return Err(NOTHING_READY.into());
        };
        let mut rec = record::load(&self.record_path);
        rec.updating_to = Some(version.clone());
        if let Err(e) = record::save(&self.record_path, &rec) {
            log::warn!("couldn't write the update record {}: {e}", self.record_path.display());
            return Err(self.fail(format!("the update record can't be written ({e})")));
        }
        match guarded(|| b.hand_off(&[crate::instance::RELAUNCHED_ARG.to_owned()])) {
            Ok(()) => {
                log::info!("the update to {version} is handed to the updater; quitting");
                self.handed_off.set(true);
                let quit = self.quit.borrow().clone();
                quit();
                Ok(())
            }
            Err(why) => {
                log::warn!("couldn't hand the update to {version} to the updater: {why}");
                rec.updating_to = None;
                self.save_record(&rec);
                Err(self.fail(why))
            }
        }
    }

    /// The panel footer's line for the update ready now (`ready_hint`), for the first show after it is ready: once per
    /// version, `None` after that and while none is ready.
    pub fn take_ready_hint(&self) -> Option<String> {
        let Status::Ready(version) = self.status() else { return None };
        if self.hinted.borrow().as_deref() == Some(version.as_str()) {
            return None;
        }
        let line = ready_hint(&version);
        self.hinted.replace(Some(version));
        Some(line)
    }

    /// A look for a due check (`update::due`, from the record's last check or this run's last ask, whichever is later):
    /// only while the setting is on, and only when a check could start. An update ready for a restart is checked past
    /// too: it stays ready unless a newer one downloads in its place (`landed`).
    fn tick(&self) {
        if !self.auto.get() || !matches!(self.status(), Status::Idle | Status::UpToDate { .. } | Status::Failed(_) | Status::Ready(_)) {
            return;
        }
        let now = (self.clock)();
        let since_launch = now.duration_since(self.started.get()).unwrap_or(Duration::ZERO);
        let last = record::load(&self.record_path).last_check.max(self.asked.get());
        if due(last, now, since_launch) {
            self.check(false);
        }
    }

    /// Asks the feed, on the worker: by hand (Check for Updates) or on its own. An update ready now stays ready through
    /// it unless it brings a newer one (`landed`).
    fn check(&self, by_hand: bool) {
        let ready = match self.status() {
            Status::Ready(v) => Some(v),
            _ => None,
        };
        self.ready_before.replace(ready);
        self.asked.set(Some((self.clock)()));
        self.set(Status::Checking);
        self.on_worker(move |b| Done::Checked { by_hand, found: guarded(|| b.check()) });
    }

    /// Runs `job` with the backend on a worker thread; what it gives lands here through the event loop (`land_all`).
    fn on_worker(&self, job: impl FnOnce(&dyn Backend) -> Done + Send + 'static) {
        let Some(b) = self.backend.clone() else { return };
        let (tx, ui) = (self.tx.clone(), self.ui.clone());
        let spawned = std::thread::Builder::new().name("notrino-update".into()).spawn(move || {
            let _ = tx.send(job(&*b));
            ui.post(Box::new(land_all));
        });
        match spawned {
            Ok(h) => *self.worker.borrow_mut() = Some(h),
            Err(e) => {
                log::warn!("couldn't start the update worker: {e}");
                self.set(Status::Failed(e.to_string()));
            }
        }
    }

    /// Takes what the worker gave.
    fn land(&self) {
        while let Ok(d) = self.rx.try_recv() {
            self.worker.borrow_mut().take();
            self.landed(d);
        }
    }

    /// A check that answered is recorded (`last_check`); a newer version is downloaded, and once it is, it is ready
    /// and an earlier failure is forgotten. A failure says why. An automatic check doesn't fetch the version whose update
    /// failed to apply today: that stays Failed (or the update ready before stays ready) until the next day's check. An
    /// update ready when the check started stays ready through it, failed or not, unless a newer one downloads in its
    /// place.
    fn landed(&self, d: Done) {
        let ready = self.ready_before.borrow().clone();
        match d {
            Done::Checked { by_hand, found: Ok(found) } => {
                let now = (self.clock)();
                let rec = record::Record { last_check: Some(now), ..record::load(&self.record_path) };
                self.save_record(&rec);
                match found {
                    Some(v) if ready.as_deref() != Some(v.as_str()) => {
                        if !by_hand && self.failed_today(&rec, &v) {
                            log::info!("the update to {v} failed to apply today; it is fetched again tomorrow");
                            return self.set(ready.map_or_else(|| Status::Failed(didnt_apply(&v)), Status::Ready));
                        }
                        self.set(Status::Downloading(v.clone()));
                        self.on_worker(move |b| {
                            let r = guarded(|| b.download());
                            Done::Downloaded(v, r)
                        });
                    }
                    _ => self.set(ready.map_or(Status::UpToDate { at: now }, Status::Ready)),
                }
            }
            Done::Downloaded(v, Ok(())) => {
                let mut rec = record::load(&self.record_path);
                if rec.failed.take().is_some() {
                    self.save_record(&rec);
                }
                self.set(Status::Ready(v));
            }
            Done::Checked { found: Err(why), .. } | Done::Downloaded(_, Err(why)) => {
                log::warn!("update failed: {why}");
                self.set(ready.map_or(Status::Failed(why), Status::Ready));
            }
        }
    }

    /// `rec` keeps a failure to apply `version` today (`launch_outcome` dates it).
    fn failed_today(&self, rec: &record::Record, version: &str) -> bool {
        rec.failed.as_ref().is_some_and(|f| f.version == version && f.day == local_day((self.clock)()))
    }

    /// Shows `why` as Failed, and gives it back.
    fn fail(&self, why: String) -> String {
        self.set(Status::Failed(why.clone()));
        why
    }

    /// Writes `rec`; a failure is logged.
    fn save_record(&self, rec: &record::Record) {
        if let Err(e) = record::save(&self.record_path, rec) {
            log::warn!("couldn't write the update record {}: {e}", self.record_path.display());
        }
    }

    /// Shows `s`, telling each listener, when it is new; a move's failure is no longer the line.
    fn set(&self, s: Status) {
        if *self.status.borrow() == s {
            return;
        }
        self.status.replace(s);
        self.move_failed.replace(None);
        self.notify();
    }

    /// Tells each listener the status, after it or the line (`line`) changed.
    fn notify(&self) {
        let s = self.status();
        let listeners = self.listeners.borrow().clone();
        for f in listeners {
            f(&s);
        }
    }

    /// The setting as this updater has it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn auto(&self) -> bool {
        self.auto.get()
    }

    /// Waits for the job out on the worker, and the ones what it gave starts, landing each as the event loop would.
    #[cfg(any(test, feature = "test-support"))]
    pub fn settle(&self) {
        loop {
            let Some(h) = self.worker.borrow_mut().take() else { break };
            h.join().expect("the update worker ends");
            self.land();
        }
    }
}

/// Settles, at launch, the restart the record at `path` handed off to (`record::launch_outcome`, `current` the running
/// version, `today` the local date), writing what it changed: the version whose update didn't apply, if one didn't.
fn settle_launch(path: &std::path::Path, current: &str, today: &str) -> Option<String> {
    let before = record::load(path);
    let (after, outcome) = record::launch_outcome(&before, current, today);
    if after != before {
        if let Err(e) = record::save(path, &after) {
            log::warn!("couldn't write the update record {}: {e}", path.display());
        }
    }
    match outcome? {
        record::Outcome::Updated(v) => {
            log::info!("updated to {v}");
            None
        }
        record::Outcome::Failed(v) => {
            log::warn!("the update to {v} didn't apply: {current} started again");
            Some(v)
        }
    }
}

/// The local date at `t`, `YYYY-MM-DD`, as the record keeps a failure's day.
fn local_day(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string()
}

/// Lands what the worker gave in each `UpdateCtl` on this thread (the event loop's).
fn land_all() {
    let live: Vec<_> = LIVE.with(|l| l.borrow().clone());
    for u in live.iter().filter_map(Weak::upgrade) {
        u.land();
    }
}

/// `f`'s result; a panic in it is an error.
fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(STOPPED.into()))
}

/// Runs `f` on the ctl behind `w`, if it is still alive.
fn with(w: &Weak<UpdateCtl>, f: impl FnOnce(&UpdateCtl)) {
    if let Some(u) = w.upgrade() {
        f(&u);
    }
}

/// This run's updater: Velopack's (none in a development build), for the bundle where it runs (outside a bundle,
/// where it is), its record beside `settings.toml`, checking on its own as the setting says, `version` the running
/// version. Its Restart quits through `quit` once the update is handed off, and its Move to Applications (macOS, from a
/// bundle) once the moved copy started (`pump`: the drafts and everything else stored, as on any quit).
pub fn for_app(st: &AppState, version: &str, ui: Ui, quit: impl Fn() + 'static) -> Rc<UpdateCtl> {
    use super::mover::MacOps;
    use super::place::{classify, MacProbe};
    let bundle = crate::platform::app_paths().bundle.clone();
    let placement = bundle.as_deref().map_or(Placement::Writable, |b| classify(b, &MacProbe));
    let u = UpdateCtl::new(super::velo::velopack_backend(), placement, record::path(), st.settings.get().check_updates, version, ui);
    u.set_quit_hook(quit);
    #[cfg(target_os = "macos")]
    if let Some(b) = bundle {
        u.set_mover(b, Rc::new(MacOps));
    }
    u
}

#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::super::Backend;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::thread::{self, ThreadId};

    /// What the fake's `hand_off` does with its args.
    type HandOff = Box<dyn FnMut(&[String]) -> Result<(), String> + Send>;

    /// A `Backend` with scripted answers: each `check` gives the next of `checks` (none left: nothing newer), each
    /// `download` the next of `downloads` (none left: done), and `hand_off` what `on_hand_off` says (by default it hands
    /// off). It logs each call with the thread it ran on.
    pub struct FakeBackend {
        checks: Mutex<VecDeque<Result<Option<String>, String>>>,
        downloads: Mutex<VecDeque<Result<(), String>>>,
        hand_off: Mutex<HandOff>,
        log: Mutex<Vec<(&'static str, ThreadId)>>,
    }

    impl FakeBackend {
        pub fn new(checks: Vec<Result<Option<String>, String>>) -> Arc<FakeBackend> {
            FakeBackend::scripted(checks, Vec::new())
        }

        pub(crate) fn scripted(checks: Vec<Result<Option<String>, String>>, downloads: Vec<Result<(), String>>) -> Arc<FakeBackend> {
            Arc::new(FakeBackend {
                checks: Mutex::new(checks.into()),
                downloads: Mutex::new(downloads.into()),
                hand_off: Mutex::new(Box::new(|_| Ok(()))),
                log: Mutex::new(Vec::new()),
            })
        }

        /// What `hand_off` does from now on, given its args.
        pub fn on_hand_off(&self, f: impl FnMut(&[String]) -> Result<(), String> + Send + 'static) {
            *self.hand_off.lock().unwrap() = Box::new(f);
        }

        /// The calls so far, by name. A check and a download each ran on a worker, never on this thread (the UI
        /// thread); a hand-off, which only starts the updater, ran on it (Restart quits right after).
        pub fn calls(&self) -> Vec<&'static str> {
            let ui = thread::current().id();
            let log = self.log.lock().unwrap();
            for (name, on) in log.iter() {
                assert_eq!(*on == ui, *name == "hand_off", "{name} ran on the wrong thread");
            }
            log.iter().map(|(name, _)| *name).collect()
        }

        fn called(&self, name: &'static str) {
            self.log.lock().unwrap().push((name, thread::current().id()));
        }
    }

    impl Backend for FakeBackend {
        fn check(&self) -> Result<Option<String>, String> {
            self.called("check");
            self.checks.lock().unwrap().pop_front().unwrap_or(Ok(None))
        }

        fn download(&self) -> Result<(), String> {
            self.called("download");
            self.downloads.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }

        fn hand_off(&self, args: &[String]) -> Result<(), String> {
            self.called("hand_off");
            (self.hand_off.lock().unwrap())(args)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::FakeBackend;
    use super::*;
    use crate::uiloop::ManualLoop;
    use std::time::UNIX_EPOCH;
    use tempfile::TempDir;

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(60 * 60);

    /// The wall clock at launch.
    fn launch() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    /// The running version the rigs launch as, unless they say otherwise.
    const CURRENT: &str = "0.1.0";

    struct Rig {
        _d: TempDir,
        /// The record's file.
        path: PathBuf,
        fake: Arc<FakeBackend>,
        /// The wall clock the ctl reads.
        clock: Rc<Cell<SystemTime>>,
        /// The event loop the ctl runs on.
        l: Arc<ManualLoop>,
        u: Rc<UpdateCtl>,
        /// Each status `on_change` reported, in order.
        seen: Rc<RefCell<Vec<Status>>>,
        /// How many times Restart quit.
        quits: Rc<Cell<u32>>,
    }

    /// A started `UpdateCtl` over `fake` (none: a development build) at `placement`, `auto` as the setting has it,
    /// running `current`, with its record in a temp dir holding `seed` and its wall clock at `launch()`. Its Restart's
    /// quit is counted.
    fn rig_full(fake: Option<Arc<FakeBackend>>, placement: Placement, auto: bool, current: &str, seed: &record::Record) -> Rig {
        let l = ManualLoop::new();
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(record::FILE);
        if *seed != record::Record::default() {
            record::save(&path, seed).unwrap();
        }
        let clock = Rc::new(Cell::new(launch()));
        let c = clock.clone();
        let backend = fake.clone().map(|f| f as Arc<dyn Backend>);
        let u = UpdateCtl::with_clock(backend, placement, path.clone(), auto, Rc::new(move || c.get()), current, l.ui());
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        u.on_change(move |st| s.borrow_mut().push(st.clone()));
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        u.set_quit_hook(move || q.set(q.get() + 1));
        u.start();
        Rig { _d: d, path, fake: fake.unwrap_or_else(|| FakeBackend::new(Vec::new())), clock, l, u, seen, quits }
    }

    /// `rig_full` running `CURRENT`, with no record.
    fn rig_with(fake: Option<Arc<FakeBackend>>, placement: Placement, auto: bool) -> Rig {
        rig_full(fake, placement, auto, CURRENT, &record::Record::default())
    }

    /// Updates on, where Nōtrino can replace itself, over a feed that answers `checks`.
    fn rig(checks: Vec<Result<Option<String>, String>>) -> Rig {
        rig_with(Some(FakeBackend::new(checks)), Placement::Writable, true)
    }

    /// `rig`, launching after a restart that handed off to 0.1.1 while running `current`.
    fn rig_after_restart(checks: Vec<Result<Option<String>, String>>, current: &str) -> Rig {
        let seed = record::Record { updating_to: Some("0.1.1".into()), ..Default::default() };
        rig_full(Some(FakeBackend::new(checks)), Placement::Writable, true, current, &seed)
    }

    fn ready(v: &str) -> Status {
        Status::Ready(v.into())
    }

    impl Rig {
        /// Lets `d` pass on the wall clock and on the loop's (its timers fire), then lands what the worker gives.
        fn wait(&self, d: Duration) {
            self.clock.set(self.clock.get() + d);
            // What the worker gives lands through `advance` (the `land_all` it posted, when it was done in time) or
            // through `settle`; either way, the same in the end.
            self.l.advance(d);
            self.u.settle();
        }

        /// `n` hours, a tick at the end of each.
        fn hours(&self, n: u32) {
            for _ in 0..n {
                self.wait(HOUR);
            }
        }

        fn now(&self) -> SystemTime {
            self.clock.get()
        }

        fn record(&self) -> record::Record {
            record::load(&self.path)
        }

        fn seen(&self) -> Vec<Status> {
            self.seen.borrow().clone()
        }

        fn quits(&self) -> u32 {
            self.quits.get()
        }

        /// Check for Updates, landed.
        fn check_now(&self) {
            self.u.check_now();
            self.u.settle();
        }
    }

    /// Nothing is asked in the first minute after launch; at a minute, the first check.
    #[test]
    fn no_check_before_a_minute() {
        let r = rig(vec![]);
        r.wait(Duration::from_secs(59));
        assert!(r.fake.calls().is_empty());
        assert_eq!(r.u.status(), Status::Idle);
        assert!(r.seen().is_empty());
        r.wait(Duration::from_secs(1));
        assert_eq!(r.fake.calls(), ["check"]);
    }

    /// An automatic check that finds a newer version downloads it, and then it is ready. The record keeps when the feed
    /// answered. Nothing more is asked until a day has passed.
    #[test]
    fn auto_check_downloads_and_ends_ready() {
        let r = rig(vec![Ok(Some("0.1.1".into()))]);
        r.wait(MINUTE);
        assert_eq!(r.seen(), [Status::Checking, Status::Downloading("0.1.1".into()), Status::Ready("0.1.1".into())]);
        assert_eq!(r.fake.calls(), ["check", "download"]);
        assert_eq!(r.record().last_check, Some(r.now()));
        r.wait(HOUR - MINUTE);
        r.hours(23);
        assert_eq!(r.fake.calls(), ["check", "download"]);
        assert_eq!(r.u.status(), Status::Ready("0.1.1".into()));
    }

    /// Automatic checks go on while an update is ready: a day later, one that finds a newer version downloads it, and
    /// it is ready in place of the first; one that finds nothing newer leaves it ready.
    #[test]
    fn auto_checks_go_on_while_ready() {
        let r = rig(vec![Ok(Some("0.1.1".into())), Ok(Some("0.1.2".into()))]);
        r.wait(MINUTE);
        assert_eq!(r.u.status(), ready("0.1.1"));
        r.wait(HOUR - MINUTE);
        r.hours(23);
        r.seen.borrow_mut().clear();
        r.hours(1);
        assert_eq!(r.fake.calls(), ["check", "download", "check", "download"]);
        assert_eq!(r.seen(), [Status::Checking, Status::Downloading("0.1.2".into()), ready("0.1.2")]);
        r.seen.borrow_mut().clear();
        r.hours(24);
        assert_eq!(r.fake.calls(), ["check", "download", "check", "download", "check"]);
        assert_eq!(r.seen(), [Status::Checking, ready("0.1.2")], "nothing newer");
    }

    /// An automatic check while an update is ready keeps it when the newer version it finds failed to apply today.
    #[test]
    fn an_auto_check_while_ready_skips_a_version_that_failed_today() {
        let r = rig(vec![Ok(Some("0.1.1".into())), Ok(Some("0.1.2".into()))]);
        r.wait(MINUTE);
        assert_eq!(r.u.status(), ready("0.1.1"));
        r.wait(HOUR - MINUTE);
        r.hours(23);
        let day = local_day(r.now() + HOUR);
        let failed = record::Failed { version: "0.1.2".into(), day };
        record::save(&r.path, &record::Record { failed: Some(failed), ..r.record() }).unwrap();
        r.hours(1);
        assert_eq!(r.fake.calls(), ["check", "download", "check"], "not fetched again today");
        assert_eq!(r.u.status(), ready("0.1.1"));
    }

    #[test]
    fn up_to_date_when_nothing_newer() {
        let r = rig(vec![Ok(None)]);
        r.wait(MINUTE);
        let at = r.now();
        assert_eq!(r.seen(), [Status::Checking, Status::UpToDate { at }]);
        assert_eq!(r.record().last_check, Some(at));
        assert_eq!(r.fake.calls(), ["check"]);
    }

    /// A download that fails says why; the check before it answered, so it counts.
    #[test]
    fn a_failed_download_shows_why() {
        let r = rig_with(Some(FakeBackend::scripted(vec![Ok(Some("0.1.1".into()))], vec![Err("disk full".into())])), Placement::Writable, true);
        r.wait(MINUTE);
        assert_eq!(r.seen(), [Status::Checking, Status::Downloading("0.1.1".into()), Status::Failed("disk full".into())]);
        assert_eq!(r.record().last_check, Some(r.now()));
    }

    /// With the setting off, days pass without a check; Check for Updates still checks. Turned on, the next check is a
    /// day after that one.
    #[test]
    fn auto_off_never_checks_but_check_now_does() {
        let r = rig_with(Some(FakeBackend::new(vec![Ok(None), Ok(None)])), Placement::Writable, false);
        r.wait(MINUTE);
        r.wait(HOUR - MINUTE);
        r.hours(48);
        assert!(r.fake.calls().is_empty());
        r.u.check_now();
        assert_eq!(r.u.status(), Status::Checking);
        r.u.settle();
        assert_eq!(r.u.status(), Status::UpToDate { at: r.now() });
        assert_eq!(r.fake.calls(), ["check"]);
        r.u.set_auto(true);
        r.hours(23);
        assert_eq!(r.fake.calls(), ["check"], "a day after the last check");
        r.hours(1);
        assert_eq!(r.fake.calls(), ["check", "check"]);
    }

    /// Check for Updates while a check is out does nothing.
    #[test]
    fn check_now_while_checking_does_nothing() {
        let r = rig(vec![Ok(None)]);
        r.u.check_now();
        r.u.check_now();
        r.u.settle();
        assert_eq!(r.fake.calls(), ["check"]);
        assert_eq!(r.seen(), [Status::Checking, Status::UpToDate { at: r.now() }]);
    }

    /// A check that fails (offline) says why, and the next is a day after it, not at the next tick.
    #[test]
    fn a_failed_check_waits_for_the_next_due_time() {
        let r = rig(vec![Err("offline".into())]);
        r.wait(MINUTE);
        assert_eq!(r.seen(), [Status::Checking, Status::Failed("offline".into())]);
        assert_eq!(r.record().last_check, None, "only an answer counts as a check");
        r.wait(HOUR - MINUTE);
        r.hours(23);
        assert_eq!(r.fake.calls(), ["check"], "no second call within the day");
        assert_eq!(r.u.status(), Status::Failed("offline".into()));
        r.hours(1);
        assert_eq!(r.fake.calls(), ["check", "check"]);
        assert_eq!(r.u.status(), Status::UpToDate { at: r.now() });
    }

    /// Launch is wall-clock time: a Mac asleep for hours after this launch's check doesn't take it for an earlier
    /// launch's on wake (Slint's timers, like `Instant`, stand still in sleep).
    #[test]
    fn sleep_counts_toward_the_time_since_launch() {
        let r = rig(vec![Ok(None), Ok(None)]);
        r.wait(MINUTE);
        assert_eq!(r.fake.calls(), ["check"]);
        r.clock.set(r.now() + 5 * HOUR);
        r.wait(HOUR - MINUTE);
        assert_eq!(r.fake.calls(), ["check"], "this launch's check stands");
    }

    /// A development build: updates are off, and nothing is asked or recorded, Check for Updates neither.
    #[test]
    fn off_without_a_backend() {
        let r = rig_with(None, Placement::Writable, true);
        assert_eq!(r.u.status(), Status::Off);
        r.wait(MINUTE);
        r.hours(48);
        r.u.check_now();
        r.u.settle();
        assert_eq!(r.u.status(), Status::Off);
        assert!(r.seen().is_empty());
        assert!(!r.path.exists(), "nothing recorded");
    }

    /// Where Nōtrino can't replace itself, updates pause: the feed is never asked, Check for Updates neither.
    #[test]
    fn paused_when_not_writable() {
        for p in [Placement::DiskImage, Placement::ReadOnly, Placement::Translocated { original: "/Users/x/Downloads/Nōtrino.app".into() }] {
            let r = rig_with(Some(FakeBackend::new(vec![Ok(Some("0.1.1".into()))])), p.clone(), true);
            assert_eq!(r.u.status(), Status::Paused(p.clone()));
            r.wait(MINUTE);
            r.hours(48);
            r.u.check_now();
            r.u.settle();
            assert!(r.fake.calls().is_empty(), "{p:?}");
            assert_eq!(r.u.status(), Status::Paused(p.clone()));
            assert!(r.seen().is_empty(), "{p:?}");
        }
    }

    /// The About card's line and button for each status.
    #[test]
    fn status_copy() {
        use chrono::TimeZone;
        let at = SystemTime::from(chrono::Local.with_ymd_and_hms(2026, 12, 12, 9, 5, 0).unwrap());
        let downloads: PathBuf = "/Users/x/Downloads/Nōtrino.app".into();
        let rows = [
            (Status::Off, "Updates are off in development builds.", ""),
            (Status::Paused(Placement::DiskImage), "Updates are paused: Nōtrino is running from the disk image.", "Move to Applications"),
            (Status::Paused(Placement::Translocated { original: downloads }), "Updates are paused: Nōtrino is running from Downloads.", "Move to Applications"),
            (
                Status::Paused(Placement::Translocated { original: "/Applications/Nōtrino.app".into() }),
                "Updates are paused: macOS is running Nōtrino from a temporary copy.",
                "Move to Applications",
            ),
            (Status::Paused(Placement::ReadOnly), "Updates are paused: Nōtrino can't change its own folder.", ""),
            (Status::Idle, "", "Check for Updates"),
            (Status::Checking, "Checking for updates…", ""),
            (Status::UpToDate { at }, "Up to date · checked at 09:05", "Check for Updates"),
            (Status::Downloading("0.1.1".into()), "Downloading Nōtrino 0.1.1…", ""),
            (Status::Ready("0.1.1".into()), "Nōtrino 0.1.1 is ready.", "Restart to Update"),
            (Status::Failed("offline".into()), "Couldn't update: offline", "Check for Updates"),
        ];
        for (s, line, action) in rows {
            assert_eq!((status_line(&s).as_str(), status_action(&s)), (line, action), "{s:?}");
        }
    }

    /// An original in `/Applications` or `~/Applications`, or a folder in either, is in Applications, however its path
    /// is spelled (case, `.`, `..`, a trailing `/`); a folder that only starts with the name isn't, nor is anything else.
    #[test]
    fn in_applications_by_path() {
        let home = Some(Path::new("/Users/someone"));
        for p in [
            "/Applications/Nōtrino.app",
            "/applications/Nōtrino.app/",
            "/Applications/Utilities/Nōtrino.app",
            "/Users/someone/Applications/Nōtrino.app",
            "/Users/Someone/./applications/Nōtrino.app",
            "/Users/someone/Downloads/../Applications/Nōtrino.app",
        ] {
            assert!(in_applications(Path::new(p), home), "{p}");
        }
        for p in [
            "/Users/someone/Downloads/Nōtrino.app",
            "/Applications Old/Nōtrino.app",
            "/ApplicationsOld/Nōtrino.app",
            "/Applications",
            "/Users/other/Applications/Nōtrino.app",
            "/Applications/../Users/someone/Downloads/Nōtrino.app",
        ] {
            assert!(!in_applications(Path::new(p), home), "{p}");
        }
        assert!(in_applications(Path::new("/Applications/Nōtrino.app"), None));
        assert!(!in_applications(Path::new("/Users/someone/Applications/Nōtrino.app"), None), "no home: only /Applications");
    }

    /// The card's button does what it says: Check for Updates checks.
    #[test]
    fn the_action_in_idle_checks() {
        let r = rig(vec![Ok(None)]);
        assert_eq!(action(&r.u.status()), Some(Action::Check));
        r.u.act();
        assert_eq!(r.u.status(), Status::Checking);
        r.u.settle();
        assert_eq!(r.fake.calls(), ["check"]);
    }

    /// Once an update is ready, the card's button restarts into it.
    #[test]
    fn the_action_in_ready_restarts() {
        let r = rig(vec![Ok(Some("0.1.1".into()))]);
        r.check_now();
        assert_eq!(action(&r.u.status()), Some(Action::Restart));
        r.u.act();
        assert_eq!(r.fake.calls(), ["check", "download", "hand_off"]);
        assert_eq!(r.quits(), 1);
    }

    /// While updates pause on the disk image or translocated, the card's button moves the app to Applications
    /// (`mover::move_to_applications`, from the running bundle) and, once the moved copy started, quits, once: a second
    /// press moves nothing again. A move the user cancels, or one that fails, quits nothing and leaves updates paused.
    /// Elsewhere, or with nothing to move it, the move does nothing.
    // macOS only: it moves the app with the mover's fakes, a macOS file system (`/Applications/…`).
    #[cfg(target_os = "macos")]
    #[test]
    fn the_action_when_paused_moves_to_applications() {
        use super::super::mover::fakes::{FakeOps, DOWNLOADS, IN_APPLICATIONS, ON_DMG, TRANSLOCATED};
        let rig_at = |p: Placement, bundle: &str| {
            let r = rig_with(Some(FakeBackend::new(vec![Ok(Some("0.1.1".into()))])), p, true);
            let ops = Rc::new(FakeOps::new());
            r.u.set_mover(bundle.into(), ops.clone());
            (r, ops)
        };
        let copies = |ops: &FakeOps| ops.log().iter().filter(|l| l.starts_with("copy ")).count();

        let (r, ops) = rig_at(Placement::DiskImage, ON_DMG);
        assert_eq!(action(&r.u.status()), Some(Action::MoveToApplications));
        r.u.act();
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("disk image"));
        assert_eq!(ops.log().last(), Some(&format!("relaunch {IN_APPLICATIONS}")));
        assert_eq!(r.quits(), 1);
        r.u.act();
        assert_eq!((copies(&ops), r.quits()), (1, 1), "a second press");
        assert!(r.fake.calls().is_empty(), "the feed is never asked");

        let (r, ops) = rig_at(Placement::Translocated { original: DOWNLOADS.into() }, TRANSLOCATED);
        r.u.act();
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("downloaded"));
        assert_eq!(r.quits(), 1);

        let (r, ops) = rig_at(Placement::DiskImage, ON_DMG);
        ops.put(IN_APPLICATIONS, "old");
        r.u.act();
        assert_eq!(ops.log(), [format!("confirm_replace {IN_APPLICATIONS}")], "cancelled");
        assert_eq!(r.quits(), 0);
        assert_eq!(r.u.status(), Status::Paused(Placement::DiskImage));

        let (r, ops) = rig_at(Placement::DiskImage, ON_DMG);
        ops.fail_on("copy");
        r.u.act();
        assert_eq!(copies(&ops), 1);
        assert_eq!(r.quits(), 0, "failed");
        assert_eq!(r.u.status(), Status::Paused(Placement::DiskImage));
        r.u.act();
        assert_eq!(copies(&ops), 2, "a failed move can be tried again");

        for p in [Placement::ReadOnly, Placement::Writable] {
            let (r, ops) = rig_at(p.clone(), ON_DMG);
            r.u.move_to_applications();
            assert!(ops.log().is_empty(), "{p:?}");
            assert_eq!(r.quits(), 0, "{p:?}");
        }
        let r = rig_with(Some(FakeBackend::new(vec![])), Placement::DiskImage, true);
        r.u.act();
        assert_eq!(r.quits(), 0, "nothing to move it with");
    }

    /// A move that fails says why in the card's line, `Couldn't move Nōtrino: <why>`, while updates stay paused and the
    /// button still offers the move; listeners are told. The next move clears it, whether it moves or is cancelled, and
    /// so does any change of status.
    // macOS only: it moves the app with the mover's fakes, a macOS file system (`/Applications/…`).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_move_says_why_until_the_next_move_or_a_change() {
        use super::super::mover::fakes::{FakeOps, IN_APPLICATIONS, ON_DMG};
        let paused = "Updates are paused: Nōtrino is running from the disk image.";
        let failing = || {
            let r = rig_with(Some(FakeBackend::new(vec![])), Placement::DiskImage, true);
            let ops = Rc::new(FakeOps::new());
            ops.fail_on("copy");
            r.u.set_mover(ON_DMG.into(), ops.clone());
            assert_eq!(r.u.line(), paused);
            r.u.act();
            assert_eq!(r.u.line(), "Couldn't move Nōtrino: copying it failed");
            assert_eq!(status_action(&r.u.status()), "Move to Applications");
            assert_eq!(r.u.status(), Status::Paused(Placement::DiskImage));
            assert_eq!(r.seen(), [Status::Paused(Placement::DiskImage)], "told, for the line");
            assert_eq!(r.quits(), 0);
            ops.succeed();
            (r, ops)
        };

        let (r, ops) = failing();
        r.u.act();
        assert_eq!(ops.app(IN_APPLICATIONS).as_deref(), Some("disk image"));
        assert_eq!(r.u.line(), paused, "moved");
        assert_eq!(r.seen().len(), 2);
        assert_eq!(r.quits(), 1);

        let (r, ops) = failing();
        ops.put(IN_APPLICATIONS, "old");
        r.u.act();
        assert_eq!(ops.log().last(), Some(&format!("confirm_replace {IN_APPLICATIONS}")));
        assert_eq!(r.u.line(), paused, "cancelled");
        assert_eq!(r.seen().len(), 2);

        // Nothing changes a paused status today; any change would end the line all the same.
        let (r, _ops) = failing();
        r.u.set(Status::Checking);
        assert_eq!(r.u.line(), "Checking for updates…");
        r.u.set(Status::Paused(Placement::DiskImage));
        assert_eq!(r.u.line(), paused);
    }

    /// Restart writes the version it hands off to into the record before the hand-off (`updating_to`, which the next
    /// launch settles), hands off with `--relaunched`, then quits, once: a second press hands nothing off again, its quit
    /// being on the way. A hand-off that fails quits nothing: the record forgets the version and the status says why.
    /// With no update ready, nothing happens.
    #[test]
    fn restart_quits_only_after_a_good_hand_off() {
        let r = rig(vec![Ok(Some("0.1.1".into()))]);
        assert_eq!(r.u.restart(), Err("no update is ready".into()));
        assert!(r.fake.calls().is_empty());
        r.check_now();
        assert_eq!(r.u.status(), ready("0.1.1"));
        let handed = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (h, p) = (handed.clone(), r.path.clone());
        r.fake.on_hand_off(move |args| {
            h.lock().unwrap().push((args.to_vec(), record::load(&p).updating_to));
            Ok(())
        });
        assert_eq!(r.u.restart(), Ok(()));
        assert_eq!(*handed.lock().unwrap(), [(vec!["--relaunched".to_owned()], Some("0.1.1".to_owned()))], "written before the hand-off");
        assert_eq!(crate::instance::RELAUNCHED_ARG, "--relaunched");
        assert_eq!(r.quits(), 1);
        assert_eq!(r.record().updating_to.as_deref(), Some("0.1.1"), "for the next launch to settle");
        assert_eq!(r.u.restart(), Ok(()), "a second press");
        assert_eq!((handed.lock().unwrap().len(), r.quits()), (1, 1));

        let r = rig(vec![Ok(Some("0.1.1".into()))]);
        r.check_now();
        r.fake.on_hand_off(|_| Err("x".into()));
        assert_eq!(r.u.restart(), Err("x".into()));
        assert_eq!(r.quits(), 0, "nothing quits");
        assert_eq!(r.u.status(), Status::Failed("x".into()));
        assert_eq!(r.record().updating_to, None);
        assert_eq!(r.fake.calls(), ["check", "download", "hand_off"]);
    }

    /// Restart can't write the record (its folder is a file): it hands nothing off and quits nothing, since a failed
    /// update would then go unnoticed; the status says why.
    #[test]
    fn restart_without_a_record_hands_nothing_off() {
        let l = ManualLoop::new();
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("folder"), "").unwrap();
        let fake = FakeBackend::new(vec![Ok(Some("0.1.1".into()))]);
        let u = UpdateCtl::with_clock(Some(fake.clone()), Placement::Writable, d.path().join("folder").join(record::FILE), true, Rc::new(launch), CURRENT, l.ui());
        let quits = Rc::new(Cell::new(0));
        let q = quits.clone();
        u.set_quit_hook(move || q.set(q.get() + 1));
        u.check_now();
        u.settle();
        assert_eq!(u.status(), ready("0.1.1"));
        let why = u.restart().unwrap_err();
        assert!(why.starts_with("the update record can't be written ("), "{why}");
        assert_eq!(u.status(), Status::Failed(why));
        assert_eq!(fake.calls(), ["check", "download"], "no hand-off");
        assert_eq!(quits.get(), 0, "nothing quits");
    }

    /// A launch after a restart settles it (`record::launch_outcome`, with today's local date): the old version running
    /// means the update didn't apply, which the card shows from the start and the record keeps with today's date. The
    /// new version running is quiet, and so is a development build, which leaves the record alone.
    #[test]
    fn launch_shows_a_failed_update() {
        let r = rig_after_restart(vec![], "0.1.0");
        assert_eq!(r.u.status(), Status::Failed("the update to 0.1.1 didn't apply".into()));
        assert_eq!(status_line(&r.u.status()), "Couldn't update: the update to 0.1.1 didn't apply");
        let failed = record::Failed { version: "0.1.1".into(), day: local_day(launch()) };
        assert_eq!(r.record(), record::Record { failed: Some(failed), ..Default::default() });
        assert!(r.seen().is_empty(), "the status it starts with");

        let r = rig_after_restart(vec![], "0.1.1");
        assert_eq!(r.u.status(), Status::Idle);
        assert_eq!(r.record(), record::Record::default(), "it applied");

        let seed = record::Record { updating_to: Some("0.1.1".into()), ..Default::default() };
        let r = rig_full(None, Placement::Writable, true, "0.1.0", &seed);
        assert_eq!(r.u.status(), Status::Off);
        assert_eq!(r.record(), seed, "a development build leaves it");
    }

    /// The version whose update failed to apply today isn't fetched again by an automatic check: it stays Failed until
    /// the next day's check, which downloads it, and a good download forgets the failure. A newer version is fetched
    /// at once, and Check for Updates fetches the failed one at any time.
    #[test]
    fn a_failed_version_is_not_fetched_again_today() {
        let failed = Status::Failed("the update to 0.1.1 didn't apply".into());
        let r = rig_after_restart(vec![Ok(Some("0.1.1".into())), Ok(Some("0.1.1".into()))], "0.1.0");
        r.wait(MINUTE);
        assert_eq!(r.fake.calls(), ["check"]);
        assert_eq!(r.seen(), [Status::Checking, failed.clone()]);
        assert_eq!(r.record().last_check, Some(r.now()), "the check counts");
        r.wait(HOUR - MINUTE);
        r.hours(23);
        assert_eq!(r.fake.calls(), ["check"]);
        assert_eq!(r.u.status(), failed);
        r.hours(1);
        assert_ne!(local_day(r.now()), local_day(launch()), "the next day");
        assert_eq!(r.fake.calls(), ["check", "check", "download"]);
        assert_eq!(r.u.status(), ready("0.1.1"));
        assert_eq!(r.record().failed, None, "a good download forgets the failure");

        let r = rig_after_restart(vec![Ok(Some("0.1.2".into()))], "0.1.0");
        r.wait(MINUTE);
        assert_eq!(r.fake.calls(), ["check", "download"], "a newer version");
        assert_eq!(r.u.status(), ready("0.1.2"));

        let r = rig_after_restart(vec![Ok(Some("0.1.1".into()))], "0.1.0");
        r.check_now();
        assert_eq!(r.fake.calls(), ["check", "download"], "Check for Updates");
        assert_eq!(r.u.status(), ready("0.1.1"));
        assert_eq!(r.record().failed, None);
    }

    /// A check while an update is ready never loses it: one that fails, finds the same version (nothing is downloaded
    /// again) or finds nothing newer leaves it ready, and so does a newer version whose download fails; a newer version
    /// that downloads is ready in its place.
    #[test]
    fn a_check_while_ready_keeps_the_update() {
        let checks = ["0.1.1", "offline", "0.1.1", "", "0.1.2", "0.1.3"].map(|c| match c {
            "offline" => Err(c.to_owned()),
            "" => Ok(None),
            v => Ok(Some(v.to_owned())),
        });
        let fake = FakeBackend::scripted(checks.into(), vec![Ok(()), Ok(()), Err("disk full".into())]);
        let r = rig_with(Some(fake), Placement::Writable, true);
        r.check_now();
        assert_eq!(r.u.status(), ready("0.1.1"));
        r.seen.borrow_mut().clear();
        for _ in 0..3 {
            r.check_now();
            assert_eq!(r.seen(), [Status::Checking, ready("0.1.1")]);
            r.seen.borrow_mut().clear();
        }
        assert_eq!(r.fake.calls(), ["check", "download", "check", "check", "check"], "nothing downloaded again");
        assert_eq!(r.record().last_check, Some(r.now()));
        r.check_now();
        assert_eq!(r.seen(), [Status::Checking, Status::Downloading("0.1.2".into()), ready("0.1.2")]);
        r.seen.borrow_mut().clear();
        r.check_now();
        assert_eq!(r.seen(), [Status::Checking, Status::Downloading("0.1.3".into()), ready("0.1.2")]);
    }

    /// The panel's line for a ready update, given to the first show after it is ready: once per version.
    #[test]
    fn the_ready_line_is_given_once() {
        let r = rig(vec![Ok(Some("0.1.1".into())), Ok(Some("0.1.1".into())), Ok(Some("0.1.2".into()))]);
        assert_eq!(r.u.take_ready_hint(), None, "nothing is ready");
        r.check_now();
        assert_eq!(r.u.take_ready_hint().as_deref(), Some("Nōtrino 0.1.1 is ready"));
        assert_eq!(r.u.take_ready_hint(), None);
        r.check_now();
        assert_eq!(r.u.take_ready_hint(), None, "the same version again");
        r.check_now();
        assert_eq!(r.u.take_ready_hint().as_deref(), Some("Nōtrino 0.1.2 is ready"));
    }
}

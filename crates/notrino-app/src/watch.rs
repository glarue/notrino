//! The notes folder, followed: the watcher's batches while the app runs, a catch-up at launch for what changed while
//! it was closed (every note, for an index a schema bump emptied), a rescan after a wake or a volume mount, and one on
//! a timer for what the watcher missed. Each is a reconcile of the index (`notrino_core::reconcile`), off the main
//! thread; when the index changed, `notify` tells the panel (the app hops to the main thread there). A reconcile that
//! finds the index damaged rebuilds it once (`AppState::reset_if_corrupt`) and runs again. The project rule files
//! (`projects::reload`) are read at launch, when the watcher reports one changed, and wherever the whole folder is
//! scanned again; a set that changed is news as an index that did. The sync worker (`sync`) hears of the copies each
//! batch and each full scan finds, and of the notes that changed. After the launch catch-up and on each timer tick,
//! Recently Deleted is cleared out (`recently_deleted::clear_out`), and `notify` told when anything went.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use notrino_core::fsutil::sweep_temps;
use notrino_core::index::IndexError;
use notrino_core::reconcile::{reconcile_with, Report, Scope};
use notrino_core::watcher::{self, Change};

use crate::appstate::{AppState, ClearProgress};
use crate::health::Area;
use crate::{projects, recently_deleted};

/// How often the whole folder is scanned for what the watcher missed (`spawn_rescans`). FSEvents reports only this Mac's
/// changes on a network volume, and on any volume it loses events, without saying so, while other processes churn files
/// (seen 2026-11-21: an outside edit made during a big build is never reported). Each tick also starts a watcher that
/// couldn't start before.
pub const RESCAN_EVERY: Duration = Duration::from_secs(5 * 60);

/// A temp file older than this is a crash's leftover, not a save in flight (`sweep_temps`).
const STALE_TEMP: Duration = Duration::from_secs(600);

/// A catch-up with this many files to read shows its progress, as a fill does: a fill a quit cut short, or a folder that
/// synced while the app was closed.
pub const PROGRESS_FROM: usize = 200;

/// The index changed: a note was upserted or removed.
fn changed(r: &Report) -> bool {
    r.upserted + r.removed > 0
}

/// One reconcile of `paths`, or of the whole folder for `None`, telling `progress` how far it is (`reconcile_with`; a
/// no-op unless the launch catch-up is filling an index). When it fails because the index is damaged, the index is
/// rebuilt (once per run) and the reconcile runs again; the `bool` says it was rebuilt. An `Err` then counts against
/// the index (`Area::Index`: the next reconcile tries again), and one that read every file it looked at clears the
/// count; one that couldn't read some is neither.
fn update(st: &AppState, paths: Option<&[PathBuf]>, progress: &dyn Fn(usize, usize)) -> Result<(Report, bool), IndexError> {
    let run = || reconcile_with(st.index_lock(), &st.store, paths.map_or(Scope::All, Scope::Paths), progress);
    let done = match run() {
        Err(e) if st.reset_if_corrupt(&e) => run().map(|r| (r, true)),
        r => r.map(|r| (r, false)),
    };
    match &done {
        Ok((r, _)) if r.skipped.is_empty() => st.health.ok(Area::Index),
        Ok(_) => {}
        Err(_) => st.health.failed(Area::Index),
    }
    done
}

/// `update`, with what went wrong on stderr: whether the index changed (a rebuild counts), with the report; `None` when
/// it failed.
fn update_logged(st: &AppState, paths: Option<&[PathBuf]>) -> Option<(bool, Report)> {
    match update(st, paths, &|_, _| {}) {
        Ok((r, rebuilt)) => {
            if !r.skipped.is_empty() {
                log::warn!("{} files couldn't be read", r.skipped.len());
            }
            Some((rebuilt || changed(&r), r))
        }
        Err(e) => {
            log::warn!("index update failed: {e}");
            None
        }
    }
}

/// `update_logged` of the whole folder, by stamps, its notes never indexed here going to the fetch worker
/// (`fetch::scanned`), and the copies it found to the sync worker as the complete set (`sync::scanned`). True when the
/// index changed.
fn update_all(st: &AppState) -> bool {
    let Some((changed, r)) = update_logged(st, None) else { return false };
    crate::fetch::scanned(st, &r.fetch);
    crate::sync::scanned(st, &r.copies);
    changed
}

/// One watcher batch: with a `Rescan` in it, one reconcile of the whole folder by stamps (`update_all`) and then one of
/// the paths it names (an OCR sidecar written outside names its note, whose own stamp didn't change); otherwise one of
/// the paths. A conflict copy (`Change::Copy`) is no note: the index never takes it. True when the index changed.
/// Errors and files that couldn't be read go to stderr.
pub fn apply(st: &AppState, changes: &[Change]) -> bool {
    let paths: Vec<PathBuf> = changes
        .iter()
        .filter_map(|c| match c {
            Change::Upserted(p) | Change::Removed(p) => Some(p.clone()),
            Change::Rescan | Change::Copy(_) => None,
        })
        .collect();
    let all = changes.contains(&Change::Rescan) && update_all(st);
    let named = !paths.is_empty() && update_logged(st, Some(&paths)).is_some_and(|(changed, _)| changed);
    all || named
}

/// Starts the watcher on the notes folder, kept in `st.watch` in place of the one before (dropping it stops it): each
/// batch goes to `on_batch`, and the rule files changed outside the app to `on_aux`. One that can't start (the folder
/// is away) leaves none, for the next tick of `spawn_rescans` to try again. The watcher holds the state weakly, so
/// dropping the last `Arc` stops it.
pub fn start(st: &Arc<AppState>, notify: impl Fn() + Send + Clone + 'static) {
    let weak = Arc::downgrade(st);
    let (weak_aux, notify_aux) = (weak.clone(), notify.clone());
    let on_change = move |c: Vec<Change>| {
        if let Some(st) = weak.upgrade() {
            on_batch(&st, &c, notify.clone());
        }
    };
    let on_rules = move |paths: Vec<PathBuf>| {
        if let Some(st) = weak_aux.upgrade() {
            on_aux(&st, &paths, notify_aux.clone());
        }
    };
    let new = watcher::watch_with(st.store.clone(), on_change, on_rules).map_err(|e| log::warn!("watcher failed to start: {e}")).ok();
    let old = std::mem::replace(&mut *st.watch.lock().unwrap_or_else(|e| e.into_inner()), new);
    drop(old); // outside the lock: dropping waits for the old stream's thread
}

/// One watcher batch, on the watcher's thread. A `Rescan` is the watcher saying it lost track (dropped events, an
/// error): a new watcher replaces it first, so what changes during the scan is heard, and the rule files are read
/// again too. Then `apply`, and one `notify` when the index or the project set changed. Then the sync worker hears of
/// the batch's copies and notes (`sync::heard`), once the index lists the same-id copies among them.
pub fn on_batch(st: &Arc<AppState>, changes: &[Change], notify: impl Fn() + Send + Clone + 'static) {
    let rescan = changes.contains(&Change::Rescan);
    if rescan {
        start(st, notify.clone());
    }
    let rules = rescan && projects::reload(st);
    if apply(st, changes) | rules {
        notify();
    }
    crate::sync::heard(st, changes);
}

/// Rule files changed outside the app (`paths`, from the root), on the watcher's thread: the project set is read
/// again, and `notify` told when it changed.
fn on_aux(st: &AppState, paths: &[PathBuf], notify: impl Fn()) {
    log::debug!("{} project rule files changed", paths.len());
    if projects::reload(st) {
        notify();
    }
}

/// After a wake or a volume mount, when FSEvents may have stopped (a remount) or missed changes (another Mac's, on a
/// shared or synced folder): a new watcher, then the rule files and one reconcile of the whole folder (`update_all`),
/// then `notify` if either changed.
pub fn refresh(st: &Arc<AppState>, notify: impl Fn() + Send + Clone + 'static) {
    start(st, notify.clone());
    if projects::reload(st) | update_all(st) {
        notify();
    }
}

/// After a wake or a volume mount, on a worker: the notes folder may be back. The drafts waiting in memory get another
/// try (`service::retry_unsaved`), then `retried` runs (the app's menu-bar icon follows them, on the main thread); then
/// the folder is scanned again (`refresh`, which also indexes what failed to), and OCR sweeps what is still pending
/// (`OcrQueue::sweep_again`).
pub fn after_wake(st: &Arc<AppState>, retried: impl FnOnce(), notify: impl Fn() + Send + Clone + 'static) {
    crate::service::retry_unsaved(st);
    retried();
    refresh(st, notify);
    if let Some(q) = st.ocr_jobs.get() {
        q.sweep_again();
    }
}

/// One tick of `spawn_rescans`: no watcher (it couldn't start) means `refresh`; otherwise the folder is scanned by
/// stamps (`update_all`: only files that changed are read), its rule files read again with it. Then Recently Deleted is
/// cleared out (`clear_out`).
fn tick(st: &Arc<AppState>, notify: impl Fn() + Send + Clone + 'static) {
    if st.watch.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
        refresh(st, notify.clone());
    } else if projects::reload(st) | update_all(st) {
        notify();
    }
    clear_out(st, notify);
}

/// Recently Deleted cleared out now (`recently_deleted::clear_out`: what's past its days goes to the Trash), and
/// `notify` told when anything went (the sidebar's count follows).
fn clear_out(st: &AppState, notify: impl Fn()) {
    if recently_deleted::clear_out(st, chrono::Utc::now()) > 0 {
        notify();
    }
}

/// A thread that `tick`s every `every` while the app is there (it holds the state weakly).
pub fn spawn_rescans(st: &Arc<AppState>, every: Duration, notify: impl Fn() + Send + Clone + 'static) -> JoinHandle<()> {
    let weak = Arc::downgrade(st);
    std::thread::spawn(move || loop {
        std::thread::sleep(every);
        let Some(st) = weak.upgrade() else { return };
        tick(&st, notify.clone());
    })
}

/// The catch-up, run once the watcher has started: one reconcile of the whole folder, by stamps, picks up what changed
/// while the app was closed, and what changed after the index was opened or built but before the watcher could hear
/// it. An index `launch` left new or emptied by a schema bump is filled here, in batches, each step going to
/// `st.index_progress` (`launch` set it to `(0, 0)`). A catch-up of a current index shows its steps only with
/// `PROGRESS_FROM` files or more to read. The progress it showed is `None` again once it ends: done, failed, or
/// panicking; one that showed nothing never touches it. True when the index changed.
pub fn catch_up(st: &AppState) -> bool {
    caught_up(st).is_some_and(|(changed, _)| changed)
}

/// `catch_up`: whether the index changed, with the copies the scan found; `None` when it failed (logged). Its notes
/// never indexed here go to the fetch worker (`fetch::scanned`). It clears only the progress it owns: a fill's, or the
/// steps it showed.
fn caught_up(st: &AppState) -> Option<(bool, Vec<PathBuf>)> {
    let fill = st.index_progress.get().is_some();
    let cleared = ClearProgress::new(&st.index_progress, fill);
    let progress = |done: usize, total: usize| {
        if fill || total >= PROGRESS_FROM {
            st.index_progress.set(Some((done, total)));
            cleared.arm();
        }
    };
    match update(st, None, &progress) {
        Ok((r, rebuilt)) => {
            if changed(&r) || !r.skipped.is_empty() {
                log::warn!("caught up: {} changed, {} removed, {} unreadable", r.upserted, r.removed, r.skipped.len());
            }
            crate::fetch::scanned(st, &r.fetch);
            Some((rebuilt || changed(&r), r.copies))
        }
        Err(e) => {
            log::warn!("catch-up failed: {e}");
            None
        }
    }
}

/// The launch catch-up, `run`. A fill of an index `launch` left unfilled (its progress shows) that fails is tried once
/// more at once, its progress shown again from `(0, 0)`; a second failure waits for the next wake, mount or rescan.
/// What the run that worked gave; `None` when none did.
fn fill_at_launch<T>(st: &AppState, run: impl Fn(&AppState) -> Option<T>) -> Option<T> {
    let fill = st.index_progress.get().is_some();
    match run(st) {
        None if fill => {
            st.index_progress.set(Some((0, 0)));
            run(st)
        }
        r => r,
    }
}

/// The launch work, on its own thread: the temp files a crash left are swept, the rule files are read
/// (`projects::reload`), then the catch-up runs (`fill_at_launch`) and the trace event `index-ready` is logged, then one
/// `notify` if either changed something. Then the OCR worker, if any, gets the launch sweep (`OcrQueue::launch_sweep`):
/// only now does the index list every screenshot still pending. Last, the sync engine's share (`sync::at_launch`), with
/// the copies the catch-up found. Last of all, Recently Deleted is cleared out (`clear_out`), with a `notify` of its
/// own when anything went.
pub fn spawn_launch_work(st: Arc<AppState>, notify: impl Fn() + Send + 'static) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let n = sweep_temps(st.store.root(), STALE_TEMP);
        if n > 0 {
            log::warn!("removed {n} stale temp files");
        }
        let rules = projects::reload(&st);
        let caught = fill_at_launch(&st, caught_up);
        // The index is as full as the launch makes it, whatever the catch-up found (the smoke run waits on it).
        crate::trace::log("index-ready");
        if rules | caught.as_ref().is_some_and(|(changed, _)| *changed) {
            notify();
        }
        if let Some(q) = st.ocr_jobs.get() {
            q.launch_sweep();
        }
        crate::sync::at_launch(&st, caught.as_ref().map(|(_, copies)| copies.as_slice()));
        clear_out(&st, notify);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appstate::IndexProgress;
    use crate::service;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn settings(d: &tempfile::TempDir) -> notrino_core::Settings {
        notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }
    }

    fn state() -> (tempfile::TempDir, Arc<AppState>) {
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(settings(&d)).unwrap());
        (d, st)
    }

    #[test]
    fn an_outside_write_is_indexed_and_a_removal_is_dropped() {
        let (d, st) = state();
        std::fs::create_dir_all(d.path().join("Daily")).unwrap();
        std::fs::write(d.path().join("Daily/2026-11-08.md"), "---\ntags:\n  - work\ncreated: 2026-11-08T09:42\n---\nzebra crossing\n").unwrap();
        assert!(apply(&st, &[Change::Upserted("Daily/2026-11-08.md".into())]));
        assert_eq!(service::search_logic(&st, "zebra", 5).unwrap().len(), 1);
        std::fs::remove_file(d.path().join("Daily/2026-11-08.md")).unwrap();
        assert!(apply(&st, &[Change::Removed("Daily/2026-11-08.md".into())]));
        assert!(service::search_logic(&st, "zebra", 5).unwrap().is_empty());
        assert!(!apply(&st, &[Change::Removed("Daily/2026-11-08.md".into())]), "nothing left to change");
        let copy = "Daily/2026-11-08.sync-conflict-20261123-104200-ABCDEFG.md";
        std::fs::write(d.path().join(copy), "---\ntags:\n  - work\n---\nzebra crossing\n").unwrap();
        assert!(!apply(&st, &[Change::Copy(copy.into())]), "a copy is the sync engine's");
        assert!(service::search_logic(&st, "zebra", 5).unwrap().is_empty());
    }

    #[test]
    fn a_rescan_reconciles_the_whole_folder() {
        let (d, st) = state();
        std::fs::write(d.path().join("a.md"), "okapi\n").unwrap();
        std::fs::create_dir_all(d.path().join("Inbox")).unwrap();
        std::fs::write(d.path().join("Inbox/idea.md"), "# Marigold notes\n\nNo front matter at all.\n").unwrap();
        assert!(apply(&st, &[Change::Rescan]));
        assert_eq!(service::recent_logic(&st, None, 10).unwrap().len(), 2);
        assert!(!apply(&st, &[Change::Rescan]), "nothing changed since");
    }

    #[test]
    fn catch_up_reconciles_edits_made_while_closed() {
        let d = tempfile::tempdir().unwrap();
        {
            let st = AppState::open(settings(&d)).unwrap();
            let r = service::save_logic(&st, "first okapi", None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
            service::index_saved(&st, &r.rel);
        }
        std::fs::write(d.path().join("idea.md"), "# Marigold notes\n\nokapi too\n").unwrap();
        let st = AppState::open(settings(&d)).unwrap();
        assert_eq!(service::search_logic(&st, "okapi", 5).unwrap().len(), 1);
        assert!(catch_up(&st));
        assert_eq!(service::search_logic(&st, "okapi", 5).unwrap().len(), 2);
    }

    /// The catch-up runs after every launch, a fresh build included: an edit made between the build and the watcher
    /// going live is picked up.
    #[test]
    fn catch_up_after_a_fresh_build_finds_later_edits() {
        let (d, st) = state();
        assert!(!catch_up(&st), "nothing changed since the build");
        std::fs::write(d.path().join("idea.md"), "okapi\n").unwrap();
        assert!(catch_up(&st));
        assert_eq!(service::search_logic(&st, "okapi", 5).unwrap().len(), 1);
    }

    /// A counter as a `notify`, and the counter.
    fn counter() -> (Arc<AtomicUsize>, impl Fn() + Send + Clone + 'static) {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        (n, move || {
            n2.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn found(st: &AppState, q: &str) -> usize {
        service::search_logic(st, q, 50).unwrap().len()
    }

    /// A watcher on another folder in `st.watch`: the app counts as watching, and nothing that watcher hears touches
    /// `st`. Keep the folder for the test's length.
    fn watching_elsewhere(st: &AppState) -> tempfile::TempDir {
        let other = tempfile::tempdir().unwrap();
        let h = watcher::watch(Arc::new(notrino_core::store::NoteStore::open(other.path()).unwrap()), |_| {}).unwrap();
        *st.watch.lock().unwrap() = Some(h);
        other
    }

    /// A `Rescan` batch reconciles the whole folder by stamps, which skips a note whose own file didn't change: the
    /// paths in the same batch (an OCR sidecar written outside names its note) are read again as well.
    #[test]
    fn a_rescan_batch_also_rereads_the_paths_it_names() {
        let (d, st) = state();
        let at = chrono::Local::now().fixed_offset();
        let shot = notrino_core::store::NewAttachment::Screenshot { png: Arc::new(b"PNG".to_vec().into()), captured: at };
        let r = st.store.create("a screenshot", &[shot], None, at).unwrap();
        service::index_saved(&st, &r.rel_path);
        let n = st.store.read(&r.rel_path).unwrap();
        let side = d.path().join(r.rel_path.parent().unwrap()).join(n.attachments[0].ocr.as_ref().unwrap());
        std::fs::write(side, "an okapi in the picture").unwrap();
        assert!(apply(&st, &[Change::Upserted(r.rel_path.clone()), Change::Rescan]));
        assert_eq!(found(&st, "okapi"), 1);
    }

    /// A `Rescan` is the watcher saying it lost track (dropped events, an error): it is replaced by a new one. A batch
    /// of paths leaves it as it is.
    #[test]
    fn a_rescan_batch_restarts_the_watcher() {
        let (_d, st) = state();
        on_batch(&st, &[Change::Upserted("a.md".into())], || {});
        assert!(st.watch.lock().unwrap().is_none());
        on_batch(&st, &[Change::Rescan], || {});
        assert!(st.watch.lock().unwrap().is_some(), "a new watcher");
    }

    #[test]
    fn refresh_restarts_the_watcher_and_catches_up() {
        let (d, st) = state();
        let (n, notify) = counter();
        start(&st, notify.clone());
        std::fs::write(d.path().join("idea.md"), "okapi\n").unwrap(); // no event expected yet
        refresh(&st, notify.clone());
        assert_eq!(found(&st, "okapi"), 1);
        assert!(n.load(Ordering::SeqCst) >= 1, "notified");
        assert!(st.watch.lock().unwrap().is_some());
        *st.watch.lock().unwrap() = None;
        refresh(&st, notify);
        assert!(st.watch.lock().unwrap().is_some(), "a watcher again");
    }

    /// A watcher that can't start (the folder is away: an unmounted volume) leaves none, rather than the old one, and
    /// each tick tries again until it starts. Unix only: Windows won't rename a folder with the index and a watcher open
    /// in it.
    #[cfg(unix)]
    #[test]
    fn a_watcher_that_cannot_start_is_tried_again_on_each_tick() {
        let (d, st) = state();
        start(&st, || {});
        let away = d.path().with_extension("away");
        std::fs::rename(d.path(), &away).unwrap();
        start(&st, || {});
        let none = st.watch.lock().unwrap().is_none();
        std::fs::rename(&away, d.path()).unwrap();
        assert!(none, "no watcher on a folder that is away");
        std::fs::write(d.path().join("a.md"), "okapi\n").unwrap();
        let (n, notify) = counter();
        tick(&st, notify);
        assert!(st.watch.lock().unwrap().is_some(), "started again");
        assert_eq!((found(&st, "okapi"), n.load(Ordering::SeqCst)), (1, 1), "and caught up");
    }

    /// Each tick scans the folder, local or not, for what the watcher missed: a change it never heard is found, and the
    /// app told once.
    #[test]
    fn a_tick_finds_what_the_watcher_missed() {
        let (d, st) = state();
        let _other = watching_elsewhere(&st);
        let (n, notify) = counter();
        std::fs::write(d.path().join("a.md"), "okapi\n").unwrap();
        tick(&st, notify.clone());
        assert_eq!((found(&st, "okapi"), n.load(Ordering::SeqCst)), (1, 1), "found");
        tick(&st, notify);
        assert_eq!(n.load(Ordering::SeqCst), 1, "nothing changed since: no news");
    }

    /// `state`, the engine's Trash `TestHooks`' folder, and a note deleted 31 days ago waiting in Recently Deleted (its
    /// entry's name): past due at 30 days. It was never indexed, so no scan changes anything.
    fn state_with_one_due() -> (tempfile::TempDir, Arc<AppState>, Arc<crate::sync::TestHooks>, String) {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(settings(&d)).unwrap();
        let hooks = Arc::new(crate::sync::TestHooks::new());
        st.syncer = Arc::new(notrino_core::syncer::Syncer::new(st.store.clone(), st.history.clone(), hooks.clone()));
        std::fs::write(d.path().join("a.md"), "okapi\n").unwrap();
        let at = chrono::Utc::now() - chrono::Duration::days(31);
        let none = notrino_core::deleted::Pictures::None;
        let entry = notrino_core::deleted::move_in(d.path(), &st.hidden, Path::new("a.md"), &none, at).unwrap();
        let name = entry.file_name().unwrap().to_string_lossy().into_owned();
        (d, Arc::new(st), hooks, name)
    }

    /// Each rescan tick clears out Recently Deleted: an entry past due goes to the Trash, and the app is told once.
    #[test]
    fn a_rescan_tick_clears_out_and_notifies() {
        let (_d, st, hooks, entry) = state_with_one_due();
        let _other = watching_elsewhere(&st);
        let (n, notify) = counter();
        tick(&st, notify.clone());
        assert_eq!(hooks.in_trash(), [entry]);
        assert_eq!(n.load(Ordering::SeqCst), 1, "told");
        tick(&st, notify);
        assert_eq!(n.load(Ordering::SeqCst), 1, "nothing went: no news");
    }

    /// The launch work clears out Recently Deleted after its catch-up, and tells the app.
    #[test]
    fn the_launch_work_clears_out() {
        let (_d, st, hooks, entry) = state_with_one_due();
        let (n, notify) = counter();
        spawn_launch_work(st.clone(), notify).join().unwrap();
        assert_eq!(hooks.in_trash(), [entry]);
        assert_eq!(n.load(Ordering::SeqCst), 1, "told");
    }

    #[test]
    fn rescans_run_on_a_timer_until_the_app_is_gone() {
        let (d, st) = state();
        let _other = watching_elsewhere(&st);
        std::fs::write(d.path().join("a.md"), "okapi\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn_rescans(&st, Duration::from_millis(20), move || {
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok(), "rescanned");
        assert_eq!(found(&st, "okapi"), 1);
        drop(st);
        h.join().unwrap();
    }

    /// The index file damaged under the running app: the watcher's update and the catch-up rebuild it once, try
    /// again, and say the index changed.
    #[test]
    fn a_damaged_index_is_rebuilt_and_the_update_tried_again() {
        type Update = fn(&AppState) -> bool;
        let updates: [(&str, Update); 2] = [("apply", |st| apply(st, &[Change::Upserted("idea.md".into())])), ("catch_up", catch_up)];
        for (name, update) in updates {
            let (d, st) = state();
            for i in 0..30 {
                std::fs::write(d.path().join(format!("n{i:02}.md")), format!("note {i}")).unwrap();
            }
            st.index().rebuild(&st.store).unwrap();
            crate::appstate::damage_index(st.index_path.as_deref().unwrap());
            std::fs::write(d.path().join("idea.md"), "okapi\n").unwrap();
            assert!(update(&st), "{name}");
            assert_eq!((found(&st, "okapi"), service::recent_logic(&st, None, 50).unwrap().len()), (1, 31), "{name}");
        }
    }

    /// An update that fails (the index is damaged, and this run's one rebuild is spent) counts against the index, the
    /// watcher's and the catch-up's alike; one that works clears the streak.
    #[test]
    fn an_update_that_fails_counts_against_the_index_and_one_that_works_clears_it() {
        use crate::error::{AppError, Cause, Op};
        let (d, st) = state();
        for i in 0..30 {
            std::fs::write(d.path().join(format!("n{i:02}.md")), format!("note {i}")).unwrap();
        }
        st.index().rebuild(&st.store).unwrap();
        st.index_reset.store(true, Ordering::SeqCst);
        crate::appstate::damage_index(st.index_path.as_deref().unwrap());
        std::fs::write(d.path().join("idea.md"), "okapi\n").unwrap();
        let upsert = [Change::Upserted("idea.md".into())];
        assert!(!apply(&st, &upsert) && !catch_up(&st));
        assert_eq!(st.health.line(), None);
        assert!(!apply(&st, &upsert));
        assert_eq!(st.health.line(), Some(AppError::new(Op::Index, Cause::Other).message()));
        st.index_reset.store(false, Ordering::SeqCst);
        assert!(apply(&st, &upsert), "rebuilt");
        assert_eq!((st.health.line(), found(&st, "okapi")), (None, 1));
    }

    /// A catch-up that fails (the notes folder lost its hidden folder: it reads as an unmounted volume) leaves no
    /// progress behind, and counts against the index: `STREAK` of them raise the line. The state is `launch`'s, with
    /// the index cached outside the notes folder, so nothing open is in the folder removed.
    #[test]
    fn a_failed_catch_up_clears_the_progress() {
        use crate::error::{AppError, Cause, Op};
        use crate::health::STREAK;
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        let vault = p("vault");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("a.md"), "okapi\n").unwrap();
        let s = notrino_core::Settings { root: vault.clone(), ..Default::default() };
        let st = AppState::launch(s, &p("state-notrino.toml"), &p("Notes"), &p("cache"), &p("fallback")).unwrap();
        assert_eq!(st.index_progress.get(), Some((0, 0)), "a new index, left for the catch-up");
        std::fs::remove_dir_all(vault.join(notrino_core::hidden::DIR)).unwrap();
        for n in 1..=STREAK {
            assert_eq!(st.health.line(), None, "{n}");
            st.index_progress.set(Some((0, 0)));
            assert!(!catch_up(&st), "{n}");
            assert_eq!(st.index_progress.get(), None, "{n}");
        }
        assert_eq!(st.health.line(), Some(AppError::new(Op::Index, Cause::Other).message()));
        assert_eq!(service::recent_logic(&st, None, 10).unwrap().len(), 0, "nothing indexed from a folder that isn't the notes folder");
    }

    /// `n` notes named `{prefix}{i}.md` in `d`.
    fn notes(d: &Path, prefix: &str, n: usize) {
        for i in 0..n {
            std::fs::write(d.join(format!("{prefix}{i:03}.md")), format!("note {i}\n")).unwrap();
        }
    }

    /// A catch-up of a current index with `PROGRESS_FROM` files or more to read (a fill a quit cut short, a folder that
    /// synced while the app was closed) shows its progress; one with fewer shows none.
    #[test]
    fn a_catch_up_with_many_files_to_read_shows_progress() {
        let (d, st) = state();
        notes(d.path(), "a", 10);
        st.index().rebuild(&st.store).unwrap();
        notes(d.path(), "b", PROGRESS_FROM);
        assert!(catch_up(&st));
        let seen = st.index_progress.seen();
        assert!(seen.contains(&Some((0, PROGRESS_FROM))), "{seen:?}");
        assert!(seen.contains(&Some((PROGRESS_FROM, PROGRESS_FROM))), "{seen:?}");
        assert_eq!(st.index_progress.get(), None, "and none once it ends");

        let (d, st) = state();
        notes(d.path(), "a", 10);
        st.index().rebuild(&st.store).unwrap();
        notes(d.path(), "b", PROGRESS_FROM - 1);
        assert!(catch_up(&st));
        let seen = st.index_progress.seen();
        assert!(seen.iter().all(Option::is_none), "{seen:?}");
    }

    /// A catch-up that shows nothing (a current index, fewer than `PROGRESS_FROM` files to read) never touches the
    /// progress: one shown meanwhile by a damaged index's rebuild (`reset_if_corrupt`, on another thread) is that
    /// rebuild's to clear.
    #[test]
    fn a_quiet_catch_up_leaves_the_progress_alone() {
        let (d, st) = state();
        notes(d.path(), "a", 3);
        assert!(catch_up(&st));
        assert_eq!(st.index_progress.seen(), [], "nothing set, nothing cleared");
    }

    /// The launch fill of a new index that fails is tried once more at once, its progress shown again from `(0, 0)`: a
    /// second failure waits for the next wake, mount or rescan, and both count against the index. A catch-up of a
    /// current index that fails isn't tried again. The failures are the notes folder losing its hidden folder, as in
    /// `a_failed_catch_up_clears_the_progress`.
    #[test]
    fn a_failed_fill_is_tried_once_more() {
        use crate::error::{AppError, Cause, Op};
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        let launch = |vault: &str| {
            let vault = p(vault);
            std::fs::create_dir(&vault).unwrap();
            std::fs::write(vault.join("a.md"), "okapi\n").unwrap();
            let s = notrino_core::Settings { root: vault.clone(), ..Default::default() };
            let st = AppState::launch(s, &p("state-notrino.toml"), &p("Notes"), &p("cache"), &p("fallback")).unwrap();
            assert_eq!(st.index_progress.get(), Some((0, 0)), "a new index, left for the catch-up");
            let hidden = vault.join(notrino_core::hidden::DIR);
            std::fs::remove_dir_all(&hidden).unwrap();
            (st, hidden)
        };

        // The second run finds the folder back, and fills the index.
        let (st, hidden) = launch("one");
        let runs = std::cell::Cell::new(0);
        let changed = fill_at_launch(&st, |st| {
            runs.set(runs.get() + 1);
            if runs.get() == 2 {
                std::fs::create_dir(&hidden).unwrap();
            }
            caught_up(st)
        })
        .is_some_and(|(changed, _)| changed);
        assert_eq!((changed, runs.get(), found(&st, "okapi")), (true, 2, 1));
        assert_eq!(st.index_progress.seen(), [Some((0, 0)), None, Some((0, 0)), Some((0, 1)), Some((1, 1)), None], "shown again");

        // The second fails too: no third.
        let (st, _hidden) = launch("two");
        let runs = std::cell::Cell::new(0);
        let changed = fill_at_launch(&st, |st| {
            runs.set(runs.get() + 1);
            caught_up(st)
        });
        assert_eq!((changed.is_some(), runs.get()), (false, 2));
        assert_eq!(st.index_progress.seen(), [Some((0, 0)), None, Some((0, 0)), None]);
        assert_eq!(st.health.line(), None, "two failures so far");
        assert!(!catch_up(&st));
        assert_eq!(st.health.line(), Some(AppError::new(Op::Index, Cause::Other).message()), "both counted: the third raises the line");

        // A current index's catch-up that fails is no fill: it isn't tried again.
        let (st, _hidden) = launch("three");
        st.index_progress.set(None);
        let runs = std::cell::Cell::new(0);
        fill_at_launch(&st, |st| {
            runs.set(runs.get() + 1);
            caught_up(st)
        });
        assert_eq!(runs.get(), 1);
    }

    /// A panic mid catch-up still clears the progress: no "Indexing" line is left behind.
    #[test]
    fn a_panic_mid_catch_up_still_clears_the_progress() {
        let p = IndexProgress::default();
        p.set(Some((40, 200)));
        let r = std::panic::catch_unwind(|| {
            let _cleared = ClearProgress::new(&p, true);
            panic!("a panic mid catch-up (expected)");
        });
        assert!(r.is_err());
        assert_eq!(p.get(), None);
    }

    /// An hour-old temp file (a crash mid-save) goes at launch; one from a save in flight stays.
    #[test]
    fn launch_work_sweeps_old_temp_files() {
        let (d, st) = state();
        let old = d.path().join(".n.md.1.0.jot-tmp");
        std::fs::write(&old, "half a note").unwrap();
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(hour_ago).unwrap();
        let live = d.path().join(".m.md.1.1.jot-tmp");
        std::fs::write(&live, "a save in flight").unwrap();
        let old_new = d.path().join(".n.md.1.2.notrino-tmp");
        std::fs::write(&old_new, "half a note").unwrap();
        std::fs::File::options().write(true).open(&old_new).unwrap().set_modified(hour_ago).unwrap();
        let live_new = d.path().join(".m.md.1.3.notrino-tmp");
        std::fs::write(&live_new, "a save in flight").unwrap();
        spawn_launch_work(st, || {}).join().unwrap();
        assert!(!old.exists() && !old_new.exists(), "swept");
        assert!(live_new.exists(), "left alone");
        assert!(live.exists(), "left alone");
    }

    /// The launch work logs `index-ready` once its catch-up is over, from its own thread (a note's delete waits for it:
    /// while the index fills, every picture stays).
    #[test]
    fn the_launch_work_writes_index_ready() {
        let (_d, st) = state();
        let work = spawn_launch_work(st, || {});
        let by = work.thread().id();
        work.join().unwrap();
        let logged = crate::trace::take_logged_by(by);
        assert_eq!(logged.iter().filter(|e| e["ev"] == "index-ready").count(), 1, "{logged:?}");
    }

    /// The launch work runs off the calling thread and tells `notify` only when the catch-up changed something.
    #[test]
    fn launch_work_catches_up_and_notifies_once() {
        let d = tempfile::tempdir().unwrap();
        {
            // An index with a note in it: an empty one is rebuilt at open, with nothing left to catch up.
            let st = AppState::open(settings(&d)).unwrap();
            let r = service::save_logic(&st, "first", None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
            service::index_saved(&st, &r.rel);
        }
        std::fs::write(d.path().join("idea.md"), "okapi\n").unwrap();
        let st = Arc::new(AppState::open(settings(&d)).unwrap());
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        spawn_launch_work(st.clone(), move || {
            n2.fetch_add(1, Ordering::SeqCst);
        })
        .join()
        .unwrap();
        assert_eq!((n.load(Ordering::SeqCst), service::search_logic(&st, "okapi", 5).unwrap().len()), (1, 1));
        let st = Arc::new(AppState::open(settings(&d)).unwrap());
        let n2 = n.clone();
        spawn_launch_work(st, move || {
            n2.fetch_add(1, Ordering::SeqCst);
        })
        .join()
        .unwrap();
        assert_eq!(n.load(Ordering::SeqCst), 1, "nothing changed: no notify");
    }

    /// Writes a rule file for the project `slug` (named `slug`) into the notes folder, as a sync would.
    fn put_rule(root: &Path, slug: &str) {
        let rule = notrino_core::projects::ProjectRule {
            slug: slug.into(),
            name: slug.into(),
            matches: slug.into(),
            bundles: vec!["com.x".into()],
            tag: None,
        };
        let p = root.join(notrino_core::projects::rule_rel(slug));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, notrino_core::projects::render_rule(&rule)).unwrap();
    }

    fn has_project(st: &AppState, slug: &str) -> bool {
        projects::current(st).by_slug(slug).is_some()
    }

    /// A rule file changed outside the app reaches the watcher's second callback: the set is read again, and the app
    /// told once. Nothing changed since is no news.
    #[test]
    fn an_outside_rule_change_reloads_the_set() {
        let (d, st) = state();
        put_rule(d.path(), "x");
        let (n, notify) = counter();
        on_aux(&st, &[PathBuf::from("notrino/projects/x.md")], notify.clone());
        assert!(has_project(&st, "x"));
        assert_eq!(n.load(Ordering::SeqCst), 1);
        on_aux(&st, &[PathBuf::from("notrino/projects/x.md")], notify);
        assert_eq!(n.load(Ordering::SeqCst), 1, "the same set: no notify");
    }

    /// The launch work loads the rule files before the catch-up; a set that changed is news, as an index that did.
    #[test]
    fn launch_work_loads_the_project_set() {
        let (d, st) = state();
        put_rule(d.path(), "x");
        let (n, notify) = counter();
        spawn_launch_work(st.clone(), notify).join().unwrap();
        assert!(has_project(&st, "x"));
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    /// Where the watcher may have missed changes (a `Rescan` batch, a tick, a wake), the rule files are
    /// read again as well: a rule synced onto a share arrives, and is news on its own (no note changes here). A watcher
    /// started on the folder can't tell first: it waits out its debounce, and then finds the set as it is.
    #[test]
    fn a_rescan_a_tick_and_a_refresh_reload_the_set() {
        let (d, st) = state();
        let (n, notify) = counter();
        put_rule(d.path(), "x");
        on_batch(&st, &[Change::Rescan], notify.clone());
        assert_eq!((has_project(&st, "x"), n.load(Ordering::SeqCst)), (true, 1), "a rescan batch");
        let _other = watching_elsewhere(&st);
        put_rule(d.path(), "y");
        tick(&st, notify.clone());
        assert_eq!((has_project(&st, "y"), n.load(Ordering::SeqCst)), (true, 2), "a tick");
        put_rule(d.path(), "z");
        refresh(&st, notify);
        assert_eq!((has_project(&st, "z"), n.load(Ordering::SeqCst)), (true, 3), "a refresh");
    }

    /// How long a wait for the watcher lasts. A busy fseventsd delivers events tens of seconds late: up to 98 s was
    /// seen with the core suite running alongside.
    const HEARD: Duration = Duration::from_secs(120);

    /// Calls `write(0)`, `write(1)`, … 250 ms apart, collecting what `rx` sends, until a message satisfies `done` (it
    /// included), or a panic with `what` after `HEARD`. A write is repeated until it is heard because FSEvents can lose
    /// it: before fseventsd has taken a new stream on, and while other processes churn files, events go unreported and
    /// no dropped-events flag says so (seen 2026-11-21: writes made during the churn never came, and those after it
    /// did, within seconds).
    fn heard<T: std::fmt::Debug>(rx: &std::sync::mpsc::Receiver<T>, write: impl Fn(usize), done: impl Fn(&T) -> bool, what: &str) -> Vec<T> {
        let deadline = std::time::Instant::now() + HEARD;
        let mut got = Vec::new();
        for i in 0.. {
            write(i);
            let next = std::time::Instant::now() + Duration::from_millis(250);
            while let Ok(m) = rx.recv_timeout(next.saturating_duration_since(std::time::Instant::now())) {
                let last = done(&m);
                got.push(m);
                if last {
                    return got;
                }
            }
            assert!(std::time::Instant::now() < deadline, "{what}: nothing after {HEARD:?}; got {got:?}");
        }
        unreachable!()
    }

    /// An outside write is indexed, and the app told.
    #[test]
    fn start_indexes_an_outside_write_and_notifies() {
        let (d, st) = state();
        let (tx, rx) = std::sync::mpsc::channel();
        start(&st, move || {
            let _ = tx.send(());
        });
        assert!(st.watch.lock().unwrap().is_some(), "the handle is kept");
        heard(&rx, |i| std::fs::write(d.path().join("idea.md"), format!("walrus {i}\n")).unwrap(), |_| true, "not notified");
        assert_eq!(service::search_logic(&st, "walrus", 5).unwrap().len(), 1);
    }

    /// An own save is not reported: the watcher neither indexes it nor tells the app. Silence alone would pass on a stream
    /// that isn't live, so the stream is heard first (a probe), and an outside write after the save is heard too. FSEvents
    /// delivers in order, so by then the save's events have been through the watcher. The save isn't indexed here, so a
    /// report of it would show as its row, in a notification or at the end. Notifications aren't counted: a probe still
    /// on the way, or a repeat of a write (`heard`), notifies too. A run in which FSEvents lost the save's own events
    /// proves nothing, and fails nothing.
    #[test]
    fn an_own_save_does_not_notify() {
        let (d, st) = state();
        let (tx, rx) = std::sync::mpsc::channel();
        let weak = Arc::downgrade(&st);
        start(&st, move || {
            if let Some(st) = weak.upgrade() {
                let _ = tx.send(["walrus", "kestrel"].map(|w| found(&st, w)));
            }
        });
        heard(&rx, |i| std::fs::write(d.path().join("probe.md"), format!("probe {i}\n")).unwrap(), |_| true, "the stream never went live");
        service::save_logic(&st, "own kestrel", None, false, &[], chrono::Local::now().fixed_offset()).unwrap();
        let after = heard(
            &rx,
            |i| std::fs::write(d.path().join("outside.md"), format!("walrus {i}\n")).unwrap(),
            |&[walrus, _]| walrus == 1,
            "the outside write is heard",
        );
        assert!(after.iter().all(|&[_, kestrel]| kestrel == 0), "the own save was reported: {after:?}");
        assert_eq!(found(&st, "kestrel"), 0, "the own save was indexed");
    }

    /// The Slint app's `a_wake_writes_drafts_waiting_in_memory_and_sweeps_ocr_again`, on the shared function: the drafts
    /// waiting in memory are written (and `retried` runs once they were tried), the folder is scanned again, and OCR
    /// sweeps what is still pending (here a screenshot written outside the app, which the scan indexes).
    #[test]
    fn after_wake_writes_drafts_waiting_in_memory() {
        use notrino_core::image::{encode_png, Frame};
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(settings(&d)).unwrap();
        st.ocr = Arc::new(crate::capture::fakes::FakeOcr("marigold".into()));
        let st = Arc::new(st);
        assert!(st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(st.clone())).is_ok());
        let u = service::Unsaved { text: "waiting".into(), target: None, mode: notrino_core::drafts::DraftMode::New, base_hash: None };
        st.unsaved.lock().unwrap().push(u);
        let now = chrono::Local::now().fixed_offset();
        let png = encode_png(&Frame { width: 2, height: 2, rgba: vec![9; 16].into() }).unwrap();
        st.store.create("cell stuff", &[notrino_core::store::NewAttachment::Screenshot { png: Arc::new(png), captured: now }], None, now).unwrap();
        let waiting_then = std::cell::Cell::new(None);
        after_wake(&st, || waiting_then.set(Some(st.unsaved.lock().unwrap().len())), || {});
        st.ocr_jobs.get().unwrap().settle();
        assert_eq!(waiting_then.get(), Some(0), "retried, then told");
        assert!(st.unsaved.lock().unwrap().is_empty());
        assert!(service::list_drafts_logic(&st).unwrap().iter().any(|x| x.text.trim() == "waiting"));
        assert_eq!(service::search_logic(&st, "marigold", 5).unwrap().len(), 1);
    }
}

//! The notes folder's workers, started in the Slint app's order: OCR, sync and fetch before the panel opens
//! (`start_first`), then, once the menu-bar icon and the shortcuts are up, the watcher, the launch's catch-up, the
//! timed rescans and what a wake or a volume mount does (`start_watching`). Each reports off the UI thread; the app
//! hops to it.
use std::sync::Arc;
use std::thread::JoinHandle;

use notrino_app::appstate::AppState;
use notrino_app::fetch::{Fetched, Fetcher};
use notrino_app::ocrjob::OcrQueue;
use notrino_app::sync::SyncWorker;
use notrino_app::{platform, watch};
use notrino_core::syncer::Ran;

/// Before anything can save: the OCR worker, which reads each screenshot a save writes (and runs the launch sweep once
/// the catch-up has filled the index); then the sync worker, before the watcher and the launch work feed it; then the
/// fetch worker, which they and it ask. `sync_ran` hears of each sync run that changed something, `fetched` of each file
/// fetched; both on their worker's thread.
pub fn start_first(st: &Arc<AppState>, sync_ran: impl Fn(&Ran) + Send + 'static, fetched: impl Fn(Fetched) + Send + 'static) {
    let _ = st.ocr_jobs.set(OcrQueue::start(st.clone()));
    let _ = st.sync_jobs.set(SyncWorker::start(st, sync_ran));
    let _ = st.fetch_jobs.set(Fetcher::start(st, fetched));
}

/// The watcher first, so nothing that changes during the catch-up is missed; then the catch-up (`spawn_launch_work`)
/// and the rescans on a timer, for a folder on a network volume. After a wake or a volume mount, on a thread of its own:
/// the drafts waiting in memory are tried again, the watcher is replaced and the folder scanned, and OCR sweeps again
/// (`watch::after_wake`). `notes_changed` hears of each change, off the UI thread, and of the drafts tried again.
pub fn start_watching(st: &Arc<AppState>, notes_changed: impl Fn() + Send + Clone + 'static) {
    watch_with(st, notes_changed, platform::on_wake_or_mount);
}

/// `start_watching`, with `on_wake` taking what a wake or a volume mount runs (a test keeps it, and runs it). That holds
/// the state weakly: once the app's state is gone a wake does nothing. Returns the launch work's thread.
fn watch_with(st: &Arc<AppState>, notes_changed: impl Fn() + Send + Clone + 'static, on_wake: impl FnOnce(Box<dyn Fn()>)) -> JoinHandle<()> {
    watch::start(st, notes_changed.clone());
    let launch = watch::spawn_launch_work(st.clone(), notes_changed.clone());
    watch::spawn_rescans(st, watch::RESCAN_EVERY, notes_changed.clone());
    let weak = Arc::downgrade(st);
    on_wake(Box::new(move || {
        let Some(st) = weak.upgrade() else { return };
        let notes_changed = notes_changed.clone();
        let retried = notes_changed.clone();
        std::thread::spawn(move || watch::after_wake(&st, retried, notes_changed));
    }));
    launch
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_app::service::{self, Unsaved};
    use notrino_app::stall::time_limit;
    use notrino_core::drafts::DraftMode;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// What a wake or a volume mount runs (`watch_with`).
    type Wake = Box<dyn Fn()>;

    /// Waits for a message on `rx` after which `done` holds, while `write(0)`, `write(1)`, … run 250 ms apart, or
    /// panics with `what`. A message from anything else (a rescan, an earlier write's event) goes by. A write is
    /// repeated until it is heard: FSEvents loses events before fseventsd has taken a new stream on, and while other
    /// processes churn files. A busy fseventsd delivers tens of seconds late (up to 98 s was seen): the wait is the
    /// shared watcher tests' 120 s, times `NOTRINO_TIME_SCALE`.
    fn heard<T>(rx: &mpsc::Receiver<T>, write: impl Fn(usize), done: impl Fn() -> bool, what: &str) {
        let deadline = Instant::now() + time_limit(120_000);
        for i in 0.. {
            write(i);
            if rx.recv_timeout(Duration::from_millis(250)).is_ok() && done() {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: nothing after {:?}", time_limit(120_000));
        }
    }

    /// A note written by hand once the launch's catch-up is done reaches `notes_changed`, through the watcher, once the
    /// index lists it. A wake writes the drafts waiting in memory, and `notes_changed` hears of it once they are.
    #[test]
    fn a_note_written_from_outside_reaches_notes_changed() {
        let d = tempfile::tempdir().unwrap();
        let st = Arc::new(AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap());
        // Each call sends whether the test had a draft waiting by then, and how many wait (read after that).
        let (tx, rx) = mpsc::channel();
        let (weak, pushed) = (Arc::downgrade(&st), Arc::new(AtomicBool::new(false)));
        let p = pushed.clone();
        let woken: Rc<RefCell<Option<Wake>>> = Rc::default();
        let w = woken.clone();
        let launch = watch_with(
            &st,
            move || {
                let after = p.load(Ordering::SeqCst);
                let _ = tx.send((after, weak.upgrade().map(|st| st.unsaved.lock().unwrap().len())));
            },
            move |f| *w.borrow_mut() = Some(f),
        );
        // The catch-up is done, and what it told is gone: what comes now, the watcher brings.
        launch.join().unwrap();
        while rx.try_recv().is_ok() {}
        let listed = || service::search_logic(&st, "walrus", 5).unwrap().len() == 1;
        heard(&rx, |i| std::fs::write(d.path().join("idea.md"), format!("walrus {i}\n")).unwrap(), listed, "not told of the note");

        st.unsaved.lock().unwrap().push(Unsaved { text: "waiting".into(), target: None, mode: DraftMode::New, base_hash: None });
        pushed.store(true, Ordering::SeqCst);
        (woken.borrow().as_ref().expect("a wake observer"))();
        let deadline = Instant::now() + time_limit(10_000);
        while rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("not told of the drafts tried again") != (true, Some(0)) {}
        assert!(service::list_drafts_logic(&st).unwrap().iter().any(|x| x.text.trim() == "waiting"));
    }
}

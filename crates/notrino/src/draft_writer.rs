//! The draft writer (spec §5): the panel's 300 ms draft autosave hands its text over (`service::hand_draft_logic`) and
//! this writes it, on a thread of its own, `notrino-drafts`, so typing never waits on a draft write.
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::Duration;

use crate::appstate::AppState;
use crate::service::{self, Kept};

/// Where the writer's thread sends where each write landed (`DraftWriter::set_report`).
type Report = Arc<dyn Fn(Kept) + Send + Sync>;

/// Writes the current draft handed over (`Drafts::hand_current`, `hand_clear`) off the window's thread: a hand wakes
/// it, and it writes the latest text handed (`service::write_handed_logic`), so text handed while a write runs is
/// written once that write is done, and only the latest. It is not the I/O worker: a notes folder that stops answering
/// never holds a draft up. Until it is started (`start`), a hand writes on the caller's thread (`inline`).
pub struct DraftWriter {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// A hand came, a run ended, or the writer was dropped.
    changed: Condvar,
    report: Mutex<Report>,
}

#[derive(Default)]
struct State {
    /// The thread runs (`start`).
    started: bool,
    /// A hand came since the thread's last run began.
    handed: bool,
    /// The thread is in a run: writing, then reporting.
    running: bool,
    /// The writer was dropped (with its state): the thread ends.
    closed: bool,
}

/// Poison-tolerant: a write that panicked must not wedge the writer.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl DraftWriter {
    /// A writer with no thread: each hand writes on the caller's thread, and gives back where it landed before it
    /// returns (`hand`). `AppState::open_at` makes this one, so test rigs write as the window's thread did; `app::run`
    /// starts it (`start`).
    pub fn inline() -> DraftWriter {
        let shared = Shared { state: Mutex::default(), changed: Condvar::new(), report: Mutex::new(Arc::new(|_| {})) };
        DraftWriter { shared: Arc::new(shared) }
    }

    /// Starts the thread, `notrino-drafts`: from now on a hand wakes it. It holds `st` weakly, and ends once the state
    /// is gone. Starting it again does nothing.
    pub fn start(&self, st: &Arc<AppState>) {
        {
            let mut s = lock(&self.shared.state);
            if s.started {
                return;
            }
            s.started = true;
        }
        let (shared, st) = (self.shared.clone(), Arc::downgrade(st));
        // As `thread::spawn` would: a process that can't start a thread can't run the app.
        thread::Builder::new().name("notrino-drafts".into()).spawn(move || work(&shared, &st)).expect("start the draft writer's thread");
    }

    /// Writes what `st.drafts` was handed. Started, it wakes the thread and returns at once (`None`): the thread writes
    /// once for every hand since its last run began, then reports (`set_report`). Inline (not started), it writes here
    /// (`service::write_handed_logic`) and gives back where it landed: the caller reports it.
    pub fn hand(&self, st: &AppState) -> Option<Kept> {
        let mut s = lock(&self.shared.state);
        if !s.started {
            drop(s);
            return service::write_handed_logic(st);
        }
        s.handed = true;
        self.shared.changed.notify_all();
        None
    }

    /// Where the thread sends where each of its writes landed, on its own thread (the app's goes through the event loop
    /// to the panel: `Ctl::draft_report`). None until set.
    pub fn set_report(&self, f: impl Fn(Kept) + Send + Sync + 'static) {
        *lock(&self.shared.report) = Arc::new(f);
    }

    /// Waits until nothing is handed or being written, at most `wait` (Quit). False when it gave up.
    pub fn flush(&self, wait: Duration) -> bool {
        let s = lock(&self.shared.state);
        let busy = |s: &mut State| s.handed || s.running;
        let (mut s, _) = self.shared.changed.wait_timeout_while(s, wait, busy).unwrap_or_else(|e| e.into_inner());
        !busy(&mut s)
    }
}

impl Drop for DraftWriter {
    fn drop(&mut self) {
        lock(&self.shared.state).closed = true;
        self.shared.changed.notify_all();
    }
}

/// The thread: waits for a hand, then runs once for all the hands since (`write_handed_logic`) and reports, until the
/// writer is dropped or the state is gone. A run that panics is logged; the thread goes on.
fn work(shared: &Shared, st: &Weak<AppState>) {
    loop {
        {
            let s = lock(&shared.state);
            let mut s = shared.changed.wait_while(s, |s| !s.handed && !s.closed).unwrap_or_else(|e| e.into_inner());
            if s.closed {
                return;
            }
            s.handed = false;
            s.running = true;
        }
        let Some(state) = st.upgrade() else { return };
        let ran = panic::catch_unwind(AssertUnwindSafe(|| {
            if let Some(kept) = service::write_handed_logic(&state) {
                let report = lock(&shared.report).clone();
                report(kept);
            }
        }));
        if ran.is_err() {
            log::error!("a draft write panicked");
        }
        // The state may go here, on this thread: its writer's drop then ends the loop.
        drop(state);
        lock(&shared.state).running = false;
        shared.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn state() -> (tempfile::TempDir, Arc<AppState>) {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, Arc::new(st))
    }

    /// The current draft as written, `None` when there is none.
    fn current(st: &AppState) -> Option<String> {
        std::fs::read_to_string(st.drafts_dir().join("draft.md")).ok()
    }

    /// How many times the writer reported (`set_report`).
    fn reports(w: &DraftWriter) -> Arc<AtomicUsize> {
        let n = Arc::new(AtomicUsize::new(0));
        let m = n.clone();
        w.set_report(move |_| {
            m.fetch_add(1, Ordering::SeqCst);
        });
        n
    }

    /// The test rigs' writer (`inline`): a hand writes on the caller's thread, and where it landed comes back from the
    /// hand itself, before it returns (the caller reports it, as an autosave written there did); none goes to the report.
    #[test]
    fn an_inline_writer_writes_and_reports_before_hand_returns() {
        let (_d, st) = state();
        let n = reports(&st.draft_writer);
        let kept = service::hand_draft_logic(&st, "typing", None, None, None);
        assert!(matches!(kept, Some(Kept::Folder)), "{kept:?}");
        assert!(current(&st).is_some_and(|c| c.contains("typing")));
        assert_eq!(n.load(Ordering::SeqCst), 0, "the caller has it");
        assert!(st.draft_writer.flush(Duration::ZERO), "nothing is left to write");
    }

    /// The real writer (`start`): hands made while a write is held are written once, the latest text, and reported once
    /// (twice at most, when the thread begins a run between two hands).
    #[test]
    fn many_hands_while_a_write_is_held_write_once() {
        let (_d, st) = state();
        st.draft_writer.start(&st);
        let n = reports(&st.draft_writer);
        let hold = st.drafts.hold_writes();
        for text in ["one", "two", "three", "four", "five"] {
            assert!(service::hand_draft_logic(&st, text, None, None, None).is_none(), "the thread reports it");
        }
        assert_eq!(current(&st), None, "held");
        drop(hold);
        assert!(st.draft_writer.flush(Duration::from_millis(1500)));
        let n = n.load(Ordering::SeqCst);
        assert!((1..=2).contains(&n), "{n} reports");
        assert!(current(&st).is_some_and(|c| c.contains("five")));
    }

    /// `flush` waits until nothing is handed or being written, at most its limit: false when it gave up.
    #[test]
    fn flush_waits_for_the_write_and_gives_up_at_its_limit() {
        let (_d, st) = state();
        st.draft_writer.start(&st);
        let hold = st.drafts.hold_writes();
        service::hand_draft_logic(&st, "typing", None, None, None);
        assert!(!st.draft_writer.flush(Duration::from_millis(20)), "held");
        drop(hold);
        assert!(st.draft_writer.flush(Duration::from_millis(1500)));
        assert!(current(&st).is_some_and(|c| c.contains("typing")));
    }
}

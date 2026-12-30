//! The UI toolkit's event loop, as the shared code reaches it (`UiLoop`): a hop onto the UI thread from any thread
//! (`post`), and timers on it (`once`, `timer`). Each app gives its toolkit's; tests turn a `ManualLoop` by hand.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// The UI toolkit's event loop, as the shared code uses it.
pub trait UiLoop: Send + Sync + 'static {
    /// Runs `f` on the UI thread at the loop's next turn. From any thread. Dropped unrun once the loop has ended.
    fn post(&self, f: Box<dyn FnOnce() + Send>);
    /// Runs `f` once on the UI thread after `after`. UI thread only. It can't be called off.
    fn once(&self, after: Duration, f: Box<dyn FnOnce()>);
    /// Runs `f` on the UI thread after `every`, and again each `every` when `repeat`, until the guard drops. UI thread
    /// only. A loop that stalls past several periods may run the ones it missed each (`ManualLoop` does) or once,
    /// starting the next period then (a toolkit's may): a caller doesn't count firings.
    fn timer(&self, repeat: bool, every: Duration, f: Box<dyn FnMut()>) -> TimerGuard;
    /// The time the loop's timers count by: the system's, unless the loop keeps its own (a test's, which moves only as
    /// the test turns it). UI thread only, where the loop keeps its own.
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The event loop as a module that needs it is given it, shared.
pub type Ui = Arc<dyn UiLoop>;

/// Stops its timer when dropped.
#[must_use = "the timer stops when its guard drops"]
pub struct TimerGuard(#[allow(dead_code, reason = "kept for its drop, which stops the timer")] Box<dyn std::any::Any>);

impl TimerGuard {
    /// A guard holding `keep` until it drops: whatever stops the timer when it drops (the toolkit's timer itself).
    pub fn new(keep: impl std::any::Any) -> TimerGuard {
        TimerGuard(Box::new(keep))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use manual::ManualLoop;

#[cfg(any(test, feature = "test-support"))]
mod manual {
    use super::{TimerGuard, Ui, UiLoop};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::{Rc, Weak};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::thread::{self, ThreadId};
    use std::time::{Duration, Instant};

    /// A loop a test turns by hand: its clock moves only by `advance`, which runs the timers due by then and then what
    /// was posted; `run_posted` runs only what was posted. Both run on the thread that made it, as its timers do.
    /// Shared across threads (a worker posts to it), it keeps its timers, which aren't `Send`, on that thread
    /// (`CLOCKS`), and only their number.
    pub struct ManualLoop {
        maker: ThreadId,
        id: u64,
        /// Its time zero, for `now`.
        start: Instant,
        posted: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    }

    /// What a timer runs: once (`once`), or each time it is due while its guard lives (`timer`; `repeat` its period).
    enum Run {
        Once(Box<dyn FnOnce()>),
        Each { f: Box<dyn FnMut()>, repeat: Option<Duration>, guard: Weak<()> },
    }

    struct Timer {
        due: Duration,
        /// Its place among timers due at the same time: the one set first runs first.
        seq: u64,
        run: Run,
    }

    /// A loop's time since it was made, and its timers.
    #[derive(Default)]
    struct Clock {
        now: Duration,
        seq: u64,
        timers: Vec<Timer>,
    }

    impl Clock {
        fn add(&mut self, due: Duration, run: Run) {
            self.seq += 1;
            self.timers.push(Timer { due, seq: self.seq, run });
        }

        /// Takes the timer due first by `end`, if any, and moves the time to when it is due.
        fn take_due(&mut self, end: Duration) -> Option<Timer> {
            let i = (0..self.timers.len()).filter(|&i| self.timers[i].due <= end).min_by_key(|&i| (self.timers[i].due, self.timers[i].seq))?;
            let t = self.timers.swap_remove(i);
            self.now = t.due;
            Some(t)
        }
    }

    thread_local! {
        /// Each manual loop's clock, by its number, on the thread that made the loop.
        static CLOCKS: RefCell<HashMap<u64, Clock>> = RefCell::default();
    }

    static IDS: AtomicU64 = AtomicU64::new(0);

    impl ManualLoop {
        /// A loop at time zero with nothing due or posted, turned on this thread.
        pub fn new() -> Arc<ManualLoop> {
            let id = IDS.fetch_add(1, Ordering::Relaxed);
            CLOCKS.with(|c| c.borrow_mut().insert(id, Clock::default()));
            Arc::new(ManualLoop { maker: thread::current().id(), id, start: Instant::now(), posted: Mutex::default() })
        }

        /// This loop, as a module takes it.
        pub fn ui(self: &Arc<Self>) -> Ui {
            self.clone()
        }

        /// Lets `d` pass: runs here, in due order, each `once` and `timer` due within it (a repeating one once per
        /// period), then what was posted.
        pub fn advance(&self, d: Duration) {
            let end = self.clock(|c| c.now + d);
            // No borrow is held while a timer runs, nor while one is dropped: either may set another.
            while let Some(t) = self.clock(|c| c.take_due(end)) {
                match t.run {
                    Run::Once(f) => f(),
                    Run::Each { mut f, repeat, guard } => {
                        if guard.strong_count() == 0 {
                            continue;
                        }
                        f();
                        if let (Some(every), true) = (repeat, guard.strong_count() > 0) {
                            self.clock(|c| c.add(t.due + every, Run::Each { f, repeat, guard }));
                        }
                    }
                }
            }
            self.clock(|c| c.now = end);
            self.run_posted();
        }

        /// Runs what other threads posted, here, oldest first, and what that posts meanwhile.
        pub fn run_posted(&self) {
            self.on_maker();
            loop {
                let next = {
                    let mut q = self.posted();
                    (!q.is_empty()).then(|| q.remove(0))
                };
                let Some(f) = next else { break };
                f();
            }
        }

        fn posted(&self) -> MutexGuard<'_, Vec<Box<dyn FnOnce() + Send>>> {
            self.posted.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn on_maker(&self) {
            assert_eq!(thread::current().id(), self.maker, "a manual loop runs on the thread that made it");
        }

        /// `f` on this loop's clock.
        fn clock<R>(&self, f: impl FnOnce(&mut Clock) -> R) -> R {
            self.on_maker();
            CLOCKS.with(|c| f(c.borrow_mut().entry(self.id).or_default()))
        }
    }

    impl UiLoop for ManualLoop {
        fn post(&self, f: Box<dyn FnOnce() + Send>) {
            self.posted().push(f);
        }

        fn once(&self, after: Duration, f: Box<dyn FnOnce()>) {
            self.clock(|c| c.add(c.now + after, Run::Once(f)));
        }

        /// A repeating one needs a period: it would come due forever within one `advance`.
        fn timer(&self, repeat: bool, every: Duration, f: Box<dyn FnMut()>) -> TimerGuard {
            assert!(!(repeat && every.is_zero()), "a repeating timer needs a period");
            let guard = Rc::new(());
            let run = Run::Each { f, repeat: repeat.then_some(every), guard: Rc::downgrade(&guard) };
            self.clock(|c| c.add(c.now + every, run));
            TimerGuard::new(guard)
        }

        /// Its time zero, when it was made, plus the time `advance` let pass (inside a timer, the time it was due).
        fn now(&self) -> Instant {
            self.start + self.clock(|c| c.now)
        }
    }

    impl Drop for ManualLoop {
        /// Its timers go with it, dropped after its clock is let go (one may hold another loop). Dropped on another
        /// thread (a worker's post was the last), they go when the thread that made it ends.
        fn drop(&mut self) {
            let clock = CLOCKS.try_with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.remove(&self.id))).ok().flatten();
            drop(clock);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn once_fires_when_its_time_has_passed() {
        let (l, n) = (ManualLoop::new(), Rc::new(Cell::new(0)));
        let c = n.clone();
        l.ui().once(Duration::from_millis(100), Box::new(move || c.set(c.get() + 1)));
        l.advance(Duration::from_millis(99));
        assert_eq!(n.get(), 0);
        l.advance(Duration::from_millis(1));
        l.advance(Duration::from_secs(10));
        assert_eq!(n.get(), 1);
    }

    #[test]
    fn a_repeating_timer_fires_each_period_until_its_guard_drops() {
        let (l, n) = (ManualLoop::new(), Rc::new(Cell::new(0)));
        let c = n.clone();
        let guard = l.ui().timer(true, Duration::from_secs(1), Box::new(move || c.set(c.get() + 1)));
        l.advance(Duration::from_millis(3500));
        assert_eq!(n.get(), 3);
        drop(guard);
        l.advance(Duration::from_secs(5));
        assert_eq!(n.get(), 3);
    }

    /// A manual loop's clock moves only by `advance`; inside a timer it reads the time the timer was due.
    #[test]
    fn a_manual_loops_clock_is_its_own() {
        let l = ManualLoop::new();
        let zero = l.now();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(l.now(), zero, "real time doesn't move it");
        let seen = Rc::new(Cell::new(None));
        let (s, ui) = (seen.clone(), l.ui());
        l.ui().once(Duration::from_millis(100), Box::new(move || s.set(Some(ui.now()))));
        l.advance(Duration::from_millis(250));
        assert_eq!(seen.get(), Some(zero + Duration::from_millis(100)));
        assert_eq!(l.now(), zero + Duration::from_millis(250));
    }

    #[test]
    fn a_post_from_another_thread_runs_here_on_run_posted() {
        let l = ManualLoop::new();
        let (ui, hit) = (l.ui(), Arc::new(AtomicBool::new(false)));
        let h = hit.clone();
        std::thread::spawn(move || ui.post(Box::new(move || h.store(true, Ordering::SeqCst)))).join().unwrap();
        assert!(!hit.load(Ordering::SeqCst));
        l.run_posted();
        assert!(hit.load(Ordering::SeqCst));
    }
}

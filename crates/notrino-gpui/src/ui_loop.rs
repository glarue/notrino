//! The shared code's event loop (`notrino_app::uiloop`) on GPUI: a hop onto the UI thread through the job channel
//! (`dispatch::post`), timers as GPUI foreground tasks, and GPUI's clock.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::AsyncApp;
use notrino_app::uiloop::{TimerGuard, Ui, UiLoop};

use crate::dispatch;

/// `UiLoop` on GPUI. `post` goes through `dispatch::post`. `once` and `timer` are UI-thread only: they spawn on the app
/// handle `install` keeps in a thread-local (a GPUI foreground task that awaits the executor's timer), and panic off
/// that thread. `timer`'s guard holds the task; dropping it stops the timer.
pub struct GpuiLoop;

thread_local! {
    /// The app `once` and `timer` spawn on: `install`'s, on the UI thread.
    static APP: RefCell<Option<AsyncApp>> = const { RefCell::new(None) };
}

/// The app's handle, on the UI thread. Panics elsewhere.
fn app() -> AsyncApp {
    APP.with(|a| a.borrow().clone()).expect("UiLoop::once and timer run on the UI thread, after ui_loop::install")
}

impl UiLoop for GpuiLoop {
    fn post(&self, f: Box<dyn FnOnce() + Send>) {
        dispatch::post(f);
    }

    fn once(&self, after: Duration, f: Box<dyn FnOnce()>) {
        let app = app();
        // Counted from now, not from the task's first turn.
        let due = app.background_executor().timer(after);
        app.foreground_executor()
            .spawn(async move {
                due.await;
                f();
            })
            .detach();
    }

    /// A repeating one needs a period: a zero one would never let the UI thread go. After a stall it runs once, and
    /// starts the next period then.
    fn timer(&self, repeat: bool, every: Duration, mut f: Box<dyn FnMut()>) -> TimerGuard {
        assert!(!(repeat && every.is_zero()), "a repeating timer needs a period");
        let app = app();
        let clock = app.background_executor().clone();
        let mut due = clock.timer(every);
        let task = app.foreground_executor().spawn(async move {
            loop {
                due.await;
                f();
                if !repeat {
                    break;
                }
                due = clock.timer(every);
            }
        });
        TimerGuard::new(task)
    }

    /// The clock the timers count by: the system's, or a GPUI test's, which moves as the test advances it. The system's
    /// before `install`.
    fn now(&self) -> Instant {
        APP.with(|a| a.borrow().as_ref().map(|a| a.background_executor().now())).unwrap_or_else(Instant::now)
    }
}

/// Keeps the app's handle for `once` and `timer`, on this thread (the UI thread). Once, before either is used.
pub fn install(cx: &mut gpui::App) {
    APP.with(|a| *a.borrow_mut() = Some(cx.to_async()));
}

/// GPUI's event loop, for the shared code.
pub fn ui() -> Ui {
    Arc::new(GpuiLoop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::{self, Queue};
    use notrino_app::shell::fakes::FakeHost;
    use notrino_app::shell::Shell;
    use notrino_core::WindowBehavior;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    #[gpui::test]
    fn a_post_from_another_thread_runs_on_the_ui_thread(cx: &mut gpui::TestAppContext) {
        let _alone = dispatch::exclusive();
        // A real thread wakes the job task: GPUI's test scheduler allows that once parking is.
        cx.executor().allow_parking();
        cx.update(install);
        let rx = dispatch::install();
        let queue = Queue::new(Shell::new(WindowBehavior::Normal), FakeHost::default(), |_| {});
        let _jobs = cx.foreground_executor().spawn(dispatch::run_jobs(rx, queue));
        cx.run_until_parked(); // the job task waits on the channel
        let (hit, saw) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
        let (h, s) = (hit.clone(), saw.clone());
        let ui = ui();
        std::thread::spawn(move || {
            ui.post(Box::new(move || {
                *s.lock().unwrap() = Some(std::thread::current().id());
                h.store(true, Ordering::SeqCst);
            }))
        })
        .join()
        .unwrap();
        cx.run_until_parked();
        assert!(hit.load(Ordering::SeqCst), "the post ran");
        assert_eq!(*saw.lock().unwrap(), Some(std::thread::current().id()), "on the test's thread");
    }

    #[gpui::test]
    fn once_runs_after_its_delay_and_a_dropped_timer_stops(cx: &mut gpui::TestAppContext) {
        cx.update(install);
        let ran = Rc::new(Cell::new(false));
        let r = ran.clone();
        ui().once(Duration::from_millis(50), Box::new(move || r.set(true)));
        cx.executor().advance_clock(Duration::from_millis(49));
        assert!(!ran.get(), "not at 49 ms");
        cx.executor().advance_clock(Duration::from_millis(1));
        assert!(ran.get(), "at 50 ms");
        let n = Rc::new(Cell::new(0));
        let c = n.clone();
        let guard = ui().timer(true, Duration::from_millis(10), Box::new(move || c.set(c.get() + 1)));
        cx.executor().advance_clock(Duration::from_millis(30));
        assert_eq!(n.get(), 3, "after 30 ms");
        drop(guard);
        cx.executor().advance_clock(Duration::from_millis(100));
        assert_eq!(n.get(), 3, "stopped");
    }

    /// The timers' clock: in a test it moves only as the test advances it.
    #[gpui::test]
    fn now_is_the_executors_clock(cx: &mut gpui::TestAppContext) {
        cx.update(install);
        let zero = ui().now();
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(ui().now(), zero);
        cx.executor().advance_clock(Duration::from_millis(300));
        assert_eq!(ui().now(), zero + Duration::from_millis(300));
    }
}

//! The Slint app's side of the UI loop seam (`notrino_app::uiloop`): Slint's event loop and timers.

use std::sync::Arc;
use std::time::Duration;

use notrino_app::uiloop::{TimerGuard, Ui, UiLoop};

/// Slint's event loop. It keeps nothing: each call goes straight to Slint.
struct SlintLoop;

impl UiLoop for SlintLoop {
    fn post(&self, f: Box<dyn FnOnce() + Send>) {
        // An error once the loop has ended: `f` is dropped unrun.
        let _ = slint::invoke_from_event_loop(f);
    }

    fn once(&self, after: Duration, f: Box<dyn FnOnce()>) {
        slint::Timer::single_shot(after, f);
    }

    fn timer(&self, repeat: bool, every: Duration, f: Box<dyn FnMut()>) -> TimerGuard {
        let t = slint::Timer::default();
        t.start(if repeat { slint::TimerMode::Repeated } else { slint::TimerMode::SingleShot }, every, f);
        TimerGuard::new(t)
    }
}

/// Slint's event loop, for the shared code.
pub fn ui() -> Ui {
    Arc::new(SlintLoop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn the_slint_loop_fires_on_slints_clock() {
        i_slint_backend_testing::init_no_event_loop();
        let n = Rc::new(Cell::new(0));
        let c = n.clone();
        ui().once(Duration::from_millis(100), Box::new(move || c.set(c.get() + 1)));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(150));
        assert_eq!(n.get(), 1);
    }

    /// A repeating timer fires each period until its guard drops; a single-shot one fires once. Each guard keeps its
    /// timer running.
    #[test]
    fn a_slint_timer_repeats_or_not_and_stops_with_its_guard() {
        i_slint_backend_testing::init_no_event_loop();
        let (each, one) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (e, o) = (each.clone(), one.clone());
        let repeating = ui().timer(true, Duration::from_secs(1), Box::new(move || e.set(e.get() + 1)));
        let single = ui().timer(false, Duration::from_secs(1), Box::new(move || o.set(o.get() + 1)));
        for n in 1..=3 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
            assert_eq!((each.get(), one.get()), (n, 1), "after {n} s");
        }
        drop(repeating);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(2));
        assert_eq!((each.get(), one.get()), (3, 1), "stopped");
        drop(single);
    }
}

//! The stall tests' harness (phase 2, spec §1): a call is timed while a stall is held (an index write, the notes
//! folder, a draft write), and must return within `BOUND`. `off_thread` is the spec's form: the call runs on a helper
//! thread, and the test lets the stall go after `BOUND`. `on_window` is for calls bound to the window's thread (`Rc`
//! controllers): the call runs here, and a helper thread holds the stall and lets it go when the call returns or
//! `BOUND` passes. The bound is the same. Each prints `stall <name>: <ms> ms` and panics when the call took over
//! `BOUND`. With `NOTRINO_STALL_MEASURE=1` the stall is kept up to `STALL` instead, so the printed number is the real
//! wait.
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) use notrino_core::seams::{BOUND, STALL};

/// How long a stall is kept while the call hasn't returned: `STALL` when measuring, else `BOUND`.
fn kept() -> Duration {
    if std::env::var_os("NOTRINO_STALL_MEASURE").is_some_and(|v| v == "1") {
        STALL
    } else {
        bound()
    }
}

/// `BOUND` scaled by `NOTRINO_TIME_SCALE`.
pub(crate) fn bound() -> Duration {
    time_limit(BOUND.as_millis() as u64)
}

/// Prints how long the call `name` took, and panics when that is over `BOUND`.
fn report(name: &str, took: Duration) {
    println!("stall {name}: {} ms", took.as_millis());
    let bound = bound();
    assert!(took <= bound, "{name} took {} ms with the stall held; the bound is {} ms", took.as_millis(), bound.as_millis());
}

/// Holds the stall `make_stall` makes (here) while `call` runs on a helper thread, timed from its start; lets the
/// stall go once `call` returns or `BOUND` passes (`STALL` when measuring), then reports (`report`). Returns what
/// `call` returned.
pub(crate) fn off_thread<S, R: Send>(name: &str, make_stall: impl FnOnce() -> S, call: impl FnOnce() -> R + Send) -> R {
    let stall = make_stall();
    let (took, r) = std::thread::scope(|sc| {
        let (done, returned) = mpsc::channel::<()>();
        let start = Instant::now();
        let run = sc.spawn(move || {
            let r = call();
            let took = start.elapsed();
            let _ = done.send(());
            (took, r)
        });
        let _ = returned.recv_timeout(kept());
        drop(stall);
        run.join().unwrap_or_else(|p| std::panic::resume_unwind(p))
    });
    report(name, took);
    r
}

/// Runs `call` here, timed, while a helper thread holds the stall `make_stall` makes (there): it lets the stall go
/// once `call` returns or `BOUND` passes from its start (`STALL` when measuring). Then reports (`report`). Returns what
/// `call` returned.
pub(crate) fn on_window<S, R>(name: &str, make_stall: impl FnOnce() -> S + Send, call: impl FnOnce() -> R) -> R {
    let (took, r) = std::thread::scope(|sc| {
        let (held, stalled) = mpsc::channel::<()>();
        let (started, start_seen) = mpsc::channel::<()>();
        let (done, returned) = mpsc::channel::<()>();
        let keeper = sc.spawn(move || {
            let stall = make_stall();
            let _ = held.send(());
            // From the call's start, so a stall that holds it lasts the whole time.
            if start_seen.recv().is_ok() {
                let _ = returned.recv_timeout(kept());
            }
            drop(stall);
        });
        stalled.recv().expect("the stall is held");
        let start = Instant::now();
        let _ = started.send(());
        let r = call();
        let took = start.elapsed();
        let _ = done.send(());
        keeper.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
        (took, r)
    });
    report(name, took);
    r
}

/// The factor CI sets in `NOTRINO_TIME_SCALE` so a shared runner's slower clock doesn't fail a wall-clock limit: a whole
/// number of 1 or more, else 1 (unset, empty, junk, 0). Pure, so a test needn't touch the process environment.
fn time_scale_from(var: Option<&str>) -> u64 {
    var.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n >= 1).unwrap_or(1)
}

/// A wall-clock limit of `ms` milliseconds, times `NOTRINO_TIME_SCALE` (1 when unset). Every test that asserts a measured
/// time against a constant goes through this; waits and inputs to the code under test don't.
pub fn time_limit(ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(ms.saturating_mul(time_scale_from(std::env::var("NOTRINO_TIME_SCALE").ok().as_deref())))
}

#[cfg(test)]
mod time_limit_tests {
    use super::*;

    #[test]
    fn the_scale_is_one_unless_the_variable_says_more() {
        assert_eq!(time_scale_from(None), 1);
        assert_eq!(time_scale_from(Some("3")), 3);
        assert_eq!(time_scale_from(Some(" 3 ")), 3);
        for bad in ["", "junk", "0", "-2", "1.5"] {
            assert_eq!(time_scale_from(Some(bad)), 1, "{bad:?}");
        }
    }
}

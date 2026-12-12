//! What the stall tests in both crates share (spec §1): the stall each one injects and the bound each call must keep.
//! The seams that inject the stalls sit beside what they stall: `fsutil::hold_folder`, `Index::begin_held_write` and
//! `Drafts::hold_writes`. Compiled for this crate's tests and with the `test-seams` feature (the app's tests).
use std::path::Path;
use std::time::{Duration, Instant};

use crate::fsutil::folder_waiters;

/// The longest a call under test may take while a stall is held.
pub const BOUND: Duration = Duration::from_millis(300);

/// The stall a test holds when measuring (`NOTRINO_STALL_MEASURE=1`), so the printed wait is the real one. Otherwise
/// the stall ends at `BOUND`.
pub const STALL: Duration = Duration::from_secs(3);

/// Waits up to `BOUND` for a thread to be stuck in the held notes folder `root` (`fsutil::folder_waiters`); whether
/// one is. The §3 tests then look at the index lock that thread may hold.
pub fn stuck_in_folder(root: &Path) -> bool {
    let until = Instant::now() + BOUND;
    while folder_waiters(root) < 1 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    folder_waiters(root) == 1
}

//! A test process's memory as the system counts what it can't reclaim: its physical footprint. macOS only. Shared by the
//! targets that measure it, each with `#[path = "common/footprint.rs"] mod footprint;` (cargo doesn't make
//! `tests/common/` a target of its own).

use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// `task_vm_info` up to its rev 3 ledgers.
#[repr(C)]
#[derive(Default)]
struct TaskVmInfo {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    /// `resident_size` to `compressed_lifetime`.
    sizes: [u64; 16],
    phys_footprint: u64,
    min_address: u64,
    max_address: u64,
    ledger_phys_footprint_peak: i64,
    ledgers: [i64; 20],
}

extern "C" {
    static mach_task_self_: u32;
    fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

const TASK_VM_INFO: i32 = 22;

/// The process's physical footprint, bytes.
pub fn footprint() -> u64 {
    let mut info = TaskVmInfo::default();
    let mut count = (std::mem::size_of::<TaskVmInfo>() / 4) as u32;
    // SAFETY: `info` is `count` natural_t long, laid out as the kernel's rev 3 `task_vm_info`.
    let kr = unsafe { task_info(mach_task_self_, TASK_VM_INFO, (&mut info as *mut TaskVmInfo).cast(), &mut count) };
    assert_eq!(kr, 0, "task_info");
    info.phys_footprint
}

/// Samples the footprint every 200 µs on a thread of its own, keeping the highest since `reset`.
pub struct Peak {
    max: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Peak {
    pub fn start() -> Peak {
        let (max, stop) = (Arc::new(AtomicU64::new(footprint())), Arc::new(AtomicBool::new(false)));
        let (m, s) = (max.clone(), stop.clone());
        thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                m.fetch_max(footprint(), Ordering::SeqCst);
                thread::sleep(Duration::from_micros(200));
            }
        });
        Peak { max, stop }
    }

    pub fn reset(&self) {
        self.max.store(footprint(), Ordering::SeqCst);
    }

    pub fn get(&self) -> u64 {
        self.max.load(Ordering::SeqCst).max(footprint())
    }
}

impl Drop for Peak {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// The run to measure in, when this process can't: this same binary under `MallocLargeCache=0`, or `None` when this
/// process already has it. The app runs with it (set by `scripts/lib/bundle.sh`), so freed large blocks go back to the
/// system at once instead of being cached. libmalloc reads it only at process start.
pub fn measuring_run() -> Option<Command> {
    std::env::var_os("MallocLargeCache").is_none().then(|| {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.env("MallocLargeCache", "0");
        run
    })
}

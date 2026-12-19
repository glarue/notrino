//! One Nōtrino per user. The first launch owns a lock file in the config home and keeps it for the life of the process
//! (the OS lets go of it on any exit, a crash included). A second launch hands off to it, which opens Settings there as
//! opening Nōtrino again does, and exits; a relaunch waits up to [`RELAUNCH_WAIT`] for the old one to let go.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lock file's name in the config home.
pub const LOCK_FILE: &str = "instance.lock";
/// How long a relaunched Nōtrino waits for the old one to quit and let go of the lock.
pub const RELAUNCH_WAIT: Duration = Duration::from_secs(5);
/// The argument a relaunch starts the new Nōtrino with (`platform::relaunch_command`).
pub const RELAUNCHED_ARG: &str = "--relaunched";
/// How often [`claim`] tries the lock again while it waits.
const RETRY_EVERY: Duration = Duration::from_millis(100);

/// The lock file in the config home.
pub fn lock_path() -> PathBuf {
    notrino_core::config::home().join(LOCK_FILE)
}

/// The held lock: the open lock file. `main` keeps it for the life of the process.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// What [`claim`] found.
#[derive(Debug)]
pub enum Claim {
    /// This is the one Nōtrino.
    Owner(InstanceLock),
    /// Another process holds the lock, but the PID it wrote is gone: this one goes on, without the lock.
    TookOver,
    /// Another Nōtrino holds the lock: its PID, when the file says.
    Running(Option<u32>),
    /// The lock's folder or file couldn't be made or opened, or the file can't be locked at all (logged): this one goes
    /// on, without the lock.
    Unlocked,
}

/// Claims the lock file at `path`: makes its folder, opens or makes the file, and tries the lock every 100 ms until
/// `wait` is over (a zero `wait` tries once). The owner leaves its PID in the file as decimal text. Without the lock, the
/// holder's PID is read from the file: a known one that isn't `alive` is replaced by this one's (`TookOver`). A folder
/// or file that can't be made or opened never stops a launch: `Unlocked`, logged.
pub fn claim(path: &Path, wait: Duration, alive: impl Fn(u32) -> bool) -> Claim {
    let file = match open(path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("couldn't open the instance lock {}: {e}", path.display());
            return Claim::Unlocked;
        }
    };
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => {
                if let Err(e) = write_pid(&file) {
                    log::warn!("couldn't write this Nōtrino's PID in {}: {e}", path.display());
                }
                return Claim::Owner(InstanceLock { _file: file });
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => {
                log::warn!("couldn't lock {}: {e}", path.display());
                return Claim::Unlocked;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        std::thread::sleep(RETRY_EVERY.min(deadline - now));
    }
    let mut text = String::new();
    let pid = (&file).read_to_string(&mut text).ok().and_then(|_| parse_pid(&text));
    match pid {
        Some(p) if !alive(p) => {
            if let Err(e) = write_pid(&file) {
                log::warn!("couldn't write this Nōtrino's PID in {}: {e}", path.display());
            }
            Claim::TookOver
        }
        _ => Claim::Running(pid),
    }
}

/// Whether the lock file at `path` is held: by another Nōtrino when asked before this one's [`claim`] (a lock this
/// process holds counts too). The lock is tried once and, when it was free, let go at once. A missing file is never
/// made (nobody holds it), a PID is never written, and a file that can't be opened or locked at all counts as free, as
/// [`claim`] would go on then too.
pub fn held_elsewhere(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// Opens the lock file at `path`, or makes it and its folder; never empties it (the holder's PID is in it).
fn open(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

/// Replaces what the lock file holds with this process's PID.
fn write_pid(mut file: &File) -> io::Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    write!(file, "{}", std::process::id())
}

/// The PID in the lock file's `text`; none in an empty file (a holder that hasn't written it yet) or for a 0.
fn parse_pid(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|&p| p != 0)
}

/// Whether process `pid` exists. Unix: `kill(pid, 0)` succeeds or is refused (`EPERM`: another user's); a PID that
/// names no single process (0, or past `pid_t`) doesn't. Elsewhere true.
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = unix::pid_t(pid) else { return false };
        // SAFETY: signal 0 is never sent; `kill` only checks that `pid` exists and may be signaled.
        unsafe { libc::kill(pid, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Asks the running Nōtrino `pid` to do what opening it again does (`listen`). Unix: `kill(pid, SIGUSR1)`; a PID that
/// names no single process is `InvalidInput`, never signaled. Elsewhere `Unsupported`.
pub fn hand_off(pid: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        let Some(p) = unix::pid_t(pid) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{pid} names no single process")));
        };
        // SAFETY: plain `kill`.
        if unsafe { libc::kill(p, libc::SIGUSR1) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Calls `f` on a thread of its own (`notrino-handoff`) for each hand-off a later launch sends. Unix: a `SIGUSR1`
/// handler (with `SA_RESTART`) writes one byte to a pipe, and the thread calls `f` per byte read. A real handler, not
/// `sigwait`, so a signal that lands on any thread never ends the process. Call once: a second call is logged and does
/// nothing. Elsewhere a no-op.
pub fn listen(f: impl Fn() + Send + 'static) {
    #[cfg(unix)]
    unix::listen_on(&unix::HANDOFF, f);
    #[cfg(not(unix))]
    let _ = f;
}

/// Calls `f` on a thread of its own (`notrino-show`) for each `SIGUSR2`, as `listen` does for `SIGUSR1`: how the smoke
/// run shows the panel (`app::show_later`). `main` starts it only for a sandboxed run (`sandbox::trash_dir`). Call once:
/// a second call is logged and does nothing. Elsewhere a no-op.
pub fn listen_show(f: impl Fn() + Send + 'static) {
    #[cfg(unix)]
    unix::listen_on(&unix::SHOW, f);
    #[cfg(not(unix))]
    let _ = f;
}

#[cfg(unix)]
mod unix {
    use std::io::Read;
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    /// A signal `listen_on` hears: its handler writes one byte per signal to a pipe, which a thread reads.
    pub(super) struct Listener {
        signal: libc::c_int,
        /// The handler (`on_handoff`, `on_show`): it writes to this listener's `pipe`.
        handler: extern "C" fn(libc::c_int),
        /// The pipe's write end, for the handler: -1 until `listen_on` has made it.
        pipe: AtomicI32,
        started: AtomicBool,
        /// The thread's name.
        thread: &'static str,
        /// The listener's name in the log.
        what: &'static str,
        /// What is lost when it can't listen, in the log.
        lost: &'static str,
    }

    /// `SIGUSR1`: a later launch hands off to this one (`listen`).
    pub(super) static HANDOFF: Listener = Listener {
        signal: libc::SIGUSR1,
        handler: on_handoff,
        pipe: AtomicI32::new(-1),
        started: AtomicBool::new(false),
        thread: "notrino-handoff",
        what: "hand-off",
        lost: "a later launch won't open Settings here",
    };

    /// `SIGUSR2`: the smoke run shows the panel (`listen_show`).
    pub(super) static SHOW: Listener = Listener {
        signal: libc::SIGUSR2,
        handler: on_show,
        pipe: AtomicI32::new(-1),
        started: AtomicBool::new(false),
        thread: "notrino-show",
        what: "show",
        lost: "SIGUSR2 won't show the panel",
    };

    /// `pid` as a `pid_t` that names one process: 1 or more. (0 is the caller's process group, a negative one a group.)
    pub(super) fn pid_t(pid: u32) -> Option<libc::pid_t> {
        libc::pid_t::try_from(pid).ok().filter(|&p| p > 0)
    }

    pub(super) fn listen_on(l: &'static Listener, f: impl Fn() + Send + 'static) {
        let what = l.what;
        if l.started.swap(true, Ordering::SeqCst) {
            log::warn!("the {what} listener was started twice; the second is ignored");
            return;
        }
        // The handler goes in first, and even without a pipe or thread: the signal must never end this process (the
        // default for both). Until the pipe is made it does nothing (`pipe` is -1).
        // SAFETY: a zeroed `sigaction` is a valid value; it gets an async-signal-safe handler, an empty mask and
        // `SA_RESTART`.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = l.handler as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            if libc::sigaction(l.signal, &sa, std::ptr::null_mut()) != 0 {
                log::warn!("couldn't install the {what} handler: {}", std::io::Error::last_os_error());
            }
        }
        match std::io::pipe() {
            Ok((mut reader, writer)) => {
                // The handler must never block: with the pipe full, a signal is waiting to be read anyway.
                // SAFETY: `fcntl` on a pipe end this process owns.
                unsafe {
                    let fd = writer.as_raw_fd();
                    libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
                }
                // The write end lives for the process: the handler may write to it at any time.
                l.pipe.store(writer.into_raw_fd(), Ordering::SeqCst);
                let spawned = std::thread::Builder::new().name(l.thread.into()).spawn(move || {
                    let mut buf = [0u8; 16];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) => return,
                            Ok(n) => (0..n).for_each(|_| f()),
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(e) => {
                                log::warn!("the {what} listener stopped: {e}");
                                return;
                            }
                        }
                    }
                });
                if let Err(e) = spawned {
                    log::warn!("couldn't start the {what} listener ({e}); {}", l.lost);
                }
            }
            Err(e) => log::warn!("couldn't make the {what} pipe ({e}); {}", l.lost),
        }
    }

    /// The `SIGUSR1` handler (`poke`).
    extern "C" fn on_handoff(_: libc::c_int) {
        poke(&HANDOFF.pipe);
    }

    /// The `SIGUSR2` handler (`poke`).
    extern "C" fn on_show(_: libc::c_int) {
        poke(&SHOW.pipe);
    }

    /// A handler's work: one byte to the pipe `pipe` holds. Only async-signal-safe calls (`write`, atomics, `errno`),
    /// and `errno` is put back for the code it interrupted.
    fn poke(pipe: &AtomicI32) {
        let fd = pipe.load(Ordering::SeqCst);
        if fd < 0 {
            return;
        }
        let slot = errno_slot();
        // SAFETY: this thread's `errno` is read and put back around one `write` of one byte from a live buffer.
        unsafe {
            let saved = slot.map(|p| *p);
            libc::write(fd, [1u8].as_ptr().cast(), 1);
            if let (Some(p), Some(v)) = (slot, saved) {
                *p = v;
            }
        }
    }

    /// Where this thread's `errno` lives; `None` where it isn't known.
    fn errno_slot() -> Option<*mut libc::c_int> {
        #[cfg(target_vendor = "apple")]
        // SAFETY: `__error` returns this thread's `errno`.
        return Some(unsafe { libc::__error() });
        #[cfg(target_os = "linux")]
        // SAFETY: `__errno_location` returns this thread's `errno`.
        return Some(unsafe { libc::__errno_location() });
        #[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn lock_in(d: &tempfile::TempDir) -> PathBuf {
        d.path().join("Notrino").join(LOCK_FILE)
    }

    /// The first claim makes the folder, owns the lock and leaves its PID in the file.
    #[test]
    fn the_first_claim_owns_the_lock_and_writes_its_pid() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        let c = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(c, Claim::Owner(_)), "{c:?}");
        drop(c); // Windows refuses reads of a locked file
        assert_eq!(std::fs::read_to_string(&path).unwrap(), std::process::id().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn a_second_claim_sees_the_running_pid() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        let held = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(held, Claim::Owner(_)), "{held:?}");
        let c = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(c, Claim::Running(Some(p)) if p == std::process::id()), "{c:?}");
    }

    /// A relaunch waits for the old instance to quit: it owns the lock once that lets go.
    #[test]
    fn a_relaunch_waits_for_the_old_instance_to_let_go() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        let held = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(held, Claim::Owner(_)), "{held:?}");
        let start = Instant::now();
        let quit = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        let c = claim(&path, Duration::from_secs(2), |_| true);
        assert!(matches!(c, Claim::Owner(_)), "{c:?}");
        assert!(start.elapsed() >= Duration::from_millis(300), "{:?}", start.elapsed());
        quit.join().unwrap();
    }

    /// A holder whose PID is gone is taken over (the lock stays where it is; the PID is this one's now).
    #[cfg(unix)]
    #[test]
    fn a_relaunch_takes_over_when_the_old_pid_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        let held = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(held, Claim::Owner(_)), "{held:?}");
        let asked = std::cell::Cell::new(None);
        let c = claim(&path, Duration::from_millis(200), |p| {
            asked.set(Some(p));
            false
        });
        assert!(matches!(c, Claim::TookOver), "{c:?}");
        assert_eq!(asked.get(), Some(std::process::id()), "the holder's PID was checked");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), std::process::id().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn a_relaunch_that_times_out_on_a_live_instance_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        let held = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(held, Claim::Owner(_)), "{held:?}");
        let start = Instant::now();
        let c = claim(&path, Duration::from_millis(200), |_| true);
        assert!(matches!(c, Claim::Running(Some(p)) if p == std::process::id()), "{c:?}");
        assert!(start.elapsed() >= Duration::from_millis(200), "{:?}", start.elapsed());
    }

    /// The probe sees a held lock, and never makes, writes or keeps the file.
    #[test]
    fn held_elsewhere_sees_a_held_lock() {
        let d = tempfile::tempdir().unwrap();
        let path = lock_in(&d);
        assert!(!held_elsewhere(&path), "no lock file");
        assert!(!path.parent().unwrap().exists(), "the probe made nothing");
        let held = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(held, Claim::Owner(_)), "{held:?}");
        assert!(held_elsewhere(&path));
        drop(held);
        std::fs::write(&path, "4321").unwrap();
        assert!(!held_elsewhere(&path));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "4321", "the probe wrote no PID");
        let c = claim(&path, Duration::ZERO, |_| true);
        assert!(matches!(c, Claim::Owner(_)), "the probe kept no lock: {c:?}");
    }

    /// The lock's folder can't be made (a file is in the way): the launch goes on without the lock.
    #[test]
    fn an_unwritable_lock_folder_never_stops_a_launch() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("Notrino");
        std::fs::write(&file, "a file, not a folder").unwrap();
        let c = claim(&file.join(LOCK_FILE), Duration::ZERO, |_| true);
        assert!(matches!(c, Claim::Unlocked), "{c:?}");
    }

    /// The only test that calls `listen`, and the only one that sends `SIGUSR1` (to its own process).
    #[cfg(unix)]
    #[test]
    fn the_handoff_signal_reaches_the_listener() {
        let (tx, rx) = std::sync::mpsc::channel();
        listen(move || {
            let _ = tx.send(());
        });
        hand_off(std::process::id()).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    /// The only test that calls `listen_show`, and the only one that sends `SIGUSR2`: to its own process, once the
    /// handler is in.
    #[cfg(unix)]
    #[test]
    fn the_show_signal_reaches_the_listener() {
        let (tx, rx) = std::sync::mpsc::channel();
        listen_show(move || {
            let _ = tx.send(());
        });
        // SAFETY: plain `kill`, to this process (`getpid` is never 0 or negative).
        assert_eq!(unsafe { libc::kill(libc::getpid(), libc::SIGUSR2) }, 0);
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    /// A PID that can't name one process (0 is the caller's process group, a negative one a group) is never signaled.
    #[cfg(unix)]
    #[test]
    fn a_pid_that_names_no_single_process_is_never_signaled() {
        assert!(!pid_alive(0));
        assert_eq!(hand_off(0).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(hand_off(u32::MAX).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    /// The holder's PID is decimal text; an empty file (a holder that hasn't written it yet) or a 0 is no PID.
    #[test]
    fn a_lock_file_holds_a_pid_as_decimal_text() {
        assert_eq!(parse_pid("4321"), Some(4321));
        assert_eq!(parse_pid("4321\n"), Some(4321));
        for t in ["", "0", "-5", "pid"] {
            assert_eq!(parse_pid(t), None, "{t:?}");
        }
    }
}

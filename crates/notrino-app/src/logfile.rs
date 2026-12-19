//! The app's log: a size-rotated file (`notrino.log`, `notrino.1.log` ...), a `log` facade
//! backend that writes to it, and a panic hook that records panics there.

use std::any::Any;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, FixedOffset};

/// How many files exist at most: `notrino.log` plus the older ones.
pub const LOG_FILES: usize = 5;
/// A file never grows past this many bytes.
pub const LOG_MAX_BYTES: u64 = 1_048_576;

/// The file being written, in the log's folder; the older ones are `notrino.1.log` and on.
pub const FILE: &str = "notrino.log";

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where the log lives: `~/Library/Logs/Notrino` on macOS, else `<local data>/Notrino/logs`.
pub fn default_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        notrino_core::places::home_dir().unwrap_or_default().join("Library").join("Logs").join("Notrino")
    } else {
        notrino_core::places::data_local_dir().unwrap_or_default().join("Notrino").join("logs")
    }
}

/// The folder [`init`] was given; `None` before `init`.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(|p| p.as_path())
}

/// The file being written: [`FILE`] in the folder [`init`] was given (before `init`, in [`default_dir`]).
pub fn current_file() -> PathBuf {
    dir().map_or_else(default_dir, Path::to_path_buf).join(FILE)
}

/// A log file that rotates by size. Writes are serialized by an inner mutex.
pub struct RotatingFile {
    dir: PathBuf,
    max_bytes: u64,
    files: usize,
    lock: Mutex<()>,
}

impl RotatingFile {
    pub fn new(dir: &Path, max_bytes: u64, files: usize) -> Self {
        Self { dir: dir.to_path_buf(), max_bytes, files: files.max(1), lock: Mutex::new(()) }
    }

    fn path(&self, n: usize) -> PathBuf {
        if n == 0 {
            self.dir.join(FILE)
        } else {
            self.dir.join(format!("notrino.{n}.log"))
        }
    }

    fn rotate(&self) -> io::Result<()> {
        let oldest = self.files - 1;
        if oldest == 0 {
            return std::fs::remove_file(self.path(0));
        }
        let _ = std::fs::remove_file(self.path(oldest));
        for i in (0..oldest).rev() {
            match std::fs::rename(self.path(i), self.path(i + 1)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn write_line(&self, line: &str) -> io::Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        std::fs::create_dir_all(&self.dir)?;
        let current = self.path(0);
        let size = std::fs::metadata(&current).map(|m| m.len()).unwrap_or(0);
        if size > 0 && size + line.len() as u64 > self.max_bytes {
            self.rotate()?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&current)?;
        f.write_all(line.as_bytes())
    }
}

/// `"{rfc3339 with ms} {LEVEL} {target}: {msg}\n"`; newlines in `msg` become `"\n  "`.
pub fn format_line(at: DateTime<FixedOffset>, level: log::Level, target: &str, msg: &str) -> String {
    let msg = msg.replace('\n', "\n  ");
    format!("{} {level} {target}: {msg}\n", at.to_rfc3339_opts(chrono::SecondsFormat::Millis, false))
}

/// The `log` backend: lines go to the file, or to stderr when the file can't be written.
pub struct FileLogger {
    file: RotatingFile,
    echo: bool,
}

impl FileLogger {
    pub fn new(file: RotatingFile, echo: bool) -> Self {
        Self { file, echo }
    }
}

impl log::Log for FileLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Info
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let at = chrono::Local::now().fixed_offset();
        let line = format_line(at, r.level(), r.target(), &r.args().to_string());
        let failed = self.file.write_line(&line).is_err();
        if failed || self.echo {
            let _ = io::stderr().write_all(line.as_bytes());
        }
    }

    fn flush(&self) {}
}

/// Installs the logger at `Info`. Never fails: a second call or a taken slot does nothing.
pub fn init(dir: &Path) {
    let _ = DIR.set(dir.to_path_buf());
    let logger = FileLogger::new(RotatingFile::new(dir, LOG_MAX_BYTES, LOG_FILES), cfg!(debug_assertions));
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}

/// `"panic at {file}:{line}: {text}"`.
pub fn panic_message(payload: &(dyn Any + Send), at: Option<&std::panic::Location>) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(non-text payload)".to_string());
    match at {
        Some(l) => format!("panic at {}:{}: {text}", l.file(), l.line()),
        None => format!("panic at (unknown location): {text}"),
    }
}

/// Logs each panic with a backtrace at `error`, then runs the hook that was there before.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = panic_message(info.payload(), info.location());
        let bt = std::backtrace::Backtrace::force_capture();
        log::error!("{msg}\n{bt}");
        previous(info);
    }));
}

/// Runs `f`, and returns what it gave with the messages it logged at `warn` or above on this thread. The first call
/// sets a logger that keeps each thread's messages while it is asked to (the app's own is never set in tests).
#[cfg(any(test, feature = "test-support"))]
pub fn warnings_from<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    use std::cell::RefCell;
    thread_local! {
        static KEPT: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    }
    struct Keeper;
    impl log::Log for Keeper {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Warn
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                KEPT.with(|k| k.borrow_mut().as_mut().map(|v| v.push(r.args().to_string())));
            }
        }
        fn flush(&self) {}
    }
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        if log::set_logger(&Keeper).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
    });
    KEPT.with(|k| *k.borrow_mut() = Some(Vec::new()));
    let r = f();
    (r, KEPT.with(|k| k.borrow_mut().take().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn the_log_rotates_at_its_size_and_keeps_five_files() {
        let tmp = tempfile::tempdir().unwrap();
        let f = RotatingFile::new(tmp.path(), 100, 5);
        let mut last = String::new();
        for i in 0..40 {
            last = format!("{i:02} {}\n", "x".repeat(26)); // 30 bytes
            f.write_line(&last).unwrap();
        }
        assert_eq!(names(tmp.path()), ["notrino.1.log", "notrino.2.log", "notrino.3.log", "notrino.4.log", "notrino.log"]);
        for n in names(tmp.path()) {
            assert!(std::fs::metadata(tmp.path().join(&n)).unwrap().len() <= 100, "{n}");
        }
        assert!(std::fs::read_to_string(tmp.path().join("notrino.log")).unwrap().ends_with(&last));
    }

    #[test]
    fn a_log_line_has_time_level_module_and_message() {
        let l = format_line(at("2026-11-16T10:15:02.123-08:00"), log::Level::Warn, "notrino::service", "save note: full");
        assert_eq!(l, "2026-11-16T10:15:02.123-08:00 WARN notrino::service: save note: full\n");
    }

    #[test]
    fn a_multi_line_message_stays_one_record() {
        let l = format_line(at("2026-11-16T10:15:02.123-08:00"), log::Level::Error, "t", "a\nb");
        assert_eq!(l, "2026-11-16T10:15:02.123-08:00 ERROR t: a\n  b\n");
    }

    #[test]
    fn an_unwritable_log_folder_never_stops_the_app() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-dir");
        std::fs::write(&file, "x").unwrap();
        assert!(RotatingFile::new(&file, 100, 5).write_line("x").is_err());
        let logger = FileLogger::new(RotatingFile::new(&file, 100, 5), false);
        logger.log(&log::Record::builder().level(log::Level::Error).target("t").args(format_args!("still alive")).build());
    }

    #[test]
    fn a_panic_message_names_the_place_and_the_payload() {
        let m = panic_message(&"boom", Some(std::panic::Location::caller()));
        assert!(m.starts_with("panic at "), "{m}");
        assert!(m.ends_with(": boom"), "{m}");
        assert!(panic_message(&String::from("owned"), None).ends_with(": owned"));
        assert!(panic_message(&7u8, None).ends_with("(non-text payload)"));
    }
}

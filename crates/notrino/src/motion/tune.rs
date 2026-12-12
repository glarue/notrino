//! Tune mode (`NOTRINO_TUNE=1`): watches `motion.toml` so edits apply live. Pure std; the app polls it on a timer.
use super::config::MotionConfig;
use std::path::Path;
use std::time::SystemTime;

/// How often the app polls, ms.
pub const POLL_MS: u64 = 400;

/// Remembers the file's mtime; [`poll`](TuneWatcher::poll) reports a change once.
#[derive(Default)]
pub struct TuneWatcher {
    seen: Option<SystemTime>,
}

impl TuneWatcher {
    /// Starts from the file as it is now: the startup load already applied it.
    pub fn new(path: &Path) -> Self {
        TuneWatcher { seen: mtime(path) }
    }

    /// `Some` once per change of the file: the new config, or the parse error (the caller keeps its previous values).
    /// A missing file reports nothing.
    pub fn poll(&mut self, path: &Path) -> Option<Result<MotionConfig, String>> {
        let m = mtime(path)?;
        if self.seen == Some(m) {
            return None;
        }
        self.seen = Some(m);
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => return Some(Err(e.to_string())),
        };
        Some(MotionConfig::parse(&text))
    }

    /// Our own write (⌘S) is not a change to report.
    pub fn mark_written(&mut self, path: &Path) {
        self.seen = mtime(path);
    }
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn bump(path: &Path, text: &str, secs: u64) {
        std::fs::write(path, text).unwrap();
        // mtime granularity varies: set it explicitly so each write is distinguishable.
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)).unwrap();
    }

    #[test]
    fn tune_reload_applies_and_bad_file_keeps_previous() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("motion.toml");
        let mut w = TuneWatcher::new(&p);
        assert!(w.poll(&p).is_none(), "no file, nothing to report");

        bump(&p, "[edge]\ncommit_px = 90.0\n", 1);
        let cfg = w.poll(&p).expect("changed").expect("parses");
        assert_eq!(cfg.edge.commit_px, 90.0);
        assert!(w.poll(&p).is_none(), "reported once");

        bump(&p, "[edge]\ncommit_px = \n", 2);
        let err = w.poll(&p).expect("changed").expect_err("bad file");
        assert!(!err.is_empty());
        assert!(w.poll(&p).is_none(), "an error is reported once, not every poll");

        bump(&p, "[edge]\ncommit_px = 70.0\n", 3);
        assert_eq!(w.poll(&p).unwrap().unwrap().edge.commit_px, 70.0);
    }

    #[test]
    fn startup_state_and_own_writes_are_not_changes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("motion.toml");
        bump(&p, "scrub_multiplier = 3.0\n", 1);
        let mut w = TuneWatcher::new(&p);
        assert!(w.poll(&p).is_none());
        bump(&p, "scrub_multiplier = 4.0\n", 2);
        w.mark_written(&p);
        assert!(w.poll(&p).is_none());
    }
}

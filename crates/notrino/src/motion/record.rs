//! Gesture recording and headless replay. The app records raw scroll streams to `.jsonl` files; `replay` runs one through a
//! [`ScrollMachine`] on an 8 ms tick grid and reports the outcome, so a feel regression is a failing `cargo test`.
//! Format: see `tests/gestures/README.md`.
use super::config::MotionConfig;
use super::scroll::{Ctx, Event, Phase, ScrollEv, ScrollMachine};
use super::Ms;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const TICK_MS: Ms = 8.0;
/// A recorded gesture ends this long after its last event.
const GESTURE_TAIL_MS: Ms = 400.0;
/// Settle time after the last event before the outcome is read.
const SETTLE_MS: Ms = 2000.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Start {
    Closed,
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Outcome {
    Commit,
    Bounce,
    Blocked,
}

/// The label in a file. `?` is a fresh, unlabeled recording.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Expect {
    #[serde(rename = "commit")]
    Commit,
    #[serde(rename = "bounce")]
    Bounce,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "?")]
    Unlabeled,
}

impl Expect {
    pub fn matches(self, o: Outcome) -> bool {
        matches!((self, o), (Expect::Commit, Outcome::Commit) | (Expect::Bounce, Outcome::Bounce) | (Expect::Blocked, Outcome::Blocked))
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub start: Start,
    pub expect: Expect,
    #[serde(default)]
    pub note: String,
    pub content_h: f64,
    pub view_h: f64,
}

#[derive(Serialize, Deserialize)]
struct MetaLine {
    meta: Meta,
}

/// Serializes a gesture file: the meta line, then one event per line.
pub fn to_jsonl(meta: &Meta, evs: &[ScrollEv]) -> String {
    let mut out = serde_json::to_string(&MetaLine { meta: meta.clone() }).expect("meta") + "\n";
    for e in evs {
        out += &serde_json::to_string(e).expect("event");
        out.push('\n');
    }
    out
}

pub fn parse_jsonl(text: &str) -> Result<(Meta, Vec<ScrollEv>), String> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let first = lines.next().ok_or("empty file")?;
    let meta = serde_json::from_str::<MetaLine>(first).map_err(|e| format!("meta line: {e}"))?.meta;
    let mut evs = vec![];
    for (i, l) in lines.enumerate() {
        evs.push(serde_json::from_str(l).map_err(|e| format!("event {}: {e}", i + 1))?);
    }
    Ok((meta, evs))
}

pub fn read_gesture(path: &Path) -> Result<(Meta, Vec<ScrollEv>), String> {
    parse_jsonl(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
}

/// Runs the gesture headless and classifies it.
/// Commit: the drawer committed. Blocked: a finger pull was seen but never armed (the guard refused it).
/// Bounce: anything else (armed but short, rhythm-held, momentum only, cancelled, resting).
pub fn replay(meta: &Meta, evs: &[ScrollEv], cfg: &MotionConfig) -> Outcome {
    let ctx = Ctx { editor_at_top: true, list_content_h: meta.content_h, list_view_h: meta.view_h, has_more: false, gate_shut: false };
    let mut m = ScrollMachine::new(cfg);
    let mut now = 0.0;
    if meta.start == Start::Open {
        m.open_by_key(now);
        while now < 1000.0 {
            now += TICK_MS;
            m.tick(now, &ctx);
        }
        m.drain_events();
    }
    let t0 = now + 100.0;
    #[derive(Default)]
    struct Seen {
        committed: bool,
        pull: bool,
        armed: bool,
    }
    let mut seen = Seen::default();
    let drain = |m: &mut ScrollMachine, seen: &mut Seen| {
        seen.committed |= m.drain_events().iter().any(|e| matches!(e, Event::Opened | Event::Closed));
    };
    let step = |m: &mut ScrollMachine, now: Ms, seen: &mut Seen| {
        if let Some(p) = m.tick(now, &ctx).pull {
            seen.pull = true;
            seen.armed |= p.armed;
        }
        drain(m, seen);
    };
    for e in evs {
        let at = t0 + e.t;
        while now + TICK_MS <= at {
            now += TICK_MS;
            step(&mut m, now, &mut seen);
        }
        m.on_scroll(&ScrollEv { t: at, ..*e }, &ctx);
        drain(&mut m, &mut seen);
    }
    let end = now + SETTLE_MS;
    while now < end {
        now += TICK_MS;
        step(&mut m, now, &mut seen);
    }
    let fingered = evs.iter().any(|e| e.mom == Phase::None);
    if seen.committed {
        Outcome::Commit
    } else if seen.pull && !seen.armed && fingered {
        Outcome::Blocked
    } else {
        Outcome::Bounce
    }
}

struct Pending {
    start_open: bool,
    t0: Ms,
    last: Ms,
    evs: Vec<ScrollEv>,
}

/// Writes each gesture to `<dir>/<yyyymmdd-hhmmss>-<open|close>.jsonl` with `"expect":"?"`.
pub struct Recorder {
    dir: PathBuf,
    cur: Option<Pending>,
    pub content_h: f64,
    pub view_h: f64,
}

impl Recorder {
    /// Enabled by `NOTRINO_RECORD_GESTURES=<dir>`.
    pub fn from_env() -> Option<Recorder> {
        let dir = std::env::var_os("NOTRINO_RECORD_GESTURES").filter(|d| !d.is_empty())?;
        Some(Recorder::new(PathBuf::from(dir)))
    }

    pub fn new(dir: PathBuf) -> Recorder {
        Recorder { dir, cur: None, content_h: 2000.0, view_h: 420.0 }
    }

    /// Feeds one scroll event. A gesture runs from a `Began` (or a phase-less start) to 400 ms after its last event.
    pub fn record(&mut self, ev: &ScrollEv, start_open: bool) {
        self.tick(ev.t);
        let starts = ev.phase == Phase::Began || (ev.phase == Phase::None && ev.mom == Phase::None);
        if ev.phase == Phase::Began {
            self.flush();
        }
        if self.cur.is_none() {
            if !starts {
                return;
            }
            self.cur = Some(Pending { start_open, t0: ev.t, last: ev.t, evs: vec![] });
        }
        let c = self.cur.as_mut().expect("pending");
        c.last = ev.t;
        c.evs.push(ScrollEv { t: ev.t - c.t0, ..*ev });
    }

    /// Call with the current time (same clock as the events) so an idle gesture is written out.
    pub fn tick(&mut self, now: Ms) {
        if self.cur.as_ref().is_some_and(|c| now - c.last > GESTURE_TAIL_MS) {
            self.flush();
        }
    }

    /// Writes the pending gesture, if any. Returns its path.
    pub fn flush(&mut self) -> Option<PathBuf> {
        let c = self.cur.take()?;
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::warn!("recording: cannot create {}: {e}", self.dir.display());
            return None;
        }
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let kind = if c.start_open { "close" } else { "open" };
        let mut path = self.dir.join(format!("{stamp}-{kind}.jsonl"));
        let mut n = 2;
        while path.exists() {
            path = self.dir.join(format!("{stamp}-{kind}-{n}.jsonl"));
            n += 1;
        }
        let meta = Meta {
            start: if c.start_open { Start::Open } else { Start::Closed },
            expect: Expect::Unlabeled,
            note: String::new(),
            content_h: self.content_h,
            view_h: self.view_h,
        };
        if let Err(e) = std::fs::write(&path, to_jsonl(&meta, &c.evs)) {
            log::warn!("recording: cannot write {}: {e}", path.display());
            return None;
        }
        Some(path)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t: Ms, dy: f64, phase: Phase) -> ScrollEv {
        ScrollEv { t, dy, phase, mom: Phase::None, precise: true, alt: false }
    }

    #[test]
    fn record_then_replay_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Recorder::new(dir.path().to_path_buf());
        let evs = vec![ev(5000.0, 2.0, Phase::Began), ev(5008.0, 30.0, Phase::Changed), ev(5016.0, 0.0, Phase::Ended)];
        for e in &evs {
            r.record(e, false);
        }
        r.tick(5016.0 + 500.0);
        let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].to_string_lossy().ends_with("-open.jsonl"));
        let (meta, back) = read_gesture(&files[0]).unwrap();
        assert_eq!(meta.expect, Expect::Unlabeled);
        assert_eq!(meta.start, Start::Closed);
        let rel: Vec<_> = evs.iter().map(|e| ScrollEv { t: e.t - 5000.0, ..*e }).collect();
        assert_eq!(back, rel);
        assert!(std::fs::read_to_string(&files[0]).unwrap().contains(r#""expect":"?""#));
    }

    #[test]
    fn a_new_began_starts_a_new_gesture_and_stray_events_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Recorder::new(dir.path().to_path_buf());
        r.record(&ev(0.0, 5.0, Phase::Changed), true); // no Began: ignored
        r.record(&ev(10.0, 2.0, Phase::Began), true);
        r.record(&ev(20.0, 2.0, Phase::Began), true);
        assert!(r.flush().is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn flush_reports_an_unwritable_dir_instead_of_vanishing() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("not-a-dir");
        std::fs::write(&file, "x").unwrap();
        let mut r = Recorder::new(file.join("sub")); // a path under a regular file cannot be created
        r.record(&ev(0.0, 2.0, Phase::Began), false);
        assert!(r.flush().is_none()); // (and the reason went to stderr)
    }
}

//! NOTRINO_TRACE=1 (or, with it unset, the older JOT_TRACE=1): JSONL timing events, written to
//! ~/Library/Logs/jot-spike/notrino.jsonl. That is the log path an older measuring tool used; it is kept so that
//! tool's readers still find the file.
//!
//! The log contract (the bench measures the app through these eight events):
//!
//! | ev | fields | when |
//! |----|--------|------|
//! | `ready` | `pid`, `blink_cycle_ms` | once, the app up (`log_ready`) |
//! | `hotkey` | | the global hotkey fired |
//! | `shown` | | the panel is shown |
//! | `focused` | | the editor has focus after a show |
//! | `frame` | | the first frame drawn after `focused` |
//! | `text` | `len` (characters) | the editor's text changed (`log_text`) |
//! | `typed_frame` | `len` | the first frame drawn after a `text` (`log_typed_frame`) |
//! | `hidden` | | the panel is hidden |
//!
//! Other events (`caret`, `shot-hotkey`, ...) may appear too.
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const STACK: &str = "notrino";

/// Trace is on when `NOTRINO_TRACE` is "1". Set to anything else (even empty), it is off whatever `JOT_TRACE` says;
/// only when it is unset does the older `JOT_TRACE` decide ("1" is on).
fn wanted(var: impl Fn(&str) -> Option<String>) -> bool {
    var("NOTRINO_TRACE").or_else(|| var("JOT_TRACE")).as_deref() == Some("1")
}

/// The trace's folder, `~/Library/Logs/jot-spike`, whether or not the trace is on; `None` without a home.
pub fn dir() -> Option<PathBuf> {
    Some(notrino_core::places::home_dir()?.join("Library/Logs/jot-spike"))
}

fn log_file() -> Option<&'static PathBuf> {
    static FILE: OnceLock<Option<PathBuf>> = OnceLock::new();
    FILE.get_or_init(|| {
        if !wanted(|k| std::env::var(k).ok()) {
            return None;
        }
        let dir = dir()?;
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join(format!("{STACK}.jsonl")))
    })
    .as_ref()
}

pub fn enabled() -> bool {
    log_file().is_some()
}

pub fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0)
}

/// `extra` is either empty or a JSON fragment starting with a comma, e.g. `,"pid":123`.
pub fn log_at(ev: &str, t_us: u64, extra: &str) {
    let path = log_file();
    if path.is_none() && !cfg!(any(test, feature = "test-support")) {
        return;
    }
    let ev = serde_json::to_string(ev).unwrap_or_else(|_| "\"?\"".into());
    let line = format!("{{\"stack\":\"{STACK}\",\"ev\":{ev},\"t_us\":{t_us}{extra}}}\n");
    #[cfg(any(test, feature = "test-support"))]
    capture::push(&line);
    let Some(path) = path else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn log(ev: &str) {
    log_at(ev, now_us(), "");
}

/// `ev` with the fields of the object `extra` makes (`extra_fragment`). `extra` runs only when the trace is on, so an
/// event costs one check while it is off. (A test build runs it always, for `take_logged`.)
pub fn log_with(ev: &str, extra: impl FnOnce() -> serde_json::Value) {
    if cfg!(any(test, feature = "test-support")) || enabled() {
        log_at(ev, now_us(), &extra_fragment(&extra()));
    }
}

/// `text`: the editor's text changed; `len` is its length in characters.
pub fn log_text(text: &str) {
    log_with("text", || serde_json::json!({"len": text.chars().count()}));
}

/// `typed_frame`: the first frame drawn after a `text`; `len` is the text's length as of the latest edit it shows.
pub fn log_typed_frame(len: usize) {
    log_with("typed_frame", || serde_json::json!({"len": len}));
}

/// `ready`: the app is up; `blink_cycle_ms` is the caret's whole visible-hidden cycle (0: it doesn't blink).
pub fn log_ready(pid: u32, blink_cycle_ms: u64) {
    log_with("ready", || serde_json::json!({"pid": pid, "blink_cycle_ms": blink_cycle_ms}));
}

/// One file open, one write, one line per timestamp.
pub fn log_batch(ev: &str, ts_us: &[u64]) {
    let path = log_file();
    if path.is_none() && !cfg!(any(test, feature = "test-support")) {
        return;
    }
    let ev = serde_json::to_string(ev).unwrap_or_else(|_| "\"?\"".into());
    let mut out = String::with_capacity(ts_us.len() * 48);
    for t in ts_us {
        out.push_str(&format!("{{\"stack\":\"{STACK}\",\"ev\":{ev},\"t_us\":{t}}}\n"));
    }
    #[cfg(any(test, feature = "test-support"))]
    out.lines().for_each(capture::push);
    let Some(path) = path else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(out.as_bytes());
    }
}

/// Top-level `,"k":v` fragment for the object fields of `extra` (reserved keys and non-objects dropped).
pub fn extra_fragment(extra: &serde_json::Value) -> String {
    let Some(obj) = extra.as_object() else { return String::new() };
    let mut out = String::new();
    for (k, v) in obj {
        if matches!(k.as_str(), "stack" | "ev" | "t_us") {
            continue;
        }
        if let (Ok(k), Ok(v)) = (serde_json::to_string(k), serde_json::to_string(v)) {
            out.push_str(&format!(",{k}:{v}"));
        }
    }
    out
}

/// Every event a test build logs, whether or not the trace is on (`take_logged`).
#[cfg(any(test, feature = "test-support"))]
mod capture {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::thread::ThreadId;

    /// Each event logged so far in this process, parsed, with the thread that logged it. Never emptied: tests run in
    /// parallel, and one test's take must never take another's events.
    static LOGGED: Mutex<Vec<(ThreadId, serde_json::Value)>> = Mutex::new(Vec::new());

    thread_local! {
        /// How many of `LOGGED` this thread has taken.
        static TAKEN: Cell<usize> = const { Cell::new(0) };
    }

    /// The event on the JSON `line`.
    pub(super) fn push(line: &str) {
        if let Ok(v) = serde_json::from_str(line) {
            LOGGED.lock().unwrap_or_else(|e| e.into_inner()).push((std::thread::current().id(), v));
        }
    }

    /// The events logged since this thread last took, by the threads `by` picks.
    pub(super) fn take(by: impl Fn(ThreadId) -> bool) -> Vec<serde_json::Value> {
        let all = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
        let from = TAKEN.with(|t| t.replace(all.len()));
        all[from..].iter().filter(|(t, _)| by(*t)).map(|(_, v)| v.clone()).collect()
    }
}

/// Every event logged since this thread's last call, from any thread, whether or not `NOTRINO_TRACE` is set: each as
/// its trace line's JSON object. Tests run in parallel: a test picks its own out by their path or id.
#[cfg(any(test, feature = "test-support"))]
pub fn take_logged() -> Vec<serde_json::Value> {
    capture::take(|_| true)
}

/// `take_logged`, of only the events the thread `by` logged: a test's own, for an event with no path or id to pick it
/// out by (`index-ready`, from the launch work's thread).
#[cfg(any(test, feature = "test-support"))]
pub fn take_logged_by(by: std::thread::ThreadId) -> Vec<serde_json::Value> {
    capture::take(|t| t == by)
}

/// True when `NOTRINO_DEBUG_WINDOW=1`; read once.
pub fn debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NOTRINO_DEBUG_WINDOW").is_some_and(|v| v == "1"))
}

/// `eprintln!` that only runs (and only formats) when `NOTRINO_DEBUG_WINDOW=1`.
#[macro_export]
macro_rules! dlog {
    ($($t:tt)*) => { if $crate::trace::debug() { eprintln!("[window] {}", format_args!($($t)*)); } };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_is_on_with_either_name() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string())
        };
        assert!(wanted(env(&[("NOTRINO_TRACE", "1")])));
        assert!(wanted(env(&[("JOT_TRACE", "1")])));
        assert!(!wanted(env(&[("NOTRINO_TRACE", "0")])));
        assert!(!wanted(env(&[])));
    }

    #[test]
    fn notrino_trace_set_at_all_decides_alone() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |k: &str| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string())
        };
        assert!(!wanted(env(&[("NOTRINO_TRACE", "0"), ("JOT_TRACE", "1")])));
        assert!(!wanted(env(&[("NOTRINO_TRACE", ""), ("JOT_TRACE", "1")])));
        assert!(wanted(env(&[("NOTRINO_TRACE", "1"), ("JOT_TRACE", "0")])));
        assert!(!wanted(env(&[("JOT_TRACE", "0")])));
    }

    /// A test build takes every event, the trace on or off, from any thread; a thread takes each one once.
    #[test]
    fn take_logged_has_every_event_since_this_thread_took() {
        let tag = ulid::Ulid::new().to_string();
        log_at("capture-test", now_us(), &format!(",\"tag\":\"{tag}\""));
        let t = tag.clone();
        let other = std::thread::spawn(move || log_with("capture-test", || serde_json::json!({"tag": t})));
        let by = other.thread().id();
        other.join().unwrap();
        let mine = |v: Vec<serde_json::Value>| v.iter().filter(|e| e["ev"] == "capture-test" && e["tag"] == tag.as_str()).count();
        assert_eq!(mine(take_logged()), 2);
        assert_eq!(mine(take_logged()), 0, "taken");
        log_at("capture-test", now_us(), &format!(",\"tag\":\"{tag}\""));
        assert_eq!(mine(take_logged_by(by)), 0, "not that thread's");
    }

    #[test]
    fn text_and_typed_frame_carry_a_length_in_characters() {
        let me = std::thread::current().id();
        let _ = take_logged_by(me);
        log_text("añ😀");
        log_typed_frame(3);
        log_ready(7, 1000);
        let got: Vec<_> = take_logged_by(me).into_iter().map(|v| (v["ev"].as_str().unwrap().to_string(), v["len"].as_u64(), v["blink_cycle_ms"].as_u64())).collect();
        assert_eq!(got, [("text".into(), Some(3), None), ("typed_frame".into(), Some(3), None), ("ready".into(), None, Some(1000))]);
    }

    #[test]
    fn extra_merges_as_top_level_keys() {
        let f = extra_fragment(&serde_json::json!({"q": "x\"y", "hits": 2, "ev": "evil", "ok": true}));
        let line: serde_json::Value = serde_json::from_str(&format!("{{\"ev\":\"e\"{f}}}")).unwrap();
        assert_eq!((line["ev"].as_str(), line["hits"].as_i64(), line["q"].as_str()), (Some("e"), Some(2), Some("x\"y")));
        assert_eq!(line["ok"], true);
        assert_eq!(extra_fragment(&serde_json::json!(5)), "");
    }
}

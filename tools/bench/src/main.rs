//! Benchmark harness (from the GPUI spike's): it drives a running app's panel, the one whose pid it is given and whose
//! trace (`NOTRINO_TRACE=1`) it reads, the same way for every UI stack, and measures it: hotkey and keystroke latency
//! from the trace, then idle CPU and memory. The trace's events are the log contract in `notrino-app`'s `trace.rs`;
//! other kinds of event are read and match nothing. It posts one key globally, the bench build's test hotkey; every
//! other key goes to the given pid only (Windows: sent only while that pid owns the foreground window). `seed` fills a
//! notes folder for a run.
//!
//!   notrino-bench --stack <label> --log <file> --pid <pid> [--results <file>] [--cycles 20] [--hidden-idle 30] [--shown-idle 10] [--run-id ID] [--round N]
//!   notrino-bench --summary --run-id ID [--results <file>]
//!   notrino-bench seed --root <dir> --notes <n>
//!   notrino-bench --run [--rounds 3] [--cycles 20] [--stacks slint,slint-gl,gpui]     (Windows: the spike's panels, until phase 1)
//!
//! `<label>` ([a-z0-9-]+) names the app in the results. `--results` defaults to `results.jsonl` in the working folder.

mod seed;

#[cfg(target_os = "macos")]
use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
#[cfg(target_os = "macos")]
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use serde_json::{json, Value};
#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// kVK_F19. The hotkey is Ctrl+Opt+Cmd+F19 on macOS (never Notrino's Cmd+Shift+Space), Ctrl+Alt+Shift+F19 on Windows.
const KVK_F19: u16 = 0x50;
const KVK_ESCAPE: u16 = 0x35;
/// What each cycle types: "abcdefghij" by ANSI key code, and each event carries its character too, so the keyboard
/// layout doesn't matter. (Windows: by virtual-key code, 'A'..'J', which every Latin layout maps to these letters.)
const TYPED: [(u16, &str); 10] = [
    (0x00, "a"),
    (0x0B, "b"),
    (0x08, "c"),
    (0x02, "d"),
    (0x0E, "e"),
    (0x03, "f"),
    (0x05, "g"),
    (0x04, "h"),
    (0x22, "i"),
    (0x26, "j"),
];
const KEY_GAP: Duration = Duration::from_millis(60);

fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros() as u64
}

fn sleep_ms(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

// ---- output ------------------------------------------------------------------------------------------------------

/// `--run` (Windows) copies everything it prints here: results-<run_id>.txt next to the exe.
static TEE: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn tee(s: &str) {
    if let Some(f) = TEE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(f, "{s}");
    }
}

/// println!, and into the run's output file.
macro_rules! out {
    ($($t:tt)*) => {{
        let s = format!($($t)*);
        println!("{s}");
        tee(&s);
    }};
}

/// eprintln!, and into the run's output file.
macro_rules! eout {
    ($($t:tt)*) => {{
        let s = format!($($t)*);
        eprintln!("{s}");
        tee(&s);
    }};
}

// ---- the panel's log ---------------------------------------------------------------------------------------------

/// Incremental view of one log: only bytes appended since the last read are parsed.
struct LogCache {
    path: PathBuf,
    offset: u64,
    events: Vec<Value>,
}

static LOG_CACHE: std::sync::Mutex<Option<LogCache>> = std::sync::Mutex::new(None);

/// Runs `f` over every parsed event in the log, reading only the new complete lines first.
fn with_events<R>(path: &Path, f: impl FnOnce(&[Value]) -> R) -> R {
    use std::io::{Read, Seek, SeekFrom};
    let mut g = LOG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().map(|c| c.path != path).unwrap_or(true) {
        *g = Some(LogCache { path: path.to_path_buf(), offset: 0, events: vec![] });
    }
    let c = g.as_mut().unwrap();
    if let Ok(mut file) = std::fs::File::open(path) {
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < c.offset {
            c.offset = 0;
            c.events.clear();
        }
        if len > c.offset && file.seek(SeekFrom::Start(c.offset)).is_ok() {
            let mut buf = Vec::new();
            let _ = file.take(len - c.offset).read_to_end(&mut buf);
            // complete lines only; a half-written tail is read again next time
            let upto = buf.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
            for line in String::from_utf8_lossy(&buf[..upto]).lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    c.events.push(v);
                }
            }
            c.offset += upto as u64;
        }
    } else {
        c.offset = 0;
        c.events.clear();
    }
    f(&c.events)
}

fn t_of(v: &Value) -> u64 {
    v["t_us"].as_u64().unwrap_or(0)
}

fn len_of(v: &Value) -> u64 {
    v["len"].as_u64().unwrap_or(0)
}

/// Time of the first `ev` at or after `after`.
fn find_after(path: &Path, ev: &str, after: u64) -> Option<u64> {
    with_events(path, |evs| evs.iter().filter(|v| v["ev"] == ev && t_of(v) >= after).map(t_of).min())
}

fn wait_for(path: &Path, ev: &str, after: u64, timeout: Duration) -> Option<u64> {
    let start = Instant::now();
    loop {
        if let Some(t) = find_after(path, ev, after) {
            return Some(t);
        }
        if start.elapsed() > timeout {
            return None;
        }
        sleep_ms(2);
    }
}

/// `--run` (Windows): where the spike's panels write their logs, `logs` next to the exe. Rewired in phase 1.
#[cfg(windows)]
fn log_dir() -> PathBuf {
    win::exe_dir().join("logs")
}

#[cfg(windows)]
fn log_path(stack: &str) -> PathBuf {
    log_dir().join(format!("{stack}.jsonl"))
}

#[cfg(target_os = "macos")]
fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    win::alive(pid)
}

/// The panel's `ready` event: the one with `pid` (waited for), or the latest one.
fn wait_ready(path: &Path, pid: Option<u32>, timeout: Duration) -> Option<Value> {
    let start = Instant::now();
    loop {
        let found = with_events(path, |evs| {
            evs.iter().rfind(|v| v["ev"] == "ready" && pid.is_none_or(|p| v["pid"].as_u64() == Some(p as u64))).cloned()
        });
        if found.is_some() {
            return found;
        }
        if start.elapsed() > timeout || pid.is_some_and(|p| !alive(p)) {
            return None;
        }
        sleep_ms(20);
    }
}

// ---- input -------------------------------------------------------------------------------------------------------

/// The hotkey, posted globally (HID tap): a global hotkey only sees it there. Key down, 5 ms, key up.
#[cfg(target_os = "macos")]
fn press_hotkey() {
    // A real F-key carries the fn flag; a synthetic F19 without it never fires a Carbon hotkey.
    let flags = CGEventFlags::CGEventFlagControl
        | CGEventFlags::CGEventFlagAlternate
        | CGEventFlags::CGEventFlagCommand
        | CGEventFlags::CGEventFlagSecondaryFn;
    for down in [true, false] {
        let src = CGEventSource::new(CGEventSourceStateID::HIDSystemState).expect("event source");
        let ev = CGEvent::new_keyboard_event(src, KVK_F19, down).expect("key event");
        ev.set_flags(flags);
        ev.post(CGEventTapLocation::HID);
        if down {
            sleep_ms(5);
        }
    }
}

/// Every other key goes to the panel's process only (CGEventPostToPid), never to the system or another app. Always
/// posted (returns true).
#[cfg(target_os = "macos")]
fn press_to_pid(pid: u32, code: u16, text: &str) -> bool {
    for down in [true, false] {
        let src = CGEventSource::new(CGEventSourceStateID::Private).expect("event source");
        let ev = CGEvent::new_keyboard_event(src, code, down).expect("key event");
        ev.set_flags(CGEventFlags::empty());
        ev.set_string(text);
        ev.post_to_pid(pid as libc::pid_t);
        if down {
            sleep_ms(5);
        }
    }
    true
}

/// Windows: Ctrl+Alt+Shift+F19 with SendInput (global; RegisterHotKey fires on injected input). Down, 5 ms, up.
#[cfg(windows)]
fn press_hotkey() {
    let _ = KVK_F19;
    win::press_hotkey();
}

/// Windows: SendInput is global, so a key is sent only while the panel's process owns the foreground window; else it
/// is skipped (returns false) and counted as dropped. `code` is the macOS key code; Windows types by virtual key.
#[cfg(windows)]
fn press_to_pid(pid: u32, code: u16, text: &str) -> bool {
    let vk = if code == KVK_ESCAPE { win::VK_ESC } else { text.chars().next().unwrap_or('a').to_ascii_uppercase() as u16 };
    if win::foreground_pid() != Some(pid) {
        return false;
    }
    win::press_key(vk);
    true
}

/// The foreground window (Windows; None on macOS, where the panel is never the active app).
fn foreground_window() -> Option<usize> {
    #[cfg(windows)]
    return Some(win::foreground_hwnd());
    #[cfg(not(windows))]
    None
}

/// Whether the panel's process owns the foreground window (Windows; None on macOS).
fn panel_is_foreground(_pid: u32) -> Option<bool> {
    #[cfg(windows)]
    return Some(win::foreground_pid() == Some(_pid));
    #[cfg(not(windows))]
    None
}

// ---- statistics --------------------------------------------------------------------------------------------------

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let idx = ((p / 100.0) * (sorted.len() as f64 - 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn median(mut v: Vec<f64>) -> f64 {
    v.retain(|x| x.is_finite());
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    match v.len() {
        0 => f64::NAN,
        n if n % 2 == 1 => v[n / 2],
        n => (v[n / 2 - 1] + v[n / 2]) / 2.0,
    }
}

fn stat_row(name: &str, vals: Vec<f64>) -> Value {
    let mut s = vals;
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let (p50, p95, max) = (pct(&s, 50.0), pct(&s, 95.0), s.last().copied().unwrap_or(f64::NAN));
    out!("  {:<26} n={:<4} p50={:>8.2}  p95={:>8.2}  max={:>8.2}", name, s.len(), p50, p95, max);
    json!({"n": s.len(), "p50_ms": p50, "p95_ms": p95, "max_ms": max})
}

#[derive(Default, Clone)]
struct Cycle {
    hotkey: Option<f64>,
    shown: Option<f64>,
    focused: Option<f64>,
    frame: Option<f64>,
    /// Per keystroke: inject -> `text` (the field changed) and inject -> `typed_frame` (the change drawn), ms.
    key_text: Vec<f64>,
    key_frame: Vec<f64>,
    keys_dropped: usize,
    /// Windows: keys not sent because the panel wasn't the foreground window (also in `keys_dropped`).
    keys_not_foreground: usize,
    /// Windows: the panel owned the foreground window once `frame` was in.
    shown_foreground: Option<bool>,
    /// Windows: Esc couldn't be sent (panel not foreground), so the hotkey hid the panel instead.
    esc_by_hotkey: bool,
    /// Windows: the window that was foreground before the hotkey was foreground again after the hide.
    focus_back: Option<bool>,
}

/// ms from `inject` to the first `ev` at or after it.
fn latency(evs: &[Value], ev: &str, inject: u64) -> Option<f64> {
    evs.iter().filter(|v| v["ev"] == ev && t_of(v) >= inject).map(t_of).min().map(|t| (t - inject) as f64 / 1000.0)
}

fn show_report(label: &str, cycles: &[Cycle]) -> Value {
    out!("{label} ({} cycles)  [ms from injection]", cycles.len());
    let col = |f: fn(&Cycle) -> Option<f64>| cycles.iter().filter_map(f).collect::<Vec<_>>();
    json!({
        "inject_to_hotkey": stat_row("inject->hotkey", col(|c| c.hotkey)),
        "inject_to_shown": stat_row("inject->shown", col(|c| c.shown)),
        "inject_to_focused": stat_row("inject->focused", col(|c| c.focused)),
        "inject_to_frame": stat_row("inject->frame", col(|c| c.frame)),
    })
}

fn key_report(label: &str, cycles: &[Cycle]) -> Value {
    let n: usize = cycles.iter().map(|c| c.key_text.len() + c.keys_dropped).sum();
    out!("{label} ({n} keystrokes)  [ms from injection]");
    json!({
        "inject_to_text": stat_row("key inject->text", cycles.iter().flat_map(|c| c.key_text.clone()).collect()),
        "inject_to_typed_frame": stat_row("key inject->typed_frame", cycles.iter().flat_map(|c| c.key_frame.clone()).collect()),
        "dropped": cycles.iter().map(|c| c.keys_dropped).sum::<usize>(),
    })
}

// ---- process metrics (macOS) -------------------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
}

/// Mach time units to ns (on Apple silicon CPU times come in ticks of 125/3 ns).
#[cfg(target_os = "macos")]
fn ticks_to_ns(t: u64) -> u64 {
    let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
    unsafe { mach_timebase_info(&mut tb) };
    if tb.denom == 0 {
        return t;
    }
    (t as u128 * tb.numer as u128 / tb.denom as u128) as u64
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    /// User + system CPU time of all threads, living and ended (proc_pidinfo PROC_PIDTASKINFO).
    cpu_ns: u64,
    /// Package-idle + interrupt wakeups (proc_pid_rusage).
    wakeups: u64,
    /// Physical footprint, bytes: what Activity Monitor's Memory column and `footprint` show (proc_pid_rusage).
    footprint: u64,
    instructions: u64,
    cycles: u64,
    context_switches: i64,
}

#[cfg(target_os = "macos")]
fn sample(pid: u32) -> Option<Sample> {
    let at = Instant::now();
    let mut ti: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTASKINFO, 0, &mut ti as *mut _ as *mut libc::c_void, size)
    };
    if n != size {
        return None;
    }
    let mut ru: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let r = unsafe {
        libc::proc_pid_rusage(pid as libc::c_int, libc::RUSAGE_INFO_V4, &mut ru as *mut _ as *mut libc::rusage_info_t)
    };
    if r != 0 {
        return None;
    }
    Some(Sample {
        at,
        cpu_ns: ticks_to_ns(ti.pti_total_user + ti.pti_total_system),
        wakeups: ru.ri_pkg_idle_wkups + ru.ri_interrupt_wkups,
        footprint: ru.ri_phys_footprint,
        instructions: ru.ri_instructions,
        cycles: ru.ri_cycles,
        context_switches: ti.pti_csw as i64,
    })
}

const MB: f64 = 1024.0 * 1024.0;

/// `footprint <pid>`: its total and the categories of at least 1 MB dirty (MB), as a cross-check and breakdown.
#[cfg(target_os = "macos")]
fn footprint_cli(pid: u32) -> Value {
    let Ok(o) = Command::new("footprint").arg(pid.to_string()).output() else { return Value::Null };
    parse_footprint(&String::from_utf8_lossy(&o.stdout))
}

#[cfg(target_os = "macos")]
fn size_mb(num: &str, unit: &str) -> Option<f64> {
    let n: f64 = num.parse().ok()?;
    Some(match unit {
        "B" => n / MB,
        "KB" => n / 1024.0,
        "MB" => n,
        "GB" => n * 1024.0,
        _ => return None,
    })
}

/// "zsh [2611]: 64-bit    Footprint: 4096 KB (16384 bytes per page)", then rows "dirty clean reclaimable regions
/// category" with sizes as "<n> <unit>".
#[cfg(target_os = "macos")]
fn parse_footprint(out: &str) -> Value {
    let mut total = None;
    let mut cats = BTreeMap::new();
    for line in out.lines() {
        if let Some(i) = line.find("Footprint:") {
            let mut t = line[i + "Footprint:".len()..].split_whitespace();
            if let (Some(n), Some(u)) = (t.next(), t.next()) {
                total = total.or(size_mb(n, u));
            }
            continue;
        }
        let tok: Vec<&str> = line.split_whitespace().collect();
        if tok.len() >= 8 {
            if let Some(dirty) = size_mb(tok[0], tok[1]) {
                let cat = tok[7..].join(" ");
                if dirty >= 1.0 && cat != "TOTAL" {
                    cats.insert(cat, (dirty * 10.0).round() / 10.0);
                }
            }
        }
    }
    json!({"total_mb": total, "dirty_categories_mb": cats})
}

/// Idles `secs` without touching the panel, then reports CPU and wakeups over that window and the footprint after it.
#[cfg(target_os = "macos")]
fn idle_window(label: &str, pid: u32, secs: u64) -> Value {
    let Some(a) = sample(pid) else { return json!({"error": "proc_pidinfo failed"}) };
    std::thread::sleep(Duration::from_secs(secs));
    let Some(b) = sample(pid) else { return json!({"error": "proc_pidinfo failed"}) };
    let wall = (b.at - a.at).as_secs_f64();
    let cpu_ns = b.cpu_ns.saturating_sub(a.cpu_ns);
    let cpu_pct = cpu_ns as f64 / 1e9 / wall * 100.0;
    let wakeups = b.wakeups.saturating_sub(a.wakeups) as f64 / wall;
    let csw = (b.context_switches - a.context_switches) as f64 / wall;
    let fp = b.footprint as f64 / MB;
    let cli = footprint_cli(pid);
    out!(
        "{label} idle {wall:.1} s: CPU {cpu_pct:.3}%  wakeups {wakeups:.1}/s  context switches {csw:.1}/s  footprint {fp:.1} MB (footprint CLI {} MB)",
        cli["total_mb"].as_f64().map(|m| format!("{m:.1}")).unwrap_or("?".into())
    );
    json!({
        "secs": wall, "cpu_pct": cpu_pct, "cpu_ms": cpu_ns as f64 / 1e6,
        "wakeups_per_s": wakeups, "context_switches_per_s": csw,
        "instructions": b.instructions.saturating_sub(a.instructions), "cycles": b.cycles.saturating_sub(a.cycles),
        "footprint_mb": fp, "footprint_cli": cli,
    })
}

#[cfg(target_os = "macos")]
fn binary_bytes(pid: u32) -> Option<(String, u64)> {
    let mut buf = vec![0u8; 4096];
    let n = unsafe { libc::proc_pidpath(pid as libc::c_int, buf.as_mut_ptr() as *mut libc::c_void, buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    let path = String::from_utf8_lossy(&buf[..n as usize]).to_string();
    let len = std::fs::metadata(&path).ok()?.len();
    Some((path, len))
}

// ---- process metrics (Windows) -----------------------------------------------------------------------------------

/// Idles `secs` without touching the panel, then reports CPU over that window (GetProcessTimes deltas) and memory
/// after it: private bytes and working set (GetProcessMemoryInfo), GPU dedicated and shared memory (PDH
/// `\GPU Process Memory(pid_<PID>_*)`). No wakeup or context-switch counts on Windows.
#[cfg(windows)]
fn idle_window(label: &str, pid: u32, secs: u64) -> Value {
    let Some(a) = win::sample(pid) else { return json!({"error": "OpenProcess/GetProcessTimes failed"}) };
    std::thread::sleep(Duration::from_secs(secs));
    let Some(b) = win::sample(pid) else { return json!({"error": "OpenProcess/GetProcessTimes failed"}) };
    let wall = (b.at - a.at).as_secs_f64();
    let cpu_ns = b.cpu_ns.saturating_sub(a.cpu_ns);
    let cpu_pct = cpu_ns as f64 / 1e9 / wall * 100.0;
    let (private, ws) = (b.private as f64 / MB, b.working_set as f64 / MB);
    let gpu = win::gpu_memory(pid);
    let mb = |v: Option<f64>| v.map(|m| format!("{m:.1} MB")).unwrap_or("-".into());
    let (ded, shared) = match &gpu {
        Ok((d, s)) => (Some(*d as f64 / MB), Some(*s as f64 / MB)),
        Err(_) => (None, None),
    };
    out!(
        "{label} idle {wall:.1} s: CPU {cpu_pct:.3}%  private {private:.1} MB  working set {ws:.1} MB  GPU dedicated {}  GPU shared {}  wakeups -  context switches -{}",
        mb(ded),
        mb(shared),
        gpu.as_ref().err().map(|e| format!("  (GPU memory: {e})")).unwrap_or_default()
    );
    json!({
        "secs": wall, "cpu_pct": cpu_pct, "cpu_ms": cpu_ns as f64 / 1e6,
        "wakeups_per_s": null, "context_switches_per_s": null,
        "private_mb": private, "working_set_mb": ws,
        "gpu_dedicated_mb": ded, "gpu_shared_mb": shared, "gpu_error": gpu.err(),
    })
}

#[cfg(windows)]
fn binary_bytes(pid: u32) -> Option<(String, u64)> {
    let path = win::image_path(pid)?;
    let len = std::fs::metadata(&path).ok()?.len();
    Some((path, len))
}

// ---- the run -----------------------------------------------------------------------------------------------------

/// Matches each injected key to the `text` event that shows it and the `typed_frame` that paints it. Returns the ms
/// from inject to `text`, the ms from inject to `typed_frame`, and the keys dropped.
fn match_keys(evs: &[Value], injects: &[u64]) -> (Vec<f64>, Vec<f64>, usize) {
    // Each key that lands adds one character, so the first to land brings the text to base + 1, whether the app kept
    // a draft across the hide or opened an empty field.
    let base = injects
        .first()
        .and_then(|&first| evs.iter().filter(|v| v["ev"] == "text" && t_of(v) >= first).map(len_of).min())
        .map(|l| l.saturating_sub(1))
        .unwrap_or(0);
    let (mut key_text, mut key_frame, mut dropped) = (vec![], vec![], 0);
    for (k, &inj) in injects.iter().enumerate() {
        let want = base + k as u64 + 1;
        let text = evs.iter().filter(|v| v["ev"] == "text" && t_of(v) >= inj && len_of(v) >= want).map(t_of).min();
        let Some(text) = text else {
            dropped += 1;
            continue;
        };
        key_text.push((text - inj) as f64 / 1000.0);
        let frame = evs.iter().filter(|v| v["ev"] == "typed_frame" && t_of(v) >= text && len_of(v) >= want).map(t_of).min();
        match frame {
            Some(f) => key_frame.push((f - inj) as f64 / 1000.0),
            None => dropped += 1,
        }
    }
    (key_text, key_frame, dropped)
}

/// One cycle: hotkey -> `frame` (2 s), 10 keys 60 ms apart, 300 ms, Esc -> `hidden`, 700 ms.
fn run_cycle(path: &Path, pid: u32, i: usize) -> (Cycle, bool) {
    let mut timed_out = false;
    let fg_before = foreground_window();
    let inject = now_us();
    press_hotkey();
    if wait_for(path, "frame", inject, Duration::from_secs(2)).is_none() {
        timed_out = true;
        eout!("cycle {i}: timeout waiting for `frame`");
    }
    let mut c = with_events(path, |evs| Cycle {
        hotkey: latency(evs, "hotkey", inject),
        shown: latency(evs, "shown", inject),
        focused: latency(evs, "focused", inject),
        frame: latency(evs, "frame", inject),
        ..Default::default()
    });
    c.shown_foreground = panel_is_foreground(pid);

    // Only keys actually sent (Windows skips a key while the panel isn't foreground): see `match_keys`.
    let mut injects = vec![];
    for (code, ch) in TYPED {
        let t = now_us();
        if press_to_pid(pid, code, ch) {
            injects.push(t);
        } else {
            c.keys_not_foreground += 1;
            c.keys_dropped += 1;
        }
        let next = t + KEY_GAP.as_micros() as u64;
        let now = now_us();
        if next > now {
            std::thread::sleep(Duration::from_micros(next - now));
        }
    }
    sleep_ms(300);
    let (kt, kf, kd) = with_events(path, |evs| match_keys(evs, &injects));
    c.key_text.extend(kt);
    c.key_frame.extend(kf);
    c.keys_dropped += kd;

    let esc = now_us();
    if !press_to_pid(pid, KVK_ESCAPE, "\u{1b}") {
        // Windows: never send Esc to another window. The hotkey hides the panel the same way.
        c.esc_by_hotkey = true;
        eout!("cycle {i}: the panel isn't the foreground window; hiding it with the hotkey instead of Esc");
        press_hotkey();
    }
    if wait_for(path, "hidden", esc, Duration::from_secs(2)).is_none() {
        eout!("cycle {i}: timeout waiting for `hidden`; Esc again");
        let esc = now_us();
        if !press_to_pid(pid, KVK_ESCAPE, "\u{1b}") {
            c.esc_by_hotkey = true;
            press_hotkey();
        }
        if wait_for(path, "hidden", esc, Duration::from_secs(2)).is_none() {
            timed_out = true;
            eout!("cycle {i}: still not hidden");
        }
    }
    // Windows: the panel hands the foreground back before it hides and logs `hidden`.
    if let (Some(before), Some(after)) = (fg_before, foreground_window()) {
        c.focus_back = Some(before == after);
    }
    let f = |v: Option<f64>| v.map(|x| format!("{x:.1}")).unwrap_or("-".into());
    let mut kf = c.key_frame.clone();
    kf.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // Windows: whether the panel had the foreground, and whether it went back to the previous window after the hide.
    let win_note = match (c.shown_foreground, c.focus_back) {
        (Some(fg), Some(back)) => format!(
            " | panel foreground {} | focus back {}{}",
            if fg { "yes" } else { "NO" },
            if back { "yes" } else { "NO" },
            if c.esc_by_hotkey { " | hidden by hotkey" } else { "" }
        ),
        _ => String::new(),
    };
    out!(
        "cycle {i:>2}: hotkey {} shown {} focused {} frame {} ms | keys {}/{} typed_frame p50 {:.1} ms{win_note}",
        f(c.hotkey),
        f(c.shown),
        f(c.focused),
        f(c.frame),
        c.key_frame.len(),
        TYPED.len(),
        pct(&kf, 50.0)
    );
    sleep_ms(700);
    (c, timed_out)
}

/// `--run` (Windows): results.jsonl next to the exe. Rewired in phase 1.
#[cfg(windows)]
fn results_path() -> PathBuf {
    win::exe_dir().join("results.jsonl")
}

/// One round: the app logs to `log`, and the round's summary is appended to `results`.
#[allow(clippy::too_many_arguments)]
fn bench(
    stack: &str,
    log: &Path,
    results: &Path,
    pid: Option<u32>,
    cycles_n: usize,
    hidden_s: u64,
    shown_s: u64,
    run_id: &str,
    round: u64,
) -> i32 {
    #[cfg(target_os = "macos")]
    if !unsafe { AXIsProcessTrusted() } {
        eprintln!(
            "ERROR: this process may not post events. Grant the terminal app Accessibility\n\
             (System Settings > Privacy & Security > Accessibility), restart the terminal and run again."
        );
        return 1;
    }
    let path = log.to_path_buf();
    let Some(ready) = wait_ready(&path, pid, Duration::from_secs(60)) else {
        eout!("ERROR: no `ready` from the {stack} panel{} in {}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default(), path.display());
        return 1;
    };
    let pid = ready["pid"].as_u64().unwrap_or(0) as u32;
    if !alive(pid) {
        eout!("ERROR: pid {pid} from the last `ready` is not running");
        return 1;
    }
    out!("stack={stack} pid={pid} blink_cycle_ms={} log={}", ready["blink_cycle_ms"], path.display());
    if let Some(r) = ready["renderer"].as_str() {
        out!("renderer: {r}");
    }
    // Let launch work settle before the cold cycle.
    sleep_ms(2000);

    let mut cycles = vec![];
    let mut timeouts = 0;
    for i in 1..=cycles_n {
        if !alive(pid) {
            eout!("ERROR: the panel (pid {pid}) exited during cycle {i}");
            return 1;
        }
        let (c, to) = run_cycle(&path, pid, i);
        timeouts += to as usize;
        cycles.push(c);
    }

    out!("");
    let first = show_report("show, cycle 1 (cold)", &cycles[..1.min(cycles.len())]);
    let rest = if cycles.len() > 1 { show_report("show, cycles 2..N", &cycles[1..]) } else { Value::Null };
    let keys_first = key_report("keystrokes, cycle 1", &cycles[..1.min(cycles.len())]);
    let keys_rest = if cycles.len() > 1 { key_report("keystrokes, cycles 2..N", &cycles[1..]) } else { Value::Null };

    out!("\nhidden: idling {hidden_s} s...");
    let hidden = idle_window("hidden", pid, hidden_s);

    out!("shown: hotkey, then 3 s, then idling {shown_s} s...");
    let inject = now_us();
    press_hotkey();
    let shown_ok = wait_for(&path, "frame", inject, Duration::from_secs(2)).is_some();
    if !shown_ok {
        eout!("WARN: no `frame` after the shown-idle hotkey; the shown-idle numbers may be of a hidden panel");
    }
    sleep_ms(3000);
    let mut shown = idle_window("shown", pid, shown_s);
    shown["frame_seen"] = json!(shown_ok);
    let esc = now_us();
    if !press_to_pid(pid, KVK_ESCAPE, "\u{1b}") {
        eout!("WARN: the panel isn't the foreground window after the shown idle; hiding it with the hotkey");
        press_hotkey();
    }
    if wait_for(&path, "hidden", esc, Duration::from_secs(2)).is_none() {
        eout!("WARN: the panel did not log `hidden` after the shown-idle Esc");
    }

    let (bin_path, bin_bytes) = binary_bytes(pid).unwrap_or_default();
    out!("binary: {bin_path} {:.2} MB", bin_bytes as f64 / MB);

    let keys_dropped: usize = cycles.iter().map(|c| c.keys_dropped).sum();
    #[allow(unused_mut)]
    let mut summary = json!({
        "stack": stack, "run_id": run_id, "round": round, "ts_us": now_us(), "pid": pid,
        "cycles": cycles_n, "timeouts": timeouts, "keys_dropped": keys_dropped,
        "blink_cycle_ms": ready["blink_cycle_ms"],
        "binary": bin_path, "binary_bytes": bin_bytes, "binary_mb": bin_bytes as f64 / MB,
        "cycle1": first, "cycles_2_n": rest, "keystrokes_cycle1": keys_first, "keystrokes_2_n": keys_rest,
        "hidden_idle": hidden, "shown_idle": shown,
    });
    #[cfg(windows)]
    {
        let count = |f: fn(&Cycle) -> bool| cycles.iter().filter(|c| f(c)).count();
        summary["platform"] = json!("windows");
        summary["ready"] = ready.clone();
        summary["renderer"] = ready["renderer"].clone();
        summary["keys_not_foreground"] = json!(cycles.iter().map(|c| c.keys_not_foreground).sum::<usize>());
        summary["shows_not_foreground"] = json!(count(|c| c.shown_foreground == Some(false)));
        summary["hides_by_hotkey"] = json!(count(|c| c.esc_by_hotkey));
        summary["focus_not_returned"] = json!(count(|c| c.focus_back == Some(false)));
        out!(
            "windows: panel not foreground after {} of {cycles_n} shows; {} keys skipped; focus not back after {} hides; {} hides by hotkey",
            summary["shows_not_foreground"],
            summary["keys_not_foreground"],
            summary["focus_not_returned"],
            summary["hides_by_hotkey"]
        );
    }
    let out = results.to_path_buf();
    match std::fs::OpenOptions::new().create(true).append(true).open(&out) {
        Ok(mut f) => {
            let _ = writeln!(f, "{summary}");
            out!("appended the summary to {}", out.display());
        }
        Err(e) => eout!("WARN: could not append to {}: {e}", out.display()),
    }
    0
}

/// The summary's rows: (label, JSON pointer into a round's line; "" = timeouts + dropped keys).
#[cfg(target_os = "macos")]
const METRICS: &[(&str, &str)] = &[
    ("cold show: inject->frame (cycle 1), ms", "/cycle1/inject_to_frame/p50_ms"),
    ("show: inject->hotkey p50, ms", "/cycles_2_n/inject_to_hotkey/p50_ms"),
    ("show: inject->shown p50, ms", "/cycles_2_n/inject_to_shown/p50_ms"),
    ("show: inject->focused p50, ms", "/cycles_2_n/inject_to_focused/p50_ms"),
    ("show: inject->frame p50, ms", "/cycles_2_n/inject_to_frame/p50_ms"),
    ("show: inject->frame p95, ms", "/cycles_2_n/inject_to_frame/p95_ms"),
    ("show: inject->frame max, ms", "/cycles_2_n/inject_to_frame/max_ms"),
    ("key: inject->text p50, ms", "/keystrokes_2_n/inject_to_text/p50_ms"),
    ("key: inject->typed_frame p50, ms", "/keystrokes_2_n/inject_to_typed_frame/p50_ms"),
    ("key: inject->typed_frame p95, ms", "/keystrokes_2_n/inject_to_typed_frame/p95_ms"),
    ("key: inject->typed_frame max, ms", "/keystrokes_2_n/inject_to_typed_frame/max_ms"),
    ("hidden idle: CPU %", "/hidden_idle/cpu_pct"),
    ("hidden idle: wakeups/s", "/hidden_idle/wakeups_per_s"),
    ("hidden idle: footprint, MB", "/hidden_idle/footprint_mb"),
    ("shown idle: CPU %", "/shown_idle/cpu_pct"),
    ("shown idle: wakeups/s", "/shown_idle/wakeups_per_s"),
    ("shown idle: footprint, MB", "/shown_idle/footprint_mb"),
    ("release binary, MB", "/binary_mb"),
    ("timeouts + dropped keys", ""),
];

#[cfg(windows)]
const METRICS: &[(&str, &str)] = &[
    ("cold show: inject->frame (cycle 1), ms", "/cycle1/inject_to_frame/p50_ms"),
    ("show: inject->hotkey p50, ms", "/cycles_2_n/inject_to_hotkey/p50_ms"),
    ("show: inject->shown p50, ms", "/cycles_2_n/inject_to_shown/p50_ms"),
    ("show: inject->focused p50, ms", "/cycles_2_n/inject_to_focused/p50_ms"),
    ("show: inject->frame p50, ms", "/cycles_2_n/inject_to_frame/p50_ms"),
    ("show: inject->frame p95, ms", "/cycles_2_n/inject_to_frame/p95_ms"),
    ("show: inject->frame max, ms", "/cycles_2_n/inject_to_frame/max_ms"),
    ("key: inject->text p50, ms", "/keystrokes_2_n/inject_to_text/p50_ms"),
    ("key: inject->typed_frame p50, ms", "/keystrokes_2_n/inject_to_typed_frame/p50_ms"),
    ("key: inject->typed_frame p95, ms", "/keystrokes_2_n/inject_to_typed_frame/p95_ms"),
    ("key: inject->typed_frame max, ms", "/keystrokes_2_n/inject_to_typed_frame/max_ms"),
    ("hidden idle: CPU %", "/hidden_idle/cpu_pct"),
    ("hidden idle: wakeups/s", "/hidden_idle/wakeups_per_s"),
    ("hidden idle: private bytes, MB", "/hidden_idle/private_mb"),
    ("hidden idle: working set, MB", "/hidden_idle/working_set_mb"),
    ("hidden idle: GPU dedicated, MB", "/hidden_idle/gpu_dedicated_mb"),
    ("hidden idle: GPU shared, MB", "/hidden_idle/gpu_shared_mb"),
    ("shown idle: CPU %", "/shown_idle/cpu_pct"),
    ("shown idle: wakeups/s", "/shown_idle/wakeups_per_s"),
    ("shown idle: private bytes, MB", "/shown_idle/private_mb"),
    ("shown idle: working set, MB", "/shown_idle/working_set_mb"),
    ("shown idle: GPU dedicated, MB", "/shown_idle/gpu_dedicated_mb"),
    ("shown idle: GPU shared, MB", "/shown_idle/gpu_shared_mb"),
    ("release binary, MB", "/binary_mb"),
    ("shows with the panel not foreground", "/shows_not_foreground"),
    ("hides without focus back", "/focus_not_returned"),
    ("keys skipped (panel not foreground)", "/keys_not_foreground"),
    ("timeouts + dropped keys", ""),
];

/// The median over rounds of each headline number, per stack, for one `--run-id`, from `results`.
fn summary(run_id: &str, results: &Path) -> i32 {
    let Ok(text) = std::fs::read_to_string(results) else {
        eout!("ERROR: no {}", results.display());
        return 1;
    };
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["run_id"] == run_id)
        .collect();
    if rows.is_empty() {
        eout!("ERROR: no results with run_id {run_id}");
        return 1;
    }
    let stacks = ["slint", "slint-gl", "gpui"];
    out!("\nSUMMARY run {run_id}: median over rounds (min..max)");
    out!("  {:<40} {:>26} {:>26} {:>26}", "", "slint (wgpu)", "slint-gl", "gpui");
    for &(name, ptr) in METRICS {
        let cell = |stack: &str| -> String {
            let vals: Vec<f64> = rows
                .iter()
                .filter(|r| r["stack"] == stack)
                .filter_map(|r| {
                    if ptr.is_empty() {
                        Some((r["timeouts"].as_u64()? + r["keys_dropped"].as_u64()?) as f64)
                    } else {
                        r.pointer(ptr)?.as_f64()
                    }
                })
                .collect();
            if vals.is_empty() {
                return "-".into();
            }
            let (lo, hi) = vals.iter().fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
            format!("{:.2} ({:.2}..{:.2}) n={}", median(vals.clone()), lo, hi, vals.len())
        };
        out!("  {:<40} {:>26} {:>26} {:>26}", name, cell(stacks[0]), cell(stacks[1]), cell(stacks[2]));
    }
    // Windows: what each panel actually rendered with (its `ready`).
    for stack in stacks {
        let mut seen: Vec<&str> = rows.iter().filter(|r| r["stack"] == stack).filter_map(|r| r["renderer"].as_str()).collect();
        seen.dedup();
        for r in seen {
            out!("  renderer {stack}: {r}");
        }
    }
    0
}

/// `--run` (Windows): the whole benchmark, as run.sh does on macOS.
#[cfg(windows)]
fn run_all(args: &[String]) -> i32 {
    use std::sync::atomic::Ordering;
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let num = |k: &str, d: u64| get(k).and_then(|s| s.parse::<u64>().ok()).unwrap_or(d);
    let rounds = num("--rounds", 3).max(1);
    let cycles = num("--cycles", 20).max(1);
    let (hidden_s, shown_s) = (num("--hidden-idle", 30), num("--shown-idle", 10));
    let stacks: Vec<String> = get("--stacks")
        .unwrap_or_else(|| "slint,slint-gl,gpui".into())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(bad) = stacks.iter().find(|s| !["slint", "slint-gl", "gpui"].contains(&s.as_str())) {
        eprintln!("ERROR: unknown stack {bad} (slint, slint-gl, gpui)");
        return 2;
    }
    let dir = win::exe_dir();
    let exe_for = |stack: &str| dir.join(if stack == "gpui" { "gpui-panel.exe" } else { "slint-panel.exe" });
    let missing: Vec<String> =
        stacks.iter().map(|s| exe_for(s)).filter(|p| !p.exists()).map(|p| p.display().to_string()).collect();
    if !missing.is_empty() {
        eprintln!("ERROR: missing next to the harness: {}", missing.join(", "));
        eprintln!("Unzip the whole gpui-bench-win artifact into one folder and run .\\harness.exe --run from there.");
        return 1;
    }
    // A panel left over from an earlier run would hold the hotkey (and the new one would fail to start). Refuse; never
    // kill what this harness didn't launch.
    let running = win::running(&["slint-panel.exe", "gpui-panel.exe"]);
    if !running.is_empty() {
        let list: Vec<String> = running.iter().map(|(n, p)| format!("{n} (pid {p})")).collect();
        eprintln!("ERROR: already running: {}. Close it first (Task Manager > Details).", list.join(", "));
        return 1;
    }

    let run_id = win::local_run_id();
    let logs = dir.join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let txt = dir.join(format!("results-{run_id}.txt"));
    match std::fs::File::create(&txt) {
        Ok(f) => *TEE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f),
        Err(e) => eprintln!("WARN: could not create {}: {e}", txt.display()),
    }
    // Per stack and round: launch and `ready` ~2 s, settle 2 s, ~1.7 s per cycle, the two idle windows, 3 s shown
    // before the shown idle, 3 s between launches.
    let per = 2.0 + 2.0 + 1.7 * cycles as f64 + hidden_s as f64 + 3.0 + shown_s as f64 + 3.0;
    let minutes = (per * rounds as f64 * stacks.len() as f64 / 60.0).ceil() as u64;
    out!(
        "run {run_id}: {rounds} rounds x ({}), {cycles} cycles each; {}; {}; {}",
        stacks.join(", "),
        win::os_version(),
        win::cpu_name(),
        win::display_and_power()
    );
    out!("folder: {}", dir.display());
    out!("");
    out!("About to launch each panel in turn ({} interleaved by round), show it with Ctrl+Alt+Shift+F19, type", stacks.join(", "));
    out!("\"abcdefghij\" into it, hide it with Esc, and measure it idle. Keys are only sent while a panel is the");
    out!("foreground window.");
    out!("");
    out!("DON'T TOUCH THE KEYBOARD OR MOUSE for about {minutes} minutes, until SUMMARY appears. Leave this window in front;");
    out!("the screen is kept awake. Ctrl+C stops the run (and closes the panel it started).");
    for s in (1..=5).rev() {
        print!("\rstarting in {s} s... ");
        let _ = std::io::stdout().flush();
        sleep_ms(1000);
    }
    println!();
    win::keep_awake(true);
    win::kill_child_on_ctrl_c();

    let mut failed = 0;
    for round in 1..=rounds {
        for stack in &stacks {
            out!("\n== round {round}/{rounds}: {stack}");
            let log = log_path(stack);
            let _ = std::fs::write(&log, b""); // this launch's events only
            let out_log = logs.join(format!("{stack}.out.log"));
            let mut cmd = std::process::Command::new(exe_for(stack));
            cmd.env("BENCH_STACK", stack).current_dir(&dir);
            if stack == "slint-gl" {
                // The same Slint panel on femtovg's OpenGL renderer.
                cmd.env("BENCH_SLINT_RENDERER", "femtovg");
            }
            if let Ok(f) = std::fs::File::create(&out_log) {
                if let Ok(f2) = f.try_clone() {
                    cmd.stdout(f).stderr(f2);
                }
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    eout!("round {round} {stack}: could not start {}: {e}", exe_for(stack).display());
                    failed = 1;
                    continue;
                }
            };
            win::CHILD.store(child.id(), Ordering::SeqCst);
            if bench(stack, &log, &results_path(), Some(child.id()), cycles as usize, hidden_s, shown_s, &run_id, round) != 0 {
                eout!("round {round} {stack}: the harness failed (see above and {})", out_log.display());
                failed = 1;
            }
            let _ = child.kill();
            let _ = child.wait();
            win::CHILD.store(0, Ordering::SeqCst);
            let _ = std::fs::copy(&log, logs.join(format!("{run_id}-{stack}-r{round}.jsonl")));
            sleep_ms(3000);
        }
    }
    win::keep_awake(false);

    summary(&run_id, &results_path());
    out!("");
    out!("results: {} (run_id {run_id}); logs: {}\\{run_id}-*.jsonl; this output: {}", results_path().display(), logs.display(), txt.display());
    out!("Please send back {} and the logs folder.", txt.display());
    failed
}

const USAGE: &str = "\
usage: notrino-bench --stack <label> --log <file> --pid <pid> [--results <file>] [--cycles 20] [--hidden-idle 30] [--shown-idle 10] [--run-id ID] [--round N]
       notrino-bench --summary --run-id ID [--results <file>]
       notrino-bench seed --root <dir> --notes <n>
       notrino-bench --run [--rounds 3] [--cycles 20] [--stacks slint,slint-gl,gpui]   (Windows)
<label> is [a-z0-9-]+; --results defaults to results.jsonl in the working folder.";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2)
}

/// A results label: [a-z0-9-]+.
fn is_label(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    if args.first().is_some_and(|a| a == "seed") {
        let (Some(root), Some(notes)) = (get("--root"), get("--notes").and_then(|s| s.parse::<usize>().ok())) else {
            usage()
        };
        match seed::seed(Path::new(&root), notes) {
            Ok(n) => {
                println!("seeded {n} notes in {root}");
                std::process::exit(0)
            }
            Err(e) => {
                eprintln!("ERROR: seeding {root}: {e}");
                std::process::exit(1)
            }
        }
    }
    if args.iter().any(|a| a == "--run") {
        #[cfg(windows)]
        std::process::exit(run_all(&args));
        #[cfg(not(windows))]
        {
            eprintln!("--run is the Windows runner; on macOS use scripts/bench.sh");
            std::process::exit(2)
        }
    }
    let run_id = get("--run-id").unwrap_or_else(|| now_us().to_string());
    let results = PathBuf::from(get("--results").unwrap_or_else(|| "results.jsonl".into()));
    if args.iter().any(|a| a == "--summary") {
        std::process::exit(summary(&run_id, &results));
    }
    let (Some(stack), Some(log), Some(pid)) =
        (get("--stack").filter(|s| is_label(s)), get("--log"), get("--pid").and_then(|s| s.parse::<u32>().ok()))
    else {
        usage()
    };
    let num = |k: &str, d: u64| get(k).and_then(|s| s.parse::<u64>().ok()).unwrap_or(d);
    std::process::exit(bench(
        &stack,
        Path::new(&log),
        &results,
        Some(pid),
        num("--cycles", 20).max(1) as usize,
        num("--hidden-idle", 30),
        num("--shown-idle", 10),
        &run_id,
        num("--round", 1),
    ));
}

// ---- Windows -----------------------------------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, INVALID_HANDLE_VALUE, SYSTEMTIME};
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_MORE_DATA,
    };
    use windows_sys::Win32::System::Power::{
        GetSystemPowerStatus, SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
        SYSTEM_POWER_STATUS,
    };
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows_sys::Win32::System::SystemInformation::{GetLocalTime, OSVERSIONINFOW};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
        VK_CONTROL, VK_ESCAPE, VK_F19, VK_MENU, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    pub const VK_ESC: u16 = VK_ESCAPE;
    /// The panel `--run` launched (0 when none): Ctrl+C terminates it.
    pub static CHILD: AtomicU32 = AtomicU32::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut n = 0;
        unsafe {
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    }

    pub fn exe_dir() -> PathBuf {
        std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| PathBuf::from("."))
    }

    struct Process(HANDLE);
    impl Drop for Process {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }
    fn open(pid: u32, access: u32) -> Option<Process> {
        let h = unsafe { OpenProcess(access, 0, pid) };
        (!h.is_null()).then_some(Process(h))
    }

    pub fn alive(pid: u32) -> bool {
        let Some(p) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return false };
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(p.0, &mut code) != 0 && code == 259 } // STILL_ACTIVE
    }

    pub fn foreground_hwnd() -> usize {
        unsafe { GetForegroundWindow() as usize }
    }

    /// The pid that owns the foreground window.
    pub fn foreground_pid() -> Option<u32> {
        let h: HWND = unsafe { GetForegroundWindow() };
        if h.is_null() {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        (pid != 0).then_some(pid)
    }

    fn key(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send(inputs: &[INPUT]) {
        unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    }

    /// Ctrl+Alt+Shift+F19: modifiers and F19 down, 5 ms, F19 and modifiers up. Ctrl is held until Alt is up, so the
    /// Alt release never opens a window menu.
    pub fn press_hotkey() {
        send(&[key(VK_CONTROL, false), key(VK_MENU, false), key(VK_SHIFT, false), key(VK_F19, false)]);
        std::thread::sleep(std::time::Duration::from_millis(5));
        send(&[key(VK_F19, true), key(VK_SHIFT, true), key(VK_MENU, true), key(VK_CONTROL, true)]);
    }

    /// One key: down, 5 ms, up (as on macOS).
    pub fn press_key(vk: u16) {
        send(&[key(vk, false)]);
        std::thread::sleep(std::time::Duration::from_millis(5));
        send(&[key(vk, true)]);
    }

    pub struct Sample {
        pub at: Instant,
        /// User + kernel CPU time of all the process's threads, ended ones included (GetProcessTimes).
        pub cpu_ns: u64,
        /// Private bytes (commit charge) and working set (GetProcessMemoryInfo), bytes.
        pub private: u64,
        pub working_set: u64,
    }

    fn ft(t: FILETIME) -> u64 {
        ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) * 100
    }

    pub fn sample(pid: u32) -> Option<Sample> {
        let p = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ)?;
        let at = Instant::now();
        unsafe {
            let (mut c, mut e, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = (zeroed(), zeroed(), zeroed(), zeroed());
            if GetProcessTimes(p.0, &mut c, &mut e, &mut k, &mut u) == 0 {
                return None;
            }
            let mut m: PROCESS_MEMORY_COUNTERS_EX = zeroed();
            m.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            if GetProcessMemoryInfo(p.0, &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, m.cb) == 0 {
                return None;
            }
            Some(Sample { at, cpu_ns: ft(k) + ft(u), private: m.PrivateUsage as u64, working_set: m.WorkingSetSize as u64 })
        }
    }

    /// The process's GPU memory from PDH, bytes: `\GPU Process Memory(*)\Dedicated Usage` and `Shared Usage`, summed
    /// over the instances named `pid_<pid>_*` (one per adapter).
    pub fn gpu_memory(pid: u32) -> Result<(u64, u64), String> {
        unsafe {
            let mut q: isize = 0;
            let r = PdhOpenQueryW(null(), 0, &mut q);
            if r != 0 {
                return Err(format!("PdhOpenQueryW {r:#x}"));
            }
            let res = (|| {
                let mut counters = [0isize; 2];
                for (i, path) in [r"\GPU Process Memory(*)\Dedicated Usage", r"\GPU Process Memory(*)\Shared Usage"].iter().enumerate() {
                    let r = PdhAddEnglishCounterW(q, wide(path).as_ptr(), 0, &mut counters[i]);
                    if r != 0 {
                        return Err(format!("PdhAddEnglishCounterW({path}) {r:#x}"));
                    }
                }
                let r = PdhCollectQueryData(q);
                if r != 0 {
                    return Err(format!("PdhCollectQueryData {r:#x}"));
                }
                let prefix = format!("pid_{pid}_");
                let mut sums = [0u64; 2];
                let mut found = false;
                for (i, &c) in counters.iter().enumerate() {
                    let (mut size, mut count) = (0u32, 0u32);
                    let r = PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, null_mut());
                    if r != PDH_MORE_DATA {
                        return Err(format!("PdhGetFormattedCounterArrayW (size) {r:#x}"));
                    }
                    // u64s: the items need 8-byte alignment.
                    let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
                    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                    let r = PdhGetFormattedCounterArrayW(c, PDH_FMT_LARGE, &mut size, &mut count, items);
                    if r != 0 {
                        return Err(format!("PdhGetFormattedCounterArrayW {r:#x}"));
                    }
                    for it in std::slice::from_raw_parts(items, count as usize) {
                        // CStatus: PDH_CSTATUS_VALID_DATA (0) or PDH_CSTATUS_NEW_DATA (1).
                        if from_wide(it.szName).starts_with(&prefix) && it.FmtValue.CStatus <= 1 {
                            sums[i] += it.FmtValue.Anonymous.largeValue.max(0) as u64;
                            found = true;
                        }
                    }
                }
                if !found {
                    return Err(format!("no GPU Process Memory instance for pid {pid}"));
                }
                Ok((sums[0], sums[1]))
            })();
            PdhCloseQuery(q);
            res
        }
    }

    pub fn image_path(pid: u32) -> Option<String> {
        let p = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut buf = vec![0u16; 4096];
        let mut n = buf.len() as u32;
        if unsafe { QueryFullProcessImageNameW(p.0, 0, buf.as_mut_ptr(), &mut n) } == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..n as usize]))
    }

    /// Running processes with one of these exe names: (name, pid).
    pub fn running(names: &[&str]) -> Vec<(String, u32)> {
        let mut found = vec![];
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE || snap.is_null() {
                return found;
            }
            let mut e: PROCESSENTRY32W = zeroed();
            e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let name = from_wide(e.szExeFile.as_ptr());
                if names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
                    found.push((name, e.th32ProcessID));
                }
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        found
    }

    /// Local time as YYYYMMDD-HHMMSS (as run.sh's run id).
    pub fn local_run_id() -> String {
        let mut t: SYSTEMTIME = unsafe { zeroed() };
        unsafe { GetLocalTime(&mut t) };
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
    }

    pub fn os_version() -> String {
        use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
        let mut v: OSVERSIONINFOW = unsafe { zeroed() };
        v.dwOSVersionInfoSize = size_of::<OSVERSIONINFOW>() as u32;
        unsafe { RtlGetVersion(&mut v) };
        format!("Windows {}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber)
    }

    pub fn cpu_name() -> String {
        let mut buf = [0u16; 256];
        let mut n = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                wide(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0").as_ptr(),
                wide("ProcessorNameString").as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr() as *mut c_void,
                &mut n,
            )
        };
        if r != 0 {
            return std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "CPU ?".into());
        }
        from_wide(buf.as_ptr()).trim().to_string()
    }

    /// The primary display's refresh rate (GPUI draws on DWM's vsync), and AC power / battery saver.
    pub fn display_and_power() -> String {
        let mut dm: DEVMODEW = unsafe { zeroed() };
        dm.dmSize = size_of::<DEVMODEW>() as u16;
        let hz = if unsafe { EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0 {
            format!("{}x{} @ {} Hz", dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency)
        } else {
            "display ?".into()
        };
        let mut ps: SYSTEM_POWER_STATUS = unsafe { zeroed() };
        let power = if unsafe { GetSystemPowerStatus(&mut ps) } != 0 {
            let ac = match ps.ACLineStatus {
                1 => "AC power",
                0 => "ON BATTERY",
                _ => "power ?",
            };
            format!("{ac}{}", if ps.SystemStatusFlag == 1 { ", BATTERY SAVER ON" } else { "" })
        } else {
            "power ?".into()
        };
        format!("primary display {hz}; {power}")
    }

    /// Keeps the display and the system awake while the run lasts (as `caffeinate -dimsu` on macOS).
    pub fn keep_awake(on: bool) {
        let flags = if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
        unsafe { SetThreadExecutionState(flags) };
    }

    unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> i32 {
        let pid = CHILD.swap(0, Ordering::SeqCst);
        if pid != 0 {
            if let Some(p) = open(pid, PROCESS_TERMINATE) {
                TerminateProcess(p.0, 1);
            }
        }
        0 // and on to the default handler, which ends the harness
    }

    /// Ctrl+C (or closing the console) terminates the panel this harness launched, and only that one.
    pub fn kill_child_on_ctrl_c() {
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, t: u64, len: u64) -> Value {
        serde_json::json!({"ev": kind, "t_us": t, "len": len})
    }

    #[test]
    fn an_empty_field_each_show_times_every_key() {
        let evs = vec![
            ev("text", 110, 1),
            ev("typed_frame", 115, 1),
            ev("text", 210, 2),
            ev("typed_frame", 215, 2),
            ev("text", 310, 3),
            ev("typed_frame", 315, 3),
        ];
        let (text, frame, dropped) = match_keys(&evs, &[100, 200, 300]);
        assert_eq!((text.len(), frame.len(), dropped), (3, 3, 0));
        assert!((text[0] - 0.01).abs() < 1e-9);
    }

    #[test]
    fn a_kept_draft_times_every_key() {
        let evs = vec![
            ev("text", 50, 10),
            ev("text", 110, 11),
            ev("typed_frame", 115, 11),
            ev("text", 210, 12),
            ev("typed_frame", 215, 12),
            ev("text", 310, 13),
            ev("typed_frame", 315, 13),
        ];
        let (text, frame, dropped) = match_keys(&evs, &[100, 200, 300]);
        assert_eq!((text.len(), frame.len(), dropped), (3, 3, 0));
    }

    #[test]
    fn a_lost_key_counts_one_drop() {
        let evs = vec![ev("text", 250, 1), ev("typed_frame", 255, 1), ev("text", 350, 2), ev("typed_frame", 355, 2)];
        let (_, _, dropped) = match_keys(&evs, &[100, 200, 300]);
        assert_eq!(dropped, 1);
    }

    #[test]
    fn no_text_drops_every_key() {
        let (text, frame, dropped) = match_keys(&[], &[100, 200]);
        assert_eq!((text.len(), frame.len(), dropped), (0, 0, 2));
    }

    #[test]
    fn events_skip_unknown_kinds_and_a_torn_last_line() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("notrino.jsonl");
        std::fs::write(
            &log,
            concat!(
                "{\"stack\":\"notrino\",\"ev\":\"sandbox-on\",\"t_us\":5,\"dir\":\"/x\"}\n",
                "{\"stack\":\"notrino\",\"ev\":\"frame\",\"t_us\":10}\n",
                "{\"stack\":\"notrino\",\"ev\":\"hist_frame\",\"t_us\":11,\"g\":0.5}\n",
                "{\"stack\":\"notrino\",\"ev\":\"fra",
            ),
        )
        .unwrap();
        assert_eq!(find_after(&log, "frame", 0), Some(10));
        assert_eq!(find_after(&log, "frame", 11), None);
        assert_eq!(with_events(&log, |evs| evs.len()), 3);
        // The app finishes the torn line: the next read has it whole, so it was never consumed half-written.
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        std::io::Write::write_all(&mut f, b"me\",\"t_us\":12}\n").unwrap();
        assert_eq!(find_after(&log, "frame", 11), Some(12));
        assert_eq!(with_events(&log, |evs| evs.len()), 4);
    }

    #[test]
    fn percentiles_and_the_median() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
        assert_eq!(median(v.to_vec()), 5.5);
        // `pct` takes a percent, as the spike's callers pass it (`pct(&s, 50.0)`).
        assert!((5.0..=6.0).contains(&pct(&v, 50.0)) && (9.0..=10.0).contains(&pct(&v, 95.0)));
        assert_eq!(pct(&[4.0], 95.0), 4.0);
    }
}

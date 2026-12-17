//! Benchmark harness for the Slint and GPUI panels. It drives a running panel the same way for both stacks and
//! measures it: hotkey and keystroke latency from the panels' logs, then idle CPU and memory. ../README.md has the
//! contract and what every number means.
//!
//!   harness --stack slint|slint-gl|gpui [--pid PID] [--cycles 20] [--hidden-idle 30] [--shown-idle 10] [--run-id ID] [--round N]
//!   harness --summary --run-id ID

use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

/// kVK_F19. The hotkey is Ctrl+Opt+Cmd+F19 (never Notrino's Cmd+Shift+Space).
const KVK_F19: u16 = 0x50;
const KVK_ESCAPE: u16 = 0x35;
/// What each cycle types: "abcdefghij" by ANSI key code, and each event carries its character too, so the keyboard
/// layout doesn't matter.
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

fn log_path(stack: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap()).join(format!("Library/Logs/notrino-bench/{stack}.jsonl"))
}

fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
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

/// Every other key goes to the panel's process only (CGEventPostToPid), never to the system or another app.
fn press_to_pid(pid: u32, code: u16, text: &str) {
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
    println!("  {:<26} n={:<4} p50={:>8.2}  p95={:>8.2}  max={:>8.2}", name, s.len(), p50, p95, max);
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
}

/// ms from `inject` to the first `ev` at or after it.
fn latency(evs: &[Value], ev: &str, inject: u64) -> Option<f64> {
    evs.iter().filter(|v| v["ev"] == ev && t_of(v) >= inject).map(t_of).min().map(|t| (t - inject) as f64 / 1000.0)
}

fn show_report(label: &str, cycles: &[Cycle]) -> Value {
    println!("{label} ({} cycles)  [ms from injection]", cycles.len());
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
    println!("{label} ({n} keystrokes)  [ms from injection]");
    json!({
        "inject_to_text": stat_row("key inject->text", cycles.iter().flat_map(|c| c.key_text.clone()).collect()),
        "inject_to_typed_frame": stat_row("key inject->typed_frame", cycles.iter().flat_map(|c| c.key_frame.clone()).collect()),
        "dropped": cycles.iter().map(|c| c.keys_dropped).sum::<usize>(),
    })
}

// ---- process metrics ---------------------------------------------------------------------------------------------

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
}

/// Mach time units to ns (on Apple silicon CPU times come in ticks of 125/3 ns).
fn ticks_to_ns(t: u64) -> u64 {
    let mut tb = MachTimebaseInfo { numer: 0, denom: 0 };
    unsafe { mach_timebase_info(&mut tb) };
    if tb.denom == 0 {
        return t;
    }
    (t as u128 * tb.numer as u128 / tb.denom as u128) as u64
}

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
fn footprint_cli(pid: u32) -> Value {
    let Ok(o) = Command::new("footprint").arg(pid.to_string()).output() else { return Value::Null };
    parse_footprint(&String::from_utf8_lossy(&o.stdout))
}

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
    println!(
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

// ---- the run -----------------------------------------------------------------------------------------------------

/// One cycle: hotkey -> `frame` (2 s), 10 keys 60 ms apart, 300 ms, Esc -> `hidden`, 700 ms.
fn run_cycle(path: &Path, pid: u32, since: u64, i: usize) -> (Cycle, bool) {
    let mut timed_out = false;
    let inject = now_us();
    press_hotkey();
    if wait_for(path, "frame", inject, Duration::from_secs(2)).is_none() {
        timed_out = true;
        eprintln!("cycle {i}: timeout waiting for `frame`");
    }
    let mut c = with_events(path, |evs| Cycle {
        hotkey: latency(evs, "hotkey", inject),
        shown: latency(evs, "shown", inject),
        focused: latency(evs, "focused", inject),
        frame: latency(evs, "frame", inject),
        ..Default::default()
    });

    // The text so far (the draft is kept across hides): each key should add one character to it.
    let base = with_events(path, |evs| {
        evs.iter().filter(|v| v["ev"] == "text" && t_of(v) >= since).max_by_key(|v| t_of(v)).map(len_of).unwrap_or(0)
    });
    let mut injects = vec![];
    for (code, ch) in TYPED {
        let t = now_us();
        injects.push(t);
        press_to_pid(pid, code, ch);
        let next = t + KEY_GAP.as_micros() as u64;
        let now = now_us();
        if next > now {
            std::thread::sleep(Duration::from_micros(next - now));
        }
    }
    sleep_ms(300);
    with_events(path, |evs| {
        for (k, &inj) in injects.iter().enumerate() {
            let want = base + k as u64 + 1;
            let text = evs.iter().filter(|v| v["ev"] == "text" && t_of(v) >= inj && len_of(v) >= want).map(t_of).min();
            let Some(text) = text else {
                c.keys_dropped += 1;
                continue;
            };
            c.key_text.push((text - inj) as f64 / 1000.0);
            let frame = evs.iter().filter(|v| v["ev"] == "typed_frame" && t_of(v) >= text && len_of(v) >= want).map(t_of).min();
            match frame {
                Some(f) => c.key_frame.push((f - inj) as f64 / 1000.0),
                None => c.keys_dropped += 1,
            }
        }
    });

    let esc = now_us();
    press_to_pid(pid, KVK_ESCAPE, "\u{1b}");
    if wait_for(path, "hidden", esc, Duration::from_secs(2)).is_none() {
        eprintln!("cycle {i}: timeout waiting for `hidden`; Esc again");
        let esc = now_us();
        press_to_pid(pid, KVK_ESCAPE, "\u{1b}");
        if wait_for(path, "hidden", esc, Duration::from_secs(2)).is_none() {
            timed_out = true;
            eprintln!("cycle {i}: still not hidden");
        }
    }
    let f = |v: Option<f64>| v.map(|x| format!("{x:.1}")).unwrap_or("-".into());
    let mut kf = c.key_frame.clone();
    kf.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "cycle {i:>2}: hotkey {} shown {} focused {} frame {} ms | keys {}/{} typed_frame p50 {:.1} ms",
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

fn results_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../results.jsonl")
}

fn bench(stack: &str, pid: Option<u32>, cycles_n: usize, hidden_s: u64, shown_s: u64, run_id: &str, round: u64) -> i32 {
    if !unsafe { AXIsProcessTrusted() } {
        eprintln!(
            "ERROR: this process may not post events. Grant the terminal app Accessibility\n\
             (System Settings > Privacy & Security > Accessibility), restart the terminal and run again."
        );
        return 1;
    }
    let path = log_path(stack);
    let Some(ready) = wait_ready(&path, pid, Duration::from_secs(60)) else {
        eprintln!("ERROR: no `ready` from the {stack} panel{} in {}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default(), path.display());
        return 1;
    };
    let pid = ready["pid"].as_u64().unwrap_or(0) as u32;
    if !alive(pid) {
        eprintln!("ERROR: pid {pid} from the last `ready` is not running");
        return 1;
    }
    let since = t_of(&ready);
    println!("stack={stack} pid={pid} blink_cycle_ms={} log={}", ready["blink_cycle_ms"], path.display());
    // Let launch work settle before the cold cycle.
    sleep_ms(2000);

    let mut cycles = vec![];
    let mut timeouts = 0;
    for i in 1..=cycles_n {
        if !alive(pid) {
            eprintln!("ERROR: the panel (pid {pid}) exited during cycle {i}");
            return 1;
        }
        let (c, to) = run_cycle(&path, pid, since, i);
        timeouts += to as usize;
        cycles.push(c);
    }

    println!();
    let first = show_report("show, cycle 1 (cold)", &cycles[..1.min(cycles.len())]);
    let rest = if cycles.len() > 1 { show_report("show, cycles 2..N", &cycles[1..]) } else { Value::Null };
    let keys_first = key_report("keystrokes, cycle 1", &cycles[..1.min(cycles.len())]);
    let keys_rest = if cycles.len() > 1 { key_report("keystrokes, cycles 2..N", &cycles[1..]) } else { Value::Null };

    println!("\nhidden: idling {hidden_s} s...");
    let hidden = idle_window("hidden", pid, hidden_s);

    println!("shown: hotkey, then 3 s, then idling {shown_s} s...");
    let inject = now_us();
    press_hotkey();
    let shown_ok = wait_for(&path, "frame", inject, Duration::from_secs(2)).is_some();
    if !shown_ok {
        eprintln!("WARN: no `frame` after the shown-idle hotkey; the shown-idle numbers may be of a hidden panel");
    }
    sleep_ms(3000);
    let mut shown = idle_window("shown", pid, shown_s);
    shown["frame_seen"] = json!(shown_ok);
    let esc = now_us();
    press_to_pid(pid, KVK_ESCAPE, "\u{1b}");
    if wait_for(&path, "hidden", esc, Duration::from_secs(2)).is_none() {
        eprintln!("WARN: the panel did not log `hidden` after the shown-idle Esc");
    }

    let (bin_path, bin_bytes) = binary_bytes(pid).unwrap_or_default();
    println!("binary: {bin_path} {:.2} MB", bin_bytes as f64 / MB);

    let keys_dropped: usize = cycles.iter().map(|c| c.keys_dropped).sum();
    let summary = json!({
        "stack": stack, "run_id": run_id, "round": round, "ts_us": now_us(), "pid": pid,
        "cycles": cycles_n, "timeouts": timeouts, "keys_dropped": keys_dropped,
        "blink_cycle_ms": ready["blink_cycle_ms"],
        "binary": bin_path, "binary_bytes": bin_bytes, "binary_mb": bin_bytes as f64 / MB,
        "cycle1": first, "cycles_2_n": rest, "keystrokes_cycle1": keys_first, "keystrokes_2_n": keys_rest,
        "hidden_idle": hidden, "shown_idle": shown,
    });
    let out = results_path();
    match std::fs::OpenOptions::new().create(true).append(true).open(&out) {
        Ok(mut f) => {
            let _ = writeln!(f, "{summary}");
            println!("appended the summary to {}", out.display());
        }
        Err(e) => eprintln!("WARN: could not append to {}: {e}", out.display()),
    }
    0
}

/// The median over rounds of each headline number, per stack, for one `--run-id`.
fn summary(run_id: &str) -> i32 {
    let Ok(text) = std::fs::read_to_string(results_path()) else {
        eprintln!("ERROR: no {}", results_path().display());
        return 1;
    };
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["run_id"] == run_id)
        .collect();
    if rows.is_empty() {
        eprintln!("ERROR: no results with run_id {run_id}");
        return 1;
    }
    let metrics: [(&str, &str); 19] = [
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
    let stacks = ["slint", "slint-gl", "gpui"];
    println!("\nSUMMARY run {run_id}: median over rounds (min..max)");
    println!("  {:<40} {:>26} {:>26} {:>26}", "", "slint (wgpu)", "slint-gl", "gpui");
    for (name, ptr) in metrics {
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
        println!("  {:<40} {:>26} {:>26} {:>26}", name, cell(stacks[0]), cell(stacks[1]), cell(stacks[2]));
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let run_id = get("--run-id").unwrap_or_else(|| now_us().to_string());
    if args.iter().any(|a| a == "--summary") {
        std::process::exit(summary(&run_id));
    }
    let Some(stack) = get("--stack").filter(|s| s == "slint" || s == "slint-gl" || s == "gpui") else {
        eprintln!("usage: harness --stack slint|gpui [--pid PID] [--cycles 20] [--hidden-idle 30] [--shown-idle 10] [--run-id ID] [--round N]\n       harness --summary --run-id ID");
        std::process::exit(2)
    };
    let num = |k: &str, d: u64| get(k).and_then(|s| s.parse::<u64>().ok()).unwrap_or(d);
    let pid = get("--pid").and_then(|s| s.parse::<u32>().ok());
    std::process::exit(bench(
        &stack,
        pid,
        num("--cycles", 20).max(1) as usize,
        num("--hidden-idle", 30),
        num("--shown-idle", 10),
        &run_id,
        num("--round", 1),
    ));
}

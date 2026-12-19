//! Feel regression tests: every `tests/gestures/*.jsonl` replays headless through the motion rules and must meet its label.
//! `tests/gestures/README.md` says how to record and label a gesture.
use notrino_app::motion::config::MotionConfig;
use notrino_app::motion::record::{parse_jsonl, replay, to_jsonl, Expect, Meta, Start};
use notrino_app::motion::scroll::{Phase, ScrollEv};
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/gestures")
}

fn files() -> Vec<PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir())
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[test]
fn every_recorded_gesture_meets_its_expectation() {
    let files = files();
    assert!(files.len() >= 10, "expected the seed gestures, found {}", files.len());
    let cfg = MotionConfig::default();
    let mut failures = vec![];
    for f in &files {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        match parse_jsonl(&std::fs::read_to_string(f).unwrap()) {
            Err(e) => failures.push(format!("{name}: unreadable: {e}")),
            Ok((meta, evs)) => {
                if meta.expect == Expect::Unlabeled {
                    failures.push(format!("{name}: expect is still \"?\": label it (see README.md)"));
                    continue;
                }
                let got = replay(&meta, &evs, &cfg);
                if !meta.expect.matches(got) {
                    failures.push(format!("{name}: expected {:?}, got {:?}  ({})", meta.expect, got, meta.note));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} of {} gestures failed:\n{}", failures.len(), files.len(), failures.join("\n"));
}

// ---- seed generation: `cargo test -p notrino-app --test gestures -- --ignored write_seed_gestures` ----

fn ev(t: f64, dy: f64, phase: Phase, mom: Phase, precise: bool) -> ScrollEv {
    ScrollEv { t, dy, phase, mom, precise, alt: false }
}
fn finger(t: f64, dy: f64, phase: Phase) -> ScrollEv {
    ev(t, dy, phase, Phase::None, true)
}
/// Began, then 8 ms Changed events traveling `total` px over `dur` ms. Returns the last time.
fn pull(v: &mut Vec<ScrollEv>, t0: f64, sg: f64, total: f64, dur: f64) -> f64 {
    let n = (dur / 8.0).round().max(1.0) as usize;
    v.push(finger(t0, 2.0 * sg, Phase::Began));
    for i in 1..=n {
        v.push(finger(t0 + i as f64 * 8.0, sg * (total - 2.0) / n as f64, Phase::Changed));
    }
    t0 + n as f64 * 8.0
}
fn fling(v: &mut Vec<ScrollEv>, t0: f64, sg: f64, px: f64, n: usize) -> f64 {
    for i in 0..n {
        v.push(ev(t0 + i as f64 * 8.0, sg * px, Phase::None, Phase::Changed, true));
    }
    t0 + (n - 1) as f64 * 8.0
}

#[test]
#[ignore]
fn write_seed_gestures() {
    let mut out: Vec<(&str, Start, Expect, &str, Vec<ScrollEv>)> = vec![];
    for (start, sg, tag) in [(Start::Closed, 1.0, "open"), (Start::Open, -1.0, "close")] {
        let mut v = vec![];
        let e = pull(&mut v, 0.0, sg, 110.0, 300.0);
        v.push(finger(e + 8.0, 0.0, Phase::Ended));
        out.push((if sg > 0.0 { "deliberate-open" } else { "deliberate-close" }, start, Expect::Commit, "deliberate 110 px pull, lift", v));

        let mut v = vec![];
        let e = pull(&mut v, 0.0, sg, 80.0, 300.0);
        v.push(finger(e + 8.0, 0.0, Phase::Ended));
        out.push((if sg > 0.0 { "under-distance-open" } else { "under-distance-close" }, start, Expect::Bounce, "80 px pull lifted short of commit", v));
        let _ = tag;
    }
    // resting: reaches commit, fingers keep reporting zero movement, never lifts (cancelled by the 5 s silence rule)
    let mut v = vec![];
    let e = pull(&mut v, 0.0, 1.0, 110.0, 300.0);
    for i in 1..=60 {
        v.push(finger(e + i as f64 * 100.0, 0.0, Phase::Changed));
    }
    out.push(("resting-open", Start::Closed, Expect::Bounce, "past commit but never lifts", v));
    // cancelled
    let mut v = vec![];
    let e = pull(&mut v, 0.0, 1.0, 110.0, 300.0);
    v.push(finger(e + 8.0, 0.0, Phase::Cancelled));
    out.push(("cancelled-open", Start::Closed, Expect::Bounce, "system cancelled the gesture", v));
    // fling into the bottom of the list: momentum only
    let mut v = vec![];
    fling(&mut v, 0.0, -1.0, 30.0, 100);
    out.push(("fling-into-bottom-close", Start::Open, Expect::Bounce, "momentum alone must never close the drawer", v));
    // blocked follow-up flick right after a fast arrival
    let mut v = vec![];
    let e = fling(&mut v, 0.0, 1.0, 24.0, 15);
    let g = pull(&mut v, e + 100.0, 1.0, 300.0, 120.0);
    v.push(finger(g + 8.0, 0.0, Phase::Ended));
    out.push(("blocked-follow-up-flick-open", Start::Closed, Expect::Blocked, "flick 100 ms after a fast arrival is locked out", v));
    // rescued slow pull after the same arrival
    let mut v = vec![];
    let e = fling(&mut v, 0.0, 1.0, 24.0, 15);
    let g = pull(&mut v, e + 100.0, 1.0, 280.0, 560.0);
    v.push(finger(g + 8.0, 0.0, Phase::Ended));
    out.push(("rescued-slow-pull-open", Start::Closed, Expect::Commit, "slow deliberate pull after an arrival is rescued", v));
    // rapid-flick pair: an errant flick, then a pull 500 ms later that lifts at once is held back
    let mut v = vec![];
    let a = pull(&mut v, 0.0, 1.0, 30.0, 24.0);
    v.push(finger(a + 8.0, 0.0, Phase::Ended));
    let b = pull(&mut v, 500.0, 1.0, 110.0, 120.0);
    v.push(finger(b + 8.0, 0.0, Phase::Ended));
    out.push(("rapid-flick-pair-open", Start::Closed, Expect::Bounce, "second flick reaches commit and lifts without the rhythm hold", v));
    // phase-less wheel open: 11 wheel ticks of a quarter line (10 px at the default wheel_line_px), then idle
    let v: Vec<_> = (0..11).map(|i| ev(i as f64 * 10.0, 0.25, Phase::None, Phase::None, false)).collect();
    out.push(("phaseless-wheel-open", Start::Closed, Expect::Commit, "mouse wheel burst, lifted by the 110 ms idle rule", v));

    std::fs::create_dir_all(dir()).unwrap();
    for (name, start, expect, note, evs) in out {
        let meta = Meta { start, expect, note: note.into(), content_h: 2000.0, view_h: 420.0 };
        std::fs::write(dir().join(format!("{name}.jsonl")), to_jsonl(&meta, &evs)).unwrap();
    }
}

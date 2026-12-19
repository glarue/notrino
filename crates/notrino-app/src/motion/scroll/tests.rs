//! ScrollMachine tests: a simulated clock drives the machine on an 8 ms tick grid and checks every frame.
use super::*;
use crate::motion::config::SettleCfg;
use proptest::prelude::*;

const TICK: Ms = 8.0;

fn finger(t: Ms, dy: f64, phase: Phase) -> ScrollEv {
    ScrollEv { t, dy, phase, mom: Phase::None, precise: true, alt: false }
}
fn mom(t: Ms, dy: f64) -> ScrollEv {
    ScrollEv { t, dy, phase: Phase::None, mom: Phase::Changed, precise: true, alt: false }
}
/// A phase-less wheel event worth `px` pixels (the device reports lines).
fn wheel(t: Ms, px: f64) -> ScrollEv {
    ScrollEv { t, dy: px / MotionConfig::default().guard.wheel_line_px, phase: Phase::None, mom: Phase::None, precise: false, alt: false }
}

/// A finger gesture toward the destination (`sg` = +1 open, -1 close): `Began`, then `Changed` events at 8 ms
/// so the whole gesture travels `total` px over `dur` ms. No lift. Returns the events and the time of the last one.
fn pull(t0: Ms, sg: f64, total: f64, dur: Ms) -> (Vec<ScrollEv>, Ms) {
    let n = (dur / TICK).round().max(1.0) as usize;
    let mut v = vec![finger(t0, 2.0 * sg, Phase::Began)];
    for i in 1..=n {
        v.push(finger(t0 + i as f64 * TICK, sg * (total - 2.0) / n as f64, Phase::Changed));
    }
    (v, t0 + n as f64 * TICK)
}

/// Momentum arriving at an edge: `n` events of `px` each, 8 ms apart. Returns the events and the last time.
fn fling(t0: Ms, sg: f64, px: f64, n: usize) -> (Vec<ScrollEv>, Ms) {
    let v: Vec<_> = (0..n).map(|i| mom(t0 + i as f64 * TICK, sg * px)).collect();
    let end = t0 + (n - 1) as f64 * TICK;
    (v, end)
}

fn ctx() -> Ctx {
    Ctx { editor_at_top: true, list_content_h: 5000.0, list_view_h: 420.0, has_more: false, gate_shut: false }
}

/// Drives a machine on an 8 ms tick grid and records everything it emits.
struct Sim {
    m: ScrollMachine,
    ctx: Ctx,
    t: Ms,
    frames: Vec<Frame>,
    events: Vec<(Ms, Event)>,
    consumed: Vec<bool>,
    /// `scroll_to` and `reset` legitimately jump a frame (hidden panel, programmatic scroll): skip the next check.
    skip_jump: bool,
    /// Random-stream properties scroll by hundreds of px per event: only scenarios turn the jump check on.
    check_jumps: bool,
}

impl Sim {
    fn new() -> Sim {
        Sim {
            m: ScrollMachine::new(&MotionConfig::default()),
            ctx: ctx(),
            t: 0.0,
            frames: vec![],
            events: vec![],
            consumed: vec![],
            skip_jump: false,
            check_jumps: true,
        }
    }
    /// Drawer opened by key and settled, list at the newest row.
    fn opened() -> Sim {
        let mut s = Sim::new();
        s.m.open_by_key(0.0);
        s.run_for(1000.0);
        assert!(s.m.is_open() && s.last().g == 1.0, "g {}", s.last().g);
        s.events.clear();
        s
    }
    fn for_edge(e: E) -> Sim {
        match e {
            E::Open => Sim::new(),
            E::Close => Sim::opened(),
        }
    }
    fn last(&self) -> &Frame {
        self.frames.last().expect("a frame")
    }
    fn max_top(&self) -> f64 {
        (self.ctx.list_content_h - self.ctx.list_view_h).max(0.0)
    }
    fn reset(&mut self) {
        self.m.reset();
        self.skip_jump = true;
    }
    fn scroll_to(&mut self, top: f64) {
        self.m.scroll_to(top);
        self.skip_jump = true;
    }
    fn step(&mut self) {
        self.t += TICK;
        let f = self.m.tick(self.t, &self.ctx);
        if let Some(p) = self.frames.last().filter(|_| self.check_jumps) {
            // frames never jump: g by <= 0.25 and list_top by <= 400 px per 8 ms tick, in every scenario
            if !self.skip_jump {
                assert!((f.g - p.g).abs() <= 0.25, "g jumped {} -> {} at t={}", p.g, f.g, self.t);
                assert!(
                    (f.list_top - p.list_top).abs() <= 400.0,
                    "list_top jumped {} -> {} at t={}",
                    p.list_top,
                    f.list_top,
                    self.t
                );
            }
            self.skip_jump = false;
        }
        self.frames.push(f);
        self.collect();
    }
    fn collect(&mut self) {
        for e in self.m.drain_events() {
            self.events.push((self.t, e));
        }
    }
    fn run_until(&mut self, t: Ms) {
        while self.t + TICK <= t {
            self.step();
        }
    }
    fn run_for(&mut self, ms: Ms) {
        let end = self.t + ms;
        self.run_until(end);
    }
    /// Delivers the events (ticking in between) without settling afterwards.
    fn feed(&mut self, evs: &[ScrollEv]) {
        for e in evs {
            self.run_until(e.t);
            let c = self.m.on_scroll(e, &self.ctx);
            self.consumed.push(c);
            self.collect();
        }
    }
    /// Delivers the events, then lets everything settle for 1 s (a full-height band takes ~0.8 s to spring back). Returns the events emitted meanwhile.
    fn run(&mut self, evs: &[ScrollEv]) -> Vec<Event> {
        let from = self.events.len();
        self.feed(evs);
        self.run_for(1000.0);
        self.events[from..].iter().map(|(_, e)| *e).collect()
    }
    fn clean(&self) -> Vec<Event> {
        self.events.iter().map(|(_, e)| *e).filter(|e| !matches!(e, Event::ArmedChanged(_))).collect()
    }
    fn start(&self) -> Ms {
        self.t + 100.0
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum E {
    Open,
    Close,
}
impl E {
    fn sg(self) -> f64 {
        if self == E::Open {
            1.0
        } else {
            -1.0
        }
    }
    fn commit(self) -> Event {
        if self == E::Open {
            Event::Opened
        } else {
            Event::Closed
        }
    }
    /// Drawer openness once the gesture has finished without committing.
    fn rest_g(self) -> f64 {
        if self == E::Open {
            0.0
        } else {
            1.0
        }
    }
    fn end_g(self) -> f64 {
        1.0 - self.rest_g()
    }
}

macro_rules! both_edges {
    ($f:ident, $open:ident, $close:ident) => {
        #[test]
        fn $open() {
            $f(E::Open)
        }
        #[test]
        fn $close() {
            $f(E::Close)
        }
    };
}

fn deliberate_pull_commits_on_lift(e: E) {
    let mut s = Sim::for_edge(e);
    let (evs, end) = pull(s.start(), e.sg(), 110.0, 300.0);
    s.feed(&evs);
    s.run_for(100.0);
    assert!(s.clean().is_empty(), "committed before the lift: {:?}", s.clean());
    let p = s.last().pull.expect("a live pull");
    assert!(p.armed && p.releasable && p.progress >= 1.0 && p.hold == 1.0 && !p.springing, "{p:?}");
    assert_eq!(p.dir, if e == E::Open { Dir::Open } else { Dir::Close });
    let t = s.t + TICK;
    s.run(&[finger(t.max(end + 8.0), 0.0, Phase::Ended)]);
    assert_eq!(s.clean(), vec![e.commit()]);
    assert_eq!(s.m.is_open(), e == E::Open);
    assert_eq!(s.last().g, e.end_g());
    assert!(s.last().pull.is_none() && !s.last().busy);
    assert!(s.events.iter().any(|(_, ev)| *ev == Event::ArmedChanged(true)));
}
both_edges!(
    deliberate_pull_commits_on_lift,
    open_deliberate_pull_commits_on_lift,
    close_deliberate_pull_commits_on_lift
);

fn under_distance_springs_back(e: E) {
    let mut s = Sim::for_edge(e);
    let (mut evs, end) = pull(s.start(), e.sg(), 80.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert!(s.clean().is_empty());
    assert_eq!(s.last().g, e.rest_g());
    assert!(s.last().pull.is_none());
    assert_eq!(s.m.is_open(), e == E::Close);
    // the drawer really followed the finger while it was down
    let g_peak = s.frames.iter().map(|f| (f.g - e.rest_g()).abs()).fold(0.0, f64::max);
    assert!(g_peak > 0.05, "peak {g_peak}");
}
both_edges!(under_distance_springs_back, open_under_distance_springs_back, close_under_distance_springs_back);

fn resting_finger_never_commits(e: E) {
    // fingers still reporting zero movement: still a live pull, never a commit
    let mut s = Sim::for_edge(e);
    let (mut evs, end) = pull(s.start(), e.sg(), 110.0, 300.0);
    for i in 1..=60 {
        evs.push(finger(end + i as f64 * 100.0, 0.0, Phase::Changed));
    }
    s.run(&evs);
    assert!(s.clean().is_empty(), "{:?}", s.clean());
    assert!(s.last().pull.is_some_and(|p| p.releasable));
    // silence: the pull cancels after 5000 ms of no events, still no commit
    let mut s = Sim::for_edge(e);
    let (evs, end) = pull(s.start(), e.sg(), 110.0, 300.0);
    s.feed(&evs);
    s.run_until(end + 4500.0);
    assert!(s.last().pull.is_some_and(|p| !p.springing), "cancelled too early");
    s.run_until(end + 5300.0);
    assert!(s.last().pull.is_none_or(|p| p.springing), "still live after 5.3 s: {:?}", s.last().pull);
    s.run_for(1000.0);
    assert!(s.clean().is_empty());
    assert!(s.last().pull.is_none());
    assert_eq!(s.last().g, e.rest_g());
}
both_edges!(resting_finger_never_commits, open_resting_finger_never_commits, close_resting_finger_never_commits);

fn cancelled_never_commits(e: E) {
    let mut s = Sim::for_edge(e);
    let (mut evs, end) = pull(s.start(), e.sg(), 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Cancelled));
    s.run(&evs);
    assert!(s.clean().is_empty());
    assert_eq!(s.last().g, e.rest_g());
    assert!(s.last().pull.is_none());
}
both_edges!(cancelled_never_commits, open_cancelled_never_commits, close_cancelled_never_commits);

fn momentum_only_bounces(e: E) {
    let mut s = Sim::for_edge(e);
    let (evs, _) = fling(s.start(), e.sg(), 30.0, 100); // 3000 px
    s.run(&evs);
    assert!(s.clean().is_empty(), "{:?}", s.clean());
    assert!(s.frames.iter().all(|f| f.pull.is_none_or(|p| !p.armed && !p.releasable)));
    let bounced = s.frames.iter().filter_map(|f| f.pull).any(|p| p.springing);
    assert!(bounced, "momentum at the edge should visibly bounce");
    assert_eq!(s.last().g, e.rest_g());
    assert!(s.last().pull.is_none());
}
both_edges!(momentum_only_bounces, open_momentum_only_bounces, close_momentum_only_bounces);

/// A fast fling arrives at the edge. Returns the time of its last event.
fn arrive(s: &mut Sim, e: E) -> Ms {
    if e == E::Close {
        let near = s.max_top() - 100.0;
        s.scroll_to(near);
        s.run_for(40.0);
    }
    let (evs, end) = fling(s.start(), e.sg(), 24.0, 15); // 3000 px/s
    s.feed(&evs);
    end
}

fn fast_arrival_locks_then_slow_pull_rescues(e: E) {
    // a follow-up flick 100 ms after the arrival is blocked: never armed, never commits
    let mut s = Sim::for_edge(e);
    let end = arrive(&mut s, e);
    let (mut evs, gend) = pull(end + 100.0, e.sg(), 300.0, 120.0); // 2500 px/s
    evs.push(finger(gend + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert!(s.clean().is_empty(), "{:?}", s.clean());
    assert!(s.frames.iter().filter_map(|f| f.pull).any(|p| !p.armed), "never saw the blocked pull");
    assert!(s.frames.iter().filter_map(|f| f.pull).all(|p| !p.releasable));

    // the same arrival, then a slow deliberate pull (500 px/s) is rescued after 60 ms and commits
    let mut s = Sim::for_edge(e);
    let end = arrive(&mut s, e);
    let (mut evs, gend) = pull(end + 100.0, e.sg(), 280.0, 560.0); // 500 px/s
    evs.push(finger(gend + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![e.commit()]);
}
both_edges!(
    fast_arrival_locks_then_slow_pull_rescues,
    open_fast_arrival_locks_then_slow_pull_rescues,
    close_fast_arrival_locks_then_slow_pull_rescues
);

fn rapid_flicks_need_hold(e: E) {
    let setup = |s: &mut Sim| -> Ms {
        let t0 = s.start();
        let (mut a, aend) = pull(t0, e.sg(), 30.0, 24.0); // errant
        a.push(finger(aend + 8.0, 0.0, Phase::Ended));
        s.feed(&a);
        t0 + 500.0
    };
    // the second gesture starts 500 ms after the first, reaches commit and lifts at once: held back
    let mut s = Sim::for_edge(e);
    let t1 = setup(&mut s);
    let (mut b, bend) = pull(t1, e.sg(), 110.0, 120.0);
    b.push(finger(bend + 8.0, 0.0, Phase::Ended));
    s.run(&b);
    assert!(s.clean().is_empty(), "{:?}", s.clean());
    assert!(s.frames.iter().filter_map(|f| f.pull).any(|p| p.progress >= 1.0 && !p.releasable && p.hold < 1.0));
    assert_eq!(s.last().g, e.rest_g());

    // holding 160 ms past commit satisfies the rhythm
    let mut s = Sim::for_edge(e);
    let t1 = setup(&mut s);
    let (mut b, bend) = pull(t1, e.sg(), 110.0, 120.0);
    for i in 1..=20 {
        b.push(finger(bend + i as f64 * TICK, 0.0, Phase::Changed));
    }
    b.push(finger(bend + 20.0 * TICK + 8.0, 0.0, Phase::Ended));
    s.run(&b);
    assert_eq!(s.clean(), vec![e.commit()]);
}
both_edges!(rapid_flicks_need_hold, open_rapid_flicks_need_hold, close_rapid_flicks_need_hold);

/// The momentum of a pull that began at the edge (here: lifted short of commit) keeps arriving at the same edge;
/// that is the user's own gesture, never a fast arrival.
fn own_momentum_at_the_edge_never_arrives(e: E) {
    let mut s = Sim::for_edge(e);
    let (mut evs, end) = pull(s.start(), e.sg(), 60.0, 100.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    let (tail, tend) = fling(end + 16.0, e.sg(), 40.0, 20);
    evs.extend(tail);
    s.feed(&evs);
    s.run_until(tend + 8.0);
    assert_eq!(s.m.guard.arrival_speed(), 0.0, "own momentum must not arrive");
    // a pull that began away from the edge and runs into it DOES arrive
    s.reset();
    s.run_for(TICK);
    if e == E::Close {
        s.m.open_by_key(s.t);
        s.run_for(1000.0);
        s.scroll_to(s.max_top() - 100.0);
        s.run_for(40.0);
    }
    let (tail, _) = fling(s.start(), e.sg(), 40.0, 20);
    s.feed(&tail);
    assert!(s.m.guard.arrival_speed() > 1500.0, "a real arrival should be recorded");
}
both_edges!(own_momentum_at_the_edge_never_arrives, open_own_momentum_never_arrives, close_own_momentum_never_arrives);

#[test]
fn own_momentum_never_arrives() {
    let mut s = Sim::new();
    let (mut evs, end) = pull(s.start(), 1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    // the opening gesture's own momentum tail, absorbed by the open drawer
    let (tail, tend) = fling(end + 16.0, 1.0, 40.0, 30);
    evs.extend(tail);
    s.feed(&evs);
    s.run_until(tend + 8.0);
    assert_eq!(s.clean(), vec![Event::Opened]);
    assert_eq!(s.m.guard.arrival_speed(), 0.0, "own momentum must not arrive");
    s.run_for(800.0);
    let (mut c, cend) = pull(s.t + 200.0, -1.0, 110.0, 300.0);
    c.push(finger(cend + 8.0, 0.0, Phase::Ended));
    s.run(&c);
    assert_eq!(s.clean(), vec![Event::Opened, Event::Closed]);
}

#[test]
fn open_edge_requires_editor_top() {
    let mut s = Sim::new();
    s.ctx.editor_at_top = false;
    let (mut evs, end) = pull(s.start(), 1.0, 200.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert!(s.consumed.iter().all(|c| !c), "events must reach the editor: {:?}", s.consumed);
    assert!(s.clean().is_empty());
    assert!(s.frames.iter().all(|f| f.g == 0.0 && f.pull.is_none()));
    // once the editor is at its top the same pull works
    s.ctx.editor_at_top = true;
    let (mut evs, end) = pull(s.start(), 1.0, 200.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Opened]);
    assert!(s.consumed.iter().rev().take(10).all(|c| *c));
}

#[test]
fn close_edge_when_list_fits() {
    let mut s = Sim::new();
    s.ctx.list_content_h = 52.0;
    s.ctx.list_view_h = 52.0;
    s.m.open_by_key(0.0);
    s.run_for(1000.0);
    assert!(s.m.is_open());
    let (mut evs, end) = pull(s.start(), -1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Opened, Event::Closed]);
    assert!(!s.m.is_open());
}

#[test]
fn phaseless_wheel_lifts_after_110ms_idle() {
    let mut s = Sim::new();
    let t0 = s.start();
    let evs: Vec<_> = (0..11).map(|i| wheel(t0 + i as f64 * 10.0, 10.0)).collect();
    let last = t0 + 100.0;
    s.feed(&evs);
    s.run_until(last + 90.0);
    assert!(s.clean().is_empty(), "lifted before 110 ms of idle");
    s.run_for(300.0);
    let (at, ev) = s.events.iter().find(|(_, e)| *e == Event::Opened).copied().expect("opened");
    assert_eq!(ev, Event::Opened);
    assert!(at - last > 110.0 && at - last <= 126.0, "lifted {} ms after the last event", at - last);

    // a 160 ms gap in the middle: two gestures (the first is lifted by the idle rule and springs back)
    let mut s = Sim::new();
    let t0 = s.start();
    let mut evs: Vec<_> = (0..5).map(|i| wheel(t0 + i as f64 * 10.0, 10.0)).collect();
    evs.extend((0..5).map(|i| wheel(t0 + 40.0 + 160.0 + i as f64 * 10.0, 10.0)));
    s.run(&evs);
    assert!(s.clean().is_empty());
    assert_eq!(s.m.gest_hist.len(), 1, "the second burst is a new gesture");
    assert!(s.frames.iter().filter_map(|f| f.pull).any(|p| p.springing), "first gesture should have been lifted");
}

#[test]
fn non_precise_wheel_lines_scale_to_px_and_open() {
    // AppKit reports a notch as ~3 lines (not px): three of them must open the drawer after the idle lift.
    let notch = |t: Ms, precise: bool| ScrollEv { t, dy: 3.0, phase: Phase::None, mom: Phase::None, precise, alt: false };
    let mut s = Sim::new();
    let t0 = s.start();
    s.feed(&[notch(t0, false), notch(t0 + 20.0, false), notch(t0 + 40.0, false)]);
    s.run_until(t0 + 40.0 + 90.0);
    assert!(s.clean().is_empty(), "not lifted before the idle gap");
    s.run_for(400.0);
    assert!(s.events.iter().any(|(_, e)| *e == Event::Opened), "3 lines x 3 events opened it");

    // The same numbers as pixels (a precise device) are a tiny nudge: no commit.
    let mut s = Sim::new();
    let t0 = s.start();
    s.feed(&[notch(t0, true), notch(t0 + 20.0, true), notch(t0 + 40.0, true)]);
    s.run_for(600.0);
    assert!(!s.events.iter().any(|(_, e)| *e == Event::Opened));

    // `wheel_line_px` is the conversion.
    let mut cfg = MotionConfig::default();
    cfg.guard.wheel_line_px = 1.0;
    let mut s = Sim::new();
    s.m.set_config(&cfg);
    let t0 = s.start();
    s.feed(&[notch(t0, false), notch(t0 + 20.0, false), notch(t0 + 40.0, false)]);
    s.run_for(600.0);
    assert!(!s.events.iter().any(|(_, e)| *e == Event::Opened), "1 px per line: no commit");
}

#[test]
fn absorb_after_open() {
    let mut s = Sim::new();
    let (mut evs, end) = pull(s.start(), 1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    let (tail, _) = fling(end + 16.0, 1.0, 60.0, 80);
    evs.extend(tail);
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Opened]);
    assert_eq!(s.last().list_top, s.max_top());
    assert!(s.frames.iter().all(|f| f.list_top == s.max_top()));
    // a new gesture scrolls the list again
    let (evs, _) = pull(s.start(), 1.0, 220.0, 160.0);
    s.run(&evs);
    assert!(s.last().list_top < s.max_top() - 100.0, "top {}", s.last().list_top);
    assert!(s.clean() == vec![Event::Opened]);
}

#[test]
fn reset_mid_gesture() {
    let mut s = Sim::new();
    // a fast arrival (locks the gate), then a pull in progress
    let (evs, end) = fling(s.start(), 1.0, 24.0, 15);
    s.feed(&evs);
    let (evs, _) = pull(end + 40.0, 1.0, 110.0, 300.0);
    s.feed(&evs);
    s.run_for(20.0);
    assert!(s.last().pull.is_some() && s.last().g > 0.0);
    s.reset();
    s.run_for(TICK);
    assert_eq!(s.last().g, 0.0);
    assert!(s.last().pull.is_none() && !s.last().busy);
    assert!(!s.m.is_open());
    assert_eq!(s.m.guard.arrival_speed(), 0.0);
    // no lock survives: a deliberate open right after commits
    let (mut evs, end) = pull(s.start(), 1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Opened]);

    // also mid close-pull
    let mut s = Sim::opened();
    let (evs, _) = pull(s.start(), -1.0, 110.0, 300.0);
    s.feed(&evs);
    s.reset();
    s.run_for(TICK);
    assert!(!s.m.is_open() && s.last().g == 0.0 && s.last().pull.is_none());
}

/// The bound itself is enforced in `Sim::step`, so every scenario in this file checks it; this one is a violent mix.
#[test]
fn frames_never_jump() {
    let mut s = Sim::new();
    let (mut evs, end) = pull(s.start(), 1.0, 400.0, 100.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    let (tail, tend) = fling(end + 16.0, 1.0, 120.0, 40);
    evs.extend(tail);
    s.run(&evs);
    let mut s2 = Sim::opened();
    let (mut evs, end2) = pull(s2.start(), -1.0, 130.0, 100.0);
    evs.push(finger(end2 + 8.0, 0.0, Phase::Ended));
    s2.run(&evs);
    let _ = (tend, end);
    assert_eq!(s.clean(), vec![Event::Opened]);
    assert_eq!(s2.clean(), vec![Event::Closed]);
}

#[test]
fn page_wanted_near_oldest_edge() {
    let mut s = Sim::opened();
    s.ctx.has_more = true;
    s.run_for(100.0);
    let pages = |s: &Sim| s.clean().iter().filter(|e| **e == Event::PageWanted).count();
    assert_eq!(pages(&s), 0, "newest end of a long list is far from the oldest edge");
    s.scroll_to(700.0);
    s.run_for(200.0);
    assert_eq!(pages(&s), 1);
    s.run_for(200.0);
    assert_eq!(pages(&s), 1, "once per change in content height");
    // the page lands: the caller anchors, the next request waits for the next change
    s.ctx.list_content_h += 1300.0;
    s.scroll_to(s.last().list_top + 1300.0);
    s.run_for(100.0);
    assert_eq!(pages(&s), 1);
    s.scroll_to(300.0);
    s.run_for(100.0);
    assert_eq!(pages(&s), 2);
    // nothing more to load
    s.ctx.has_more = false;
    s.ctx.list_content_h += 100.0;
    s.run_for(100.0);
    assert_eq!(pages(&s), 2);
}

#[test]
fn set_config_applies_to_the_next_gesture() {
    let mut s = Sim::new();
    let mut cfg = MotionConfig::default();
    cfg.edge.commit_px = 50.0;
    s.m.set_config(&cfg);
    let (mut evs, end) = pull(s.start(), 1.0, 60.0, 200.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Opened]);
}

#[test]
fn alt_scrubs_the_list_but_never_the_edge_pull() {
    let mut s = Sim::opened();
    let top0 = s.last().list_top;
    let alt = |t, dy, phase| ScrollEv { alt: true, ..finger(t, dy, phase) };
    let t0 = s.start();
    let mut evs = vec![alt(t0, 2.0, Phase::Began)];
    evs.extend((1..=20).map(|i| alt(t0 + i as f64 * TICK, 5.0, Phase::Changed)));
    evs.push(alt(t0 + 21.0 * TICK, 0.0, Phase::Ended));
    s.run(&evs);
    let moved = top0 - s.last().list_top;
    assert!((moved - 8.0 * (2.0 + 100.0)).abs() < 1.0, "moved {moved}");
    // an edge pull with alt held travels as if it were not
    let mut s = Sim::new();
    let t0 = s.start();
    let mut evs = vec![alt(t0, 2.0, Phase::Began)];
    evs.extend((1..=20).map(|i| alt(t0 + i as f64 * TICK, 3.0, Phase::Changed)));
    s.feed(&evs);
    let p = s.last().pull.expect("pull");
    let mut plain = Sim::new();
    let evs: Vec<_> = evs.iter().map(|e| ScrollEv { alt: false, ..*e }).collect();
    plain.feed(&evs);
    assert_eq!(p.progress, plain.last().pull.unwrap().progress);
}

#[test]
fn list_top_band_stretches_and_springs_back() {
    let mut s = Sim::opened();
    s.scroll_to(0.0);
    s.run_for(40.0);
    let t0 = s.start();
    let mut evs = vec![finger(t0, 2.0, Phase::Began)];
    evs.extend((1..=30).map(|i| finger(t0 + i as f64 * TICK, 10.0, Phase::Changed)));
    s.feed(&evs);
    s.run_for(60.0);
    let st = s.last().top_stretch;
    assert!(st > 20.0 && st < 70.0, "stretch {st}");
    assert_eq!(s.last().list_top, 0.0);
    s.run(&[finger(s.t + 8.0, 0.0, Phase::Ended)]);
    s.run_for(400.0);
    assert_eq!(s.last().top_stretch, 0.0);
    assert!(s.clean().is_empty());
    // momentum into the top bounces a little
    s.scroll_to(0.0);
    let (evs, _) = fling(s.start(), 1.0, 40.0, 30);
    s.feed(&evs);
    let peak = s.frames.iter().map(|f| f.top_stretch).fold(0.0, f64::max);
    assert!(peak > 5.0, "peak {peak}");
    s.run_for(800.0);
    assert_eq!(s.last().top_stretch, 0.0);
}

#[test]
fn no_start_of_notes_band_while_older_pages_exist() {
    // Scrubbing to the oldest loaded row with more pages to come: stop at 0 and ask for a page; no stretch.
    let mut s = Sim::opened();
    s.ctx.has_more = true;
    s.scroll_to(0.0);
    s.run_for(40.0);
    let t0 = s.start();
    let mut evs = vec![finger(t0, 2.0, Phase::Began)];
    evs.extend((1..=30).map(|i| finger(t0 + i as f64 * TICK, 10.0, Phase::Changed)));
    s.feed(&evs);
    s.run_for(60.0);
    assert!(s.frames.iter().all(|f| f.top_stretch == 0.0), "no band while has_more");
    assert_eq!(s.last().list_top, 0.0);
    assert!(s.events.iter().any(|(_, e)| *e == Event::PageWanted), "the page is requested instead");
    // Momentum into the same end does not bounce either.
    let (evs, _) = fling(s.start(), 1.0, 40.0, 30);
    s.feed(&evs);
    assert!(s.frames.iter().all(|f| f.top_stretch == 0.0));
    // Once there is nothing older, the band is back.
    s.ctx.has_more = false;
    s.run_for(40.0);
    let t0 = s.start();
    let mut evs = vec![finger(t0, 2.0, Phase::Began)];
    evs.extend((1..=30).map(|i| finger(t0 + i as f64 * TICK, 10.0, Phase::Changed)));
    s.feed(&evs);
    assert!(s.last().top_stretch > 20.0, "stretch {}", s.last().top_stretch);
}

#[test]
fn short_list_drawer_follows_the_pull_like_a_full_one() {
    // The drawer's px height is the rubber-banded stretch; g is that over the height actually shown.
    let at = |content: f64, view: f64| {
        let mut s = Sim::new();
        s.ctx.list_content_h = content;
        s.ctx.list_view_h = view;
        let (evs, _) = pull(s.start(), 1.0, 100.0, 200.0);
        s.feed(&evs);
        let f = s.last();
        assert!(f.pull.is_some());
        (f.g, f.g * view)
    };
    let (g_full, px_full) = at(5000.0, 420.0);
    let (g_one, px_one) = at(50.0, 50.0);
    assert!((px_one - px_full.min(50.0)).abs() < 1e-6, "same drawer px, up to the list's own height: {px_one} vs {px_full}");
    assert!(g_one > 0.9 * 1.0f64.min(px_full / 50.0), "one-note list: g {g_one}");
    assert!(g_one > 4.0 * g_full, "the short list is nearly open where the old mapping gave {g_full}");
    // Full list is unchanged: g = stretch / 420.
    assert!((g_full - px_full / 420.0).abs() < 1e-9);
    // Commit on a short list opens from a visibly open drawer, not ~4 px.
    let mut s = Sim::new();
    s.ctx.list_content_h = 50.0;
    s.ctx.list_view_h = 50.0;
    let (mut evs, end) = pull(s.start(), 1.0, 160.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.feed(&evs);
    assert!(s.events.iter().any(|(_, e)| *e == Event::Opened));
    let at_commit = s.frames.iter().rev().find(|f| f.pull.is_some()).unwrap().g;
    assert!(at_commit * 50.0 > 25.0, "drawer at commit: {} px", at_commit * 50.0);
}

#[test]
fn tick_clamps_a_huge_dt() {
    let mut m = ScrollMachine::new(&MotionConfig::default());
    let c = ctx();
    m.open_by_key(0.0);
    m.tick(8.0, &c);
    // after a long hide the first dt is huge: the settle must not be skipped past its end in one step
    let f = m.tick(5000.0, &c);
    assert!(f.g > 0.0 && f.g < 0.99, "g {}", f.g);
}

// ---- the clean first frame, the gate hold and reversals

const F120: Ms = 1000.0 / 120.0;

/// Today's settle: the defaults with damping 29, the old rest rule, no landing floor, the old 50 ms first step, no
/// gate hold, and a reversal that stops dead.
fn today() -> MotionConfig {
    let mut c = MotionConfig::default();
    let s = &mut c.settle;
    (s.damping, s.rest_px, s.land_px_s) = (29.0, 0.0, 0.0);
    (s.idle_tick_frames, s.gate_hold_ms, s.reverse_keep) = (3.0, 0.0, 0.0);
    c
}

fn gated(shut: bool) -> Ctx {
    Ctx { gate_shut: shut, ..ctx() }
}

/// A machine whose clock has ticked once, at 0 (the panel's has, by the time a key lands mid-session).
fn primed(cfg: &MotionConfig) -> ScrollMachine {
    let mut m = ScrollMachine::new(cfg);
    m.tick(0.0, &ctx());
    m
}

/// The defaults with one settle value changed.
fn with(f: impl FnOnce(&mut SettleCfg)) -> MotionConfig {
    let mut c = MotionConfig::default();
    f(&mut c.settle);
    c
}

/// Opens by key at 0 and ticks every 8 ms until at rest. Returns the time of the last tick.
fn open_and_rest(m: &mut ScrollMachine) -> Ms {
    m.open_by_key(0.0);
    let mut t = 0.0;
    loop {
        t += TICK;
        let f = m.tick(t, &ctx());
        if !f.busy {
            assert_eq!(f.g, 1.0);
            return t;
        }
        assert!(t < 1500.0, "never at rest: g {}", f.g);
    }
}

/// The lab's run on a 420 px list: the clock ticks once at 0; `open_by_key(1003)`, then `tick(1003)` (the key's own
/// tick, as `HistoryCtl::open` does); then ticks at `1000 + n * F120` for n ≥ 1; `gate_shut = t < 1013.0`. Drawn
/// height = 0 while gated, else g * 420.
/// Returns (first non-zero drawn step px, ms from the key to the first frame whose g is exactly 1.0, last non-zero drawn
/// step px).
fn lab_open(cfg: &MotionConfig) -> (f64, f64, f64) {
    const KEY: Ms = 1003.0;
    let mut m = primed(cfg);
    m.open_by_key(KEY);
    let (mut t, mut n, mut drawn, mut steps) = (KEY, 0, 0.0, vec![]);
    loop {
        let shut = t < 1013.0;
        let g = m.tick(t, &gated(shut)).g;
        let h = if shut { 0.0 } else { g * 420.0 };
        if h != drawn {
            steps.push(h - drawn);
            drawn = h;
        }
        if g == 1.0 {
            return (steps[0], t - KEY, *steps.last().unwrap());
        }
        n += 1;
        t = 1000.0 + n as f64 * F120;
        assert!(t < 3000.0, "never open: g {g}");
    }
}

#[test]
fn the_lab_run_today_and_approved() {
    let (first, settle, last) = lab_open(&today());
    assert!((95.0..=110.0).contains(&first), "today's first step {first} px (lab 102.9)");
    assert!((455.0..=475.0).contains(&settle), "today's settle {settle} ms (lab 463.7)");
    assert!(last >= 1.5, "today's last step {last} px (lab 1.86)");
    let (first, settle, last) = lab_open(&MotionConfig::default());
    assert!(first <= 5.0, "approved first step {first} px (lab 3.57)");
    assert!((335.0..=355.0).contains(&settle), "approved settle {settle} ms (lab 347.0)");
    assert!(last <= 1.0, "approved last step {last} px (lab 0.44)");
}

#[test]
fn a_key_after_idle_steps_one_nominal_frame() {
    // At rest open, nothing until 4000, then a close: the key's own tick is the first after idle.
    let close_after_idle = |cfg: &MotionConfig| {
        let mut m = primed(cfg);
        open_and_rest(&mut m);
        m.close_by_key(4000.0);
        m.tick(4000.0, &ctx()).g
    };
    let g = close_after_idle(&MotionConfig::default());
    assert!((0.965..=0.978).contains(&g), "one 60 Hz frame: g {g} (lab 0.9713)");
    let g = close_after_idle(&today());
    assert!((0.820..=0.835).contains(&g), "the old 50 ms jump: g {g} (lab 0.8278)");
    assert_eq!(close_after_idle(&with(|s| s.idle_tick_frames = 0.0)), 1.0, "0 frames: the key's tick does not move");
}

#[test]
fn an_opening_settle_waits_for_the_gate() {
    let mut m = primed(&MotionConfig::default());
    m.open_by_key(1000.0);
    for i in 0..=5 {
        let t = 1000.0 + i as f64 * TICK;
        let f = m.tick(t, &gated(true));
        assert!(f.g == 0.0 && f.busy, "held at {t}: g {} busy {}", f.g, f.busy);
    }
    let g = m.tick(1048.0, &gated(false)).g;
    assert!(g > 0.0 && g < 0.02, "one frame of progress, not 48 ms of it: g {g}");
}

#[test]
fn the_hold_ends_at_its_cap() {
    let mut m = primed(&MotionConfig::default());
    m.open_by_key(1000.0);
    let mut t = 1000.0;
    let mut gs = vec![];
    loop {
        let f = m.tick(t, &gated(true));
        gs.push((t, f.g));
        if !f.busy {
            assert_eq!(f.g, 1.0, "Done open though the gate never rose");
            break;
        }
        t += TICK;
        assert!(t <= 2000.0, "still settling after 1 s: g {}", f.g);
    }
    let g_at = |at: Ms| gs.iter().find(|(t, _)| *t == at).unwrap().1;
    assert_eq!(g_at(1096.0), 0.0, "held for the first 100 ms");
    assert!(g_at(1120.0) > 0.0, "moving by 1120");

    let mut m = primed(&with(|s| s.gate_hold_ms = 0.0));
    m.open_by_key(1000.0);
    let g = m.tick(1000.0, &gated(true)).g;
    assert!(g > 0.0, "gate_hold_ms = 0: no wait, g {g}");
}

/// P10: every settle gets its own hold, a pull's commit too (not the stale one of an earlier held key open).
#[test]
fn a_pull_open_waits_for_the_gate_too() {
    let mut s = Sim::new();
    s.ctx = gated(true);
    s.m.open_by_key(s.t);
    s.run_for(1000.0);
    assert!(s.m.is_open() && s.last().g == 1.0, "the held key open ran out its hold and opened");
    s.ctx = gated(false);
    let (mut evs, end) = pull(s.start(), -1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert!(!s.m.is_open() && s.last().g == 0.0, "closed by a pull");
    let (evs, end) = pull(s.start(), 1.0, 110.0, 300.0);
    s.feed(&evs);
    s.run_until(end + 8.0);
    s.ctx = gated(true);
    s.feed(&[finger(end + 8.0, 0.0, Phase::Ended)]);
    assert_eq!(s.clean().last(), Some(&Event::Opened));
    let at_lift = s.m.drawer.g;
    s.run_for(88.0);
    assert_eq!(s.last().g, at_lift, "held where the finger left it");
    s.run_for(1000.0);
    assert_eq!(s.last().g, 1.0, "then open");
}

/// Only the first tick after idle is held to `idle_tick_ms`: a late frame mid-flight steps its real gap.
#[test]
fn a_late_frame_mid_flight_steps_the_real_gap() {
    let open_to = |ticks: &[Ms]| {
        let mut m = primed(&MotionConfig::default());
        m.open_by_key(1000.0);
        ticks.iter().map(|&t| m.tick(t, &ctx()).g).last().unwrap()
    };
    let every_frame = open_to(&[1000.0, 1008.0, 1016.0, 1024.0, 1032.0, 1040.0, 1048.0, 1056.0, 1064.0, 1072.0, 1080.0]);
    let late = open_to(&[1000.0, 1008.0, 1016.0, 1024.0, 1032.0, 1040.0, 1080.0]);
    assert!((late - every_frame).abs() < 1e-3, "40 ms late: {late} vs {every_frame}");
}

/// The tick that releases a gate hold is the first advance after a wait: it steps at most `idle_tick_ms`, however late
/// the frame after the window resized.
#[test]
fn a_late_frame_after_a_gate_hold_steps_like_one_after_idle() {
    let first_step = |gap: Ms| {
        let mut m = primed(&MotionConfig::default());
        m.open_by_key(1000.0);
        for t in [1000.0, 1008.0, 1016.0] {
            assert_eq!(m.tick(t, &gated(true)).g, 0.0, "held at {t}");
        }
        m.tick(1016.0 + gap, &gated(false)).g
    };
    let (on_time, late, later) = (first_step(25.0), first_step(33.0), first_step(50.0));
    assert!(on_time > 0.0, "it advances: {on_time}");
    assert!((late - on_time).abs() < 1e-9 && (later - on_time).abs() < 1e-9, "{on_time} / {late} / {later}");
}

#[test]
fn a_closing_settle_never_waits() {
    let mut m = primed(&MotionConfig::default());
    let t = open_and_rest(&mut m);
    m.close_by_key(t);
    let g = m.tick(t + TICK, &gated(true)).g;
    assert!(g < 1.0, "a close moves at once: g {g}");
}

#[test]
fn a_reversal_keeps_its_velocity() {
    // Opens by key at 1000, closes by key at 1104 mid-flight. Returns (g at the close, every g after it, the last frame).
    let reverse = |cfg: &MotionConfig| {
        let mut m = primed(cfg);
        let c = gated(false);
        m.open_by_key(1000.0);
        let mut t = 1000.0;
        let mut g0 = m.tick(t, &c).g;
        while t < 1104.0 {
            t += TICK;
            g0 = m.tick(t, &c).g;
        }
        m.close_by_key(1104.0);
        let mut gs = vec![];
        loop {
            t += TICK;
            let f = m.tick(t, &c);
            gs.push(f.g);
            if !f.busy {
                return (g0, gs, f);
            }
            assert!(t < 3000.0, "never shut: g {}", f.g);
        }
    };
    let (g0, gs, end) = reverse(&MotionConfig::default());
    assert!(g0 > 0.1 && g0 < 0.9, "mid-flight: g0 {g0}");
    assert!(gs[0] > g0, "it keeps rising for a moment: {g0} -> {}", gs[0]);
    let peak = gs.iter().copied().fold(f64::MIN, f64::max);
    assert!((g0 + 0.03..=g0 + 0.08).contains(&peak), "peak {peak} from {g0} (lab +0.054)");
    assert_eq!((end.g, end.busy), (0.0, false), "Done shut");

    let (g0, gs, end) = reverse(&with(|s| s.reverse_keep = 0.0));
    assert!(gs.iter().all(|&g| g <= g0), "reverse_keep = 0 stops dead: {g0} then {gs:?}");
    assert_eq!((end.g, end.busy), (0.0, false));
}

#[test]
fn key_v0_starts_a_key_move_but_never_adds_to_a_reversal() {
    let cfg = with(|s| (s.key_v0, s.idle_tick_frames) = (5.4, 0.0));
    let mut m = primed(&cfg);
    let c = ctx();
    m.open_by_key(1000.0);
    m.tick(1000.0, &c);
    let mut t = 1000.0 + F120;
    let px = m.tick(t, &c).g * 420.0;
    assert!((18.0..=22.0).contains(&px), "a head start: {px} px in the first frame (lab 20.2)");
    for _ in 0..6 {
        t += F120;
        m.tick(t, &c);
    }
    assert!(m.drawer.settling() == Some(1.0) && m.drawer.gv > 0.0, "mid-flight");
    let before = m.drawer.gv;
    m.close_by_key(t);
    assert_eq!(m.drawer.gv, before, "a reversal keeps its own speed, nothing added");

    // From rest the head start is toward the target: down for a close.
    let mut m = primed(&cfg);
    open_and_rest(&mut m);
    m.close_by_key(2000.0);
    assert_eq!(m.drawer.gv, -5.4);
}

/// Review Focus 2: Esc and ⌥↑ again and again mid-flight while the window is still growing.
#[test]
fn rapid_reversals_stay_in_range_and_settle() {
    for (start_open, opens_gated) in [(false, true), (false, false), (true, true), (true, false)] {
        let case = format!("start open {start_open}, opens gated {opens_gated}");
        let mut m = primed(&MotionConfig::default());
        let mut t = if start_open { open_and_rest(&mut m) } else { 0.0 };
        let mut open = start_open;
        let mut c = ctx();
        let check = |f: &Frame, t: Ms| assert!(f.g.is_finite() && (0.0..=1.0).contains(&f.g), "{case}: g {} at {t}", f.g);
        // 12 keys 40 ms apart, alternating; the gate flips with each key (shut for every open, or for every close).
        for _ in 0..12 {
            t += 40.0;
            open = !open;
            c = gated(open == opens_gated);
            if open {
                m.open_by_key(t);
            } else {
                m.close_by_key(t);
            }
            for i in 0..5 {
                check(&m.tick(t + i as f64 * TICK, &c), t);
            }
        }
        let (last_key, target) = (t, if open { 1.0 } else { 0.0 });
        loop {
            t += TICK;
            let f = m.tick(t, &c);
            check(&f, t);
            if !f.busy {
                assert_eq!(f.g, target, "{case}: Done at the last key's target");
                break;
            }
            assert!(t - last_key <= 1000.0, "{case}: still settling 1 s after the last key: g {}", f.g);
        }
    }
}

// ---- properties: nothing but a real lift ever commits

fn stream(first: Phase, gaps: &[(u8, i16)]) -> Vec<ScrollEv> {
    let mut t = 100.0;
    let mut v = vec![];
    for (i, (gap, dy)) in gaps.iter().enumerate() {
        t += 1.0 + *gap as f64;
        let phase = if i == 0 { first } else { Phase::Changed };
        v.push(finger(t, *dy as f64, phase));
    }
    v
}

fn no_commit(e: E, evs: Vec<ScrollEv>, rest: Ms) -> Result<(), TestCaseError> {
    let mut s = Sim::for_edge(e);
    s.check_jumps = false;
    let base = s.t;
    let evs: Vec<_> = evs
        .into_iter()
        .map(|mut x| {
            x.t += base;
            x
        })
        .collect();
    s.feed(&evs);
    s.run_for(rest);
    let c = s.clean();
    prop_assert!(c.is_empty(), "committed {:?}", c);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn prop_resting_never_commits(open in any::<bool>(), gaps in prop::collection::vec((0u8..40, -250i16..250), 1..80)) {
        let e = if open { E::Open } else { E::Close };
        no_commit(e, stream(Phase::Began, &gaps), 6000.0)?;
    }

    #[test]
    fn prop_momentum_never_commits(open in any::<bool>(), gaps in prop::collection::vec((0u8..40, -250i16..250), 1..80)) {
        let e = if open { E::Open } else { E::Close };
        let evs = stream(Phase::None, &gaps).into_iter().map(|x| mom(x.t, x.dy)).collect();
        no_commit(e, evs, 3000.0)?;
    }

    #[test]
    fn prop_cancelled_never_commits(open in any::<bool>(), gaps in prop::collection::vec((0u8..40, -250i16..250), 1..80)) {
        let e = if open { E::Open } else { E::Close };
        let mut evs = stream(Phase::Began, &gaps);
        let t = evs.last().unwrap().t + 8.0;
        evs.push(finger(t, 0.0, Phase::Cancelled));
        no_commit(e, evs, 1500.0)?;
    }
}

#[test]
fn close_commit_momentum_never_leaks_into_the_editor() {
    let mut s = Sim::opened();
    let (mut evs, end) = pull(s.start(), -1.0, 110.0, 300.0);
    evs.push(finger(end + 8.0, 0.0, Phase::Ended));
    s.run(&evs);
    assert_eq!(s.clean(), vec![Event::Closed]);
    // the editor has overflowed and is scrolled down: the tail of the closing gesture is still ours
    s.ctx.editor_at_top = false;
    s.consumed.clear();
    let before = (s.last().g, s.last().list_top, s.m.is_open());
    let (tail, _) = fling(s.start(), -1.0, 40.0, 20);
    s.feed(&tail);
    s.run_for(300.0);
    assert!(s.consumed.iter().all(|c| *c), "tail leaked: {:?}", s.consumed);
    assert_eq!((s.last().g, s.last().list_top, s.m.is_open()), before);
    assert!(s.last().pull.is_none() && s.clean() == vec![Event::Closed]);
    // the next gesture is the editor's again
    s.consumed.clear();
    let (g, _) = pull(s.start(), -1.0, 50.0, 80.0);
    s.feed(&g);
    assert!(s.consumed.iter().all(|c| !*c), "{:?}", s.consumed);
}

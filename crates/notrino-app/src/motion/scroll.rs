//! ScrollMachine: scroll input -> drawer, edge pulls and list scroll. A port of the spike's decision logic
//! (`on_scroll`, `edge_input`, `edge_finger_up`, `tick`, `at_edge`, `rapid_for`, `apply_list`), clock-injected and free of UI.
//!
//! Coordinates: `dy > 0` scrolls toward OLDER rows (the finger drags content down; at the compose editor that is "up").
//! `list_top` grows toward the newest row; the newest row is at `max_top = (content_h - view_h).max(0)`.
//!
//! * Open edge: compose at rest (`!open`, drawer shut, editor at its top). The finger pulling toward older rows, `dy > 0`.
//! * Close edge: the open drawer with the list at its newest row. The finger pulling toward newer rows, `dy < 0`.
//!
//! Both edges run one rule ([`EdgePull`]): detent, gain, rubber band, commit only on a real lift past the commit
//! distance. [`EdgeGuard`] decides at gesture start whether a pull may commit at all; the rhythm rule asks for a short hold
//! when the previous same-direction gesture was recent.
use super::config::MotionConfig;
use super::drawer::{Drawer, Overflow, Settle};
use super::edge::{Dir, EdgeGuard, EdgePull};
use super::prim::Band;
use super::Ms;

/// Scroll phase as macOS reports it (`NSEventPhase`); `None` for phase-less devices (mouse wheels).
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    None,
    MayBegin,
    Began,
    Changed,
    Ended,
    Cancelled,
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct ScrollEv {
    pub t: Ms,
    /// Pixels when `precise`; otherwise wheel lines (the machine scales them by `guard.wheel_line_px`).
    pub dy: f64,
    /// The finger phase.
    pub phase: Phase,
    /// The momentum phase; anything but `None` makes this a momentum event.
    pub mom: Phase,
    /// `dy` is in pixels (trackpads, Slint's wheel); false = lines (an AppKit mouse wheel).
    pub precise: bool,
    /// Option held: scrub the list fast (never affects edge pulls).
    pub alt: bool,
}

/// What the caller knows and the machine does not. Pass the current one with every call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx {
    pub editor_at_top: bool,
    pub list_content_h: f64,
    /// Shown list height when the drawer is fully open.
    pub list_view_h: f64,
    pub has_more: bool,
    /// The window has no room for the drawer yet: an opening settle waits (at most `gate_hold_ms`).
    pub gate_shut: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    /// The drawer was committed open (pull lifted past commit, or by key). It is still settling.
    Opened,
    /// The drawer was committed shut. It is still settling; it is fully closed when `g == 0` and `!is_open()`.
    Closed,
    /// `Pull::releasable` flipped while the pull was live (a haptic edge).
    ArmedChanged(bool),
    /// The list is near its oldest loaded row and there is more: load a page and anchor with `scroll_to`.
    PageWanted,
}

/// A live edge pull, for the indicator.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pull {
    pub dir: Dir,
    /// Effective pull / commit distance, at most 1.2. Frozen at its release value while `springing`.
    pub progress: f64,
    /// The guard let this pull begin at rest at the edge: it may commit.
    pub armed: bool,
    /// A lift now would commit: armed, past the commit distance and the rhythm hold (if any) satisfied.
    pub releasable: bool,
    /// Rhythm-hold progress 0..1; 1.0 when no hold is needed.
    pub hold: f64,
    pub springing: bool,
}

#[derive(Clone, Debug)]
pub struct Frame {
    /// Drawer openness 0..1: the shown list height is `g * list_view_h`.
    pub g: f64,
    /// List scroll offset, px; 0 = oldest edge.
    pub list_top: f64,
    /// Rubber-band stretch at the oldest edge, px.
    pub top_stretch: f64,
    pub pull: Option<Pull>,
    /// Keep ticking.
    pub busy: bool,
    /// The last guard or outcome reason, for the tune HUD only.
    pub reason: &'static str,
}

/// A phased gesture that goes this long without any event lost its `Ended`: cancel it.
const LOST_END_MS: Ms = 5000.0;
/// Longest tick step while moving: after a long hide the first dt is huge. (The first tick after an idle one steps at
/// most `SettleCfg::idle_tick_ms`.)
const MAX_DT_MS: Ms = 50.0;
/// Speed estimate: exponential average, `dt` clamped to this range (seconds).
const EMA_KEEP: f64 = 0.6;
const DT_MIN_S: f64 = 0.004;
const DT_MAX_S: f64 = 0.1;
/// "At the newest row" is within this many px of `max_top`.
const EDGE_EPS_PX: f64 = 0.5;
/// The drawer counts as fully open from this `g`, and as shut up to this `g`.
const OPEN_G: f64 = 0.99;
const SHUT_G: f64 = 0.001;
/// Past-gestures remembered for the rhythm rule.
const GEST_HIST: usize = 8;
/// Floor for the shown list height when mapping a pull to `g` (never divide by ~0).
const MIN_SHOWN_PX: f64 = 1.0;
/// Ask for another page when the list top is nearer the oldest end than this.
const PAGE_NEAR_PX: f64 = 800.0;

pub struct ScrollMachine {
    cfg: MotionConfig,
    ctx: Ctx,
    events: Vec<Event>,
    guard: EdgeGuard,
    edge: EdgePull,
    drawer: Drawer,
    /// List-top rubber band (the oldest edge).
    band: Band,
    /// Committed open (flips at the decision, not when the settle ends).
    open: bool,
    /// An open pull is in progress: the list is peeking out of the compose card.
    peek: bool,
    /// Keep the list at its newest row (set while closed, peeking and after opening; cleared by any list scroll).
    pin_newest: bool,
    top: f64,
    last_tick: Option<Ms>,
    /// The last tick ended busy and moved (not a gate hold): the next steps the real gap up to `MAX_DT_MS` (after an idle one, up to `idle_tick_ms`).
    was_busy: bool,
    /// The first tick an opening settle waited for the window's room; cleared whenever a settle starts.
    hold_from: Option<Ms>,
    // gesture state
    last_ev: Ms,
    fingered: bool,
    phase_gesture: bool,
    speed: f64,
    /// Armed = the guard let this gesture begin at rest at an edge.
    armed: bool,
    gate_blocked: bool,
    gesture_edge: Option<Dir>,
    arrival_marked: bool,
    was_bottom: bool,
    gest_hist: Vec<(Ms, i8)>,
    cur_sign: i8,
    gs_t0: Ms,
    commit_since: Option<Ms>,
    rescue_since: Option<Ms>,
    post_open: Option<Overflow>,
    /// Momentum after a committed close is swallowed (it must not leak into the editor) until the next gesture begins.
    post_close: bool,
    // outputs
    prev_releasable: bool,
    page_asked_for: Option<f64>,
    reason: &'static str,
}

impl ScrollMachine {
    pub fn new(cfg: &MotionConfig) -> Self {
        let mut edge = EdgePull::new();
        edge.set_band_params(cfg.edge.band_params());
        ScrollMachine {
            cfg: cfg.clone(),
            ctx: Ctx::default(),
            events: vec![],
            guard: EdgeGuard::new(),
            edge,
            drawer: Drawer::new(cfg.settle.rules(), cfg.settle.landing()),
            band: Band::new(cfg.edge.band_params()),
            open: false,
            peek: false,
            pin_newest: true,
            top: 0.0,
            last_tick: None,
            was_busy: false,
            hold_from: None,
            last_ev: f64::NEG_INFINITY,
            fingered: false,
            phase_gesture: false,
            speed: 0.0,
            armed: false,
            gate_blocked: false,
            gesture_edge: None,
            arrival_marked: false,
            was_bottom: false,
            gest_hist: vec![],
            cur_sign: 0,
            gs_t0: 0.0,
            commit_since: None,
            rescue_since: None,
            post_open: None,
            post_close: false,
            prev_releasable: false,
            page_asked_for: None,
            reason: "",
        }
    }

    /// New params apply from now on; a gesture in flight keeps its state.
    pub fn set_config(&mut self, cfg: &MotionConfig) {
        self.cfg = cfg.clone();
        self.drawer.set_rules(cfg.settle.rules());
        self.drawer.set_landing(cfg.settle.landing());
        self.edge.set_band_params(cfg.edge.band_params());
        self.band.params = cfg.edge.band_params();
    }

    /// The panel was hidden: closed, no pull, no lock, nothing pending.
    pub fn reset(&mut self) {
        let cfg = self.cfg.clone();
        *self = ScrollMachine::new(&cfg);
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Committed open: flips at the decision (a pull's lift, or a key), before the settle ends.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Keyboard selection scroll-into-view: sets the list top at once. Clamped on the next `tick`, against the then-current
    /// content height, so a caller may anchor a freshly loaded page as `scroll_to(frame.list_top + added_px)`.
    pub fn scroll_to(&mut self, top: f64) {
        self.top = top.max(0.0);
        self.pin_newest = false;
    }

    /// Open from the keyboard (⌥↑): the same settle as a committed pull. Reduced Motion is the caller's business.
    pub fn open_by_key(&mut self, now: Ms) {
        if self.open {
            return;
        }
        self.edge.clear();
        self.band.clear();
        self.peek = false;
        self.open = true;
        self.pin_newest = true;
        self.post_open = None;
        self.arrive_by_key(now);
        self.key_settle(1.0);
        self.events.push(Event::Opened);
    }

    /// Close from the keyboard (Esc, or ↓ past the newest row).
    pub fn close_by_key(&mut self, now: Ms) {
        if !self.open {
            return;
        }
        self.edge.clear();
        self.band.clear();
        self.open = false;
        self.post_open = None;
        self.arrive_by_key(now);
        self.key_settle(0.0);
        self.events.push(Event::Closed);
    }

    /// Reduced Motion: finish a committed settle at once. The next `tick` reports `g` at its committed end.
    pub fn snap_settle(&mut self) {
        if let Some(target) = self.drawer.settling() {
            self.drawer.cancel();
            self.drawer.g = target;
            if target == 0.0 {
                self.pin_newest = true; // shut: the next opening starts at the newest row
            }
        }
    }

    /// A key or button move toward `target`. A running settle turns around keeping `reverse_keep` of its speed; from
    /// anything else (rest, or a pull the key took over) the move starts at `key_v0` toward the target.
    fn key_settle(&mut self, target: f64) {
        let s = &self.cfg.settle;
        if self.drawer.settling().is_some() {
            self.drawer.gv *= s.reverse_keep();
        } else {
            let toward = target - self.drawer.g;
            let v0 = if toward == 0.0 { 0.0 } else { toward.signum() * s.key_v0() };
            self.drawer.cancel();
            self.drawer.gv = v0;
        }
        self.settle_to(target);
    }

    /// Every settle starts here: a new settle gets its own gate hold.
    fn settle_to(&mut self, target: f64) {
        self.hold_from = None;
        self.drawer.force_settle(target);
    }

    /// A key-driven arrival must not lock the next pull (unlike a scroll arrival).
    fn arrive_by_key(&mut self, now: Ms) {
        self.guard.input(now, false);
        self.guard.reset_arrival();
        self.arrival_marked = false;
    }

    fn max_top(&self) -> f64 {
        (self.ctx.list_content_h - self.ctx.list_view_h).max(0.0)
    }

    fn at_newest(&self) -> bool {
        self.top >= self.max_top() - EDGE_EPS_PX
    }

    /// The list is on screen as a committed state: open, or settling shut.
    fn list_shown(&self) -> bool {
        self.open || self.drawer.settling() == Some(0.0)
    }

    /// The drawer's full travel, px: the height actually shown when open (`list_view_h`), or `view_px`, the full-list
    /// reference, before the list has a height.
    fn span_px(&self) -> f64 {
        if self.ctx.list_view_h > 0.0 { self.ctx.list_view_h } else { self.cfg.edge.view_px }
    }

    /// The drawer openness an edge pull implies: the stretch is px of drawer, so `g` is that over `span_px` (a short
    /// list's drawer follows the finger as far as a full one).
    fn edge_g(&self) -> f64 {
        let pk = (self.edge.stretch() / self.span_px().max(MIN_SHOWN_PX)).clamp(0.0, 1.0);
        match self.edge.dir {
            Dir::Open => pk,
            Dir::Close => 1.0 - pk,
        }
    }

    /// Which edge a gesture starting now would pull on (None = list interior, settling, or editor not at its top).
    fn at_edge(&self) -> Option<Dir> {
        if self.drawer.settling().is_some() {
            return None;
        }
        if self.edge.springing() {
            return Some(self.edge.dir); // re-grab at the same edge (e.g. right after a momentum bounce)
        }
        if self.edge.active() {
            return None;
        }
        if !self.open && self.drawer.g <= SHUT_G && self.ctx.editor_at_top {
            Some(Dir::Open)
        } else if self.open && self.drawer.g >= OPEN_G && self.at_newest() {
            Some(Dir::Close)
        } else {
            None
        }
    }

    /// Rhythm: a previous gesture in the same finger direction started less than `cadence_ms` before this one.
    fn rapid_for(&self, dir: Dir) -> Option<Ms> {
        let cad = self.cfg.guard.cadence_ms;
        if cad <= 0.0 {
            return None;
        }
        let want: i8 = if dir == Dir::Open { 1 } else { -1 };
        self.gest_hist.iter().rev().find(|(_, sg)| *sg == want).map(|(t, _)| self.gs_t0 - t).filter(|gap| *gap < cad)
    }

    fn held_ms(&self, now: Ms) -> Ms {
        self.commit_since.map_or(0.0, |t| now - t)
    }

    /// Scroll input. Returns true when consumed (the caller swallows the event), false to let it reach the editor.
    pub fn on_scroll(&mut self, ev: &ScrollEv, ctx: &Ctx) -> bool {
        // MayBegin = fingers just touched; the real Began follows a few ms later.
        if ev.phase == Phase::MayBegin {
            return false;
        }
        self.ctx = *ctx;
        let now = ev.t;
        let since = now - self.last_ev;
        self.last_ev = now;
        let is_mom = ev.mom != Phase::None;
        let has_phase = ev.phase != Phase::None || is_mom;
        let began = ev.phase == Phase::Began || (!has_phase && since > self.cfg.guard.gesture_gap_ms);
        if has_phase {
            self.phase_gesture = true;
        } else if began {
            self.phase_gesture = false;
        }
        let dt = (since / 1000.0).clamp(DT_MIN_S, DT_MAX_S);
        let dy = if ev.precise { ev.dy } else { ev.dy * self.cfg.guard.wheel_line_px };
        self.speed = if began { 0.0 } else { self.speed * EMA_KEEP + dy.abs() / dt * (1.0 - EMA_KEEP) };

        // Only momentum from a gesture that began away from the edge, heading INTO it, is an arrival. Momentum of a
        // gesture that began at an edge (our own pull) never counts.
        let compose = !self.list_shown();
        let toward =
            (compose && dy > 0.0 && (ctx.editor_at_top || self.peek)) || (!compose && dy < 0.0 && self.at_newest());
        let counts = is_mom && toward && self.gesture_edge.is_none();
        if counts {
            self.guard.arrive(self.speed, now);
        }
        if !is_mom && self.cur_sign == 0 && dy != 0.0 && !began {
            self.cur_sign = dy.signum() as i8;
        }
        if began {
            self.begin_gesture(now);
        }
        if !is_mom || counts {
            self.guard.input(now, is_mom);
        }
        if ev.phase == Phase::Ended
            || ev.phase == Phase::Cancelled
            || (ev.phase == Phase::None && ev.mom == Phase::Ended)
        {
            self.fingered = false;
        }
        let finger_up = ev.phase == Phase::Ended || ev.phase == Phase::Cancelled;
        let cancelled = ev.phase == Phase::Cancelled;

        // An edge pull in progress owns the input.
        if self.edge.active() {
            match self.edge.dir {
                Dir::Open => {
                    if !(self.edge.springing() && is_mom) {
                        self.edge_input(Dir::Open, dy, is_mom, now);
                    }
                }
                Dir::Close => {
                    // momentum never extends a pull, and is ignored once bouncing
                    if !is_mom {
                        self.edge_input(Dir::Close, -dy, false, now);
                    }
                }
            }
            if finger_up {
                self.edge_finger_up(cancelled, now);
            }
            return true;
        }
        // Compose: only a pull toward the oldest rows, with the editor at its top, is ours.
        if compose {
            if is_mom && self.post_close {
                return true;
            }
            if dy > 0.0 && ctx.editor_at_top {
                self.edge_input(Dir::Open, dy, is_mom, now);
                if finger_up {
                    self.edge_finger_up(cancelled, now);
                }
                return true;
            }
            return false;
        }
        // Settling shut: ignore leftover momentum.
        if self.drawer.settling() == Some(0.0) {
            return true;
        }
        let dy = match self.post_open {
            Some(Overflow::Absorb) => return true,
            Some(_) => dy * self.cfg.settle.damp_factor,
            None => dy,
        };
        self.apply_list(dy, is_mom, ev.alt, now);
        if finger_up && self.band.acc > 0.0 {
            self.band.release();
        }
        if finger_up {
            self.edge_finger_up(cancelled, now);
        }
        true
    }

    /// A finger gesture begins (or a phase-less burst after a gap): evaluate the guard if it begins at an edge.
    fn begin_gesture(&mut self, now: Ms) {
        self.fingered = true;
        let dir = self.at_edge();
        let gate = self.guard.gate(&self.cfg.guard, now);
        self.armed = dir.is_some() && gate.is_open();
        self.gate_blocked = dir.is_some() && !gate.is_open();
        self.reason = match (dir, gate.is_open()) {
            (None, _) => "gesture began away from an edge",
            (Some(_), true) => "gesture began at an edge: gate open",
            (Some(_), false) => "BLOCKED: follow-up after a fast arrival",
        };
        if self.cur_sign != 0 {
            self.gest_hist.push((self.gs_t0, self.cur_sign));
            if self.gest_hist.len() > GEST_HIST {
                self.gest_hist.remove(0);
            }
        }
        self.cur_sign = 0;
        self.commit_since = None;
        self.gesture_edge = dir;
        self.gs_t0 = now;
        self.rescue_since = None;
        self.post_open = None;
        self.post_close = false;
        if self.band.springing {
            self.band.regrab();
        }
    }

    /// The edge pull input, identical at both edges. `pull` = finger travel toward the destination.
    fn edge_input(&mut self, dir: Dir, pull: f64, is_mom: bool, now: Ms) {
        if !self.edge.active() {
            self.edge.start(dir);
            if is_mom {
                self.armed = false; // not a finger pull
            }
        }
        if dir == Dir::Open {
            self.begin_peek();
        }
        if is_mom {
            self.edge.bounce(pull.max(0.0) * self.cfg.edge.momentum_bounce);
            self.reason = "momentum at the edge: bounce only, never commits";
            return;
        }
        let g = &self.cfg.guard;
        if !self.armed && self.gate_blocked && g.rescue_px_s > 0.0 {
            // blocked by the gate, but a slow sustained pull is deliberate, not a follow-up flick: arm late
            if self.speed < g.rescue_px_s {
                let t0 = *self.rescue_since.get_or_insert(now);
                if now - t0 >= g.rescue_ms {
                    self.armed = true;
                    self.reason = "late-armed: slow deliberate pull";
                }
            } else {
                self.rescue_since = None;
            }
        }
        if !self.armed {
            self.edge.feed(&self.cfg.edge, pull * self.cfg.edge.blocked_feed);
            if self.reason != "late-armed: slow deliberate pull" {
                self.reason = "BLOCKED: this pull cannot commit";
            }
            return;
        }
        self.edge.feed(&self.cfg.edge, pull);
        if self.edge.eff() >= self.cfg.edge.commit_px {
            self.commit_since.get_or_insert(now);
            self.reason = "past commit: release to commit";
        } else {
            self.commit_since = None;
            self.reason = "pulling";
        }
    }

    /// The list starts peeking out of the compose card at the start of an open pull, at its newest row.
    fn begin_peek(&mut self) {
        if self.peek || self.open {
            return;
        }
        self.peek = true;
        self.pin_newest = true;
        self.top = self.max_top();
        self.drawer.cancel();
    }

    /// A real lift (phase Ended), a cancel, or the idle stand-in for a lift. Shared by both edges.
    fn edge_finger_up(&mut self, cancelled: bool, now: Ms) {
        if !self.edge.active() || self.edge.springing() {
            return;
        }
        let dir = self.edge.dir;
        let cfg = &self.cfg;
        let past = self.armed && self.edge.committed(&cfg.edge);
        let rhythm_hold = past && self.rapid_for(dir).is_some() && self.held_ms(now) < cfg.guard.cadence_hold_ms;
        if cancelled {
            self.reason = "cancelled: spring back, no commit";
            self.edge.release();
        } else if rhythm_hold {
            self.reason = "rhythm hold: spring back";
            self.edge.release();
        } else if past {
            self.reason = "released past commit";
            self.drawer.g = self.edge_g();
            self.edge.clear();
            self.guard.reset_arrival();
            match dir {
                Dir::Open => {
                    self.peek = false;
                    self.open = true;
                    self.post_open = match self.cfg.settle.overflow() {
                        Overflow::Pass => None,
                        o => Some(o),
                    };
                    self.settle_to(1.0);
                    self.events.push(Event::Opened);
                }
                Dir::Close => {
                    self.armed = false;
                    self.open = false;
                    self.post_close = true;
                    self.settle_to(0.0);
                    self.events.push(Event::Closed);
                }
            }
        } else {
            self.reason = if self.armed { "released under the commit distance" } else { "released: blocked" };
            self.edge.release();
        }
    }

    /// Scroll the list (`dy > 0` toward older rows): the oldest-edge rubber band, the Option scrub, and the close edge at
    /// the newest row.
    fn apply_list(&mut self, dy_raw: f64, is_mom: bool, scrub: bool, now: Ms) {
        if is_mom && (self.band.springing || self.band.acc > 0.0) {
            return;
        }
        if !is_mom && self.band.springing {
            self.band.regrab(); // the finger came back during spring-back
        }
        let mult = if scrub { self.cfg.scrub_multiplier } else { 1.0 };
        let dy = dy_raw * mult;
        let max_top = self.max_top();
        let was_bottom = self.at_newest();
        let mut momentum_hit_top = false;
        if self.band.acc > 0.0 {
            let na = self.band.acc + dy_raw;
            if na > 0.0 {
                self.band.set(na);
            } else {
                self.band.clear();
                self.top = (-na).min(max_top);
                self.pin_newest = false;
            }
        } else {
            let nt = self.top - dy;
            if nt < 0.0 && self.ctx.has_more {
                // Older pages exist: stop at the loaded end (the page request anchors the list); no "start of notes" band.
                self.top = 0.0;
                self.pin_newest = false;
            } else if nt < 0.0 {
                self.top = 0.0;
                self.pin_newest = false;
                let over = -nt / mult;
                if is_mom {
                    self.band.set(over * self.cfg.edge.top_bounce);
                    momentum_hit_top = true;
                } else {
                    self.band.set(over);
                }
            } else if nt > max_top {
                self.top = max_top;
                if !was_bottom && self.gesture_edge.is_none() {
                    self.guard.arrive(self.speed, now);
                    self.arrival_marked = true;
                }
                if dy < 0.0 {
                    self.edge_input(Dir::Close, -dy_raw, is_mom, now);
                }
            } else {
                self.top = nt;
                self.pin_newest = false;
            }
        }
        if momentum_hit_top {
            self.band.release();
        }
    }

    pub fn tick(&mut self, now: Ms, ctx: &Ctx) -> Frame {
        self.ctx = *ctx;
        // The first tick after an idle one steps at most `idle_tick_ms`, never the whole idle time; the first ever, 0.
        let dt = match self.last_tick {
            None => 0.0,
            Some(t) => (now - t).clamp(0.0, if self.was_busy { MAX_DT_MS } else { self.cfg.settle.idle_tick_ms() }),
        };
        self.last_tick = Some(now);
        let mut busy = false;
        let quiet = now - self.last_ev;

        // oldest-edge band: lift on silence (phase-less devices), or when a phased Ended was lost
        if self.band.acc > 0.0 && !self.band.springing {
            let idle_lift = if self.phase_gesture {
                !self.fingered && quiet > self.cfg.guard.idle_lift_ms
            } else {
                quiet > self.cfg.guard.idle_lift_ms
            };
            if idle_lift || quiet > LOST_END_MS {
                self.band.release();
            }
        }
        self.band.tick(dt);
        if self.band.acc > 0.0 || self.band.springing {
            busy = true;
        }

        // the shared edge pull: the drawer follows the band; only a real lift commits
        self.edge.tick(dt);
        if self.edge.active() {
            busy = true;
            self.drawer.g = self.edge_g();
            if !self.edge.springing() {
                if !self.phase_gesture && quiet > self.cfg.guard.idle_lift_ms {
                    self.edge_finger_up(false, now);
                } else if self.phase_gesture && quiet > LOST_END_MS {
                    self.edge_finger_up(true, now);
                }
            }
        } else if self.drawer.settling().is_none() {
            // a pull sprang back (or nothing is happening): the drawer sits exactly at its committed state
            self.peek = false;
            self.drawer.g = if self.open { 1.0 } else { 0.0 };
        }

        let mut held = false;
        // settle after a commit. An opening one does not advance while the window has no room, for at most
        // `gate_hold_ms` (timed on `now`); held, it is still busy, so the frames keep coming.
        if let Some(target) = self.drawer.settling() {
            busy = true;
            held = target == 1.0
                && ctx.gate_shut
                && now - *self.hold_from.get_or_insert(now) < self.cfg.settle.gate_hold_ms();
            let done = if held { Settle::None } else { self.drawer.tick(dt, self.span_px()) };
            if done == Settle::Done(0.0) {
                self.pin_newest = true; // shut: the next opening starts at the newest row
            }
        }

        if self.pin_newest {
            self.top = self.max_top();
        }
        self.top = self.top.clamp(0.0, self.max_top());
        // a key or animation arrival at the newest row must not lock the next pull; a scroll arrival does
        let at_bottom = self.open && self.drawer.g >= OPEN_G && self.at_newest() && !self.edge.active();
        if at_bottom && !self.was_bottom {
            self.guard.input(now, false);
            if !self.arrival_marked {
                self.guard.reset_arrival();
            }
        }
        self.was_bottom = self.open && self.at_newest();
        if !self.was_bottom {
            self.arrival_marked = false;
        }

        let pull = self.pull_state(now);
        let releasable = pull.is_some_and(|p| p.releasable);
        if releasable != self.prev_releasable {
            // a haptic edge: only while the pull is live (a commit or a cancel ends it silently)
            if pull.is_some_and(|p| !p.springing) {
                self.events.push(Event::ArmedChanged(releasable));
            }
            self.prev_releasable = releasable;
        }
        self.page_check();
        // a held tick moved nothing: the one that releases it is the first advance, so it steps like one after idle
        self.was_busy = busy && !held;

        Frame { g: self.drawer.g, list_top: self.top, top_stretch: self.band.stretch, pull, busy, reason: self.reason }
    }

    fn pull_state(&self, now: Ms) -> Option<Pull> {
        if !self.edge.active() {
            return None;
        }
        let (e, g) = (&self.cfg.edge, &self.cfg.guard);
        let eff = self.edge.eff();
        let springing = self.edge.springing();
        let past = eff >= e.commit_px;
        let held = self.held_ms(now);
        let holding = past && self.rapid_for(self.edge.dir).is_some() && held < g.cadence_hold_ms;
        let live = self.armed && !springing;
        Some(Pull {
            dir: self.edge.dir,
            progress: (eff / e.commit_px.max(1.0)).min(1.2),
            armed: self.armed,
            releasable: live && past && !holding,
            hold: if live && holding { (held / g.cadence_hold_ms.max(1.0)).clamp(0.0, 1.0) } else { 1.0 },
            springing,
        })
    }

    /// One request per change in content height, while the list is on screen and near its oldest loaded row.
    fn page_check(&mut self) {
        let shown = self.open || self.peek || self.drawer.g > 0.0;
        let h = self.ctx.list_content_h;
        if shown && self.ctx.has_more && h > 0.0 && self.top < PAGE_NEAR_PX && self.page_asked_for != Some(h) {
            self.page_asked_for = Some(h);
            self.events.push(Event::PageWanted);
        }
    }
}

#[cfg(test)]
mod tests;

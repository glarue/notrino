//! The edge-commit arbiter (`EdgePull`) and the start-of-gesture guard (`EdgeGuard`).
use super::config::{EdgeCfg, GuardCfg};
use super::prim::{Band, BandParams};
use super::Ms;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dir {
    Open,
    Close,
}

/// THE edge-commit rule. `feed` takes finger travel measured TOWARD the destination (open: finger down the pad / content
/// down; close: the opposite), so one code path handles both edges. Detent -> gain -> rubber band; commit only on lift past
/// `commit_px`; an under-distance lift or a cancel springs back; momentum input only bounces.
pub struct EdgePull {
    pub dir: Dir,
    t: f64,
    band: Band,
}

impl Default for EdgePull {
    fn default() -> Self {
        EdgePull { dir: Dir::Close, t: 0.0, band: Band::default() }
    }
}

impl EdgePull {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> bool {
        self.band.acc > 0.0 || self.band.springing
    }

    pub fn springing(&self) -> bool {
        self.band.springing
    }

    /// Effective pull, px.
    pub fn eff(&self) -> f64 {
        self.band.acc
    }

    /// Rubber-banded stretch, px.
    pub fn stretch(&self) -> f64 {
        self.band.stretch
    }

    pub fn set_band_params(&mut self, p: BandParams) {
        self.band.params = p;
    }

    pub fn start(&mut self, dir: Dir) {
        self.dir = dir;
        self.t = 0.0;
    }

    pub fn clear(&mut self) {
        self.band.clear();
        self.t = 0.0;
    }

    pub fn feed(&mut self, e: &EdgeCfg, pull: f64) {
        let d = e.detent();
        if self.band.springing {
            let eff = self.band.regrab();
            self.t = d.unshape(eff);
        }
        self.t = (self.t + pull).max(0.0);
        self.band.set(d.shape(self.t));
    }

    /// Momentum arriving at the edge: a small bounce that can never commit.
    pub fn bounce(&mut self, px: f64) {
        if self.band.springing {
            return;
        }
        let a = self.band.acc + px;
        self.band.set(a);
        self.band.release();
    }

    pub fn release(&mut self) {
        self.band.release();
    }

    pub fn committed(&self, e: &EdgeCfg) -> bool {
        self.band.acc >= e.commit_px && !self.band.springing
    }

    pub fn tick(&mut self, dt_ms: Ms) {
        self.band.tick(dt_ms);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Gate {
    Open,
    Locked { remaining_ms: Ms },
}

impl Gate {
    pub fn is_open(&self) -> bool {
        matches!(self, Gate::Open)
    }

    /// Human text for logs and debug HUDs.
    pub fn describe(&self) -> String {
        match self {
            Gate::Open => "gate open".to_string(),
            Gate::Locked { remaining_ms } => format!("locked ({remaining_ms:.0} ms left)"),
        }
    }
}

/// Gesture-start guard. Any scroll input (finger or momentum) is recorded; fast arrivals at an edge lock the gate briefly.
#[derive(Default)]
pub struct EdgeGuard {
    last_input: Option<Ms>,
    last_mom: Option<Ms>,
    arrival_speed: f64,
    arrival_t: Option<Ms>,
}

/// A new arrival run starts when the previous one is older than this.
const ARRIVAL_RUN_MS: Ms = 1500.0;
/// Arrivals slower than this fraction of the reference speed do not lock.
const GENTLE_SCALE: f64 = 0.3;
const NEVER_MS: Ms = 1e6;

impl EdgeGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn input(&mut self, now: Ms, is_mom: bool) {
        self.last_input = Some(now);
        if is_mom {
            self.last_mom = Some(now);
        }
    }

    /// Record fast input arriving at an edge: keeps the fastest speed seen and the time of the first arrival event.
    /// A new run (previous arrival older than 1.5 s) replaces the old one.
    pub fn arrive(&mut self, speed: f64, now: Ms) {
        if self.arrival_t.map_or(true, |t| now - t > ARRIVAL_RUN_MS) {
            self.arrival_t = Some(now);
            self.arrival_speed = 0.0;
        }
        self.arrival_speed = self.arrival_speed.max(speed);
    }

    pub fn reset_arrival(&mut self) {
        self.arrival_speed = 0.0;
        self.arrival_t = None;
    }

    pub fn arrival_speed(&self) -> f64 {
        self.arrival_speed
    }

    pub fn ms_since_input(&self, now: Ms) -> Ms {
        self.last_input.map_or(NEVER_MS, |t| now - t)
    }

    pub fn ms_since_mom(&self, now: Ms) -> Ms {
        self.last_mom.map_or(NEVER_MS, |t| now - t)
    }

    pub fn ms_since_arrival(&self, now: Ms) -> Ms {
        self.arrival_t.map_or(NEVER_MS, |t| now - t)
    }

    /// Gesture-start gate: the optional timer lock, then the arrival lock. The arrival lock is anchored to the arrival
    /// time and scaled by arrival speed: a touch kills the OS momentum, so only a pull landing shortly after a fast
    /// arrival is a follow-up flick.
    pub fn gate(&self, g: &GuardCfg, now: Ms) -> Gate {
        let mut remaining: Ms = 0.0;
        if g.timer_ms > 0.0 {
            remaining = remaining.max(g.timer_ms - self.ms_since_input(now));
        }
        if g.arrival_lock_ms > 0.0 {
            let scale = (self.arrival_speed / g.arrival_ref_px_s.max(1.0)).clamp(0.0, 1.0);
            if scale >= GENTLE_SCALE {
                remaining = remaining.max(g.arrival_lock_ms * scale - self.ms_since_arrival(now));
            }
        }
        if remaining > 0.0 {
            Gate::Locked { remaining_ms: remaining }
        } else {
            Gate::Open
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_pull_commits_only_past_118() {
        let cfg = EdgeCfg::default();
        let mut p = EdgePull::new();
        p.start(Dir::Open);
        for _ in 0..10 {
            p.feed(&cfg, 10.0);
        }
        assert!(!p.committed(&cfg));
        p.feed(&cfg, 10.0);
        assert!(p.committed(&cfg), "eff {}", p.eff());
        assert!((p.eff() - 127.75).abs() < 1e-9);
        p.release();
        assert!(!p.committed(&cfg));
    }

    #[test]
    fn momentum_bounce_never_commits() {
        let cfg = EdgeCfg::default();
        let mut p = EdgePull::new();
        p.start(Dir::Close);
        p.bounce(5000.0);
        assert!(p.springing() && !p.committed(&cfg));
        for _ in 0..500 {
            p.tick(8.0);
        }
        assert!(!p.active());
    }

    #[test]
    fn feed_while_springing_regrabs() {
        let cfg = EdgeCfg::default();
        let mut p = EdgePull::new();
        p.start(Dir::Open);
        p.feed(&cfg, 60.0);
        let before = p.eff();
        p.release();
        p.feed(&cfg, 10.0);
        assert!(!p.springing());
        assert!(p.eff() > before);
    }

    #[test]
    fn arrival_lock_scales_with_speed() {
        let g = GuardCfg::default();
        let mut e = EdgeGuard::new();
        assert_eq!(e.gate(&g, 0.0), Gate::Open);
        e.arrive(1500.0, 0.0);
        assert!(matches!(e.gate(&g, 349.0), Gate::Locked { .. }));
        assert_eq!(e.gate(&g, 351.0), Gate::Open);
        e.reset_arrival();
        e.arrive(750.0, 0.0);
        assert!(matches!(e.gate(&g, 174.0), Gate::Locked { .. }));
        assert_eq!(e.gate(&g, 176.0), Gate::Open);
        e.reset_arrival();
        e.arrive(400.0, 0.0);
        assert_eq!(e.gate(&g, 0.0), Gate::Open);
    }

    #[test]
    fn arrival_run_keeps_first_time_and_max_speed_then_restarts() {
        let g = GuardCfg::default();
        let mut e = EdgeGuard::new();
        e.arrive(1000.0, 0.0);
        e.arrive(1500.0, 1000.0);
        assert_eq!(e.arrival_speed(), 1500.0);
        assert_eq!(e.ms_since_arrival(1200.0), 1200.0);
        // more than 1500 ms after the run's first event: a new run, slow arrival
        e.arrive(100.0, 1600.0);
        assert_eq!(e.arrival_speed(), 100.0);
        assert_eq!(e.gate(&g, 1600.0), Gate::Open);
    }

    #[test]
    fn timer_gate_and_describe() {
        let g = GuardCfg { timer_ms: 200.0, ..GuardCfg::default() };
        let mut e = EdgeGuard::new();
        e.input(100.0, true);
        assert_eq!(e.gate(&g, 150.0), Gate::Locked { remaining_ms: 150.0 });
        assert_eq!(e.gate(&g, 300.0), Gate::Open);
        assert_eq!(e.ms_since_mom(150.0), 50.0);
        assert_eq!(Gate::Locked { remaining_ms: 150.4 }.describe(), "locked (150 ms left)");
        assert!(Gate::Open.is_open());
    }
}

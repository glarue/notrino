//! A height that settles toward a target on the drawer's settle primitives, in px (the search results region). It never
//! passes its target, never exceeds the cap it is ticked with (the room the window has), and a lowered cap takes effect
//! at once.
use super::drawer::{SettleKind, SettleRules};
use super::prim::{ease_out_cubic, Coast, Spring};
use super::Ms;

/// Longest tick step: the first frame after a long gap does not finish the settle in one jump.
const MAX_DT_MS: Ms = 50.0;
/// At rest: this close to the target, px ...
const REST_PX: f64 = 0.5;
/// ... and this slow, px/s.
const REST_V: f64 = 20.0;
/// A frame step for the first tick after a wake (no previous frame to measure from), ms.
pub const FRAME_MS: Ms = 1000.0 / 60.0;
/// A settle's estimated time is this many of the spring's slowest time constants (420 px down to `REST_PX`, with
/// margin).
const SETTLE_TAUS: f64 = 9.0;
/// The cap on a settle: its estimate times this, kept in `[MIN_CAP_MS, MAX_CAP_MS]`.
const CAP_FACTOR: f64 = 1.5;
const MIN_CAP_MS: Ms = 1500.0;
pub const MAX_CAP_MS: Ms = 15000.0;

/// About how long a settle takes to come to rest, ms: an ease's duration, a spring's slowest decay.
pub fn settle_estimate_ms(r: &SettleRules) -> Ms {
    if r.kind == SettleKind::Ease {
        return r.ease_ms.max(0.0);
    }
    let (k, c) = (r.k, r.c.max(0.0));
    if k.is_nan() || k <= 0.0 {
        return f64::INFINITY;
    }
    let w = k.sqrt();
    let z = c / (2.0 * w);
    // Overdamped: the slow pole. Underdamped: the envelope (the wall at the target usually ends it sooner).
    let rate = if z >= 1.0 { k / (c / 2.0 + (c * c / 4.0 - k).sqrt()) } else { z * w };
    if rate > 0.0 { 1000.0 * SETTLE_TAUS / rate } else { f64::INFINITY }
}

/// How long a settle on `r` may take before it ends on its target (and the window stops waiting for it), ms.
pub fn rest_cap_ms(r: &SettleRules) -> Ms {
    (settle_estimate_ms(r) * CAP_FACTOR).clamp(MIN_CAP_MS, MAX_CAP_MS)
}

pub struct Region {
    pub h: f64,
    /// px/s.
    v: f64,
    to: f64,
    /// Where the settle started, and how far in it is.
    from: f64,
    t_ms: Ms,
    settling: bool,
    rules: SettleRules,
}

impl Region {
    pub fn new(rules: SettleRules) -> Self {
        Region { h: 0.0, v: 0.0, to: 0.0, from: 0.0, t_ms: 0.0, settling: false, rules }
    }

    /// New feel values apply from the next tick.
    pub fn set_rules(&mut self, rules: SettleRules) {
        self.rules = rules;
    }

    pub fn rules(&self) -> SettleRules {
        self.rules
    }

    /// The height it is settling toward (or resting on).
    pub fn target(&self) -> f64 {
        self.to
    }

    pub fn settling(&self) -> bool {
        self.settling
    }

    /// Settles toward `target` from where it is now, keeping its velocity (a spring carries on smoothly; an ease starts
    /// over from here). The same target again changes nothing.
    pub fn set_target(&mut self, target: f64) {
        if target == self.to && (self.settling || self.h == target) {
            return;
        }
        self.to = target;
        self.from = self.h;
        self.t_ms = 0.0;
        self.settling = self.h != target;
    }

    /// Lands on `target` at once (Reduce Motion).
    pub fn snap(&mut self, target: f64) {
        self.h = target;
        self.to = target;
        self.v = 0.0;
        self.settling = false;
    }

    /// The room dropped to `max`: the height never shows more, at once.
    pub fn cap(&mut self, max: f64) {
        let max = max.max(0.0);
        if self.h > max {
            self.h = max;
            self.v = self.v.min(0.0);
            self.from = self.from.min(max);
        }
        if self.to > max {
            self.to = max;
        }
        if self.settling && self.h == self.to {
            self.settling = false;
            self.v = 0.0;
        }
    }

    /// One frame. Never passes the target (a wall there, the drawer's restitution) and never exceeds `cap`. A settle
    /// still moving after `rest_cap_ms` ends on its target, so no rules keep it busy forever. True while it is still
    /// moving.
    pub fn tick(&mut self, dt_ms: Ms, cap: f64) -> bool {
        if self.settling {
            let dt = dt_ms.clamp(0.0, MAX_DT_MS);
            let (to, r) = (self.to, self.rules);
            let dir = (to - self.from).signum();
            self.t_ms += dt;
            match r.kind {
                SettleKind::Ease => {
                    let p = ease_out_cubic(self.t_ms / r.ease_ms.max(1.0));
                    self.h = self.from + (to - self.from) * p;
                    self.v = 0.0;
                    if self.t_ms >= r.ease_ms {
                        self.h = to;
                    }
                }
                SettleKind::Spring => Spring { k: r.k, c: r.c }.step(&mut self.h, &mut self.v, to, dt),
                SettleKind::Coast => Coast { friction: r.c, k: r.k }.step(&mut self.h, &mut self.v, to, dt),
            }
            if (self.h - to) * dir > 0.0 {
                self.h = to;
                self.v = -self.v * r.bounce;
            }
            let near = (self.h - to).abs() < REST_PX && self.v.abs() < REST_V;
            if (near && (r.kind != SettleKind::Ease || self.h == to)) || self.t_ms >= rest_cap_ms(&r) {
                self.h = to;
                self.v = 0.0;
                self.settling = false;
            }
        }
        self.cap(cap);
        self.settling
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::config::MotionConfig;
    use crate::motion::drawer::SettleKind;

    fn rules() -> SettleRules {
        MotionConfig::default().views.results_rules()
    }

    /// Ticks 8 ms frames until at rest (at most 3 s); every `h` seen, in order.
    fn run(r: &mut Region, cap: f64) -> Vec<f64> {
        let mut seen = vec![];
        for _ in 0..375 {
            let busy = r.tick(8.0, cap);
            seen.push(r.h);
            if !busy {
                return seen;
            }
        }
        panic!("no rest in 3 s: h {}", r.h);
    }

    #[test]
    fn default_rules_are_the_drawers_spring() {
        let d = MotionConfig::default();
        let r = rules();
        assert_eq!(r.kind, SettleKind::Spring);
        assert_eq!((r.k, r.c), (d.settle.stiffness, d.settle.damping), "feels like the drawer");
        assert_eq!(r.bounce, 0.0);
    }

    #[test]
    fn spring_reaches_target_without_passing_it() {
        let mut r = Region::new(rules());
        r.set_target(420.0);
        assert!(r.settling());
        let seen = run(&mut r, 420.0);
        assert!(seen.len() > 10, "it moves over frames, not at once: {} frames", seen.len());
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "monotonic");
        assert!(seen.iter().all(|&h| h <= 420.0), "never past the target");
        assert_eq!(r.h, 420.0);
        assert!(!r.settling());
        r.set_target(78.0);
        let seen = run(&mut r, 420.0);
        assert!(seen.iter().all(|&h| h >= 78.0), "a shrink never undershoots");
        assert_eq!(r.h, 78.0);
    }

    #[test]
    fn soft_bouncy_spring_still_never_passes_the_target() {
        let mut r = Region::new(SettleRules { k: 400.0, c: 4.0, ..rules() });
        r.set_target(200.0);
        let seen = run(&mut r, 1000.0);
        assert!(seen.iter().all(|&h| h <= 200.0), "{seen:?}");
        assert_eq!(r.h, 200.0);
    }

    #[test]
    fn never_exceeds_the_cap() {
        let mut r = Region::new(rules());
        r.set_target(300.0);
        for _ in 0..10 {
            r.tick(8.0, 1000.0);
        }
        // Moving up fast, then the results shrink: the spring carries on up a little but never past the room.
        let h = r.h;
        r.set_target(20.0);
        for _ in 0..200 {
            r.tick(8.0, h + 1.0);
            assert!(r.h <= h + 1.0, "{} > cap {}", r.h, h + 1.0);
        }
        assert_eq!(r.h, 20.0);
        r.set_target(300.0);
        r.tick(8.0, 1000.0);
        r.cap(5.0);
        assert_eq!(r.h, 5.0, "a lowered cap applies at once");
    }

    #[test]
    fn retarget_mid_flight_is_continuous() {
        let mut r = Region::new(rules());
        r.set_target(400.0);
        for _ in 0..8 {
            r.tick(8.0, 1000.0);
        }
        let h = r.h;
        r.set_target(500.0);
        r.tick(8.0, 1000.0);
        assert!(r.h > h && r.h - h < 40.0, "no jump: {h} -> {}", r.h);
        run(&mut r, 1000.0);
        assert_eq!(r.h, 500.0);
    }

    #[test]
    fn ease_takes_ease_ms() {
        let mut r = Region::new(SettleRules { kind: SettleKind::Ease, ease_ms: 160.0, ..rules() });
        r.set_target(100.0);
        assert!(r.tick(40.0, 1000.0) && r.tick(40.0, 1000.0));
        assert!(r.h > 50.0 && r.h < 100.0, "half the time, most of the way: {}", r.h);
        assert!(r.tick(40.0, 1000.0));
        assert!(!r.tick(40.0, 1000.0));
        assert_eq!(r.h, 100.0);
    }

    #[test]
    fn snap_lands_at_once() {
        let mut r = Region::new(rules());
        r.set_target(260.0);
        r.snap(260.0);
        assert_eq!(r.h, 260.0);
        assert!(!r.settling());
        assert!(!r.tick(8.0, 1000.0));
        assert_eq!(r.target(), 260.0);
    }

    #[test]
    fn same_target_starts_nothing() {
        let mut r = Region::new(rules());
        r.set_target(0.0);
        assert!(!r.settling());
        assert!(!r.tick(8.0, 1000.0));
    }

    /// Every spring and ease in the advertised ranges comes to rest (over the whole 420 px) before its cap.
    #[test]
    fn advertised_ranges_rest_before_their_cap() {
        let springs = [50.0, 220.0, 600.0].into_iter().flat_map(|k| [10.0, 29.0, 60.0].map(|c| SettleRules { k, c, ..rules() }));
        let eases = [0.0, 200.0, 800.0].map(|ease_ms| SettleRules { kind: SettleKind::Ease, ease_ms, ..rules() });
        for r in springs.chain(eases) {
            let cap = rest_cap_ms(&r);
            assert!((1500.0..=MAX_CAP_MS).contains(&cap), "{r:?}: {cap}");
            let mut g = Region::new(r);
            g.set_target(420.0);
            let mut t = 0.0;
            while g.tick(8.0, 1000.0) {
                t += 8.0;
                assert!(t < cap, "{r:?} still settling at its cap {cap} ms (h {})", g.h);
            }
            assert_eq!(g.h, 420.0);
        }
        let slow = rest_cap_ms(&SettleRules { k: 50.0, c: 60.0, ..rules() });
        assert!(slow > 5000.0, "a slow spring gets the time it needs: {slow}");
    }

    /// The flip's sped-up settles (`flip_speed` 1 to its cap of 8, over the advertised ranges) come to rest before
    /// their own cap, which never drops below the floor: the cap still bounds them.
    #[test]
    fn sped_up_settles_rest_before_their_cap() {
        let springs = [50.0, 220.0, 600.0].into_iter().flat_map(|k| [10.0, 29.0, 60.0].map(|c| SettleRules { k, c, ..rules() }));
        let eases = [0.0, 200.0, 800.0].map(|ease_ms| SettleRules { kind: SettleKind::Ease, ease_ms, ..rules() });
        for base in springs.chain(eases) {
            for s in [1.0, 2.0, 4.0, 8.0] {
                let r = base.sped(s);
                let cap = rest_cap_ms(&r);
                assert!((1500.0..=MAX_CAP_MS).contains(&cap) && cap <= rest_cap_ms(&base), "{r:?}: {cap}");
                let mut g = Region::new(r);
                g.set_target(420.0);
                let mut t = 0.0;
                while g.tick(8.0, 1000.0) {
                    t += 8.0;
                    assert!(g.h.is_finite() && g.h <= 420.0, "{r:?}: h {}", g.h);
                    assert!(t < cap, "{r:?} still settling at its cap {cap} ms (h {})", g.h);
                }
                assert_eq!(g.h, 420.0);
            }
        }
    }

    /// No config can keep it moving forever: past its cap a settle ends on the target.
    #[test]
    fn a_settle_that_never_rests_ends_at_the_cap() {
        for r in [SettleRules { k: 0.0, ..rules() }, SettleRules { k: -5.0, c: 0.0, ..rules() }, SettleRules { kind: SettleKind::Ease, ease_ms: 1e9, ..rules() }] {
            let mut g = Region::new(r);
            g.set_target(300.0);
            let mut t = 0.0;
            while g.tick(16.0, 1000.0) {
                t += 16.0;
                assert!(t <= MAX_CAP_MS + 16.0, "{r:?} never rests (h {})", g.h);
            }
            assert_eq!(g.h, 300.0, "{r:?}");
        }
    }

    #[test]
    fn long_frame_gap_is_clamped() {
        let mut r = Region::new(rules());
        r.set_target(400.0);
        r.tick(5000.0, 1000.0);
        assert!(r.h < 400.0, "one huge dt does not finish the settle: {}", r.h);
    }
}

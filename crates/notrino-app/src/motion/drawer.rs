//! The drawer's open fraction `g` and its settle animation (mirrored: the same settle runs toward 1 or 0).
use super::prim::{ease_out_cubic, Coast, Spring};
use super::Ms;

/// What happens to the rest of an opening gesture's momentum once the drawer is fully open.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Overflow {
    Absorb,
    Damp,
    Pass,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SettleKind {
    Spring,
    Coast,
    Ease,
}

/// Settle animation parameters (`c` is spring damping, or coast friction).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SettleRules {
    pub kind: SettleKind,
    pub k: f64,
    pub c: f64,
    pub ease_ms: Ms,
    /// Restitution at the fully open/closed wall.
    pub bounce: f64,
}

impl SettleRules {
    /// The same settle `s` times faster: a spring keeps its damping ratio (`k * s^2`, `c * s`), an ease takes
    /// `ease_ms / s`.
    pub fn sped(self, s: f64) -> SettleRules {
        SettleRules { k: self.k * s * s, c: self.c * s, ease_ms: self.ease_ms / s, ..self }
    }
}

/// How a spring or coast settle lands on its stop, in px of the list's full height (`Drawer::tick`'s `span_px`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Landing {
    /// At rest this close to the target, px (0 = the old rule: 0.004 of the travel and 0.08 /s).
    pub rest_px: f64,
    /// ... and this slow, px/s.
    pub rest_px_s: f64,
    /// Never approach the target slower than this, px/s (0 = off).
    pub land_px_s: f64,
}

impl Landing {
    /// The old rule: rest at 0.004 of the travel and 0.08 /s, and no slowest approach.
    pub const OLD: Landing = Landing { rest_px: 0.0, rest_px_s: 0.0, land_px_s: 0.0 };
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Settle {
    None,
    Done(f64),
}

#[derive(Clone, Copy)]
enum State {
    Idle,
    /// `landed`: the drawer has touched the open or closed wall since the settle began (the landing floor is off).
    Settling { target: f64, from: f64, t_ms: Ms, landed: bool },
}

pub struct Drawer {
    pub g: f64,
    pub gv: f64,
    rules: SettleRules,
    landing: Landing,
    st: State,
}

impl Drawer {
    pub fn new(rules: SettleRules, landing: Landing) -> Self {
        Drawer { g: 0.0, gv: 0.0, rules, landing, st: State::Idle }
    }

    pub fn set_rules(&mut self, rules: SettleRules) {
        self.rules = rules;
    }

    pub fn set_landing(&mut self, l: Landing) {
        self.landing = l;
    }

    pub fn settling(&self) -> Option<f64> {
        match self.st {
            State::Settling { target, .. } => Some(target),
            State::Idle => None,
        }
    }

    pub fn cancel(&mut self) {
        self.st = State::Idle;
        self.gv = 0.0;
    }

    pub fn force_settle(&mut self, target: f64) {
        self.st = State::Settling { target, from: self.g, t_ms: 0.0, landed: false };
    }

    /// One step of the settle. `span_px` is the list's full height, px: the landing's px values are against it.
    pub fn tick(&mut self, dt_ms: Ms, span_px: f64) -> Settle {
        let State::Settling { target, from, t_ms, mut landed } = self.st else {
            return Settle::None;
        };
        let r = self.rules;
        let g0 = self.g;
        match r.kind {
            SettleKind::Ease => {
                let t = t_ms + dt_ms;
                self.g = from + (target - from) * ease_out_cubic(t / r.ease_ms.max(1.0));
                self.gv = 0.0;
                if t >= r.ease_ms {
                    self.g = target;
                    self.st = State::Idle;
                    return Settle::Done(target);
                }
                self.st = State::Settling { target, from, t_ms: t, landed };
                return Settle::None;
            }
            SettleKind::Spring => Spring { k: r.k, c: r.c }.step(&mut self.g, &mut self.gv, target, dt_ms),
            SettleKind::Coast => Coast { friction: r.c, k: r.k }.step(&mut self.g, &mut self.gv, target, dt_ms),
        }
        // Never approach the target slower than `land_px_s`; motion away from it (a reversal) is left alone. Not on a
        // target already reached (signum(0) is 1), and not after a wall touch, so a bouncing wall still lets it rest.
        let l = self.landing;
        let d = target - g0;
        if l.land_px_s > 0.0 && dt_ms > 0.0 && d != 0.0 && !landed {
            let (dir, vmin) = (d.signum(), l.land_px_s / span_px.max(1.0));
            if self.gv * dir >= 0.0 && self.gv.abs() < vmin {
                self.gv = dir * vmin;
                let floor = g0 + dir * vmin * dt_ms / 1000.0;
                if (floor - self.g) * dir > 0.0 {
                    self.g = floor;
                }
            }
        }
        if self.g > 1.0 {
            self.g = 1.0;
            self.gv = -self.gv * r.bounce;
            landed = true;
        }
        if self.g < 0.0 {
            self.g = 0.0;
            self.gv = -self.gv * r.bounce;
            landed = true;
        }
        let at_rest = if l.rest_px > 0.0 {
            let span = span_px.max(0.0); // NaN is 0: at rest at once rather than never
            (self.g - target).abs() * span < l.rest_px && self.gv.abs() * span < l.rest_px_s
        } else {
            (self.g - target).abs() < 0.004 && self.gv.abs() < 0.08
        };
        if at_rest {
            self.g = target;
            self.gv = 0.0;
            self.st = State::Idle;
            return Settle::Done(target);
        }
        self.st = State::Settling { target, from, t_ms, landed };
        Settle::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F120: Ms = 1000.0 / 120.0;
    const NEW: Landing = Landing { rest_px: 0.5, rest_px_s: 20.0, land_px_s: 60.0 };

    fn coast() -> SettleRules {
        SettleRules { kind: SettleKind::Coast, k: 220.0, c: 29.0, ease_ms: 0.0, bounce: 0.0 }
    }

    fn rules(damping: f64) -> SettleRules {
        SettleRules { c: damping, ..coast() }
    }

    /// Settles `from` -> `to` over `span` px in 120 Hz ticks: (ms to Done, each tick's step toward `to` in px).
    fn settle(r: SettleRules, l: Landing, span: f64, from: f64, to: f64) -> (Ms, Vec<f64>) {
        let mut d = Drawer::new(r, l);
        d.g = from;
        d.force_settle(to);
        let dir = (to - from).signum();
        let (mut t, mut steps) = (0.0, vec![]);
        loop {
            let g0 = d.g;
            let s = d.tick(F120, span);
            t += F120;
            steps.push((d.g - g0) * span * dir);
            if s != Settle::None {
                assert_eq!((s, d.g), (Settle::Done(to), to), "lands on the stop");
                return (t, steps);
            }
            assert!(t < 5000.0, "never settled: g {} gv {}", d.g, d.gv);
        }
    }

    /// Settles 0 -> 1 (an open).
    fn run(r: SettleRules, l: Landing, span: f64) -> (Ms, Vec<f64>) {
        settle(r, l, span, 0.0, 1.0)
    }

    /// The steps of the last `ms` (whole 120 Hz ticks), without the last one.
    fn tail(steps: &[f64], ms: Ms) -> &[f64] {
        let n = (ms / F120) as usize;
        &steps[steps.len() - n..steps.len() - 1]
    }

    #[test]
    fn lands_on_the_stop_at_damping_25() {
        let (t, steps) = run(rules(25.0), NEW, 420.0);
        assert!((335.0..=350.0).contains(&t), "{t} ms");
        let last = *steps.last().unwrap();
        assert!(last <= 1.0, "last step {last} px");
        let tail = tail(&steps, 100.0);
        assert!(tail.iter().all(|&s| s >= 0.6), "no crawl: {tail:?}");
        assert!(steps.iter().all(|&s| s >= 0.0), "never passes the stop: {steps:?}");
    }

    #[test]
    fn the_old_values_still_crawl_and_tick() {
        let (t, steps) = run(rules(29.0), Landing::OLD, 420.0);
        assert!((505.0..=525.0).contains(&t), "{t} ms");
        let last = *steps.last().unwrap();
        assert!(last >= 1.5, "last step {last} px");
        let tail = tail(&steps, 100.0);
        assert!(tail.iter().any(|&s| s < 0.3), "crawls: {tail:?}");
    }

    #[test]
    fn damping_29_with_the_landing_keeps_its_length_and_loses_the_tick() {
        let (t, steps) = run(rules(29.0), NEW, 420.0);
        assert!((505.0..=535.0).contains(&t), "{t} ms");
        let last = *steps.last().unwrap();
        assert!(last <= 0.6, "last step {last} px");
        let tail = tail(&steps, 60.0);
        assert!(tail.iter().all(|s| (0.45..=0.55).contains(s)), "60 px/s at 120 Hz: {tail:?}");
    }

    /// Every list height the settings allow (`max_list_h` is 200–800; a short list is less): at damping 25 the edge
    /// reaches the stop with a last step under 1 px, and with the landing the last step stays at about the floor's
    /// 0.5 px whatever the height, where the old rule's tick grows with the list.
    #[test]
    fn the_last_step_stays_under_a_px_for_every_list_height() {
        for span in [50.0, 76.0, 420.0, 640.0, 800.0] {
            let last = *run(rules(25.0), NEW, span).1.last().unwrap();
            assert!(last <= 1.0, "damping 25, span {span}: last step {last} px");
            let last = *run(rules(29.0), NEW, span).1.last().unwrap();
            assert!(last <= 0.6, "damping 29 with the landing, span {span}: last step {last} px");
        }
        let last = *run(rules(29.0), Landing::OLD, 640.0).1.last().unwrap();
        assert!(last >= 2.4, "the old rule's tick grows: {last} px");
    }

    /// A close runs the same landing toward the shut stop: the slowest approach is toward 0 too.
    #[test]
    fn a_close_lands_on_the_shut_stop() {
        let (t, steps) = settle(rules(29.0), NEW, 420.0, 1.0, 0.0);
        assert!((505.0..=535.0).contains(&t), "{t} ms");
        assert!(steps.iter().all(|&s| s >= 0.0), "never passes the stop: {steps:?}");
        let last = *steps.last().unwrap();
        assert!(last <= 0.6, "last step {last} px");
        let tail = tail(&steps, 60.0);
        assert!(tail.iter().all(|s| (0.45..=0.55).contains(s)), "60 px/s toward the shut stop: {tail:?}");
    }

    /// The rest test is in px of the list: 1.26 px short of the stop on a 420 px list is at rest under the old rule
    /// (within 0.004 of the travel) and not under `rest_px` 0.5.
    #[test]
    fn the_rest_test_is_in_px_of_the_list() {
        let near = |l: Landing| {
            let mut d = Drawer::new(rules(25.0), l);
            d.g = 1.0 - 0.003;
            d.force_settle(1.0);
            d.tick(F120, 420.0)
        };
        assert_eq!(near(Landing::OLD), Settle::Done(1.0), "the old rule rests");
        assert_eq!(near(Landing { land_px_s: 0.0, ..NEW }), Settle::None, "the px rule keeps settling");
    }

    #[test]
    fn the_floor_never_acts_against_a_reversal() {
        let mut d = Drawer::new(rules(25.0), NEW);
        (d.g, d.gv) = (0.5, 4.0);
        d.force_settle(0.0);
        d.tick(F120, 420.0);
        assert!(d.g > 0.5 && d.gv > 0.0, "still rising: g {} gv {}", d.g, d.gv);
        // Rising slower than the floor's speed (0.143 /s at 420 px) after the step: still left alone.
        let mut d = Drawer::new(rules(25.0), NEW);
        (d.g, d.gv) = (0.002, 0.1);
        d.force_settle(0.0);
        d.tick(F120, 420.0);
        assert!(d.g > 0.002 && d.gv > 0.0, "a slow reversal still rises: g {} gv {}", d.g, d.gv);
    }

    #[test]
    fn zero_dt_and_zero_span_are_safe() {
        let mut d = Drawer::new(rules(25.0), NEW);
        (d.g, d.gv) = (0.3, 1.0);
        d.force_settle(1.0);
        assert_eq!(d.tick(0.0, 420.0), Settle::None);
        assert_eq!((d.g, d.gv), (0.3, 1.0), "a zero dt moves nothing");

        let mut d = Drawer::new(rules(25.0), NEW);
        d.force_settle(1.0);
        let mut t = 0.0;
        while d.tick(F120, 0.0) == Settle::None {
            t += F120;
            assert!(d.g.is_finite() && t < 2000.0, "g {} at {t} ms", d.g);
        }
        assert!(d.g.is_finite());

        // Already on a closed target: the floor does not lift it off (signum(+0.0) is +1).
        let mut d = Drawer::new(rules(25.0), NEW);
        (d.g, d.gv) = (0.0, 0.0);
        d.force_settle(0.0);
        assert_eq!(d.tick(F120, 50.0), Settle::Done(0.0));
        assert_eq!(d.g, 0.0);
    }

    #[test]
    fn a_bouncing_wall_still_lands() {
        let (t, _) = run(SettleRules { bounce: 0.9, ..rules(25.0) }, NEW, 420.0);
        assert!(t <= 2000.0, "{t} ms");
    }

    #[test]
    fn drawer_coast_settles_open() {
        let mut d = Drawer::new(coast(), Landing::OLD);
        d.g = 0.3;
        d.force_settle(1.0);
        assert_eq!(d.settling(), Some(1.0));
        let mut done = None;
        let mut t = 0.0;
        while t < 1000.0 {
            let r = d.tick(8.0, 420.0);
            t += 8.0;
            assert!(d.g <= 1.0);
            if let Settle::Done(x) = r {
                done = Some(x);
                break;
            }
        }
        assert_eq!(done, Some(1.0));
        assert_eq!(d.settling(), None);
        assert_eq!(d.g, 1.0);
    }

    #[test]
    fn ease_settles_in_ease_ms_and_cancel_stops() {
        let mut d = Drawer::new(SettleRules { kind: SettleKind::Ease, ease_ms: 100.0, ..coast() }, Landing::OLD);
        d.force_settle(1.0);
        assert_eq!(d.tick(50.0, 420.0), Settle::None);
        assert!(d.g > 0.5 && d.g < 1.0);
        assert_eq!(d.tick(50.0, 420.0), Settle::Done(1.0));
        d.force_settle(0.0);
        d.cancel();
        assert_eq!(d.tick(8.0, 420.0), Settle::None);
    }
}

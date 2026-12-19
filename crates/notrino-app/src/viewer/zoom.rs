//! The zoom's motion: a spring on ln zoom about a fixed point of the window.
use crate::motion::prim::Spring;
use crate::motion::Ms;

/// At rest: within this of the target in ln zoom...
const REST_DIST: f64 = 0.002;
/// ... and slower than this, ln zoom per second.
const REST_SPEED: f64 = 0.02;
/// A zoom still moving this long after `start` lands on its target, ms.
const LIMIT_MS: Ms = 1500.0;

/// A zoom on its way to a target about a fixed point of the window (the spring runs on ln zoom, so in and out feel alike).
#[derive(Clone, Copy, Debug, Default)]
pub struct ZoomAnim {
    active: bool,
    /// ln of the zoom now, and its velocity.
    x: f64,
    v: f64,
    /// ln of the target, and the target itself (what the landing reports).
    to_ln: f64,
    to: f64,
    at: (f64, f64),
    elapsed: Ms,
}

impl ZoomAnim {
    /// From `from` toward `to` about `at`. One already running keeps its velocity.
    pub fn start(&mut self, from: f64, to: f64, at: (f64, f64)) {
        if !self.active {
            self.v = 0.0;
        }
        self.active = true;
        self.x = from.ln();
        self.to_ln = to.ln();
        self.to = to;
        self.at = at;
        self.elapsed = 0.0;
    }

    /// One frame: the zoom now and its anchor. It lands exactly on `to`, then gives `None`.
    pub fn tick(&mut self, dt_ms: Ms, s: Spring) -> Option<(f64, (f64, f64))> {
        if !self.active {
            return None;
        }
        self.elapsed += dt_ms;
        s.step(&mut self.x, &mut self.v, self.to_ln, dt_ms);
        let rest = (self.x - self.to_ln).abs() < REST_DIST && self.v.abs() < REST_SPEED;
        if rest || self.elapsed >= LIMIT_MS || !self.x.is_finite() {
            self.active = false;
            self.v = 0.0;
            return Some((self.to, self.at));
        }
        Some((self.x.exp(), self.at))
    }

    /// A zoom is on its way.
    pub fn active(&self) -> bool {
        self.active
    }

    /// Where the running zoom is headed; `None` at rest.
    pub fn target(&self) -> Option<f64> {
        self.active.then_some(self.to)
    }

    /// Stops it where it is.
    pub fn cancel(&mut self) {
        self.active = false;
        self.v = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::config::ViewerCfg;

    fn run(a: &mut ZoomAnim, s: Spring, ms: f64) -> Vec<f64> {
        let mut out = vec![];
        let mut t = 0.0;
        while t < ms {
            match a.tick(8.0, s) {
                Some((z, at)) => {
                    assert_eq!(at, (10.0, 20.0));
                    out.push(z);
                }
                None => break,
            }
            t += 8.0;
        }
        out
    }

    #[test]
    fn the_zoom_lands_exactly_on_its_target_and_briefly() {
        let s = ViewerCfg::default().zoom();
        let mut a = ZoomAnim::default();
        a.start(0.5, 1.0, (10.0, 20.0));
        let v = run(&mut a, s, 400.0);
        assert!(v[0] < 1.0 && v[0] > 0.5);
        assert!(v.windows(2).all(|w| w[1] > w[0]), "{v:?}");
        assert!(v.iter().all(|z| *z <= 1.0));
        assert_eq!(*v.last().unwrap(), 1.0);
        assert!(v.len() as f64 * 8.0 <= 400.0);
        assert!(!a.active());
        assert!(a.tick(8.0, s).is_none());
    }

    #[test]
    fn a_zoom_out_mirrors_a_zoom_in() {
        let s = ViewerCfg::default().zoom();
        let mut a = ZoomAnim::default();
        a.start(1.0, 0.5, (10.0, 20.0));
        let v = run(&mut a, s, 400.0);
        assert!(v.windows(2).all(|w| w[1] < w[0]), "{v:?}");
        assert_eq!(*v.last().unwrap(), 0.5);
        assert!(!a.active());
    }

    #[test]
    fn a_spring_that_never_rests_still_lands() {
        let mut a = ZoomAnim::default();
        a.start(0.5, 1.0, (10.0, 20.0));
        let v = run(&mut a, Spring { k: 50.0, c: 0.0 }, 1600.0);
        assert_eq!(*v.last().unwrap(), 1.0);
        assert!(!a.active());
    }

    #[test]
    fn a_running_zoom_says_where_it_is_headed() {
        let s = ViewerCfg::default().zoom();
        let mut a = ZoomAnim::default();
        assert_eq!(a.target(), None);
        a.start(0.5, 1.0, (10.0, 20.0));
        assert_eq!(a.target(), Some(1.0));
        run(&mut a, s, 1600.0);
        assert_eq!(a.target(), None, "landed");
        a.start(1.0, 2.0, (10.0, 20.0));
        a.cancel();
        assert_eq!(a.target(), None, "stopped");
    }

    #[test]
    fn cancel_stops_it_where_it_is() {
        let s = ViewerCfg::default().zoom();
        let mut a = ZoomAnim::default();
        a.start(0.5, 1.0, (10.0, 20.0));
        assert!(a.tick(8.0, s).is_some());
        a.cancel();
        assert!(!a.active());
        assert!(a.tick(8.0, s).is_none());
    }
}

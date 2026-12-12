//! Motion primitives: springs, coasting, the detent curve and the rubber band.
use super::Ms;

/// Longest integration substep, in seconds.
const SUBSTEP: f64 = 0.002;

pub fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// `px` rounded to whole device pixels at `scale` device px per px. A `scale` under 1 (or NaN) counts as 1.
pub fn snap_px(px: f64, scale: f64) -> f64 {
    let scale = scale.max(1.0);
    (px * scale).round() / scale
}

/// Damped spring toward a target: a = k (target - x) - c v. Substepped semi-implicit Euler (2 ms).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Spring {
    pub k: f64,
    pub c: f64,
}

impl Spring {
    pub fn step(&self, x: &mut f64, v: &mut f64, target: f64, dt_ms: Ms) {
        let mut left = dt_ms / 1000.0;
        while left > 0.0 {
            let h = left.min(SUBSTEP);
            let a = self.k * (target - *x) - self.c * *v;
            *v += a * h;
            *x += *v * h;
            left -= h;
        }
    }
}

/// Free coasting: velocity decays exponentially (`friction` per second) with an optional weak pull (`k`) to a target.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Coast {
    pub friction: f64,
    pub k: f64,
}

impl Coast {
    pub fn step(&self, x: &mut f64, v: &mut f64, target: f64, dt_ms: Ms) {
        let mut left = dt_ms / 1000.0;
        while left > 0.0 {
            let h = left.min(SUBSTEP);
            *v += self.k * (target - *x) * h;
            *v *= (-self.friction * h).exp();
            *x += *v * h;
            left -= h;
        }
    }
}

/// Finger travel -> effective pull. Below `thr` px the movement is resisted (`give` effective px per finger px);
/// past it the movement tracks at `gain`. Continuous at `thr`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Detent {
    pub thr: f64,
    pub give: f64,
    pub gain: f64,
}

impl Detent {
    pub fn shape(&self, t: f64) -> f64 {
        let t = t.max(0.0);
        if t < self.thr {
            t * self.give
        } else {
            self.thr * self.give + (t - self.thr) * self.gain
        }
    }

    pub fn unshape(&self, e: f64) -> f64 {
        let e = e.max(0.0);
        if e <= self.thr * self.give {
            e / self.give.max(0.02)
        } else {
            self.thr + (e - self.thr * self.give) / self.gain.max(0.1)
        }
    }
}

/// Rubber-band shape and spring-back (the values come from `[edge]` in the config; `Default` lives in `config.rs`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct BandParams {
    /// The stretch never reaches this, px.
    pub cap: f64,
    /// Stiffness coefficient of the stretch curve.
    pub coef: f64,
    /// Spring-back stiffness and damping.
    pub stiffness: f64,
    pub damping: f64,
}

impl BandParams {
    pub fn rubber(&self, x: f64) -> f64 {
        if x > 0.0 {
            self.cap * (1.0 - 1.0 / ((x * self.coef) / self.cap + 1.0))
        } else {
            0.0
        }
    }
}

/// Rubber band: an accumulated pull `acc` shown as a capped stretch, springing back to 0 on release.
#[derive(Clone, Debug, Default)]
pub struct Band {
    pub acc: f64,
    pub springing: bool,
    sx: f64,
    sv: f64,
    pub stretch: f64,
    pub params: BandParams,
}

impl Band {
    pub fn new(params: BandParams) -> Self {
        Band { params, ..Band::default() }
    }

    pub fn set(&mut self, acc: f64) {
        self.acc = acc.max(0.0);
        self.stretch = self.params.rubber(self.acc);
    }

    pub fn release(&mut self) {
        if self.acc > 0.0 && !self.springing {
            self.springing = true;
            self.sx = self.params.rubber(self.acc);
            self.sv = 0.0;
        }
    }

    /// Back to rest (the params stay).
    pub fn clear(&mut self) {
        *self = Band::new(self.params);
    }

    /// Finger resumes during spring-back: continue from the current stretch. Returns the accumulated pull to continue from.
    pub fn regrab(&mut self) -> f64 {
        let BandParams { cap, coef, .. } = self.params;
        let y = self.sx.min(cap - 1.0);
        self.acc = (cap / coef) * (1.0 / (1.0 - y / cap) - 1.0);
        self.springing = false;
        self.stretch = y;
        self.acc
    }

    pub fn tick(&mut self, dt_ms: Ms) {
        if self.springing {
            Spring { k: self.params.stiffness, c: self.params.damping }.step(&mut self.sx, &mut self.sv, 0.0, dt_ms);
            if self.sx < 0.0 {
                self.sx = 0.0;
                self.sv = 0.0;
            }
            if self.sx < 0.08 && self.sv.abs() < 2.0 {
                self.clear();
                return;
            }
            self.stretch = self.sx;
        } else {
            self.stretch = self.params.rubber(self.acc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detent_shape_unshape_roundtrip() {
        let d = Detent { thr: 25.0, give: 0.35, gain: 1.4 };
        for t in [0.0, 10.0, 25.0, 60.0, 150.0] {
            assert!((d.unshape(d.shape(t)) - t).abs() < 1e-6, "t={t}");
        }
        assert_eq!(d.shape(25.0), 25.0 * 0.35);
        assert_eq!(d.shape(35.0), 25.0 * 0.35 + 14.0);
    }

    #[test]
    fn spring_settles_to_target() {
        let s = Spring { k: 220.0, c: 29.0 };
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..250 {
            s.step(&mut x, &mut v, 1.0, 8.0);
        }
        assert!((x - 1.0).abs() < 1e-3 && v.abs() < 1e-2, "x={x} v={v}");
    }

    #[test]
    fn band_rubber_is_capped_at_70() {
        let p = BandParams::default();
        assert_eq!(p.cap, 70.0);
        assert!(p.rubber(1e6) < 70.0);
        assert_eq!(p.rubber(0.0), 0.0);
        let mut last = 0.0;
        for x in (1..2000).map(|i| i as f64) {
            let r = p.rubber(x);
            assert!(r > last);
            last = r;
        }
    }

    #[test]
    fn band_springs_back_and_regrab_continues() {
        let mut b = Band::default();
        b.set(100.0);
        let stretch = b.stretch;
        b.release();
        assert!(b.springing);
        let acc = b.regrab();
        assert!((acc - 100.0).abs() < 1e-6 && (b.stretch - stretch).abs() < 1e-6);
        b.release();
        for _ in 0..400 {
            b.tick(8.0);
        }
        assert!(!b.springing && b.acc == 0.0 && b.stretch == 0.0);
    }

    #[test]
    fn band_params_are_used_and_survive_clear() {
        let stiff = BandParams { cap: 40.0, coef: 1.0, stiffness: 400.0, damping: 40.0 };
        let mut b = Band::new(stiff);
        b.set(1e6);
        assert!(b.stretch < 40.0 && b.stretch > 39.0);
        b.clear();
        assert_eq!(b.params, stiff);
    }

    #[test]
    fn snap_px_rounds_to_device_pixels() {
        assert_eq!(snap_px(100.26, 2.0), 100.5);
        assert_eq!(snap_px(100.24, 2.0), 100.0);
        assert_eq!(snap_px(7.4, 1.0), 7.0);
        assert_eq!(snap_px(7.4, 1.5), 11.0 / 1.5);
        assert_eq!(snap_px(7.4, 0.0), 7.0, "a scale under 1 counts as 1");
        assert_eq!(snap_px(7.4, f64::NAN), 7.0, "NaN counts as 1");
    }

    #[test]
    fn coast_decays_toward_target() {
        let c = Coast { friction: 29.0, k: 220.0 };
        let (mut x, mut v) = (0.0, 0.0);
        for _ in 0..250 {
            c.step(&mut x, &mut v, 1.0, 8.0);
        }
        assert!((x - 1.0).abs() < 0.05);
    }
}

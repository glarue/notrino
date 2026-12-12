//! Where the picture sits in the viewer window, and how it zooms and pans: pure maths, no Slint or OS calls.
//!
//! Zoom's unit is screen (device) pixels per picture pixel, so 1.0 is actual pixels and a picture's size in
//! points is `px * zoom / scale`. The window's frame is in placement units (points on macOS).
use crate::placement::Rect;

/// The share of the work area a freshly opened picture fills at most, per side.
pub const FIT: f64 = 0.85;
/// The smallest the window opens, in points.
pub const MIN_WINDOW: (f64, f64) = (320.0, 200.0);
/// The largest zoom for a picture that fits in one texture.
pub const MAX_ZOOM: f64 = 8.0;
/// The longest side one texture can hold, in device pixels.
pub const MAX_TEXTURE: u32 = 16_384;
/// ⌘+ and ⌘− double and halve the zoom.
pub const STEP: f64 = 2.0;

const EPS: f64 = 1e-9;

fn sane_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

fn sane_px(px: (u32, u32)) -> (f64, f64) {
    (f64::from(px.0.max(1)), f64::from(px.1.max(1)))
}

/// The zoom that shows the whole picture within `FIT` of `work`, never above actual pixels.
pub fn fitted_zoom(px: (u32, u32), work: Rect, scale: f64) -> f64 {
    let scale = sane_scale(scale);
    let (pw, ph) = sane_px(px);
    let by_w = FIT * f64::from(work.w.max(1)) * scale / pw;
    let by_h = FIT * f64::from(work.h.max(1)) * scale / ph;
    by_w.min(by_h).min(1.0)
}

/// 8, or `MAX_TEXTURE / longest side` for a picture longer than one texture.
pub fn max_zoom(px: (u32, u32)) -> f64 {
    let (pw, ph) = sane_px(px);
    let longest = pw.max(ph);
    if longest > f64::from(MAX_TEXTURE) {
        f64::from(MAX_TEXTURE) / longest
    } else {
        MAX_ZOOM
    }
}

/// A zoom step: toward a bigger or a smaller picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    In,
    Out,
}

/// The picture's zoom and pan inside its window.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    px: (f64, f64),
    scale: f64,
    frame: Rect,
    fitted: f64,
    max: f64,
    zoom: f64,
    origin: (f64, f64),
}

/// `origin` along one axis, held so the picture covers the window, or centered when it is no bigger.
fn clamp_axis(origin: f64, window: f64, size: f64) -> f64 {
    if size <= window {
        (window - size) / 2.0
    } else {
        origin.clamp(window - size, 0.0)
    }
}

impl View {
    /// Opens fitted, in a window centered in `work`.
    pub fn new(px: (u32, u32), work: Rect, scale: f64) -> View {
        let scale = sane_scale(scale);
        let fitted = fitted_zoom(px, work, scale);
        let (pw, ph) = sane_px(px);
        let w = (pw * fitted / scale).max(MIN_WINDOW.0).min(f64::from(work.w)).round() as i32;
        let h = (ph * fitted / scale).max(MIN_WINDOW.1).min(f64::from(work.h)).round() as i32;
        let frame = Rect { x: work.x + (work.w - w) / 2, y: work.y + (work.h - h) / 2, w, h };
        let mut view = View {
            px: (pw, ph),
            scale,
            frame,
            fitted,
            max: max_zoom(px).max(fitted),
            zoom: fitted,
            origin: (0.0, 0.0),
        };
        view.clamp_pan();
        view
    }

    /// The window, in placement units.
    pub fn frame(&self) -> Rect {
        self.frame
    }

    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    pub fn fitted(&self) -> f64 {
        self.fitted
    }

    /// Actual pixels, or the most the picture can zoom if that is less: `min(1.0, max())`.
    pub fn actual(&self) -> f64 {
        self.max.min(1.0)
    }

    /// `max_zoom` for the picture, never below `fitted()`.
    pub fn max(&self) -> f64 {
        self.max
    }

    /// The picture, in points.
    pub fn size(&self) -> (f64, f64) {
        (self.px.0 * self.zoom / self.scale, self.px.1 * self.zoom / self.scale)
    }

    /// The picture's top-left in the window, in points.
    pub fn origin(&self) -> (f64, f64) {
        self.origin
    }

    /// The window's middle, in points.
    pub fn center(&self) -> (f64, f64) {
        (f64::from(self.frame.w) / 2.0, f64::from(self.frame.h) / 2.0)
    }

    /// Zooms to `zoom` (held in `fitted()..=max()`), keeping the picture's point under `at` there, then clamps the pan.
    pub fn set_zoom(&mut self, zoom: f64, at: (f64, f64)) {
        let (w0, h0) = self.size();
        let (fx, fy) = ((at.0 - self.origin.0) / w0, (at.1 - self.origin.1) / h0);
        self.zoom = zoom.clamp(self.fitted, self.max);
        let (w1, h1) = self.size();
        self.origin = (at.0 - fx * w1, at.1 - fy * h1);
        self.clamp_pan();
    }

    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        self.origin = (self.origin.0 + dx, self.origin.1 + dy);
        self.clamp_pan();
    }

    /// Where a click goes: `actual()` from fitted, else `fitted()`. `None` when fitted already is actual.
    pub fn click_target(&self) -> Option<f64> {
        if (self.zoom - self.fitted).abs() < EPS {
            ((self.actual() - self.fitted).abs() >= EPS).then(|| self.actual())
        } else {
            Some(self.fitted)
        }
    }

    /// The zoom a ⌘+ or ⌘− goes to: doubled or halved, stopping on `actual()` and held in `fitted()..=max()`.
    pub fn step_target(&self, s: Step) -> f64 {
        self.step_target_from(self.zoom, s)
    }

    /// As `step_target`, from `zoom` rather than the zoom now (where a running zoom is headed).
    pub fn step_target_from(&self, zoom: f64, s: Step) -> f64 {
        let actual = self.actual();
        let target = match s {
            Step::In if zoom < actual - EPS && zoom * STEP > actual => actual,
            Step::In => zoom * STEP,
            Step::Out if zoom > actual + EPS && zoom / STEP < actual => actual,
            Step::Out => zoom / STEP,
        };
        target.clamp(self.fitted, self.max)
    }

    /// The size of the copy shown at fit, device px: `px * fitted()`, rounded, at least 1, whatever the zoom is now. Never
    /// above the picture's own size, as `fitted()` is never above 1.
    pub fn fit_px(&self) -> (u32, u32) {
        ((self.px.0 * self.fitted).round().max(1.0) as u32, (self.px.1 * self.fitted).round().max(1.0) as u32)
    }

    /// The fit copy is smaller than the picture can be shown: a zoom past fit draws the full picture.
    pub fn needs_full(&self) -> bool {
        self.fitted < self.actual() - EPS
    }

    /// The zoom is at fit.
    pub fn at_fit(&self) -> bool {
        (self.zoom - self.fitted).abs() < EPS
    }

    fn clamp_pan(&mut self) {
        let (w, h) = self.size();
        self.origin = (
            clamp_axis(self.origin.0, f64::from(self.frame.w), w),
            clamp_axis(self.origin.1, f64::from(self.frame.h), h),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0, y: 25, w: 1600, h: 1000 };

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    fn near2(a: (f64, f64), b: (f64, f64)) {
        near(a.0, b.0);
        near(a.1, b.1);
    }

    fn big() -> View {
        View::new((5440, 3400), WORK, 2.0)
    }

    fn tall() -> View {
        View::new((1000, 20000), WORK, 1.0)
    }

    #[test]
    fn fitted_is_85_percent_of_the_work_area_at_both_scales() {
        near(fitted_zoom((5440, 3400), WORK, 2.0), 0.5);
        assert_eq!(big().frame(), r(120, 100, 1360, 850));
        near(fitted_zoom((5440, 3400), WORK, 1.0), 0.25);
        assert_eq!(View::new((5440, 3400), WORK, 1.0).frame(), r(120, 100, 1360, 850));
    }

    #[test]
    fn a_picture_is_never_shown_above_actual_pixels() {
        near(fitted_zoom((800, 600), WORK, 1.0), 1.0);
        near(fitted_zoom((800, 600), WORK, 2.0), 1.0);
        assert_eq!(View::new((800, 600), WORK, 1.0).frame(), r(400, 225, 800, 600));
        assert_eq!(View::new((800, 600), WORK, 2.0).frame(), r(600, 375, 400, 300));
    }

    #[test]
    fn a_small_picture_is_centered_in_the_minimum_window() {
        let v = View::new((100, 50), WORK, 1.0);
        assert_eq!(v.frame(), r(640, 425, 320, 200));
        near2(v.size(), (100.0, 50.0));
        near2(v.origin(), (110.0, 75.0));
    }

    #[test]
    fn a_tall_picture_fits_by_its_height() {
        let v = tall();
        near(v.fitted(), 0.0425);
        assert_eq!(v.frame(), r(640, 100, 320, 850));
        near2(v.origin(), (138.75, 0.0));
    }

    #[test]
    fn degenerate_sizes_still_give_a_finite_frame() {
        let v = View::new((0, 0), WORK, 1.0);
        assert!(v.zoom().is_finite() && v.zoom() > 0.0);
        assert_eq!(v.frame(), r(640, 425, 320, 200));
        for scale in [0.0, f64::NAN] {
            let v = View::new((800, 600), WORK, scale);
            assert!(v.zoom().is_finite() && v.zoom() > 0.0);
        }
        let small = r(0, 0, 300, 150);
        assert_eq!(View::new((100, 50), small, 1.0).frame(), small);
    }

    #[test]
    fn the_zoom_stops_at_8x_or_at_one_texture() {
        near(max_zoom((4000, 3000)), 8.0);
        near(max_zoom((16384, 100)), 8.0);
        near(max_zoom((1000, 20000)), 0.8192);
        near(tall().actual(), 0.8192);
    }

    #[test]
    fn a_click_switches_fitted_and_actual_keeping_the_spot() {
        let mut v = big();
        assert_eq!(v.click_target(), Some(1.0));
        v.set_zoom(1.0, (340.0, 212.5));
        near2(v.size(), (2720.0, 1700.0));
        near2(v.origin(), (-340.0, -212.5));
        assert_eq!(v.click_target(), Some(0.5));
        v.set_zoom(3.0, (340.0, 212.5));
        assert_eq!(v.click_target(), Some(0.5));
        v.set_zoom(0.5, (340.0, 212.5));
        near2(v.origin(), (0.0, 0.0));
        assert_eq!(View::new((800, 600), WORK, 1.0).click_target(), None);
        assert_eq!(tall().click_target(), Some(0.8192));
    }

    #[test]
    fn steps_double_and_halve_and_stop_on_actual_and_at_the_ends() {
        let mut v = big();
        for want in [1.0, 2.0, 4.0, 8.0, 8.0] {
            let z = v.step_target(Step::In);
            near(z, want);
            v.set_zoom(z, v.center());
        }
        for want in [4.0, 2.0, 1.0, 0.5, 0.5] {
            let z = v.step_target(Step::Out);
            near(z, want);
            v.set_zoom(z, v.center());
        }
        v.set_zoom(0.7, v.center());
        near(v.step_target(Step::In), 1.0);
        near(v.step_target(Step::Out), 0.5);
        v.set_zoom(1.5, v.center());
        near(v.step_target(Step::Out), 1.0);
        let mut t = tall();
        for want in [0.085, 0.17, 0.34, 0.68, 0.8192] {
            let z = t.step_target(Step::In);
            near(z, want);
            t.set_zoom(z, t.center());
        }
    }

    #[test]
    fn a_step_from_another_zoom_doubles_and_halves_that_one() {
        let v = big();
        near(v.step_target_from(1.0, Step::In), 2.0);
        near(v.step_target_from(0.7, Step::In), 1.0);
        near(v.step_target_from(2.0, Step::Out), 1.0);
        near(v.step_target_from(1.0, Step::Out), 0.5);
        near(v.step_target_from(8.0, Step::In), 8.0);
        near(v.step_target_from(0.5, Step::Out), 0.5);
        near(v.step_target_from(v.zoom(), Step::In), v.step_target(Step::In));
    }

    #[test]
    fn zooming_out_pulls_the_picture_back_inside_the_edges() {
        let mut v = big();
        v.set_zoom(1.0, (0.0, 0.0));
        v.pan_by(-9999.0, -9999.0);
        near2(v.origin(), (-1360.0, -850.0));
        v.set_zoom(0.75, (0.0, 0.0));
        near2(v.size(), (2040.0, 1275.0));
        near2(v.origin(), (-680.0, -425.0));
    }

    #[test]
    fn panning_stays_within_the_edges_and_a_smaller_side_stays_centered() {
        let mut v = big();
        v.set_zoom(1.0, (340.0, 212.5));
        v.pan_by(1000.0, 1000.0);
        near2(v.origin(), (0.0, 0.0));
        v.pan_by(-5000.0, -5000.0);
        near2(v.origin(), (-1360.0, -850.0));
        let mut f = big();
        f.pan_by(50.0, 50.0);
        near2(f.origin(), (0.0, 0.0));
        let mut s = View::new((100, 50), WORK, 1.0);
        s.set_zoom(2.0, s.center());
        near2(s.origin(), (60.0, 50.0));
        s.pan_by(30.0, 30.0);
        near2(s.origin(), (60.0, 50.0));
        s.set_zoom(4.0, s.center());
        s.pan_by(-500.0, 30.0);
        near2(s.origin(), (-80.0, 0.0));
    }

    #[test]
    fn the_fit_copy_is_the_picture_at_the_fitted_zoom_never_above_its_own_size() {
        let mut v = big();
        assert_eq!(v.fit_px(), (2720, 1700));
        assert!(v.at_fit());
        assert!(v.needs_full());
        v.set_zoom(1.0, v.center());
        assert_eq!(v.fit_px(), (2720, 1700), "whatever the zoom now");
        assert!(!v.at_fit());
        let small = View::new((800, 600), WORK, 2.0);
        assert_eq!(small.fit_px(), (800, 600));
        assert!(!small.needs_full(), "the fit copy is the whole picture");
        assert!(tall().needs_full());
        assert_eq!(View::new((0, 0), WORK, 1.0).fit_px(), (1, 1));
    }
}

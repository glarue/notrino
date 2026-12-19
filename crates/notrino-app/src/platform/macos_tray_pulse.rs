//! The menu-bar icon's pulse for a plain save (macOS): a small green dot over the mark's own dot, faded in and out by
//! Core Animation on a layer of the status item's button.
use std::cell::OnceCell;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAppearanceCustomization, NSColor};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{ns_string, NSArray, NSNumber, NSString};
use objc2_quartz_core::{kCAAnimationDiscrete, CAKeyframeAnimation, CALayer, CAMediaTiming, CATransaction};
use tray_icon::TrayIcon;

use crate::toast::{Pulse, PULSE_MS};

/// The dot's diameter, in points.
const DOT_PT: f64 = 5.0;

/// Where the mark's dot sits in the menu-bar image, as fractions of its width and height from the top left: the bottom
/// vertex, where the diagonal meets the right stem, at (72, 80) in the mark's viewBox (`ui/brand/mark-light.svg`;
/// `vertex_in_mark` in `docs/brand/tracks.json`). The menu-bar template (`docs/brand/notrino-menubar-template.svg`,
/// viewBox "9 7 84 84") draws it at ((72 − 9) / 84, (80 − 7) / 84): (33, 38.2) px in `assets/menubar-icon-44.rgba`.
const DOT_IN_IMAGE: (f64, f64) = ((72.0 - 9.0) / 84.0, (80.0 - 7.0) / 84.0);

/// The pulse's animation key on the dot.
fn key() -> &'static NSString {
    ns_string!("notrino.pulse")
}

/// The dot's opacity over one pulse: `values` at `times` (fractions of `PULSE_MS`), stepped (`discrete`) or faded
/// between.
struct Keyframes {
    values: &'static [f64],
    times: &'static [f64],
    discrete: bool,
}

/// The pulse's keyframes: it fades in, holds and fades out; under Reduce Motion it shows at once for the whole time
/// instead. Either way the dot's own opacity, 0, shows once the animation ends. A discrete animation holds each value
/// from its key time to the next, so its one value has two.
fn keyframes(reduce: bool) -> Keyframes {
    if reduce {
        Keyframes { values: &[1.0], times: &[0.0, 1.0], discrete: true }
    } else {
        Keyframes { values: &[0.0, 1.0, 1.0, 0.0], times: &[0.0, 0.2, 0.55, 1.0], discrete: false }
    }
}

/// Where the dot's center goes in the button's own coordinates (`flipped`: y grows down), over the mark's dot in an
/// image of `image` points the button draws in `rect` (`NSCell::imageRectForBounds`): centered there, and scaled down
/// to fit if it must, as a button's image is.
fn dot_center(rect: CGRect, image: CGSize, flipped: bool) -> CGPoint {
    let s = (rect.size.width / image.width).min(rect.size.height / image.height).min(1.0);
    let (w, h) = (image.width * s, image.height * s);
    let x0 = rect.origin.x + (rect.size.width - w) / 2.0;
    let y0 = rect.origin.y + (rect.size.height - h) / 2.0;
    let (fx, fy) = DOT_IN_IMAGE;
    CGPoint::new(x0 + w * fx, if flipped { y0 + h * fy } else { y0 + h * (1.0 - fy) })
}

/// The icon's pulse: a round green layer, 5 pt across and clear at rest, put on the status item's button at each play
/// (the status item is made again when the icon is switched back on, and the button widens while a line shows).
pub struct TrayPulse {
    tray: TrayIcon,
    dot: Retained<CALayer>,
    /// Reduce Motion as the app has it, read at each play.
    reduce: Box<dyn Fn() -> bool>,
    mtm: MainThreadMarker,
}

impl TrayPulse {
    /// The pulse for `tray`'s icon, stepping instead of fading while `reduce` says so. `None` off the main thread.
    pub fn new(tray: &TrayIcon, reduce: impl Fn() -> bool + 'static) -> Option<TrayPulse> {
        let mtm = MainThreadMarker::new()?;
        let dot = CALayer::new();
        dot.setBounds(CGRect::new(CGPoint::ZERO, CGSize::new(DOT_PT, DOT_PT)));
        dot.setCornerRadius(DOT_PT / 2.0);
        dot.setOpacity(0.0);
        Some(TrayPulse { tray: tray.clone(), dot, reduce: Box::new(reduce), mtm })
    }

    /// Puts the dot on the icon's button, over the mark's dot where the button draws its image now, in the system green
    /// for the menu bar's appearance. False when there is no button or image (the icon is switched off).
    fn place(&self) -> bool {
        let Some(button) = self.tray.ns_status_item().and_then(|item| item.button(self.mtm)) else { return false };
        button.setWantsLayer(true);
        let (Some(layer), Some(cell), Some(image)) = (button.layer(), button.cell(), button.image()) else { return false };
        let at = dot_center(cell.imageRectForBounds(button.bounds()), image.size(), button.isFlipped());
        let green = OnceCell::new();
        let resolve = block2::StackBlock::new(|| {
            let _ = green.set(NSColor::systemGreenColor().CGColor());
        });
        button.effectiveAppearance().performAsCurrentDrawingAppearance(&resolve);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        layer.addSublayer(&self.dot); // on top, moved from an earlier button's layer if need be
        self.dot.setPosition(button.convertPointToLayer(at));
        self.dot.setBackgroundColor(green.get().map(|c| &**c));
        CATransaction::commit();
        true
    }
}

impl Pulse for TrayPulse {
    fn play(&self) {
        self.dot.removeAnimationForKey(key());
        if !self.place() {
            return;
        }
        let k = keyframes((self.reduce)());
        let anim = CAKeyframeAnimation::animationWithKeyPath(Some(ns_string!("opacity")));
        let values: Vec<Retained<NSNumber>> = k.values.iter().map(|&v| NSNumber::new_f64(v)).collect();
        let objects: Vec<&AnyObject> = values.iter().map(|v| -> &AnyObject { v }).collect();
        // SAFETY: `opacity` takes numbers.
        unsafe { anim.setValues(Some(&NSArray::from_slice(&objects))) };
        let times: Vec<Retained<NSNumber>> = k.times.iter().map(|&t| NSNumber::new_f64(t)).collect();
        anim.setKeyTimes(Some(&NSArray::from_retained_slice(&times)));
        if k.discrete {
            // SAFETY: Core Animation's calculation-mode constants are immutable `NSString`s, valid for the process.
            anim.setCalculationMode(unsafe { kCAAnimationDiscrete });
        }
        anim.setDuration(Duration::from_millis(PULSE_MS).as_secs_f64());
        self.dot.addAnimation_forKey(&anim, Some(key()));
    }

    fn stop(&self) {
        self.dot.removeAnimationForKey(key());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: CGPoint, b: (f64, f64)) -> bool {
        (a.x - b.0).abs() < 1e-9 && (a.y - b.1).abs() < 1e-9
    }

    /// The image drawn at its size in its rect: the dot's center is its fraction of the image from the top left, with y
    /// counted up from the bottom unless the button is flipped.
    #[test]
    fn the_dot_sits_over_the_marks_dot() {
        let rect = CGRect::new(CGPoint::new(4.0, 1.0), CGSize::new(22.0, 22.0));
        let image = CGSize::new(22.0, 22.0);
        let (x, down) = (4.0 + 22.0 * 63.0 / 84.0, 22.0 * 73.0 / 84.0);
        assert!(near(dot_center(rect, image, true), (x, 1.0 + down)));
        assert!(near(dot_center(rect, image, false), (x, 1.0 + 22.0 - down)));
    }

    /// A rect wider than the image (a title beside it, or padding) centers it; a smaller one scales it down to fit.
    #[test]
    fn the_dot_follows_where_the_image_is_drawn() {
        let image = CGSize::new(22.0, 22.0);
        let wide = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(30.0, 24.0));
        let drawn = dot_center(CGRect::new(CGPoint::new(4.0, 1.0), image), image, true);
        assert!(near(dot_center(wide, image, true), (drawn.x, drawn.y)));
        let small = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(11.0, 16.0));
        assert!(near(dot_center(small, image, true), (11.0 * 63.0 / 84.0, 2.5 + 11.0 * 73.0 / 84.0)));
    }

    /// `DOT_IN_IMAGE` is where the embedded menu-bar image draws the vertex: the drawing's lowest row is the bottom of
    /// the strokes' round end there (5.2 px wide, so 2.6 px below it), centered under it.
    #[test]
    fn the_dot_matches_the_menu_bar_image() {
        const PX: usize = 44;
        let rgba = include_bytes!("../../../notrino/assets/menubar-icon-44.rgba");
        let alpha = |x: usize, y: usize| f64::from(rgba[(y * PX + x) * 4 + 3]);
        let bottom = (0..PX).rev().find(|&y| (0..PX).any(|x| alpha(x, y) > 0.0)).unwrap();
        let (vx, vy) = (DOT_IN_IMAGE.0 * PX as f64, DOT_IN_IMAGE.1 * PX as f64);
        assert_eq!(bottom, (vy + 10.0 * PX as f64 / 84.0 / 2.0).floor() as usize, "the round end below the vertex");
        let weight: f64 = (0..PX).map(|x| alpha(x, bottom)).sum();
        let cx = (0..PX).map(|x| (x as f64 + 0.5) * alpha(x, bottom)).sum::<f64>() / weight;
        assert!((cx - vx).abs() < 0.1, "centered under the vertex: {cx} vs {vx}");
    }

    #[test]
    fn a_pulse_fades_in_holds_and_fades_out() {
        let k = keyframes(false);
        assert_eq!((k.values, k.times, k.discrete), (&[0.0, 1.0, 1.0, 0.0][..], &[0.0, 0.2, 0.55, 1.0][..], false));
    }

    /// Under Reduce Motion the dot shows whole for the pulse's time, then its own opacity (0) again.
    #[test]
    fn under_reduce_motion_the_dot_shows_without_fading() {
        let k = keyframes(true);
        assert!(k.discrete);
        assert_eq!((k.values, k.times), (&[1.0][..], &[0.0, 1.0][..]), "one value, held from 0 to 1");
    }
}

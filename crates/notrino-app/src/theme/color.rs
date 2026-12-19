//! Color math: sRGB mixing/compositing, WCAG contrast, OKLab/OKLCH.
//! Components are gamma-encoded sRGB as f64 in 0..=1.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

pub const WHITE: Rgba = Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
pub const BLACK: Rgba = Rgba { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

fn lin(c: f64) -> f64 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn delin(c: f64) -> f64 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

fn byte(c: f64) -> u8 {
    (c * 255.0).round().clamp(0.0, 255.0) as u8
}

/// How far outside 0..=1 a linear channel may sit and still count as in gamut.
const GAMUT_EPS: f64 = 1e-6;

/// Above the OKLCH chroma of every sRGB color (the most is about 0.32), so bisecting from it loses nothing.
const CHROMA_CAP: f64 = 0.5;

/// Linear-light sRGB channels of an OKLCH color (h in degrees), unclamped.
fn oklch_to_linear(l: f64, c: f64, h: f64) -> [f64; 3] {
    let (aa, bb) = (c * h.to_radians().cos(), c * h.to_radians().sin());
    let l_ = (l + 0.3963377774 * aa + 0.2158037573 * bb).powi(3);
    let m_ = (l - 0.1055613458 * aa - 0.0638541728 * bb).powi(3);
    let s_ = (l - 0.0894841775 * aa - 1.2914855480 * bb).powi(3);
    [
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.7076147010 * s_,
    ]
}

impl Rgba {
    /// Parse `#rgb`, `#rrggbb` or `#rrggbbaa`; the `#` is optional.
    pub fn hex(s: &str) -> Option<Rgba> {
        let s = s.strip_prefix('#').unwrap_or(s);
        if !s.is_ascii() || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let nib = |i: usize| u8::from_str_radix(&s[i..i + 1], 16).ok().map(|n| n * 17);
        let pair = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
        let (r, g, b, a) = match s.len() {
            3 => (nib(0)?, nib(1)?, nib(2)?, 255),
            6 => (pair(0)?, pair(2)?, pair(4)?, 255),
            8 => (pair(0)?, pair(2)?, pair(4)?, pair(6)?),
            _ => return None,
        };
        let f = |v: u8| f64::from(v) / 255.0;
        Some(Rgba { r: f(r), g: f(g), b: f(b), a: f(a) })
    }

    /// `#rrggbb`, or `#rrggbbaa` when alpha is below 0.999.
    pub fn to_hex(self) -> String {
        let (r, g, b) = (byte(self.r), byte(self.g), byte(self.b));
        if self.a < 0.999 {
            format!("#{r:02x}{g:02x}{b:02x}{:02x}", byte(self.a))
        } else {
            format!("#{r:02x}{g:02x}{b:02x}")
        }
    }

    /// Hue 0-360, saturation and lightness 0-100 (alpha dropped).
    pub fn to_hsl(self) -> (f64, f64, f64) {
        let (max, min) = (self.r.max(self.g).max(self.b), self.r.min(self.g).min(self.b));
        let (l, d) = ((max + min) / 2.0, max - min);
        if d < 1e-12 {
            return (0.0, 0.0, l * 100.0);
        }
        let s = d / (1.0 - (2.0 * l - 1.0).abs());
        let h = if max == self.r {
            ((self.g - self.b) / d).rem_euclid(6.0)
        } else if max == self.g {
            (self.b - self.r) / d + 2.0
        } else {
            (self.r - self.g) / d + 4.0
        };
        (h * 60.0, s * 100.0, l * 100.0)
    }

    /// Opaque color from hue 0-360 (wraps), saturation and lightness 0-100 (clamped).
    pub fn from_hsl(h: f64, s: f64, l: f64) -> Rgba {
        let (s, l) = (s.clamp(0.0, 100.0) / 100.0, l.clamp(0.0, 100.0) / 100.0);
        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        Rgba::from_hue(h, c, l - c / 2.0)
    }

    /// Opaque color from hue 0-360 (wraps), saturation and value (brightness) 0-100 (clamped).
    pub fn from_hsv(h: f64, s: f64, v: f64) -> Rgba {
        let (s, v) = (s.clamp(0.0, 100.0) / 100.0, v.clamp(0.0, 100.0) / 100.0);
        let c = v * s;
        Rgba::from_hue(h, c, v - c)
    }

    /// Opaque color of hue `h` (degrees, wraps) and chroma `c`, every channel raised by `m`.
    fn from_hue(h: f64, c: f64, m: f64) -> Rgba {
        let h = h.rem_euclid(360.0) / 60.0;
        let x = c * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        Rgba { r: r + m, g: g + m, b: b + m, a: 1.0 }
    }

    pub fn with_alpha(self, a: f64) -> Rgba {
        Rgba { a, ..self }
    }

    /// `self + (to - self) * t` per channel, keeping self's alpha.
    pub fn mix(self, to: Rgba, t: f64) -> Rgba {
        let m = |c: f64, d: f64| c + (d - c) * t;
        Rgba { r: m(self.r, to.r), g: m(self.g, to.g), b: m(self.b, to.b), a: self.a }
    }

    /// Source-over: `self` composited on `under`.
    pub fn over(self, under: Rgba) -> Rgba {
        let m = |c: f64, d: f64| c * self.a + d * (1.0 - self.a);
        Rgba {
            r: m(self.r, under.r),
            g: m(self.g, under.g),
            b: m(self.b, under.b),
            a: self.a + under.a * (1.0 - self.a),
        }
    }

    /// WCAG 2.x relative luminance.
    pub fn luminance(self) -> f64 {
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG 2.x contrast ratio (1..=21), order-independent.
    pub fn contrast(self, other: Rgba) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    fn to_oklab(self) -> (f64, f64, f64) {
        let (r, g, b) = (lin(self.r), lin(self.g), lin(self.b));
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        (
            0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
        )
    }

    /// (L, C, h) with h in degrees, 0..360.
    pub fn to_oklch(self) -> (f64, f64, f64) {
        let (l, a, b) = self.to_oklab();
        (l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0))
    }

    /// Out-of-gamut channels are clamped to 0..=1.
    pub fn from_oklch(l: f64, c: f64, h: f64, a: f64) -> Rgba {
        let [r, g, b] = oklch_to_linear(l, c, h).map(|v| delin(v.clamp(0.0, 1.0)));
        Rgba { r, g, b, a }
    }

    /// Lightness clamped to 0..=1 and hue kept, with chroma lowered by bisection (24 steps) until the color is in
    /// sRGB. `from_oklch` instead clamps the channels, which shifts the hue. NaN lightness or chroma counts as 0, as
    /// does a non-finite hue.
    pub fn oklch_in_gamut(l: f64, c: f64, h: f64, a: f64) -> Rgba {
        let z = |v: f64| if v.is_nan() { 0.0 } else { v };
        let (l, c) = (z(l).clamp(0.0, 1.0), z(c).clamp(0.0, CHROMA_CAP));
        let h = if h.is_finite() { h } else { 0.0 };
        let fits = |c: f64| oklch_to_linear(l, c, h).iter().all(|v| (-GAMUT_EPS..=1.0 + GAMUT_EPS).contains(v));
        let c = if fits(c) {
            c
        } else {
            let (mut lo, mut hi) = (0.0, c);
            for _ in 0..24 {
                let mid = (lo + hi) / 2.0;
                if fits(mid) { lo = mid } else { hi = mid }
            }
            lo
        };
        Rgba::from_oklch(l, c, h, a)
    }

    /// r, g and b rounded to 8 bits, as the screen shows them; alpha unchanged.
    pub fn snapped(self) -> Rgba {
        let s = |v: f64| f64::from(byte(v)) / 255.0;
        Rgba { r: s(self.r), g: s(self.g), b: s(self.b), a: self.a }
    }

    /// Usable whatever it held: a non-finite component becomes 0, then every component, alpha included, is
    /// clamped to 0..=1.
    pub fn sanitized(self) -> Rgba {
        let s = |v: f64| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        Rgba { r: s(self.r), g: s(self.g), b: s(self.b), a: s(self.a) }
    }

    /// Euclidean distance in OKLab.
    pub fn delta_e(self, other: Rgba) -> f64 {
        let (a, b) = (self.to_oklab(), other.to_oklab());
        ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2) + (a.2 - b.2).powi(2)).sqrt()
    }

    /// Red, green, blue and alpha, each rounded to 8 bits.
    pub fn to_rgba8(self) -> [u8; 4] {
        [byte(self.r), byte(self.g), byte(self.b), byte(self.a)]
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hsl_round_trips() {
        for h in ["#adb9c5", "#fcbf49", "#1a1b1b", "#ffffff"] {
            let c = Rgba::hex(h).unwrap();
            let (a, b, l) = c.to_hsl();
            assert_eq!(Rgba::from_hsl(a, b, l).to_hex(), h);
        }
        assert_eq!(Rgba::from_hsl(0.0, 100.0, 50.0).to_hex(), "#ff0000");
    }

    use super::*;

    #[test] fn hex_parses_and_round_trips() {
        assert_eq!(Rgba::hex("#fcbf4947").unwrap().to_hex(), "#fcbf4947");
        assert_eq!(Rgba::hex("abc").unwrap().to_hex(), "#aabbcc");
        assert_eq!(Rgba::hex("#1A1B1B").unwrap().to_hex(), "#1a1b1b");
        for bad in ["", "#12345", "#ggg", "#1234567890"] { assert!(Rgba::hex(bad).is_none(), "{bad}"); }
    }
    #[test] fn contrast_is_wcag() {
        assert!((WHITE.contrast(BLACK) - 21.0).abs() < 1e-9);
        assert!((BLACK.contrast(WHITE) - 21.0).abs() < 1e-9);
    }
    #[test] fn over_and_mix() {
        assert_eq!(WHITE.with_alpha(0.5).over(BLACK).to_hex(), "#808080");
        assert_eq!(BLACK.mix(WHITE, 0.25).to_hex(), "#404040");
    }
    #[test] fn oklch_round_trips_palette_colors() {
        for h in ["#1a1b1b", "#dcdee0", "#7da2c9", "#b39edc", "#eaebed", "#adb9c5", "#cdc7dc", "#f2f3f5", "#212223", "#38444f", "#665f75", "#c58799", "#6bbbb4", "#221d18", "#e5e1d9", "#ad9a8c", "#caaca7", "#5caeb2", "#d793b3", "#fcbf49"] {
            let c = Rgba::hex(h).unwrap(); let (l, ch, hue) = c.to_oklch();
            assert_eq!(Rgba::from_oklch(l, ch, hue, 1.0).to_hex(), h, "{h}");
        }
        let (l, c, _) = WHITE.to_oklch(); assert!((l - 1.0).abs() < 1e-3 && c < 1e-3);
    }
    #[test] fn delta_e_is_zero_for_equal() { let c = Rgba::hex("#7da2c9").unwrap(); assert!(c.delta_e(c) < 1e-12); }
    #[test] fn in_gamut_keeps_the_hue() {
        let c = Rgba::oklch_in_gamut(0.9, 0.4, 30.0, 1.0);
        assert!([c.r, c.g, c.b].iter().all(|v| (0.0..=1.0).contains(v)));
        assert!((c.to_oklch().2 - 30.0).abs() < 1.0, "{}", c.to_oklch().2);
    }
    #[test] fn snapped_rounds_the_color_not_the_alpha() {
        let c = Rgba { r: 0.5004, g: 0.2, b: 0.9999, a: 0.3 }.snapped();
        assert_eq!((c.to_hex(), c.a), ("#8033ff4d".into(), 0.3));
        assert_eq!(c.r, 128.0 / 255.0);
    }
    #[test] fn sanitized_makes_any_value_usable() {
        let c = Rgba { r: f64::NAN, g: f64::INFINITY, b: -1.0, a: 2.0 }.sanitized();
        assert_eq!((c.r, c.g, c.b, c.a), (0.0, 0.0, 0.0, 1.0));
    }
    #[test]
    fn to_rgba8_is_red_green_blue_alpha() {
        assert_eq!(Rgba { r: 1.0, g: 0.0, b: 1.0, a: 0.0 }.to_rgba8(), [255, 0, 255, 0]);
    }
}

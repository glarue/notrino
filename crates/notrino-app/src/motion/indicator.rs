//! The hairline "keep going" indicator on the hinge between list and editor (spec 4.7).
//! Line length = pull progress; releasable = a chevron at the center (^ open, v close). Only the "gap" pair with cut ends
//! and pixel snapping. State machine + geometry only: the caller draws `Ink`. All time is [`Ms`], passed in.
use super::config::{ArmCurve, ArmLine, ChevronCap, IndicatorCfg, OpenChevron, Pattern, WinkCurve};
use super::edge::Dir;
use super::prim::{ease_out_cubic, snap_px, Spring};
use super::scroll::Pull;
use super::Ms;

/// Longest tick step, ms (a long hide must not spin the springs).
const MAX_DT: Ms = 50.0;
/// Fill below which a retracted line is considered gone.
const GONE_F: f64 = 0.02;
/// The chevron is drawn once it is this far stroked on.
const CHEV_MIN_ARM: f64 = 0.01;
/// The close line is replaced by the chevron once armed this far.
const LINE_MIN_ARM: f64 = 0.01;
/// A chasing arm value this close to its target lands on it.
const ARM_LAND: f64 = 0.01;
/// The shortest dash pitch, logical px: a mistyped `chevron_px` or `gap_spacing_px` cannot ask for hundreds of pieces.
const MIN_PITCH: f64 = 8.0;

/// A line piece, logical px: x from the card's left edge, y relative to the hinge center line.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct InkRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub a: f64,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Chevron {
    pub visible: bool,
    /// +1 = ^ (open), -1 = v (close).
    pub dir: i8,
    /// Fraction of each leg drawn (open: strokes on from the apex; close: always 1).
    pub len_frac: f64,
    pub angle_deg: f64,
    /// Upward offset, logical px (open commit lift).
    pub lift_px: f64,
    /// Stroke, logical px. Under `stroke_grows` a folding v grows to it from the line's stroke as it arms.
    pub stroke: f64,
    pub alpha: f64,
    /// Flat stroke ends (`chevron_cap = "butt"`): the flat v is exactly `chevron_px` wide.
    pub butt: bool,
    /// The vertex point is drawn (`vertex`): while the pull is armed, its commit is winking or a cancelled armed pull
    /// steps out (`cancel_exit`), on and off with the haptic, through the exit's half step.
    pub dot: bool,
    /// The apex's y relative to the hinge center, logical px, up is negative: where the point sits (0 without `vertex`).
    pub apex_y: f64,
    /// The point's diameter, logical px, in whole device px (0 without `vertex`).
    pub dot_px: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Ink {
    /// Line pieces, in x order. A solid line has at most three (the open Keystone: left flank, center bar, right
    /// flank). Under `pattern = "dash"` they are cut down to the dashes, a piece per dash: up to 2 × N + 1 dashes (27
    /// at the defaults), so 2 × N + 2 pieces under a stroked open ^, which splits the center dash in two.
    pub rects: Vec<InkRect>,
    pub chevron: Chevron,
    /// Fire a haptic tick this frame.
    pub haptic: bool,
}

pub struct Indicator {
    cfg: IndicatorCfg,
    last: Option<Ms>,
    f: f64,
    fv: f64,
    p: f64,
    dir: i8,
    arm_raw: f64,
    arm: f64,
    armed: bool,
    prev_armed: bool,
    armed_ui: bool,
    commit: bool,
    commit_t: Ms,
    wink: f64,
    alpha: f64,
    exit_t: Ms,
    haptic_now: bool,
    /// The last tick had a live pull (armed, not springing).
    live: bool,
    /// A cancelled armed pull is stepping out where it stands (`cancel_exit`).
    bail: bool,
    /// Reduce Motion: `arm_line = "part"` draws as `"fade"`, and `"tear"` cuts every dash at once.
    reduce: bool,
}

impl Indicator {
    /// Runs `cfg.resolved()`.
    pub fn new(cfg: &IndicatorCfg) -> Self {
        Self::at_rest(cfg.resolved())
    }

    fn at_rest(cfg: IndicatorCfg) -> Self {
        Indicator {
            cfg,
            last: None,
            f: 0.0,
            fv: 0.0,
            p: 0.0,
            dir: 1,
            arm_raw: 0.0,
            arm: 0.0,
            armed: false,
            prev_armed: false,
            armed_ui: false,
            commit: false,
            commit_t: 0.0,
            wink: 0.0,
            alpha: 0.0,
            exit_t: 0.0,
            haptic_now: false,
            live: false,
            bail: false,
            reduce: false,
        }
    }

    /// Runs `cfg.resolved()` from the next tick on; the motion carries on from where it is.
    pub fn set_config(&mut self, cfg: &IndicatorCfg) {
        self.cfg = cfg.resolved();
    }

    /// Reduce Motion: Shutter's line fades on arm instead of parting, and Dash's dashes cut out together.
    /// `reset` and `set_config` keep it.
    pub fn set_reduce(&mut self, on: bool) {
        self.reduce = on;
    }

    pub fn reset(&mut self) {
        let reduce = self.reduce;
        *self = Self::at_rest(std::mem::take(&mut self.cfg));
        self.reduce = reduce;
    }

    /// Advance to `now`. `pull` is the live edge pull (None when none). `committed_now`: the caller just drained
    /// `Event::Opened` / `Event::Closed`. Returns true while it still needs frames.
    pub fn tick(&mut self, now: Ms, pull: Option<&Pull>, committed_now: bool) -> bool {
        let c = &self.cfg;
        let dt = self.last.map_or(0.0, |l| (now - l).clamp(0.0, MAX_DT));
        self.last = Some(now);
        self.haptic_now = false;

        let live = pull.filter(|p| p.armed && !p.springing);
        let active = live.is_some();
        if let Some(p) = live {
            if self.commit {
                // a new pull while the last commit was still winking out
                self.commit = false;
                self.wink = 0.0;
            }
            self.bail = false;
            self.dir = if p.dir == Dir::Open { 1 } else { -1 };
            self.p = p.progress.min(1.2);
            self.armed = p.releasable;
            if self.armed != self.prev_armed {
                self.haptic_now = c.haptic;
                self.prev_armed = self.armed;
            }
        } else {
            self.prev_armed = false;
        }
        if committed_now && !self.commit {
            self.commit = true;
            self.commit_t = now;
            self.bail = false;
            if c.commit_arms && self.alpha > 0.0 {
                // a commit no frame saw armed still ends on the chevron
                self.armed = true;
                self.p = 1.0;
            }
        } else if c.cancel_exit && self.live && !active && self.armed && !self.commit {
            // an armed pull ended without a commit: step out where it stands, no un-arm
            self.bail = true;
        }

        // arm (chevron stroke-on); held while bailing
        self.armed_ui = self.armed && (active || self.commit || self.bail);
        if !self.bail {
            match c.arm_curve() {
                ArmCurve::Ramp => {
                    let step = dt / c.arm_ms.max(10.0);
                    self.arm_raw = (self.arm_raw + if self.armed_ui { step } else { -step }).clamp(0.0, 1.0);
                    self.arm = ease_out_cubic(self.arm_raw);
                }
                ArmCurve::Chase => {
                    let target = if self.armed_ui { 1.0 } else { 0.0 };
                    let tau = c.arm_ms.max(10.0) / 4.0;
                    self.arm += (target - self.arm) * (1.0 - (-dt / tau).exp());
                    if (target - self.arm).abs() <= ARM_LAND {
                        self.arm = target;
                    }
                    // so a switch to the ramp continues from the drawn value
                    self.arm_raw = 1.0 - (1.0 - self.arm).cbrt();
                }
            }
        }

        // fill chase
        let ft = if let Some(p) = live {
            let mut t = 1.0 - (1.0 - self.p.min(1.0)).powf(c.ease_exponent.max(0.1));
            if p.hold < 1.0 {
                t *= c.hold_floor + (1.0 - c.hold_floor) * p.hold; // complete only when truly releasable
            }
            t
        } else if self.commit {
            1.0
        } else {
            0.0
        };
        // the follow spring while a finger is down, the retract spring otherwise; the leash only under a finger
        let (k, d) = if active { (c.follow_stiffness, c.follow_damping) } else { c.retract() };
        Spring { k, c: d }.step(&mut self.f, &mut self.fv, ft, dt);
        if active && c.follow_max_lag < 1.0 {
            // max/min, not clamp: clamp panics on a NaN bound. `resolved()` keeps `hold_floor` a number, so the target
            // is one too; this is defense in depth
            self.f = self.f.max(ft - c.follow_max_lag).min(ft + c.follow_max_lag);
        }
        self.f = self.f.clamp(0.0, 1.0);

        self.wink = if self.commit { ((now - self.commit_t) / c.wink_ms.max(1.0)).clamp(0.0, 1.0) } else { 0.0 };

        // cut mode: appears at once; stepped disappearance 1 -> 0.5 -> 0
        let exiting = if active {
            false
        } else if self.bail {
            true
        } else if self.commit {
            self.wink >= 1.0
        } else {
            self.f <= GONE_F && self.alpha > 0.0
        };
        if active {
            self.alpha = 1.0;
            self.exit_t = 0.0;
        } else if exiting {
            self.exit_t += dt;
            self.alpha = if self.exit_t < c.exit_ms / 2.0 { 0.5 } else { 0.0 };
        } else if self.alpha > 0.0 {
            self.alpha = 1.0;
            self.exit_t = 0.0;
        }
        if self.alpha <= 0.0 {
            self.commit = false;
            self.bail = false;
            self.wink = 0.0;
            self.exit_t = 0.0;
            if !active {
                self.f = 0.0;
                self.fv = 0.0;
                self.arm_raw = 0.0;
                self.arm = 0.0;
                self.armed = false;
            }
        }
        self.live = active;
        self.alpha > 0.0 || (ft - self.f).abs() > 0.003
    }

    /// Geometry for a card `card_w` logical px wide at `scale` device px per logical px.
    pub fn ink(&self, card_w: f64, scale: f64) -> Ink {
        let c = &self.cfg;
        let scale = scale.max(1.0);
        let snap = c.snap_px;
        let q = |v: f64| if snap { snap_px(v, scale) } else { v };
        let dash = c.pattern() == Pattern::Dash;
        // `cut` (today) gives a leaving line the armed weight and removes the close line; `fade` keeps the line at its
        // own weight and never cuts it; `part` is `fade` with ends that run instead of fading (`fade` under Reduce Motion)
        // `tear` is `fade` with dashes that cut out one by one instead of fading (`fade` on a solid line)
        let line = match c.arm_line() {
            ArmLine::Part if self.reduce => ArmLine::Fade,
            ArmLine::Tear if !dash => ArmLine::Fade,
            m => m,
        };
        let (fade, part) = (line != ArmLine::Cut, line == ArmLine::Part);
        let tear = line == ArmLine::Tear;
        let (armed, weight_arm) = if fade { (false, 0.0) } else { (self.armed_ui, self.arm) };
        let th_phys = if snap {
            (if armed { c.armed_thickness } else { c.thickness }).round().max(1.0)
        } else {
            ((c.thickness + (c.armed_thickness - c.thickness) * weight_arm) * scale).max(1.0)
        };
        let th = th_phys / scale;
        let yoff = if snap { -(th_phys / 2.0).floor() / scale } else { -th / 2.0 };
        let ink_a =
            if snap { if armed { c.armed_alpha } else { c.alpha } } else { c.alpha + (c.armed_alpha - c.alpha) * weight_arm };
        let (f, arm, open) = (self.f, self.arm, self.dir > 0);
        // Keystone: the open ^ is the line's center piece folding up, not a caret stroked on from its apex
        let fold = open && c.open_chevron() == OpenChevron::Fold;
        let mut a = self.alpha * ink_a;
        if c.enter_p > 0.0 {
            // the line comes up as the finger works through the detent
            a *= (f / c.enter_p).clamp(0.0, 1.0);
        }
        // a leaving line fades with the arm, or keeps its alpha and runs each end `x` to `to` (`part`), or keeps its
        // alpha and its ends while the dash pass below drops whole dashes (`tear`)
        let a_line = if part || tear { a } else { a * (1.0 - arm) };
        let run = |x: f64, to: f64| if part { x + (to - x) * arm } else { x };
        let cx = card_w / 2.0;

        let mut rects = Vec::new();
        if self.alpha > 0.0 {
            let max_w = q(c.max_width_fraction * card_w);
            let seg = |x0: f64, x1: f64, a: f64| InkRect { x: x0, y: yoff, w: (x1 - x0).max(0.0), h: th, a };
            if open {
                let half = max_w / 2.0 * f;
                // the gap follows the pull; under `gap_retracts` a released line closes it on the way back, never
                // first widening to a fill that ran ahead of the pull (`ease_exponent > 1`)
                let gp = self.p.min(1.0);
                let gp = if c.gap_retracts && !self.live && !self.commit { f.min(gp) } else { gp };
                // under `dash` the dashes are the gap and the cuts, so the flanks run to the bar's edges
                let gfrac =
                    if dash { 0.0 } else { ((gp - c.gap_start_p) / (1.0 - c.gap_start_p).max(0.01)).clamp(0.0, 1.0) };
                // the flanks' inner ends: the gap's edges, or (Keystone) the far sides of the cuts around the bar
                let hb = (c.chevron_px / 2.0).min(half);
                let (li, ri) = if fold {
                    let cut = c.gap_spacing_px * gfrac;
                    (cx - hb - cut, cx + hb + cut)
                } else {
                    let g = (c.chevron_px + 2.0 * c.gap_spacing_px) * gfrac;
                    (cx - g / 2.0, cx + g / 2.0)
                };
                let (lo, ro) = (cx - half, cx + half);
                let (l0, l1, r0, r1) = (q(lo), q(run(li, lo)), q(run(ri, ro)), q(ro));
                if l1 - l0 > 0.0 {
                    rects.push(seg(l0, l1, a_line));
                }
                if fold && arm <= CHEV_MIN_ARM {
                    // the bar, until the ^ folds up out of it
                    let (b0, b1) = (q(cx - hb), q(cx + hb));
                    if b1 - b0 > 0.0 {
                        rects.push(seg(b0, b1, a_line));
                    }
                }
                if r1 - r0 > 0.0 {
                    rects.push(seg(r0, r1, a_line));
                }
            } else if fade {
                // drawn at every arm value; once the v is drawn, two stubs that stop short of it (`part`: their outer
                // ends run in to it)
                let w = max_w - (max_w - c.chevron_px) * f;
                let (lo, ro) = (cx - w / 2.0, cx + w / 2.0);
                if arm <= CHEV_MIN_ARM {
                    rects.push(seg(q(lo), q(ro), a_line));
                } else {
                    let (li, ri) = (cx - c.chevron_px / 2.0, cx + c.chevron_px / 2.0);
                    let (l0, l1, r0, r1) = (q(run(lo, li)), q(li), q(ri), q(run(ro, ri)));
                    if l1 - l0 > 0.0 {
                        rects.push(seg(l0, l1, a_line));
                    }
                    if r1 - r0 > 0.0 {
                        rects.push(seg(r0, r1, a_line));
                    }
                }
            } else if arm < LINE_MIN_ARM {
                let w = max_w - (max_w - c.chevron_px) * f;
                rects.push(seg(q(cx - w / 2.0), q(cx + w / 2.0), a));
            }
        }

        if dash {
            // Dash: each piece is cut down to the dashes it overlaps. Dash k, |k| <= n, covers cx + k × pitch ± hb.
            // The pitch is at least MIN_PITCH and n counts only to the card's edge (a dash past it can't be seen), so
            // the count is bounded whatever the sizes.
            let max_w = q(c.max_width_fraction * card_w);
            let hb = c.chevron_px / 2.0;
            let pitch = (c.chevron_px + c.gap_spacing_px).max(MIN_PITCH);
            let n = ((max_w.min(card_w) / 2.0 - hb) / pitch).floor().max(0.0);
            // Dash 0 is the chevron's bar, drawn until the chevron takes its place. `tear`: dash k cuts out as the arm
            // passes its turn, open from the center out, close from the outside in, under Reduce Motion all at once
            let shown = |k: i64| {
                let k = k.unsigned_abs() as f64;
                if k == 0.0 || (tear && self.reduce) {
                    arm <= CHEV_MIN_ARM
                } else if !tear {
                    true
                } else if open {
                    arm < k / n
                } else {
                    arm < 1.0 - (k - 1.0) / n
                }
            };
            let pieces = std::mem::take(&mut rects);
            // a widthless dash (`chevron_px <= 0`) or a NaN or infinite size draws no dashes; a negative `hb` would also
            // push n past the card's edge
            if hb > 0.0 && hb.is_finite() && pitch.is_finite() {
                for r in pieces {
                    let (x0, x1) = (r.x, r.x + r.w);
                    // a piece of an infinite line (a hand-edited `max_width_fraction`) has no ends to cut down
                    if !(x0.is_finite() && x1.is_finite()) {
                        continue;
                    }
                    // only the dashes this piece can overlap
                    let k0 = ((x0 - cx - hb) / pitch).floor().max(-n) as i64;
                    let k1 = ((x1 - cx + hb) / pitch).ceil().min(n) as i64;
                    for k in k0..=k1 {
                        let d = cx + k as f64 * pitch;
                        let (o0, o1) = (q(x0.max(d - hb)), q(x1.min(d + hb)));
                        if shown(k) && o0.is_finite() && o1.is_finite() && o1 - o0 > 0.0 {
                            rects.push(InkRect { x: o0, w: o1 - o0, ..r });
                        }
                    }
                }
            }
        }

        // the commit's lift (open) and fold (close)
        let wink = match c.wink_curve() {
            WinkCurve::Linear => self.wink,
            WinkCurve::Ease => ease_out_cubic(self.wink),
        };
        let keep = 1.0 - wink;
        let dir: i8 = if open { 1 } else { -1 };
        let len_frac = if open && !fold { arm } else { 1.0 };
        let angle_deg = if fold {
            c.chevron_angle_deg * arm
        } else if open {
            c.chevron_angle_deg
        } else {
            c.chevron_angle_deg * arm * keep
        };
        let lift_px = if open { q(c.lift_px * wink) } else { 0.0 };
        // a chevron folding up from flat grows from the line's stroke to its own, in whole device px
        let stroke = if c.stroke_grows && (!open || fold) {
            snap_px((c.thickness + (c.chevron_thickness_px - c.thickness) * arm) / scale, scale)
        } else {
            c.chevron_thickness_px / scale
        };
        // the point sits where the drawn chevron's apex is (`ui/history.slint`'s Path), 1.33 × its full stroke across;
        // without `vertex` there is no point, and today's chevron keeps its fields
        let (apex_y, dot_px) = if c.vertex {
            let rise = (c.chevron_px / 2.0) * len_frac * angle_deg.to_radians().sin() / 2.0;
            (-(dir as f64) * rise - lift_px, snap_px(1.33 * c.chevron_thickness_px / scale, scale))
        } else {
            (0.0, 0.0)
        };
        let chevron = Chevron {
            visible: self.alpha > 0.002 && arm > CHEV_MIN_ARM,
            dir,
            len_frac,
            angle_deg,
            lift_px,
            stroke,
            alpha: self.alpha * c.armed_alpha * if open { 1.0 } else { 1.0 - c.fold_fade * wink },
            butt: c.chevron_cap() == ChevronCap::Butt,
            dot: c.vertex && self.armed_ui && self.alpha > 0.0,
            apex_y,
            dot_px,
        };
        Ink { rects, chevron, haptic: self.haptic_now }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::config::{former_preset, EdgeCfg, IndicatorCfg, PRESET_CUSTOM};
    use crate::motion::edge::Dir;
    use crate::motion::scroll::Pull;

    const W: f64 = 640.0;
    const F120: Ms = 1000.0 / 120.0;

    fn pull(dir: Dir, progress: f64, releasable: bool) -> Pull {
        Pull { dir, progress, armed: true, releasable, hold: 1.0, springing: false }
    }

    /// Step `ms` of 8 ms ticks from `*t`; returns the last busy.
    fn run(ind: &mut Indicator, t: &mut f64, ms: f64, p: Option<&Pull>, committed: bool) -> bool {
        let mut busy = false;
        let mut left = ms;
        let mut first = committed;
        while left > 0.0 {
            *t += 8.0;
            busy = ind.tick(*t, p, first);
            first = false;
            left -= 8.0;
        }
        busy
    }

    /// An indicator running today's keys (`custom` over the defaults), ticked once at 0.
    fn fresh() -> (Indicator, f64) {
        with("today")
    }

    /// The config under preset `name` ("shutter" | "dash"), or a former preset's `custom` config (`former_preset`).
    fn named(name: &str) -> IndicatorCfg {
        match name {
            "shutter" | "dash" => IndicatorCfg::default().with_preset(name),
            _ => former_preset(name),
        }
    }

    /// An indicator under `named(name)`, ticked once at 0.
    fn with(name: &str) -> (Indicator, f64) {
        under(&named(name))
    }

    /// An indicator under `cfg`, ticked once at 0.
    fn under(cfg: &IndicatorCfg) -> (Indicator, f64) {
        let mut i = Indicator::new(cfg);
        i.tick(0.0, None, false);
        (i, 0.0)
    }

    /// The pull of a finger `travel` px past the edge: the default detent over the 118 px commit distance.
    fn travel_pull(dir: Dir, travel: f64) -> Pull {
        let progress = (EdgeCfg::default().detent().shape(travel) / 118.0).min(1.2);
        pull(dir, progress, progress >= 1.0)
    }

    /// A finger moving at `speed` px/s, in F120 ticks: `frames` ticks, or with `None` up to the first releasable one.
    /// Each tick's `ink(W, 2.0)`.
    fn ramp(i: &mut Indicator, t: &mut f64, dir: Dir, speed: f64, frames: Option<usize>) -> Vec<Ink> {
        let mut inks = Vec::new();
        for k in 1.. {
            *t += F120;
            let p = travel_pull(dir, speed * k as f64 * F120 / 1000.0);
            i.tick(*t, Some(&p), false);
            inks.push(i.ink(W, 2.0));
            if frames.map_or(p.releasable, |n| k >= n) {
                break;
            }
        }
        inks
    }

    /// Right edge minus left edge of the drawn (a > 0) rects; 0 when none.
    fn span(ink: &Ink) -> f64 {
        let lit = || ink.rects.iter().filter(|r| r.a > 0.0);
        let l = lit().map(|r| r.x).fold(f64::INFINITY, f64::min);
        let r = lit().map(|r| r.x + r.w).fold(f64::NEG_INFINITY, f64::max);
        if l.is_finite() { r - l } else { 0.0 }
    }

    /// Nothing on screen: no drawn rect and no chevron.
    fn blank(ink: &Ink) -> bool {
        ink.rects.iter().all(|r| r.a == 0.0) && !ink.chevron.visible
    }

    /// `n` F120 ticks at `p`; each tick's chevron.
    fn chevrons(i: &mut Indicator, t: &mut f64, p: Option<&Pull>, n: usize) -> Vec<Chevron> {
        (0..n)
            .map(|_| {
                *t += F120;
                i.tick(*t, p, false);
                i.ink(W, 2.0).chevron
            })
            .collect()
    }

    /// A finger at `speed` px/s (as `ramp`) up to the first releasable F120 tick, then `n` more ticks at that pull.
    /// Each tick's `ink(W, scale)`, and the index of the arming tick.
    fn arm_then_hold(i: &mut Indicator, t: &mut f64, dir: Dir, speed: f64, n: usize, scale: f64) -> (Vec<Ink>, usize) {
        let mut inks = Vec::new();
        let armed = (1..)
            .map(|k| {
                let p = travel_pull(dir, speed * k as f64 * F120 / 1000.0);
                *t += F120;
                i.tick(*t, Some(&p), false);
                inks.push(i.ink(W, scale));
                p
            })
            .find(|p| p.releasable)
            .unwrap();
        let at = inks.len() - 1;
        for _ in 0..n {
            *t += F120;
            i.tick(*t, Some(&armed), false);
            inks.push(i.ink(W, scale));
        }
        (inks, at)
    }

    #[test]
    fn fill_equals_progress() {
        for p in [0.2, 0.5, 0.9] {
            let (mut i, mut t) = fresh();
            run(&mut i, &mut t, 500.0, Some(&pull(Dir::Open, p, false)), false);
            let ink = i.ink(W, 2.0);
            let total: f64 = ink.rects.iter().map(|r| r.w).sum();
            let (l, r) = (ink.rects.first().unwrap(), ink.rects.last().unwrap());
            let span = (r.x + r.w) - l.x;
            assert!((span - 0.85 * W * p).abs() <= 0.5 + 1e-9, "open span {span} vs {}", 0.85 * W * p);
            assert!(total <= span + 1e-9);
        }
        for p in [0.2, 0.5, 0.9] {
            let (mut i, mut t) = fresh();
            run(&mut i, &mut t, 500.0, Some(&pull(Dir::Close, p, false)), false);
            let ink = i.ink(W, 2.0);
            let maxw = 0.85 * W;
            let want = maxw - (maxw - 14.0) * p;
            assert_eq!(ink.rects.len(), 1);
            assert!((ink.rects[0].w - want).abs() <= 1.0, "close {} vs {want}", ink.rects[0].w);
        }
    }

    #[test]
    fn ends_are_pixel_snapped() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 500.0, Some(&pull(Dir::Open, 0.93, false)), false);
        let ink = i.ink(333.3, 2.0);
        assert_eq!(ink.rects.len(), 2);
        for r in &ink.rects {
            for v in [r.x, r.w, r.h] {
                assert!((v * 2.0 - (v * 2.0).round()).abs() < 1e-9, "{v}");
            }
        }
    }

    #[test]
    fn thickness_in_device_px() {
        for (scale, un, ar, ch) in [(2.0, 1.0, 1.5, 2.0), (1.0, 2.0, 3.0, 4.0)] {
            let (mut i, mut t) = fresh();
            run(&mut i, &mut t, 100.0, Some(&pull(Dir::Open, 0.5, false)), false);
            assert_eq!(i.ink(W, scale).rects[0].h, un);
            run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 1.0, true)), false);
            let ink = i.ink(W, scale);
            assert_eq!(ink.rects[0].h, ar);
            assert_eq!(ink.chevron.stroke, ch);
        }
    }

    #[test]
    fn gap_starts_at_075() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 500.0, Some(&pull(Dir::Open, 0.74, false)), false);
        let r = i.ink(W, 2.0).rects;
        assert!(r.len() == 1 || r[1].x - (r[0].x + r[0].w) == 0.0, "zero gap before 0.75");
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 500.0, Some(&pull(Dir::Open, 0.9, false)), false);
        let r = i.ink(W, 2.0).rects;
        assert_eq!(r.len(), 2);
        assert!(r[1].x - (r[0].x + r[0].w) > 0.0);
    }

    #[test]
    fn open_ends_on_lone_caret() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 1.0, true)), false);
        let ink = i.ink(W, 2.0);
        assert!(ink.rects.iter().all(|r| r.a == 0.0));
        assert!(ink.chevron.visible);
        assert_eq!(ink.chevron.dir, 1);
        assert_eq!(ink.chevron.len_frac, 1.0);
        assert!((ink.chevron.alpha - 0.9).abs() < 1e-9);
    }

    #[test]
    fn close_ends_on_lone_v() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 300.0, Some(&pull(Dir::Close, 1.0, true)), false);
        let ink = i.ink(W, 2.0);
        assert!(ink.rects.is_empty());
        assert!(ink.chevron.visible);
        assert_eq!(ink.chevron.dir, -1);
        assert_eq!(ink.chevron.len_frac, 1.0);
    }

    #[test]
    fn haptic_on_arm_and_disarm() {
        let (mut i, mut t) = fresh();
        let mut n = 0;
        let go = |i: &mut Indicator, t: &mut f64, p: &Pull, ms: f64| -> i32 {
            let mut n = 0;
            let mut left = ms;
            while left > 0.0 {
                *t += 8.0;
                i.tick(*t, Some(p), false);
                if i.ink(W, 2.0).haptic {
                    n += 1;
                }
                left -= 8.0;
            }
            n
        };
        n += go(&mut i, &mut t, &pull(Dir::Open, 0.8, false), 100.0);
        assert_eq!(n, 0);
        n += go(&mut i, &mut t, &pull(Dir::Open, 1.0, true), 100.0);
        assert_eq!(n, 1);
        n += go(&mut i, &mut t, &pull(Dir::Open, 1.0, false), 100.0);
        assert_eq!(n, 2);

        let cfg = IndicatorCfg { haptic: false, ..named("today") };
        let mut i = Indicator::new(&cfg);
        i.tick(0.0, None, false);
        let mut t = 0.0;
        let mut any = false;
        for _ in 0..20 {
            t += 8.0;
            i.tick(t, Some(&pull(Dir::Open, 1.0, true)), false);
            any |= i.ink(W, 2.0).haptic;
        }
        assert!(!any);
    }

    #[test]
    fn commit_then_stepped_exit() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 1.0, true)), false);
        let t0 = t;
        let mut lift_at_120 = 0.0;
        let mut seen_half = 0.0_f64;
        let mut seen_zero = false;
        let mut busy_end = true;
        let mut tt = t0;
        i.tick(tt + 1.0, None, true);
        let start = tt + 1.0;
        tt = start;
        while tt < start + 400.0 {
            tt += 1.0;
            busy_end = i.tick(tt, None, false);
            let ink = i.ink(W, 2.0);
            if (tt - start - 120.0).abs() < 0.5 {
                lift_at_120 = ink.chevron.lift_px;
            }
            let rel = ink.chevron.alpha / 0.9;
            if (rel - 0.5).abs() < 1e-9 {
                seen_half += 1.0;
            }
            if tt - start > 120.0 && rel == 0.0 {
                seen_zero = true;
            }
        }
        assert_eq!(lift_at_120, 3.0);
        assert!((seen_half - 30.0).abs() <= 2.0, "half-alpha for {seen_half} ms");
        assert!(seen_zero);
        assert!(!busy_end);
    }

    #[test]
    fn springback_retracts() {
        let (mut i, mut t) = fresh();
        run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, 0.6, false)), false);
        let mut last = i.ink(W, 2.0).rects.iter().map(|r| r.w).sum::<f64>();
        assert!(last > 0.0);
        let mut busy = true;
        for _ in 0..200 {
            t += 8.0;
            busy = i.tick(t, None, false);
            let ink = i.ink(W, 2.0);
            let w = ink.rects.iter().filter(|r| r.a > 0.0).map(|r| r.w).sum::<f64>();
            if ink.rects.iter().any(|r| r.a > 0.0) {
                assert!(w <= last + 1e-9, "{w} > {last}");
                last = w;
            }
        }
        assert!(!busy);
        assert!(i.ink(W, 2.0).rects.iter().all(|r| r.a == 0.0));
    }

    #[test]
    fn commit_after_live_releasable_pull_winks_with_chevron() {
        for (dir, d, check_lift) in [(Dir::Open, 1i8, true), (Dir::Close, -1i8, false)] {
            let (mut i, mut t) = fresh();
            run(&mut i, &mut t, 300.0, Some(&pull(dir, 1.0, true)), false);
            t += 8.0;
            i.tick(t, None, true);
            let mut max_lift: f64 = 0.0;
            let mut start_angle = None;
            for k in 0..14 {
                t += 8.0;
                i.tick(t, None, false);
                let ch = i.ink(W, 2.0).chevron;
                assert!(ch.visible && ch.dir == d, "chevron lost at step {k}");
                start_angle.get_or_insert(ch.angle_deg);
                max_lift = max_lift.max(ch.lift_px);
            }
            if check_lift {
                assert_eq!(max_lift, 3.0);
            } else {
                assert!(i.ink(W, 2.0).chevron.angle_deg < start_angle.unwrap());
            }
        }
    }

    #[test]
    fn the_fill_at_arm_today_split_and_leash() {
        let at_arm = |preset: &str, speed: f64| {
            let (mut i, mut t) = with(preset);
            span(ramp(&mut i, &mut t, Dir::Open, speed, None).last().unwrap()) / (0.85 * W)
        };
        for (speed, today, split) in [(300.0, 0.82..=0.85, 0.91..=0.94), (500.0, 0.69..=0.72, 0.84..=0.87)] {
            let (a, b) = (at_arm("today", speed), at_arm("tight-split", speed));
            assert!(today.contains(&a), "today at {speed} px/s: {a}");
            assert!(split.contains(&b), "tight-split at {speed} px/s: {b}");
        }
        for speed in [85.0, 300.0, 800.0] {
            let f = at_arm("tight-leash", speed);
            assert!(f >= 0.969, "tight-leash at {speed} px/s: {f}");
        }
    }

    #[test]
    fn a_flick_draws_little_on_a_spring_and_a_lot_on_the_leash() {
        let third = |preset: &str| {
            let (mut i, mut t) = with(preset);
            span(&ramp(&mut i, &mut t, Dir::Open, 5000.0, Some(3))[2])
        };
        let (today, split, leash) = (third("today"), third("tight-split"), third("tight-leash"));
        assert!((60.0..=90.0).contains(&today), "today {today}");
        assert!((160.0..=195.0).contains(&split), "tight-split {split}");
        assert!(leash >= 500.0, "tight-leash {leash}");
    }

    #[test]
    fn the_leash_never_overshoots() {
        let (mut i, mut t) = with("tight-leash");
        let at = |k: usize| travel_pull(Dir::Open, 300.0 * k as f64 * F120 / 1000.0);
        let inks = ramp(&mut i, &mut t, Dir::Open, 300.0, Some(25));
        let mut frames: Vec<(f64, Ink)> = inks.into_iter().enumerate().map(|(k, ink)| (at(k + 1).progress, ink)).collect();
        let last = at(25);
        for _ in 0..36 {
            t += F120;
            i.tick(t, Some(&last), false);
            frames.push((last.progress, i.ink(W, 2.0)));
        }
        for (k, (p, ink)) in frames.iter().enumerate() {
            assert!(span(ink) <= 0.85 * W * p + 0.5, "frame {k}: {} past {}", span(ink), 0.85 * W * p);
        }
        let (p, ink) = frames.last().unwrap();
        assert!((span(ink) - 0.85 * W * p).abs() <= 2.0, "settled at {} of {}", span(ink), 0.85 * W * p);
    }

    #[test]
    fn the_split_retracts_on_todays_spring() {
        let retract_ms = |preset: &str| {
            let (mut i, mut t) = with(preset);
            let p = pull(Dir::Open, 0.6, false);
            for _ in 0..48 {
                t += F120;
                i.tick(t, Some(&p), false);
            }
            let t0 = t;
            loop {
                t += F120;
                i.tick(t, None, false);
                if i.ink(W, 2.0).rects.iter().all(|r| r.a == 0.0) {
                    return t - t0;
                }
                assert!(t - t0 < 1000.0, "{preset} never retracts");
            }
        };
        let (today, split) = (retract_ms("today"), retract_ms("tight-split"));
        assert!((150.0..=200.0).contains(&today), "today {today} ms");
        assert!((150.0..=200.0).contains(&split), "tight-split {split} ms");
        assert!((today - split).abs() <= F120 + 1e-9, "today {today} ms, tight-split {split} ms");
    }

    #[test]
    fn arm_chases_and_lands() {
        let script = |preset: &str| {
            let (mut i, mut t) = with(preset);
            chevrons(&mut i, &mut t, Some(&pull(Dir::Open, 0.9, false)), 48);
            let armed = chevrons(&mut i, &mut t, Some(&pull(Dir::Open, 1.0, true)), 18);
            let disarmed = chevrons(&mut i, &mut t, Some(&pull(Dir::Open, 0.95, false)), 18);
            (armed, disarmed)
        };
        let (armed, disarmed) = script("tight-split");
        for (ticks, want) in [(1, 0.243), (3, 0.565), (10, 0.938)] {
            let got = armed[ticks - 1].len_frac;
            assert!((got - want).abs() <= 0.01, "after {ticks} ticks: {got}, want {want}");
        }
        assert_eq!(armed[17].len_frac, 1.0, "landed by 150 ms");
        assert!(disarmed[5].len_frac <= 0.25, "50 ms after the disarm: {}", disarmed[5].len_frac);
        assert!(!disarmed[17].visible, "gone by 150 ms after the disarm");

        let (_, disarmed) = script("today");
        assert!(disarmed[5].len_frac >= 0.9, "today, 50 ms after the disarm: {}", disarmed[5].len_frac);
    }

    #[test]
    fn a_cancelled_armed_pull_steps_out() {
        for dir in [Dir::Open, Dir::Close] {
            let springing = Pull { springing: true, ..pull(dir, 1.0, true) };
            for end in [None, Some(&springing)] {
                let (mut i, mut t) = with("tight-split");
                run(&mut i, &mut t, 300.0, Some(&pull(dir, 1.0, true)), false);
                let last = i.ink(W, 2.0).chevron;
                for k in 0..3 {
                    t += 8.0;
                    i.tick(t, end, false);
                    let ink = i.ink(W, 2.0);
                    let ch = ink.chevron;
                    assert!(ch.visible && (ch.alpha - 0.45).abs() < 1e-9, "{dir:?} {end:?} end+{}: {ch:?}", 8 * k);
                    let held = (ch.angle_deg, ch.len_frac) == (last.angle_deg, last.len_frac);
                    assert!(held, "{dir:?} {end:?} end+{}: {ch:?}, last armed {last:?}", 8 * k);
                    assert!(ink.rects.iter().all(|r| r.a == 0.0), "{dir:?} {end:?} end+{}: {:?}", 8 * k, ink.rects);
                }
                for k in 0..13 {
                    t += 8.0;
                    assert!(!i.tick(t, end, false), "{dir:?} {end:?} end+{} still busy", 24 + 8 * k);
                    assert!(blank(&i.ink(W, 2.0)), "{dir:?} {end:?} end+{} still drawn", 24 + 8 * k);
                }

                let (mut i, mut t) = with("today");
                run(&mut i, &mut t, 300.0, Some(&pull(dir, 1.0, true)), false);
                run(&mut i, &mut t, 100.0, end, false);
                let ch = i.ink(W, 2.0).chevron;
                assert!(ch.visible && (ch.alpha - 0.9).abs() < 1e-9, "today {dir:?} {end:?}: {ch:?}");
            }
        }
    }

    #[test]
    fn a_commit_never_seen_armed_still_ends_on_the_chevron() {
        for (dir, d) in [(Dir::Open, 1i8), (Dir::Close, -1i8)] {
            let script = |preset: &str| {
                let (mut i, mut t) = with(preset);
                run(&mut i, &mut t, 300.0, Some(&pull(dir, 0.93, false)), false);
                t += 8.0;
                i.tick(t, None, true);
                let mut chs = vec![i.ink(W, 2.0).chevron];
                for _ in 0..14 {
                    t += 8.0;
                    i.tick(t, None, false);
                    chs.push(i.ink(W, 2.0).chevron);
                }
                chs
            };
            let tight = script("tight-split");
            for (k, ch) in tight.iter().enumerate().skip(1) {
                assert!(ch.visible && ch.dir == d, "{dir:?}: chevron lost at tick {k}: {ch:?}");
            }
            if dir == Dir::Open {
                assert_eq!(tight.iter().map(|ch| ch.lift_px).fold(0.0, f64::max), 3.0);
            }
            assert!(script("today").iter().all(|ch| !ch.visible), "today {dir:?} shows a chevron");
        }
    }

    #[test]
    fn a_key_commit_shows_nothing() {
        let (mut i, _) = with("tight-split");
        i.tick(8.0, None, true);
        assert!(blank(&i.ink(W, 2.0)));
        assert!(!i.tick(16.0, None, false));
        assert!(blank(&i.ink(W, 2.0)));
    }

    #[test]
    fn a_config_swap_mid_gesture_is_continuous() {
        let today = named("today");
        let split = named("tight-split");
        let (mut i, mut t) = with("today");
        let p = pull(Dir::Open, 1.0, true);
        run(&mut i, &mut t, 40.0, Some(&p), false);
        let note = i.ink(W, 2.0).chevron.len_frac;
        assert!(note > 0.1 && note < 0.9, "mid-ramp: {note}");
        i.set_config(&split);
        let a = chevrons(&mut i, &mut t, Some(&p), 1)[0].len_frac;
        assert!(a > 0.0 && (a - note).abs() <= 0.3, "after the swap to tight-split: {a}, was {note}");
        i.set_config(&today);
        let b = chevrons(&mut i, &mut t, Some(&p), 1)[0].len_frac;
        assert!((b - note).abs() <= 0.3, "after the swap back: {b}, was {note}");
        let mut busy = true;
        for _ in 0..48 {
            t += F120;
            busy = i.tick(t, None, false);
        }
        assert!(!busy);
        assert!(blank(&i.ink(W, 2.0)));
    }

    #[test]
    fn nonsense_follow_values_still_settle() {
        let cfg = IndicatorCfg {
            preset: "custom".into(),
            follow_max_lag: 0.0,
            retract_stiffness: -5.0,
            enter_p: f64::NAN,
            ..IndicatorCfg::default()
        };
        let mut i = Indicator::new(&cfg);
        i.tick(0.0, None, false);
        let mut t = 0.0;
        let p = pull(Dir::Open, 0.6, false);
        for _ in 0..36 {
            t += F120;
            i.tick(t, Some(&p), false);
            assert!(i.f.is_finite());
        }
        let mut last = span(&i.ink(W, 2.0));
        assert!(last > 0.0);
        let mut busy = true;
        for _ in 0..48 {
            t += F120;
            busy = i.tick(t, None, false);
            assert!(i.f.is_finite());
            let s = span(&i.ink(W, 2.0));
            assert!(s <= last + 1e-9, "{s} > {last}");
            last = s;
        }
        assert!(!busy, "still busy 400 ms after the release");
        assert!(blank(&i.ink(W, 2.0)));
    }

    #[test]
    fn the_leash_survives_a_nan_target() {
        // defense in depth: `resolved()` keeps `hold_floor` a number, so the NaN goes in past it; with a rhythm hold
        // pending the fill's target is NaN under the leash, which must not panic
        let mut i = Indicator::new(&named("tight-leash"));
        i.cfg.hold_floor = f64::NAN;
        i.tick(0.0, None, false);
        let mut t = 0.0;
        let pending = Pull { hold: 0.4, ..pull(Dir::Open, 1.0, false) };
        for p in [Some(&pending), Some(&pull(Dir::Open, 0.9, false)), None] {
            for _ in 0..12 {
                t += F120;
                i.tick(t, p, false);
                i.ink(W, 2.0);
            }
        }
    }

    #[test]
    fn a_nan_hold_floor_still_settles() {
        for preset in ["today", "tight-leash"] {
            let cfg = IndicatorCfg { hold_floor: f64::NAN, ..named(preset) };
            let mut i = Indicator::new(&cfg);
            i.tick(0.0, None, false);
            let mut t = 0.0;
            run(&mut i, &mut t, 100.0, Some(&Pull { hold: 0.4, ..pull(Dir::Open, 1.0, false) }), false);
            assert!(span(&i.ink(W, 2.0)) > 0.0, "{preset}: no line during the hold");
            assert!(!run(&mut i, &mut t, 400.0, None, false), "{preset}: still busy 400 ms after the release");
            assert!(blank(&i.ink(W, 2.0)), "{preset}: still drawn");
        }
    }

    #[test]
    fn a_running_commit_is_never_bailed() {
        // the commit arrives on a live armed tick; the finger is gone on the next one
        for dir in [Dir::Open, Dir::Close] {
            let (mut i, mut t) = with("tight-split");
            let armed = pull(dir, 1.0, true);
            run(&mut i, &mut t, 300.0, Some(&armed), false);
            t += F120;
            i.tick(t, Some(&armed), true);
            // through the 120 ms wink
            for (k, ch) in chevrons(&mut i, &mut t, None, 14).iter().enumerate() {
                assert!(ch.visible && (ch.alpha - 0.9).abs() < 1e-9, "{dir:?} commit+{} ticks: {ch:?}", k + 1);
            }
        }
    }

    #[test]
    fn the_close_line_is_never_cut() {
        let (mut i, mut t) = with("tight-split");
        let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Close, 500.0, 18, 2.0);
        let ink = &inks[at];
        assert_eq!(ink.rects.len(), 2, "the arming frame: {:?}", ink.rects);
        for r in &ink.rects {
            assert!(r.a > 0.0 && r.a <= 0.55 && r.h == 1.0, "the arming frame: {r:?}");
        }
        let (l, r) = (ink.rects[0], ink.rects[1]);
        assert!(l.x + l.w <= W / 2.0 - 7.0 && r.x >= W / 2.0 + 7.0, "a stub crosses the v: {l:?} {r:?}");
        assert!(ink.chevron.visible && ink.chevron.butt, "{:?}", ink.chevron);
        let ink = inks.last().unwrap();
        assert!(ink.rects.iter().all(|r| r.a == 0.0 || r.w == 0.0), "150 ms armed: {:?}", ink.rects);
        assert_eq!(ink.chevron.angle_deg, 35.0);

        let (mut i, mut t) = with("today");
        let today = ramp(&mut i, &mut t, Dir::Close, 500.0, None);
        assert!(today.last().unwrap().rects.is_empty(), "today: {:?}", today.last().unwrap().rects);
    }

    #[test]
    fn a_close_disarm_has_no_pop() {
        // the drawn width of each frame: 14 px (the v) while no line is drawn
        let widths = |preset: &str| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 300.0, Some(&pull(Dir::Close, 1.0, true)), false);
            let drawn = |ink: &Ink| if ink.rects.iter().any(|r| r.a > 0.0) { span(ink) } else { 14.0 };
            let mut out = vec![drawn(&i.ink(W, 2.0))];
            // the finger backs off at 200 px/s
            for k in 1..=20 {
                t += F120;
                i.tick(t, Some(&pull(Dir::Close, 1.0 - 0.01977 * k as f64, false)), false);
                out.push(drawn(&i.ink(W, 2.0)));
            }
            out
        };
        let jump = |w: &[f64]| w.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0, f64::max);
        let (split, today) = (widths("tight-split"), widths("today"));
        assert!(jump(&split) <= 30.0, "tight-split: {split:?}");
        assert!(jump(&today) >= 80.0, "today: {today:?}");
    }

    #[test]
    fn the_leaving_line_keeps_its_weight() {
        let (mut i, mut t) = with("tight-split");
        let (inks, _) = arm_then_hold(&mut i, &mut t, Dir::Open, 300.0, 12, 2.0);
        for (k, ink) in inks.iter().enumerate() {
            for r in &ink.rects {
                assert!(r.h == 1.0 && r.a <= 0.55 + 1e-9, "tight-split frame {k}: {r:?}");
            }
        }
        let (mut i, mut t) = with("today");
        let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Open, 300.0, 12, 2.0);
        let rects = &inks[at].rects;
        assert!(!rects.is_empty() && rects.iter().all(|r| r.h == 1.5), "today's arming frame: {rects:?}");
    }

    #[test]
    fn the_close_stroke_grows_in_steps() {
        for scale in [2.0, 1.0] {
            let (mut i, mut t) = with("tight-split");
            let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Close, 500.0, 18, scale);
            let strokes: Vec<f64> = inks[at..].iter().map(|ink| ink.chevron.stroke * scale).collect();
            assert_eq!(strokes[0], 2.0, "x{scale}: {strokes:?}");
            assert!(strokes.iter().all(|s| [2.0, 3.0, 4.0].contains(s)), "x{scale}: {strokes:?}");
            assert!(strokes.windows(2).all(|s| s[1] >= s[0]), "x{scale}: {strokes:?}");
            assert_eq!(*strokes.last().unwrap(), 4.0, "x{scale}: {strokes:?}");

            let (mut i, mut t) = with("tight-split");
            let (inks, _) = arm_then_hold(&mut i, &mut t, Dir::Open, 300.0, 18, scale);
            for (k, ink) in inks.iter().enumerate() {
                assert_eq!(ink.chevron.stroke * scale, 4.0, "open x{scale} frame {k}: the stroked-on ^ grows");
            }
        }
    }

    #[test]
    fn the_wink_is_eased_and_the_fold_keeps_its_weight() {
        // armed 300 ms, the commit, then F120 ticks: [k] is k × 8.33 ms after the commit
        let wink = |preset: &str, dir: Dir| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 300.0, Some(&pull(dir, 1.0, true)), false);
            t += F120;
            i.tick(t, None, true);
            let mut chs = vec![i.ink(W, 2.0).chevron];
            chs.extend(chevrons(&mut i, &mut t, None, 30));
            chs
        };
        let split = wink("tight-split", Dir::Open);
        assert!(split[4].lift_px >= 2.0, "tight-split at 33 ms: {:?}", split[4]);
        let late: Vec<&Chevron> = split[9..].iter().filter(|ch| ch.visible).collect();
        assert!(!late.is_empty() && late.iter().all(|ch| ch.lift_px == 3.0), "tight-split from 75 ms: {late:?}");
        let today = wink("today", Dir::Open);
        assert_eq!((today[4].lift_px, today[13].lift_px), (1.0, 2.5), "today at 33 and 108 ms");

        let split = wink("tight-split", Dir::Close);
        let ch = split[7];
        assert!(ch.angle_deg <= 6.0 && (ch.alpha - 0.9).abs() < 1e-9, "tight-split at 58 ms: {ch:?}");
        // full weight through the fold, then the exit's half step, then gone
        let shown: Vec<f64> = split.iter().take_while(|ch| ch.visible).map(|ch| ch.alpha).collect();
        let step: Vec<f64> = shown.iter().copied().skip_while(|a| (a - 0.9).abs() < 1e-9).collect();
        assert!(shown.len() > 14, "tight-split: the v went during the fold: {shown:?}");
        assert!(step.len() == 3 && step.iter().all(|a| (a - 0.45).abs() < 1e-9), "tight-split: {shown:?}");
        assert!(split[shown.len()..].iter().all(|ch| !ch.visible), "tight-split: back after the exit");
        let ch = wink("today", Dir::Close)[7];
        assert!((17.0..=19.0).contains(&ch.angle_deg) && (0.44..=0.48).contains(&ch.alpha), "today at 58 ms: {ch:?}");
    }

    #[test]
    fn ink_arrives_with_the_pull() {
        let held = |preset: &str, progress: f64| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 300.0, Some(&pull(Dir::Close, progress, false)), false);
            i.ink(W, 2.0).rects
        };
        // 3 px of finger
        let nudge = held("tight-split", 0.0089);
        assert!(nudge.len() == 1 && nudge[0].w >= 535.0 && (0.056..=0.076).contains(&nudge[0].a), "tight-split: {nudge:?}");
        let today = held("today", 0.0089);
        assert!(today.len() == 1 && (today[0].a - 0.55).abs() < 1e-9, "today: {today:?}");
        let further = held("tight-split", 0.1);
        assert!(further.len() == 1 && (further[0].a - 0.55).abs() < 1e-9, "tight-split at 0.1: {further:?}");
    }

    #[test]
    fn the_retract_closes_the_gap() {
        // the rects of the first frame after the release with a drawn line under three quarters long
        let first_short = |preset: &str| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 0.9, false)), false);
            for _ in 0..60 {
                t += F120;
                i.tick(t, None, false);
                let ink = i.ink(W, 2.0);
                if ink.rects.iter().any(|r| r.a > 0.0) && span(&ink) < 0.75 * 0.85 * W {
                    return ink.rects;
                }
            }
            panic!("{preset}: the line never got short");
        };
        let gap = |r: &[InkRect]| if r.len() == 2 { r[1].x - (r[0].x + r[0].w) } else { 0.0 };
        let split = first_short("tight-split");
        assert!(split.len() == 1 || gap(&split) == 0.0, "tight-split: {split:?}");
        let today = first_short("today");
        assert!(today.len() == 2 && gap(&today) >= 15.0, "today: {today:?}");
    }

    #[test]
    fn the_released_gap_never_widens() {
        // ease_exponent 2 puts the fill (0.99) ahead of the pull (0.9) that sized the gap
        let cfg = IndicatorCfg { ease_exponent: 2.0, ..named("tight-split") };
        let mut i = Indicator::new(&cfg);
        i.tick(0.0, None, false);
        let mut t = 0.0;
        run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 0.9, false)), false);
        let gap = |r: &[InkRect]| if r.len() == 2 { r[1].x - (r[0].x + r[0].w) } else { 0.0 };
        let mut gaps = vec![gap(&i.ink(W, 2.0).rects)];
        assert_eq!(gaps[0], 16.0, "held at 0.9");
        for _ in 0..48 {
            t += F120;
            i.tick(t, None, false);
            gaps.push(gap(&i.ink(W, 2.0).rects));
        }
        assert!(gaps.windows(2).all(|g| g[1] <= g[0]), "the gap after the release: {gaps:?}");
    }

    /// The left piece's right edge (an open line's left flank), if the first rect ends left of center.
    fn left_flank_end(ink: &Ink) -> Option<f64> {
        ink.rects.first().map(|r| r.x + r.w).filter(|&e| e <= W / 2.0)
    }

    #[test]
    fn the_keystone_bar_sits_in_its_socket() {
        let held = |p: Pull| {
            let (mut i, mut t) = with("shutter");
            run(&mut i, &mut t, 300.0, Some(&p), false);
            i.ink(W, 2.0).rects
        };
        // the cut left of the bar, the cut right of it, and the bar
        let socket = |r: &[InkRect]| {
            assert_eq!(r.len(), 3, "{r:?}");
            assert!(r.iter().all(|r| r.h == 1.0 && r.a == 0.55), "line weight and alpha: {r:?}");
            (r[1].x - (r[0].x + r[0].w), r[2].x - (r[1].x + r[1].w), r[1])
        };
        let r = held(pull(Dir::Open, 0.9, false));
        let (lc, rc, bar) = socket(&r);
        assert_eq!((bar.x, bar.w), (313.0, 14.0), "the bar: {r:?}");
        assert!(lc == rc && (3.0..=4.0).contains(&lc), "cuts {lc} and {rc}: {r:?}");
        let r = held(pull(Dir::Open, 0.74, false));
        let (lc, rc, _) = socket(&r);
        assert_eq!((lc, rc), (0.0, 0.0), "before gap_start_p: {r:?}");
        let r = held(Pull { hold: 0.4, ..pull(Dir::Open, 1.0, false) });
        let (lc, rc, _) = socket(&r);
        assert_eq!((lc, rc), (6.0, 6.0), "a rhythm hold at 1.0: {r:?}");
    }

    #[test]
    fn a_short_line_never_draws_a_wider_bar() {
        // the line is 5.4 px long
        let short = |preset: &str| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 0.01, false)), false);
            span(&i.ink(W, 2.0))
        };
        let (shutter, today) = (short("shutter"), short("today"));
        assert!(shutter <= 6.0 && shutter == today, "shutter {shutter}, today {today}");
    }

    #[test]
    fn arming_folds_the_bar_into_the_caret() {
        let (mut i, mut t) = with("shutter");
        let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Open, 300.0, 18, 2.0);
        let cx = W / 2.0;
        for (k, ink) in inks.iter().enumerate() {
            let ch = ink.chevron;
            assert!(ch.dir == 1 && ch.len_frac == 1.0, "frame {k}: {ch:?}");
            if k < at {
                continue;
            }
            assert!(ch.visible && (ch.alpha - 0.9).abs() < 1e-9, "frame {k}: {ch:?}");
            for r in &ink.rects {
                assert!(r.x + r.w <= cx - 7.0 || r.x >= cx + 7.0, "frame {k}: {r:?} crosses the caret");
            }
        }
        let angles: Vec<f64> = inks[at..].iter().map(|ink| ink.chevron.angle_deg).collect();
        assert!(angles.windows(2).all(|a| a[1] >= a[0]) && *angles.last().unwrap() == 35.0, "{angles:?}");
        let strokes: Vec<f64> = inks[at..].iter().map(|ink| ink.chevron.stroke * 2.0).collect();
        assert!(strokes.windows(2).all(|s| s[1] >= s[0]), "{strokes:?}");
        assert_eq!((strokes[0], *strokes.last().unwrap()), (2.0, 4.0), "{strokes:?}");

        let back = chevrons(&mut i, &mut t, Some(&pull(Dir::Open, 0.95, false)), 18);
        let ink = i.ink(W, 2.0);
        assert!(ink.rects.iter().any(|r| (r.x, r.w) == (313.0, 14.0)), "the bar is not back: {:?}", ink.rects);
        assert!(!back.last().unwrap().visible, "{:?}", back.last());
    }

    #[test]
    fn the_flanks_part() {
        let (mut i, mut t) = with("shutter");
        let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Open, 300.0, 18, 2.0);
        let mut edge = f64::INFINITY;
        for (k, ink) in inks.iter().enumerate().skip(at) {
            assert!(ink.rects.iter().all(|r| r.a == 0.55), "frame {k}: {:?}", ink.rects);
            if let Some(e) = left_flank_end(ink) {
                assert!(e <= edge, "frame {k}: the inner end moved right, {edge} -> {e}");
                edge = e;
            }
        }
        let last = inks.last().unwrap();
        assert!(left_flank_end(last).is_none() || last.rects[0].w == 0.0, "150 ms armed: {:?}", last.rects);

        // the disarm runs it back
        let off = pull(Dir::Open, 0.95, false);
        for _ in 0..18 {
            t += F120;
            i.tick(t, Some(&off), false);
        }
        let ink = i.ink(W, 2.0);
        assert_eq!(left_flank_end(&ink), Some(308.0), "150 ms after the disarm: {:?}", ink.rects);
    }

    #[test]
    fn close_stubs_run_into_the_bar() {
        let (mut i, mut t) = with("shutter");
        let (inks, at) = arm_then_hold(&mut i, &mut t, Dir::Close, 500.0, 18, 2.0);
        let mut last = f64::INFINITY;
        for (k, ink) in inks.iter().enumerate().skip(at) {
            assert!(ink.rects.iter().all(|r| r.a == 0.55), "frame {k}: {:?}", ink.rects);
            let s = span(ink);
            assert!(s <= last, "frame {k}: the span grew, {last} -> {s}");
            last = s;
        }
        let rects = &inks.last().unwrap().rects;
        assert!(rects.iter().all(|r| r.w == 0.0), "150 ms armed: {rects:?}");
    }

    #[test]
    fn reduce_motion_fades_instead_of_parting() {
        // from the arming frame: the rects, which match tight-split's (two flanks, inner ends put, a falling to 0)
        let armed = |i: &mut Indicator, t: &mut f64| {
            let (inks, at) = arm_then_hold(i, t, Dir::Open, 300.0, 18, 2.0);
            inks[at..].iter().map(|ink| ink.rects.clone()).collect::<Vec<_>>()
        };
        let (mut split, mut ts) = with("tight-split");
        let want = armed(&mut split, &mut ts);
        assert!(want.last().unwrap().iter().all(|r| r.a == 0.0), "tight-split: {:?}", want.last());
        let inner = |r: &[InkRect]| (r[0].x + r[0].w, r[1].x);
        assert!(want.iter().all(|r| r.len() == 2 && inner(r) == inner(&want[0])), "tight-split: {want:?}");

        // within 1e-9: a later start time steps the same dt with other rounding
        let near = |a: &InkRect, b: &InkRect| {
            [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h, a.a - b.a].iter().all(|d| d.abs() < 1e-9)
        };
        let same = |g: &[InkRect], w: &[InkRect]| g.len() == w.len() && g.iter().zip(w).all(|(g, w)| near(g, w));
        let like_split = |got: &[Vec<InkRect>]| got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| same(g, w));
        let (mut i, mut t) = with("shutter");
        i.set_reduce(true);
        let got = armed(&mut i, &mut t);
        assert!(like_split(&got), "shutter under Reduce Motion: {got:?}");
        i.reset();
        let got = armed(&mut i, &mut t);
        assert!(like_split(&got), "after reset(): {got:?}");
        i.set_config(&named("shutter"));
        i.reset();
        let got = armed(&mut i, &mut t);
        assert!(like_split(&got), "after set_config(): {got:?}");
        i.set_reduce(false);
        i.reset();
        let got = armed(&mut i, &mut t);
        assert!(!like_split(&got), "Reduce Motion off: the flanks part");
    }

    #[test]
    fn the_vertex_rides_the_apex() {
        for dir in [Dir::Open, Dir::Close] {
            let apex = |ch: &Chevron| -(ch.dir as f64) * 7.0 * ch.len_frac * ch.angle_deg.to_radians().sin() / 2.0 - ch.lift_px;
            let check = |inks: &[Ink], what: &str| {
                for (k, ink) in inks.iter().enumerate() {
                    let ch = ink.chevron;
                    assert!((ch.apex_y - apex(&ch)).abs() <= 1e-9 && ch.dot_px == 2.5, "{dir:?} {what} frame {k}: {ch:?}");
                }
            };
            let (mut i, mut t) = with("shutter-vertex");
            let (mut inks, at) = arm_then_hold(&mut i, &mut t, dir, 300.0, 18, 2.0);
            for (k, ink) in inks.iter().enumerate() {
                assert_eq!(ink.chevron.dot, k >= at, "{dir:?} frame {k} (armed at {at}): {:?}", ink.chevron);
            }
            assert!(inks[at].haptic, "{dir:?}: the point comes with the tick");

            // the commit, the wink, the exit
            t += F120;
            i.tick(t, None, true);
            let commit = i.ink(W, 2.0).chevron;
            let mut after = Vec::new();
            loop {
                t += F120;
                i.tick(t, None, false);
                let ink = i.ink(W, 2.0);
                let gone = !ink.chevron.visible;
                after.push(ink);
                assert!(gone || after.len() < 60, "{dir:?}: the chevron never left");
                if gone {
                    break;
                }
            }
            let (shown, gone) = after.split_at(after.len() - 1);
            assert!(commit.dot && shown.iter().all(|ink| ink.chevron.dot), "{dir:?}: the point left early");
            assert!(shown.iter().filter(|ink| (ink.chevron.alpha - 0.45).abs() < 1e-9).count() >= 3, "{dir:?}: no exit step");
            assert!(!gone[0].chevron.dot, "{dir:?}: the point outlived the chevron: {:?}", gone[0].chevron);
            let end = shown.last().unwrap().chevron.apex_y;
            match dir {
                Dir::Open => assert!((end - (commit.apex_y - 3.0)).abs() <= 1e-9, "open: {} -> {end}", commit.apex_y),
                Dir::Close => assert_eq!(end, 0.0, "close: the v folds flat"),
            }
            inks.push(Ink { chevron: commit, ..Ink::default() });
            inks.extend(after);
            check(&inks, "commit");

            // a disarm takes the point with the tick
            let (mut i, mut t) = with("shutter-vertex");
            let (mut inks, _) = arm_then_hold(&mut i, &mut t, dir, 300.0, 6, 2.0);
            t += F120;
            i.tick(t, Some(&pull(dir, 0.95, false)), false);
            let ink = i.ink(W, 2.0);
            assert!(!ink.chevron.dot && ink.haptic, "{dir:?}: the disarm tick: {ink:?}");
            inks.push(ink);
            check(&inks, "disarm");

            let (mut i, mut t) = with("shutter");
            let (inks, _) = arm_then_hold(&mut i, &mut t, dir, 300.0, 18, 2.0);
            assert!(inks.iter().all(|ink| !ink.chevron.dot), "shutter {dir:?}: a point without vertex");
        }
    }

    // ---- Dash: the dashed line and the tear ----

    /// The dash preset's keys, run as written (`preset = "custom"`).
    fn dash_custom() -> IndicatorCfg {
        IndicatorCfg { preset: "custom".into(), ..named("dash") }
    }

    /// The dash a piece belongs to, at the default sizes at `W` (14 px dashes on a 20 px pitch about the center).
    fn dash_k(r: &InkRect) -> i32 {
        ((r.x + r.w / 2.0 - W / 2.0) / 20.0).round() as i32
    }

    /// The dashes drawn (a > 0, w > 0), sorted. Valid for the default sizes at `W`.
    fn dashes(ink: &Ink) -> Vec<i32> {
        let mut d: Vec<i32> = ink.rects.iter().filter(|r| r.a > 0.0 && r.w > 0.0).map(dash_k).collect();
        d.sort();
        d
    }

    /// The dashes with a piece (w > 0) whatever its alpha, sorted.
    fn dashes_any_alpha(ink: &Ink) -> Vec<i32> {
        let mut d: Vec<i32> = ink.rects.iter().filter(|r| r.w > 0.0).map(dash_k).collect();
        d.sort();
        d
    }

    /// The piece lies inside dash `dash_k(r)` (the default sizes at `W`, scale 2).
    fn inside_its_dash(r: &InkRect) -> bool {
        let d = W / 2.0 + 20.0 * dash_k(r) as f64;
        r.x >= d - 7.0 && r.x + r.w <= d + 7.0
    }

    /// `n` F120 ticks at `p`; each tick's `ink(W, 2.0)`.
    fn inks(i: &mut Indicator, t: &mut f64, p: Option<&Pull>, n: usize) -> Vec<Ink> {
        (0..n)
            .map(|_| {
                *t += F120;
                i.tick(*t, p, false);
                i.ink(W, 2.0)
            })
            .collect()
    }

    #[test]
    fn dash_counts_dashes_out_from_the_center() {
        let held = |progress: f64| {
            let (mut i, mut t) = with("dash");
            run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, progress, false)), false);
            i.ink(W, 2.0)
        };
        let ink = held(0.5);
        let r = &ink.rects;
        assert_eq!(dashes(&ink), (-7..=7).collect::<Vec<_>>(), "half way: {r:?}");
        for (j, k) in (-6..=6).enumerate() {
            let p = r[j + 1];
            assert!(p.w == 14.0 && p.x - 320.0 == 20.0 * k as f64 - 7.0, "half way, dash {k}: {p:?}");
        }
        let (l, rr) = (r[0], r[14]);
        assert_eq!((320.0 - l.x, l.w, rr.x - 320.0, rr.w), (136.0, 3.0, 133.0, 3.0), "the outermost: {l:?} {rr:?}");
        assert!(r.iter().all(|p| p.a == 0.55 && p.h == 1.0), "half way: {r:?}");
        assert!(!ink.chevron.visible, "half way: {:?}", ink.chevron);

        // hold 1.0, not releasable
        let ink = held(1.0);
        assert_eq!(dashes(&ink), (-13..=13).collect::<Vec<_>>(), "full: {:?}", ink.rects);
        assert!(ink.rects.iter().all(|p| p.w == 14.0), "full: {:?}", ink.rects);
        assert_eq!(ink.rects.iter().map(|p| p.w).sum::<f64>(), 378.0);

        let ink = held(0.02);
        assert_eq!(ink.rects.len(), 1, "first touch: {:?}", ink.rects);
        let p = ink.rects[0];
        let a = 0.55 * 0.02 / 0.074;
        assert!(p.x + p.w / 2.0 == 320.0 && p.w < 14.0 && (p.a - a).abs() <= 0.01, "first touch: {p:?}, a {a}");
    }

    #[test]
    fn arming_tears_the_dashes_from_the_center_out() {
        // from the 27-dash hold, 150 ms armed: the indicator, the hold's ink and each armed tick's
        let script = |preset: &str| {
            let (mut i, mut t) = with(preset);
            run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, 1.0, false)), false);
            let before = i.ink(W, 2.0);
            let armed = inks(&mut i, &mut t, Some(&pull(Dir::Open, 1.0, true)), 18);
            (i, t, before, armed)
        };
        let (mut i, mut t, before, armed) = script("dash");
        let (_, _, _, shutter) = script("shutter");
        assert_eq!(dashes(&before), (-13..=13).collect::<Vec<_>>(), "the hold: {:?}", before.rects);
        for (ticks, n, min_k) in [(1, 20, 4), (3, 12, 8), (10, 2, 13)] {
            let d = dashes(&armed[ticks - 1]);
            assert!(d.len() == n && d.iter().all(|k| k.abs() >= min_k), "after {ticks} ticks: {d:?}");
        }
        for (k, ink) in armed.iter().enumerate() {
            assert!(!dashes(ink).contains(&0), "tick {}: the center dash under the ^: {:?}", k + 1, ink.rects);
            for r in &ink.rects {
                let kept = before.rects.iter().any(|b| (b.x, b.w) == (r.x, r.w));
                assert!(r.a == 0.55 && kept, "tick {}: no fade, no travel: {r:?}", k + 1);
            }
            assert_eq!(ink.chevron, shutter[k].chevron, "tick {}: Shutter's chevron", k + 1);
        }
        assert!(armed[17].rects.is_empty(), "150 ms armed: {:?}", armed[17].rects);

        // easing back under the commit point: the dashes return from the outside in
        let back = inks(&mut i, &mut t, Some(&pull(Dir::Open, 0.95, false)), 18);
        let mut last_m = 14;
        for (k, ink) in back.iter().enumerate() {
            let d = dashes(ink);
            let m = d.iter().map(|k| k.abs()).min().unwrap_or(14);
            let want: Vec<i32> = (-13..=13).filter(|k: &i32| k.abs() >= m).collect();
            assert_eq!(d, want, "back {}: the |k| present are m..=13", k + 1);
            assert!(m <= last_m, "back {}: m rose, {last_m} -> {m}", k + 1);
            last_m = m;
        }
        let ink = back.last().unwrap();
        assert_eq!(dashes(ink), (-13..=13).collect::<Vec<_>>(), "150 ms after the disarm: {:?}", ink.rects);
        assert!(!ink.chevron.visible, "150 ms after the disarm: {:?}", ink.chevron);
    }

    #[test]
    fn the_close_row_is_eaten_from_the_outside_and_tears_toward_the_center() {
        for (progress, n, x, w) in [(0.1, 12, 233.0, 12.5), (0.5, 7, 133.0, 6.5)] {
            let (mut i, mut t) = with("dash");
            run(&mut i, &mut t, 400.0, Some(&pull(Dir::Close, progress, false)), false);
            let ink = i.ink(W, 2.0);
            assert_eq!(dashes(&ink), (-n..=n).collect::<Vec<_>>(), "close at {progress}: {:?}", ink.rects);
            let (l, r) = (ink.rects[0], *ink.rects.last().unwrap());
            assert_eq!((r.x - 320.0, r.w), (x, w), "close at {progress}: the outermost {r:?}");
            assert_eq!((320.0 - l.x, l.w), (x + w, w), "close at {progress}: the outermost {l:?}");
        }

        // a line that lags far behind, so dashes are still showing at arm; the control fades instead of tearing
        let lagging = |line: &str| IndicatorCfg {
            follow_stiffness: 100.0,
            follow_damping: 20.0,
            arm_line: line.into(),
            ..dash_custom()
        };
        let script = |cfg: &IndicatorCfg| {
            let (mut i, mut t) = under(cfg);
            inks(&mut i, &mut t, Some(&pull(Dir::Close, 1.0, true)), 18)
        };
        let (tear, control) = (script(&lagging("tear")), script(&lagging("fade")));
        let mut lagged = false;
        for (k, (a, b)) in tear.iter().zip(&control).enumerate() {
            let arm = a.chevron.angle_deg / 35.0;
            let rule = |k: &i32| (*k == 0 && arm <= 0.01) || (*k != 0 && arm < 1.0 - (k.abs() - 1) as f64 / 13.0);
            let want: Vec<i32> = dashes_any_alpha(b).into_iter().filter(rule).collect();
            assert_eq!(dashes(a), want, "frame {k}, arm {arm}: {:?}", a.rects);
            let (d, c) = (dashes(a), dashes_any_alpha(b));
            lagged |= !d.is_empty() && d.iter().all(|k| k.abs() == 1) && c.iter().any(|k| k.abs() >= 3);
            if a.chevron.visible {
                let clear = a.rects.iter().all(|r| r.x + r.w <= 313.0 || r.x >= 327.0);
                assert!(clear, "frame {k}: a piece under the v: {:?}", a.rects);
            }
        }
        assert!(lagged, "no frame with only |k| == 1 torn while the control still shows |k| >= 3");

        let (mut i, mut t) = with("dash");
        let (inks, _) = arm_then_hold(&mut i, &mut t, Dir::Close, 500.0, 18, 2.0);
        assert!(!dashes(&inks[0]).is_empty(), "the close ramp's first frame draws no dashes: {:?}", inks[0].rects);
        for (k, w) in inks.windows(2).enumerate() {
            let (was, now) = (dashes(&w[0]), dashes(&w[1]));
            assert!(now.iter().all(|d| was.contains(d)), "frame {}: a dash came back, {was:?} -> {now:?}", k + 1);
        }
        assert!(inks.last().unwrap().rects.is_empty(), "150 ms armed: {:?}", inks.last().unwrap().rects);
    }

    #[test]
    fn the_open_tear_matches_its_rule_against_a_control() {
        let control = IndicatorCfg { arm_line: "fade".into(), ..dash_custom() };
        let (mut i, mut t) = with("dash");
        let (tear, at) = arm_then_hold(&mut i, &mut t, Dir::Open, 500.0, 18, 2.0);
        let (mut i, mut t) = under(&control);
        let (ctl, ctl_at) = arm_then_hold(&mut i, &mut t, Dir::Open, 500.0, 18, 2.0);
        assert_eq!(at, ctl_at, "the same arming frame");
        let mut last_a = f64::INFINITY;
        for (k, (a, b)) in tear.iter().zip(&ctl).enumerate() {
            let arm = a.chevron.angle_deg / 35.0;
            let rule = |k: &i32| (*k == 0 && arm <= 0.01) || (*k != 0 && arm < k.abs() as f64 / 13.0);
            let want: Vec<i32> = dashes_any_alpha(b).into_iter().filter(rule).collect();
            assert_eq!(dashes(a), want, "frame {k}, arm {arm}: {:?}", a.rects);
            if k < at {
                continue;
            }
            assert!(a.rects.iter().all(|r| r.a == 0.55), "frame {k}: the tear fades: {:?}", a.rects);
            let ca = b.rects.iter().map(|r| r.a).fold(0.0, f64::max);
            assert!(ca <= last_a, "frame {k}: the control's alpha rose, {last_a} -> {ca}");
            last_a = ca;
        }
        let last = &ctl.last().unwrap().rects;
        assert!(!last.is_empty() && last.iter().all(|r| r.a == 0.0), "the control, 150 ms armed: {last:?}");
    }

    #[test]
    fn reduce_motion_cuts_the_dashes_together() {
        for (dir, hold, m) in [(Dir::Open, 1.0, 13), (Dir::Close, 0.5, 1)] {
            let (mut i, mut t) = with("dash");
            i.set_reduce(true);
            run(&mut i, &mut t, 400.0, Some(&pull(dir, hold, false)), false);
            assert!(!dashes(&i.ink(W, 2.0)).is_empty(), "{dir:?}: the hold draws dashes");
            let ink = inks(&mut i, &mut t, Some(&pull(dir, 1.0, true)), 1).remove(0);
            assert!(ink.rects.is_empty() && ink.chevron.visible, "{dir:?}: the arming tick: {ink:?}");
            let back = inks(&mut i, &mut t, Some(&pull(dir, 0.95, false)), 36);
            let gone = back.iter().position(|ink| !ink.chevron.visible).expect("the chevron goes");
            for (k, ink) in back[..gone].iter().enumerate() {
                assert!(ink.rects.is_empty(), "{dir:?} back {}: dashes beside the chevron: {:?}", k + 1, ink.rects);
            }
            let d = dashes(&back[gone]);
            assert_eq!(d, (-m..=m).collect::<Vec<_>>(), "{dir:?}: the frame the chevron goes");
        }
    }

    #[test]
    fn a_released_row_is_eaten_back_and_a_commit_ends_clean() {
        let (mut i, mut t) = with("dash");
        run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, 0.6, false)), false);
        let mut last = i.ink(W, 2.0).rects.len();
        assert!(last > 1, "the hold: {last} pieces");
        let mut busy = true;
        for k in 0..48 {
            t += F120;
            busy = i.tick(t, None, false);
            let n = i.ink(W, 2.0).rects.len();
            assert!(n <= last, "release + {k} ticks: {last} -> {n} pieces");
            last = n;
        }
        assert!(last == 0 && !busy, "400 ms after the release: {last} pieces, busy {busy}");

        let (mut i, mut t) = with("dash");
        run(&mut i, &mut t, 300.0, Some(&pull(Dir::Open, 1.0, true)), false);
        t += F120;
        i.tick(t, None, true);
        let mut all = vec![i.ink(W, 2.0)];
        let mut busy = true;
        for _ in 0..48 {
            t += F120;
            busy = i.tick(t, None, false);
            all.push(i.ink(W, 2.0));
        }
        assert!(all.iter().all(|ink| ink.rects.is_empty()), "a dash after the commit");
        assert_eq!(all.iter().map(|ink| ink.chevron.lift_px).fold(0.0, f64::max), 3.0);
        assert!(!busy, "busy 400 ms after the commit");
    }

    #[test]
    fn dashes_are_symmetric_and_snapped_at_every_scale() {
        for snap in [true, false] {
            let cfg = IndicatorCfg { snap_px: snap, ..named("dash") };
            for (w, scale, n) in [(640.0, 2.0, 21), (640.0, 1.0, 21), (640.0, 1.5, 21), (333.3, 2.0, 11)] {
                let what = format!("{w} x{scale}, snap {snap}");
                let (mut i, mut t) = under(&cfg);
                run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, 0.73, false)), false);
                let r = i.ink(w, scale).rects;
                assert_eq!(r.len(), n, "{what}: {r:?}");
                let bound = 2 * ((snap_px(0.85 * w, scale) / 2.0 - 7.0) / 20.0).floor() as usize + 1;
                assert!(r.len() <= bound, "{what}: {} pieces past {bound}", r.len());
                let px = 1.0 / scale + 1e-9;
                for (l, rr) in r.iter().zip(r.iter().rev()) {
                    let (lo, hi) = (w - (rr.x + rr.w), w - rr.x);
                    assert!((l.x - lo).abs() <= px && (l.x + l.w - hi).abs() <= px, "{what}: {l:?} mirrors {rr:?}");
                }
                let end = w / 2.0 + 0.85 * w * 0.73 / 2.0 + 1.0 / scale;
                for p in &r {
                    assert!(p.x + p.w <= end && p.x >= w - end, "{what}: {p:?} past the line's end {end}");
                    if snap {
                        for v in [p.x, p.w, p.h] {
                            assert!((v * scale - (v * scale).round()).abs() < 1e-9, "{what}: {v} in {p:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_tiny_pitch_is_bounded() {
        // hold 1.0 for 400 ms, then none for 400 ms: every frame within `most` pieces, all finite; the held frame
        // draws or not (`draws`: Some(false) is no rects on any frame); the clock stops
        let check = |cfg: &IndicatorCfg, most: usize, draws: Option<bool>| {
            let (chev, gap, frac) = (cfg.chevron_px, cfg.gap_spacing_px, cfg.max_width_fraction);
            let what = format!("chevron_px {chev}, gap_spacing_px {gap}, max_width_fraction {frac}");
            let (mut i, mut t) = under(cfg);
            let held = inks(&mut i, &mut t, Some(&pull(Dir::Open, 1.0, false)), 48);
            let mut busy = true;
            let mut after = Vec::new();
            for _ in 0..48 {
                t += F120;
                busy = i.tick(t, None, false);
                after.push(i.ink(W, 2.0));
            }
            for (k, ink) in held.iter().chain(&after).enumerate() {
                let r = &ink.rects;
                assert!(r.len() <= most, "{what}, frame {k}: {} pieces", r.len());
                let finite = r.iter().all(|r| r.x.is_finite() && r.w.is_finite() && r.a.is_finite());
                assert!(finite, "{what}, frame {k}: {r:?}");
                if draws == Some(false) {
                    assert!(r.is_empty(), "{what}, frame {k}: {r:?}");
                }
            }
            if draws == Some(true) {
                assert!(!held.last().unwrap().rects.is_empty(), "{what}: the held line draws nothing");
            }
            assert!(!busy, "{what}: still busy 400 ms after the release");
        };
        let cases = [
            (0.5, 0.0, Some(true)),
            (0.0, 0.0, None),
            (f64::NAN, 6.0, Some(false)),
            (14.0, f64::NAN, Some(true)),
            (14.0, f64::INFINITY, Some(false)),
        ];
        for (chevron_px, gap_spacing_px, draws) in cases {
            check(&IndicatorCfg { chevron_px, gap_spacing_px, ..dash_custom() }, 69, draws);
        }
        // 2 × floor((320 − 7) / 20) + 1: a dash past the card can't be seen
        for max_width_fraction in [1e9, f64::INFINITY, f64::NAN] {
            check(&IndicatorCfg { max_width_fraction, ..dash_custom() }, 31, None);
        }
        // a widthless dash draws nothing, and a negative `chevron_px` can't reach past the card to a huge line
        check(&IndicatorCfg { chevron_px: -1e9, max_width_fraction: 1e9, ..dash_custom() }, 0, Some(false));
    }

    #[test]
    fn dash_combines_with_every_arm_line() {
        // ramp at 300 px/s to arm, 150 ms armed, 150 ms at 0.9 not releasable, then none for 400 ms: each frame's ink
        // and the last busy
        let script = |cfg: &IndicatorCfg, dir: Dir| {
            let (mut i, mut t) = under(cfg);
            let (mut all, _) = arm_then_hold(&mut i, &mut t, dir, 300.0, 18, 2.0);
            all.extend(inks(&mut i, &mut t, Some(&pull(dir, 0.9, false)), 18));
            let mut busy = true;
            for _ in 0..48 {
                t += F120;
                busy = i.tick(t, None, false);
                all.push(i.ink(W, 2.0));
            }
            (all, busy)
        };
        for line in ["cut", "fade", "part", "tear"] {
            for chev in ["stroke", "fold"] {
                for dir in [Dir::Open, Dir::Close] {
                    let what = format!("{line}, {chev}, {dir:?}");
                    let cfg = IndicatorCfg { arm_line: line.into(), open_chevron: chev.into(), ..dash_custom() };
                    let (all, busy) = script(&cfg, dir);
                    for (k, ink) in all.iter().enumerate() {
                        let mut r = ink.rects.clone();
                        r.sort_by(|a, b| a.x.total_cmp(&b.x));
                        assert!(r.windows(2).all(|p| p[0].x + p[0].w <= p[1].x), "{what}, frame {k}: overlap {r:?}");
                        assert!(r.iter().all(inside_its_dash), "{what}, frame {k}: off the dashes {r:?}");
                        if ink.chevron.visible {
                            let clear = r.iter().all(|r| r.x + r.w <= 313.0 || r.x >= 327.0);
                            assert!(clear, "{what}, frame {k}: a piece under the chevron {r:?}");
                        }
                    }
                    assert!(all.iter().any(|ink| ink.rects.len() >= 13), "{what}: never 13 pieces");
                    assert!(all.last().unwrap().rects.is_empty() && !busy, "{what}: ink left, or busy {busy}");
                }
            }
        }

        // `tear` on a solid line is `fade`
        let solid =
            |line: &str| IndicatorCfg { arm_line: line.into(), pattern: "solid".into(), ..dash_custom() };
        for dir in [Dir::Open, Dir::Close] {
            let ((tear, tb), (fade, fb)) = (script(&solid("tear"), dir), script(&solid("fade"), dir));
            assert_eq!(tb, fb, "{dir:?}: busy");
            for (k, (a, b)) in tear.iter().zip(&fade).enumerate() {
                assert_eq!(a.rects, b.rects, "{dir:?} frame {k}: rects");
                assert_eq!(a.chevron, b.chevron, "{dir:?} frame {k}: chevron");
                assert_eq!(a.haptic, b.haptic, "{dir:?} frame {k}: haptic");
            }
        }
    }

    #[test]
    fn a_config_swap_mid_tear_ends_clean() {
        let (mut i, mut t) = with("shutter");
        run(&mut i, &mut t, 400.0, Some(&pull(Dir::Open, 1.0, false)), false);
        let armed = pull(Dir::Open, 1.0, true);
        run(&mut i, &mut t, 40.0, Some(&armed), false);
        let was = i.ink(W, 2.0).chevron;
        i.set_config(&named("dash"));
        let ink = inks(&mut i, &mut t, Some(&armed), 1).remove(0);
        let ch = ink.chevron;
        let continuous = (ch.angle_deg - was.angle_deg).abs() <= 10.0 && ch.len_frac == 1.0;
        assert!(continuous, "into dash: {was:?} -> {ch:?}");
        let arm = ch.angle_deg / 35.0;
        assert!(!ink.rects.is_empty(), "into dash, arm {arm}: no dashes");
        for r in &ink.rects {
            let k = dash_k(r);
            assert!(inside_its_dash(r) && arm < k.abs() as f64 / 13.0, "into dash, arm {arm}: {r:?} (dash {k})");
        }

        run(&mut i, &mut t, 40.0, Some(&armed), false);
        i.set_config(&named("today"));
        assert!(inks(&mut i, &mut t, Some(&armed), 1)[0].chevron.visible, "into today: the chevron went");
        let mut busy = true;
        for _ in 0..48 {
            t += F120;
            busy = i.tick(t, None, false);
        }
        let ink = i.ink(W, 2.0);
        let clean = ink.rects.is_empty() && !ink.chevron.visible && !busy;
        assert!(clean, "400 ms after the release: {ink:?}, busy {busy}");
    }

    /// A long script for the replay: ramps both ways, a flick, holds, a disarm and re-arm, cancels, commits with and
    /// without a live or springing pull, a pull during a wink, a key commit, a rhythm hold, an unarmed pull, commits
    /// no frame saw armed, and uneven frame times (zero, backwards, past `MAX_DT`).
    fn today_script() -> Vec<(Ms, Option<Pull>, bool)> {
        const DTS: [Ms; 10] = [8.0, F120, 16.7, 4.0, 0.0, 70.0, 11.3, -3.0, 8.0, 33.3];
        type Phase = (Box<dyn Fn(Ms) -> Option<Pull>>, bool, Ms);
        let finger = |dir: Dir, speed: f64| -> Box<dyn Fn(Ms) -> Option<Pull>> {
            Box::new(move |ms| Some(travel_pull(dir, speed * ms / 1000.0)))
        };
        let hold = |p: Pull| -> Box<dyn Fn(Ms) -> Option<Pull>> { Box::new(move |_| Some(p)) };
        let none = || -> Box<dyn Fn(Ms) -> Option<Pull>> { Box::new(|_| None) };
        let phases: Vec<Phase> = vec![
            (none(), false, 50.0),
            (finger(Dir::Open, 300.0), false, 400.0),
            (hold(pull(Dir::Open, 0.95, false)), false, 100.0),
            (hold(pull(Dir::Open, 1.0, true)), false, 150.0),
            (none(), false, 400.0),
            (finger(Dir::Open, 5000.0), false, 30.0),
            (none(), true, 300.0),
            (finger(Dir::Close, 500.0), false, 300.0),
            (hold(Pull { springing: true, ..pull(Dir::Close, 1.0, true) }), true, 60.0),
            (hold(pull(Dir::Open, 0.5, false)), false, 100.0),
            (none(), false, 300.0),
            (none(), true, 100.0),
            (hold(Pull { hold: 0.4, ..pull(Dir::Open, 1.0, false) }), false, 200.0),
            (hold(Pull { armed: false, ..pull(Dir::Open, 0.8, false) }), false, 100.0),
            (hold(pull(Dir::Close, 0.6, false)), false, 200.0),
            (none(), false, 400.0),
            (finger(Dir::Close, 300.0), false, 400.0),
            (none(), false, 400.0),
            (hold(pull(Dir::Open, 1.0, true)), false, 200.0),
            (hold(pull(Dir::Open, 1.0, true)), true, 30.0),
            (none(), false, 400.0),
            // a commit while an unarmed line is showing (the `commit_arms` gate), both ways
            (hold(pull(Dir::Open, 0.93, false)), false, 300.0),
            (none(), true, 300.0),
            (hold(pull(Dir::Close, 0.93, false)), false, 300.0),
            (none(), true, 300.0),
        ];
        let (mut now, mut n, mut out) = (0.0, 0, Vec::new());
        for (pull_at, commit, ms) in &phases {
            let start = now;
            let mut first = *commit;
            while now - start < *ms {
                now += DTS[n % DTS.len()];
                n += 1;
                out.push((now, pull_at(now - start), first));
                first = false;
            }
        }
        out
    }

    #[test]
    fn today_is_the_shipped_indicator() {
        let script = today_script();
        // today: `custom` with every governed key at its default, the original indicator's values
        let today = IndicatorCfg { preset: PRESET_CUSTOM.into(), ..IndicatorCfg::default() };
        let unsnapped = IndicatorCfg { snap_px: false, haptic: false, ..today.clone() };
        // a file's own (underdamped) follow spring and timings, which today keeps
        let own = IndicatorCfg { follow_stiffness: 700.0, follow_damping: 40.0, arm_ms: 200.0, exit_ms: 90.0, ..today.clone() };
        // and Reduce Motion never changes today's indicator
        for (cfg, reduce) in [(today.clone(), false), (unsnapped, false), (own, false), (today, true)] {
            let (mut new, mut old) = (Indicator::new(&cfg), shipped::Indicator::new(&cfg));
            new.set_reduce(reduce);
            for (k, (now, p, committed)) in script.iter().enumerate() {
                let busy = new.tick(*now, p.as_ref(), *committed);
                assert_eq!(busy, old.tick(*now, p.as_ref(), *committed), "tick {k}: busy");
                for (w, scale) in [(W, 2.0), (333.3, 1.0), (W, 1.5)] {
                    let (a, b) = (new.ink(w, scale), old.ink(w, scale));
                    assert_eq!(a.rects, b.rects, "tick {k} at {w} x{scale}: rects");
                    // whole structs: a field added later must keep its default under today
                    assert_eq!(a.chevron, b.chevron, "tick {k} at {w} x{scale}: chevron");
                    assert_eq!(a.haptic, b.haptic, "tick {k}: haptic");
                }
            }
        }
    }

    /// `Indicator` as it shipped before the presets (be27c4e), frozen: the reference `today` must reproduce.
    mod shipped {
        use super::super::{Chevron, Ink, InkRect};
        use crate::motion::config::IndicatorCfg;
        use crate::motion::edge::Dir;
        use crate::motion::scroll::Pull;
        use crate::motion::Ms;

        const MAX_DT: Ms = 50.0;
        const GONE_F: f64 = 0.02;
        const CHEV_MIN_ARM: f64 = 0.01;
        const LINE_MIN_ARM: f64 = 0.01;

        // `prim::ease_out_cubic` and `prim::Spring` as they were, so a change there cannot move both sides
        const SUBSTEP: f64 = 0.002;

        fn ease_out_cubic(t: f64) -> f64 {
            1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
        }

        struct Spring {
            k: f64,
            c: f64,
        }

        impl Spring {
            fn step(&self, x: &mut f64, v: &mut f64, target: f64, dt_ms: Ms) {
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

        #[derive(Default)]
        pub struct Indicator {
            cfg: IndicatorCfg,
            last: Option<Ms>,
            f: f64,
            fv: f64,
            p: f64,
            dir: i8,
            arm_raw: f64,
            arm: f64,
            armed: bool,
            prev_armed: bool,
            armed_ui: bool,
            commit: bool,
            commit_t: Ms,
            wink: f64,
            alpha: f64,
            exit_t: Ms,
            haptic_now: bool,
        }

        impl Indicator {
            pub fn new(cfg: &IndicatorCfg) -> Self {
                Indicator { cfg: cfg.clone(), dir: 1, ..Default::default() }
            }

            pub fn tick(&mut self, now: Ms, pull: Option<&Pull>, committed_now: bool) -> bool {
                let c = &self.cfg;
                let dt = self.last.map_or(0.0, |l| (now - l).clamp(0.0, MAX_DT));
                self.last = Some(now);
                self.haptic_now = false;

                let live = pull.filter(|p| p.armed && !p.springing);
                let active = live.is_some();
                if let Some(p) = live {
                    if self.commit {
                        self.commit = false;
                        self.wink = 0.0;
                    }
                    self.dir = if p.dir == Dir::Open { 1 } else { -1 };
                    self.p = p.progress.min(1.2);
                    self.armed = p.releasable;
                    if self.armed != self.prev_armed {
                        self.haptic_now = c.haptic;
                        self.prev_armed = self.armed;
                    }
                } else {
                    self.prev_armed = false;
                }
                if committed_now && !self.commit {
                    self.commit = true;
                    self.commit_t = now;
                }

                self.armed_ui = self.armed && (active || self.commit);
                let step = dt / c.arm_ms.max(10.0);
                self.arm_raw = (self.arm_raw + if self.armed_ui { step } else { -step }).clamp(0.0, 1.0);
                self.arm = ease_out_cubic(self.arm_raw);

                let ft = if let Some(p) = live {
                    let mut t = 1.0 - (1.0 - self.p.min(1.0)).powf(c.ease_exponent.max(0.1));
                    if p.hold < 1.0 {
                        t *= c.hold_floor + (1.0 - c.hold_floor) * p.hold;
                    }
                    t
                } else if self.commit {
                    1.0
                } else {
                    0.0
                };
                Spring { k: c.follow_stiffness, c: c.follow_damping }.step(&mut self.f, &mut self.fv, ft, dt);
                self.f = self.f.clamp(0.0, 1.0);

                self.wink = if self.commit { ((now - self.commit_t) / c.wink_ms.max(1.0)).clamp(0.0, 1.0) } else { 0.0 };

                let exiting = if active {
                    false
                } else if self.commit {
                    self.wink >= 1.0
                } else {
                    self.f <= GONE_F && self.alpha > 0.0
                };
                if active {
                    self.alpha = 1.0;
                    self.exit_t = 0.0;
                } else if exiting {
                    self.exit_t += dt;
                    self.alpha = if self.exit_t < c.exit_ms / 2.0 { 0.5 } else { 0.0 };
                } else if self.alpha > 0.0 {
                    self.alpha = 1.0;
                    self.exit_t = 0.0;
                }
                if self.alpha <= 0.0 {
                    self.commit = false;
                    self.wink = 0.0;
                    self.exit_t = 0.0;
                    if !active {
                        self.f = 0.0;
                        self.fv = 0.0;
                        self.arm_raw = 0.0;
                        self.arm = 0.0;
                        self.armed = false;
                    }
                }
                self.alpha > 0.0 || (ft - self.f).abs() > 0.003
            }

            pub fn ink(&self, card_w: f64, scale: f64) -> Ink {
                let c = &self.cfg;
                let scale = scale.max(1.0);
                let snap = c.snap_px;
                let q = |v: f64| if snap { (v * scale).round() / scale } else { v };
                let armed = self.armed_ui;
                let th_phys = if snap {
                    (if armed { c.armed_thickness } else { c.thickness }).round().max(1.0)
                } else {
                    ((c.thickness + (c.armed_thickness - c.thickness) * self.arm) * scale).max(1.0)
                };
                let th = th_phys / scale;
                let yoff = if snap { -(th_phys / 2.0).floor() / scale } else { -th / 2.0 };
                let ink_a =
                    if snap { if armed { c.armed_alpha } else { c.alpha } } else { c.alpha + (c.armed_alpha - c.alpha) * self.arm };
                let a = self.alpha * ink_a;
                let cx = card_w / 2.0;
                let (f, arm, open) = (self.f, self.arm, self.dir > 0);

                let mut rects = Vec::new();
                if self.alpha > 0.0 {
                    let max_w = q(c.max_width_fraction * card_w);
                    let seg = |x0: f64, x1: f64, a: f64| InkRect { x: x0, y: yoff, w: (x1 - x0).max(0.0), h: th, a };
                    if open {
                        let half = max_w / 2.0 * f;
                        let gmax = c.chevron_px + 2.0 * c.gap_spacing_px;
                        let gfrac = ((self.p.min(1.0) - c.gap_start_p) / (1.0 - c.gap_start_p).max(0.01)).clamp(0.0, 1.0);
                        let g = gmax * gfrac;
                        let (l0, l1, r0, r1) = (q(cx - half), q(cx - g / 2.0), q(cx + g / 2.0), q(cx + half));
                        let a_open = a * (1.0 - arm);
                        if l1 - l0 > 0.0 {
                            rects.push(seg(l0, l1, a_open));
                        }
                        if r1 - r0 > 0.0 {
                            rects.push(seg(r0, r1, a_open));
                        }
                    } else if arm < LINE_MIN_ARM {
                        let w = max_w - (max_w - c.chevron_px) * f;
                        rects.push(seg(q(cx - w / 2.0), q(cx + w / 2.0), a));
                    }
                }

                let keep = 1.0 - self.wink;
                let chevron = Chevron {
                    visible: self.alpha > 0.002 && arm > CHEV_MIN_ARM,
                    dir: if open { 1 } else { -1 },
                    len_frac: if open { arm } else { 1.0 },
                    angle_deg: if open { c.chevron_angle_deg } else { c.chevron_angle_deg * arm * keep },
                    lift_px: if open { q(c.lift_px * self.wink) } else { 0.0 },
                    stroke: c.chevron_thickness_px / scale,
                    alpha: self.alpha * c.armed_alpha * if open { 1.0 } else { keep },
                    ..Chevron::default()
                };
                Ink { rects, chevron, haptic: self.haptic_now }
            }
        }
    }
}

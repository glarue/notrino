//! All motion tunables in one serde struct, loaded from `motion.toml`. Compiled defaults are the tuned values; the
//! shipped `crates/notrino-app/motion.toml` is `render()` of them. Nothing else in the crate hard-codes a feel value.
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::drawer::{Landing, Overflow, SettleKind, SettleRules};
use super::prim::{BandParams, Detent, Spring};
use super::{region, Ms};

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EdgeCfg {
    pub detent_px: f64,
    pub detent_give: f64,
    pub gain: f64,
    pub commit_px: f64,
    /// List viewport height, px (the drawer's full-open travel). Not a motion.toml key: `Settings.max_list_h`, through
    /// `Overrides`.
    #[serde(skip)]
    pub view_px: f64,
    /// The rubber band never stretches this far, px.
    pub rubber_cap_px: f64,
    /// Stiffness coefficient of the rubber-band curve.
    pub rubber_coef: f64,
    /// Band spring-back stiffness and damping.
    pub band_stiffness: f64,
    pub band_damping: f64,
    /// Momentum arriving at an edge bounces the band by this fraction of its distance.
    pub momentum_bounce: f64,
    /// A pull the guard blocked travels at this fraction (and can never commit).
    pub blocked_feed: f64,
    /// Momentum into the oldest edge stretches the list band by this fraction of the overshoot.
    pub top_bounce: f64,
    /// The drawer near the menu bar: "push" moves the card down, "shorten" caps the list ("flip" acts as push here).
    pub ceiling: String,
    /// The ceiling push eases in over a knee this wide, px; read through `push_knee_px()`.
    pub push_knee_px: f64,
    /// The card moves down at most this far, px. Not a motion.toml key: it is `view_px`, set with it.
    #[serde(skip)]
    pub push_cap_px: f64,
}

/// The max list height until the settings say otherwise, px (`notrino_core::Settings`' default; a test pins them equal).
pub const DEFAULT_MAX_LIST_H: f64 = 420.0;

impl Default for EdgeCfg {
    fn default() -> Self {
        EdgeCfg {
            detent_px: 25.0,
            detent_give: 0.35,
            gain: 1.4,
            commit_px: 118.0,
            view_px: DEFAULT_MAX_LIST_H,
            rubber_cap_px: 70.0,
            rubber_coef: 0.55,
            band_stiffness: 196.0,
            band_damping: 28.0,
            momentum_bounce: 0.4,
            blocked_feed: 0.5,
            top_bounce: 0.5,
            ceiling: "push".into(),
            push_knee_px: 64.0,
            push_cap_px: DEFAULT_MAX_LIST_H,
        }
    }
}

impl Default for BandParams {
    fn default() -> Self {
        EdgeCfg::default().band_params()
    }
}

impl EdgeCfg {
    pub fn detent(&self) -> Detent {
        Detent { thr: self.detent_px, give: self.detent_give, gain: self.gain }
    }

    pub fn band_params(&self) -> BandParams {
        BandParams {
            cap: self.rubber_cap_px,
            coef: self.rubber_coef,
            stiffness: self.band_stiffness,
            damping: self.band_damping,
        }
    }

    /// Near the menu bar the drawer's edge eases into the bar over this many px as the card starts down (0 = today's
    /// hard handoff; 0–128, NaN is the default).
    pub fn push_knee_px(&self) -> f64 {
        Self::push_knee_px_used(self.push_knee_px)
    }

    fn push_knee_px_used(v: f64) -> f64 {
        if v.is_nan() { EdgeCfg::default().push_knee_px } else { v.clamp(0.0, MAX_PUSH_KNEE_PX) }
    }
}

const SETTLE_KINDS: [&str; 3] = ["coast", "spring", "ease"];
use crate::sizer::{CEILINGS, RESULTS_CEILINGS};
const OVERFLOWS: [&str; 3] = ["absorb", "damp", "pass"];
const RESULTS_SETTLES: [&str; 2] = ["spring", "ease"];
/// The weakest pull the results spring gets (a zero or negative `results_stiff` would never arrive), 1/s^2.
const MIN_RESULTS_STIFF: f64 = 1.0;
/// `flip_speed` is kept in `[1, MAX_FLIP_SPEED]`: never slower than the normal settle, and never so stiff that the
/// spring's fixed substep stops being stable (8x is 64x the stiffness; the advertised range ends at 4).
const MAX_FLIP_SPEED: f64 = 8.0;
/// The weakest pull the Settings index jump gets (a weaker spring crawls, and zero never arrives), 1/s^2.
const MIN_JUMP_STIFF: f64 = 50.0;
/// The strongest, 1/s^2: the spring's 2 ms substep stays stable well past it (it blows up near 1e6), and the advertised
/// range ends at 1000.
const MAX_JUMP_STIFF: f64 = 10_000.0;
/// The least damping it gets, 1/s: undamped it never lands; at this it is bouncy but lands in about 3 s even from
/// across the Ledger.
const MIN_JUMP_DAMP: f64 = 5.0;
/// The drawer's landing (`SettleCfg::landing`) is clamped to its advertised ranges. At rest this close to the end: 0
/// (the old rule), or from the least (a finer test might never be met, and the settle never end) to the most, px; ...
const MIN_REST_PX: f64 = 0.01;
const MAX_REST_PX: f64 = 2.0;
/// ... at rest below a speed in this range, px/s (never 0: a px rest test always has a speed it can meet) ...
const MIN_REST_PX_S: f64 = 1.0;
const MAX_REST_PX_S: f64 = 100.0;
/// ... and never approaching the end slower than at most this, px/s.
const MAX_LAND_PX_S: f64 = 200.0;
/// The first-frame keys are clamped to their advertised ranges too: the first tick after idle steps at most this many
/// nominal frames (3 is the old 50 ms clamp) ...
const MAX_IDLE_TICK_FRAMES: f64 = 3.0;
/// ... a key move from rest starting at most this fast, drawer heights/s ...
const MAX_KEY_V0: f64 = 20.0;
/// ... and an opening settle waiting at most this long for the window, ms.
const MAX_GATE_HOLD_MS: Ms = 500.0;
/// The pinned day label prints on over at most this many px of an open: the header's height.
const MAX_LABEL_PRINT_PX: f64 = 24.0;
/// The Reduced Motion fades last at most this long, ms: the advertised range (an endless fade would never end).
const MAX_REDUCE_FADE_MS: Ms = 400.0;
/// The ceiling knee is at most this wide, px: the advertised range.
const MAX_PUSH_KNEE_PX: f64 = 128.0;
/// The pause that ends an undo step is at most this long, ms: the advertised range.
const MAX_UNDO_PAUSE_MS: Ms = 10_000.0;
/// Keys that left motion.toml for the settings (`diagnose` says where they went).
const MOVED_TO_SETTINGS: [&str; 2] = ["edge.view_px", "edge.push_cap_px"];

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SettleCfg {
    pub kind: String,
    pub stiffness: f64,
    pub damping: f64,
    pub ease_ms: Ms,
    pub wall_bounce: f64,
    pub open_overflow: String,
    /// `open_overflow = "damp"`: list scroll after an open runs at this fraction.
    pub damp_factor: f64,
    /// Reduced Motion: the list fades 0 -> 1 over this long instead of sliding open, and a close fades it 1 -> 0 over
    /// it (`reduce_close_fade`), ms; read through `reduce_fade_ms()`.
    pub reduce_fade_ms: Ms,
    /// At rest this close to the end, px (0 = the old rule); read through `landing`.
    pub rest_px: f64,
    /// ... and this slow, px/s.
    pub rest_px_s: f64,
    /// Never approach the end slower than this, px/s (0 = off).
    pub land_px_s: f64,
    /// The drawer's published height lands on whole device pixels.
    pub snap_px: bool,
    /// The first tick after an idle one steps at most this many nominal frames; read through `idle_tick_ms`.
    pub idle_tick_frames: f64,
    /// A key or button move from rest starts at this speed, drawer heights/s; read through `key_v0()`.
    pub key_v0: f64,
    /// An opening settle waits at most this long for the window to have room, ms; read through `gate_hold_ms()`.
    pub gate_hold_ms: Ms,
    /// A settle a key reverses keeps this fraction of its speed; read through `reverse_keep()`.
    pub reverse_keep: f64,
    /// Reduced Motion: a close fades the list out over `reduce_fade_ms`, then the drawer drops (false = a cut).
    pub reduce_close_fade: bool,
    /// The pinned day label fades in over the last this many px of an open (0 = always shown); read through
    /// `label_print_px()`.
    pub label_print_px: f64,
}

impl Default for SettleCfg {
    fn default() -> Self {
        SettleCfg {
            kind: "coast".into(),
            stiffness: 220.0,
            damping: 25.0,
            ease_ms: 220.0,
            wall_bounce: 0.0,
            open_overflow: "absorb".into(),
            damp_factor: 0.25,
            reduce_fade_ms: 120.0,
            rest_px: 0.5,
            rest_px_s: 20.0,
            land_px_s: 60.0,
            snap_px: true,
            idle_tick_frames: 1.0,
            key_v0: 0.0,
            gate_hold_ms: 100.0,
            reverse_keep: 1.0,
            reduce_close_fade: true,
            label_print_px: 6.0,
        }
    }
}

impl SettleCfg {
    /// Unknown names fall back to coast.
    pub fn settle_kind(&self) -> SettleKind {
        match self.kind.as_str() {
            "spring" => SettleKind::Spring,
            "ease" => SettleKind::Ease,
            _ => SettleKind::Coast,
        }
    }

    /// Unknown names fall back to absorb.
    pub fn overflow(&self) -> Overflow {
        match self.open_overflow.as_str() {
            "damp" => Overflow::Damp,
            "pass" => Overflow::Pass,
            _ => Overflow::Absorb,
        }
    }

    pub fn rules(&self) -> SettleRules {
        SettleRules {
            kind: self.settle_kind(),
            k: self.stiffness,
            c: self.damping,
            ease_ms: self.ease_ms,
            bounce: self.wall_bounce,
        }
    }

    /// The drawer's landing, each value clamped to its advertised range (NaN is the default): `rest_px` 0 or
    /// 0.01–2, `rest_px_s` 1–100, `land_px_s` 0–200.
    pub fn landing(&self) -> Landing {
        Landing {
            rest_px: Self::rest_px_used(self.rest_px),
            rest_px_s: Self::rest_px_s_used(self.rest_px_s),
            land_px_s: Self::land_px_s_used(self.land_px_s),
        }
    }

    fn rest_px_used(v: f64) -> f64 {
        match v {
            v if v.is_nan() => SettleCfg::default().rest_px,
            v if v <= 0.0 => 0.0,
            v => v.clamp(MIN_REST_PX, MAX_REST_PX),
        }
    }

    fn rest_px_s_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().rest_px_s } else { v.clamp(MIN_REST_PX_S, MAX_REST_PX_S) }
    }

    fn land_px_s_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().land_px_s } else { v.clamp(0.0, MAX_LAND_PX_S) }
    }

    /// The longest step the first tick after an idle one takes: `idle_tick_frames` (0–3, NaN is the default) nominal
    /// 60 Hz frames, ms.
    pub fn idle_tick_ms(&self) -> Ms {
        Self::idle_tick_frames_used(self.idle_tick_frames) * region::FRAME_MS
    }

    /// A key or button move from rest starts at this speed, drawer heights/s (0–20, NaN is the default).
    pub fn key_v0(&self) -> f64 {
        Self::key_v0_used(self.key_v0)
    }

    /// An opening settle waits at most this long while the window has no room, ms (0–500, NaN is the default).
    pub fn gate_hold_ms(&self) -> Ms {
        Self::gate_hold_ms_used(self.gate_hold_ms)
    }

    /// The fraction of its speed a settle keeps when a key reverses it (0–1, NaN is the default).
    pub fn reverse_keep(&self) -> f64 {
        Self::reverse_keep_used(self.reverse_keep)
    }

    /// Reduced Motion: the list fades in (and a close fades it out) over this long, ms (0–400, NaN is the default).
    pub fn reduce_fade_ms(&self) -> Ms {
        Self::reduce_fade_ms_used(self.reduce_fade_ms)
    }

    /// The pinned day label fades in over the last this many px of an open (0–24, NaN is the default).
    pub fn label_print_px(&self) -> f64 {
        Self::label_print_px_used(self.label_print_px)
    }

    fn idle_tick_frames_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().idle_tick_frames } else { v.clamp(0.0, MAX_IDLE_TICK_FRAMES) }
    }

    fn key_v0_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().key_v0 } else { v.clamp(0.0, MAX_KEY_V0) }
    }

    fn gate_hold_ms_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().gate_hold_ms } else { v.clamp(0.0, MAX_GATE_HOLD_MS) }
    }

    fn reverse_keep_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().reverse_keep } else { v.clamp(0.0, 1.0) }
    }

    fn reduce_fade_ms_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().reduce_fade_ms } else { v.clamp(0.0, MAX_REDUCE_FADE_MS) }
    }

    fn label_print_px_used(v: f64) -> f64 {
        if v.is_nan() { SettleCfg::default().label_print_px } else { v.clamp(0.0, MAX_LABEL_PRINT_PX) }
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct GuardCfg {
    pub timer_ms: Ms,
    pub arrival_lock_ms: Ms,
    pub arrival_ref_px_s: f64,
    pub rescue_px_s: f64,
    pub rescue_ms: Ms,
    pub cadence_ms: Ms,
    pub cadence_hold_ms: Ms,
    /// Phase-less devices (mouse wheels) have no lift: this much silence stands in for one.
    pub idle_lift_ms: Ms,
    /// Phase-less: a gap this long starts a new gesture.
    pub gesture_gap_ms: Ms,
    /// Non-precise devices (mouse wheels) report lines: one line is this many px.
    pub wheel_line_px: f64,
}

impl Default for GuardCfg {
    fn default() -> Self {
        GuardCfg {
            timer_ms: 0.0,
            arrival_lock_ms: 350.0,
            arrival_ref_px_s: 1500.0,
            rescue_px_s: 1200.0,
            rescue_ms: 60.0,
            cadence_ms: 800.0,
            cadence_hold_ms: 150.0,
            idle_lift_ms: 110.0,
            gesture_gap_ms: 150.0,
            wheel_line_px: 40.0,
        }
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct IndicatorCfg {
    pub haptic: bool,
    pub ease_exponent: f64,
    pub follow_stiffness: f64,
    pub follow_damping: f64,
    pub alpha: f64,
    pub armed_alpha: f64,
    pub thickness: f64,
    pub armed_thickness: f64,
    pub max_width_fraction: f64,
    pub chevron_px: f64,
    pub chevron_angle_deg: f64,
    pub wink_ms: Ms,
    pub lift_px: f64,
    pub chevron_thickness_px: f64,
    pub gap_start_p: f64,
    pub gap_spacing_px: f64,
    pub arm_ms: Ms,
    pub hold_floor: f64,
    pub snap_px: bool,
    pub exit_ms: Ms,
    /// The preset at launch (`INDICATOR_PRESETS` or `PRESET_CUSTOM`; any other name runs `preset_run`); a named
    /// preset sets every key from `arm_line` down (`with_preset`). Read through `resolved()`.
    pub preset: String,
    /// Cmd-Shift-P / Cmd-Shift-O step through the presets in the running app.
    pub preset_keys: bool,
    /// The line when the pull arms: "cut" | "fade" | "part" | "tear"; read through `arm_line()`.
    pub arm_line: String,
    /// What the line is made of: "solid" | "dash"; read through `pattern()`.
    pub pattern: String,
    /// The chevron's stroke ends: "square" | "butt"; read through `chevron_cap()`.
    pub chevron_cap: String,
    /// A folded chevron's stroke steps from `thickness` to `chevron_thickness_px` as it arms.
    pub stroke_grows: bool,
    /// The arm value: "ramp" | "chase"; read through `arm_curve()`.
    pub arm_curve: String,
    /// A pull that ends armed without committing steps out at once.
    pub cancel_exit: bool,
    /// The commit lift and fold: "linear" | "ease"; read through `wink_curve()`.
    pub wink_curve: String,
    /// How much the close chevron fades while it folds, 0–1.
    pub fold_fade: f64,
    /// The line reaches full opacity at this fill (0 = at once), 0–0.5.
    pub enter_p: f64,
    /// A commit always ends on the chevron, even if no frame saw the pull armed.
    pub commit_arms: bool,
    /// The open gap closes as a released line retracts.
    pub gap_retracts: bool,
    /// The fill is never further than this from the finger (1 = no limit), 0.005–1.
    pub follow_max_lag: f64,
    /// The spring when no finger is down (0 = the follow spring); read through `retract()`.
    pub retract_stiffness: f64,
    pub retract_damping: f64,
    /// The open ^: "stroke" | "fold"; read through `open_chevron()`.
    pub open_chevron: String,
    /// The mark's amber point on the chevron's apex while armed.
    pub vertex: bool,
}

/// The line when the pull arms: today's cut, a fade at the line's own weight, Shutter's parting ends, or
/// Dash's tear (the dashes cut out one by one; on a solid line it acts as `Fade`).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ArmLine {
    Cut,
    Fade,
    Part,
    Tear,
}

/// What the line is made of: today's solid stroke, or Dash's dashes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pattern {
    Solid,
    Dash,
}

/// How the arm value moves: today's eased ramp, or a chase (fast start both ways).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ArmCurve {
    Ramp,
    Chase,
}

/// The commit lift and fold: linear, or eased out.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WinkCurve {
    Linear,
    Ease,
}

/// How the open ^ is born: stroked from its apex into the gap, or folded up from the line's center.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum OpenChevron {
    Stroke,
    Fold,
}

/// The chevron's stroke ends.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ChevronCap {
    Square,
    Butt,
}

/// The named indicator presets, in the order the preset keys step through them.
pub const INDICATOR_PRESETS: [&str; 2] = ["shutter", "dash"];
/// The preset a file with no `preset` key runs, and any name that is not a preset.
pub const DEFAULT_PRESET: &str = "shutter";
/// The preset that runs the file's keys as written.
pub const PRESET_CUSTOM: &str = "custom";
/// Dash's name before 2026-11-19: a file that saved it still runs Dash.
const RENAMED_PRESETS: [(&str, &str); 1] = [("perforation", "dash")];
/// Presets until 2026-11-19: a file naming one runs the default, and `diagnose` says so. Their rules are reachable
/// through `custom`.
const FORMER_PRESETS: [&str; 4] = ["today", "tight-split", "tight-leash", "shutter-vertex"];
const ARM_LINES: [&str; 4] = ["cut", "fade", "part", "tear"];
const PATTERNS: [&str; 2] = ["solid", "dash"];
const CHEVRON_CAPS: [&str; 2] = ["square", "butt"];
const ARM_CURVES: [&str; 2] = ["ramp", "chase"];
const WINK_CURVES: [&str; 2] = ["linear", "ease"];
const OPEN_CHEVRONS: [&str; 2] = ["stroke", "fold"];
/// The line reaches full opacity at a fill of at most this.
const MAX_ENTER_P: f64 = 0.5;
/// The tightest leash on the fill: a tighter one would be the finger itself.
const MIN_FOLLOW_MAX_LAG: f64 = 0.005;
/// The retract spring is at most this stiff, 1/s^2, and this damped, 1/s: the advertised ranges.
const MAX_RETRACT_STIFFNESS: f64 = 8000.0;
const MAX_RETRACT_DAMPING: f64 = 200.0;
/// The lowest fill shown while a rhythm hold is pending: the advertised range is 0.8–1.0.
const MIN_HOLD_FLOOR: f64 = 0.8;

impl Default for IndicatorCfg {
    fn default() -> Self {
        IndicatorCfg {
            haptic: true,
            ease_exponent: 1.0,
            follow_stiffness: 1200.0,
            follow_damping: 70.0,
            alpha: 0.55,
            armed_alpha: 0.9,
            thickness: 2.0,
            armed_thickness: 3.0,
            max_width_fraction: 0.85,
            chevron_px: 14.0,
            chevron_angle_deg: 35.0,
            wink_ms: 120.0,
            lift_px: 3.0,
            chevron_thickness_px: 4.0,
            gap_start_p: 0.75,
            gap_spacing_px: 6.0,
            arm_ms: 120.0,
            hold_floor: 0.94,
            snap_px: true,
            exit_ms: 60.0,
            preset: DEFAULT_PRESET.into(),
            preset_keys: false,
            // From here down the defaults are today's indicator (what `custom` runs, and what a dump writes for a key
            // never set); a named preset sets them all.
            arm_line: "cut".into(),
            pattern: "solid".into(),
            chevron_cap: "square".into(),
            stroke_grows: false,
            arm_curve: "ramp".into(),
            cancel_exit: false,
            wink_curve: "linear".into(),
            fold_fade: 1.0,
            enter_p: 0.0,
            commit_arms: false,
            gap_retracts: false,
            follow_max_lag: 1.0,
            retract_stiffness: 0.0,
            retract_damping: 0.0,
            open_chevron: "stroke".into(),
            vertex: false,
        }
    }
}

impl IndicatorCfg {
    /// The preset `name` runs: a preset or `custom` itself, a renamed one under its new name, anything else the
    /// default.
    pub fn preset_run(name: &str) -> &'static str {
        if name == PRESET_CUSTOM {
            return PRESET_CUSTOM;
        }
        let named = INDICATOR_PRESETS.into_iter().find(|p| *p == name);
        let renamed = RENAMED_PRESETS.into_iter().find(|(old, _)| *old == name).map(|(_, new)| new);
        named.or(renamed).unwrap_or(DEFAULT_PRESET)
    }

    /// The name the preset keys show for the preset `name` runs.
    pub fn preset_label(name: &str) -> &'static str {
        match Self::preset_run(name) {
            "dash" => "Dash",
            PRESET_CUSTOM => "Custom (motion.toml)",
            _ => "Shutter",
        }
    }

    /// A copy named `name` with the keys of the preset it runs (`preset_run`): every key from `arm_line` down, and the
    /// follow spring. `PRESET_CUSTOM` changes only the name.
    pub fn with_preset(&self, name: &str) -> IndicatorCfg {
        let mut c = IndicatorCfg { preset: name.into(), ..self.clone() };
        let run = Self::preset_run(name);
        if run == PRESET_CUSTOM {
            return c;
        }
        // Shutter: the ends part, the open ^ folds up; Dash is Shutter on a dashed line that tears.
        let dash = run == "dash";
        c.arm_line = (if dash { "tear" } else { "part" }).into();
        c.pattern = (if dash { "dash" } else { "solid" }).into();
        c.chevron_cap = "butt".into();
        c.stroke_grows = true;
        c.arm_curve = "chase".into();
        c.cancel_exit = true;
        c.wink_curve = "ease".into();
        c.fold_fade = 0.0;
        c.enter_p = 0.074;
        c.commit_arms = true;
        c.gap_retracts = true;
        c.follow_max_lag = 1.0;
        (c.retract_stiffness, c.retract_damping) = (1200.0, 70.0);
        c.open_chevron = "fold".into();
        c.vertex = false;
        (c.follow_stiffness, c.follow_damping) = (4000.0, 126.0);
        c
    }

    /// The config the indicator runs: this one under its own preset, every new value in its range (NaN is the
    /// default). This is the only config `Indicator` reads.
    pub fn resolved(&self) -> IndicatorCfg {
        let mut c = self.with_preset(&self.preset);
        c.fold_fade = Self::fold_fade_used(c.fold_fade);
        c.enter_p = Self::enter_p_used(c.enter_p);
        c.follow_max_lag = Self::follow_max_lag_used(c.follow_max_lag);
        c.retract_stiffness = Self::retract_stiffness_used(c.retract_stiffness);
        c.retract_damping = Self::retract_damping_used(c.retract_damping);
        c.hold_floor = Self::hold_floor_used(c.hold_floor);
        c
    }

    /// Unknown names give today's cut.
    pub fn arm_line(&self) -> ArmLine {
        match self.arm_line.as_str() {
            "fade" => ArmLine::Fade,
            "part" => ArmLine::Part,
            "tear" => ArmLine::Tear,
            _ => ArmLine::Cut,
        }
    }

    /// Unknown names give today's solid line.
    pub fn pattern(&self) -> Pattern {
        if self.pattern == "dash" { Pattern::Dash } else { Pattern::Solid }
    }

    /// Unknown names give today's ramp.
    pub fn arm_curve(&self) -> ArmCurve {
        if self.arm_curve == "chase" { ArmCurve::Chase } else { ArmCurve::Ramp }
    }

    /// Unknown names give today's linear wink.
    pub fn wink_curve(&self) -> WinkCurve {
        if self.wink_curve == "ease" { WinkCurve::Ease } else { WinkCurve::Linear }
    }

    /// Unknown names give today's stroke.
    pub fn open_chevron(&self) -> OpenChevron {
        if self.open_chevron == "fold" { OpenChevron::Fold } else { OpenChevron::Stroke }
    }

    /// Unknown names give today's square ends.
    pub fn chevron_cap(&self) -> ChevronCap {
        if self.chevron_cap == "butt" { ChevronCap::Butt } else { ChevronCap::Square }
    }

    /// The spring when no finger is down, (stiffness, damping): the retract pair, or the follow pair unless
    /// `retract_stiffness > 0` (so NaN is the follow pair too).
    pub fn retract(&self) -> (f64, f64) {
        if self.retract_stiffness > 0.0 {
            (self.retract_stiffness, self.retract_damping)
        } else {
            (self.follow_stiffness, self.follow_damping)
        }
    }

    fn fold_fade_used(v: f64) -> f64 {
        if v.is_nan() { IndicatorCfg::default().fold_fade } else { v.clamp(0.0, 1.0) }
    }

    fn enter_p_used(v: f64) -> f64 {
        if v.is_nan() { IndicatorCfg::default().enter_p } else { v.clamp(0.0, MAX_ENTER_P) }
    }

    fn follow_max_lag_used(v: f64) -> f64 {
        match v {
            v if v.is_nan() || v <= 0.0 => IndicatorCfg::default().follow_max_lag,
            v => v.clamp(MIN_FOLLOW_MAX_LAG, 1.0),
        }
    }

    fn retract_stiffness_used(v: f64) -> f64 {
        if v.is_nan() { IndicatorCfg::default().retract_stiffness } else { v.clamp(0.0, MAX_RETRACT_STIFFNESS) }
    }

    fn retract_damping_used(v: f64) -> f64 {
        if v.is_nan() { IndicatorCfg::default().retract_damping } else { v.clamp(0.0, MAX_RETRACT_DAMPING) }
    }

    /// NaN is the default (a NaN floor would leave the fill NaN for good); out of 0.8–1 is clamped, and `diagnose`
    /// says so.
    fn hold_floor_used(v: f64) -> f64 {
        if v.is_nan() { IndicatorCfg::default().hold_floor } else { v.clamp(MIN_HOLD_FLOOR, 1.0) }
    }

    /// The keys a named preset sets on `self` that differ from `other`'s (NaN differs from everything).
    fn governed_differing(&self, other: &IndicatorCfg) -> Vec<&'static str> {
        let (a, b) = (self, other);
        let keys = [
            ("arm_line", a.arm_line != b.arm_line),
            ("pattern", a.pattern != b.pattern),
            ("chevron_cap", a.chevron_cap != b.chevron_cap),
            ("stroke_grows", a.stroke_grows != b.stroke_grows),
            ("arm_curve", a.arm_curve != b.arm_curve),
            ("cancel_exit", a.cancel_exit != b.cancel_exit),
            ("wink_curve", a.wink_curve != b.wink_curve),
            ("fold_fade", a.fold_fade != b.fold_fade),
            ("enter_p", a.enter_p != b.enter_p),
            ("commit_arms", a.commit_arms != b.commit_arms),
            ("gap_retracts", a.gap_retracts != b.gap_retracts),
            ("follow_max_lag", a.follow_max_lag != b.follow_max_lag),
            ("retract_stiffness", a.retract_stiffness != b.retract_stiffness),
            ("retract_damping", a.retract_damping != b.retract_damping),
            ("open_chevron", a.open_chevron != b.open_chevron),
            ("vertex", a.vertex != b.vertex),
            ("follow_stiffness", a.follow_stiffness != b.follow_stiffness),
            ("follow_damping", a.follow_damping != b.follow_damping),
        ];
        keys.into_iter().filter(|&(_, d)| d).map(|(k, _)| k).collect()
    }
}

/// A preset until 2026-11-19 (`FORMER_PRESETS`) as the `custom` config it was over the defaults: `today` is the
/// defaults as written (the original indicator). Their rules are reachable through `custom` only now, and the tests
/// keep them exercised.
#[cfg(any(test, feature = "test-support"))]
pub fn former_preset(name: &str) -> IndicatorCfg {
    let shutter = IndicatorCfg::default().with_preset("shutter");
    let split = IndicatorCfg { arm_line: "fade".into(), open_chevron: "stroke".into(), ..shutter.clone() };
    let c = match name {
        "today" => IndicatorCfg::default(),
        "tight-split" => split,
        "tight-leash" => IndicatorCfg {
            follow_stiffness: 1200.0,
            follow_damping: 70.0,
            retract_stiffness: 0.0,
            retract_damping: 0.0,
            follow_max_lag: 0.03,
            ..split
        },
        "shutter-vertex" => IndicatorCfg { vertex: true, ..shutter },
        _ => panic!("not a former preset: {name}"),
    };
    IndicatorCfg { preset: PRESET_CUSTOM.into(), ..c }
}

/// Search, note and popup views: the enter / exit fade and slide.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ViewsCfg {
    pub fade_ms: Ms,
    pub slide_px: f64,
    /// The search results near the menu bar (`sizer::RESULTS_CEILINGS`): "push", "shorten", "flip" (side picked at
    /// open), "flip-live" (the default: above until they outgrow it, then below for the rest of the search).
    pub results_ceiling: String,
    /// The search results region opens and closes (and the card yields) on "spring" or "ease".
    pub results_settle: String,
    /// Its spring: stiffness and damping (the drawer's settle values, so the two feel alike).
    pub results_stiff: f64,
    pub results_damp: f64,
    /// `results_settle = "ease"`: the duration, ms.
    pub results_ease_ms: Ms,
    /// `flip-live`'s flip runs the results settle this many times faster (see `flip_rules`).
    pub flip_speed: f64,
}

impl Default for ViewsCfg {
    fn default() -> Self {
        ViewsCfg {
            fade_ms: 120.0,
            slide_px: 8.0,
            results_ceiling: "flip-live".into(),
            results_settle: "spring".into(),
            results_stiff: 220.0,
            results_damp: 25.0,
            results_ease_ms: 200.0,
            flip_speed: 2.0,
        }
    }
}

impl ViewsCfg {
    /// The results region's settle. Unknown names fall back to spring; a spring always pulls (`results_stiff` at least
    /// `MIN_RESULTS_STIFF`) and never feeds energy in (`results_damp` at least 0).
    pub fn results_rules(&self) -> SettleRules {
        let kind = if self.results_settle == "ease" { SettleKind::Ease } else { SettleKind::Spring };
        let k = self.results_stiff.max(MIN_RESULTS_STIFF);
        SettleRules { kind, k, c: self.results_damp.max(0.0), ease_ms: self.results_ease_ms.max(0.0), bounce: 0.0 }
    }

    /// `flip_speed`, kept in `[1, MAX_FLIP_SPEED]` (NaN is 1).
    pub fn flip_speed(&self) -> f64 {
        if self.flip_speed.is_nan() { 1.0 } else { self.flip_speed.clamp(1.0, MAX_FLIP_SPEED) }
    }

    /// The settle while `flip-live` flips (the old side closing, the bar's slot, the new side's first opening):
    /// `results_rules` sped up by `flip_speed`.
    pub fn flip_rules(&self) -> SettleRules {
        self.results_rules().sped(self.flip_speed())
    }
}

/// A spring from tuned numbers: stiffness within `MIN_JUMP_STIFF`..=`MAX_JUMP_STIFF`, damping at least `MIN_JUMP_DAMP`.
/// Not `f64::clamp`: that returns NaN for NaN, and a NaN setting must land on the floor.
#[allow(clippy::manual_clamp)]
fn clamped_spring(stiff: f64, damp: f64) -> Spring {
    Spring { k: stiff.max(MIN_JUMP_STIFF).min(MAX_JUMP_STIFF), c: damp.max(MIN_JUMP_DAMP) }
}

/// The Settings window. Dev-only: no user setting reaches these.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SettingsCfg {
    /// The index jump's spring: stiffness and damping (ζ ≈ 0.72, a slight overshoot).
    pub jump_stiff: f64,
    pub jump_damp: f64,
}

impl Default for SettingsCfg {
    fn default() -> Self {
        SettingsCfg { jump_stiff: 420.0, jump_damp: 29.5 }
    }
}

impl SettingsCfg {
    /// The index jump's spring: it always pulls (stiffness at least `MIN_JUMP_STIFF`), never too hard for its substep
    /// (at most `MAX_JUMP_STIFF`) and always lands (damping at least `MIN_JUMP_DAMP`). NaN is the floor too.
    pub fn jump(&self) -> Spring {
        clamped_spring(self.jump_stiff, self.jump_damp)
    }
}

/// The picture viewer. Dev-only: no user setting reaches these.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct ViewerCfg {
    /// The zoom's spring stiffness (with the default damping it is critically damped: at rest in about 270 ms).
    pub zoom_stiff: f64,
    /// The zoom's spring damping.
    pub zoom_damp: f64,
}

impl Default for ViewerCfg {
    fn default() -> Self {
        ViewerCfg { zoom_stiff: 900.0, zoom_damp: 60.0 }
    }
}

impl ViewerCfg {
    /// The zoom's spring, clamped as `SettingsCfg::jump` is: it always pulls, steps stably and always lands.
    pub fn zoom(&self) -> Spring {
        clamped_spring(self.zoom_stiff, self.zoom_damp)
    }
}

/// The panel's editor.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct EditorCfg {
    /// Typing after a pause this long starts a new undo step, ms.
    pub undo_pause_ms: Ms,
}

impl Default for EditorCfg {
    fn default() -> Self {
        EditorCfg { undo_pause_ms: 1000.0 }
    }
}

impl EditorCfg {
    /// `undo_pause_ms` (0–10000, NaN is the default) as a duration, which can't be made of a negative one.
    pub fn undo_pause(&self) -> Duration {
        Duration::from_secs_f64(Self::undo_pause_ms_used(self.undo_pause_ms) / 1000.0)
    }

    fn undo_pause_ms_used(v: f64) -> f64 {
        if v.is_nan() { EditorCfg::default().undo_pause_ms } else { v.clamp(0.0, MAX_UNDO_PAUSE_MS) }
    }
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct MotionConfig {
    pub edge: EdgeCfg,
    pub settle: SettleCfg,
    pub guard: GuardCfg,
    pub scrub_multiplier: f64,
    /// The scrub callout stays this long after Option-scrolling stops, ms.
    pub scrub_fade_delay_ms: f64,
    /// ... then fades out over this, ms.
    pub scrub_fade_ms: f64,
    pub indicator: IndicatorCfg,
    pub views: ViewsCfg,
    pub settings: SettingsCfg,
    pub viewer: ViewerCfg,
    pub editor: EditorCfg,
}

impl Default for MotionConfig {
    fn default() -> Self {
        MotionConfig {
            edge: EdgeCfg::default(),
            settle: SettleCfg::default(),
            guard: GuardCfg::default(),
            scrub_multiplier: 8.0,
            scrub_fade_delay_ms: 400.0,
            scrub_fade_ms: 200.0,
            indicator: IndicatorCfg::default(),
            views: ViewsCfg::default(),
            settings: SettingsCfg::default(),
            viewer: ViewerCfg::default(),
            editor: EditorCfg::default(),
        }
    }
}

/// What the user's settings say over motion.toml: each `Some` wins every time the config is applied (a tune reload
/// too), `None` keeps the file's value. The max list height is always the settings'.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overrides {
    /// `[views] results_ceiling`.
    pub results_ceiling: Option<&'static str>,
    /// `[indicator] haptic`.
    pub haptic: Option<bool>,
    pub scrub_multiplier: Option<f64>,
    /// `[edge] view_px` and `push_cap_px`, px.
    pub max_list_h: f64,
}

impl Default for Overrides {
    fn default() -> Self {
        Overrides { results_ceiling: None, haptic: None, scrub_multiplier: None, max_list_h: DEFAULT_MAX_LIST_H }
    }
}

impl Overrides {
    pub fn from_settings(s: &notrino_core::Settings) -> Overrides {
        use notrino_core::ResultsPlacement;
        Overrides {
            results_ceiling: s.results_placement.map(|p| match p {
                ResultsPlacement::Flip => "flip-live",
                ResultsPlacement::Push => "push",
            }),
            haptic: s.haptic,
            scrub_multiplier: s.scrub_speed.map(f64::from),
            max_list_h: f64::from(s.max_list_h),
        }
    }
}

/// `motion.toml` in the config home (`notrino_core::config::home`): `~/Library/Application Support/Notrino/motion.toml`
/// on macOS.
pub fn user_path() -> PathBuf {
    notrino_core::config::home().join("motion.toml")
}

/// One `key = value  # comment` line, aligned.
fn kv(out: &mut String, key: &str, value: impl std::fmt::Debug, comment: &str) {
    let v = format!("{value:?}");
    out.push_str(&format!("{key:<20} = {v:<9} # {comment}\n"));
}

impl MotionConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// This config with the user's settings over it.
    pub fn with(&self, o: &Overrides) -> MotionConfig {
        let mut c = self.clone();
        if let Some(r) = o.results_ceiling {
            c.views.results_ceiling = r.into();
        }
        if let Some(h) = o.haptic {
            c.indicator.haptic = h;
        }
        if let Some(m) = o.scrub_multiplier {
            c.scrub_multiplier = m;
        }
        c.edge.view_px = o.max_list_h;
        c.edge.push_cap_px = o.max_list_h;
        c
    }

    /// Things in `text` that parse but do nothing: keys the config does not have (a typo, or a removed key), unknown
    /// names (which silently fall back), values outside their ranges, and `[indicator]` keys the file's named preset
    /// overrides (those it writes away from their defaults). Empty for a file that does not parse.
    pub fn diagnose(text: &str) -> Vec<String> {
        let Ok(toml::Value::Table(got)) = text.parse::<toml::Value>() else { return vec![] };
        let Ok(toml::Value::Table(known)) = Self::default().render().parse::<toml::Value>() else { return vec![] };
        let mut out = vec![];
        fn walk(got: &toml::Table, known: &toml::Table, path: &str, out: &mut Vec<String>) {
            for (k, v) in got {
                let full = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match (known.get(k), v) {
                    (None, _) if MOVED_TO_SETTINGS.contains(&full.as_str()) => {
                        out.push(format!("`{full}` is now settings.toml's `max_list_h` (Max list height)"))
                    }
                    (None, _) => out.push(format!("unknown key `{full}`")),
                    (Some(toml::Value::Table(kt)), toml::Value::Table(gt)) => walk(gt, kt, &full, out),
                    _ => {}
                }
            }
        }
        walk(&got, &known, "", &mut out);
        let name = |key: &str| got.get("settle").and_then(|t| t.get(key)).and_then(|v| v.as_str());
        if let Some(k) = name("kind").filter(|k| !SETTLE_KINDS.contains(k)) {
            out.push(format!("unknown settle.kind \"{k}\" (use {})", SETTLE_KINDS.join(" | ")));
        }
        if let Some(k) = name("open_overflow").filter(|k| !OVERFLOWS.contains(k)) {
            out.push(format!("unknown settle.open_overflow \"{k}\" (use {})", OVERFLOWS.join(" | ")));
        }
        let name_at = |t: &str, key: &str| got.get(t).and_then(|t| t.get(key)).and_then(|v| v.as_str());
        if let Some(k) = name_at("edge", "ceiling") {
            if !CEILINGS.contains(&k) {
                out.push(format!("unknown edge.ceiling \"{k}\" (use {})", CEILINGS.join(" | ")));
            } else if k == "flip" {
                out.push("edge.ceiling = \"flip\" is not supported for the history; it acts as \"push\"".into());
            }
        }
        if let Some(k) = name_at("views", "results_ceiling").filter(|k| !RESULTS_CEILINGS.contains(k)) {
            out.push(format!("unknown views.results_ceiling \"{k}\" (use {})", RESULTS_CEILINGS.join(" | ")));
        }
        if let Some(k) = name_at("views", "results_settle").filter(|k| !RESULTS_SETTLES.contains(k)) {
            out.push(format!("unknown views.results_settle \"{k}\" (use {})", RESULTS_SETTLES.join(" | ")));
        }
        let custom = name_at("indicator", "preset") == Some(PRESET_CUSTOM);
        if let Some(k) = name_at("indicator", "preset").filter(|k| !custom && !INDICATOR_PRESETS.contains(k)) {
            let (run, names) = (IndicatorCfg::preset_run(k), INDICATOR_PRESETS.join(" | "));
            out.push(if RENAMED_PRESETS.iter().any(|(old, _)| *old == k) {
                format!("indicator.preset = \"{k}\" was renamed \"{run}\"; using \"{run}\"")
            } else if FORMER_PRESETS.contains(&k) {
                format!("indicator.preset = \"{k}\" is no longer a preset (use {names} | {PRESET_CUSTOM}); using \"{run}\"")
            } else {
                format!("unknown indicator.preset \"{k}\" (use {names} | {PRESET_CUSTOM}); using \"{run}\"")
            });
        }
        let modes: [(&str, &[&str]); 6] = [
            ("arm_line", &ARM_LINES),
            ("pattern", &PATTERNS),
            ("chevron_cap", &CHEVRON_CAPS),
            ("arm_curve", &ARM_CURVES),
            ("wink_curve", &WINK_CURVES),
            ("open_chevron", &OPEN_CHEVRONS),
        ];
        for (key, names) in modes {
            if let Some(k) = name_at("indicator", key).filter(|k| !names.contains(k)) {
                out.push(format!("unknown indicator.{key} \"{k}\" (use {})", names.join(" | ")));
            }
        }
        if custom && name_at("indicator", "arm_line") == Some("tear") && name_at("indicator", "pattern") != Some("dash") {
            out.push("indicator.arm_line = \"tear\" needs pattern = \"dash\"; on a solid line it acts as \"fade\"".into());
        }
        if let Ok(parsed) = Self::parse(text) {
            let i = &parsed.indicator;
            // A preset by its name or its old one; a former or unknown name has its own line above, and only that.
            let renamed = RENAMED_PRESETS.iter().any(|(old, _)| *old == i.preset);
            if INDICATOR_PRESETS.contains(&i.preset.as_str()) || renamed {
                let written = |k: &&str| got.get("indicator").and_then(|t| t.get(*k)).is_some();
                // A key at its default is what a ⌘S dump (`render`) writes for a key the user never set: not news.
                let set = i.governed_differing(&IndicatorCfg::default());
                let keys: Vec<_> =
                    i.governed_differing(&i.resolved()).into_iter().filter(written).filter(|k| set.contains(k)).collect();
                if !keys.is_empty() {
                    let default = if name_at("indicator", "preset").is_none() { " (the default)" } else { "" };
                    out.push(format!(
                        "indicator.preset = \"{}\"{default} overrides {} (use preset = \"custom\" to run the file's values)",
                        i.preset,
                        keys.join(", ")
                    ));
                }
            }
        }
        let num = |t: &str, key: &str| got.get(t).and_then(|t| t.get(key)).and_then(|v| v.as_float().or(v.as_integer().map(|i| i as f64)));
        let mut clamped = vec![
            ("settle", "rest_px", SettleCfg::rest_px_used as fn(f64) -> f64, format!("0 or {MIN_REST_PX}–{MAX_REST_PX}")),
            ("settle", "rest_px_s", SettleCfg::rest_px_s_used, format!("{MIN_REST_PX_S}–{MAX_REST_PX_S}")),
            ("settle", "land_px_s", SettleCfg::land_px_s_used, format!("0–{MAX_LAND_PX_S}")),
            ("settle", "idle_tick_frames", SettleCfg::idle_tick_frames_used, format!("0–{MAX_IDLE_TICK_FRAMES}")),
            ("settle", "key_v0", SettleCfg::key_v0_used, format!("0–{MAX_KEY_V0}")),
            ("settle", "gate_hold_ms", SettleCfg::gate_hold_ms_used, format!("0–{MAX_GATE_HOLD_MS}")),
            ("settle", "reverse_keep", SettleCfg::reverse_keep_used, "0–1".into()),
            ("settle", "reduce_fade_ms", SettleCfg::reduce_fade_ms_used, format!("0–{MAX_REDUCE_FADE_MS}")),
            ("settle", "label_print_px", SettleCfg::label_print_px_used, format!("0–{MAX_LABEL_PRINT_PX}")),
            ("edge", "push_knee_px", EdgeCfg::push_knee_px_used, format!("0–{MAX_PUSH_KNEE_PX}")),
            ("editor", "undo_pause_ms", EditorCfg::undo_pause_ms_used, format!("0–{MAX_UNDO_PAUSE_MS}")),
            // No preset sets it, so under every preset.
            ("indicator", "hold_floor", IndicatorCfg::hold_floor_used, format!("{MIN_HOLD_FLOOR}–1")),
        ];
        if custom {
            // Under a named preset these are its values, and the override line names any the file writes.
            clamped.extend([
                ("indicator", "fold_fade", IndicatorCfg::fold_fade_used as fn(f64) -> f64, "0–1".into()),
                ("indicator", "enter_p", IndicatorCfg::enter_p_used, format!("0–{MAX_ENTER_P}")),
                ("indicator", "follow_max_lag", IndicatorCfg::follow_max_lag_used, format!("{MIN_FOLLOW_MAX_LAG}–1")),
                ("indicator", "retract_stiffness", IndicatorCfg::retract_stiffness_used, format!("0–{MAX_RETRACT_STIFFNESS}")),
                ("indicator", "retract_damping", IndicatorCfg::retract_damping_used, format!("0–{MAX_RETRACT_DAMPING}")),
            ]);
        }
        for (table, key, used, range) in clamped {
            if let Some(v) = num(table, key).filter(|&v| v.is_nan() || used(v) != v) {
                out.push(format!("{table}.{key} = {v} is outside {range}; using {}", used(v)));
            }
        }
        if let Some(k) = num("views", "results_stiff").filter(|k| k.is_nan() || *k < MIN_RESULTS_STIFF) {
            out.push(format!("views.results_stiff = {k} never arrives; using {MIN_RESULTS_STIFF}"));
        }
        if let Some(c) = num("views", "results_damp").filter(|c| c.is_nan() || *c < 0.0) {
            out.push(format!("views.results_damp = {c} is below 0; using 0"));
        }
        if let Some(s) = num("views", "flip_speed").filter(|s| s.is_nan() || *s < 1.0 || *s > MAX_FLIP_SPEED) {
            let to = if s > MAX_FLIP_SPEED { MAX_FLIP_SPEED } else { 1.0 };
            out.push(format!("views.flip_speed = {s} is outside 1–{MAX_FLIP_SPEED}; using {to}"));
        }
        if let Some(k) = num("settings", "jump_stiff").filter(|k| k.is_nan() || *k < MIN_JUMP_STIFF) {
            out.push(format!("settings.jump_stiff = {k} is below {MIN_JUMP_STIFF}; using {MIN_JUMP_STIFF}"));
        }
        if let Some(k) = num("settings", "jump_stiff").filter(|k| *k > MAX_JUMP_STIFF) {
            out.push(format!("settings.jump_stiff = {k} is too stiff to step stably; using {MAX_JUMP_STIFF}"));
        }
        if let Some(c) = num("settings", "jump_damp").filter(|c| c.is_nan() || *c < MIN_JUMP_DAMP) {
            out.push(format!("settings.jump_damp = {c} never lands; using {MIN_JUMP_DAMP}"));
        }
        if let Some(k) = num("viewer", "zoom_stiff").filter(|k| k.is_nan() || *k < MIN_JUMP_STIFF) {
            out.push(format!("viewer.zoom_stiff = {k} is below {MIN_JUMP_STIFF}; using {MIN_JUMP_STIFF}"));
        }
        if let Some(k) = num("viewer", "zoom_stiff").filter(|k| *k > MAX_JUMP_STIFF) {
            out.push(format!("viewer.zoom_stiff = {k} is too stiff to step stably; using {MAX_JUMP_STIFF}"));
        }
        if let Some(c) = num("viewer", "zoom_damp").filter(|c| c.is_nan() || *c < MIN_JUMP_DAMP) {
            out.push(format!("viewer.zoom_damp = {c} never lands; using {MIN_JUMP_DAMP}"));
        }
        out
    }

    /// Missing file -> defaults. A file that does not parse -> defaults, with a message on stderr.
    /// Keys and names that parse but do nothing are reported on stderr too.
    pub fn load(path: &Path) -> MotionConfig {
        let Ok(text) = std::fs::read_to_string(path) else {
            return MotionConfig::default();
        };
        for w in Self::diagnose(&text) {
            log::warn!("{}: {w}; ignored", path.display());
        }
        match Self::parse(&text) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("{}: {e}; using default motion params", path.display());
                MotionConfig::default()
            }
        }
    }

    /// The file, with a `# unit, sane range` comment per key.
    pub fn render(&self) -> String {
        let (e, s, g, i) = (&self.edge, &self.settle, &self.guard, &self.indicator);
        let mut o = String::new();
        o.push_str(
            "# Notrino motion params: every feel value. Edit and save; ranges are sane limits, not enforced.\n\
             # settings.toml wins where it sets results_placement, haptic or scrub_speed; the list height is its max_list_h.\n\n",
        );
        kv(&mut o, "scrub_multiplier", self.scrub_multiplier, "scroll speed multiplier while Option is held; 1–30");
        kv(&mut o, "scrub_fade_delay_ms", self.scrub_fade_delay_ms, "the scrub date callout stays this long after Option-scrolling stops, ms; 0–2000");
        kv(&mut o, "scrub_fade_ms", self.scrub_fade_ms, "... then fades out over this, ms; 0–1000");
        o.push('\n');
        o.push_str(
            "[edge]  # one commit rule for both edges: open (pull at compose) and close (pull at the newest row)\n",
        );
        kv(&mut o, "detent_px", e.detent_px, "px of finger travel in the resistance zone; 0–250");
        kv(&mut o, "detent_give", e.detent_give, "effective px per finger px inside the detent; 0.02–1");
        kv(&mut o, "gain", e.gain, "effective px per finger px after the detent; 0.3–4");
        kv(&mut o, "commit_px", e.commit_px, "px of effective pull to arm; 60–200");
        kv(&mut o, "rubber_cap_px", e.rubber_cap_px, "the rubber band never stretches this far, px; 30–150");
        kv(
            &mut o,
            "rubber_coef",
            e.rubber_coef,
            "stiffness of the rubber-band curve (higher = reaches the cap sooner); 0.2–1.5",
        );
        kv(&mut o, "band_stiffness", e.band_stiffness, "rubber-band spring-back stiffness, 1/s^2; 50–600");
        kv(&mut o, "band_damping", e.band_damping, "its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–60");
        kv(
            &mut o,
            "momentum_bounce",
            e.momentum_bounce,
            "momentum arriving at an edge bounces the band by this fraction of its distance; 0–1",
        );
        kv(
            &mut o,
            "blocked_feed",
            e.blocked_feed,
            "a pull the guard blocked travels at this fraction and can never commit; 0–1",
        );
        kv(
            &mut o,
            "top_bounce",
            e.top_bounce,
            "momentum into the oldest edge stretches the list band by this fraction of the overshoot; 0–1",
        );
        kv(&mut o, "ceiling", &e.ceiling, "the drawer near the menu bar: \"push\" moves the card down, \"shorten\" caps the list; push | shorten");
        kv(&mut o, "push_knee_px", e.push_knee_px, "near the menu bar the edge eases into the bar over this many px as the card starts down (0 = at once); 0–128");
        o.push_str("\n[settle]  # drawer animation after a commit (same for open and close)\n");
        kv(&mut o, "kind", &s.kind, "\"coast\" | \"spring\" | \"ease\"");
        kv(&mut o, "stiffness", s.stiffness, "pull toward the end state, 1/s^2; 0–400");
        kv(&mut o, "damping", s.damping, "spring damping or coast friction, 1/s; 1–60");
        kv(&mut o, "ease_ms", s.ease_ms, "duration when kind = \"ease\", ms; 0–800");
        kv(&mut o, "wall_bounce", s.wall_bounce, "rebound off the open/closed wall; 0–0.9");
        kv(&mut o, "open_overflow", &s.open_overflow, "leftover momentum once open: \"absorb\" | \"damp\" | \"pass\"");
        kv(
            &mut o,
            "damp_factor",
            s.damp_factor,
            "scroll speed fraction after an open when open_overflow = \"damp\"; 0–1",
        );
        kv(&mut o, "reduce_fade_ms", s.reduce_fade_ms, "Reduced Motion: the list fades in over this instead of sliding (and out, on a close), ms; 0–400");
        kv(
            &mut o,
            "rest_px",
            s.rest_px,
            "at rest this close to the end, px (0 = the old rule: 0.004 of the travel, 0.08 /s); 0 or 0.01–2",
        );
        kv(&mut o, "rest_px_s", s.rest_px_s, "... and this slow, px/s; 1–100");
        kv(&mut o, "land_px_s", s.land_px_s, "never approach the end slower than this, px/s (0 = off); 0–200");
        kv(&mut o, "snap_px", s.snap_px, "the drawer's height lands on whole device pixels");
        kv(&mut o, "idle_tick_frames", s.idle_tick_frames, "the first tick after idle steps at most this many 60 Hz frames (3 = the old 50 ms jump); 0–3");
        kv(&mut o, "key_v0", s.key_v0, "a key or button move from rest starts at this speed, drawer heights/s; 0–20");
        kv(&mut o, "gate_hold_ms", s.gate_hold_ms, "an opening settle waits at most this long for the window to have room, ms (0 = no wait); 0–500");
        kv(&mut o, "reverse_keep", s.reverse_keep, "fraction of its speed a settle keeps when a key reverses it (0 = stops dead); 0–1");
        kv(&mut o, "reduce_close_fade", s.reduce_close_fade, "Reduced Motion: the close fades the list out over reduce_fade_ms, then drops (false = a cut)");
        kv(&mut o, "label_print_px", s.label_print_px, "the pinned day label fades in over the last this many px of an open (0 = always shown); 0–24");
        o.push_str(
            "\n[guard]  # protects both edges from follow-up flicks; evaluated when a gesture begins at an edge\n",
        );
        kv(&mut o, "timer_ms", g.timer_ms, "block if any scroll input was this recent, ms (0 = off); 0–1500");
        kv(
            &mut o,
            "arrival_lock_ms",
            g.arrival_lock_ms,
            "lock after a fast arrival, x min(1, speed/ref), ms (0 = off); 0–800",
        );
        kv(&mut o, "arrival_ref_px_s", g.arrival_ref_px_s, "arrival speed giving the full lock, px/s; 200–5000");
        kv(
            &mut o,
            "rescue_px_s",
            g.rescue_px_s,
            "a blocked pull still arms if slower than this, px/s (0 = off); 0–3000",
        );
        kv(&mut o, "rescue_ms", g.rescue_ms, "... for at least this long, ms; 20–500");
        kv(
            &mut o,
            "cadence_ms",
            g.cadence_ms,
            "a same-direction gesture started within this is rapid, ms (0 = off); 0–3000",
        );
        kv(
            &mut o,
            "cadence_hold_ms",
            g.cadence_hold_ms,
            "rapid: a lift commits only after holding this long past commit, ms; 0–800",
        );
        kv(
            &mut o,
            "idle_lift_ms",
            g.idle_lift_ms,
            "mouse wheel (no lift event): this much silence counts as the lift, ms; 50–400",
        );
        kv(&mut o, "gesture_gap_ms", g.gesture_gap_ms, "mouse wheel: a gap this long starts a new gesture, ms; 50–500");
        kv(&mut o, "wheel_line_px", g.wheel_line_px, "px per wheel line for non-precise devices; 10–80");
        o.push_str("\n[indicator]  # hairline \"keep going\": length = progress; armed = chevron at the center (^ open, v close)\n");
        kv(&mut o, "haptic", i.haptic, "trackpad tick when the pull becomes / stops being releasable");
        kv(&mut o, "ease_exponent", i.ease_exponent, "fill = 1-(1-p)^exponent, p = pull/commit; 1–4");
        kv(&mut o, "follow_stiffness", i.follow_stiffness, "spring chasing the target fill, 1/s^2; 100–8000");
        kv(
            &mut o,
            "follow_damping",
            i.follow_damping,
            "its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–200",
        );
        kv(&mut o, "alpha", i.alpha, "line opacity while pulling; 0–1");
        kv(&mut o, "armed_alpha", i.armed_alpha, "opacity when armed; 0–1");
        kv(&mut o, "thickness", i.thickness, "line thickness while pulling, device px; 0.5–4");
        kv(&mut o, "armed_thickness", i.armed_thickness, "thickness when armed, device px; 0.5–4");
        kv(&mut o, "max_width_fraction", i.max_width_fraction, "longest line, fraction of the card width; 0.2–1");
        kv(&mut o, "chevron_px", i.chevron_px, "chevron width at armed, px; 6–40");
        kv(&mut o, "chevron_angle_deg", i.chevron_angle_deg, "chevron arm angle, degrees; 10–60");
        kv(&mut o, "wink_ms", i.wink_ms, "commit: close chevron folds flat, open chevron lifts, ms; 40–400");
        kv(&mut o, "lift_px", i.lift_px, "commit: the open chevron lifts this far, px; 0–10");
        kv(&mut o, "chevron_thickness_px", i.chevron_thickness_px, "chevron stroke, device px; 1–6");
        kv(&mut o, "gap_start_p", i.gap_start_p, "progress at which the open line splits in the middle; 0.3–0.95");
        kv(&mut o, "gap_spacing_px", i.gap_spacing_px, "clear space either side of the chevron, px; 0–20");
        kv(&mut o, "arm_ms", i.arm_ms, "chevron stroke-on duration, ms; 40–400");
        kv(&mut o, "hold_floor", i.hold_floor, "fill fraction shown while a rhythm hold is pending; 0.8–1.0");
        kv(&mut o, "snap_px", i.snap_px, "snap geometry to whole device pixels");
        kv(
            &mut o,
            "exit_ms",
            i.exit_ms,
            "stepped disappearance after commit / full retract (1 -> 0.5 -> 0), ms; 20–200",
        );
        kv(&mut o, "preset", &i.preset, "the indicator at launch: \"shutter\" | \"dash\" | \"custom\" (the keys below as written; as shipped, the original indicator)");
        kv(&mut o, "preset_keys", i.preset_keys, "Cmd-Shift-P / Cmd-Shift-O step through the presets in the running app");
        kv(&mut o, "arm_line", &i.arm_line, "the line when the pull arms: \"cut\" (open fades, close is removed) | \"fade\" (both fade at their own weight) | \"part\" (the ends run, no fade) | \"tear\" (a dashed line: the dashes cut out one by one)");
        kv(&mut o, "pattern", &i.pattern, "what the line is made of: \"solid\" | \"dash\" (dashes chevron_px long, gap_spacing_px apart; the middle one is the chevron)");
        kv(&mut o, "chevron_cap", &i.chevron_cap, "the chevron's stroke ends: \"square\" | \"butt\"");
        kv(&mut o, "stroke_grows", i.stroke_grows, "a folded chevron's stroke steps from `thickness` to `chevron_thickness_px` as it arms");
        kv(&mut o, "arm_curve", &i.arm_curve, "the arm value: \"ramp\" (arm_ms, eased) | \"chase\" (fast start both ways, time constant arm_ms / 4)");
        kv(&mut o, "cancel_exit", i.cancel_exit, "a pull that ends armed without committing steps out at once");
        kv(&mut o, "wink_curve", &i.wink_curve, "the commit lift and fold: \"linear\" | \"ease\"");
        kv(&mut o, "fold_fade", i.fold_fade, "how much the close chevron fades while it folds; 0–1");
        kv(&mut o, "enter_p", i.enter_p, "the line reaches full opacity at this fill (0.074 = the end of the detent; 0 = at once); 0–0.5");
        kv(&mut o, "commit_arms", i.commit_arms, "a commit always ends on the chevron, even if no frame saw the pull armed");
        kv(&mut o, "gap_retracts", i.gap_retracts, "the open gap closes as a released line retracts");
        kv(&mut o, "follow_max_lag", i.follow_max_lag, "the fill is never further than this from the finger (1 = no limit); 0.005–1");
        kv(&mut o, "retract_stiffness", i.retract_stiffness, "spring when no finger is down, 1/s^2 (0 = the follow spring); 0–8000");
        kv(&mut o, "retract_damping", i.retract_damping, "its damping, 1/s; 0–200");
        kv(&mut o, "open_chevron", &i.open_chevron, "the open ^: \"stroke\" (drawn from its apex into the gap) | \"fold\" (the center of the line folds up)");
        kv(&mut o, "vertex", i.vertex, "the mark's amber point on the chevron's apex while armed");
        o.push_str("\n[views]  # search, note and popup views\n");
        kv(&mut o, "fade_ms", self.views.fade_ms, "enter / exit fade and the Reduce Motion fade, ms; 0–400");
        kv(&mut o, "slide_px", self.views.slide_px, "enter offset, px (0 under Reduce Motion); 0–24");
        o.push_str("# results_ceiling: the search results near the menu bar (applies on the next ⌘F)\n");
        o.push_str("#   \"push\"       always above; what overflows the room above pushes the card down\n");
        o.push_str("#   \"shorten\"    always above, capped at the room above; the card never moves\n");
        o.push_str("#   \"flip\"       side picked once at ⌘F: above if they fit at their tallest, else the roomier side\n");
        o.push_str("#   \"flip-live\"  opens above; the first time they outgrow the room there, fades over to below\n");
        o.push_str("#                for the rest of that search (no flip back until search closes)\n");
        kv(&mut o, "results_ceiling", &self.views.results_ceiling, "\"push\" | \"shorten\" | \"flip\" | \"flip-live\" (see above)");
        kv(&mut o, "results_settle", &self.views.results_settle, "the results open / close and the card yields on: \"spring\" (like the drawer) | \"ease\"");
        kv(&mut o, "results_stiff", self.views.results_stiff, "its spring: pull toward the results' height, 1/s^2; 50–600");
        kv(&mut o, "results_damp", self.views.results_damp, "its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–60");
        kv(&mut o, "results_ease_ms", self.views.results_ease_ms, "duration when results_settle = \"ease\", ms; 0–800");
        kv(&mut o, "flip_speed", self.views.flip_speed, "\"flip-live\" runs its flip's settles this many times faster; 1–4");
        o.push_str("\n[settings]  # the Settings window\n");
        kv(&mut o, "jump_stiff", self.settings.jump_stiff, "an index click springs to its section: pull, 1/s^2; 50–1000");
        kv(&mut o, "jump_damp", self.settings.jump_damp, "its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–60");
        o.push_str("\n[viewer]  # the picture viewer\n");
        kv(&mut o, "zoom_stiff", self.viewer.zoom_stiff, "a zoom springs to its target: pull, 1/s^2; 50–10000");
        kv(&mut o, "zoom_damp", self.viewer.zoom_damp, "its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 5–200");
        o.push_str("\n[editor]  # the panel's editor\n");
        kv(&mut o, "undo_pause_ms", self.editor.undo_pause_ms, "typing after a pause this long starts a new undo step, ms; 0–10000");
        o
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn shipped_file_equals_defaults() {
        // A Windows checkout may give the file CRLF line ends; the file in the repository has LF, as `render` writes.
        let shipped = &include_str!("../../motion.toml").replace("\r\n", "\n");
        assert_eq!(MotionConfig::parse(shipped).unwrap(), MotionConfig::default());
        assert_eq!(shipped, &MotionConfig::default().render());
    }

    #[test]
    fn render_roundtrips() {
        let d = MotionConfig::default();
        assert_eq!(MotionConfig::parse(&d.render()).unwrap(), d);
        let mut c = d.clone();
        c.edge.commit_px = 90.5;
        c.settle.kind = "spring".into();
        c.guard.timer_ms = 200.0;
        c.indicator.snap_px = false;
        c.scrub_multiplier = 3.0;
        assert_eq!(MotionConfig::parse(&c.render()).unwrap(), c);
    }

    #[test]
    fn partial_file_fills_defaults_and_unknown_keys_are_ignored() {
        let c = MotionConfig::parse("[edge]\ncommit_px = 90\nclose_variant = \"x\"\n").unwrap();
        assert_eq!(c.edge.commit_px, 90.0);
        assert_eq!(c.edge.gain, 1.4);
    }

    #[test]
    fn diagnose_reports_unknown_keys_and_names() {
        assert!(MotionConfig::diagnose(&MotionConfig::default().render()).is_empty(), "the shipped file is clean");
        assert!(MotionConfig::diagnose("[edge]\ncommit_px = 90\n").is_empty());
        assert!(MotionConfig::diagnose("edge = 3 = 4").is_empty(), "unparseable: the parse error says it");
        let w = MotionConfig::diagnose("top = 2\n[edge]\ncommit_pxx = 90\nclose_variant = 1\n[bogus]\na = 1\n");
        assert_eq!(w, ["unknown key `bogus`", "unknown key `edge.close_variant`", "unknown key `edge.commit_pxx`", "unknown key `top`"]);
        let w = MotionConfig::diagnose("[settle]\nkind = \"sprng\"\nopen_overflow = \"abosrb\"\n");
        assert_eq!(w.len(), 2);
        assert!(w[0].contains("settle.kind") && w[0].contains("sprng"), "{w:?}");
        assert!(w[1].contains("settle.open_overflow") && w[1].contains("abosrb"), "{w:?}");
        assert!(MotionConfig::diagnose("[settle]\nkind = \"ease\"\nopen_overflow = \"damp\"\n").is_empty());
    }

    #[test]
    fn bad_file_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("motion.toml");
        std::fs::write(&p, "edge = 3").unwrap();
        assert_eq!(MotionConfig::load(&p), MotionConfig::default());
        assert_eq!(MotionConfig::load(&dir.path().join("missing.toml")), MotionConfig::default());
    }

    #[test]
    fn settle_names_map_with_fallbacks() {
        let mut s = SettleCfg::default();
        assert_eq!(s.settle_kind(), SettleKind::Coast);
        assert_eq!(s.overflow(), Overflow::Absorb);
        s.kind = "ease".into();
        s.open_overflow = "pass".into();
        assert_eq!(s.settle_kind(), SettleKind::Ease);
        assert_eq!(s.overflow(), Overflow::Pass);
        s.kind = "nonsense".into();
        assert_eq!(s.settle_kind(), SettleKind::Coast);
    }

    #[test]
    fn landing_defaults_and_the_way_back() {
        let d = MotionConfig::default();
        let s = &d.settle;
        assert_eq!((s.damping, s.rest_px, s.rest_px_s, s.land_px_s, s.snap_px, s.ease_ms), (25.0, 0.5, 20.0, 60.0, true, 220.0));
        assert_eq!(d.views.results_damp, 25.0);
        assert_eq!(s.landing(), Landing { rest_px: 0.5, rest_px_s: 20.0, land_px_s: 60.0 });
        let text = "[settle]\ndamping = 29\nrest_px = 0\nland_px_s = 0\nsnap_px = false\nease_ms = 0\n";
        let s = MotionConfig::parse(text).unwrap().settle;
        assert_eq!((s.landing().rest_px, s.landing().land_px_s), (0.0, 0.0), "the old rule, no floor");
        assert_eq!((s.snap_px, s.damping, s.ease_ms), (false, 29.0, 0.0));
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
    }

    #[test]
    fn nonsense_landing_values_are_floored() {
        let at = |rest_px: f64, rest_px_s: f64, land_px_s: f64| SettleCfg { rest_px, rest_px_s, land_px_s, ..Default::default() }.landing();
        let l = at(-3.0, 20.0, -60.0);
        assert_eq!((l.rest_px, l.land_px_s), (0.0, 0.0), "never a negative threshold");
        let l = at(f64::NAN, f64::NAN, f64::NAN);
        assert_eq!((l.rest_px, l.rest_px_s, l.land_px_s), (0.5, 20.0, 60.0), "NaN is the default");
        assert_eq!(at(0.5, 0.0, 60.0).rest_px_s, 1.0, "a px rest test always has a speed it can meet");
        let l = at(1e9, 1e9, 1e9);
        assert_eq!((l.rest_px, l.rest_px_s, l.land_px_s), (2.0, 100.0, 200.0), "the advertised ranges");
        assert_eq!(at(1e-12, 20.0, 60.0).rest_px, 0.01, "a rest test too fine to be met would never end");
        assert_eq!(at(0.01, 20.0, 60.0).rest_px, 0.01);
        assert_eq!(at(0.0, 20.0, 60.0).rest_px, 0.0, "0 is the old rule");
    }

    #[test]
    fn first_frame_defaults_and_the_way_back() {
        let s = SettleCfg::default();
        assert_eq!((s.idle_tick_frames, s.key_v0, s.gate_hold_ms, s.reverse_keep), (1.0, 0.0, 100.0, 1.0));
        assert_eq!(s.idle_tick_ms(), region::FRAME_MS, "one nominal frame");
        assert_eq!((s.key_v0(), s.gate_hold_ms(), s.reverse_keep()), (0.0, 100.0, 1.0));
        let text = "[settle]\nidle_tick_frames = 3\ngate_hold_ms = 0\nreverse_keep = 0\n";
        let s = MotionConfig::parse(text).unwrap().settle;
        assert_eq!(s.idle_tick_ms(), 50.0, "the old clamp");
        assert_eq!((s.gate_hold_ms(), s.reverse_keep()), (0.0, 0.0), "no wait, a reversal stops dead");
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
    }

    /// Review Focus 5: hand-edited nonsense is clamped to the advertised ranges; NaN is the default.
    #[test]
    fn nonsense_first_frame_values_are_clamped() {
        let at = |idle_tick_frames: f64, key_v0: f64, gate_hold_ms: f64, reverse_keep: f64| SettleCfg { idle_tick_frames, key_v0, gate_hold_ms, reverse_keep, ..Default::default() };
        let used = |s: SettleCfg| (s.idle_tick_ms(), s.key_v0(), s.gate_hold_ms(), s.reverse_keep());
        assert_eq!(used(at(100.0, 1e9, 1e9, 7.0)), (50.0, 20.0, 500.0, 1.0), "the tops of the ranges");
        assert_eq!(used(at(-1.0, -4.0, -5.0, -1.0)), (0.0, 0.0, 0.0, 0.0), "the bottoms");
        assert_eq!(used(at(f64::INFINITY, f64::INFINITY, f64::INFINITY, f64::INFINITY)), (50.0, 20.0, 500.0, 1.0));
        assert_eq!(used(at(f64::NAN, f64::NAN, f64::NAN, f64::NAN)), (region::FRAME_MS, 0.0, 100.0, 1.0), "NaN is the default");
    }

    #[test]
    fn first_frame_values_out_of_range_are_diagnosed() {
        let w = MotionConfig::diagnose("[settle]\nidle_tick_frames = 100\nkey_v0 = -4\ngate_hold_ms = 1e9\nreverse_keep = nan\n");
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w[0].contains("settle.idle_tick_frames = 100") && w[0].ends_with("using 3"), "{w:?}");
        assert!(w[1].contains("settle.key_v0 = -4") && w[1].ends_with("using 0"), "{w:?}");
        assert!(w[2].contains("settle.gate_hold_ms = 1000000000") && w[2].ends_with("using 500"), "{w:?}");
        assert!(w[3].contains("settle.reverse_keep = NaN") && w[3].ends_with("using 1"), "{w:?}");
        assert!(MotionConfig::diagnose("[settle]\nidle_tick_frames = 0\nkey_v0 = 20\ngate_hold_ms = 500\nreverse_keep = 1\n").is_empty());
    }

    #[test]
    fn landing_values_out_of_range_are_diagnosed() {
        let w = MotionConfig::diagnose("[settle]\nrest_px = -3\nrest_px_s = 0\nland_px_s = 1e9\n");
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w[0].contains("settle.rest_px = -3") && w[0].ends_with("using 0"), "{w:?}");
        assert!(w[1].contains("settle.rest_px_s = 0") && w[1].ends_with("using 1"), "{w:?}");
        assert!(w[2].contains("settle.land_px_s = 1000000000") && w[2].ends_with("using 200"), "{w:?}");
        let w = MotionConfig::diagnose("[settle]\nrest_px = 1e-12\n");
        assert!(w.len() == 1 && w[0].ends_with("using 0.01"), "{w:?}");
        let w = MotionConfig::diagnose("[settle]\nrest_px = nan\nland_px_s = nan\n");
        assert!(w.len() == 2 && w[0].contains("settle.rest_px = NaN") && w[0].ends_with("using 0.5"), "{w:?}");
        assert!(w[1].contains("settle.land_px_s = NaN") && w[1].ends_with("using 60"), "{w:?}");
        assert!(MotionConfig::diagnose("[settle]\nrest_px = 0\nrest_px_s = 1\nland_px_s = 0\n").is_empty());
        assert!(MotionConfig::diagnose("[settle]\nrest_px = 2\nrest_px_s = 100\nland_px_s = 200\n").is_empty());
        assert!(MotionConfig::diagnose("[settle]\nrest_px = 0.01\n").is_empty());
    }

    #[test]
    fn close_fade_and_label_print_defaults_clamps_and_the_way_back() {
        let s = SettleCfg::default();
        assert_eq!((s.reduce_close_fade, s.label_print_px, s.label_print_px()), (true, 6.0, 6.0));
        let at = |label_print_px: f64| SettleCfg { label_print_px, ..Default::default() }.label_print_px();
        assert_eq!((at(-3.0), at(1e9), at(f64::INFINITY), at(f64::NAN)), (0.0, 24.0, 24.0, 6.0), "0–24; NaN is the default");
        let w = MotionConfig::diagnose("[settle]\nlabel_print_px = 30\n");
        assert!(w.len() == 1 && w[0].contains("settle.label_print_px = 30") && w[0].ends_with("using 24"), "{w:?}");
        let text = "[settle]\nreduce_close_fade = false\nlabel_print_px = 0\n";
        let s = MotionConfig::parse(text).unwrap().settle;
        assert_eq!((s.reduce_close_fade, s.label_print_px()), (false, 0.0), "a cut, and the label always shown");
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
    }

    /// Review Focus 5: an existing key the close fade now depends on is clamped to its advertised range too.
    #[test]
    fn reduce_fade_ms_is_clamped_and_diagnosed() {
        let at = |reduce_fade_ms: f64| SettleCfg { reduce_fade_ms, ..Default::default() }.reduce_fade_ms();
        assert_eq!((at(120.0), at(-5.0), at(1e9), at(f64::INFINITY), at(f64::NAN)), (120.0, 0.0, 400.0, 400.0, 120.0));
        let w = MotionConfig::diagnose("[settle]\nreduce_fade_ms = inf\n");
        assert!(w.len() == 1 && w[0].contains("settle.reduce_fade_ms = inf") && w[0].ends_with("using 400"), "{w:?}");
        assert!(MotionConfig::diagnose("[settle]\nreduce_fade_ms = 0\n").is_empty());
        assert!(MotionConfig::diagnose("[settle]\nreduce_fade_ms = 400\n").is_empty());
    }

    /// Graham's own motion.toml predates the landing keys: his values stay, the new keys take their defaults.
    #[test]
    fn an_older_user_file_keeps_its_values_and_gets_the_new_keys() {
        let text = r#"[settle]  # drawer animation after a commit (same for open and close)
kind                 = "coast"   # "coast" | "spring" | "ease"
stiffness            = 220.0     # pull toward the end state, 1/s^2; 0–400
damping              = 29.0      # spring damping or coast friction, 1/s; 1–60
ease_ms              = 0.0       # duration when kind = "ease", ms; 0–800
wall_bounce          = 0.0       # rebound off the open/closed wall; 0–0.9
open_overflow        = "absorb"  # leftover momentum once open: "absorb" | "damp" | "pass"
damp_factor          = 0.25      # scroll speed fraction after an open when open_overflow = "damp"; 0–1
reduce_fade_ms       = 120.0     # Reduced Motion: the list fades in over this instead of sliding, ms; 0–400

[views]  # search, note and popup views
fade_ms              = 120.0     # enter / exit fade and the Reduce Motion fade, ms; 0–400
slide_px             = 8.0       # enter offset, px (0 under Reduce Motion); 0–24
# results_ceiling: the search results near the menu bar (applies on the next ⌘F)
#   "push"       always above; what overflows the room above pushes the card down
#   "shorten"    always above, capped at the room above; the card never moves
#   "flip"       side picked once at ⌘F: above if they fit at their tallest, else the roomier side
#   "flip-live"  opens above; the first time they outgrow the room there, fades over to below
#                for the rest of that search (no flip back until search closes)
results_ceiling      = "flip-live" # "push" | "shorten" | "flip" | "flip-live" (see above)
results_settle       = "spring"  # the results open / close and the card yields on: "spring" (like the drawer) | "ease"
results_stiff        = 220.0     # its spring: pull toward the results' height, 1/s^2; 50–600
results_damp         = 29.0      # its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–60
results_ease_ms      = 200.0     # duration when results_settle = "ease", ms; 0–800
flip_speed           = 2.0       # "flip-live" runs its flip's settles this many times faster; 1–4
"#;
        let c = MotionConfig::parse(text).unwrap();
        assert_eq!((c.settle.damping, c.settle.ease_ms, c.views.results_damp), (29.0, 0.0, 29.0), "his values stay");
        let s = &c.settle;
        assert_eq!((s.rest_px, s.rest_px_s, s.land_px_s, s.snap_px), (0.5, 20.0, 60.0, true), "the new keys default");
        assert_eq!((s.idle_tick_frames, s.key_v0, s.gate_hold_ms, s.reverse_keep), (1.0, 0.0, 100.0, 1.0), "the first-frame keys too");
        assert_eq!((s.reduce_close_fade, s.label_print_px), (true, 6.0), "and the label keys");
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
    }

    /// Review Focus 5: the ceiling knee is clamped to its advertised range, NaN is the default, and 0 is today's hard
    /// handoff.
    #[test]
    fn push_knee_defaults_clamps_and_the_way_back() {
        let e = EdgeCfg::default();
        assert_eq!((e.push_knee_px, e.push_knee_px()), (64.0, 64.0));
        let at = |push_knee_px: f64| EdgeCfg { push_knee_px, ..Default::default() }.push_knee_px();
        assert_eq!((at(-3.0), at(1e9), at(f64::INFINITY), at(f64::NAN)), (0.0, 128.0, 128.0, 64.0), "0–128; NaN is the default");
        let w = MotionConfig::diagnose("[edge]\npush_knee_px = 1e9\n");
        assert!(w.len() == 1 && w[0].contains("edge.push_knee_px = 1000000000") && w[0].ends_with("using 128"), "{w:?}");
        let text = "[edge]\npush_knee_px = 0\n";
        assert_eq!(MotionConfig::parse(text).unwrap().edge.push_knee_px(), 0.0, "the hard handoff");
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
        assert!(MotionConfig::diagnose("[edge]\npush_knee_px = 128\n").is_empty());
        let old = MotionConfig::parse("[edge]\nceiling = \"push\"\n").unwrap();
        assert_eq!(old.edge.push_knee_px(), 64.0, "a file without the key gets the knee");
    }

    #[test]
    fn edge_ceiling_and_results_defaults() {
        let d = MotionConfig::default();
        assert_eq!((d.edge.ceiling.as_str(), d.edge.push_cap_px, d.views.results_ceiling.as_str()), ("push", 420.0, "flip-live"));
    }

    #[test]
    fn ceiling_names_are_diagnosed() {
        let w = MotionConfig::diagnose("[edge]\nceiling = \"sideways\"\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("unknown edge.ceiling"), "{w:?}");
        let w = MotionConfig::diagnose("[views]\nresults_ceiling = \"up\"\n");
        assert!(w.len() == 1 && w[0].contains("unknown views.results_ceiling"), "{w:?}");
        assert!(MotionConfig::diagnose("[views]\nresults_ceiling = \"shorten\"\n").is_empty());
        assert!(MotionConfig::diagnose("[views]\nresults_ceiling = \"flip-live\"\n").is_empty());
        let w = MotionConfig::diagnose("[edge]\nceiling = \"flip-live\"\n");
        assert!(w.len() == 1 && w[0].contains("unknown edge.ceiling"), "the history has no flip-live: {w:?}");
        let w = MotionConfig::diagnose("[views]\nresults_ceiling = \"flip_live\"\n");
        assert!(w.len() == 1 && w[0].contains("flip-live"), "the message lists the results' names: {w:?}");
    }

    #[test]
    fn history_flip_is_reported_and_treated_as_push() {
        let w = MotionConfig::diagnose("[edge]\nceiling = \"flip\"\n");
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("edge.ceiling") && w[0].contains("push"), "{w:?}");
        assert!(MotionConfig::diagnose("[edge]\nceiling = \"shorten\"\n").is_empty());
    }

    #[test]
    fn views_defaults_and_override() {
        let d = MotionConfig::default();
        assert_eq!((d.views.fade_ms, d.views.slide_px), (120.0, 8.0));
        let c = MotionConfig::parse("[views]\nslide_px = 4\n").unwrap();
        assert_eq!((c.views.fade_ms, c.views.slide_px), (120.0, 4.0));
    }

    #[test]
    fn results_settle_defaults_names_and_override() {
        let d = MotionConfig::default().views;
        assert_eq!((d.results_settle.as_str(), d.results_stiff, d.results_damp, d.results_ease_ms), ("spring", 220.0, 25.0, 200.0));
        let r = d.results_rules();
        assert_eq!((r.kind, r.k, r.c, r.ease_ms, r.bounce), (SettleKind::Spring, 220.0, 25.0, 200.0, 0.0));
        let c = MotionConfig::parse("[views]\nresults_settle = \"ease\"\nresults_ease_ms = 90\nresults_stiff = 300\n").unwrap();
        let r = c.views.results_rules();
        assert_eq!((r.kind, r.k, r.ease_ms), (SettleKind::Ease, 300.0, 90.0));
        let c = MotionConfig::parse("[views]\nresults_settle = \"wobble\"\n").unwrap();
        assert_eq!(c.views.results_rules().kind, SettleKind::Spring, "unknown names fall back to spring");
        let mut c = MotionConfig::default();
        c.views.results_settle = "ease".into();
        c.views.results_damp = 31.5;
        assert_eq!(MotionConfig::parse(&c.render()).unwrap(), c);
    }

    #[test]
    fn results_spring_without_pull_is_clamped_and_diagnosed() {
        let c = MotionConfig::parse("[views]\nresults_stiff = 0\nresults_damp = -3\n").unwrap();
        let r = c.views.results_rules();
        assert!(r.k > 0.0 && r.c >= 0.0, "{r:?}");
        let w = MotionConfig::diagnose("[views]\nresults_stiff = 0\nresults_damp = -3\n");
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("views.results_stiff") && w[1].contains("views.results_damp"), "{w:?}");
        assert!(MotionConfig::diagnose("[views]\nresults_stiff = 50\nresults_damp = 0\n").is_empty());
    }

    #[test]
    fn flip_rules_are_the_results_rules_sped_up() {
        let d = MotionConfig::default().views;
        assert_eq!(d.flip_speed, 2.0);
        let (r, f) = (d.results_rules(), d.flip_rules());
        assert_eq!((f.kind, f.k, f.c, f.ease_ms, f.bounce), (r.kind, r.k * 4.0, r.c * 2.0, r.ease_ms / 2.0, r.bounce));
        let ratio = |r: SettleRules| r.c / (2.0 * r.k.sqrt());
        assert!((ratio(f) - ratio(r)).abs() < 1e-12, "the same damping ratio");
        let c = MotionConfig::parse("[views]\nresults_settle = \"ease\"\nresults_ease_ms = 300\nflip_speed = 3\n").unwrap();
        assert_eq!((c.views.flip_rules().kind, c.views.flip_rules().ease_ms), (SettleKind::Ease, 100.0));
        let mut c = MotionConfig::default();
        c.views.flip_speed = 3.5;
        assert_eq!(MotionConfig::parse(&c.render()).unwrap(), c);
    }

    #[test]
    fn flip_speed_is_clamped_and_diagnosed() {
        let at = |s: f64| ViewsCfg { flip_speed: s, ..Default::default() };
        for s in [0.0, 0.5, -2.0, f64::NAN, f64::NEG_INFINITY] {
            assert_eq!(at(s).flip_speed(), 1.0, "{s}");
            assert_eq!(at(s).flip_rules(), at(s).results_rules(), "{s}: never slower than the normal settle");
        }
        assert_eq!(at(4.0).flip_speed(), 4.0);
        for s in [1e9, f64::INFINITY] {
            assert_eq!(at(s).flip_speed(), MAX_FLIP_SPEED, "{s}");
            assert!(at(s).flip_rules().k.is_finite(), "{s}");
        }
        assert!(MotionConfig::diagnose("[views]\nflip_speed = 1\n").is_empty());
        assert!(MotionConfig::diagnose("[views]\nflip_speed = 4\n").is_empty());
        let w = MotionConfig::diagnose("[views]\nflip_speed = 0.5\n");
        assert!(w.len() == 1 && w[0].contains("views.flip_speed = 0.5") && w[0].contains("using 1"), "{w:?}");
        let w = MotionConfig::diagnose("[views]\nflip_speed = 100\n");
        assert!(w.len() == 1 && w[0].contains("using 8"), "{w:?}");
    }

    #[test]
    fn results_settle_names_are_diagnosed() {
        let w = MotionConfig::diagnose("[views]\nresults_settle = \"coast\"\n");
        assert!(w.len() == 1 && w[0].contains("unknown views.results_settle") && w[0].contains("spring | ease"), "{w:?}");
        assert!(MotionConfig::diagnose("[views]\nresults_settle = \"ease\"\nresults_stiff = 100\n").is_empty());
        assert_eq!(MotionConfig::diagnose("[views]\nresults_stif = 100\n"), ["unknown key `views.results_stif`"]);
    }

    #[test]
    fn overrides_win_and_none_keeps_the_file_value() {
        let base = MotionConfig::parse("[views]\nresults_ceiling = \"shorten\"\n").unwrap();
        assert_eq!(base.with(&Overrides::default()).views.results_ceiling, "shorten");
        let c = base.with(&Overrides { results_ceiling: Some("push"), haptic: Some(false), scrub_multiplier: Some(4.0), max_list_h: 300.0 });
        assert_eq!((c.views.results_ceiling.as_str(), c.indicator.haptic, c.scrub_multiplier), ("push", false, 4.0));
        assert_eq!((c.edge.view_px, c.edge.push_cap_px), (300.0, 300.0));
    }

    #[test]
    fn list_height_keys_left_the_motion_file() {
        let text = "[edge]\nview_px = 300\npush_cap_px = 100\n";
        let c = MotionConfig::parse(text).unwrap();
        assert_eq!((c.edge.view_px, c.edge.push_cap_px), (420.0, 420.0));
        assert_eq!(MotionConfig::diagnose(text).len(), 2);
        let r = MotionConfig::default().render();
        assert!(!r.contains("view_px") && !r.contains("push_cap_px"));
    }

    #[test]
    fn overrides_map_the_settings() {
        use notrino_core::{ResultsPlacement, Settings};
        assert_eq!(Overrides::from_settings(&Settings::default()), Overrides::default(), "the defaults agree");
        let s = Settings { results_placement: Some(ResultsPlacement::Flip), haptic: Some(false), scrub_speed: Some(12), max_list_h: 640, ..Default::default() };
        assert_eq!(Overrides::from_settings(&s), Overrides { results_ceiling: Some("flip-live"), haptic: Some(false), scrub_multiplier: Some(12.0), max_list_h: 640.0 });
        let s = Settings { results_placement: Some(ResultsPlacement::Push), ..Default::default() };
        assert_eq!(Overrides::from_settings(&s).results_ceiling, Some("push"));
    }

    #[test]
    fn the_undo_pause_is_one_second_and_in_the_file() {
        assert_eq!(MotionConfig::default().editor.undo_pause_ms, 1000.0);
        let file = MotionConfig::default().render();
        assert!(file.contains("[editor]"));
        // `kv` aligns the values.
        assert!(file.split_whitespace().collect::<Vec<_>>().join(" ").contains("undo_pause_ms = 1000"));
        assert_eq!(include_str!("../../motion.toml").replace("\r\n", "\n"), file, "the shipped file");
    }

    /// `Duration` panics on a negative or NaN count.
    #[test]
    fn a_nonsense_undo_pause_is_clamped_and_diagnosed() {
        let pause = |undo_pause_ms: f64| EditorCfg { undo_pause_ms }.undo_pause().as_millis();
        assert_eq!((pause(1000.0), pause(-5.0), pause(f64::NAN), pause(1e300)), (1000, 0, 1000, 10_000));
        let w = MotionConfig::diagnose("[editor]\nundo_pause_ms = -5\n");
        assert!(w.len() == 1 && w[0].contains("editor.undo_pause_ms = -5") && w[0].contains("using 0"), "{w:?}");
        assert!(MotionConfig::diagnose("[editor]\nundo_pause_ms = 700\n").is_empty());
    }

    #[test]
    fn viewer_zoom_keys_are_in_the_motion_file() {
        let c = MotionConfig::parse("[viewer]\nzoom_stiff = 300\n").unwrap();
        assert_eq!((c.viewer.zoom_stiff, c.viewer.zoom_damp), (300.0, 60.0));
        let d = MotionConfig::default().viewer;
        assert_eq!((d.zoom_stiff, d.zoom_damp), (900.0, 60.0));
        assert_eq!(MotionConfig::parse("[viewer]\nzoom_stiff = 0\n").unwrap().viewer.zoom().k, 50.0);
    }

    #[test]
    fn a_viewer_zoom_spring_that_would_never_land_is_clamped_and_diagnosed() {
        let src = "[viewer]\nzoom_stiff = -4\nzoom_damp = 0\n";
        let z = MotionConfig::parse(src).unwrap().viewer.zoom();
        assert_eq!((z.k, z.c), (50.0, 5.0));
        let w = MotionConfig::diagnose(src);
        assert!(w.len() == 2 && w[0].contains("viewer.zoom_stiff") && w[1].contains("viewer.zoom_damp"), "{w:?}");
        let hard = MotionConfig::parse("[viewer]\nzoom_stiff = 1e9\n").unwrap().viewer.zoom();
        assert_eq!(hard.k, 10000.0);
        assert_eq!(MotionConfig::diagnose("[viewer]\nzoom_stiff = 1e9\n").len(), 1);
        assert!(MotionConfig::diagnose("[viewer]\nzoom_stiff = 900\nzoom_damp = 60\n").is_empty());
    }

    #[test]
    fn jump_keys_are_in_the_motion_file() {
        let c = MotionConfig::parse("[settings]\njump_stiff = 300\n").unwrap();
        assert_eq!((c.settings.jump_stiff, c.settings.jump_damp), (300.0, 29.5));
        assert!(MotionConfig::diagnose(&MotionConfig::default().render()).is_empty());
        assert_eq!(MotionConfig::parse("[settings]\njump_stiff = 0\n").unwrap().settings.jump().k, 50.0);
    }

    #[test]
    fn a_jump_spring_that_would_never_land_is_clamped_and_diagnosed() {
        let c = MotionConfig::parse("[settings]\njump_stiff = -4\njump_damp = 0\n").unwrap();
        assert_eq!((c.settings.jump().k, c.settings.jump().c), (50.0, 5.0), "a weak pull and no damping are floored");
        let w = MotionConfig::diagnose("[settings]\njump_stiff = -4\njump_damp = 0\n");
        assert!(w.len() == 2 && w[0].contains("settings.jump_stiff") && w[1].contains("settings.jump_damp = 0"), "{w:?}");
        assert!(w[1].contains("using 5"), "{w:?}");
        assert!(MotionConfig::diagnose("[settings]\njump_stiff = 50\njump_damp = 5\n").is_empty());
        let nan = SettingsCfg { jump_stiff: f64::NAN, jump_damp: f64::NAN }.jump();
        assert_eq!((nan.k, nan.c), (50.0, 5.0));
    }

    /// A pull too stiff for the spring's 2 ms substep (it would blow up instead of landing) is capped at 10000 1/s^2,
    /// as `flip_speed` is, and diagnosed.
    #[test]
    fn a_jump_spring_too_stiff_for_the_substep_is_capped_and_diagnosed() {
        for k in [1e9, f64::INFINITY] {
            let s = SettingsCfg { jump_stiff: k, ..Default::default() }.jump();
            assert_eq!(s.k, 10_000.0, "{k}");
            let (mut x, mut v) = (0.0, 0.0);
            for _ in 0..500 {
                s.step(&mut x, &mut v, 1500.0, 8.0);
            }
            assert!((x - 1500.0).abs() < 0.5, "{k}: still lands, at {x}");
        }
        assert!(MotionConfig::diagnose("[settings]\njump_stiff = 1000\n").is_empty());
        assert!(MotionConfig::diagnose("[settings]\njump_stiff = 10000\n").is_empty());
        let w = MotionConfig::diagnose("[settings]\njump_stiff = 1e9\n");
        assert!(w.len() == 1 && w[0].contains("settings.jump_stiff = 1000000000") && w[0].contains("using 10000"), "{w:?}");
    }

    #[test]
    fn user_path_is_motion_toml_in_the_config_home() {
        assert_eq!(user_path(), notrino_core::config::home().join("motion.toml"));
    }

    fn ind(text: &str) -> IndicatorCfg {
        MotionConfig::parse(text).unwrap().indicator
    }

    /// The default preset is Shutter; the keys as written stay today's (the original indicator): what `custom` runs,
    /// and what a dump writes for a key never set.
    #[test]
    fn the_default_runs_shutter_over_todays_keys() {
        let d = IndicatorCfg::default();
        assert_eq!((d.preset.as_str(), d.preset_keys), ("shutter", false));
        assert_eq!(
            (d.arm_line(), d.pattern(), d.chevron_cap(), d.arm_curve(), d.wink_curve(), d.open_chevron()),
            (ArmLine::Cut, Pattern::Solid, ChevronCap::Square, ArmCurve::Ramp, WinkCurve::Linear, OpenChevron::Stroke)
        );
        assert!(!d.stroke_grows && !d.cancel_exit && !d.commit_arms && !d.gap_retracts && !d.vertex);
        assert_eq!((d.fold_fade, d.enter_p, d.follow_max_lag), (1.0, 0.0, 1.0));
        assert_eq!(d.retract(), (1200.0, 70.0), "the follow pair");
        assert_eq!(d.resolved(), d.with_preset("shutter"));
        assert_eq!(ind("[indicator]\nhaptic = true\n").resolved(), d.with_preset("shutter"), "no preset key: Shutter");
        let custom = IndicatorCfg { preset: PRESET_CUSTOM.into(), ..d.clone() };
        assert_eq!(custom.resolved(), custom, "custom over the defaults runs today's keys as written");
    }

    #[test]
    fn each_preset_sets_its_keys() {
        let d = IndicatorCfg::default();
        let s = d.with_preset("shutter");
        assert_eq!(
            (s.arm_line(), s.pattern(), s.chevron_cap(), s.stroke_grows, s.arm_curve(), s.cancel_exit, s.wink_curve()),
            (ArmLine::Part, Pattern::Solid, ChevronCap::Butt, true, ArmCurve::Chase, true, WinkCurve::Ease)
        );
        assert_eq!((s.fold_fade, s.enter_p, s.commit_arms, s.gap_retracts, s.follow_max_lag), (0.0, 0.074, true, true, 1.0));
        assert_eq!(((s.follow_stiffness, s.follow_damping), s.retract()), ((4000.0, 126.0), (1200.0, 70.0)));
        assert_eq!((s.open_chevron(), s.vertex, s.preset.as_str()), (OpenChevron::Fold, false, "shutter"));
        // every key from arm_line down, and the follow spring
        let away = IndicatorCfg {
            follow_stiffness: 900.0,
            follow_damping: 55.0,
            arm_line: "fade".into(),
            follow_max_lag: 0.03,
            retract_stiffness: 0.0,
            open_chevron: "stroke".into(),
            vertex: true,
            ..s.clone()
        };
        assert_eq!(away.with_preset("shutter"), s);
        assert_eq!(s.with_preset("custom"), IndicatorCfg { preset: "custom".into(), ..s.clone() }, "custom changes only the name");
    }

    /// The former presets the tests still run, as `custom` configs: what `with_preset` set for them until 2026-11-19.
    #[test]
    fn the_former_presets_are_custom_configs() {
        let d = IndicatorCfg::default();
        assert_eq!(former_preset("today"), IndicatorCfg { preset: PRESET_CUSTOM.into(), ..d.clone() });
        let t = former_preset("tight-split");
        assert_eq!(
            (t.arm_line(), t.chevron_cap(), t.stroke_grows, t.arm_curve(), t.cancel_exit, t.wink_curve()),
            (ArmLine::Fade, ChevronCap::Butt, true, ArmCurve::Chase, true, WinkCurve::Ease)
        );
        assert_eq!((t.fold_fade, t.enter_p, t.commit_arms, t.gap_retracts), (0.0, 0.074, true, true));
        assert_eq!(((t.follow_stiffness, t.follow_damping), t.retract()), ((4000.0, 126.0), (1200.0, 70.0)));
        assert_eq!((t.follow_max_lag, t.open_chevron(), t.vertex, t.preset.as_str()), (1.0, OpenChevron::Stroke, false, "custom"));
        let leash = IndicatorCfg {
            follow_stiffness: 1200.0,
            follow_damping: 70.0,
            retract_stiffness: 0.0,
            retract_damping: 0.0,
            follow_max_lag: 0.03,
            ..t.clone()
        };
        assert_eq!(former_preset("tight-leash"), leash);
        let s = IndicatorCfg { preset: PRESET_CUSTOM.into(), ..d.with_preset("shutter") };
        assert_eq!(s, IndicatorCfg { arm_line: "part".into(), open_chevron: "fold".into(), ..t.clone() }, "Shutter is the split, parting and folding");
        assert_eq!(former_preset("shutter-vertex"), IndicatorCfg { vertex: true, ..s });
        for name in FORMER_PRESETS {
            let c = former_preset(name);
            assert_eq!(c.resolved(), c, "{name} runs as written");
        }
    }

    /// Only `custom` runs the file's own follow spring: both presets set it.
    #[test]
    fn only_custom_keeps_the_files_follow_spring() {
        let c = ind("[indicator]\nfollow_stiffness = 900.0\nfollow_damping = 55.0\n");
        assert_eq!(c.resolved().retract(), (1200.0, 70.0), "Shutter's retract spring");
        assert_eq!((c.resolved().follow_stiffness, c.resolved().follow_damping), (4000.0, 126.0));
        assert_eq!(c.with_preset("dash").follow_stiffness, 4000.0);
        assert_eq!(c.with_preset(PRESET_CUSTOM).resolved().retract(), (900.0, 55.0));
    }

    #[test]
    fn custom_runs_the_files_keys() {
        let text = "[indicator]\npreset = \"custom\"\nfold_fade = 0.5\narm_curve = \"chase\"\n";
        let r = ind(text).resolved();
        assert_eq!((r.fold_fade, r.arm_curve(), r.arm_line()), (0.5, ArmCurve::Chase, ArmLine::Cut));
        assert!(MotionConfig::diagnose(text).is_empty(), "{:?}", MotionConfig::diagnose(text));
    }

    #[test]
    fn a_named_preset_overrides_the_file_and_says_so() {
        let text = "[indicator]\npreset = \"dash\"\nfold_fade = 0.5\n";
        assert_eq!(ind(text).resolved().fold_fade, 0.0);
        let w = MotionConfig::diagnose(text);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("\"dash\"") && w[0].contains("fold_fade") && w[0].contains("custom"), "{w:?}");
        assert!(!w[0].contains("arm_line") && !w[0].contains("follow_stiffness"), "only the keys the file writes: {w:?}");
        assert!(MotionConfig::diagnose("[indicator]\npreset = \"shutter\"\n").is_empty());
        let w = MotionConfig::diagnose("[indicator]\npreset = \"shutter\"\nfollow_stiffness = 900.0\n");
        assert!(w.len() == 1 && w[0].contains("follow_stiffness"), "{w:?}");
        let text = "[indicator]\npreset = \"shutter\"\nfollow_stiffness = 1200.0\n";
        assert!(MotionConfig::diagnose(text).is_empty(), "a governed key at its default is what a ⌘S dump writes");
        let text = "[indicator]\npreset = \"custom\"\nfollow_stiffness = 900.0\n";
        assert!(MotionConfig::diagnose(text).is_empty(), "custom runs the file's follow spring");
        let shipped = MotionConfig::default().render();
        assert!(MotionConfig::diagnose(&shipped).is_empty(), "the shipped file's governed keys are at their defaults (today's)");
    }

    /// ⌘S writes every key (`render`): under any preset the dump reloads without an override line, and a governed key
    /// set away from its default is still named.
    #[test]
    fn a_dump_under_a_named_preset_reloads_clean() {
        for name in INDICATOR_PRESETS.into_iter().chain([PRESET_CUSTOM]) {
            let mut cfg = MotionConfig::default();
            cfg.indicator.preset = name.into();
            assert_eq!(MotionConfig::diagnose(&cfg.render()), Vec::<String>::new(), "{name}");
        }
        let mut cfg = MotionConfig::default();
        cfg.indicator.preset = "shutter".into();
        cfg.indicator.fold_fade = 0.5;
        let w = MotionConfig::diagnose(&cfg.render());
        assert!(w.len() == 1 && w[0].contains("\"shutter\" overrides fold_fade (use"), "{w:?}");
    }

    /// Review Focus 4: hand-edited nonsense falls back to today's value or its range, and `diagnose` names it.
    #[test]
    fn nonsense_indicator_values_fall_back() {
        let text = "[indicator]\npreset = \"bogus\"\nfold_fade = 0.5\n";
        let shutter = IndicatorCfg::default().resolved();
        assert_eq!(ind(text).resolved(), IndicatorCfg { preset: "bogus".into(), ..shutter }, "an unknown preset is the default, Shutter");
        let w = MotionConfig::diagnose(text);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("indicator.preset") && w[0].contains("bogus"), "{w:?}");
        assert!(w[0].contains("shutter | dash | custom"), "{w:?}");

        let text = "[indicator]\npreset = \"custom\"\narm_line = \"x\"\narm_curve = \"x\"\nwink_curve = \"x\"\nopen_chevron = \"x\"\nchevron_cap = \"x\"\n";
        let r = ind(text).resolved();
        assert_eq!(
            (r.arm_line(), r.arm_curve(), r.wink_curve(), r.open_chevron(), r.chevron_cap()),
            (ArmLine::Cut, ArmCurve::Ramp, WinkCurve::Linear, OpenChevron::Stroke, ChevronCap::Square)
        );
        let w = MotionConfig::diagnose(text);
        assert_eq!(w.len(), 5, "one line per bad name: {w:?}");
        for key in ["arm_line", "arm_curve", "wink_curve", "open_chevron", "chevron_cap"] {
            assert!(w.iter().any(|l| l.contains(&format!("unknown indicator.{key} \"x\""))), "{key}: {w:?}");
        }

        let custom = || IndicatorCfg { preset: PRESET_CUSTOM.into(), ..Default::default() };
        let fold = |v| IndicatorCfg { fold_fade: v, ..custom() }.resolved().fold_fade;
        assert_eq!((fold(f64::NAN), fold(7.0), fold(-1.0), fold(0.5)), (1.0, 1.0, 0.0, 0.5));
        let enter = |v| IndicatorCfg { enter_p: v, ..custom() }.resolved().enter_p;
        assert_eq!((enter(f64::NAN), enter(-1.0), enter(9.0), enter(0.074)), (0.0, 0.0, 0.5, 0.074));
        let lag = |v| IndicatorCfg { follow_max_lag: v, ..custom() }.resolved().follow_max_lag;
        assert_eq!((lag(f64::NAN), lag(0.0), lag(-1.0), lag(0.001), lag(5.0), lag(0.03)), (1.0, 1.0, 1.0, 0.005, 1.0, 0.03));
        let retract = |k, c| IndicatorCfg { retract_stiffness: k, retract_damping: c, ..custom() }.resolved().retract();
        for k in [-5.0, f64::NAN] {
            assert_eq!(retract(k, 30.0), (1200.0, 70.0), "{k}: the follow pair");
        }
        assert_eq!((retract(1e9, 1e9), retract(500.0, f64::NAN), retract(500.0, -3.0)), ((8000.0, 200.0), (500.0, 0.0), (500.0, 0.0)));
        let raw = IndicatorCfg { retract_stiffness: f64::NAN, ..Default::default() };
        assert_eq!(raw.retract(), (1200.0, 70.0), "NaN is the follow pair even unresolved");

        let w = MotionConfig::diagnose("[indicator]\npreset = \"custom\"\nfold_fade = 7.0\n");
        assert_eq!(w, ["indicator.fold_fade = 7 is outside 0–1; using 1"]);
        let w = MotionConfig::diagnose("[indicator]\npreset = \"custom\"\nenter_p = nan\nfollow_max_lag = 0\nretract_stiffness = 9000\nretract_damping = -1\n");
        assert_eq!(
            w,
            [
                "indicator.enter_p = NaN is outside 0–0.5; using 0",
                "indicator.follow_max_lag = 0 is outside 0.005–1; using 1",
                "indicator.retract_stiffness = 9000 is outside 0–8000; using 8000",
                "indicator.retract_damping = -1 is outside 0–200; using 0",
            ]
        );
        let w = MotionConfig::diagnose("[indicator]\nfold_fade = 7.0\n");
        assert!(w.len() == 1 && w[0].starts_with("indicator.preset = \"shutter\" (the default) overrides fold_fade"), "Shutter's override line covers it: {w:?}");
    }

    /// A file with no `preset` key is told its preset is the default, not a line it never wrote.
    #[test]
    fn the_override_line_says_when_the_preset_is_the_default() {
        let w = MotionConfig::diagnose("[indicator]\nfold_fade = 0.5\n");
        assert_eq!(w, ["indicator.preset = \"shutter\" (the default) overrides fold_fade (use preset = \"custom\" to run the file's values)"]);
        let w = MotionConfig::diagnose("[indicator]\npreset = \"shutter\"\nfold_fade = 0.5\n");
        assert_eq!(w, ["indicator.preset = \"shutter\" overrides fold_fade (use preset = \"custom\" to run the file's values)"]);
    }

    /// `perforation` is `dash` renamed; the presets that left the cycle (and any unknown name) run the default, and
    /// `diagnose` says which.
    #[test]
    fn a_former_or_unknown_preset_name_runs_its_successor_and_says_so() {
        let d = IndicatorCfg::default();
        let p = d.with_preset("perforation");
        assert_eq!(p, IndicatorCfg { preset: "perforation".into(), ..d.with_preset("dash") }, "Dash, renamed");
        assert_eq!(IndicatorCfg { preset: "perforation".into(), ..d.clone() }.resolved().pattern(), Pattern::Dash);
        let w = MotionConfig::diagnose("[indicator]\npreset = \"perforation\"\n");
        assert_eq!(w, ["indicator.preset = \"perforation\" was renamed \"dash\"; using \"dash\""]);
        let w = MotionConfig::diagnose("[indicator]\npreset = \"perforation\"\nfold_fade = 0.5\n");
        assert_eq!(w.len(), 2, "renamed, and still a preset that overrides: {w:?}");
        assert!(w[1].starts_with("indicator.preset = \"perforation\" overrides fold_fade"), "{w:?}");

        for name in ["today", "tight-split", "tight-leash", "shutter-vertex"] {
            assert_eq!(d.with_preset(name), IndicatorCfg { preset: name.into(), ..d.with_preset("shutter") }, "{name}");
            let w = MotionConfig::diagnose(&format!("[indicator]\npreset = \"{name}\"\nfold_fade = 0.5\n"));
            let line = format!("indicator.preset = \"{name}\" is no longer a preset (use shutter | dash | custom); using \"shutter\"");
            assert_eq!(w, [line], "one line: the name");
        }
        assert_eq!(d.with_preset("bogus"), IndicatorCfg { preset: "bogus".into(), ..d.with_preset("shutter") });
        let w = MotionConfig::diagnose("[indicator]\npreset = \"bogus\"\n");
        assert_eq!(w, ["unknown indicator.preset \"bogus\" (use shutter | dash | custom); using \"shutter\""]);
    }

    #[test]
    fn hold_floor_is_kept_in_its_range() {
        // a NaN floor would leave the fill NaN, and the indicator asking for frames, for good
        for preset in ["shutter", "dash", PRESET_CUSTOM] {
            let floor = |v| IndicatorCfg { hold_floor: v, preset: preset.into(), ..Default::default() }.resolved().hold_floor;
            assert_eq!(
                (floor(f64::NAN), floor(0.5), floor(1.5), floor(f64::NEG_INFINITY), floor(0.9), floor(0.94)),
                (0.94, 0.8, 1.0, 0.8, 0.9, 0.94),
                "{preset}"
            );
            // the clamp changes an existing key, so it is reported (under every preset: no preset sets it)
            let w = MotionConfig::diagnose(&format!("[indicator]\npreset = \"{preset}\"\nhold_floor = 0.7\n"));
            assert_eq!(w, ["indicator.hold_floor = 0.7 is outside 0.8–1; using 0.8"], "{preset}");
        }
        assert_eq!(MotionConfig::diagnose("[indicator]\nhold_floor = nan\n"), ["indicator.hold_floor = NaN is outside 0.8–1; using 0.94"]);
        assert!(MotionConfig::diagnose("[indicator]\nhold_floor = 0.8\n").is_empty());
    }

    /// Review Focus 1: an older motion.toml predates every new key and may pin its own follow spring. It runs the
    /// default, Shutter, which sets the follow spring and says so; at its default the spring is not news.
    #[test]
    fn an_older_user_file_runs_shutter() {
        let text = r#"[indicator]  # hairline "keep going": length = progress; armed = chevron at the center (^ open, v close)
haptic               = true      # trackpad tick when the pull becomes / stops being releasable
ease_exponent        = 1.0       # fill = 1-(1-p)^exponent, p = pull/commit; 1–4
follow_stiffness     = 900.0     # spring chasing the target fill, 1/s^2; 100–2000
follow_damping       = 70.0      # its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–100
alpha                = 0.55      # line opacity while pulling; 0–1
armed_alpha          = 0.9       # opacity when armed; 0–1
thickness            = 2.0       # line thickness while pulling, device px; 0.5–4
armed_thickness      = 3.0       # thickness when armed, device px; 0.5–4
max_width_fraction   = 0.85      # longest line, fraction of the card width; 0.2–1
chevron_px           = 14.0      # chevron width at armed, px; 6–40
chevron_angle_deg    = 35.0      # chevron arm angle, degrees; 10–60
wink_ms              = 120.0     # commit: close chevron folds flat, open chevron lifts, ms; 40–400
lift_px              = 3.0       # commit: the open chevron lifts this far, px; 0–10
chevron_thickness_px = 4.0       # chevron stroke, device px; 1–6
gap_start_p          = 0.75      # progress at which the open line splits in the middle; 0.3–0.95
gap_spacing_px       = 6.0       # clear space either side of the chevron, px; 0–20
arm_ms               = 120.0     # chevron stroke-on duration, ms; 40–400
hold_floor           = 0.94      # fill fraction shown while a rhythm hold is pending; 0.8–1.0
snap_px              = true      # snap geometry to whole device pixels
exit_ms              = 60.0      # stepped disappearance after commit / full retract (1 -> 0.5 -> 0), ms; 20–200
"#;
        let r = ind(text).resolved();
        assert_eq!((r.preset.as_str(), r.arm_line(), r.enter_p, r.follow_stiffness), ("shutter", ArmLine::Part, 0.074, 4000.0));
        assert_eq!(r, IndicatorCfg::default().resolved(), "Shutter, with Shutter's follow spring");
        let w = MotionConfig::diagnose(text);
        assert_eq!(w, ["indicator.preset = \"shutter\" (the default) overrides follow_stiffness (use preset = \"custom\" to run the file's values)"]);
        let at_default = text.replace("= 900.0 ", "= 1200.0");
        assert!(MotionConfig::diagnose(&at_default).is_empty(), "{:?}", MotionConfig::diagnose(&at_default));
    }

    #[test]
    fn preset_labels() {
        let labels: Vec<_> = INDICATOR_PRESETS.into_iter().chain([PRESET_CUSTOM]).map(IndicatorCfg::preset_label).collect();
        assert_eq!(labels, ["Shutter", "Dash", "Custom (motion.toml)"]);
        assert_eq!(IndicatorCfg::preset_label("perforation"), "Dash", "renamed");
        assert_eq!(IndicatorCfg::preset_label("today"), "Shutter", "what it runs");
        assert_eq!(IndicatorCfg::preset_label("bogus"), "Shutter");
    }

    #[test]
    fn dash_is_shutter_with_a_dashed_tearing_line() {
        let d = IndicatorCfg::default();
        let (p, s) = (d.with_preset("dash"), d.with_preset("shutter"));
        assert_eq!((p.pattern(), p.arm_line(), p.preset.as_str()), (Pattern::Dash, ArmLine::Tear, "dash"));
        let only = IndicatorCfg { preset: s.preset.clone(), pattern: s.pattern.clone(), arm_line: s.arm_line.clone(), ..p.clone() };
        assert_eq!(only, s, "only the name, the pattern and the arm line differ from Shutter");
        assert_eq!(((p.follow_stiffness, p.follow_damping), p.retract()), ((4000.0, 126.0), (1200.0, 70.0)), "Shutter's springs");
        assert_eq!(p.resolved(), p);
    }

    #[test]
    fn shutter_keeps_a_solid_line() {
        let d = IndicatorCfg::default();
        assert_eq!(d.pattern, "solid");
        let s = d.resolved();
        assert_eq!((s.pattern(), s.arm_line()), (Pattern::Solid, ArmLine::Part));
        let dashed = IndicatorCfg { pattern: "dash".into(), ..d.clone() }.with_preset("shutter");
        assert_eq!(dashed.pattern(), Pattern::Solid, "Shutter governs the pattern");
    }

    #[test]
    fn the_presets_are_shutter_then_dash() {
        assert_eq!(INDICATOR_PRESETS[..], ["shutter", "dash"]);
        assert_eq!(IndicatorCfg::preset_label("dash"), "Dash");
    }

    /// Review Focus 4: a custom file's pattern and tear are named when they do nothing or not what they say.
    #[test]
    fn pattern_and_tear_are_diagnosed() {
        let text = "[indicator]\npreset = \"custom\"\npattern = \"dots\"\n";
        assert_eq!(ind(text).pattern(), Pattern::Solid, "an unknown pattern is solid");
        assert_eq!(MotionConfig::diagnose(text), ["unknown indicator.pattern \"dots\" (use solid | dash)"]);

        let text = "[indicator]\npreset = \"custom\"\narm_line = \"tear\"\n";
        assert_eq!(ind(text).arm_line(), ArmLine::Tear);
        let w = MotionConfig::diagnose(text);
        assert!(w.len() == 1 && w[0].contains("tear") && w[0].contains("pattern") && w[0].contains("dash"), "{w:?}");

        let text = "[indicator]\npreset = \"custom\"\npattern = \"dash\"\narm_line = \"tear\"\n";
        assert_eq!(MotionConfig::diagnose(text), Vec::<String>::new());

        let text = "[indicator]\npreset = \"dash\"\n";
        assert_eq!(MotionConfig::diagnose(text), Vec::<String>::new());
        let text = "[indicator]\npreset = \"dash\"\npattern = \"solid\"\n";
        assert_eq!(MotionConfig::diagnose(text), Vec::<String>::new(), "a key at its default is not news");

        let text = "[indicator]\npreset = \"shutter\"\npattern = \"dash\"\n";
        assert_eq!(ind(text).resolved().pattern(), Pattern::Solid, "Shutter governs the pattern");
        let w = MotionConfig::diagnose(text);
        assert!(w.len() == 1 && w[0].contains("pattern") && w[0].contains("custom"), "{w:?}");
    }

    /// Review Focus 5: Graham's own motion.toml predates `pattern`, and may say `preset = "shutter"`.
    #[test]
    fn an_older_user_file_is_unchanged() {
        let text = r#"[indicator]  # hairline "keep going": length = progress; armed = chevron at the center (^ open, v close)
haptic               = true      # trackpad tick when the pull becomes / stops being releasable
ease_exponent        = 1.0       # fill = 1-(1-p)^exponent, p = pull/commit; 1–4
follow_stiffness     = 1200.0    # spring chasing the target fill, 1/s^2; 100–8000
follow_damping       = 70.0      # its damping, 1/s (about 2*sqrt(stiffness) = no overshoot); 10–200
alpha                = 0.55      # line opacity while pulling; 0–1
armed_alpha          = 0.9       # opacity when armed; 0–1
thickness            = 2.0       # line thickness while pulling, device px; 0.5–4
armed_thickness      = 3.0       # thickness when armed, device px; 0.5–4
max_width_fraction   = 0.85      # longest line, fraction of the card width; 0.2–1
chevron_px           = 14.0      # chevron width at armed, px; 6–40
chevron_angle_deg    = 35.0      # chevron arm angle, degrees; 10–60
wink_ms              = 120.0     # commit: close chevron folds flat, open chevron lifts, ms; 40–400
lift_px              = 3.0       # commit: the open chevron lifts this far, px; 0–10
chevron_thickness_px = 4.0       # chevron stroke, device px; 1–6
gap_start_p          = 0.75      # progress at which the open line splits in the middle; 0.3–0.95
gap_spacing_px       = 6.0       # clear space either side of the chevron, px; 0–20
arm_ms               = 120.0     # chevron stroke-on duration, ms; 40–400
hold_floor           = 0.94      # fill fraction shown while a rhythm hold is pending; 0.8–1.0
snap_px              = true      # snap geometry to whole device pixels
exit_ms              = 60.0      # stepped disappearance after commit / full retract (1 -> 0.5 -> 0), ms; 20–200
preset               = "shutter" # the indicator at launch: "today" | "tight-split" | "tight-leash" | "shutter" | "shutter-vertex" | "custom" (the keys below as written)
preset_keys          = false     # Cmd-Shift-P / Cmd-Shift-O step through the presets in the running app
arm_line             = "cut"     # the line when the pull arms: "cut" (open fades, close is removed) | "fade" (both fade at their own weight) | "part" (the ends run, no fade)
chevron_cap          = "square"  # the chevron's stroke ends: "square" | "butt"
stroke_grows         = false     # a folded chevron's stroke steps from `thickness` to `chevron_thickness_px` as it arms
arm_curve            = "ramp"    # the arm value: "ramp" (arm_ms, eased) | "chase" (fast start both ways, time constant arm_ms / 4)
cancel_exit          = false     # a pull that ends armed without committing steps out at once
wink_curve           = "linear"  # the commit lift and fold: "linear" | "ease"
fold_fade            = 1.0       # how much the close chevron fades while it folds; 0–1
enter_p              = 0.0       # the line reaches full opacity at this fill (0.074 = the end of the detent; 0 = at once); 0–0.5
commit_arms          = false     # a commit always ends on the chevron, even if no frame saw the pull armed
gap_retracts         = false     # the open gap closes as a released line retracts
follow_max_lag       = 1.0       # the fill is never further than this from the finger (1 = no limit); 0.005–1
retract_stiffness    = 0.0       # spring when no finger is down, 1/s^2 (0 = the follow spring); 0–8000
retract_damping      = 0.0       # its damping, 1/s; 0–200
open_chevron         = "stroke"  # the open ^: "stroke" (drawn from its apex into the gap) | "fold" (the center of the line folds up)
vertex               = false     # the mark's amber point on the chevron's apex while armed
"#;
        assert_eq!(ind(text).resolved(), IndicatorCfg::default().with_preset("shutter"), "Shutter, with a solid line");
        assert_eq!(MotionConfig::diagnose(text), Vec::<String>::new());
    }
}

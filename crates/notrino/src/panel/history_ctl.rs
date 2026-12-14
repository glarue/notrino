//! Wires the history drawer: scroll phases, keys, paging and the frame clock tie the pure `ScrollMachine`,
//! `Indicator` and `History` to the `PanelWindow` properties. Everything is main-thread.
//!
//! Frame clock: the app's rendering notifier calls [`HistoryCtl::frame`] before each render; a tick runs only
//! while something is moving (or an input just woke it), and asks for another redraw while `busy`. Idle = no frames.
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use notrino_core::blocks::{color_tags, parse_blocks, tag_keys, unlink, Block, Line};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};

use crate::appstate::AppState;
use crate::error::AppError;
use crate::health::Area;
use crate::lines;
use crate::motion::config::{IndicatorCfg, MotionConfig, Overrides, INDICATOR_PRESETS, PRESET_CUSTOM};
use crate::motion::indicator::{Indicator, Ink};
use crate::motion::prim::snap_px;
use crate::motion::record::Recorder;
use crate::motion::scroll::{Ctx, Event, Frame, Phase, ScrollEv, ScrollMachine};
use crate::motion::tune::{self, TuneWatcher};
use crate::motion::Ms;
use crate::panel::history::{History, Move, Row, RowKind, HEAD_H, ROW_H};
use crate::panel::nav::NavAction;
use crate::theme::tags::tag_model;
use crate::service::{self, CursorDto, NoteRefDto, NoteSummaryDto};
use crate::placement::COMPACT_W;
use crate::{trace, HRow, PanelWindow};

/// Notes per page (keyset paging over the index).
const PAGE: u32 = 50;
/// An empty history opens to this height: it shows "No notes yet" (one header and one row of room).
const EMPTY_H: f64 = HEAD_H + ROW_H;
/// Slots in the row pool at least (the viewport at its smallest row height plus margin; see `pool_size`).
const POOL_MIN: usize = 48;
/// Spare slots beyond the viewport's rows.
const POOL_SPARE: usize = 16;
/// Re-ticks in one frame when a page lands or a settle snaps (each may change what the next needs).
const MAX_PASSES: usize = 3;

/// The scrub callout's height (matches `history.slint`).
const SCRUB_H: f64 = 22.0;
/// The preset tip (⌘⇧P / ⌘⇧O) shows this long after a press, then fades over `PRESET_LABEL_FADE_MS`.
const PRESET_LABEL_MS: Ms = 1200.0;
const PRESET_LABEL_FADE_MS: Ms = 200.0;

type RestoreFn = Rc<dyn Fn(&str) -> bool>;
/// Target, title, created, append: the router opens the note view (true = it did).
type OpenNoteFn = Rc<dyn Fn(NoteRefDto, String, Option<String>, bool) -> bool>;
type OpenChangedFn = Rc<dyn Fn(bool)>;
type ActiveChangedFn = Rc<dyn Fn(bool)>;
/// Where pages come from: the index by default (a test can swap in a failing one).
type PagerFn = Box<dyn Fn(&CursorDto) -> Result<Vec<NoteSummaryDto>, AppError>>;

/// Tune mode (`NOTRINO_TUNE=1`): hot reload of `motion.toml`, ⌘S write-back and the HUD.
struct Tune {
    path: std::path::PathBuf,
    watcher: TuneWatcher,
    hud_on: bool,
    /// The last reload failed to parse.
    error: bool,
    /// Something to tell Graham in the HUD (ignored keys, a refused ⌘S); cleared by the next good reload or write.
    notice: Option<String>,
    /// Keeps the poll running.
    #[allow(dead_code)]
    timer: slint::Timer,
}

/// What a test (or the tune HUD) can observe.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub top: f64,
    pub content_h: f64,
    pub g: f64,
    pub selected_text: Option<String>,
    pub pulling: bool,
}

/// Reduced Motion: a close fading the list out (`settle.reduce_close_fade`) before the drawer drops.
#[derive(Clone, Copy)]
struct FadeOut {
    /// When it began.
    t0: Ms,
    /// The openness and list top shown when it began, held until it ends (the machine is already shut and pinned to the
    /// newest row).
    g: f64,
    top: f64,
    /// The list's opacity when it began. It fades from there at the open's rate, so a close during the open's fade-in
    /// is that much shorter.
    a0: f64,
}

struct Inner {
    /// What runs: `base` with `overrides` over it, and the indicator under `pick` when there is one.
    cfg: MotionConfig,
    /// The motion file's config (what ⌘S writes back) and the user's settings over it.
    base: MotionConfig,
    overrides: Overrides,
    /// The preset ⌘⇧P / ⌘⇧O picked: lasts until the app quits or the file reloads, and is never written to disk.
    pick: Option<String>,
    /// When the pick was made: its tip shows from then until it has faded (`None` once gone).
    picked_at: Option<Ms>,
    machine: ScrollMachine,
    ind: Indicator,
    hist: History,
    /// The first page is in `hist` (loaded lazily, freed when the drawer is fully closed).
    loaded: bool,
    reduce: bool,
    /// Reduced Motion: when the list started fading in.
    fade_from: Option<Ms>,
    /// Reduced Motion: the close fade running. Ends on a reopen, a live pull, a hide, or once it has run.
    fade_out: Option<FadeOut>,
    /// The machine's list top as of the last tick or key scroll.
    top: f64,
    /// The list viewport height, `min(content, view_px, view_cap)`.
    view_h: f64,
    /// The most the viewport may be (the room the window can grant the drawer).
    view_cap: f64,
    /// The most the drawer may show: the room the window has right now (`FrameCtl` raises it once grown).
    gate: f64,
    g: f64,
    pulling: bool,
    /// An input woke the clock.
    wake: bool,
    busy: bool,
    /// The last tick's `Frame.reason` and pull progress, for the tune HUD.
    reason: &'static str,
    progress: Option<f64>,
    /// The last time ⌥ scrolled the open list; the callout shows from then until it has faded.
    scrub_at: Option<Ms>,
    /// Bumped when `hist` rows or selection change (so the pool re-checks every slot).
    ver: u64,
    /// The `ver` the pool last matched.
    pooled_ver: u64,
    /// Slots in the row pool (row `r` lives in slot `r % pool`).
    pool: usize,
    /// The `hist` row each pool slot currently shows (`None` = empty). Slot index = model index.
    slot_row: Vec<Option<usize>>,
    /// The colors the rows' inline tags and links wear (`set_ink`).
    ink: lines::Ink,
    /// Another level is on top: gestures and keys are dead and the rows are kept.
    covered: bool,
    /// The drawer was open when it was covered (`uncover` reopens it) and where the list was.
    kept_open: bool,
    kept_top: f64,
}

pub struct HistoryCtl {
    st: Arc<AppState>,
    ui: Weak<PanelWindow>,
    s: RefCell<Inner>,
    /// The one rows model, bound to the UI for the panel's life: rows are a slot pool updated in place, never replaced
    /// (a new model makes Slint's repeater drop and rebuild every row instance, losing hover and the selection fade).
    rows: Rc<VecModel<HRow>>,
    /// Row writes to `rows` so far (tests watch what a change touches).
    model_writes: Cell<usize>,
    visible: Cell<bool>,
    clock: Cell<Option<Ms>>,
    reduce_override: Cell<Option<bool>>,
    restore: RefCell<Option<RestoreFn>>,
    open_note: RefCell<Option<OpenNoteFn>>,
    open_changed: RefCell<Option<OpenChangedFn>>,
    active_changed: RefCell<Option<ActiveChangedFn>>,
    /// The drawer is active (`g > 0`, a pull, or open) as last reported to `active_changed`.
    active: Cell<bool>,
    haptic: RefCell<Box<dyn Fn()>>,
    pager: RefCell<Option<PagerFn>>,
    recorder: RefCell<Option<Recorder>>,
    rec_timer: slint::Timer,
    tune: RefCell<Option<Tune>>,
}

/// New list top that shows the row `[y, y + h)` below the sticky header (24 px) and above the viewport's end.
pub fn reveal_top(top: f64, view_h: f64, y: f64, h: f64) -> f64 {
    let (lo, hi) = (y + h - view_h, y - HEAD_H); // lowest top that shows the row's end, highest that clears the header
    if top > hi {
        hi.max(0.0)
    } else if top < lo {
        lo
    } else {
        top
    }
}

/// The day label of the row at the viewport's center: the last day header at or above it.
pub fn scrub_label(h: &History, top: f64, view_h: f64) -> String {
    let center = top + view_h / 2.0;
    let rows = h.rows();
    let i = rows.partition_point(|r| r.y <= center);
    rows[..i].iter().rev().find(|r| r.kind == RowKind::Header).or_else(|| rows.iter().find(|r| r.kind == RowKind::Header)).map(|r| r.label.clone()).unwrap_or_default()
}

/// The callout's y inside the list viewport: proportional to how far through the list the viewport is.
pub fn scrub_y(top: f64, max_top: f64, view_h: f64) -> f64 {
    if max_top <= 0.0 {
        return 0.0;
    }
    (top / max_top).clamp(0.0, 1.0) * (view_h - SCRUB_H).max(0.0)
}

/// Callout opacity: full for `delay` ms after the last ⌥ scroll, then a linear fade over `fade` ms.
pub fn scrub_alpha(now: Ms, last: Ms, delay: Ms, fade: Ms) -> f32 {
    let idle = now - last;
    if idle <= delay {
        1.0
    } else if fade <= 0.0 || idle >= delay + fade {
        0.0
    } else {
        (1.0 - (idle - delay) / fade) as f32
    }
}

/// Whether two rows show the same thing. `ModelRc` compares by identity, so the tags are compared by content.
fn same_row(a: &HRow, b: &HRow) -> bool {
    let tags = |m: &ModelRc<crate::TagRef>| m.iter().map(|t| (t.text, t.hue)).collect::<Vec<_>>();
    tags(&a.tags) == tags(&b.tags)
        && tags(&a.fit_tags) == tags(&b.fit_tags)
        && HRow { tags: b.tags.clone(), fit_tags: b.fit_tags.clone(), ..a.clone() } == *b
}

/// A row's Markdown as it draws (`HRow.styled`) and the keys of the tags it shows inline; `None` when it draws plain.
/// Its line is `md`'s alone (one line, never a title: `parse_blocks`), its tags in their ink and every link unlinked
/// (`blocks::unlink`): a row's link or tag is colored text, never a click target. Drawn as Browse draws a line
/// (`lines::styled`), so a line Slint refuses or misreads draws plain.
fn row_styled(md: &str, ink: &lines::Ink) -> Option<(slint::StyledText, Vec<String>)> {
    let Some(Block::Line(line)) = parse_blocks(md, &|_| None).blocks.into_iter().next() else { return None };
    let keys = tag_keys(&line.markup);
    let markup = unlink(&color_tags(&line.markup, &|key| lines::tag_ink(&ink.tags, key)), &ink.link);
    let st = lines::styled(&Line { markup, ..line }, &ink.tags)?;
    Some((st, keys))
}

/// Row `r` as the window draws it, its line styled in `ink` when it can be (`row_styled`). `fit_tags` are the tags it
/// doesn't show inline: the pills the row shows while its whole line fits (all of them for a row drawn plain).
pub(crate) fn to_hrow(r: &Row, ink: &lines::Ink) -> HRow {
    // `History` prefixes drafts for plain-text consumers; the row component adds its own prefix.
    let text = if r.kind == RowKind::Draft { r.text.strip_prefix("unsaved draft: ").unwrap_or(&r.text) } else { &r.text };
    let (styled, inline) = match row_styled(&r.md, ink) {
        Some((st, keys)) => (Some(st), keys),
        None => (None, Vec::new()),
    };
    let fit: Vec<&String> = r.tags.iter().filter(|t| !inline.contains(&t.to_lowercase())).collect();
    HRow {
        kind: match r.kind {
            RowKind::Header => 0,
            RowKind::Note => 1,
            RowKind::Draft => 2,
        },
        y: r.y as f32,
        h: r.h as f32,
        time: r.time.as_str().into(),
        text: text.into(),
        tags: tag_model(&r.tags),
        rich: styled.is_some(),
        styled: styled.unwrap_or_default(),
        fit_tags: tag_model(&fit),
        shot: r.shot,
        picture: r.picture,
        draft_mark: r.draft_mark,
        label: r.label.as_str().into(),
        count: r.count as i32,
        selected: r.selected,
    }
}

impl HistoryCtl {
    pub fn new(st: Arc<AppState>, ui: Weak<PanelWindow>, base: &MotionConfig) -> Rc<Self> {
        let overrides = Overrides::default();
        let cfg = base.with(&overrides);
        Rc::new(HistoryCtl {
            st,
            ui,
            s: RefCell::new(Inner {
                machine: ScrollMachine::new(&cfg),
                ind: Indicator::new(&cfg.indicator),
                cfg,
                base: base.clone(),
                overrides,
                pick: None,
                picked_at: None,
                hist: History::new(),
                loaded: false,
                reduce: false,
                fade_from: None,
                fade_out: None,
                top: 0.0,
                view_h: 0.0,
                view_cap: f64::INFINITY,
                gate: f64::INFINITY,
                g: 0.0,
                pulling: false,
                wake: false,
                busy: false,
                reason: "",
                progress: None,
                scrub_at: None,
                ver: 0,
                pooled_ver: 0,
                pool: POOL_MIN,
                slot_row: vec![],
                ink: lines::Ink::default(),
                covered: false,
                kept_open: false,
                kept_top: 0.0,
            }),
            rows: Rc::new(VecModel::default()),
            model_writes: Cell::new(0),
            visible: Cell::new(false),
            clock: Cell::new(None),
            reduce_override: Cell::new(None),
            restore: RefCell::new(None),
            open_note: RefCell::new(None),
            open_changed: RefCell::new(None),
            active_changed: RefCell::new(None),
            active: Cell::new(false),
            haptic: RefCell::new(Box::new(crate::platform::haptic_tick)),
            pager: RefCell::new(None),
            recorder: RefCell::new(None),
            rec_timer: slint::Timer::default(),
            tune: RefCell::new(None),
        })
    }

    /// Binds the UI callbacks: keys, row clicks, the history button and (off macOS) the wheel.
    pub fn connect(self: &Rc<Self>, ui: &PanelWindow) {
        ui.set_rows(ModelRc::from(self.rows.clone()));
        let h = self.clone();
        ui.on_history_clicked(move || h.on_button());
        let h = self.clone();
        ui.on_row_clicked(move |i| h.on_row_clicked(i));
        let h = self.clone();
        ui.on_tune_key(move |k| h.tune_key(k));
        let h = self.clone();
        ui.on_preset_key(move |step| h.preset_key(step));
        #[cfg(not(target_os = "macos"))]
        {
            // macOS feeds phases from an NSEvent monitor instead (and swallows the event, so this never double-feeds).
            // Slint's wheel delta is already px (precise), so `wheel_line_px` does not apply.
            use crate::motion::scroll::Phase;
            let h = self.clone();
            ui.on_wheel(move |dy, alt| {
                h.on_scroll(ScrollEv { t: h.now(), dy: dy as f64, phase: Phase::None, mom: Phase::None, precise: true, alt });
            });
        }
    }

    /// Takes draft `id` into compose; true if it went in (the editor was empty).
    pub fn set_restore(&self, f: impl Fn(&str) -> bool + 'static) {
        *self.restore.borrow_mut() = Some(Rc::new(f));
    }

    /// Opens the note view for a picked plain note row; true = it opened.
    pub fn set_open_note(&self, f: impl Fn(NoteRefDto, String, Option<String>, bool) -> bool + 'static) {
        *self.open_note.borrow_mut() = Some(Rc::new(f));
    }

    /// Fired when the drawer commits open (`true`) or closed, by any route, except while covered.
    pub fn set_open_changed(&self, f: impl Fn(bool) + 'static) {
        *self.open_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Fired when the drawer becomes active (`g > 0`, a pull, or open) or idle. Unlike `open_changed`, a pull that
    /// springs back counts, and the drawer stays active until it has fully closed.
    pub fn set_active_changed(&self, f: impl Fn(bool) + 'static) {
        *self.active_changed.borrow_mut() = Some(Rc::new(f));
    }

    /// Reports a change in activity. Call with no borrow of `s` held: the hook may resize the window and call back in.
    fn sync_active(&self) {
        let Ok(active) = self.s.try_borrow().map(|s| s.g > 0.0 || s.pulling || s.machine.is_open()) else { return };
        if self.active.replace(active) == active {
            return;
        }
        let f = self.active_changed.borrow().clone();
        if let Some(f) = f {
            f(active);
        }
    }

    fn fire_open_changed(&self, open: bool) {
        let f = self.open_changed.borrow().clone();
        if let Some(f) = f {
            f(open);
        }
    }

    pub fn set_haptic(&self, f: impl Fn() + 'static) {
        *self.haptic.borrow_mut() = Box::new(f);
    }

    /// Fixes the clock (tests); `None` goes back to the process clock.
    pub fn set_clock(&self, t: Option<Ms>) {
        self.clock.set(t);
    }

    /// Overrides the system Reduce Motion setting (sticks across shows).
    pub fn set_reduce_motion(&self, v: bool) {
        self.set_reduce_override(Some(v));
    }

    /// The Reduce Motion setting: `Some` overrides the system's (sticks across shows), `None` follows it again.
    /// Applies at once.
    pub fn set_reduce_override(&self, v: Option<bool>) {
        self.reduce_override.set(v);
        let reduce = v.unwrap_or_else(crate::platform::reduce_motion);
        {
            let mut s = self.s.borrow_mut();
            s.reduce = reduce;
            s.ind.set_reduce(reduce);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_reduce_motion(reduce);
        }
    }

    /// The motion file's config: new feel values apply from the next gesture, under the user's overrides. A load
    /// drops the preset pick: the file is in charge again.
    pub fn set_config(&self, cfg: &MotionConfig) {
        let mut s = self.s.borrow_mut();
        s.base = cfg.clone();
        s.pick = None;
        Self::apply_config(&mut s);
    }

    /// The user's settings over the motion file's config (kept through tune reloads).
    pub fn set_overrides(&self, o: Overrides) {
        {
            let mut s = self.s.borrow_mut();
            s.overrides = o;
            Self::apply_config(&mut s);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw(); // an open list takes a new height on the next frame
        }
    }

    fn apply_config(s: &mut Inner) {
        // From the file's config every time, never from `s.cfg`: `custom` must run the file's own values (its follow
        // spring among them), not those the previous pick set.
        let mut cfg = s.base.with(&s.overrides);
        if let Some(p) = &s.pick {
            cfg.indicator = cfg.indicator.with_preset(p);
        }
        s.machine.set_config(&cfg);
        s.ind.set_config(&cfg.indicator);
        s.cfg = cfg;
        s.wake = true;
    }

    pub fn config(&self) -> MotionConfig {
        self.s.borrow().cfg.clone()
    }

    /// The preset the indicator is running: the pick, else the file's.
    pub fn preset(&self) -> String {
        self.s.borrow().cfg.indicator.preset.clone()
    }

    /// ⌘⇧P (`step` 1) and ⌘⇧O (-1): the next or previous preset, wrapping, at once (mid-pull included), with its tip.
    /// False, and nothing happens, when the running config has `preset_keys` off (the key goes on to the editor).
    pub fn preset_key(&self, step: i32) -> bool {
        let now = self.now();
        let label = {
            let mut s = self.s.borrow_mut();
            if !s.cfg.indicator.preset_keys {
                return false;
            }
            // `custom` is in the cycle (last) only when the file runs it; a name not in the cycle starts at the preset it
            // runs (a renamed one at its new name, any other at the default).
            let mut cycle = INDICATOR_PRESETS.to_vec();
            if s.base.indicator.preset == PRESET_CUSTOM {
                cycle.push(PRESET_CUSTOM);
            }
            let n = cycle.len() as i32;
            let running = IndicatorCfg::preset_run(&s.cfg.indicator.preset);
            let at = cycle.iter().position(|p| *p == running).unwrap_or(0) as i32;
            let i = (at + step).rem_euclid(n) as usize;
            s.pick = Some(cycle[i].to_string());
            s.picked_at = Some(now);
            Self::apply_config(&mut s);
            format!("Indicator: {}  {}/{n}", IndicatorCfg::preset_label(cycle[i]), i + 1)
        };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_preset_label(label.into());
            ui.set_preset_label_alpha(1.0);
            ui.window().request_redraw();
        }
        true
    }

    /// Replaces where pages come from (tests).
    pub fn set_pager(&self, f: impl Fn(&CursorDto) -> Result<Vec<NoteSummaryDto>, AppError> + 'static) {
        *self.pager.borrow_mut() = Some(Box::new(f));
    }

    /// Records every scroll event to files (`NOTRINO_RECORD_GESTURES`); `None` stops (and flushes).
    pub fn set_recorder(self: &Rc<Self>, r: Option<Recorder>) {
        let on = r.is_some();
        *self.recorder.borrow_mut() = r;
        if on {
            // The idle flush needs a clock even when no frames run.
            let h = Rc::downgrade(self);
            self.rec_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(250), move || {
                if let Some(h) = h.upgrade() {
                    if let Some(r) = h.recorder.borrow_mut().as_mut() {
                        r.tick(h.now());
                    }
                }
            });
        } else {
            self.rec_timer.stop();
        }
    }

    /// Tune mode: poll `path` every 400 ms and reload, ⌘S writes back, ⌘D shows the HUD.
    pub fn enable_tune(self: &Rc<Self>, path: std::path::PathBuf) {
        let timer = slint::Timer::default();
        let h = Rc::downgrade(self);
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(tune::POLL_MS), move || {
            if let Some(h) = h.upgrade() {
                h.tune_poll();
            }
        });
        *self.tune.borrow_mut() = Some(Tune { watcher: TuneWatcher::new(&path), path, hud_on: false, error: false, notice: None, timer });
    }

    /// One watcher poll: a good file applies, a bad one keeps the previous values and says so in the HUD.
    pub fn tune_poll(&self) {
        let reloaded = {
            let mut t = self.tune.borrow_mut();
            let Some(t) = t.as_mut() else { return };
            let Some(res) = t.watcher.poll(&t.path) else { return };
            t.error = res.is_err();
            t.notice = None;
            match &res {
                Err(e) => log::warn!("{}: {e}; kept previous motion params", t.path.display()),
                Ok(_) => {
                    // Keys and names that parse but do nothing: a typo would otherwise just not tune anything.
                    let warns = std::fs::read_to_string(&t.path).map(|x| MotionConfig::diagnose(&x)).unwrap_or_default();
                    for w in &warns {
                        log::warn!("{}: {w}; ignored", t.path.display());
                    }
                    t.notice = warns.first().map(|w| format!("motion.toml: {w}{}", if warns.len() > 1 { format!(" (+{} more)", warns.len() - 1) } else { String::new() }));
                }
            }
            res.ok()
        };
        if let Some(cfg) = reloaded {
            self.set_config(&cfg);
        }
        self.refresh_hud();
        self.s.borrow_mut().wake = true;
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw();
        }
    }

    /// ⌘S (0) and ⌘D (1). True = consumed; outside tune mode nothing happens and the key is left alone.
    pub fn tune_key(&self, key: i32) -> bool {
        {
            let mut t = self.tune.borrow_mut();
            let Some(t) = t.as_mut() else { return false };
            match key {
                0 => {
                    // Never overwrite a file that is mid-edit (it does not parse): the live values would replace it.
                    if std::fs::read_to_string(&t.path).is_ok_and(|x| MotionConfig::parse(&x).is_err()) {
                        t.error = true;
                        t.notice = Some("motion.toml has errors — fix or delete it before ⌘S".into());
                    } else {
                        // The file's own values under every preset, never the user's overrides, the preset pick or a
                        // named preset's values (`custom` runs the file's follow spring). `diagnose` skips
                        // a governed key at its default, so the dump reloads without an override line.
                        let text = self.s.borrow().base.render();
                        let wrote = t.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&t.path, text));
                        match wrote {
                            Ok(()) => {
                                t.watcher.mark_written(&t.path);
                                t.error = false;
                                t.notice = None;
                            }
                            Err(e) => log::warn!("cannot write {}: {e}", t.path.display()),
                        }
                    }
                }
                1 => t.hud_on = !t.hud_on,
                _ => return false,
            }
        }
        self.refresh_hud();
        true
    }

    fn refresh_hud(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Ok(s) = self.s.try_borrow() else { return };
        self.refresh_hud_from(&ui, &s);
    }

    /// The frame clock (the test clock when set): `FrameCtl` steps the results region on it too.
    pub fn now(&self) -> Ms {
        self.clock.get().unwrap_or_else(crate::motion::now_ms)
    }

    /// Reduce Motion, as the drawer has it.
    pub fn reduce_motion(&self) -> bool {
        self.s.try_borrow().map_or_else(|_| self.reduce_override.get().unwrap_or(false), |s| s.reduce)
    }

    /// The drawer's own settle (`[settle]`), live through tune reloads: the rest card glides on it when a note opens or
    /// closes, so it moves with the list. `None` while the drawer is busy.
    pub fn settle_rules(&self) -> Option<crate::motion::drawer::SettleRules> {
        self.s.try_borrow().ok().map(|s| s.cfg.settle.rules())
    }

    /// The results region's settle (`[views] results_*`), live through tune reloads. `None` while the drawer is busy.
    pub fn results_rules(&self) -> Option<crate::motion::drawer::SettleRules> {
        self.s.try_borrow().ok().map(|s| s.cfg.views.results_rules())
    }

    /// The results region's settle while `flip-live` flips (`[views] flip_speed`), live through tune reloads. `None`
    /// while the drawer is busy.
    pub fn flip_rules(&self) -> Option<crate::motion::drawer::SettleRules> {
        self.s.try_borrow().ok().map(|s| s.cfg.views.flip_rules())
    }

    /// The Settings index jump's spring (`[settings] jump_*`), live through tune reloads. `None` while the drawer is
    /// busy.
    pub fn settings_jump(&self) -> Option<crate::motion::prim::Spring> {
        self.s.try_borrow().ok().map(|s| s.cfg.settings.jump())
    }

    /// The picture viewer's zoom spring (`[viewer] zoom_*`), live through tune reloads. `None` while the drawer is busy.
    pub fn viewer_zoom(&self) -> Option<crate::motion::prim::Spring> {
        self.s.try_borrow().ok().map(|s| s.cfg.viewer.zoom())
    }

    /// The search results' ceiling rule (`[views] results_ceiling`), live through tune reloads. `None` while the drawer
    /// is busy.
    pub fn results_ceiling(&self) -> Option<crate::sizer::ResultsCeiling> {
        self.s.try_borrow().ok().map(|s| crate::sizer::results_ceiling(&s.cfg.views.results_ceiling))
    }

    pub fn is_open(&self) -> bool {
        self.s.borrow().machine.is_open()
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    /// A history row is selected (Enter and ↓ belong to the list).
    pub fn has_selection(&self) -> bool {
        self.s.borrow().hist.selected().is_some()
    }

    /// The selected row's key (`n:<id>`, `d:<id>`), if one is selected.
    pub fn selected_key(&self) -> Option<String> {
        self.s.borrow().hist.selected().map(|r| r.key.clone())
    }

    pub fn is_covered(&self) -> bool {
        self.s.borrow().covered
    }

    /// Another level (search, a note) goes on top: the drawer closes with its settle, keeping rows, list top and
    /// selection; gestures and keys are dead until `uncover`.
    pub fn cover(&self) {
        {
            let mut s = self.s.borrow_mut();
            if s.covered {
                return;
            }
            s.covered = true;
            s.kept_open = s.machine.is_open();
            s.kept_top = s.top;
        }
        if self.s.borrow().kept_open {
            self.close();
        } else {
            self.settle_pull_shut();
        }
    }

    /// A pull that never committed is still partly out when something covers the drawer: gestures are dead from here,
    /// so nothing would ever finish it. Drop it, so the drawer is fully shut under the cover (rows and selection stay).
    fn settle_pull_shut(&self) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            if s.machine.is_open() || !(s.pulling || s.g > 0.0) {
                return;
            }
            s.machine.reset();
            s.ind.reset();
            s.g = 0.0;
            s.fade_out = None;
            s.pulling = false;
            s.wake = true;
        }
        self.tick_at(now);
    }

    /// The level above went away: reopen to where the drawer was (if it was open).
    pub fn uncover(&self) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            if !s.covered {
                return;
            }
            s.covered = false;
            if !s.kept_open {
                return;
            }
            s.kept_open = false;
            if !s.loaded {
                self.load_first(&mut s);
            }
            s.machine.open_by_key(now);
            let top = s.kept_top;
            s.machine.scroll_to(top);
            s.wake = true;
        }
        self.tick_at(now);
    }

    /// A note level saved and popped back to Compose or History (`AfterSave::List`): the list is stale, so it reloads.
    /// Uncovers like `uncover`, but when the drawer comes back (it was open under the note) the saved note `select`ed
    /// is the selected row. Never `on_saved`: that resets `covered`/`kept_open` and would leave the stack and the
    /// drawer disagreeing about whether the list is open.
    pub fn refresh_after_save(&self, select: Option<&str>) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            let s = &mut *s;
            let reopen = s.covered && s.kept_open;
            s.covered = false;
            s.kept_open = false;
            if !reopen {
                s.hist.clear(); // stays shut; the next open loads fresh rows
                s.loaded = false;
                s.ver += 1;
                return;
            }
            self.load_first(s);
            s.hist.select_key(select.map(|id| format!("n:{id}")));
            s.machine.open_by_key(now);
            let top = match s.hist.selected() {
                Some(r) => reveal_top(s.kept_top, s.view_h, r.y, ROW_H),
                None => s.kept_top,
            };
            s.machine.scroll_to(top);
            s.wake = true;
        }
        self.tick_at(now);
    }

    /// The notes folder changed from outside (the watcher, the launch catch-up). A list that isn't loaded (shut, or the
    /// panel hidden) is left alone: the next open loads fresh. A loaded one reloads in place, as many notes as it holds
    /// (a page at least) with the drafts, and keeps its selection: `set_first_page` keeps the selected key while its row
    /// survives (a draft that became a mark hands it to its note). The list top then holds the selected row's offset
    /// from it, or without a selection the distance from the newest end, clamped to the content. It goes to the machine
    /// while open, or to `kept_top` while covered; a pull in flight stays pinned to the newest row.
    pub fn notes_changed(&self) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            let s = &mut *s;
            if !s.loaded {
                return;
            }
            let want = s.hist.note_count().max(PAGE as usize).min(service::MAX_LIMIT as usize);
            let notes = match service::recent_logic(&self.st, None, want as u32) {
                Ok(n) => n,
                Err(e) => {
                    log::warn!("history: {e}");
                    self.st.health.failed(Area::Index);
                    return;
                }
            };
            let drafts = service::list_drafts_logic(&self.st).unwrap_or_default();
            let top = if s.covered { s.kept_top } else { s.top };
            let held = s.hist.selected().map(|r| r.y - top);
            let from_end = s.hist.content_h() - top;
            s.hist.set_conflicted(service::conflicted_rels(&self.st));
            s.hist.set_first_page(notes, drafts, want, chrono::Local::now().fixed_offset());
            let top = match (held, s.hist.selected()) {
                (Some(off), Some(r)) => r.y - off,
                _ => s.hist.content_h() - from_end,
            };
            if let Some(ui) = self.ui.upgrade() {
                self.ctx(&ui, s); // the viewport for the new content
            }
            let top = top.clamp(0.0, (s.hist.content_h() - s.view_h).max(0.0));
            if s.covered {
                s.kept_top = top;
            } else if s.machine.is_open() {
                s.top = top;
                s.machine.scroll_to(top);
            }
            s.ver += 1;
            s.wake = true;
            trace::log("hist_reloaded");
        }
        self.tick_at(now);
    }

    /// The notes left out of the list (rel paths; their delete waits for its Undo). A loaded list rebuilds in place
    /// (`notes_changed`); one not loaded uses the set on its next load.
    pub fn set_hidden(&self, rels: HashSet<String>) {
        let loaded = {
            let mut s = self.s.borrow_mut();
            s.hist.set_hidden(rels);
            s.loaded
        };
        if loaded {
            self.notes_changed();
        }
    }

    /// The colors the rows' inline tags and links wear, from the panel's theme (`Ctl::put_ink`). New ones recolor the
    /// rows shown at once; the rest take them as they come into view.
    pub(crate) fn set_ink(&self, ink: lines::Ink) {
        let mut s = self.s.borrow_mut();
        let s = &mut *s;
        if s.ink == ink {
            return;
        }
        s.ink = ink;
        // While a change waits for the next frame (`ver`), that frame redraws every row with the new ink.
        if s.ver != s.pooled_ver {
            return;
        }
        for (slot, r) in s.slot_row.iter().enumerate() {
            let Some(row) = r.and_then(|r| s.hist.rows().get(r)) else { continue };
            let row = to_hrow(row, &s.ink);
            if !self.rows.row_data(slot).is_some_and(|old| same_row(&old, &row)) {
                self.rows.set_row_data(slot, row);
                self.model_writes.set(self.model_writes.get() + 1);
            }
        }
    }

    /// The colors the rows wear (`set_ink`; a test's view of them).
    #[cfg(test)]
    pub(crate) fn ink(&self) -> lines::Ink {
        self.s.borrow().ink.clone()
    }

    /// The note rows' texts, newest first (the list's content; a test's view of it).
    #[cfg(test)]
    pub fn note_texts(&self) -> Vec<String> {
        self.s.borrow().hist.rows().iter().filter(|r| r.kind == RowKind::Note).rev().map(|r| r.text.clone()).collect()
    }

    /// The tags of the note row whose text is `text`, as the list holds it now (a test's view of it); `None` with no
    /// such row.
    #[cfg(test)]
    pub fn note_tags(&self, text: &str) -> Option<Vec<String>> {
        let s = self.s.borrow();
        s.hist.rows().iter().find(|r| r.kind == RowKind::Note && r.text == text).map(|r| r.tags.clone())
    }

    pub fn rows_loaded(&self) -> usize {
        self.s.borrow().hist.rows().len()
    }

    pub fn snapshot(&self) -> Snapshot {
        let s = self.s.borrow();
        Snapshot { top: s.top, content_h: s.hist.content_h(), g: s.g, selected_text: s.hist.selected().map(|r| r.text.clone()), pulling: s.pulling }
    }

    // ---- panel lifecycle ----

    /// A fresh show: closed, nothing loaded, no indicator.
    pub fn on_show(&self) {
        self.visible.set(true);
        let reduce = self.reduce_override.get().unwrap_or_else(crate::platform::reduce_motion);
        self.reset(reduce);
        self.sync_active();
    }

    /// The panel hid (Esc, hotkey, click-away), possibly mid-gesture or mid-settle: drop everything.
    pub fn on_hide(&self) {
        self.visible.set(false);
        let reduce = self.s.borrow().reduce;
        self.reset(reduce);
        self.sync_active();
    }

    /// A note was saved with the panel kept open: the list is stale, so close it.
    pub fn on_saved(&self) {
        let (reduce, was_open) = {
            let s = self.s.borrow();
            (s.reduce, s.machine.is_open())
        };
        self.reset(reduce);
        self.sync_active();
        if was_open {
            self.fire_open_changed(false);
        }
    }

    fn reset(&self, reduce: bool) {
        let mut s = self.s.borrow_mut();
        s.machine.reset();
        s.ind.reset();
        s.hist.clear();
        s.loaded = false;
        s.reduce = reduce;
        s.ind.set_reduce(reduce);
        s.fade_from = None;
        s.fade_out = None;
        s.top = 0.0;
        s.view_h = 0.0;
        s.g = 0.0;
        s.pulling = false;
        s.wake = false;
        s.busy = false;
        s.scrub_at = None;
        s.picked_at = None; // the tip goes with the panel; the pick stays
        s.covered = false;
        s.kept_open = false;
        s.ver += 1;
        if let Some(ui) = self.ui.upgrade() {
            self.clear_ui(&ui, &mut s);
        }
    }

    fn clear_ui(&self, ui: &PanelWindow, s: &mut Inner) {
        self.free_rows(s);
        ui.set_drawer_h(0.0);
        ui.set_list_view_h(0.0);
        ui.set_list_top(0.0);
        ui.set_top_stretch(0.0);
        ui.set_sticky_label("".into());
        ui.set_sticky_count(0);
        ui.set_start_label("".into());
        ui.set_at_end(false);
        ui.set_empty_history(false);
        ui.set_reduce_motion(s.reduce);
        ui.set_list_alpha(1.0);
        ui.set_ink(ModelRc::new(VecModel::<crate::InkRect>::default()));
        ui.set_chev_visible(false);
        ui.set_chev_alpha(0.0);
        ui.set_chev_butt(false);
        ui.set_chev_dot(false);
        ui.set_chev_dot_y(0.0);
        ui.set_chev_dot_d(0.0);
        ui.set_preset_label_alpha(0.0);
        ui.set_scrub_alpha(0.0);
        ui.set_scrub_label("".into());
    }

    /// Empties the pool, keeping the model: the rows' memory goes, the repeater's instances go with them.
    fn free_rows(&self, s: &mut Inner) {
        if self.rows.row_count() > 0 {
            self.rows.set_vec(vec![]);
            self.model_writes.set(self.model_writes.get() + 1);
        }
        s.slot_row.clear();
        s.pooled_ver = s.ver;
    }

    /// Brings the pool in line with `s.hist` for a viewport at `top`: only slots whose row moved or changed are written.
    fn sync_rows(&self, s: &mut Inner, top: f64) {
        let need = (s.view_h / HEAD_H).ceil() as usize + 2 + POOL_SPARE;
        let pool = need.max(POOL_MIN);
        if pool != s.pool {
            self.free_rows(s); // the pool was resized (a config change): start it over
            s.pool = pool;
        }
        let range = s.hist.pool_window(top, s.view_h, s.pool);
        let len = range.len();
        if len == 0 {
            if self.rows.row_count() > 0 {
                self.free_rows(s);
            }
            s.pooled_ver = s.ver;
            return;
        }
        let writes = &self.model_writes;
        let bump = || writes.set(writes.get() + 1);
        while self.rows.row_count() < len {
            self.rows.push(HRow::default());
            s.slot_row.push(None);
            bump();
        }
        while self.rows.row_count() > len {
            self.rows.remove(self.rows.row_count() - 1);
            s.slot_row.pop();
            bump();
        }
        let changed = s.ver != s.pooled_ver;
        for r in range {
            let slot = r % s.pool;
            if slot >= len {
                continue; // cannot happen while the window is `pool` consecutive rows; never write out of range
            }
            let moved = s.slot_row[slot] != Some(r);
            if moved || changed {
                let row = to_hrow(&s.hist.rows()[r], &s.ink);
                if moved || !self.rows.row_data(slot).is_some_and(|old| same_row(&old, &row)) {
                    self.rows.set_row_data(slot, row);
                    bump();
                }
                s.slot_row[slot] = Some(r);
            }
        }
        s.pooled_ver = s.ver;
    }

    // ---- frame clock ----

    /// Called before each render (rendering notifier): ticks only while moving or just woken.
    pub fn frame(&self) {
        if !self.visible.get() {
            return;
        }
        let due = self.s.try_borrow().is_ok_and(|s| s.wake || s.busy);
        if due {
            self.tick_at(self.now());
        }
    }

    fn ctx(&self, ui: &PanelWindow, s: &mut Inner) -> Ctx {
        let content = s.hist.content_h();
        let natural = if s.loaded && s.hist.rows().is_empty() { EMPTY_H } else { content };
        s.view_h = natural.min(s.cfg.edge.view_px).min(s.view_cap).max(0.0);
        Ctx {
            editor_at_top: ui.get_editor_at_top(),
            list_content_h: content,
            list_view_h: s.view_h,
            has_more: s.hist.has_more(),
            gate_shut: s.gate <= 0.0,
        }
    }

    /// The most the viewport may be (the card moved, or a display did): re-caps it on the next frame.
    pub fn set_view_cap(&self, cap: f64) {
        if let Ok(mut s) = self.s.try_borrow_mut() {
            if s.view_cap == cap {
                return;
            }
            s.view_cap = cap;
            s.wake = true;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw();
        }
    }

    /// The most the drawer may show (`f64::INFINITY` = no limit). Lowering it takes effect at once; raising it shows
    /// on the next frame.
    pub fn set_drawer_gate(&self, max: f64) {
        if let Ok(mut s) = self.s.try_borrow_mut() {
            if s.gate == max {
                return;
            }
            s.gate = max;
            s.wake = true;
        }
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_drawer_h() as f64 > max {
                ui.set_drawer_h(max.max(0.0) as f32);
            }
            ui.window().request_redraw();
        }
    }

    /// The viewport got shorter: a selected row that was in view stays in view (the list scrolls just enough).
    fn keep_selection_in_view(&self, ui: &PanelWindow, s: &mut Inner) {
        let before = s.view_h;
        self.ctx(ui, s);
        if before <= 0.0 || s.view_h >= before || !s.machine.is_open() {
            return;
        }
        let Some(y) = s.hist.selected().map(|r| r.y) else { return };
        if y >= s.top && y + ROW_H <= s.top + before {
            let top = reveal_top(s.top, s.view_h, y, ROW_H);
            if (top - s.top).abs() > f64::EPSILON {
                s.top = top;
                s.machine.scroll_to(top);
            }
        }
    }

    /// One frame: step the machine and indicator, apply its events (load, page, snap, free), publish to the UI.
    pub fn tick_at(&self, now: Ms) {
        // The commit callback runs after the borrow is released (the router may call back in).
        let commit = self.tick_inner(now);
        self.sync_active();
        if let Some(open) = commit {
            self.fire_open_changed(open);
        }
    }

    fn tick_inner(&self, now: Ms) -> Option<bool> {
        let ui = self.ui.upgrade()?;
        let Ok(mut s) = self.s.try_borrow_mut() else { return None };
        let s = &mut *s;
        s.wake = false;
        let mut committed = false;
        let mut commit = None;
        let mut frame;
        let mut pass = 0;
        let fade_ms = s.cfg.settle.reduce_fade_ms().max(1.0);
        self.keep_selection_in_view(&ui, s);
        loop {
            let ctx = self.ctx(&ui, s);
            frame = s.machine.tick(now, &ctx);
            let mut again = false;
            for ev in s.machine.drain_events() {
                match ev {
                    Event::Opened | Event::Closed => {
                        committed = true;
                        let open = matches!(ev, Event::Opened);
                        commit = Some(open);
                        trace::log(if open { "hist_opened" } else { "hist_closed" });
                        if open && !s.loaded {
                            self.load_first(s);
                            again = true;
                        }
                        let last_alpha = ui.get_list_alpha() as f64;
                        // A reopen ends a close fade at once; the fade-in below picks up from what was shown.
                        let faded = if open { s.fade_out.take().map(|_| last_alpha) } else { None };
                        if s.reduce {
                            s.machine.snap_settle();
                            // Fade only a key open (the list appears from nothing); a pull-open already showed it.
                            if open && !s.pulling {
                                s.fade_from = Some(now - faded.unwrap_or(0.0) * fade_ms);
                            }
                            // A close fades the list out where it is (`s.g` and `s.top` are still last frame's), then
                            // drops. Not under a cover: search or a note comes up over a shut drawer, as before.
                            if !open && s.cfg.settle.reduce_close_fade && s.g > 0.0 && !s.covered {
                                s.fade_from = None;
                                s.fade_out = Some(FadeOut { t0: now, g: s.g, top: s.top, a0: last_alpha });
                            }
                            again = true;
                        }
                    }
                    Event::ArmedChanged(a) => trace::log_at("hist_armed", trace::now_us(), &format!(",\"armed\":{a}")),
                    Event::PageWanted => {
                        if s.loaded && s.hist.has_more() {
                            let added = self.load_page(s);
                            s.machine.scroll_to(frame.list_top + added); // R4: anchor, no jump
                            again = true;
                        }
                    }
                }
            }
            pass += 1;
            if !again || pass >= MAX_PASSES {
                break;
            }
        }

        let ind_busy = s.ind.tick(now, frame.pull.as_ref(), committed);
        let ink = s.ind.ink(COMPACT_W, ui.window().scale_factor() as f64);
        if ink.haptic {
            (self.haptic.borrow())();
            trace::log("hist_haptic");
        }
        // The close fade ends once the list is gone, or at once when a pull takes the drawer.
        if frame.pull.is_some() || s.fade_out.is_some_and(|f| now - f.t0 >= f.a0 * fade_ms) {
            s.fade_out = None;
        }
        // Fully closed (or a pull that sprang back), and faded out: free the rows.
        if s.loaded && frame.g <= 0.0 && !s.machine.is_open() && frame.pull.is_none() && !s.covered && s.fade_out.is_none() {
            s.hist.clear();
            s.loaded = false;
            s.ver += 1;
            trace::log("hist_cleared");
        }
        let fade = s.fade_from.map(|t0| ((now - t0) / fade_ms).clamp(0.0, 1.0));
        if fade.is_some_and(|f| f >= 1.0) {
            s.fade_from = None;
        }
        let mut alpha = fade.unwrap_or(1.0);
        // While the close fades, the drawer shows the height and list top it had; `s.g` keeps the window's room.
        let held;
        let shown = match s.fade_out {
            Some(f) => {
                alpha = (f.a0 - (now - f.t0) / fade_ms).max(0.0);
                held = Frame { g: f.g, list_top: f.top, ..frame.clone() };
                &held
            }
            None => &frame,
        };
        s.g = shown.g;
        s.top = frame.list_top;
        s.pulling = frame.pull.is_some();
        s.reason = frame.reason;
        s.progress = frame.pull.as_ref().map(|p| p.progress);
        let scrub = self.scrub(s, now, shown);
        let tip = Self::preset_tip(&ui, s, now);
        s.busy = frame.busy || ind_busy || s.fade_from.is_some() || s.fade_out.is_some() || scrub || tip;
        self.publish(&ui, s, shown, &ink, alpha as f32);
        self.refresh_hud_from(&ui, s);
        if s.busy {
            trace::log_at("hist_frame", trace::now_us(), &format!(",\"g\":{:.3}", s.g));
            ui.window().request_redraw();
        }
        commit.filter(|_| !s.covered)
    }

    /// The tune HUD: the parse error or notice (shown even with the HUD off), else the last reason and progress.
    fn refresh_hud_from(&self, ui: &PanelWindow, s: &Inner) {
        let Ok(t) = self.tune.try_borrow() else { return };
        let Some(t) = t.as_ref() else { return };
        let (text, visible) = if t.error {
            (t.notice.clone().unwrap_or_else(|| "motion.toml error — kept previous values".into()), true)
        } else if let Some(n) = &t.notice {
            (n.clone(), true)
        } else {
            let p = s.progress.map_or(String::new(), |p| format!("  {:.0}%", p * 100.0));
            (format!("{}{p}", if s.reason.is_empty() { "idle" } else { s.reason }), t.hud_on)
        };
        ui.set_tune_hud(text.into());
        ui.set_tune_hud_visible(visible);
    }

    /// Publishes the ⌥ scrub callout; true while it is still showing (keep ticking).
    fn scrub(&self, s: &mut Inner, now: Ms, frame: &Frame) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        let alpha = s.scrub_at.map_or(0.0, |at| scrub_alpha(now, at, s.cfg.scrub_fade_delay_ms, s.cfg.scrub_fade_ms));
        if alpha <= 0.0 {
            s.scrub_at = None;
            if ui.get_scrub_alpha() > 0.0 {
                ui.set_scrub_alpha(0.0);
            }
            return false;
        }
        let max_top = (s.hist.content_h() - s.view_h).max(0.0);
        ui.set_scrub_label(scrub_label(&s.hist, frame.list_top, s.view_h).into());
        ui.set_scrub_y(scrub_y(frame.list_top, max_top, s.view_h) as f32);
        ui.set_scrub_alpha(alpha);
        true
    }

    /// Publishes the preset tip's fade; true while it is still showing (keep ticking). Its text is set by the press.
    fn preset_tip(ui: &PanelWindow, s: &mut Inner, now: Ms) -> bool {
        let Some(at) = s.picked_at else { return false };
        let alpha = scrub_alpha(now, at, PRESET_LABEL_MS, PRESET_LABEL_FADE_MS);
        if alpha <= 0.0 {
            s.picked_at = None;
        }
        ui.set_preset_label_alpha(alpha);
        alpha > 0.0
    }

    fn publish(&self, ui: &PanelWindow, s: &mut Inner, frame: &Frame, ink: &Ink, alpha: f32) {
        let mut drawer_h = (frame.g.clamp(0.0, 1.0) * s.view_h).min(s.gate);
        if s.cfg.settle.snap_px {
            // The rows' offset below uses it too. A round-up at a fractional scale never passes the list or the gate.
            drawer_h = snap_px(drawer_h, ui.window().scale_factor() as f64).min(s.view_h.min(s.gate));
        }
        // The list is bottom-anchored on the compose card: a partly open drawer shows the viewport's lower part.
        let vis_top = frame.list_top + s.view_h - drawer_h;
        self.sync_rows(s, frame.list_top);
        // The viewport's top, not the drawer's visible top: the header stays put while the drawer reveals the list.
        let (sticky, count) = s.hist.sticky_label(frame.list_top).unwrap_or_default();
        ui.set_sticky_label(sticky.into());
        ui.set_sticky_count(count as i32);
        ui.set_label_print(s.cfg.settle.label_print_px() as f32);
        ui.set_push_knee(s.cfg.edge.push_knee_px() as f32);
        ui.set_start_label(s.hist.start_label().unwrap_or_default().into());
        ui.set_at_end(s.loaded && !s.hist.has_more());
        ui.set_empty_history(s.loaded && s.hist.rows().is_empty() && drawer_h > 0.0);
        ui.set_reduce_motion(s.reduce);
        ui.set_list_alpha(alpha);
        ui.set_list_view_h(s.view_h as f32);
        ui.set_list_top(vis_top as f32);
        ui.set_top_stretch(frame.top_stretch as f32);
        let rects: Vec<crate::InkRect> =
            ink.rects.iter().map(|r| crate::InkRect { x: r.x as f32, y: r.y as f32, w: r.w as f32, h: r.h as f32, a: r.a as f32 }).collect();
        ui.set_ink(ModelRc::new(VecModel::from(rects)));
        let c = &ink.chevron;
        ui.set_chev_visible(c.visible);
        ui.set_chev_dir(c.dir as i32);
        ui.set_chev_len(c.len_frac as f32);
        ui.set_chev_angle(c.angle_deg as f32);
        ui.set_chev_lift(c.lift_px as f32);
        ui.set_chev_stroke(c.stroke as f32);
        ui.set_chev_alpha(c.alpha as f32);
        ui.set_chev_w(s.cfg.indicator.chevron_px as f32);
        ui.set_chev_butt(c.butt);
        ui.set_chev_dot(c.dot);
        ui.set_chev_dot_y(c.apex_y as f32);
        ui.set_chev_dot_d(c.dot_px as f32);
        ui.set_drawer_h(drawer_h as f32);
    }

    // ---- data ----

    fn load_first(&self, s: &mut Inner) {
        let notes = service::recent_logic(&self.st, None, PAGE).unwrap_or_else(|e| {
            log::warn!("history: {e}");
            self.st.health.failed(Area::Index);
            vec![]
        });
        let drafts = service::list_drafts_logic(&self.st).unwrap_or_default();
        s.hist.set_conflicted(service::conflicted_rels(&self.st));
        s.hist.set_first_page(notes, drafts, PAGE as usize, chrono::Local::now().fixed_offset());
        s.loaded = true;
        s.ver += 1;
    }

    /// Appends the next older page. Returns the px added above (to anchor the list top).
    fn load_page(&self, s: &mut Inner) -> f64 {
        let Some(cursor) = s.hist.cursor() else { return 0.0 };
        let page = match self.pager.borrow().as_ref() {
            Some(f) => f(&cursor),
            None => service::recent_logic(&self.st, Some(&cursor), PAGE),
        };
        match page {
            Ok(notes) => {
                let added = s.hist.append_page(notes, PAGE as usize, chrono::Local::now().fixed_offset());
                s.ver += 1;
                trace::log_at("hist_page", trace::now_us(), &format!(",\"added\":{added}"));
                added
            }
            Err(e) => {
                // Stop asking for this session: a retry per frame would hammer the index and the log.
                log::warn!("history page: {e}; not loading older notes");
                self.st.health.failed(Area::Index);
                s.hist.stop_paging();
                0.0
            }
        }
    }

    // ---- scroll ----

    /// A scroll event for the panel; true = the machine used it (swallow). Ignored while hidden.
    pub fn on_scroll(&self, ev: ScrollEv) -> bool {
        if !self.visible.get() {
            return false;
        }
        let Some(ui) = self.ui.upgrade() else { return false };
        let Ok(mut s) = self.s.try_borrow_mut() else { return false };
        let s = &mut *s;
        if s.covered {
            return false;
        }
        // An open pull needs the list's height to peek: load the first page when a pull toward older rows
        // starts: the first finger (Began/Changed) or wheel event with dy > 0 while not loaded, never from a momentum tail.
        // (A trackpad's `Began` often carries dy == 0, so the load must not wait for it.)
        let finger = ev.mom == Phase::None && matches!(ev.phase, Phase::Began | Phase::Changed | Phase::None);
        if finger && ev.dy > 0.0 && !s.loaded && !s.machine.is_open() && ui.get_editor_at_top() {
            self.load_first(s);
        }
        let ctx = self.ctx(&ui, s);
        if let Some(r) = self.recorder.borrow_mut().as_mut() {
            (r.content_h, r.view_h) = (ctx.list_content_h, ctx.list_view_h);
            r.record(&ev, s.machine.is_open());
        }
        let used = s.machine.on_scroll(&ev, &ctx);
        if ev.alt && ev.dy != 0.0 && s.machine.is_open() {
            s.scrub_at = Some(self.now());
        }
        s.wake = true;
        ui.window().request_redraw();
        used
    }

    // ---- keys and clicks ----

    /// A history key action decided by the router; true = handled (the editor must not see it).
    pub fn apply(&self, a: NavAction, alt: bool) -> bool {
        match a {
            NavAction::OpenHistory { select_newest } => {
                self.open(select_newest);
                true
            }
            NavAction::MoveOlder => {
                self.move_selection(true);
                true
            }
            NavAction::MoveNewer => {
                self.move_selection(false);
                true
            }
            NavAction::CloseHistory => {
                self.close();
                true
            }
            NavAction::Pick => self.pick(alt),
            NavAction::Hide
            | NavAction::Pass
            | NavAction::Ignore
            | NavAction::OpenSearch
            | NavAction::CloseSearch
            | NavAction::OpenNote { .. }
            | NavAction::SearchOlder
            | NavAction::SearchNewer
            | NavAction::SwitchMode
            | NavAction::NewNote
            | NavAction::Back
            | NavAction::Save
            | NavAction::ClosePopup => false,
        }
    }

    /// The history button: open, or close if already open.
    fn on_button(&self) {
        if self.is_covered() {
            return;
        }
        if self.is_open() {
            self.close();
        } else {
            self.open(false);
        }
    }

    fn on_row_clicked(&self, i: i32) {
        if self.is_covered() {
            return;
        }
        let picked = {
            let mut s = self.s.borrow_mut();
            let Some(idx) = s.slot_row.get(i.max(0) as usize).copied().flatten() else { return };
            let Some(key) = s.hist.rows().get(idx).map(|r| r.key.clone()) else { return };
            s.hist.select_key(Some(key));
            s.ver += 1;
            s.wake = true;
            s.hist.selected().is_some()
        };
        if picked {
            self.pick(false); // a click is Enter on that row (only drafts do anything yet)
        }
        self.tick_at(self.now());
    }

    pub fn open(&self, select_newest: bool) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            if !s.loaded {
                self.load_first(&mut s);
            }
            s.machine.open_by_key(now);
            if select_newest {
                s.hist.move_older(); // nothing selected -> the newest row; the open pins the list at it
                s.ver += 1;
            }
            s.wake = true;
        }
        self.tick_at(now);
    }

    pub fn close(&self) {
        let now = self.now();
        {
            let mut s = self.s.borrow_mut();
            s.machine.close_by_key(now);
            s.wake = true;
        }
        self.tick_at(now);
    }

    /// ↑ (`older`) or ↓ through the rows; ↑ at the oldest loaded row pages, then steps onto the new page.
    fn move_selection(&self, older: bool) {
        let mut close = false;
        {
            let mut s = self.s.borrow_mut();
            let s = &mut *s;
            let mut mv = if older { s.hist.move_older() } else { s.hist.move_newer() };
            if mv == Move::PageWanted {
                let added = self.load_page(s);
                s.top += added;
                s.machine.scroll_to(s.top); // R4: keep the same rows in view
                mv = s.hist.move_older();
            }
            match mv {
                Move::Selected(y) => {
                    let top = reveal_top(s.top, s.view_h, y, ROW_H);
                    if (top - s.top).abs() > f64::EPSILON {
                        s.top = top;
                        s.machine.scroll_to(top);
                    }
                    s.ver += 1;
                }
                Move::Close => close = true,
                Move::PageWanted | Move::None => {}
            }
            s.wake = true;
        }
        if close {
            self.close();
        } else {
            self.tick_at(self.now());
        }
    }

    /// Enter on the selected row. Always consumed while the list is open. A draft (or a note's draft mark) goes into an empty
    /// editor and the drawer closes; a plain note opens in the note view (⌥ appends) through the router's hook.
    fn pick(&self, alt: bool) -> bool {
        let id = self.s.borrow().hist.draft_for_selected(alt);
        if let Some(id) = id {
            let restore = self.restore.borrow().clone();
            if restore.is_some_and(|f| f(&id)) {
                self.close();
            }
            return true;
        }
        let note = self.s.borrow().hist.selected_note().map(|n| (NoteRefDto { id: n.id.clone(), rel_path: n.rel_path.clone() }, n.first_line.clone(), n.created.clone()));
        let hook = self.open_note.borrow().clone();
        if let (Some((target, title, created)), Some(f)) = (note, hook) {
            f(target, title, Some(created), alt);
        }
        true
    }
}

#[cfg(test)]
mod tests;

//! Wires the pure `WindowSizer` to the panel: the window is the rest card, and grows only while a claim (the history
//! drawer, the search results, a popup, the spelling menu) needs room. The host is behind `WindowOps`, so tests drive a
//! fake one.
//!
//! The ordering rule ("resize first, content second"): what the content may show (the drawer gate, `base-granted`,
//! `push-limit`, `popup-granted`, `search-room`) is only ever *lowered* before a resize, and only *raised* once the
//! window has the new size (the resize's `after`, or `before_render` when Slint learned the size late). Content that
//! opens in one step (search, the spelling menu) waits as a closure and runs at the same point. So the content never
//! outgrows the window. Search and popups release their room only after their close fade.
//!
//! Search claims the bar plus the results region's target height, so the window grows with the results (one resize per
//! change of that height, never per frame) and an empty search is the card plus the bar. The results ask, then arrive:
//! growth raises `search-room` once the window has grown, and the region then opens on the settle spring
//! (`[views] results_*`, stepped on the frame clock before each render, snapped under Reduce Motion), the card yielding
//! on the same motion. A shrink is the reverse: the region settles closed, and once it is at rest the window lets go
//! (a cap that follows the settle rules is the safety net).
//!
//! `[views] results_ceiling` picks the rule near the menu bar, read from the live config each time search opens.
//! `flip-live` opens above and, the first time the results outgrow the room there, flips them below for the rest of
//! the search: the window grows down first (keeping the old side's room), then `search-flip` fades the bar and results
//! out where they are while the region and the bar's slot settle closed (the card's edges on the motion); once they
//! rest (and the fade has run) the old side's room goes, and with that resize `search-below` flips and `search-flip`
//! clears, so they fade in below as both settle open. The flip's settles (closing, and the first opening below) run
//! `[views] flip_speed` times faster; the normal rules return once the new side first rests. A drag that re-grants the
//! claims shortens, never flips.
//!
//! When a note opens or closes (`glide_next_base`), the rest card's height glides on the drawer's own `[settle]`
//! rules (stepped on the frame clock, snapped under Reduce Motion) and goes out as `base-shown`, so it moves with the
//! list closing under the note or reopening over the list: the two sum to one motion. Growth claims the window first and
//! glides once it has the room; a shrink glides first, and once it rests the window lets go (`glide_cap` is the safety
//! net), the card holding its old grant until that resize lands. While it glides every height change retargets it; at
//! rest a change (typing) resizes at once. A drawer covered while it closes keeps the room it had through such a
//! change, so it never steps down mid-close. Near the menu bar R9 moves a taller rest down in one step; the gliding card
//! sits where a rest of the height it shows would (`rest-shift` bounds its lift), so it takes the room above first and
//! then moves its bottom, and a shrink the reverse.
//!
//! Until `attach`, every method is a no-op and the UI keeps its mode-P defaults. Main thread only.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak as RcWeak};
use std::time::Duration;

use slint::{ComponentHandle, Weak};

use crate::motion::config::MotionConfig;
use crate::motion::drawer::SettleRules;
use crate::motion::region::{self, Region};
use crate::motion::Ms;
use crate::panel::history_ctl::HistoryCtl;
use crate::placement::Rect;
use crate::shell::Input;
use crate::sizer::{
    self, claim_span, grant, live_flip, results_grant, results_side, rest_in_work, Ceiling, Claim, Grant, ResultsCeiling, ResultsSide, Span,
    WindowSizer,
};
use crate::PanelWindow;

/// The window as `FrameCtl` drives it. Rects are screen placement units, y down.
pub trait WindowOps {
    fn frame(&self) -> Rect;
    /// Issues the resize on the sync path. `after` runs once Slint reports the new size (if it is still pending then,
    /// `FrameCtl::before_render` runs it instead).
    fn resize(&self, frame: Rect, after: Box<dyn FnOnce()>);
    /// Starts the system's window drag from the mouse-down being handled. False when there is none to start from.
    fn begin_drag(&self) -> bool;
    /// The system moved the window (a drag): its current frame becomes the one the host asked for, so later
    /// re-constraints keep it as they keep a resize.
    fn adopt_frame(&self);
    fn invalidate_shadow(&self);
    fn work_area(&self, card: Rect) -> Option<Rect>;
    /// Takes the window off the screen at once but leaves it ordered in, so it still draws: a hide's last frame, drawn
    /// unseen, is what the next show starts from. The next show brings it back.
    fn conceal(&self);
    fn order_out(&self);
}

/// One dismiss step for a click in the headroom (R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadroomAction {
    Hide,
    ClosePopup,
    CloseMenu,
    CloseDrawer,
    Back,
    Nothing,
}

/// R6: in `HideOnClickAway` mode a headroom click hides like a click away; otherwise it closes the topmost thing.
pub fn headroom_action(popup: bool, menu: bool, drawer_open: bool, in_search: bool, click_away: bool) -> HeadroomAction {
    if click_away {
        HeadroomAction::Hide
    } else if popup {
        HeadroomAction::ClosePopup
    } else if menu {
        HeadroomAction::CloseMenu
    } else if drawer_open {
        HeadroomAction::CloseDrawer
    } else if in_search {
        HeadroomAction::Back
    } else {
        HeadroomAction::Nothing
    }
}

/// What the content may show: the drawer's height, the card's push, the rest card's height, whether a popup that
/// reaches past the card may show, and the search results' cap.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Content {
    gate: f64,
    push_limit: f64,
    base: f64,
    popup: bool,
    search_cap: f64,
}

impl Content {
    fn min(self, o: Content) -> Content {
        Content {
            gate: self.gate.min(o.gate),
            push_limit: self.push_limit.min(o.push_limit),
            base: self.base.min(o.base),
            popup: self.popup && o.popup,
            search_cap: self.search_cap.min(o.search_cap),
        }
    }
}

/// What search holds while it is open (and fading out).
#[derive(Clone, Copy, Debug)]
struct SearchClaim {
    grant: Grant,
    /// The bar plus the results' height this claim was granted for.
    want: i32,
    /// Chosen when search opens (R4) and kept (`flip-live` moves it below once).
    side: ResultsSide,
    /// `flip-live` mid-flip: the old side's grant, held (and shown, fading out) until its content has settled closed.
    leaving: Option<Grant>,
}

/// What the window waits on the results region to come to rest for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Await {
    Nothing,
    /// A smaller results claim (`search_target`).
    Shrink,
    /// Search closed: its room goes.
    Release,
    /// `flip-live`: the old side has faded; its room goes once the region has settled closed there.
    Flip,
}

/// Content that opens in one step once the window has room for it (search's `enter`, the spelling menu's `show`).
type Waiting = Vec<(Claim, Box<dyn FnOnce()>)>;

struct State {
    /// The card's x and width (the window's).
    x: i32,
    w: i32,
    work: Span,
    /// The remembered bottom edge (R9): the rest keeps it unless its top would leave the work area.
    anchor: i32,
    sizer: WindowSizer,
    /// The drawer's grant while `Drawer` is claimed.
    drawer: Option<Grant>,
    /// The results' claim while `Search` is claimed (R4: the side is kept).
    search: Option<SearchClaim>,
    /// How far the open popup reaches past the rest card `(top, bottom)`, while `Popup` is claimed.
    popup: Option<(i32, i32)>,
    /// The spelling menu's room `(up, down)`, while `Menu` is claimed.
    menu: Option<(i32, i32)>,
    /// Runs once the window has the room (at once when it already has).
    waiting: Waiting,
    /// The rest card's height (what the window holds for it): the wanted height, or while a glide shrinks the card the
    /// height it had, until the glide rests.
    base: f64,
    /// The drawer was covered (closing under a note) when the rest changed: it keeps the grant and the room it had, as
    /// re-granted around the new rest it could step down mid-close.
    drawer_kept: bool,
    /// A shrink the glide held is letting the window go: the content keeps its old base (`base-granted`) until the
    /// resize lands, so the push is still measured from the geometry the card is drawn in (`rest-bottom` and
    /// `push-room` go out only then). The card already shows its new height (`base-shown`).
    keep_base: bool,
    /// What the content shows now (never more than the window it is in has room for).
    shown: Content,
    /// The frame last asked of the host (or found there).
    requested: Rect,
    /// A resize whose `after` has not landed: its generation, and whether the host has issued it.
    pending: Option<(u64, bool)>,
    /// The frame the host has, as far as its `after`s tell (a resize still queued has not reached it).
    applied: Rect,
}

impl State {
    fn frame_rect(&self) -> Rect {
        let f = self.sizer.frame();
        Rect { x: self.x, y: f.top, w: self.w, h: f.h() }
    }

    fn target(&self) -> Content {
        let (gate, drawer_push) = self.drawer.map_or((0.0, 0), |g| (g.cap as f64, g.push_limit));
        // Mid-flip the results show on the old side, in the room it was granted (the window holds it): fewer hits for
        // the new side never clamp the old side's settle.
        let above = self.rooms().0.max(0);
        let (search_cap, search_push) = self.search.map_or((0.0, 0), |c| (c.leaving.map_or(c.grant.cap, |l| l.cap.min(above)) as f64, c.grant.push_limit));
        Content { gate, push_limit: drawer_push.max(search_push) as f64, base: self.base, popup: self.popup.is_some(), search_cap }
    }

    /// The rest grown by `up` and `down`, inside the work area.
    fn around_rest(&self, up: i32, down: i32) -> Span {
        let r = self.sizer.rest();
        Span { top: (r.top - up).max(self.work.top), bottom: (r.bottom + down).min(self.work.bottom) }
    }

    fn take_waiting(&mut self, kind: Claim) -> Waiting {
        let (gone, keep) = std::mem::take(&mut self.waiting).into_iter().partition(|(c, _)| *c == kind);
        self.waiting = keep;
        gone
    }

    /// Screen room above and below the rest card.
    fn rooms(&self) -> (i32, i32) {
        let r = self.sizer.rest();
        (r.top - self.work.top, self.work.bottom - r.bottom)
    }
}

/// The window-local values the card binding needs.
struct Geometry {
    rest_bottom: f64,
    /// How far R9 moved the rest down from its anchor: a gliding card is lifted by up to this.
    rest_shift: f64,
    room_above: f64,
    /// Room above the rest inside the window, what the push measures against: the screen room, or less once a drag
    /// moved a pushed window down (the card keeps its place in it).
    push_room: f64,
    room_below: f64,
    search_below: bool,
    search_flip: bool,
}

pub struct FrameCtl {
    me: RcWeak<FrameCtl>,
    ui: Weak<PanelWindow>,
    history: Rc<HistoryCtl>,
    /// The history's ceiling rule (`flip` acts as `push`, R3).
    ceiling: Ceiling,
    /// The drawer's full height and the most the card moves down for it or the results: both the max list height.
    view_px: Cell<f64>,
    push_cap: Cell<f64>,
    /// The search results' ceiling rule (`[views] results_ceiling`, R2) while the history (which holds the live config)
    /// is busy.
    results_ceiling: Cell<ResultsCeiling>,
    /// Search and popups release their room no sooner than this after they close (their fade, plus a frame).
    release_after: Duration,
    popup_timer: slint::Timer,
    /// Search's close fade: then its release waits for the region to rest.
    search_timer: slint::Timer,
    /// The results region's height, settling toward `search-region-target` on the frame clock.
    results: RefCell<Region>,
    /// The frame clock at the region's last step while it moves.
    results_last: Cell<Option<Ms>>,
    /// The bar's slot while `flip-live` folds it into the results' settle (same rules): closing with the old side,
    /// opening with the new one. `bar_driven` from the fade-out until it is back at full height.
    bar: RefCell<Region>,
    bar_driven: Cell<bool>,
    /// The region and the bar's slot settle on the flip's sped-up rules: from the old side's fade-out until the new
    /// side first comes to rest (a later target change before that rest still settles fast).
    flip_fast: Cell<bool>,
    /// The live `(results_rules, flip_rules)`, last read from the history (which holds the live config).
    rules: Cell<(SettleRules, SettleRules)>,
    /// A shrink or release waiting for the region to rest.
    search_await: Cell<Await>,
    /// The safety net on `search_await` (`rest_cap`).
    rest_timer: slint::Timer,
    /// Search closed (its room goes after the fade): result-height changes no longer move the window.
    search_closing: Cell<bool>,
    /// The results' height a pending shrink settles on.
    search_target: Cell<i32>,
    ops: RefCell<Option<Rc<dyn WindowOps>>>,
    s: RefCell<Option<State>>,
    /// Bumped per resize; only the latest resize's `after` lands.
    gen: Cell<u64>,
    /// `(card-top, card-h)` at the last rendered frame.
    last_card: Cell<Option<(f32, f32)>>,
    /// `HideOnClickAway`: a headroom click hides.
    click_away: Cell<bool>,
    /// The next rest change glides (`glide_next_base`); dropped by the next `before_render`.
    glide_armed: Cell<bool>,
    /// The rest card glides: `base-shown` is `glide`'s height, not the content's.
    gliding: Cell<bool>,
    /// The rest card's height while it glides, settling toward `glide_to` (never past what the window has granted).
    glide: RefCell<Region>,
    /// The rest card's wanted height while it glides (the last `on_base_want`).
    glide_to: Cell<f64>,
    /// The frame clock at the glide's last step while it moves.
    glide_last: Cell<Option<Ms>>,
    /// The frame clock at the last `before_render`: a glide's first step is the time since, a frame at most (the
    /// drawer's own first step after an idle frame), so it moves with a drawer that starts in the same turn.
    drawn_at: Cell<Option<Ms>>,
    /// The drawer's live `[settle]` rules, last read from the history.
    settle: Cell<SettleRules>,
    /// The safety net on a shrink waiting for the glide to rest (`glide_cap`).
    glide_timer: slint::Timer,
    /// The glide rested on a shrink and the window is letting go: `base-shown` stays on the new height until the
    /// resize lands (content and geometry go out together, `publish(true)`); then the card follows its content.
    glide_landing: Cell<bool>,
    /// The hide's `done`, waiting for the collapse to be drawn (or the fallback timer).
    collapse: RefCell<Option<Box<dyn FnOnce()>>>,
    collapse_timer: slint::Timer,
}

/// How long a hide waits for the collapsed frame to be drawn before it orders out anyway.
const COLLAPSE_FALLBACK: Duration = Duration::from_millis(100);

/// A results shrink or release waits for the region to come to rest, but no longer than the settle's own cap plus this
/// (the region ends its settle at that cap, so this only fires when no frames are drawn): a safety net, not a feel value.
const REST_CAP_SLACK: Duration = Duration::from_millis(250);

/// The history drawer's ceiling: `flip` is parsed but acts as `push` (R3).
fn history_ceiling(name: &str) -> Ceiling {
    match sizer::ceiling(name) {
        Ceiling::Flip => Ceiling::Push,
        c => c,
    }
}

impl FrameCtl {
    pub fn new(ui: Weak<PanelWindow>, cfg: &MotionConfig, history: Rc<HistoryCtl>) -> Rc<Self> {
        Rc::new_cyclic(|me| FrameCtl {
            me: me.clone(),
            ui,
            history,
            ceiling: history_ceiling(&cfg.edge.ceiling),
            view_px: Cell::new(cfg.edge.view_px),
            push_cap: Cell::new(cfg.edge.push_cap_px),
            results_ceiling: Cell::new(sizer::results_ceiling(&cfg.views.results_ceiling)),
            release_after: Duration::from_millis(cfg.views.fade_ms.max(0.0) as u64 + 20),
            popup_timer: slint::Timer::default(),
            search_timer: slint::Timer::default(),
            results: RefCell::new(Region::new(cfg.views.results_rules())),
            results_last: Cell::new(None),
            bar: RefCell::new(Region::new(cfg.views.results_rules())),
            bar_driven: Cell::new(false),
            flip_fast: Cell::new(false),
            rules: Cell::new((cfg.views.results_rules(), cfg.views.flip_rules())),
            search_await: Cell::new(Await::Nothing),
            rest_timer: slint::Timer::default(),
            search_closing: Cell::new(false),
            search_target: Cell::new(0),
            ops: RefCell::new(None),
            s: RefCell::new(None),
            gen: Cell::new(0),
            last_card: Cell::new(None),
            click_away: Cell::new(false),
            glide_armed: Cell::new(false),
            gliding: Cell::new(false),
            glide: RefCell::new(Region::new(cfg.settle.rules())),
            glide_to: Cell::new(0.0),
            glide_last: Cell::new(None),
            drawn_at: Cell::new(None),
            settle: Cell::new(cfg.settle.rules()),
            glide_timer: slint::Timer::default(),
            glide_landing: Cell::new(false),
            collapse: RefCell::new(None),
            collapse_timer: slint::Timer::default(),
        })
    }

    pub fn attach(&self, ops: Rc<dyn WindowOps>) {
        *self.ops.borrow_mut() = Some(ops);
    }

    pub fn set_click_away(&self, on: bool) {
        self.click_away.set(on);
    }

    /// The max list height (`Settings.max_list_h`): the drawer's full height and the push cap. Held claims are
    /// granted again at once.
    pub fn set_max_list_h(&self, px: f64) {
        let unchanged = self.view_px.get() == px && self.push_cap.get() == px;
        self.view_px.set(px);
        self.push_cap.set(px);
        if unchanged {
            return;
        }
        self.update(|slot| {
            if let Some(st) = slot.as_mut() {
                self.reclaim(st);
            }
        });
    }

    /// The results' rule used while the history (which holds the live config) is busy.
    pub fn set_results_ceiling(&self, c: ResultsCeiling) {
        self.results_ceiling.set(c);
    }

    fn ops(&self) -> Option<Rc<dyn WindowOps>> {
        self.ops.borrow().clone()
    }

    /// Attached to a host (until then the UI keeps its mode-P defaults).
    pub fn is_attached(&self) -> bool {
        self.ops.borrow().is_some()
    }

    /// Attached and placed: claims mean something.
    fn sizing(&self) -> bool {
        self.is_attached() && self.s.borrow().is_some()
    }

    /// The rest card (screen rect). Zero before the first `placed`.
    pub fn rest(&self) -> Rect {
        self.s.borrow().as_ref().map_or(Rect { x: 0, y: 0, w: 0, h: 0 }, |st| {
            let r = st.sizer.rest();
            Rect { x: st.x, y: r.top, w: st.w, h: r.h() }
        })
    }

    /// The rest after a show or recenter: `card` on the display whose work area is `work`. Held claims are granted
    /// again for the new spot. Resizes only if the frame this needs is not the one the host has, or will have once a
    /// resize in flight lands (that resize stays pending, so its `after` still raises the content, or a new one
    /// supersedes it).
    pub fn placed(&self, card: Rect, work: Rect) {
        let Some(ops) = self.ops() else { return };
        let host = ops.frame();
        self.stop_glide(); // the rest is `card` now
        self.update(|slot| {
            let old = slot.take();
            let (requested, pending) = match &old {
                Some(o) if o.pending.is_some() => (o.requested, o.pending),
                _ => (host, None),
            };
            let rest = Span { top: card.y, bottom: card.y + card.h };
            let mut st = State {
                x: card.x,
                w: card.w,
                work: Span { top: work.y, bottom: work.y + work.h },
                anchor: rest.bottom,
                sizer: WindowSizer::new(rest),
                drawer: None,
                search: None,
                popup: None,
                menu: None,
                waiting: Vec::new(),
                base: card.h as f64,
                drawer_kept: false,
                keep_base: false,
                shown: old.as_ref().map_or(Content { gate: 0.0, push_limit: 0.0, base: card.h as f64, popup: false, search_cap: 0.0 }, |o| o.shown),
                requested,
                pending,
                applied: host,
            };
            if let Some(o) = old {
                st.drawer = o.drawer;
                st.search = o.search;
                st.popup = o.popup;
                st.menu = o.menu;
                st.waiting = o.waiting;
                self.reclaim(&mut st);
            }
            *slot = Some(st);
        });
    }

    /// The rest card wants `want` px (the editor grew, a note bar came): R9 keeps the bottom anchor, then the window
    /// follows. Armed (`glide_next_base`) or while gliding, the card glides to it instead (`glide_base`).
    pub fn on_base_want(&self, want: f64) {
        crate::dlog!("base want {want}");
        if (self.glide_armed.take() || self.gliding.get()) && self.sizing() {
            self.glide_base(want);
            return;
        }
        let covered = self.history.is_covered();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            self.set_base(st, want, covered);
        });
    }

    /// The next rest change glides: a note opens or closes (its content swaps in one step) and the list moves with it.
    /// Unused, it is dropped by the next `before_render`.
    pub fn glide_next_base(&self) {
        self.glide_armed.set(true);
    }

    /// The rest card is `want` px: R9 keeps the bottom anchor, and every claim is taken again around it, but a drawer
    /// `covered` (closing under a note) keeps the room it has.
    fn set_base(&self, st: &mut State, want: f64, covered: bool) {
        st.base = want;
        st.sizer.set_rest(rest_in_work(st.anchor, want.ceil() as i32, st.work));
        st.drawer_kept = covered && st.drawer.is_some();
        self.reclaim(st);
    }

    /// The card glides to `want` from what it shows now: growth claims the window now (the glide follows what it has
    /// granted); a shrink keeps the window's room until the glide rests on it (`glide_rested`), or `glide_cap` passes.
    fn glide_base(&self, want: f64) {
        if !self.gliding.replace(true) {
            let from = self.s.borrow().as_ref().map_or(want, |st| st.base.min(st.shown.base));
            self.glide.borrow_mut().snap(from);
            self.glide_last.set(None);
        }
        let landing = self.glide_landing.replace(false); // a change before the shrink landed glides on from here
        self.glide_to.set(want);
        let covered = self.history.is_covered();
        let held = self.s.borrow().as_ref().is_some_and(|st| want < st.base);
        if held {
            let me = self.me.clone();
            self.glide_timer.start(slint::TimerMode::SingleShot, self.glide_cap(), move || {
                if let Some(me) = me.upgrade() {
                    crate::dlog!("the card's glide never came to rest: the window lets go anyway");
                    me.glide_rested();
                }
            });
        } else {
            self.glide_timer.stop();
        }
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            st.keep_base &= !landing;
            if want > st.base {
                self.set_base(st, want, covered);
            }
        });
    }

    /// How long a shrink waits for the glide at most: its settle's cap (from the live rules), plus slack.
    fn glide_cap(&self) -> Duration {
        Duration::from_millis(region::rest_cap_ms(&self.live_settle()).ceil() as u64) + REST_CAP_SLACK
    }

    /// The drawer's live `[settle]` rules; the last ones read while the history is busy.
    fn live_settle(&self) -> SettleRules {
        if let Some(r) = self.history.settle_rules() {
            self.settle.set(r);
        }
        self.settle.get()
    }

    /// One frame of the rest card's glide (from the frame clock, before each render): it settles toward `glide_to` on the
    /// drawer's `[settle]` rules (snapped under Reduce Motion), never past what the window has granted, and goes out as
    /// `base-shown`. Once it rests on `glide_to`, the glide ends (`glide_rested`).
    fn tick_glide(&self, now: Ms) {
        if !self.gliding.get() || self.glide_landing.get() {
            return;
        }
        let Some(granted) = self.s.borrow().as_ref().map(|st| st.shown.base) else { return };
        let to = self.glide_to.get();
        // No borrow of ours is held while the history is asked.
        let (rules, reduce) = (self.live_settle(), self.history.reduce_motion());
        let dt = self.glide_last.get().map_or_else(|| self.drawn_at.get().map_or(region::FRAME_MS, |t| (now - t).clamp(0.0, region::FRAME_MS)), |t| now - t);
        let (h, busy) = {
            let mut g = self.glide.borrow_mut();
            let target = to.min(granted);
            g.set_rules(rules);
            g.set_target(target);
            if reduce {
                g.snap(target);
            }
            let busy = g.tick(dt, granted);
            (g.h, busy)
        };
        self.glide_last.set(busy.then_some(now));
        if !busy && h == to {
            self.glide_rested();
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_base_shown(h as f32);
        if busy {
            ui.window().request_redraw();
        }
    }

    /// The glide is over (at rest on `glide_to`, or past `glide_cap`): the card follows its content again. A shrink
    /// that waited for it lets the window go: the card shows its new height already, and holds it in glide mode on the
    /// old grant until that resize lands (`glide_landing`), as the app draws a frame before a queued resize lands and
    /// the geometry goes out only with it.
    fn glide_rested(&self) {
        if !self.gliding.get() || self.glide_landing.get() {
            return;
        }
        self.glide_timer.stop();
        let (want, covered) = (self.glide_to.get(), self.history.is_covered());
        if !self.s.borrow().as_ref().is_some_and(|st| want < st.base) {
            self.stop_glide();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_base_shown(-1.0);
            }
            return;
        }
        self.glide.borrow_mut().snap(want);
        self.glide_last.set(None);
        self.glide_landing.set(true);
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            st.keep_base = true;
            self.set_base(st, want, covered);
        });
    }

    /// No glide any more (the next `publish` sends `base-shown` back to following).
    fn stop_glide(&self) {
        self.gliding.set(false);
        self.glide_landing.set(false);
        self.glide_last.set(None);
        self.glide_timer.stop();
    }

    /// A press on a grab surface: the host drags the window (false if it could not start one).
    pub fn begin_drag(&self) -> bool {
        self.ops().is_some_and(|ops| ops.begin_drag())
    }

    /// The window was moved (a drag): the rest and every claim move with it and the work area is the one it is on now.
    /// The moved frame is kept as it is, its content in place (a pushed card stays pushed: `push-room`); the claims are
    /// granted again for the new spot only if the moved frame leaves the work area (a resize only if the frame must
    /// change).
    pub fn moved(&self) {
        let Some(ops) = self.ops() else { return };
        ops.adopt_frame();
        let host = ops.frame();
        let Some((dy, rest)) = self.s.borrow().as_ref().map(|st| {
            let (dy, r) = (host.y - st.applied.y, st.sizer.rest());
            (dy, Rect { x: host.x, y: r.top + dy, w: st.w, h: r.h() })
        }) else {
            return;
        };
        let work = ops.work_area(rest);
        crate::dlog!("moved by {dy} to {rest:?}");
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            st.x = host.x;
            st.sizer.shift(dy);
            st.anchor += dy;
            if let Some(w) = work {
                st.work = Span { top: w.y, bottom: w.y + w.h };
            }
            st.applied = host;
            // A resize the host has not run yet was computed for the old spot: leaving `requested` stale makes the
            // claims below issue one for the new spot, which supersedes it.
            if !matches!(st.pending, Some((_, false))) {
                st.requested = host;
            }
            let f = st.sizer.frame();
            if f.top < st.work.top || f.bottom > st.work.bottom {
                self.reclaim(st);
            }
        });
    }

    /// Hides: the window leaves the screen at once (`WindowOps::conceal`), every claim is released (the content has
    /// already closed, so this is a shrink), and `done` runs once a frame has been drawn after it with nothing pending,
    /// or after `COLLAPSE_FALLBACK`. That frame holds what the hide clears in this turn (the editor), so the next show
    /// starts from it, never from the text the panel left with. A show before then calls `cancel_collapse`.
    pub fn collapse_then(&self, done: impl FnOnce() + 'static) {
        if !self.sizing() {
            done();
            return;
        }
        if let Some(ops) = self.ops() {
            ops.conceal();
        }
        self.popup_timer.stop();
        self.search_timer.stop();
        self.cancel_await();
        let glided = self.gliding.get().then(|| self.glide_to.get());
        self.stop_glide();
        let mut stale = Vec::new();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            st.keep_base = false;
            if let Some(want) = glided.filter(|&w| w < st.base) {
                self.set_base(st, want, false); // a shrink the glide held goes with the rest
            }
            stale = std::mem::take(&mut st.waiting);
            (st.drawer, st.search, st.popup, st.menu) = (None, None, None, None);
            st.sizer.release_all();
        });
        drop(stale);
        crate::dlog!("collapse: done once the rest frame is drawn");
        *self.collapse.borrow_mut() = Some(Box::new(done));
        let me = self.me.clone();
        self.collapse_timer.start(slint::TimerMode::SingleShot, COLLAPSE_FALLBACK, move || {
            if let Some(me) = me.upgrade() {
                crate::dlog!("collapse: no frame drawn, done anyway");
                me.finish_collapse();
            }
        });
        // At rest nothing else may ask for one.
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw();
        }
    }

    /// A show during the collapse: its `done` never runs.
    pub fn cancel_collapse(&self) {
        self.collapse_timer.stop();
        let done = self.collapse.borrow_mut().take();
        drop(done);
    }

    fn finish_collapse(&self) {
        self.collapse_timer.stop();
        let done = self.collapse.borrow_mut().take();
        if let Some(done) = done {
            done();
        }
    }

    /// The rest moved or changed height: every held claim is taken again around it (search keeps its side; a covered
    /// drawer kept its room, `set_base`).
    fn reclaim(&self, st: &mut State) {
        if st.drawer.is_some() && !st.drawer_kept {
            self.claim_drawer(st);
        }
        if let Some(c) = st.search {
            self.claim_search(st, c.want, c.side);
        }
        if let Some((up, down)) = st.popup {
            st.sizer.claim(Claim::Popup, st.around_rest(up, down));
        }
        if let Some((up, down)) = st.menu {
            st.sizer.claim(Claim::Menu, st.around_rest(up, down));
        }
    }

    /// The drawer became active (claim its room before it shows) or idle (release it; it has already closed).
    pub fn drawer_active(&self, active: bool) {
        crate::dlog!("drawer active {active}");
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            if active {
                if st.drawer.is_none() {
                    self.claim_drawer(st);
                }
            } else if st.drawer.take().is_some() {
                st.sizer.release(Claim::Drawer);
            }
        });
    }

    fn drawer_grant(&self, st: &State) -> Grant {
        let (above, below) = st.rooms();
        grant(self.ceiling, self.view_px.get().round() as i32, above, below, self.push_cap.get().round() as i32)
    }

    fn claim_drawer(&self, st: &mut State) {
        let g = self.drawer_grant(st);
        st.drawer = Some(g);
        st.drawer_kept = false;
        st.sizer.claim(Claim::Drawer, claim_span(st.sizer.rest(), g));
    }

    /// Claims `want` (the bar plus the results) on `side`; a flip under way keeps the old side's room.
    fn claim_search(&self, st: &mut State, want: i32, side: ResultsSide) {
        let leaving = st.search.and_then(|c| c.leaving);
        self.claim_search_leaving(st, want, side, leaving);
    }

    /// As `claim_search`, also holding `leaving` (the old side's grant) while a flip is under way.
    fn claim_search_leaving(&self, st: &mut State, want: i32, side: ResultsSide, leaving: Option<Grant>) {
        let (above, below) = st.rooms();
        let grant = results_grant(side, want, above, below, self.push_cap.get().round() as i32);
        st.search = Some(SearchClaim { grant, want, side, leaving });
        let rest = st.sizer.rest();
        let mut span = claim_span(rest, grant);
        if let Some(l) = leaving {
            span = span.union(claim_span(rest, Grant { cap: l.cap.min(above.max(0)), ..l }));
        }
        st.sizer.claim(Claim::Search, span);
    }

    /// The results' rule from the live config (a tune reload applies on the next ⌘F).
    fn live_results_ceiling(&self) -> ResultsCeiling {
        self.history.results_ceiling().unwrap_or(self.results_ceiling.get())
    }

    /// ⌘F: picks the results' side (R4, from their tallest; `flip-live` above unless what shows now already outgrows
    /// it) and claims what shows now (the bar, and any results), then `enter` opens search once the window has it.
    /// Reopened during the close fade, it keeps the side and the room the old results are fading in until they have
    /// faded (a flip under way is done: its old side has faded with them). Unattached, it opens at once.
    pub fn open_search(&self, enter: impl FnOnce() + 'static) {
        if !self.sizing() {
            enter();
            return;
        }
        let (want, want_max) = self.ui.upgrade().map_or((0, 0), |ui| (ui.get_search_want_h().ceil() as i32, ui.get_search_want_max().ceil() as i32));
        crate::dlog!("open search (want {want}, at most {want_max})");
        self.search_timer.stop();
        self.cancel_await();
        self.search_closing.set(false);
        self.release_bar();
        self.flip_fast.set(false);
        let mut stale = Vec::new();
        let mut fading = false;
        let ceiling = self.live_results_ceiling();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            let (above, below) = st.rooms();
            if let Some(c) = st.search.as_mut() {
                c.leaving = None;
            }
            match st.search {
                Some(c) if c.want > want => fading = true,
                Some(c) => self.claim_search(st, want, live_flip(c.side, want, above, below)),
                None => self.claim_search(st, want, live_flip(results_side(ceiling, want_max, above, below), want, above, below)),
            }
            stale = st.take_waiting(Claim::Search);
            st.waiting.push((Claim::Search, Box::new(enter)));
        });
        drop(stale);
        if fading {
            self.shrink_search_later(want);
        }
    }

    /// The results' wanted height changed (the bar plus the region's target height): growth claims now (the region
    /// waits for the window); a shrink lets the region settle closed first. Ignored once search has closed. Under
    /// `flip-live`, growth past the room above starts the flip (`begin_flip`); mid-flip the hidden new side just follows.
    pub fn on_search_want(&self, want: f64) {
        if !self.sizing() || self.search_closing.get() {
            return;
        }
        let want = want.ceil().max(0.0) as i32;
        let Some((held, flipping)) = self.s.borrow().as_ref().and_then(|st| st.search.map(|c| (c.want, c.leaving.is_some()))) else { return };
        crate::dlog!("search wants {want} (holds {held})");
        if flipping {
            // Nothing shows on the new side until the flip lands, so its room follows at once.
            self.update(|slot| {
                let Some(st) = slot.as_mut() else { return };
                if let Some(c) = st.search {
                    self.claim_search(st, want, c.side);
                }
            });
            return;
        }
        if want < held {
            self.shrink_search_later(want);
            return;
        }
        self.cancel_await();
        if want > held {
            self.update(|slot| {
                let Some(st) = slot.as_mut() else { return };
                let Some(c) = st.search else { return };
                let (above, below) = st.rooms();
                let side = live_flip(c.side, want, above, below);
                if side == ResultsSide::Below && c.side != side {
                    self.begin_flip(st, want, c.grant);
                } else {
                    self.claim_search(st, want, side);
                }
            });
        }
    }

    /// `flip-live` outgrew the room above: claim below while keeping the old side's room (a grow: the window first);
    /// once it has grown, `search-flip` fades the old side out (`flip_shown`).
    fn begin_flip(&self, st: &mut State, want: i32, old: Grant) {
        crate::dlog!("results flip below (want {want})");
        self.claim_search_leaving(st, want, ResultsSide::Below, Some(old));
        let me = self.me.clone();
        st.waiting.push((
            Claim::Search,
            Box::new(move || {
                if let Some(me) = me.upgrade() {
                    me.flip_shown();
                }
            }),
        ));
    }

    /// The old side is fading out (`search-flip` went out with the grown window): the bar's slot closes with the region
    /// (so the card's edges move on the settle, not by a bar's height at the switch); after the fade, the flip waits
    /// for both to settle closed there.
    fn flip_shown(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let full = ui.get_search_bar_full();
            self.bar.borrow_mut().snap(full as f64);
            self.bar_driven.set(true);
            ui.set_search_bar_open(full);
        }
        self.flip_fast.set(true);
        self.wake_results();
        let me = self.me.clone();
        self.search_timer.start(slint::TimerMode::SingleShot, self.release_after, move || {
            if let Some(me) = me.upgrade() {
                me.await_rest(Await::Flip);
            }
        });
    }

    /// The results claim shrinks to `want` once the region has settled down to rest (a later growth cancels it).
    fn shrink_search_later(&self, want: i32) {
        self.search_target.set(want);
        self.await_rest(Await::Shrink);
    }

    /// How long a shrink or release waits for the region at most: its settle's cap (from the live rules), plus slack.
    fn rest_cap(&self) -> Duration {
        Duration::from_millis(region::rest_cap_ms(&self.live_rules()).ceil() as u64) + REST_CAP_SLACK
    }

    /// The rules the region and the bar's slot settle on now: the live `[views] results_*`, sped up by `flip_speed`
    /// while a flip runs. The last ones read while the history is busy.
    fn live_rules(&self) -> SettleRules {
        if let (Some(normal), Some(flip)) = (self.history.results_rules(), self.history.flip_rules()) {
            self.rules.set((normal, flip));
        }
        let (normal, flip) = self.rules.get();
        if self.flip_fast.get() { flip } else { normal }
    }

    /// The new side has come to rest after a flip (no flip showing, nothing moving): the normal rules return.
    fn end_flip_speed(&self, ui: &PanelWindow) {
        if self.flip_fast.get() && !ui.get_search_flip() && !self.bar_driven.get() {
            self.flip_fast.set(false);
        }
    }

    /// `what` goes ahead once the results region rests on its target (checked now and on each frame), or after
    /// `rest_cap` whatever it is doing.
    fn await_rest(&self, what: Await) {
        self.search_await.set(what);
        let me = self.me.clone();
        self.rest_timer.start(slint::TimerMode::SingleShot, self.rest_cap(), move || {
            if let Some(me) = me.upgrade() {
                crate::dlog!("results never came to rest: {:?} anyway", me.search_await.get());
                me.settled(true);
            }
        });
        self.settled(false);
        self.wake_results();
    }

    fn cancel_await(&self) {
        self.search_await.set(Await::Nothing);
        self.rest_timer.stop();
    }

    /// The region (and a driven bar slot) is idle on the height Slint wants for it.
    fn results_at_rest(&self) -> bool {
        let Some(ui) = self.ui.upgrade() else { return true };
        let bar = self.bar_target(&ui).is_none_or(|to| {
            let b = self.bar.borrow();
            !b.settling() && b.h == to
        });
        bar && !self.results.borrow().settling() && ui.get_search_region_h() == ui.get_search_region_target()
    }

    /// Where a driven bar slot settles: closed while the old side fades, full once the results have switched sides.
    fn bar_target(&self, ui: &PanelWindow) -> Option<f64> {
        self.bar_driven.get().then(|| if ui.get_search_flip() { 0.0 } else { ui.get_search_bar_full() as f64 })
    }

    /// The bar takes its full slot again (Slint's own height).
    fn release_bar(&self) {
        if self.bar_driven.replace(false) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_search_bar_open(f32::MAX);
            }
        }
    }

    /// Runs what waits on the region if it is at rest (or `force`): the smaller claim, or search's release.
    fn settled(&self, force: bool) {
        let what = self.search_await.get();
        if what == Await::Nothing || !(force || self.results_at_rest()) {
            return;
        }
        self.cancel_await();
        match what {
            Await::Shrink => {
                let want = self.search_target.get();
                self.update(|slot| {
                    let Some(st) = slot.as_mut() else { return };
                    if let Some(c) = st.search.filter(|c| c.want > want) {
                        self.claim_search(st, want, c.side);
                    }
                });
            }
            Await::Release => self.release(Claim::Search),
            Await::Flip => self.update(|slot| {
                // The old side's room goes; with that resize the results switch sides and fade in.
                let Some(st) = slot.as_mut() else { return };
                if let Some(c) = st.search.filter(|c| c.leaving.is_some()) {
                    self.claim_search_leaving(st, c.want, c.side, None);
                }
            }),
            Await::Nothing => {}
        }
    }

    /// The region's target changed (Slint's `search-target-changed`): a frame steps it.
    pub fn wake_results(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.window().request_redraw();
        }
    }

    /// One frame of the results region (from the frame clock, before each render): it settles toward
    /// `search-region-target` on `[views] results_*` (snapped under Reduce Motion), never past `search-region-cap`, and
    /// goes out as `search-region-h`, so the card yields with it. Once it rests, a shrink or release waiting on it runs.
    fn tick_results(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (target, cap) = (ui.get_search_region_target() as f64, ui.get_search_region_cap() as f64);
        let bar_to = self.bar_target(&ui);
        let idle = bar_to.is_none() && {
            let r = self.results.borrow();
            !r.settling() && r.target() == target && r.h <= cap
        };
        if idle {
            self.results_last.set(None);
            self.end_flip_speed(&ui);
            self.settled(false);
            return;
        }
        // No borrow of ours is held while the history is asked.
        let now = self.history.now();
        let (rules, reduce) = (self.live_rules(), self.history.reduce_motion());
        // A wake has no previous frame to measure from: one nominal frame, so this frame already moves.
        let dt = self.results_last.get().map_or(region::FRAME_MS, |t| now - t);
        let step = |r: &mut Region, to: f64, cap: f64| {
            r.set_rules(rules);
            r.set_target(to);
            if reduce {
                r.snap(to);
            }
            let busy = r.tick(dt, cap);
            (r.h, busy)
        };
        let (h, mut busy) = step(&mut self.results.borrow_mut(), target, cap);
        if let Some(to) = bar_to {
            let (bh, bar_busy) = step(&mut self.bar.borrow_mut(), to, f64::MAX);
            busy |= bar_busy;
            if !bar_busy && !ui.get_search_flip() {
                self.release_bar(); // back at full height
            } else {
                ui.set_search_bar_open(bh as f32);
            }
        }
        self.results_last.set(busy.then_some(now));
        ui.set_search_region_h(h as f32);
        if busy {
            ui.window().request_redraw();
        } else {
            self.end_flip_speed(&ui);
            self.settled(false);
        }
    }

    /// Search closed (it is fading out): its room goes after the fade, once the region has settled closed. A search
    /// still waiting to open never opens.
    pub fn search_closed(&self) {
        if !self.sizing() {
            return;
        }
        self.search_closing.set(true);
        self.cancel_await();
        self.flip_fast.set(false);
        let (held, stale) = {
            let mut slot = self.s.borrow_mut();
            let Some(st) = slot.as_mut() else { return };
            (st.search.is_some(), st.take_waiting(Claim::Search))
        };
        drop(stale);
        if held {
            let me = self.me.clone();
            self.search_timer.start(slint::TimerMode::SingleShot, self.release_after, move || {
                if let Some(me) = me.upgrade() {
                    me.await_rest(Await::Release);
                }
            });
        } else {
            self.search_timer.stop();
        }
    }

    /// How far the open popup reaches past the rest card. `(0, 0)` (closed, or inside the card): its room goes after
    /// the fade. Anything else claims that room; `popup-granted` waits for it if the window must grow.
    pub fn popup_overhang(&self, top: f64, bottom: f64) {
        if !self.sizing() {
            return;
        }
        let (up, down) = (top.ceil().max(0.0) as i32, bottom.ceil().max(0.0) as i32);
        crate::dlog!("popup overhang {up} {down}");
        if up == 0 && down == 0 {
            if self.s.borrow().as_ref().is_some_and(|st| st.popup.is_some()) {
                let me = self.me.clone();
                self.popup_timer.start(slint::TimerMode::SingleShot, self.release_after, move || {
                    if let Some(me) = me.upgrade() {
                        me.release(Claim::Popup);
                    }
                });
            }
            return;
        }
        self.popup_timer.stop();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            st.popup = Some((up, down));
            st.sizer.claim(Claim::Popup, st.around_rest(up, down));
            let (f, r) = (st.frame_rect(), st.requested);
            if f.y < r.y || f.y + f.h > r.y + r.h {
                st.shown.popup = false; // it shows once the window has grown
            }
        });
    }

    /// The spelling menu wants `h` px: room above the card first, then below; `show` opens it once the window has it.
    pub fn grow_for_menu(&self, h: f64, show: impl FnOnce() + 'static) {
        if !self.sizing() {
            show();
            return;
        }
        let h = h.ceil().max(0.0) as i32;
        let mut stale = Vec::new();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            let (above, below) = st.rooms();
            let up = h.min(above.max(0));
            let down = (h - up).min(below.max(0));
            crate::dlog!("menu grows {up} up, {down} down");
            st.menu = Some((up, down));
            st.sizer.claim(Claim::Menu, st.around_rest(up, down));
            stale = st.take_waiting(Claim::Menu);
            st.waiting.push((Claim::Menu, Box::new(show)));
        });
        drop(stale);
    }

    /// The spelling menu closed: its room goes at once.
    pub fn menu_closed(&self) {
        self.release(Claim::Menu);
    }

    /// Drops a claim (its content has closed) and anything still waiting on it.
    fn release(&self, kind: Claim) {
        let mut stale = Vec::new();
        self.update(|slot| {
            let Some(st) = slot.as_mut() else { return };
            stale = st.take_waiting(kind);
            let held = match kind {
                Claim::Drawer => st.drawer.take().is_some(),
                Claim::Search => st.search.take().is_some(),
                Claim::Popup => st.popup.take().is_some(),
                Claim::Menu => st.menu.take().is_some(),
            };
            if held {
                st.sizer.release(kind);
            }
        });
        drop(stale);
    }

    /// Applies a change to the state, then the ordering rule: content is lowered at once; if the frame must change the
    /// resize is issued and the content is raised once it lands, else it is raised now.
    fn update(&self, change: impl FnOnce(&mut Option<State>)) {
        let Some(ops) = self.ops() else { return };
        enum Then {
            /// A resize is still pending: only the lowered content goes out.
            Wait,
            /// The window already fits: content and geometry go out now.
            Show,
            Resize(Rect, u64),
        }
        let (then, cap, ready) = {
            let mut slot = self.s.borrow_mut();
            change(&mut slot);
            let Some(st) = slot.as_mut() else { return };
            let target = st.target();
            let base = st.shown.base;
            st.shown = st.shown.min(target);
            if st.keep_base {
                st.shown.base = base; // until the shrink lands (`glide_rested`)
            }
            let frame = st.frame_rect();
            let mut ready = Vec::new();
            let then = if frame != st.requested {
                st.requested = frame;
                let gen = self.gen.get() + 1;
                self.gen.set(gen);
                st.pending = Some((gen, false));
                Then::Resize(frame, gen)
            } else if st.pending.is_none() {
                st.shown = target;
                st.keep_base = false;
                ready = std::mem::take(&mut st.waiting);
                Then::Show
            } else {
                Then::Wait // the pending resize raises the content when it lands
            };
            // A kept drawer keeps its view too: a smaller one would step its height down mid-close.
            let cap = st.drawer.filter(|_| st.drawer_kept).unwrap_or_else(|| self.drawer_grant(st)).cap;
            (then, cap as f64, ready)
        };
        self.history.set_view_cap(cap);
        match then {
            Then::Wait => self.publish(false),
            Then::Show => {
                self.publish(true);
                run(ready);
            }
            Then::Resize(frame, gen) => {
                self.publish(false);
                crate::dlog!("resize {frame:?} (gen {gen})");
                let me = self.me.clone();
                ops.resize(
                    frame,
                    Box::new(move || {
                        if let Some(me) = me.upgrade() {
                            me.size_reported(gen);
                        }
                    }),
                );
            }
        }
    }

    /// The host's `after` for resize `gen`: an older one is superseded by the latest.
    fn size_reported(&self, gen: u64) {
        {
            let mut slot = self.s.borrow_mut();
            let Some(st) = slot.as_mut() else { return };
            match st.pending {
                Some((g, _)) if g == gen => {
                    st.pending = Some((g, true));
                    st.applied = st.requested;
                }
                _ => return,
            }
        }
        self.land();
    }

    /// From the frame clock, before each render: runs a pending `after` whose size has landed (the fallback when Slint
    /// learned the size after the host's block), then steps the results region and the rest card's glide. A glide
    /// armed but not used by now is dropped.
    pub fn before_render(&self) {
        self.glide_armed.set(false);
        let issued = self.s.borrow().as_ref().is_some_and(|st| matches!(st.pending, Some((_, true))));
        if issued {
            self.land();
        }
        self.tick_results();
        let now = self.history.now();
        self.tick_glide(now);
        self.drawn_at.set(Some(now));
    }

    /// The window has the requested size: raise the content and re-anchor the geometry.
    fn land(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        let ready = {
            let mut slot = self.s.borrow_mut();
            let Some(st) = slot.as_mut() else { return };
            let r = st.requested;
            if (size.width - r.w as f32).abs() > 0.5 || (size.height - r.h as f32).abs() > 0.5 {
                crate::dlog!("after waits: window {}x{}, frame {}x{}", size.width, size.height, r.w, r.h);
                return;
            }
            st.pending = None;
            st.shown = st.target();
            st.keep_base = false;
            std::mem::take(&mut st.waiting)
        };
        self.publish(true);
        run(ready);
    }

    /// Pushes the shown content (and, with `geometry`, the window-local geometry) to the UI and the drawer gate. No
    /// borrow is held while the UI and the history are called.
    fn publish(&self, geometry: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (shown, geo) = {
            let slot = self.s.borrow();
            let Some(st) = slot.as_ref() else { return };
            let (above, below) = st.rooms();
            let geo = Geometry {
                rest_bottom: (st.sizer.rest().bottom - st.requested.y) as f64,
                rest_shift: (st.sizer.rest().bottom - st.anchor).max(0) as f64,
                room_above: above as f64,
                push_room: above.min(st.sizer.rest().top - st.requested.y).max(0) as f64,
                room_below: below as f64,
                search_below: st.search.is_some_and(|c| c.grant.below && c.leaving.is_none()),
                search_flip: st.search.is_some_and(|c| c.leaving.is_some()),
            };
            (st.shown, geometry.then_some(geo))
        };
        ui.set_base_granted(shown.base as f32);
        if geometry && self.glide_landing.get() {
            self.stop_glide(); // the shrink landed: content and geometry go out together
        }
        if self.gliding.get() {
            // A lowered grant applies to the glide at once; a raised one lets it go on.
            let h = {
                let mut g = self.glide.borrow_mut();
                g.cap(shown.base);
                g.h
            };
            ui.set_base_shown(h as f32);
            ui.window().request_redraw();
        } else {
            ui.set_base_shown(-1.0);
        }
        ui.set_push_limit(shown.push_limit as f32);
        ui.set_popup_granted(shown.popup);
        ui.set_search_room(shown.search_cap as f32);
        // A lowered room applies to the region at once.
        let cap = ui.get_search_region_cap();
        if ui.get_search_region_h() > cap {
            self.results.borrow_mut().cap(cap as f64);
            ui.set_search_region_h(cap);
        }
        if let Some(g) = geo {
            ui.set_rest_bottom(g.rest_bottom as f32);
            ui.set_rest_shift(g.rest_shift as f32);
            ui.set_room_above(g.room_above as f32);
            ui.set_push_room(g.push_room as f32);
            ui.set_room_below(g.room_below as f32);
            ui.set_search_below(g.search_below);
            ui.set_search_flip(g.search_flip);
        }
        self.history.set_drawer_gate(shown.gate);
    }

    /// From the rendering notifier: the shadow follows the card while the window is grown, and a hide waiting for the
    /// collapsed frame finishes once it has been drawn.
    pub fn after_render(&self) {
        let Some(ops) = self.ops() else { return };
        if self.s.borrow().as_ref().is_none_or(|st| st.pending.is_none()) && self.collapse.borrow().is_some() {
            self.finish_collapse();
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let grown = self.s.borrow().as_ref().is_some_and(|st| st.sizer.is_grown());
        let card = (ui.get_card_top(), ui.get_card_h());
        if self.last_card.replace(Some(card)) != Some(card) && grown {
            ops.invalidate_shadow();
        }
    }

    /// A click in the headroom: one dismiss step (R6).
    pub fn headroom_clicked(&self) {
        if self.ops().is_none() {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let popup = ui.get_tag_popup_open() || ui.get_overflow_open() || ui.get_confirm_open() || ui.get_line_open();
        let action = headroom_action(popup, ui.get_menu_open(), self.history.is_open(), ui.get_view() == 2, self.click_away.get());
        crate::dlog!("headroom click: {action:?}");
        match action {
            HeadroomAction::Hide => crate::app::dispatch(Input::ResignActive),
            HeadroomAction::ClosePopup => ui.invoke_popup_dismiss(),
            HeadroomAction::CloseMenu => ui.invoke_close_menu(),
            HeadroomAction::CloseDrawer => self.history.close(),
            HeadroomAction::Back => {
                ui.invoke_nav_key(3, false);
            }
            HeadroomAction::Nothing => {}
        }
    }
}

/// Runs content that waited for the window (no borrow is held).
fn run(ready: Waiting) {
    for (_, f) in ready {
        f();
    }
}

#[cfg(test)]
mod tests;

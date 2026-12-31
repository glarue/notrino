//! The card's metrics (the Slint app's `theme.slint`), and the window's growth. The window is the card, and larger only
//! while something claims room above it. Its bottom edge never moves; the top does. `Room` is the only caller of
//! `PanelOps::resize`.
//!
//! The card, the window and the blur change in one step, on the Mac in one frame of the screen. Windows shows a window's
//! rect and its picture separately: there the card is drawn smaller first and the window follows. `State::sizer` says
//! where the window should be, `State::window` where it is, `State::card_h` what the card may draw meanwhile. A step runs
//! through `defer_native` and looks at what is left to do when it runs: a change that came in between needs no undoing.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gpui::{AnyWindowHandle, App, AsyncApp};
use notrino_app::placement::{self, Rect};
use notrino_app::sizer::{Claim, Span, WindowSizer};

use super::ops::PanelOps;
use crate::dispatch::defer_native;
use crate::host::PANEL_BASE_H;

/// The card's padding: above, and at the sides and below.
pub const PAD_TOP: i32 = 26;
pub const PAD: i32 = 14;
pub const FOOTER_H: i32 = 33;
/// The editor is as tall as its text between these; past the second it scrolls.
pub const EDITOR_MIN: i32 = 167;
pub const EDITOR_MAX: i32 = 320;
/// What the card holds besides the editor.
pub const CHROME_H: i32 = PAD_TOP + PAD + FOOTER_H;

struct State {
    x: i32,
    w: i32,
    /// The window's top goes no higher than this.
    ceiling: i32,
    /// Where the window should be: the card at rest, and the claims.
    sizer: WindowSizer,
    /// The room each claim asked for, above the card.
    claims: Vec<(Claim, i32)>,
    /// Where the window is.
    window: Span,
    card_h: i32,
    /// The card's top in the window and its height, as the blur has them.
    blur: (i32, i32),
}

impl State {
    /// The window on `card` alone.
    fn new(card: Rect, ceiling: i32) -> State {
        let rest = Span { top: card.y, bottom: card.y + card.h };
        let sizer = WindowSizer::new(rest);
        let (window, card_h, blur) = (rest, card.h, (0, card.h));
        State { x: card.x, w: card.w, ceiling, sizer, claims: Vec::new(), window, card_h, blur }
    }

    /// The claims, taken again above where the card is now.
    fn reclaim(&mut self) {
        let rest = self.sizer.rest();
        for (c, px) in &self.claims {
            let top = (rest.top - px).clamp(self.ceiling.min(rest.top), rest.top);
            self.sizer.claim(*c, Span { top, bottom: rest.bottom });
        }
    }
}

pub struct Room {
    ops: Rc<dyn PanelOps>,
    changed: Rc<dyn Fn(&mut App)>,
    me: Weak<Room>,
    /// Whose next frame a shrink waits for, where it has to.
    draws_in: Cell<Option<AnyWindowHandle>>,
    s: RefCell<State>,
}

impl Room {
    /// Over `ops`. `changed`: what the card may draw is another, so the view draws again. It may be called inside the
    /// view's own update.
    pub fn new(ops: Rc<dyn PanelOps>, changed: Rc<dyn Fn(&mut App)>) -> Rc<Room> {
        let card = Rect { x: 0, y: 0, w: placement::COMPACT_W as i32, h: PANEL_BASE_H };
        Rc::new_cyclic(|me| Room {
            ops,
            changed,
            me: me.clone(),
            draws_in: Cell::new(None),
            s: RefCell::new(State::new(card, card.y)),
        })
    }

    /// The window the card is drawn in: a shrink may have to wait for its next frame. Without one it waits for nothing.
    pub fn draw_in(&self, window: AnyWindowHandle) {
        self.draws_in.set(Some(window));
    }

    /// A new show on `card`, in the display's work area `work`: the window is the card, and nothing claims room.
    pub fn shown(&self, card: Rect, work: Rect) {
        *self.s.borrow_mut() = State::new(card, work.y.min(card.y));
    }

    /// The window is gone: every claim with it, and the card is back at rest, with no room to grow into until the next
    /// show. What was still to do finds nothing to do.
    pub fn hidden(&self) {
        let mut s = self.s.borrow_mut();
        let card = Rect { x: s.x, y: s.window.bottom - PANEL_BASE_H, w: s.w, h: PANEL_BASE_H };
        *s = State::new(card, card.y);
    }

    /// The card's natural height is `rest_h` now. It gets no more than the room up to the work area's top.
    pub fn want(&self, rest_h: i32, cx: &mut App) {
        self.change(cx, |s| {
            let bottom = s.sizer.rest().bottom;
            s.sizer.set_rest(Span { top: (bottom - rest_h).max(s.ceiling), bottom });
        });
    }

    /// `c` wants `px` of room above the card (a popup), in place of what it had. It gets no more than `room_above`.
    pub fn claim_above(&self, c: Claim, px: i32, cx: &mut App) {
        self.change(cx, |s| {
            s.claims.retain(|(had, _)| *had != c);
            s.claims.push((c, px));
        });
    }

    /// `c` wants no room any more.
    pub fn release(&self, c: Claim, cx: &mut App) {
        self.change(cx, |s| {
            s.claims.retain(|(had, _)| *had != c);
            s.sizer.release(c);
        });
    }

    /// What the card may draw now, at the window's bottom.
    pub fn card_h(&self) -> i32 {
        self.s.borrow().card_h
    }

    /// The card's top inside the window.
    pub fn card_top(&self) -> i32 {
        let s = self.s.borrow();
        s.window.h() - s.card_h
    }

    /// The room on the screen above the card: what one claim may take, whatever others have.
    pub fn room_above(&self) -> i32 {
        let s = self.s.borrow();
        s.sizer.rest().top - s.ceiling
    }

    /// What claimed `px` above the card may be drawn: the window has that room, or all the room there is.
    pub fn has_room(&self, px: i32) -> bool {
        self.card_top() >= px.min(self.room_above())
    }

    /// What `c` claims now, if anything.
    #[cfg(test)]
    pub fn claim(&self, c: Claim) -> Option<i32> {
        self.s.borrow().claims.iter().find(|(had, _)| *had == c).map(|(_, px)| *px)
    }

    /// Changes where the window should be, and sees to it in one deferred step (`step`). One exception: a smaller window
    /// whose resize draws nothing waits for the frame that draws the card smaller, or the old picture would show without
    /// its top. Which way it goes depends on where the window is now; `sizer::Change` goes by where it last should have
    /// been, and the step to there may still be waiting.
    fn change(&self, cx: &mut App, f: impl FnOnce(&mut State)) {
        let content_first = {
            let mut s = self.s.borrow_mut();
            let asked = (s.sizer.frame(), s.sizer.rest());
            f(&mut s);
            s.reclaim();
            // The view asks after every frame. What is asked already is on its way.
            if (s.sizer.frame(), s.sizer.rest()) == asked {
                return;
            }
            let content_first = s.sizer.frame().top >= s.window.top && !self.ops.resize_draws();
            if content_first {
                // The window has the room already.
                s.card_h = s.sizer.rest().h();
            }
            content_first
        };
        let (me, app) = (self.me.clone(), cx.to_async());
        let step = move |drawn: bool| {
            if let Some(room) = me.upgrade() {
                room.step(drawn, &app);
            }
        };
        if !content_first {
            let drawn = self.ops.resize_draws();
            return defer_native(move || step(drawn));
        }
        (self.changed)(cx);
        let Some(window) = self.draws_in.get() else { return defer_native(move || step(true)) };
        // Deferred: this may be inside the window's own update, where it can't be asked. A frame's callbacks run before
        // it is drawn, and what they defer runs after. A window that has closed needs no resize.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| window.on_next_frame(move |_, _| defer_native(move || step(true))));
        });
    }

    /// The window goes where it should be, with the card and its blur, and then its shadow. Outside any GPUI update, and
    /// with nothing borrowed while the window is called: the system calls back into GPUI, which draws. The card has its
    /// new height by then, so what a resize draws is right. `drawn`: the window may get smaller, as the smaller card has
    /// been drawn, or a resize draws it.
    fn step(&self, drawn: bool, app: &AsyncApp) {
        let (frame, card, stays, tell) = {
            let mut s = self.s.borrow_mut();
            let (from, to, card_h) = (s.window, s.sizer.frame(), s.sizer.rest().h());
            let card = (to.h() - card_h, card_h);
            let tell = card_h != s.card_h || to.top < from.top;
            if (to.top > from.top && !drawn) || (to == from && card == s.blur && !tell) {
                return;
            }
            (s.window, s.card_h, s.blur) = (to, card_h, card);
            (Rect { x: s.x, y: to.top, w: s.w, h: to.h() }, card, to == from, tell)
        };
        let redraw = || app.update(|cx| (self.changed)(cx));
        // A window that keeps its frame draws the card only when told that it has changed.
        if stays && tell {
            redraw();
        }
        self.ops.together(&mut || {
            if !stays || self.ops.resize_draws() {
                self.ops.resize(frame);
            }
            self.ops.set_card_rect(f64::from(card.0), f64::from(card.1), f64::from(frame.w));
        });
        self.ops.update_shadow();
        if !stays && tell {
            redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::run_deferred;
    use crate::panel::ops::FakePanel;
    use crate::testrig::{self, next_frame};
    use gpui::{div, Context, IntoElement, Render, TestAppContext, VisualTestContext, Window};

    const CARD: Rect = Rect { x: 100, y: 500, w: 640, h: 240 };
    const WORK: Rect = Rect { x: 0, y: 25, w: 1440, h: 875 };
    /// The two kinds of host: one whose resize draws nothing (Windows), one whose resize draws at once (the Mac).
    const HOSTS: [bool; 2] = [false, true];

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// A room over a fake window, shown on a card.
    struct Rig<'a> {
        room: Rc<Room>,
        ops: Rc<FakePanel>,
        /// At each `changed`: how many calls the window had got, and what the card may draw.
        changed: Rc<RefCell<Vec<(usize, i32)>>>,
        /// At each resize: what the card may draw.
        at_resize: Rc<RefCell<Vec<i32>>>,
        cx: &'a mut VisualTestContext,
    }

    fn rig(cx: &mut TestAppContext, card: Rect, resize_draws: bool) -> Rig<'_> {
        let (_, cx) = testrig::open(cx, |_, _| Blank);
        let ops = FakePanel::new();
        ops.draws.set(resize_draws);
        let (changed, at_resize) = (Rc::<RefCell<Vec<_>>>::default(), Rc::<RefCell<Vec<_>>>::default());
        let me = Rc::new(RefCell::new(Weak::<Room>::new()));
        let (o, c, m) = (ops.clone(), changed.clone(), me.clone());
        let room = Room::new(
            ops.clone(),
            Rc::new(move |_| {
                let room = m.borrow().upgrade().expect("the room");
                c.borrow_mut().push((o.calls().len(), room.card_h()));
            }),
        );
        let (a, m) = (at_resize.clone(), me.clone());
        *ops.on_resize.borrow_mut() = Some(Box::new(move || {
            a.borrow_mut().push(m.borrow().upgrade().expect("the room").card_h());
        }));
        *me.borrow_mut() = Rc::downgrade(&room);
        room.draw_in(cx.update(|window, _| window.window_handle()));
        room.shown(card, WORK);
        Rig { room, ops, changed, at_resize, cx }
    }

    impl Rig<'_> {
        fn want(&mut self, rest_h: i32) {
            let room = self.room.clone();
            self.cx.update(|_, cx| room.want(rest_h, cx));
        }

        fn claim(&mut self, c: Claim, px: i32) {
            let room = self.room.clone();
            self.cx.update(|_, cx| room.claim_above(c, px, cx));
        }

        fn release(&mut self, c: Claim) {
            let room = self.room.clone();
            self.cx.update(|_, cx| room.release(c, cx));
        }

        /// The window's next frame, then the native calls waiting.
        fn frame(&mut self) {
            next_frame(self.cx);
            run_deferred();
        }

        /// The window's calls since the last look.
        fn calls(&self) -> Vec<String> {
            self.ops.calls.take()
        }

        fn window(&self) -> Rect {
            self.ops.at.get()
        }
    }

    #[test]
    fn the_card_at_rest_is_the_slint_apps() {
        assert_eq!(CHROME_H + EDITOR_MIN, PANEL_BASE_H);
        assert_eq!(f64::from(PANEL_BASE_H), placement::COMPACT_H, "as placement has it");
        assert_eq!(f64::from(crate::panel::PANEL_W), placement::COMPACT_W);
    }

    /// The card has its new height by the time of the resize: where that draws, it draws no strip without a card.
    #[gpui::test]
    fn a_grow_resizes_the_window_reframes_the_blur_and_only_then_lets_the_card_grow(cx: &mut TestAppContext) {
        for draws in HOSTS {
            let mut r = rig(cx, CARD, draws);
            r.want(393);
            assert_eq!(r.room.card_h(), 240);
            assert_eq!(r.calls(), [""; 0], "not inside the update");
            run_deferred();
            assert_eq!(*r.at_resize.borrow(), [393]);
            assert_eq!(*r.changed.borrow(), [(2, 393)], "once, after both");
            assert_eq!(*r.ops.shadows.borrow(), [2], "the shadow last");
            assert_eq!(r.ops.apart.get(), 0, "the window and the blur in one frame");
            assert_eq!(r.calls(), ["resize 100,347,640,393", "set_card_rect 0,393,640"]);
            assert_eq!((r.room.card_h(), r.room.card_top()), (393, 0));
            r.want(393);
            r.frame();
            assert_eq!(r.calls(), [""; 0], "what it is already asks for nothing");
            assert_eq!((r.changed.borrow().len(), r.ops.shadows.borrow().len()), (1, 1));
        }
    }

    /// Windows: the small card is drawn first. The other way round, the old picture would show without its top for a
    /// frame.
    #[gpui::test]
    fn a_shrink_redraws_first_and_resizes_after_that_frame_where_a_resize_draws_nothing(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD, false);
        r.want(393);
        run_deferred();
        r.calls();
        r.changed.take();
        r.want(240);
        assert_eq!(r.room.card_h(), 240);
        assert_eq!(*r.changed.borrow(), [(0, 240)], "before any call");
        assert_eq!(r.room.card_top(), 153, "at the bottom of the window as it still is");
        r.want(240);
        assert_eq!(r.changed.borrow().len(), 1, "the view asks after every frame: a redraw each time would never end");
        run_deferred();
        assert_eq!(r.calls(), [""; 0], "not before the frame");
        r.frame();
        assert_eq!(r.calls(), ["resize 100,500,640,240", "set_card_rect 0,240,640"]);
        assert_eq!((r.room.card_h(), r.room.card_top()), (240, 0));
        assert_eq!(r.changed.borrow().len(), 1);
    }

    /// The Mac: the card, the window and the blur go together, and nothing asks for a frame in between.
    #[gpui::test]
    fn a_shrink_is_one_step_where_a_resize_draws_at_once(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD, true);
        r.want(393);
        run_deferred();
        r.calls();
        r.changed.take();
        r.want(240);
        assert_eq!((r.room.card_h(), r.room.card_top()), (393, 0), "as it is until the step");
        assert!(r.changed.borrow().is_empty(), "nothing is drawn before it");
        assert_eq!(r.calls(), [""; 0], "not inside the update");
        run_deferred();
        assert_eq!(*r.at_resize.borrow(), [393, 240]);
        assert_eq!(r.calls(), ["resize 100,500,640,240", "set_card_rect 0,240,640"]);
        assert_eq!(r.ops.apart.get(), 0);
        assert_eq!((r.room.card_h(), r.room.card_top()), (240, 0));
    }

    /// A change that comes while an earlier one still waits: only what is left to do is done, and the card is never
    /// larger than the window.
    #[gpui::test]
    fn a_change_in_between_leaves_one_resize_to_where_the_card_is(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD, false);
        // Grown twice and back before the window was asked for anything.
        r.want(300);
        r.want(393);
        r.want(240);
        r.frame();
        assert_eq!(r.calls(), [""; 0]);
        assert_eq!(r.room.card_h(), 240);
        // Two rows in one turn: one resize.
        r.want(300);
        r.want(393);
        run_deferred();
        assert_eq!(r.calls(), ["resize 100,347,640,393", "set_card_rect 0,393,640"]);
        // Smaller, then larger again before that frame: the window has the room already.
        r.want(240);
        r.want(300);
        assert_eq!(r.room.card_h(), 300);
        run_deferred();
        assert_eq!(r.calls(), [""; 0], "a grow within the window's room resizes nothing before the frame");
        r.frame();
        assert_eq!(r.calls(), ["resize 100,440,640,300", "set_card_rect 0,300,640"]);
        // Larger and then smaller: the smaller one still waits for its frame.
        r.want(393);
        r.want(240);
        assert_eq!(r.room.card_h(), 240);
        run_deferred();
        assert_eq!(r.calls(), [""; 0]);
        assert_eq!(r.room.card_h(), 240);
        r.frame();
        assert_eq!(r.calls(), ["resize 100,500,640,240", "set_card_rect 0,240,640"]);
    }

    #[gpui::test]
    fn with_no_room_above_the_card_stops_at_the_work_areas_top(cx: &mut TestAppContext) {
        for draws in HOSTS {
            let mut r = rig(cx, Rect { y: 100, ..CARD }, draws);
            assert_eq!(r.room.room_above(), 75);
            r.want(393);
            run_deferred();
            assert_eq!(r.calls(), ["resize 100,25,640,315", "set_card_rect 0,315,640"]);
            assert_eq!((r.room.card_h(), r.room.room_above()), (315, 0));
            // A claim gets nothing there, and the card may still shrink.
            r.claim(Claim::Popup, 120);
            run_deferred();
            assert_eq!(r.calls(), [""; 0]);
            r.release(Claim::Popup);
            r.want(240);
            r.frame();
            assert_eq!(r.calls(), ["resize 100,100,640,240", "set_card_rect 0,240,640"]);
        }
    }

    #[gpui::test]
    fn a_claim_above_grows_the_window_and_leaves_the_card_where_it_is(cx: &mut TestAppContext) {
        for draws in HOSTS {
            let mut r = rig(cx, CARD, draws);
            r.claim(Claim::Popup, 120);
            assert_eq!(r.calls(), [""; 0]);
            run_deferred();
            assert_eq!(r.window().y + r.window().h, 740);
            assert_eq!(*r.changed.borrow(), [(2, 240)], "the room is there: what claimed it may draw");
            assert_eq!(*r.ops.shadows.borrow(), [2]);
            assert_eq!(r.calls(), ["resize 100,380,640,360", "set_card_rect 120,240,640"]);
            assert_eq!((r.room.card_top(), r.room.card_h()), (120, 240));
            assert_eq!(r.room.room_above(), 475, "from the card, whatever is claimed of it");
            // The card grows under it: the claim keeps its room above.
            r.want(393);
            run_deferred();
            assert_eq!(r.window().y + r.window().h, 740);
            assert_eq!(r.calls(), ["resize 100,227,640,513", "set_card_rect 120,393,640"]);
            r.want(240);
            r.frame();
            assert_eq!(r.window().y + r.window().h, 740);
            assert_eq!(r.calls(), ["resize 100,380,640,360", "set_card_rect 120,240,640"]);
            r.release(Claim::Popup);
            assert_eq!(r.calls(), [""; 0], "not inside the update");
            r.frame();
            assert_eq!(r.window(), CARD);
            assert_eq!(r.calls(), ["resize 100,500,640,240", "set_card_rect 0,240,640"]);
            assert_eq!(r.room.card_top(), 0);
            assert_eq!(r.ops.shadows.borrow().len(), 4, "at the end of every step");
            assert_eq!(r.ops.apart.get(), 0);
        }
    }

    /// A claim cut at the work area's top gives way to the card: the card takes the window's room, whose frame stays.
    #[gpui::test]
    fn the_blur_follows_the_card_in_a_window_that_keeps_its_frame(cx: &mut TestAppContext) {
        for draws in HOSTS {
            let mut r = rig(cx, Rect { y: 30, ..CARD }, draws);
            r.claim(Claim::Popup, 40);
            run_deferred();
            assert_eq!(r.calls(), ["resize 100,25,640,245", "set_card_rect 5,240,640"]);
            r.changed.take();
            r.want(300);
            r.frame();
            assert_eq!((r.room.card_top(), r.room.card_h()), (0, 245));
            assert_eq!(r.changed.borrow().len(), 1);
            // Where a resize draws, one to the same frame has the card drawn with its blur.
            let same: &[&str] = if draws { &["resize 100,25,640,245"] } else { &[] };
            assert_eq!(r.calls(), [same, &["set_card_rect 0,245,640"]].concat());
            assert_eq!(r.ops.shadows.borrow().len(), 2);
            r.want(240);
            r.frame();
            assert_eq!(r.calls(), [same, &["set_card_rect 5,240,640"]].concat());
            assert_eq!(r.ops.apart.get(), 0);
        }
    }

    #[gpui::test]
    fn a_hide_drops_every_claim_and_the_next_show_starts_at_rest(cx: &mut TestAppContext) {
        for draws in HOSTS {
            let mut r = rig(cx, CARD, draws);
            r.want(393);
            r.claim(Claim::Popup, 50);
            run_deferred();
            r.calls();
            // A grow and a shrink are still to come as the panel goes.
            r.want(300);
            r.claim(Claim::Popup, 400);
            r.room.hidden();
            r.changed.take();
            assert_eq!((r.room.card_h(), r.room.card_top()), (240, 0));
            r.frame();
            assert_eq!(r.calls(), [""; 0], "nothing resizes a hidden window");
            r.want(393);
            r.claim(Claim::Popup, 50);
            r.frame();
            assert_eq!(r.calls(), [""; 0], "nor asks for it");
            assert!(r.changed.borrow().is_empty());

            // The next show, elsewhere, with a grow of the last one's still queued.
            r.room.shown(CARD, WORK);
            r.want(393);
            r.room.hidden();
            let there = Rect { x: 300, y: 400, ..CARD };
            r.room.shown(there, WORK);
            r.frame();
            assert_eq!(r.calls(), [""; 0]);
            assert_eq!((r.room.card_h(), r.room.card_top(), r.room.room_above()), (240, 0, 375));
            r.want(260);
            run_deferred();
            assert_eq!(r.calls(), ["resize 300,380,640,260", "set_card_rect 0,260,640"], "no claim is left");
        }
    }

    /// Changes, frames and turns in any order: the bottom edge never moves, the card never passes its window, and once
    /// all is done the window, the card and the blur are where the last changes put them.
    #[gpui::test]
    fn whatever_comes_in_whatever_order_it_ends_where_it_was_asked_to(cx: &mut TestAppContext) {
        // A small generator, the same numbers every run.
        let mut seed = 7_u32;
        let mut pick = move |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) % n
        };
        for draws in HOSTS {
            for y in [500, 60] {
                let mut r = rig(cx, Rect { y, ..CARD }, draws);
                r.ops.at.set(Rect { y, ..CARD });
                let (bottom, mut blur) = (y + 240, "0,240,640".to_string());
                for round in 0..200 {
                    let (mut rest_h, mut claim) = (240, 0);
                    for _ in 0..1 + pick(6) {
                        match pick(6) {
                            0 | 1 => rest_h = 240 + 21 * pick(8) as i32,
                            2 => claim = 30 * pick(5) as i32,
                            3 => claim = 0,
                            4 => run_deferred(),
                            _ => next_frame(r.cx),
                        }
                        r.want(rest_h);
                        r.claim(Claim::Popup, claim);
                        assert!(r.room.card_top() >= 0, "round {round}");
                    }
                    for _ in 0..2 {
                        r.frame();
                    }
                    let card_h = rest_h.min(bottom - 25);
                    let window_h = (card_h + claim).min(bottom - 25);
                    assert_eq!((r.room.card_h(), r.room.card_top()), (card_h, window_h - card_h), "round {round}");
                    let calls = r.calls();
                    for c in calls.iter().filter_map(|c| c.strip_prefix("resize ")) {
                        let at: Vec<i32> = c.split(',').map(|n| n.parse().expect("a number")).collect();
                        assert_eq!((at[0], at[1] + at[3], at[2]), (100, bottom, 640), "round {round}");
                    }
                    if let Some(at) = calls.iter().rev().find_map(|c| c.strip_prefix("set_card_rect ")) {
                        blur = at.to_string();
                    }
                    assert_eq!(blur, format!("{},{card_h},640", window_h - card_h), "round {round}");
                    assert_eq!(r.window(), Rect { x: 100, y: bottom - window_h, w: 640, h: window_h }, "round {round}");
                }
            }
        }
    }
}

//! The card's metrics (the Slint app's `theme.slint`), and the window's growth. The window is the card, and larger only
//! while something claims room above it. Its bottom edge never moves; the top does. `Room` is the only caller of
//! `PanelOps::resize`.
//!
//! The window goes first when it grows and last when it shrinks, so no frame draws a card larger than its window.
//! `State::sizer` says where the window should be, `State::window` where it is, `State::card_h` what the card may draw
//! meanwhile. The window's calls run through `defer_native`, and each looks at what is left to do when it runs: a
//! change that came in between needs no undoing.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gpui::{AnyWindowHandle, App};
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
}

impl State {
    /// The window on `card` alone.
    fn new(card: Rect, ceiling: i32) -> State {
        let rest = Span { top: card.y, bottom: card.y + card.h };
        let sizer = WindowSizer::new(rest);
        State { x: card.x, w: card.w, ceiling, sizer, claims: Vec::new(), window: rest, card_h: card.h }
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
    /// Whose next frame a shrink waits for.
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

    /// The window the card is drawn in: a shrink waits for its next frame. Without one it waits for nothing.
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

    /// Changes where the window should be, and sees to it: a larger one at once, a smaller one after the frame that draws
    /// the card smaller. Which it is goes by where the window is now; `sizer::Change` goes by where it last should have
    /// been, and the step to there may still be waiting.
    fn change(&self, cx: &mut App, f: impl FnOnce(&mut State)) {
        let grows = {
            let mut s = self.s.borrow_mut();
            let asked = (s.sizer.frame(), s.sizer.rest());
            f(&mut s);
            s.reclaim();
            // The view asks after every frame. What is asked already is on its way.
            if (s.sizer.frame(), s.sizer.rest()) == asked {
                return;
            }
            let (grows, rest_h) = (s.sizer.frame().top < s.window.top, s.sizer.rest().h());
            // Without growing, the window has the room already.
            s.card_h = if grows { s.card_h.min(rest_h) } else { rest_h };
            grows
        };
        let me = self.me.clone();
        if grows {
            let app = cx.to_async();
            defer_native(move || {
                let Some(room) = me.upgrade() else { return };
                if room.resize(true) {
                    room.fill();
                    app.update(|cx| (room.changed)(cx));
                }
            });
            return;
        }
        (self.changed)(cx);
        let shrink = move || {
            if let Some(room) = me.upgrade() {
                room.resize(false);
            }
        };
        let Some(window) = self.draws_in.get() else { return defer_native(shrink) };
        // Deferred: this may be inside the window's own update, where it can't be asked. A frame's callbacks run before
        // it is drawn, and what they defer runs after. A window that has closed needs no resize.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| window.on_next_frame(move |_, _| defer_native(shrink)));
        });
    }

    /// The window goes where it should be, and the blur with the card. Outside any GPUI update, and with nothing
    /// borrowed: the system calls back into GPUI, which draws. False, and nothing done, when the way there isn't in this
    /// direction any more.
    fn resize(&self, grow: bool) -> bool {
        let (frame, card_top, card_h) = {
            let mut s = self.s.borrow_mut();
            let (from, to) = (s.window, s.sizer.frame());
            let due = if grow { to.top < from.top } else { to.top > from.top };
            if !due {
                return false;
            }
            s.window = to;
            let card_h = s.sizer.rest().h();
            (Rect { x: s.x, y: to.top, w: s.w, h: to.h() }, to.h() - card_h, card_h)
        };
        self.ops.resize(frame);
        self.ops.set_card_rect(f64::from(card_top), f64::from(card_h), f64::from(frame.w));
        true
    }

    /// The card may draw all it wants, now that the window has the room.
    fn fill(&self) {
        let mut s = self.s.borrow_mut();
        s.card_h = s.sizer.rest().h().min(s.window.h());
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

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// A room over a fake window, shown on a card. `changed` notes how many calls the window had got by then, and what
    /// the card may draw.
    struct Rig<'a> {
        room: Rc<Room>,
        ops: Rc<FakePanel>,
        changed: Rc<RefCell<Vec<(usize, i32)>>>,
        cx: &'a mut VisualTestContext,
    }

    fn rig(cx: &mut TestAppContext, card: Rect) -> Rig<'_> {
        let (_, cx) = testrig::open(cx, |_, _| Blank);
        let ops = FakePanel::new();
        let changed = Rc::new(RefCell::new(Vec::new()));
        let me = Rc::new(RefCell::new(Weak::<Room>::new()));
        let (o, c, m) = (ops.clone(), changed.clone(), me.clone());
        let room = Room::new(
            ops.clone(),
            Rc::new(move |_| {
                let room = m.borrow().upgrade().expect("the room");
                c.borrow_mut().push((o.calls().len(), room.card_h()));
            }),
        );
        *me.borrow_mut() = Rc::downgrade(&room);
        room.draw_in(cx.update(|window, _| window.window_handle()));
        room.shown(card, WORK);
        Rig { room, ops, changed, cx }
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

    #[gpui::test]
    fn a_grow_resizes_the_window_reframes_the_blur_and_only_then_lets_the_card_grow(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD);
        r.want(393);
        assert_eq!(r.room.card_h(), 240);
        assert_eq!(r.calls(), [""; 0], "not inside the update");
        run_deferred();
        assert_eq!(*r.changed.borrow(), [(2, 393)], "once, after both");
        assert_eq!(r.calls(), ["resize 100,347,640,393", "set_card_rect 0,393,640"]);
        assert_eq!((r.room.card_h(), r.room.card_top()), (393, 0));
        r.want(393);
        r.frame();
        assert_eq!(r.calls(), [""; 0], "what it is already asks for nothing");
        assert_eq!(r.changed.borrow().len(), 1);
    }

    #[gpui::test]
    fn a_shrink_redraws_first_and_resizes_after_that_frame(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD);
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

    /// A change that comes while an earlier one still waits: only what is left to do is done, and the card is never
    /// larger than the window.
    #[gpui::test]
    fn a_change_in_between_leaves_one_resize_to_where_the_card_is(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD);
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
        let mut r = rig(cx, Rect { y: 100, ..CARD });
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

    #[gpui::test]
    fn a_claim_above_grows_the_window_and_leaves_the_card_where_it_is(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD);
        r.claim(Claim::Popup, 120);
        assert_eq!(r.calls(), [""; 0]);
        run_deferred();
        assert_eq!(r.window().y + r.window().h, 740);
        assert_eq!(*r.changed.borrow(), [(2, 240)], "the room is there: what claimed it may draw");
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
        assert_eq!(r.calls(), [""; 0], "after a frame without what claimed it");
        r.frame();
        assert_eq!(r.window(), CARD);
        assert_eq!(r.calls(), ["resize 100,500,640,240", "set_card_rect 0,240,640"]);
        assert_eq!(r.room.card_top(), 0);
    }

    #[gpui::test]
    fn a_hide_drops_every_claim_and_the_next_show_starts_at_rest(cx: &mut TestAppContext) {
        let mut r = rig(cx, CARD);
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

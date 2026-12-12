//! The window geometry, pure: the rest card span, the claims (drawer, search, popup, menu) that add headroom, the frame
//! they add up to, and the ceiling rules (`push`, `shorten`, `flip`; the results add `flip-live`). Screen placement
//! units, y down. No UI imports.

/// What happens when a list wants more room above the card than the screen has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceiling {
    /// The card moves down.
    Push,
    /// The list is capped at the room there is.
    Shorten,
    /// The list opens below the card.
    Flip,
}

pub const CEILINGS: [&str; 3] = ["push", "shorten", "flip"];

/// Unknown names give `Push`.
pub fn ceiling(name: &str) -> Ceiling {
    match name {
        "shorten" => Ceiling::Shorten,
        "flip" => Ceiling::Flip,
        _ => Ceiling::Push,
    }
}

/// A vertical extent: `top <= bottom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub top: i32,
    pub bottom: i32,
}

impl Span {
    pub fn h(self) -> i32 {
        self.bottom - self.top
    }
    pub fn union(self, o: Span) -> Span {
        Span { top: self.top.min(o.top), bottom: self.bottom.max(o.bottom) }
    }
    pub fn shifted(self, dy: i32) -> Span {
        Span { top: self.top + dy, bottom: self.bottom + dy }
    }
}

/// How far the card is pushed down: the overflow past the room above, within `[0, limit]` (the hard clamp; `push_knee`
/// rounds it where the drawer crosses the ceiling).
pub fn push(extra: f64, room_above: f64, limit: f64) -> f64 {
    (extra - room_above).clamp(0.0, limit.max(0.0))
}

/// `push`, eased through a knee `knee` px wide where the drawer's own travel crosses the ceiling: the card starts down a
/// little before the edge reaches the room above and catches up with the overflow a little after. A knee of 0, below 0
/// or NaN is `push` (`push_knee_px`). `extra` is everything above the rest card, `drawer_h` its drawer part, `view_h`
/// the drawer's full height. The Rust twin of the Slint binding that moves the card per frame (`app.slint`'s `push`);
/// keep the two identical.
pub fn push_knee(extra: f64, drawer_h: f64, view_h: f64, room_above: f64, limit: f64, knee: f64) -> f64 {
    let e = extra - room_above;
    // Overflow with the drawer shut and fully open: the knee exists only where the drawer's own travel crosses the
    // ceiling, and never reaches either end of it, so both resting positions are the hard clamp's.
    let (shut, open) = (e - drawer_h, e - drawer_h + view_h);
    let k = if knee > 0.0 && shut < 0.0 && open > 0.0 { knee.min(-2.0 * shut).min(2.0 * open).min(2.0 * limit) } else { 0.0 };
    if k <= 0.0 || e >= k / 2.0 {
        return push(extra, room_above, limit);
    }
    if e <= -k / 2.0 {
        return 0.0;
    }
    ((e + k / 2.0).powi(2) / (2.0 * k)).min(limit.max(0.0))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The list's height.
    pub cap: i32,
    /// The most the card may be pushed down (0 unless `Push` took room below).
    pub push_limit: i32,
    /// The list sits below the card.
    pub below: bool,
}

/// Room for a list of height `want` next to a card with `room_above` / `room_below` free pixels.
pub fn grant(c: Ceiling, want: i32, room_above: i32, room_below: i32, push_cap: i32) -> Grant {
    let (want, above, below) = (want.max(0), room_above.max(0), room_below.max(0));
    match c {
        Ceiling::Push => {
            let push_limit = push_cap.max(0).min(below).min((want - above).max(0));
            Grant { cap: want.min(above + push_limit), push_limit, below: false }
        }
        Ceiling::Shorten => Grant { cap: want.min(above), push_limit: 0, below: false },
        Ceiling::Flip => {
            if above >= want || below <= above {
                Grant { cap: want.min(above), push_limit: 0, below: false }
            } else {
                Grant { cap: want.min(below), push_limit: 0, below: true }
            }
        }
    }
}

/// The search results' rule near the menu bar (`[views] results_ceiling`): the A/B set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultsCeiling {
    /// Always above; what overflows the room above pushes the card down.
    Push,
    /// Always above, capped at the room above; the card never moves.
    Shorten,
    /// The side is picked once when search opens, from the results at their tallest (R4).
    Flip,
    /// Opens above; the first time the results outgrow the room above, they flip below for the rest of the search.
    FlipLive,
}

pub const RESULTS_CEILINGS: [&str; 4] = ["push", "shorten", "flip", "flip-live"];

/// Unknown names give `Push` (as `ceiling`).
pub fn results_ceiling(name: &str) -> ResultsCeiling {
    match name {
        "shorten" => ResultsCeiling::Shorten,
        "flip" => ResultsCeiling::Flip,
        "flip-live" => ResultsCeiling::FlipLive,
        _ => ResultsCeiling::Push,
    }
}

/// Where the search results sit, chosen when search opens (R4), and what the above side does at the ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultsSide {
    /// Above the card; what overflows the room above pushes the card down.
    AbovePush,
    /// Above the card, capped at the room above.
    AboveShorten,
    /// Above the card while they fit (`flip-live`); `live_flip` moves them below once they do not.
    AboveLive,
    /// Below the card, capped at the room below.
    Below,
}

/// The side for results that may grow to `want_max`: `flip` takes above if it all fits there, else the larger side
/// (above shortened when that is above); `push` and `shorten` stay above; `flip-live` starts above.
pub fn results_side(c: ResultsCeiling, want_max: i32, room_above: i32, room_below: i32) -> ResultsSide {
    match c {
        ResultsCeiling::Push => ResultsSide::AbovePush,
        ResultsCeiling::Shorten => ResultsSide::AboveShorten,
        ResultsCeiling::Flip if room_above >= want_max => ResultsSide::AbovePush,
        ResultsCeiling::Flip if room_below > room_above => ResultsSide::Below,
        ResultsCeiling::Flip => ResultsSide::AboveShorten,
        ResultsCeiling::FlipLive => ResultsSide::AboveLive,
    }
}

/// `flip-live`: results of height `want` that outgrow the room above leave `AboveLive` for good: below if there is
/// more room there, else above, shortened. Every other side is kept (one way, no flapping).
pub fn live_flip(side: ResultsSide, want: i32, room_above: i32, room_below: i32) -> ResultsSide {
    match side {
        ResultsSide::AboveLive if want > room_above && room_below > room_above => ResultsSide::Below,
        ResultsSide::AboveLive if want > room_above => ResultsSide::AboveShorten,
        s => s,
    }
}

/// Room for results of height `want` on their side.
pub fn results_grant(side: ResultsSide, want: i32, room_above: i32, room_below: i32, push_cap: i32) -> Grant {
    match side {
        ResultsSide::AbovePush => grant(Ceiling::Push, want, room_above, room_below, push_cap),
        ResultsSide::AboveShorten | ResultsSide::AboveLive => grant(Ceiling::Shorten, want, room_above, room_below, push_cap),
        ResultsSide::Below => Grant { cap: want.max(0).min(room_below.max(0)), push_limit: 0, below: true },
    }
}

/// The window span for a rest card plus a granted list.
pub fn claim_span(rest: Span, g: Grant) -> Span {
    if g.below {
        Span { top: rest.top, bottom: rest.bottom + g.cap }
    } else {
        Span { top: rest.top - g.cap + g.push_limit, bottom: rest.bottom + g.push_limit }
    }
}

/// The rest card of height `base_h` keeping its bottom anchor; shifted down just enough to stay inside `work`.
pub fn rest_in_work(anchor_bottom: i32, base_h: i32, work: Span) -> Span {
    let top = (anchor_bottom - base_h).max(work.top);
    Span { top, bottom: top + base_h }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    Drawer,
    Search,
    Popup,
    Menu,
}

/// The ordering contract: `Grow` means resize, then content; `Shrink` means content, then resize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The new frame reaches past the old one on either side.
    Grow(Span),
    /// The new frame lies inside the old one.
    Shrink(Span),
}

/// The window frame: always the rest span united with every claim.
pub struct WindowSizer {
    rest: Span,
    claims: [Option<Span>; 4],
    frame: Span,
}

impl WindowSizer {
    pub fn new(rest: Span) -> Self {
        WindowSizer { rest, claims: [None; 4], frame: rest }
    }
    pub fn rest(&self) -> Span {
        self.rest
    }
    pub fn frame(&self) -> Span {
        self.frame
    }
    pub fn is_grown(&self) -> bool {
        self.frame != self.rest
    }

    pub fn set_rest(&mut self, rest: Span) -> Option<Change> {
        self.rest = rest;
        self.recompute()
    }
    pub fn claim(&mut self, c: Claim, s: Span) -> Option<Change> {
        self.claims[c as usize] = Some(s);
        self.recompute()
    }
    pub fn release(&mut self, c: Claim) -> Option<Change> {
        self.claims[c as usize] = None;
        self.recompute()
    }
    pub fn release_all(&mut self) -> Option<Change> {
        self.claims = [None; 4];
        self.recompute()
    }
    /// Moves the rest and every claim (a window drag).
    pub fn shift(&mut self, dy: i32) {
        self.rest = self.rest.shifted(dy);
        for c in self.claims.iter_mut().flatten() {
            *c = c.shifted(dy);
        }
        self.frame = self.frame.shifted(dy);
    }

    fn recompute(&mut self) -> Option<Change> {
        let new = self.claims.iter().flatten().fold(self.rest, |f, c| f.union(*c));
        let old = std::mem::replace(&mut self.frame, new);
        if new == old {
            None
        } else if new.top >= old.top && new.bottom <= old.bottom {
            Some(Change::Shrink(new))
        } else {
            Some(Change::Grow(new))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const WORK: Span = Span { top: 25, bottom: 1080 };

    #[test]
    fn push_is_overflow_past_room_capped() {
        assert_eq!(push(300., 200., 420.), 100.);
        assert_eq!(push(150., 200., 420.), 0.);
        assert_eq!(push(500., 0., 120.), 120.);
    }

    /// The push limit a 420 px drawer gets with `room` above and 600 below.
    fn limit_for(view: i32, room: i32) -> f64 {
        grant(Ceiling::Push, view, room, 600, 420).push_limit as f64
    }

    #[test]
    fn push_knee_values() {
        // The drawer's whole travel crosses the ceiling: shut 330 below it, 90 past it when open.
        let at = |d: f64| push_knee(d, d, 420.0, 330.0, 90.0, 64.0);
        let got: Vec<f64> = [0.0, 298.0, 320.0, 330.0, 340.0, 362.0, 420.0].into_iter().map(at).collect();
        assert_eq!(got, [0.0, 0.0, 3.78125, 8.0, 13.78125, 32.0, 90.0]);
    }

    #[test]
    fn push_knee_zero_is_push() {
        for room in [0, 100, 330, 500] {
            let limit = limit_for(420, room);
            for d in 0..=420 {
                let d = d as f64;
                assert_eq!(push_knee(d, d, 420.0, room as f64, limit, 0.0), push(d, room as f64, limit), "room {room} d {d}");
            }
        }
    }

    #[test]
    fn the_edge_never_passes_the_ceiling_and_the_card_never_jumps() {
        for room in [0, 100, 330, 500] {
            let (r, limit) = (room as f64, limit_for(420, room));
            let at = |d: f64| push_knee(d, d, 420.0, r, limit, 64.0);
            for d in 0..=420 {
                let d = d as f64;
                assert!(at(d) >= push(d, r, limit), "room {room} d {d}: {} under the hard clamp", at(d));
                if d < 420.0 {
                    let step = at(d + 1.0) - at(d);
                    assert!((0.0..=1.0 + 1e-9).contains(&step), "room {room} d {d}: step {step}");
                }
            }
        }
    }

    /// Review Focus 4: a list that ends a few px from the menu bar (or past it, or well short of it) rests exactly
    /// where the hard clamp puts it, shut and open.
    #[test]
    fn resting_positions_equal_the_hard_clamp_for_every_list() {
        for room in [0, 20, 40, 100, 330, 419, 420, 600] {
            let r = room as f64;
            for view in 0..=420 {
                let v = view as f64;
                for limit in [limit_for(420, room), limit_for(view, room)] {
                    assert_eq!(push_knee(0.0, 0.0, v, r, limit, 64.0), 0.0, "shut: room {room} view {view} limit {limit}");
                    assert_eq!(push_knee(v, v, v, r, limit, 64.0), push(v, r, limit), "open: room {room} view {view} limit {limit}");
                }
            }
        }
    }

    /// Review Focus 4: with the drawer shut, the search results and a tall note column push exactly as today, whatever
    /// list height the drawer last had.
    #[test]
    fn a_shut_drawer_pushes_hard() {
        for room in [0, 100, 330] {
            let r = room as f64;
            for limit in [0.0, 90.0, limit_for(420, room), 420.0] {
                for extra in 0..=500 {
                    let e = extra as f64;
                    assert_eq!(push_knee(e, 0.0, 420.0, r, limit, 64.0), push(e, r, limit), "room {room} limit {limit} extra {extra}");
                }
            }
        }
    }

    /// Review Focus 5: a knee that is NaN, negative or zero is no knee.
    #[test]
    fn nonsense_knee_is_no_knee() {
        for knee in [f64::NAN, -3.0, 0.0] {
            for d in [0.0, 298.0, 320.0, 330.0, 340.0, 362.0, 420.0] {
                assert_eq!(push_knee(d, d, 420.0, 330.0, 90.0, knee), push(d, 330.0, 90.0), "knee {knee} d {d}");
            }
        }
    }

    #[test]
    fn grant_push_uses_room_below_and_cap() {
        assert_eq!(grant(Ceiling::Push, 420, 100, 2000, 420), Grant { cap: 420, push_limit: 320, below: false });
        assert_eq!(grant(Ceiling::Push, 420, 100, 50, 420), Grant { cap: 150, push_limit: 50, below: false });
    }

    #[test]
    fn grant_shorten_caps_at_room() {
        assert_eq!(grant(Ceiling::Shorten, 420, 100, 2000, 420), Grant { cap: 100, push_limit: 0, below: false });
    }

    #[test]
    fn grant_flip_prefers_above_then_larger_side() {
        let g = grant(Ceiling::Flip, 454, 500, 300, 420);
        assert_eq!((g.below, g.cap), (false, 454));
        let g = grant(Ceiling::Flip, 454, 100, 600, 420);
        assert_eq!((g.below, g.cap), (true, 454));
        let g = grant(Ceiling::Flip, 454, 200, 150, 420);
        assert_eq!((g.below, g.cap), (false, 200));
    }

    #[test]
    fn grant_with_no_room_shortens() {
        for c in [Ceiling::Push, Ceiling::Shorten, Ceiling::Flip] {
            let g = grant(c, 454, 0, 0, 420);
            assert_eq!((g.cap, g.push_limit), (0, 0), "{c:?}");
        }
        let g = grant(Ceiling::Push, 454, -5, -5, 420);
        assert_eq!((g.cap, g.push_limit), (0, 0), "negative rooms clamp");
    }

    #[test]
    fn results_side_follows_the_ceiling_rule() {
        use ResultsSide::*;
        assert_eq!(results_side(ResultsCeiling::Flip, 454, 500, 300), AbovePush);
        assert_eq!(results_side(ResultsCeiling::Flip, 454, 100, 600), Below);
        assert_eq!(results_side(ResultsCeiling::Flip, 454, 200, 150), AboveShorten);
        assert_eq!(results_side(ResultsCeiling::Push, 454, 0, 900), AbovePush);
        assert_eq!(results_side(ResultsCeiling::Shorten, 454, 0, 900), AboveShorten);
        assert_eq!(results_side(ResultsCeiling::FlipLive, 454, 100, 900), AboveLive, "flip-live always opens above");
    }

    #[test]
    fn results_ceiling_names_map_with_fallback() {
        assert_eq!(RESULTS_CEILINGS, ["push", "shorten", "flip", "flip-live"]);
        assert_eq!(results_ceiling("push"), ResultsCeiling::Push);
        assert_eq!(results_ceiling("shorten"), ResultsCeiling::Shorten);
        assert_eq!(results_ceiling("flip"), ResultsCeiling::Flip);
        assert_eq!(results_ceiling("flip-live"), ResultsCeiling::FlipLive);
        assert_eq!(results_ceiling("up"), ResultsCeiling::Push);
    }

    #[test]
    fn flip_live_flips_once_when_the_results_outgrow_the_room_above() {
        use ResultsSide::*;
        assert_eq!(results_grant(AboveLive, 164, 200, 600, 420), Grant { cap: 164, push_limit: 0, below: false });
        assert_eq!(results_grant(AboveLive, 294, 200, 600, 420), Grant { cap: 200, push_limit: 0, below: false }, "never pushes");
        assert_eq!(live_flip(AboveLive, 200, 200, 600), AboveLive, "fits exactly");
        assert_eq!(live_flip(AboveLive, 294, 200, 600), Below);
        assert_eq!(live_flip(AboveLive, 294, 200, 150), AboveShorten, "no more room below: above, shortened, for good");
        assert_eq!(live_flip(Below, 34, 200, 600), Below, "one way");
        assert_eq!(live_flip(AboveShorten, 34, 200, 600), AboveShorten);
        assert_eq!(live_flip(AbovePush, 294, 200, 600), AbovePush, "only flip-live flips");
    }

    #[test]
    fn results_grant_per_side() {
        use ResultsSide::*;
        assert_eq!(results_grant(AbovePush, 294, 100, 900, 420), Grant { cap: 294, push_limit: 194, below: false });
        assert_eq!(results_grant(AbovePush, 34, 100, 900, 420), Grant { cap: 34, push_limit: 0, below: false });
        assert_eq!(results_grant(AboveShorten, 294, 100, 900, 420), Grant { cap: 100, push_limit: 0, below: false });
        assert_eq!(results_grant(Below, 454, 100, 300, 420), Grant { cap: 300, push_limit: 0, below: true });
        assert_eq!(results_grant(Below, 34, 100, -5, 420), Grant { cap: 0, push_limit: 0, below: true });
    }

    #[test]
    fn claim_span_above_and_below() {
        let g = Grant { cap: 420, push_limit: 320, below: false };
        assert_eq!(claim_span(Span { top: 125, bottom: 353 }, g), Span { top: 25, bottom: 673 });
        let g = Grant { cap: 454, push_limit: 0, below: true };
        assert_eq!(claim_span(Span { top: 500, bottom: 728 }, g), Span { top: 500, bottom: 1182 });
    }

    #[test]
    fn ceiling_names_map_with_fallback() {
        assert_eq!(ceiling("push"), Ceiling::Push);
        assert_eq!(ceiling("shorten"), Ceiling::Shorten);
        assert_eq!(ceiling("flip"), Ceiling::Flip);
        assert_eq!(ceiling("sideways"), Ceiling::Push);
        assert!(CEILINGS.iter().all(|n| ceiling(n) == ceiling(n)));
    }

    #[test]
    fn sizer_grows_on_claim_and_shrinks_on_release() {
        let rest = Span { top: 125, bottom: 353 };
        let mut s = WindowSizer::new(rest);
        assert!(!s.is_grown());
        let a = Span { top: 25, bottom: 353 };
        assert!(s.claim(Claim::Drawer, a).is_some());
        assert!(s.is_grown());
        assert_eq!(s.claim(Claim::Drawer, a), None, "identical claim");
        let b = Span { top: 75, bottom: 400 };
        s.claim(Claim::Search, b);
        assert_eq!(s.frame(), Span { top: 25, bottom: 400 });
        s.release(Claim::Drawer);
        assert_eq!(s.frame(), Span { top: 75, bottom: 400 }.union(rest));
        s.claim(Claim::Drawer, a);
        s.release(Claim::Search);
        assert_eq!(s.frame(), a, "the union holds until both are released");
        s.claim(Claim::Search, b);
        assert_eq!(s.release_all(), Some(Change::Shrink(rest)));
        assert_eq!(s.frame(), rest);
        assert_eq!(s.rest(), rest);
    }

    #[test]
    fn change_kind_orders_grow_and_shrink() {
        let rest = Span { top: 100, bottom: 200 };
        let mut s = WindowSizer::new(rest);
        let above = Span { top: 50, bottom: 200 };
        assert!(matches!(s.claim(Claim::Drawer, above), Some(Change::Grow(_))));
        assert!(matches!(s.release(Claim::Drawer), Some(Change::Shrink(_))));
        assert!(matches!(s.set_rest(Span { top: 100, bottom: 260 }), Some(Change::Grow(_))));
        assert!(matches!(s.set_rest(Span { top: 100, bottom: 200 }), Some(Change::Shrink(_))));
        // a mixed move (reaches past on one side, inside on the other) is a Grow
        s.claim(Claim::Drawer, above);
        let c = s.set_rest(Span { top: 150, bottom: 300 });
        assert_eq!(c, Some(Change::Grow(Span { top: 50, bottom: 300 })));
    }

    #[test]
    fn shift_moves_rest_and_claims() {
        let mut s = WindowSizer::new(Span { top: 100, bottom: 200 });
        s.claim(Claim::Drawer, Span { top: 50, bottom: 200 });
        s.shift(30);
        assert_eq!(s.rest(), Span { top: 130, bottom: 230 });
        assert_eq!(s.frame(), Span { top: 80, bottom: 230 });
        assert_eq!(s.release_all(), Some(Change::Shrink(Span { top: 130, bottom: 230 })));
    }

    #[test]
    fn rest_in_work_keeps_bottom_unless_top_off() {
        assert_eq!(rest_in_work(353, 400, WORK), Span { top: 25, bottom: 425 });
        assert_eq!(rest_in_work(600, 228, WORK), Span { top: 372, bottom: 600 });
    }

    proptest! {
        #[test]
        fn frame_inside_work_and_covers_rest(
            top in 25i32..800, h in 1i32..200, ci in 0usize..3, want in 0i32..900, cap in 0i32..900,
        ) {
            let rest = Span { top, bottom: (top + h).min(WORK.bottom) };
            let c = [Ceiling::Push, Ceiling::Shorten, Ceiling::Flip][ci];
            let g = grant(c, want, rest.top - WORK.top, WORK.bottom - rest.bottom, cap);
            let f = claim_span(rest, g);
            prop_assert!(f.top >= WORK.top && f.bottom <= WORK.bottom, "{f:?}");
            prop_assert_eq!(f.union(rest), f);
            prop_assert_eq!(f.h(), rest.h() + g.cap);
        }
    }
}

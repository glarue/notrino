//! What the panel draws over itself, in its window: the bubble that shows a cut footer line whole, as the Slint app's
//! `LineBubble` (`popup.slint`). It is drawn above the line: over the card, or in room the window grows into first where
//! it reaches past the card's top.
use gpui::{div, font, point, prelude::*, px, size, Bounds, Div, Hsla, Pixels, Point, Role, SharedString, Size};
use gpui::{Stateful, TextRun, Window};
use notrino_app::theme::tokens::Tokens;

use crate::theme::color;
use crate::Named;

/// As wide as its text up to this; past it the text wraps.
pub const MAX_W: f32 = 360.0;
/// The space between the bubble and the line under it, and the least between it and the window's sides.
pub const GAP: f32 = 4.0;
/// Past this many rows the text is cut.
const MAX_ROWS: usize = 8;
const TEXT_PX: f32 = 12.0;
const ROW_H: f32 = 15.0;
/// From the edge to the text, the outline's 1 px with it: at the sides, and above and below.
const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 4.0;

/// The whole of a cut line, drawn above it.
pub struct Bubble {
    pub text: SharedString,
}

impl Bubble {
    /// How large it is in the font `family`: one row when the text fits (with 1 px to spare, so rounding never wraps its
    /// last word), else wrapped at `MAX_W`, up to `MAX_ROWS` rows.
    pub fn size(&self, family: SharedString, window: &Window) -> Size<Pixels> {
        let run = TextRun {
            len: self.text.len(),
            font: font(family),
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let ts = window.text_system();
        let shape = |wrap| ts.shape_text(self.text.clone(), px(TEXT_PX), std::slice::from_ref(&run), wrap, None).unwrap_or_default();
        let natural = shape(None).iter().map(|l| l.width()).fold(px(0.), |a, b| if b > a { b } else { a });
        let w = (natural + px(2. * PAD_X + 1.)).min(px(MAX_W));
        let rows: usize = shape(Some(w - px(2. * PAD_X))).iter().map(|l| l.wrap_boundaries().len() + 1).sum();
        size(w, px(rows.clamp(1, MAX_ROWS) as f32 * ROW_H + 2. * PAD_Y))
    }

    /// How far it reaches past the card's top, `sized` so, over a line whose top is `line_top` below the card's: the
    /// room it claims above the card, as the Slint app's `over-top`. None when it fits over the card.
    pub fn reach(sized: Size<Pixels>, line_top: Pixels) -> i32 {
        f32::from(sized.height + px(GAP) - line_top).ceil().max(0.) as i32
    }

    /// Where its top left goes, `sized` so, over `line` (both in the window, `window_w` wide): at the line's left, kept
    /// `GAP` inside the window's sides, and `GAP` above the line.
    pub fn place(sized: Size<Pixels>, line: Bounds<Pixels>, window_w: Pixels) -> Point<Pixels> {
        let x = line.left().min(window_w - sized.width - px(GAP)).max(px(GAP));
        point(x, (line.top() - px(GAP) - sized.height).max(px(0.)))
    }

    /// Drawn at `at` in the window, `sized` as `size` said, red for an error's line. A screen reader finds it by its
    /// text, as a tooltip: the line's own button has the same name.
    pub fn render(&self, at: Point<Pixels>, sized: Size<Pixels>, error: bool, k: &Tokens) -> Stateful<Div> {
        div()
            .id("line-bubble")
            .role(Role::Tooltip)
            .named_at(self.text.clone(), "bubble")
            .absolute()
            .left(at.x)
            .top(at.y)
            .w(sized.width)
            .h(sized.height)
            .px(px(PAD_X - 1.))
            .py(px(PAD_Y - 1.))
            .bg(color(k.tip_bg))
            .rounded(px(5.))
            .border_1()
            .border_color(color(k.tip_border))
            .overflow_hidden()
            .text_size(px(TEXT_PX))
            .line_height(px(ROW_H))
            .line_clamp(MAX_ROWS)
            .text_color(color(if error { k.error } else { k.fg }))
            .child(self.text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::bounds;

    /// At the line's left, above it; kept off the window's sides.
    #[test]
    fn the_bubble_sits_above_the_line_inside_the_window() {
        let sized = size(px(100.), px(23.));
        let line = |x: f32| bounds(point(px(x), px(400.)), size(px(80.), px(15.)));
        assert_eq!(Bubble::place(sized, line(200.), px(640.)), point(px(200.), px(400. - 4. - 23.)));
        assert_eq!(Bubble::place(sized, line(600.), px(640.)).x, px(640. - 100. - 4.));
        assert_eq!(Bubble::place(sized, line(0.), px(640.)).x, px(4.));
    }

    /// Only what reaches past the card's top, rounded up.
    #[test]
    fn the_bubble_claims_only_what_reaches_past_the_card() {
        let sized = size(px(100.), px(23.5));
        assert_eq!(Bubble::reach(sized, px(200.)), 0, "over the card");
        assert_eq!(Bubble::reach(sized, px(27.5)), 0, "just over it");
        assert_eq!(Bubble::reach(sized, px(20.)), 8);
    }
}

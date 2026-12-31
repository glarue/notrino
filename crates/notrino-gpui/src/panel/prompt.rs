//! What the panel draws over itself, in its window: the bubble that shows a cut footer line whole, as the Slint app's
//! `LineBubble` (`popup.slint`), and the prompt a discard asks first, as its `TrashConfirm`. Each is drawn above what
//! it is for, the line or the trash button (`place`): over the card, or in room the window grows into first where it
//! reaches past the card's top (`reach`).
use std::cell::Cell;
use std::rc::Rc;

use gpui::{canvas, div, font, point, prelude::*, px, size, App, Bounds, ClickEvent, Div, FontWeight, Hsla, Pixels};
use gpui::{Point, Role, SharedString, Size, Stateful, TextRun, Window, WrappedLine};
use notrino_app::theme::color::Rgba;
use notrino_app::theme::tokens::Tokens;

use crate::theme::{color, RADIUS_PX};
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

/// How far something `sized` so, drawn `GAP` above an anchor whose top is `anchor_top` below the card's, reaches past
/// the card's top: the room it claims above the card, as the Slint app's `over-top`. None when it fits over the card.
pub fn reach(sized: Size<Pixels>, anchor_top: Pixels) -> i32 {
    f32::from(sized.height + px(GAP) - anchor_top).ceil().max(0.) as i32
}

/// Where the top left of something `sized` so goes over `anchor` (both in the window, `window_w` wide): at the anchor's
/// left, kept `GAP` inside the window's sides, and `GAP` above the anchor.
pub fn place(sized: Size<Pixels>, anchor: Bounds<Pixels>, window_w: Pixels) -> Point<Pixels> {
    let x = anchor.left().min(window_w - sized.width - px(GAP)).max(px(GAP));
    point(x, (anchor.top() - px(GAP) - sized.height).max(px(0.)))
}

/// The lines `text` takes in `family` at `text_px`, wrapped at `wrap` when it is given.
fn rows(text: &SharedString, family: SharedString, text_px: f32, wrap: Option<Pixels>, window: &Window) -> Vec<WrappedLine> {
    let run = TextRun {
        len: text.len(),
        font: font(family),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let ts = window.text_system();
    ts.shape_text(text.clone(), px(text_px), std::slice::from_ref(&run), wrap, None).unwrap_or_default().into_vec()
}

/// The whole of a cut line, drawn above it.
pub struct Bubble {
    pub text: SharedString,
}

impl Bubble {
    /// How large it is in the font `family`: one row when the text fits (with 1 px to spare, so rounding never wraps its
    /// last word), else wrapped at `MAX_W`, up to `MAX_ROWS` rows.
    pub fn size(&self, family: SharedString, window: &Window) -> Size<Pixels> {
        let shape = |wrap| rows(&self.text, family.clone(), TEXT_PX, wrap, window);
        let natural = shape(None).iter().map(|l| l.width()).fold(px(0.), |a, b| if b > a { b } else { a });
        let w = (natural + px(2. * PAD_X + 1.)).min(px(MAX_W));
        let rows: usize = shape(Some(w - px(2. * PAD_X))).iter().map(|l| l.wrap_boundaries().len() + 1).sum();
        size(w, px(rows.clamp(1, MAX_ROWS) as f32 * ROW_H + 2. * PAD_Y))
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

/// The prompt's width, as the Slint app's.
pub const CONFIRM_W: f32 = 320.0;
/// From the edge to what it holds, the outline's 1 px with it.
const CONFIRM_PAD: f32 = 12.0;
const QUESTION_PX: f32 = 13.0;
const QUESTION_ROW_H: f32 = 17.0;
/// Past this many rows the question is cut.
const QUESTION_ROWS: usize = 3;
/// Between the question and the buttons' row; above the buttons, in their row; and their height.
const SPACING: f32 = 4.0;
const BUTTONS_TOP: f32 = 8.0;
const BUTTON_H: f32 = 24.0;

/// The prompt a discard asks first, as the Slint app's `TrashConfirm` (`popup.slint`): the question naming the draft,
/// then Cancel and the red `action`. It has no place or links line: those are a note's delete's (2b).
pub struct Confirm {
    pub title: SharedString,
    pub action: SharedString,
}

impl Confirm {
    /// How large it is in the font `family`: `CONFIRM_W` wide, its question wrapped in it, up to `QUESTION_ROWS` rows.
    pub fn size(&self, family: SharedString, window: &Window) -> Size<Pixels> {
        let wrapped = rows(&self.title, family, QUESTION_PX, Some(px(CONFIRM_W - 2. * CONFIRM_PAD)), window);
        let n: usize = wrapped.iter().map(|l| l.wrap_boundaries().len() + 1).sum();
        let question = n.clamp(1, QUESTION_ROWS) as f32 * QUESTION_ROW_H;
        size(px(CONFIRM_W), px(2. * CONFIRM_PAD + question + SPACING + BUTTONS_TOP + BUTTON_H))
    }

    /// Drawn at `at` in the window, `sized` as `size` said; `drawn` is set once it is painted. Cancel says `no`, the red
    /// button `yes`. A press on it off its buttons does nothing: what is under it never hears it.
    pub fn render(
        &self,
        at: Point<Pixels>,
        sized: Size<Pixels>,
        k: &Tokens,
        drawn: Rc<Cell<bool>>,
        no: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        yes: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Stateful<Div> {
        let painted = canvas(|_, _, _| (), move |_, _, _, _| drawn.set(true));
        let question = div()
            .id("confirm-question")
            .role(Role::Label)
            .named(self.title.clone())
            .text_size(px(QUESTION_PX))
            .line_height(px(QUESTION_ROW_H))
            .line_clamp(QUESTION_ROWS)
            .text_ellipsis()
            .text_color(color(k.fg))
            .child(self.title.clone());
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(8.))
            .pt(px(BUTTONS_TOP))
            .child(prompt_button("confirm-no", "Cancel".into(), k.fg, k).on_click(no))
            .child(prompt_button("confirm-yes", self.action.clone(), k.error, k).on_click(yes));
        div()
            .id("confirm")
            .occlude()
            .absolute()
            .left(at.x)
            .top(at.y)
            .w(sized.width)
            .h(sized.height)
            .p(px(CONFIRM_PAD - 1.))
            .flex()
            .flex_col()
            .gap(px(SPACING))
            .bg(color(k.tip_bg))
            .rounded(px(6.))
            .border_1()
            .border_color(color(k.tip_border))
            .child(question)
            .child(buttons)
            .child(painted.absolute().size_0())
    }
}

/// A button of the prompt, as the Slint app's `PromptBtn`: its word in `ink` on a faint pill with a hairline, 10 px
/// either side of it.
fn prompt_button(id: &'static str, label: SharedString, ink: Rgba, k: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .named(label.clone())
        .flex_none()
        .h(px(BUTTON_H))
        .px(px(10. - 1.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_PX))
        .border_1()
        .border_color(color(k.hairline))
        .bg(color(k.row_hover))
        .hover(|s| s.bg(color(k.hover)))
        .active(|s| s.bg(color(k.pressed)))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color(ink))
        .child(label)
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
        assert_eq!(place(sized, line(200.), px(640.)), point(px(200.), px(400. - 4. - 23.)));
        assert_eq!(place(sized, line(600.), px(640.)).x, px(640. - 100. - 4.));
        assert_eq!(place(sized, line(0.), px(640.)).x, px(4.));
    }

    /// Only what reaches past the card's top, rounded up.
    #[test]
    fn the_bubble_claims_only_what_reaches_past_the_card() {
        let sized = size(px(100.), px(23.5));
        assert_eq!(reach(sized, px(200.)), 0, "over the card");
        assert_eq!(reach(sized, px(27.5)), 0, "just over it");
        assert_eq!(reach(sized, px(20.)), 8);
    }
}

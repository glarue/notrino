//! A link picked from the `[[` picker shows as a pill: its label, in the link color on a tint. The field's text stays
//! the Markdown the picker wrote, so what is saved is the same with pills or without; the library keeps each pill
//! (gpui-component's inline tokens) as one unit, which a key steps over and deletes whole.
use gpui::{div, prelude::*, px, App};
use gpui_component::input::{InlineToken, InlineTokenContext, InputContent};
use notrino_app::linkpick;

use crate::theme::{color, ThemeGlobal};

/// Pills on. Off: the link stays raw text, and nothing else changes.
pub const PILLS: bool = true;

/// The tint behind a pill: the link color at this alpha.
const TINT: f32 = 0.14;
/// Between the label and the pill's sides.
const PAD_X: f32 = 4.0;
const RADIUS: f32 = 4.0;

/// How a pill is drawn (`Textarea::token`): its label on one row, cut short when the row is too narrow for it.
pub fn pill(token: &InlineTokenContext, cx: &App) -> impl IntoElement {
    let k = &cx.global::<ThemeGlobal>().tokens;
    let ink = color(k.blue);
    let bg = if token.is_selected() { color(k.selection) } else { ink.opacity(TINT) };
    div()
        // Where a test finds it drawn: by where its text starts.
        .debug_selector(|| format!("pill#{}", token.range().start))
        .flex()
        .items_center()
        .h(token.line_height())
        .max_w(token.available_width())
        .px(px(PAD_X))
        .rounded(px(RADIUS))
        .bg(bg)
        .text_color(ink)
        .child(div().min_w_0().whitespace_nowrap().text_ellipsis().child(token.token().label().clone()))
}

/// `text`, with a pill for each link the picker writes (`linkpick::links_in`). One the library won't take (a label
/// with a tab in it) stays text.
pub fn content(text: &str) -> InputContent {
    let mut content = InputContent::new(text.to_string());
    for link in linkpick::links_in(text) {
        let pill = token(&text[link.range.clone()], &link.label, &link.target);
        if let Ok(with) = content.clone().with_token(link.range, pill) {
            content = with;
        }
    }
    content
}

/// A pill: shows `label`, holds `markdown`. The target names what it links to.
pub fn token(markdown: &str, label: &str, target: &str) -> InlineToken {
    InlineToken::new(target.to_string(), markdown.to_string()).with_label(label.to_string())
}

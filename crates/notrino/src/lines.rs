//! A note's lines as the windows draw them, one renderer for Browse's blocks and the panel's rows: `styled` (a line's
//! markup as `StyledText`, or `None` to draw it plain), `bline` (a line as Browse's `LineView` takes it), and `Ink`, the
//! colors the panel's inline tags and links wear.

use notrino_core::blocks::{color_tags, Line, LineKind};

use crate::theme::tags::tag_hue;
use crate::BLine;

/// The colors inline tags and links wear on the panel, as hex: each tag hue's text color (`theme::tags::tag_colors`)
/// and `Theme.blue`. Empty (the text's own color) until the panel's theme applies (`ThemeCtl::ink`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Ink {
    pub tags: [String; 8],
    pub link: String,
}

/// Line `l` as `StyledText`, its inline tags in `ink` (the theme's text color for each tag hue; none while empty): `None`
/// (it is drawn plain) for a code block, an append mark, a line with no markup, and one Slint refuses or reads back as
/// other text than the line's.
pub(crate) fn styled(l: &Line, ink: &[String; 8]) -> Option<slint::StyledText> {
    if matches!(l.kind, LineKind::Code | LineKind::AppendMark) || l.markup.is_empty() {
        return None;
    }
    let markup = color_tags(&l.markup, &|key| tag_ink(ink, key));
    match slint::StyledText::from_markdown(&markup) {
        Ok(st) if i_slint_core::styled_text::get_raw_text(&st) == l.text => Some(st),
        Ok(_) => {
            log::debug!("a line Slint reads back as other text is drawn plain");
            None
        }
        Err(e) => {
            log::debug!("a line Slint refuses is drawn plain: {e}");
            None
        }
    }
}

/// The color `ink` gives the tag whose key is `key`, its hue's (`color_tags`); none while it is empty.
pub(crate) fn tag_ink(ink: &[String; 8], key: &str) -> Option<String> {
    Some(ink[tag_hue(key)].clone()).filter(|c| !c.is_empty())
}

/// Line `l` as Browse's `LineView` takes it (`BLine`): its kind and depth, its text (an append mark's as its label), and
/// styled when it can be (`styled`, its tags in `ink`).
pub(crate) fn bline(l: &Line, ink: &[String; 8]) -> BLine {
    let (kind, depth) = match l.kind {
        LineKind::Paragraph => (0, 0),
        LineKind::Heading(n) => (1, i32::from(n)),
        LineKind::ListItem { depth } => (2, i32::from(depth)),
        LineKind::Quote => (3, 0),
        LineKind::Code => (4, 0),
        LineKind::AppendMark => (5, 0),
    };
    let text = if kind == 5 { append_label(&l.text) } else { l.text.clone() };
    let st = styled(l, ink);
    BLine { kind, depth, text: text.into(), rich: st.is_some(), styled: st.unwrap_or_default(), ..Default::default() }
}

/// An append mark's stamp (`YYYY-MM-DD HH:MM`) as a block shows it: "+ Nov 7 10:15".
pub(crate) fn append_label(stamp: &str) -> String {
    match chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M") {
        Ok(t) => format!("+ {}", t.format("%b %-d %H:%M")),
        Err(_) => format!("+ {stamp}"),
    }
}

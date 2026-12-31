//! The popup at the caret, as the Slint app's `TagPopup` (`popup.slint`): the `#` tags, and the `[[` / `@@` link picker,
//! which is wider. What it lists and what a pick writes are the shared `Popup`'s; here, where it goes and how it looks.
//! It is drawn over the card where the caret is in the frame being drawn (`AtCaret`), or above the card in room the
//! window grows into first.
use gpui::{div, point, prelude::*, px, AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId};
use gpui::{GlobalElementId, InspectorElementId, LayoutId, Pixels, Point, Role, Size, Style, WeakEntity, Window};
use notrino_app::panel::popup::Popup;

use super::view::PanelView;
use super::PANEL_W;
use crate::fonts::Fonts;
use crate::theme::{color, ThemeGlobal};
use crate::Named;

/// A row's height.
pub const ROW_H: f32 = 24.0;
/// The space between the caret and the popup, and the least between the popup and the card's edges.
const GAP: f32 = 4.0;
/// Between the outline and the rows, above and below them and at their sides.
const INSET: f32 = 4.0;
/// The tag popup's width and its count column's; the link picker's.
const W: f32 = 200.0;
const DETAIL_W: f32 = 28.0;
const WIDE_W: f32 = 320.0;
const WIDE_DETAIL_W: f32 = 96.0;
/// The one row of a popup over notes with no tags at all.
pub const HINT: &str = "type #name to create a tag";

/// Where the popup goes, in the card: its top left, how many rows it shows, and how far it reaches past the card's top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub x: f32,
    pub y: f32,
    pub rows: usize,
    pub over_top: f32,
}

/// How tall the popup is with `rows` rows of `row_h`.
fn height(rows: usize, row_h: f32) -> f32 {
    rows as f32 * row_h + 2. * INSET
}

/// Card coordinates. Below the caret (4 px under it) when it ends 4 px above the card's bottom; else above it when
/// its reach past the card's top fits `room_above`; else below, with as many rows as fit. `x` is the caret's: `origin`
/// keeps the popup inside the card.
pub fn place(caret: Bounds<Pixels>, row_h: f32, rows: usize, card: Size<Pixels>, room_above: f32) -> Placed {
    let (x, bottom) = (f32::from(caret.left()), f32::from(card.height) - GAP);
    let below = f32::from(caret.bottom()) + GAP;
    if below + height(rows, row_h) <= bottom {
        return Placed { x, y: below, rows, over_top: 0. };
    }
    let above = f32::from(caret.top()) - GAP - height(rows, row_h);
    let over_top = (-above).max(0.);
    if over_top <= room_above {
        return Placed { x, y: above, rows, over_top };
    }
    let fit = ((bottom - below - 2. * INSET) / row_h).floor().max(1.) as usize;
    Placed { x, y: below, rows: rows.min(fit), over_top: 0. }
}

/// How wide the popup is: the link picker's is wider.
fn width(wide: bool) -> f32 {
    if wide {
        WIDE_W
    } else {
        W
    }
}

/// Where the popup's top left goes in the window, placed `at` in the card whose top is `card_top`: at the caret, kept
/// `GAP` inside the card's sides.
pub fn origin(at: Placed, wide: bool, card_top: Pixels) -> Point<Pixels> {
    let x = at.x.min(PANEL_W - width(wide) - GAP).max(GAP);
    point(px(x), card_top + px(at.y))
}

/// The popup `p` shows, placed `at`: `at.rows` of its rows, the one selected among them. A screen reader finds the
/// list by what its rows are ("Tag suggestions", "Link suggestions") and each row by its label. A click on a row picks
/// it; a press anywhere on the popup goes no further, and the keyboard stays in the editor.
pub fn popup(p: &Popup, at: Placed, cx: &mut Context<PanelView>) -> impl IntoElement {
    let k = cx.global::<ThemeGlobal>().tokens;
    let wide = p.wide();
    let detail_w = if wide { WIDE_DETAIL_W } else { DETAIL_W };
    let name = if wide { "Link suggestions".to_string() } else { format!("{} suggestions", p.mode().names()) };
    let list = div()
        .id("popup")
        .role(Role::List)
        .named(name)
        .occlude()
        .on_any_mouse_down(|_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .w(px(width(wide)))
        .h(px(height(at.rows, ROW_H)))
        // The outline's 1 px is in the inset.
        .p(px(INSET - 1.))
        .bg(color(k.tip_bg))
        .rounded(px(6.))
        .border_1()
        .border_color(color(k.tip_border))
        .overflow_hidden()
        .font_family(cx.global::<Fonts>().ui.clone())
        .text_size(px(13.));
    if p.hint() {
        let hint = div().id("popup-hint").role(Role::Label).named(HINT).h(px(ROW_H)).flex().items_center();
        return list.child(hint.pl(px(12. - INSET)).text_color(color(k.placeholder)).child(HINT));
    }
    // With fewer rows on show than it lists, the selected one stays among them.
    let first = (p.selected() + 1).saturating_sub(at.rows);
    let rows = p.rows().iter().enumerate().skip(first).take(at.rows).map(|(i, row)| {
        let detail = div()
            .id(("popup-detail", i))
            .role(Role::Label)
            .named_at(row.detail.clone(), format!("detail{i}"))
            .flex_none()
            .w(px(detail_w))
            .text_right()
            .text_size(px(11.))
            .text_color(color(k.placeholder))
            .child(row.detail.clone());
        div()
            .id(("popup-row", i))
            .role(Role::ListItem)
            .named_at(row.label.clone(), i)
            .h(px(ROW_H))
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .rounded(px(4.))
            .when(i == p.selected(), |row| row.bg(color(k.selection)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pick_popup_row(i, window, cx);
            }))
            .child(div().flex_1().min_w_0().truncate().text_color(color(k.fg)).child(row.label.clone()))
            .child(detail)
    });
    list.children(rows)
}

/// The popup, laid out and placed in its prepaint from where the field has just put the caret (`Editor::caret_bounds`),
/// as gpui-component's caret-anchored popups are: inside `deferred`, it is prepainted after the field. So it is never a
/// frame behind the caret.
pub struct AtCaret {
    view: WeakEntity<PanelView>,
    content: Option<AnyElement>,
}

impl AtCaret {
    pub fn new(view: WeakEntity<PanelView>) -> AtCaret {
        AtCaret { view, content: None }
    }
}

impl Element for AtCaret {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // Its own layout is in the prepaint, once the caret is placed.
        (window.request_layout(Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(view) = self.view.upgrade() else { return };
        let Some((mut content, at)) = view.update(cx, |v, cx| v.popup_at_caret(window, cx)) else { return };
        let room = window.viewport_size().map(AvailableSpace::Definite);
        content.layout_as_root(room, window, cx);
        content.prepaint_at(at, window, cx);
        self.content = Some(content);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(content) = self.content.as_mut() {
            content.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{bounds, size};

    const CARD: Size<Pixels> = Size { width: px(640.), height: px(240.) };

    fn caret(top: f32, bottom: f32) -> Bounds<Pixels> {
        bounds(point(px(100.), px(top)), size(px(1.), px(bottom - top)))
    }

    /// The Slint app's popup has 4 px above and below its rows (`popup.slint`'s `rows * 24px + 8px`): 8 rows make it
    /// 200 px tall, not the 192 the plan's figures took, and above the caret it ends 4 px over it.
    #[test]
    fn the_popup_goes_below_the_caret_when_it_fits_else_above() {
        // Card 640x240, row 24, 8 rows: caret at y 20..38 → y 42, over_top 0.
        let at = place(caret(20., 38.), ROW_H, 8, CARD, 0.);
        assert_eq!((at.y, at.over_top), (42., 0.));
        // Caret at y 150..168, room_above 300 → y == 150 - 4 - 200 == -54, over_top 54.
        let at = place(caret(150., 168.), ROW_H, 8, CARD, 300.);
        assert_eq!((at.y, at.over_top, at.rows), (150. - 4. - 200., 54., 8));
        // Same with room_above 0 → below, rows == 2.
        let at = place(caret(150., 168.), ROW_H, 8, CARD, 0.);
        assert_eq!((at.y, at.over_top, at.rows), (172., 0., 2));
    }

    /// Both sides of the card: the popup starts at the caret, and stays 4 px inside.
    #[test]
    fn the_popup_stays_inside_the_card() {
        let at = |x: f32| Placed { x, y: 10., rows: 1, over_top: 0. };
        assert_eq!(origin(at(100.), false, px(50.)), point(px(100.), px(60.)));
        assert_eq!(origin(at(600.), false, px(0.)).x, px(640. - 200. - 4.));
        assert_eq!(origin(at(600.), true, px(0.)).x, px(640. - 320. - 4.));
        assert_eq!(origin(at(0.), true, px(0.)).x, px(4.));
    }
}

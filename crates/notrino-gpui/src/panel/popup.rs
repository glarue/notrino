//! The popup at the caret, as the Slint app's `TagPopup` (`popup.slint`): the `#` tags, and the `[[` / `@@` link picker,
//! which is wider. What it lists and what a pick writes are the shared `Popup`'s; here, where it goes and how it looks.
//! It is drawn over the card where the caret is in the frame being drawn (`AtCaret`), or above the card in room the
//! window grows into first. What it follows of the editor, and the room it claims, is `CaretPopup`'s.
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{div, point, prelude::*, px, size, AnyElement, App, AvailableSpace, Bounds, Context, Element, ElementId};
use gpui::{Entity, GlobalElementId, InspectorElementId, LayoutId, Pixels, Point, Role, Size, Style, WeakEntity};
use gpui::Window;
use notrino_app::appstate::AppState;
use notrino_app::linkpick;
use notrino_app::panel::popup::{Accepted, Field, Mode, Popup};
use notrino_app::sizer::Claim;

use super::compose_ctl::ComposeCtl;
use super::editor::Editor;
use super::room::Room;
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
/// The popup's field: compose's editor, which can be typed in.
const COMPOSE: Field = Field::Editor { read_only: false };

/// The `#` and `[[` popup at compose's caret: what it lists (`Popup`), what it follows of the editor, and the room it
/// claims above the card. The view hands it the room, which a new window replaces (`PanelView::set_ops`).
pub struct CaretPopup {
    popup: Popup,
    editor: Entity<Editor>,
    st: Arc<AppState>,
    ctl: Rc<ComposeCtl>,
    /// The link query the rows are for, while it shows links: a caret moved inside it keeps them.
    link_for: Option<(usize, String)>,
    /// The room claimed above the card, as the last draw placed it (`at_caret`).
    claim: Rc<Cell<Option<i32>>>,
    /// The next edit is our own (`hush`): it opens no popup.
    quiet: Rc<Cell<bool>>,
}

impl CaretPopup {
    pub fn new(editor: Entity<Editor>, st: Arc<AppState>, ctl: Rc<ComposeCtl>) -> CaretPopup {
        CaretPopup { popup: Popup::default(), editor, st, ctl, link_for: None, claim: Rc::default(), quiet: Rc::default() }
    }

    /// What it lists, and which row is selected. Its rows stay after it closes.
    pub fn list(&self) -> &Popup {
        &self.popup
    }

    pub fn is_open(&self) -> bool {
        self.popup.is_open()
    }

    /// It has the keys: it is open and nothing is composing. The card's key context says so to the bindings.
    pub fn has_keys(&self, cx: &App) -> bool {
        self.popup.is_open() && !self.editor.read(cx).is_composing()
    }

    /// It follows an edit (`edited`) or a move of the caret: it opens, changes or closes for the text before the caret
    /// (`Popup::update`). A move never opens it, nor does our own pick, an undo or a redo (`quiet`). A selection closes
    /// it and ends the link query. A caret moved inside the link query on show keeps its rows, which a pick puts in place
    /// of the whole query. Nothing while an input method composes. True when it has just opened.
    pub fn follow(&mut self, edited: bool, room: &Room, cx: &mut Context<PanelView>) -> bool {
        let opens = edited && !self.quiet.take();
        if self.editor.read(cx).is_composing() || !(opens || self.popup.is_open()) {
            return false;
        }
        let e = self.editor.read(cx);
        let (text, caret, selection) = (e.text(cx), e.caret(cx), e.selection(cx));
        if !selection.is_empty() {
            self.close(room, cx);
            self.popup.forget_link_sources();
            return false;
        }
        if !edited && self.link_for.as_ref().is_some_and(|q| linkpick::accept_range(&text, caret, q).is_some()) {
            return false;
        }
        let was_open = self.popup.is_open();
        if !self.popup.update(&self.st, COMPOSE, &text, caret, self.ctl.today()) {
            self.closed(room, cx);
            return false;
        }
        self.link_for = (self.popup.mode() == Mode::Link).then(|| linkpick::link_query(&text, caret)).flatten();
        cx.notify();
        !was_open
    }

    /// The next edit is our own (a pick, an undo, a redo): it opens no popup. Until then, or until this turn is over.
    pub fn hush(&self, cx: &mut Context<PanelView>) {
        self.quiet.set(true);
        let quiet = self.quiet.clone();
        cx.spawn(async move |_, _| quiet.set(false)).detach();
    }

    /// ↑ and ↓ move the selection a row, and wrap; on the hint row they do nothing. A key it hasn't goes on to the
    /// editor.
    pub fn step(&mut self, down: bool, cx: &mut Context<PanelView>) {
        if !self.has_keys(cx) {
            return cx.propagate();
        }
        self.popup.step(down);
        cx.notify();
    }

    /// ↩ and ⇥ pick the selected row. When the caret has left what the rows were for, it closes and the key goes on to
    /// the editor.
    pub fn accept(&mut self, room: &Room, window: &mut Window, cx: &mut Context<PanelView>) {
        if !self.has_keys(cx) || !self.pick(self.popup.selected(), room, window, cx) {
            cx.propagate();
        }
    }

    /// Esc closes it, and does nothing else.
    pub fn escape(&mut self, room: &Room, cx: &mut Context<PanelView>) {
        if !self.has_keys(cx) || !self.close(room, cx) {
            cx.propagate();
        }
    }

    /// Row `i` picked, with a key or a click: what it writes goes in place of what it completes, as one undo step, with
    /// no space after it and the caret after it (`Popup::accept`; a link from compose climbs to the root). False when
    /// the key is the editor's: the caret left what the rows were for. On the hint row nothing goes in, the popup stays
    /// and the key is taken. Nothing while an input method composes.
    pub fn pick(&mut self, i: usize, room: &Room, window: &mut Window, cx: &mut Context<PanelView>) -> bool {
        let e = self.editor.read(cx);
        if e.is_composing() {
            return false;
        }
        let (text, caret, links) = (e.text(cx), e.caret(cx), self.popup.mode() == Mode::Link);
        let accepted = self.popup.accept(COMPOSE, &text, caret, i, linkpick::note_dir(None).as_deref());
        if !self.popup.is_open() {
            self.closed(room, cx);
        }
        match accepted {
            Accepted::Edit { range, insert } => {
                self.hush(cx);
                // A link shows as a pill (`Editor::insert_link`); one `links_in` doesn't read whole stays text.
                let link = links.then(|| linkpick::links_in(&insert)).into_iter().flatten().find(|l| l.range == (0..insert.len()));
                self.editor.update(cx, |e, cx| match link {
                    Some(l) => e.insert_link(range, &insert, &l.label, &l.target, window, cx),
                    None => e.replace(range, &insert, window, cx),
                });
                true
            }
            Accepted::NotOurs => false,
            // The hint row; and what only the search bar's popup answers.
            Accepted::Taken | Accepted::Closed | Accepted::Query { .. } => true,
        }
    }

    /// Closes it and gives its room back; false when it wasn't open. The link sources stay for the rest of their query.
    pub fn close(&mut self, room: &Room, cx: &mut Context<PanelView>) -> bool {
        if !self.popup.is_open() {
            return false;
        }
        self.popup.close();
        self.closed(room, cx);
        true
    }

    /// It closed: its room goes back.
    fn closed(&mut self, room: &Room, cx: &mut Context<PanelView>) {
        self.link_for = None;
        if self.claim.take().is_some() {
            room.release(Claim::Popup, cx);
        }
        cx.notify();
    }

    /// At a show and a hide, where the room drops every claim itself: it is closed, and the link query over.
    pub fn reset(&mut self) {
        self.popup.close();
        self.popup.forget_link_sources();
        self.link_for = None;
        // A claim still to be made from the last draw isn't.
        self.claim.set(None);
    }

    /// Ends the link query: a note was saved, or the notes folder changed.
    pub fn forget_link_sources(&mut self) {
        self.popup.forget_link_sources();
    }

    /// The popup as the frame being drawn has the caret (`AtCaret`), and where it goes in the window. Placed in the card
    /// (`place`), it claims the room it reaches past the card's top once the frame is over (a draw tells no change), and
    /// is drawn once the window has it, as the bubble is.
    pub fn at_caret(&mut self, room: &Rc<Room>, window: &mut Window, cx: &mut Context<PanelView>) -> Option<(AnyElement, Point<Pixels>)> {
        let caret = self.editor.read(cx).caret_bounds(cx).filter(|_| self.popup.is_open())?;
        let card_h = room.card_h() as f32;
        let card_top = window.viewport_size().height - px(card_h);
        let caret = Bounds { origin: point(caret.left(), caret.top() - card_top), size: caret.size };
        let rows = if self.popup.hint() { 1 } else { self.popup.rows().len() };
        let at = place(caret, ROW_H, rows, size(px(PANEL_W), px(card_h)), room.room_above() as f32);
        let reach = at.over_top.ceil() as i32;
        if self.claim.get() != Some(reach) {
            self.claim.set(Some(reach));
            let (claim, room) = (self.claim.clone(), room.clone());
            cx.defer(move |cx| {
                if let Some(reach) = claim.get() {
                    room.claim_above(Claim::Popup, reach, cx);
                }
            });
        }
        if !room.has_room(reach) {
            return None;
        }
        let to = origin(at, self.popup.wide(), card_top);
        Some((popup(&self.popup, at, cx).into_any_element(), to))
    }
}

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
/// it. Only a row takes a press, as in the Slint app: one on the hint row or the inset is the catcher's
/// (`PanelView::caught`), which closes the popup. A press anywhere on it goes no further, keeps the keyboard in the
/// editor, and commits what is being composed.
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
        .on_any_mouse_down(cx.listener(PanelView::caught))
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
            .on_any_mouse_down(cx.listener(|this, ev, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                this.pressed(ev, cx);
            }))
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
    /// 200 px tall, not the 192 the plan's figures took, and above the caret it ends 4 px over it. So the first case
    /// doesn't fit below either (42 + 200 > 236), and shows the 7 rows that do.
    #[test]
    fn the_popup_goes_below_the_caret_when_it_fits_else_above() {
        // Card 640x240, row 24, 8 rows: caret at y 20..38 → y 42, over_top 0, rows == 7.
        let at = place(caret(20., 38.), ROW_H, 8, CARD, 0.);
        assert_eq!((at.y, at.over_top, at.rows), (42., 0., 7));
        // 4 rows fit below: caret at y 20..38, room_above 300 → y 42, over_top 0, rows 4.
        let at = place(caret(20., 38.), ROW_H, 4, CARD, 300.);
        assert_eq!((at.y, at.over_top, at.rows), (42., 0., 4));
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

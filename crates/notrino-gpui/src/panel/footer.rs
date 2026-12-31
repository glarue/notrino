//! The panel's footer as the Slint app draws it (`compose.slint`): its buttons left to right, the line with its button,
//! Close and Save; the bar Aa shows above it; the ⋯ menu's rows; and the faint mark, at the card's top right or in the
//! footer. A tip names each button after 500 ms. The rows of the menu are data (`menu_items`): the system draws it.
use std::cell::Cell;
use std::sync::OnceLock;

use gpui::{canvas, div, point, prelude::*, px, svg, AnyView, App, Bounds, Context, Div, Pixels, Point, Role};
use gpui::{SharedString, Stateful, WeakEntity, Window};
use notrino_app::panel::compose::Compose;
use notrino_app::panel::route::{self, Top};
use notrino_app::theme::color::Rgba;
use notrino_app::theme::tokens::Tokens;
use notrino_core::MarkPlace;

use super::menu::Item;
use super::room::{FOOTER_H, PAD, PAD_TOP};
use super::view::PanelView;
use super::PANEL_W;
use crate::fonts::Fonts;
use crate::keys::{self, Discard, NewNote, OpenBrowse, OpenRecent, OpenSettings, RestoreDraft, ToggleAutoShot};
use crate::settings::SettingsGlobal;
use crate::theme::{color, ThemeGlobal, RADIUS_PX};
use crate::Named;

/// The bar Aa shows, with B and I, above the footer.
pub const FORMAT_BAR_H: i32 = 30;
/// Above the footer's buttons, and between them.
const GAP: f32 = 6.0;
const ICON: f32 = 20.0;
const LINE_PX: f32 = 12.0;
/// The mark's height; it is 62 wide for every 72 of it.
const MARK_H: f32 = 16.0;
/// About how tall the system draws a menu's row and separator, and the space at its top and bottom together: only the
/// system knows, and `menu_at` places the menu by them.
const MENU_ROW_H: f32 = 22.0;
const MENU_SEPARATOR_H: f32 = 11.0;
const MENU_PAD_Y: f32 = 10.0;

/// What the last frame measured of the footer, in the window: the line's slot (between the left buttons and Close),
/// the line, whether the line is cut, the line's button, ⋯, and the trash button while it shows. A change of the slot
/// or the cut draws again.
#[derive(Default)]
pub struct Measured {
    pub slot: Cell<Option<Bounds<Pixels>>>,
    pub line: Cell<Option<Bounds<Pixels>>>,
    pub cut: Cell<bool>,
    pub button: Cell<Option<Bounds<Pixels>>>,
    pub more: Cell<Option<Bounds<Pixels>>>,
    pub trash: Cell<Option<Bounds<Pixels>>>,
}

/// A canvas the size of what it is in, that keeps its bounds in `cell` as each frame lays it out.
fn keep_bounds(cell: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
    canvas(move |bounds, _, _| cell(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// Where the ⋯ menu opens, its top left in the window, as the Slint app places it (`app.slint`'s `menu-y`): at the left
/// of ⋯ (`button`), 4 px above it, or 4 px below when the screen has no room above for it (`room_above`: from the
/// button's top up to the work area's). The system draws `items`, so their height is a guess (`MENU_ROW_H`).
pub fn menu_at(items: &[Item], button: Bounds<Pixels>, room_above: Pixels) -> Point<Pixels> {
    let rows = items.iter().filter(|i| matches!(i, Item::Row { .. })).count();
    let h = px(MENU_PAD_Y + rows as f32 * MENU_ROW_H + (items.len() - rows) as f32 * MENU_SEPARATOR_H);
    match h + px(4.) > room_above {
        true => point(button.left(), button.bottom() + px(4.)),
        false => point(button.left(), button.top() - px(4.) - h),
    }
}

/// The ⋯ menu's rows, as the Slint app's `OverflowMenu` has them, with `keys::label`'s keys (`mac`: as the Mac writes
/// them). Recent and Browse are off (call 1); Restore is on while a new note's draft can come back (call 2).
/// Auto-screenshot is the Mac's alone. Discard Draft is last, while discard applies with `top` on top
/// (`route::discard_shown`).
pub fn menu_items(c: &Compose, top: Top, mac: bool) -> Vec<Item> {
    let row = |name: &str, key: &str| format!("{name} {}", keys::label_for(key, mac));
    let mut items = vec![
        Item::row(row("Recent notes", "alt-up"), OpenRecent).enabled(false),
        Item::row(row("Restore draft", "alt-cmd-z"), RestoreDraft).enabled(c.can_restore_new_note()),
        Item::row(row("New note", "cmd-n"), NewNote),
    ];
    if mac {
        items.push(Item::row("Auto-screenshot", ToggleAutoShot).checked(c.auto_shot));
    }
    items.push(Item::Separator);
    items.push(Item::row(row("Browse notes", "cmd-shift-b"), OpenBrowse).enabled(false));
    items.push(Item::row(row("Settings…", "cmd-,"), OpenSettings));
    if route::discard_shown(top, c.discardable()) {
        items.push(Item::Separator);
        items.push(Item::row(row("Discard Draft", "cmd-shift-backspace"), Discard));
    }
    items
}

/// The footer, under the bar Aa shows while it is on.
pub fn footer(view: &PanelView, cx: &mut Context<PanelView>) -> impl IntoElement {
    let theme = cx.global::<ThemeGlobal>();
    let k = theme.tokens.see_through(theme.card_alpha);
    let ctl = view.ctl().clone();
    let c = ctl.compose();
    let m = view.measured().clone();
    let mac = cfg!(target_os = "macos");
    let tip = |name: &str, key: &str| format!("{name} {}", keys::label(key));
    let mut row = div().flex_none().h(px(FOOTER_H as f32)).pt(px(GAP)).flex().gap(px(GAP));
    let more = m.clone();
    // Call 1: Search, Recent and Browse are drawn, dimmed, and do nothing.
    row = row
        .child(icon_button("search", "Search", tip("Search", "cmd-f"), SEARCH, &k).opacity(0.4))
        .child(icon_button("recent", "Recent notes", tip("Recent", "alt-up"), HISTORY, &k).opacity(0.4))
        .child(icon_button("browse", "Browse notes", tip("Browse notes", "cmd-shift-b"), BROWSE, &k).opacity(0.4))
        .child(
            text_button("more", "More actions", "More", "⋯", &k)
                .relative()
                .hover(|s| s.bg(color(k.hover)))
                .on_click(cx.listener(|v, _, window, cx| v.open_menu(window, cx)))
                .child(keep_bounds(move |b| more.more.set(Some(b)))),
        );
    // Red, while discard applies: it asks first (`PanelView::ask_discard`), and the prompt opens over it.
    m.trash.set(None);
    if ctl.discard_shown() {
        let t = m.clone();
        row = row.child(
            inked_icon_button("trash", "Discard draft", tip("Discard draft", "cmd-shift-backspace"), TRASH, k.error)
                .relative()
                .hover(|s| s.bg(color(k.hover)))
                .on_click(cx.listener(|v, _, window, cx| v.ask_discard(window, cx)))
                .child(keep_bounds(move |b| t.trash.set(Some(b)))),
        );
    }
    // Pressed while a screenshot is attached: then it takes it off.
    if mac {
        let on = c.shot.is_some();
        row = row.child(
            icon_button("camera", "Attach screenshot", tip("Attach screenshot", "cmd-shift-s"), CAMERA, &k)
                .when(on, |b| b.bg(color(k.pressed)))
                .when(!on, |b| b.hover(|s| s.bg(color(k.hover))))
                .on_click(cx.listener(|v, _, _, _| v.ctl().toggle_shot())),
        );
    }
    row = row
        .child(
            icon_button("picture", "Attach picture", tip("Attach picture", "cmd-shift-a"), PICTURE, &k)
                .hover(|s| s.bg(color(k.hover)))
                // Task 14 answers it.
                .on_click(|_, window, cx| window.dispatch_action(Box::new(keys::AttachPicture), cx)),
        )
        .child(
            text_button("aa", "Bold and italic", "Bold / italic", "Aa", &k)
                .when(view.format_bar(), |b| b.bg(color(k.pressed)))
                .when(!view.format_bar(), |b| b.hover(|s| s.bg(color(k.hover))))
                .on_click(cx.listener(|v, _, _, cx| v.toggle_format_bar(cx))),
        );
    if c.can_restore_new_note() {
        row = row.child(
            icon_button("restore", "Restore draft", tip("Restore last draft", "cmd-z"), UNDO, &k)
                .hover(|s| s.bg(color(k.hover)))
                .on_click(cx.listener(|v, _, window, cx| v.restore(window, cx))),
        );
    }
    row = row.child(line_slot(view, &c, &k, cx)).child(
        text_button("close", "Close", tip("Close", "escape"), "×", &k)
            .hover(|s| s.bg(color(k.hover)))
            .on_click(cx.listener(|v, _, _, _| v.close())),
    );
    if let Some(save) = route::save_button(ctl.top()) {
        let name = save.label();
        let on = c.can_save();
        let button = text_button("save", name, tip(name, "cmd-enter"), format!("✓ {name}"), &k).bg(color(k.accent));
        row = row.child(match on {
            true => button.on_click(cx.listener(|v, _, window, cx| v.save(&keys::Save, window, cx))),
            false => button.opacity(0.4),
        });
    }
    let bar = view.format_bar().then(|| {
        div()
            .flex_none()
            .h(px(FORMAT_BAR_H as f32))
            .pt(px(4.))
            .flex()
            .gap(px(GAP))
            .child(
                text_button("bold", "Bold", tip("Bold", "cmd-b"), "B", &k)
                    .font_weight(gpui::FontWeight::BOLD)
                    .hover(|s| s.bg(color(k.hover)))
                    .on_click(cx.listener(|v, _, window, cx| v.wrap("**", window, cx))),
            )
            .child(
                text_button("italic", "Italic", tip("Italic", "cmd-i"), "I", &k)
                    .italic()
                    .hover(|s| s.bg(color(k.hover)))
                    .on_click(cx.listener(|v, _, window, cx| v.wrap("*", window, cx))),
            )
    });
    div().flex_none().flex().flex_col().children(bar).child(row)
}

/// Between the left buttons and Close: the line, cut with "…" when it doesn't fit, and its button. A cut line is a button
/// named by the whole line, which opens the bubble. The mark sits on the slot's middle when it is the footer's.
fn line_slot(view: &PanelView, c: &Compose, k: &Tokens, cx: &mut Context<PanelView>) -> Div {
    let (me, m) = (cx.weak_entity(), view.measured().clone());
    let mut slot = div().flex_1().min_w_0().h_full().flex().items_center().pl(px(4.)).gap(px(GAP));
    if let Some(line) = c.line() {
        // The line is one row.
        let shown = SharedString::from(line.replace('\n', " "));
        let full = c.line_full().unwrap_or_default();
        let whole = full == line;
        let (m2, me2, measured) = (m.clone(), me.clone(), shown.clone());
        let measure = canvas(
            move |bounds, window, cx| {
                let style = window.text_style();
                let size = style.font_size.to_pixels(window.rem_size());
                let run = style.to_run(measured.len());
                let natural = window.text_system().shape_line(measured.clone(), size, &[run], None).width;
                let cut = !whole || bounds.size.width + px(0.5) < natural;
                m2.line.set(Some(bounds));
                if m2.cut.replace(cut) != cut {
                    redraw(&me2, cx);
                }
            },
            |_, _, _, _| {},
        );
        let text = div()
            .id("line")
            .relative()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(LINE_PX))
            .text_color(color(if c.line_is_error() { k.error } else { k.dim }))
            .child(shown.clone())
            .child(measure.absolute().top_0().left_0().size_full());
        slot = slot.child(match m.cut.get() {
            true => text
                .role(Role::Button)
                .named(full)
                .cursor_pointer()
                .on_click(cx.listener(|v, _, window, cx| v.toggle_bubble(window, cx))),
            false => text.role(Role::Label).named(shown),
        });
        let at = m.clone();
        m.button.set(None);
        if let Some(action) = c.line_button() {
            slot = slot.child(
                div()
                    .id("line-button")
                    .relative()
                    .role(Role::Button)
                    .named(action.label())
                    .flex_none()
                    .h(px(20.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(RADIUS_PX - 2.))
                    .bg(color(k.row_hover))
                    .hover(|s| s.bg(color(k.hover)))
                    .active(|s| s.bg(color(k.pressed)))
                    .text_size(px(LINE_PX))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .on_click(cx.listener(|v, _, window, cx| v.line_button(window, cx)))
                    .child(action.label())
                    .child(keep_bounds(move |b| at.button.set(Some(b)))),
            );
        }
    } else {
        m.cut.set(false);
        m.line.set(None);
        m.button.set(None);
    }
    let footer_mark = cx.global::<SettingsGlobal>().0.mark_place == MarkPlace::Footer;
    let (w, slot_at) = (MARK_H * 62. / 72., m.slot.get());
    // On the card's middle, hidden rather than over a button when the slot is too narrow for it.
    let left = slot_at.map(|s| (px(PANEL_W / 2. - w / 2.) - s.left(), s));
    let fits = left.filter(|(l, s)| *l >= px(4.) && *l + px(w + 4.) <= s.size.width);
    if let Some((l, s)) = fits.filter(|_| footer_mark) {
        let dark = cx.global::<ThemeGlobal>().tokens.dark();
        slot = slot.child(mark(dark).absolute().left(l).top((s.size.height - px(MARK_H)) / 2.));
    }
    let measure = canvas(
        move |bounds, _, cx| {
            if m.slot.replace(Some(bounds)) != Some(bounds) {
                redraw(&me, cx);
            }
        },
        |_, _, _, _| {},
    );
    slot.relative().child(measure.absolute().top_0().left_0().size_full())
}

/// The view draws again, once the frame being drawn is done.
fn redraw(view: &WeakEntity<PanelView>, cx: &mut App) {
    let view = view.clone();
    cx.defer(move |cx| {
        let _ = view.update(cx, |_, cx| cx.notify());
    });
}

/// The mark at the card's top right, where the setting puts it there: as the Slint app places it, beside the padding.
pub fn corner_mark(cx: &App) -> Option<Div> {
    if cx.global::<SettingsGlobal>().0.mark_place != MarkPlace::Corner {
        return None;
    }
    let (w, border) = (MARK_H * 62. / 72., 1.);
    let left = PANEL_W - PAD as f32 - w * 58.2 / 62. - border;
    let top = (PAD_TOP as f32 - MARK_H) / 2. + MARK_H / 144. - border;
    Some(mark(cx.global::<ThemeGlobal>().tokens.dark()).absolute().left(px(left)).top(px(top)))
}

/// The faint N: decorative, so in no accessibility tree. Its strokes and its dot are drawn apart, each in its own
/// color from the brand file for the card's polarity (`dark`: the light strokes).
fn mark(dark: bool) -> Div {
    let l = &marks()[usize::from(dark)];
    div()
        .debug_selector(move || if dark { "mark-dark" } else { "mark-light" }.into())
        .w(px(MARK_H * 62. / 72.))
        .h(px(MARK_H))
        .opacity(0.3)
        .child(svg().data(&l.strokes).absolute().size_full().text_color(color(l.stroke)))
        .child(svg().data(&l.dot).absolute().size_full().text_color(color(l.dot_color)))
}

/// A brand mark file as GPUI draws SVGs, each in one color: its strokes (the dot taken out) and its dot (the strokes
/// taken out), with the file's colors.
struct Layers {
    strokes: Vec<u8>,
    dot: Vec<u8>,
    stroke: Rgba,
    dot_color: Rgba,
}

/// The light card's mark, then the dark card's.
fn marks() -> &'static [Layers; 2] {
    static MARKS: OnceLock<[Layers; 2]> = OnceLock::new();
    MARKS.get_or_init(|| {
        [include_str!("../../../notrino/ui/brand/mark-light.svg"), include_str!("../../../notrino/ui/brand/mark-dark.svg")]
            .map(layers)
    })
}

fn layers(svg: &str) -> Layers {
    let span = |open: &str, close: &str| {
        let at = svg.find(open).expect("the mark file's parts");
        at..at + svg[at..].find(close).expect("the mark file's parts") + close.len()
    };
    let (group, circle) = (span("<g ", "</g>"), span("<circle", "/>"));
    let without = |r: std::ops::Range<usize>| [&svg[..r.start], &svg[r.end..]].concat().into_bytes();
    let hex = |part: &str, attr: &str| {
        let at = part.find(attr).expect("the mark file's colors") + attr.len();
        Rgba::hex(&part[at..at + 7]).expect("the mark file's colors")
    };
    Layers {
        stroke: hex(&svg[group.clone()], "stroke=\""),
        dot_color: hex(&svg[circle.clone()], "fill=\""),
        strokes: without(circle),
        dot: without(group),
    }
}

const SEARCH: &[u8] = include_bytes!("../../../notrino/ui/icons/search.svg");
const HISTORY: &[u8] = include_bytes!("../../../notrino/ui/icons/history.svg");
const BROWSE: &[u8] = include_bytes!("../../../notrino/ui/icons/browse.svg");
const CAMERA: &[u8] = include_bytes!("../../../notrino/ui/icons/camera.svg");
const PICTURE: &[u8] = include_bytes!("../../../notrino/ui/icons/picture.svg");
const UNDO: &[u8] = include_bytes!("../../../notrino/ui/icons/undo.svg");
const TRASH: &[u8] = include_bytes!("../../../notrino/ui/icons/trash.svg");

/// A footer button, empty: a screen reader's `name` for it, its `tip`. A press keeps the keyboard where it is (the card
/// sees to that).
fn button(id: &'static str, name: impl Into<SharedString>, tip: impl Into<SharedString>) -> Stateful<Div> {
    let tip = tip.into();
    div()
        .id(id)
        .role(Role::Button)
        .named(name)
        .flex_none()
        .h_full()
        .px(px(8.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(RADIUS_PX))
        .tooltip(move |_, cx| tip_view(tip.clone(), cx))
}

/// A button with an icon (the Slint app's icons, in the text's color), a little below the middle as the Slint app
/// draws it.
fn icon_button(id: &'static str, name: &str, tip: String, icon: &'static [u8], k: &Tokens) -> Stateful<Div> {
    inked_icon_button(id, name, tip, icon, k.fg)
}

/// `icon_button`, its icon in `ink`.
fn inked_icon_button(id: &'static str, name: &str, tip: String, icon: &'static [u8], ink: Rgba) -> Stateful<Div> {
    button(id, name.to_string(), tip).pt(px(2.5)).child(svg().data(icon).size(px(ICON)).text_color(color(ink)))
}

fn text_button(id: &'static str, name: &str, tip: impl Into<SharedString>, text: impl Into<SharedString>, k: &Tokens) -> Stateful<Div> {
    button(id, name.to_string(), tip).text_color(color(k.fg)).child(text.into())
}

/// A button's tip, as the Slint app's: 12 px on the tip color, in a hairline.
struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let k = cx.global::<ThemeGlobal>().tokens;
        div()
            .h(px(22.))
            .px(px(8.))
            .flex()
            .items_center()
            .bg(color(k.tip_bg))
            .border_1()
            .border_color(color(k.tip_border))
            .rounded(px(5.))
            .font_family(cx.global::<Fonts>().ui.clone())
            .text_size(px(LINE_PX))
            .text_color(color(k.fg))
            .child(self.0.clone())
    }
}

pub(super) fn tip_view(text: SharedString, cx: &mut App) -> AnyView {
    cx.new(|_| Tip(text)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(items: &[Item]) -> Vec<String> {
        super::super::menu::labels(items).into_iter().flatten().collect()
    }

    fn enabled(items: &[Item], label: &str) -> bool {
        items.iter().any(|i| matches!(i, Item::Row { label: l, enabled: true, .. } if l == label))
    }

    #[test]
    fn the_menu_lists_its_rows_and_turns_off_what_cant_run() {
        let mut c = Compose::default();
        let mac = menu_items(&c, Top::Compose, true);
        let rows = ["Recent notes ⌥↑", "Restore draft ⌥⌘Z", "New note ⌘N", "Auto-screenshot", "Browse notes ⇧⌘B", "Settings… ⌘,"];
        assert_eq!(labels(&mac), rows);
        assert!(matches!(mac[4], Item::Separator), "before Browse");
        assert!(!enabled(&mac, "Recent notes ⌥↑") && !enabled(&mac, "Browse notes ⇧⌘B"));
        assert!(!enabled(&mac, "Restore draft ⌥⌘Z"), "no drafts");
        assert!(enabled(&mac, "New note ⌘N") && enabled(&mac, "Settings… ⌘,") && enabled(&mac, "Auto-screenshot"));
        c.has_drafts = true;
        assert!(!enabled(&menu_items(&c, Top::Compose, true), "Restore draft ⌥⌘Z"), "only a note's draft");
        c.has_new_note_drafts = true;
        assert!(enabled(&menu_items(&c, Top::Compose, true), "Restore draft ⌥⌘Z"));
        let other = labels(&menu_items(&c, Top::Compose, false));
        assert!(!other.iter().any(|l| l == "Auto-screenshot"), "{other:?}");
        assert!(other.contains(&"Recent notes Alt+↑".to_string()) && other.contains(&"New note Ctrl+N".to_string()), "{other:?}");
    }

    /// Above ⋯ with 4 px between, or below when the screen has no room above for the menu's guessed height.
    #[test]
    fn the_menu_opens_above_its_button_or_below_without_room() {
        use gpui::{bounds, size};
        let items = menu_items(&Compose::default(), Top::Compose, true);
        let h = 10. + 6. * 22. + 11.;
        let button = bounds(point(px(150.), px(500.)), size(px(28.), px(27.)));
        assert_eq!(menu_at(&items, button, px(h + 4.)), point(px(150.), px(500. - 4. - h)));
        assert_eq!(menu_at(&items, button, px(h + 3.)), point(px(150.), px(527. + 4.)));
    }

    /// Each brand file's colors go with its own shapes: the strokes in one, the dot in another.
    #[test]
    fn the_mark_keeps_the_brand_files_colors() {
        let [light, dark] = marks();
        assert_eq!((dark.stroke.to_hex(), dark.dot_color.to_hex()), ("#ece8df".into(), "#e9a23b".into()));
        assert_eq!((light.stroke.to_hex(), light.dot_color.to_hex()), ("#1e2126".into(), "#c26a12".into()));
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();
        assert!(!text(&dark.strokes).contains("<circle") && text(&dark.strokes).contains("<path"));
        assert!(text(&dark.dot).contains("<circle") && !text(&dark.dot).contains("<path"));
    }
}

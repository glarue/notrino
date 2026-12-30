//! The test rig: what the Slint app's test backend gave its UI tests. Open a view in GPUI's test platform, send keys
//! and text, find an element by its accessible name, click it and read its text.
//!
//! Roles, labels and values come from GPUI's accessibility tree (`Window::debug_a11y_tree_json`). Bounds can't: GPUI
//! 0.3.0's tree JSON has none, and its test platform keeps the tree's own to itself. `Named::named` gives an element
//! its label as its debug selector too, where `VisualTestContext::debug_bounds` finds where it was drawn. Elements that
//! repeat a label are told apart by their key (`Named::named_at`; `bounds_at`, `click_at`). An element named another
//! way has no bounds, and `click` can't reach it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Display;
use std::rc::Rc;

use gpui::{AppContext as _, Bounds, Context, Entity, EntityInputHandler as _, Modifiers, Pixels, Render, TestAppContext};
use gpui::{VisualTestContext, Window};
use gpui_component::input::TextareaState;
use gpui_component::Root;
use serde_json::Value;

/// One element of a window's accessibility tree.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub role: String,
    /// Empty when it has none.
    pub label: String,
    pub value: Option<String>,
    /// Where it was drawn, when it carries its label as its debug selector (`Named::named`). `None` for one named by
    /// `Named::named_at`: ask `bounds_at`.
    pub bounds: Option<Bounds<Pixels>>,
}

/// Opens `build`'s view in a window of GPUI's test platform (no real window), inside gpui-component's `Root`, with
/// the library initialized, the app's globals at their defaults, the shared code's loop on GPUI's (`ui_loop`, on the
/// test's clock) and accessibility on.
pub fn open<V: Render + 'static>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
) -> (Entity<V>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui_loop::install(cx);
        crate::settings::install(cx, Default::default());
        cx.set_global(crate::settings::MotionGlobal(Default::default()));
        crate::fonts::install(cx);
        let dark = crate::theme::system_dark(cx);
        crate::theme::install(cx, &Default::default(), dark);
    });
    let made = Rc::new(RefCell::new(None));
    let m = made.clone();
    let window = cx.add_window(move |window, cx| {
        let view = cx.new(|cx| build(window, cx));
        *m.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = made.borrow_mut().take().expect("the window built the view");
    let cx = VisualTestContext::from_window(*window, cx).into_mut();
    // A screen reader connects: GPUI builds the tree from the next frame on.
    cx.simulate_accessibility_activation();
    cx.run_until_parked();
    (view, cx)
}

/// Keystrokes in GPUI's form ("cmd-enter", "escape", "a b c").
pub fn keys(cx: &mut VisualTestContext, strokes: &str) {
    cx.simulate_keystrokes(strokes);
}

/// Text through the input handler, as typing sends it.
pub fn type_text(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
}

/// An input method shows `text` as the text being composed, in place of what it was composing before.
pub fn mark_text(cx: &mut VisualTestContext, field: &Entity<TextareaState>, text: &str) {
    cx.update(|window, cx| field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, text, None, window, cx)));
    cx.run_until_parked();
}

/// An input method commits `text` in place of what it was composing.
pub fn commit_text(cx: &mut VisualTestContext, field: &Entity<TextareaState>, text: &str) {
    cx.update(|window, cx| field.update(cx, |f, cx| f.replace_text_in_range(None, text, window, cx)));
    cx.run_until_parked();
}

/// The window's next frame comes round: what waited for it runs. (GPUI's test platform draws a changed window at once,
/// and asks for no frame.)
pub fn next_frame(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
}

/// Draws the window: its tree and its bounds are the last frame's.
fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// The window's accessibility tree, in document order.
pub fn tree(cx: &mut VisualTestContext) -> Vec<Found> {
    draw(cx);
    let json = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("the window has an accessibility tree (`open` turns accessibility on)");
    let doc: Value = serde_json::from_str(&json).expect("GPUI's tree is JSON");
    let mut found = Vec::new();
    if let Some(root) = doc["root"].as_str() {
        walk(&doc["nodes"], root, &mut found);
    }
    for f in &mut found {
        if !f.label.is_empty() {
            f.bounds = cx.debug_bounds(selector(&f.label));
        }
    }
    found
}

/// Pushes the node `id` and then its children, depth first: document order.
fn walk(nodes: &Value, id: &str, found: &mut Vec<Found>) {
    let node = &nodes[id];
    let aria = &node["aria"];
    let text = |key: &str| aria[key].as_str().map(str::to_string);
    found.push(Found {
        role: text("role").unwrap_or_default(),
        label: text("label").unwrap_or_default(),
        value: text("value"),
        bounds: None,
    });
    for child in node["children"].as_array().into_iter().flatten() {
        if let Some(child) = child.as_str() {
            walk(nodes, child, found);
        }
    }
}

/// `label` as the `&'static str` GPUI's `debug_bounds` takes: each label is leaked once per test thread.
fn selector(label: &str) -> &'static str {
    thread_local! {
        static LABELS: RefCell<HashSet<&'static str>> = RefCell::default();
    }
    LABELS.with(|labels| {
        let mut labels = labels.borrow_mut();
        if let Some(&kept) = labels.get(label) {
            return kept;
        }
        let kept: &'static str = Box::leak(label.into());
        labels.insert(kept);
        kept
    })
}

/// The first element whose accessible label is exactly `name`.
pub fn find(cx: &mut VisualTestContext, name: &str) -> Option<Found> {
    tree(cx).into_iter().find(|f| f.label == name)
}

/// Every element whose accessible label is exactly `name`, in document order.
pub fn find_all(cx: &mut VisualTestContext, name: &str) -> Vec<Found> {
    tree(cx).into_iter().filter(|f| f.label == name).collect()
}

/// Where the element that `Named::named_at` gave `name` and `key` was drawn.
pub fn bounds_at(cx: &mut VisualTestContext, name: &str, key: impl Display) -> Option<Bounds<Pixels>> {
    draw(cx);
    cx.debug_bounds(selector(&format!("{name}#{key}")))
}

/// Clicks the middle of the element named `name`. Panics, printing `tree`, when there is none.
pub fn click(cx: &mut VisualTestContext, name: &str) {
    let Some(bounds) = find(cx, name).and_then(|f| f.bounds) else {
        panic!("no element named {name:?} with bounds (`Named::named` gives them); the tree: {:#?}", tree(cx));
    };
    cx.simulate_click(bounds.center(), Modifiers::none());
}

/// Clicks the middle of the element that `Named::named_at` gave `name` and `key`. Panics, printing `tree`, when there
/// is none.
pub fn click_at(cx: &mut VisualTestContext, name: &str, key: impl Display) {
    let Some(bounds) = bounds_at(cx, name, &key) else {
        panic!("no element named {name:?} with the key {key} (`Named::named_at` gives it); the tree: {:#?}", tree(cx));
    };
    cx.simulate_click(bounds.center(), Modifiers::none());
}

/// The value of the element named `name` (a field's text), or its label when it has no value.
pub fn text_of(cx: &mut VisualTestContext, name: &str) -> Option<String> {
    find(cx, name).map(|f| f.value.unwrap_or(f.label))
}

/// The elements with `role` (accesskit's name: "Button", "MultilineTextInput").
pub fn by_role(cx: &mut VisualTestContext, role: &str) -> Vec<Found> {
    tree(cx).into_iter().filter(|f| f.role == role).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Named;
    use gpui::{div, prelude::*, px, Role};
    use gpui_component::input::{InputEvent, Textarea, TextareaState};
    use std::cell::Cell;

    /// A button that counts its clicks, and a field.
    struct Fixture {
        clicks: usize,
        field: Entity<TextareaState>,
    }

    impl Fixture {
        fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
            Self { clicks: 0, field: cx.new(|cx| TextareaState::new(window, cx)) }
        }
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(
                    div()
                        .id("close")
                        .role(Role::Button)
                        .named("Close")
                        .w(px(40.))
                        .h(px(20.))
                        .on_click(cx.listener(|this, _, _, _| this.clicks += 1))
                        .child("x"),
                )
                .child(Textarea::new(&self.field).aria_label("Note"))
        }
    }

    #[gpui::test]
    fn the_rig_finds_an_element_by_its_accessible_name_and_clicks_it(cx: &mut TestAppContext) {
        let (fixture, cx) = open(cx, Fixture::new);
        let close = find(cx, "Close").expect("Close is in the tree");
        assert_eq!(close.role, "Button");
        let bounds = close.bounds.expect("Close has bounds");
        assert!(!bounds.is_empty(), "{bounds:?}");
        click(cx, "Close");
        click(cx, "Close");
        assert_eq!(fixture.read_with(cx, |f, _| f.clicks), 2);
    }

    #[gpui::test]
    fn the_rig_types_into_the_focused_field_and_reads_it_back(cx: &mut TestAppContext) {
        let (fixture, cx) = open(cx, Fixture::new);
        let field = fixture.read_with(cx, |f, _| f.field.clone());
        cx.update(|window, cx| field.update(cx, |f, cx| f.focus(window, cx)));
        type_text(cx, "hello");
        assert_eq!(by_role(cx, "MultilineTextInput")[0].value.as_deref(), Some("hello"));
        keys(cx, "backspace");
        assert_eq!(text_of(cx, "Note").as_deref(), Some("hell"));
    }

    #[gpui::test]
    fn an_element_that_is_not_there_is_none(cx: &mut TestAppContext) {
        let (_, cx) = open(cx, Fixture::new);
        assert_eq!(find(cx, "Save"), None);
        assert!(!tree(cx).is_empty());
    }

    /// Two buttons with one label, counting their clicks, and an element whose label is made at run time.
    #[derive(Default)]
    struct Repeated {
        clicks: [usize; 2],
    }

    impl Render for Repeated {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .children((0..2).map(|i| {
                    div()
                        .id(("remove", i))
                        .role(Role::Button)
                        .named_at("Remove picture", i)
                        .w(px(40.))
                        .h(px(20.))
                        .on_click(cx.listener(move |this, _, _, _| this.clicks[i] += 1))
                        .child("x")
                }))
                .child(div().id("picture").role(Role::ListItem).named(format!("Picture {}", "a.png")).w(px(40.)).h(px(20.)))
        }
    }

    #[gpui::test]
    fn two_elements_with_one_label_are_found_and_clicked_apart(cx: &mut TestAppContext) {
        let (view, cx) = open(cx, |_, _| Repeated::default());
        assert_eq!(find_all(cx, "Remove picture").len(), 2);
        click_at(cx, "Remove picture", 1);
        assert_eq!(view.read_with(cx, |v, _| v.clicks), [0, 1]);
    }

    #[gpui::test]
    fn a_label_made_at_run_time_names_its_element(cx: &mut TestAppContext) {
        let (_, cx) = open(cx, |_, _| Repeated::default());
        let picture = find(cx, "Picture a.png").expect("the picture is in the tree");
        let bounds = picture.bounds.expect("it has bounds");
        assert!(!bounds.is_empty(), "{bounds:?}");
    }

    /// The trap: the field holds half-composed text and says nothing. Whatever reads its value must leave out the
    /// marked text, and whatever waits for a change hears of it only once it is committed.
    #[gpui::test]
    fn marked_text_is_in_the_field_and_raises_no_change(cx: &mut TestAppContext) {
        let (fixture, cx) = open(cx, Fixture::new);
        let field = fixture.read_with(cx, |f, _| f.field.clone());
        let changes = Rc::new(Cell::new(0));
        let c = changes.clone();
        let _watch = cx.update(|_, cx| {
            cx.subscribe(&field, move |_, ev: &InputEvent, _| {
                if matches!(ev, InputEvent::Change) {
                    c.set(c.get() + 1);
                }
            })
        });
        cx.update(|window, cx| field.update(cx, |f, cx| f.focus(window, cx)));
        let now = |cx: &mut VisualTestContext| field.read_with(cx, |f, _| (f.value().to_string(), f.is_composing()));
        mark_text(cx, &field, "にほ");
        assert_eq!(now(cx), ("にほ".to_string(), true));
        assert_eq!(changes.get(), 0);
        commit_text(cx, &field, "日本");
        assert_eq!(now(cx), ("日本".to_string(), false));
        assert_eq!(changes.get(), 1);
    }
}

//! The panel's view: the card, the probe field, Close, and the resize probe with its button. Its inputs go to the shell through
//! `raise`; its native window calls go through `dispatch::defer_native`, outside any GPUI update.
use std::rc::Rc;
use std::time::Duration;

use gpui::{actions, canvas, div, prelude::*, px, relative, App, Context, Entity, Focusable, KeyBinding, Role, Subscription, Window};
use gpui_component::input::{self, InputEvent, Textarea, TextareaState};
use notrino_app::shell::Input;
use notrino_app::trace;

use super::frames::{self, Frames};
use super::ops::PanelOps;
use super::{probe, CARD_RADIUS, PROBE_GROW};
use crate::fonts::Fonts;
use crate::theme::{color, ThemeGlobal, FONT_PX, RADIUS_PX};
use crate::{dispatch, ui_loop, Named};

actions!(panel, [Dismiss, QuitApp, ResizeProbe]);

/// The view's key context.
const CONTEXT: &str = "NotrinoPanel";
const CARD_PADDING: f32 = 16.0;
const CLOSE_PX: f32 = 20.0;
const PROBE_LABEL_PX: f32 = 11.0;
/// How long after its ask the probe judges the resize.
const PROBE_SETTLE: Duration = Duration::from_millis(250);

/// The panel's keys, bound once, after `gpui_component::init`. Escape in the view's context: the field's own Escape
/// (context "Input", deeper) goes first and lets the key go on when it has nothing to do; then this one raises
/// `Input::Esc`.
pub fn bind_keys(cx: &mut App) {
    #[cfg(target_os = "macos")]
    let (quit, probe) = ("cmd-q", "cmd-shift-g");
    #[cfg(not(target_os = "macos"))]
    let (quit, probe) = ("ctrl-q", "ctrl-shift-g");
    cx.bind_keys([
        KeyBinding::new("escape", Dismiss, Some(CONTEXT)),
        KeyBinding::new(quit, QuitApp, Some(CONTEXT)),
        KeyBinding::new(probe, ResizeProbe, Some(CONTEXT)),
    ]);
}

pub struct PanelView {
    /// Where the view's inputs go: the shell's queue.
    raise: Rc<dyn Fn(Input)>,
    field: Entity<TextareaState>,
    /// The panel's window, for the probe (`set_ops`): the shell host's own.
    ops: Option<Rc<dyn PanelOps>>,
    frames: Rc<Frames>,
    /// The probe's band is drawn above the field.
    grown: bool,
    /// The last probe press asked for the tall window; the next asks for the other.
    asked_tall: bool,
    _subscriptions: Vec<Subscription>,
}

impl PanelView {
    pub fn new(raise: Rc<dyn Fn(Input)>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| TextareaState::new(window, cx));
        let _subscriptions = vec![
            cx.subscribe_in(&field, window, Self::on_field),
            // The caret blinks only while the window is active: hidden, the panel keeps no timer.
            cx.observe_window_activation(window, |this, window, cx| {
                crate::theme::set_carets_blink(cx, window.is_window_active());
                this.note_focus(window, cx);
            }),
            cx.observe_global::<ThemeGlobal>(|_, cx| cx.notify()),
        ];
        PanelView { raise, field, ops: None, frames: Rc::default(), grown: false, asked_tall: false, _subscriptions }
    }

    /// The window the probe resizes.
    pub fn set_ops(&mut self, ops: Rc<dyn PanelOps>) {
        self.ops = Some(ops);
    }

    /// Kept for the view's life (the window's): `panel::open` keeps the system light/dark observer here.
    pub(super) fn keep(&mut self, s: Subscription) {
        self._subscriptions.push(s);
    }

    /// A new show: the field is emptied, at the panel's base height.
    pub fn fresh_show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| f.set_value("", window, cx));
        self.grown = false;
        self.asked_tall = false;
        self.frames.new_show();
        cx.notify();
    }

    /// Gives the field GPUI's focus (and starts its caret, which blinks once the window is active).
    pub fn focus_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| f.focus(window, cx));
        self.note_focus(window, cx);
    }

    /// `focused`, once per show, when the window is active and the field has GPUI's focus; then a frame for `frame`.
    fn note_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if frames::on() && window.is_window_active() && self.field.focus_handle(cx).is_focused(window) && self.frames.focused() {
            cx.notify();
        }
    }

    fn on_field(&mut self, _: &Entity<TextareaState>, ev: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            InputEvent::Change if frames::on() => {
                let text = self.field.read(cx).value();
                self.frames.edited(&text);
            }
            InputEvent::Focus => self.note_focus(window, cx),
            _ => {}
        }
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::Esc);
    }

    fn quit(&mut self, _: &QuitApp, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::Quit);
    }

    /// Resize first, content second: the window is asked to grow by `PROBE_GROW` upward (or to shrink back), outside
    /// this update; only when that call returns is the band drawn (or taken away). 250 ms after the ask, the trace
    /// gets `resize_probe` with `probe::judge`'s verdict on the frames painted meanwhile.
    fn probe(&mut self, _: &ResizeProbe, _: &mut Window, cx: &mut Context<Self>) {
        let Some(ops) = self.ops.clone() else { return };
        self.asked_tall = !self.asked_tall;
        let tall = self.asked_tall;
        let (view, frames) = (cx.weak_entity(), self.frames.clone());
        let mut app = cx.to_async();
        dispatch::defer_native(move || {
            let asked = probe::step(ops.frame(), tall);
            let paints = frames::on().then(|| frames.listen());
            ops.resize(asked);
            let drawn = view.update(&mut app, |v, cx| {
                v.grown = tall;
                cx.notify();
            });
            let (Ok(()), Some(paints)) = (drawn, paints) else { return };
            ui_loop::ui().once(
                PROBE_SETTLE,
                Box::new(move || {
                    let at = ops.frame();
                    let v = probe::judge((asked.w, asked.h), (at.w, at.h), &paints.borrow());
                    trace::log_with("resize_probe", || {
                        serde_json::json!({
                            "asked": v.asked,
                            "window": v.window,
                            "first_paint": v.first_paint,
                            "stale_paints": v.stale_paints,
                            "clean": v.clean,
                        })
                    });
                }),
            );
        });
    }
}

/// The field's right-click menu: the system's own (gpui-component's native menu), with the edit items.
fn edit_menu(menu: gpui_component::native_menu::NativeMenu) -> gpui_component::native_menu::NativeMenu {
    menu.menu("Cut", Box::new(input::Cut))
        .menu("Copy", Box::new(input::Copy))
        .menu("Paste", Box::new(input::Paste))
        .separator()
        .menu("Select All", Box::new(input::SelectAll))
}

impl Render for PanelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeGlobal>();
        let k = theme.tokens.see_through(theme.card_alpha);
        let ui_font = cx.global::<Fonts>().ui.clone();
        let frames = self.frames.clone();
        // No accessible label: the Slint app's editor has none.
        let field = Textarea::new(&self.field)
            .appearance(false)
            .h(relative(1.))
            .context_menu(|menu, _, _| edit_menu(menu))
            .font_family(ui_font.clone())
            .text_size(px(FONT_PX))
            .text_color(color(k.fg));
        // The card fills the window: corners, a 1 px edge (on Windows the panel's only one), padding.
        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::probe))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(color(k.card))
            .rounded(px(CARD_RADIUS))
            .border_1()
            .border_color(color(k.card_border))
            .p(px(CARD_PADDING))
            .font_family(ui_font)
            .text_size(px(FONT_PX))
            .text_color(color(k.fg))
            // The probe's band, in the room the tall window made above the field.
            .when(self.grown, |card| {
                card.child(
                    div()
                        .flex_none()
                        .h(px(PROBE_GROW as f32))
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_b_1()
                        .border_color(color(k.hairline))
                        .text_color(color(k.dim))
                        .child("room"),
                )
            })
            .child(div().flex_1().min_h_0().child(field))
            .child(
                div()
                    .id("close")
                    .role(Role::Button)
                    .named("Close")
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .size(px(CLOSE_PX))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS_PX))
                    .text_color(color(k.dim))
                    .hover(|s| s.bg(color(k.hover)))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, _| (this.raise)(Input::Close)))
                    .child("×"),
            )
            // The resize probe's button, for when another app holds its key. Bottom right: the window grows upward, so
            // it stays under the pointer.
            .child(
                div()
                    .id("resize-probe")
                    .role(Role::Button)
                    .named("Resize probe")
                    .absolute()
                    .bottom(px(6.))
                    .right(px(6.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(RADIUS_PX))
                    .border_1()
                    .border_color(color(k.hairline))
                    .text_size(px(PROBE_LABEL_PX))
                    .text_color(color(k.dim))
                    .hover(|s| s.bg(color(k.hover)))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| this.probe(&ResizeProbe, window, cx)))
                    .child("Resize probe"),
            )
            // The frame events: painted last in every frame.
            .child(canvas(|_, _, _| (), move |_, _, window, cx| frames.painted(window.viewport_size(), cx)).absolute().size_0())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testrig::{self, by_role, click, find, keys, type_text};
    use gpui::{AsyncApp, TestAppContext, VisualTestContext, WeakEntity};
    use notrino_app::placement::Rect;
    use notrino_app::platform::Backdrop;
    use notrino_app::window::DockPolicy;
    use std::cell::{Cell, RefCell};

    type Raised = Rc<RefCell<Vec<Input>>>;

    /// The panel's view on the rig, its inputs raised into a list.
    fn panel(cx: &mut TestAppContext) -> (Entity<PanelView>, &mut VisualTestContext, Raised) {
        let raised = Raised::default();
        let r = raised.clone();
        let (view, cx) = testrig::open(cx, move |window, cx| {
            bind_keys(cx);
            PanelView::new(Rc::new(move |i| r.borrow_mut().push(i)), window, cx)
        });
        (view, cx, raised)
    }

    /// What the shell host's show asks: `fresh_show`, then `focus_field`.
    fn show(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.fresh_show(window, cx);
                v.focus_field(window, cx);
            })
        });
        cx.run_until_parked();
    }

    fn field_text(cx: &mut VisualTestContext) -> String {
        let fields = by_role(cx, "MultilineTextInput");
        assert_eq!(fields.len(), 1, "{fields:?}");
        fields[0].value.clone().unwrap_or_default()
    }

    /// The events this test's thread logged since it last took them, of kind `ev`.
    fn logged(ev: &str) -> Vec<serde_json::Value> {
        trace::take_logged_by(std::thread::current().id()).into_iter().filter(|e| e["ev"] == ev).collect()
    }

    const QUIT: &str = if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" };
    const PROBE: &str = if cfg!(target_os = "macos") { "cmd-shift-g" } else { "ctrl-shift-g" };

    #[gpui::test]
    fn the_panel_has_a_close_button_and_an_unlabeled_field(cx: &mut TestAppContext) {
        let (_, cx, _) = panel(cx);
        let close = find(cx, "Close").expect("Close is in the tree");
        assert_eq!(close.role, "Button");
        let fields = by_role(cx, "MultilineTextInput");
        assert_eq!(fields.len(), 1, "{fields:?}");
        assert_eq!(fields[0].label, "");
    }

    #[gpui::test]
    fn typing_right_after_a_show_reaches_the_field(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "abc");
        assert_eq!(field_text(cx), "abc");
        show(&view, cx);
        assert_eq!(field_text(cx), "");
        type_text(cx, "d");
        assert_eq!(field_text(cx), "d");
    }

    #[gpui::test]
    fn escape_close_and_quit_raise_their_inputs(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        keys(cx, "escape");
        click(cx, "Close");
        keys(cx, QUIT);
        assert_eq!(*raised.borrow(), [Input::Esc, Input::Close, Input::Quit]);
    }

    #[gpui::test]
    fn an_edit_is_traced_with_its_length_in_characters(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        logged("text");
        type_text(cx, "héllo");
        cx.run_until_parked();
        // The rig types a character at a time, each an edit; the last is the whole word: 5 characters (6 bytes).
        let lens: Vec<_> = logged("text").iter().map(|e| e["len"].as_u64()).collect();
        assert_eq!(lens.last(), Some(&Some(5)), "{lens:?}");
        assert_eq!(lens, [1, 2, 3, 4, 5].map(Some));
    }

    fn activate(cx: &mut VisualTestContext, active: bool) {
        if active {
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
        } else {
            cx.deactivate_window();
        }
    }

    /// A show logs `focused` once, when the window is active and the field has the focus (here the window turns active
    /// after the field took the focus, as a show's `makeKeyWindow` reports), and then `frame` for the next frame
    /// painted; an edit logs `text` and then `typed_frame` for the next frame painted.
    #[gpui::test]
    fn a_show_and_an_edit_are_traced_with_their_frames(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        show(&view, cx);
        assert!(logged("focused").is_empty(), "not while the window is inactive");
        activate(cx, true);
        type_text(cx, "hi");
        cx.run_until_parked();
        let evs: Vec<String> = trace::take_logged_by(me).iter().filter_map(|e| e["ev"].as_str().map(str::to_string)).collect();
        assert_eq!(evs, ["focused", "frame", "text", "typed_frame", "text", "typed_frame"]);
        // In the same show, focus again and the window back: nothing new.
        cx.update(|window, cx| view.update(cx, |v, cx| v.focus_field(window, cx)));
        activate(cx, false);
        activate(cx, true);
        assert!(logged("focused").is_empty(), "once per show");
        // The next show, the window active: at once.
        show(&view, cx);
        let evs: Vec<String> = trace::take_logged_by(me).iter().filter_map(|e| e["ev"].as_str().map(str::to_string)).collect();
        assert_eq!(evs, ["focused", "frame"], "again on the next show");
    }

    /// How many times the field's caret changes phase while the clock moves on by `over` (each change notifies the
    /// field; nothing else does while no one types).
    fn blinks(field: &Entity<TextareaState>, cx: &mut VisualTestContext, over: Duration) -> usize {
        cx.run_until_parked();
        let n = Rc::new(Cell::new(0));
        let c = n.clone();
        let _watch = cx.update(|_, cx| cx.observe(field, move |_, _| c.set(c.get() + 1)));
        cx.executor().advance_clock(over);
        cx.run_until_parked();
        n.get()
    }

    /// No timer is left to fire: the app would sleep until something comes in.
    fn nothing_scheduled(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        !cx.dispatcher.scheduler().has_pending_tasks()
    }

    /// Hidden, the panel wakes for nothing: a caret blinks only while its window is active (as in the Slint app), so
    /// no timer is left once the panel is gone. gpui-component's blink stops only at a focus event, and GPUI hands
    /// those out in a frame it draws: an ordered-out window draws none, so on the Mac every hide leaves the field
    /// focused in an inactive window, its blink waking the app every half cycle. GPUI's test platform draws every frame
    /// asked for, a hidden window's too, so a hide here (the window turning inactive) gets the frame that tells the
    /// field; the first show below, made while the window is inactive, leaves the field in that same state (as a show
    /// and a hide within one frame do on the Mac): focused, its window inactive, and no frame to tell it.
    #[gpui::test]
    fn the_hidden_panel_stops_waking(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let field = view.read_with(cx, |v, _| v.field.clone());
        // The system may ask for a steady caret: then nothing blinks even while shown.
        let blinking = !(notrino_app::platform::caret_blink_cycle() / 2).is_zero();
        show(&view, cx);
        assert_eq!(blinks(&field, cx, Duration::from_secs(3)), 0, "a focused field in an inactive window blinks");
        assert!(nothing_scheduled(cx), "a timer is left");

        // Shown with the keyboard: the caret blinks and typing lands.
        show(&view, cx);
        activate(cx, true);
        type_text(cx, "hi");
        assert_eq!(field_text(cx), "hi");
        let shown = blinks(&field, cx, Duration::from_secs(3));
        assert!(if blinking { shown >= 4 } else { shown == 0 }, "{shown} blinks in 3 s shown");

        // The hide: the window turns inactive.
        activate(cx, false);
        assert_eq!(blinks(&field, cx, Duration::from_secs(3)), 0, "the hidden field blinks");
        assert!(nothing_scheduled(cx), "a timer is left");

        // The next show: blinking again, and typing right after it lands.
        show(&view, cx);
        activate(cx, true);
        type_text(cx, "d");
        assert_eq!(field_text(cx), "d");
        let again = blinks(&field, cx, Duration::from_secs(3));
        assert!(if blinking { again >= 4 } else { again == 0 }, "{again} blinks in 3 s shown again");
    }

    /// The probe's window: answers `frame`, and at each `resize` records the frame asked for and whether the view had
    /// already drawn the band.
    struct ProbeWindow {
        at: Cell<Rect>,
        view: WeakEntity<PanelView>,
        app: AsyncApp,
        resized: RefCell<Vec<(Rect, bool)>>,
    }

    impl PanelOps for ProbeWindow {
        fn show_at(&self, _: Rect) {}
        fn raise(&self) {}
        fn hide(&self) {}
        fn frame(&self) -> Rect {
            self.at.get()
        }
        fn resize(&self, frame: Rect) {
            let band = self.view.read_with(&self.app, |v, _| v.grown).expect("the view");
            self.resized.borrow_mut().push((frame, band));
            self.at.set(frame);
        }
        fn is_key(&self) -> bool {
            true
        }
        fn set_behavior(&self, _: notrino_core::WindowBehavior) {}
        fn set_dock(&self, _: DockPolicy) {}
        fn record_front(&self) {}
        fn restore_front(&self) -> bool {
            false
        }
        fn set_backdrop(&self, _: Backdrop) {}
        fn set_card_rect(&self, _: f64, _: f64, _: f64) {}
    }

    /// Resize first, content second: the window is asked outside the key's update, and the band is drawn only once
    /// that returns. 250 ms later the probe logs its verdict; the next press shrinks the window back.
    #[gpui::test]
    fn the_probe_resizes_the_window_first_and_draws_the_band_second(cx: &mut TestAppContext) {
        cx.update(crate::ui_loop::install);
        let (view, cx, _) = panel(cx);
        let base = Rect { x: 100, y: 500, w: 640, h: 220 };
        let ops = Rc::new(ProbeWindow {
            at: Cell::new(base),
            view: view.downgrade(),
            app: cx.update(|_, cx| cx.to_async()),
            resized: RefCell::default(),
        });
        let o = ops.clone();
        cx.update(|_, cx| view.update(cx, |v, _| v.set_ops(o)));
        show(&view, cx);
        logged("resize_probe");

        keys(cx, PROBE);
        assert!(ops.resized.borrow().is_empty(), "not inside the key's update");
        crate::dispatch::run_deferred();
        cx.run_until_parked();
        let tall = Rect { x: 100, y: 300, w: 640, h: 420 };
        assert_eq!(*ops.resized.borrow(), [(tall, false)], "the window first");
        assert!(view.read_with(cx, |v, _| v.grown), "the band second");
        assert!(logged("resize_probe").is_empty(), "not before 250 ms");
        cx.executor().advance_clock(Duration::from_millis(250));
        let ev = logged("resize_probe");
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0]["asked"], serde_json::json!([640, 420]));
        assert_eq!(ev[0]["window"], serde_json::json!([640, 420]));
        assert!(ev[0]["clean"].is_boolean() && ev[0]["stale_paints"].is_u64(), "{ev:?}");

        keys(cx, PROBE);
        crate::dispatch::run_deferred();
        cx.run_until_parked();
        assert_eq!(ops.resized.borrow()[1], (base, true), "back, the band still drawn");
        assert!(!view.read_with(cx, |v, _| v.grown));
        cx.executor().advance_clock(Duration::from_millis(250));
        assert_eq!(logged("resize_probe")[0]["asked"], serde_json::json!([640, 220]));
    }

    /// The probe's button does what its key does (another app may hold the key), press after press, and leaves the
    /// keyboard in the field.
    #[gpui::test]
    fn the_probe_button_grows_and_shrinks_the_window_and_typing_still_lands(cx: &mut TestAppContext) {
        cx.update(crate::ui_loop::install);
        let (view, cx, _) = panel(cx);
        let base = Rect { x: 100, y: 500, w: 640, h: 220 };
        let ops = Rc::new(ProbeWindow {
            at: Cell::new(base),
            view: view.downgrade(),
            app: cx.update(|_, cx| cx.to_async()),
            resized: RefCell::default(),
        });
        let o = ops.clone();
        cx.update(|_, cx| view.update(cx, |v, _| v.set_ops(o)));
        show(&view, cx);
        assert_eq!(find(cx, "Resize probe").expect("the button is in the tree").role, "Button");

        for _ in 0..2 {
            click(cx, "Resize probe");
            crate::dispatch::run_deferred();
            cx.run_until_parked();
        }
        let tall = Rect { x: 100, y: 300, w: 640, h: 420 };
        assert_eq!(*ops.resized.borrow(), [(tall, false), (base, true)]);
        type_text(cx, "abc");
        assert_eq!(field_text(cx), "abc");
    }
}

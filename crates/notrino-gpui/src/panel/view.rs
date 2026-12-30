//! The panel's view: the card at the window's bottom, with the editor and the footer. Its inputs go to the shell through
//! `raise`. The card is as tall as `Room` lets it be, and the view tells the room what its text wants. What is typed
//! goes to the compose controller (`ComposeCtl`), which keeps it.
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{canvas, div, prelude::*, px, App, Context, Div, Entity, FocusHandle, Focusable, MouseDownEvent, Role};
use gpui::{Subscription, Window};
use notrino_app::appstate::AppState;
use notrino_app::placement::Rect;
use notrino_app::settings::store::{Apply, SettingsStore};
use notrino_app::shell::Input;
use notrino_app::spell::SpellChecker;
use notrino_app::theme::tokens::Tokens;
use notrino_core::Settings;

use super::compose_ctl::ComposeCtl;
use super::editor::{Editor, EditorEvent};
use super::frames::{self, Frames};
use super::ops::{NullPanel, PanelOps};
use super::room::{Room, CHROME_H, EDITOR_MAX, EDITOR_MIN, FOOTER_H, PAD, PAD_TOP};
use super::spelling::Speller;
use super::{CARD_RADIUS, PANEL_W};
use crate::dispatch::defer_native;
use crate::fonts::Fonts;
use crate::keys::{self, Dismiss, QuitApp, Save, ToggleSpelling};
use crate::settings::{MotionGlobal, SettingsGlobal};
use crate::theme::{color, ThemeGlobal, FONT_PX, RADIUS_PX};
use crate::Named;

/// The card's outline. It takes its room from the padding, as the Slint app draws it over the card.
const BORDER: f32 = 1.0;
/// Above the footer's buttons.
const FOOTER_GAP: f32 = 6.0;

/// What the panel has of the app. Made at launch: the settings store takes a settings file changed later for a hand
/// edit, which it keeps.
pub struct PanelDeps {
    st: Arc<AppState>,
    ctl: Rc<ComposeCtl>,
    redraw: Redraw,
    settings: SettingsStore,
    speller: Rc<Speller>,
}

impl PanelDeps {
    /// `ctl` keeps what is typed, and its redraw hook is `redraw`'s. `settings_path` is where `st`'s settings came from
    /// and go. Spelling is on when they say so.
    pub fn new(st: Arc<AppState>, ctl: Rc<ComposeCtl>, redraw: Redraw, settings_path: PathBuf, checker: Box<dyn SpellChecker>) -> PanelDeps {
        /// The panel hands a change on itself.
        struct Panel;
        impl Apply for Panel {
            fn apply(&self, _: &str, _: &Settings) {}
        }
        let now = st.settings.get();
        let speller = Speller::new(checker, now.spell_check);
        PanelDeps { settings: SettingsStore::new(now, settings_path, Box::new(Panel)), st, ctl, redraw, speller }
    }
}

/// The view's end of the compose controller's redraw hook (`Hooks::redraw`), which the view fills as it is made. Until
/// then a redraw does nothing.
#[derive(Clone, Default)]
pub struct Redraw(Rc<RefCell<Option<Draw>>>);

/// What the view does at a redraw (`PanelView::redraw_hook`).
type Draw = Rc<dyn Fn()>;

impl Redraw {
    /// The hook to give the controller.
    pub fn hook(&self) -> Rc<dyn Fn()> {
        let slot = self.0.clone();
        Rc::new(move || {
            let f = slot.borrow().clone();
            if let Some(f) = f {
                f();
            }
        })
    }

    fn set(&self, f: Rc<dyn Fn()>) {
        *self.0.borrow_mut() = Some(f);
    }
}

pub struct PanelView {
    /// Where the view's inputs go: the shell's queue.
    raise: Rc<dyn Fn(Input)>,
    deps: PanelDeps,
    editor: Entity<Editor>,
    /// The card's own focus: with the keyboard in nothing the card holds, its keys (Esc, Quit) still work.
    focus: FocusHandle,
    room: Rc<Room>,
    /// The panel's native window (`set_ops`): the room's, and the input method's.
    ops: Rc<dyn PanelOps>,
    /// A composition is ending before the controller's text loads (`load_after_composition`).
    ending: Cell<bool>,
    frames: Rc<Frames>,
    _subscriptions: Vec<Subscription>,
}

impl PanelView {
    pub fn new(raise: Rc<dyn Fn(Input)>, deps: PanelDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pause = cx.global::<MotionGlobal>().0.editor.undo_pause();
        let placeholder = format!("Type a thought · {} saves · {} recent", keys::label("cmd-enter"), keys::label("alt-up"));
        let speller = deps.speller.clone();
        let editor = cx.new(|cx| Editor::new(pause, placeholder.into(), speller.clone(), window, cx));
        let field = editor.read(cx).field().clone();
        // The system's checker takes its time over the first word it is asked for: not at the first key.
        cx.foreground_executor().spawn(async move { speller.warm_up() }).detach();
        let _subscriptions = vec![
            cx.subscribe_in(&editor, window, Self::on_editor),
            // Before the next frame, so that the window may have grown by then. Not on `Edited`, which leaves out what is
            // being composed: that takes rows too.
            cx.observe(&field, |this, _, cx| this.fit(cx)),
            // The caret blinks only while the window is active: hidden, the panel keeps no timer.
            cx.observe_window_activation(window, |this, window, cx| {
                crate::theme::set_carets_blink(cx, window.is_window_active());
                this.note_focus(window, cx);
            }),
            cx.observe_global::<ThemeGlobal>(|_, cx| cx.notify()),
            cx.observe_global::<SettingsGlobal>(|this, cx| {
                let on = cx.global::<SettingsGlobal>().0.spell_check;
                this.editor.update(cx, |e, cx| e.set_spelling(on, cx));
            }),
        ];
        deps.redraw.set(Self::redraw_hook(window, cx));
        let ops: Rc<dyn PanelOps> = Rc::new(NullPanel::default());
        let room = Self::room_over(ops.clone(), window, cx);
        PanelView { raise, deps, editor, focus: cx.focus_handle(), room, ops, ending: Cell::new(false), frames: Rc::default(), _subscriptions }
    }

    /// The panel's native window, which grows and shrinks with the card.
    pub fn set_ops(&mut self, ops: Rc<dyn PanelOps>, window: &Window, cx: &mut Context<Self>) {
        self.room = Self::room_over(ops.clone(), window, cx);
        self.ops = ops;
    }

    /// The controller's redraw: the view draws again and takes the text it has for the editor (`redrawn`), on a task of
    /// its own, since the controller may ask inside the view's own update. Once however many ask before it runs.
    fn redraw_hook(window: &Window, cx: &Context<Self>) -> Rc<dyn Fn()> {
        let (view, handle, app) = (cx.weak_entity(), window.window_handle(), cx.to_async());
        let due = Rc::new(Cell::new(false));
        Rc::new(move || {
            if due.replace(true) {
                return;
            }
            let (view, due) = (view.clone(), due.clone());
            app.spawn(async move |cx| {
                due.set(false);
                let _ = handle.update(cx, |_, window, cx| view.update(cx, |v, cx| v.redrawn(window, cx)));
            })
            .detach();
        })
    }

    fn redrawn(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() {
            if self.deps.ctl.has_load() && !self.ending.replace(true) {
                self.load_after_composition(window, cx);
            }
        } else if let Some(text) = self.deps.ctl.take_load() {
            self.editor.update(cx, |e, cx| e.load(&text, window, cx));
        }
        cx.notify();
    }

    /// Text for the editor while an input method composes (a late save's clear): the composition ends first, in a
    /// hide's order. The input method is told while the field still holds it, so anything it commits in answer lands in
    /// place of it, not in the new text; then the field drops what is left. Outside this update: the call is native.
    /// The text loads unless that answer changed the committed text: newer text stays, as at a late save that lands
    /// after more typing.
    fn load_after_composition(&self, window: &Window, cx: &Context<Self>) {
        let (ops, view, handle, mut app) = (self.ops.clone(), cx.weak_entity(), window.window_handle(), cx.to_async());
        defer_native(move || {
            ops.discard_composition();
            let r = handle.update(&mut app, |_, window, cx| {
                view.update(cx, |v, cx| {
                    v.ending.set(false);
                    v.editor.update(cx, |e, cx| e.drop_composition(window, cx));
                    let ctl = &v.deps.ctl;
                    if let Some(text) = ctl.take_load().filter(|t| *t == ctl.compose().text) {
                        v.editor.update(cx, |e, cx| e.load(&text, window, cx));
                    }
                    cx.notify();
                })
            });
            if let Err(e) = r.and_then(|r| r) {
                log::warn!("panel: text for the editor didn't reach it after a composition: {e:#}");
            }
        });
    }

    /// The editor takes what the controller has for it: a text, or blank.
    fn load_from_ctl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.deps.ctl.take_load();
        self.editor.update(cx, |e, cx| e.load(text.as_deref().unwrap_or_default(), window, cx));
    }

    fn room_over(ops: Rc<dyn PanelOps>, window: &Window, cx: &Context<Self>) -> Rc<Room> {
        let me = cx.entity_id();
        let room = Room::new(ops, Rc::new(move |cx: &mut App| cx.notify(me)));
        room.draw_in(window.window_handle());
        room
    }

    #[cfg(test)]
    pub(super) fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    #[cfg(test)]
    pub(super) fn speller(&self) -> &Speller {
        &self.deps.speller
    }

    #[cfg(test)]
    pub(super) fn state(&self) -> &AppState {
        &self.deps.st
    }

    pub fn ctl(&self) -> &Rc<ComposeCtl> {
        &self.deps.ctl
    }

    /// Kept for the view's life (the window's): `panel::open` keeps the system light/dark observer here.
    pub(super) fn keep(&mut self, s: Subscription) {
        self._subscriptions.push(s);
    }

    /// A new show, on `card`, at rest: blank, or with the text a dismissal the drafts folder refused kept.
    pub fn fresh_show(&mut self, card: Rect, work: Rect, window: &mut Window, cx: &mut Context<Self>) {
        self.room.shown(card, work);
        self.deps.ctl.fresh_show();
        self.load_from_ctl(window, cx);
        self.frames.new_show();
        cx.notify();
    }

    /// Gives the editor GPUI's focus (and starts its caret, which blinks once the window is active).
    pub fn focus_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.focus(window, cx));
        self.note_focus(window, cx);
    }

    /// The window is gone: what is being composed goes, and the committed text is kept as a dismissed draft
    /// (`ComposeCtl::hidden`). The editor is left blank, or with the text the drafts folder refused.
    pub fn hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.room.hidden();
        let text = self.editor.update(cx, |e, cx| {
            e.drop_composition(window, cx);
            e.text(cx)
        });
        self.deps.ctl.hidden(&text);
        self.load_from_ctl(window, cx);
    }

    /// The committed text: what a hide keeps, and what Quit writes.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    /// `focused`, once per show, when the window is active and the field has GPUI's focus; then a frame for `frame`.
    fn note_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.editor.read(cx).field().focus_handle(cx);
        if frames::on() && window.is_window_active() && field.is_focused(window) && self.frames.focused() {
            cx.notify();
        }
    }

    fn on_editor(&mut self, editor: &Entity<Editor>, ev: &EditorEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            EditorEvent::Edited => {
                let text = editor.read(cx).text(cx);
                if frames::on() {
                    self.frames.edited(&text);
                }
                self.deps.ctl.edited(&text);
            }
            EditorEvent::Focused => self.note_focus(window, cx),
            // The input method drops it too, once this update is over; then an Undo takes back what it held back
            // (`Editor::finish_undo`), so an empty composition the input method answers with finds no selection.
            EditorEvent::CompositionCanceled => {
                let (ops, editor, handle, mut app) = (self.ops.clone(), editor.clone(), window.window_handle(), cx.to_async());
                defer_native(move || {
                    ops.discard_composition();
                    if let Err(e) = handle.update(&mut app, |_, window, cx| Editor::finish_undo(&editor, window, cx)) {
                        log::warn!("panel: an Undo that canceled a composition didn't reach the editor: {e:#}");
                    }
                });
            }
            _ => {}
        }
    }

    /// Any press in the card, after the editor heard it if it was in the editor. One outside the field commits
    /// what is being composed, as on the Mac.
    fn pressed(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        if editor.is_composing() && editor.pressed_at() != Some(ev.position) {
            let ops = self.ops.clone();
            defer_native(move || ops.complete_composition());
        }
    }

    /// Asks for the card its text wants. The same again costs nothing.
    fn fit(&self, cx: &mut Context<Self>) {
        let text_h = self.editor.read(cx).content_h(cx).ceil() as i32;
        self.room.want(CHROME_H + text_h.clamp(EDITOR_MIN, EDITOR_MAX), cx);
    }

    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::Esc);
    }

    fn quit(&mut self, _: &QuitApp, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::Quit);
    }

    /// ⌘↩: the compose controller saves the committed text (`ComposeCtl::save`), on the job task's next turn, outside
    /// any GPUI update: the hide that follows hides the window. Nothing while an input method composes: what it holds
    /// isn't text yet, and the key may be its own. Nothing over a box with nothing to save (`ComposeCtl::can_save`).
    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() || !self.deps.ctl.can_save() {
            return;
        }
        let (view, handle, mut app, ctl) = (cx.weak_entity(), window.window_handle(), cx.to_async(), self.deps.ctl.clone());
        defer_native(move || {
            // Composing may have begun since the key.
            let text = handle.update(&mut app, |_, _, cx| view.update(cx, |v, cx| (!v.editor.read(cx).is_composing()).then(|| v.text(cx))));
            match text.and_then(|t| t) {
                Ok(Some(text)) => ctl.save(&text),
                Ok(None) => {}
                Err(e) => log::warn!("panel: ⌘↩ didn't reach the view: {e:#}"),
            }
        });
    }

    /// Check Spelling, picked from the menu: the setting changes, is saved, and comes back to the editor as any change of
    /// the settings does.
    fn toggle_spelling(&mut self, _: &ToggleSpelling, _: &mut Window, cx: &mut Context<Self>) {
        let on = !self.deps.speller.is_on();
        if let Err(e) = self.deps.settings.set("spell_check", if on { "true" } else { "false" }) {
            log::warn!("Check Spelling didn't change: {e:?}");
            return;
        }
        let now = self.deps.settings.settings();
        self.deps.st.set_settings(now.clone());
        crate::settings::set(cx, now);
        // Logged when it fails; the next change tries again.
        let _ = self.deps.settings.flush();
    }
}

/// The card, empty: its color, corners and outline (on Windows the panel's only edge). `k` is as see-through as the
/// card.
fn card(k: &Tokens) -> Div {
    div().bg(color(k.card)).rounded(px(CARD_RADIUS)).border_1().border_color(color(k.card_border))
}

impl Render for PanelView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<ThemeGlobal>();
        let k = theme.tokens.see_through(theme.card_alpha);
        let ui_font = cx.global::<Fonts>().ui.clone();
        // The room gives at most what the text wanted (`fit`), so the editor takes all that is left of it.
        let card_h = self.room.card_h();
        self.editor.update(cx, |e, cx| e.set_height(px((card_h - CHROME_H).max(0) as f32), cx));
        let close = div()
            .id("close")
            .role(Role::Button)
            .named("Close")
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(RADIUS_PX))
            .hover(|s| s.bg(color(k.hover)))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, _| (this.raise)(Input::Close)))
            .child("×");
        let footer = div().flex_none().h(px(FOOTER_H as f32)).pt(px(FOOTER_GAP)).flex().justify_end().child(close);
        let (view, frames) = (cx.weak_entity(), self.frames.clone());
        // Painted last in every frame. A text's first layout tells how it wraps to no observer, so the room is asked
        // again once the frame is done.
        let after = canvas(
            |_, _, _| (),
            move |_, _, _, cx| {
                cx.defer(move |cx| {
                    let _ = view.update(cx, |v, cx| v.fit(cx));
                });
                frames.painted(cx);
            },
        );
        let card = card(&k)
            .key_context(keys::PANEL)
            .track_focus(&self.focus)
            // A press on the card leaves the keyboard where it is: GPUI would give it to the card.
            .on_any_mouse_down(cx.listener(|this, ev, window, cx| {
                window.prevent_default();
                this.pressed(ev, cx);
            }))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::toggle_spelling))
            .flex_none()
            .w(px(PANEL_W))
            .h(px(card_h as f32))
            .pt(px(PAD_TOP as f32 - BORDER))
            .px(px(PAD as f32 - BORDER))
            .pb(px(PAD as f32 - BORDER))
            .flex()
            .flex_col()
            .font_family(ui_font)
            .text_size(px(FONT_PX))
            .text_color(color(k.fg))
            .child(self.editor.clone())
            .child(footer)
            .child(after.absolute().size_0());
        // The window is larger than the card while something has room above it, and on Windows as the card shrinks.
        div().size_full().flex().flex_col().justify_end().child(card)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dispatch::run_deferred;
    use crate::panel::compose_ctl::tests::{current_draft, drafts, hooks, note_files, Heard};
    use crate::panel::compose_ctl::{Hooks, SaveHooks};
    use crate::panel::ops::FakePanel;
    use crate::testrig::{self, by_role, click, commit_text, find, keys, mark_text, next_frame, type_text};
    use gpui::{Bounds, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext};
    use gpui_component::input::TextareaState;
    use notrino_app::motion::config::{EditorCfg, MotionConfig};
    use notrino_app::spell::none::NoSpell;
    use notrino_app::trace;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    type Raised = Rc<RefCell<Vec<Input>>>;

    /// An app state with `settings` over an empty notes folder, and its settings file beside the folder; a compose
    /// controller on GPUI's loop (the rig installs it), its draft writer inline, with nowhere to send a notice.
    pub(crate) fn deps(settings: Settings, checker: Box<dyn SpellChecker>) -> (tempfile::TempDir, PanelDeps) {
        let (dir, deps, _) = deps_with(settings, checker, |_| {});
        (dir, deps)
    }

    /// `deps`, with `f` run on the app state first, and what the controller's hooks were given heard.
    fn deps_with(settings: Settings, checker: Box<dyn SpellChecker>, f: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PanelDeps, Rc<Heard>) {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let root = dir.path().join("notes");
        std::fs::create_dir(&root).expect("a notes folder");
        let mut st = AppState::open(Settings { root, ..settings }).expect("the app state");
        f(&mut st);
        let (st, redraw, heard) = (Arc::new(st), Redraw::default(), Rc::new(Heard::default()));
        let hooks = Hooks { redraw: redraw.hook(), ..hooks(&heard) };
        let ctl = ComposeCtl::new(st.clone(), crate::ui_loop::ui(), hooks);
        let file = dir.path().join("settings.toml");
        (dir, PanelDeps::new(st, ctl, redraw, file, checker), heard)
    }

    const CARD: Rect = Rect { x: 100, y: 500, w: 640, h: 240 };
    const WORK: Rect = Rect { x: 0, y: 25, w: 1440, h: 875 };
    const QUIT: &str = "secondary-q";
    /// An editor's row as GPUI draws it, in whole px (the Slint app's is 20.67), and the space above and below its text.
    const ROW: i32 = 21;
    const TEXT_INSETS: i32 = 8;

    /// The panel's view on the rig, its inputs raised into a list.
    fn panel(cx: &mut TestAppContext) -> (Entity<PanelView>, &mut VisualTestContext, Raised) {
        panel_with(cx, MotionConfig::default())
    }

    fn panel_with(cx: &mut TestAppContext, motion: MotionConfig) -> (Entity<PanelView>, &mut VisualTestContext, Raised) {
        let raised = Raised::default();
        let r = raised.clone();
        let (dir, deps) = deps(Default::default(), Box::new(NoSpell));
        let (view, cx) = testrig::open(cx, move |window, cx| {
            cx.set_global(MotionGlobal(motion));
            keys::bind_panel(cx);
            let raise = move |i| {
                // The notes folder stays for as long as the view.
                let _ = &dir;
                r.borrow_mut().push(i)
            };
            PanelView::new(Rc::new(raise), deps, window, cx)
        });
        (view, cx, raised)
    }

    /// The panel over a fake window with room above it.
    fn panel_in_a_window(cx: &mut TestAppContext) -> (Entity<PanelView>, Rc<FakePanel>, &mut VisualTestContext) {
        let (view, cx, _) = panel(cx);
        let ops = FakePanel::new();
        let o = ops.clone();
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_ops(o, window, cx)));
        show(&view, cx);
        ops.show_at(CARD);
        ops.calls.take();
        (view, ops, cx)
    }

    /// What the shell host's show asks: `fresh_show`, then `focus_field`.
    fn show(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.fresh_show(CARD, WORK, window, cx);
                v.focus_field(window, cx);
            })
        });
        cx.run_until_parked();
    }

    /// Whatever the last change still has to do to the window, done.
    fn settle(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        next_frame(cx);
        run_deferred();
        cx.run_until_parked();
    }

    fn field(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Entity<TextareaState> {
        view.read_with(cx, |v, cx| v.editor.read(cx).field().clone())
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

    // --- the card

    /// The Slint app's `card-border`: one px, on the default palette a white at 0x1f.
    #[gpui::test]
    fn the_card_has_a_hairline_outline(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, &Default::default(), true);
            let mut card = card(&cx.global::<ThemeGlobal>().tokens);
            let style = card.style();
            let w = &style.border_widths;
            assert_eq!([w.top, w.right, w.bottom, w.left], [Some(px(1.).into()); 4]);
            let c = gpui::Rgba::from(style.border_color.expect("a color"));
            assert_eq!([c.r, c.g, c.b, c.a].map(|v| (v * 255.).round()), [255., 255., 255., f32::from(0x1f_u8)]);
        });
    }

    #[gpui::test]
    fn the_panel_has_a_close_button_and_an_unlabeled_field(cx: &mut TestAppContext) {
        let (_, cx, _) = panel(cx);
        let close = find(cx, "Close").expect("Close is in the tree");
        assert_eq!(close.role, "Button");
        let fields = by_role(cx, "MultilineTextInput");
        assert_eq!(fields.len(), 1, "{fields:?}");
        assert_eq!(fields[0].label, "");
    }

    /// Where the text and Close are drawn in the card, which is at the window's bottom.
    #[gpui::test]
    fn the_text_and_the_footer_sit_where_the_slint_app_has_them(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let f = field(&view, cx);
        let bottom = f32::from(cx.update(|window, _| window.viewport_size().height));
        let top = bottom - 240.;
        let at = |b: Bounds<Pixels>| (f32::from(b.left()), f32::from(b.top()) - top);
        let text = f.read_with(cx, |f, _| f.text_bounds()).expect("the field was drawn");
        assert_eq!(at(text), (14. + 6., 26. + 4.), "the padding, then the editor's own 6 and 4");
        let close = find(cx, "Close").and_then(|c| c.bounds).expect("Close was drawn");
        assert_eq!(f32::from(close.right()), 640. - 14.);
        assert_eq!((f32::from(close.top()) - top, f32::from(close.bottom()) - top), (26. + 167. + 6., 240. - 14.));
    }

    // --- a show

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
    fn every_show_is_blank_with_the_keyboard_and_the_placeholder(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "abc");
        show(&view, cx);
        assert_eq!(field_text(cx), "");
        type_text(cx, "d");
        assert_eq!(field_text(cx), "d");
        let f = field(&view, cx);
        let placeholder = f.read_with(cx, |f, _| f.presentation().placeholder().to_string());
        let (save, recent) = if cfg!(target_os = "macos") { ("⌘↩", "⌥↑") } else { ("Ctrl+Enter", "Alt+↑") };
        assert_eq!(placeholder, format!("Type a thought · {save} saves · {recent} recent"));
    }

    /// The text goes with the window: nothing of it is left to be drawn at the next show.
    #[gpui::test]
    fn a_hide_leaves_the_editor_blank(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "abc");
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        cx.update(|window, cx| view.update(cx, |v, cx| v.hidden(window, cx)));
        cx.run_until_parked();
        assert_eq!(f.read_with(cx, |f, _| (f.text().to_string(), f.is_composing())), (String::new(), false));
    }

    /// What the input method composes is the system's until it commits: a hide keeps the text typed before it, as a
    /// dismissed draft.
    #[gpui::test]
    fn a_hide_mid_composition_keeps_only_the_committed_text(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "ab");
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        cx.update(|window, cx| view.update(cx, |v, cx| v.hidden(window, cx)));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| drafts(v.state())), ["ab"]);
        show(&view, cx);
        assert_eq!(f.read_with(cx, |f, _| (f.text().to_string(), f.is_composing())), (String::new(), false));
    }

    #[gpui::test]
    fn a_composition_is_never_autosaved(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "ab");
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, _| current_draft(v.state())).as_deref(), Some("ab"));
    }

    /// The shell host's release and Quit flush, through the handle it holds over the window: the editor's committed
    /// text is written, never what is being composed, and the editor is left as it is.
    #[gpui::test]
    fn the_hosts_release_and_quit_flush_write_the_committed_text(cx: &mut TestAppContext) {
        use crate::panel::compose_ctl::tests::waits;
        use crate::panel::ops::PanelUi as _;
        use crate::panel::{Panel, PanelUiHandle};
        let (view, _ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        let window = cx.window_handle().downcast::<gpui_component::Root>().expect("the rig's root view");
        let ui = cx.update(|_, cx| PanelUiHandle::new(&Panel { window, view: view.clone() }, cx));
        let st = view.read_with(cx, |v, _| v.deps.st.clone());
        type_text(cx, "ab");
        mark_text(cx, &f, "にほ");
        assert!(ui.release());
        assert_eq!(current_draft(&st).as_deref(), Some("ab"));
        assert!(view.read_with(cx, |v, cx| v.editor.read(cx).is_composing()), "the editor as it is");
        commit_text(cx, &f, "日本");
        mark_text(cx, &f, "か");
        waits(&st, "waiting");
        assert_eq!(current_draft(&st).as_deref(), Some("ab"), "the autosave isn't due yet");
        assert_eq!(ui.flush_drafts(), 0);
        assert_eq!((current_draft(&st).as_deref(), drafts(&st)), (Some("ab日本"), vec!["waiting".to_string()]));
        assert!(!ui.text_kept_nowhere());
    }

    /// How many times `ops` was asked `call`.
    fn asked(ops: &FakePanel, call: &str) -> usize {
        ops.calls().iter().filter(|c| *c == call).count()
    }

    /// Esc or ⌘Z that cancel a composition have the input method drop it too, once the key's update is over.
    #[gpui::test]
    fn a_composition_esc_or_undo_cancel_is_dropped_by_the_input_method_too(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        keys(cx, "escape");
        assert_eq!(asked(&ops, "discard_composition"), 0, "not inside the update");
        run_deferred();
        assert_eq!(asked(&ops, "discard_composition"), 1);
        mark_text(cx, &f, "に");
        keys(cx, "secondary-z");
        run_deferred();
        assert_eq!(asked(&ops, "discard_composition"), 2);
        keys(cx, "escape");
        run_deferred();
        assert_eq!(asked(&ops, "discard_composition"), 2, "nothing composed");
    }

    /// ⌘Z over a composition that had replaced a selection: the input method drops the composition before the selection
    /// comes back, so an empty composition it answers with (as Windows' may) deletes nothing.
    #[gpui::test]
    fn an_undo_over_a_selection_brings_it_back_once_the_input_method_let_go(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (view, ops, cx) = panel_in_a_window(cx);
        let (f, editor) = (field(&view, cx), view.read_with(cx, |v, _| v.editor.clone()));
        cx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                e.load("a word b", window, cx);
                e.field().update(cx, |f, cx| f.set_selected_range(2..6, cx));
            })
        });
        // The input method's answer, as GPUI's window hands it to the field; and the selection it found.
        let (handle, app, at, found) = (cx.window_handle(), cx.to_async(), f.clone(), Rc::new(RefCell::new(None)));
        let found_it = found.clone();
        *ops.on_discard.borrow_mut() = Some(Box::new(move || {
            let mut app = app.clone();
            let _ = handle.update(&mut app, |_, window, cx| {
                *found_it.borrow_mut() = Some(at.read(cx).selected_range());
                at.update(cx, |f, cx| f.replace_text_in_range(None, "", window, cx));
            });
        }));
        mark_text(cx, &f, "に");
        keys(cx, "secondary-z");
        run_deferred();
        cx.run_until_parked();
        assert_eq!(*found.borrow(), Some(2..2), "a caret when the input method answers");
        let now = view.read_with(cx, |v, cx| (v.editor.read(cx).text(cx), v.editor.read(cx).selection(cx)));
        assert_eq!(now, ("a word b".to_string(), 2..6));
        assert_eq!(asked(&ops, "discard_composition"), 1);
    }

    /// A press in the card outside the field has the input method commit what it composes (GPUI's Mac view does
    /// it at every press; the Windows window doesn't). One in the field, or with nothing composed, asks nothing.
    #[gpui::test]
    fn a_press_outside_the_field_completes_a_composition(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        let bottom = cx.update(|window, _| window.viewport_size().height);
        let (padding, in_field) = (gpui::point(px(5.), bottom - px(120.)), gpui::point(px(100.), bottom - px(200.)));
        let press = |cx: &mut VisualTestContext, at| {
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            run_deferred();
        };
        press(cx, padding);
        assert_eq!(asked(&ops, "complete_composition"), 0, "nothing composed");
        mark_text(cx, &f, "にほ");
        press(cx, in_field);
        assert_eq!(asked(&ops, "complete_composition"), 0, "in the field");
        mark_text(cx, &f, "にほ");
        cx.simulate_mouse_down(padding, MouseButton::Left, Modifiers::none());
        assert_eq!(asked(&ops, "complete_composition"), 0, "not inside the update");
        run_deferred();
        assert_eq!(asked(&ops, "complete_composition"), 1);
    }

    // --- keys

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
    fn escape_and_quit_work_wherever_the_focus_is(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        cx.update(|window, cx| {
            let card = view.read(cx).focus.clone();
            window.focus(&card, cx);
        });
        cx.run_until_parked();
        type_text(cx, "a");
        assert_eq!(field_text(cx), "", "the field hasn't the keyboard");
        keys(cx, "escape");
        assert_eq!(*raised.borrow(), [Input::Esc]);
        keys(cx, QUIT);
        assert_eq!(raised.borrow().last(), Some(&Input::Quit));
    }

    /// A press on the card's padding or its footer's gap, with either button, and one on Close: typing goes on.
    #[gpui::test]
    fn a_click_on_the_card_leaves_the_keyboard_in_the_editor(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        let bottom = cx.update(|window, _| window.viewport_size().height);
        let padding = gpui::point(px(5.), bottom - px(120.));
        let gap = gpui::point(px(300.), bottom - px(25.));
        for (i, at) in [padding, gap].into_iter().enumerate() {
            for (j, button) in [MouseButton::Left, MouseButton::Right].into_iter().enumerate() {
                cx.simulate_mouse_down(at, button, Modifiers::none());
                cx.simulate_mouse_up(at, button, Modifiers::none());
                type_text(cx, "x");
                assert_eq!(field_text(cx).len(), i * 2 + j + 1, "{at:?} {button:?}");
            }
        }
        click(cx, "Close");
        type_text(cx, "x");
        assert_eq!(field_text(cx), "xxxxx");
        assert_eq!(*raised.borrow(), [Input::Close]);
        // The field reaches past the editor's edge (its insets are larger than the Slint app's): not for the mouse.
        cx.simulate_click(gpui::point(px(21.), bottom - px(240. - 24.)), Modifiers::none());
        type_text(cx, "y");
        assert_eq!(field_text(cx), "xxxxxy", "the caret stayed");
        cx.simulate_click(gpui::point(px(21.), bottom - px(240. - 28.)), Modifiers::none());
        type_text(cx, "z");
        assert_eq!(field_text(cx), "zxxxxxy", "in the editor it goes where the click was");
    }

    // --- growth

    /// The editor's height follows its text from 167 to 320 px, and the window follows the card.
    #[gpui::test]
    fn the_card_asks_for_240_and_for_more_as_the_text_grows_up_to_393(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        settle(cx);
        assert_eq!((ops.at.get(), ops.calls()), (CARD, vec![]), "240 at a show, and nothing asked");
        for (text_h, h) in [(200., 273), (900., 393), (2000., 393), (200., 273), (10., 240)] {
            let editor = view.read_with(cx, |v, _| v.editor.clone());
            editor.update(cx, |e, cx| {
                e.pinned_h = Some(text_h);
                e.field().update(cx, |_, cx| cx.notify());
            });
            settle(cx);
            assert_eq!(ops.at.get(), Rect { y: 740 - h, h, ..CARD }, "text {text_h} px tall");
        }
    }

    /// Where a resize draws at once (the Mac), its picture is right already: a card as tall as the window, growing and
    /// shrinking. The fake window draws as AppKit has GPUI do, inside the resize.
    #[gpui::test]
    fn what_a_resize_draws_is_a_card_as_tall_as_the_window(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        ops.draws.set(true);
        let drawn = Rc::new(RefCell::new(Vec::new()));
        let (d, o) = (drawn.clone(), Rc::downgrade(&ops));
        let (f, window) = (field(&view, cx), cx.update(|window, _| window.window_handle()));
        let app = RefCell::new(cx.update(|_, cx| cx.to_async()));
        *ops.on_resize.borrow_mut() = Some(Box::new(move || {
            let mut app = app.borrow_mut();
            window.update(&mut *app, |_, window, cx| window.draw(cx).clear(cx)).expect("the window");
            let text = f.read_with(&*app, |f, _| f.text_bounds()).expect("drawn").size.height;
            let window_h = o.upgrade().expect("the fake").at.get().h;
            d.borrow_mut().push((window_h, f32::from(text) as i32));
        }));
        type_text(cx, &"line\n".repeat(8));
        cx.run_until_parked();
        run_deferred();
        keys(cx, "secondary-a backspace");
        run_deferred();
        let grown = CHROME_H + TEXT_INSETS + 9 * ROW;
        assert_eq!(*drawn.borrow(), [(grown, 9 * ROW), (240, 240 - CHROME_H - TEXT_INSETS)]);
    }

    /// Real rows. The box holds as many as the Slint app's, whose rows are 20.67 px: seven whole ones at rest and
    /// fifteen at its tallest; then it scrolls, with the caret in sight.
    #[gpui::test]
    fn the_card_grows_a_row_at_a_time_to_its_cap_then_scrolls(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        for rows in 1..=20 {
            if rows > 1 {
                keys(cx, "enter");
            }
            type_text(cx, "line");
            settle(cx);
            let text_h = TEXT_INSETS + rows * ROW;
            assert_eq!(ops.at.get().h, CHROME_H + text_h.clamp(167, 320), "{rows} rows");
            assert_eq!(rows <= 7, ops.at.get().h == 240, "{rows} rows");
            let (scrolled, line) = f.read_with(cx, |f, _| (-f.scroll_y_f64(), f.line_height().expect("drawn")));
            assert_eq!(f32::from(line), ROW as f32);
            // The fifteenth row takes the space below it: all fifteen are in sight.
            assert!(if rows <= 14 { scrolled == 0. } else { scrolled <= 4. || rows > 15 }, "{rows} rows, scrolled {scrolled}");
            let caret = view.read_with(cx, |v, cx| v.editor.read(cx).caret_bounds(cx)).expect("the caret was drawn");
            let bottom = cx.update(|window, _| window.viewport_size().height);
            let editor_bottom = bottom - px((PAD + FOOTER_H) as f32);
            assert!(caret.bottom() <= editor_bottom, "{rows} rows: {caret:?} below {editor_bottom:?}");
            assert!(caret.top() >= editor_bottom - px((ops.at.get().h - CHROME_H) as f32));
        }
        assert_eq!(ops.at.get(), Rect { y: 347, h: 393, ..CARD });
        // All of it deleted, the card is at rest again.
        keys(cx, "secondary-a backspace");
        settle(cx);
        assert_eq!(ops.at.get(), CARD);
    }

    /// Bold is wider: a line can wrap as its last mark is typed, with no letter more in it. The card follows in that same
    /// step, the caret is drawn where the text is, and a click finds the letter under it. In the Mac's own fonts, as the
    /// app draws; the test platform's letters all have one width.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn the_card_grows_as_a_line_turns_bold_and_the_caret_stays_on_its_letter(cx: &mut TestAppContext) {
        let ts = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
        *cx = TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, ts);
        let (view, ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        let rows = |cx: &mut VisualTestContext| f.read_with(cx, |f, _| f.display_map().display_row_count());
        type_text(cx, &"line\n".repeat(10));
        // The longest line that is one row in the regular weight.
        let mut words = String::from("**");
        type_text(cx, "**");
        settle(cx);
        while rows(cx) == 11 {
            type_text(cx, "m");
            words.push('m');
            settle(cx);
        }
        keys(cx, "backspace backspace backspace");
        words.truncate(words.len() - 3);
        settle(cx);
        assert_eq!((rows(cx), ops.at.get().h), (11, CHROME_H + TEXT_INSETS + 11 * ROW));
        type_text(cx, "**");
        settle(cx);
        assert_eq!(rows(cx), 12, "the bold line wraps");
        assert_eq!(ops.at.get().h, CHROME_H + TEXT_INSETS + 12 * ROW, "and the card has its row");
        // The caret, letter by letter through the bold line: always further on, and each found again under a click.
        let start = 10 * 5;
        let end = start + words.len() + 2;
        let mut last = (0., 0.);
        for at in start..=end {
            f.update(cx, |f, cx| f.set_selected_range(at..at, cx));
            cx.run_until_parked();
            let caret = view.read_with(cx, |v, cx| v.editor.read(cx).caret_bounds(cx)).expect("the caret was drawn");
            let here = (f32::from(caret.top()), f32::from(caret.left()));
            assert!(here > last, "{at}: {here:?} after {last:?}");
            last = here;
            // A click left of a row's last letter's middle lands after it: GPUI's, in any weight.
            let last_of_row = f.read_with(cx, |f, _| {
                let row = |at| f.display_map().offset_to_display_row(at, false);
                row(at + 1) > row(at)
            });
            if at + 1 < end && !last_of_row {
                let found = f.read_with(cx, |f, _| f.index_for_mouse_position(caret.center()).0);
                assert_eq!(found, at);
            }
        }
        // Undone, it is one row again, and so is the card.
        keys(cx, "secondary-z");
        settle(cx);
        assert_eq!((rows(cx), ops.at.get().h), (11, CHROME_H + TEXT_INSETS + 11 * ROW));
    }

    /// The same with the box at its tallest: the caret, on a row the line didn't have before, is still in sight.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_line_that_turns_bold_at_the_cap_keeps_its_caret_in_sight(cx: &mut TestAppContext) {
        let ts = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
        *cx = TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, ts);
        let (view, _, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        let rows = |cx: &mut VisualTestContext| f.read_with(cx, |f, _| f.display_map().display_row_count());
        type_text(cx, &"line\n".repeat(20));
        type_text(cx, "**");
        while rows(cx) == 21 {
            type_text(cx, "m");
        }
        keys(cx, "backspace backspace backspace");
        settle(cx);
        assert_eq!(rows(cx), 21);
        type_text(cx, "**");
        settle(cx);
        assert_eq!(rows(cx), 22, "the bold line wraps");
        let caret = view.read_with(cx, |v, cx| v.editor.read(cx).caret_bounds(cx)).expect("the caret was drawn");
        let bottom = cx.update(|window, _| window.viewport_size().height) - px((PAD + FOOTER_H) as f32);
        assert!(caret.bottom() <= bottom, "{caret:?} below {bottom:?}");
        assert!(caret.top() >= bottom - px(EDITOR_MAX as f32));
    }

    /// Text an input method is composing takes its rows too.
    #[gpui::test]
    fn the_card_grows_with_text_being_composed(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let f = field(&view, cx);
        mark_text(cx, &f, &"にほ\n".repeat(9));
        settle(cx);
        assert_eq!(ops.at.get().h, CHROME_H + TEXT_INSETS + 10 * ROW);
    }

    /// A text the field gets before it was ever drawn: how it wraps is known only once it has a width.
    #[gpui::test]
    fn a_text_that_wraps_at_its_first_layout_grows_the_card(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let ops = FakePanel::new();
        let o = ops.clone();
        let long = "word ".repeat(300);
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.editor = cx.new(|cx| Editor::new(Duration::ZERO, "".into(), Speller::new(Box::new(NoSpell), false), window, cx));
                v.set_ops(o, window, cx);
                v.room.shown(CARD, WORK);
                v.editor.update(cx, |e, cx| e.load(&long, window, cx));
                cx.notify();
            })
        });
        settle(cx);
        let rows = field(&view, cx).read_with(cx, |f, _| f.display_map().display_row_count());
        assert!(rows > 1, "it wraps");
        assert_eq!(ops.at.get().h, CHROME_H + (TEXT_INSETS + rows as i32 * ROW).clamp(167, 320));
        assert!(ops.at.get().h > 240, "{rows} rows");
    }

    /// Where the screen has less room above than the text wants, the editor is as tall as the card lets it be.
    #[gpui::test]
    fn the_editor_scrolls_where_the_card_cant_grow(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let ops = FakePanel::new();
        let o = ops.clone();
        let card = Rect { y: 65, ..CARD };
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.set_ops(o, window, cx);
                v.fresh_show(card, WORK, window, cx);
                v.focus_field(window, cx);
            })
        });
        type_text(cx, &"line\n".repeat(30));
        settle(cx);
        assert_eq!(ops.at.get(), Rect { x: 100, y: 25, w: 640, h: 280 });
        let shown = field(&view, cx).read_with(cx, |f, _| f.text_bounds()).expect("drawn").size.height;
        assert_eq!(f32::from(shown), (280 - CHROME_H - TEXT_INSETS) as f32);
    }

    // --- the settings

    /// The undo pause is `motion.toml`'s: at none, each key is its own step.
    #[gpui::test]
    fn the_view_uses_the_motion_config_it_is_given(cx: &mut TestAppContext) {
        let motion = MotionConfig { editor: EditorCfg { undo_pause_ms: 0. }, ..MotionConfig::default() };
        let (view, cx, _) = panel_with(cx, motion);
        show(&view, cx);
        type_text(cx, "abc");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "ab");
    }

    // --- the trace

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

    #[gpui::test]
    fn text_being_composed_is_not_traced(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let f = field(&view, cx);
        logged("text");
        mark_text(cx, &f, "に");
        mark_text(cx, &f, "にほ");
        assert!(logged("text").is_empty());
        commit_text(cx, &f, "日本");
        let evs = logged("text");
        assert_eq!(evs.iter().map(|e| e["len"].as_u64()).collect::<Vec<_>>(), [Some(2)]);
    }

    /// A key that turns text bold draws a frame that isn't shown first: its `typed_frame` is the next one's, and isn't lost.
    #[gpui::test]
    fn a_key_that_turns_text_bold_is_traced_with_the_frame_shown(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        activate(cx, true);
        logged("text");
        type_text(cx, "**b** c");
        cx.run_until_parked();
        let me = std::thread::current().id();
        let evs: Vec<_> = trace::take_logged_by(me).iter().filter_map(|e| Some((e["ev"].as_str()?.to_string(), e["len"].as_u64()?))).collect();
        let want: Vec<_> = (1..=7).flat_map(|n| [("text".to_string(), n), ("typed_frame".to_string(), n)]).collect();
        assert_eq!(evs, want);
    }

    #[gpui::test]
    fn with_the_trace_off_typing_lands_and_nothing_is_logged(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        frames::force(Some(false));
        show(&view, cx);
        activate(cx, true);
        type_text(cx, "hi");
        let (text, evs) = (field_text(cx), trace::take_logged_by(me));
        frames::force(None);
        assert_eq!(text, "hi");
        assert!(evs.is_empty(), "{evs:?}");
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
        let field = field(&view, cx);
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

    // --- ⌘↩

    /// What a saving panel's test reads: the app state and its controller, what the hooks were given, what the shell
    /// heard (`saving_panel`), the inputs raised, and the shell host's handle over the window.
    struct Saves {
        st: Arc<AppState>,
        ctl: Rc<ComposeCtl>,
        heard: Rc<Heard>,
        shell: Rc<RefCell<Vec<&'static str>>>,
        raised: Raised,
        _ui: Rc<crate::panel::PanelUiHandle>,
    }

    impl Saves {
        fn notes(&self) -> usize {
            note_files(self.st.store.root()).len()
        }

        fn line(&self) -> (Option<String>, bool) {
            let c = self.ctl.compose();
            (c.line().map(str::to_owned), c.line_is_error())
        }
    }

    /// A shown panel over `f`'s app state, its saves going to a stand-in for the shell: the gate is heard as "begin" and
    /// "end", and a save that lets the panel go is "saved", then the panel is released and hidden through the handle the
    /// shell host holds (`Input::Saved`).
    fn saving_panel(cx: &mut TestAppContext, f: impl FnOnce(&mut AppState)) -> (Entity<PanelView>, &mut VisualTestContext, Saves) {
        use crate::panel::ops::PanelUi as _;
        use crate::panel::{Panel, PanelUiHandle};
        let (dir, deps, heard) = deps_with(Default::default(), Box::new(NoSpell), f);
        let (st, ctl, raised) = (deps.st.clone(), deps.ctl.clone(), Raised::default());
        let r = raised.clone();
        let (view, cx) = testrig::open(cx, move |window, cx| {
            keys::bind_panel(cx);
            let raise = move |i| {
                // The notes folder stays for as long as the view.
                let _ = &dir;
                r.borrow_mut().push(i)
            };
            PanelView::new(Rc::new(raise), deps, window, cx)
        });
        let window = cx.window_handle().downcast::<gpui_component::Root>().expect("the rig's root view");
        let ui = Rc::new(cx.update(|_, cx| PanelUiHandle::new(&Panel { window, view: view.clone() }, cx)));
        let shell = Rc::new(RefCell::new(Vec::new()));
        let (g, s, u) = (shell.clone(), shell.clone(), Rc::downgrade(&ui));
        ctl.set_save_hooks(SaveHooks {
            gate: Rc::new(move |on| g.borrow_mut().push(if on { "begin" } else { "end" })),
            saved: Rc::new(move || {
                s.borrow_mut().push("saved");
                let ui = u.upgrade().expect("the handle");
                ui.release();
                ui.hidden();
            }),
        });
        show(&view, cx);
        (view, cx, Saves { st, ctl, heard, shell, raised, _ui: ui })
    }

    /// ⌘↩, and the job task's turn that runs the save.
    fn cmd_return(cx: &mut VisualTestContext) {
        keys(cx, "secondary-enter");
        run_deferred();
        cx.run_until_parked();
    }

    /// What the saves sent land, as the loop would have them: the I/O worker ran them, the stalled lines due ran, what
    /// came back landed, and the view took it.
    fn land(s: &Saves, cx: &mut VisualTestContext) {
        s.st.io.settle();
        notrino_app::service::poll_stalled();
        s.ctl.land_came_back();
        settle(cx);
    }

    fn editor_text(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> String {
        view.read_with(cx, |v, cx| v.text(cx))
    }

    /// What an input method composes isn't text yet: ⌘↩ over it saves nothing, hides nothing and raises nothing. Once
    /// it is committed, ⌘↩ saves it with the rest.
    #[gpui::test]
    fn cmd_return_mid_composition_saves_nothing(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "ab");
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        cmd_return(cx);
        assert_eq!((s.notes(), s.shell.borrow().len(), s.raised.borrow().len()), (0, 0, 0), "{:?}", s.shell.borrow());
        commit_text(cx, &f, "日本");
        cmd_return(cx);
        let notes = note_files(s.st.store.root());
        assert_eq!(notes.len(), 1);
        let body = notrino_core::frontmatter::parse(&std::fs::read_to_string(&notes[0]).unwrap()).unwrap().body;
        assert_eq!(body.trim(), "ab日本");
    }

    /// ⌘↩ over a box with nothing to save (spaces here) is nothing, decided at the key: a letter typed before the job
    /// task's turn isn't saved by it. The next ⌘↩ saves.
    #[gpui::test]
    fn cmd_return_over_a_blank_box_saves_nothing(cx: &mut TestAppContext) {
        let (_, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "  ");
        keys(cx, "secondary-enter");
        type_text(cx, "x");
        run_deferred();
        cx.run_until_parked();
        assert_eq!((s.notes(), s.shell.borrow().len(), s.raised.borrow().len()), (0, 0, 0), "{:?}", s.shell.borrow());
        cmd_return(cx);
        assert_eq!(*s.shell.borrow(), ["begin", "end", "saved"]);
    }

    /// The panel stays (the drafts folder refused the text at ⌘↩), and an input method composes when the save lands
    /// with the text unchanged. `answer` stands in for the input method's when told to drop the composition. Returned
    /// with the panel: what each time it was told found, whether the field still composed and its committed text.
    fn late_clear_mid_composition(
        cx: &mut TestAppContext,
        answer: impl Fn(&Entity<TextareaState>, &mut Window, &mut App) + 'static,
    ) -> (Entity<PanelView>, &mut VisualTestContext, Saves, Vec<(bool, String)>) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        let ops = FakePanel::new();
        let o = ops.clone();
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_ops(o, window, cx)));
        ops.show_at(CARD);
        s.st.refuse_drafts();
        type_text(cx, "a");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        let (f, editor) = (field(&view, cx), view.read_with(cx, |v, _| v.editor.clone()));
        mark_text(cx, &f, "にほ");
        let (handle, app, found) = (cx.window_handle(), cx.to_async(), Rc::new(RefCell::new(Vec::new())));
        let found_it = found.clone();
        *ops.on_discard.borrow_mut() = Some(Box::new(move || {
            let mut app = app.clone();
            let _ = handle.update(&mut app, |_, window, cx| {
                found_it.borrow_mut().push((f.read(cx).is_composing(), editor.read(cx).text(cx)));
                answer(&f, window, cx);
            });
        }));
        drop(hold);
        land(&s, cx);
        s.st.allow_drafts();
        let found = found.take();
        (view, cx, s, found)
    }

    /// Review Minor 3: a late save that clears the editor mid-composition ends the composition as a hide does, the
    /// input method told first, while the field still holds it; then the field. Nothing it held comes into the blank
    /// box.
    #[gpui::test]
    fn a_late_clear_mid_composition_tells_the_input_method_first(cx: &mut TestAppContext) {
        let (view, cx, s, found) = late_clear_mid_composition(cx, |_, _, _| {});
        assert_eq!(found, [(true, "a".to_string())], "told once, while the field still composed");
        let f = field(&view, cx);
        assert_eq!(f.read_with(cx, |f, _| (f.text().to_string(), f.is_composing())), (String::new(), false));
        assert_eq!((s.notes(), s.ctl.compose().text.clone()), (1, String::new()));
        type_text(cx, "b");
        assert_eq!(editor_text(&view, cx), "b");
    }

    /// The input method answers by committing what it composed: that is newer text, and it stays, as at a late save
    /// that lands after more typing. The editor and the controller agree on it.
    #[gpui::test]
    fn a_late_clear_keeps_what_the_input_method_commits_in_answer(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;
        let (view, cx, s, found) = late_clear_mid_composition(cx, |f, window, cx| {
            f.update(cx, |f, cx| f.replace_text_in_range(None, "日本", window, cx));
        });
        assert_eq!(found, [(true, "a".to_string())]);
        assert_eq!((editor_text(&view, cx), s.ctl.compose().text.clone()), ("a日本".into(), "a日本".into()));
        assert_eq!(s.notes(), 1);
    }

    /// ⌘↩ tells the shell it begins and ends, then lets the panel go: the note holds the text, and the field is blank.
    #[gpui::test]
    fn cmd_return_saves_through_the_shell_and_hides(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "hello");
        cmd_return(cx);
        assert_eq!(*s.shell.borrow(), ["begin", "end", "saved"]);
        land(&s, cx);
        let notes = note_files(s.st.store.root());
        assert_eq!(notes.len(), 1);
        assert!(std::fs::read_to_string(&notes[0]).unwrap().contains("hello"));
        assert_eq!(editor_text(&view, cx), "");
        assert!(drafts(&s.st).is_empty(), "the note has it");
    }

    #[gpui::test]
    fn compose_save_toasts_saved_after_hide(cx: &mut TestAppContext) {
        let (_, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "hello");
        cmd_return(cx);
        land(&s, cx);
        assert_eq!(s.heard.said(), ["Saved"], "an info toast goes to the tray");
    }

    /// The panel stays (the drafts folder refused the text at ⌘↩): the save lands while more is typed. One note, one
    /// "Saved", and the newer text stays. Landing with the text as it was, the editor is cleared as a save would.
    #[gpui::test]
    fn a_late_save_clears_the_editor_only_if_the_text_is_unchanged(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        s.st.refuse_drafts();
        type_text(cx, "a");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        type_text(cx, "b");
        drop(hold);
        land(&s, cx);
        assert_eq!(editor_text(&view, cx), "ab");
        assert_eq!(s.line().0.as_deref(), Some("Saved"));
        assert_eq!(s.notes(), 1);
        let hold = s.st.io.hold();
        cmd_return(cx);
        drop(hold);
        land(&s, cx);
        s.st.allow_drafts();
        assert_eq!((editor_text(&view, cx), s.ctl.compose().text.clone()), (String::new(), String::new()));
        assert_eq!(s.notes(), 2);
    }

    /// ⌘↩ on a notes folder that doesn't answer (held here): the panel hides at once, its text a kept draft and nothing
    /// said yet. Once the save lands, "Saved" goes to the icon and the draft goes: the note has it.
    #[gpui::test]
    fn cmd_return_hides_at_once_and_saved_follows(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "a");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end", "saved"], "the save hides the panel");
        assert_eq!(s.ctl.compose().text, "", "the hide took the text");
        assert!(s.heard.said().is_empty(), "nothing said yet");
        assert_eq!(drafts(&s.st), ["a"], "a kept draft holds it");
        assert_eq!(s.notes(), 0);
        drop(hold);
        land(&s, cx);
        assert_eq!(s.heard.said(), ["Saved"]);
        assert_eq!(s.notes(), 1);
        assert!(drafts(&s.st).is_empty(), "the note has it");
        show(&view, cx);
        assert_eq!(editor_text(&view, cx), "", "the next show is blank");
    }

    /// Review Focus 4: ⌘↩ while an earlier write is out past its limit (100 ms here; no poll ran, so no line was up
    /// before). The save is refused at once: the panel stays with its text and today's line, and nothing is sent.
    #[gpui::test]
    fn a_refused_save_keeps_the_panel_and_its_text(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |st| st.timeouts.save = Duration::from_millis(100));
        let hold = s.st.io.hold();
        let earlier = notrino_app::service::send_save(&s.st, || Ok::<(), notrino_app::error::AppError>(())).ok();
        std::thread::sleep(Duration::from_millis(150));
        type_text(cx, "a");
        let sent = s.st.io.queued();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        assert_eq!(editor_text(&view, cx), "a");
        assert_eq!(s.line(), (Some("Notes folder isn't responding · text kept here".into()), true));
        assert_eq!(s.st.io.queued(), sent, "nothing was sent");
        drop(hold);
        drop(earlier);
        land(&s, cx);
        assert_eq!(s.notes(), 0);
    }

    /// Review Focus 5: the drafts folder refuses the keep at ⌘↩. The save is still sent, but the panel stays with the
    /// text and the draft line until it lands; then the editor clears and "Saved" shows.
    #[gpui::test]
    fn a_refused_keep_at_save_keeps_the_panel_open_until_the_save_lands(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        s.st.refuse_drafts();
        type_text(cx, "a");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        assert_eq!(editor_text(&view, cx), "a");
        assert_eq!(s.line(), (Some("Draft couldn't be saved anywhere · text kept here".into()), true));
        assert_eq!(s.st.io.queued(), 1, "the save went");
        drop(hold);
        land(&s, cx);
        s.st.allow_drafts();
        assert_eq!(s.notes(), 1);
        assert_eq!((editor_text(&view, cx), s.ctl.compose().text.clone()), (String::new(), String::new()));
        assert_eq!(s.line().0.as_deref(), Some("Saved"));
        assert!(s.heard.said().is_empty(), "the panel showed it");
    }
}

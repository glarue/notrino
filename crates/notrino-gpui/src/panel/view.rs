//! The panel's view: the card at the window's bottom, with the editor, the screenshot chip and the footer, and what it
//! draws over itself (the popup, the line's bubble, the prompt a discard asks first). Its inputs go to the shell through
//! `raise`. The card is as tall as `Room` lets it be, and the view tells the room what its text wants. What is typed
//! goes to the compose controller (`ComposeCtl`), which keeps it.
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{canvas, deferred, div, prelude::*, px, AnyElement, App, Context, DispatchPhase, Div, DragMoveEvent, Entity};
use gpui::{ExternalPaths, FocusHandle, Focusable, KeyContext, KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent};
use gpui::{Pixels, Point, Size};
use gpui::{RenderImage, Subscription, Window};
use gpui_component::input::{Redo, Undo};
use gpui_component::native_menu::NativeMenu;
use notrino_app::appstate::AppState;
use notrino_app::placement::Rect;
use notrino_app::panel::compose::LineAction;
use notrino_app::settings::store::{Apply, SettingsStore};
use notrino_app::shell::Input;
use notrino_app::sizer::Claim;
use notrino_app::spell::SpellChecker;
use notrino_app::theme::tokens::Tokens;
use notrino_core::Settings;

use super::chips::{self, CHIP_H, PICTURE_H};
use super::compose_ctl::ComposeCtl;
use super::editor::{Editor, EditorEvent};
use super::footer::{self, Measured, FORMAT_BAR_H};
use super::frames::{self, Frames};
use super::intake::{self, Drops, WaysIn};
use super::menu::{self, Item};
use super::ops::{NullPanel, PanelOps};
use super::popup::{AtCaret, CaretPopup};
use super::prompt::{self, Bubble, Confirm};
use super::room::{Room, CHROME_H, EDITOR_MAX, EDITOR_MIN, PAD, PAD_TOP};
use super::spelling::Speller;
use super::{CARD_RADIUS, PANEL_W};
use crate::dispatch::defer_native;
use crate::fonts::Fonts;
use crate::keys::{self, LineButton, NewNote, OpenBrowse, OpenMenu, OpenRecent, OpenSearch, OpenSettings, QuitApp};
use crate::keys::{PopupAccept, PopupClose, PopupDown, PopupUp, RestoreDraft, Save, SwitchMode, ToggleFormatBar};
use crate::keys::{AttachPicture, ConfirmNo, Discard, Screenshot, ToggleAutoShot, ToggleSpelling};
use crate::settings::{MotionGlobal, SettingsGlobal};
use crate::theme::{color, ThemeGlobal, FONT_PX};

/// The card's outline. It takes its room from the padding, as the Slint app draws it over the card.
const BORDER: f32 = 1.0;

/// What the panel has of the app. Made at launch: the settings store takes a settings file changed later for a hand
/// edit, which it keeps.
pub struct PanelDeps {
    st: Arc<AppState>,
    ctl: Rc<ComposeCtl>,
    redraw: Redraw,
    settings: SettingsStore,
    speller: Rc<Speller>,
    /// Where pictures come in from (`with_ways_in`).
    ways: Rc<RefCell<WaysIn>>,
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
        let ways = Rc::new(RefCell::new(WaysIn::none()));
        PanelDeps { settings: SettingsStore::new(now, settings_path, Box::new(Panel)), st, ctl, redraw, speller, ways }
    }

    /// Pictures come in from `w`'s dialog and clipboard: the system's, given at launch (`intake::system`). Until then,
    /// from none (`WaysIn::none`).
    pub fn with_ways_in(self, w: WaysIn) -> PanelDeps {
        *self.ways.borrow_mut() = w;
        self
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
    /// Aa's bar shows.
    format_bar: bool,
    measured: Rc<Measured>,
    bubble: Option<Open>,
    /// The `#` and `[[` popup at the caret (`follow`).
    popup: CaretPopup,
    /// The prompt a discard asks first, while it asks (`ask_discard`).
    asking: Option<Asking>,
    /// The prompt's keyboard: while it asks, the keys go to it and not to the editor.
    confirm_focus: FocusHandle,
    /// The screenshot's thumbnail, as its data URL and as the chip draws it (`sync_thumb`).
    thumb: Option<(String, Option<Arc<RenderImage>>)>,
    /// Files dragged into the window, and their drop (`intake::Drops`).
    drops: Rc<Drops>,
    _subscriptions: Vec<Subscription>,
}

/// The bubble while it is open: how large it is, and the room it claimed above the card, which it waits for.
struct Open {
    bubble: Bubble,
    size: Size<Pixels>,
    claim: i32,
}

/// The prompt while it asks: how large it is, the room it claimed above the card, which it waits for, and whether it
/// has been drawn: until then Return says nothing (the Slint app's `popup-ok`).
struct Asking {
    confirm: Confirm,
    size: Size<Pixels>,
    claim: i32,
    drawn: Rc<Cell<bool>>,
}

impl PanelView {
    pub fn new(raise: Rc<dyn Fn(Input)>, deps: PanelDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pause = cx.global::<MotionGlobal>().0.editor.undo_pause();
        let placeholder = format!("Type a thought · {} saves · {} recent", keys::label("cmd-enter"), keys::label("alt-up"));
        let speller = deps.speller.clone();
        let editor = cx.new(|cx| Editor::new(pause, placeholder.into(), speller.clone(), window, cx));
        let field = editor.read(cx).field().clone();
        let (ctl, ways, attach_ctl) = (deps.ctl.clone(), deps.ways.clone(), deps.ctl.clone());
        editor.update(cx, |e, _| {
            e.set_pictures(
                Rc::new(move |item| {
                    let ways = ways.borrow().clone();
                    intake::on_paste(&ctl, &ways, item)
                }),
                Rc::new(move || attach_ctl.picked_for().is_some()),
            )
        });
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
                cx.notify(); // where the mark goes
            }),
        ];
        deps.redraw.set(Self::redraw_hook(window, cx));
        let ops: Rc<dyn PanelOps> = Rc::new(NullPanel::default());
        let room = Self::room_over(ops.clone(), window, cx);
        let popup = CaretPopup::new(editor.clone(), deps.st.clone(), deps.ctl.clone());
        PanelView {
            raise,
            deps,
            editor,
            focus: cx.focus_handle(),
            room,
            ops,
            ending: Cell::new(false),
            frames: Rc::default(),
            format_bar: false,
            measured: Rc::default(),
            bubble: None,
            popup,
            asking: None,
            confirm_focus: cx.focus_handle(),
            thumb: None,
            drops: Rc::default(),
            _subscriptions,
        }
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
        // A note just saved is in the next `[[`.
        if self.deps.ctl.take_notes_changed() {
            self.popup.forget_link_sources();
        }
        // The bubble shows the line it opened on: another line closes it.
        let line = self.deps.ctl.compose().line_full();
        if self.bubble.as_ref().is_some_and(|b| line.as_deref() != Some(&*b.bubble.text)) {
            self.close_bubble(cx);
        }
        if self.editor.read(cx).is_composing() {
            if self.deps.ctl.has_load() && !self.ending.replace(true) {
                self.load_after_composition(window, cx);
            }
        } else {
            self.load_if_any(window, cx);
        }
        self.fit(cx); // the chip came or went
        cx.notify();
    }

    /// The editor takes the text the controller has for it, if it has any (`ComposeCtl::take_load`). True if it did.
    /// Unless the controller's text has moved on since: a key that landed between a late save's clear and this redraw
    /// is newer, and stays (every load is the controller's text when it is made).
    fn load_if_any(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let ctl = &self.deps.ctl;
        let Some(text) = ctl.take_load().filter(|t| *t == ctl.compose().text) else { return false };
        self.editor.update(cx, |e, cx| e.load(&text, window, cx));
        true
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

    /// Pictures come in from `w` from here on (`PanelDeps::with_ways_in`).
    #[cfg(test)]
    pub(crate) fn set_ways_in(&self, w: WaysIn) {
        *self.deps.ways.borrow_mut() = w;
    }

    /// "Attach Picture…": the dialog, from its own task (`intake::attach_picture`).
    fn attach_picture(&mut self, _: &AttachPicture, window: &mut Window, cx: &mut Context<Self>) {
        let ways = self.deps.ways.borrow().clone();
        intake::attach_picture(&self.deps.ctl, ways, self.raise.clone(), window, cx);
    }

    /// Kept for the view's life (the window's): `panel::open` keeps the system light/dark observer here.
    pub(super) fn keep(&mut self, s: Subscription) {
        self._subscriptions.push(s);
    }

    /// A new show, on `card`, at rest: blank, or with the text a dismissal the drafts folder refused kept.
    pub fn fresh_show(&mut self, card: Rect, work: Rect, window: &mut Window, cx: &mut Context<Self>) {
        self.room.shown(card, work);
        self.bubble = None;
        self.asking = None;
        self.popup.reset();
        self.deps.ctl.fresh_show();
        self.load_from_ctl(window, cx);
        self.frames.new_show();
        cx.notify();
    }

    /// Gives the editor GPUI's focus (and starts its caret, which blinks once the window is active). While the prompt
    /// asks, the prompt gets it instead: a raise (the hotkey, the screenshot's hotkey, the tray's New Note) never takes
    /// the keyboard from under it.
    pub fn focus_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            window.focus(&self.confirm_focus, cx);
            return;
        }
        self.editor.update(cx, |e, cx| e.focus(window, cx));
        self.note_focus(window, cx);
    }

    /// The window is gone: the popup first, so it follows nothing done to the editor here; the prompt closes with no
    /// answer. Then what is being composed goes, and the committed text is kept as a dismissed draft
    /// (`ComposeCtl::hidden`). The editor is left blank, or with the text the drafts folder refused.
    pub fn hidden(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup.reset();
        self.room.hidden();
        self.bubble = None;
        self.asking = None;
        let text = self.editor.update(cx, |e, cx| {
            e.drop_composition(window, cx);
            e.text(cx)
        });
        self.deps.ctl.hidden(&text);
        self.load_from_ctl(window, cx);
        // A hidden window may draw nothing until the next show.
        self.sync_thumb(window, cx);
    }

    /// The thumbnail for the screenshot compose holds: made once per screenshot (`chips::thumb`), and the last one freed
    /// as it goes or changes (GPUI frees no image it is handed).
    fn sync_thumb(&mut self, window: &mut Window, cx: &mut App) {
        let c = self.deps.ctl.compose();
        let want = c.shot.as_ref();
        if want.map(|s| &s.thumb) == self.thumb.as_ref().map(|(t, _)| t) {
            return;
        }
        if let Some((_, Some(old))) = self.thumb.take() {
            cx.drop_image(old, Some(window));
        }
        self.thumb = want.map(|s| (s.thumb.clone(), chips::thumb(s)));
    }

    /// The chip's thumbnail, if the screenshot's decoded.
    pub(super) fn thumb_image(&self) -> Option<Arc<RenderImage>> {
        self.thumb.as_ref().and_then(|(_, i)| i.clone())
    }

    /// The chip shows: compose holds a screenshot.
    fn chip_shows(&self) -> bool {
        self.deps.ctl.compose().shot.is_some()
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
                self.follow(true, cx);
            }
            EditorEvent::Moved => self.follow(false, cx),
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
    pub(super) fn pressed(&mut self, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        if editor.is_composing() && editor.pressed_at() != Some(ev.position) {
            let ops = self.ops.clone();
            defer_native(move || ops.complete_composition());
        }
    }

    /// What the card holds besides the editor: the padding and the footer, and the chips and Aa's bar while they show.
    fn chrome_h(&self) -> i32 {
        let pictures = PICTURE_H * self.deps.ctl.compose().pictures.len() as i32;
        CHROME_H + if self.chip_shows() { CHIP_H } else { 0 } + pictures + if self.format_bar { FORMAT_BAR_H } else { 0 }
    }

    /// Asks for the card its text wants. The same again costs nothing.
    fn fit(&self, cx: &mut Context<Self>) {
        let text_h = self.editor.read(cx).content_h(cx).ceil() as i32;
        self.room.want(self.chrome_h() + text_h.clamp(EDITOR_MIN, EDITOR_MAX), cx);
    }

    /// A key in the card, after the bindings let it go on (the field's Escape does, with nothing to do): Esc closes the
    /// innermost thing, the popup, the bubble or the prompt, and else the panel. The popup's own Esc
    /// (`CaretPopup::escape`) goes first where the field has the keyboard, and the prompt's (`ConfirmNo`) where it has
    /// it. Held, it does nothing after its first step. A key while an input method composes never gets here: the editor
    /// keeps Esc then.
    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.keystroke.key != "escape" || ev.keystroke.modifiers.modified() {
            return;
        }
        cx.stop_propagation();
        if ev.is_held || self.popup.close(&self.room, cx) || self.close_bubble(cx) || self.answer(false, window, cx) {
            return;
        }
        (self.raise)(Input::Esc);
    }

    /// The footer's ×.
    pub(super) fn close(&self) {
        (self.raise)(Input::Close);
    }

    fn quit(&mut self, _: &QuitApp, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::Quit);
    }

    /// ⌘↩: the compose controller saves the committed text (`ComposeCtl::save`), on the job task's next turn, outside
    /// any GPUI update: the hide that follows hides the window. Nothing while an input method composes: what it holds
    /// isn't text yet, and the key may be its own. Nothing over a box with nothing to save (`ComposeCtl::can_save`).
    /// What the link picker searches is out of date then.
    pub(super) fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() || !self.deps.ctl.can_save() {
            return;
        }
        self.popup.forget_link_sources();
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

    pub(super) fn format_bar(&self) -> bool {
        self.format_bar
    }

    pub(super) fn measured(&self) -> &Rc<Measured> {
        &self.measured
    }

    /// Aa: its bar shows or goes, and the card asks for its 30 px or gives them back.
    pub(super) fn toggle_format_bar(&mut self, cx: &mut Context<Self>) {
        self.format_bar = !self.format_bar;
        self.fit(cx);
        cx.notify();
    }

    /// The bar's B and I: the selection is wrapped in `marker`, as ⌘B and ⌘I do (`Editor::wrap`).
    pub(super) fn wrap(&mut self, marker: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |e, cx| e.wrap(marker, window, cx));
    }

    /// ⌥⌘Z, ↺, the menu's row, and ⌘Z over a box that holds nothing (`undo_passed_on`): the newest draft of a new note
    /// comes back into the editor, its caret at the end, with nothing to undo (`ComposeCtl::restore`). Nothing while an
    /// input method composes.
    pub(super) fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.read(cx).is_composing() {
            return;
        }
        let text = self.text(cx);
        // A load is no edit, so it isn't traced as one; the bench types on from the restored text's length.
        if self.deps.ctl.restore(&text) && self.load_if_any(window, cx) && frames::on() {
            self.frames.edited(&self.text(cx));
        }
        cx.notify();
    }

    /// The field's Undo with nothing to undo goes on to here (pick 2): over a box that holds nothing it restores.
    fn undo_passed_on(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.text(cx).is_empty() {
            self.restore(window, cx);
        }
    }

    /// The drafts listed again, which draws the footer again, and then the ⋯ menu's rows: Restore is right as it opens.
    pub(super) fn relist_drafts_and_menu_items(&self) -> Vec<Item> {
        let ctl = &self.deps.ctl;
        ctl.refresh_drafts();
        footer::menu_items(&ctl.compose(), ctl.top(), cfg!(target_os = "macos"))
    }

    /// The ⋯ menu, the system's, at its button (`menu_at`); nothing before the button is drawn. It runs from a task of
    /// its own (`NativeMenu::show`); a row picked comes back as its action, to the keyboard's element, and on to the card.
    pub(super) fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.relist_drafts_and_menu_items();
        if let Some(at) = self.menu_at(&items, window) {
            menu::build(items, NativeMenu::new()).show(at, window, cx);
        }
    }

    /// Where the ⋯ menu of `items` opens, at ⋯ as the last frame drew it (`footer::menu_at`), with the room above it up
    /// to the work area's top.
    fn menu_at(&self, items: &[Item], window: &Window) -> Option<Point<Pixels>> {
        let button = self.measured.more.get()?;
        let card_top = window.viewport_size().height - px(self.room.card_h() as f32);
        Some(footer::menu_at(items, button, button.top() - card_top + px(self.room.room_above() as f32)))
    }

    /// A click on the cut line: the bubble opens with the line whole (or closes). It claims the room it reaches past the
    /// card's top first (none in a card with room) and is drawn once the window has it (`Room::has_room`).
    pub(super) fn toggle_bubble(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_bubble(cx) {
            return;
        }
        let (Some(text), Some(line)) = (self.deps.ctl.compose().line_full(), self.measured.line.get()) else { return };
        let bubble = Bubble { text: text.into() };
        let size = bubble.size(cx.global::<Fonts>().ui.clone(), window);
        let card_top = window.viewport_size().height - px(self.room.card_h() as f32);
        let claim = prompt::reach(size, line.top() - card_top);
        self.room.claim_above(Claim::Popup, claim, cx);
        self.bubble = Some(Open { bubble, size, claim });
        cx.notify();
    }

    /// Closes the bubble and gives its room back; false when it wasn't open.
    fn close_bubble(&mut self, cx: &mut Context<Self>) -> bool {
        if self.bubble.take().is_none() {
            return false;
        }
        self.room.release(Claim::Popup, cx);
        cx.notify();
        true
    }

    /// A press while the popup, the bubble or the prompt is open, which nothing under them gets: on the catcher under
    /// them, or on the popup off its rows (the Slint app's catcher under its popups). It goes no further, and the
    /// keyboard stays where it is. It commits what is being composed (`pressed`). A left one closes the popup; or it
    /// answers the prompt no; or it closes the bubble, and does what the line's button does when it is on it.
    pub(super) fn caught(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.prevent_default();
        cx.stop_propagation();
        self.pressed(ev, cx);
        if ev.button != MouseButton::Left || self.popup.close(&self.room, cx) || self.answer(false, window, cx) {
            return;
        }
        let on_button = self.measured.button.get().is_some_and(|b| b.contains(&ev.position));
        self.close_bubble(cx);
        if on_button {
            self.line_button(window, cx);
        }
    }

    /// The trash button, ⇧⌘⌫ and the ⋯ menu's Discard Draft: the prompt asks first (`ComposeCtl::discard_question`),
    /// and nothing unless discard applies. Any other popup closes. The prompt claims the room it reaches past the card's
    /// top first (none in a card with room), over the trash button (or ⋯ beside it, before the trash button is drawn),
    /// and is drawn once the window has it (`Room::has_room`). It takes the keyboard, so no key but its own acts. Nothing
    /// while an input method composes, nor before the footer is drawn.
    pub(super) fn ask_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asking.is_some() || self.editor.read(cx).is_composing() {
            return;
        }
        let Some(anchor) = self.measured.trash.get().or(self.measured.more.get()) else { return };
        let text = self.text(cx);
        let Some(question) = self.deps.ctl.discard_question(&text) else { return };
        self.popup.close(&self.room, cx);
        self.close_bubble(cx);
        let confirm = Confirm { title: question.into(), action: "Discard".into() };
        let size = confirm.size(cx.global::<Fonts>().ui.clone(), window);
        let card_top = window.viewport_size().height - px(self.room.card_h() as f32);
        let claim = prompt::reach(size, anchor.top() - card_top);
        self.room.claim_above(Claim::Popup, claim, cx);
        self.asking = Some(Asking { confirm, size, claim, drawn: Rc::default() });
        self.focus_field(window, cx);
        cx.notify();
    }

    /// A key on the prompt that no binding of its own took, as the Slint app's: Return says yes, whatever else is held
    /// (⇧↩ and ⌘↩ too), but not a held one, and only once the prompt has been drawn (else a quick Return would discard
    /// with no prompt in sight). Every key stops here.
    fn confirm_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let drawn = self.asking.as_ref().is_some_and(|a| a.drawn.get());
        if ev.keystroke.key == "enter" && !ev.is_held && drawn {
            self.answer(true, window, cx);
        }
    }

    /// The prompt's answer: it closes and gives its room back, a yes discards the draft in the box
    /// (`ComposeCtl::discard`), and the editor gets the keyboard back, as after a ⋯ menu row. False when it wasn't open.
    fn answer(&mut self, yes: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.asking.take().is_none() {
            return false;
        }
        self.room.release(Claim::Popup, cx);
        if yes {
            let text = self.text(cx);
            self.deps.ctl.discard(&text);
            self.load_if_any(window, cx);
        }
        self.focus_field(window, cx);
        cx.notify();
        true
    }

    /// The popup follows the editor (`CaretPopup::follow`). One at a time: the popup opening closes the bubble.
    fn follow(&mut self, edited: bool, cx: &mut Context<Self>) {
        if self.popup.follow(edited, &self.room, cx) {
            self.close_bubble(cx);
        }
    }

    /// A click on the popup's row `i` (`CaretPopup::pick`).
    pub(super) fn pick_popup_row(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.popup.pick(i, &self.room, window, cx);
    }

    /// The popup as the frame being drawn has the caret, and where it goes in the window (`CaretPopup::at_caret`).
    pub(super) fn popup_at_caret(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(AnyElement, Point<Pixels>)> {
        self.popup.at_caret(&self.room, window, cx)
    }

    /// The line's button: Restart restarts to the update ready; Undo takes back the discard waiting
    /// (`ComposeCtl::undo_line`): its draft back in a box that holds nothing, else a row of the list. Undo does nothing
    /// while an input method composes.
    pub(super) fn line_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let action = self.deps.ctl.compose().line_button();
        match action {
            Some(LineAction::Restart) => (self.raise)(Input::RestartToUpdate),
            Some(LineAction::Undo) if !self.editor.read(cx).is_composing() => {
                let text = self.text(cx);
                self.deps.ctl.undo_line(&text);
                self.load_if_any(window, cx);
                cx.notify();
            }
            Some(LineAction::Undo) | None => {}
        }
    }

    /// ⌘N: over the new note it does nothing, and the text stays (a note's is 2b's).
    fn new_note(&mut self, _: &NewNote, _: &mut Window, _: &mut Context<Self>) {}

    /// ⌘, and the menu's Settings… row.
    fn open_settings(&mut self, _: &OpenSettings, _: &mut Window, _: &mut Context<Self>) {
        (self.raise)(Input::OpenSettings);
    }
}

/// The card, empty: its color, corners and outline (on Windows the panel's only edge). `k` is as see-through as the
/// card.
fn card(k: &Tokens) -> Div {
    div().bg(color(k.card)).rounded(px(CARD_RADIUS)).border_1().border_color(color(k.card_border))
}

impl Render for PanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_thumb(window, cx);
        let theme = cx.global::<ThemeGlobal>();
        let k = theme.tokens.see_through(theme.card_alpha);
        let ui_font = cx.global::<Fonts>().ui.clone();
        // The room gives at most what the text wanted (`fit`), so the editor takes all that is left of it.
        let card_h = self.room.card_h();
        let chrome_h = self.chrome_h();
        self.editor.update(cx, |e, cx| e.set_height(px((card_h - chrome_h).max(0) as f32), cx));
        // Over the trash button, or ⋯ beside it where the trash button isn't drawn; as the last frame drew them, before
        // the footer forgets the trash button.
        let anchor = self.measured.trash.get().or(self.measured.more.get());
        let footer = footer::footer(self, cx);
        let chip = self.chip_shows().then(|| chips::shot_chip(self, cx));
        let pictures = chips::picture_chips(self, cx);
        if !cx.has_active_drag() {
            self.drops.ended();
        }
        let window_w = window.viewport_size().width;
        let bubble = self.bubble.as_ref().filter(|b| self.room.has_room(b.claim)).zip(self.measured.line.get()).map(|(b, line)| {
            let at = prompt::place(b.size, line, window_w);
            let error = self.deps.ctl.compose().line_is_error();
            b.bubble.render(at, b.size, error, &k)
        });
        let confirm = self.asking.as_ref().filter(|a| self.room.has_room(a.claim)).zip(anchor).map(|(a, anchor)| {
            let at = prompt::place(a.size, anchor, window_w);
            let no = cx.listener(|v, _, window, cx| {
                v.answer(false, window, cx);
            });
            let yes = cx.listener(|v, _, window, cx| {
                v.answer(true, window, cx);
            });
            a.confirm.render(at, a.size, &k, a.drawn.clone(), no, yes)
        });
        // Over the card and under the popup, the bubble or the prompt, for as long as one is open. The wheel still
        // scrolls the text. While the prompt asks, it holds the keyboard, the prompt's keys (`keys::CONFIRM`) and its
        // Return (`confirm_key`), and the prompt is drawn on it.
        let catcher = (self.bubble.is_some() || self.popup.is_open() || self.asking.is_some()).then(|| {
            let catcher = div().absolute().top_0().left_0().size_full().block_mouse_except_scroll();
            let catcher = catcher.on_any_mouse_down(cx.listener(Self::caught));
            match self.asking.is_some() {
                true => catcher
                    .track_focus(&self.confirm_focus)
                    .key_context(keys::CONFIRM)
                    .on_key_down(cx.listener(Self::confirm_key))
                    .on_action(cx.listener(|this, _: &ConfirmNo, window, cx| {
                        this.answer(false, window, cx);
                    }))
                    .on_action(cx.listener(Self::quit))
                    .children(confirm),
                false => catcher,
            }
        });
        // Drawn last, at the caret of the frame being drawn.
        let popup = self.popup.is_open().then(|| deferred(AtCaret::new(cx.weak_entity())));
        let mut context = KeyContext::default();
        context.add(keys::PANEL);
        if self.popup.has_keys(cx) {
            context.add(keys::POPUP);
        }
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
            .key_context(context)
            .track_focus(&self.focus)
            // A press on the card leaves the keyboard where it is: GPUI would give it to the card.
            .on_any_mouse_down(cx.listener(|this, ev, window, cx| {
                window.prevent_default();
                this.pressed(ev, cx);
            }))
            .on_key_down(cx.listener(Self::key_down))
            // Before the field: what an undo or a redo does to the text opens no popup.
            .capture_action(cx.listener(|this, _: &Undo, _, cx| this.popup.hush(cx)))
            .capture_action(cx.listener(|this, _: &Redo, _, cx| this.popup.hush(cx)))
            .on_action(cx.listener(|this, _: &PopupUp, _, cx| this.popup.step(false, cx)))
            .on_action(cx.listener(|this, _: &PopupDown, _, cx| this.popup.step(true, cx)))
            .on_action(cx.listener(|this, _: &PopupAccept, window, cx| this.popup.accept(&this.room, window, cx)))
            .on_action(cx.listener(|this, _: &PopupClose, _, cx| this.popup.escape(&this.room, cx)))
            .on_action(cx.listener(Self::quit))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::toggle_spelling))
            .on_action(cx.listener(Self::undo_passed_on))
            .on_action(cx.listener(|this, _: &RestoreDraft, window, cx| this.restore(window, cx)))
            .on_action(cx.listener(Self::new_note))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(|this, _: &ToggleFormatBar, _, cx| this.toggle_format_bar(cx)))
            .on_action(cx.listener(|this, _: &OpenMenu, window, cx| this.open_menu(window, cx)))
            .on_action(cx.listener(|this, _: &LineButton, window, cx| this.line_button(window, cx)))
            .on_action(cx.listener(|this, _: &Discard, window, cx| this.ask_discard(window, cx)))
            .on_action(cx.listener(|this, _: &Screenshot, _, _| this.deps.ctl.toggle_shot()))
            .on_action(cx.listener(|this, _: &ToggleAutoShot, _, _| this.deps.ctl.toggle_auto_shot()))
            .on_action(cx.listener(Self::attach_picture))
            // Call 1: bound, and nothing yet.
            .on_action(|_: &OpenSearch, _, _| {})
            .on_action(|_: &OpenRecent, _, _| {})
            .on_action(|_: &OpenBrowse, _, _| {})
            .on_action(|_: &SwitchMode, _, _| {})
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
            .children(chip)
            .child(pictures)
            .child(footer)
            .children(footer::corner_mark(cx))
            .child(after.absolute().size_0());
        // Files dropped anywhere in the window (`intake::Drops`): GPUI makes the drop a mouse-up, which a listener on
        // the whole window sees, whatever is under the pointer and whatever came last, a key or a move.
        let (drops, ctl) = (self.drops.clone(), self.deps.ctl.clone());
        let (ops, raise) = (self.ops.clone(), self.raise.clone());
        let drop_in = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && cx.has_active_drag() {
                        drops.submitted(&ctl, &ops, &raise, cx);
                    }
                })
            },
        );
        // The window is larger than the card while something has room above it, and on Windows as the card shrinks.
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                this.drops.moved(ev.drag(cx), &this.ops);
            }))
            .child(drop_in.absolute().size_0())
            .child(card)
            .children(catcher)
            .children(bubble)
            .children(popup)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dispatch::run_deferred;
    use crate::panel::compose_ctl::tests::{current_draft, drafts, hooks, note_files, untouched, Heard, Held, NoScreen, Shades, DISCARDED, PROMPT};
    use crate::panel::compose_ctl::{Hooks, SaveHooks};
    use crate::panel::ops::FakePanel;
    use crate::panel::popup::HINT;
    use crate::panel::room::FOOTER_H;
    use crate::testrig::{self, by_role, click, commit_text, find, keys, mark_text, next_frame, tree, type_text};
    use gpui::{Bounds, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext};
    use gpui_component::input::TextareaState;
    use notrino_app::motion::config::{EditorCfg, MotionConfig};
    use notrino_app::spell::none::NoSpell;
    use notrino_app::trace;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    pub(crate) type Raised = Rc<RefCell<Vec<Input>>>;

    /// An app state with `settings` over an empty notes folder, and its settings file beside the folder; a compose
    /// controller on GPUI's loop (the rig installs it), its draft writer inline, with nowhere to send a notice.
    pub(crate) fn deps(settings: Settings, checker: Box<dyn SpellChecker>) -> (tempfile::TempDir, PanelDeps) {
        let (dir, deps, _) = deps_with(settings, checker, |_| {});
        (dir, deps)
    }

    /// `deps`, with `f` run on the app state first, and what the controller's hooks were given heard. Pictures come in
    /// from stand-ins no test may reach (`intake::tests::unreached_ways`).
    fn deps_with(settings: Settings, checker: Box<dyn SpellChecker>, f: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PanelDeps, Rc<Heard>) {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let root = dir.path().join("notes");
        std::fs::create_dir(&root).expect("a notes folder");
        let mut st = AppState::open(Settings { root, ..settings }).expect("the app state");
        st.capturer = NoScreen::watched();
        f(&mut st);
        let (st, redraw, heard) = (Arc::new(st), Redraw::default(), Rc::new(Heard::default()));
        let hooks = Hooks { redraw: redraw.hook(), ..hooks(&heard) };
        let ctl = ComposeCtl::new(st.clone(), crate::ui_loop::ui(), hooks);
        let file = dir.path().join("settings.toml");
        let deps = PanelDeps::new(st, ctl, redraw, file, checker).with_ways_in(intake::tests::unreached_ways());
        (dir, deps, heard)
    }

    const CARD: Rect = Rect { x: 100, y: 500, w: 640, h: 240 };
    const WORK: Rect = Rect { x: 0, y: 25, w: 1440, h: 875 };
    const QUIT: &str = "secondary-q";
    /// An editor's row as GPUI draws it, in whole px (the Slint app's is 20.67), and the space above and below its text.
    const ROW: i32 = 21;
    const TEXT_INSETS: i32 = 8;

    /// The panel's view on the rig, its inputs raised into a list.
    pub(crate) fn panel(cx: &mut TestAppContext) -> (Entity<PanelView>, &mut VisualTestContext, Raised) {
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
    pub(crate) fn panel_in_a_window(cx: &mut TestAppContext) -> (Entity<PanelView>, Rc<FakePanel>, &mut VisualTestContext) {
        let (view, ops, cx, _) = panel_in_a_window_raising(cx);
        (view, ops, cx)
    }

    /// `panel_in_a_window`, its inputs raised into a list.
    pub(crate) fn panel_in_a_window_raising(
        cx: &mut TestAppContext,
    ) -> (Entity<PanelView>, Rc<FakePanel>, &mut VisualTestContext, Raised) {
        let (view, cx, raised) = panel(cx);
        let ops = FakePanel::new();
        let o = ops.clone();
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_ops(o, window, cx)));
        show(&view, cx);
        ops.show_at(CARD);
        ops.calls.take();
        (view, ops, cx, raised)
    }

    /// What the shell host's show asks: `fresh_show`, then `focus_field`.
    pub(crate) fn show(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        show_on(view, cx, CARD, WORK);
    }

    /// `show`, with the card at `card` in the work area `work`.
    fn show_on(view: &Entity<PanelView>, cx: &mut VisualTestContext, card: Rect, work: Rect) {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.fresh_show(card, work, window, cx);
                v.focus_field(window, cx);
            })
        });
        cx.run_until_parked();
    }

    /// Whatever the last change still has to do to the window, done. The test fails here if anything reached the
    /// platform's screen (`untouched`), or the panel's dialog or clipboard (`intake::tests::unreached`).
    pub(crate) fn settle(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        next_frame(cx);
        run_deferred();
        cx.run_until_parked();
        untouched();
        intake::tests::unreached();
    }

    pub(crate) fn field(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Entity<TextareaState> {
        view.read_with(cx, |v, cx| v.editor.read(cx).field().clone())
    }

    pub(crate) fn field_text(cx: &mut VisualTestContext) -> String {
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

    /// Where the text and the footer's last buttons, Close then Save, are drawn in the card, which is at the window's
    /// bottom.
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
        let save = find(cx, "Save").and_then(|c| c.bounds).expect("Save was drawn");
        assert_eq!(f32::from(save.right()), 640. - 14.);
        let close = find(cx, "Close").and_then(|c| c.bounds).expect("Close was drawn");
        assert_eq!(f32::from(close.right()) + 6., f32::from(save.left()), "Close, then Save");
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

    /// Final review Minor 2: the shell host's hide through its handle, when the view can't be reached (the app is busy
    /// here). The controller still hides, with the last text it was handed: that is a dismissed draft, and the next
    /// show is blank.
    #[gpui::test]
    fn the_hosts_hide_keeps_the_text_when_the_view_cant_be_reached(cx: &mut TestAppContext) {
        use crate::panel::ops::PanelUi as _;
        use crate::panel::{Panel, PanelUiHandle};
        let (view, _ops, cx) = panel_in_a_window(cx);
        let window = cx.window_handle().downcast::<gpui_component::Root>().expect("the rig's root view");
        let ui = cx.update(|_, cx| PanelUiHandle::new(&Panel { window, view: view.clone() }, cx));
        let (st, ctl) = (state(&view, cx), ctl(&view, cx));
        type_text(cx, "ab");
        cx.update(|_, _| ui.hidden());
        cx.run_until_parked();
        assert!(!ctl.visible(), "hidden");
        assert_eq!(drafts(&st), ["ab"], "a dismissed draft");
        show(&view, cx);
        assert_eq!(editor_text(&view, cx), "", "the next show is blank");
        assert_eq!(drafts(&st), ["ab"]);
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

    /// The bench types at the end of a restored draft and counts from its `text`: a restore is traced as an edit is,
    /// one `text` with the restored length (characters, the break at the end too), then `typed_frame` for the frame
    /// that shows it.
    #[gpui::test]
    fn a_restore_is_traced_with_its_length_and_its_frame(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        activate(cx, true);
        seed_draft(&state(&view, cx), "héllo\nthere\n");
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        cx.update(|window, cx| view.update(cx, |v, cx| v.restore(window, cx)));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |v, cx| v.text(cx)), "héllo\nthere\n");
        let evs: Vec<_> = trace::take_logged_by(me)
            .iter()
            .filter(|e| e["ev"] == "text" || e["ev"] == "typed_frame")
            .filter_map(|e| Some((e["ev"].as_str()?.to_string(), e["len"].as_u64()?)))
            .collect();
        assert_eq!(evs, [("text".to_string(), 12), ("typed_frame".to_string(), 12)]);
    }

    #[gpui::test]
    fn with_the_trace_off_a_restore_lands_and_nothing_is_logged(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        activate(cx, true);
        seed_draft(&state(&view, cx), "old thought");
        let me = std::thread::current().id();
        trace::take_logged_by(me);
        frames::force(Some(false));
        cx.update(|window, cx| view.update(cx, |v, cx| v.restore(window, cx)));
        cx.run_until_parked();
        let (text, evs) = (field_text(cx), trace::take_logged_by(me));
        frames::force(None);
        assert_eq!(text, "old thought");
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

    /// Final review Minor 1: the panel stays (the drafts folder refused the text at ⌘↩), the save lands with the text
    /// unchanged and clears it, and a key lands before the redraw that takes the clear. The key's text is newer: it
    /// stays, and the editor and the controller agree on it.
    #[gpui::test]
    fn a_key_before_a_late_clears_redraw_stays(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        s.st.refuse_drafts();
        type_text(cx, "a");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        drop(hold);
        s.st.io.settle();
        notrino_app::service::poll_stalled();
        s.ctl.land_came_back();
        assert_eq!((s.ctl.compose().text.as_str(), editor_text(&view, cx)), ("", "a".into()), "cleared, not yet drawn");
        type_text(cx, "b");
        settle(cx);
        s.st.allow_drafts();
        assert_eq!((editor_text(&view, cx), s.ctl.compose().text.clone()), ("ab".into(), "ab".into()));
        assert_eq!(s.notes(), 1);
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

    // --- the footer, the ⋯ menu, the panel's keys, restore, and the line with its bubble

    /// The view's app state.
    pub(crate) fn state(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Arc<AppState> {
        view.read_with(cx, |v, _| v.deps.st.clone())
    }

    pub(crate) fn ctl(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Rc<ComposeCtl> {
        view.read_with(cx, |v, _| v.deps.ctl.clone())
    }

    fn caret(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |v, cx| v.editor.read(cx).caret(cx))
    }

    /// What the shell host's hide asks.
    pub(crate) fn hide(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| view.update(cx, |v, cx| v.hidden(window, cx)));
        cx.run_until_parked();
    }

    /// A dismissed draft of a new note, `text`, as a hide keeps one.
    fn seed_draft(st: &AppState, text: &str) {
        let now = chrono::Local::now().fixed_offset();
        assert!(notrino_app::service::dismiss_logic(st, Some(text), None, None, None, None, &[], now).entry.is_some());
    }

    /// `panel`, with what the controller's hooks were given heard.
    pub(crate) fn panel_hearing(cx: &mut TestAppContext) -> (Entity<PanelView>, &mut VisualTestContext, Raised, Rc<Heard>) {
        let raised = Raised::default();
        let r = raised.clone();
        let (dir, deps, heard) = deps_with(Default::default(), Box::new(NoSpell), |_| {});
        let (view, cx) = testrig::open(cx, move |window, cx| {
            keys::bind_panel(cx);
            let raise = move |i| {
                // The notes folder stays for as long as the view.
                let _ = &dir;
                r.borrow_mut().push(i)
            };
            PanelView::new(Rc::new(raise), deps, window, cx)
        });
        (view, cx, raised, heard)
    }

    /// `n` on the footer's line, drawn.
    fn say(view: &Entity<PanelView>, cx: &mut VisualTestContext, n: notrino_app::error::Notice) {
        ctl(view, cx).notify(n);
        settle(cx);
    }

    /// A line too long for the footer.
    const LONG: &str = "Notes folder isn't responding · text kept here";

    /// The bubble showing `LONG`, if it is drawn.
    fn bubble(cx: &mut VisualTestContext) -> Option<testrig::Found> {
        bubble_of(cx, LONG)
    }

    /// The bubble showing `text`, if it is drawn.
    fn bubble_of(cx: &mut VisualTestContext, text: &str) -> Option<testrig::Found> {
        by_role(cx, "Tooltip").into_iter().find(|f| f.label == text)
    }

    /// The room the bubble claims above the card, if it claims any.
    fn claim(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Option<i32> {
        view.read_with(cx, |v, _| v.room.claim(Claim::Popup))
    }

    /// The card's top in the window.
    fn card_top(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Pixels {
        let h = view.read_with(cx, |v, _| v.room.card_h());
        cx.update(|window, _| window.viewport_size().height) - px(h as f32)
    }

    /// The ⋯ menu's row `label` picked: the system hands its action to the keyboard's element (`NativeMenu`).
    fn pick(view: &Entity<PanelView>, cx: &mut VisualTestContext, label: &str) {
        let items = view.read_with(cx, |v, _| v.relist_drafts_and_menu_items());
        let action = items.into_iter().find_map(|i| match i {
            Item::Row { label: l, action, enabled: true, .. } if l == label => Some(action),
            _ => None,
        });
        let action = action.unwrap_or_else(|| panic!("no row {label:?} that is on"));
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
    }

    /// Whether the ⋯ menu's row `label` is on.
    fn row_on(view: &Entity<PanelView>, cx: &mut VisualTestContext, label: &str) -> bool {
        let items = view.read_with(cx, |v, _| v.relist_drafts_and_menu_items());
        items.iter().any(|i| matches!(i, Item::Row { label: l, enabled: true, .. } if l == label))
    }

    /// Esc pressed, and held for `repeats` more that the system sends while it is down.
    fn held_escape(cx: &mut VisualTestContext, repeats: usize) {
        let esc = gpui::Keystroke::parse("escape").expect("a key");
        for held in std::iter::once(false).chain(std::iter::repeat_n(true, repeats)) {
            cx.simulate_event(gpui::KeyDownEvent { keystroke: esc.clone(), is_held: held, prefer_character_input: false });
        }
        cx.simulate_event(gpui::KeyUpEvent { keystroke: esc });
    }

    #[gpui::test]
    fn the_footer_buttons_have_their_names(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let buttons: Vec<String> = by_role(cx, "Button").into_iter().map(|f| f.label).collect();
        for name in ["Search", "Recent notes", "Browse notes", "More actions", "Bold and italic", "Close", "Save"] {
            assert!(buttons.iter().any(|b| b == name), "{name}: {buttons:?}");
        }
        assert_eq!(buttons.iter().any(|b| b == "Attach screenshot"), cfg!(target_os = "macos"), "{buttons:?}");
    }

    #[gpui::test]
    fn search_recent_and_browse_do_nothing_yet(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        type_text(cx, "ab");
        for name in ["Search", "Recent notes", "Browse notes"] {
            click(cx, name);
        }
        keys(cx, "secondary-f alt-up secondary-shift-b");
        assert!(raised.borrow().is_empty(), "{:?}", raised.borrow());
        assert_eq!((field_text(cx), caret(&view, cx)), ("ab".to_string(), 2));
    }

    #[gpui::test]
    fn undo_in_a_blank_box_restores_and_in_an_emptied_box_undoes(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_draft(&state(&view, cx), "old");
        show(&view, cx);
        keys(cx, "secondary-z");
        assert_eq!((field_text(cx), caret(&view, cx)), ("old".to_string(), 3));
        // The hide keeps it as a draft again.
        hide(&view, cx);
        show(&view, cx);
        type_text(cx, "new");
        keys(cx, "secondary-a backspace");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "new");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "", "the typing undone");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "old", "blank, and nothing left to undo");
    }

    #[gpui::test]
    fn the_restore_button_shows_only_with_drafts_and_alt_cmd_z_does_the_same(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        assert!(find(cx, "Restore draft").is_none(), "no drafts");
        seed_draft(&state(&view, cx), "one");
        show(&view, cx);
        click(cx, "Restore draft");
        assert_eq!((field_text(cx), caret(&view, cx)), ("one".to_string(), 3));
        assert!(find(cx, "Restore draft").is_none(), "none left");
        hide(&view, cx);
        show(&view, cx);
        assert!(find(cx, "Restore draft").is_some());
        keys(cx, "alt-secondary-z");
        assert_eq!((field_text(cx), caret(&view, cx)), ("one".to_string(), 3));
        assert!(find(cx, "Restore draft").is_none());
    }

    #[gpui::test]
    fn a_notes_draft_is_never_restored_into_compose(cx: &mut TestAppContext) {
        use notrino_app::service::{self, NoteRefDto};
        let (view, cx, _) = panel(cx);
        let st = state(&view, cx);
        let note = NoteRefDto { id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(), rel_path: "a.md".into() };
        let now = chrono::Local::now().fixed_offset();
        let mode = Some(notrino_core::drafts::DraftMode::Edit);
        assert!(service::dismiss_logic(&st, Some("an edit"), Some(&note), mode, None, None, &[], now).entry.is_some());
        show(&view, cx);
        assert!(find(cx, "Restore draft").is_none(), "no ↺ for it");
        assert!(!row_on(&view, cx, &format!("Restore draft {}", keys::label("alt-cmd-z"))), "nor the menu's row");
        assert!(!ctl(&view, cx).restore(""));
        keys(cx, "alt-secondary-z secondary-z");
        assert_eq!(field_text(cx), "");
        let listed = service::list_drafts_logic(&st).unwrap();
        assert!(listed.len() == 1 && listed[0].target.is_some(), "still listed: {listed:?}");
    }

    /// Before it is drawn, the bubble claims only how far it reaches past the card's top (the Slint app's `over-top`):
    /// over a card with room, nothing, and the window stays as it is.
    #[gpui::test]
    fn only_a_cut_line_opens_in_full_and_claims_only_its_reach(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        let ops = FakePanel::new();
        let o = ops.clone();
        cx.update(|window, cx| view.update(cx, |v, cx| v.set_ops(o, window, cx)));
        show(&view, cx);
        ops.show_at(CARD);
        settle(cx);
        assert_eq!(view.read_with(cx, |v, _| v.measured.line.get()), None, "no line, nothing to open");
        say(&view, cx, notrino_app::error::Notice::Success("Saved".into()));
        assert_eq!(find(cx, "Saved").map(|f| f.role).as_deref(), Some("Label"), "a short line is no button");
        say(&view, cx, notrino_app::error::Notice::Blocked(LONG.into()));
        assert_eq!(find(cx, LONG).map(|f| f.role).as_deref(), Some("Button"), "named by its whole text");
        ops.calls.take();
        click(cx, LONG);
        assert_eq!(claim(&view, cx), Some(0), "nothing reaches past the card's top");
        settle(cx);
        assert_eq!((ops.at.get(), ops.calls.take()), (CARD, vec![]), "no resize");
        let b = bubble(cx).expect("drawn at once");
        let line = find(cx, LONG).and_then(|f| f.bounds).expect("the line");
        let at = testrig::bounds_at(cx, LONG, "bubble").expect("the bubble's bounds");
        let top = card_top(&view, cx);
        assert!(at.bottom() <= line.top() && at.top() >= top, "above the line, over the card: {at:?} {line:?} {b:?}");
        keys(cx, "escape");
        settle(cx);
        assert!(bubble(cx).is_none(), "Esc closes the bubble");
        assert!(raised.borrow().is_empty(), "and only the bubble: {:?}", raised.borrow());
        assert_eq!((claim(&view, cx), ops.at.get()), (None, CARD), "its claim given back");
    }

    /// In a card the screen leaves short, the bubble claims what reaches past the card's top. There is no room above to
    /// grow into, so it is drawn at once.
    #[gpui::test]
    fn in_a_short_card_the_bubble_claims_its_reach(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show_on(&view, cx, Rect { y: WORK.y, h: 100, ..CARD }, WORK);
        settle(cx);
        let text = "The notes folder isn't responding, so the text stays here until it does. ".repeat(4);
        let text = text.trim();
        say(&view, cx, notrino_app::error::Notice::Blocked(text.into()));
        click(cx, text);
        let claimed = claim(&view, cx).expect("a claim");
        settle(cx);
        let at = testrig::bounds_at(cx, text, "bubble").expect("drawn: there is no more room to wait for");
        let line = find(cx, text).and_then(|f| f.bounds).expect("the line");
        let reach = f32::from(at.size.height + px(4.) - (line.top() - card_top(&view, cx))).ceil() as i32;
        assert!(reach > 0, "{at:?} {line:?}");
        assert_eq!(claimed, reach);
    }

    #[gpui::test]
    fn cmd_comma_asks_for_settings_and_cmd_n_keeps_the_text(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        type_text(cx, "ab");
        keys(cx, "secondary-,");
        assert_eq!(*raised.borrow(), [Input::OpenSettings]);
        keys(cx, "secondary-n");
        assert_eq!((field_text(cx), raised.borrow().len()), ("ab".to_string(), 1));
    }

    #[gpui::test]
    fn a_held_escape_steps_once(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        say(&view, cx, notrino_app::error::Notice::Blocked(LONG.into()));
        click(cx, LONG);
        settle(cx);
        assert!(bubble(cx).is_some());
        held_escape(cx, 3);
        settle(cx);
        assert!(bubble(cx).is_none(), "the first press closes the bubble");
        assert!(raised.borrow().is_empty(), "the repeats do nothing: {:?}", raised.borrow());
        keys(cx, "escape");
        assert_eq!(*raised.borrow(), [Input::Esc]);
    }

    /// Esc while an input method composes cancels the composition and is no step: the next one is.
    #[gpui::test]
    fn escape_while_composing_only_ends_the_composition(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        let f = field(&view, cx);
        mark_text(cx, &f, "にほ");
        keys(cx, "escape");
        run_deferred();
        assert!(raised.borrow().is_empty(), "{:?}", raised.borrow());
        keys(cx, "escape");
        assert_eq!(*raised.borrow(), [Input::Esc]);
    }

    /// A press outside the bubble closes it and goes no further (the Slint app's catcher under its popups): Save doesn't
    /// save, × doesn't close, the caret stays, and one on the bubble or the line only closes it too. The next press does
    /// what it does.
    #[gpui::test]
    fn a_press_outside_the_bubble_only_closes_it(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "abc");
        say(&view, cx, notrino_app::error::Notice::Blocked(LONG.into()));
        let open = |cx: &mut VisualTestContext| {
            click(cx, LONG);
            settle(cx);
            assert!(bubble(cx).is_some(), "open");
        };
        let text_start = gpui::point(px(PAD as f32 + 1.), card_top(&view, cx) + px(PAD_TOP as f32 + 6.));
        let field_start = |cx: &mut VisualTestContext| {
            cx.simulate_click(text_start, Modifiers::none());
            settle(cx);
        };
        open(cx);
        click(cx, "Save");
        run_deferred();
        settle(cx);
        assert!(bubble(cx).is_none());
        assert_eq!((s.notes(), s.shell.borrow().len(), field_text(cx)), (0, 0, "abc".to_string()), "nothing saved");
        open(cx);
        click(cx, "Close");
        settle(cx);
        assert!(bubble(cx).is_none() && s.raised.borrow().is_empty(), "× did nothing: {:?}", s.raised.borrow());
        open(cx);
        field_start(cx);
        assert!(bubble(cx).is_none());
        assert_eq!(caret(&view, cx), 3, "the caret stays");
        open(cx);
        testrig::click_at(cx, LONG, "bubble");
        settle(cx);
        assert!(bubble(cx).is_none(), "a press on the bubble closes it");
        open(cx);
        click(cx, LONG);
        settle(cx);
        assert!(bubble(cx).is_none(), "a second press on the line closes it");
        field_start(cx);
        assert_eq!(caret(&view, cx), 0, "with the bubble closed, a press goes where it lands");
        click(cx, "Close");
        assert_eq!(*s.raised.borrow(), [Input::Close]);
    }

    /// Under the bubble, the line's own button does what it does, in the same press: the bubble closes, and Restart
    /// restarts.
    #[gpui::test]
    fn the_lines_button_acts_through_the_bubble(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        let ready = "Nōtrino 0.1.1 is ready, with a long list of what changed since the last one";
        say(&view, cx, notrino_app::error::Notice::Ready(ready.into()));
        click(cx, ready);
        settle(cx);
        assert!(bubble_of(cx, ready).is_some(), "{:#?}", tree(cx));
        click(cx, "Restart");
        settle(cx);
        assert!(bubble_of(cx, ready).is_none());
        assert_eq!(*raised.borrow(), [Input::RestartToUpdate]);
    }

    /// ⋯ opens the menu at its button, wherever the click lands on it: above it, or below it in a card the screen leaves
    /// no room above.
    #[gpui::test]
    fn the_menu_opens_at_its_button(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let at = |cx: &mut VisualTestContext| {
            let more = find(cx, "More actions").and_then(|f| f.bounds).expect("⋯");
            let at = cx.update(|window, cx| {
                view.update(cx, |v, _| {
                    let items = v.relist_drafts_and_menu_items();
                    v.menu_at(&items, window)
                })
            });
            (more, at.expect("⋯ was drawn"))
        };
        show(&view, cx);
        let (more, menu) = at(cx);
        assert!(menu.x == more.left() && menu.y < more.top() - px(100.), "above ⋯: {menu:?} {more:?}");
        show_on(&view, cx, Rect { y: WORK.y, h: 100, ..CARD }, WORK);
        settle(cx);
        let (more, menu) = at(cx);
        assert_eq!(menu, gpui::point(more.left(), more.bottom() + px(4.)), "below ⋯");
    }

    /// The mark's selector: it is drawn from the brand file for the card's polarity.
    fn mark_name(cx: &mut VisualTestContext) -> &'static str {
        match cx.update(|_, cx| cx.global::<ThemeGlobal>().tokens.dark()) {
            true => "mark-dark",
            false => "mark-light",
        }
    }

    /// Whether the mark is in the accessibility tree: none of its nodes is where the mark is drawn, and none is an
    /// image.
    fn mark_in_the_tree(cx: &mut VisualTestContext, mark: Bounds<Pixels>) -> bool {
        tree(cx).iter().any(|f| f.bounds == Some(mark) || f.role == "Image")
    }

    #[gpui::test]
    fn the_mark_sits_where_the_setting_says_and_is_not_in_the_tree(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let name = mark_name(cx);
        let bottom = f32::from(cx.update(|window, _| window.viewport_size().height));
        let top = bottom - 240.;
        let w = 16. * 62. / 72.;
        let near = |a: f32, b: f32| (a - b).abs() < 0.5;
        let _ = tree(cx);
        let corner = cx.debug_bounds(name).expect("the mark, at the top right");
        let (x, y) = (f32::from(corner.left()), f32::from(corner.top()) - top);
        assert!(near(x, 640. - 14. - w * 58.2 / 62.) && near(y, 5. + 16. / 144.), "({x}, {y})");
        assert!(!mark_in_the_tree(cx, corner));
        cx.update(|_, cx| crate::settings::set(cx, Settings { mark_place: notrino_core::MarkPlace::Footer, ..Default::default() }));
        settle(cx);
        let _ = tree(cx);
        let footer = cx.debug_bounds(name).expect("the mark, in the footer");
        let middle = |b: Bounds<Pixels>| (f32::from(b.center().x), f32::from(b.center().y) - top);
        let (x, y) = middle(footer);
        assert!(near(x, 320.) && near(y, 240. - 14. - 27. / 2.), "on the footer's middle: ({x}, {y})");
        assert!(!mark_in_the_tree(cx, footer));
        assert_eq!(cx.debug_bounds(name), Some(footer), "only there");
    }

    #[gpui::test]
    fn the_mark_follows_the_panel_polarity(cx: &mut TestAppContext) {
        use notrino_core::{Appearance, ThemeMode};
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        for (mode, shown, gone) in [(ThemeMode::Dark, "mark-dark", "mark-light"), (ThemeMode::Light, "mark-light", "mark-dark")] {
            cx.update(|_, cx| crate::theme::install(cx, &Appearance { mode, ..Default::default() }, false));
            settle(cx);
            let _ = tree(cx);
            assert!(cx.debug_bounds(shown).is_some() && cx.debug_bounds(gone).is_none(), "{mode:?}");
        }
    }

    #[gpui::test]
    fn the_mark_shows_with_the_footer_whatever_the_text(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let shown = |cx: &mut VisualTestContext| {
            let name = mark_name(cx);
            let _ = tree(cx);
            cx.debug_bounds(name).is_some()
        };
        assert!(shown(cx), "a blank box");
        type_text(cx, "a");
        assert!(shown(cx), "it stays while typing");
        keys(cx, "secondary-a backspace");
        assert!(shown(cx), "and after clearing");
    }

    #[gpui::test]
    fn the_format_bar_asks_for_30_more_and_its_buttons_wrap(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        settle(cx);
        assert!(find(cx, "Bold").is_none());
        click(cx, "Bold and italic");
        settle(cx);
        assert_eq!(ops.at.get(), Rect { y: 740 - 270, h: 270, ..CARD });
        type_text(cx, "ab");
        keys(cx, "secondary-a");
        click(cx, "Bold");
        assert_eq!(editor_text(&view, cx), "**ab**");
        click(cx, "Italic");
        assert_eq!(editor_text(&view, cx), "***ab***");
        click(cx, "Bold and italic");
        settle(cx);
        assert_eq!(ops.at.get(), CARD, "the 30 px given back");
        assert!(find(cx, "Bold").is_none());
    }

    /// The Slint app's test of the panel's keys, the new note's: ⌘Z on a blank box restores, and with text it is the
    /// editor's undo; ⌘B and ⌘I wrap; ⇧⌘S attaches a screenshot and takes it off (the Mac's alone: elsewhere it does
    /// nothing); ⌘↩ saves, with no newline.
    #[gpui::test]
    fn compose_shortcuts_fire_their_callbacks(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |st| seed_draft(st, "kept"));
        let shots = Held::on(&s.ctl, &s.st, notrino_app::capture::fakes::FakeCapture::granted());
        keys(cx, "secondary-z");
        assert_eq!(editor_text(&view, cx), "kept", "a blank box: ⌘Z restores");
        type_text(cx, " abc");
        keys(cx, "secondary-z");
        assert_eq!(editor_text(&view, cx), "kept", "with text, ⌘Z is the editor's own");
        keys(cx, "secondary-a secondary-b");
        assert_eq!(editor_text(&view, cx), "**kept**");
        keys(cx, "secondary-i");
        assert_eq!(editor_text(&view, cx), "***kept***");
        let mac = cfg!(target_os = "macos");
        keys(cx, "secondary-shift-s");
        shots.take();
        settle(cx);
        assert_eq!(s.ctl.compose().shot.is_some(), mac, "⇧⌘S attaches one");
        keys(cx, "secondary-shift-s");
        settle(cx);
        assert!(s.ctl.compose().shot.is_none(), "and takes it off");
        assert_eq!(shots.asked.borrow().len(), usize::from(mac));
        assert_eq!(editor_text(&view, cx), "***kept***", "nothing typed");
        cmd_return(cx);
        let notes = note_files(s.st.store.root());
        assert_eq!(notes.len(), 1);
        let body = notrino_core::frontmatter::parse(&std::fs::read_to_string(&notes[0]).unwrap()).unwrap().body;
        assert_eq!(body.trim(), "***kept***", "no newline went in");
    }

    #[gpui::test]
    fn restore_item_restores_the_newest_draft(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        seed_draft(&state(&view, cx), "old thought");
        pick(&view, cx, &format!("Restore draft {}", keys::label("alt-cmd-z")));
        assert_eq!(field_text(cx), "old thought");
    }

    /// The menu lists the drafts again as it opens: a draft kept since the show turns Restore on. Recent and Browse stay
    /// off (call 1); the rest are on. (The Slint app's test also opens a note: 2b.)
    #[gpui::test]
    fn the_menu_lists_the_drafts_anew_as_it_opens(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let restore = format!("Restore draft {}", keys::label("alt-cmd-z"));
        assert!(!row_on(&view, cx, &restore), "no drafts");
        seed_draft(&state(&view, cx), "kept");
        assert!(row_on(&view, cx, &restore));
        assert!(!row_on(&view, cx, &format!("Recent notes {}", keys::label("alt-up"))));
        assert!(!row_on(&view, cx, &format!("Browse notes {}", keys::label("cmd-shift-b"))));
        assert!(row_on(&view, cx, &format!("New note {}", keys::label("cmd-n"))));
    }

    #[gpui::test]
    fn cmd_comma_and_the_menu_row_open_settings(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        keys(cx, "secondary-,");
        assert_eq!(*raised.borrow(), [Input::OpenSettings]);
        pick(&view, cx, &format!("Settings… {}", keys::label("cmd-,")));
        assert_eq!(*raised.borrow(), [Input::OpenSettings, Input::OpenSettings]);
    }

    /// The footer's part of the Slint app's `the_ready_hint_shows_once` (the controller's is its twin there): the ready
    /// line has Restart beside it, and Restart restarts to the update. A discard's line takes its place, with Undo; Undo
    /// restarts nothing, and the hint, seen, doesn't come back. The next version says so at the next show.
    #[gpui::test]
    fn the_ready_line_restarts_from_its_button(cx: &mut TestAppContext) {
        let (view, cx, raised, heard) = panel_hearing(cx);
        heard.hints.borrow_mut().push("Nōtrino 0.1.1 is ready".into());
        show(&view, cx);
        assert!(find(cx, "Nōtrino 0.1.1 is ready").is_some(), "{:#?}", tree(cx));
        assert_eq!(find(cx, "Restart").map(|f| f.role).as_deref(), Some("Button"));
        click(cx, "Restart");
        assert_eq!(*raised.borrow(), [Input::RestartToUpdate]);
        show(&view, cx);
        assert!(find(cx, "Restart").is_none(), "once");
        heard.hints.borrow_mut().push("Nōtrino 0.1.2 is ready".into());
        show(&view, cx);
        assert!(find(cx, "Nōtrino 0.1.2 is ready").is_some());
        reopened(&view, cx, "my draft");
        discard(cx);
        assert!(find(cx, DISCARDED).is_some() && find(cx, "Restart").is_none(), "{:#?}", tree(cx));
        click(cx, "Undo");
        settle(cx);
        assert_eq!(field_text(cx), "my draft");
        assert_eq!(raised.borrow().len(), 1, "Undo restarts nothing: {:?}", raised.borrow());
        assert!(find(cx, "Nōtrino 0.1.2 is ready").is_none() && find(cx, "Undo").is_none(), "seen: it doesn't come back");
        hide(&view, cx);
        heard.hints.borrow_mut().push("Nōtrino 0.1.3 is ready".into());
        show(&view, cx);
        assert!(find(cx, "Nōtrino 0.1.3 is ready").is_some() && find(cx, "Restart").is_some());
    }

    // --- discarding a reopened draft (the Slint app's `app/draft_discard.rs`; the controller has the rest)

    /// Keeps the draft `text` and reopens it into the blank box with ⌥⌘Z: it is the newest.
    fn reopened(view: &Entity<PanelView>, cx: &mut VisualTestContext, text: &str) {
        seed_draft(&state(view, cx), text);
        keys(cx, "alt-secondary-z");
        settle(cx);
        assert_eq!(field_text(cx), text);
        assert!(find(cx, "Discard draft").is_some(), "a reopened draft: {:#?}", tree(cx));
    }

    /// The prompt asks, drawn.
    fn asks(cx: &mut VisualTestContext, title: &str) -> bool {
        find(cx, title).is_some() && find(cx, "Cancel").is_some()
    }

    /// The prompt is open, drawn or not.
    fn asking(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> bool {
        view.read_with(cx, |v, _| v.asking.is_some())
    }

    /// The trash button asks, and Return says yes.
    fn discard(cx: &mut VisualTestContext) {
        click(cx, "Discard draft");
        settle(cx);
        assert!(asks(cx, PROMPT), "{:#?}", tree(cx));
        keys(cx, "enter");
        settle(cx);
    }

    /// The entry a discard parked, if any.
    fn parked(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Option<String> {
        state(view, cx).drafts.parked().map(|id| id.to_string())
    }

    /// The dismissed drafts on disk, a parked one among them.
    fn on_disk(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> usize {
        state(view, cx).drafts.list().unwrap().len()
    }

    /// Nothing waits for its Undo.
    fn none_waits(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> bool {
        ctl(view, cx).compose().waiting_trash().is_none()
    }

    /// The test's clock `by` on, and what fell due on it done.
    fn advance(cx: &mut VisualTestContext, by: Duration) {
        cx.executor().advance_clock(by);
        settle(cx);
    }

    /// The test's clock past the end of the discard waiting (8 s from its start, on the system's clock).
    fn past_the_wait(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        let until = ctl(view, cx).compose().waiting_trash().map(|t| t.until).expect("a discard waits");
        let now = crate::ui_loop::ui().now();
        advance(cx, until.saturating_duration_since(now) + Duration::from_millis(200));
    }

    /// A draft reopened from the list shows the red trash button as Discard; the box emptied by hand ends it, and fresh
    /// typing never shows it.
    #[gpui::test]
    fn a_reopened_draft_shows_discard_and_fresh_typing_does_not(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let row = format!("Discard Draft {}", keys::label("cmd-shift-backspace"));
        assert!(find(cx, "Discard draft").is_none() && !row_on(&view, cx, &row), "a blank box");
        reopened(&view, cx, "my draft");
        assert_eq!(find(cx, "Discard draft").map(|f| f.role).as_deref(), Some("Button"));
        assert!(row_on(&view, cx, &row), "the menu's last row");
        assert!(find(cx, "Delete").is_none(), "not Delete");
        type_text(cx, " more");
        settle(cx);
        assert!(find(cx, "Discard draft").is_some(), "more typing");
        keys(cx, "secondary-a backspace");
        settle(cx);
        assert_eq!(field_text(cx), "");
        assert!(find(cx, "Discard draft").is_none(), "emptied by hand");
        type_text(cx, "fresh");
        settle(cx);
        assert!(find(cx, "Discard draft").is_none() && !row_on(&view, cx, &row), "fresh typing");
        keys(cx, "secondary-shift-backspace");
        settle(cx);
        assert!(!asking(&view, cx), "nothing to discard");
        assert_eq!(field_text(cx), "fresh");
    }

    /// The button, ⇧⌘⌫ and the menu's row each ask first, naming the draft; Esc and a hide answer no: nothing is
    /// parked, and Esc leaves the draft in the box.
    #[gpui::test]
    fn the_button_the_hotkey_and_the_menu_ask_first(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        let row = format!("Discard Draft {}", keys::label("cmd-shift-backspace"));
        for how in ["the button", "⇧⌘⌫", "the menu"] {
            match how {
                "the button" => click(cx, "Discard draft"),
                "⇧⌘⌫" => keys(cx, "secondary-shift-backspace"),
                _ => pick(&view, cx, &row),
            }
            settle(cx);
            assert!(asks(cx, PROMPT), "{how}: the prompt {:#?}", tree(cx));
            assert_eq!(find(cx, "Discard").map(|f| f.role).as_deref(), Some("Button"), "{how}: its red button");
            assert_eq!(field_text(cx), "my draft", "{how}: asking changes nothing");
            keys(cx, "escape");
            settle(cx);
            assert!(!asking(&view, cx) && find(cx, PROMPT).is_none(), "{how}: Esc closes it");
            assert_eq!(parked(&view, cx), None, "{how}");
            assert!(none_waits(&view, cx), "{how}");
            assert_eq!(field_text(cx), "my draft", "{how}: still in the box");
            assert!(find(cx, "Undo").is_none(), "{how}");
        }
        click(cx, "Discard draft");
        settle(cx);
        assert!(asks(cx, PROMPT));
        hide(&view, cx);
        assert!(!asking(&view, cx), "a hide closes it");
        assert_eq!(parked(&view, cx), None);
        assert!(none_waits(&view, cx));
        assert_eq!(drafts(&state(&view, cx)), ["my draft"], "kept as a draft, as any hide keeps the box");
    }

    /// Return discards: the box empties, the line says so with Undo, and the draft is out of the list but on disk until
    /// the wait is over; then it is gone, and so is the line.
    #[gpui::test]
    fn return_discards_with_undo_and_the_wait_deletes_it(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        discard(cx);
        assert!(!asking(&view, cx));
        assert_eq!(field_text(cx), "", "emptied, and no newline typed");
        assert!(find(cx, DISCARDED).is_some() && !ctl(&view, cx).compose().line_is_error(), "{:#?}", tree(cx));
        assert_eq!(find(cx, "Undo").map(|f| f.role).as_deref(), Some("Button"));
        assert!(drafts(&state(&view, cx)).is_empty(), "out of the list");
        assert!(find(cx, "Restore draft").is_some(), "Restore draft is its Undo");
        assert_eq!(on_disk(&view, cx), 1, "on disk while it waits");
        assert!(find(cx, "Discard draft").is_none(), "an empty box");
        advance(cx, Duration::from_millis(notrino_app::trash_wait::UNDO_DELETE_MS / 2));
        assert_eq!(on_disk(&view, cx), 1, "still waiting");
        assert!(find(cx, "Undo").is_some());
        past_the_wait(&view, cx);
        assert_eq!(on_disk(&view, cx), 0, "gone");
        assert_eq!(parked(&view, cx), None);
        assert!(find(cx, DISCARDED).is_none() && find(cx, "Undo").is_none());
        assert!(find(cx, "Restore draft").is_none(), "nothing to restore");
    }

    /// Cancel on the prompt changes nothing: the draft stays in the box, Discard still shows, nothing is parked.
    #[gpui::test]
    fn cancel_on_the_prompt_changes_nothing(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        click(cx, "Discard draft");
        settle(cx);
        assert!(asks(cx, PROMPT));
        click(cx, "Cancel");
        settle(cx);
        assert!(!asking(&view, cx) && find(cx, PROMPT).is_none(), "Cancel closes it");
        assert_eq!(field_text(cx), "my draft");
        assert_eq!((parked(&view, cx), on_disk(&view, cx)), (None, 0));
        assert!(none_waits(&view, cx));
        assert!(find(cx, "Discard draft").is_some(), "still Discard");
        assert!(find(cx, "Undo").is_none() && ctl(&view, cx).compose().line().is_none());
    }

    /// While a discard waits, ↺ and the menu's Restore draft show even with no other draft listed, as ⌘Z on the blank
    /// box does: each is its Undo. Committed, there is nothing to restore.
    #[gpui::test]
    fn restore_shows_while_a_discard_waits(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        assert!(find(cx, "Restore draft").is_none(), "no other draft");
        let restore = format!("Restore draft {}", keys::label("alt-cmd-z"));
        for how in ["↺", "the menu", "⌘Z"] {
            discard(cx);
            assert!(find(cx, "Restore draft").is_some() && row_on(&view, cx, &restore), "{how}: ↺ and Restore draft");
            match how {
                "↺" => click(cx, "Restore draft"),
                "the menu" => pick(&view, cx, &restore),
                _ => keys(cx, "secondary-z"),
            }
            settle(cx);
            assert_eq!(field_text(cx), "my draft", "{how} takes the Undo");
            assert!(none_waits(&view, cx), "{how}");
            assert!(find(cx, "Restore draft").is_none(), "{how}");
        }
        discard(cx);
        past_the_wait(&view, cx);
        assert!(!row_on(&view, cx, &restore), "committed: nothing to restore");
        assert!(find(cx, "Restore draft").is_none(), "no ↺");
    }

    /// A draft of only a picture is "the draft": in the prompt and in the line.
    #[gpui::test]
    fn a_draft_with_no_text_is_the_draft(cx: &mut TestAppContext) {
        use notrino_core::store::PictureSource;
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let st = state(&view, cx);
        let pasted = PictureSource::Pasted { bytes: Arc::new(b"pasted png".to_vec()), ext: "png".into() };
        let now = chrono::Local::now().fixed_offset();
        st.drafts.push("", None, notrino_core::drafts::DraftMode::New, None, None, &[pasted], now).unwrap();
        keys(cx, "alt-secondary-z");
        settle(cx);
        let pictures = |cx: &mut VisualTestContext| ctl(&view, cx).compose().pictures.len();
        assert_eq!(pictures(cx), 1);
        click(cx, "Discard draft");
        settle(cx);
        assert!(asks(cx, "Discard the draft?"), "{:#?}", tree(cx));
        click(cx, "Discard");
        settle(cx);
        assert!(!asking(&view, cx));
        assert!(find(cx, "Discarded the draft").is_some() && find(cx, "Undo").is_some(), "{:#?}", tree(cx));
        assert_eq!(pictures(cx), 0);
        assert!(drafts(&st).is_empty());
    }

    /// Return says yes only once the prompt has been drawn (the Slint app's). A key draws a window that changed before
    /// it is heard, so a Return in the update that opens the prompt finds it drawn where the card has room for it, and
    /// discards. It can beat the prompt only while the prompt waits for room the window hasn't grown into yet: there one
    /// in that update says nothing, nor does one after, until the window has grown and the prompt is drawn.
    #[gpui::test]
    fn return_before_the_prompt_is_drawn_answers_nothing(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let enter = gpui::Keystroke::parse("enter").expect("a key");
        let ask_and_return = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                view.update(cx, |v, cx| v.ask_discard(window, cx));
                window.dispatch_keystroke(enter.clone(), cx);
            });
            cx.run_until_parked();
        };
        show(&view, cx);
        reopened(&view, cx, "my draft");
        ask_and_return(cx);
        assert!(!asking(&view, cx) && parked(&view, cx).is_some(), "drawn before the key was heard: discarded");
        hide(&view, cx);

        // A short card the window hasn't grown from yet: the prompt reaches past its top, and waits.
        show_on(&view, cx, Rect { h: 100, ..CARD }, WORK);
        seed_draft(&state(&view, cx), "my draft");
        keys(cx, "alt-secondary-z");
        assert_eq!(field_text(cx), "my draft");
        ask_and_return(cx);
        assert!(asking(&view, cx), "the Return in the update that opened it said nothing");
        assert!(claim(&view, cx).is_some_and(|c| c > 0) && find(cx, PROMPT).is_none(), "it waits for its room");
        keys(cx, "enter");
        assert!(asking(&view, cx), "still asking");
        assert_eq!((field_text(cx), parked(&view, cx)), ("my draft".to_string(), None), "nothing discarded");
        settle(cx);
        assert!(asks(cx, PROMPT), "drawn once the window has grown");
        keys(cx, "enter");
        settle(cx);
        assert!(!asking(&view, cx));
        assert_eq!(field_text(cx), "");
        assert!(parked(&view, cx).is_some(), "discarded");
    }

    /// `n` repeats of `key` as the system sends them while it is held down, with no press first: a key held from before.
    fn held(cx: &mut VisualTestContext, key: &'static str, n: usize) {
        let k = gpui::Keystroke::parse(key).expect("a key");
        for _ in 0..n {
            cx.simulate_event(gpui::KeyDownEvent { keystroke: k.clone(), is_held: true, prefer_character_input: false });
        }
        cx.simulate_event(gpui::KeyUpEvent { keystroke: k });
    }

    /// Return on the prompt as the Slint app's: a held one says nothing; ⇧↩ and ⌘↩ say yes, as ↩ does.
    #[gpui::test]
    fn a_held_return_answers_nothing_and_shift_or_cmd_return_answer_yes(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        for how in ["shift-enter", "secondary-enter"] {
            show(&view, cx);
            reopened(&view, cx, "my draft");
            click(cx, "Discard draft");
            settle(cx);
            held(cx, "enter", 3);
            settle(cx);
            assert!(asks(cx, PROMPT), "{how}: a held Return says nothing");
            assert_eq!((field_text(cx), parked(&view, cx)), ("my draft".to_string(), None), "{how}");
            keys(cx, how);
            settle(cx);
            assert!(!asking(&view, cx), "{how}: yes");
            assert_eq!(field_text(cx), "", "{how}: and no newline typed");
            assert!(parked(&view, cx).is_some(), "{how}: discarded");
            hide(&view, cx);
        }
    }

    /// A raise while the prompt asks (the hotkey over a covered panel, the screenshot's hotkey, the tray's New Note: the
    /// shell host's raise asks for `focus_field`) leaves the prompt the keyboard: typing goes nowhere, Esc still says
    /// no, and Return still says yes.
    #[gpui::test]
    fn a_raise_while_the_prompt_asks_leaves_it_the_keyboard(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        let ask_and_raise = |cx: &mut VisualTestContext| {
            click(cx, "Discard draft");
            settle(cx);
            cx.update(|window, cx| view.update(cx, |v, cx| v.focus_field(window, cx)));
            settle(cx);
            assert!(asks(cx, PROMPT));
        };
        ask_and_raise(cx);
        type_text(cx, "x");
        assert_eq!(field_text(cx), "my draft", "the editor heard none of it");
        keys(cx, "escape");
        settle(cx);
        assert!(!asking(&view, cx), "Esc says no");
        assert_eq!((field_text(cx), parked(&view, cx)), ("my draft".to_string(), None));
        ask_and_raise(cx);
        keys(cx, "enter");
        settle(cx);
        assert!(!asking(&view, cx), "Return says yes");
        assert_eq!(field_text(cx), "");
        assert!(parked(&view, cx).is_some(), "discarded");
    }

    /// While the prompt asks it has the keyboard: typing, Tab, ⌘N and ⌥⌘Z do nothing, ⌘Q still quits, and a press off
    /// it says no and acts on nothing under it. The editor has the keyboard back after.
    #[gpui::test]
    fn the_prompt_takes_only_its_keys_and_a_press_off_it_says_no(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        reopened(&view, cx, "my draft");
        click(cx, "Discard draft");
        settle(cx);
        assert!(asks(cx, PROMPT));
        type_text(cx, "xyz");
        keys(cx, "tab shift-tab secondary-n alt-secondary-z backspace");
        settle(cx);
        assert!(asks(cx, PROMPT), "still asking");
        assert_eq!(field_text(cx), "my draft", "the editor heard none of it");
        assert!(raised.borrow().is_empty(), "{:?}", raised.borrow());
        keys(cx, QUIT);
        assert_eq!(*raised.borrow(), [Input::Quit]);
        click(cx, "Save");
        settle(cx);
        assert!(!asking(&view, cx), "a press off it says no");
        assert_eq!(raised.borrow().len(), 1, "and Save heard nothing: {:?}", raised.borrow());
        assert_eq!((parked(&view, cx), field_text(cx)), (None, "my draft".to_string()));
        type_text(cx, "!");
        assert_eq!(field_text(cx), "my draft!", "the editor has the keyboard");
    }

    /// The prompt opens over the trash button, 4 px above it, as the Slint app's: over a card with room above it, it
    /// claims none, and the window stays as it is. Esc gives back what it claimed.
    #[gpui::test]
    fn the_prompt_opens_over_the_trash_button_and_claims_only_its_reach(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        reopened(&view, cx, "my draft");
        ops.calls.take();
        click(cx, "Discard draft");
        assert_eq!(claim(&view, cx), Some(0), "nothing reaches past the card's top");
        settle(cx);
        assert_eq!((ops.at.get(), ops.calls.take()), (CARD, Vec::<String>::new()), "no resize");
        let bounds = |cx: &mut VisualTestContext, name: &str| find(cx, name).and_then(|f| f.bounds).expect(name);
        let (trash, question, yes) = (bounds(cx, "Discard draft"), bounds(cx, PROMPT), bounds(cx, "Discard"));
        assert_eq!(question.left(), trash.left() + px(12.), "at the trash button's left, inside its padding");
        assert_eq!(yes.bottom(), trash.top() - px(4. + 12.), "4 px above it, its padding under its buttons");
        keys(cx, "escape");
        settle(cx);
        assert_eq!((claim(&view, cx), ops.at.get()), (None, CARD), "its claim given back");
    }

    /// In a card the screen leaves short, the prompt claims what reaches past the card's top. There is no room above to
    /// grow into, so it is drawn at once, at the window's top.
    #[gpui::test]
    fn in_a_short_card_the_prompt_claims_its_reach(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show_on(&view, cx, Rect { y: WORK.y, h: 100, ..CARD }, WORK);
        settle(cx);
        reopened(&view, cx, "my draft");
        click(cx, "Discard draft");
        let claimed = claim(&view, cx).expect("a claim");
        settle(cx);
        let bounds = |cx: &mut VisualTestContext, name: &str| find(cx, name).and_then(|f| f.bounds).expect(name);
        let (trash, question, yes) = (bounds(cx, "Discard draft"), bounds(cx, PROMPT), bounds(cx, "Discard"));
        let (top, bottom) = (question.top() - px(12.), yes.bottom() + px(12.));
        let reach = f32::from(bottom - top + px(4.) - (trash.top() - card_top(&view, cx))).ceil() as i32;
        assert!(reach > 0, "{trash:?} {question:?} {yes:?}");
        assert_eq!(claimed, reach);
        assert!(top >= px(0.), "inside the window: {top:?}");
    }

    // --- the `#` and `[[` popup

    fn at(s: &str) -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339(s).unwrap()
    }

    /// Saves and indexes `text` as a note written at `when`.
    fn save_note(st: &AppState, text: &str, when: chrono::DateTime<chrono::FixedOffset>) {
        let r = notrino_app::service::save_logic(st, text, None, false, &[], when).unwrap();
        notrino_app::service::index_saved(st, &r.rel);
    }

    /// `save_note` at `when` (RFC 3339).
    fn note_at(st: &AppState, text: &str, when: &str) {
        save_note(st, text, at(when));
    }

    /// The Slint app's tags: #work in two notes, #home and #wine in one each.
    pub(crate) fn seed_tags(st: &AppState) {
        for (i, t) in ["a #work", "b #work", "c #home", "d #wine"].iter().enumerate() {
            save_note(st, t, chrono::Local::now().fixed_offset() - chrono::Duration::seconds(60 - i as i64));
        }
    }

    /// The panel's clock at noon on 2026-11-16.
    fn on_the_16th(view: &Entity<PanelView>, cx: &mut VisualTestContext) {
        ctl(view, cx).set_now(at("2026-11-16T12:00:00-08:00"));
    }

    const GC: &str = "2026-11-05T09:42:00-08:00";
    /// The link `[[gc` picks: from compose it climbs to the root, as the draft may be saved in another day's folder.
    const GC_LINK: &str = "[GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)";

    /// The popup as the view has it: its rows stay after it closes.
    #[derive(Debug, PartialEq)]
    pub(crate) struct Shown {
        pub(crate) open: bool,
        pub(crate) labels: Vec<String>,
        details: Vec<String>,
        selected: usize,
        wide: bool,
        hint: bool,
    }

    pub(crate) fn popup_of(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Shown {
        view.read_with(cx, |v, _| {
            let p = v.popup.list();
            Shown {
                open: p.is_open(),
                labels: p.rows().iter().map(|r| r.label.clone()).collect(),
                details: p.rows().iter().map(|r| r.detail.clone()).collect(),
                selected: p.selected(),
                wide: p.wide(),
                hint: p.hint(),
            }
        })
    }

    fn popup_open(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> bool {
        popup_of(view, cx).open
    }

    /// How many times the link picker loaded what it searches.
    fn link_loads(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> usize {
        view.read_with(cx, |v, _| v.popup.list().loads())
    }

    /// The caret at byte `at`, as a click would leave it.
    fn put_caret(view: &Entity<PanelView>, cx: &mut VisualTestContext, at: usize) {
        let f = field(view, cx);
        cx.update(|_, cx| f.update(cx, |f, cx| f.set_selected_range(at..at, cx)));
        cx.run_until_parked();
    }

    /// Where the frame last drawn has the caret, in the window.
    fn caret_at(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Bounds<Pixels> {
        tree(cx);
        view.read_with(cx, |v, cx| v.editor.read(cx).caret_bounds(cx)).expect("the caret was drawn")
    }

    #[gpui::test]
    fn typing_hash_word_opens_popup(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        let p = popup_of(&view, cx);
        assert!(p.open && !p.wide, "{p:?}");
        assert_eq!((p.labels, p.selected), (vec!["#work".to_string()], 0));
        assert!(find(cx, "Tag suggestions").is_some(), "drawn: {:#?}", tree(cx));
        let rows: Vec<String> = by_role(cx, "ListItem").into_iter().map(|f| f.label).collect();
        assert_eq!(rows, ["#work"]);
    }

    #[gpui::test]
    fn bare_hash_no_popup(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#");
        assert!(!popup_open(&view, cx));
        type_text(cx, "zzz");
        assert!(!popup_open(&view, cx), "no tag matches: closed");
    }

    #[gpui::test]
    fn enter_accepts_and_undo_reverts(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        keys(cx, "enter");
        assert_eq!(field_text(cx), "#work", "no trailing space, no newline");
        assert!(!popup_open(&view, cx), "closes after accepting");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "#wo");
        assert!(!popup_open(&view, cx), "undo does not reopen it");
    }

    #[gpui::test]
    fn tab_accepts(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "see #ho");
        keys(cx, "tab");
        assert_eq!(field_text(cx), "see #home");
    }

    #[gpui::test]
    fn esc_closes_tag_popup_only(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        keys(cx, "escape");
        assert!(!popup_open(&view, cx));
        assert!(raised.borrow().is_empty(), "the panel is not hidden: {:?}", raised.borrow());
        assert_eq!(field_text(cx), "#wo");
        keys(cx, "escape");
        assert_eq!(*raised.borrow(), [Input::Esc], "the next Esc hides");
    }

    /// ↑ and ↓ are the popup's while it is open, ⌥↑ too: the caret stays, and Recent doesn't open.
    #[gpui::test]
    fn arrows_move_selection_not_history(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#w");
        assert_eq!(popup_of(&view, cx).labels, ["#work", "#wine"]);
        keys(cx, "down");
        assert_eq!(popup_of(&view, cx).selected, 1);
        keys(cx, "alt-up");
        assert_eq!(popup_of(&view, cx).selected, 0);
        keys(cx, "up");
        assert_eq!(popup_of(&view, cx).selected, 1, "wraps");
        keys(cx, "up");
        assert_eq!((caret(&view, cx), raised.borrow().len()), (2, 0), "the first-line ↑ moved nothing else");
        keys(cx, "down");
        keys(cx, "enter");
        assert_eq!(field_text(cx), "#wine");
    }

    #[gpui::test]
    fn zero_tags_shows_the_hint_row_and_enter_is_a_no_op(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "#a");
        let p = popup_of(&view, cx);
        assert!(p.open && p.hint, "{p:?}");
        assert_eq!(find(cx, HINT).map(|f| f.role).as_deref(), Some("Label"));
        keys(cx, "enter");
        assert_eq!(field_text(cx), "#a", "Enter in a hint-only popup does nothing");
        assert!(popup_open(&view, cx));
    }

    #[gpui::test]
    fn opening_the_popup_does_not_touch_the_compose_draft(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        assert!(popup_open(&view, cx));
        assert_eq!(ctl(&view, cx).compose().text, "#wo");
    }

    /// What the popup is placed by: the caret in the window's coordinates, inside the card at the window's bottom.
    #[gpui::test]
    fn caret_position_is_exported_in_window_coordinates(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        type_text(cx, "ab");
        let first = caret_at(&view, cx);
        type_text(cx, "cd");
        assert!(caret_at(&view, cx).left() > first.left(), "moves right with the caret");
        assert!(first.top() > card_top(&view, cx), "inside the bottom-anchored card: {first:?}");
        type_text(cx, "\nx");
        assert!(caret_at(&view, cx).top() > first.top(), "and down a line");
    }

    #[gpui::test]
    fn two_brackets_open_the_link_popup_with_days_and_recent_notes(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        note_at(&st, "older note", "2026-11-10T09:00:00-08:00");
        note_at(&st, "newer note", "2026-11-12T09:00:00-08:00");
        show(&view, cx);
        type_text(cx, "[[");
        let p = popup_of(&view, cx);
        assert!(p.open && p.wide && !p.hint, "{p:?}");
        assert_eq!(p.labels, ["Today", "Yesterday", "newer note", "older note"]);
        assert_eq!(p.details, ["day", "day", "Nov 12", "Nov 10"]);
        assert_eq!(p.selected, 0);
        settle(cx);
        let list = find(cx, "Link suggestions").and_then(|f| f.bounds).expect("drawn");
        assert_eq!(f32::from(list.size.width), 320.);
        let detail = testrig::bounds_at(cx, "Nov 12", "detail2").expect("the detail column");
        assert_eq!(f32::from(detail.size.width), 96.0, "the detail column");
        assert!(find(cx, "Tag suggestions").is_none());
    }

    #[gpui::test]
    fn typing_narrows_and_enter_inserts_a_relative_link_as_one_undo_step(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        note_at(&st, "GC windows", GC);
        note_at(&st, "lunch", "2026-11-06T12:00:00-08:00");
        show(&view, cx);
        type_text(cx, "see [[gc");
        assert_eq!(popup_of(&view, cx).labels, ["GC windows"]);
        keys(cx, "enter");
        let link = format!("see {GC_LINK}");
        assert_eq!(field_text(cx), link, "no trailing space, no newline");
        assert_eq!(caret(&view, cx), link.len(), "the caret is after it");
        assert!(!popup_open(&view, cx));
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), "see [[gc");
        assert!(!popup_open(&view, cx), "undo does not reopen it");
    }

    #[gpui::test]
    fn at_at_opens_it_too_and_a_tag_row_inserts_a_page_link(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "plans #Work", GC);
        show(&view, cx);
        type_text(cx, "@@wo");
        let p = popup_of(&view, cx);
        assert!(p.open);
        assert_eq!((p.labels[0].as_str(), p.details[0].as_str()), ("#Work", "tag"));
        keys(cx, "enter");
        assert_eq!(field_text(cx), "[#Work](notrino://tag/work)");
    }

    #[gpui::test]
    fn esc_closes_the_link_popup_only(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        type_text(cx, "[[gc");
        assert!(popup_open(&view, cx));
        keys(cx, "escape");
        assert!(!popup_open(&view, cx));
        assert!(raised.borrow().is_empty(), "the panel is not hidden: {:?}", raised.borrow());
        assert_eq!(field_text(cx), "[[gc");
        keys(cx, "escape");
        assert_eq!(*raised.borrow(), [Input::Esc], "the next Esc hides");
    }

    #[gpui::test]
    fn no_candidates_closes_the_popup_and_enter_is_the_editors(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        type_text(cx, "[[");
        assert!(popup_open(&view, cx));
        type_text(cx, "zzzz");
        assert!(!popup_open(&view, cx), "nothing matches: closed, with no hint row");
        keys(cx, "enter");
        assert_eq!(field_text(cx), "[[zzzz\n");
    }

    /// The caret moved out of the query without an edit. The Slint app's popup stayed, stale, until a key closed it;
    /// here it closes as the caret leaves. Enter is the editor's.
    #[gpui::test]
    fn a_stale_link_popup_only_closes_and_enter_is_the_editors(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        type_text(cx, "see [[gc");
        assert!(popup_open(&view, cx));
        put_caret(&view, cx, 2);
        assert!(!popup_open(&view, cx), "the caret left the query");
        keys(cx, "enter");
        assert!(!popup_open(&view, cx));
        assert_eq!(field_text(cx), "se\ne [[gc");
    }

    /// The caret moved inside the query the rows show (no edit since): the rows stay, and Enter puts the pick in place
    /// of the whole query, with no newline.
    #[gpui::test]
    fn enter_with_the_caret_inside_a_visible_link_query_accepts_it(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        let editor = view.read_with(cx, |v, _| v.editor.clone());
        for at in [7, 6] {
            cx.update(|window, cx| editor.update(cx, |e, cx| e.clear(window, cx)));
            type_text(cx, "see [[gc");
            assert!(popup_open(&view, cx));
            put_caret(&view, cx, at);
            assert_eq!(popup_of(&view, cx).labels, ["GC windows"], "caret {at}");
            keys(cx, "enter");
            assert!(!popup_open(&view, cx));
            assert_eq!(field_text(cx), format!("see {GC_LINK}"), "caret {at}");
        }
    }

    #[gpui::test]
    fn the_popup_switches_between_tags_and_links(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        let p = popup_of(&view, cx);
        assert_eq!((p.labels, p.wide), (vec!["#work".to_string()], false));
        type_text(cx, " [[");
        let p = popup_of(&view, cx);
        assert!(p.open && p.wide, "{p:?}");
        assert_eq!(p.labels[..2], ["Today", "Yesterday"]);
        keys(cx, "backspace backspace backspace");
        assert_eq!(field_text(cx), "#wo");
        let p = popup_of(&view, cx);
        assert!(p.open && !p.wide, "{p:?}");
        assert_eq!(p.labels, ["#work"]);
        keys(cx, "enter");
        assert_eq!(field_text(cx), "#work");
    }

    /// The field's pills: where each is, and its label.
    fn pills(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Vec<(std::ops::Range<usize>, String)> {
        let f = field(view, cx);
        f.read_with(cx, |f, _| f.tokens().iter().map(|s| (s.range(), s.token().label().to_string())).collect())
    }

    /// The draft's text is what was saved: the pills come back with it.
    #[gpui::test]
    fn a_restored_draft_shows_its_links_as_pills(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let page_link = "[#Work](notrino://tag/work)";
        let text = format!("see {GC_LINK} and {page_link}\n`{GC_LINK}`");
        seed_draft(&state(&view, cx), &text);
        show(&view, cx);
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), text);
        let page = text.find(page_link).unwrap();
        let shown = [(4..4 + GC_LINK.len(), "GC windows".to_string()), (page..page + page_link.len(), "#Work".to_string())];
        assert_eq!(pills(&view, cx), shown, "not the one in code");
    }

    /// What a pick writes is the Markdown wherever the text goes: the controller hears it, the autosave writes it, and a
    /// hide keeps it as a draft.
    #[gpui::test]
    fn a_picked_links_markdown_reaches_the_controller_and_the_draft(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        note_at(&st, "GC windows", GC);
        show(&view, cx);
        type_text(cx, "see [[gc");
        keys(cx, "enter");
        let text = format!("see {GC_LINK}");
        assert_eq!(pills(&view, cx).len(), 1);
        assert_eq!(ctl(&view, cx).compose().text, text);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(current_draft(&st), Some(text.clone()), "autosaved");
        hide(&view, cx);
        assert_eq!(drafts(&st), [text], "kept at the hide");
    }

    /// A pick is a pill only where a load of the same text makes one: not in a `~~~` or an indented code block, nor
    /// after a `!`, where the Markdown is code or a picture. Both read it with `links_in`.
    #[gpui::test]
    fn a_pick_where_a_load_shows_text_stays_text(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        let editor = view.read_with(cx, |v, _| v.editor.clone());
        for (before, pills_too) in [("~~~\n", false), ("    ", false), ("!", false), ("see ", true)] {
            cx.update(|window, cx| editor.update(cx, |e, cx| e.clear(window, cx)));
            type_text(cx, &format!("{before}[[gc"));
            keys(cx, "enter");
            let text = format!("{before}{GC_LINK}");
            assert_eq!(field_text(cx), text);
            let picked = pills(&view, cx);
            assert_eq!(picked.len(), usize::from(pills_too), "{before:?}: {picked:?}");
            cx.update(|window, cx| editor.update(cx, |e, cx| e.load(&text, window, cx)));
            assert_eq!(pills(&view, cx), picked, "{before:?}: a load agrees");
        }
    }

    /// Pills off (`links::PILLS`): a pick and a restore leave the Markdown as text, and nothing else changes.
    #[gpui::test]
    fn with_pills_off_the_picker_leaves_raw_text(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        type_text(cx, "see [[gc");
        keys(cx, "enter");
        assert_eq!(pills(&view, cx), [(4..4 + GC_LINK.len(), "GC windows".to_string())], "on, it is a pill");
        let editor = view.read_with(cx, |v, _| v.editor.clone());
        cx.update(|_, cx| editor.update(cx, |e, _| e.set_pills(false)));
        type_text(cx, " [[gc");
        keys(cx, "enter");
        let text = format!("see {GC_LINK} {GC_LINK}");
        assert_eq!((field_text(cx), caret(&view, cx)), (text.clone(), text.len()));
        assert_eq!(pills(&view, cx).len(), 1, "the second pick is text");
        keys(cx, "secondary-z");
        assert_eq!(field_text(cx), format!("see {GC_LINK} [[gc"), "one undo step, as with pills");
        cx.update(|window, cx| editor.update(cx, |e, cx| e.load(&text, window, cx)));
        assert_eq!((field_text(cx), pills(&view, cx)), (text, vec![]));
    }

    /// A press outside the popup closes it and goes no further: on × here (the Slint app's test pressed ⋯, whose system
    /// menu a test can't show), and on the card's edge. Typing opens it again; with it closed, × closes the panel.
    #[gpui::test]
    fn outside_click_closes_the_tag_popup_without_acting_underneath(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#wo");
        assert!(popup_open(&view, cx));
        click(cx, "Close");
        assert!(!popup_open(&view, cx));
        assert!(raised.borrow().is_empty(), "the click did not reach the button: {:?}", raised.borrow());
        assert_eq!(field_text(cx), "#wo");
        type_text(cx, "r");
        assert!(popup_open(&view, cx), "typing opens it again");
        let edge = gpui::point(px(600.), card_top(&view, cx) + px(5.));
        cx.simulate_click(edge, Modifiers::none());
        assert!(!popup_open(&view, cx));
        assert_eq!((field_text(cx), caret(&view, cx)), ("#wor".to_string(), 4));
        click(cx, "Close");
        assert_eq!(*raised.borrow(), [Input::Close]);
    }

    /// The Slint app's rows take a click too: it picks the row, and the keyboard stays in the editor.
    #[gpui::test]
    fn a_click_on_a_row_picks_it(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "#w");
        settle(cx);
        testrig::click_at(cx, "#wine", 1);
        assert_eq!(field_text(cx), "#wine");
        assert!(!popup_open(&view, cx));
        type_text(cx, "!");
        assert_eq!(field_text(cx), "#wine!");
    }

    #[gpui::test]
    fn a_tag_after_an_emoji_is_replaced_whole(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        seed_tags(&state(&view, cx));
        show(&view, cx);
        type_text(cx, "👩‍👩‍👧 #wo");
        assert_eq!(popup_of(&view, cx).labels, ["#work"]);
        keys(cx, "enter");
        assert_eq!(field_text(cx), "👩‍👩‍👧 #work");
    }

    /// "#w" opens it; while "に" is composed, ↓ and ↩ change neither the selection nor the text. Once the input method
    /// commits, they are the popup's again.
    #[gpui::test]
    fn while_composing_the_popup_takes_no_key(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        let st = state(&view, cx);
        seed_tags(&st);
        save_note(&st, "e #wonder", chrono::Local::now().fixed_offset());
        show(&view, cx);
        type_text(cx, "#w");
        assert_eq!(popup_of(&view, cx).labels, ["#work", "#wine", "#wonder"]);
        let f = field(&view, cx);
        mark_text(cx, &f, "に");
        keys(cx, "down");
        keys(cx, "enter");
        let now = view.read_with(cx, |v, cx| (v.popup.list().selected(), v.editor.read(cx).text(cx), v.editor.read(cx).is_composing()));
        assert_eq!(now, (0, "#w".to_string(), true));
        assert_eq!(f.read_with(cx, |f, _| f.text().to_string()), "#wに", "what is composed stays");
        commit_text(cx, &f, "o");
        assert_eq!(popup_of(&view, cx).labels, ["#work", "#wonder"]);
        keys(cx, "down");
        assert_eq!(popup_of(&view, cx).selected, 1);
        keys(cx, "enter");
        assert_eq!(field_text(cx), "#wonder");
    }

    /// Eight rows over the first line reach past the card's top: the popup claims that reach before it is drawn, and is
    /// drawn above the caret once the window has grown by it. Closed, it gives the room back.
    #[gpui::test]
    fn a_popup_reaching_above_the_card_claims_that_room_first(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        for day in 10..16 {
            note_at(&st, &format!("note of the {day}th"), &format!("2026-11-{day}T09:00:00-08:00"));
        }
        settle(cx);
        ops.calls.take();
        type_text(cx, "[[");
        assert_eq!(popup_of(&view, cx).labels.len(), 8);
        let caret_top = caret_at(&view, cx).top() - card_top(&view, cx);
        let reach = f32::from(px(4. + 8. * 24. + 8.) - caret_top).ceil() as i32;
        assert!(reach > 0, "{caret_top:?}");
        assert_eq!(claim(&view, cx), Some(reach), "claimed at its first frame");
        assert!(find(cx, "Link suggestions").is_none(), "not drawn before the window has the room");
        settle(cx);
        assert_eq!(ops.at.get(), Rect { y: CARD.y - reach, h: CARD.h + reach, ..CARD }, "the window grew by the reach");
        let list = find(cx, "Link suggestions").and_then(|f| f.bounds).expect("drawn once the window has the room");
        let gap = f32::from(caret_at(&view, cx).top() - list.bottom());
        assert!((gap - 4.).abs() < 0.5, "4 px above the caret (as laid out, to the pixel): {gap}");
        assert!(list.top() < card_top(&view, cx), "past the card's top: {list:?}");
        keys(cx, "escape");
        settle(cx);
        assert_eq!((claim(&view, cx), ops.at.get()), (None, CARD), "its room given back");
    }

    /// A hide closes the popup before it does anything else, and ends the link query: the next one loads again. The text
    /// the drafts folder refused comes back into the editor at the show, and opens nothing.
    #[gpui::test]
    fn a_hide_closes_the_popup_first(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        note_at(&st, "GC windows", GC);
        st.refuse_drafts();
        show(&view, cx);
        type_text(cx, "[[gc");
        settle(cx);
        assert!(find(cx, "Link suggestions").is_some());
        assert_eq!((link_loads(&view, cx), claim(&view, cx)), (1, Some(0)));
        hide(&view, cx);
        assert!(!popup_open(&view, cx));
        assert_eq!(claim(&view, cx), None, "its room went with the window");
        show(&view, cx);
        assert_eq!(field_text(cx), "[[gc", "the text the drafts folder refused");
        assert!(!popup_open(&view, cx), "a text loaded opens nothing");
        assert!(find(cx, "Link suggestions").is_none());
        type_text(cx, " w");
        assert_eq!(popup_of(&view, cx).labels, ["GC windows"]);
        assert_eq!(link_loads(&view, cx), 2, "the hide ended the query");
        st.allow_drafts();
    }

    /// The view's part of the Slint app's `the_link_picker_loads_its_sources_once_per_query`: one query loads what the
    /// picker searches once, keystroke by keystroke; the note a save wrote is in the notes once it is indexed, and the
    /// notes changing ends the query, so the next keystroke offers it.
    #[gpui::test]
    fn a_note_just_saved_is_offered_by_the_next_link_popup(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        type_text(cx, "GC windows");
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end", "saved"], "the save hides the panel");
        show(&view, cx);
        for key in ["[", "[", "g", "c"] {
            type_text(cx, key);
        }
        assert!(!popup_open(&view, cx), "not saved yet: nothing matches");
        assert_eq!(link_loads(&view, cx), 1, "one query, one load");
        drop(hold);
        land(&s, cx);
        assert_eq!(s.notes(), 1);
        // Indexed off this thread; then the notes changed (`notes_hook`, through a loop the rig doesn't run).
        let since = std::time::Instant::now();
        while notrino_app::service::recent_logic(&s.st, None, 10).unwrap().is_empty() {
            assert!(since.elapsed() < Duration::from_secs(10), "the note was never indexed");
            std::thread::sleep(Duration::from_millis(10));
        }
        s.ctl.notes_changed();
        settle(cx);
        type_text(cx, " w");
        assert_eq!(popup_of(&view, cx).labels, ["GC windows"]);
        assert_eq!(link_loads(&view, cx), 2);
    }

    /// Only a row takes a press, as in the Slint app: one on the hint row or on the popup's edge (its inset) is the
    /// catcher's under it, which closes it and leaves the text and the caret as they are.
    #[gpui::test]
    fn a_press_on_the_popup_off_its_rows_closes_it(cx: &mut TestAppContext) {
        let (view, cx, raised) = panel(cx);
        show(&view, cx);
        type_text(cx, "#a");
        settle(cx);
        assert!(popup_of(&view, cx).hint);
        click(cx, HINT);
        assert!(!popup_open(&view, cx), "the hint row");
        type_text(cx, "b");
        settle(cx);
        let list = find(cx, "Tag suggestions").and_then(|f| f.bounds).expect("drawn");
        cx.simulate_click(list.origin + gpui::point(px(2.), px(2.)), Modifiers::none());
        assert!(!popup_open(&view, cx), "the inset over the hint row");
        seed_tags(&state(&view, cx));
        type_text(cx, " #w");
        settle(cx);
        assert_eq!(popup_of(&view, cx).labels, ["#work", "#wine"]);
        let list = find(cx, "Tag suggestions").and_then(|f| f.bounds).expect("drawn");
        cx.simulate_click(gpui::point(list.left() + px(20.), list.bottom() - px(2.)), Modifiers::none());
        assert!(!popup_open(&view, cx), "the inset under the rows");
        assert_eq!((field_text(cx), caret(&view, cx)), ("#ab #w".to_string(), 6));
        assert!(raised.borrow().is_empty(), "{:?}", raised.borrow());
    }

    /// A press on the popup has the input method commit what it composes, as one anywhere outside the field does
    /// (`a_press_outside_the_field_completes_a_composition`): on a row, which picks nothing while it composes, and on
    /// the popup's edge, which closes it.
    #[gpui::test]
    fn a_press_on_the_popup_completes_a_composition(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        seed_tags(&state(&view, cx));
        type_text(cx, "#w");
        settle(cx);
        let f = field(&view, cx);
        mark_text(cx, &f, "に");
        let press = |cx: &mut VisualTestContext, at| {
            cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
            run_deferred();
        };
        let row = testrig::bounds_at(cx, "#wine", 1).expect("drawn");
        press(cx, row.center());
        assert_eq!(asked(&ops, "complete_composition"), 1, "on a row");
        assert!(popup_open(&view, cx));
        assert_eq!(f.read_with(cx, |f, _| f.text().to_string()), "#wに", "nothing picked");
        let list = find(cx, "Tag suggestions").and_then(|f| f.bounds).expect("drawn");
        press(cx, list.origin + gpui::point(px(2.), px(2.)));
        assert_eq!(asked(&ops, "complete_composition"), 2, "on the edge");
        assert!(!popup_open(&view, cx));
    }

    /// A selection closes the popup and ends the link query: the same query, typed on, loads again.
    #[gpui::test]
    fn a_selection_closes_the_popup_and_ends_the_link_query(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        note_at(&state(&view, cx), "GC windows", GC);
        show(&view, cx);
        type_text(cx, "[[gc");
        assert_eq!((popup_of(&view, cx).labels, link_loads(&view, cx)), (vec!["GC windows".to_string()], 1));
        keys(cx, "shift-left");
        assert!(!popup_open(&view, cx), "a selection closes it");
        keys(cx, "right");
        assert!(!popup_open(&view, cx), "a move opens nothing");
        type_text(cx, " w");
        assert_eq!(popup_of(&view, cx).labels, ["GC windows"]);
        assert_eq!(link_loads(&view, cx), 2, "the selection ended the query");
    }

    /// With no room above a card at the work area's top, eight rows don't fit: the popup shows as many as fit below
    /// the caret, and they follow the selection, which is the last of them once it is past the first ones.
    #[gpui::test]
    fn fewer_rows_on_show_than_listed_keep_the_selected_one_among_them(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        on_the_16th(&view, cx);
        let st = state(&view, cx);
        for day in 10..16 {
            note_at(&st, &format!("note of the {day}th"), &format!("2026-11-{day}T09:00:00-08:00"));
        }
        show_on(&view, cx, Rect { y: WORK.y, ..CARD }, WORK);
        type_text(cx, "[[");
        settle(cx);
        let labels = popup_of(&view, cx).labels;
        assert_eq!(labels.len(), 8);
        let drawn = |cx: &mut VisualTestContext| by_role(cx, "ListItem").into_iter().map(|f| f.label).collect::<Vec<_>>();
        let shown = drawn(cx).len();
        assert!((1..8).contains(&shown), "fewer than listed: {shown}");
        assert_eq!(claim(&view, cx), Some(0), "nothing above the card");
        assert_eq!(drawn(cx), labels[..shown]);
        for _ in 0..shown {
            keys(cx, "down");
        }
        assert_eq!(popup_of(&view, cx).selected, shown);
        assert_eq!(drawn(cx), labels[1..=shown], "the selected row is the last shown");
        keys(cx, "up");
        assert_eq!(drawn(cx), labels[..shown]);
        for _ in 0..shown {
            keys(cx, "up");
        }
        assert_eq!(popup_of(&view, cx).selected, 7, "wrapped to the last row");
        assert_eq!(drawn(cx), labels[8 - shown..]);
    }

    /// ⌘↩ ends the link query (what the picker searches is out of date): with the panel kept open, since the drafts
    /// folder refused the keep, the next keystroke of the same query loads again, before the save lands.
    #[gpui::test]
    fn cmd_return_ends_the_link_query(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        s.st.refuse_drafts();
        type_text(cx, "[[");
        assert!(popup_open(&view, cx));
        assert_eq!(link_loads(&view, cx), 1);
        let hold = s.st.io.hold();
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end"], "the panel stays");
        assert_eq!(editor_text(&view, cx), "[[");
        type_text(cx, "g");
        assert_eq!(link_loads(&view, cx), 2, "⌘↩ ended the query");
        drop(hold);
        land(&s, cx);
        s.st.allow_drafts();
        assert_eq!(s.notes(), 1);
    }

    // --- the screenshot chip

    /// The screenshots `view`'s controller asks for, held for the test, taken from `screen` (a fake).
    fn shots_of(view: &Entity<PanelView>, cx: &mut VisualTestContext, screen: impl notrino_app::platform::ScreenCapture + 'static) -> Rc<Held> {
        Held::on(&ctl(view, cx), &state(view, cx), screen)
    }

    /// The screenshots asked for, taken and landed, and the view drawn with them.
    fn shots_shown(shots: &Held, cx: &mut VisualTestContext) {
        shots.land();
        settle(cx);
    }

    /// The thumbnail the chip draws, if it draws one.
    fn thumb_id(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Option<gpui::ImageId> {
        view.read_with(cx, |v, _| v.thumb_image().map(|i| i.id))
    }

    /// 📷 (the Mac's alone; elsewhere the controller is asked as a restore's screenshot would come): the chip shows under
    /// the editor with the thumbnail, ↻ and ×, and the card asks for its 70 px. ↻ takes another, with an image of its
    /// own; × takes it off, its image freed, and the 70 px are given back.
    #[gpui::test]
    fn the_chip_shows_with_retake_and_remove_and_the_card_asks_for_70_more(cx: &mut TestAppContext) {
        let (view, ops, cx) = panel_in_a_window(cx);
        let shots = shots_of(&view, cx, Shades::new(Duration::ZERO));
        settle(cx);
        assert!(find(cx, "Retake").is_none());
        #[cfg(target_os = "macos")]
        click(cx, "Attach screenshot");
        #[cfg(not(target_os = "macos"))]
        ctl(&view, cx).toggle_shot();
        shots_shown(&shots, cx);
        assert_eq!(ops.at.get(), Rect { y: 740 - 310, h: 310, ..CARD });
        assert!(find(cx, "Screenshot").is_some_and(|f| f.role == "Image"), "the thumbnail");
        assert!(find(cx, "Retake").is_some() && find(cx, "Remove screenshot").is_some());
        let first = thumb_id(&view, cx).expect("an image");
        click(cx, "Retake");
        assert_eq!(*shots.asked.borrow(), [false, true], "a retake");
        shots_shown(&shots, cx);
        let second = thumb_id(&view, cx).expect("an image");
        assert_ne!(first, second, "the new one's own");
        click(cx, "Remove screenshot");
        settle(cx);
        assert!(find(cx, "Retake").is_none() && find(cx, "Screenshot").is_none());
        assert!(ctl(&view, cx).compose().shot.is_none());
        assert_eq!(thumb_id(&view, cx), None, "its image freed");
        assert_eq!(ops.at.get(), CARD, "the 70 px given back");
    }

    /// Each attached picture is a 24 px row under the screenshot chip, read as "Picture <name>", whose × removes it by
    /// index. The footer's button asks for the dialog. (An append's and an edit's are 2b's.)
    #[gpui::test]
    fn picture_chips_take_their_rows_and_remove_by_index(cx: &mut TestAppContext) {
        use notrino_app::attach::Incoming;
        use notrino_core::store::PictureSource;
        let (view, ops, cx) = panel_in_a_window(cx);
        let ctl = ctl(&view, cx);
        let src = tempfile::tempdir().unwrap();
        let a = src.path().join("a.heic");
        std::fs::write(&a, "picture bytes").unwrap();
        ctl.take_pictures(Incoming::Files(vec![a.clone()]));
        ctl.take_pictures(Incoming::Pasted(PictureSource::Pasted { bytes: Arc::new(b"png".to_vec()), ext: "png".into() }));
        settle(cx);
        assert_eq!(ops.at.get(), Rect { y: 740 - 288, h: 288, ..CARD }, "48 more");
        let a_row = find(cx, "Picture a.heic").expect("its row");
        assert_eq!(a_row.role, "Label");
        assert!(find(cx, "Picture Pasted picture").is_some());
        let row = testrig::bounds_at(cx, "Picture a.heic", 0).expect("drawn");
        assert_eq!(f32::from(row.size.height), 24., "a row of 24 px");
        testrig::click_at(cx, "Remove picture Pasted picture", 1);
        settle(cx);
        assert_eq!(ctl.compose().pictures, [PictureSource::File(a)]);
        assert_eq!(ops.at.get(), Rect { y: 740 - 264, h: 264, ..CARD }, "24 given back");
        let ways = intake::tests::FakeWaysIn::on(&view, cx);
        click(cx, "Attach picture");
        settle(cx);
        assert_eq!(ways.asked.get(), 1, "the footer's button asks for the dialog");
    }

    /// A hide keeps the screenshot with the text as a dismissed draft, and the chip goes with them. The next show is
    /// blank; ⌘Z there brings back both, the screenshot on the chip and pending again.
    #[gpui::test]
    fn a_hide_keeps_the_screenshot_with_its_draft_and_a_restore_brings_it_back(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let shots = shots_of(&view, cx, notrino_app::capture::fakes::FakeCapture::granted());
        let st = state(&view, cx);
        type_text(cx, "with a screenshot");
        ctl(&view, cx).toggle_shot();
        shots_shown(&shots, cx);
        assert!(find(cx, "Screenshot").is_some());
        hide(&view, cx);
        let kept = notrino_app::service::list_drafts_logic(&st).unwrap();
        assert!(kept.len() == 1 && kept[0].has_screenshot, "{kept:?}");
        assert_eq!(thumb_id(&view, cx), None, "the chip's image freed");
        show(&view, cx);
        settle(cx);
        assert!(find(cx, "Retake").is_none(), "a new show is blank");
        keys(cx, "secondary-z");
        settle(cx);
        assert_eq!(field_text(cx), "with a screenshot");
        assert!(find(cx, "Screenshot").is_some() && find(cx, "Retake").is_some(), "the screenshot is back on the chip");
        assert!(st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
    }

    /// ⌘↩ with a screenshot alone saves a note that holds it, and the panel hides.
    #[gpui::test]
    fn a_screenshot_alone_can_be_saved(cx: &mut TestAppContext) {
        let (view, cx, s) = saving_panel(cx, |_| {});
        let shots = Held::on(&s.ctl, &s.st, notrino_app::capture::fakes::FakeCapture::granted());
        assert!(!s.ctl.can_save(), "nothing to save yet");
        #[cfg(target_os = "macos")]
        click(cx, "Attach screenshot");
        #[cfg(not(target_os = "macos"))]
        s.ctl.toggle_shot();
        shots_shown(&shots, cx);
        assert_eq!(editor_text(&view, cx), "");
        cmd_return(cx);
        assert_eq!(s.shell.take(), ["begin", "end", "saved"], "saved and hidden");
        land(&s, cx);
        let notes = note_files(s.st.store.root());
        assert_eq!(notes.len(), 1);
        let body = notrino_core::frontmatter::parse(&std::fs::read_to_string(&notes[0]).unwrap()).unwrap().body;
        assert!(body.contains("screen-"), "{body}");
        assert_eq!(s.heard.said(), ["Saved"]);
    }

    /// The ⋯ menu's Auto-screenshot (the Mac's alone) turns it on, with its check mark, and takes one: none was
    /// attached. Picked again, it is off.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn auto_screenshot_toggles(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let shots = shots_of(&view, cx, notrino_app::capture::fakes::FakeCapture::granted());
        let checked = |view: &Entity<PanelView>, cx: &mut VisualTestContext| {
            let items = view.read_with(cx, |v, _| v.relist_drafts_and_menu_items());
            items.iter().any(|i| matches!(i, Item::Row { label, checked: Some(true), .. } if label == "Auto-screenshot"))
        };
        let ctl = ctl(&view, cx);
        assert!(!ctl.compose().auto_shot_wanted() && !checked(&view, cx));
        pick(&view, cx, "Auto-screenshot");
        assert!(ctl.compose().auto_shot);
        assert!(checked(&view, cx), "a check mark when on");
        assert_eq!(*shots.asked.borrow(), [false], "one taken: none was attached");
        pick(&view, cx, "Auto-screenshot");
        assert!(!ctl.compose().auto_shot && !ctl.compose().auto_shot_wanted());
        assert!(!checked(&view, cx));
    }

    /// Off the Mac there are no screenshots: no camera, no Auto-screenshot row, and Ctrl+Shift+S does nothing.
    #[cfg(not(target_os = "macos"))]
    #[gpui::test]
    fn off_the_mac_there_is_no_screenshot_button_row_or_key(cx: &mut TestAppContext) {
        let (view, cx, _) = panel(cx);
        show(&view, cx);
        let shots = shots_of(&view, cx, notrino_app::capture::fakes::FakeCapture::granted());
        assert!(find(cx, "Attach screenshot").is_none());
        let items = view.read_with(cx, |v, _| v.relist_drafts_and_menu_items());
        assert!(!menu::labels(&items).into_iter().flatten().any(|l| l == "Auto-screenshot"));
        keys(cx, "secondary-shift-s");
        settle(cx);
        assert!(shots.asked.borrow().is_empty(), "no capture");
        assert!(ctl(&view, cx).compose().shot.is_none());
        assert_eq!(field_text(cx), "", "nor a letter");
    }

    /// Off the Mac neither the screenshot shortcut nor auto-screenshot (`screenshot_default`, set in the settings file)
    /// starts a capture, nor does a show take the screen: no line says screenshots aren't supported here.
    #[cfg(not(target_os = "macos"))]
    #[gpui::test]
    fn off_the_mac_the_screenshot_shortcut_and_auto_screenshot_start_none(cx: &mut TestAppContext) {
        use crate::panel::compose_ctl::tests::ShowJobs;
        let (view, cx, _) = panel(cx);
        let (st, ctl) = (state(&view, cx), ctl(&view, cx));
        st.settings.set(Settings { screenshot_default: true, ..st.settings.get() });
        let shots = shots_of(&view, cx, Shades::new(Duration::ZERO));
        let show_jobs = ShowJobs::on(&ctl, Arc::new(Shades::new(Duration::ZERO)));
        show(&view, cx);
        assert!(ctl.compose().auto_shot, "on, as the settings have it");
        ctl.shown(Some(42));
        assert_eq!(show_jobs.run(), 1, "the app's lookup alone");
        assert!(!ctl.request_shot(), "the screenshot shortcut");
        settle(cx);
        assert!(shots.asked.borrow().is_empty(), "no capture");
        assert!(st.shots.take(Duration::ZERO).is_none(), "the screen untaken");
        assert_eq!(ctl.compose().line(), None, "no line");
    }
}

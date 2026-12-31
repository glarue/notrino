//! The panel's editor: the one place that touches gpui-component's text field, and where everything the panel writes
//! comes from. The field's value holds what an input method is still composing (Japanese, a dead key); `Editor` hands
//! out the committed text only, so a half-composed word is never saved. Around the field it adds what the library
//! lacks: the row keys, a list item's Tab, bold and italic, a single cursor, and keys that commit nothing while an
//! input method composes. It tells the speller and the styler what the field holds.
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{div, prelude::*, px, relative, Action, App, Bounds, Context, Entity, EntityInputHandler as _, EventEmitter};
use gpui::{Focusable as _, MouseButton, MouseDownEvent, Pixels, Point, SharedString, Subscription, Window};
use gpui_component::input::{Backspace, Copy, CorrectSpelling, Cut, Enter, Escape, Indent, IndentInline, Outdent};
use gpui_component::input::{InputEvent, Misspelling, Rope, RopeExt as _, Textarea, TextareaState};
use gpui_component::input::{OutdentInline, Paste, Redo, SelectAll, Undo};
use gpui_component::Size;
use notrino_app::panel::textkeys::{indent_item, row_span};

use super::frames;
use super::intake::PasteHook;
use super::links;
use super::menu;
use super::spelling::{self, Hook, Speller};
use super::styling::{self, Styler};
use crate::fonts::Fonts;
use crate::keys::{Bold, DeleteToRowStart, IgnoreSpelling, ItemIndent, ItemOutdent, Italic, NoKey};
use crate::keys::{RowEnd, RowStart, SelectRowEnd, SelectRowStart};
use crate::theme::{ThemeGlobal, FONT_PX};

/// A row's height, in font sizes: 21 px on every system, whatever its font asks for (GPUI draws rows in whole px). It is
/// the Slint editor's on the Mac: 1.17 times the 1.178 of the Mac's system font, 20.67 px.
const LINE_HEIGHT: f32 = 1.378;

/// Where the text stands in the editor, as in the Slint app's: from the left, and from above and below. The field's own
/// insets are larger, so the field is drawn past the editor's edges by the difference, which is cut off.
const INSET_X: f32 = 6.0;
const INSET_Y: f32 = 4.0;

/// What happened in the editor. Its handler finds the editor up to date: `Editor::text` is what was committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The committed text changed. Never for what is being composed, nor by `clear`, `load` or `drop_composition`.
    Edited,
    /// The caret or the selection moved without an edit.
    Moved,
    Focused,
    Blurred,
    /// Esc or Undo canceled what an input method was composing: the field has dropped it, and the input method still
    /// holds it. After an Undo, `finish_undo` is owed once the input method has dropped it too.
    CompositionCanceled,
}

/// The field as `Editor::look` last found it.
#[derive(Default)]
struct Seen {
    /// What an input method is composing, in bytes of the field's value.
    marked: Option<Range<usize>>,
    /// The committed text: the field's without `marked`. The two below are offsets in it.
    text: Rope,
    selection: Range<usize>,
    caret: usize,
}

pub struct Editor {
    field: Entity<TextareaState>,
    seen: Seen,
    /// The committed text at the last `Edited`, or as `clear`, `load` or `drop_composition` left it.
    told: Rope,
    /// The text an Undo that canceled a composition left, while the step it goes on to take back waits for
    /// `finish_undo`. No `Edited` meanwhile: the text is in passing.
    held_undo: Option<Rope>,
    speller: Rc<Speller>,
    styler: Styler,
    /// The text has changed since the styles were set, or was replaced by the same: they moved with it, those of what
    /// went are gone, and what replaced a styled text has its styles.
    unstyled: bool,
    /// Where the right button was last pressed, in the window.
    right_click: Point<Pixels>,
    /// Where any button was last pressed in the editor, in the window (`pressed_at`).
    press: Option<Point<Pixels>>,
    /// The misspelled word the menu was last opened on, and where it was.
    offered: Option<(Range<usize>, SharedString)>,
    height: Pixels,
    /// A paste's hook (`set_pictures`): true when it took the paste, and nothing is typed.
    paste: Option<PasteHook>,
    /// Whether the menu's "Attach Picture…" is on.
    can_attach: Rc<dyn Fn() -> bool>,
    /// Picked and loaded links show as pills (`links::PILLS`).
    pills: bool,
    /// What `content_h` answers, whatever the text.
    #[cfg(test)]
    pub(super) pinned_h: Option<f32>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<EditorEvent> for Editor {}

impl Editor {
    /// A blank editor, one row tall until `set_height`. Typing after a pause of `undo_pause` starts a new undo step.
    /// `speller` is this editor's own: it follows what the field holds.
    pub fn new(
        undo_pause: Duration,
        placeholder: SharedString,
        speller: Rc<Speller>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hook = Hook(speller.clone());
        // No `auto_grow`: it would turn the field's Tab off, and the card sets the height.
        let field = cx.new(|cx| {
            TextareaState::new(window, cx)
                .undo_group_interval(undo_pause)
                .scroll_bounce(false)
                .placeholder(placeholder)
                .spell_checker(hook)
        });
        speller.set_field(&field);
        let _subscriptions = [
            cx.observe_in(&field, window, |this, _, window, cx| this.note(window, cx)),
            cx.subscribe_in(&field, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    this.unstyled = true;
                    this.note(window, cx);
                }
                InputEvent::Focus => cx.emit(EditorEvent::Focused),
                InputEvent::Blur => cx.emit(EditorEvent::Blurred),
                InputEvent::PressEnter { .. } => {}
            }),
            cx.observe_global_in::<ThemeGlobal>(window, |this, window, cx| {
                this.note(window, cx);
                this.restyle(false, window, cx);
            }),
        ];
        Editor {
            field,
            seen: Seen::default(),
            told: Rope::default(),
            speller,
            styler: Styler::default(),
            unstyled: false,
            right_click: Point::default(),
            press: None,
            held_undo: None,
            offered: None,
            height: px((FONT_PX * LINE_HEIGHT).round() + 2. * INSET_Y),
            paste: None,
            can_attach: Rc::new(|| false),
            pills: links::PILLS,
            #[cfg(test)]
            pinned_h: None,
            _subscriptions,
        }
    }

    /// Reads the field again, and tells the speller. True when the caret or the selection isn't where it was.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = self.field.update(cx, |f, cx| {
            let mut text = f.text().clone();
            let marked = f.marked_text_range(window, cx).map(|marked| {
                text.offset_utf16_to_offset(marked.start)..text.offset_utf16_to_offset(marked.end)
            });
            if self.speller.set_hold(&text, marked.clone()) {
                self.speller.ask_again(f, cx);
            }
            let Some(marked) = marked else {
                return Seen { marked: None, text, selection: f.selected_range(), caret: f.cursor() };
            };
            text.replace(marked.clone(), "");
            let caret = marked.start;
            Seen { marked: Some(marked), text, selection: caret..caret, caret }
        });
        let moved = (&now.selection, now.caret) != (&self.seen.selection, self.seen.caret);
        self.unstyled |= now.text != self.seen.text;
        self.seen = now;
        moved
    }

    /// Tells what became of the field since the last look: `Edited` when the committed text isn't the one last told, else
    /// `Moved` when the caret or the selection moved. It goes by the text, not by the field's `Change`, which is missing
    /// where a composition ends and still leaves another text: canceled, it doesn't bring back the selection it
    /// replaced; unmarked, the library compares with a text from before an earlier cancel.
    fn note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.look(window, cx);
        match self.composing() {
            Some(marked) => self.drop_styles_in(marked, cx),
            None if self.unstyled => self.restyle(true, window, cx),
            None => {}
        }
        if !self.is_composing() && self.held_undo.is_none() && self.seen.text != self.told {
            self.told = self.seen.text.clone();
            self.reveal_caret(cx);
            cx.emit(EditorEvent::Edited);
        } else if moved {
            cx.emit(EditorEvent::Moved);
        }
    }

    /// Sets the field's styles for the text last seen. A line being composed keeps the ones it has until the composition
    /// ends: in another weight the text around the caret would jump. `reveal`: with the caret in sight.
    ///
    /// Bold is wider and italic narrower, so a line may wrap elsewhere, which the library finds out only as it draws.
    /// Then a frame is drawn at once, not to be shown: the card asks for its height after each frame, and is as tall as
    /// the text when the next one comes; and only then can the caret's row be told.
    fn restyle(&mut self, reveal: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unstyled = self.is_composing();
        let (text, hold) = (self.field.read(cx).text().to_string(), self.composing());
        let mut styles = self.styler.decorations(&text, hold.clone(), cx.global::<ThemeGlobal>());
        if let Some(hold) = hold {
            let held = styling::lines_of(&text, &hold);
            let old = self.field.read(cx).decorations().iter();
            styles.extend(old.filter(|d| d.range.start < held.end && held.start < d.range.end).cloned());
            styles.sort_by_key(|d| d.range.start);
        }
        let rewraps = styling::fonts(self.field.read(cx).decorations()) != styling::fonts(&styles);
        self.field.update(cx, |f, cx| f.set_decorations(styles, cx));
        if rewraps {
            let me = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                frames::unshown(|| window.draw(cx).clear(cx));
                if reveal {
                    let _ = me.update(cx, |e, cx| e.reveal_caret(cx));
                }
            });
        }
    }

    /// What is composed over a selection gets every style that was in it from the library, one over the other. Their text
    /// is gone. One that reaches past `marked` is around the composition, and stays.
    fn drop_styles_in(&self, marked: Range<usize>, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| {
            let around = |r: &Range<usize>| r.start < marked.start || marked.end < r.end;
            let styles = f.decorations().iter().filter(|d| around(&d.range)).cloned().collect();
            f.set_decorations(styles, cx);
        });
    }

    /// Turns spelling on or off: the words are checked, or their lines gone, at the next frame.
    pub fn set_spelling(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.speller.is_on() != on {
            self.speller.set_on(on);
            self.field.update(cx, |f, cx| self.speller.ask_again(f, cx));
        }
    }

    /// Whether the field composes now. The observer that keeps `seen` runs only once the update that changed the field
    /// ends, and the marked range itself can't be asked for without a window; this can.
    fn field_composes(&self, cx: &App) -> bool {
        self.field.read(cx).is_composing()
    }

    /// The committed text: the field's, without what an input method is composing.
    ///
    /// Right also inside the update that marks or commits, before the observer has run: while the field composes this
    /// is the text as last seen, never with anything composed, and otherwise the field's own. `selection` and `caret`
    /// go by the same rule, so the three always fit together.
    pub fn text(&self, cx: &App) -> String {
        if self.field_composes(cx) {
            return self.seen.text.to_string();
        }
        self.field.read(cx).text().to_string()
    }

    /// Where the last press in the editor was, in the window: a handler further out, which hears the same press after
    /// it, tells by it whether that press was in the editor.
    pub fn pressed_at(&self) -> Option<Point<Pixels>> {
        self.press
    }

    /// Whether an input method is composing.
    pub fn is_composing(&self) -> bool {
        self.seen.marked.is_some()
    }

    /// What an input method is composing, in bytes of the field's whole value. Every other offset here is one in
    /// `text`.
    pub fn composing(&self) -> Option<Range<usize>> {
        self.seen.marked.clone()
    }

    /// Takes the composition out of the field; the committed text and the caret's place stay. A selection it had
    /// replaced stays gone, and no event says so: whoever drops it reads `text`.
    pub fn drop_composition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            self.cancel_composition(window, cx);
            self.look(window, cx);
            self.told = self.seen.text.clone();
        }
    }

    /// Only while the field composes: with no composition the same call would delete the selection.
    fn cancel_composition(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "", None, window, cx));
    }

    /// Blank, with nothing to undo.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load("", window, cx);
    }

    /// `text`, with the caret at its end and nothing to undo. Its links show as pills (`links::content`).
    pub fn load(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let end = text.len();
        self.held_undo = None;
        self.speller.start_over();
        let content = if self.pills { links::content(text) } else { text.into() };
        self.field.update(cx, |f, cx| {
            f.set_value(content, window, cx);
            f.set_selected_range(end..end, cx);
        });
        self.reveal_caret(cx);
        let moved = self.look(window, cx);
        self.unstyled = true;
        self.told = self.seen.text.clone();
        if moved {
            cx.emit(EditorEvent::Moved);
        }
    }

    /// Puts `insert` in place of `range`: one undo step, the caret after it. With nothing to take out or put in, only
    /// the caret moves. False, and nothing done, while composing.
    pub fn replace(&mut self, range: Range<usize>, insert: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.field_composes(cx) {
            return false;
        }
        if range.is_empty() && insert.is_empty() {
            self.select(range, cx);
            self.note(window, cx);
            return true;
        }
        self.field.update(cx, |f, cx| {
            // `range` isn't selected first: undo would bring that selection back in place of the caret.
            let utf16 = f.text().offset_to_offset_utf16(range.start)..f.text().offset_to_offset_utf16(range.end);
            end_undo_step(f, cx);
            f.replace_text_in_range(Some(utf16), insert, window, cx);
            end_undo_step(f, cx);
        });
        // `Edited` follows. Looked at here, `text` is right even if a mark comes in this same update.
        self.look(window, cx);
        true
    }

    /// A link picked: `markdown` in place of `range`, shown as a pill with `label`; with pills off, or one the
    /// library won't take, as text. The text is the Markdown all the same. One undo step, the caret after it. False,
    /// and nothing done, while composing.
    pub fn insert_link(
        &mut self,
        range: Range<usize>,
        markdown: &str,
        label: &str,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.field_composes(cx) {
            return false;
        }
        if !self.pills {
            return self.replace(range, markdown, window, cx);
        }
        let token = links::token(markdown, label, target);
        let made = self.field.update(cx, |f, cx| {
            end_undo_step(f, cx);
            let made = f.replace_range_with_token(range.clone(), token, window, cx);
            end_undo_step(f, cx);
            made
        });
        if let Err(e) = made {
            log::warn!("editor: a link went in as text, not as a pill: {e}");
            return self.replace(range, markdown, window, cx);
        }
        self.look(window, cx);
        true
    }

    /// Puts `marker` on both sides of the selection, which stays on the same characters; with none, the caret ends
    /// between the two. One undo step. False, and nothing done, while composing.
    pub fn wrap(&mut self, marker: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.field_composes(cx) {
            return false;
        }
        let f = self.field.read(cx);
        let (range, inner) = (f.selected_range(), f.selected_text().to_string());
        self.replace(range.clone(), &format!("{marker}{inner}{marker}"), window, cx);
        let start = range.start + marker.len();
        self.select(start..start + inner.len(), cx);
        true
    }

    fn select(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| f.set_selected_range(range, cx));
    }

    /// The selection, in `text`: where the composition stands, while there is one.
    pub fn selection(&self, cx: &App) -> Range<usize> {
        if self.field_composes(cx) {
            return self.seen.selection.clone();
        }
        self.field.read(cx).selected_range()
    }

    /// The caret, in `text`: where the composition stands, while there is one.
    pub fn caret(&self, cx: &App) -> usize {
        if self.field_composes(cx) {
            return self.seen.caret;
        }
        self.field.read(cx).cursor()
    }

    /// Where the caret was drawn, in the window; while a frame is being drawn, that frame's once the field is laid
    /// out (a deferred popup's anchor). `None` before the first.
    pub fn caret_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.field.read(cx).prepaint_caret_geometry().map(|g| g.cursor_bounds())
    }

    /// The height that shows every row (`set_height`). Not the library's `content_height_f64`, which is never less
    /// than the field's height and so never says to shrink.
    pub fn content_h(&self, cx: &App) -> f32 {
        #[cfg(test)]
        if let Some(h) = self.pinned_h {
            return h;
        }
        let f = self.field.read(cx);
        let line = f.line_height().map_or((FONT_PX * LINE_HEIGHT).round(), f32::from);
        line * f.display_map().display_row_count().max(1) as f32 + 2. * INSET_Y
    }

    /// Whether the caret is on the first row; a wrapped line has several.
    pub fn on_first_row(&self, cx: &App) -> bool {
        self.caret_row(cx) == 0
    }

    pub fn on_last_row(&self, cx: &App) -> bool {
        self.caret_row(cx) + 1 >= self.field.read(cx).display_map().display_row_count()
    }

    /// The row the caret is drawn on.
    fn caret_row(&self, cx: &App) -> usize {
        let f = self.field.read(cx);
        f.display_map().offset_to_display_row(f.cursor(), self.ends_wrapped_row(cx))
    }

    /// Whether the caret is drawn at the end of a wrapped row, where a click past the row's text leaves it. Its offset
    /// is also the next row's first. The library keeps which of the two rows it is on to itself; the last frame shows
    /// it.
    fn ends_wrapped_row(&self, cx: &App) -> bool {
        let f = self.field.read(cx);
        let (at, rows) = (f.cursor(), f.display_map());
        if rows.offset_to_display_row(at, true) == rows.offset_to_display_row(at, false) {
            return false;
        }
        let next = f.range_to_bounds(&(at..at));
        self.caret_bounds(cx).zip(next).is_some_and(|(drawn, next)| drawn.center().y < next.top())
    }

    /// Scrolls to the caret after the text changed. The library does it by the old text's height, so a long paste or
    /// load would leave the caret below the field. The next layout keeps this within the new text's.
    fn reveal_caret(&self, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| {
            // Before the first layout there is nothing old to go by, and the library gets it right.
            let (Some(line), Some(shown)) = (f.line_height(), f.text_bounds()) else { return };
            let (line, shown) = (f64::from(line), f64::from(shown.size.height));
            let top = line * f.display_map().offset_to_display_row(f.cursor(), false) as f64;
            let y = f.scroll_y_f64().min(shown - line - top).max(-top);
            f.set_scroll_y_f64(y, cx);
        });
    }

    pub fn set_height(&mut self, h: Pixels, cx: &mut Context<Self>) {
        if self.height != h {
            self.height = h;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |f, cx| f.focus(window, cx));
    }

    #[cfg(test)]
    pub(super) fn styler(&self) -> &Styler {
        &self.styler
    }

    /// Pills on or off, as `links::PILLS` would set them.
    #[cfg(test)]
    pub(super) fn set_pills(&mut self, on: bool) {
        self.pills = on;
    }

    /// The field itself, for what is drawn in it and for focus. Its value holds what is being composed: read `text`.
    pub fn field(&self) -> &Entity<TextareaState> {
        &self.field
    }

    /// The start or the end of the row the caret is on. A wrapped row's end offset draws on the next row, and the
    /// library's way to keep the caret on the row's end is private: there the end is before the row's last character,
    /// where rows wrap the space.
    fn row_edge(&self, end: bool, cx: &App) -> usize {
        let f = self.field.read(cx);
        let text = f.text().to_string();
        let char_before = |at: usize| text[..at].char_indices().next_back().map_or(0, |(i, _)| i);
        let caret = if self.ends_wrapped_row(cx) { char_before(f.cursor()) } else { f.cursor() };
        let row = row_span(&text, caret, &|at| f.display_map().offset_to_display_row(at, false));
        let wraps = text[row.end..].chars().next().is_some_and(|c| c != '\n');
        match end {
            false => row.start,
            true if wraps => char_before(row.end),
            true => row.end,
        }
    }

    fn go_to_row_edge(&mut self, end: bool, extend: bool, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            return;
        }
        let at = self.row_edge(end, cx);
        // Drawn at a wrapped row's end, the caret is past `at`: the selection reaches that far already.
        if extend && end && at <= self.caret(cx) {
            return;
        }
        self.field.update(cx, |f, cx| {
            let from = match (extend, f.is_selection_reversed()) {
                (false, _) => at,
                (true, false) => f.selected_range().start,
                (true, true) => f.selected_range().end,
            };
            f.set_selected_range_with_direction(from.min(at)..from.max(at), at < from, cx);
        });
    }

    /// Deletes from the row's start to the caret; at a row's start, and with a selection, the library's Backspace.
    fn delete_to_row_start(&mut self, _: &DeleteToRowStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            return;
        }
        let (start, caret) = (self.row_edge(false, cx), self.caret(cx));
        if start == caret || !self.selection(cx).is_empty() {
            window.dispatch_action(Box::new(Backspace), cx);
        } else {
            self.replace(start..caret, "", window, cx);
        }
    }

    /// Tab and ⇧Tab: a list item moves with what hangs under it. Off a list, or with a selection, the key is the
    /// library's (`theirs`).
    fn shift_item(&mut self, out: bool, theirs: impl Action, window: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            return;
        }
        let (text, caret) = (self.text(cx), self.caret(cx));
        let edit = if self.selection(cx).is_empty() { indent_item(&text, caret, out) } else { None };
        let Some(edit) = edit else {
            window.dispatch_action(Box::new(theirs), cx);
            return;
        };
        // An item that can't go back further: the key was still for it.
        if edit.range.is_empty() && edit.insert.is_empty() {
            return;
        }
        self.replace(edit.range, &edit.insert, window, cx);
        self.select(edit.caret..edit.caret, cx);
    }

    /// While composing, the library's ⌘] and ⌘[ commit the half-composed text and never end the undo step it opened,
    /// and its Redo records that text as a step. Cut and Copy take what the input method has selected of it, and Paste
    /// replaces it, while the input method still has it and puts it in again. A selection made meanwhile is lost at the
    /// next letter. Its ↩ drops the half-composed text and starts a line (the input method has the key first; one it
    /// lets go reaches the field). They do nothing then.
    fn hold_while_composing(&mut self, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            cx.stop_propagation();
        }
    }

    /// While composing, the library's Escape commits the half-composed text and lets the key go on. Here it cancels the
    /// composition, and that is all it does.
    fn escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            cx.stop_propagation();
            self.cancel_composition(window, cx);
            self.note(window, cx);
            cx.emit(EditorEvent::CompositionCanceled);
        }
    }

    /// While composing, the library's Undo takes the composition back but keeps it for Redo. Here it is canceled, which
    /// keeps nothing. A selection it had replaced is an undo step then, which brings it back selected; that step waits
    /// for `finish_undo`, once the input method has dropped the composition too. It may answer with an empty
    /// composition, which deletes a selection: what this leaves is a caret.
    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            cx.stop_propagation();
            self.cancel_composition(window, cx);
            self.look(window, cx);
            self.held_undo = (self.seen.text != self.told).then(|| self.seen.text.clone());
            cx.emit(EditorEvent::CompositionCanceled);
        }
    }

    /// The step an Undo that canceled a composition held back (`undo`), taken back now, once the input method has dropped
    /// the composition too: the selection the composition had replaced comes back. Not if the text changed meanwhile;
    /// then that text is told. Outside the editor's own update: the Undo goes through the field's keys.
    pub fn finish_undo(editor: &Entity<Editor>, window: &mut Window, cx: &mut App) {
        let field = editor.update(cx, |e, cx| {
            let left = e.held_undo.take()?;
            (!e.field_composes(cx) && *e.field.read(cx).text() == left).then(|| e.field.focus_handle(cx))
        });
        if let Some(field) = field {
            field.dispatch_action(&Undo, window, cx);
        }
        editor.update(cx, |e, cx| e.note(window, cx));
    }

    /// What the panel does with pictures: `paste` sees each paste first (`Textarea::on_paste`; never while composing,
    /// when the editor keeps Paste) and takes it when it answers true; `can_attach` says whether the menu's "Attach
    /// Picture…" is on.
    pub fn set_pictures(&mut self, paste: PasteHook, can_attach: Rc<dyn Fn() -> bool>) {
        self.paste = Some(paste);
        self.can_attach = can_attach;
    }

    /// The menu for the field's last right-click.
    pub fn menu(&mut self, cx: &App) -> Vec<menu::Item> {
        let word = self.word_clicked(cx);
        self.offered = word.as_ref().map(|w| (w.range.clone(), w.word.clone()));
        spelling::menu_items(word.as_ref(), &self.speller, (self.can_attach)())
    }

    /// The misspelled word the last right-click was on. The library also takes a click in the space after a line for one
    /// on its last word. None while composing, when no guess can take its place.
    fn word_clicked(&self, cx: &App) -> Option<Misspelling> {
        let f = self.field.read(cx);
        let word = f.context_menu_misspelling(cx).filter(|_| !f.is_composing())?;
        let line = f.line_height()?;
        let at = f.range_to_bounds(&word.range)?;
        // A word that wraps has no one box.
        (at.size.height > line || at.contains(&self.right_click)).then_some(word)
    }

    /// The misspelled word the menu was opened on, for what was picked there: none once other text stands in its place,
    /// which can come in under an open menu. Without a menu, the one at the caret.
    fn word_meant(&self, cx: &App) -> Option<(Range<usize>, SharedString)> {
        let text = self.text(cx);
        if let Some((at, word)) = self.offered.clone() {
            return (text.get(at.clone()) == Some(&*word)).then_some((at, word));
        }
        let caret = self.caret(cx);
        let word = self.speller.check(&text).into_iter().find(|w| w.start <= caret && caret <= w.end)?;
        Some((word.clone(), text[word].to_string().into()))
    }

    /// A guess was picked. The library's own replaces what is being composed, and its undo leaves the word selected.
    fn correct(&mut self, guess: &CorrectSpelling, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.field_composes(cx) {
            return;
        }
        if let Some((range, _)) = self.word_meant(cx) {
            self.replace(range, &guess.replacement, window, cx);
        }
    }

    fn ignore_spelling(&mut self, _: &IgnoreSpelling, _: &mut Window, cx: &mut Context<Self>) {
        if self.field_composes(cx) {
            return;
        }
        if let Some((_, word)) = self.word_meant(cx) {
            self.speller.ignore(&word);
            self.field.update(cx, |f, cx| self.speller.ask_again(f, cx));
        }
    }

    /// Every press in the editor, before the field sees it. One with Alt held would add a cursor, and a drag from it a
    /// block of them: it only places the caret.
    fn pressed(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.press = Some(ev.position);
        if ev.button == MouseButton::Right {
            self.right_click = ev.position;
        }
        if ev.button != MouseButton::Left || !ev.modifiers.alt {
            return;
        }
        cx.stop_propagation();
        self.focus(window, cx);
        let (at, _) = self.field.read(cx).index_for_mouse_position(ev.position);
        self.select(at..at, cx);
    }
}

/// Setting the selection, though to what it is, ends an undo step: the typing before and after stays apart from what
/// is between two of these.
fn end_undo_step(f: &mut TextareaState, cx: &mut Context<TextareaState>) {
    f.set_selected_range_with_direction(f.selected_range(), f.is_selection_reversed(), cx);
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = Size::default();
        let (past_x, past_y) = (field.input_px() - px(INSET_X), field.input_py() - px(INSET_Y));
        // Weak: the field keeps the menu's builder.
        let me = cx.weak_entity();
        div()
            .relative()
            .w_full()
            .h(self.height)
            .overflow_hidden()
            .capture_any_mouse_down(cx.listener(Self::pressed))
            .capture_action(cx.listener(|e, _: &Indent, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &Outdent, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &Redo, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &Cut, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &Copy, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &Paste, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, _: &SelectAll, _, cx| e.hold_while_composing(cx)))
            .capture_action(cx.listener(|e, a: &Enter, _, cx| {
                if !a.secondary {
                    e.hold_while_composing(cx);
                }
            }))
            .capture_action(cx.listener(Self::correct))
            .capture_action(cx.listener(Self::escape))
            .capture_action(cx.listener(Self::undo))
            .on_action(cx.listener(|e, _: &RowStart, _, cx| e.go_to_row_edge(false, false, cx)))
            .on_action(cx.listener(|e, _: &RowEnd, _, cx| e.go_to_row_edge(true, false, cx)))
            .on_action(cx.listener(|e, _: &SelectRowStart, _, cx| e.go_to_row_edge(false, true, cx)))
            .on_action(cx.listener(|e, _: &SelectRowEnd, _, cx| e.go_to_row_edge(true, true, cx)))
            .on_action(cx.listener(Self::delete_to_row_start))
            .on_action(cx.listener(|e, _: &ItemIndent, window, cx| e.shift_item(false, IndentInline, window, cx)))
            .on_action(cx.listener(|e, _: &ItemOutdent, window, cx| e.shift_item(true, OutdentInline, window, cx)))
            .on_action(cx.listener(|e, _: &Bold, window, cx| {
                e.wrap("**", window, cx);
            }))
            .on_action(cx.listener(|e, _: &Italic, window, cx| {
                e.wrap("*", window, cx);
            }))
            .on_action(cx.listener(Self::ignore_spelling))
            .on_action(|_: &NoKey, _, _| {})
            .child(
                div().absolute().left(-past_x).right_0().top(-past_y).bottom(-past_y).child(
                    Textarea::new(&self.field)
                        .appearance(false)
                        .h(relative(1.))
                        // The Slint app's editor has no name, and the smoke driver finds it by that; the library would
                        // name it by its placeholder.
                        .aria_label("")
                        .context_menu(move |menu, _, cx| match me.upgrade() {
                            Some(editor) => menu::build(editor.update(cx, |e, cx| e.menu(cx)), menu),
                            None => menu,
                        })
                        .when_some(self.paste.clone(), |field, paste| field.on_paste(move |item, _, _| paste(item)))
                        .token(|token, _, cx| links::pill(token, cx))
                        .font_family(cx.global::<Fonts>().ui.clone())
                        .text_size(px(FONT_PX))
                        .line_height(relative(LINE_HEIGHT)),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{self, Bold, DeleteToRowStart, Italic, RowEnd, RowStart, SelectRowEnd, SelectRowStart};
    use crate::testrig::{by_role, commit_text, keys as press, mark_text, open, type_text};
    use gpui::{point, Modifiers, TestAppContext, VisualTestContext};
    use gpui_component::input::LearnSpelling;

    use crate::panel::spelling::tests::Fake;

    const MAC: bool = cfg!(target_os = "macos");
    const ADD_CURSOR: &str = if MAC { "cmd-alt-down" } else { "ctrl-alt-down" };
    const REDO: &str = if MAC { "cmd-shift-z" } else { "ctrl-y" };
    const ROW_START: &str = if MAC { "cmd-left" } else { "home" };
    const ROW_END: &str = if MAC { "cmd-right" } else { "end" };
    const SELECT_ROW_START: &str = if MAC { "shift-cmd-left" } else { "shift-home" };
    const SELECT_ROW_END: &str = if MAC { "shift-cmd-right" } else { "shift-end" };

    /// A view `width` wide over one editor. It counts the Undos and Escapes that reach it, and keeps what each event
    /// found.
    struct Fixture {
        editor: Entity<Editor>,
        width: Pixels,
        undos: usize,
        escapes: usize,
        /// The event, and `Editor::text` and `is_composing` as its handler reads them.
        heard: Vec<(EditorEvent, String, bool)>,
        _hear: gpui::Subscription,
    }

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .on_action(cx.listener(|this, _: &Undo, _, _| this.undos += 1))
                .on_action(cx.listener(|this, _: &Escape, _, _| this.escapes += 1))
                .child(div().w(self.width).child(self.editor.clone()))
        }
    }

    /// The editor in the rig, focused, with the undo pause at a second and its keys bound.
    struct Rig<'a> {
        view: Entity<Fixture>,
        editor: Entity<Editor>,
        field: Entity<TextareaState>,
        cx: &'a mut VisualTestContext,
    }

    fn rig(cx: &mut TestAppContext) -> Rig<'_> {
        rig_wide(cx, px(400.))
    }

    fn rig_wide(cx: &mut TestAppContext, width: Pixels) -> Rig<'_> {
        let (view, cx) = open(cx, |window, cx| {
            keys::bind_editor(cx);
            let speller = Speller::new(Box::new(Fake::default()), true);
            let editor = cx.new(|cx| Editor::new(Duration::from_secs(1), "Type a thought".into(), speller, window, cx));
            let _hear = cx.subscribe(&editor, |this: &mut Fixture, editor, ev: &EditorEvent, cx| {
                let e = editor.read(cx);
                this.heard.push((*ev, e.text(cx), e.is_composing()));
            });
            Fixture { editor, width, undos: 0, escapes: 0, heard: Vec::new(), _hear }
        });
        let editor = view.read_with(cx, |v, _| v.editor.clone());
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let mut r = Rig { view, editor, field, cx };
        r.with(|e, window, cx| {
            e.set_height(px(200.), cx);
            e.focus(window, cx);
        });
        r
    }

    impl Rig<'_> {
        fn with<R>(&mut self, f: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) -> R) -> R {
            let r = self.cx.update(|window, cx| self.editor.update(cx, |e, cx| f(e, window, cx)));
            self.cx.run_until_parked();
            r
        }

        fn get<R>(&mut self, f: impl FnOnce(&Editor, &App) -> R) -> R {
            self.editor.read_with(self.cx, f)
        }

        /// A blank editor holding `text` with `selection` selected, nothing to undo and nothing heard yet.
        fn start(&mut self, text: &str, selection: Range<usize>) {
            self.with(|e, window, cx| {
                e.load(text, window, cx);
                e.field().update(cx, |f, cx| f.set_selected_range(selection, cx));
            });
            self.view.update(self.cx, |v, _| {
                v.heard.clear();
                v.undos = 0;
            });
        }

        fn text(&mut self) -> String {
            self.get(|e, cx| e.text(cx))
        }

        fn selection(&mut self) -> Range<usize> {
            self.get(|e, cx| e.selection(cx))
        }

        fn caret(&mut self) -> usize {
            self.get(|e, cx| e.caret(cx))
        }

        /// The field's own value, with what is being composed.
        fn whole(&mut self) -> String {
            self.field.read_with(self.cx, |f, _| f.value().to_string())
        }

        /// The display row `at` is on.
        fn row_of(&mut self, at: usize) -> usize {
            self.field.read_with(self.cx, |f, _| f.display_map().offset_to_display_row(at, false))
        }

        fn events(&mut self) -> Vec<EditorEvent> {
            self.view.read_with(self.cx, |v, _| v.heard.iter().map(|h| h.0).collect())
        }

        fn edits(&mut self) -> usize {
            self.events().iter().filter(|e| **e == EditorEvent::Edited).count()
        }

        /// The Undos the field passed on.
        fn passed_on(&mut self) -> usize {
            self.view.read_with(self.cx, |v, _| v.undos)
        }

        fn undo(&mut self) {
            press(self.cx, "secondary-z");
        }

        /// What the panel's view does once the input method has dropped a composition an Undo canceled.
        fn finish_undo(&mut self) {
            let editor = self.editor.clone();
            self.cx.update(|window, cx| Editor::finish_undo(&editor, window, cx));
            self.cx.run_until_parked();
        }

        fn redo(&mut self) {
            press(self.cx, REDO);
        }

        /// The last event, and the text and `is_composing` its handler read.
        fn last_heard(&mut self) -> Option<(EditorEvent, String, bool)> {
            self.view.read_with(self.cx, |v, _| v.heard.last().cloned())
        }

        fn act(&mut self, action: impl Action) {
            self.cx.dispatch_action(action);
            self.cx.run_until_parked();
        }

        fn typed(&mut self, text: &str) {
            type_text(self.cx, text);
        }

        fn mark(&mut self, text: &str) {
            mark_text(self.cx, &self.field, text);
        }

        fn commit(&mut self, text: &str) {
            commit_text(self.cx, &self.field, text);
        }

        /// A row's height as drawn (GPUI rounds it to the screen's pixels).
        fn line(&mut self) -> f32 {
            f32::from(self.field.read_with(self.cx, |f, _| f.line_height()).expect("the field was drawn"))
        }

        /// An input method ends the composition by leaving its text as it stands.
        fn unmark(&mut self) {
            self.cx.update(|window, cx| self.field.update(cx, |f, cx| f.unmark_text(window, cx)));
            self.cx.run_until_parked();
        }

        /// The middle of the caret, in the window.
        fn caret_at(&mut self) -> Point<Pixels> {
            self.get(|e, cx| e.caret_bounds(cx)).expect("the caret was drawn").center()
        }

        /// The link `[[gc` picks, in place of `range`, as the picker puts it in.
        fn link(&mut self, range: Range<usize>) -> bool {
            self.with(|e, window, cx| e.insert_link(range, GC_LINK, "GC windows", GC_TARGET, window, cx))
        }

        /// The field's pills: where each is, and its label.
        fn pills(&mut self) -> Vec<(Range<usize>, String)> {
            self.field.read_with(self.cx, |f, _| f.tokens().iter().map(|s| (s.range(), s.token().label().to_string())).collect())
        }
    }

    const GC_TARGET: &str = "../../../2026/11/2026-11-05/0942-gc-windows.md";
    const GC_LINK: &str = "[GC windows](../../../2026/11/2026-11-05/0942-gc-windows.md)";

    // --- text an input method is composing

    #[gpui::test]
    fn text_being_composed_is_not_in_the_text(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("にほ");
        assert_eq!(r.whole(), "abにほ");
        assert_eq!(r.text(), "ab");
        assert_eq!(r.get(|e, _| (e.is_composing(), e.composing())), (true, Some(2..8)));
        assert_eq!((r.caret(), r.selection()), (2, 2..2), "offsets are the committed text's");
        r.commit("日本");
        assert_eq!(r.text(), "ab日本");
        assert_eq!(r.get(|e, _| (e.is_composing(), e.composing())), (false, None));
        assert_eq!((r.caret(), r.selection()), (8, 8..8));
    }

    #[gpui::test]
    fn a_composition_in_the_middle_leaves_the_text_around_it(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("é 👩‍👩‍👧 fin", 3..3);
        r.mark("に");
        r.mark("にほ");
        assert_eq!(r.whole(), "é にほ👩‍👩‍👧 fin");
        assert_eq!(r.text(), "é 👩‍👩‍👧 fin");
        assert_eq!(r.get(|e, _| e.composing()), Some(3..9));
        assert_eq!(r.caret(), 3);
    }

    #[gpui::test]
    fn a_composition_raises_no_edit_until_it_commits(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        assert_eq!(r.edits(), 2);
        r.mark("に");
        r.mark("にほ");
        assert_eq!(r.edits(), 2);
        r.commit("日本");
        assert_eq!(r.edits(), 3);
        assert_eq!(r.last_heard(), Some((EditorEvent::Edited, "ab日本".into(), false)), "what was committed");
    }

    /// Some input methods end by leaving the composed text as it stands. That commits it.
    #[gpui::test]
    fn unmarking_commits_what_was_composed(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("にほ");
        r.unmark();
        assert_eq!(r.text(), "abにほ");
        assert_eq!(r.get(|e, _| e.composing()), None);
        assert_eq!(r.edits(), 3);
        assert_eq!(r.last_heard(), Some((EditorEvent::Edited, "abにほ".into(), false)));
    }

    /// The library sends no change for this end nor the next one, and the autosave goes by `Edited`.
    #[gpui::test]
    fn a_composition_canceled_over_a_selection_is_an_edit(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        r.mark("に");
        assert_eq!(r.edits(), 0);
        r.mark("");
        assert_eq!(r.text(), "a  b");
        assert_eq!((r.edits(), r.last_heard()), (1, Some((EditorEvent::Edited, "a  b".into(), false))));
        // With nothing under it, a cancel changes nothing.
        r.mark("に");
        r.mark("");
        assert_eq!((r.text().as_str(), r.edits()), ("a  b", 1));
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("a word b", 2..6), "one step");
        // An empty mark with nothing composed deletes the selection.
        r.mark("");
        assert_eq!((r.text().as_str(), r.last_heard()), ("a  b", Some((EditorEvent::Edited, "a  b".into(), false))));
    }

    /// The library compares with the text from before the canceled composition, and finds it unchanged.
    #[gpui::test]
    fn a_composition_unmarked_back_to_an_older_text_is_an_edit(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("ab", 1..2);
        r.mark("x");
        r.mark("");
        assert_eq!((r.edits(), r.text().as_str()), (1, "a"));
        r.mark("b");
        r.unmark();
        assert_eq!((r.edits(), r.last_heard()), (2, Some((EditorEvent::Edited, "ab".into(), false))));
        // The same after a drop, which tells nobody of the "b" it took.
        r.start("ab", 1..2);
        r.mark("x");
        r.with(|e, window, cx| e.drop_composition(window, cx));
        r.mark("b");
        r.unmark();
        assert_eq!((r.edits(), r.last_heard()), (1, Some((EditorEvent::Edited, "ab".into(), false))));
    }

    #[gpui::test]
    fn dropping_a_composition_over_a_selection_is_silent(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        r.mark("に");
        r.with(|e, window, cx| e.drop_composition(window, cx));
        assert_eq!((r.text().as_str(), r.caret(), r.edits()), ("a  b", 2, 0));
        // `load` too, though the text it replaces was never told.
        r.start("a word b", 2..6);
        r.mark("に");
        r.with(|e, window, cx| e.load("new", window, cx));
        r.mark("に");
        r.mark("");
        assert_eq!((r.text().as_str(), r.edits()), ("new", 0));
    }

    #[gpui::test]
    fn a_composition_over_a_selection_commits_in_its_place_as_one_step(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        r.mark("に");
        r.mark("にほ");
        assert_eq!((r.whole().as_str(), r.text().as_str()), ("a にほ b", "a  b"));
        assert_eq!((r.get(|e, _| e.composing()), r.selection()), (Some(2..8), 2..2));
        r.commit("日本");
        assert_eq!((r.text().as_str(), r.caret(), r.edits()), ("a 日本 b", 8, 1));
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("a word b", 2..6));
        r.redo();
        assert_eq!((r.text().as_str(), r.caret()), ("a 日本 b", 8));
        r.undo();
        r.undo();
        assert_eq!(r.passed_on(), 1);
    }

    #[gpui::test]
    fn a_committed_composition_is_one_undo_step(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("に");
        r.mark("にほ");
        r.commit("日本");
        r.typed("c");
        for text in ["ab日本", "ab", ""] {
            r.undo();
            assert_eq!(r.text(), text);
        }
        for text in ["ab", "ab日本", "ab日本c"] {
            r.redo();
            assert_eq!(r.text(), text);
        }
        assert_eq!(r.last_heard(), Some((EditorEvent::Edited, "ab日本c".into(), false)));
    }

    /// The library names the mark in UTF-16.
    #[gpui::test]
    fn a_composition_after_emoji_is_cut_where_it_stands(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let before = "日本 👩‍👩‍👧 é ";
        r.start(&format!("{before}fin"), before.len()..before.len());
        r.mark("に");
        r.mark("にほ");
        assert_eq!(r.text(), format!("{before}fin"));
        assert_eq!(r.get(|e, _| e.composing()), Some(before.len()..before.len() + 6));
        assert_eq!(r.caret(), before.len());
        r.commit("👧");
        assert_eq!((r.text(), r.caret()), (format!("{before}👧fin"), before.len() + 4));
    }

    // --- the library's keys while composing

    /// The library's own ⌘] and ⌘[ commit what is composed, and never end the undo step it opened; its Redo records it.
    #[gpui::test]
    fn the_librarys_indent_and_redo_do_nothing_while_composing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        for key in ["secondary-]", "secondary-[", REDO] {
            r.start("  - ab", 6..6);
            r.typed("x");
            r.mark("にほ");
            press(r.cx, key);
            assert_eq!((r.whole().as_str(), r.get(|e, _| e.composing())), ("  - abxにほ", Some(7..13)), "{key}");
            assert_eq!((r.text().as_str(), r.edits()), ("  - abx", 1), "{key}");
            r.commit("日本");
            r.typed("y");
            assert!(r.with(|e, window, cx| e.wrap("*", window, cx)));
            assert_eq!(r.text(), "  - abx日本y**", "{key}");
            for text in ["  - abx日本y", "  - abx日本", "  - abx", "  - ab"] {
                r.undo();
                assert_eq!(r.text(), text, "{key}: undo goes step by step");
            }
        }
        // Not composing, they are the library's.
        r.start("- ab", 4..4);
        press(r.cx, "secondary-]");
        assert_eq!(r.text(), "  - ab");
        press(r.cx, "secondary-[");
        assert_eq!(r.text(), "- ab");
    }

    /// Nothing the menu does reaches what is being composed: the input method still has it, and puts it in again.
    #[gpui::test]
    fn the_menus_rows_do_nothing_while_composing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.cx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted".into()));
        // Composed over "teh" itself, and beside it on its line and on another.
        for (text, at, word) in [("a teh b", 2..5, 2), ("teh ", 4..4, 1), ("teh\nb ", 6..6, 1)] {
            r.start(text, at.clone());
            r.mark("teh");
            let marked = r.get(|e, _| e.composing());
            r.act(CorrectSpelling { replacement: "the".into() });
            // As the menu does, with the word clicked.
            let there = r.field.read_with(r.cx, |f, _| f.range_to_bounds(&(word..word))).expect("drawn").center();
            crate::panel::spelling::tests::right_click(r.cx, there);
            if r.get(|e, _| e.is_composing()) {
                assert_eq!(menu::labels(&r.with(|e, _, cx| e.menu(cx)))[0].as_deref(), Some("Cut"), "no guess to pick");
            }
            // An input method selects the part it is converting.
            r.cx.update(|window, cx| {
                r.field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "teh", Some(0..3), window, cx))
            });
            r.cx.run_until_parked();
            let now = |r: &mut Rig| r.field.read_with(r.cx, |f, _| (f.value().to_string(), f.selected_range()));
            let was = now(&mut r);
            r.act(CorrectSpelling { replacement: "the".into() });
            r.act(IgnoreSpelling);
            r.act(LearnSpelling);
            r.act(SelectAll);
            r.act(Copy);
            r.act(Cut);
            r.act(Paste);
            assert_eq!((now(&mut r), r.get(|e, _| e.composing())), (was, marked), "{text:?}");
            assert_eq!(r.edits(), 0);
            r.commit("日本");
            r.typed("c");
            let expected = if text == "a teh b" { "a 日本c b".to_string() } else { format!("{text}日本c") };
            assert_eq!(r.text(), expected);
            r.undo();
            r.undo();
            assert_eq!(r.text(), text, "undo goes step by step");
        }
        let clip = r.cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(clip.as_deref(), Some("pasted"), "nothing composed was copied");
        // Not composing, they are the library's.
        r.start("one", 0..3);
        r.act(Paste);
        assert_eq!(r.text(), "pasted");
    }

    /// The library's own Escape commits what is composed and goes on to the panel, which would hide with it.
    #[gpui::test]
    fn escape_while_composing_cancels_the_composition_alone(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let escapes = |r: &mut Rig| r.view.read_with(r.cx, |v, _| v.escapes);
        r.start("ab", 2..2);
        r.mark("にほ");
        press(r.cx, "escape");
        assert_eq!((r.whole().as_str(), r.get(|e, _| e.is_composing()), r.edits()), ("ab", false, 0));
        assert_eq!(escapes(&mut r), 0);
        press(r.cx, "escape");
        assert_eq!(escapes(&mut r), 1, "the next one is the panel's");
        r.undo();
        assert_eq!((r.text().as_str(), r.passed_on()), ("ab", 1), "nothing of it in the undo steps");
        // Over a selection it is a cancel like the input method's: told.
        r.start("a word b", 2..6);
        r.mark("に");
        press(r.cx, "escape");
        assert_eq!((r.text().as_str(), r.edits()), ("a  b", 1));
    }

    /// Esc and Undo say when they cancel a composition (the input method still holds it), and only then.
    #[gpui::test]
    fn esc_and_undo_tell_when_they_cancel_a_composition(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let canceled = |r: &mut Rig| r.events().iter().filter(|e| **e == EditorEvent::CompositionCanceled).count();
        r.start("ab", 2..2);
        r.mark("にほ");
        press(r.cx, "escape");
        r.mark("に");
        r.undo();
        assert_eq!(canceled(&mut r), 2);
        press(r.cx, "escape");
        r.undo();
        assert_eq!(canceled(&mut r), 2, "nothing composed");
    }

    /// The library's own Undo leaves what was composed for a Redo to bring back as if typed.
    #[gpui::test]
    fn undo_while_composing_takes_back_the_composition_alone(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("にほ");
        r.undo();
        assert_eq!((r.whole().as_str(), r.get(|e, _| e.is_composing())), ("ab", false), "what was typed stays");
        r.redo();
        assert_eq!(r.text(), "ab");
        r.undo();
        assert_eq!(r.text(), "");
        // What was under it comes back, once the input method has dropped the composition too: until then a caret,
        // which an empty composition it may answer with leaves as it is.
        r.start("a word b", 2..6);
        r.mark("に");
        r.undo();
        assert_eq!((r.whole().as_str(), r.selection(), r.passed_on()), ("a  b", 2..2, 0));
        r.with(|e, window, cx| e.field().update(cx, |f, cx| f.replace_text_in_range(None, "", window, cx)));
        assert_eq!(r.whole(), "a  b");
        r.finish_undo();
        assert_eq!((r.whole().as_str(), r.selection()), ("a word b", 2..6));
        assert_eq!(r.edits(), 0, "the text is the one last told");
        r.redo();
        assert_eq!(r.text(), "a  b", "without what was composed");
        assert_eq!(r.last_heard(), Some((EditorEvent::Edited, "a  b".into(), false)));
    }

    /// The step an Undo held back while it canceled a composition isn't taken back once other text came in meanwhile:
    /// that text is told.
    #[gpui::test]
    fn a_held_undo_is_dropped_when_the_text_changed_meanwhile(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        r.mark("に");
        r.undo();
        r.typed("x");
        assert_eq!(r.edits(), 0, "the text is in passing");
        r.finish_undo();
        assert_eq!((r.text().as_str(), r.passed_on()), ("a x b", 0));
        assert_eq!(r.last_heard(), Some((EditorEvent::Edited, "a x b".into(), false)));
        r.finish_undo();
        assert_eq!((r.text().as_str(), r.edits()), ("a x b", 1), "once");
    }

    /// The editor hears of a mark only once the update that made it ends: until then its remembered range is the old
    /// one.
    #[gpui::test]
    fn the_text_is_right_in_the_update_that_marks_or_commits(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        let (editor, field) = (r.editor.clone(), r.field.clone());
        let seen = r.cx.update(|window, cx| {
            let mut seen = Vec::new();
            let mut look = |cx: &App| {
                let e = editor.read(cx);
                seen.push((e.text(cx), e.caret(cx), e.selection(cx)));
            };
            for text in ["に", "にほん"] {
                field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, text, None, window, cx));
                look(cx);
            }
            field.update(cx, |f, cx| f.replace_text_in_range(None, "日本", window, cx));
            look(cx);
            seen
        });
        let ab = ("ab".to_string(), 2, 2..2);
        assert_eq!(seen, [ab.clone(), ab, ("ab日本".to_string(), 8, 8..8)]);
        // And when the field was composing already.
        r.mark("に");
        let grown = r.cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "にほ", None, window, cx));
            let grown = editor.read(cx).text(cx);
            let wrapped = editor.update(cx, |e, cx| e.wrap("**", window, cx));
            (grown, wrapped, field.read(cx).value().to_string())
        });
        assert_eq!(grown, ("ab日本".to_string(), false, "ab日本にほ".to_string()));
        // And after an edit of the editor's own.
        r.commit("");
        let edited = r.cx.update(|window, cx| {
            editor.update(cx, |e, cx| e.replace(0..1, "xyz", window, cx));
            field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "に", None, window, cx));
            editor.read(cx).text(cx)
        });
        assert_eq!(edited, "xyzb日本");
    }

    #[gpui::test]
    fn dropping_a_composition_leaves_the_committed_text(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("にほ");
        r.with(|e, window, cx| {
            e.drop_composition(window, cx);
            assert_eq!((e.is_composing(), e.composing(), e.text(cx)), (false, None, "ab".into()), "at once");
        });
        assert_eq!(r.text(), "ab");
        assert_eq!(r.whole(), "ab");
        assert_eq!(r.caret(), 2);
        assert_eq!(r.edits(), 2, "the two letters'");
    }

    /// The field's call that cancels a composition deletes the selection when there is none.
    #[gpui::test]
    fn dropping_no_composition_does_nothing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        r.with(|e, window, cx| e.drop_composition(window, cx));
        assert_eq!((r.text().as_str(), r.selection()), ("a word b", 2..6));
        assert_eq!(r.events(), []);
    }

    #[gpui::test]
    fn replace_and_wrap_do_nothing_while_composing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        r.mark("にほ");
        assert!(!r.with(|e, window, cx| e.replace(0..2, "x", window, cx)));
        assert!(!r.with(|e, window, cx| e.wrap("**", window, cx)));
        assert_eq!((r.whole().as_str(), r.get(|e, _| e.composing())), ("abにほ", Some(2..8)));
    }

    #[gpui::test]
    fn the_editors_keys_do_nothing_while_composing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("- ab", 4..4);
        r.mark("にほ");
        for key in ["tab", "shift-tab"] {
            press(r.cx, key);
        }
        r.act(Bold);
        r.act(DeleteToRowStart);
        r.act(RowStart);
        r.act(SelectRowEnd);
        assert_eq!((r.whole().as_str(), r.get(|e, _| e.composing())), ("- abにほ", Some(4..10)));
        r.commit("日本");
        assert_eq!((r.text().as_str(), r.caret()), ("- ab日本", 10));
    }

    #[gpui::test]
    fn clear_and_load_end_a_composition_without_an_edit(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.mark("にほ");
        r.with(|e, window, cx| {
            e.clear(window, cx);
            assert_eq!((e.is_composing(), e.text(cx)), (false, String::new()));
        });
        assert_eq!((r.whole().as_str(), r.get(|e, _| e.composing())), ("", None));
        r.mark("にほ");
        r.with(|e, window, cx| e.load("one", window, cx));
        assert_eq!((r.whole().as_str(), r.caret(), r.edits()), ("one", 3, 0));
    }

    // --- undo

    /// The library times its undo steps with the machine's clock, which a test can't move: this one waits.
    #[gpui::test]
    fn a_pause_of_a_second_starts_a_new_undo_step(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("one");
        std::thread::sleep(Duration::from_millis(1100));
        r.typed(" two");
        assert_eq!(r.text(), "one two");
        r.undo();
        assert_eq!(r.text(), "one");
        r.undo();
        assert_eq!(r.text(), "");
        assert_eq!(r.passed_on(), 0);
        r.with(|e, window, cx| e.clear(window, cx));
        r.typed("one");
        r.typed(" two");
        r.undo();
        assert_eq!(r.text(), "");
    }

    #[gpui::test]
    fn replace_is_one_undo_step_and_leaves_the_caret_after_it(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("say #wo");
        let typed = r.events().len();
        assert!(r.with(|e, window, cx| e.replace(4..7, "#work", window, cx)));
        assert_eq!((r.text().as_str(), r.caret()), ("say #work", 9));
        assert_eq!(r.events()[typed..], [EditorEvent::Edited], "one edit, and no move besides");
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("say #wo", 7..7), "the caret back, nothing selected");
        r.redo();
        assert_eq!((r.text().as_str(), r.caret()), ("say #work", 9));
        r.typed("!");
        r.undo();
        assert_eq!(r.text(), "say #work", "typing after it is a step of its own");
    }

    /// The library joins a letter to the typing around it, put in or put in another's place.
    #[gpui::test]
    fn a_replacement_of_one_letter_is_a_step_apart_from_the_typing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("ab");
        assert!(r.with(|e, window, cx| e.replace(2..2, "c", window, cx)));
        r.typed("d");
        assert!(r.with(|e, window, cx| e.replace(3..4, "e", window, cx)));
        assert_eq!(r.text(), "abce");
        for text in ["abcd", "abc", "ab", ""] {
            r.undo();
            assert_eq!(r.text(), text);
        }
    }

    #[gpui::test]
    fn undo_after_a_replacement_elsewhere_leaves_the_caret_where_it_was(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("one two", 7..7);
        assert!(r.with(|e, window, cx| e.replace(0..3, "three", window, cx)));
        assert_eq!((r.text().as_str(), r.selection()), ("three two", 5..5));
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("one two", 7..7));
    }

    #[gpui::test]
    fn an_edit_of_nothing_is_no_edit(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("ab", 2..2);
        assert!(r.with(|e, window, cx| e.replace(1..1, "", window, cx)));
        assert_eq!((r.text().as_str(), r.caret()), ("ab", 1));
        assert_eq!(r.events(), [EditorEvent::Moved]);
        r.undo();
        assert_eq!(r.passed_on(), 1);
    }

    #[gpui::test]
    fn undo_with_nothing_to_undo_passes_on(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("gone");
        r.with(|e, window, cx| e.clear(window, cx));
        r.undo();
        assert_eq!((r.passed_on(), r.text().as_str()), (1, ""));
        r.typed("x");
        r.act(SelectAll);
        press(r.cx, "backspace");
        assert_eq!(r.text(), "");
        r.undo();
        assert_eq!((r.passed_on(), r.text().as_str()), (1, "x"));
    }

    #[gpui::test]
    fn load_puts_the_caret_at_the_end_with_nothing_to_undo(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.with(|e, window, cx| e.load("one\ntwo", window, cx));
        assert_eq!((r.text().as_str(), r.caret()), ("one\ntwo", 7));
        assert_eq!(r.edits(), 0);
        r.undo();
        assert_eq!((r.passed_on(), r.text().as_str()), (1, "one\ntwo"));
    }

    // --- bold and italic

    #[gpui::test]
    fn bold_wraps_the_selection_and_keeps_it_and_with_none_leaves_an_empty_pair(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a word b", 2..6);
        press(r.cx, "secondary-b");
        assert_eq!((r.text().as_str(), r.selection()), ("a **word** b", 4..8));
        assert_eq!(r.events(), [EditorEvent::Edited], "one edit, and no move besides");
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("a word b", 2..6));
        r.undo();
        assert_eq!(r.passed_on(), 1, "it was one step");
        r.start("", 0..0);
        press(r.cx, "secondary-b");
        assert_eq!((r.text().as_str(), r.selection()), ("****", 2..2));
        // The field takes a tab as it is.
        r.start("a\tb", 0..3);
        press(r.cx, "secondary-i");
        assert_eq!((r.text().as_str(), r.selection()), ("*a\tb*", 1..4));
    }

    /// The Slint app's `cmd_z_after_cmd_b_restores_the_original_text`.
    #[gpui::test]
    fn undo_after_bold_restores_the_text_and_redo_brings_it_back(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.typed("say hi now");
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(4..6, cx)));
        press(r.cx, "secondary-b");
        assert_eq!((r.text().as_str(), r.selection()), ("say **hi** now", 6..8));
        r.undo();
        assert_eq!(r.text(), "say hi now");
        r.redo();
        assert_eq!(r.text(), "say **hi** now");
        r.typed("!");
        assert_eq!(r.text(), "say **hi**! now");
    }

    /// The Slint app's `bold_button_without_a_selection_inserts_an_empty_pair_and_undoes`: the button's `wrap`.
    #[gpui::test]
    fn wrap_with_no_selection_leaves_the_caret_between_the_marks_and_undoes(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("ab", 1..1);
        assert!(r.with(|e, window, cx| e.wrap("*", window, cx)));
        assert_eq!((r.text().as_str(), r.selection()), ("a**b", 2..2));
        r.undo();
        assert_eq!((r.text().as_str(), r.caret()), ("ab", 1));
    }

    #[gpui::test]
    fn wrap_and_replace_land_on_the_same_characters_after_emoji(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let text = "👩‍👩‍👧 word";
        let word = text.find("word").unwrap();
        r.start(text, word..word + 4);
        r.act(Italic);
        assert_eq!(r.text(), "👩‍👩‍👧 *word*");
        assert!(r.with(|e, window, cx| e.replace(word + 1..word + 5, "x", window, cx)));
        assert_eq!(r.text(), "👩‍👩‍👧 *x*");
    }

    // --- keys

    #[gpui::test]
    fn tab_indents_a_list_item_whole_and_is_the_fields_elsewhere(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("- a\n  - b", 3..3);
        press(r.cx, "tab");
        assert_eq!((r.text().as_str(), r.caret()), ("  - a\n    - b", 5));
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("- a\n  - b", 3..3), "one step, nothing selected");
        r.redo();
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(5..5, cx)));
        press(r.cx, "shift-tab");
        assert_eq!((r.text().as_str(), r.caret()), ("- a\n  - b", 3));
        r.start("word", 4..4);
        press(r.cx, "tab");
        assert_eq!(r.text(), "word  ");
        r.start("  word", 6..6);
        press(r.cx, "shift-tab");
        assert_eq!(r.text(), "word", "the library's too");
        // Lines selected are the library's, items or not.
        r.start("- a\n- b\n- c", 0..7);
        press(r.cx, "tab");
        assert_eq!(r.text(), "  - a\n  - b\n- c");
    }

    #[gpui::test]
    fn an_item_that_cant_go_back_keeps_the_key_and_makes_no_step(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("- a", 2..2);
        press(r.cx, "shift-tab");
        assert_eq!((r.text().as_str(), r.caret()), ("- a", 2));
        assert_eq!(r.events(), []);
        r.undo();
        assert_eq!(r.passed_on(), 1);
    }

    #[gpui::test]
    fn there_is_only_one_cursor(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("a\nb", 0..0);
        press(r.cx, ADD_CURSOR);
        r.typed("x");
        assert_eq!(r.text(), "xa\nb");
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(4..4, cx)));
        let line_2 = r.caret_at();
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(0..0, cx)));
        r.cx.simulate_click(line_2 + point(px(40.), px(0.)), Modifiers::alt());
        assert_eq!(r.field.read_with(r.cx, |f, _| f.selections()), [(4..4, false)]);
        r.typed("y");
        assert_eq!(r.text(), "xa\nby");
    }

    #[gpui::test]
    fn row_keys_without_a_wrap_are_the_lines(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("one\ntwo\nsix", 5..5);
        r.act(RowStart);
        assert_eq!(r.selection(), 4..4);
        r.act(RowEnd);
        assert_eq!(r.selection(), 7..7);
        r.act(SelectRowStart);
        assert_eq!((r.selection(), r.caret()), (4..7, 4));
        r.act(DeleteToRowStart);
        assert_eq!((r.text().as_str(), r.caret()), ("one\n\nsix", 4), "a selection goes alone");
        r.act(DeleteToRowStart);
        assert_eq!((r.text().as_str(), r.caret()), ("one\nsix", 3), "at a row's start it is Backspace");
        r.act(DeleteToRowStart);
        assert_eq!((r.text().as_str(), r.caret()), ("\nsix", 0));
        r.undo();
        assert_eq!((r.text().as_str(), r.selection()), ("one\nsix", 3..3), "one step, nothing selected");
        // Selecting past the other end turns the selection around.
        r.start("abcdef", 2..4);
        r.act(SelectRowStart);
        assert_eq!((r.selection(), r.caret()), (0..2, 0));
        r.act(SelectRowEnd);
        assert_eq!((r.selection(), r.caret()), (2..6, 6));
    }

    /// A click past a wrapped row's text leaves the caret drawn at that row's end, at the next row's first offset.
    #[gpui::test]
    fn after_a_click_past_a_wrapped_rows_end_the_row_is_the_one_clicked(cx: &mut TestAppContext) {
        let text = "The quick brown fox jumps over the lazy dog and runs home again";
        let mut r = rig_wide(cx, px(200.));
        r.start(text, 0..0);
        let first = r.caret_at();
        let second = (0..text.len()).find(|&i| r.row_of(i) == 1).expect("it wraps");
        let past_the_end = point(px(188.), first.y);
        r.cx.simulate_click(past_the_end, Modifiers::none());
        assert_eq!((r.caret(), r.caret_at().y), (second, first.y), "drawn on the row clicked");
        assert!(r.get(|e, cx| e.on_first_row(cx)));
        press(r.cx, ROW_END);
        assert_eq!(r.caret(), second - 1);
        r.cx.simulate_click(past_the_end, Modifiers::none());
        press(r.cx, ROW_START);
        assert_eq!(r.caret(), 0);
        r.cx.simulate_click(past_the_end, Modifiers::none());
        r.act(DeleteToRowStart);
        assert_eq!(r.text(), text[second..]);
        // There, the row's end is reached: nothing to select, however often.
        r.start(text, 0..0);
        r.cx.simulate_click(past_the_end, Modifiers::none());
        for _ in 0..2 {
            press(r.cx, SELECT_ROW_END);
            assert_eq!((r.selection(), r.caret_at().y), (second..second, first.y));
        }
        r.start(text, 4..4);
        r.cx.simulate_click(past_the_end, Modifiers::shift());
        press(r.cx, SELECT_ROW_END);
        assert_eq!((r.selection(), r.caret()), (4..second, second));
        // The same offset, reached by a key, is the next row's.
        r.start(text, second..second);
        assert!(!r.get(|e, cx| e.on_first_row(cx)));
        press(r.cx, ROW_START);
        assert_eq!(r.caret(), second);
    }

    /// The real text system wraps as the app's does (the rule itself is `textkeys::row_span`'s, tested on all three).
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn row_keys_stop_at_the_visual_row(cx: &mut TestAppContext) {
        let text = "The quick brown fox jumps over the lazy dog and runs home again";
        let ts = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
        *cx = TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, ts);
        let mut r = rig_wide(cx, px(200.));
        r.start(text, 0..0);
        let rows = r.field.read_with(r.cx, |f, _| f.display_map().display_row_count());
        assert_eq!(rows, 3, "the paragraph wraps to three rows");
        assert!(r.get(|e, cx| e.on_first_row(cx) && !e.on_last_row(cx)));
        let second = (0..text.len()).find(|&i| r.row_of(i) == 1).unwrap();
        let third = (0..text.len()).find(|&i| r.row_of(i) == 2).unwrap();
        let middle = (second + third) / 2;
        r.start(text, middle..middle);

        press(r.cx, ROW_START);
        assert_eq!(r.caret(), second);
        assert!(r.caret() > 0 && !r.get(|e, cx| e.on_first_row(cx)));
        assert!(!r.get(|e, cx| e.on_last_row(cx)));
        press(r.cx, ROW_END);
        let end = r.caret();
        assert_eq!(end, third - 1, "before the space the row ends with");
        assert_eq!(&text[end..third], " ");
        press(r.cx, ROW_END);
        assert_eq!((r.caret(), r.row_of(end)), (end, 1), "again: it stays, on the same row");

        r.start(text, middle..middle);
        press(r.cx, SELECT_ROW_END);
        press(r.cx, SELECT_ROW_END);
        assert_eq!((r.selection(), r.row_of(end)), (middle..end, 1));
        press(r.cx, SELECT_ROW_START);
        assert_eq!((r.selection(), r.caret()), (second..middle, second));

        // The last row's end is the line's.
        r.start(text, third + 2..third + 2);
        assert!(r.get(|e, cx| e.on_last_row(cx) && !e.on_first_row(cx)));
        press(r.cx, ROW_END);
        press(r.cx, ROW_END);
        assert_eq!(r.caret(), text.len());

        r.start(text, middle..middle);
        press(r.cx, "cmd-backspace");
        assert_eq!(r.text(), format!("{}{}", &text[..second], &text[middle..]), "the row's part alone");
        assert!(!r.get(|e, cx| e.on_last_row(cx)));
        r.undo();
        assert_eq!(r.text(), text);
    }

    // --- link pills (`links`)

    #[gpui::test]
    fn a_picked_link_shows_its_label_and_the_text_is_the_same_markdown(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        assert!(r.link(4..8));
        let text = format!("see {GC_LINK}");
        assert_eq!(r.text(), text);
        assert_eq!(r.pills(), [(4..text.len(), "GC windows".to_string())]);
    }

    #[gpui::test]
    fn backspace_after_a_pill_removes_the_whole_link_and_undo_brings_it_back_as_a_pill(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        r.link(4..8);
        let text = format!("see {GC_LINK}");
        assert_eq!(r.caret(), text.len());
        press(r.cx, "backspace");
        assert_eq!((r.text().as_str(), r.pills()), ("see ", vec![]));
        r.undo();
        assert_eq!((r.text(), r.pills()), (text, vec![(4..4 + GC_LINK.len(), "GC windows".to_string())]));
        r.undo();
        assert_eq!((r.text().as_str(), r.pills(), r.caret()), ("see [[gc", vec![], 8), "the pick was one step");
    }

    #[gpui::test]
    fn a_selection_across_a_pill_copies_the_markdown(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        r.link(4..8);
        r.typed(" now");
        let text = r.text();
        assert_eq!(r.pills().len(), 1, "a pill to copy across");
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(2..text.len() - 2, cx)));
        press(r.cx, "secondary-c");
        let clip = r.cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(clip.as_deref(), Some(&text[2..text.len() - 2]));
        assert_eq!(clip.as_deref(), Some(format!("e {GC_LINK} n").as_str()));
    }

    #[gpui::test]
    fn a_pill_is_never_made_while_composing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        r.mark("に");
        assert!(!r.link(4..8));
        assert_eq!(r.pills(), []);
        assert_eq!((r.text().as_str(), r.whole().as_str()), ("see [[gc", "see [[gcに"));
    }

    /// What an input method composes beside a pill, after it or before it, never joins it or cuts it: the pill moves
    /// with it, and the text is the Markdown and what was committed.
    #[gpui::test]
    fn composing_beside_a_pill_leaves_it_whole(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        r.link(4..8);
        let (link, pill) = (format!("see {GC_LINK}"), |at: usize| vec![(at..at + GC_LINK.len(), "GC windows".to_string())]);
        // After it.
        r.mark("に");
        r.mark("にほ");
        assert_eq!((r.text(), r.whole(), r.pills()), (link.clone(), format!("{link}にほ"), pill(4)));
        press(r.cx, "escape");
        assert_eq!((r.text(), r.whole(), r.pills()), (link.clone(), link.clone(), pill(4)), "canceled");
        r.mark("に");
        r.commit("日本");
        assert_eq!((r.text(), r.pills()), (format!("{link}日本"), pill(4)));
        // Before it.
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(4..4, cx)));
        r.mark("にほ");
        assert_eq!((r.text(), r.whole()), (format!("{link}日本"), format!("see にほ{GC_LINK}日本")));
        assert_eq!(r.pills(), pill(10), "it moved with what is composed");
        press(r.cx, "escape");
        assert_eq!((r.text(), r.pills()), (format!("{link}日本"), pill(4)), "canceled");
        r.mark("か");
        r.commit("仮");
        assert_eq!((r.text(), r.pills()), (format!("see 仮{GC_LINK}日本"), pill(7)));
    }

    /// Bold over a pill writes its Markdown in the marks: the pill is text again, and ⌘Z brings it back.
    #[gpui::test]
    fn bold_across_a_pill_turns_it_back_into_text(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("see [[gc", 8..8);
        r.link(4..8);
        r.typed(" now");
        let text = r.text();
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(2..text.len() - 2, cx)));
        press(r.cx, "secondary-b");
        let inner = &text[2..text.len() - 2];
        assert_eq!((r.text(), r.selection()), (format!("se**{inner}**ow"), 4..4 + inner.len()));
        assert_eq!(r.pills(), []);
        r.undo();
        assert_eq!((r.text(), r.pills()), (text, vec![(4..4 + GC_LINK.len(), "GC windows".to_string())]));
        // A selection that reaches into it takes it whole.
        r.start("see [[gc", 8..8);
        r.link(4..8);
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(0..6, cx)));
        r.act(Italic);
        assert_eq!((r.text(), r.pills()), (format!("*see {GC_LINK}*"), vec![]));
    }

    /// The real text system wraps the paragraph; the pill is one unit in it. A space that ends a wrapped row ends where
    /// the next row starts, so only its start is on its row.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn a_pill_in_a_wrapping_paragraph_keeps_the_rows_whole(cx: &mut TestAppContext) {
        let (before, after) = ("The quick brown fox jumps over ", " and the lazy dog runs home again");
        let ts = std::sync::Arc::new(gpui_platform_apple::AppleTextSystem::new());
        *cx = TestAppContext::build_with_text_system(gpui::TestDispatcher::new(0), None, ts);
        let mut r = rig_wide(cx, px(200.));
        let at = before.len();
        r.start(&format!("{before}[[gc{after}"), at + 4..at + 4);
        r.link(at..at + 4);
        crate::testrig::next_frame(r.cx);
        let (text, line, pill) = (r.text(), px(r.line()), at..at + GC_LINK.len());
        assert_eq!(r.pills(), [(pill.clone(), "GC windows".to_string())]);
        let rows = r.field.read_with(r.cx, |f, _| f.display_map().display_row_count());
        assert!(rows >= 3, "the paragraph wraps: {rows} rows");
        let shown = r.field.read_with(r.cx, |f, _| f.text_bounds()).expect("drawn");
        let inside = |b: Bounds<Pixels>| {
            b.left() >= shown.left() && b.right() <= shown.right() && b.top() >= shown.top() && b.bottom() <= shown.bottom()
        };
        let bounds = |r: &mut Rig, range: Range<usize>| r.field.read_with(r.cx, |f, _| f.range_to_bounds(&range)).expect("laid out");
        for (i, c) in text.char_indices().filter(|(i, _)| !pill.contains(i)) {
            let b = bounds(&mut r, i..i + c.len_utf8());
            let ends_a_row = c == ' ' && b.size.height > line && inside(Bounds::new(b.origin, gpui::size(px(0.), line)));
            assert!(inside(b) || ends_a_row, "{c:?} at {i}: {b:?}, outside {shown:?}");
        }
        assert_eq!(at, 31, "the pill's selector below");
        let drawn = r.cx.debug_bounds("pill#31").expect("the pill was drawn");
        assert!(inside(drawn), "the pill: {drawn:?}, outside {shown:?}");
        assert!(drawn.size.height <= line, "one row tall: {drawn:?}");
        assert_eq!(drawn.top(), bounds(&mut r, pill.start..pill.start).top(), "on the row its text starts on");
        assert_eq!(bounds(&mut r, pill), drawn, "and its text takes no more than it");
    }

    // --- what the panel asks of it

    #[gpui::test]
    fn events_tell_an_edit_from_a_move(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        // GPUI tells of the focus once the window is active.
        r.cx.update(|window, _| window.activate_window());
        r.cx.run_until_parked();
        assert_eq!(r.events(), [EditorEvent::Focused]);
        r.typed("ab");
        press(r.cx, "left");
        r.act(Backspace);
        assert_eq!(r.events()[1..], [EditorEvent::Edited, EditorEvent::Edited, EditorEvent::Moved, EditorEvent::Edited]);
        r.cx.update(|window, cx| window.blur(cx));
        r.cx.run_until_parked();
        assert_eq!(r.events().last(), Some(&EditorEvent::Blurred));
    }

    /// The smoke driver looks for the role with an empty label; the library would name the field by its placeholder.
    #[gpui::test]
    fn the_field_has_a_role_and_no_name(cx: &mut TestAppContext) {
        let r = rig(cx);
        let fields = by_role(r.cx, "MultilineTextInput");
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].label, "");
    }

    #[gpui::test]
    fn content_height_follows_the_rows_both_ways(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let blank = r.get(|e, cx| e.content_h(cx));
        let line = r.line();
        r.start("1\n2\n3", 0..0);
        let three = r.get(|e, cx| e.content_h(cx));
        assert_eq!(three, blank + 2. * line);
        // At that height every row shows, and a taller field doesn't hold it up.
        r.with(|e, _, cx| e.set_height(px(three), cx));
        let shown = r.field.read_with(r.cx, |f, _| f.text_bounds().unwrap().size.height);
        assert_eq!(f32::from(shown), 3. * line);
        r.with(|e, _, cx| e.set_height(px(300.), cx));
        r.with(|e, window, cx| e.clear(window, cx));
        assert_eq!(r.get(|e, cx| e.content_h(cx)), blank);
    }

    #[gpui::test]
    fn the_caret_is_told_in_window_coordinates(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.start("ab\ncd", 0..0);
        let first = r.caret_at();
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(4..4, cx)));
        let second = r.caret_at();
        assert!(second.x > first.x);
        assert_eq!(f32::from(second.y - first.y), r.line());
    }

    /// The library scrolls to the caret of a new text by the old one's height, which would leave it out of sight.
    #[gpui::test]
    fn a_text_longer_than_the_field_shows_its_caret(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let long = "line\n".repeat(40);
        r.cx.write_to_clipboard(gpui::ClipboardItem::new_string(long.clone()));
        r.act(Paste);
        let at = r.caret_at();
        assert!(at.y > px(0.) && at.y < px(200.), "pasted: {at:?}");
        r.start("", 0..0);
        r.with(|e, window, cx| e.load(&long, window, cx));
        let at = r.caret_at();
        assert!(at.y > px(0.) && at.y < px(200.), "loaded: {at:?}");
        assert!(r.with(|e, window, cx| e.replace(200..200, &long, window, cx)));
        let at = r.caret_at();
        assert!(at.y > px(0.) && at.y < px(200.), "replaced: {at:?}");
        r.with(|e, _, cx| e.field().update(cx, |f, cx| f.set_selected_range(0..0, cx)));
        r.typed("x");
        let at = r.caret_at();
        assert!(at.y > px(0.) && at.y < px(200.), "typed at the top: {at:?}");
    }
}

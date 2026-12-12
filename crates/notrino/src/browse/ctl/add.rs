//! Writing a note from a page, pinning notes to it, and a note's actions, on `BrowseCtl`. "Write a note here" (the add
//! row, or the first run's button) opens the note column in that row's place on a note not created yet
//! (`EditSession::new_note`), prefilled so the note shows up on the page it is written from (`edit::add_prefill`);
//! "Write about this page" (the Ghost, on a page with an address and no pinned note) opens it in the Ghost's place with
//! nothing in it, on a note pinned to the page. From there it is the editing of `editing.rs`: the note is created once
//! its first line is done (`add_note_logic`, dated today, never retried by itself and never started while one is out),
//! its row comes onto the page where the page lists it (`Request::Row`: a pinned note, among the page's pins) and the
//! editor follows it. The pin button on a selected block pins it to the page or unpins it (`set_pin_logic`, on the I/O
//! worker), and the page loads again.
//!
//! A note's actions: while a note's block is selected, × on its pills takes a tag off it and `+ tag` opens the tag
//! field to add one; its ⋯, or a right-click on its row, opens its menu, and a right-click on a pill that pill's menu
//! (one context menu, `MenuAction` by item; a sidebar tag row's right-click opens it too). A tag is added or taken off
//! on the I/O worker (`edit_tags_logic`), and the page loads again, as for a pin. The tag field also renames a tag
//! everywhere (`FieldFor::RenameTag`: `rename.rs`), and adds a tag to or removes one from every note a page lists
//! (`FieldFor::BulkAdd`, `FieldFor::BulkRemove`: `bulk.rs`); the note's menu also deletes it (`trash.rs`).

use std::collections::HashSet;

use notrino_core::links::slash_path;
use notrino_core::note::{note_rel_path, TagEdit};
use notrino_core::tags::valid_tag_name;
use slint::{ModelRc, SharedString, VecModel};

use super::page::Changes;
use super::rename::{rename_ok, RENAME_TAG};
use super::{BrowseCtl, Load};
use crate::browse::edit::{self, EditSession};
use crate::browse::loader::BulkCounts;
use crate::browse::model::{Row, RowKind, KEY_GHOST};
use crate::browse::nav::{self, Key, KeyCtx, Page};
use crate::error::Op;
use crate::linkpick::MAX_ROWS;
use crate::note_actions::{edit_tags_logic, has_open_conflict};
use crate::panel::search::match_tags;
use crate::service::{self, NoteRefDto, TagCountDto};
use crate::{MenuRow, TagItem};

/// The note's menu's first item and its last; a pill's menu's first.
const ADD_TAG: &str = "Add tag…";
const DELETE: &str = "Delete";
const REMOVE_FROM_NOTE: &str = "Remove from this note";

/// What an item of the context menu does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuAction {
    /// The tag field opens to add a tag to the menu's note.
    AddTag,
    /// The tag (as the note writes it) comes off the menu's note.
    RemoveTag(String),
    /// The tag field opens to rename the tag (as the menu's pill or row shows it) in every note.
    RenameTag(String),
    /// The menu's note is deleted (`trash_note`).
    Trash,
}

/// The context menu last opened: the note it is for (its row's key; none for a sidebar row's), what its items do (by
/// index; none for an item that is off), and where it opened in the window ("Add tag…" and "Rename tag…" open the tag
/// field there).
#[derive(Default)]
pub(super) struct Menu {
    note: Option<String>,
    actions: Vec<Option<MenuAction>>,
    at: (f32, f32),
}

/// What the tag field is open for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FieldFor {
    /// A tag added to the note of the row with this key.
    AddTag(String),
    /// The tag `key` renamed in every note; `display` is the tag as the field opened on it.
    RenameTag { key: String, display: String },
    /// A tag added to every note the page on show lists.
    BulkAdd,
    /// A tag removed from every note the page on show lists.
    BulkRemove,
}

impl FieldFor {
    /// The word on the field's button.
    fn action(&self) -> &'static str {
        match self {
            FieldFor::AddTag(_) | FieldFor::BulkAdd => "Add",
            FieldFor::RenameTag { .. } => "Rename",
            FieldFor::BulkRemove => "Remove",
        }
    }

    /// A bulk change on the page's notes.
    pub(super) fn bulk(&self) -> bool {
        matches!(self, FieldFor::BulkAdd | FieldFor::BulkRemove)
    }
}

/// The tag field while it is open: what for, the suggestions on show (`tag-field-items`); for a rename, the notes it
/// rewrites as the loader last counted them (`rename_counted`); for a bulk change, the page's notes and their tags as
/// the loader counted them, or whether that count failed (`bulk_counted`).
pub(super) struct TagField {
    pub(super) for_: FieldFor,
    shown: Vec<TagCountDto>,
    pub(super) touched: Option<usize>,
    pub(super) counts: Option<BulkCounts>,
    pub(super) count_failed: bool,
}

/// Row `r` is a note's that takes actions (its menu, its pills' × and `+ tag`): a block or a dense row with a file.
/// Not the Conflicts page's rows, the Ghost or the add row.
pub(super) fn takes_actions(r: &Row) -> bool {
    matches!(r.kind, RowKind::Block | RowKind::Dense) && r.rel_path.is_some()
}

/// The name the tag field holds: its text trimmed, a leading `#` dropped.
pub(super) fn field_name(text: &str) -> &str {
    let t = text.trim();
    t.strip_prefix('#').unwrap_or(t)
}

/// An item of the context menu: `label`, on, with no separator above it, doing `action`.
pub(super) fn item(label: impl Into<SharedString>, action: MenuAction) -> (MenuRow, MenuAction) {
    (MenuRow { label: label.into(), enabled: true, sep_before: false }, action)
}

impl BrowseCtl {
    /// The add row picked (a click, or Enter on it), or the first run's button: the column opens in that row's place
    /// (`PageModel::add_place`) with the page's prefill two lines down and the keyboard above it (`write_in`). P41: the
    /// column takes a placeholder path in today's folder (`note_rel_path(now, "note")`), and keeps it once the note is
    /// created (it isn't entered again): a picture line resolves against today's folder either way.
    pub(crate) fn add_here(&self) {
        let Some(key) = self.model.borrow().add_place() else { return };
        self.write_in(key, |b, page| {
            let m = b.model.borrow();
            (edit::add_prefill(page, b.today(), m.rule(), m.tag_display()).unwrap_or_default(), Vec::new())
        });
    }

    /// The Ghost picked (a click, or Enter on it): the column opens in its place with nothing in it, on a note pinned
    /// to the page's address (`write_in`); once created it is the page's pinned block, the editor on it.
    pub(crate) fn write_about(&self) {
        self.write_in(KEY_GHOST, |b, page| {
            let pins = page.uri(b.today()).map(|u| u.to_uri());
            (String::new(), pins.into_iter().collect())
        });
    }

    /// A note written in row `key`'s place (`begin_edit`): the column opens with the prefill `start` gives for the page
    /// on show two lines down, the keyboard above it, on a note to be created with it and pinned to the pages `start`
    /// gives; the row's top stays where it was. Nothing is written until something is typed: left as it opened, nothing
    /// is created. The row already written in takes the keyboard back; a block being edited is finished first
    /// (`commit_then`), and until it is, nothing changes. Nothing while another page is on its way, nor without that
    /// row.
    fn write_in(&self, key: &'static str, start: impl FnOnce(&BrowseCtl, &Page) -> (String, Vec<String>) + Copy + 'static) {
        let Some(w) = self.win.upgrade() else { return };
        // Another page is on its way to replace these rows: an editor opened on one would be left without its row.
        if !self.on_show() || self.model.borrow().index_of(key).is_none() {
            return;
        }
        if self.session.borrow().as_ref().is_some_and(|s| s.key() == key) {
            return self.focus_column(&w);
        }
        if !self.commit_then(move |b| b.write_in(key, start)) {
            return;
        }
        let Some(page) = self.shown.borrow().clone() else { return };
        let (prefill, pins) = start(self, &page);
        let session = EditSession::new_note(key.to_owned(), &prefill, pins);
        let rel = note_rel_path(&chrono::Local::now().fixed_offset(), "note");
        self.begin_edit(&w, session, &EditSession::start_text(&prefill), &rel, 0.0, Some(0));
    }

    /// The pin button on row `index` (P45: a block the page lists, on a page with an address; `Row::pinnable`): the
    /// note is pinned to the page, or unpinned when it is pinned. Only its front matter's `notrino_pins` changes, written
    /// on the I/O worker (`set_pin_logic`, sent through `send_save_as` as `Op::PinNote`), and nothing waits for it. As
    /// it lands (`settle`): done, the page loads again where it is, the note in or out of its pins; failed, the line
    /// says why. Not landed in time, the stalled line shows until it does. A block being edited is finished first
    /// (`commit_then`); until it is, nothing is pinned.
    pub(crate) fn toggle_pin(&self, index: usize) {
        let key = self.model.borrow().rows().get(index).filter(|r| r.pinnable).map(|r| r.key.clone());
        let Some(key) = key else { return };
        let again = key.clone();
        // The same row again, unless the page changed meanwhile.
        let replay = move |b: &BrowseCtl| {
            if b.model.borrow().rows().get(index).is_some_and(|r| r.key == again) {
                b.toggle_pin(index);
            }
        };
        if !self.commit_then(replay) {
            return;
        }
        let Some(page) = self.shown.borrow().clone() else { return };
        let Some(uri) = page.uri(self.today()) else { return };
        // As the row stands once the edit is finished.
        let pin = {
            let m = self.model.borrow();
            let row = m.index_of(&key).map(|i| &m.rows()[i]).filter(|r| r.pinnable);
            let note = |r: &Row| Some(NoteRefDto { id: key.clone(), rel_path: slash_path(r.rel_path.as_ref()?) });
            row.and_then(|r| Some((note(r)?, !r.pinned)))
        };
        let Some((target, on)) = pin else { return };
        let st = self.st.clone();
        let run = service::send_save_as(&self.st, Op::PinNote, move || service::set_pin_logic(&st, &target, &uri, on));
        self.settle(Op::PinNote, Changes::Notes, run, move |b, _| b.write_landed(Op::PinNote, &page));
    }

    /// A note's write landed (`op`: a pin's, a tag's): its line goes (the stalled one, a failed try's; never another
    /// write's), and the page on show loads again from where it is, when it is still `page`.
    fn write_landed(&self, op: Op, page: &Page) {
        if self.kept.get() == Some(op) {
            self.clear_status();
        }
        if self.shown.borrow().as_ref() == Some(page) && self.on_show() {
            let seek = self.refresh_seek();
            self.request_page(page.clone(), seek, Load::Refresh, false);
        }
    }

    /// ⋯ on row `index`'s block, or a right-click on its row: the note's menu opens at `x`, `y` in the window, "Add
    /// tag…" then "Remove #tag" for each of its tags, then a separator and "Delete", off while the note has a
    /// sync conflict still to settle (`has_open_conflict`). The row is selected first (`select_note_row`).
    pub(crate) fn note_menu(&self, index: usize, x: f32, y: f32) {
        let Some(key) = self.select_note_row(index) else { return };
        let tags = self.row_tags(&key);
        let mut items = vec![item(ADD_TAG, MenuAction::AddTag)];
        items.extend(tags.into_iter().map(|t| item(format!("Remove #{t}"), MenuAction::RemoveTag(t))));
        let rel = {
            let m = self.model.borrow();
            m.index_of(&key).and_then(|i| m.rows()[i].rel_path.clone())
        };
        let settled = rel.is_some_and(|rel| !has_open_conflict(&self.st, &rel));
        items.push((MenuRow { label: DELETE.into(), enabled: settled, sep_before: true }, MenuAction::Trash));
        self.show_menu(Some(key), items, x, y);
    }

    /// A right-click on the pill of tag `k` (its index in the row's tags: `BRow.tag-indexes`) of row `index`'s block:
    /// its menu opens at `x`, `y` in the window, "Remove from this note" then "Rename tag…". The row is selected first
    /// (`select_note_row`).
    pub(crate) fn pill_menu(&self, index: usize, k: usize, x: f32, y: f32) {
        let Some(key) = self.select_note_row(index) else { return };
        let Some(tag) = self.row_tags(&key).into_iter().nth(k) else { return };
        let items = vec![
            item(REMOVE_FROM_NOTE, MenuAction::RemoveTag(tag.clone())),
            item(RENAME_TAG, MenuAction::RenameTag(tag)),
        ];
        self.show_menu(Some(key), items, x, y);
    }

    /// The × on the pill of tag `k` (as for `pill_menu`) of row `index`'s block: its tag comes off the note
    /// (`edit_tags`).
    pub(crate) fn pill_removed(&self, index: usize, k: usize) {
        let key = self.model.borrow().rows().get(index).filter(|r| takes_actions(r)).map(|r| r.key.clone());
        let Some(key) = key else { return };
        if let Some(tag) = self.row_tags(&key).into_iter().nth(k) {
            self.edit_tags(&key, TagEdit::Remove(tag.to_lowercase()));
        }
    }

    /// `+ tag` on row `index`'s block: the tag field opens under it (`x`, `y` in the window) to add a tag to the note.
    /// The row is selected first (`select_note_row`).
    pub(crate) fn add_tag(&self, index: usize, x: f32, y: f32) {
        if let Some(key) = self.select_note_row(index) {
            self.open_tag_field(FieldFor::AddTag(key), "", x, y);
        }
    }

    /// Item `i` of the context menu last opened does what it does, and the menu closes (a click closes it anyway;
    /// VoiceOver's press doesn't): "Add tag…" opens the tag field where the menu was, to add a tag to its note; a remove
    /// takes its tag off the note (`edit_tags`); "Rename tag…" opens the tag field where the menu was, to rename its tag
    /// (`open_rename`); "Delete" deletes the note (`trash_note`). An item that is off does nothing.
    pub(crate) fn context_menu_pick(&self, i: usize) {
        let (note, action, (x, y)) = {
            let m = self.menu.borrow();
            (m.note.clone(), m.actions.get(i).cloned().flatten(), m.at)
        };
        self.close_menu();
        match (action, note) {
            (Some(MenuAction::AddTag), Some(key)) => self.open_tag_field(FieldFor::AddTag(key), "", x, y),
            (Some(MenuAction::RemoveTag(tag)), Some(key)) => self.edit_tags(&key, TagEdit::Remove(tag.to_lowercase())),
            (Some(MenuAction::RenameTag(tag)), _) => self.open_rename(&tag, x, y),
            (Some(MenuAction::Trash), Some(key)) => self.trash_note(&key),
            _ => {}
        }
    }

    /// Row `index` selected (`select`, which finishes the block being edited first), when it is a note's that takes
    /// actions (`takes_actions`) and isn't the one being edited: its key. `None` when it isn't, or the selection
    /// couldn't move.
    fn select_note_row(&self, index: usize) -> Option<String> {
        let key = {
            let m = self.model.borrow();
            let row = m.rows().get(index).filter(|r| takes_actions(r) && m.editing() != Some(r.key.as_str()));
            row.map(|r| r.key.clone())
        }?;
        self.select(Some(&key));
        let selected = self.model.borrow().selected().is_some_and(|r| r.key == key);
        selected.then_some(key)
    }

    /// The tags (as written) of the note row `key` shows.
    fn row_tags(&self, key: &str) -> Vec<String> {
        let m = self.model.borrow();
        m.index_of(key).map(|i| m.rows()[i].tags.clone()).unwrap_or_default()
    }

    /// The context menu opens at `x`, `y` in the window with `items` (each as it shows, and what it does once picked,
    /// while it is on), for the note of the row with `key` (none: a sidebar row's).
    pub(super) fn show_menu(&self, key: Option<String>, items: Vec<(MenuRow, MenuAction)>, x: f32, y: f32) {
        let Some(w) = self.win.upgrade() else { return };
        let actions = items.iter().map(|(r, a)| r.enabled.then(|| a.clone())).collect();
        let rows: Vec<MenuRow> = items.into_iter().map(|(r, _)| r).collect();
        *self.menu.borrow_mut() = Menu { note: key, actions, at: (x, y) };
        w.set_context_menu(ModelRc::new(VecModel::from(rows)));
        w.invoke_show_context_menu(x, y);
    }

    /// The context menu closes (the page left, the window hidden), its items forgotten.
    pub(super) fn close_menu(&self) {
        *self.menu.borrow_mut() = Menu::default();
        if let Some(w) = self.win.upgrade() {
            w.invoke_close_context_menu();
        }
    }

    /// The tag field opens for `for_` at `x`, `y` in the window (kept inside it), holding `text`, with the keyboard;
    /// its suggestions and button follow its text (`tag_field_edited`).
    pub(super) fn open_tag_field(&self, for_: FieldFor, text: &str, x: f32, y: f32) {
        let Some(w) = self.win.upgrade() else { return };
        w.set_tag_field_action(for_.action().into());
        w.set_tag_field_line(SharedString::new());
        w.set_tag_field_text(text.into());
        let field = TagField { for_, shown: Vec::new(), touched: None, counts: None, count_failed: false };
        *self.field.borrow_mut() = Some(field);
        w.set_tag_field_open(true);
        w.invoke_show_tag_field(x, y);
        self.tag_field_edited(text);
    }

    /// The tag field's text changed: to add a tag, its suggestions are the tags the sidebar last listed that its name
    /// starts (`match_tags`), but those the note has already, none picked; a rename offers none (one taken at once
    /// would merge without the line's warning), and its line follows the name (`count_rename`). A bulk add offers the
    /// sidebar's tags, a bulk remove only those the page's notes have, and the line says what Return would do
    /// (`bulk_field`). Its button is on while the name is one the field takes (`field_takes`).
    pub(crate) fn tag_field_edited(&self, text: &str) {
        let Some(w) = self.win.upgrade() else { return };
        let name = field_name(text);
        let Some(for_) = self.field.borrow().as_ref().map(|f| f.for_.clone()) else { return };
        let shown = match &for_ {
            FieldFor::AddTag(key) => {
                let own: HashSet<String> = self.row_tags(key).iter().map(|t| t.to_lowercase()).collect();
                let side = self.side.borrow();
                let others: Vec<TagCountDto> =
                    side.tags().iter().filter(|t| !own.contains(&t.key.to_lowercase())).cloned().collect();
                match_tags(&others, name, MAX_ROWS)
            }
            FieldFor::RenameTag { key, .. } => {
                self.count_rename(key, name);
                Vec::new()
            }
            FieldFor::BulkAdd => match_tags(self.side.borrow().tags(), name, MAX_ROWS),
            FieldFor::BulkRemove => {
                let field = self.field.borrow();
                let counts = field.as_ref().and_then(|f| f.counts.as_ref());
                counts.map_or_else(Vec::new, |c| match_tags(&c.tags, name, MAX_ROWS))
            }
        };
        if for_.bulk() {
            w.set_tag_field_line(self.bulk_field(&for_, name).0.into());
        }
        let items: Vec<TagItem> = shown
            .iter()
            .map(|t| TagItem { label: format!("#{}", t.display).into(), count: t.count.to_string().into() })
            .collect();
        if let Some(f) = self.field.borrow_mut().as_mut() {
            f.shown = shown;
        }
        w.set_tag_field_items(ModelRc::new(VecModel::from(items)));
        w.set_tag_field_sel(-1);
        w.set_tag_field_ok(self.field_takes(&for_, name));
    }

    /// The field's button is on for `name` (`field_name`): a tag (`valid_tag_name`); for a rename, one it may take
    /// (`rename_ok`); for a bulk change, one that would change a note (`bulk_field`).
    fn field_takes(&self, for_: &FieldFor, name: &str) -> bool {
        match for_ {
            FieldFor::AddTag(_) => valid_tag_name(name),
            FieldFor::RenameTag { key, display } => rename_ok(key, display, name),
            FieldFor::BulkAdd | FieldFor::BulkRemove => self.bulk_field(for_, name).1,
        }
    }

    /// A key while the tag field has the keyboard: Enter takes its name (`tag_field_accept`), Esc closes it, ↓ and ↑
    /// pick a suggestion, Tab is taken so the keyboard stays (it would leave the field open without it; the window
    /// keeps ⇧Tab itself); ⌘W, ⌘Q and ⌘N do what they do anywhere. True when it took the key; any other is the field's.
    pub(super) fn tag_field_key(&self, k: Key) -> bool {
        match k {
            Key::Enter => self.tag_field_accept(),
            Key::Esc => self.close_tag_field(),
            Key::Up | Key::Down => self.tag_field_move(k == Key::Down),
            Key::Tab => {}
            Key::CmdW | Key::CmdQ | Key::CmdN => return self.act(nav::on_key(k, KeyCtx::default())),
            _ => return false,
        }
        true
    }

    /// ↓ or ↑ in the tag field: ↓ picks the next suggestion (the first when none is) and stays on the last; ↑ the one
    /// above, and none above the first.
    fn tag_field_move(&self, down: bool) {
        let Some(w) = self.win.upgrade() else { return };
        let n = self.field.borrow().as_ref().map_or(0, |f| f.shown.len());
        let last = n.checked_sub(1);
        let picked = match (down, usize::try_from(w.get_tag_field_sel()).ok()) {
            (true, None) => last.map(|_| 0),
            (true, Some(i)) => last.map(|l| (i + 1).min(l)),
            (false, Some(i)) => i.checked_sub(1),
            (false, None) => None,
        };
        w.set_tag_field_sel(picked.map_or(-1, |i| i32::try_from(i).unwrap_or(-1)));
    }

    /// Enter in the tag field, or its button: the suggestion picked with ↓ and ↑, else the name typed, is taken
    /// (`tag_field_take`).
    pub(crate) fn tag_field_accept(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let picked = usize::try_from(w.get_tag_field_sel()).ok();
        let shown = picked.and_then(|i| self.field.borrow().as_ref()?.shown.get(i).map(|t| t.display.clone()));
        let name = shown.unwrap_or_else(|| field_name(&w.get_tag_field_text()).to_owned());
        self.tag_field_take(name);
    }

    /// Suggestion `i` of the tag field clicked: its tag is taken (`tag_field_take`).
    pub(crate) fn tag_field_pick(&self, i: usize) {
        let name = self.field.borrow().as_ref().and_then(|f| f.shown.get(i)).map(|t| t.display.clone());
        if let Some(name) = name {
            self.tag_field_take(name);
        }
    }

    /// The tag field's `name`, when the field takes it (`field_takes`), does what the field was opened for (a tag
    /// added to the note: `edit_tags`; the tag renamed everywhere: `rename_tag`; a tag added to or removed from the
    /// page's notes: `bulk_tag`, a removed tag named on its lines as the count names it), and the field closes. Any
    /// other name does nothing.
    fn tag_field_take(&self, name: String) {
        let Some(for_) = self.field.borrow().as_ref().map(|f| f.for_.clone()) else { return };
        if !self.field_takes(&for_, &name) {
            return;
        }
        let Some(f) = self.field.borrow_mut().take() else { return };
        self.close_tag_field();
        match (f.for_, f.counts) {
            (FieldFor::AddTag(key), _) => self.edit_tags(&key, TagEdit::Add(name)),
            (FieldFor::RenameTag { key, .. }, _) => self.rename_tag(&key, name, f.touched),
            (FieldFor::BulkAdd, Some(c)) => self.bulk_tag(TagEdit::Add(name.clone()), name, c.total),
            (FieldFor::BulkRemove, Some(c)) => {
                let key = name.to_lowercase();
                let display = c.tags.iter().find(|t| t.key == key).map_or(name, |t| t.display.clone());
                self.bulk_tag(TagEdit::Remove(key), display, c.total);
            }
            (FieldFor::BulkAdd | FieldFor::BulkRemove, None) => {}
        }
    }

    /// The tag field closes (Esc, a click outside it, its name taken, the page left, the window hidden), empty; the
    /// page takes the keyboard back when the field had it.
    pub(crate) fn close_tag_field(&self) {
        self.field.borrow_mut().take();
        let Some(w) = self.win.upgrade() else { return };
        let had_keys = w.get_tag_field_focused();
        w.set_tag_field_open(false);
        w.set_tag_field_text(SharedString::new());
        w.set_tag_field_items(ModelRc::default());
        if had_keys {
            w.invoke_focus_root();
        }
    }

    /// `edit` to the note of the row with `key` (a tag added or taken off): only its tags and the tag words of its text
    /// change, written on the I/O worker (`edit_tags_logic`, sent through `send_save_as` as `Op::TagNote`), and nothing
    /// waits for it. As it lands (`settle`): done, the page loads again where it is; failed, the line says why (a note
    /// still in the cloud is refused unread). Not landed in time, the stalled line shows until it does. A block being
    /// edited is finished first (`commit_then`); until it is, nothing changes.
    fn edit_tags(&self, key: &str, edit: TagEdit) {
        let (again, edit_again) = (key.to_owned(), edit.clone());
        if !self.commit_then(move |b| b.edit_tags(&again, edit_again)) {
            return;
        }
        let Some(page) = self.shown.borrow().clone() else { return };
        // As the row stands once the edit is finished.
        let target = {
            let m = self.model.borrow();
            let row = m.index_of(key).map(|i| &m.rows()[i]).filter(|r| takes_actions(r));
            row.and_then(|r| Some(NoteRefDto { id: key.to_owned(), rel_path: slash_path(r.rel_path.as_ref()?) }))
        };
        let Some(target) = target else { return };
        let st = self.st.clone();
        let run = service::send_save_as(&self.st, Op::TagNote, move || edit_tags_logic(&st, &target, &edit));
        self.settle(Op::TagNote, Changes::Notes, run, move |b, _| b.write_landed(Op::TagNote, &page));
    }
}

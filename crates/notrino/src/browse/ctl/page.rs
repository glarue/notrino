//! The page's rows on `BrowseCtl`: `PageModel::rows` drawn as `BRow`s (`to_slint`), set again only where they changed;
//! the selection (in the model, so rebuilt rows keep it); what a row and its insides do on a click or Enter: links,
//! tag pills, pictures, "Show more lines", "← N" and its "Linked from" list, "Show newer" and "N more"; the find bar
//! (⌘F) that steps the selection through the matches; the density (Blocks or Rows); the projects' actions: a preview's
//! banner ("Make a project", "Not a project", its tag checkbox) and a Project page's ⋯ menu; a Tag page's ⋯ menu;
//! Recently Deleted's; and the bulk tag items the ⋯ menu ends with (`bulk.rs`).

use std::collections::HashMap;
use std::path::Path;

use notrino_core::blocks::{link_target, tag_keys, LinkTarget};
use notrino_core::index::Seek;
use notrino_core::links::{self, slash_path, RawLink, Resolved};
use notrino_core::projects::{Candidate, ProjectRule};
use notrino_core::RowPictures;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use super::add::takes_actions;
use super::scroll::{picture_size, row_thumb_size, shown_pictures};
use super::{index, BrowseCtl, Fit, Load, Stream, Thumb, ThumbKey};
use crate::browse::loader::Request;
use crate::browse::model::{Density, Item, LoadedNote, Move, PageMenu, PageModel, Picture, Row, RowKind};
use crate::browse::nav::{Anchor, Page};
use crate::error::{AppError, Op};
use crate::projects;
use crate::lines::{bline, styled};
use crate::theme::tags::tag_ref;
use crate::service::{self, NoteSummaryDto, Sent};
use crate::viewer::ViewPicture;
use crate::{BChip, BLine, BRow, BRun, MenuRow};

/// What a write `settle` lands changes, as its caller says: whether the app hears of it once it is done
/// (`BrowseCtl::tell_notes_written`: the panel's Recent and search follow; the watcher drops the app's own writes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Changes {
    /// Notes in the notes folder: a note's text or front matter (a tag, a pin, a conflict settled), or a project's
    /// rule (the panel's link picker lists projects).
    Notes,
    /// Nothing the panel lists (Delete Now: Recently Deleted's entries).
    NoNotes,
}

/// What a row's look takes beside its `Row`: the width and scale its pictures are sized for (zero without pictures; a
/// dense row's width is zero, its thumbnail sized by the scale alone, in either style), its pictures' thumbnails, the
/// "Linked from" list it shows while selected, the candidates of the ambiguous chip clicked last, whether it shows its
/// note's controls (`controls`: the selected note block), its tags that get pills (`pill_tags`), the lines its pills
/// and chips wrap onto (`wrap`: first, count, and for pills, `+ tag` last; for chips, "← N" first), and for a block,
/// the colors its inline tags wear (`Stream::tag_ink`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Look {
    pub(super) width: f32,
    pub(super) scale: f32,
    thumbs: Vec<Option<u64>>,
    linked: Option<Vec<String>>,
    candidates: Option<(usize, Vec<String>)>,
    controls: bool,
    pills: Vec<usize>,
    tag_runs: Lines,
    chip_runs: Lines,
    tag_ink: [String; 8],
}

/// The lines pills or chips wrap onto: each line's first, how many, and whether a pill line ends with `+ tag` or a chip
/// line starts with "← N".
type Lines = Vec<(usize, usize, bool)>;

/// The most a pill's or chip's label takes per character, at its 12 px: one em, as wide as the widest characters, so a
/// line of them never runs past the block (it wraps early instead).
const CHIP_CHAR_W: f32 = 12.0;
/// A pill's or chip's padding around its label (`Chip`), and the gap between two.
const CHIP_PAD: f32 = 16.0;
const CHIP_GAP: f32 = 6.0;
/// The room a pill's × takes on a selected note block (`Pill.x-w`), and the pill after them that adds a tag.
const PILL_X_W: f32 = 12.0;
const ADD_PILL: &str = "+ tag";

/// A row on the window, and what it was built from: only the rows whose `Built` changed are set again.
pub(super) struct Built {
    pub(super) row: Row,
    pub(super) look: Look,
}

impl BrowseCtl {
    /// Changes the model with the place shown kept: the anchor before, put back once the rows are laid out again.
    pub(super) fn change<R>(&self, f: impl FnOnce(&mut PageModel) -> R) -> R {
        let a = self.anchor();
        let r = f(&mut self.model.borrow_mut());
        self.put_rows();
        self.restore(&a);
        r
    }

    /// The model's rows onto the window (`to_slint`): the rows are replaced when their keys changed (and wait for their
    /// places again), else only the rows that look different are set. Then the selection, the header and its ⋯ menu,
    /// whose bulk tag items are off while a bulk change runs (`bulk_running`), a separator above them when an item
    /// comes first.
    pub(super) fn put_rows(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let (width, scale) = (w.get_column_w(), w.window().scale_factor());
        let thumbs = self.row_thumbs();
        let (all, changed, sel, header, menu, edit) = {
            let m = self.model.borrow();
            let mut s = self.stream.borrow_mut();
            let rows = m.rows();
            let sel = m.selected().map(|r| r.key.clone());
            let same = s.built.len() == rows.len() && s.built.iter().zip(rows).all(|(b, r)| b.row.key == r.key);
            let (mut all, mut changed) = (None, Vec::new());
            if same {
                for (i, r) in rows.iter().enumerate() {
                    let look = look(r, &s, Some(&s.built[i]), sel.as_deref(), width, scale, thumbs);
                    if s.built[i].row != *r || s.built[i].look != look {
                        changed.push((i, to_slint(r, &look, &s.thumbs)));
                        s.built[i] = Built { row: r.clone(), look };
                    }
                }
            } else {
                let built: Vec<Built> =
                    rows.iter().map(|r| Built { row: r.clone(), look: look(r, &s, None, sel.as_deref(), width, scale, thumbs) }).collect();
                all = Some(built.iter().map(|b| to_slint(&b.row, &b.look, &s.thumbs)).collect::<Vec<_>>());
                s.geo = vec![None; built.len()];
                s.built = built;
                s.placed = false;
            }
            let int = |i: Option<usize>| i.map_or(-1, |i| i32::try_from(i).unwrap_or(-1));
            // The editor goes where its row is, when that is known (else once the row reports it: `set_geometry`).
            let edit = (int(m.editing_index()), m.editing_index().and_then(|i| s.geo[i]).map(|(y, _)| y));
            (all, changed, int(m.sel_index()), m.header(), m.page_menu(), edit)
        };
        match all {
            Some(all) => self.rows.set_vec(all),
            None => {
                for (i, r) in changed {
                    self.rows.set_row_data(i, r);
                }
            }
        }
        w.set_sel(sel);
        w.set_edit_row(edit.0);
        if let Some(y) = edit.1 {
            w.set_edit_y(y);
        }
        w.set_page_kind(header.kind.into());
        w.set_page_title(header.title.into());
        w.set_page_meta(header.meta.into());
        w.set_page_linked(header.linked.into());
        let running = self.bulk_running();
        let menu: Vec<MenuRow> = menu
            .into_iter()
            .enumerate()
            .map(|(i, (k, label))| {
                let off = running && matches!(k, PageMenu::BulkAdd | PageMenu::BulkRemove);
                MenuRow { label: label.into(), enabled: !off, sep_before: k == PageMenu::BulkAdd && i > 0 }
            })
            .collect();
        // Set again only when it changed: an open ⋯ menu keeps its rows through a refresh.
        if !w.get_page_menu().iter().eq(menu.iter().cloned()) {
            w.set_page_menu(model_of(menu));
        }
        self.put_find_count();
    }

    /// ⌘F: the find bar opens with the keyboard, its text selected and counted on the page as it is.
    pub(super) fn open_find(&self) {
        self.find_open.set(true);
        if let Some(w) = self.win.upgrade() {
            w.set_find_open(true);
            w.invoke_focus_find(true);
        }
        self.put_find_count();
    }

    /// Esc: the find bar closes and the page has the keyboard (the block being edited, while one is); the selection
    /// stays where finding left it.
    pub(super) fn close_find(&self) {
        self.find_open.set(false);
        if let Some(w) = self.win.upgrade() {
            w.set_find_open(false);
            if self.editing() {
                self.focus_column(&w);
            } else {
                w.invoke_focus_root();
            }
        }
    }

    /// The find bar's text changed: a selection on a match stays; otherwise the next match is selected. The text is
    /// counted either way (a step refused, as the block being edited can't be saved, leaves the rows as they were).
    pub(super) fn find_edited(&self, query: &str) {
        let (at, n) = {
            let mut m = self.model.borrow_mut();
            m.find(query);
            m.find_place()
        };
        if n > 0 && at == 0 {
            self.find_step(true);
        }
        self.put_find_count();
    }

    /// Enter in the find bar, ⌘G and ⇧⌘G: the next or the previous match (wrapping) is selected and scrolled into view;
    /// one in a hidden line expands its block. It searches the notes loaded, as they say it (`PageModel::find`). The
    /// block being edited is finished first (`commit_then`); until it is, nothing changes.
    pub(super) fn find_step(&self, forward: bool) {
        let query = self.find_query();
        if query.is_empty() || !self.commit_then(move |b| b.find_step(forward)) {
            return;
        }
        self.model.borrow_mut().find(&query);
        let old = self.sel_key();
        let to = self.change(|m| m.find_step(forward));
        self.selected_since(old);
        let at = self.model.borrow().sel_index();
        if let (Some(_), Some(i)) = (to, at) {
            self.reveal(i);
        }
    }

    /// The find bar's count on the page as it is now (it runs with every change of the rows): "2 of 3" with the
    /// selection on a match, "3 matches" (or "1 match") with it elsewhere, "No matches", or nothing for no text.
    fn put_find_count(&self) {
        if !self.find_open.get() {
            return;
        }
        let query = self.find_query();
        let (at, n) = {
            let mut m = self.model.borrow_mut();
            m.find(&query);
            m.find_place()
        };
        let count = match (at, n) {
            _ if query.is_empty() => String::new(),
            (_, 0) => "No matches".to_owned(),
            (0, 1) => "1 match".to_owned(),
            (0, n) => format!("{n} matches"),
            (at, n) => format!("{at} of {n}"),
        };
        if let Some(w) = self.win.upgrade() {
            w.set_find_count(count.into());
        }
    }

    fn find_query(&self) -> String {
        self.win.upgrade().map(|w| w.get_find_query().to_string()).unwrap_or_default()
    }

    /// A density's segment: the page shows as blocks or as rows, the note on top kept at the top of the view; the
    /// choice is kept in the state file for the next fresh open. The block being edited is finished first
    /// (`commit_then`); until it is, nothing changes.
    pub(super) fn density_toggled(&self) {
        let Some(w) = self.win.upgrade() else { return };
        if !self.commit_then(|b| b.density_toggled()) {
            return;
        }
        let rows = !w.get_rows_density();
        w.set_rows_density(rows);
        // Its top at the top: a place inside a block means little in a row a few px tall.
        let a = Anchor { offset: 0.0, ..self.anchor() };
        self.model.borrow_mut().set_density(if rows { Density::Rows } else { Density::Blocks });
        self.put_rows();
        self.restore(&a);
        self.st.update_state(|s| s.browse.get_or_insert_with(Default::default).rows = rows);
    }

    /// How dense rows show their note's pictures (Settings › Appearance › Pictures in rows). In the Icon style the
    /// thumbnails held for rows are let go. An open window puts its rows again with the place kept, and in the Thumbnail
    /// style asks for the thumbnails near the view at once; a closed one puts them at its next show (a fresh page).
    pub fn set_row_pictures(&self, p: RowPictures) {
        if self.row_pictures.replace(p) == p {
            return;
        }
        if let Some(w) = self.win.upgrade() {
            w.set_row_thumbs(p == RowPictures::Thumbnail);
        }
        if p != RowPictures::Thumbnail {
            self.stream.borrow_mut().thumbs.retain(|(_, fit), _| *fit != Fit::Row);
        }
        if self.open.get() {
            self.change(|_| ());
            self.ask_near();
        }
    }

    /// Selects the row with `key` (a row that can't be selected clears the selection); a block newly selected that
    /// other notes link to asks for them ("Linked from"). Another row than the one selected: the block being edited is
    /// finished first (`commit_then`), and until it is, the selection stays.
    pub(super) fn select(&self, key: Option<&str>) {
        let old = self.sel_key();
        let again = key.map(str::to_owned);
        if key != old.as_deref() && !self.commit_then(move |b| b.select(again.as_deref())) {
            return;
        }
        self.change(|m| m.select(key));
        self.selected_since(old);
    }

    /// Moves the selection, and scrolls the row it lands on into view; false when there was nowhere to go. The block
    /// being edited is finished first (`commit_then`); until it is, the selection stays.
    pub(super) fn move_sel(&self, mv: Move) -> bool {
        let Some(to) = self.model.borrow().move_target(mv) else { return false };
        if self.model.borrow().sel_index() != Some(to) && !self.commit_then(move |b| _ = b.move_sel(mv)) {
            return true;
        }
        let old = self.sel_key();
        let to = self.change(|m| m.move_sel(mv));
        self.selected_since(old);
        match to {
            Some(i) => {
                self.reveal(i);
                true
            }
            None => false,
        }
    }

    fn sel_key(&self) -> Option<String> {
        self.model.borrow().selected().map(|r| r.key.clone())
    }

    /// The selection moved from `old` (`None`: the notes changed): a block that other notes link to asks for them. Its
    /// list shows only while it is selected (`look`). A note in Recently Deleted still in the cloud is asked of the
    /// fetch worker (`want_deleted`).
    pub(super) fn selected_since(&self, old: Option<String>) {
        self.want_deleted();
        let now = {
            let m = self.model.borrow();
            let r = m.selected().filter(|r| r.kind == RowKind::Block && r.back > 0);
            r.and_then(|r| Some((r.key.clone(), r.rel_path.clone()?)))
        };
        let Some((key, rel)) = now else { return };
        let listed = self.stream.borrow().linked.as_ref().is_some_and(|(k, _)| *k == key);
        if Some(&key) == old.as_ref() && listed {
            return;
        }
        let gen = self.back_gen.get() + 1;
        self.back_gen.set(gen);
        self.loader.request(Request::Backlinks { gen, rel });
    }

    /// A row clicked (`n` clicks): "Show newer", "N more", the add row and the Ghost act; a note, a note linking here,
    /// a day of the digest, an item of the Conflicts page or a note in Recently Deleted is selected, and a double click
    /// on it is Enter.
    pub(super) fn row_clicked(&self, i: i32, n: i32) {
        let row = self.model.borrow().rows().get(index(i)).map(|r| (r.kind, r.key.clone()));
        let Some((kind, key)) = row else { return };
        match kind {
            RowKind::ShowNewer => {
                self.load_newer();
            }
            RowKind::More => self.change(|m| m.expand(&key)),
            RowKind::AddRow => self.add_here(),
            RowKind::Ghost => self.write_about(),
            RowKind::Block
            | RowKind::Dense
            | RowKind::LinkRow
            | RowKind::Digest
            | RowKind::ConflictNote
            | RowKind::Duplicate
            | RowKind::MergedItem
            | RowKind::Deleted => {
                self.select(Some(&key));
                if n >= 2 {
                    self.edit();
                }
            }
            _ => {}
        }
    }

    /// The chunk of newer notes, unless a page is on its way already; false when there are none to ask for.
    pub(super) fn load_newer(&self) -> bool {
        let from = {
            let m = self.model.borrow();
            m.newest_cursor().filter(|_| m.has_newer())
        };
        let Some(from) = from else { return false };
        if self.stream.borrow().load.is_some() || !self.on_show() {
            return false;
        }
        let page = self.history.borrow().current().page.clone();
        self.request_page(page, Seek::After(from), Load::Newer, true);
        true
    }

    /// The history's page is the one on show (no other is on its way to replace it).
    pub(super) fn on_show(&self) -> bool {
        self.shown.borrow().as_ref() == Some(&self.history.borrow().current().page)
    }

    /// A link chip: a note opens on its day, a page opens; an ambiguous one lists its notes under it (a second click
    /// folds them), and never picks one; an unresolved one does nothing.
    pub(super) fn chip_clicked(&self, i: usize, k: usize) {
        let chip = self.model.borrow().rows().get(i).and_then(|r| Some((r.key.clone(), r.chips.get(k)?.1.clone())));
        let Some((key, to)) = chip else { return };
        match to {
            Resolved::Note(rel) => self.open_note(&rel),
            Resolved::Page(uri) => self.open_page(Page::from_uri(uri, self.today())),
            Resolved::Ambiguous(_) => {
                {
                    let mut s = self.stream.borrow_mut();
                    let this = Some((key, k));
                    s.candidates = if s.candidates == this { None } else { this };
                }
                self.change(|_| ());
            }
            Resolved::Unresolved => {}
        }
    }

    /// A link in row `i`'s text (`link_target`): a tag opens its Tag page, as its pill does; a link to a note does what
    /// the row's chip with the same target does (`links::link_row`), and nothing when the row has no such chip; a web
    /// address goes to the url hook (`platform::open_url` in the app, whose check decides); anything else does nothing.
    pub(super) fn link_clicked(&self, i: usize, link: &str) {
        match link_target(link) {
            LinkTarget::Tag(key) => self.open_page(Page::Tag(key)),
            LinkTarget::Note { wiki, dest } => {
                let k = self.model.borrow().rows().get(i).and_then(|r| {
                    let row = links::link_row(r.rel_path.as_deref()?, wiki, &dest)?;
                    r.chips.iter().position(|(c, _)| c.same_target(&row))
                });
                if let Some(k) = k {
                    self.chip_clicked(i, k);
                }
            }
            LinkTarget::Web(url) => {
                let open = self.url_hook.borrow().clone();
                open(&url);
            }
            LinkTarget::Other => {}
        }
    }

    /// One of an ambiguous chip's notes opens on its day.
    pub(super) fn candidate_clicked(&self, i: usize, k: usize, which: usize) {
        let rel = match self.model.borrow().rows().get(i).and_then(|r| r.chips.get(k)) {
            Some((_, Resolved::Ambiguous(paths))) => paths.get(which).cloned(),
            _ => None,
        };
        if let Some(rel) = rel {
            self.open_note(&rel);
        }
    }

    /// A tag pill opens its Tag page: `k` is its tag's index in row `i`'s tags (`BRow.tag-indexes`).
    pub(super) fn tag_clicked(&self, i: usize, k: usize) {
        let tag = self.model.borrow().rows().get(i).and_then(|r| r.tags.get(k).cloned());
        if let Some(t) = tag {
            self.open_page(Page::Tag(t.to_lowercase()));
        }
    }

    /// Picture `j` of row `i` opens full size (`open_picture`): a row's items are the first of its note's, so its
    /// place among the note's pictures is the count of pictures before it in the row.
    pub(super) fn picture_clicked(&self, i: usize, j: usize) {
        let is_picture = |it: &Item| matches!(it, Item::Picture(_));
        let hit = match self.model.borrow().rows().get(i) {
            Some(r) if r.items.get(j).is_some_and(is_picture) => {
                let before = r.items[..j].iter().filter(|it| is_picture(it)).count();
                Some((r.key.clone(), before))
            }
            _ => None,
        };
        if let Some((key, k)) = hit {
            self.open_picture(&key, k);
        }
    }

    /// The note `key`'s picture `k` (in body order) opens full size: the viewer takes the note's pictures
    /// (`pictures_of`) and `k`; with no viewer set, the loader opens its file (`Request::Preview`: on its thread, which
    /// checks the file first). False when the note has no picture `k`.
    pub(super) fn open_picture(&self, key: &str, k: usize) -> bool {
        let (pics, path) = {
            let m = self.model.borrow();
            let all = m.pictures_of(key);
            let Some(path) = all.get(k).map(|p| p.path.clone()) else { return false };
            (all.into_iter().map(|p| ViewPicture { path: p.path.clone(), label: p.label.clone() }).collect(), path)
        };
        let view = self.viewer.borrow().clone();
        match view {
            Some(view) => view(pics, k),
            None => self.loader.request(Request::Preview { path }),
        }
        true
    }

    pub(super) fn more_lines_clicked(&self, i: usize) {
        let key = self.model.borrow().rows().get(i).map(|r| r.key.clone());
        if let Some(key) = key {
            self.change(|m| m.expand(&key));
        }
    }

    /// "← N" selects its block, which lists what links to it (spec §7).
    pub(super) fn back_chip_clicked(&self, i: usize) {
        let key = self.model.borrow().rows().get(i).map(|r| r.key.clone());
        if let Some(key) = key {
            self.select(Some(&key));
        }
    }

    /// A note of the selected block's "Linked from" opens on its day.
    pub(super) fn linked_from_clicked(&self, i: usize, which: usize) {
        let rel = {
            let m = self.model.borrow();
            let s = self.stream.borrow();
            let key = m.rows().get(i).map(|r| r.key.as_str());
            let notes = s.linked.as_ref().filter(|(k, _)| Some(k.as_str()) == key).map(|(_, notes)| notes);
            notes.and_then(|notes| notes.get(which)).map(|n| n.rel_path.clone())
        };
        if let Some(rel) = rel {
            self.open_note(&notrino_core::links::from_slash_path(&rel));
        }
    }

    /// The note `open_note` asked for (`None`: the index doesn't have it, and the page stays as it is): its Day page
    /// opens with it selected. On that page already, it is selected and brought to the top, when it is loaded. The
    /// block being edited is finished first (`commit_quietly`); when it can't be, nothing changes.
    pub(super) fn note_found(&self, note: Option<LoadedNote>) {
        // A link from outside asked for this note (`open_at_link`), or for another, which won't come now.
        let link = self.link_want.take();
        let Some(n) = note else { return };
        if !self.commit_quietly() {
            return;
        }
        *self.link_want.borrow_mut() = link.filter(|(rel, _)| *rel == n.page.note.rel_path);
        let key = n.page.note.id.to_string();
        let page = self.day_page(n.page.day);
        if self.on_show() && self.history.borrow().current().page == page {
            if self.model.borrow().index_of(&key).is_some() {
                self.select(Some(&key));
                self.restore(&Anchor { key: Some(key), offset: 0.0 });
            }
            self.list_wanted();
            return;
        }
        self.open_page(page);
        self.stream.borrow_mut().want = Some(key);
    }

    /// The note a link from outside asked for (`open_at_link`), now selected: its chip for that link lists the notes it
    /// matches, as a click on it does (`chip_clicked`). Asked once: then nothing is wanted any more.
    pub(super) fn list_wanted(&self) {
        let Some((rel, link)) = self.link_want.take() else { return };
        let LinkTarget::Note { wiki, dest } = link_target(&link) else { return };
        let Some(row) = links::link_row(&rel, wiki, &dest) else { return };
        let chip = {
            let m = self.model.borrow();
            let selected = m.selected().filter(|r| r.rel_path.as_deref() == Some(rel.as_path()));
            selected.and_then(|r| {
                let k = r.chips.iter().position(|(c, to)| c.same_target(&row) && matches!(to, Resolved::Ambiguous(_)))?;
                Some((r.key.clone(), k))
            })
        };
        if let Some(c) = chip {
            self.stream.borrow_mut().candidates = Some(c);
            self.change(|_| ());
        }
    }

    /// The notes that link to the selected block: its "Linked from" list. One for a block no longer selected is dropped.
    pub(super) fn backlinks_arrived(&self, gen: u64, rel: &Path, notes: Vec<NoteSummaryDto>) {
        if gen != self.back_gen.get() {
            return;
        }
        let key = {
            let m = self.model.borrow();
            m.selected().filter(|r| r.rel_path.as_deref() == Some(rel)).map(|r| r.key.clone())
        };
        let Some(key) = key else { return };
        self.stream.borrow_mut().linked = Some((key, notes));
        self.change(|_| ());
    }

    /// "Make a project" on a preview's banner: the rule its candidate makes (`projects::rule_for`, with its tag when the
    /// checkbox is on) is written on the I/O worker; once it is (`settle`), the project's page takes the preview's place.
    pub(super) fn banner_make(&self) {
        let Some((from, c)) = self.preview() else { return };
        let rule = projects::rule_for(&c, self.banner_tag_on.get(), &projects::current(&self.st));
        self.settle(Op::SaveProject, Changes::Notes, projects::confirm(&self.st, rule), move |b, rule| b.made(&from, rule));
    }

    /// "Not a project": the name is dismissed on the I/O worker; once it is (`settle`), the preview leaves the history.
    pub(super) fn banner_dismiss(&self) {
        let Some((from, c)) = self.preview() else { return };
        self.settle(Op::SaveProject, Changes::Notes, projects::dismiss(&self.st, &c.name), move |b, ()| b.left(&from));
    }

    /// The banner's checkbox: the candidate's tag arm goes on or off, and the preview is asked for again from where it is
    /// (the user's request: its line goes).
    pub(super) fn banner_tag_toggled(&self) {
        self.set_tag_on(!self.banner_tag_on.get());
        let page = self.history.borrow().current().page.clone();
        let seek = self.refresh_seek();
        self.request_page(page, seek, Load::Refresh, true);
    }

    /// The banner's checkbox, on the window too.
    pub(super) fn set_tag_on(&self, on: bool) {
        self.banner_tag_on.set(on);
        if let Some(w) = self.win.upgrade() {
            w.set_banner_tag_on(on);
        }
    }

    /// The preview on show, and its candidate.
    fn preview(&self) -> Option<(Page, Candidate)> {
        let c = self.model.borrow().candidate()?.clone();
        Some((self.shown.borrow().clone()?, c))
    }

    /// Item `i` of the header's ⋯ menu (`PageModel::page_menu`), what it opens going at `x`, `y` in the window. On a
    /// Tag page, "Rename tag…" opens the tag field to rename its tag, as the page names it (`open_rename`). On a Project
    /// page, "Reveal rule file" shows the file holding its rule (`rule_file`, found by the loader); "Remove project"
    /// removes the project on the I/O worker (its name dismissed, its rule files gone, its notes untouched), and once it
    /// is (`settle`) the page leaves the history. On Recently Deleted, "Empty Recently Deleted…" asks first
    /// (`ask_empty`). "Add tag to all N…" and "Remove tag from all N…" open the tag field for a bulk change
    /// (`open_bulk`), unless one runs.
    pub(super) fn page_menu_pick(&self, i: usize, x: f32, y: f32) {
        let Some(kind) = self.model.borrow().page_menu().get(i).map(|&(k, _)| k) else { return };
        match kind {
            PageMenu::EmptyDeleted => self.ask_empty(x, y),
            PageMenu::RenameTag => {
                let tag = match self.shown.borrow().as_ref() {
                    Some(Page::Tag(key)) => Some(self.model.borrow().tag_display().unwrap_or(key).to_owned()),
                    _ => None,
                };
                if let Some(display) = tag {
                    self.open_rename(&display, x, y);
                }
            }
            PageMenu::Reveal => {
                let file = self.model.borrow().rule_file().map(Path::to_path_buf);
                if let Some(file) = file {
                    let reveal = self.reveal_hook.borrow().clone();
                    reveal(&file);
                }
            }
            PageMenu::RemoveProject => {
                let rule = self.model.borrow().rule().map(|r| r.slug.clone());
                let shown = self.shown.borrow().clone();
                let (Some(slug), Some(from)) = (rule, shown) else { return };
                let run = projects::remove(&self.st, &slug);
                self.settle(Op::SaveProject, Changes::Notes, run, move |b, ()| b.left(&from));
            }
            PageMenu::BulkAdd | PageMenu::BulkRemove if !self.bulk_running() => {
                self.open_bulk(kind == PageMenu::BulkRemove, x, y);
            }
            PageMenu::BulkAdd | PageMenu::BulkRemove => {}
        }
    }

    /// A write's outcome (P30, P44: a project's, `Op::SaveProject`; a pin's, `Op::PinNote`), as it lands through the
    /// hop on a window still open (`land_sent`): done, `done` runs; failed, its blocked line shows (nothing changed: a
    /// click tries again), a write refused as it was sent (an earlier one is stalled) at once. Not landed by
    /// `timeouts.save`, `op`'s stalled line shows meanwhile (a late project write reloads the project set). Either line
    /// is kept through refreshes nobody asked for (`set_kept_status`). One that failed and lands after the window
    /// closed has no line to show: the log says so. Done, open or not, a write of `Changes::Notes` tells the app
    /// (`tell_notes_written`); one of `Changes::NoNotes` doesn't.
    pub(super) fn settle<T: Send + 'static>(
        &self,
        op: Op,
        changes: Changes,
        run: Result<Sent<T>, AppError>,
        done: impl FnOnce(&BrowseCtl, T) + Send + 'static,
    ) {
        self.land_sent(op, run, move |b, r| {
            let wrote = r.is_ok() && changes == Changes::Notes;
            match r {
                r if b.is_open() => b.settled(op, r, done),
                Err(e) => log::warn!("a write that failed landed after Browse closed: dropped, no line shows it: {e}"),
                Ok(_) => {}
            }
            if wrote {
                b.tell_notes_written();
            }
        });
    }

    /// Lands the write `run` in `land`, here on the window's thread: refused as it was sent (`Err`), at once; else
    /// through the hop once it is done, nothing waiting for it meanwhile. Not landed by `timeouts.save` from its send,
    /// `op`'s stalled line shows meanwhile on a window still open, kept (`set_kept_status`): `land` takes it down, as
    /// each landing takes its own line down.
    pub(super) fn land_sent<T: Send + 'static>(
        &self,
        op: Op,
        run: Result<Sent<T>, AppError>,
        land: impl FnOnce(&BrowseCtl, Result<T, AppError>) + Send + 'static,
    ) {
        let sent = match run {
            Ok(sent) => sent,
            Err(e) => return land(self, Err(e)),
        };
        let (me, root, limit) = (self.me.clone(), self.st.store.root().to_path_buf(), self.st.timeouts.save);
        service::when_stalled(sent.arrived(), limit, move || {
            if let Some(b) = me.upgrade().filter(|b| b.is_open()) {
                b.set_kept_status(&service::stalled(op, root, Some(limit)).message(), op);
            }
        });
        let hop = self.hop();
        sent.then(move |r| hop(Box::new(move |b: &BrowseCtl| land(b, r))));
    }

    pub(super) fn settled<T>(&self, op: Op, r: Result<T, AppError>, done: impl FnOnce(&BrowseCtl, T)) {
        match r {
            Ok(v) => done(self, v),
            Err(e) => self.set_kept_status(&e.message(), op),
        }
    }

    /// The project `rule` was made from the preview `from`: its page takes the preview's place while the preview is the
    /// current page (and the sidebar comes with it), once the block being edited is finished (`commit_quietly`);
    /// otherwise only the sidebar is asked for again, to list it.
    fn made(&self, from: &Page, rule: ProjectRule) {
        if self.history.borrow().current().page == *from && self.commit_quietly() {
            self.history.borrow_mut().replace_current(Page::Project(rule.slug));
            self.show_current();
        } else {
            self.request_side();
        }
    }

    /// The page `from` went (its name dismissed, its project removed): it leaves the history while it is the current
    /// page, and the page before it shows (and the sidebar comes with it), once the block being edited is finished
    /// (`commit_quietly`); otherwise only the sidebar is asked for again.
    fn left(&self, from: &Page) {
        if self.history.borrow().current().page == *from && self.commit_quietly() {
            self.history.borrow_mut().drop_current();
            self.show_current();
        } else {
            self.request_side();
        }
    }

    /// Enter or a double click on the selected row: a note block edits where it sits (`edit_selected`); "Show newer",
    /// "N more", the add row and the Ghost act; a note that links here opens; a day of the digest opens its page.
    pub(super) fn edit(&self) -> bool {
        let row = self.model.borrow().selected().cloned();
        let Some(r) = row else { return false };
        match r.kind {
            RowKind::Block | RowKind::Dense => self.edit_selected(),
            RowKind::ShowNewer => {
                self.load_newer();
            }
            RowKind::More => self.change(|m| m.expand(&r.key)),
            RowKind::AddRow => self.add_here(),
            RowKind::Ghost => self.write_about(),
            RowKind::LinkRow => {
                if let Some(rel) = &r.rel_path {
                    self.open_note(rel);
                }
            }
            RowKind::Digest => {
                if let Some(d) = r.day {
                    self.open_page(self.day_page(d));
                }
            }
            _ => return false,
        }
        true
    }
}

/// What row `r` looks like beside the model: the width and scale its pictures are sized for, their thumbnails (a dense
/// row's in the Thumbnail style, `row_thumbs`), its "Linked from" list while it is the selected block (`sel`), the
/// candidates of its ambiguous chip clicked last, the tags that get pills (`pill_tags`) and their lines, with a × on
/// each and `+ tag` after them while it is the selected note block, and a block's tag colors (so a theme change sets
/// only the blocks again). Its pills are those it was last built with (`before`) while nothing they follow changed.
fn look(
    r: &Row,
    s: &Stream,
    before: Option<&Built>,
    sel: Option<&str>,
    page_width: f32,
    scale: f32,
    row_thumbs: bool,
) -> Look {
    let thumbs: Vec<Option<u64>> = shown_pictures(r, row_thumbs)
        .into_iter()
        .map(|(p, fit)| match s.thumbs.get(&(p.path.clone(), fit)) {
            Some(Thumb::Shown { serial, .. }) => Some(*serial),
            _ => None,
        })
        .collect();
    let (width, scale) = match (thumbs.is_empty(), r.kind) {
        // A dense row's thumbnail is sized by the window's scale in either style, shown or not.
        (_, RowKind::Dense) if r.picture.is_some() => (0.0, scale),
        (true, _) => (0.0, 0.0),
        (false, _) => (page_width, scale),
    };
    let linked = match &s.linked {
        Some((k, notes)) if *k == r.key && sel == Some(r.key.as_str()) => {
            Some(notes.iter().map(|n| n.first_line.clone()).collect())
        }
        _ => None,
    };
    let candidates = match &s.candidates {
        Some((k, c)) if *k == r.key => match r.chips.get(*c) {
            Some((_, Resolved::Ambiguous(paths))) => Some((*c, paths.iter().map(|p| slash_path(p)).collect())),
            _ => None,
        },
        _ => None,
    };
    let controls = sel == Some(r.key.as_str()) && takes_actions(r);
    let tag_ink = if r.kind == RowKind::Block { s.tag_ink.clone() } else { Default::default() };
    // `pill_tags` reads the block's lines (and parses some), so not again for each redraw.
    let pills = match before {
        Some(b) if b.row == *r && b.look.controls == controls && b.look.tag_ink == tag_ink => b.look.pills.clone(),
        _ => pill_tags(r, &tag_ink, controls),
    };
    let (tag_runs, chip_runs) =
        if r.kind == RowKind::Block { chip_lines(r, &pills, page_width, controls) } else { Default::default() };
    Look { width, scale, thumbs, linked, candidates, controls, pills, tag_runs, chip_runs, tag_ink }
}

/// The indexes in `r.tags` that get pills, in order: on a block, all of them while it is the selected note block
/// (`controls`), else those it doesn't show inline (whatever the case, no tag of a line it draws styled in `ink`:
/// `styled`), so a tag only in front matter, past the lines shown or in a line drawn plain keeps its pill. On a row
/// that isn't a block (it draws no pills), all of them.
fn pill_tags(r: &Row, ink: &[String; 8], controls: bool) -> Vec<usize> {
    // The keys of the tags shown inline.
    let mut inline: Vec<String> = Vec::new();
    if !controls && r.kind == RowKind::Block && !r.tags.is_empty() {
        let keys: Vec<String> = r.tags.iter().map(|t| t.to_lowercase()).collect();
        for it in &r.items {
            let Item::Line(l) = it else { continue };
            // Only a line with a tag not yet found inline is asked whether it is drawn styled.
            let found: Vec<String> =
                tag_keys(&l.markup).into_iter().filter(|k| keys.contains(k) && !inline.contains(k)).collect();
            if !found.is_empty() && styled(l, ink).is_some() {
                inline.extend(found);
                if keys.iter().all(|k| inline.contains(k)) {
                    break;
                }
            }
        }
    }
    r.tags.iter().enumerate().filter(|(_, t)| !inline.contains(&t.to_lowercase())).map(|(i, _)| i).collect()
}

/// The lines a block's pills (`pills`, its tags': with its `controls`, each with a × and `+ tag` last), then its chips
/// ("← N" first), wrap onto in a block `width` wide (one line each while the width isn't known).
fn chip_lines(r: &Row, pills: &[usize], width: f32, controls: bool) -> (Lines, Lines) {
    let x = if controls { PILL_X_W } else { 0.0 };
    let add = controls.then(|| chip_w(ADD_PILL));
    let tags: Vec<f32> = pills.iter().map(|&k| chip_w(&pill(&r.tags[k])) + x).chain(add).collect();
    let tag_runs = wrap(&tags, width)
        .into_iter()
        .map(|(first, count)| match add {
            Some(_) if first + count == tags.len() => (first, count - 1, true),
            _ => (first, count, false),
        })
        .collect();
    let back = (r.back > 0).then(|| chip_w(&back_label(r.back)));
    let chips: Vec<f32> = back.into_iter().chain(r.chips.iter().map(|(link, to)| chip_w(&chip_label(link, to).1))).collect();
    let chip_runs = wrap(&chips, width)
        .into_iter()
        .map(|(first, count)| match (back.is_some(), first) {
            (true, 0) => (0, count - 1, true),
            (true, first) => (first - 1, count, false),
            (false, first) => (first, count, false),
        })
        .collect();
    (tag_runs, chip_runs)
}

/// The most a pill or chip labeled `label` takes.
fn chip_w(label: &str) -> f32 {
    label.chars().count() as f32 * CHIP_CHAR_W + CHIP_PAD
}

/// Greedy lines of items `widths` wide within `width` (all on one when it isn't known yet): each line's first item and
/// how many. One wider than a line has a line of its own.
fn wrap(widths: &[f32], width: f32) -> Vec<(usize, usize)> {
    let mut lines: Vec<(usize, usize)> = Vec::new();
    let mut used = 0.0;
    for (i, &w) in widths.iter().enumerate() {
        match lines.last_mut() {
            Some((_, n)) if width <= 0.0 || used + CHIP_GAP + w <= width => {
                *n += 1;
                used += CHIP_GAP + w;
            }
            _ => {
                lines.push((i, 1));
                used = w;
            }
        }
    }
    lines
}

/// A tag's pill: `#display`.
fn pill(tag: &str) -> String {
    format!("#{tag}")
}

/// The chip of the notes linking to a block.
fn back_label(n: u32) -> String {
    format!("← {n}")
}

/// A link chip's state (0 a note, 1 a page, 2 ambiguous, 3 unresolved) and label: the link's text, and for an
/// ambiguous one its count of matches.
fn chip_label(link: &RawLink, to: &Resolved) -> (i32, String) {
    match to {
        Resolved::Note(_) => (0, link.text.clone()),
        Resolved::Page(_) => (1, link.text.clone()),
        Resolved::Ambiguous(paths) => (2, format!("{} · {} matches", link.text, paths.len())),
        Resolved::Unresolved => (3, link.text.clone()),
    }
}

/// A line of pills or chips as the window takes it: a chip line starting with "← N" (`back`), a pill line ending with
/// `+ tag` (`add`).
fn run(first: usize, count: usize, back: bool, add: bool) -> BRun {
    let int = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    BRun { first: int(first), count: int(count), back, add }
}

/// A page row as the window draws it (`BRow`): its lines in their kinds (styled when they can be: `styled`), each
/// picture sized for the page (final before its thumbnail arrives) with its thumbnail when there is one, the tags that
/// get pills (`pill_tags`) as pills, its links as chips, and whether its note takes actions; a dense
/// row, how many pictures its note has and its first one's thumbnail (sized for a row; shown once it arrives).
fn to_slint(r: &Row, look: &Look, thumbs: &HashMap<ThumbKey, Thumb>) -> BRow {
    let shown = |p: &Picture, fit: Fit| match thumbs.get(&(p.path.clone(), fit)) {
        Some(Thumb::Shown { image, .. }) => Some(image.clone()),
        _ => None,
    };
    let lines: Vec<BLine> = r
        .items
        .iter()
        .map(|it| match it {
            Item::Line(l) => bline(l, &look.tag_ink),
            Item::Picture(p) => {
                let (w, h) = picture_size(p, look.width, look.scale);
                let image = shown(p, Fit::Page);
                let loaded = image.is_some();
                let text = p.label.as_str().into();
                BLine { kind: 6, depth: 0, text, image: image.unwrap_or_default(), loaded, w, h, ..Default::default() }
            }
        })
        .collect();
    // A block's first line, on one line (a line break in it a space): its row's accessible label.
    let label = lines.first().filter(|_| r.kind == RowKind::Block).map(|l| l.text.replace('\n', " ").into());
    let label = label.unwrap_or_default();
    let chips: Vec<BChip> = r
        .chips
        .iter()
        .enumerate()
        .map(|(k, (link, to))| {
            let (state, label) = chip_label(link, to);
            let candidates = match &look.candidates {
                Some((c, paths)) if *c == k => model_of(paths.iter().map(|p| p.as_str().into()).collect()),
                _ => ModelRc::default(),
            };
            BChip { label: label.into(), state, candidates }
        })
        .collect();
    let pills = look.pills.iter().map(|&k| &r.tags[k]);
    let (thumb, (thumb_w, thumb_h)) = match &r.picture {
        Some(p) => (shown(p, Fit::Row), row_thumb_size(p, look.scale)),
        None => (None, (0.0, 0.0)),
    };
    BRow {
        kind: r.kind as i32,
        key: r.key.as_str().into(),
        title: r.title.as_str().into(),
        meta: r.meta.as_str().into(),
        label,
        lines: model_of(lines),
        more_lines: i32::try_from(r.hidden_lines).unwrap_or(i32::MAX),
        first_bold: r.first_bold,
        alt: r.alt.as_str().into(),
        alt_meta: r.alt_meta.as_str().into(),
        pick: r.pick.unwrap_or(-1),
        front_matter: r.front_matter,
        tags: model_of(pills.clone().map(|t| tag_ref(&pill(t))).collect()),
        chips: model_of(chips),
        ocr_line: r.ocr_line.as_str().into(),
        back: i32::try_from(r.back).unwrap_or(i32::MAX),
        linked_from: model_of(look.linked.iter().flatten().map(|t| t.as_str().into()).collect()),
        dim: r.dim,
        left: r.left,
        pinned: r.pinned,
        pinnable: r.pinnable,
        actions: takes_actions(r),
        tag_names: model_of(pills.map(|t| t.as_str().into()).collect()),
        tag_indexes: model_of(look.pills.iter().map(|&k| i32::try_from(k).unwrap_or(i32::MAX)).collect()),
        expanded_links: look.linked.is_some(),
        tag_rows: model_of(look.tag_runs.iter().map(|&(first, n, add)| run(first, n, false, add)).collect()),
        chip_rows: model_of(look.chip_runs.iter().map(|&(first, n, back)| run(first, n, back, false)).collect()),
        pictures: i32::try_from(r.pictures).unwrap_or(i32::MAX),
        shots_only: r.shots_only,
        thumb_loaded: thumb.is_some(),
        thumb: thumb.unwrap_or_default(),
        thumb_w,
        thumb_h,
    }
}

/// `v` as a Slint model; empty, no model at all (so equal to a default one).
fn model_of<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    if v.is_empty() {
        ModelRc::default()
    } else {
        ModelRc::new(VecModel::from(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notrino_core::blocks::{Line, LineKind};

    /// A block of one line of `kind`, `#art`, its markup linking the tag `art`; the note is tagged `art`.
    fn art_block(kind: LineKind) -> Row {
        let mut r = Row::new(RowKind::Block, "n", "");
        r.tags = vec!["art".into()];
        let markup = r"[\#art](<notrino\-tag\:art>)".into();
        r.items = vec![Item::Line(Line { kind, text: "#art".into(), markup, src: Vec::new() })];
        r
    }

    /// A tag linked in a line the block draws plain (a code block's, though it has markup: `styled`) keeps its pill;
    /// linked in a paragraph, it has none.
    #[test]
    fn a_tag_linked_in_a_line_drawn_plain_keeps_its_pill() {
        let ink = <[String; 8]>::default();
        assert_eq!(pill_tags(&art_block(LineKind::Code), &ink, false), [0]);
        assert!(pill_tags(&art_block(LineKind::Paragraph), &ink, false).is_empty());
        assert_eq!(pill_tags(&art_block(LineKind::Paragraph), &ink, true), [0], "selected: every pill");
    }
}

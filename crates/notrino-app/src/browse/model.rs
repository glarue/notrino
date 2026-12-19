//! The page model: a page's rows and its selection, built from what the loader read. Pure: no Slint
//! and no files; the browse window only draws `rows()`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDate};
use notrino_core::blocks::{Line, LineKind};
use notrino_core::index::{DayDigest, DayKind, NoteSummary, PageCursor, PageNote, PageStats};
use notrino_core::links::{RawLink, Resolved};
use notrino_core::note::{append_markers, append_stamp, capture_day};
use notrino_core::projects::{Candidate, ProjectRule};

use super::conflicts::{self, conflict_rows, Picks, CONFLICTS};
use super::deleted::{deleted_rows, RECENTLY_DELETED};
use super::edit::{has_add_row, ADD_HERE, WRITE_ABOUT};
use super::loader::ConflictsData;
use super::nav::Page;
use crate::recently_deleted::DeletedItem;

/// Notes per load.
pub const CHUNK: usize = 150;
/// Notes mounted at once; the far chunk is dropped past it.
pub const MAX_LOADED: usize = 3 * CHUNK;
/// Lines of a block before "Show N more lines", as typed: each line of a paragraph one, a picture one (`first_lines`).
pub const BLOCK_LINES: usize = 30;
/// Lines of a pinned block before "Show N more lines", as `BLOCK_LINES` counts them.
pub const PIN_LINES: usize = 8;
pub const LINKED_ROWS: usize = 3;
pub const DIGEST_DAYS: usize = 7;
pub const DIGEST_LINES: usize = 3;
/// A Tag/App/Project page with more notes shows the six-month strip.
pub const STRIP_MIN_NOTES: u32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    Blocks,
    Rows,
}

/// A picture line, found and measured by the loader.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub path: PathBuf,
    /// The file's size; a file still in the cloud (`in_cloud`) is never read: `PLACEHOLDER_PX`.
    pub px: (u32, u32),
    /// The line's `|W`.
    pub stored_w: Option<u32>,
    pub label: String,
    /// Its file was still in the cloud when the page was read: it shows 4:3 (`PLACEHOLDER_PX`) until its thumbnail
    /// arrives, then at the thumbnail's size (`PageModel::size_placeholder`).
    pub in_cloud: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Line(Line),
    Picture(Picture),
}

/// A note as the loader read it: `items` are its body's (an appended note's, its section's).
#[derive(Clone, Debug)]
pub struct LoadedNote {
    pub page: PageNote,
    pub items: Vec<Item>,
    pub links: Vec<(RawLink, Resolved)>,
    /// Its first two items are its first paragraph, split after its first line, its title (`NoteBlocks::titled`):
    /// Find reads them as the one line they were.
    pub titled: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PageData {
    pub stats: PageStats,
    pub notes: Vec<LoadedNote>,
    pub has_older: bool,
    pub has_newer: bool,
    /// Not already in `notes`.
    pub linked_here: Vec<NoteSummary>,
    /// Day pages.
    pub added_later: Vec<LoadedNote>,
    /// Today.
    pub digest: Vec<DayDigest>,
    /// A page with an address: the notes pinned to it, oldest first (P43: a load from the top or a date jump; none for a
    /// chunk at either end). In no other part of the page.
    pub pinned: Vec<LoadedNote>,
    pub rebuilding: Option<(usize, usize)>,
    /// In the whole index (the first-run state).
    pub total_notes: u32,
    /// The tag's or app's display name, a project's name, a preview's candidate's; else the page's key.
    pub title: String,
    /// The Open Nōtrino shortcut, as shown.
    pub shortcut: String,
    /// A preview: the suggestion it is of (`None`: no note's title holds the name).
    pub candidate: Option<Candidate>,
    /// A Project page: its rule (`None`: no rule has its slug). A preview's reply carries only a rule, when a rule now
    /// matches its name (the window turns it into that project's page).
    pub rule: Option<ProjectRule>,
    /// A Project page: the file "Reveal rule file" shows (else the folder of rule files), found on the loader.
    pub rule_file: Option<PathBuf>,
    /// A Project page and a preview: the rule's apps by display name (a bundle no note has, by its id), sorted.
    pub apps: Vec<String>,
    /// The Conflicts page: what it lists.
    pub conflicts: ConflictsData,
    /// Recently Deleted: the notes waiting there, newest first.
    pub deleted: Vec<DeletedItem>,
}

/// The header's ⋯ menu's first items on a Project page (`PageModel::page_menu`), by their place.
pub const PROJECT_MENU: [&str; 2] = ["Reveal rule file", "Remove project"];
pub const MENU_REVEAL: usize = 0;
pub const MENU_REMOVE: usize = 1;
/// The header's ⋯ menu's first item on a Tag page, the same way.
pub const TAG_MENU: [&str; 1] = ["Rename tag…"];
pub const MENU_RENAME: usize = 0;
/// The header's ⋯ menu on Recently Deleted, the same way.
pub const DELETED_MENU: [&str; 1] = ["Empty Recently Deleted…"];
pub const MENU_EMPTY: usize = 0;

/// What an item of the header's ⋯ menu does (`PageModel::page_menu`; `page-menu-pick` sends its index there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageMenu {
    /// A Project page's: its rule file shown.
    Reveal,
    /// A Project page's: the project removed.
    RemoveProject,
    /// A Tag page's: the tag renamed in every note.
    RenameTag,
    /// Recently Deleted's: every note there moved to the Trash.
    EmptyDeleted,
    /// A tag added to every note the page lists.
    BulkAdd,
    /// A tag removed from every note the page lists.
    BulkRemove,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Month = 0,
    DayHead = 1,
    Block = 2,
    Dense = 3,
    Section = 4,
    LinkRow = 5,
    Digest = 6,
    ShowNewer = 7,
    More = 8,
    Empty = 9,
    Progress = 10,
    /// A preview's banner: `title` what would be on the page, `meta` the tag checkbox's label ("" without a tag).
    Banner = 11,
    /// "Write a note here" (`ADD_HERE`): picked, a note is written in its place.
    AddRow = 12,
    /// "Write about this page" (`WRITE_ABOUT`), first on a page with an address and no pinned note: picked, a note pinned
    /// to the page is written in its place.
    Ghost = 13,
    /// The Conflicts page (`conflicts::conflict_rows`): a note waiting for a choice, `meta` its sides' labels.
    ConflictNote = 14,
    /// Lines both sides have, collapsed.
    ConflictSame = 15,
    /// Lines that differ: `title` the left side's, `alt` the right side's, `meta` and `alt_meta` their labels, `pick`
    /// the side kept; `front_matter` when they're the two sides' front matter, which can't both be kept.
    ConflictRegion = 16,
    /// Save, `dim` until every region is picked.
    ConflictSave = 17,
    /// A duplicate of a note.
    Duplicate = 18,
    /// An automatic merge, `dim` once Undo can't put the note back.
    MergedItem = 19,
    /// Recently Deleted (`deleted::deleted_rows`): a note waiting there, `meta` where it's from, when it was deleted
    /// and the days it has left, `alt` its text, shown under it while it's selected.
    Deleted = 20,
}

impl RowKind {
    /// A row the selection lands on: a note's, the page's acting rows, on the Conflicts page each item to settle (a
    /// copy's note, a duplicate, a merge), never the parts of a copy's choice, and each note in Recently Deleted.
    fn selectable(self) -> bool {
        use RowKind::*;
        matches!(self, Block | Dense | LinkRow | Digest | ShowNewer | More | AddRow | Ghost | ConflictNote | Duplicate | MergedItem | Deleted)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    /// A note's id for Block/Dense/LinkRow; a stable synthetic key otherwise ("day:2026-11-05").
    pub key: String,
    pub title: String,
    pub meta: String,
    /// Lines and pictures, in the note's order.
    pub items: Vec<Item>,
    /// A block's lines past those it shows (`first_lines`): what "Show N more lines" says.
    pub hidden_lines: usize,
    pub first_bold: bool,
    pub tags: Vec<String>,
    pub chips: Vec<(RawLink, Resolved)>,
    pub ocr_line: String,
    pub back: u32,
    pub dim: bool,
    /// The note left the page (an edit took it off): it stays, drawn faint, until the next page.
    pub left: bool,
    /// A block of the page's pinned notes: first on the page, cut to `PIN_LINES`, with no day (it isn't the stream's).
    pub pinned: bool,
    /// A block the pin button can pin to the page or unpin (P45): a note the page lists (its stream, "Added later", its
    /// pins) on a page with an address; not one that left or is held, nor the one being edited.
    pub pinnable: bool,
    /// A dense row: how many pictures its note has, and the first of them (what its thumbnail shows), hidden or not.
    pub pictures: usize,
    /// A dense row: its note's pictures are all screenshots, so its fallback glyph is the camera, not the picture.
    pub shots_only: bool,
    pub picture: Option<Picture>,
    pub rel_path: Option<PathBuf>,
    pub day: Option<NaiveDate>,
    /// A conflict region: the right side's text (`title` holds the left side's).
    pub alt: String,
    /// A conflict region: the right side's label (`meta` holds the left side's).
    pub alt_meta: String,
    /// A conflict region: the side kept, 0 the left, 1 the right, 2 both; `None` until one is picked.
    pub pick: Option<i32>,
    /// A conflict region between the two sides' front matter: one side is kept, never both.
    pub front_matter: bool,
}

impl Row {
    pub fn new(kind: RowKind, key: impl Into<String>, title: impl Into<String>) -> Row {
        Row {
            kind,
            key: key.into(),
            title: title.into(),
            meta: String::new(),
            items: Vec::new(),
            hidden_lines: 0,
            first_bold: false,
            tags: Vec::new(),
            chips: Vec::new(),
            ocr_line: String::new(),
            back: 0,
            dim: false,
            left: false,
            pinned: false,
            pinnable: false,
            pictures: 0,
            shots_only: false,
            picture: None,
            rel_path: None,
            day: None,
            alt: String::new(),
            alt_meta: String::new(),
            pick: None,
            front_matter: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    /// The day group above (newer).
    PrevDay,
    NextDay,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub kind: String,
    pub title: String,
    pub meta: String,
    pub linked: String,
}

const KEY_BANNER: &str = "banner";
const KEY_PROGRESS: &str = "progress";
const KEY_NEWER: &str = "show-newer";
/// The "Linked here" section's row (the header's link scrolls to it).
pub const KEY_LINKED: &str = "section:linked";
const KEY_MORE: &str = "more:linked";
const KEY_EMPTY: &str = "empty";
/// The add row's.
pub const KEY_ADD: &str = "add";
/// The Ghost row's.
pub const KEY_GHOST: &str = "ghost";
const KEY_LATER: &str = "section:later";
const KEY_RECENT: &str = "section:recent";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// The page's pinned notes.
    Pinned,
    Stream,
    Later,
    /// A note the page keeps though its data no longer lists it (`PageModel::held`).
    Held,
}

/// A note the page keeps on show though the data it loaded no longer lists it: the note being edited, or one an edit
/// took off the page. It comes after the row it followed (`after`, its key), or first in the stream when that row is
/// gone.
#[derive(Clone, Debug)]
struct Held {
    note: LoadedNote,
    after: Option<String>,
}

/// What a row was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    Other,
    Note(Part, usize),
}

pub struct PageModel {
    density: Density,
    page: Page,
    today: NaiveDate,
    data: PageData,
    rows: Vec<Row>,
    /// Parallel to `rows`.
    src: Vec<Src>,
    sel: Option<String>,
    /// Blocks shown whole, and `KEY_MORE` once More was picked.
    expanded: HashSet<String>,
    /// The find query, lowercased.
    find: String,
    /// The rows matching `find`, once found (`matches`): cleared whenever the rows or the query change.
    found: RefCell<Option<Vec<usize>>>,
    /// The note being edited: its row is the editor's place, kept where it is and as it was through a reload.
    editing: Option<String>,
    /// The notes an edit took off the page (`replace_note`): kept, drawn faint, until the next page.
    left: HashSet<String>,
    held: Vec<Held>,
    /// The Conflicts page's region picks, kept through a reload.
    picks: Picks,
    /// The size each picture still in the cloud shows at once its thumbnail arrived (`size_placeholder`), by its file:
    /// kept through a reload, which lists it at `PLACEHOLDER_PX` again.
    cloud_sizes: HashMap<PathBuf, (u32, u32)>,
    /// The notes kept off every page, by key, though a page lists them: a delete (this window's or the panel's) waits
    /// for its Undo or is being committed (`hide`, until `unhide`, `trashed` or `trashed_unseen`).
    hidden: HashSet<String>,
    /// The notes whose delete is done (`trashed`), by key: kept off the page until a load no longer lists them.
    trashed: HashSet<String>,
    /// How many times the notes were read for matches (tests).
    #[cfg(any(test, feature = "test-support"))]
    scans: std::cell::Cell<usize>,
}

impl PageModel {
    pub fn new(density: Density) -> Self {
        PageModel {
            density,
            page: Page::Today,
            today: NaiveDate::default(),
            data: PageData::default(),
            rows: Vec::new(),
            src: Vec::new(),
            sel: None,
            expanded: HashSet::new(),
            find: String::new(),
            found: RefCell::new(None),
            editing: None,
            left: HashSet::new(),
            held: Vec::new(),
            picks: Picks::new(),
            cloud_sizes: HashMap::new(),
            hidden: HashSet::new(),
            trashed: HashSet::new(),
            #[cfg(any(test, feature = "test-support"))]
            scans: Default::default(),
        }
    }

    /// A new model in `density`, for a fresh show: the notes kept off every page stay off (`hide`, `trashed`), as a
    /// delete outlives the window (the panel's, or one whose commit is still out).
    pub fn fresh(&self, density: Density) -> PageModel {
        PageModel { hidden: self.hidden.clone(), trashed: self.trashed.clone(), ..PageModel::new(density) }
    }

    /// A new page: no selection, nothing expanded, nothing edited, nothing that left the last one, and nothing picked.
    /// The notes hidden stay hidden.
    pub fn set_page(&mut self, page: Page, data: PageData, today: NaiveDate) {
        self.page = page;
        self.sel = None;
        self.expanded.clear();
        self.find.clear();
        self.editing = None;
        self.left.clear();
        self.held.clear();
        self.picks.clear();
        self.refresh(data, today);
    }

    /// The same page, reloaded: the selection and expansions are kept by key. The note being edited stays where it is,
    /// as it was (the editor shows its text), and so does each note that left the page, though `data` lacks them. A
    /// copy's picks are kept while its choice is the same (`conflicts::keep_picks`). A note trashed that `data` no
    /// longer lists is hidden no more.
    pub fn refresh(&mut self, data: PageData, today: NaiveDate) {
        let kept = self.kept();
        conflicts::keep_picks(&mut self.picks, &self.data.conflicts, &data.conflicts);
        self.data = data;
        self.today = today;
        if !self.trashed.is_empty() {
            let d = &self.data;
            let notes = d.notes.iter().chain(&d.added_later).chain(&d.pinned).map(|n| n.page.note.id);
            let ids = notes.chain(d.linked_here.iter().map(|n| n.id));
            let listed: HashSet<String> = ids.map(|id| id.to_string()).collect();
            self.trashed.retain(|k| listed.contains(k));
        }
        self.settle_kept(kept, true);
        self.rebuild();
        let rows = &self.rows;
        self.left.retain(|k| rows.iter().any(|r| r.key == *k));
    }

    /// The notes to keep (`kept`, read before the page's notes changed) as the notes now stand: each one they no longer
    /// list is held where it was; one they list shows from them alone, the note being edited with its own `LoadedNote`
    /// as it was (the editor shows its text). `reloaded` (the page was read again): a note that left and is listed again
    /// is back on the page.
    fn settle_kept(&mut self, kept: Vec<(LoadedNote, Option<String>)>, reloaded: bool) {
        self.held.clear();
        for (note, after) in kept {
            let key = note.page.note.id.to_string();
            let editing = self.editing.as_deref() == Some(key.as_str());
            match self.listed_mut(note.page.note.id) {
                Some(n) => {
                    if editing {
                        *n = note;
                    }
                    if reloaded {
                        self.left.remove(&key);
                    }
                }
                None => self.held.push(Held { note, after }),
            }
        }
    }

    /// The notes to keep through a reload (the one being edited, those that left), as on show, each with the key of the
    /// row before it.
    fn kept(&self) -> Vec<(LoadedNote, Option<String>)> {
        (0..self.rows.len())
            .filter(|&i| {
                let k = &self.rows[i].key;
                self.editing.as_ref() == Some(k) || self.left.contains(k)
            })
            .filter_map(|i| Some((self.note_at(i)?.clone(), i.checked_sub(1).map(|j| self.rows[j].key.clone()))))
            .collect()
    }

    /// The note with `id` among the notes the page holds (its stream, "Added later", pinned, and those it keeps).
    fn listed_mut(&mut self, id: ulid::Ulid) -> Option<&mut LoadedNote> {
        let d = &mut self.data;
        d.notes.iter_mut().chain(&mut d.added_later).chain(&mut d.pinned).find(|n| n.page.note.id == id)
    }

    /// `note` as a save left it, read again for this page (`on_page`: it still belongs here). A note the page holds is
    /// swapped where it is, and marked as having left when it no longer belongs (`left`, until the next page). One it
    /// doesn't hold comes where the page would list it: pinned to the page, among the pinned notes by `created`; written
    /// after the Day page it links to, first under "Added later"; else first in the stream, when the stream starts at
    /// the newest notes (and the page counts it). Otherwise it is dropped.
    pub fn replace_note(&mut self, note: LoadedNote, on_page: bool) {
        let id = note.page.note.id;
        let key = id.to_string();
        let held = self.held.iter_mut().map(|h| &mut h.note).find(|n| n.page.note.id == id);
        let slot = match held {
            Some(n) => Some(n),
            None => self.listed_mut(id),
        };
        match slot {
            Some(n) => {
                *n = note;
                if on_page {
                    self.left.remove(&key);
                } else {
                    self.left.insert(key);
                }
            }
            None if on_page => self.insert(note),
            None => return,
        }
        self.rebuild();
    }

    /// `note`, which the page doesn't list (a copy kept from the note being edited, a note made anew from it), kept in
    /// the place of row `at` (just before it), as having left the page: until the next page.
    pub fn hold_left(&mut self, note: LoadedNote, at: &str) {
        let key = note.page.note.id.to_string();
        if self.index_of(&key).is_some() {
            return self.replace_note(note, false);
        }
        let after = self.index_of(at).and_then(|i| i.checked_sub(1)).map(|j| self.rows[j].key.clone());
        self.held.push(Held { note, after });
        self.left.insert(key);
        self.rebuild();
    }

    /// A note new to the page, where the page would list it (`replace_note`).
    fn insert(&mut self, note: LoadedNote) {
        let pinned = self.page.uri(self.today).is_some_and(|u| note.page.pins.contains(&u.to_uri()));
        let d = &mut self.data;
        if pinned {
            let order = |n: &LoadedNote| (n.page.note.created, n.page.note.id);
            let at = d.pinned.partition_point(|p| order(p) < order(&note));
            d.pinned.insert(at, note);
        } else if matches!(self.page, Page::Day(day) if note.page.day != day) {
            d.added_later.insert(0, note);
        } else if !d.has_newer {
            d.notes.insert(0, note);
            d.stats.count += 1;
        }
    }

    /// The note with `key` is being edited (`None`: none is): its row is a block whatever the density, and a reload
    /// keeps it where it is. The add row, the Ghost and the first run's row, written in, stay while they are: one the
    /// editor leaves is shown or not as the page would be.
    pub fn set_editing(&mut self, key: Option<&str>) {
        let old = std::mem::replace(&mut self.editing, key.map(str::to_owned));
        if old == self.editing {
            return;
        }
        let stand_in = |k: &Option<String>| matches!(k.as_deref(), Some(KEY_ADD | KEY_GHOST | KEY_EMPTY));
        if stand_in(&old) || stand_in(&self.editing) {
            return self.rebuild();
        }
        for k in [old, self.editing.clone()].into_iter().flatten() {
            self.rebuild_row(&k);
        }
    }

    /// The note being edited, by key.
    pub fn editing(&self) -> Option<&str> {
        self.editing.as_deref()
    }

    /// The row of the note being edited.
    pub fn editing_index(&self) -> Option<usize> {
        self.index_of(self.editing.as_deref()?)
    }

    /// The note `key` goes off every page (its delete waits for its Undo): its row, and a day head or month left with
    /// no note under it.
    pub fn hide(&mut self, key: &str) {
        if self.hidden.insert(key.to_owned()) {
            self.rebuild();
        }
    }

    /// The note `key` shows again (its delete undone, or kept).
    pub fn unhide(&mut self, key: &str) {
        if self.hidden.remove(key) | self.trashed.remove(key) {
            self.rebuild();
        }
    }

    /// The delete of the note `key`, hidden, is done: it stays off the page until a load no longer lists it.
    pub fn trashed(&mut self, key: &str) {
        if self.hidden.remove(key) {
            self.trashed.insert(key.to_owned());
        }
    }

    /// The delete of the note `key` is done while no page shows (the window is hidden, or hiding): it is kept off no
    /// more. Nothing on show could flash back, the next show's load no longer lists it, and a note put back since shows
    /// again. The rows are left as they are: the next show builds its own (`fresh`).
    pub fn trashed_unseen(&mut self, key: &str) {
        self.hidden.remove(key);
        self.trashed.remove(key);
    }

    /// The note with `id` is kept off the page (`hide`, `trashed`).
    fn hides(&self, id: ulid::Ulid) -> bool {
        if self.hidden.is_empty() && self.trashed.is_empty() {
            return false;
        }
        let key = id.to_string();
        self.hidden.contains(&key) || self.trashed.contains(&key)
    }

    /// The note row `key` shows, as the loader read it.
    pub fn note(&self, key: &str) -> Option<&LoadedNote> {
        self.note_at(self.index_of(key)?)
    }

    /// Past `MAX_LOADED`, the newest notes are dropped (but the one being edited, and those that left, which are kept
    /// where they were). A note the page kept that the chunk lists shows once.
    pub fn append_older(&mut self, notes: Vec<LoadedNote>, has_older: bool) {
        let kept = self.kept();
        self.data.notes.extend(notes);
        self.data.has_older = has_older;
        let over = self.data.notes.len().saturating_sub(MAX_LOADED);
        if over > 0 {
            self.data.notes.drain(..over);
            self.data.has_newer = true;
        }
        self.settle_kept(kept, false);
        self.rebuild();
    }

    /// Past `MAX_LOADED`, the oldest notes are dropped (but the one being edited, and those that left, which are kept
    /// where they were). A note the page kept that the chunk lists shows once.
    pub fn prepend_newer(&mut self, mut notes: Vec<LoadedNote>, has_newer: bool) {
        let kept = self.kept();
        notes.append(&mut self.data.notes);
        self.data.notes = notes;
        self.data.has_newer = has_newer;
        if self.data.notes.len() > MAX_LOADED {
            self.data.notes.truncate(MAX_LOADED);
            self.data.has_older = true;
        }
        self.settle_kept(kept, false);
        self.rebuild();
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn stats(&self) -> &PageStats {
        &self.data.stats
    }

    /// Notes older than the oldest loaded one exist.
    pub fn has_older(&self) -> bool {
        self.data.has_older
    }

    /// Notes newer than the newest loaded one exist (the page shows "Show newer").
    pub fn has_newer(&self) -> bool {
        self.data.has_newer
    }

    /// The stream's notes loaded (`MAX_LOADED` at most).
    pub fn loaded(&self) -> usize {
        self.data.notes.len()
    }

    pub fn header(&self) -> Header {
        let (kind, title) = match &self.page {
            Page::Today => ("Today", self.day_title(self.today)),
            Page::Day(d) => ("Day", self.day_title(*d)),
            Page::Tag(k) => ("Tag", format!("#{}", self.display(k))),
            Page::Untagged => ("Tag", "Untagged".to_owned()),
            Page::App(k) => ("App", self.display(k)),
            Page::Project(k) | Page::Suggested(k) => ("Project", self.display(k)),
            Page::Search(q) => ("Search", q.clone()),
            // No notes to count: only its name.
            Page::Conflicts => return Header { title: CONFLICTS.into(), ..Default::default() },
            Page::Deleted => return Header { title: RECENTLY_DELETED.into(), ..Default::default() },
        };
        let s = &self.data.stats;
        let mut meta = if s.count == 0 {
            "No notes".to_owned()
        } else {
            count_label(s.count)
        };
        if let (Some(first), Some(last)) = (s.first, s.last) {
            if first != last {
                meta = format!("{meta} · {}", range(first, last));
            }
        }
        // A project's apps (and a preview's): its blocks don't name them (spec §8).
        if !self.data.apps.is_empty() {
            meta = format!("{meta} · {}", self.data.apps.join(", "));
        }
        let linked = match self.linked().len() {
            0 => String::new(),
            n => format!("{n} linked here"),
        };
        Header {
            kind: kind.into(),
            title,
            meta,
            linked,
        }
    }

    /// The suggestion a preview is of (none on any other page).
    pub fn candidate(&self) -> Option<&Candidate> {
        self.data.candidate.as_ref().filter(|_| matches!(self.page, Page::Suggested(_)))
    }

    /// A Project page's rule, when one has its slug (none on any other page).
    pub fn rule(&self) -> Option<&ProjectRule> {
        self.data.rule.as_ref().filter(|_| matches!(self.page, Page::Project(_)))
    }

    /// A Tag page's tag as the index shows it (none on any other page, nor before it is known).
    pub fn tag_display(&self) -> Option<&str> {
        Some(self.data.title.as_str()).filter(|t| matches!(self.page, Page::Tag(_)) && !t.is_empty())
    }

    /// The row a note added on this page is written in (`BrowseCtl::add_here`): the add row; in the first run, the empty
    /// state (its button is the add). None on a page with neither.
    pub fn add_place(&self) -> Option<&'static str> {
        let place = if self.first_run() { KEY_EMPTY } else { KEY_ADD };
        self.index_of(place).map(|_| place)
    }

    /// What "Reveal rule file" shows on a Project page.
    pub fn rule_file(&self) -> Option<&Path> {
        self.data.rule_file.as_deref().filter(|_| self.rule().is_some())
    }

    /// The header's ⋯ menu, each item with what it does: on a Project page whose rule loaded, `PROJECT_MENU`; on a Tag
    /// page, `TAG_MENU`; on Recently Deleted while it lists a note, `DELETED_MENU`. Then, while the page lists a note,
    /// "Add tag to all N…" and "Remove tag from all N…" on a Search, Tag, App, Project or Day page, and the add alone on
    /// Untagged (its notes have no tag to remove), N being the page's whole count, not the rows loaded. None on any
    /// other page.
    pub fn page_menu(&self) -> Vec<(PageMenu, String)> {
        let first: &[(PageMenu, &str)] = if self.rule().is_some() {
            &[(PageMenu::Reveal, PROJECT_MENU[MENU_REVEAL]), (PageMenu::RemoveProject, PROJECT_MENU[MENU_REMOVE])]
        } else if matches!(self.page, Page::Tag(_)) {
            &[(PageMenu::RenameTag, TAG_MENU[MENU_RENAME])]
        } else if self.page == Page::Deleted && !self.data.deleted.is_empty() {
            &[(PageMenu::EmptyDeleted, DELETED_MENU[MENU_EMPTY])]
        } else {
            &[]
        };
        let mut items: Vec<(PageMenu, String)> = first.iter().map(|&(k, l)| (k, l.to_owned())).collect();
        let n = self.data.stats.count;
        let (add, remove) = match self.page {
            Page::Search(_) | Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Day(_) => (true, true),
            Page::Untagged => (true, false),
            _ => (false, false),
        };
        if n > 0 && add {
            items.push((PageMenu::BulkAdd, format!("Add tag to all {n}…")));
        }
        if n > 0 && remove {
            items.push((PageMenu::BulkRemove, format!("Remove tag from all {n}…")));
        }
        items
    }

    /// Selects the row with `key` when it is selectable; otherwise clears the selection.
    pub fn select(&mut self, key: Option<&str>) {
        let new = key
            .and_then(|k| self.index_of(k))
            .filter(|&i| self.rows[i].kind.selectable())
            .map(|i| self.rows[i].key.clone());
        if new == self.sel {
            return;
        }
        let old = std::mem::replace(&mut self.sel, new.clone());
        if self.density == Density::Rows {
            // The selected note is the one block: swap it in place.
            for k in [old, new].into_iter().flatten() {
                self.rebuild_row(&k);
            }
        }
    }

    pub fn selected(&self) -> Option<&Row> {
        self.sel_index().map(|i| &self.rows[i])
    }

    pub fn sel_index(&self) -> Option<usize> {
        self.index_of(self.sel.as_deref()?)
    }

    /// Moves the selection; returns its new row index, or `None` when there is nowhere to go (the
    /// selection stays).
    pub fn move_sel(&mut self, m: Move) -> Option<usize> {
        let to = self.move_target(m)?;
        let key = self.rows[to].key.clone();
        self.select(Some(&key));
        Some(to)
    }

    /// The row `move_sel(m)` would select; `None` when there is nowhere to go.
    pub fn move_target(&self, m: Move) -> Option<usize> {
        let rows = &self.rows;
        let n = rows.len();
        let cur = self.sel_index();
        let pick = |j: &usize| rows[*j].kind.selectable();
        let dated = |j: &usize| pick(j) && rows[*j].day.is_some();
        match (m, cur) {
            (Move::Down, None) => (0..n).find(pick),
            (Move::Down, Some(c)) => (c + 1..n).find(pick),
            (Move::Up, None) => (0..n).rev().find(pick),
            (Move::Up, Some(c)) => (0..c).rev().find(pick),
            (Move::NextDay, None) => (0..n).find(dated),
            (Move::NextDay, Some(c)) => {
                (c + 1..n).find(|j| dated(j) && rows[*j].day != rows[c].day)
            }
            (Move::PrevDay, None) => (0..n).rev().find(dated).map(|j| self.group_start(j)),
            (Move::PrevDay, Some(c)) => (0..c)
                .rev()
                .find(|j| dated(j) && rows[*j].day != rows[c].day)
                .map(|j| self.group_start(j)),
        }
    }

    /// What the Conflicts page lists, and its picks.
    pub fn conflicts(&self) -> (&ConflictsData, &Picks) {
        (&self.data.conflicts, &self.picks)
    }

    /// What Recently Deleted lists.
    pub fn deleted(&self) -> &[DeletedItem] {
        &self.data.deleted
    }

    /// Picks `button` for the Conflicts page's region row `key` (`conflicts::pick`): its rows are built again.
    pub fn set_pick(&mut self, key: &str, button: i32) {
        if conflicts::pick(&self.data.conflicts, &mut self.picks, key, button) {
            self.rebuild();
        }
    }

    /// Drops the picks of each copy of `note` the Conflicts page lists: its rows are built again.
    pub fn clear_picks(&mut self, note: &Path) {
        conflicts::clear_picks(&mut self.picks, &self.data.conflicts, note);
        self.rebuild();
    }

    /// Lifts a block's cut; for the More row, lists every note linking here.
    pub fn expand(&mut self, key: &str) {
        if !self.expanded.insert(key.to_owned()) {
            return;
        }
        if key != KEY_MORE {
            self.rebuild_row(key);
            return;
        }
        let at = self.index_of(KEY_MORE);
        let picked = self.sel.as_deref() == Some(KEY_MORE);
        self.rebuild();
        if let (true, Some(i)) = (picked, at) {
            // The selection stays at More's place, on the row that took it.
            let k = self.rows.get(i).map(|r| r.key.clone());
            self.select(k.as_deref());
        }
    }

    pub fn set_density(&mut self, d: Density) {
        self.density = d;
        self.rebuild();
    }

    pub fn oldest_cursor(&self) -> Option<PageCursor> {
        self.data.notes.last().map(|n| n.page.cursor())
    }

    pub fn newest_cursor(&self) -> Option<PageCursor> {
        self.data.notes.first().map(|n| n.page.cursor())
    }

    /// Sets the query (case-insensitive); returns how many rows match.
    pub fn find(&mut self, query: &str) -> usize {
        let query = query.to_lowercase();
        if query != self.find {
            self.find = query;
            *self.found.get_mut() = None;
        }
        self.matches().len()
    }

    /// Selects the next or previous matching row, wrapping, and shows a match that is in a hidden line.
    /// Returns (this match, from 1, of how many).
    pub fn find_step(&mut self, forward: bool) -> Option<(usize, usize)> {
        let m = self.matches();
        let last = m.len().checked_sub(1)?;
        let pos = match (forward, self.sel_index()) {
            (true, None) => 0,
            (true, Some(c)) => m.iter().position(|&i| i > c).unwrap_or(0),
            (false, None) => last,
            (false, Some(c)) => m.iter().rposition(|&i| i < c).unwrap_or(last),
        };
        let at = m[pos];
        let key = self.rows[at].key.clone();
        self.select(Some(&key));
        let titled = self.note_at(at).is_some_and(|n| n.titled);
        let r = &self.rows[at];
        if r.hidden_lines > 0 && !block_says(r, titled, &self.find) {
            self.expand(&key);
        }
        Some((pos + 1, m.len()))
    }

    /// Where the selection is among the rows matching the find query: its place (from 1; 0 when the selected row
    /// isn't one), and how many there are.
    pub fn find_place(&self) -> (usize, usize) {
        let m = self.matches();
        let at = self.sel_index().and_then(|c| m.iter().position(|&i| i == c)).map_or(0, |p| p + 1);
        (at, m.len())
    }

    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.key == key)
    }

    /// That note's first picture, hidden or not.
    pub fn first_picture(&self, key: &str) -> Option<&Picture> {
        first_picture(self.note_at(self.index_of(key)?)?)
    }

    /// That note's pictures in body order, hidden or not (what the viewer steps through); none for a row that is no
    /// note.
    pub fn pictures_of(&self, key: &str) -> Vec<&Picture> {
        let Some(n) = self.index_of(key).and_then(|i| self.note_at(i)) else { return Vec::new() };
        n.items
            .iter()
            .filter_map(|it| match it {
                Item::Picture(p) => Some(p),
                Item::Line(_) => None,
            })
            .collect()
    }

    /// Adds, updates or removes the Progress row in place: first, under a preview's banner. An Empty
    /// row goes with the first: a page being rebuilt never says it is empty; nor offers the add row or
    /// the Ghost while it has no notes. The row a note is being written in stays.
    pub fn set_rebuilding(&mut self, p: Option<(usize, usize)>) {
        self.data.rebuilding = p;
        let at = usize::from(self.rows.first().is_some_and(|r| r.kind == RowKind::Banner));
        let shown = self
            .rows
            .get(at)
            .is_some_and(|r| r.kind == RowKind::Progress);
        match (p, shown) {
            (Some(p), true) => self.rows[at].title = progress_title(p),
            (Some(p), false) => {
                *self.found.get_mut() = None;
                let empty = self.data.notes.is_empty();
                let goes = |r: &Row| match r.kind {
                    RowKind::Empty => true,
                    RowKind::AddRow | RowKind::Ghost => empty,
                    _ => false,
                };
                while let Some(i) = self
                    .rows
                    .iter()
                    .position(|r| goes(r) && self.editing.as_deref() != Some(r.key.as_str()))
                {
                    self.rows.remove(i);
                    self.src.remove(i);
                }
                self.rows.insert(
                    at,
                    Row::new(RowKind::Progress, KEY_PROGRESS, progress_title(p)),
                );
                self.src.insert(at, Src::Other);
            }
            (None, true) => {
                *self.found.get_mut() = None;
                self.rows.remove(at);
                self.src.remove(at);
            }
            (None, false) => {}
        }
    }

    // Building rows.

    fn rebuild(&mut self) {
        match self.page {
            Page::Conflicts => return self.rebuild_listed(conflict_rows(&self.data.conflicts, &self.picks, self.today)),
            Page::Deleted => return self.rebuild_listed(deleted_rows(&self.data.deleted, self.today)),
            _ => {}
        }
        let mut out: Vec<(Row, Src)> = Vec::new();
        if let Some(b) = self.banner() {
            out.push((b, Src::Other));
        }
        if let Some(p) = self.data.rebuilding {
            out.push((
                Row::new(RowKind::Progress, KEY_PROGRESS, progress_title(p)),
                Src::Other,
            ));
        }
        self.push_pins(&mut out);
        self.push_linked(&mut out);
        if self.data.has_newer {
            out.push((
                Row::new(RowKind::ShowNewer, KEY_NEWER, "Show newer"),
                Src::Other,
            ));
        }
        let add = self
            .add_row()
            .then(|| (Row::new(RowKind::AddRow, KEY_ADD, ADD_HERE), Src::Other));
        if self.data.notes.iter().any(|n| !self.hides(n.page.note.id)) {
            // The first run's row, written in as notes arrive: it keeps the editor.
            if self.editing.as_deref() == Some(KEY_EMPTY) {
                out.push((self.empty_row(), Src::Other));
            }
            out.extend(add);
            self.push_stream(&mut out);
        } else {
            // A page whose notes are all pinned isn't empty: no "Nothing here" under its pins.
            let empty = self.data.rebuilding.is_none() && self.data.pinned.iter().all(|n| self.hides(n.page.note.id));
            if empty || self.editing.as_deref() == Some(KEY_EMPTY) {
                out.push((self.empty_row(), Src::Other));
            }
            out.extend(add);
        }
        let later: Vec<usize> =
            (0..self.data.added_later.len()).filter(|&i| !self.hides(self.data.added_later[i].page.note.id)).collect();
        if !later.is_empty() {
            out.push((
                Row::new(RowKind::Section, KEY_LATER, "Added later"),
                Src::Other,
            ));
            for i in later {
                out.push((self.note_row(Part::Later, i), Src::Note(Part::Later, i)));
            }
        }
        if !self.data.digest.is_empty() {
            out.push((
                Row::new(RowKind::Section, KEY_RECENT, "Recent days"),
                Src::Other,
            ));
            for g in &self.data.digest {
                out.push((self.digest_row(g), Src::Other));
            }
        }
        self.put_held(&mut out);
        (self.rows, self.src) = out.into_iter().unzip();
        *self.found.get_mut() = None;
        if self.sel_index().is_none() {
            self.sel = None;
        }
    }

    /// A page that lists items rather than notes (the Conflicts page's `conflict_rows`, Recently Deleted's
    /// `deleted_rows`): `listed`, under the Progress row while the index is rebuilt. With nothing listed, its empty
    /// state; but a page being rebuilt never says it is empty.
    fn rebuild_listed(&mut self, listed: Vec<Row>) {
        let progress = self.data.rebuilding.map(|p| Row::new(RowKind::Progress, KEY_PROGRESS, progress_title(p)));
        let empty = (listed.is_empty() && progress.is_none()).then(|| self.empty_row());
        self.rows = progress.into_iter().chain(listed).chain(empty).collect();
        self.src = vec![Src::Other; self.rows.len()];
        *self.found.get_mut() = None;
        if self.sel_index().is_none() {
            self.sel = None;
        }
    }

    /// The notes the page keeps (`held`) into `out`, in order: each after the row it followed (and the notes kept there
    /// before it), or first in the stream (before its first note, or its empty state; past the pins; with neither,
    /// just past the add row) when that row is gone.
    fn put_held(&self, out: &mut Vec<(Row, Src)>) {
        let held_at = |out: &[(Row, Src)], i: usize| matches!(out.get(i), Some((_, Src::Note(Part::Held, _))));
        let streamed = |r: &Row, s: &Src| match s {
            Src::Note(part, _) => *part != Part::Pinned,
            Src::Other => r.kind == RowKind::Empty,
        };
        let stream_start = |out: &[(Row, Src)]| {
            let past_add = || out.iter().position(|(r, _)| r.kind == RowKind::AddRow).map(|p| p + 1);
            out.iter().position(|(r, s)| streamed(r, s)).or_else(past_add).unwrap_or(out.len())
        };
        for (i, h) in self.held.iter().enumerate().filter(|(_, h)| !self.hides(h.note.page.note.id)) {
            let after = h.after.as_deref().and_then(|k| out.iter().position(|(r, _)| r.key == k));
            let mut at = match after {
                Some(p) => p + 1,
                None => stream_start(out),
            };
            while after.is_some() && held_at(out, at) {
                at += 1;
            }
            out.insert(at, (self.note_row(Part::Held, i), Src::Note(Part::Held, i)));
        }
    }

    fn rebuild_row(&mut self, key: &str) {
        if let Some(i) = self.index_of(key) {
            if let Src::Note(part, j) = self.src[i] {
                self.rows[i] = self.note_row(part, j);
                *self.found.get_mut() = None;
            }
        }
    }

    /// Indexes into `linked_here` of the notes not shown on the page already.
    fn linked(&self) -> Vec<usize> {
        let shown: HashSet<_> = self
            .data
            .notes
            .iter()
            .chain(&self.data.added_later)
            .chain(&self.data.pinned)
            .chain(self.held.iter().map(|h| &h.note))
            .map(|n| n.page.note.id)
            .collect();
        (0..self.data.linked_here.len())
            .filter(|&i| !shown.contains(&self.data.linked_here[i].id) && !self.hides(self.data.linked_here[i].id))
            .collect()
    }

    /// The page's pinned notes, each a block; with none, the Ghost (`ghost_row`). Only on a page with an address.
    fn push_pins(&self, out: &mut Vec<(Row, Src)>) {
        if self.page.uri(self.today).is_none() {
            return;
        }
        for i in (0..self.data.pinned.len()).filter(|&i| !self.hides(self.data.pinned[i].page.note.id)) {
            out.push((self.note_row(Part::Pinned, i), Src::Note(Part::Pinned, i)));
        }
        if self.ghost_row() {
            out.push((Row::new(RowKind::Ghost, KEY_GHOST, WRITE_ABOUT), Src::Other));
        }
    }

    fn push_linked(&self, out: &mut Vec<(Row, Src)>) {
        let linked = self.linked();
        if linked.is_empty() {
            return;
        }
        out.push((
            Row::new(RowKind::Section, KEY_LINKED, "Linked here"),
            Src::Other,
        ));
        let shown = if self.expanded.contains(KEY_MORE) {
            linked.len()
        } else {
            linked.len().min(LINKED_ROWS)
        };
        for &i in &linked[..shown] {
            let s = &self.data.linked_here[i];
            let mut r = Row::new(RowKind::LinkRow, s.id.to_string(), s.first_line.clone());
            r.meta = self.short_date(capture_day(&s.created));
            r.tags = s.tags.clone();
            r.rel_path = Some(s.rel_path.clone());
            out.push((r, Src::Other));
        }
        if shown < linked.len() {
            out.push((
                Row::new(
                    RowKind::More,
                    KEY_MORE,
                    format!("{} more", linked.len() - shown),
                ),
                Src::Other,
            ));
        }
    }

    /// The stream's notes, but those hidden; on a page grouped by day, under their day heads (and months, when they
    /// span more than one), each counting the notes it shows.
    fn push_stream(&self, out: &mut Vec<(Row, Src)>) {
        let all = &self.data.notes;
        let shown: Vec<usize> = (0..all.len()).filter(|&j| !self.hides(all[j].page.note.id)).collect();
        let day_of = |k: usize| all[shown[k]].page.day;
        let grouped = !matches!(self.page, Page::Today | Page::Day(_) | Page::Search(_) | Page::Conflicts | Page::Deleted);
        let month = |d: NaiveDate| (d.year(), d.month());
        let months = grouped && (0..shown.len()).any(|k| month(day_of(k)) != month(day_of(0)));
        let mut i = 0;
        while i < shown.len() {
            let day = day_of(i);
            let end = i + (i..shown.len()).take_while(|&k| day_of(k) == day).count();
            if grouped {
                if months && (i == 0 || month(day_of(i - 1)) != month(day)) {
                    let key = format!("month:{}", day.format("%Y-%m"));
                    out.push((
                        Row::new(RowKind::Month, key, day.format("%B %Y").to_string()),
                        Src::Other,
                    ));
                }
                let mut head =
                    Row::new(RowKind::DayHead, format!("day:{day}"), self.day_title(day));
                head.meta = count_label((end - i) as u32);
                head.day = Some(day);
                out.push((head, Src::Other));
            }
            for &j in &shown[i..end] {
                out.push((self.note_row(Part::Stream, j), Src::Note(Part::Stream, j)));
            }
            i = end;
        }
    }

    fn note_row(&self, part: Part, i: usize) -> Row {
        let n = match part {
            Part::Pinned => &self.data.pinned[i],
            Part::Stream => &self.data.notes[i],
            Part::Later => &self.data.added_later[i],
            Part::Held => &self.held[i].note,
        };
        let p = &n.page;
        let mut r = Row::new(RowKind::Block, p.note.id.to_string(), self.when(p));
        r.tags = p.note.tags.clone();
        r.back = p.backlinks;
        r.rel_path = Some(p.note.rel_path.clone());
        r.pinned = part == Part::Pinned;
        // A pinned block is the page's own text, not one of its stream's days.
        r.day = Some(p.day).filter(|_| !r.pinned);
        r.left = self.left.contains(&r.key);
        let edited = self.editing.as_deref() == Some(r.key.as_str());
        r.pinnable = self.page.uri(self.today).is_some() && part != Part::Held && !r.left && !edited;
        let shot_only = shot_only(n);
        let app = p.app.as_deref().filter(|_| !self.page_names_app());
        let added = match p.kind {
            DayKind::Appended => format!("added to {}", p.note.first_line),
            DayKind::Created => String::new(),
        };
        // A note still in the cloud has no text here yet: it shows its title (its file's name), and that it's on its
        // way.
        let downloading = if p.note.downloading { crate::fetch::DOWNLOADING } else { "" };

        // The note selected, or being edited, is the one block; a pinned one is always a block.
        let block = r.pinned || [self.sel.as_deref(), self.editing.as_deref()].contains(&Some(r.key.as_str()));
        if self.density == Density::Rows && !block {
            r.kind = RowKind::Dense;
            let tags = r
                .tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ");
            r.meta = join([r.title.as_str(), downloading, &added, &tags, app.unwrap_or("")]);
            r.title = if shot_only && p.ocr_first.is_empty() {
                first_picture(n)
                    .map(|pic| pic.label.clone())
                    .unwrap_or_default()
            } else if shot_only {
                p.ocr_first.clone()
            } else {
                match n.items.iter().find_map(as_line) {
                    Some(l) => l.text.lines().next().unwrap_or("").to_owned(),
                    None => p.note.first_line.clone(),
                }
            };
            r.dim = shot_only;
            r.pictures = n.items.iter().filter(|it| matches!(it, Item::Picture(_))).count();
            r.shots_only = p.note.picture_kinds.shot && !p.note.picture_kinds.picture;
            r.picture = first_picture(n).map(|p| self.sized_picture(p));
            return r;
        }

        let window = p.window.as_deref().filter(|_| !self.page_names_app());
        r.meta = join([downloading, added.as_str(), app.unwrap_or(""), window.unwrap_or("")]);
        let (shown, hidden) = if self.expanded.contains(&r.key) {
            (n.items.clone(), 0)
        } else {
            first_lines(&n.items, if r.pinned { PIN_LINES } else { BLOCK_LINES })
        };
        r.items = shown;
        for it in &mut r.items {
            if let Item::Picture(p) = it {
                *p = self.sized_picture(p);
            }
        }
        if p.note.downloading && r.items.is_empty() {
            r.items.push(paragraph(&p.note.first_line));
        }
        r.hidden_lines = hidden;
        r.first_bold = matches!(n.items.first(), Some(Item::Line(_))) && n.items.len() > 1;
        r.chips = n.links.clone();
        r.ocr_line = ocr_line(n).to_owned();
        r
    }

    /// `p`, at the size its thumbnail gave when its file is still in the cloud (`size_placeholder`).
    fn sized_picture(&self, p: &Picture) -> Picture {
        let px = self.cloud_sizes.get(&p.path).filter(|_| p.in_cloud).copied().unwrap_or(p.px);
        Picture { px, ..p.clone() }
    }

    /// Whether a note of the page shows the picture at `path` while its file is still in the cloud
    /// (`Picture::in_cloud`).
    pub fn in_cloud(&self, path: &Path) -> bool {
        let notes = self.data.notes.iter().chain(&self.data.added_later).chain(&self.data.pinned).chain(self.held.iter().map(|h| &h.note));
        notes.flat_map(|n| &n.items).any(|it| matches!(it, Item::Picture(p) if p.in_cloud && p.path == path))
    }

    /// The thumbnail of the picture at `path`, still in the cloud, arrived `px` in size: the picture shows at that size
    /// from now on, its shape the picture's (its own size is never read while it is in the cloud).
    pub fn size_placeholder(&mut self, path: &Path, px: (u32, u32)) {
        if self.cloud_sizes.insert(path.to_path_buf(), px) != Some(px) {
            self.rebuild();
        }
    }

    fn digest_row(&self, g: &DayDigest) -> Row {
        let mut r = Row::new(
            RowKind::Digest,
            format!("digest:{}", g.day),
            self.day_title(g.day),
        );
        r.meta = count_label(g.count);
        r.items = g.first_lines.iter().map(|t| paragraph(t)).collect();
        r.day = Some(g.day);
        r
    }

    /// A preview's banner (spec §12): what would be on the page (the notes the preview lists, its tag
    /// arm as the checkbox is), and the checkbox's label when the candidate has a tag. None on any
    /// other page, nor on a preview of nothing.
    fn banner(&self) -> Option<Row> {
        let c = self.candidate()?;
        let would = count_label(self.data.stats.count);
        let mut r = Row::new(
            RowKind::Banner,
            KEY_BANNER,
            format!("Suggested from window titles · {would} would be on this page"),
        );
        if let Some(tag) = &c.tag {
            r.meta = format!("Also include notes tagged #{tag}");
        }
        Some(r)
    }

    /// The first run: Today, and no note in the whole index. Its empty state's button is the add; it has no add row.
    fn first_run(&self) -> bool {
        matches!(self.page, Page::Today) && self.data.total_notes == 0 && self.data.notes.is_empty()
    }

    /// The page offers no row to write a note in (the add row, the Ghost; P40): in the first run (and while its row is
    /// written in), and while it is rebuilt with no notes.
    fn offers_no_writing(&self) -> bool {
        let rebuilt_empty = self.data.rebuilding.is_some() && self.data.notes.is_empty();
        rebuilt_empty || self.first_run() || self.editing.as_deref() == Some(KEY_EMPTY)
    }

    /// The page shows the add row (P40) when it has one (`has_add_row`), unless it `offers_no_writing`; and always while
    /// a note is written in it.
    fn add_row(&self) -> bool {
        let shown = has_add_row(&self.page) && !self.offers_no_writing();
        shown || self.editing.as_deref() == Some(KEY_ADD)
    }

    /// The page shows the Ghost (P40): on a page with an address and no pinned note, unless it `offers_no_writing`; and
    /// always while a note is written in it.
    fn ghost_row(&self) -> bool {
        let shown = self.data.pinned.is_empty() && !self.offers_no_writing();
        shown || self.editing.as_deref() == Some(KEY_GHOST)
    }

    fn empty_row(&self) -> Row {
        let mut r = Row::new(RowKind::Empty, KEY_EMPTY, "");
        r.title = match &self.page {
            Page::Today if self.first_run() => {
                r.items = vec![
                    paragraph(&format!("Press {} anywhere to capture one", self.data.shortcut)),
                    paragraph("This folder works as an Obsidian vault · open it in Obsidian for long notes"),
                ];
                r.meta = ADD_HERE.into();
                "No notes yet".into()
            }
            Page::Today => format!("Nothing on {}", self.short_date(self.today)),
            Page::Day(d) => format!("Nothing on {}", self.short_date(*d)),
            Page::Search(_) => "No notes match".into(),
            Page::Tag(_) | Page::App(_) | Page::Project(_) | Page::Untagged | Page::Suggested(_) | Page::Conflicts | Page::Deleted => {
                "Nothing here".into()
            }
        };
        r
    }

    /// The first selectable row of the contiguous day group row `j` is in.
    fn group_start(&self, j: usize) -> usize {
        let day = self.rows[j].day;
        let mut start = j;
        for k in (0..j).rev() {
            let r = &self.rows[k];
            if !r.kind.selectable() {
                continue;
            }
            if r.day != day {
                break;
            }
            start = k;
        }
        start
    }

    fn note_at(&self, i: usize) -> Option<&LoadedNote> {
        match self.src[i] {
            Src::Note(Part::Pinned, j) => Some(&self.data.pinned[j]),
            Src::Note(Part::Stream, j) => Some(&self.data.notes[j]),
            Src::Note(Part::Later, j) => Some(&self.data.added_later[j]),
            Src::Note(Part::Held, j) => Some(&self.held[j].note),
            Src::Other => None,
        }
    }

    // Find.

    /// The rows matching the query, by what they say, never by a time, a date or a picture's label: a
    /// note row's note (`says`), a link row's first line and tags, a digest row's lines. Found once per
    /// query and change of the rows (`found`): the find bar's count is asked for with every change on
    /// screen.
    fn matches(&self) -> Vec<usize> {
        if self.find.is_empty() {
            return Vec::new();
        }
        if let Some(m) = &*self.found.borrow() {
            return m.clone();
        }
        let m = self.find_matches();
        *self.found.borrow_mut() = Some(m.clone());
        m
    }

    fn find_matches(&self) -> Vec<usize> {
        #[cfg(any(test, feature = "test-support"))]
        self.scans.set(self.scans.get() + 1);
        let q = self.find.as_str();
        (0..self.rows.len())
            .filter(|&i| {
                let r = &self.rows[i];
                match r.kind {
                    RowKind::Block | RowKind::Dense => self.note_at(i).is_some_and(|n| says(n, q)),
                    RowKind::LinkRow => has(&r.title, q) || r.tags.iter().any(|t| has(t, q)),
                    RowKind::Digest => r.items.iter().filter_map(as_line).any(|l| has(&l.text, q)),
                    _ => false,
                }
            })
            .collect()
    }

    // Words.

    /// A block's title: its time (an appended block's, its day's first append), and on a Search page
    /// its date too.
    fn when(&self, p: &PageNote) -> String {
        let time = match p.kind {
            DayKind::Appended => appended_at(p),
            DayKind::Created => None,
        }
        .unwrap_or_else(|| p.note.created.format("%H:%M").to_string());
        match self.page {
            Page::Search(_) => format!("{} · {time}", self.short_date(p.day)),
            _ => time,
        }
    }

    /// The page's header names the app (and on a Project page or its preview the window), so its rows don't.
    fn page_names_app(&self) -> bool {
        matches!(self.page, Page::App(_) | Page::Project(_) | Page::Suggested(_))
    }

    fn display(&self, key: &str) -> String {
        if self.data.title.is_empty() {
            key.to_owned()
        } else {
            self.data.title.clone()
        }
    }

    fn with_year(&self, d: NaiveDate, s: String) -> String {
        if d.year() == self.today.year() {
            s
        } else {
            format!("{s}, {}", d.year())
        }
    }

    /// "Mon, Nov 16", with the year when it isn't today's.
    fn day_title(&self, d: NaiveDate) -> String {
        self.with_year(d, d.format("%a, %b %-d").to_string())
    }

    /// "Nov 16", with the year when it isn't today's.
    fn short_date(&self, d: NaiveDate) -> String {
        self.with_year(d, d.format("%b %-d").to_string())
    }
}

/// `HH:MM` of the first append marker in `p`'s body for the day it is listed under.
fn appended_at(p: &PageNote) -> Option<String> {
    let (line, _) = append_markers(&p.body)
        .into_iter()
        .find(|(_, day)| *day == p.day)?;
    Some(append_stamp(&p.body[line])?.get(11..)?.to_owned())
}

/// Pictures and no line.
fn shot_only(n: &LoadedNote) -> bool {
    !n.items.is_empty() && n.items.iter().all(|it| matches!(it, Item::Picture(_)))
}

/// The OCR line a note shows: a screenshot-only note's first line of OCR text.
fn ocr_line(n: &LoadedNote) -> &str {
    if shot_only(n) {
        &n.page.ocr_first
    } else {
        ""
    }
}

/// The first `limit` typed lines of `items` (a `Line` one for each line it shows: `Line::line_count`; a picture one),
/// the last `Line` cut where the limit falls inside it (`Line::first_lines`), and how many lines are left out.
fn first_lines(items: &[Item], limit: usize) -> (Vec<Item>, usize) {
    let (mut shown, mut left, mut hidden) = (Vec::new(), limit, 0);
    for it in items {
        let n = match it {
            Item::Line(l) => l.line_count(),
            Item::Picture(_) => 1,
        };
        if n <= left {
            shown.push(it.clone());
            left -= n;
        } else {
            // The limit falls inside it: a line shows its first lines, a picture none.
            match it {
                Item::Line(l) if left > 0 => shown.push(Item::Line(l.first_lines(left))),
                _ => {}
            }
            hidden += n - left;
            left = 0;
        }
    }
    (shown, hidden)
}

fn first_picture(n: &LoadedNote) -> Option<&Picture> {
    n.items.iter().find_map(|it| match it {
        Item::Picture(p) => Some(p),
        Item::Line(_) => None,
    })
}

fn as_line(it: &Item) -> Option<&Line> {
    match it {
        Item::Line(l) => Some(l),
        Item::Picture(_) => None,
    }
}

fn paragraph(text: &str) -> Item {
    Item::Line(Line::plain(LineKind::Paragraph, text))
}

/// `s` says `q` (lowercase), each line break in it read as a space.
fn has(s: &str, q: &str) -> bool {
    let s = s.to_lowercase();
    if s.contains('\n') {
        s.replace('\n', " ").contains(q)
    } else {
        s.contains(q)
    }
}

/// `items` say `q` in a line (pictures never); with `titled` (`LoadedNote::titled`), their first two lines read as one.
fn lines_say(items: &[Item], titled: bool, q: &str) -> bool {
    if let (true, [Item::Line(title), Item::Line(rest), ..]) = (titled, items) {
        if has(&format!("{}\n{}", title.text, rest.text), q) {
            return true;
        }
    }
    items.iter().filter_map(as_line).any(|l| has(&l.text, q))
}

/// The note says `q`: in a line (hidden ones too; pictures never), its OCR line or a tag.
fn says(n: &LoadedNote, q: &str) -> bool {
    lines_say(&n.items, n.titled, q) || has(ocr_line(n), q) || n.page.note.tags.iter().any(|t| has(t, q))
}

/// A block row, of a note `titled` or not (`LoadedNote::titled`), says `q` in what it shows: its shown lines, OCR line
/// or tags.
fn block_says(r: &Row, titled: bool, q: &str) -> bool {
    lines_say(&r.items, titled, q) || has(&r.ocr_line, q) || r.tags.iter().any(|t| has(t, q))
}

/// The non-empty parts, joined by " · ".
fn join<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// "1 note", "3 notes".
fn count_label(n: u32) -> String {
    if n == 1 {
        "1 note".into()
    } else {
        format!("{n} notes")
    }
}

fn progress_title((done, total): (usize, usize)) -> String {
    if total == 0 {
        "Indexing notes…".into()
    } else {
        format!("Indexing notes · {done} of {total}")
    }
}

/// "Nov 3 – Nov 16, 2026", or "Dec 30, 2025 – Jan 2, 2026" across a year.
fn range(a: NaiveDate, b: NaiveDate) -> String {
    let (from, to) = (a.min(b), a.max(b));
    let to_s = to.format("%b %-d, %Y");
    if from.year() == to.year() {
        format!("{} – {to_s}", from.format("%b %-d"))
    } else {
        format!("{} – {to_s}", from.format("%b %-d, %Y"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone};
    use notrino_core::blocks::LineKind;
    use notrino_core::index::{DayKind, NoteSummary};
    use notrino_core::links::{LinkKind, RawLink, Resolved};
    use notrino_core::projects::{Candidate, ProjectRule};
    use std::path::Path;
    use ulid::Ulid;
    use RowKind::*;

    fn d(m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, m, day).unwrap()
    }
    fn today() -> NaiveDate {
        d(11, 18)
    }
    fn ln(text: &str) -> Item {
        Item::Line(Line::plain(LineKind::Paragraph, text))
    }
    fn pic(label: &str) -> Item {
        Item::Picture(Picture {
            path: PathBuf::from(format!("{label}.png")),
            px: (1600, 900),
            stored_w: None,
            label: label.into(),
            in_cloud: false,
        })
    }
    fn lines(n: usize) -> Vec<Item> {
        (0..n).map(|i| ln(&format!("line {i}"))).collect()
    }
    fn at(day: NaiveDate, h: u32, m: u32) -> chrono::DateTime<FixedOffset> {
        let tz = FixedOffset::east_opt(3600).unwrap();
        tz.from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap())
            .unwrap()
    }
    fn summary(id: u128, day: NaiveDate, first_line: &str) -> NoteSummary {
        NoteSummary {
            id: Ulid(id),
            rel_path: PathBuf::from(format!("n{id}.md")),
            created: at(day, 9, 0),
            first_line: first_line.into(),
            first_line_md: first_line.into(),
            tags: vec![],
            has_attachments: false,
            picture_kinds: Default::default(),
            copy: false,
            downloading: false,
        }
    }
    /// Note `id`, listed under `day`, created there at `h:m`.
    fn note(id: u128, day: NaiveDate, h: u32, m: u32, items: Vec<Item>) -> LoadedNote {
        let first = items.iter().find_map(|i| match i {
            Item::Line(l) => Some(l.text.clone()),
            Item::Picture(_) => None,
        });
        let mut note = summary(id, day, &first.unwrap_or_default());
        note.created = at(day, h, m);
        LoadedNote {
            page: PageNote {
                note,
                day,
                kind: DayKind::Created,
                app: None,
                bundle: None,
                window: None,
                body: String::new(),
                ocr_first: String::new(),
                backlinks: 0,
                pins: vec![],
            },
            items,
            links: vec![],
            titled: false,
        }
    }
    fn key(id: u128) -> String {
        Ulid(id).to_string()
    }
    fn data(notes: Vec<LoadedNote>) -> PageData {
        let stats = PageStats {
            count: notes.len() as u32,
            first: None,
            last: None,
        };
        PageData {
            stats,
            notes,
            total_notes: 100,
            ..Default::default()
        }
    }
    fn model(page: Page, data: PageData) -> PageModel {
        let mut m = PageModel::new(Density::Blocks);
        m.set_page(page, data, today());
        m
    }
    fn kinds(m: &PageModel) -> Vec<RowKind> {
        m.rows().iter().map(|r| r.kind).collect()
    }
    fn titles(m: &PageModel) -> Vec<&str> {
        m.rows().iter().map(|r| r.title.as_str()).collect()
    }
    fn keys(m: &PageModel) -> Vec<String> {
        m.rows().iter().map(|r| r.key.clone()).collect()
    }
    fn row(m: &PageModel, id: u128) -> &Row {
        &m.rows()[m.index_of(&key(id)).unwrap()]
    }
    fn sel_key(m: &PageModel) -> Option<String> {
        m.selected().map(|r| r.key.clone())
    }
    fn tag() -> Page {
        Page::Tag("work".into())
    }
    /// The ⋯ menu's labels.
    fn menu(m: &PageModel) -> Vec<String> {
        m.page_menu().into_iter().map(|(_, l)| l).collect()
    }

    /// Recently Deleted shows `deleted_rows`, each selectable; with nothing listed, its empty state. Its header is its
    /// name alone, and its ⋯ menu has "Empty Recently Deleted…" while it lists a note.
    #[test]
    fn the_recently_deleted_page_shows_its_rows() {
        let m = model(Page::Deleted, PageData::default());
        assert_eq!((kinds(&m), titles(&m)), (vec![Empty], vec!["Nothing here"]));
        assert_eq!(m.header(), Header { title: "Recently Deleted".into(), ..Default::default() });
        assert!(menu(&m).is_empty(), "nothing to empty");
        let waiting = |rel: &str| notrino_core::deleted::Waiting {
            entry: "/n/.notrino/trash/2026-11-17T094112Z-k3f9qa".into(),
            deleted_at: "2026-11-17T09:41:12Z".parse().unwrap(),
            rel: rel.into(),
        };
        let item = |rel: &str| DeletedItem { waiting: waiting(rel), name: rel.into(), from_day: None, text: None, days_left: 28 };
        let deleted = vec![item("a.md"), item("b.md")];
        let mut m = model(Page::Deleted, PageData { deleted: deleted.clone(), ..Default::default() });
        assert_eq!(m.rows(), deleted_rows(&deleted, today()));
        assert_eq!(m.deleted(), deleted);
        assert_eq!(menu(&m), ["Empty Recently Deleted…"]);
        m.select(Some("2026-11-17T094112Z-k3f9qa/b.md"));
        assert_eq!(sel_key(&m).as_deref(), Some("2026-11-17T094112Z-k3f9qa/b.md"));
    }

    /// The Conflicts page shows `conflict_rows`, and its picks; with nothing listed, its empty state. Its header is its
    /// name alone.
    #[test]
    fn the_conflicts_page_shows_its_rows() {
        let m = model(Page::Conflicts, PageData::default());
        assert_eq!((kinds(&m), titles(&m)), (vec![Empty], vec!["Nothing here"]));
        assert_eq!(m.header(), Header { title: "Conflicts".into(), ..Default::default() });
        let dup = ("n copy.md".into(), "n.md".into(), "n".to_owned());
        let listed = ConflictsData { duplicates: vec![dup], ..Default::default() };
        let m = model(Page::Conflicts, PageData { conflicts: listed.clone(), total_notes: 3, ..Default::default() });
        assert_eq!(m.rows(), conflict_rows(&listed, &Picks::new(), today()));
        assert_eq!(kinds(&m), [Section, Duplicate]);
        let rebuilt = |conflicts| model(Page::Conflicts, PageData { conflicts, rebuilding: Some((1, 4)), ..Default::default() });
        assert_eq!(kinds(&rebuilt(ConflictsData::default())), [Progress], "never empty while the index is rebuilt");
        assert_eq!(kinds(&rebuilt(listed)), [Progress, Section, Duplicate]);
    }

    /// A pick on the Conflicts page builds its rows again. It holds through a reload while its copy's choice is the
    /// same, not once the choice is made again from other bytes; clearing its note's picks drops it.
    #[test]
    fn conflict_picks_hold_while_their_choice_does() {
        use notrino_core::merge::{Conflict, Region};
        use notrino_core::syncer::{Choice, CopyRef};
        let waiting = |x_hash: &str| {
            let c = Choice {
                note: "n.md".into(),
                copy: CopyRef::File("n (notrino conflict 2026-11-23 104700).md".into()),
                conflict: Conflict { regions: vec![Region::Choice { x: vec!["a".into()], y: vec!["b".into()] }], crlf: false, final_newline: true },
                x_hash: x_hash.into(),
                y_hash: "y".into(),
                x_here: false,
                y_here: false,
                x_modified: None,
                y_modified: None,
            };
            PageData { conflicts: ConflictsData { choices: vec![(c, "n".into())], ..Default::default() }, ..Default::default() }
        };
        let mut m = model(Page::Conflicts, waiting("x"));
        let picked = |m: &PageModel| m.rows().iter().filter(|r| r.kind == ConflictRegion).map(|r| r.pick).collect::<Vec<_>>();
        let saves = |m: &PageModel| !m.rows().iter().any(|r| r.kind == ConflictSave && r.dim);
        let region = m.rows().iter().find(|r| r.kind == ConflictRegion).unwrap().key.clone();
        m.set_pick(&region, 1);
        assert_eq!((picked(&m), saves(&m)), (vec![Some(1)], true));
        m.refresh(waiting("x"), today());
        assert_eq!(picked(&m), [Some(1)], "the same choice");
        m.refresh(waiting("x2"), today());
        assert_eq!((picked(&m), saves(&m)), (vec![None], false), "made again from other bytes");
        m.set_pick(&region, 0);
        m.clear_picks(Path::new("elsewhere.md"));
        assert_eq!(picked(&m), [Some(0)], "another note's");
        m.clear_picks(Path::new("n.md"));
        assert_eq!(picked(&m), [None]);
    }
    fn day5() -> Page {
        Page::Day(d(11, 5))
    }

    #[test]
    fn a_tag_page_groups_by_day_and_adds_months_only_across_months() {
        let m = model(
            tag(),
            data(vec![
                note(4, d(11, 16), 10, 0, lines(1)),
                note(3, d(11, 16), 9, 0, lines(1)),
                note(2, d(11, 5), 9, 0, lines(1)),
            ]),
        );
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block, Block, DayHead, Block]);
        let head = &m.rows()[2];
        assert_eq!(
            (head.title.as_str(), head.meta.as_str()),
            ("Mon, Nov 16", "2 notes")
        );
        assert_eq!(head.key, "day:2026-11-16");
        assert_eq!(head.day, Some(d(11, 16)));
        assert_eq!(
            (m.rows()[5].title.as_str(), m.rows()[5].meta.as_str()),
            ("Thu, Nov 5", "1 note")
        );

        let last_year = NaiveDate::from_ymd_opt(2025, 11, 16).unwrap();
        let m = model(
            tag(),
            data(vec![
                note(4, d(11, 16), 10, 0, lines(1)),
                note(3, d(10, 30), 9, 0, lines(1)),
                note(2, last_year, 9, 0, lines(1)),
            ]),
        );
        assert_eq!(
            kinds(&m),
            [Ghost, AddRow, Month, DayHead, Block, Month, DayHead, Block, Month, DayHead, Block]
        );
        assert_eq!(
            titles(&m),
            [
                "Write about this page",
                "Write a note here",
                "November 2026",
                "Mon, Nov 16",
                "10:00",
                "October 2026",
                "Fri, Oct 30",
                "09:00",
                "November 2025",
                "Sun, Nov 16, 2025",
                "09:00"
            ]
        );

        // A Day page has no day heads.
        let m = model(
            day5(),
            data(vec![
                note(2, d(11, 5), 10, 0, lines(1)),
                note(1, d(11, 5), 9, 0, lines(1)),
            ]),
        );
        assert_eq!(kinds(&m), [Ghost, AddRow, Block, Block]);
    }

    /// A note whose delete waits for its Undo is off the page, and so is its day head when it was the day's only note
    /// (the head counts what shows): through a reload and on another page, until it is shown again. One whose delete is
    /// done stays off until a load no longer lists it.
    #[test]
    fn a_hidden_note_is_off_every_page_until_shown_or_dropped() {
        let three = || {
            data(vec![
                note(4, d(11, 16), 10, 0, lines(1)),
                note(3, d(11, 16), 9, 0, lines(1)),
                note(2, d(11, 5), 9, 0, lines(1)),
            ])
        };
        let mut m = model(tag(), three());
        m.select(Some(&key(2)));
        m.hide(&key(2));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block, Block], "its day head went with it");
        assert_eq!(sel_key(&m), None, "and the selection");
        m.hide(&key(3));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block]);
        assert_eq!(m.rows()[2].meta, "1 note");
        m.refresh(three(), today());
        assert_eq!((m.index_of(&key(3)), m.index_of(&key(2))), (None, None), "through a reload");
        m.set_page(day5(), data(vec![note(2, d(11, 5), 9, 0, lines(1))]), today());
        assert_eq!(kinds(&m), [Ghost, Empty, AddRow], "on another page, which shows its empty state");
        m.unhide(&key(2));
        assert_eq!(kinds(&m), [Ghost, AddRow, Block], "shown again");
        // Done: off until a load no longer lists it.
        m.trashed(&key(3));
        m.set_page(tag(), three(), today());
        assert_eq!(m.index_of(&key(3)), None, "a load that still lists it");
        m.refresh(data(vec![note(4, d(11, 16), 10, 0, lines(1)), note(2, d(11, 5), 9, 0, lines(1))]), today());
        m.refresh(three(), today());
        assert!(m.index_of(&key(3)).is_some(), "dropped once, it is hidden no more");
    }

    #[test]
    fn a_block_row_carries_time_app_lines_tags_chips_and_backlinks() {
        let mut n = note(1, d(11, 5), 9, 42, vec![ln("Title"), ln("body")]);
        n.page.app = Some("Safari".into());
        n.page.window = Some("Docs".into());
        n.page.note.tags = vec!["Work".into(), "ideas/rust".into()];
        n.page.backlinks = 2;
        let link = RawLink {
            kind: LinkKind::Wiki,
            target_path: None,
            target_name: Some("other".into()),
            subpath: None,
            embed: false,
            text: "Other".into(),
        };
        let chip = (link, Resolved::Note(PathBuf::from("other.md")));
        n.links = vec![chip.clone()];
        let m = model(day5(), data(vec![n.clone()]));
        let r = row(&m, 1);
        assert_eq!(r.kind, Block);
        assert_eq!(r.key, key(1));
        assert_eq!(r.title, "09:42");
        assert_eq!(r.meta, "Safari · Docs");
        assert_eq!(r.items, [ln("Title"), ln("body")]);
        assert_eq!(r.hidden_lines, 0);
        assert!(r.first_bold);
        assert_eq!(r.tags, ["Work", "ideas/rust"]);
        assert_eq!(r.chips, [chip]);
        assert_eq!(r.back, 2);
        assert_eq!(r.ocr_line, "");
        assert!(!r.dim);
        assert_eq!(r.rel_path.as_deref(), Some(Path::new("n1.md")));
        assert_eq!(r.day, Some(d(11, 5)));

        // Either part alone; nothing on an App page, whose header names the app.
        n.page.window = None;
        assert_eq!(row(&model(day5(), data(vec![n.clone()])), 1).meta, "Safari");
        n.page.app = None;
        n.page.window = Some("Docs".into());
        assert_eq!(row(&model(day5(), data(vec![n.clone()])), 1).meta, "Docs");
        n.page.app = Some("Safari".into());
        assert_eq!(
            row(
                &model(Page::App("com.apple.safari".into()), data(vec![n])),
                1
            )
            .meta,
            ""
        );
    }

    /// A note still in the cloud has no text here yet: its block shows its title (from its file's name), and says it's
    /// on its way; so does its dense row.
    #[test]
    fn a_downloading_note_shows_its_title_and_that_it_is_on_its_way() {
        let mut n = note(1, d(11, 5), 9, 42, vec![]);
        n.page.note.first_line = "grocery list".into();
        n.page.note.downloading = true;
        let mut m = model(day5(), data(vec![n]));
        let r = row(&m, 1);
        assert_eq!((r.kind, r.title.as_str(), r.meta.as_str()), (Block, "09:42", "Downloading…"));
        assert_eq!(r.items, [ln("grocery list")]);
        assert!(!r.first_bold);
        m.set_density(Density::Rows);
        let r = row(&m, 1);
        assert_eq!((r.kind, r.title.as_str(), r.meta.as_str()), (Dense, "grocery list", "09:42 · Downloading…"));
    }

    #[test]
    fn a_search_page_dates_its_blocks_and_has_no_day_heads() {
        let old = NaiveDate::from_ymd_opt(2025, 3, 5).unwrap();
        // Rank order, not date order.
        let m = model(
            Page::Search("line".into()),
            data(vec![
                note(1, d(10, 1), 8, 0, lines(1)),
                note(3, d(11, 5), 9, 42, lines(1)),
                note(2, old, 7, 5, lines(1)),
            ]),
        );
        assert_eq!(kinds(&m), [Block, Block, Block]);
        assert_eq!(
            titles(&m),
            ["Oct 1 · 08:00", "Nov 5 · 09:42", "Mar 5, 2025 · 07:05"]
        );
    }

    #[test]
    fn a_long_note_is_cut_to_thirty_lines_with_a_count() {
        let mut m = model(tag(), data(vec![note(1, d(11, 5), 9, 0, lines(5000))]));
        let r = row(&m, 1);
        assert_eq!((r.items.len(), r.hidden_lines), (30, 4970));
        assert_eq!(r.items[29], ln("line 29"));
        m.expand(&key(1));
        let r = row(&m, 1);
        assert_eq!((r.items.len(), r.hidden_lines), (5000, 0));
    }

    /// `n` typed lines, `w0x` to `w{n-1}x`, as one paragraph's line: each line a word of its own for Find.
    fn typed(n: usize) -> Item {
        ln(&(0..n).map(|i| format!("w{i}x")).collect::<Vec<_>>().join("\n"))
    }

    /// A block shows its first thirty typed lines, not blocks: a note typed `Title⏎` and 40 lines (41 lines, as a
    /// title and a 40-line paragraph) shows its title and 29 of the 40, the paragraph's line cut where the thirtieth
    /// ends, and says 11 more; expanded, all of it.
    #[test]
    fn a_note_typed_in_lines_is_cut_to_thirty_of_them() {
        let mut m = model(tag(), data(vec![note(1, d(11, 5), 9, 0, vec![ln("Title"), typed(40)])]));
        let r = row(&m, 1);
        assert_eq!((r.items.clone(), r.hidden_lines), (vec![ln("Title"), typed(29)], 11));
        m.expand(&key(1));
        let r = row(&m, 1);
        assert_eq!((r.items.clone(), r.hidden_lines), (vec![ln("Title"), typed(40)], 0));
    }

    /// A pinned note of 20 typed lines (a title and 19) shows 8 of them, and all once expanded; a picture is a line.
    #[test]
    fn a_pinned_note_typed_in_lines_shows_eight_of_them() {
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1))]);
        dt.pinned = vec![pinned(7, 2, vec![ln("Title"), typed(19)]), pinned(8, 3, vec![typed(5), pic("s"), typed(5)])];
        let mut m = model(tag(), dt);
        let r = row(&m, 7);
        assert_eq!((r.items.clone(), r.hidden_lines), (vec![ln("Title"), typed(7)], 12));
        let r = row(&m, 8);
        assert_eq!((r.items.clone(), r.hidden_lines), (vec![typed(5), pic("s"), typed(2)], 3));
        m.expand(&key(7));
        let r = row(&m, 7);
        assert_eq!((r.items.clone(), r.hidden_lines), (vec![ln("Title"), typed(19)], 0));
    }

    /// Find expands a block for a match in the hidden tail of a cut line, never for one in its shown part.
    #[test]
    fn find_expands_a_block_for_a_match_in_a_cut_lines_hidden_tail() {
        let mut m = model(tag(), data(vec![note(1, d(11, 5), 9, 0, vec![ln("Title"), typed(40)])]));
        m.find("w5x");
        assert_eq!(m.find_step(true), Some((1, 1)));
        assert_eq!(row(&m, 1).hidden_lines, 11, "shown: nothing expands");
        m.find("w35x");
        assert_eq!(m.find_step(true), Some((1, 1)));
        assert_eq!(row(&m, 1).hidden_lines, 0, "hidden: it expands");
    }

    #[test]
    fn the_first_line_is_bold_only_with_more_lines() {
        let m = model(
            day5(),
            data(vec![
                note(4, d(11, 5), 9, 4, vec![ln("only")]),
                note(3, d(11, 5), 9, 3, vec![ln("a"), ln("b")]),
                note(2, d(11, 5), 9, 2, vec![ln("a"), pic("p")]),
                note(1, d(11, 5), 9, 1, vec![pic("p"), ln("after")]),
            ]),
        );
        assert!(!row(&m, 4).first_bold);
        assert!(row(&m, 3).first_bold);
        assert!(row(&m, 2).first_bold);
        assert!(!row(&m, 1).first_bold);
    }

    #[test]
    fn an_appended_note_says_what_it_was_added_to() {
        // Created on Nov 1 at 08:00; appended to on the 4th, then twice on the 5th.
        let mut n = note(1, d(11, 1), 8, 0, vec![ln("bought milk"), ln("eggs")]);
        n.page.day = d(11, 5);
        n.page.kind = DayKind::Appended;
        n.page.note.first_line = "Groceries".into();
        n.page.app = Some("Notes".into());
        n.page.body =
            "Groceries\n\n*+ 2026-11-04 07:00*\n\nbread\n\n*+ 2026-11-05 10:15*\n\nbought milk\n\n\
                       *+ 2026-11-05 18:30*\n\neggs\n"
                .into();
        let mut m = model(day5(), data(vec![n.clone()]));
        // Its time is the day's first append, not the note's creation.
        let r = row(&m, 1);
        assert_eq!(
            (r.title.as_str(), r.meta.as_str()),
            ("10:15", "added to Groceries · Notes")
        );
        m.set_density(Density::Rows);
        assert_eq!(row(&m, 1).meta, "10:15 · added to Groceries · Notes");

        // No marker for the day (the index and the file disagree): its creation time.
        n.page.body = "Groceries\n\nbought milk\n".into();
        assert_eq!(row(&model(day5(), data(vec![n])), 1).title, "08:00");
    }

    #[test]
    fn a_picture_keeps_its_place_and_counts_as_a_line() {
        let mut long = lines(29);
        long.insert(3, pic("one"));
        long.insert(20, pic("two"));
        let mut late = lines(40);
        late.push(pic("late"));
        let m = model(
            day5(),
            data(vec![
                note(3, d(11, 5), 9, 3, vec![ln("a"), pic("shot"), ln("b")]),
                note(2, d(11, 5), 9, 2, long.clone()),
                note(1, d(11, 5), 9, 1, late),
            ]),
        );
        assert_eq!(row(&m, 3).items, [ln("a"), pic("shot"), ln("b")]);
        assert_eq!(row(&m, 2).items, long[..30]);
        assert_eq!(row(&m, 2).hidden_lines, 1);
        // Space's picture: the note's first, hidden or not.
        assert_eq!(
            m.first_picture(&key(2)).map(|p| p.label.as_str()),
            Some("one")
        );
        assert_eq!(
            m.first_picture(&key(1)).map(|p| p.label.as_str()),
            Some("late")
        );
        assert_eq!(m.first_picture("day:2026-11-05"), None);
    }

    /// The viewer's pictures: every one of a note's, in body order, those past the block's lines too.
    #[test]
    fn pictures_of_lists_a_notes_pictures_in_body_order_hidden_or_not() {
        let mut items = lines(38);
        items.insert(2, pic("near"));
        items.insert(35, pic("far"));
        let m = model(day5(), data(vec![note(1, d(11, 5), 9, 1, items)]));
        assert_eq!((row(&m, 1).items.len(), row(&m, 1).hidden_lines), (30, 10), "the row shows 30");
        let labels: Vec<&str> = m.pictures_of(&key(1)).iter().map(|p| p.label.as_str()).collect();
        assert_eq!(labels, ["near", "far"]);
        assert!(m.pictures_of("day:2026-11-05").is_empty(), "a row that is no note has none");
    }

    #[test]
    fn a_screenshot_only_note_carries_its_pictures_and_the_ocr_line() {
        let mut a = note(3, d(11, 5), 9, 3, vec![pic("shot")]);
        a.page.ocr_first = "Error 42".into();
        let b = note(2, d(11, 5), 9, 2, vec![pic("cap")]);
        let c = note(1, d(11, 5), 9, 1, vec![ln("text"), pic("p")]);
        let mut m = model(day5(), data(vec![a, b, c]));
        let r = row(&m, 3);
        assert_eq!(r.items, [pic("shot")]);
        assert_eq!(r.ocr_line, "Error 42");
        assert!(!r.first_bold);
        assert_eq!(row(&m, 1).ocr_line, "");

        m.set_density(Density::Rows);
        let r = row(&m, 3);
        assert_eq!((r.kind, r.title.as_str(), r.dim), (Dense, "Error 42", true));
        assert!(r.items.is_empty());
        let r = row(&m, 2);
        assert_eq!((r.title.as_str(), r.dim), ("cap", true));
        let r = row(&m, 1);
        assert_eq!((r.title.as_str(), r.dim), ("text", false));
    }

    /// A dense row knows how many pictures its note has and the first of them (what its thumbnail shows), hidden or
    /// not; a block, and a note with none, carry neither.
    #[test]
    fn a_dense_row_knows_its_picture_count_and_first_picture() {
        let mut long = lines(40);
        long.push(pic("late"));
        let mut m = model(
            day5(),
            data(vec![
                note(4, d(11, 5), 9, 4, vec![ln("a"), pic("one"), ln("b"), pic("two")]),
                note(3, d(11, 5), 9, 3, vec![pic("shot")]),
                note(2, d(11, 5), 9, 2, long),
                note(1, d(11, 5), 9, 1, vec![ln("words")]),
            ]),
        );
        assert_eq!((row(&m, 4).kind, row(&m, 4).pictures, row(&m, 4).picture.as_ref()), (Block, 0, None));
        m.set_density(Density::Rows);
        let first = |r: &Row| r.picture.as_ref().map(|p| p.label.clone());
        let r = row(&m, 4);
        assert_eq!((r.kind, r.pictures, first(r)), (Dense, 2, Some("one".into())));
        assert!(r.items.is_empty());
        let r = row(&m, 3);
        assert_eq!((r.pictures, first(r), r.title.as_str(), r.dim), (1, Some("shot".into()), "shot", true));
        assert_eq!((row(&m, 2).pictures, first(row(&m, 2))), (1, Some("late".into())), "past the block's lines too");
        assert_eq!((row(&m, 1).pictures, first(row(&m, 1))), (0, None));
        m.select(Some(&key(4)));
        assert_eq!((row(&m, 4).kind, row(&m, 4).pictures, row(&m, 4).picture.as_ref()), (Block, 0, None), "selected: a block");
    }

    #[test]
    fn linked_here_shows_three_rows_and_a_count() {
        let mut dt = data(vec![note(9, d(11, 16), 9, 0, lines(1))]);
        // Note 9 is in the stream already: never listed twice.
        dt.linked_here = (1..=5)
            .map(|i| summary(i, d(11, i as u32), &format!("linker {i}")))
            .collect();
        dt.linked_here
            .insert(2, summary(9, d(11, 16), "in the stream"));
        let mut m = model(tag(), dt);
        assert_eq!(
            kinds(&m),
            [Ghost, Section, LinkRow, LinkRow, LinkRow, More, AddRow, DayHead, Block]
        );
        assert_eq!(
            titles(&m)[1..6],
            ["Linked here", "linker 1", "linker 2", "linker 3", "2 more"]
        );
        let r = &m.rows()[2];
        assert_eq!((r.key.clone(), r.meta.as_str()), (key(1), "Nov 1"));
        assert_eq!(r.rel_path.as_deref(), Some(Path::new("n1.md")));
        assert_eq!(m.header().linked, "5 linked here");

        // Picking More shows them all; the selection stays where More was.
        let more = KEY_MORE.to_string();
        assert_eq!(m.index_of(&more), Some(5));
        m.select(Some(&more));
        m.expand(&more);
        assert_eq!(
            kinds(&m),
            [Ghost, Section, LinkRow, LinkRow, LinkRow, LinkRow, LinkRow, AddRow, DayHead, Block]
        );
        assert_eq!(m.sel_index(), Some(5));
        assert_eq!(sel_key(&m), Some(key(4)));
    }

    #[test]
    fn a_day_page_ends_with_added_later_and_today_with_recent_days() {
        let mut dt = data(vec![
            note(2, d(11, 5), 10, 0, lines(1)),
            note(1, d(11, 5), 9, 0, lines(1)),
        ]);
        dt.added_later = vec![note(5, d(11, 9), 8, 0, lines(1))];
        let m = model(day5(), dt);
        assert_eq!(kinds(&m), [Ghost, AddRow, Block, Block, Section, Block]);
        assert_eq!(m.rows()[4].title, "Added later");
        assert_eq!(m.rows()[5].key, key(5));

        let mut dt = data(vec![note(7, today(), 9, 0, lines(1))]);
        dt.digest = vec![
            DayDigest {
                day: d(11, 16),
                count: 3,
                first_lines: vec!["a".into(), "b".into(), "c".into()],
            },
            DayDigest {
                day: d(11, 15),
                count: 1,
                first_lines: vec!["z".into()],
            },
        ];
        let m = model(Page::Today, dt);
        assert_eq!(kinds(&m), [Ghost, AddRow, Block, Section, Digest, Digest]);
        assert_eq!(m.rows()[3].title, "Recent days");
        let r = &m.rows()[4];
        assert_eq!(
            (r.title.as_str(), r.meta.as_str()),
            ("Mon, Nov 16", "3 notes")
        );
        assert_eq!(r.items, [ln("a"), ln("b"), ln("c")]);
        assert_eq!(r.day, Some(d(11, 16)));
        assert_eq!(m.rows()[5].meta, "1 note");
    }

    #[test]
    fn rows_density_expands_only_the_selected_note() {
        let mut a = note(
            2,
            d(11, 16),
            9,
            42,
            vec![ln("Alpha"), pic("shot"), ln("more")],
        );
        a.page.note.tags = vec!["work".into(), "rust".into()];
        a.page.app = Some("Safari".into());
        let b = note(1, d(11, 16), 8, 0, vec![ln("Beta\nsecond line")]);
        let mut m = model(tag(), data(vec![a, b]));
        m.set_density(Density::Rows);
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Dense, Dense]);
        let r = row(&m, 2);
        assert_eq!(
            (r.title.as_str(), r.meta.as_str()),
            ("Alpha", "09:42 · #work #rust · Safari")
        );
        assert!(r.items.is_empty());
        assert_eq!(
            (row(&m, 1).title.as_str(), row(&m, 1).meta.as_str()),
            ("Beta", "08:00")
        );

        m.select(Some(&key(2)));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block, Dense]);
        assert_eq!(row(&m, 2).items, [ln("Alpha"), pic("shot"), ln("more")]);
        // Selecting another row swaps which one is expanded, in place.
        m.select(Some(&key(1)));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Dense, Block]);
        assert!(row(&m, 2).items.is_empty());
        assert_eq!(m.move_sel(Move::Up), Some(3));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block, Dense]);

        m.set_density(Density::Blocks);
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block, Block]);
    }

    #[test]
    fn the_header_reads_kind_title_count_range_and_linked() {
        let mut dt = data(
            (1..=7)
                .map(|i| note(i, d(11, 2 + 2 * i as u32), 9, 0, lines(1)))
                .collect(),
        );
        dt.stats = PageStats {
            count: 7,
            first: Some(d(11, 3)),
            last: Some(d(11, 16)),
        };
        dt.title = "Work".into();
        dt.linked_here = vec![summary(20, d(11, 1), "a"), summary(21, d(11, 2), "b")];
        let m = model(tag(), dt);
        let h = |kind: &str, title: &str, meta: &str, linked: &str| Header {
            kind: kind.into(),
            title: title.into(),
            meta: meta.into(),
            linked: linked.into(),
        };
        assert_eq!(
            m.header(),
            h(
                "Tag",
                "#Work",
                "7 notes · Nov 3 – Nov 16, 2026",
                "2 linked here"
            )
        );
        assert_eq!(m.stats().count, 7);

        let mut dt = data(vec![note(1, d(11, 5), 9, 0, lines(1))]);
        dt.stats = PageStats {
            count: 1,
            first: Some(d(11, 5)),
            last: Some(d(11, 5)),
        };
        assert_eq!(
            model(day5(), dt).header(),
            h("Day", "Thu, Nov 5", "1 note", "")
        );

        let dt = PageData {
            total_notes: 3,
            ..Default::default()
        };
        assert_eq!(
            model(Page::Today, dt).header(),
            h("Today", "Wed, Nov 18", "No notes", "")
        );

        let mut dt = data(vec![]);
        dt.title = "Safari".into();
        dt.stats = PageStats {
            count: 2,
            first: Some(NaiveDate::from_ymd_opt(2025, 12, 30).unwrap()),
            last: Some(d(1, 2)),
        };
        assert_eq!(
            model(Page::App("com.apple.safari".into()), dt).header(),
            h("App", "Safari", "2 notes · Dec 30, 2025 – Jan 2, 2026", "")
        );
        assert_eq!(
            model(Page::Search("milk".into()), data(vec![]))
                .header()
                .kind,
            "Search"
        );
        assert_eq!(
            model(Page::Search("milk".into()), data(vec![]))
                .header()
                .title,
            "milk"
        );
        // No display name read: the key.
        assert_eq!(
            model(Page::Project("dotfiles".into()), data(vec![]))
                .header()
                .title,
            "dotfiles"
        );
    }

    /// Spec §8: a project's header names its apps (and its blocks come from its windows), so its blocks name neither,
    /// as on an App page; its preview's too.
    #[test]
    fn project_blocks_leave_the_app_to_the_header() {
        let mut dt = data(
            (1..=7)
                .map(|i| {
                    let mut n = note(i, d(11, 2 + 2 * i as u32), 9, 0, lines(2));
                    n.page.app = Some(if i % 2 == 0 { "Code" } else { "Terminal" }.into());
                    n.page.window = Some("lib.rs — note_app".into());
                    n
                })
                .collect(),
        );
        dt.stats = PageStats {
            count: 7,
            first: Some(d(11, 3)),
            last: Some(d(11, 16)),
        };
        dt.title = "Note App".into();
        dt.apps = vec!["Code".into(), "Terminal".into()];
        for page in [
            Page::Project("note-app".into()),
            Page::Suggested("note_app".into()),
        ] {
            let m = model(page.clone(), dt.clone());
            let blocks: Vec<&str> = m
                .rows()
                .iter()
                .filter(|r| r.kind == Block)
                .map(|r| r.meta.as_str())
                .collect();
            assert_eq!(blocks, [""; 7], "{page:?}");
            let h = m.header();
            assert_eq!(
                (h.kind.as_str(), h.title.as_str(), h.meta.as_str()),
                (
                    "Project",
                    "Note App",
                    "7 notes · Nov 3 – Nov 16, 2026 · Code, Terminal"
                ),
                "{page:?}"
            );
        }
        let mut empty = data(vec![]);
        empty.apps = vec!["Code".into(), "Terminal".into()];
        let m = model(Page::Project("note-app".into()), empty);
        assert_eq!(m.header().meta, "No notes · Code, Terminal");
        // No apps known: the meta as on any page.
        assert_eq!(
            model(Page::Project("x".into()), data(vec![])).header().meta,
            "No notes"
        );
    }

    fn candidate(tag: Option<&str>) -> Candidate {
        Candidate {
            name: "dotfiles".into(),
            bundles: vec!["com.apple.Terminal".into()],
            notes: 5,
            days: 2,
            tag: tag.map(Into::into),
        }
    }

    /// A preview (spec §12) starts with its banner: what would be on the page, as many notes as the preview lists (the
    /// tag arm on or off), and the checkbox's label when the candidate has a tag. Never selectable; the rebuilding
    /// row comes under it.
    #[test]
    fn a_preview_starts_with_the_banner_and_its_count() {
        let preview = Page::Suggested("dotfiles".into());
        let six = |tag: Option<&str>| {
            let mut dt = data((1..=6).map(|i| note(i, d(11, 5), 9, i as u32, lines(1))).collect());
            dt.candidate = Some(candidate(tag));
            dt
        };
        let mut m = model(preview.clone(), six(Some("cfg")));
        assert_eq!(kinds(&m), [Banner, DayHead, Block, Block, Block, Block, Block, Block]);
        let b = &m.rows()[0];
        assert_eq!(
            (b.title.as_str(), b.meta.as_str()),
            (
                "Suggested from window titles · 6 notes would be on this page",
                "Also include notes tagged #cfg"
            )
        );
        assert_eq!(m.rows()[0].kind as i32, 11);
        assert_eq!(m.move_sel(Move::Down), Some(2), "the banner is never selected");
        m.select(Some(&m.rows()[0].key.clone()));
        assert_eq!(m.selected(), None);
        assert_eq!(
            model(preview.clone(), six(None)).rows()[0].meta,
            "",
            "no tag: no checkbox"
        );

        let mut one = data(vec![note(1, d(11, 5), 9, 0, lines(1))]);
        one.candidate = Some(candidate(None));
        assert_eq!(
            model(preview.clone(), one).rows()[0].title,
            "Suggested from window titles · 1 note would be on this page"
        );

        // The rebuilding row comes and goes under the banner.
        let mut m = model(preview.clone(), six(None));
        m.set_rebuilding(Some((1, 2)));
        assert_eq!(kinds(&m)[..3], [Banner, Progress, DayHead]);
        m.set_rebuilding(Some((2, 2)));
        assert_eq!(titles(&m)[1], "Indexing notes · 2 of 2");
        m.set_rebuilding(None);
        assert_eq!(kinds(&m)[..2], [Banner, DayHead]);
        let mut rebuilding = six(None);
        rebuilding.rebuilding = Some((1, 2));
        assert_eq!(kinds(&model(preview.clone(), rebuilding))[..2], [Banner, Progress]);

        // A preview of nothing (no note's title holds the name) and a project's page have no banner.
        assert_eq!(kinds(&model(preview.clone(), data(vec![]))), [Empty]);
        let mut project = six(Some("cfg"));
        project.candidate = None;
        assert_eq!(
            kinds(&model(Page::Project("dotfiles".into()), project))[..3],
            [Ghost, AddRow, DayHead]
        );
    }

    /// The header's ⋯ menu: on a Project page whose rule loaded, reveal its file and remove it; on a Tag page, rename
    /// the tag; then, on either, a tag added to or removed from all its notes; nothing elsewhere.
    #[test]
    fn a_project_or_tag_page_has_the_menu() {
        let rule = ProjectRule {
            slug: "dotfiles".into(),
            name: "dotfiles".into(),
            matches: "dotfiles".into(),
            bundles: vec![],
            tag: None,
        };
        let mut dt = data(vec![]);
        dt.rule = Some(rule);
        dt.stats.count = 5;
        let m = model(Page::Project("dotfiles".into()), dt.clone());
        assert_eq!(menu(&m), ["Reveal rule file", "Remove project", "Add tag to all 5…", "Remove tag from all 5…"]);
        let kinds: Vec<PageMenu> = m.page_menu().into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, [PageMenu::Reveal, PageMenu::RemoveProject, PageMenu::BulkAdd, PageMenu::BulkRemove]);
        assert!(menu(&model(Page::Project("dotfiles".into()), data(vec![]))).is_empty(), "no rule");
        assert!(menu(&model(Page::Suggested("dotfiles".into()), dt.clone())).is_empty());
        assert_eq!(menu(&model(tag(), dt.clone())), ["Rename tag…", "Add tag to all 5…", "Remove tag from all 5…"]);
        assert_eq!(menu(&model(tag(), data(vec![]))), ["Rename tag…"], "before its notes are known too");
        assert!(menu(&model(Page::Today, dt)).is_empty());
    }

    #[test]
    fn six_pages_offer_bulk_tagging_with_the_pages_count() {
        let labels = |m: &PageModel| m.page_menu().into_iter().map(|(_, l)| l).collect::<Vec<_>>();
        let counted = |page: Page, count: u32| {
            let mut d = data(vec![]);
            d.stats.count = count;
            model(page, d)
        };
        let bulk = ["Add tag to all 214…", "Remove tag from all 214…"];
        for page in [Page::Search("x".into()), Page::App("x".into()), day5()] {
            assert_eq!(labels(&counted(page.clone(), 214)), bulk, "{page:?}");
            assert!(labels(&counted(page, 0)).is_empty(), "nothing to tag");
        }
        assert_eq!(labels(&counted(tag(), 214)), ["Rename tag…", bulk[0], bulk[1]]);
        assert_eq!(labels(&counted(Page::Untagged, 214)), [bulk[0]], "no tag to remove there");
        assert!(labels(&counted(Page::Untagged, 0)).is_empty());
        let kinds: Vec<PageMenu> = counted(tag(), 1).page_menu().into_iter().map(|(k, _)| k).collect();
        assert_eq!(kinds, [PageMenu::RenameTag, PageMenu::BulkAdd, PageMenu::BulkRemove]);
        for page in [Page::Today, Page::Suggested("x".into()), Page::Conflicts] {
            assert!(labels(&counted(page.clone(), 214)).is_empty(), "{page:?}");
        }
    }

    #[test]
    fn rebuilding_shows_progress_and_never_an_empty_state() {
        let dt = PageData {
            rebuilding: Some((40, 200)),
            ..Default::default()
        };
        let mut m = model(Page::Today, dt);
        assert_eq!(kinds(&m), [Progress]);
        assert_eq!(titles(&m), ["Indexing notes · 40 of 200"]);
        m.set_rebuilding(Some((80, 200)));
        assert_eq!(titles(&m), ["Indexing notes · 80 of 200"]);
        m.set_rebuilding(Some((0, 0)));
        assert_eq!(titles(&m), ["Indexing notes…"]);
        m.set_rebuilding(None);
        assert!(m.rows().is_empty());

        // With notes: only that row comes and goes.
        let mut m = model(
            tag(),
            data(vec![
                note(2, d(11, 5), 9, 0, lines(1)),
                note(1, d(11, 5), 8, 0, lines(1)),
            ]),
        );
        m.select(Some(&key(1)));
        let before = keys(&m);
        m.set_rebuilding(Some((1, 2)));
        assert_eq!(m.rows()[0].kind, Progress);
        assert_eq!(keys(&m)[1..], before[..]);
        assert_eq!((sel_key(&m), m.sel_index()), (Some(key(1)), Some(5)));
        m.set_rebuilding(None);
        assert_eq!(keys(&m), before);
        assert_eq!(m.sel_index(), Some(4));

        // An empty page that starts rebuilding loses its empty state (and its add row, and its Ghost).
        let mut m = model(
            tag(),
            PageData {
                total_notes: 4,
                ..Default::default()
            },
        );
        assert_eq!(kinds(&m), [Ghost, Empty, AddRow]);
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress]);
    }

    #[test]
    fn the_first_run_state_names_the_shortcut_and_the_vault() {
        let dt = PageData {
            total_notes: 0,
            shortcut: "⌥Space".into(),
            ..Default::default()
        };
        let m = model(Page::Today, dt);
        assert_eq!(kinds(&m), [Empty]);
        let r = &m.rows()[0];
        assert_eq!(r.title, "No notes yet");
        assert_eq!(
            r.items,
            [
                ln("Press ⌥Space anywhere to capture one"),
                ln("This folder works as an Obsidian vault · open it in Obsidian for long notes")
            ]
        );
        assert_eq!(r.meta, "Write a note here");
    }

    #[test]
    fn an_empty_day_says_so() {
        let dt = || PageData {
            total_notes: 9,
            ..Default::default()
        };
        let only = |page: Page| {
            let (ghost, add) = (page.uri(today()).is_some(), has_add_row(&page));
            let m = model(page, dt());
            let want: Vec<RowKind> =
                [(ghost, Ghost), (true, Empty), (add, AddRow)].into_iter().filter_map(|(on, k)| on.then_some(k)).collect();
            assert_eq!(kinds(&m), want);
            let empty = &m.rows()[m.index_of(KEY_EMPTY).unwrap()];
            assert_eq!(empty.meta, "");
            empty.title.clone()
        };
        assert_eq!(only(Page::Day(d(11, 3))), "Nothing on Nov 3");
        assert_eq!(only(Page::Today), "Nothing on Nov 18");
        assert_eq!(only(tag()), "Nothing here");
        assert_eq!(only(Page::App("x".into())), "Nothing here");
        assert_eq!(only(Page::Project("x".into())), "Nothing here");
        assert_eq!(only(Page::Search("x".into())), "No notes match");

        // The empty state stands in for the stream only.
        let mut e = dt();
        e.linked_here = vec![summary(1, d(11, 9), "see Nov 3")];
        e.added_later = vec![note(2, d(11, 9), 8, 0, lines(1))];
        let m = model(Page::Day(d(11, 3)), e);
        assert_eq!(kinds(&m), [Ghost, Section, LinkRow, Empty, AddRow, Section, Block]);
    }

    /// P40: the add row comes first in the stream, under Linked here and "Show newer"; on an empty page, under its empty
    /// state. Today, Day, Tag and Project pages have one; an App page, a search and a preview none; nor the first run
    /// (its button is the add), nor a page being rebuilt with no notes, but while a note is written in it. A note added
    /// here is written in its place (`add_place`); in the first run, in the empty state's.
    #[test]
    fn the_add_row_comes_first_in_the_stream_and_after_an_empty_state() {
        let mut dt = data(vec![note(2, d(11, 5), 9, 0, lines(1))]);
        dt.has_newer = true;
        dt.linked_here = vec![summary(1, d(11, 9), "see")];
        let mut m = model(tag(), dt);
        assert_eq!(kinds(&m), [Ghost, Section, LinkRow, ShowNewer, AddRow, DayHead, Block]);
        assert_eq!((m.rows()[4].key.as_str(), m.rows()[4].title.as_str()), (KEY_ADD, "Write a note here"));
        assert_eq!(m.add_place(), Some(KEY_ADD));
        assert_eq!(m.move_sel(Move::Down), Some(0));
        assert_eq!(m.move_sel(Move::Down), Some(2));
        assert_eq!(m.move_sel(Move::Down), Some(3));
        assert_eq!(m.move_sel(Move::Down), Some(4), "it can be selected");
        assert_eq!(m.move_sel(Move::Down), Some(6));

        // On an empty day: after its empty state, before "Added later".
        let mut e = data(vec![]);
        e.linked_here = vec![summary(1, d(11, 9), "see Nov 5")];
        e.added_later = vec![note(2, d(11, 9), 8, 0, lines(1))];
        let m = model(day5(), e);
        assert_eq!(kinds(&m), [Ghost, Section, LinkRow, Empty, AddRow, Section, Block]);
        assert_eq!(titles(&m)[3], "Nothing on Nov 5");

        // The pages that have one.
        let has = |page: &Page| model(page.clone(), data(vec![])).rows().iter().any(|r| r.kind == AddRow);
        for page in [Page::Today, day5(), tag(), Page::Project("jot".into())] {
            assert!(has(&page), "{page:?}");
        }
        for page in [Page::App("x".into()), Page::Search("x".into()), Page::Suggested("x".into())] {
            assert!(!has(&page), "{page:?}");
            assert_eq!(model(page, data(vec![])).add_place(), None);
        }

        // The first run: its button is the add.
        let first = model(Page::Today, PageData::default());
        assert_eq!(kinds(&first), [Empty]);
        assert_eq!(first.rows()[0].meta, "Write a note here");
        assert_eq!(first.add_place(), Some(KEY_EMPTY));

        // A page being rebuilt: none while it has no notes (in place too), but the row being written in.
        let mut m = model(day5(), data(vec![]));
        assert_eq!(kinds(&m), [Ghost, Empty, AddRow]);
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress]);
        let mut r = data(vec![]);
        r.rebuilding = Some((1, 4));
        assert_eq!(kinds(&model(day5(), r.clone())), [Progress]);
        let mut m = model(day5(), data(vec![note(2, d(11, 5), 9, 0, lines(1))]));
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress, Ghost, AddRow, Block]);
        let mut m = model(day5(), data(vec![]));
        m.set_editing(Some(KEY_ADD));
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress, AddRow]);
        m.refresh(r.clone(), today());
        assert_eq!(kinds(&m), [Progress, AddRow]);
        let mut m = model(Page::Today, PageData::default());
        m.set_editing(Some(KEY_EMPTY));
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress, Empty]);
        m.refresh(r, today());
        assert_eq!(kinds(&m), [Progress, Empty]);
        m.set_editing(None);
        assert_eq!(kinds(&m), [Progress], "no longer written in: it goes");
    }

    /// Note `id` pinned to the Tag page `work`, created on Nov `day`.
    fn pinned(id: u128, day: u32, items: Vec<Item>) -> LoadedNote {
        let mut p = note(id, d(11, day), 9, 0, items);
        p.page.pins = vec!["notrino://tag/work".into()];
        p
    }

    /// The page's pinned notes come first, before Linked here, each a block marked pinned, cut to `PIN_LINES` (a picture
    /// is a line) with the rest behind "Show N more lines"; a block in Rows density too. They aren't among the stream's
    /// days (no day: ⌘↑ and ⌘↓ and the heat map pass them by), and no note they hold is listed under Linked here.
    #[test]
    fn pins_come_first_cut_to_eight_lines() {
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1))]);
        let mut items = lines(19);
        items.insert(2, pic("s"));
        dt.pinned = vec![pinned(7, 2, items), pinned(8, 3, lines(1))];
        dt.linked_here = vec![summary(8, d(11, 3), "the second pin"), summary(3, d(11, 9), "see")];
        let mut m = model(tag(), dt);
        assert_eq!(kinds(&m), [Block, Block, Section, LinkRow, AddRow, DayHead, Block]);
        assert_eq!(PIN_LINES, 8);
        let r = &m.rows()[0];
        assert_eq!((r.key.clone(), r.pinned, r.items.len(), r.hidden_lines), (key(7), true, 8, 12));
        assert_eq!((r.items[2].clone(), r.items[7].clone()), (pic("s"), ln("line 6")));
        assert_eq!(r.day, None, "not one of the stream's days");
        assert!(m.rows()[1].pinned && !row(&m, 1).pinned);
        assert_eq!(m.rows()[3].key, key(3), "a pinned note isn't linked here again");
        assert_eq!(m.header().linked, "1 linked here");
        m.expand(&key(7));
        assert_eq!((m.rows()[0].items.len(), m.rows()[0].hidden_lines), (20, 0));
        m.set_density(Density::Rows);
        assert_eq!(kinds(&m), [Block, Block, Section, LinkRow, AddRow, DayHead, Dense]);
        m.set_density(Density::Blocks);
        assert_eq!(m.move_sel(Move::NextDay), m.index_of(&key(1)), "the first day's block");
    }

    /// P40: a page with an address and no pinned note starts with the Ghost row, "Write about this page" (selectable; the
    /// note written in it is pinned here). With a pin, none; on a search or a preview, neither. Nor in the first run, nor
    /// while a page with no notes is rebuilt; but while a note is written in it.
    #[test]
    fn a_page_without_pins_starts_with_the_ghost_row() {
        let m = model(tag(), data(vec![note(1, d(11, 16), 9, 0, lines(1))]));
        assert_eq!(kinds(&m), [Ghost, AddRow, DayHead, Block]);
        assert_eq!((m.rows()[0].key.as_str(), m.rows()[0].title.as_str()), (KEY_GHOST, "Write about this page"));
        let mut m = m;
        assert_eq!(m.move_sel(Move::Down), Some(0), "it can be selected");
        for page in [Page::Today, day5(), Page::App("x".into()), Page::Project("jot".into())] {
            assert_eq!(model(page.clone(), data(vec![])).rows()[0].kind, Ghost, "{page:?}");
        }
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1))]);
        dt.pinned = vec![pinned(7, 2, lines(1))];
        assert_eq!(kinds(&model(tag(), dt.clone())), [Block, AddRow, DayHead, Block], "with a pin, none");
        for page in [Page::Search("x".into()), Page::Suggested("x".into())] {
            assert!(model(page.clone(), dt.clone()).rows().iter().all(|r| r.kind != Ghost && !r.pinned), "{page:?}");
        }
        assert_eq!(kinds(&model(Page::Today, PageData::default())), [Empty], "the first run");
        let mut r = data(vec![]);
        r.rebuilding = Some((1, 4));
        assert_eq!(kinds(&model(day5(), r.clone())), [Progress]);
        let mut m = model(day5(), data(vec![]));
        m.set_rebuilding(Some((1, 4)));
        assert_eq!(kinds(&m), [Progress], "in place too");
        // Written in: it stays (through a rebuild, and when a pin arrives) until the editor leaves it.
        let mut m = model(tag(), data(vec![note(1, d(11, 16), 9, 0, lines(1))]));
        m.set_editing(Some(KEY_GHOST));
        assert_eq!(m.editing_index(), Some(0));
        m.refresh(dt.clone(), today());
        assert_eq!((kinds(&m), m.editing_index()), (vec![Block, Ghost, AddRow, DayHead, Block], Some(1)));
        m.set_editing(None);
        assert_eq!(kinds(&m), [Block, AddRow, DayHead, Block]);
        // Its own note, made: pinned here, the editor follows it, and the row goes.
        let mut m = model(tag(), data(vec![]));
        m.set_editing(Some(KEY_GHOST));
        m.replace_note(pinned(9, 18, lines(1)), true);
        assert_eq!((kinds(&m), m.editing_index()), (vec![Block, Ghost, AddRow], Some(1)));
        m.set_editing(Some(&key(9)));
        assert_eq!((kinds(&m), m.editing_index()), (vec![Block, AddRow], Some(0)));
        assert!(m.rows()[0].pinned);
    }

    /// T9.2: a page whose only notes are pinned doesn't say it is empty ("Nothing here", "Nothing on Nov 18"): its pins
    /// are on it. A note it holds with no row left to follow goes where its stream would start: past the add row,
    /// before "Recent days".
    #[test]
    fn a_page_with_only_pins_has_no_empty_row() {
        let mut dt = data(vec![]);
        dt.pinned = vec![pinned(7, 2, lines(1))];
        assert_eq!(kinds(&model(tag(), dt)), [Block, AddRow]);
        assert_eq!(kinds(&model(tag(), data(vec![]))), [Ghost, Empty, AddRow], "no pins: it says so");
        let mut dt = data(vec![]);
        let mut p = note(7, d(11, 2), 9, 0, lines(1));
        p.page.pins = vec!["notrino://day/2026-11-18".into()];
        dt.pinned = vec![p];
        dt.digest = vec![DayDigest { day: d(11, 16), count: 1, first_lines: vec!["a".into()] }];
        let mut m = model(Page::Today, dt);
        assert_eq!(kinds(&m), [Block, AddRow, Section, Digest]);
        m.hold_left(note(9, today(), 10, 0, lines(1)), &key(7));
        assert_eq!(kinds(&m), [Block, AddRow, Block, Section, Digest]);
        assert_eq!(m.rows()[2].key, key(9));
    }

    /// P45: a block can be pinned or unpinned on a page with an address, when it is a note the page lists (its stream,
    /// "Added later", its pins): not one that left the page or is held, not the one being edited, not a row of another
    /// kind.
    #[test]
    fn a_listed_block_on_a_page_with_an_address_is_pinnable() {
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1)), note(2, d(11, 16), 8, 0, lines(1))]);
        dt.pinned = vec![pinned(7, 2, lines(1))];
        dt.linked_here = vec![summary(3, d(11, 9), "see")];
        let mut m = model(tag(), dt.clone());
        let pinnable = |m: &PageModel| m.rows().iter().filter(|r| r.pinnable).map(|r| r.key.clone()).collect::<Vec<_>>();
        assert_eq!(pinnable(&m), [key(7), key(1), key(2)]);
        m.replace_note(note(2, d(11, 16), 8, 0, lines(1)), false);
        m.set_editing(Some(&key(1)));
        assert_eq!(pinnable(&m), [key(7)], "not the one that left, nor the one being edited");
        m.set_editing(None);
        m.refresh(data(vec![note(1, d(11, 16), 9, 0, lines(1))]), today());
        assert_eq!(pinnable(&m), [key(1)], "held faint: no");
        let mut later = data(vec![]);
        later.added_later = vec![note(4, d(11, 9), 9, 0, lines(1))];
        assert_eq!(pinnable(&model(day5(), later)), [key(4)]);
        assert!(pinnable(&model(Page::Search("x".into()), dt)).is_empty());
    }

    /// The first run's row keeps the editor when a note arrives on Today (the capture panel, Obsidian, sync): the empty
    /// state stays while it is written in, with no add row beside it; it goes once the editor leaves it, or follows the
    /// note it made.
    #[test]
    fn the_first_runs_row_stays_while_written_in_when_a_note_arrives() {
        let mut m = model(Page::Today, PageData::default());
        m.set_editing(Some(KEY_EMPTY));
        let mut arrived = data(vec![note(1, today(), 9, 0, lines(1))]);
        arrived.total_notes = 1;
        m.refresh(arrived, today());
        assert_eq!(kinds(&m), [Empty, Block], "no Ghost nor add row beside it");
        assert_eq!(m.editing_index(), Some(0));
        m.set_editing(None);
        assert_eq!(kinds(&m), [Ghost, AddRow, Block]);
        // Its own note, made: the editor follows it, and the row goes.
        let mut m = model(Page::Today, PageData::default());
        m.set_editing(Some(KEY_EMPTY));
        m.replace_note(note(2, today(), 9, 0, lines(1)), true);
        assert_eq!((kinds(&m), m.editing_index()), (vec![Empty, Block], Some(0)));
        m.set_editing(Some(&key(2)));
        assert_eq!((kinds(&m), m.editing_index()), (vec![Ghost, AddRow, Block], Some(2)));
    }

    #[test]
    fn a_refresh_keeps_the_selection_the_anchor_and_expansions() {
        let x = note(2, d(11, 16), 10, 0, vec![ln("x")]);
        let y = note(1, d(11, 16), 9, 0, lines(40));
        let mut m = model(tag(), data(vec![x.clone(), y.clone()]));
        m.select(Some(&key(2)));
        m.expand(&key(1));
        let at = m.index_of(&key(2)).unwrap();

        let mut x2 = x;
        x2.items = vec![ln("x changed")];
        m.refresh(
            data(vec![note(3, d(11, 16), 11, 0, lines(1)), x2, y]),
            today(),
        );
        assert_eq!(sel_key(&m), Some(key(2)));
        assert_eq!(m.selected().unwrap().items, [ln("x changed")]);
        assert_eq!(m.index_of(&key(2)), Some(at + 1));
        assert_eq!(m.sel_index(), Some(at + 1));
        assert_eq!((row(&m, 1).items.len(), row(&m, 1).hidden_lines), (40, 0));

        // Kept across a density switch and both kinds of load too.
        m.set_density(Density::Rows);
        assert_eq!(
            (sel_key(&m), m.selected().unwrap().kind),
            (Some(key(2)), Block)
        );
        m.set_density(Density::Blocks);
        m.append_older(vec![note(0, d(11, 15), 9, 0, lines(1))], false);
        m.prepend_newer(vec![note(4, d(11, 17), 9, 0, lines(1))], false);
        assert_eq!(sel_key(&m), Some(key(2)));
        assert_eq!(row(&m, 1).hidden_lines, 0);
    }

    /// A note saved in place swaps its own row and no other. One the save took off the page stays where it is, drawn
    /// as having left (`left`), through the page loading again, until the next page.
    #[test]
    fn replacing_a_note_swaps_one_row_and_dims_one_that_left_the_page() {
        let n = |id: u128, h: u32, text: &str| note(id, d(11, 16), h, 0, vec![ln(text)]);
        let mut m = model(tag(), data(vec![n(3, 11, "three"), n(2, 10, "two"), n(1, 9, "one")]));
        let before = m.rows().to_vec();
        m.replace_note(n(2, 10, "two, edited"), true);
        assert_eq!(keys(&m), before.iter().map(|r| r.key.clone()).collect::<Vec<_>>());
        for (was, now) in before.iter().zip(m.rows()) {
            if was.key == key(2) {
                assert_eq!((now.items.clone(), now.left), (vec![ln("two, edited")], false));
            } else {
                assert_eq!(was, now, "only that row changed");
            }
        }
        // Its tag went: it stays where it is, as having left.
        m.replace_note(n(2, 10, "two, untagged"), false);
        assert_eq!((row(&m, 2).items.clone(), row(&m, 2).left), (vec![ln("two, untagged")], true));
        assert!(!row(&m, 3).left && !row(&m, 1).left);
        // The page loads again without it: it stays, after the row it followed.
        m.refresh(data(vec![n(4, 12, "four"), n(3, 11, "three"), n(1, 9, "one")]), today());
        assert_eq!(keys(&m)[3..], [key(4), key(3), key(2), key(1)]);
        assert_eq!((row(&m, 2).kind, row(&m, 2).left, row(&m, 2).items.clone()), (Block, true, vec![ln("two, untagged")]));
        m.set_density(Density::Rows);
        assert_eq!((row(&m, 2).kind, row(&m, 2).left), (Dense, true), "dense, it has left too");
        m.set_density(Density::Blocks);
        // Tagged again: back on the page.
        m.replace_note(n(2, 10, "two #work"), true);
        assert!(!row(&m, 2).left);
        m.replace_note(n(2, 10, "two"), false);
        // The next page: gone.
        m.set_page(tag(), data(vec![n(3, 11, "three"), n(1, 9, "one")]), today());
        assert_eq!(m.index_of(&key(2)), None);
        m.refresh(data(vec![n(3, 11, "three"), n(2, 10, "two"), n(1, 9, "one")]), today());
        assert!(!row(&m, 2).left, "a new page forgets what left the last one");
    }

    /// The row being edited stays where it is, as it was, through the page loading again: the editor shows its text. It
    /// follows the row it was under, or comes first in the stream when that row went too; once editing ends, the next
    /// load lets it go.
    #[test]
    fn a_refresh_keeps_the_row_being_edited() {
        let n = |id: u128, h: u32, text: &str| note(id, d(11, 16), h, 0, vec![ln(text)]);
        let mut m = model(tag(), data(vec![n(2, 10, "two"), n(1, 9, "one")]));
        m.set_editing(Some(&key(2)));
        assert_eq!((m.editing(), m.editing_index()), (Some(key(2).as_str()), m.index_of(&key(2))));
        let at = m.editing_index().unwrap();
        // Changed outside meanwhile, under a newer note: the row keeps its text, one row down.
        m.refresh(data(vec![n(3, 11, "three"), n(2, 10, "two, outside"), n(1, 9, "one")]), today());
        assert_eq!(m.editing_index(), Some(at + 1));
        assert_eq!(row(&m, 2).items, [ln("two")]);
        // Gone from the page's notes (untagged outside): it stays under the row it followed.
        m.refresh(data(vec![n(3, 11, "three"), n(1, 9, "one")]), today());
        assert_eq!(keys(&m)[3..], [key(3), key(2), key(1)]);
        assert_eq!(m.editing_index(), m.index_of(&key(2)));
        assert_eq!((row(&m, 2).items.clone(), row(&m, 2).left), (vec![ln("two")], false), "being edited isn't leaving");
        assert_eq!(m.note(&key(2)).map(|x| x.page.note.id), Some(Ulid(2)));
        // In Rows density the row being edited is a block, selected or not.
        m.set_density(Density::Rows);
        assert_eq!((row(&m, 2).kind, row(&m, 3).kind), (Block, Dense));
        m.set_editing(None);
        assert_eq!(row(&m, 2).kind, Dense);
        m.set_density(Density::Blocks);
        m.refresh(data(vec![n(3, 11, "three"), n(1, 9, "one")]), today());
        assert_eq!(m.index_of(&key(2)), None, "no longer edited: let go");

        // On a Search page (no day heads), under a note that went too: first in the stream.
        let mut m = model(Page::Search("x".into()), data(vec![n(2, 10, "two"), n(1, 9, "one")]));
        m.set_editing(Some(&key(1)));
        m.refresh(data(vec![n(3, 11, "three")]), today());
        assert_eq!(keys(&m), [key(1), key(3)]);
        assert_eq!(m.editing_index(), Some(0));
        m.refresh(data(vec![]), today());
        assert_eq!((kinds(&m), m.editing_index()), (vec![Block, Empty], Some(0)));
    }

    /// A note a save brought onto the page (a new note, a copy kept beside its original) comes where the page would list
    /// it: pinned to the page, among the pinned notes by `created`; written after the Day page it links to, first under
    /// "Added later"; else first in the stream, when the stream starts at the newest notes. One not on the page is dropped.
    #[test]
    fn replacing_a_note_not_on_the_page_inserts_it_where_the_page_would_list_it() {
        let mut m = model(tag(), data(vec![note(1, d(11, 16), 9, 0, lines(1))]));
        m.replace_note(note(5, d(11, 18), 9, 0, vec![ln("new")]), true);
        let want = [KEY_GHOST.to_string(), KEY_ADD.into(), "day:2026-11-18".into(), key(5), "day:2026-11-16".into(), key(1)];
        assert_eq!(keys(&m), want);
        assert_eq!(m.stats().count, 2);
        m.replace_note(note(6, d(11, 18), 10, 0, vec![ln("elsewhere")]), false);
        assert_eq!((m.index_of(&key(6)), m.stats().count), (None, 2), "not on the page: dropped");
        // The newest notes aren't loaded: it would be among them.
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1))]);
        dt.has_newer = true;
        let mut m = model(tag(), dt);
        m.replace_note(note(5, d(11, 18), 9, 0, lines(1)), true);
        assert_eq!((m.index_of(&key(5)), m.stats().count), (None, 1));

        // A Day page: one written later that links to it, first under "Added later"; one of its day, in its stream.
        let mut dt = data(vec![note(1, d(11, 5), 9, 0, lines(1))]);
        dt.added_later = vec![note(2, d(11, 9), 9, 0, lines(1))];
        let mut m = model(day5(), dt);
        m.replace_note(note(5, d(11, 18), 9, 0, lines(1)), true);
        assert_eq!(kinds(&m), [Ghost, AddRow, Block, Section, Block, Block]);
        assert_eq!(keys(&m)[4..], [key(5), key(2)]);
        m.replace_note(note(6, d(11, 5), 10, 0, lines(1)), true);
        assert_eq!(keys(&m)[2..4], [key(6), key(1)]);

        // Pinned to the page: among its pinned notes, by `created`.
        let pinned = |id: u128, day: u32| {
            let mut p = note(id, d(11, day), 9, 0, lines(1));
            p.page.pins = vec!["notrino://tag/play".into(), "notrino://tag/work".into()];
            p
        };
        let mut dt = data(vec![note(1, d(11, 16), 9, 0, lines(1))]);
        dt.pinned = vec![pinned(8, 1), pinned(9, 3)];
        let mut m = model(tag(), dt);
        m.replace_note(pinned(7, 2), true);
        let ids: Vec<Ulid> = m.data.pinned.iter().map(|p| p.page.note.id).collect();
        assert_eq!(ids, [Ulid(8), Ulid(7), Ulid(9)]);
        assert_eq!(m.data.notes.len(), 1, "not in the stream");
        let mut swapped = pinned(9, 3);
        swapped.items = vec![ln("edited")];
        m.replace_note(swapped, true);
        assert_eq!(m.data.pinned[2].items, [ln("edited")], "a pinned note is swapped where it is");
    }

    #[test]
    fn a_selection_whose_note_is_gone_clears() {
        let mut m = model(
            tag(),
            data(vec![
                note(2, d(11, 16), 10, 0, lines(1)),
                note(1, d(11, 16), 9, 0, lines(40)),
            ]),
        );
        m.select(Some(&key(2)));
        m.expand(&key(1));
        m.refresh(data(vec![note(1, d(11, 16), 9, 0, lines(40))]), today());
        assert_eq!(
            (m.selected().map(|r| r.key.clone()), m.sel_index()),
            (None, None)
        );
        assert_eq!(row(&m, 1).hidden_lines, 0);

        m.select(Some("no such key"));
        assert_eq!(m.sel_index(), None);
        m.select(Some("day:2026-11-16")); // a day head is not selectable
        assert_eq!(m.sel_index(), None);

        // A new page starts with neither.
        m.select(Some(&key(1)));
        m.set_page(
            tag(),
            data(vec![note(1, d(11, 16), 9, 0, lines(40))]),
            today(),
        );
        assert_eq!(m.sel_index(), None);
        assert_eq!(row(&m, 1).hidden_lines, 10);
    }

    #[test]
    fn moving_by_day_lands_on_the_first_block_of_the_next_group() {
        // Rows: 0 the Ghost, 1 the add row, 2 day head, 3 a, 4 b, 5 day head, 6 c, 7 day head, 8 d.
        let mut m = model(
            tag(),
            data(vec![
                note(4, d(11, 16), 10, 0, lines(1)),
                note(3, d(11, 16), 9, 0, lines(1)),
                note(2, d(11, 5), 9, 0, lines(1)),
                note(1, d(11, 3), 9, 0, lines(1)),
            ]),
        );
        assert_eq!(m.move_sel(Move::Down), Some(0)); // none: the first, the Ghost
        m.select(Some(&key(3)));
        assert_eq!(m.move_sel(Move::NextDay), Some(6));
        assert_eq!(sel_key(&m), Some(key(2)));
        assert_eq!(m.move_sel(Move::NextDay), Some(8));
        assert_eq!(m.move_sel(Move::NextDay), None);
        assert_eq!(sel_key(&m), Some(key(1)));
        assert_eq!(m.move_sel(Move::PrevDay), Some(6));
        // The day group above (newer), at its first block.
        assert_eq!(m.move_sel(Move::PrevDay), Some(3));
        assert_eq!(m.move_sel(Move::PrevDay), None);
        assert_eq!(m.move_sel(Move::Down), Some(4));
        assert_eq!(m.move_sel(Move::Down), Some(6)); // over the day head
        assert_eq!(m.move_sel(Move::Up), Some(4));
        m.select(None);
        assert_eq!(m.move_sel(Move::Up), Some(8)); // none: the last
        m.select(None);
        assert_eq!(m.move_sel(Move::NextDay), Some(3));
        m.select(None);
        assert_eq!(m.move_sel(Move::PrevDay), Some(8));

        // The Ghost, Linked here, Show newer and the add row are steps too, but no day group.
        let mut dt = data(vec![note(2, d(11, 5), 9, 0, lines(1))]);
        dt.has_newer = true;
        dt.linked_here = vec![summary(1, d(11, 9), "see")];
        let mut m = model(tag(), dt);
        assert_eq!(kinds(&m), [Ghost, Section, LinkRow, ShowNewer, AddRow, DayHead, Block]);
        assert_eq!(titles(&m)[3], "Show newer");
        m.select(Some(&key(2)));
        assert_eq!(m.move_sel(Move::PrevDay), None);
        assert_eq!(m.move_sel(Move::Up), Some(4));
        assert_eq!(m.move_sel(Move::Up), Some(3));
        assert_eq!(m.move_sel(Move::Up), Some(2));
        assert_eq!(m.move_sel(Move::Up), Some(0));
        assert_eq!(m.move_sel(Move::Up), None);
        assert_eq!(m.move_sel(Move::NextDay), Some(6));
    }

    #[test]
    fn loading_past_the_cap_drops_the_far_chunk() {
        // 150 notes, ids `top` down.
        let chunk = |top: u128| -> Vec<LoadedNote> {
            (0..CHUNK as u128)
                .map(|i| note(top - i, d(11, 5), 9, 0, lines(1)))
                .collect()
        };
        let blocks = |m: &PageModel| m.rows().iter().filter(|r| r.kind == Block).count();
        let mut dt = data(chunk(1000));
        dt.has_older = true;
        let mut m = model(day5(), dt);
        m.append_older(chunk(850), true);
        m.append_older(chunk(700), true);
        assert_eq!((blocks(&m), m.rows()[1].kind), (MAX_LOADED, AddRow));
        m.append_older(chunk(550), true);
        assert_eq!(blocks(&m), 450);
        assert_eq!(m.rows()[1].kind, ShowNewer);
        assert_eq!(m.newest_cursor().unwrap().id, Ulid(850));
        assert_eq!(m.oldest_cursor().unwrap().id, Ulid(401));
        assert!(m.has_older());

        m.append_older(vec![], false);
        assert!(!m.has_older());
        m.prepend_newer(chunk(1000), false);
        assert_eq!(blocks(&m), 450);
        assert_ne!(m.rows()[1].kind, ShowNewer);
        assert_eq!(m.newest_cursor().unwrap().id, Ulid(1000));
        assert_eq!(m.oldest_cursor().unwrap().id, Ulid(551));
        assert!(m.has_older());
    }

    /// The note being edited is never trimmed away past `MAX_LOADED` (it is kept, as on show), and a chunk that lists it
    /// again (it was kept after a reload left it out) shows it once.
    #[test]
    fn the_row_being_edited_survives_the_cap_and_is_never_listed_twice() {
        let chunk = |top: u128| -> Vec<LoadedNote> { (0..CHUNK as u128).map(|i| note(top - i, d(11, 5), 9, 0, lines(1))).collect() };
        let once = |m: &PageModel, id: u128| m.rows().iter().filter(|r| r.key == key(id)).count();
        let mut dt = data(chunk(1000));
        dt.has_older = true;
        let mut m = model(day5(), dt);
        m.append_older(chunk(850), true);
        m.append_older(chunk(700), true);
        // The newest note edited, then older notes past the cap: the newest chunk goes, but not it.
        m.set_editing(Some(&key(1000)));
        m.append_older(chunk(550), true);
        assert_eq!((once(&m, 1000), m.editing_index()), (1, m.index_of(&key(1000))));
        assert!(m.editing_index().is_some());
        assert_eq!(m.newest_cursor().unwrap().id, Ulid(850));
        // The oldest note edited, then newer notes past the cap: likewise.
        m.set_editing(Some(&key(401)));
        m.prepend_newer(chunk(1000), false);
        assert_eq!(once(&m, 401), 1);
        assert_eq!(m.editing_index(), m.index_of(&key(401)));
        assert!(m.editing_index().is_some());
        assert_eq!(once(&m, 1000), 1, "listed again, it is shown from the data alone");

        // A reload of one chunk leaves the edited note out (it is kept first in the stream); the next chunk lists it.
        let mut dt = data(chunk(1000));
        dt.has_older = true;
        let mut m = model(day5(), dt);
        m.append_older(chunk(850), true);
        m.set_editing(Some(&key(800)));
        let mut edited = m.note(&key(800)).unwrap().clone();
        edited.items = vec![ln("as the editor opened it")];
        m.replace_note(edited, true);
        let mut reload = data(chunk(1000));
        reload.has_older = true;
        m.refresh(reload, today());
        assert_eq!(once(&m, 800), 1);
        m.append_older(chunk(850), true);
        assert_eq!(once(&m, 800), 1, "one row a key");
        assert_eq!(m.editing_index(), m.index_of(&key(800)));
        assert_eq!(row(&m, 800).items, [ln("as the editor opened it")], "the edited row as it was");
        let keys = keys(&m);
        let unique: HashSet<&String> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len());
    }

    #[test]
    fn find_counts_matches_and_steps_through_them_wrapping() {
        let mut long = lines(40);
        long[35] = ln("an APPLE a day");
        let mut tagged = note(1, d(11, 3), 9, 0, vec![ln("nothing")]);
        tagged.page.note.tags = vec!["Apples".into()];
        let mut m = model(
            tag(),
            data(vec![
                note(4, d(11, 16), 10, 0, vec![ln("Apple pie")]),
                note(3, d(11, 16), 9, 0, vec![ln("banana"), pic("apple")]), // pictures are not searched
                note(2, d(11, 5), 9, 0, long),
                tagged,
            ]),
        );
        assert_eq!(m.find("apple"), 3);
        assert_eq!(row(&m, 2).hidden_lines, 10);
        assert_eq!(m.find_step(true), Some((1, 3)));
        assert_eq!(sel_key(&m), Some(key(4)));
        // A match in a hidden line expands its block.
        assert_eq!(m.find_step(true), Some((2, 3)));
        assert_eq!(sel_key(&m), Some(key(2)));
        assert_eq!(row(&m, 2).hidden_lines, 0);
        assert_eq!(m.find_step(true), Some((3, 3)));
        assert_eq!(sel_key(&m), Some(key(1)));
        assert_eq!(m.find_step(true), Some((1, 3)));
        assert_eq!(sel_key(&m), Some(key(4)));
        assert_eq!(m.find_step(false), Some((3, 3)));
        assert_eq!(sel_key(&m), Some(key(1)));
        // From a row that doesn't match: the next one that does.
        m.select(Some(&key(3)));
        assert_eq!(m.find_step(true), Some((2, 3)));
        // The same in rows density, where the hidden lines aren't on screen.
        m.set_density(Density::Rows);
        assert_eq!(m.find("APPLE"), 3);
        assert_eq!(m.find("nope"), 0);
        assert_eq!(m.find_step(true), None);
    }

    #[test]
    fn find_place_is_the_selections_place_among_the_matches() {
        let mut m = model(
            tag(),
            data(vec![
                note(3, d(11, 16), 10, 0, vec![ln("apple")]),
                note(2, d(11, 16), 9, 0, vec![ln("pear")]),
                note(1, d(11, 5), 9, 0, vec![ln("apple pie")]),
            ]),
        );
        assert_eq!(m.find_place(), (0, 0), "no query");
        m.find("apple");
        assert_eq!(m.find_place(), (0, 2), "nothing selected");
        m.find_step(true);
        assert_eq!(m.find_place(), (1, 2));
        m.select(Some(&key(2)));
        assert_eq!(m.find_place(), (0, 2), "a row that doesn't match");
        m.select(Some(&key(1)));
        assert_eq!(m.find_place(), (2, 2));
        m.set_density(Density::Rows);
        assert_eq!(m.find_place(), (2, 2));
    }

    /// The matches are found once per query and per change of the rows: the find bar's count is asked for with every
    /// change on screen (a thumbnail's too), and never reads every note again while nothing changed.
    #[test]
    fn find_reads_the_notes_once_per_query_and_change_of_rows() {
        let mut m = model(
            tag(),
            data(vec![
                note(2, d(11, 16), 9, 0, vec![ln("apple")]),
                note(1, d(11, 5), 9, 0, vec![ln("pear")]),
            ]),
        );
        assert_eq!(m.find("apple"), 1);
        assert_eq!(m.find_place(), (0, 1));
        assert_eq!(m.find("APPLE"), 1, "the same query");
        assert_eq!(m.scans.get(), 1);
        m.set_rebuilding(Some((1, 2)));
        assert_eq!(m.find_place(), (0, 1));
        assert_eq!(m.find_step(true), Some((1, 1)));
        assert_eq!(sel_key(&m), Some(key(2)), "found again, a row further down");
        assert_eq!(m.scans.get(), 2);
        assert_eq!(m.find("pear"), 1);
        assert_eq!(m.scans.get(), 3);
    }

    #[test]
    fn find_searches_what_notes_say_alike_in_both_densities() {
        let mut ocr = note(3, d(11, 5), 9, 30, vec![pic("cap")]);
        ocr.page.ocr_first = "Error 42".into();
        let mut tagged = note(2, d(11, 5), 9, 20, vec![ln("plain")]);
        tagged.page.note.tags = vec!["Nova".into()];
        let notes = vec![
            ocr,
            tagged,
            note(1, d(11, 5), 9, 10, vec![pic("apple")]), // a screenshot with no OCR text: its label is the dense title
        ];
        let mut dt = data(notes);
        dt.digest = vec![DayDigest {
            day: d(11, 16),
            count: 1,
            first_lines: vec!["Monday plans".into()],
        }];
        // A Search page: its block titles are "Nov 5 · 09:30".
        let mut m = model(Page::Search("x".into()), dt);
        let counts = |m: &mut PageModel| {
            [
                "09", "nov 5", "16", "apple", "error", "nova", "plain", "monday",
            ]
            .map(|q| m.find(q))
        };
        let blocks = counts(&mut m);
        m.set_density(Density::Rows);
        assert_eq!(counts(&mut m), blocks);
        // Not by time, date, the digest's day or a picture's label; by lines, OCR line and tags.
        assert_eq!(blocks, [0, 0, 0, 0, 1, 1, 1, 1]);
    }

    /// Find reads a line break as a space: in a line, and between a titled note's first two lines (the one line they
    /// were: `LoadedNote::titled`), never between two blocks. A match across the title, shown, expands nothing.
    #[test]
    fn find_reads_a_line_break_as_a_space() {
        let mut items = vec![ln("Buy milk"), ln("and eggs\nand bread")];
        items.extend(lines(40));
        let mut titled = note(2, d(11, 16), 10, 0, items);
        titled.titled = true;
        let mut m = model(tag(), data(vec![titled, note(1, d(11, 16), 9, 0, vec![ln("two"), ln("blocks")])]));
        let queries = ["eggs and bread", "milk and eggs", "milk and eggs and bread", "two blocks"];
        let counts = |m: &mut PageModel| queries.map(|q| m.find(q));
        assert_eq!(counts(&mut m), [1, 1, 1, 0]);
        m.set_density(Density::Rows);
        assert_eq!(counts(&mut m), [1, 1, 1, 0]);
        m.set_density(Density::Blocks);
        m.find("milk and eggs");
        assert_eq!(m.find_step(true), Some((1, 1)));
        assert_eq!(sel_key(&m), Some(key(2)));
        // 43 typed lines (the second item holds two), 30 shown.
        assert_eq!(row(&m, 2).hidden_lines, 13, "shown already: nothing expands");
    }
}

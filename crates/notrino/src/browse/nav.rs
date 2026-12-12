//! Pages, back/forward history with anchors, and the browse window's key map.

use chrono::NaiveDate;
use notrino_core::pages::PageUri;

/// A browse page. `Today` is the day page of the current date; `Suggested` is a suggestion's preview, by its normalized
/// name; `Conflicts` lists what syncing left for a choice, the duplicates and the recent automatic merges; `Deleted`
/// lists the notes waiting in Recently Deleted; `Untagged` lists the notes with no tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Today,
    Day(NaiveDate),
    Tag(String),
    App(String),
    Project(String),
    Untagged,
    Suggested(String),
    Search(String),
    Conflicts,
    Deleted,
}

impl Page {
    /// The page a `notrino://` address opens; today's day page is `Today`.
    pub fn from_uri(u: PageUri, today: NaiveDate) -> Page {
        match u {
            PageUri::Day(d) if d == today => Page::Today,
            PageUri::Day(d) => Page::Day(d),
            PageUri::Tag(k) => Page::Tag(k),
            PageUri::App(k) => Page::App(k),
            PageUri::Project(k) => Page::Project(k),
        }
    }

    /// The page's address; Untagged, a preview, a search, the Conflicts page and Recently Deleted have none.
    pub fn uri(&self, today: NaiveDate) -> Option<PageUri> {
        match self {
            Page::Today => Some(PageUri::Day(today)),
            Page::Day(d) => Some(PageUri::Day(*d)),
            Page::Tag(k) => Some(PageUri::Tag(k.clone())),
            Page::App(k) => Some(PageUri::App(k.clone())),
            Page::Project(k) => Some(PageUri::Project(k.clone())),
            Page::Untagged | Page::Suggested(_) | Page::Search(_) | Page::Conflicts | Page::Deleted => None,
        }
    }
}

/// Where a page was scrolled: a row key (the note id) and the px below its top.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Anchor {
    pub key: Option<String>,
    pub offset: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub page: Page,
    pub anchor: Anchor,
}

pub const HISTORY_MAX: usize = 200;

pub struct NavHistory {
    entries: Vec<Entry>,
    at: usize,
}

impl Default for NavHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl NavHistory {
    /// One entry: Today.
    pub fn new() -> Self {
        Self { entries: vec![Entry { page: Page::Today, anchor: Anchor::default() }], at: 0 }
    }

    pub fn current(&self) -> &Entry {
        &self.entries[self.at]
    }

    /// Navigate to `page`, recording where the current page was left. The current page again is a no-op.
    pub fn go(&mut self, page: Page, leaving: Anchor) {
        if self.entries[self.at].page == page {
            return;
        }
        self.entries[self.at].anchor = leaving;
        self.entries.truncate(self.at + 1);
        self.entries.push(Entry { page, anchor: Anchor::default() });
        if self.entries.len() > HISTORY_MAX {
            self.entries.remove(0);
        }
        self.at = self.entries.len() - 1;
    }

    /// Puts `page` in the current entry's place, at its top (a preview that became its project's page): the entries
    /// back and forward stay.
    pub fn replace_current(&mut self, page: Page) {
        self.entries[self.at] = Entry { page, anchor: Anchor::default() };
    }

    /// Takes the current entry out of the history (a preview dismissed, a project removed): the one before it is
    /// current again, at its anchor, and nothing is forward of it. A lone entry leaves Today.
    pub fn drop_current(&mut self) {
        self.entries.truncate(self.at);
        if self.entries.is_empty() {
            self.entries.push(Entry { page: Page::Today, anchor: Anchor::default() });
        }
        self.at = self.entries.len() - 1;
    }

    pub fn back(&mut self, leaving: Anchor) -> Option<&Entry> {
        if !self.can_back() {
            return None;
        }
        self.entries[self.at].anchor = leaving;
        self.at -= 1;
        Some(&self.entries[self.at])
    }

    pub fn forward(&mut self, leaving: Anchor) -> Option<&Entry> {
        if !self.can_forward() {
            return None;
        }
        self.entries[self.at].anchor = leaving;
        self.at += 1;
        Some(&self.entries[self.at])
    }

    pub fn can_back(&self) -> bool {
        self.at > 0
    }

    pub fn can_forward(&self) -> bool {
        self.at + 1 < self.entries.len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    CmdUp,
    CmdDown,
    Enter,
    Esc,
    Space,
    CmdK,
    CmdF,
    CmdG,
    CmdShiftG,
    CmdBracketLeft,
    CmdBracketRight,
    CmdW,
    CmdQ,
    CmdN,
    Left,
    Right,
    CmdEnter,
    CmdZ,
    CmdShiftZ,
    Tab,
    /// Ctrl+Y: the window sends it off macOS only, where it redoes (as in the panel).
    CtrlY,
    /// ⌘⌫: the selected note to the Trash.
    CmdBackspace,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyCtx {
    pub jump_open: bool,
    pub find_open: bool,
    /// A block is being edited and its column has the keyboard.
    pub editing: bool,
    pub heat_focused: bool,
    /// The link picker's list is open in the block being edited.
    pub picking: bool,
    /// A note's delete or a bulk tag change waits for its Undo, and no block is being edited.
    pub trash_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    MoveSel(i32),
    JumpDay(i32),
    Edit,
    Preview,
    OpenJump,
    OpenFind,
    FindStep(bool),
    Back,
    Forward,
    CloseLayer,
    HideWindow,
    Quit,
    NewNote,
    HeatMove(i32, i32),
    /// The block being edited: finish (saved), undo and redo in its column, indent or outdent (`true`) the lines the
    /// selection touches; a key for the link picker's list.
    Commit,
    Undo,
    Redo,
    Indent(bool),
    Pick(Key),
    /// The selected note to the Trash (its Undo waits on the status line); the Undo on the status line: that pending
    /// delete undone, or a bulk tag change taken back.
    TrashNote,
    UndoTrash,
}

/// What a key does in the browse window. Esc never hides the window. While a block is edited and its column has the
/// keyboard (`editing`, the find bar left open or not), the keys that move and type are its run's (`None`: the window
/// lets them through) but ↑ ↓ Enter and Tab while its picker is open (`Pick`), ⌘[ and ⌘] indent, and ⌘Z is the
/// column's undo. ⌘⌫ moves the selected note to the Trash from the page only (in the column, the find bar or the jump
/// box it is theirs), and ⌘Z undoes that, or a bulk tag change, while its Undo waits and nothing is edited.
pub fn on_key(key: Key, ctx: KeyCtx) -> Action {
    let layer = ctx.jump_open || ctx.find_open;
    let edits = ctx.editing && !ctx.heat_focused;
    match key {
        // The heat map's arrows while it has the keyboard, a find bar open or not.
        Key::Up | Key::Down | Key::Left | Key::Right if ctx.heat_focused => match key {
            Key::Left => Action::HeatMove(-1, 0),
            Key::Right => Action::HeatMove(1, 0),
            Key::Up => Action::HeatMove(0, -1),
            _ => Action::HeatMove(0, 1),
        },
        Key::Enter if ctx.heat_focused => Action::None,
        // The picker's list in the block being edited, a find bar left open or not (the column has the keyboard).
        Key::Up | Key::Down | Key::Enter | Key::Tab if edits && ctx.picking => Action::Pick(key),
        // Text-editing keys belong to an open jump box or find bar.
        Key::Up | Key::Down | Key::Enter | Key::Space | Key::Left | Key::Right if layer => Action::None,
        Key::CmdEnter if edits => Action::Commit,
        Key::CmdZ if edits => Action::Undo,
        Key::CmdZ if ctx.trash_pending && !layer => Action::UndoTrash,
        Key::CmdBackspace if layer || ctx.editing || ctx.picking => Action::None,
        Key::CmdBackspace => Action::TrashNote,
        Key::CmdShiftZ | Key::CtrlY if edits => Action::Redo,
        Key::CmdBracketLeft if edits => Action::Indent(true),
        Key::CmdBracketRight if edits => Action::Indent(false),
        Key::Up | Key::Down | Key::Enter | Key::Space | Key::Left | Key::Right | Key::CmdUp | Key::CmdDown | Key::Tab if edits => {
            Action::None
        }
        Key::CmdEnter | Key::CmdZ | Key::CmdShiftZ | Key::Tab | Key::CtrlY => Action::None,
        Key::Up => Action::MoveSel(-1),
        Key::Down => Action::MoveSel(1),
        Key::CmdUp => Action::JumpDay(-1),
        Key::CmdDown => Action::JumpDay(1),
        Key::Enter => Action::Edit,
        Key::Space => Action::Preview,
        Key::Left | Key::Right => Action::None,
        Key::CmdK => Action::OpenJump,
        Key::CmdF => Action::OpenFind,
        Key::CmdG => Action::FindStep(true),
        Key::CmdShiftG => Action::FindStep(false),
        Key::CmdBracketLeft if !ctx.editing => Action::Back,
        Key::CmdBracketRight if !ctx.editing => Action::Forward,
        Key::CmdBracketLeft | Key::CmdBracketRight => Action::None,
        Key::Esc if layer || ctx.editing => Action::CloseLayer,
        Key::Esc => Action::None,
        Key::CmdW => Action::HideWindow,
        Key::CmdQ => Action::Quit,
        Key::CmdN => Action::NewNote,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
    }
    fn anchor(key: &str, offset: f32) -> Anchor {
        Anchor { key: Some(key.into()), offset }
    }

    #[test]
    fn back_and_forward_restore_each_pages_anchor() {
        let mut h = NavHistory::new();
        h.go(Page::Tag("work".into()), anchor("a", 12.0));
        h.go(Page::Day(d(5)), anchor("b", 3.0));
        let e = h.back(anchor("c", 0.0)).unwrap().clone();
        assert_eq!(e, Entry { page: Page::Tag("work".into()), anchor: anchor("b", 3.0) });
        let e = h.forward(anchor("z", 1.0)).unwrap().clone();
        assert_eq!(e, Entry { page: Page::Day(d(5)), anchor: anchor("c", 0.0) });
        assert!(h.forward(Anchor::default()).is_none());
        h.back(Anchor::default());
        assert_eq!(h.back(Anchor::default()).unwrap().anchor, anchor("a", 12.0));
        assert!(h.back(Anchor::default()).is_none());
    }

    #[test]
    fn going_somewhere_new_drops_the_forward_entries() {
        let mut h = NavHistory::new();
        h.go(Page::Tag("a".into()), Anchor::default());
        h.go(Page::Tag("b".into()), Anchor::default());
        h.back(Anchor::default());
        assert!(h.can_forward());
        h.go(Page::Tag("c".into()), Anchor::default());
        assert!(!h.can_forward());
        assert_eq!(h.current().page, Page::Tag("c".into()));
        h.back(Anchor::default());
        assert_eq!(h.current().page, Page::Tag("a".into()));
    }

    #[test]
    fn going_to_the_current_page_is_not_an_entry() {
        let mut h = NavHistory::new();
        h.go(Page::Today, anchor("a", 1.0));
        assert!(!h.can_back());
        assert_eq!(h.current().anchor, Anchor::default());
        h.go(Page::Tag("x".into()), Anchor::default());
        h.go(Page::Tag("x".into()), anchor("q", 9.0));
        h.back(Anchor::default());
        assert!(!h.can_back());
    }

    #[test]
    fn history_is_capped() {
        let mut h = NavHistory::new();
        for i in 0..250 {
            h.go(Page::Search(format!("q{i}")), Anchor::default());
        }
        let mut n = 0;
        while h.back(Anchor::default()).is_some() {
            n += 1;
        }
        assert_eq!(n, HISTORY_MAX - 1);
    }

    #[test]
    fn todays_day_page_is_today() {
        let today = d(18);
        assert_eq!(Page::from_uri(PageUri::Day(today), today), Page::Today);
        assert_eq!(Page::from_uri(PageUri::Day(d(5)), today), Page::Day(d(5)));
        assert_eq!(Page::from_uri(PageUri::Tag("t".into()), today), Page::Tag("t".into()));
        assert_eq!(Page::Today.uri(today), Some(PageUri::Day(today)));
        assert_eq!(Page::Project("p".into()).uri(today), Some(PageUri::Project("p".into())));
        assert_eq!(Page::Search("x".into()).uri(today), None);
        assert_eq!(Page::Conflicts.uri(today), None);
        assert_eq!(Page::Deleted.uri(today), None);
    }

    /// A suggestion's preview is no page of the notes folder: nothing links to it.
    #[test]
    fn a_suggested_page_has_no_address() {
        assert_eq!(Page::Suggested("dotfiles".into()).uri(d(18)), None);
    }

    /// The current entry's page changes in place (a preview turning into its project's page): the entries back and
    /// forward stay, and the page starts at its top.
    #[test]
    fn replace_current_keeps_the_entries_around_it() {
        let mut h = NavHistory::new();
        h.go(Page::Tag("a".into()), Anchor::default());
        h.go(Page::Suggested("dotfiles".into()), anchor("t", 4.0));
        h.go(Page::Tag("b".into()), anchor("s", 7.0));
        h.back(anchor("u", 2.0));
        assert_eq!(h.current().anchor, anchor("s", 7.0));
        h.replace_current(Page::Project("dotfiles".into()));
        assert_eq!(h.current(), &Entry { page: Page::Project("dotfiles".into()), anchor: Anchor::default() });
        assert!(h.can_back() && h.can_forward());
        assert_eq!(h.forward(Anchor::default()).unwrap(), &Entry { page: Page::Tag("b".into()), anchor: anchor("u", 2.0) });
        assert_eq!(h.back(Anchor::default()).unwrap().page, Page::Project("dotfiles".into()));
        assert_eq!(h.back(Anchor::default()).unwrap(), &Entry { page: Page::Tag("a".into()), anchor: anchor("t", 4.0) });
        assert_eq!(h.back(Anchor::default()).unwrap().page, Page::Today);
        assert!(!h.can_back());
    }

    /// A preview dismissed or a project removed leaves the history: the entry before it is current again, at its
    /// anchor, and nothing is forward of it (⌘] never reopens the page that went). A lone entry leaves Today.
    #[test]
    fn drop_current_goes_back_and_leaves_nothing_forward() {
        let mut h = NavHistory::new();
        h.go(Page::Tag("a".into()), Anchor::default());
        h.go(Page::Suggested("dotfiles".into()), anchor("t", 4.0));
        h.go(Page::Tag("b".into()), Anchor::default());
        h.back(Anchor::default());
        h.drop_current();
        assert_eq!(h.current(), &Entry { page: Page::Tag("a".into()), anchor: anchor("t", 4.0) });
        assert!(h.can_back() && !h.can_forward());
        assert_eq!(h.back(Anchor::default()).unwrap().page, Page::Today);

        let mut h = NavHistory::new();
        h.replace_current(Page::Project("dotfiles".into()));
        h.drop_current();
        assert_eq!(h.current(), &Entry { page: Page::Today, anchor: Anchor::default() });
        assert!(!h.can_back() && !h.can_forward());
    }

    #[test]
    fn brackets_go_back_only_when_nothing_is_edited() {
        let editing = KeyCtx { editing: true, ..Default::default() };
        assert_eq!(on_key(Key::CmdBracketLeft, KeyCtx::default()), Action::Back);
        assert_eq!(on_key(Key::CmdBracketRight, KeyCtx::default()), Action::Forward);
        assert_eq!(on_key(Key::CmdBracketLeft, editing), Action::Indent(true), "outdent");
        assert_eq!(on_key(Key::CmdBracketRight, editing), Action::Indent(false), "indent");
    }

    /// While a block is edited (its column has the keyboard) the keys that move and type are the run's; Esc closes the
    /// editor's layers and then finishes, as ⌘↩ does; ⌘Z and ⇧⌘Z are the column's undo. With the link picker open, its
    /// list takes ↑ ↓ ↩ and Tab, a find bar left open or not. The window's own keys stay, and a layer that has the
    /// keyboard keeps its keys.
    #[test]
    fn a_block_being_edited_has_the_keys_that_edit() {
        let editing = KeyCtx { editing: true, ..Default::default() };
        for k in [Key::Up, Key::Down, Key::Enter, Key::Space, Key::Left, Key::Right, Key::CmdUp, Key::CmdDown, Key::Tab] {
            assert_eq!(on_key(k, editing), Action::None, "{k:?} is the run's");
        }
        assert_eq!(on_key(Key::Esc, editing), Action::CloseLayer);
        assert_eq!(on_key(Key::CmdEnter, editing), Action::Commit);
        assert_eq!(on_key(Key::CmdZ, editing), Action::Undo);
        assert_eq!(on_key(Key::CmdShiftZ, editing), Action::Redo);
        let window = [
            (Key::CmdK, Action::OpenJump),
            (Key::CmdF, Action::OpenFind),
            (Key::CmdG, Action::FindStep(true)),
            (Key::CmdShiftG, Action::FindStep(false)),
            (Key::CmdW, Action::HideWindow),
            (Key::CmdQ, Action::Quit),
            (Key::CmdN, Action::NewNote),
        ];
        for (k, a) in window {
            assert_eq!(on_key(k, editing), a, "{k:?}");
        }
        let picking = KeyCtx { picking: true, ..editing };
        for k in [Key::Up, Key::Down, Key::Enter, Key::Tab] {
            assert_eq!(on_key(k, picking), Action::Pick(k));
        }
        assert_eq!(on_key(Key::Space, picking), Action::None);
        assert_eq!(on_key(Key::Esc, picking), Action::CloseLayer);
        // Nothing edited: the editor's keys do nothing, and the picker's are the page's.
        for k in [Key::CmdEnter, Key::CmdZ, Key::CmdShiftZ, Key::Tab] {
            assert_eq!(on_key(k, KeyCtx::default()), Action::None, "{k:?}");
        }
        assert_eq!(on_key(Key::Down, KeyCtx { picking: true, ..Default::default() }), Action::MoveSel(1));
        // A layer with the keyboard first.
        assert_eq!(on_key(Key::Up, KeyCtx { heat_focused: true, ..editing }), Action::HeatMove(0, -1));
        // The picker's keys come before an open find bar's or jump box's (the column has the keyboard: not theirs).
        assert_eq!(on_key(Key::Enter, KeyCtx { find_open: true, ..picking }), Action::Pick(Key::Enter));
        assert_eq!(on_key(Key::Down, KeyCtx { find_open: true, ..picking }), Action::Pick(Key::Down));
        assert_eq!(on_key(Key::Tab, KeyCtx { jump_open: true, ..picking }), Action::Pick(Key::Tab));
        assert_eq!(on_key(Key::Space, KeyCtx { find_open: true, ..picking }), Action::None);
    }

    /// The find bar (or the jump box) open while the column has the keyboard (the user clicked back into the text):
    /// the editor's keys stay the editor's, never the run's own undo nor a page's jump; the keys that type stay the
    /// run's.
    #[test]
    fn an_open_find_bar_leaves_the_editors_keys_to_the_editor() {
        for layer in [KeyCtx { find_open: true, editing: true, ..Default::default() }, KeyCtx { jump_open: true, editing: true, ..Default::default() }] {
            assert_eq!(on_key(Key::CmdZ, layer), Action::Undo);
            assert_eq!(on_key(Key::CmdShiftZ, layer), Action::Redo);
            assert_eq!(on_key(Key::CtrlY, layer), Action::Redo);
            assert_eq!(on_key(Key::CmdEnter, layer), Action::Commit);
            assert_eq!(on_key(Key::CmdBracketLeft, layer), Action::Indent(true));
            assert_eq!(on_key(Key::CmdBracketRight, layer), Action::Indent(false));
            for k in [Key::CmdUp, Key::CmdDown, Key::Up, Key::Down, Key::Enter, Key::Space, Key::Tab] {
                assert_eq!(on_key(k, layer), Action::None, "{k:?}");
            }
            assert_eq!(on_key(Key::Esc, layer), Action::CloseLayer);
        }
    }

    /// Ctrl+Y (the window sends it off macOS only, as the panel takes it) redoes in the column; nothing otherwise.
    #[test]
    fn ctrl_y_redoes_in_the_column() {
        assert_eq!(on_key(Key::CtrlY, KeyCtx { editing: true, ..Default::default() }), Action::Redo);
        assert_eq!(on_key(Key::CtrlY, KeyCtx::default()), Action::None);
        assert_eq!(on_key(Key::CtrlY, KeyCtx { editing: true, heat_focused: true, ..Default::default() }), Action::None);
    }

    #[test]
    fn esc_closes_layers_and_never_the_window() {
        for ctx in [
            KeyCtx { jump_open: true, ..Default::default() },
            KeyCtx { find_open: true, ..Default::default() },
            KeyCtx { editing: true, ..Default::default() },
        ] {
            assert_eq!(on_key(Key::Esc, ctx), Action::CloseLayer);
        }
        assert_eq!(on_key(Key::Esc, KeyCtx::default()), Action::None);
        assert_eq!(on_key(Key::CmdW, KeyCtx::default()), Action::HideWindow);
    }

    #[test]
    fn open_layers_own_the_text_editing_keys() {
        for ctx in [KeyCtx { jump_open: true, ..Default::default() }, KeyCtx { find_open: true, ..Default::default() }] {
            for k in [Key::Up, Key::Down, Key::Enter, Key::Space, Key::Left, Key::Right] {
                assert_eq!(on_key(k, ctx), Action::None, "{k:?}");
            }
        }
        assert_eq!(on_key(Key::Space, KeyCtx::default()), Action::Preview);
        assert_eq!(on_key(Key::Enter, KeyCtx::default()), Action::Edit);
        // The heat map with the keyboard keeps its arrows while the find bar is open; Esc still closes the bar.
        let heat = KeyCtx { find_open: true, heat_focused: true, ..Default::default() };
        assert_eq!(on_key(Key::Up, heat), Action::HeatMove(0, -1));
        assert_eq!(on_key(Key::Space, heat), Action::None);
        assert_eq!(on_key(Key::Esc, heat), Action::CloseLayer);
    }

    #[test]
    fn plain_keys_map() {
        let c = KeyCtx::default();
        assert_eq!(on_key(Key::Up, c), Action::MoveSel(-1));
        assert_eq!(on_key(Key::Down, c), Action::MoveSel(1));
        assert_eq!(on_key(Key::CmdUp, c), Action::JumpDay(-1));
        assert_eq!(on_key(Key::CmdDown, c), Action::JumpDay(1));
        assert_eq!(on_key(Key::CmdK, c), Action::OpenJump);
        assert_eq!(on_key(Key::CmdF, c), Action::OpenFind);
        assert_eq!(on_key(Key::CmdG, c), Action::FindStep(true));
        assert_eq!(on_key(Key::CmdShiftG, c), Action::FindStep(false));
        assert_eq!(on_key(Key::CmdQ, c), Action::Quit);
        assert_eq!(on_key(Key::CmdN, c), Action::NewNote);
        assert_eq!(on_key(Key::Left, c), Action::None);
    }

    /// ⌘⌫ moves the selected note to the Trash only from the page: while a block is edited, its picker open or not,
    /// and in an open find bar or jump box, it is theirs. ⌘Z undoes a pending delete while nothing is edited, and the
    /// column's undo stays the column's.
    #[test]
    fn cmd_backspace_trashes_from_the_page_and_cmd_z_undoes_it() {
        assert_eq!(on_key(Key::CmdBackspace, KeyCtx::default()), Action::TrashNote);
        assert_eq!(on_key(Key::CmdBackspace, KeyCtx { heat_focused: true, ..Default::default() }), Action::TrashNote);
        for ctx in [
            KeyCtx { editing: true, ..Default::default() },
            KeyCtx { editing: true, picking: true, ..Default::default() },
            KeyCtx { picking: true, ..Default::default() },
            KeyCtx { find_open: true, ..Default::default() },
            KeyCtx { jump_open: true, ..Default::default() },
        ] {
            assert_eq!(on_key(Key::CmdBackspace, ctx), Action::None, "{ctx:?}");
        }
        let pending = KeyCtx { trash_pending: true, ..Default::default() };
        assert_eq!(on_key(Key::CmdZ, pending), Action::UndoTrash);
        assert_eq!(on_key(Key::CmdZ, KeyCtx::default()), Action::None, "nothing pending");
        assert_eq!(on_key(Key::CmdZ, KeyCtx { editing: true, ..pending }), Action::Undo, "the column's");
        assert_eq!(on_key(Key::CmdZ, KeyCtx { find_open: true, ..pending }), Action::None, "the find bar's");
        assert_eq!(on_key(Key::CmdZ, KeyCtx { jump_open: true, ..pending }), Action::None, "the jump box's");
    }

    #[test]
    fn arrows_drive_the_heat_map_when_it_has_the_focus() {
        let c = KeyCtx { heat_focused: true, ..Default::default() };
        assert_eq!(on_key(Key::Left, c), Action::HeatMove(-1, 0));
        assert_eq!(on_key(Key::Right, c), Action::HeatMove(1, 0));
        assert_eq!(on_key(Key::Up, c), Action::HeatMove(0, -1));
        assert_eq!(on_key(Key::Down, c), Action::HeatMove(0, 1));
        assert_eq!(on_key(Key::Enter, c), Action::None);
        assert_eq!(on_key(Key::Space, c), Action::Preview);
    }
}

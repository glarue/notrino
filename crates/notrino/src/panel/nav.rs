//! Key decisions over the nav stack (pure; ports `state.ts` onKey).

use crate::panel::stack::{can_save, Level, Mode, Nav, Popup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Enter,
    Esc,
    CmdF,
    CmdE,
    CmdN,
    CmdEnter,
}

/// Editor facts the caller measures at key time.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyCtx {
    pub editor_empty: bool,
    pub caret_first_line: bool,
    pub caret_last_line: bool,
    pub alt: bool,
    /// A history or search row is selected (the controller derives it). With none, Enter and ↓ belong to the editor.
    pub has_selection: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavAction {
    OpenHistory { select_newest: bool },
    MoveOlder,
    MoveNewer,
    CloseHistory,
    /// Enter on the selected history row; see `History::draft_for_selected`.
    Pick,
    Hide,
    /// The editor keeps the key.
    Pass,
    /// A key WebKit consumes without acting (⌘F in a note, ⌘↩ in search, a blocked ⌘↩): swallow it, never pass it on.
    Ignore,
    OpenSearch,
    CloseSearch,
    /// Enter on a selected search row; ⌥ means append.
    OpenNote { append: bool },
    SearchOlder,
    SearchNewer,
    SwitchMode,
    NewNote,
    /// Esc in a Note: pop one level.
    Back,
    /// ⌘↩. For Compose, History and append the controller still gates on `can_save` (it knows about the shot).
    Save,
    ClosePopup,
}

pub fn on_key(nav: &Nav, key: NavKey, ctx: KeyCtx) -> NavAction {
    let top = nav.top();
    let free = ctx.alt || ctx.editor_empty || ctx.caret_first_line;
    match (top, key) {
        (_, NavKey::Esc) if nav.popup != Popup::None => NavAction::ClosePopup,
        (_, NavKey::CmdN) => NavAction::NewNote,
        (Level::Compose, NavKey::Esc) => NavAction::Hide,
        (Level::History, NavKey::Esc) => NavAction::CloseHistory,
        (Level::Search { .. }, NavKey::Esc) => NavAction::CloseSearch,
        (Level::Note(_), NavKey::Esc) => NavAction::Back,
        (Level::Note(_), NavKey::CmdF) => NavAction::Ignore,
        (_, NavKey::CmdF) => NavAction::OpenSearch,
        (Level::Note(_), NavKey::CmdE) => NavAction::SwitchMode,
        (_, NavKey::CmdE) => NavAction::Pass,
        (Level::Search { .. }, NavKey::CmdEnter) => NavAction::Ignore,
        (Level::Note(n), NavKey::CmdEnter) if n.mode == Mode::Edit && !can_save(top, ctx.editor_empty, false) => NavAction::Ignore,
        (_, NavKey::CmdEnter) => NavAction::Save,
        (Level::Note(_), _) => NavAction::Pass,
        (Level::Search { .. }, NavKey::Enter) if ctx.has_selection => NavAction::OpenNote { append: ctx.alt },
        (Level::Search { .. }, NavKey::Up) => NavAction::SearchOlder,
        (Level::Search { .. }, NavKey::Down) => NavAction::SearchNewer,
        (Level::Search { .. }, _) => NavAction::Pass,
        (Level::Compose, NavKey::Up) if free => NavAction::OpenHistory { select_newest: true },
        (Level::Compose, _) => NavAction::Pass,
        (Level::History, NavKey::Enter) if ctx.has_selection => NavAction::Pick,
        (Level::History, NavKey::Up) if free => NavAction::MoveOlder,
        (Level::History, NavKey::Down) if ctx.has_selection && (ctx.alt || ctx.editor_empty || ctx.caret_last_line) => NavAction::MoveNewer,
        (Level::History, _) => NavAction::Pass,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
use crate::panel::stack::{Mode, Nav, Popup};
use crate::service::NoteRefDto;

    fn ctx() -> KeyCtx {
        KeyCtx::default()
    }

    const C: char = 'c';
    const H: char = 'h';
    const S: char = 's';
    const N: char = 'n';
    fn nav(ks: &[char]) -> Nav {
        let mut n = Nav::new();
        for k in &ks[1..] {
            match k {
                'h' => n.open_history(),
                's' => n.open_search(),
                _ => n.open_note(Mode::Edit, NoteRefDto { id: "a".into(), rel_path: "a.md".into() }, "a".into(), None),
            }
        }
        n
    }
    fn sel() -> KeyCtx {
        KeyCtx { has_selection: true, ..ctx() }
    }

    #[test]
    fn nav_keys() {
        let open = NavAction::OpenHistory { select_newest: true };
        // Compose: up opens when empty, on the first line, or with alt; otherwise the editor keeps it.
        assert_eq!(on_key(&nav(&[C]), NavKey::Up, KeyCtx { editor_empty: true, ..ctx() }), open);
        assert_eq!(on_key(&nav(&[C]), NavKey::Up, KeyCtx { caret_first_line: true, ..ctx() }), open);
        assert_eq!(on_key(&nav(&[C]), NavKey::Up, KeyCtx { alt: true, ..ctx() }), open);
        assert_eq!(on_key(&nav(&[C]), NavKey::Up, ctx()), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C]), NavKey::Esc, ctx()), NavAction::Hide);
        assert_eq!(on_key(&nav(&[C]), NavKey::Down, ctx()), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C]), NavKey::Enter, ctx()), NavAction::Pass);
        // History.
        let h = KeyCtx { editor_empty: true, has_selection: true, ..ctx() };
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Up, h), NavAction::MoveOlder);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Down, h), NavAction::MoveNewer);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Esc, ctx()), NavAction::CloseHistory);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Enter, KeyCtx { has_selection: true, ..ctx() }), NavAction::Pick);
        // A multi-line draft in the editor keeps its own caret movement.
        let busy = KeyCtx { has_selection: true, ..ctx() };
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Up, busy), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Down, busy), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Down, KeyCtx { caret_last_line: true, ..busy }), NavAction::MoveNewer);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Up, KeyCtx { alt: true, ..busy }), NavAction::MoveOlder);
    }

    #[test]
    fn history_without_a_selection_leaves_enter_and_down_to_the_editor() {
        // A trackpad open leaves no selection: Return types in the editor, ↓ moves its caret.
        let none = KeyCtx { editor_empty: true, caret_last_line: true, ..ctx() };
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Enter, none), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Down, none), NavAction::Pass);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Down, KeyCtx { alt: true, ..none }), NavAction::Pass);
        // ↑ still starts the selection at the newest row, Esc still closes.
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Up, none), NavAction::MoveOlder);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Esc, none), NavAction::CloseHistory);
        // With a row selected Enter is taken (R19: a plain note's Enter is a consumed no-op downstream).
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Enter, KeyCtx { has_selection: true, ..none }), NavAction::Pick);
    }

    #[test]
    fn cmd_f_ignored_in_note() {
        assert_eq!(on_key(&nav(&[C, N]), NavKey::CmdF, ctx()), NavAction::Ignore);
        assert_eq!(on_key(&nav(&[C]), NavKey::CmdF, ctx()), NavAction::OpenSearch);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::CmdF, ctx()), NavAction::OpenSearch);
    }

    #[test]
    fn enter_in_search_opens_note_alt_appends() {
        let s = nav(&[C, S]);
        assert_eq!(on_key(&s, NavKey::Enter, sel()), NavAction::OpenNote { append: false });
        assert_eq!(on_key(&s, NavKey::Enter, KeyCtx { alt: true, ..sel() }), NavAction::OpenNote { append: true });
        assert_eq!(on_key(&s, NavKey::Enter, ctx()), NavAction::Pass);
    }

    #[test]
    fn up_in_note_passes() {
        let n = nav(&[C, N]);
        let k = KeyCtx { editor_empty: true, caret_first_line: true, caret_last_line: true, alt: true, has_selection: true };
        assert_eq!(on_key(&n, NavKey::Up, k), NavAction::Pass);
        assert_eq!(on_key(&n, NavKey::Down, k), NavAction::Pass);
        assert_eq!(on_key(&n, NavKey::Enter, k), NavAction::Pass);
    }

    #[test]
    fn search_up_down_move() {
        let s = nav(&[C, S]);
        assert_eq!(on_key(&s, NavKey::Up, ctx()), NavAction::SearchOlder);
        assert_eq!(on_key(&s, NavKey::Down, ctx()), NavAction::SearchNewer);
    }

    #[test]
    fn cmd_enter_in_search_ignored() {
        assert_eq!(on_key(&nav(&[C, S]), NavKey::CmdEnter, KeyCtx { editor_empty: false, ..sel() }), NavAction::Ignore);
    }

    #[test]
    fn cmd_enter_saves() {
        assert_eq!(on_key(&nav(&[C]), NavKey::CmdEnter, ctx()), NavAction::Save);
        // A fresh edit level has no base hash yet (note not loaded): blocked.
        assert_eq!(on_key(&nav(&[C, N]), NavKey::CmdEnter, ctx()), NavAction::Ignore);
        let mut n = nav(&[C, N]);
        n.note_mut().unwrap().base_hash = Some("h".into());
        n.note_mut().unwrap().conflict = true;
        assert_eq!(on_key(&n, NavKey::CmdEnter, ctx()), NavAction::Ignore);
        let mut n = nav(&[C, N]);
        n.note_mut().unwrap().base_hash = Some("h".into());
        assert_eq!(on_key(&n, NavKey::CmdEnter, ctx()), NavAction::Save);
    }

    #[test]
    fn esc_in_any_level_is_back() {
        assert_eq!(on_key(&nav(&[C]), NavKey::Esc, ctx()), NavAction::Hide);
        assert_eq!(on_key(&nav(&[C, H]), NavKey::Esc, ctx()), NavAction::CloseHistory);
        assert_eq!(on_key(&nav(&[C, S]), NavKey::Esc, ctx()), NavAction::CloseSearch);
        assert_eq!(on_key(&nav(&[C, N]), NavKey::Esc, ctx()), NavAction::Back);
        let mut n = nav(&[C, N]);
        n.popup = Popup::Tags;
        assert_eq!(on_key(&n, NavKey::Esc, ctx()), NavAction::ClosePopup);
        n.popup = Popup::Menu;
        assert_eq!(on_key(&nav(&[C]), NavKey::Esc, ctx()), NavAction::Hide);
        assert_eq!(on_key(&n, NavKey::Esc, ctx()), NavAction::ClosePopup);
        n.popup = Popup::ConfirmTrash;
        assert_eq!(on_key(&n, NavKey::Esc, ctx()), NavAction::ClosePopup, "Esc answers the prompt no");
        n.popup = Popup::Line;
        assert_eq!(on_key(&n, NavKey::Esc, ctx()), NavAction::ClosePopup, "Esc closes the full line");
        let mut c = nav(&[C]);
        c.popup = Popup::Line;
        assert_eq!(on_key(&c, NavKey::Esc, ctx()), NavAction::ClosePopup, "not the panel");
    }

    #[test]
    fn cmd_e_switches_only_in_note() {
        assert_eq!(on_key(&nav(&[C, N]), NavKey::CmdE, ctx()), NavAction::SwitchMode);
        for ks in [&[C][..], &[C, H], &[C, S]] {
            assert_eq!(on_key(&nav(ks), NavKey::CmdE, ctx()), NavAction::Pass);
        }
    }

    #[test]
    fn cmd_n_resets_everywhere() {
        for ks in [&[C][..], &[C, H], &[C, S], &[C, N]] {
            assert_eq!(on_key(&nav(ks), NavKey::CmdN, ctx()), NavAction::NewNote);
        }
    }
}

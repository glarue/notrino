//! Pure nav stack (ports `nav.ts`): levels, popup, Esc chain, leave-drafts. No UI imports.

use crate::service::NoteRefDto;
use notrino_core::drafts::DraftMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Edit,
    Append,
}

/// An edit of a note still in the cloud: its text is on its way, or didn't come (`NoteCtl::load`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    Downloading,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteLevel {
    pub mode: Mode,
    pub target: NoteRefDto,
    pub title: String,
    pub created: Option<String>,
    pub base_hash: Option<String>,
    /// Body as opened (edit mode); `None` until `open_note` answers or when the text came from a draft.
    pub loaded: Option<String>,
    pub conflict: bool,
    pub editable: bool,
    /// The file's stat as `loaded` was read (edit mode); `None` while nothing is loaded. A file whose stat is still this
    /// hasn't changed since (`NoteCtl::check_disk`).
    pub stamp: Option<notrino_core::dates::Stamp>,
    /// The note's file is still in the cloud: nothing was read (no hash, nothing loaded), and the fetch worker was
    /// asked for it; `None` once it's here, or never asked.
    pub fetch: Option<Fetch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Level {
    Compose,
    History,
    Search { query: String, selected: Option<usize> },
    Note(NoteLevel),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    None,
    Tags,
    Menu,
    /// The prompt before a delete (`Ctl::ask_trash`).
    ConfirmTrash,
    /// The bubble over a cut footer line, the line whole (`NavCtl::toggle_line`).
    Line,
}

#[derive(Debug)]
pub enum Back {
    PopupClosed,
    Popped(Level),
    /// Bare Compose: close the panel.
    Close,
}

#[derive(Clone, Debug)]
pub struct Nav {
    /// `[0]` is always `Compose`.
    pub stack: Vec<Level>,
    pub popup: Popup,
}

impl Default for Nav {
    fn default() -> Self {
        Self::new()
    }
}

impl Nav {
    pub fn new() -> Self {
        Nav { stack: vec![Level::Compose], popup: Popup::None }
    }

    pub fn top(&self) -> &Level {
        self.stack.last().expect("stack[0] is Compose")
    }

    pub fn top_mut(&mut self) -> &mut Level {
        self.stack.last_mut().expect("stack[0] is Compose")
    }

    pub fn note_mut(&mut self) -> Option<&mut NoteLevel> {
        match self.top_mut() {
            Level::Note(n) => Some(n),
            _ => None,
        }
    }

    /// One level up: popup, then the top level; `Close` only from bare Compose.
    pub fn back(&mut self) -> Back {
        if self.popup != Popup::None {
            self.popup = Popup::None;
            return Back::PopupClosed;
        }
        if self.stack.len() <= 1 {
            return Back::Close;
        }
        Back::Popped(self.stack.pop().expect("len > 1"))
    }

    fn push(&mut self, l: Level) {
        self.stack.push(l);
        self.popup = Popup::None;
    }

    /// Replaces a Note on top. A new level has no hash or body yet (`open_note` fills them).
    pub fn open_note(&mut self, mode: Mode, target: NoteRefDto, title: String, created: Option<String>) {
        if matches!(self.top(), Level::Note(_)) {
            self.stack.pop();
        }
        self.push(Level::Note(NoteLevel { mode, target, title, created, base_hash: None, loaded: None, conflict: false, editable: true, stamp: None, fetch: None }));
    }

    /// No-op on Search or Note.
    pub fn open_search(&mut self) {
        if matches!(self.top(), Level::Search { .. } | Level::Note(_)) {
            return;
        }
        self.push(Level::Search { query: String::new(), selected: None });
    }

    /// No-op unless the top is Compose.
    pub fn open_history(&mut self) {
        if matches!(self.top(), Level::Compose) {
            self.push(Level::History);
        }
    }

    pub fn close_history(&mut self) {
        if matches!(self.top(), Level::History) {
            self.stack.pop();
            self.popup = Popup::None;
        }
    }

    /// Edit and append swap; a note that can't be edited stays in append. True when the mode changed.
    pub fn switch_mode(&mut self) -> bool {
        let Some(n) = self.note_mut() else { return false };
        match n.mode {
            Mode::Append if !n.editable => false,
            Mode::Append => {
                n.mode = Mode::Edit;
                true
            }
            Mode::Edit => {
                n.mode = Mode::Append;
                n.conflict = false; // Overwrite / Keep both only exist in edit mode
                true
            }
        }
    }

    /// Pops to Compose; returns the popped levels, top first.
    pub fn reset(&mut self) -> Vec<Level> {
        self.popup = Popup::None;
        let mut out = Vec::new();
        while self.stack.len() > 1 {
            out.push(self.stack.pop().expect("len > 1"));
        }
        out
    }
}

/// The other mode's text while a Note is open (and the current text, stored by the caller on leave).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bufs {
    pub edit: Option<String>,
    pub append: Option<String>,
}

fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").trim_end().to_string()
}

/// "Unchanged" for the Esc rule: equal after CRLF -> LF, ignoring trailing whitespace; false without a loaded body.
pub fn unchanged(text: &str, loaded: Option<&str>) -> bool {
    loaded.is_some_and(|l| norm(text) == norm(l))
}

/// A draft to keep (`keep_draft`) while the panel stays open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftReq {
    pub text: String,
    pub target: Option<NoteRefDto>,
    pub mode: DraftMode,
    pub base_hash: Option<String>,
}

/// Drafts to keep when leaving a Note, from both buffers (the caller stores the current text into
/// its mode's buffer first). `saved`: that mode's text was just written, so it leaves no draft.
pub fn leave_drafts(n: &NoteLevel, bufs: &Bufs, saved: Option<Mode>) -> Vec<DraftReq> {
    let mut out = Vec::new();
    if saved != Some(Mode::Edit) {
        // A restored draft's text (`loaded` is None) is the user's even when the note can't be edited.
        if let (true, Some(h), Some(t)) = (n.editable || n.loaded.is_none(), &n.base_hash, &bufs.edit) {
            if !unchanged(t, n.loaded.as_deref()) {
                out.push(DraftReq { text: t.clone(), target: Some(n.target.clone()), mode: DraftMode::Edit, base_hash: Some(h.clone()) });
            }
        }
    }
    if saved != Some(Mode::Append) {
        if let Some(t) = bufs.append.as_ref().filter(|t| !t.trim().is_empty()) {
            out.push(DraftReq { text: t.clone(), target: Some(n.target.clone()), mode: DraftMode::Append, base_hash: None });
        }
    }
    out
}

/// `can_save` for a Note level, without wrapping (so cloning) it: its body can be large.
pub fn note_can_save(n: &NoteLevel, editor_empty: bool, has_shot: bool) -> bool {
    match n.mode {
        Mode::Edit => n.editable && n.base_hash.is_some() && !n.conflict,
        Mode::Append => !editor_empty || has_shot,
    }
}

/// state.ts `canSave`.
pub fn can_save(top: &Level, editor_empty: bool, has_shot: bool) -> bool {
    match top {
        Level::Note(n) => note_can_save(n, editor_empty, has_shot),
        Level::Search { .. } => false,
        _ => !editor_empty || has_shot,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::NoteRefDto;
    use notrino_core::drafts::DraftMode;

    fn r(id: &str) -> NoteRefDto {
        NoteRefDto { id: id.into(), rel_path: format!("{id}.md") }
    }
    fn note(nav: &mut Nav, mode: Mode, id: &str) {
        nav.open_note(mode, r(id), id.into(), None);
    }
    fn lvl(mode: Mode) -> NoteLevel {
        NoteLevel { mode, target: r("a"), title: "a".into(), created: None, base_hash: Some("h".into()), loaded: Some("body".into()), conflict: false, editable: true, stamp: None, fetch: None }
    }
    fn kinds(n: &Nav) -> Vec<&'static str> {
        n.stack
            .iter()
            .map(|l| match l {
                Level::Compose => "c",
                Level::History => "h",
                Level::Search { .. } => "s",
                Level::Note(_) => "n",
            })
            .collect()
    }

    #[test]
    fn esc_closes_popup_before_level() {
        let mut n = Nav::new();
        note(&mut n, Mode::Edit, "a");
        n.popup = Popup::Tags;
        assert!(matches!(n.back(), Back::PopupClosed));
        assert_eq!(kinds(&n), ["c", "n"]);
        assert_eq!(n.popup, Popup::None);
        n.popup = Popup::ConfirmTrash;
        assert!(matches!(n.back(), Back::PopupClosed));
        assert_eq!(kinds(&n), ["c", "n"], "the note stays under the prompt");
        assert_eq!(n.popup, Popup::None);
        n.popup = Popup::Line;
        assert!(matches!(n.back(), Back::PopupClosed));
        assert_eq!(kinds(&n), ["c", "n"], "the note stays under the full line");
        assert_eq!(n.popup, Popup::None);
    }

    #[test]
    fn esc_pops_one_level() {
        let mut n = Nav::new();
        n.open_history();
        note(&mut n, Mode::Edit, "a");
        assert!(matches!(n.back(), Back::Popped(Level::Note(_))));
        assert_eq!(kinds(&n), ["c", "h"]);
    }

    #[test]
    fn back_at_compose_closes() {
        let mut n = Nav::new();
        assert!(matches!(n.back(), Back::Close));
        assert_eq!(kinds(&n), ["c"]);
    }

    #[test]
    fn open_note_over_note_replaces() {
        let mut n = Nav::new();
        note(&mut n, Mode::Edit, "a");
        note(&mut n, Mode::Append, "b");
        assert_eq!(kinds(&n), ["c", "n"]);
        assert_eq!(n.note_mut().unwrap().target.id, "b");
    }

    #[test]
    fn open_search_refused_in_note() {
        let mut n = Nav::new();
        note(&mut n, Mode::Edit, "a");
        n.open_search();
        assert_eq!(kinds(&n), ["c", "n"]);
    }

    #[test]
    fn open_search_idempotent() {
        let mut n = Nav::new();
        n.open_search();
        n.open_search();
        assert_eq!(kinds(&n), ["c", "s"]);
    }

    #[test]
    fn open_history_only_from_compose() {
        let mut n = Nav::new();
        n.open_history();
        n.open_history();
        assert_eq!(kinds(&n), ["c", "h"]);
        n.close_history();
        assert_eq!(kinds(&n), ["c"]);
    }

    #[test]
    fn switch_mode_append_readonly_stays() {
        let mut n = Nav::new();
        note(&mut n, Mode::Append, "a");
        n.note_mut().unwrap().editable = false;
        assert!(!n.switch_mode());
        assert_eq!(n.note_mut().unwrap().mode, Mode::Append);
    }

    #[test]
    fn switch_to_append_clears_conflict() {
        let mut n = Nav::new();
        note(&mut n, Mode::Edit, "a");
        n.note_mut().unwrap().conflict = true;
        assert!(n.switch_mode());
        let l = n.note_mut().unwrap();
        assert_eq!(l.mode, Mode::Append);
        assert!(!l.conflict);
        assert!(n.switch_mode());
        assert_eq!(n.note_mut().unwrap().mode, Mode::Edit);
    }

    #[test]
    fn reset_pops_to_compose_top_first() {
        let mut n = Nav::new();
        n.open_history();
        note(&mut n, Mode::Edit, "a");
        n.popup = Popup::Menu;
        let popped = n.reset();
        assert!(matches!(popped[0], Level::Note(_)) && matches!(popped[1], Level::History));
        assert_eq!(kinds(&n), ["c"]);
        assert_eq!(n.popup, Popup::None);
    }

    #[test]
    fn unchanged_ignores_crlf_and_trailing_ws() {
        assert!(unchanged("a\r\nb  \n", Some("a\nb")));
        assert!(!unchanged("a", None));
        assert!(!unchanged("a", Some("b")));
    }

    #[test]
    fn leave_drafts_unchanged_edit_keeps_nothing() {
        let b = Bufs { edit: Some("body\r\n".into()), append: Some("  \n".into()) };
        assert!(leave_drafts(&lvl(Mode::Edit), &b, None).is_empty());
    }

    #[test]
    fn leave_drafts_changed_edit_and_append_both_kept() {
        let b = Bufs { edit: Some("body2".into()), append: Some("more".into()) };
        let d = leave_drafts(&lvl(Mode::Edit), &b, None);
        assert_eq!(
            d,
            vec![
                DraftReq { text: "body2".into(), target: Some(r("a")), mode: DraftMode::Edit, base_hash: Some("h".into()) },
                DraftReq { text: "more".into(), target: Some(r("a")), mode: DraftMode::Append, base_hash: None },
            ]
        );
        // Not editable or no hash: no edit draft.
        let mut l = lvl(Mode::Edit);
        l.editable = false;
        assert_eq!(leave_drafts(&l, &b, None).len(), 1);
        let mut l = lvl(Mode::Edit);
        l.base_hash = None;
        assert_eq!(leave_drafts(&l, &b, None).len(), 1);
    }

    #[test]
    fn leave_drafts_skips_saved_mode() {
        let b = Bufs { edit: Some("body2".into()), append: Some("more".into()) };
        let d = leave_drafts(&lvl(Mode::Edit), &b, Some(Mode::Edit));
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].mode, DraftMode::Append);
        let d = leave_drafts(&lvl(Mode::Edit), &b, Some(Mode::Append));
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].mode, DraftMode::Edit);
    }

    #[test]
    fn can_save_edit_blocked_by_conflict_or_missing_hash() {
        let ok = lvl(Mode::Edit);
        assert!(can_save(&Level::Note(ok.clone()), true, false));
        let mut c = ok.clone();
        c.conflict = true;
        assert!(!can_save(&Level::Note(c), false, true));
        let mut h = ok.clone();
        h.base_hash = None;
        assert!(!can_save(&Level::Note(h), false, true));
        let mut e = ok;
        e.editable = false;
        assert!(!can_save(&Level::Note(e), false, true));
        // Append / compose: need text or a shot.
        assert!(!can_save(&Level::Note(lvl(Mode::Append)), true, false));
        assert!(can_save(&Level::Note(lvl(Mode::Append)), true, true));
        assert!(can_save(&Level::Compose, false, false));
        assert!(!can_save(&Level::Search { query: String::new(), selected: None }, false, true));
    }

    #[test]
    fn restored_edit_draft_of_a_readonly_note_is_kept_on_leave() {
        let mut n = lvl(Mode::Edit);
        n.editable = false;
        n.loaded = None; // the text came from a restored draft
        let b = Bufs { edit: Some("mine".into()), append: None };
        let d = leave_drafts(&n, &b, None);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!((d[0].mode, d[0].text.as_str()), (DraftMode::Edit, "mine"));
        // A read-only note whose body was loaded has nothing of the user's to keep.
        n.loaded = Some("body".into());
        assert!(leave_drafts(&n, &b, None).is_empty());
    }

    #[test]
    fn note_can_save_matches_can_save() {
        for mode in [Mode::Edit, Mode::Append] {
            for editable in [false, true] {
                for hash in [None, Some("h".to_string())] {
                    for conflict in [false, true] {
                        for empty in [false, true] {
                            for shot in [false, true] {
                                let mut n = lvl(mode);
                                n.editable = editable;
                                n.base_hash = hash.clone();
                                n.conflict = conflict;
                                assert_eq!(note_can_save(&n, empty, shot), can_save(&Level::Note(n.clone()), empty, shot), "{mode:?} {editable} {hash:?} {conflict} {empty} {shot}");
                            }
                        }
                    }
                }
            }
        }
    }
}

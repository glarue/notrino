//! What the panel does by what is on top in it: where pictures go, whether it takes a drop, whether Discard applies, and
//! what the Save button would save.

/// What is on top in the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Top {
    /// The new note.
    Compose,
    /// The list of recent notes, over the new note's editor.
    List,
    Search,
    /// A note: appended to, or open in edit mode; `read_only` when it can't be edited.
    Note { append: bool, read_only: bool },
}

/// Where pictures coming into the panel (picked, pasted or dropped) go (`pictures_go_to`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PicturesTo {
    /// Compose's chips, which an append saves too.
    Compose,
    /// The note being edited, after the caret's line.
    Note,
}

/// Where pictures coming into the panel go now: compose's chips over compose and an append, the note over an edit.
/// `None` while the note on show can't be edited, and over the list or search (ruling R20: they take none, as they take
/// no drop).
pub fn pictures_go_to(top: Top) -> Option<PicturesTo> {
    match top {
        Top::Compose | Top::Note { append: true, .. } => Some(PicturesTo::Compose),
        Top::Note { append: false, read_only } => (!read_only).then_some(PicturesTo::Note),
        Top::List | Top::Search => None,
    }
}

/// The panel takes files dropped on it: it shows compose (a new note), or a note (appended to, or edited). Over the list
/// or search a drop is nothing, and so is one while the panel hides (its collapse still on screen: the hide kept the
/// draft already).
pub fn takes_drops(visible: bool, top: Top) -> bool {
    visible && matches!(top, Top::Compose | Top::Note { .. })
}

/// Where pictures picked in the panel go (`picked_for`), read when the dialog opens and again when it closes: once it
/// changed, they aren't attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PickedFor {
    pub to: PicturesTo,
    /// The panel's show (`Compose::show_seq`).
    pub show: u64,
    /// For the note being edited, which one the editor shows (the UI's count of what it was given to show).
    pub note: Option<u64>,
}

/// Where pictures picked now would go, in the panel's show `show` with the editor's note `note`; `None` while the panel
/// is hidden, and where it takes no pictures (`pictures_go_to`).
pub fn picked_for(visible: bool, top: Top, show: u64, note: u64) -> Option<PickedFor> {
    let to = pictures_go_to(top).filter(|_| visible)?;
    Some(PickedFor { to, show, note: (to == PicturesTo::Note).then_some(note) })
}

/// Discard applies now: compose or the list is on top (no note), and the box holds a draft reopened from the list
/// (`discardable`: `Compose::discardable`).
pub fn discard_shown(top: Top, discardable: bool) -> bool {
    discardable && matches!(top, Top::Compose | Top::List)
}

/// The footer's Save button, by what a press on it would do (what a save did is `service::SaveKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveButton {
    /// Saves the box as a new note.
    New,
    /// Saves the note being edited.
    Edit,
    /// Adds the text to the note.
    Append,
}

impl SaveButton {
    /// The button's text.
    pub fn label(self) -> &'static str {
        match self {
            SaveButton::New => "Save",
            SaveButton::Edit => "Save edit",
            SaveButton::Append => "Append",
        }
    }
}

/// The Save button with `top` on top; `None` over search, which has nothing to save.
pub fn save_button(top: Top) -> Option<SaveButton> {
    match top {
        Top::Compose | Top::List => Some(SaveButton::New),
        Top::Note { append: true, .. } => Some(SaveButton::Append),
        Top::Note { append: false, .. } => Some(SaveButton::Edit),
        Top::Search => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPEND: Top = Top::Note { append: true, read_only: false };
    const EDIT: Top = Top::Note { append: false, read_only: false };
    const READ_ONLY: Top = Top::Note { append: false, read_only: true };
    const ALL: [Top; 6] = [Top::Compose, Top::List, Top::Search, APPEND, EDIT, READ_ONLY];

    #[test]
    fn pictures_go_where_the_slint_app_sends_them() {
        let want = [Some(PicturesTo::Compose), None, None, Some(PicturesTo::Compose), Some(PicturesTo::Note), None];
        assert_eq!(ALL.map(pictures_go_to), want);
        assert_eq!(pictures_go_to(Top::Note { append: true, read_only: true }), Some(PicturesTo::Compose), "an append writes no note text");
        // Picked, they go the same way.
        assert_eq!(ALL.map(|t| picked_for(true, t, 1, 1).map(|p| p.to)), want);
    }

    /// Shown, over compose or any note; what a note that can't be edited takes is `pictures_go_to`'s answer: nothing.
    #[test]
    fn drops_count_only_while_shown_over_compose_or_a_note() {
        assert_eq!(ALL.map(|t| takes_drops(true, t)), [true, false, false, true, true, true]);
        assert_eq!(ALL.map(|t| takes_drops(false, t)), [false; 6], "while the panel hides");
    }

    #[test]
    fn pictures_picked_for_another_show_or_note_are_not_for_this_one() {
        let asked = picked_for(true, EDIT, 3, 7);
        assert_eq!(asked, Some(PickedFor { to: PicturesTo::Note, show: 3, note: Some(7) }));
        assert_eq!(picked_for(true, EDIT, 3, 7), asked, "still there");
        assert_ne!(picked_for(true, EDIT, 3, 8), asked, "another note");
        assert_ne!(picked_for(true, EDIT, 4, 7), asked, "another show");
        assert_ne!(picked_for(true, Top::Compose, 3, 7), asked, "the note left");
        assert_eq!(picked_for(false, EDIT, 3, 7), None, "the panel hid");
        // Compose's chips are the show's: a note opened and left since changes nothing.
        let asked = picked_for(true, Top::Compose, 3, 7);
        assert_eq!(asked, Some(PickedFor { to: PicturesTo::Compose, show: 3, note: None }));
        assert_eq!(picked_for(true, Top::Compose, 3, 9), asked);
        assert_ne!(picked_for(true, Top::Compose, 4, 7), asked, "another show");
        assert_eq!(picked_for(false, Top::Compose, 3, 7), None, "the panel hid");
    }

    #[test]
    fn discard_shows_over_compose_and_the_list_for_a_reopened_draft_only() {
        assert_eq!(ALL.map(|t| discard_shown(t, true)), [true, true, false, false, false, false]);
        assert_eq!(ALL.map(|t| discard_shown(t, false)), [false; 6], "fresh typing, or an empty box");
    }

    #[test]
    fn the_save_button_is_named_for_what_it_does() {
        let label = |t| save_button(t).map(SaveButton::label);
        assert_eq!(ALL.map(label), [Some("Save"), Some("Save"), None, Some("Append"), Some("Save edit"), Some("Save edit")]);
    }
}

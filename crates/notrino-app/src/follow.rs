//! An open note follows its file (spec "Open notes"): when the file changes on disk under the panel's note view or
//! Browse's editor, the text it shows is reloaded, merged with the edits not saved yet, or left for the conflict bar.

use notrino_core::merge::{merge_exact, Merged};

use crate::panel::stack::unchanged;

/// What becomes of an open note's text when its file changed on disk (`follow`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskChange {
    /// The file's body is the one the editor started from: nothing to show.
    Same,
    /// The editor has no edits of its own: it shows the file's body.
    Reload(String),
    /// The editor's edits and the file's merged cleanly: it shows this text.
    Merged(String),
    /// They didn't: the conflict bar shows.
    Conflict,
}

/// `opened` is the body the editor started from, `editor` its text now, `disk` the file's body now. A file whose body
/// is still `opened` is `Same`; an editor with no edits (`unchanged`, as the Esc rule reads it) takes the file's body;
/// otherwise the edits merge with the file's, `opened` the base they share (`merge_exact`, the file's line endings).
/// That base is exact, never an older version, so two insertions at one place both go in, unless they share a
/// non-blank line: they can't be one edit doubled.
pub fn follow(opened: &str, editor: &str, disk: &str) -> DiskChange {
    if disk == opened {
        return DiskChange::Same;
    }
    if unchanged(editor, Some(opened)) {
        return DiskChange::Reload(disk.to_string());
    }
    match merge_exact(opened, disk, editor) {
        Merged::Clean(t) => DiskChange::Merged(t),
        Merged::Conflicted(_) => DiskChange::Conflict,
    }
}

/// What a save of `text` that met a change on disk writes instead (`service::save_edit_merging`), by `follow`'s rules
/// from `opened`, the body the editor started from, to `disk`, the file's body now: `text` itself while the file's body
/// is still `opened` (only its front matter changed), the file's body when `text` held no edits, what merged; `None`
/// when they don't merge.
pub fn merged_for_save(opened: &str, text: &str, disk: &str) -> Option<String> {
    match follow(opened, text, disk) {
        DiskChange::Same => Some(text.to_string()),
        DiskChange::Reload(t) | DiskChange::Merged(t) => Some(t),
        DiskChange::Conflict => None,
    }
}

/// Byte `at` of `old` (its caret), on the same line of `new`: the same line index, the last line when `new` has fewer,
/// and the same byte in that line, at most its end (before a character it would split).
pub fn same_line(old: &str, at: usize, new: &str) -> usize {
    let mut at = at.min(old.len());
    while !old.is_char_boundary(at) {
        at -= 1;
    }
    let line = old[..at].matches('\n').count();
    let col = at - old[..at].rfind('\n').map_or(0, |i| i + 1);
    let starts: Vec<usize> = std::iter::once(0).chain(new.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let start = starts[line.min(starts.len() - 1)];
    let rest = &new[start..];
    let line_text = rest.split('\n').next().unwrap_or_default();
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    let mut to = col.min(line_text.len());
    while !line_text.is_char_boundary(to) {
        to -= 1;
    }
    start + to
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unchanged_editor_reloads() {
        assert_eq!(follow("a\nb", "a\nb", "a\nb\ntheirs"), DiskChange::Reload("a\nb\ntheirs".into()));
        assert_eq!(follow("a\nb", "a\r\nb  \n", "theirs"), DiskChange::Reload("theirs".into()), "unchanged as the Esc rule reads it");
    }

    /// A line typed at the end while an append lands there: the base is exact, so both go in, in byte order, whichever
    /// side each is on.
    #[test]
    fn unsaved_edits_merge_with_the_disk() {
        let (typed, appended) = ("a\nmine", "a\n\n*+ 2026-11-23 10:42*\ntheirs");
        let both = DiskChange::Merged("a\n\n*+ 2026-11-23 10:42*\ntheirs\nmine".into());
        assert_eq!(follow("a", typed, appended), both);
        assert_eq!(follow("a", appended, typed), both);
    }

    #[test]
    fn edits_to_the_same_line_conflict() {
        assert_eq!(follow("a\nb", "a\nmine", "a\ntheirs"), DiskChange::Conflict);
    }

    /// What a save that met a change on disk writes instead: the text itself while the file's body is still the one
    /// opened, the file's body when the text held no edits, what merged, and nothing for a conflict.
    #[test]
    fn merged_for_save_follows_follow() {
        assert_eq!(merged_for_save("a", "a mine", "a"), Some("a mine".to_string()), "Same: the text");
        assert_eq!(merged_for_save("a\nb", "a\nb", "a\nb\ntheirs"), Some("a\nb\ntheirs".to_string()), "Reload");
        assert_eq!(merged_for_save("a\nb\nc\n", "a\nb\nc2\n", "a2\nb\nc\n"), Some("a2\nb\nc2\n".to_string()), "Merged");
        assert_eq!(merged_for_save("a\nb", "a\nmine", "a\ntheirs"), None, "Conflict");
    }

    #[test]
    fn the_same_disk_text_is_nothing() {
        assert_eq!(follow("a", "a mine", "a"), DiskChange::Same);
        assert_eq!(follow("a", "a", "a"), DiskChange::Same);
    }

    #[test]
    fn the_caret_keeps_its_line_and_its_place_in_it() {
        let old = "one\ntwo\nthree";
        let at = old.find("wo").unwrap();
        assert_eq!(same_line(old, at, "ONE, theirs\ntwo!\nthree"), "ONE, theirs\nt".len(), "line 1, byte 1");
        assert_eq!(same_line(old, old.len(), "one\ntwo\nth"), "one\ntwo\nth".len(), "at most the line's end");
        assert_eq!(same_line(old, old.len(), "one"), 3, "fewer lines: the last one");
        assert_eq!(same_line(old, 0, ""), 0);
        assert_eq!(same_line("a\nbcd", 4, "a\r\nb\r\nc"), "a\r\nb".len(), "never between \\r and \\n");
        assert_eq!(same_line("a\nxyz", 5, "a\néé"), "a\né".len(), "never inside a character");
        assert_eq!(same_line("ab", 9, "abc"), 2, "a caret past the end is at the end");
    }
}

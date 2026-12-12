//! Recognizing copies of notes by file name alone: the conflict copies outside sync programs make, and
//! Nōtrino's own held copies. Matchers are hand-written on `&str`; digits are ASCII digits.

use chrono::{DateTime, FixedOffset};
use std::path::{Path, PathBuf};

/// What a copy's name says about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyName {
    /// A sync program's conflict copy, known from its name alone; `note` is the `<stem>.md` beside it.
    Definite { note: PathBuf },
    /// Nōtrino's held copy (Resolve…, Undo, an unclean duplicate merge): it always waits for a choice.
    Held { note: PathBuf },
}

const HELD_WORD: &str = "notrino conflict ";
const CONFLICTED: &str = "conflicted copy ";

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// `s` without a trailing `YYYY-MM-DD`, when it ends with one.
fn strip_date(s: &str) -> Option<&str> {
    let at = s.len().checked_sub(10)?;
    (s.is_char_boundary(at) && is_date(&s[at..])).then(|| &s[..at])
}

/// `s` without a trailing `<sep><exactly n digits>`.
fn strip_digits(s: &str, sep: char, n: usize) -> Option<&str> {
    let at = s.len().checked_sub(n + 1)?;
    (s.is_char_boundary(at) && s[at..].starts_with(sep) && s[at + 1..].len() == n && digits(&s[at + 1..]))
        .then(|| &s[..at])
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Syncthing: one or more `.sync-conflict-DATE-TIME-ID` suffixes; the stem before the first.
fn syncthing(s: &str) -> Option<&str> {
    const WORD: &str = ".sync-conflict-";
    let len = WORD.len() + 8 + 1 + 6 + 1 + 7;
    let mut rest = s;
    let mut any = false;
    while let Some(at) = rest.len().checked_sub(len).filter(|&at| rest.is_char_boundary(at)) {
        let ok = rest[at..].starts_with(WORD) && {
            let b = &rest.as_bytes()[at + WORD.len()..];
            b[..8].iter().all(u8::is_ascii_digit)
                && b[8] == b'-'
                && b[9..15].iter().all(u8::is_ascii_digit)
                && b[15] == b'-'
                && b[16..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        };
        if !ok {
            break;
        }
        rest = &rest[..at];
        any = true;
    }
    any.then_some(rest)
}

/// Dropbox: the part after ` (`, e.g. `Ana's conflicted copy 2026-11-21 (1))`.
fn dropbox(tail: &str) -> bool {
    let Some(body) = tail.strip_suffix(')') else { return false };
    let with_n = body.rfind(" (").and_then(|at| body[at + 2..].strip_suffix(')').filter(|n| digits(n)).map(|_| &body[..at]));
    [Some(body), with_n].into_iter().flatten().any(|b| {
        let Some(b) = strip_date(b) else { return false };
        let Some(b) = b.strip_suffix(' ') else { return false };
        let at = b.len().saturating_sub(CONFLICTED.len() - 1);
        if !b.is_char_boundary(at) || !b[at..].eq_ignore_ascii_case(&CONFLICTED[..CONFLICTED.len() - 1]) {
            return false;
        }
        let b = &b[..at];
        let who = b.strip_suffix("'s ").or_else(|| b.strip_suffix("’s "));
        who.is_some_and(|w| !w.is_empty())
    })
}

/// Nextcloud: `conflicted copy [user ]DATE HHMMSS)`.
fn nextcloud(tail: &str) -> bool {
    let Some(b) = tail.strip_suffix(')').and_then(|b| strip_digits(b, ' ', 6)) else { return false };
    if !starts_with_ci(b, CONFLICTED) {
        return false;
    }
    let Some(user) = strip_date(&b[CONFLICTED.len()..]) else { return false };
    user.is_empty() || user.strip_suffix(' ').is_some_and(|u| !u.is_empty())
}

/// Obsidian Sync: `Conflicted copy DEVICE 12digits)`.
fn obsidian(tail: &str) -> bool {
    let Some(b) = tail.strip_suffix(')').and_then(|b| strip_digits(b, ' ', 12)) else { return false };
    starts_with_ci(b, CONFLICTED) && b.len() > CONFLICTED.len()
}

/// Nōtrino's held copy: `notrino conflict DATE HHMMSS)`.
fn held(tail: &str) -> bool {
    let Some(b) = tail.strip_suffix(')').and_then(|b| strip_digits(b, ' ', 6)) else { return false };
    b.strip_prefix(HELD_WORD).is_some_and(is_date)
}

/// The stem a name's parenthesized suffix hangs off, when `matches` accepts the text after ` (`; the last
/// such ` (` wins.
fn paren_stem(s: &str, matches: impl Fn(&str) -> bool) -> Option<&str> {
    s.rmatch_indices(" (").map(|(i, _)| i).find(|&i| matches(&s[i + 2..])).map(|i| &s[..i])
}

/// What `rel`'s file name says about it: a copy of the note `<stem>.md` beside it, or nothing.
pub fn copy_name(rel: &Path) -> Option<CopyName> {
    let name = rel.file_name()?.to_str()?;
    let s = name.strip_suffix(".md")?;
    let note_of = |stem: &str| (!stem.is_empty()).then(|| rel.with_file_name(format!("{stem}.md")));
    if let Some(note) = paren_stem(s, held).and_then(note_of) {
        return Some(CopyName::Held { note });
    }
    let definite = syncthing(s)
        .or_else(|| paren_stem(s, |t| dropbox(t) || nextcloud(t) || obsidian(t)))
        .or_else(|| s.strip_suffix(" [Conflict]"))
        .and_then(note_of)?;
    Some(CopyName::Definite { note: definite })
}

fn stem(p: &Path) -> Option<&str> {
    p.file_name()?.to_str()?.strip_suffix(".md")
}

/// True when `rel`'s name is `note`'s stem plus a same-id copy suffix, in the same folder (the id decides elsewhere).
pub fn is_same_id_copy(rel: &Path, note: &Path) -> bool {
    if rel.parent() != note.parent() {
        return false;
    }
    let (Some(s), Some(n)) = (stem(rel), stem(note)) else { return false };
    if n.is_empty() || !s.is_char_boundary(n.len()) || !s.starts_with(n) {
        return false;
    }
    let suffix = &s[n.len()..];
    // iCloud and Finder: " 2".
    if let Some(d) = suffix.strip_prefix(' ') {
        if (1..=4).contains(&d.len()) && digits(d) {
            return true;
        }
    }
    // OneDrive: "-COMPUTERNAME", maybe "-2" after.
    if let Some(words) = suffix.strip_prefix('-') {
        let pieces: Vec<&str> = words.split('-').collect();
        if pieces.iter().all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            && pieces.iter().any(|w| w.bytes().any(|b| b.is_ascii_alphabetic()))
        {
            return true;
        }
    }
    // Dropbox in other languages: " (… DATE …)".
    if let Some(inner) = suffix.strip_prefix(" (").and_then(|t| t.strip_suffix(')')) {
        return (0..inner.len()).any(|i| inner.is_char_boundary(i) && inner.get(i..i + 10).is_some_and(is_date));
    }
    false
}

/// The held copy's path for `note`: `<stem> (notrino conflict YYYY-MM-DD HHMMSS).md` beside it.
pub fn held_copy_name(note: &Path, at: DateTime<FixedOffset>) -> PathBuf {
    let stem = stem(note).unwrap_or_default();
    note.with_file_name(format!("{stem} ({HELD_WORD}{}).md", at.format("%Y-%m-%d %H%M%S")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(p: &str) -> Option<CopyName> {
        Some(CopyName::Definite { note: PathBuf::from(p) })
    }

    #[test]
    fn copy_names() {
        for (name, note) in [
            ("a/n.sync-conflict-20261108-123456-ABCDEFG.md", "a/n.md"),
            ("n.sync-conflict-20261108-123456-ABCDEFG.sync-conflict-20261109-000000-ZZZZZZZ.md", "n.md"),
            ("n (Graham's conflicted copy 2026-11-21).md", "n.md"),
            ("n (Graham’s conflicted copy 2026-11-21 (1)).md", "n.md"),
            ("a/b (Ana's Conflicted Copy 2026-11-21).md", "a/b.md"),
            ("n (conflicted copy 2026-11-21 104233).md", "n.md"),
            ("n (conflicted copy ana 2026-11-21 104233).md", "n.md"),
            ("n (Conflicted copy MacBook 202611211042).md", "n.md"),
            ("n [Conflict].md", "n.md"),
        ] {
            assert_eq!(copy_name(Path::new(name)), def(note), "{name}");
        }
        assert_eq!(
            copy_name(Path::new("n (notrino conflict 2026-11-23 104205).md")),
            Some(CopyName::Held { note: PathBuf::from("n.md") })
        );
    }

    #[test]
    fn look_alikes_are_not_copies_by_name() {
        for name in [
            "Meeting 2.md",
            "1042-grocery-list.md",
            "note copy.md",
            "n.sync-conflict-x.md",
            "n (conflicted copy).md",
            " [Conflict].md",
            "n (notrino conflict 2026-11-23).md",
            "n.txt",
        ] {
            assert_eq!(copy_name(Path::new(name)), None, "{name}");
        }
    }

    #[test]
    fn same_id_suffixes() {
        for (a, b) in [
            ("Meeting 2.md", "Meeting.md"),
            ("1042-grocery-list.md", "1042-grocery.md"),
            ("x-DESKTOP-AB12.md", "x.md"),
            ("x-DESKTOP-AB12-2.md", "x.md"),
            ("x (Kopie in Konflikt von Ana 2026-11-21).md", "x.md"),
        ] {
            assert!(is_same_id_copy(Path::new(a), Path::new(b)), "{a}");
        }
        for (a, b) in [("a/Meeting 2.md", "Meeting.md"), ("note copy.md", "note.md"), ("x-2.md", "x.md"), ("x.md", "x.md")] {
            assert!(!is_same_id_copy(Path::new(a), Path::new(b)), "{a}");
        }
    }

    #[test]
    fn held_names_round_trip() {
        let at = DateTime::parse_from_rfc3339("2026-11-23T10:42:05-08:00").unwrap();
        let held = held_copy_name(Path::new("2026/11/x.md"), at);
        assert_eq!(held, PathBuf::from("2026/11/x (notrino conflict 2026-11-23 104205).md"));
        assert_eq!(copy_name(&held), Some(CopyName::Held { note: PathBuf::from("2026/11/x.md") }));
    }
}

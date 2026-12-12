//! A note read formatted: what the panel's reading view shows of a note opened from the list or search, until an edit
//! starts (`NoteCtl`). It is parsed once per open, whole, as Browse parses a note (`parse_blocks`): a note shown as a
//! column with its pictures at their places, the column's (`ColumnCtl::reading`). It is drawn with Browse's lines
//! (`lines::bline`), so a theme switch redraws it from the rows kept here, its pictures as the column shows them. A link
//! in it does what Browse's does (`link_to`).
use std::path::{Path, PathBuf};

use notrino_core::blocks::{link_target, parse_blocks, Block, Line, LineKind, LinkTarget};
use notrino_core::links::{link_row, RawLink, Resolved};
use notrino_core::pages::PageUri;
use notrino_core::pictures::PictureLine;
use notrino_core::tags::extract_tags;

use crate::lines::{bline, Ink};
use crate::BLine;

/// One row of the reading view, in order: a line of text, or a picture at its place.
#[derive(Debug)]
pub(crate) enum ReadRow {
    Text(Line),
    Picture,
}

/// What a note being read shows: its rows, and the length of the body they came from (the editor's text: a body byte
/// is an editor byte), where a click below the last row puts the caret.
#[derive(Debug)]
pub(crate) struct Reading {
    pub(crate) rows: Vec<ReadRow>,
    pub(crate) body_len: usize,
    /// The first row is bold, as a Browse block's first line is (`first_bold`): it is a line, and more rows follow.
    pub(crate) titled: bool,
}

/// What a link in a note being read does (`link_to`).
#[derive(Debug, PartialEq)]
pub(crate) enum LinkTo {
    /// A web address: the browser opens it.
    Web(String),
    /// The one note the link leads to (its path from the root): it opens in the panel.
    Note(PathBuf),
    /// Browse opens there.
    Browse(BrowseLink),
    /// A tag, as the note writes it (no `#`): it is searched, as its pill's click searches it.
    Tag(String),
}

/// Where Browse opens for a link in a note the panel reads (`Ctl::set_browse_link_hook`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BrowseLink {
    /// A link to a page: that page.
    Page(PageUri),
    /// A link several notes match: the note it is in (its path from the root), the link's chip listing them. `link` is
    /// its target as the markup has it (`blocks::link_target`).
    Ambiguous { note: PathBuf, link: String },
}

impl Reading {
    /// `body` as the reading view shows it in the single editor, no line of it a picture; `None` when it shows nothing
    /// (a blank body, a rule alone).
    pub(crate) fn of(body: &str) -> Option<Reading> {
        Reading::with_pictures(body, &|_| None)
    }

    /// `body` as the reading view shows it, its pictures the lines `classify` finds (a column's: `ColumnCtl::reading`),
    /// each at its place. It is parsed once, whole, so only its first line can be a title. `None` when it has no text to
    /// show (a blank body, a rule alone, pictures alone).
    pub(crate) fn with_pictures(body: &str, classify: &dyn Fn(&str) -> Option<(PictureLine, PathBuf)>) -> Option<Reading> {
        let rows: Vec<ReadRow> = parse_blocks(body, classify)
            .blocks
            .into_iter()
            .map(|b| match b {
                Block::Line(l) => ReadRow::Text(l),
                Block::Picture { .. } => ReadRow::Picture,
            })
            .collect();
        let titled = matches!(rows.first(), Some(ReadRow::Text(_))) && rows.len() > 1;
        let text = rows.iter().any(|r| matches!(r, ReadRow::Text(_)));
        text.then_some(Reading { rows, body_len: body.len(), titled })
    }

    /// Its rows as the view draws them, inline tags in `ink`, its pictures as `pictures` has them, in order (the
    /// column's: `ColumnCtl::picture_lines`); a picture past those is its place alone.
    pub(crate) fn lines(&self, ink: &Ink, pictures: &[BLine]) -> Vec<BLine> {
        let mut pictures = pictures.iter();
        self.rows
            .iter()
            .map(|r| match r {
                ReadRow::Text(l) => bline(l, &ink.tags),
                ReadRow::Picture => pictures.next().cloned().unwrap_or_else(|| BLine { kind: 6, ..Default::default() }),
            })
            .collect()
    }

    /// Where its pictures are among its rows, in order.
    pub(crate) fn picture_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().enumerate().filter_map(|(k, r)| matches!(r, ReadRow::Picture).then_some(k))
    }
}

/// What `link` (a link's target as the markup has it: `link_target`) does in the note at `rel` from the root, whose
/// body is `body`: what Browse does with it. A web address opens; a link to a note is resolved as Browse resolves its
/// chip (`resolve`: `Index::resolve_link`, `None` when the index couldn't say) and opens its one note, or Browse at its
/// page, or Browse listing the notes it matches (it never picks one); a tag is searched, as the note first writes it
/// (its link has only its key). `None`: it does nothing (a link to no note, one to a file that is no note, anything
/// else).
pub(crate) fn link_to(rel: &Path, body: &str, link: &str, resolve: impl FnOnce(&RawLink) -> Option<Resolved>) -> Option<LinkTo> {
    match link_target(link) {
        LinkTarget::Web(url) => Some(LinkTo::Web(url)),
        LinkTarget::Tag(key) => Some(LinkTo::Tag(extract_tags(body).into_iter().find(|t| t.key == key).map_or(key, |t| t.display))),
        LinkTarget::Note { wiki, dest } => match resolve(&link_row(rel, wiki, &dest)?)? {
            Resolved::Note(to) => Some(LinkTo::Note(to)),
            Resolved::Page(page) => Some(LinkTo::Browse(BrowseLink::Page(page))),
            Resolved::Ambiguous(_) => Some(LinkTo::Browse(BrowseLink::Ambiguous { note: rel.to_path_buf(), link: link.to_string() })),
            Resolved::Unresolved => None,
        },
        LinkTarget::Other => None,
    }
}

/// Where a click in the reading view puts the caret in the body (`body_len` long): a char boundary of it. On row `row`
/// (`None`: below the last), `press` the text a press landed in and where (`take_press_offset`). A line's text the press
/// landed in: the character it landed on, in the Markdown under it (`Line::source_at`; past the text's end, the line's
/// end). Elsewhere on a line (beside its text, a gap) or on a list item's marker: the line's start, past its marker. A
/// picture: the start of the next line, else the body's end. Below the last row: the body's end.
pub(crate) fn caret_for(rows: &[ReadRow], row: Option<usize>, press: Option<(&str, usize)>, body_len: usize) -> usize {
    match row.and_then(|i| Some((i, rows.get(i)?))) {
        Some((_, ReadRow::Text(l))) => {
            let at = match press {
                Some((text, at)) if text == l.text => text.floor_char_boundary(at.min(text.len())),
                _ => 0,
            };
            l.source_at(at.max(text_start(l)))
        }
        Some((i, ReadRow::Picture)) => rows[i..]
            .iter()
            .find_map(|r| match r {
                ReadRow::Text(l) => Some(l.source_at(text_start(l))),
                ReadRow::Picture => None,
            })
            .unwrap_or(body_len),
        None => body_len,
    }
}

/// Where line `l`'s own text starts: past a list item's marker (`• `, `1. `, `☐ ` or `☑ `, what `parse_blocks` shows
/// for its Markdown marker), so a caret there types in the item, not before it.
fn text_start(l: &Line) -> usize {
    match l.kind {
        LineKind::ListItem { .. } => l.text.find(' ').map_or(l.text.len(), |i| i + 1),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_reads_as_its_lines_in_order() {
        let r = Reading::of("Cabin weekend\n**Pack** it\n\n- oat milk").unwrap();
        let texts: Vec<String> = r.lines(&Ink::default(), &[]).iter().map(|l| l.text.to_string()).collect();
        assert_eq!(texts, ["Cabin weekend", "Pack it", "• oat milk"]);
        assert!(r.titled);
        assert_eq!(r.body_len, "Cabin weekend\n**Pack** it\n\n- oat milk".len());
    }

    #[test]
    fn one_line_is_no_title_and_a_blank_body_reads_nothing() {
        assert!(!Reading::of("just this").unwrap().titled);
        for blank in ["", "\n\n", "  \n", "---"] {
            assert!(Reading::of(blank).is_none(), "{blank:?}");
        }
    }

    /// Line `i` of `r`'s rows.
    fn line(r: &Reading, i: usize) -> &Line {
        match &r.rows[i] {
            ReadRow::Text(l) => l,
            ReadRow::Picture => panic!("row {i} is a picture"),
        }
    }

    #[test]
    fn a_press_on_a_line_puts_the_caret_on_its_character() {
        let body = "x\n\n- oat milk";
        let r = Reading::of(body).unwrap();
        let item = line(&r, 1).text.as_str();
        assert_eq!(item, "• oat milk", "the press's text is the line's, its marker drawn");
        let caret = |press| caret_for(&r.rows, Some(1), press, r.body_len);
        let milk = body.find("milk").unwrap();
        assert_eq!(caret(Some((item, item.find("milk").unwrap()))), milk, "on a character");
        assert_eq!(caret(Some((item, item.len()))), milk + 4, "past the line's end: its end");
        assert_eq!(caret(None), body.find("oat").unwrap(), "no press: the line's start, past its marker");
        assert_eq!(caret(Some((item, 1))), body.find("oat").unwrap(), "on its marker: past it");
        assert_eq!(caret(Some(("oat milk", 4))), body.find("oat").unwrap(), "a press in other text: the line's start");
        assert_eq!(caret_for(&r.rows, None, Some((item, 4)), r.body_len), body.len(), "below the last line: the end");
        let title = Reading::of("Cabin weekend\nPack").unwrap();
        assert_eq!(caret_for(&title.rows, Some(0), Some(("Cabin weekend", 13)), title.body_len), 13, "a title's end");
    }

    #[test]
    fn a_press_past_its_text_or_inside_a_character_still_lands_on_a_boundary() {
        let body = "a\n\nCafé **🙂 晴れ** ok";
        let r = Reading::of(body).unwrap();
        let text = line(&r, 1).text.as_str();
        assert_eq!(text, "Café 🙂 晴れ ok");
        for at in 0..=text.len() + 3 {
            let caret = caret_for(&r.rows, Some(1), Some((text, at)), r.body_len);
            assert!(body.is_char_boundary(caret), "{at} → {caret}");
            if text.is_char_boundary(at) && at < text.len() {
                assert_eq!(body[caret..].chars().next(), text[at..].chars().next(), "{at} lands on its character");
            } else if at > text.len() {
                assert_eq!(caret, body.find(" ok").unwrap() + 3, "{at}: past the end, the line's end");
            }
        }
        // Inside 🙂: on it.
        let in_smile = text.find('🙂').unwrap() + 2;
        assert_eq!(caret_for(&r.rows, Some(1), Some((text, in_smile)), r.body_len), body.find('🙂').unwrap());
    }

    #[test]
    fn a_link_does_what_browse_does_with_it() {
        let body = "Trip\nsee [[Bee]], #Art and [the site](https://example.com), #art again";
        let rel = Path::new("notes/ant.md");
        let unasked = |_: &RawLink| -> Option<Resolved> { panic!("only a link to a note is resolved") };
        assert_eq!(link_to(rel, body, "https://example.com", unasked), Some(LinkTo::Web("https://example.com".into())));
        assert_eq!(link_to(rel, body, "notrino-tag:art", unasked), Some(LinkTo::Tag("Art".into())), "as the note first writes it");
        assert_eq!(link_to(rel, body, "mailto:a@example.com", unasked), None);
        // A link to a note is resolved as Browse resolves its chip (`link_row`, from the note's folder).
        let link = "notrino-link:w:Bee";
        let asked = std::cell::RefCell::new(None);
        let to = |found: Resolved| {
            link_to(rel, body, link, |l| {
                *asked.borrow_mut() = Some(l.clone());
                Some(found)
            })
        };
        assert_eq!(to(Resolved::Note("notes/Bee.md".into())), Some(LinkTo::Note("notes/Bee.md".into())));
        assert_eq!(*asked.borrow(), link_row(rel, true, "Bee"));
        let page = PageUri::Tag("work".into());
        assert_eq!(to(Resolved::Page(page.clone())), Some(LinkTo::Browse(BrowseLink::Page(page))));
        let several = Resolved::Ambiguous(vec!["a/Bee.md".into(), "b/Bee.md".into()]);
        assert_eq!(to(several), Some(LinkTo::Browse(BrowseLink::Ambiguous { note: rel.into(), link: link.into() })), "Browse lists them");
        assert_eq!(to(Resolved::Unresolved), None);
        assert_eq!(link_to(rel, body, link, |_| None), None, "the index couldn't say: nothing");
    }

    #[test]
    fn a_body_with_pictures_reads_around_them() {
        let pic = |line: &str| (line == "![](s.png)").then(|| (notrino_core::pictures::parse_picture_line(line).unwrap(), PathBuf::from("s.png")));
        let r = Reading::with_pictures("one **two**\n![](s.png)\nthree\nfour", &pic).unwrap();
        assert_eq!(r.picture_rows().collect::<Vec<_>>(), [1]);
        let shown = BLine { kind: 6, text: "s".into(), w: 40.0, h: 20.0, ..Default::default() };
        let lines = r.lines(&Ink::default(), std::slice::from_ref(&shown));
        assert_eq!(lines.iter().map(|l| l.text.to_string()).collect::<Vec<_>>(), ["one two", "s", "three\nfour"]);
        let l = &lines[1];
        assert_eq!((l.kind, l.text.as_str(), l.w, l.h), (6, "s", 40.0, 20.0), "the picture as the column shows it");
        // Parsed whole: only the first line is a title. The run after the picture, parsed alone, would split off its own.
        assert!(r.titled);
        assert_eq!(line(&r, 2).markup, "three\nfour");
        assert_eq!(r.lines(&Ink::default(), &[])[1].kind, 6, "a picture with no line given: its place alone");
        assert!(Reading::with_pictures("![](s.png)\n", &pic).is_none(), "pictures alone: nothing to read");
    }

    #[test]
    fn a_press_on_a_picture_lands_at_the_text_after_it() {
        let body = "one\n\ntwo three";
        let r = Reading::of(body).unwrap();
        let (one, two) = (line(&r, 0).clone(), line(&r, 1).clone());
        let rows = [ReadRow::Text(one.clone()), ReadRow::Picture, ReadRow::Text(two)];
        assert_eq!(caret_for(&rows, Some(1), Some(("one", 1)), body.len()), body.find("two").unwrap());
        let rows = [ReadRow::Text(one), ReadRow::Picture];
        assert_eq!(caret_for(&rows, Some(1), None, body.len()), body.len(), "no text after it: the end");
    }
}

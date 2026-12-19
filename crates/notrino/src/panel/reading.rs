//! A note read formatted: [`notrino_app::panel::reading`], and its rows as Browse's lines (`lines`), which stay here.
pub use notrino_app::panel::reading::*;

use crate::lines::{bline, Ink};
use crate::BLine;

/// `r`'s rows as the view draws them, inline tags in `ink`, its pictures as `pictures` has them, in order (the
/// column's: `ColumnCtl::picture_lines`); a picture past those is its place alone.
pub(crate) fn lines(r: &Reading, ink: &Ink, pictures: &[BLine]) -> Vec<BLine> {
    let mut pictures = pictures.iter();
    r.rows
        .iter()
        .map(|r| match r {
            ReadRow::Text(l) => bline(l, &ink.tags),
            ReadRow::Picture => pictures.next().cloned().unwrap_or_else(|| BLine { kind: 6, ..Default::default() }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use notrino_core::blocks::Line;

    use super::*;

    /// Line `i` of `r`'s rows.
    fn line(r: &Reading, i: usize) -> &Line {
        match &r.rows[i] {
            ReadRow::Text(l) => l,
            ReadRow::Picture => panic!("row {i} is a picture"),
        }
    }

    #[test]
    fn a_body_reads_as_its_lines_in_order() {
        let r = Reading::of("Cabin weekend\n**Pack** it\n\n- oat milk").unwrap();
        let texts: Vec<String> = lines(&r, &Ink::default(), &[]).iter().map(|l| l.text.to_string()).collect();
        assert_eq!(texts, ["Cabin weekend", "Pack it", "• oat milk"]);
        assert!(r.titled);
        assert_eq!(r.body_len, "Cabin weekend\n**Pack** it\n\n- oat milk".len());
    }

    #[test]
    fn a_body_with_pictures_reads_around_them() {
        let pic = |line: &str| (line == "![](s.png)").then(|| (notrino_core::pictures::parse_picture_line(line).unwrap(), PathBuf::from("s.png")));
        let r = Reading::with_pictures("one **two**\n![](s.png)\nthree\nfour", &pic).unwrap();
        assert_eq!(r.picture_rows().collect::<Vec<_>>(), [1]);
        let shown = BLine { kind: 6, text: "s".into(), w: 40.0, h: 20.0, ..Default::default() };
        let lines = lines(&r, &Ink::default(), std::slice::from_ref(&shown));
        assert_eq!(lines.iter().map(|l| l.text.to_string()).collect::<Vec<_>>(), ["one two", "s", "three\nfour"]);
        let l = &lines[1];
        assert_eq!((l.kind, l.text.as_str(), l.w, l.h), (6, "s", 40.0, 20.0), "the picture as the column shows it");
        // Parsed whole: only the first line is a title. The run after the picture, parsed alone, would split off its own.
        assert!(r.titled);
        assert_eq!(line(&r, 2).markup, "three\nfour");
        assert_eq!(super::lines(&r, &Ink::default(), &[])[1].kind, 6, "a picture with no line given: its place alone");
        assert!(Reading::with_pictures("![](s.png)\n", &pic).is_none(), "pictures alone: nothing to read");
    }
}

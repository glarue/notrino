//! The column as data, with no window: the pieces on show, and the line arithmetic a picture's move works by.
use std::path::PathBuf;

use notrino_core::pictures::{Column, Piece};

use super::link::Link;

/// The column of the note on show. Its rows are `column.pieces` in order, then, when `tail` holds and that run is
/// empty, one more: the view's run after a trailing picture, which is a piece only while it holds text.
///
/// While `head` holds and its first piece is an empty run, that run is the line ↑ opened before a leading picture:
/// provisional, the body leaves it out (`body`), and it goes when the caret leaves it empty (`ColumnCtl::close_head`).
pub(super) struct Shown {
    /// The body's pieces, line endings and trailing newline: it joins back into the text.
    pub(super) column: Column,
    /// Per piece, the id its thumbnail delivery finds it by (0 for a run).
    pub(super) ids: Vec<u64>,
    /// The body ended with a picture: a run follows it in the view.
    pub(super) tail: bool,
    pub(super) note_rel: PathBuf,
    /// The picture line being edited as text (Edit Link), if any.
    pub(super) link: Option<Link>,
    /// The first piece is the line ↑ opened before a leading picture, until something is typed in it.
    pub(super) head: bool,
}

/// `column` joined into the body, but for its first piece when `head` holds and it is empty: the line ↑ opened before a
/// leading picture, which the body holds only once something is typed in it.
pub(super) fn body_of(column: &Column, head: bool) -> String {
    if head && matches!(column.pieces.first(), Some(Piece::Text(t)) if t.is_empty()) {
        let mut c = column.clone();
        c.pieces.remove(0);
        return c.join();
    }
    column.join()
}

impl Shown {
    /// The body this column holds (`body_of`).
    pub(super) fn body(&self) -> String {
        body_of(&self.column, self.head)
    }

    /// The line ↑ opened before a leading picture is on show, still empty.
    pub(super) fn head_open(&self) -> bool {
        self.head && matches!(self.column.pieces.first(), Some(Piece::Text(t)) if t.is_empty())
    }

    /// The view's run after a trailing picture is a row of its own (it holds no text yet).
    pub(super) fn tail_row(&self) -> bool {
        self.tail && matches!(self.column.pieces.last(), Some(Piece::Picture { .. }))
    }

    pub(super) fn rows(&self) -> usize {
        self.column.pieces.len() + usize::from(self.tail_row())
    }

    /// Row `i` is a run.
    pub(super) fn is_run(&self, i: usize) -> bool {
        match self.column.pieces.get(i) {
            Some(p) => matches!(p, Piece::Text(_)),
            None => self.tail_row() && i == self.column.pieces.len(),
        }
    }

    /// Run `i`'s text (the view's run after a trailing picture holds none until it is a piece).
    pub(super) fn run_text(&self, i: usize) -> &str {
        match self.column.pieces.get(i) {
            Some(Piece::Text(t)) => t,
            _ => "",
        }
    }

    /// Per row, `None` for a run and the line for a picture: two columns laid out alike differ only in their runs' text.
    pub(super) fn layout(&self) -> Vec<Option<&str>> {
        (0..self.rows())
            .map(|i| match self.column.pieces.get(i) {
                Some(Piece::Picture { raw, .. }) => Some(raw.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Picture `i` becomes its line of text, joined with the runs around it: the text is unchanged. `None` when row `i`
    /// is no picture.
    pub(super) fn merge(&mut self, i: usize) -> Option<Merge> {
        let Some(Piece::Picture { raw, .. }) = self.column.pieces.get(i) else { return None };
        let mut text = raw.clone();
        let mut line = 0..raw.len();
        // The rows replaced, and the pieces (the view's empty run after a trailing picture is a row, not a piece).
        let (mut start, mut end) = (i, i + 1);
        let mut pieces_end = i + 1;
        if let Some(Piece::Text(t)) = i.checked_sub(1).and_then(|b| self.column.pieces.get(b)) {
            // The empty line opened before a leading picture holds no line of the body: its row goes, adding nothing.
            if !(i == 1 && self.head_open()) {
                text = format!("{t}\n{text}");
                line = t.len() + 1..t.len() + 1 + raw.len();
            }
            start = i - 1;
        }
        // Where the run after the picture starts in `text`.
        let mut after_at = text.len();
        if self.is_run(i + 1) {
            end = i + 2;
            if let Some(Piece::Text(t)) = self.column.pieces.get(i + 1) {
                after_at += 1;
                text = format!("{text}\n{t}");
                pieces_end = i + 2;
            }
        }
        self.column.pieces.splice(start..pieces_end, [Piece::Text(text.clone())]);
        self.ids.splice(start..pieces_end, [0]);
        if start == 0 {
            self.head = false;
        }
        if start + 1 == self.column.pieces.len() {
            self.tail = false; // the merged run is the last piece: text, never the view's run to drop when empty
        }
        let m = Merge { i, start, end, text, after_at, line };
        // The line whose link is edited is in the same text, at its place in the merged run if its run went into it.
        self.link = self.link.map(|l| {
            let (row, start, _) = m.follow((l.row, l.start));
            Link { row, start, ..l }
        });
        Some(m)
    }

    /// Where byte `at` of the body (`body`) is, as a run's row and a caret in its text: in a run, at its place there (a
    /// run's line breaks are `\n` in a CRLF body); in a picture's line or its line break, the start of the run after it;
    /// at or past the end, the end of the last run. `None` with no run there.
    pub(super) fn place_at(&self, at: usize) -> Option<(usize, usize)> {
        let eol = self.column.eol();
        // The line opened before a leading picture holds no line of the body.
        let first = usize::from(self.head_open());
        let mut start = 0; // where the piece starts in the body
        for (k, p) in self.column.pieces.iter().enumerate().skip(first) {
            let len = match p {
                Piece::Text(t) => t.len() + t.matches('\n').count() * (eol.len() - 1),
                Piece::Picture { raw, .. } => raw.len(),
            };
            if at < start + len + eol.len() {
                return match p {
                    Piece::Text(t) => Some((k, run_offset(t, eol, at - start))),
                    Piece::Picture { .. } => (k + 1..self.rows()).find(|&j| self.is_run(j)).map(|j| (j, 0)),
                };
            }
            start += len + eol.len();
        }
        (0..self.rows()).rev().find(|&j| self.is_run(j)).map(|j| (j, self.run_text(j).len()))
    }

    /// Where caret `at` of run `row` is in the body (`body`), as `place_at` reads it back: a run's `\n` is the body's line
    /// break there. The line opened before a leading picture is at its start; the view's run after a trailing picture,
    /// and any other row, at its end.
    pub(super) fn body_at(&self, row: usize, at: usize) -> usize {
        let eol = self.column.eol();
        let first = usize::from(self.head_open());
        if row < first {
            return 0;
        }
        let mut start = 0; // where the piece starts in the body
        for (k, p) in self.column.pieces.iter().enumerate().skip(first) {
            match p {
                Piece::Text(t) if k == row => {
                    let at = at.min(t.len());
                    return start + at + t.get(..at).unwrap_or(t).matches('\n').count() * (eol.len() - 1);
                }
                Piece::Text(t) => start += t.len() + t.matches('\n').count() * (eol.len() - 1),
                Piece::Picture { raw, .. } => start += raw.len(),
            }
            start += eol.len();
        }
        self.body().len()
    }

    /// The column's text with `\n` line breaks (the runs' own), and where piece `row` starts in it.
    pub(super) fn lf_text(&self, row: usize) -> (String, usize) {
        let mut lf = String::new();
        let mut at = 0;
        for (k, p) in self.column.pieces.iter().enumerate() {
            if k > 0 {
                lf.push('\n');
            }
            if k == row {
                at = lf.len();
            }
            lf.push_str(match p {
                Piece::Text(t) => t,
                Piece::Picture { raw, .. } => raw,
            });
        }
        (lf, at)
    }
}

/// Byte `k` of run text `t` as the body writes it (each `\n` as `eol`), as a byte of `t`: one inside a line break, or
/// inside a character, is before it. (`history::lf_offset` would also take a stray `\r` before a line break out, which
/// a run can hold, and a whole column's `\r\n` too.)
fn run_offset(t: &str, eol: &str, k: usize) -> usize {
    let mut b = 0; // where `t`'s next character starts in the body
    for (i, c) in t.char_indices() {
        b += if c == '\n' { eol.len() } else { c.len_utf8() };
        if k < b {
            return i;
        }
    }
    t.len()
}

/// A picture turned into its line of text (`Shown::merge`): rows `start..end` became one run holding `text`.
pub(super) struct Merge {
    /// The picture's row.
    i: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) text: String,
    /// Where the run after the picture starts in `text`.
    after_at: usize,
    /// The picture's line in `text`.
    pub(super) line: std::ops::Range<usize>,
}

impl Merge {
    /// Where a place in a run, `(row, caret)`, is after the merge, and whether its row went (merged into the new run).
    /// The run before the picture keeps its row, and its text grows after it.
    pub(super) fn follow(&self, (f, caret): (usize, usize)) -> (usize, usize, bool) {
        match f {
            f if f >= self.end => (f + self.start + 1 - self.end, caret, false),
            f if f > self.i => (self.start, self.after_at + caret, true),
            f => (f, caret, false),
        }
    }
}

/// Whether a column of `pieces` has the view's run after its last picture: always after a trailing picture, and still
/// when the text after it was that run (`was`).
pub(super) fn tail_of(was: bool, pieces: &[Piece]) -> bool {
    match pieces {
        [.., Piece::Picture { .. }] => true,
        [.., Piece::Picture { .. }, Piece::Text(_)] => was,
        _ => false,
    }
}

/// A place in a run: its row, and a byte offset in its text.
type Place = (usize, usize);

/// How many lines a piece holds (a picture is one).
fn line_count(p: &Piece) -> usize {
    match p {
        Piece::Text(t) => t.matches('\n').count() + 1,
        Piece::Picture { .. } => 1,
    }
}

/// Boundary `k` of row `row` (`move_picture`'s `to`) as a line boundary of the column: how many lines come before it.
/// Past a row's last line is after it; the view's run after a trailing picture (a row past the pieces, of `rows`) is the
/// end. `None` for no such row.
pub(super) fn boundary(pieces: &[Piece], rows: usize, (row, k): (usize, usize)) -> Option<usize> {
    let before: usize = pieces.iter().take(row).map(line_count).sum();
    match pieces.get(row) {
        Some(p) => Some(before + k.min(line_count(p))),
        None => (row < rows).then_some(before),
    }
}

/// Whether dropping picture `from` at boundary `to` (`move_picture`'s) moves its line in the body: not at its own place,
/// either side of its line, nor, while the empty line opened above a leading picture is on show, either side of that
/// line (the body never held it).
pub(super) fn moves(s: &Shown, from: usize, to: (usize, usize)) -> bool {
    let rows = s.rows();
    let (Some(b), Some(at)) = (boundary(&s.column.pieces, rows, to), boundary(&s.column.pieces, rows, (from, 0))) else { return false };
    let (b, at) = if s.head_open() { (b.saturating_sub(1), at.saturating_sub(1)) } else { (b, at) };
    b != at && b != at + 1
}

/// `pieces` once picture `from`'s line moved to line boundary `to` (before the column's line `to`), and where `here` (a
/// run's row and a byte in its text) is then. Taking the line out leaves two blank lines in a row: the one after it goes
/// too, and a place on it goes to the one before. `None` when the line would stay where it is.
pub(super) fn move_line(pieces: &[Piece], from: usize, to: usize, here: Option<Place>) -> Option<(Vec<Piece>, Option<Place>)> {
    // Each line of the column, with its number.
    let mut lines: Vec<(usize, Piece)> = lines(pieces).into_iter().enumerate().collect();
    let at = boundary(pieces, pieces.len(), (from, 0))?;
    if !matches!(lines.get(at), Some((_, Piece::Picture { .. }))) || to > lines.len() || to == at || to == at + 1 {
        return None;
    }
    // `here` as a line and a byte in it; in the view's run after a trailing picture, none.
    let place = here.and_then(|(row, b)| {
        let Some(Piece::Text(t)) = pieces.get(row) else { return None };
        let before = t.get(..b)?;
        let first = boundary(pieces, pieces.len(), (row, 0))?;
        Some((first + before.matches('\n').count(), b - before.rfind('\n').map_or(0, |k| k + 1)))
    });
    let blank = |l: Option<&(usize, Piece)>| matches!(l, Some((_, Piece::Text(t))) if t.trim().is_empty());
    let pic = lines.remove(at);
    let mut to = if to > at { to - 1 } else { to };
    let mut dropped = None;
    if at > 0 && blank(lines.get(at - 1)) && blank(lines.get(at)) {
        dropped = Some(lines.remove(at).0);
        if to > at {
            to -= 1;
        }
    }
    lines.insert(to, pic);
    let place = place.and_then(|(line, col)| {
        let (line, col) = if dropped == Some(line) { (at - 1, 0) } else { (line, col) };
        let k = lines.iter().position(|(n, _)| *n == line)?;
        Some((k, col))
    });
    let new = regroup(lines.into_iter().map(|(_, l)| l));
    let place = match (here, place) {
        (_, Some((line, col))) => place_of(&new, line, col),
        // The view's run after a trailing picture: still that run, or else the end of the last one.
        (Some((row, _)), None) if row == pieces.len() => match new.last() {
            Some(Piece::Text(t)) => Some((new.len() - 1, t.len())),
            _ => Some((new.len(), 0)),
        },
        _ => None,
    };
    Some((new, place))
}

/// The column's lines, each a picture or one line of text (`regroup` makes them pieces again).
pub(super) fn lines(pieces: &[Piece]) -> Vec<Piece> {
    pieces
        .iter()
        .flat_map(|p| match p {
            Piece::Text(t) => t.split('\n').map(|l| Piece::Text(l.to_string())).collect(),
            p => vec![p.clone()],
        })
        .collect()
}

/// Lines (each a picture, or one line of text) as pieces: the lines of text between pictures make one run.
pub(super) fn regroup(lines: impl IntoIterator<Item = Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for l in lines {
        match (out.last_mut(), l) {
            (Some(Piece::Text(t)), Piece::Text(l)) => {
                t.push('\n');
                t.push_str(&l);
            }
            (_, l) => out.push(l),
        }
    }
    out
}

/// Byte `col` of the column's line `line` (at most its end), as a run's row and a byte in its text.
pub(super) fn place_of(pieces: &[Piece], line: usize, col: usize) -> Option<(usize, usize)> {
    let mut first = 0;
    for (row, p) in pieces.iter().enumerate() {
        let n = line_count(p);
        if line < first + n {
            let Piece::Text(t) = p else { return None };
            let start: usize = t.split('\n').take(line - first).map(|l| l.len() + 1).sum();
            let len = t[start..].find('\n').unwrap_or(t.len() - start);
            return Some((row, start + col.min(len)));
        }
        first += n;
    }
    None
}

/// The row that holds the column's line `line`.
pub(super) fn row_of_line(pieces: &[Piece], line: usize) -> Option<usize> {
    let mut end = 0; // the lines up to the row's end
    for (row, p) in pieces.iter().enumerate() {
        end += line_count(p);
        if line < end {
            return Some(row);
        }
    }
    None
}

/// Whether the last run is the view's run after a trailing picture once a picture moved, from `old` pieces to `new`:
/// after a picture at the end, there is one; a last run that was that run (`was`) stays it while a picture is still
/// right before it.
pub(super) fn moved_tail(was: bool, old: &[Piece], new: &[Piece]) -> bool {
    match new {
        [.., Piece::Picture { .. }] => true,
        [.., Piece::Picture { .. }, last @ Piece::Text(_)] => was && matches!(old, [.., Piece::Picture { .. }, o] if o == last),
        _ => false,
    }
}

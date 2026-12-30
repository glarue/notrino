//! Spell checking that asks about one paragraph an edit: what was found in a line is remembered by the line's text. A
//! paragraph the checker is slow over is asked about once the typing pauses; until then its words move with the edits.
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use notrino_core::md;

use super::SpellChecker;

/// What was made for a line, remembered by the line's text. The least recently used go first past `cap`, or past the
/// lines of the text being read and the one before when those are more: a long text must not push out its own lines.
pub struct LineCache<T> {
    cap: usize,
    /// The lines of the text being read (`fit`), and how many may be kept.
    lines: usize,
    limit: usize,
    /// Each line's last use, and what was made for it.
    kept: HashMap<Rc<str>, (u64, T)>,
    /// The lines by last use.
    by_use: BTreeMap<u64, Rc<str>>,
    uses: u64,
    made: usize,
}

impl<T: Clone> LineCache<T> {
    pub fn new(cap: usize) -> Self {
        LineCache { cap, lines: 0, limit: cap, kept: HashMap::new(), by_use: BTreeMap::new(), uses: 0, made: 0 }
    }

    /// Call it before each reading of a text, with its number of lines. Until this reading reaches a line, its last use
    /// is the reading before: with room for both texts' lines, a new line never costs one that is still to come.
    pub fn fit(&mut self, lines: usize) {
        self.limit = self.cap.max(self.lines + lines);
        self.lines = lines;
        self.trim();
    }

    pub fn get(&mut self, line: &str) -> Option<T> {
        let (used, t) = self.kept.get_mut(line)?;
        let key = self.by_use.remove(used)?;
        self.uses += 1;
        *used = self.uses;
        self.by_use.insert(self.uses, key);
        Some(t.clone())
    }

    pub fn put(&mut self, line: &str, t: T) {
        self.uses += 1;
        let key: Rc<str> = line.into();
        if let Some((used, _)) = self.kept.insert(key.clone(), (self.uses, t)) {
            self.by_use.remove(&used);
        }
        self.by_use.insert(self.uses, key);
        self.trim();
    }

    pub fn get_or(&mut self, line: &str, make: impl FnOnce(&str) -> T) -> T {
        if let Some(t) = self.get(line) {
            return t;
        }
        self.made += 1;
        let t = make(line);
        self.put(line, t.clone());
        t
    }

    pub fn clear(&mut self) {
        self.kept.clear();
        self.by_use.clear();
    }

    /// How many times `get_or` had to make one.
    pub fn made(&self) -> usize {
        self.made
    }

    fn trim(&mut self) {
        while self.kept.len() > self.limit {
            let Some((_, line)) = self.by_use.pop_first() else { return };
            self.kept.remove(&line);
        }
    }
}

/// A paragraph whose last ask took longer than this isn't asked again at a key: the caller waits for a frame meanwhile.
/// The Mac's checker takes about half a millisecond for each word it doesn't know, as names, and next to nothing else.
pub const SLOW_ASK: Duration = Duration::from_millis(2);

/// About as many characters of known words take the checker as long as one word it doesn't know.
const UNKNOWN_WORD: usize = 1000;

/// What the checker said of a line.
#[derive(Clone, Default)]
struct Said {
    /// Its words, byte ranges into the line. Those in code are among them: the lines around it say what is code.
    words: Rc<[Range<usize>]>,
    /// How long that took, for this line alone.
    took: Duration,
}

/// A line of the text last read.
struct Para {
    line: Range<usize>,
    /// The checker's own, or what is left of it since the line was last asked about.
    said: Said,
}

impl Para {
    /// Its words, byte ranges into the text.
    fn words(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.said.words.iter().map(|w| self.line.start + w.start..self.line.start + w.end)
    }
}

/// Where a text differs from the one before: `start..old_end` there is `start..new_end` here.
struct Edit {
    start: usize,
    old_end: usize,
    new_end: usize,
}

impl Edit {
    /// By what the two have in common at their start and at their end.
    fn between(old: &str, new: &str) -> Edit {
        let common = |a: &mut dyn Iterator<Item = (u8, u8)>| a.take_while(|(x, y)| x == y).count();
        let mut start = common(&mut old.bytes().zip(new.bytes()));
        // Characters may have their first bytes in common, or their last.
        while !old.is_char_boundary(start) {
            start -= 1;
        }
        let mut tail = common(&mut old[start..].bytes().rev().zip(new[start..].bytes().rev()));
        while !old.is_char_boundary(old.len() - tail) {
            tail -= 1;
        }
        Edit { start, old_end: old.len() - tail, new_end: new.len() - tail }
    }
}

/// The misspelled words of a text, asked of the checker one paragraph an edit.
pub struct ParaCache {
    said: LineCache<Said>,
    /// The text last read, and its lines.
    text: String,
    paras: Vec<Para>,
    /// Lines of it wait for `settle`.
    owes: bool,
    asked: usize,
}

impl Default for ParaCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ParaCache {
    pub fn new() -> Self {
        ParaCache { said: LineCache::new(512), text: String::new(), paras: Vec::new(), owes: false, asked: 0 }
    }

    /// The misspelled words of `text`, byte ranges into it, in order, those that touch code (`md::code_ranges`) left
    /// out. A remembered line isn't asked again. Lines in a row that aren't remembered go to `checker` as one text, which
    /// takes it half the time they take one by one. A line that overlaps `hold` (text an input method is composing) is
    /// neither asked nor remembered, and gives none.
    ///
    /// Nor is a line asked that was changed and took over `SLOW_ASK` before: it gives the words it had, where they are
    /// now, but for one that was typed in. It is owed until `settle`.
    pub fn check(&mut self, text: &str, hold: Option<Range<usize>>, checker: &dyn SpellChecker) -> Vec<Range<usize>> {
        self.read(text, hold, checker, false)
    }

    /// `check` once the typing has paused: it asks about the lines owed too.
    pub fn settle(&mut self, text: &str, hold: Option<Range<usize>>, checker: &dyn SpellChecker) -> Vec<Range<usize>> {
        self.read(text, hold, checker, true)
    }

    /// Whether the last `check` left a line for `settle`. One being composed in isn't: nothing may be asked about it.
    pub fn owes(&self) -> bool {
        self.owes
    }

    fn read(&mut self, text: &str, hold: Option<Range<usize>>, checker: &dyn SpellChecker, all: bool) -> Vec<Range<usize>> {
        self.said.fit(text.split('\n').count());
        let hold = hold.filter(|h| !h.is_empty());
        let edit = Edit::between(&self.text, text);
        let mut paras: Vec<Para> = Vec::new();
        // The lines in a row to ask about, and those that give no word.
        let (mut run, mut held): (Vec<usize>, Vec<usize>) = Default::default();
        let mut owes = false;
        let mut next = 0;
        for s in text.split('\n') {
            let (i, line) = (paras.len(), next..next + s.len());
            next = line.end + 1;
            let holds = hold.as_ref().is_some_and(|h| h.start < line.end && line.start < h.end);
            // A blank line has no words, and asks for no second call when it stands between two paragraphs.
            if !holds && s.trim().is_empty() {
                paras.push(Para { line, said: Said::default() });
                continue;
            }
            let known = if holds { None } else { self.said.get(s) };
            let ask = known.is_none() && !holds;
            let said = known.unwrap_or_else(|| self.moved(&edit, text, &line));
            if ask && (all || said.took <= SLOW_ASK) {
                run.push(i);
            } else {
                self.ask(text, &mut run, checker, &mut paras);
                owes |= ask;
            }
            if holds {
                held.push(i);
            }
            paras.push(Para { line, said });
        }
        self.ask(text, &mut run, checker, &mut paras);
        let mut found = Vec::new();
        for (i, p) in paras.iter().enumerate() {
            if !held.contains(&i) {
                found.extend(p.words());
            }
        }
        if !found.is_empty() {
            let code = md::code_ranges(text);
            // In order and apart, so only the first that ends past a word's start can touch it.
            let touching = |w: &Range<usize>| code.get(code.partition_point(|c| c.end <= w.start)).is_some_and(|c| c.start < w.end);
            found.retain(|w| !touching(w));
        }
        self.text.clear();
        self.text.push_str(text);
        (self.paras, self.owes) = (paras, owes);
        found
    }

    /// What the text before said of what is `line` in `text` now: the words that are whole and still words of their own,
    /// and how long it took. Nothing for a line that is all new. One made of two lines has both of theirs, and each half of
    /// a line that was split its own words and all of the time.
    fn moved(&self, edit: &Edit, text: &str, line: &Range<usize>) -> Said {
        // The old line that `line` begins with, and the one it ends with: often one line, edited.
        let head = (line.start < edit.start).then(|| self.paras.binary_search_by_key(&line.start, |p| p.line.start).ok()).flatten();
        let tail_end = (line.end > edit.new_end).then(|| line.end - edit.new_end + edit.old_end);
        let tail = tail_end.and_then(|end| self.paras.binary_search_by_key(&end, |p| p.line.end).ok());
        let letter = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '\'' || c == '’');
        let mut words = Vec::new();
        if let Some(i) = head {
            // One that ends where the edit starts may go on in it now.
            let whole = |w: &Range<usize>| w.end < edit.start || w.end == edit.start && !letter(text[w.end..].chars().next());
            words.extend(self.paras[i].words().filter(whole));
        }
        if let Some(i) = tail {
            let now = self.paras[i].words().filter(|w| w.start >= edit.old_end);
            let now = now.map(|w| w.start - edit.old_end + edit.new_end..w.end - edit.old_end + edit.new_end);
            let whole = |w: &Range<usize>| w.start > edit.new_end || !letter(text[..w.start].chars().next_back());
            words.extend(now.filter(whole));
        }
        let took = |i: Option<usize>| i.map_or(Duration::ZERO, |i| self.paras[i].said.took);
        Said {
            words: words.into_iter().map(|w| w.start - line.start..w.end - line.start).collect(),
            took: took(head) + took(tail.filter(|_| tail != head)),
        }
    }

    /// Asks `checker` about the lines of `run` in one call and remembers what it says of each. Leaves `run` empty.
    fn ask(&mut self, text: &str, run: &mut Vec<usize>, checker: &dyn SpellChecker, paras: &mut [Para]) {
        let (Some(first), Some(last)) = (run.first(), run.last()) else { return };
        let start = paras[*first].line.start;
        self.asked += 1;
        let (words, took) = checker.misspelled_timed(&text[start..paras[*last].line.end]);
        let mut words = words.into_iter().map(|w| start + w.start..start + w.end).peekable();
        for i in run.iter() {
            let line = paras[*i].line.clone();
            let mut own = Vec::new();
            // A word that isn't within one line is no line's.
            while let Some(w) = words.next_if(|w| w.start < line.end) {
                if line.start <= w.start && w.end <= line.end {
                    own.push(w.start - line.start..w.end - line.start);
                }
            }
            paras[*i].said.words = own.into();
        }
        // The call says how long all of it took: each line's share goes by what takes the checker long.
        let weight = |p: &Para| (p.line.len() + UNKNOWN_WORD * p.said.words.len()) as f64;
        let whole: f64 = run.iter().map(|i| weight(&paras[*i])).sum();
        for i in run.drain(..) {
            paras[i].said.took = took.mul_f64(weight(&paras[i]) / whole);
            self.said.put(&text[paras[i].line.clone()], paras[i].said.clone());
        }
    }

    /// Another text comes in: nothing is owed for the last one, and what isn't remembered of the new one is asked at once,
    /// slow or not.
    pub fn start_over(&mut self) {
        self.text.clear();
        self.paras.clear();
        self.owes = false;
    }

    /// Forgets every line: after Learn or Ignore, whose word may be in any.
    pub fn clear(&mut self) {
        self.said.clear();
        self.start_over();
    }

    /// How many calls `checker` got.
    pub fn asked(&self) -> usize {
        self.asked
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use notrino_core::md::{style_spans_line, Style};

    use super::*;

    /// Flags every "teh", takes a millisecond over each, and records what it is asked.
    #[derive(Clone, Default)]
    struct Teh(Arc<Mutex<Vec<String>>>);

    impl Teh {
        fn last(&self) -> String {
            self.0.lock().unwrap().last().cloned().unwrap_or_default()
        }
    }

    impl SpellChecker for Teh {
        fn misspelled(&self, text: &str) -> Vec<Range<usize>> {
            self.0.lock().unwrap().push(text.to_string());
            text.match_indices("teh").map(|(i, w)| i..i + w.len()).collect()
        }
        fn misspelled_timed(&self, text: &str) -> (Vec<Range<usize>>, Duration) {
            let words = self.misspelled(text);
            let took = Duration::from_millis(words.len() as u64);
            (words, took)
        }
        fn guesses(&self, _: &str, _: Range<usize>) -> Vec<String> {
            Vec::new()
        }
        fn learn(&self, _: &str) {}
        fn ignore(&self, _: &str) {}
    }

    fn lines(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("line {i} teh")).collect()
    }

    /// `check`'s ranges, each of which must hold "teh".
    fn found(cache: &mut ParaCache, text: &str, hold: Option<Range<usize>>, checker: &Teh) -> Vec<Range<usize>> {
        let words = cache.check(text, hold, checker);
        assert!(words.windows(2).all(|w| w[0].end <= w[1].start), "in order: {words:?}");
        for w in &words {
            assert_eq!(text.get(w.clone()), Some("teh"), "{w:?}");
        }
        words
    }

    #[test]
    fn one_edit_asks_the_checker_for_one_paragraph() {
        let (mut cache, checker, mut text) = (ParaCache::new(), Teh::default(), lines(200));
        assert_eq!(found(&mut cache, &text.join("\n"), None, &checker).len(), 200);
        assert_eq!(cache.asked(), 1);
        text[57] = "line 57 is longer now, teh".into();
        assert_eq!(found(&mut cache, &text.join("\n"), None, &checker).len(), 200);
        assert_eq!((cache.asked(), checker.last()), (2, text[57].clone()));
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!(cache.asked(), 2, "the same text again asks nothing");
        cache.clear();
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!(cache.asked(), 3, "after Learn or Ignore, all of it");
    }

    #[test]
    fn a_text_with_more_lines_than_the_cache_still_asks_for_one_line_an_edit() {
        let (mut cache, checker, mut text) = (ParaCache::new(), Teh::default(), lines(600));
        assert_eq!(found(&mut cache, &text.join("\n"), None, &checker).len(), 600);
        assert_eq!(cache.asked(), 1);
        *text.last_mut().unwrap() = "the last, teh".into();
        assert_eq!(found(&mut cache, &text.join("\n"), None, &checker).len(), 600);
        assert_eq!((cache.asked(), checker.last()), (2, "the last, teh".to_string()));
    }

    /// The lines not reached yet are the least recently used: making room for a new one must not cost them.
    #[test]
    fn a_long_texts_lines_outlive_a_line_taken_out_or_moved() {
        let (mut cache, checker, mut text) = (ParaCache::new(), Teh::default(), lines(600));
        let mut made: LineCache<usize> = LineCache::new(512);
        let mut read = |text: &[String]| {
            made.fit(text.len());
            text.iter().for_each(|l| assert_eq!(made.get_or(l, str::len), l.len()));
            made.made()
        };
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!(read(&text), 600);
        text.pop();
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!((cache.asked(), read(&text)), (1, 600), "the last line taken out");
        text.pop();
        text.insert(0, "new teh".into());
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!((cache.asked(), read(&text)), (2, 601), "another, with a new first line");
    }

    #[test]
    fn blank_lines_are_never_asked_and_split_no_run() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        assert!(found(&mut cache, "\n  \n", None, &checker).is_empty());
        assert_eq!(cache.asked(), 0);
        let text = "a teh\n\nb teh\n \nc teh\n";
        assert_eq!(found(&mut cache, text, None, &checker).len(), 3);
        assert_eq!((cache.asked(), checker.last()), (1, "a teh\n\nb teh\n \nc teh".to_string()));
    }

    #[test]
    fn words_in_code_are_never_flagged() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        let text = "`teh` teh\n```\nteh\n```\nteh";
        assert_eq!(found(&mut cache, text, None, &checker), [6..9, 22..25]);
        assert_eq!(found(&mut cache, "teh\nteh", None, &checker).len(), 2, "out of the fence it is a word again");
        assert_eq!(cache.asked(), 1, "and was remembered");
    }

    #[test]
    fn a_line_being_composed_is_not_asked_or_remembered() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        let text = "teh\nteh にほ";
        let words = found(&mut cache, text, Some(8..14), &checker);
        assert_eq!((words.len(), words.first()), (1, Some(&(0..3))));
        assert_eq!((cache.asked(), checker.last()), (1, "teh".to_string()));
        assert_eq!(found(&mut cache, text, None, &checker).len(), 2);
        assert_eq!(cache.asked(), 2);
        assert_eq!(found(&mut cache, text, Some(2..2), &checker).len(), 2, "an empty composition holds nothing");
        assert!(found(&mut cache, "a\nteh\nb", Some(2..5), &checker).is_empty(), "nor with its neighbors");
        assert_eq!(cache.asked(), 4);
        assert!(!checker.0.lock().unwrap()[2..].iter().any(|t| t.contains("teh")));
    }

    #[test]
    fn ranges_hold_after_an_emoji_family_and_cjk() {
        let text = "👩‍👩‍👧 日本 teh **b**";
        assert_eq!(found(&mut ParaCache::new(), text, None, &Teh::default()).len(), 1);
        let spans: Vec<_> = style_spans_line(text).into_iter().map(|s| (s.style, &text[s.range])).collect();
        assert_eq!(spans, [(Style::Marker, "**"), (Style::Bold, "b"), (Style::Marker, "**")]);
    }

    #[test]
    fn the_least_recently_used_line_goes_first() {
        let mut c = LineCache::new(2);
        c.put("a", 1);
        c.put("b", 2);
        assert_eq!(c.get("a"), Some(1));
        c.put("c", 3);
        assert_eq!((c.get("a"), c.get("b"), c.get("c")), (Some(1), None, Some(3)));
        c.put("a", 4);
        assert_eq!((c.get("a"), c.get("c")), (Some(4), Some(3)), "one line, one entry");
        assert_eq!((c.get_or("a", |_| 5), c.get_or("d", |l| l.len()), c.made()), (4, 1, 1));
        c.clear();
        assert_eq!(c.get("a"), None);
    }

    // --- a paragraph the checker is slow over

    /// Three words the checker doesn't know: 3 ms.
    const SLOW: &str = "a teh b teh c teh d";

    /// `text` with brackets around `words`.
    fn marked(text: &str, words: &[Range<usize>]) -> String {
        let mut out = text.to_string();
        for w in words.iter().rev() {
            out.insert(w.end, ']');
            out.insert(w.start, '[');
        }
        out
    }

    /// Each edit of a slow paragraph: what the text was, and what it is, with the words still marked in brackets.
    #[test]
    fn an_edit_of_a_slow_paragraph_asks_nothing_and_its_words_move_with_it() {
        let cases = [
            ("before a word", SLOW, "a new [teh] b [teh] c [teh] d"),
            ("at the very start", SLOW, "xa [teh] b [teh] c [teh] d"),
            ("after the last", SLOW, "a [teh] b [teh] c [teh] d e"),
            ("inside a word", SLOW, "a [teh] b texh c [teh] d"),
            ("a letter more at its end", SLOW, "a [teh] b tehx c [teh] d"),
            ("a letter more at its start", SLOW, "a [teh] b xteh c [teh] d"),
            ("an apostrophe at its end", SLOW, "a [teh] b teh's c [teh] d"),
            ("a comma at its end", SLOW, "a [teh] b [teh], c [teh] d"),
            ("the space before it deleted", SLOW, "a [teh] bteh c [teh] d"),
            ("the space after it deleted", SLOW, "a [teh] b tehc [teh] d"),
            ("a letter of it deleted", SLOW, "a [teh] b te c [teh] d"),
            ("the word deleted", SLOW, "a [teh] b  c [teh] d"),
            ("two words and what is between them replaced", SLOW, "a x [teh] d"),
            ("an emoji before them", "👩‍👩‍👧 teh é teh 日本 teh", "👩‍👩‍👧👧 [teh] é [teh] 日本 [teh]"),
            ("an emoji in the place of one with the same first bytes", "👩 teh é teh 日本 teh", "👧 [teh] é [teh] 日本 [teh]"),
            ("the same, last bytes", "teh teh teh é", "[teh] [teh] [teh] ĩ"),
            ("a letter in the place of a mark with the same last byte", "…teh teh teh", "æteh [teh] [teh]"),
            ("split by Return", SLOW, "a [teh] b \n[teh] c [teh] d"),
            ("split in a word", SLOW, "a [teh] b te\nh c [teh] d"),
            ("joined with the next line", "a teh b teh c teh d\nx teh y", "a [teh] b [teh] c [teh] dx [teh] y"),
            ("joined with the line before", "x teh y\na teh b teh c teh d", "x [teh] ya [teh] b [teh] c [teh] d"),
            ("joined into one word", "a teh b teh c teh\nx", "a [teh] b [teh] c tehx"),
        ];
        for (what, old, want) in cases {
            let (mut cache, checker) = (ParaCache::new(), Teh::default());
            let new = want.replace(['[', ']'], "");
            found(&mut cache, old, None, &checker);
            assert!(!cache.owes(), "{what}");
            let words = found(&mut cache, &new, None, &checker);
            assert_eq!(marked(&new, &words), want, "{what}");
            assert_eq!((cache.asked(), cache.owes()), (1, true), "{what}");
            assert_eq!(found(&mut cache, &new, None, &checker), words, "{what}: the same text again");
            assert_eq!((cache.asked(), cache.owes()), (1, true), "{what}: nor by asking again");
            // After the pause, the answer is a new cache's.
            let settled = cache.settle(&new, None, &checker);
            assert_eq!(settled, found(&mut ParaCache::new(), &new, None, &Teh::default()), "{what}");
            assert_eq!((cache.asked(), cache.owes()), (2, false), "{what}");
            assert_eq!(found(&mut cache, &new, None, &checker), settled, "{what}");
            assert_eq!(cache.settle(&new, None, &checker), settled, "{what}");
            assert_eq!(cache.asked(), 2, "{what}: remembered");
        }
    }

    #[test]
    fn a_fast_paragraph_beside_a_slow_one_is_asked_at_each_key() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        found(&mut cache, &format!("{SLOW}\nteh"), None, &checker);
        assert_eq!(found(&mut cache, &format!("{SLOW}x\nteh"), None, &checker).len(), 4);
        assert_eq!((cache.asked(), cache.owes()), (1, true));
        for (i, end) in ["", " a", " a teh"].into_iter().enumerate() {
            let words = found(&mut cache, &format!("{SLOW}x\nteh.{end}"), None, &checker);
            assert_eq!((cache.asked(), checker.last()), (2 + i, format!("teh.{end}")));
            assert_eq!(words.len(), if i == 2 { 5 } else { 4 });
            assert!(cache.owes(), "the first line, still");
        }
        // It turned slow (two words are not; three are), and the first turns fast.
        found(&mut cache, &format!("{SLOW}x\nteh. a teh teh"), None, &checker);
        assert_eq!(cache.asked(), 5);
        found(&mut cache, &format!("{SLOW}x\nteh. a teh teh!"), None, &checker);
        assert_eq!(cache.asked(), 5);
        cache.settle("a teh\nteh. a teh teh!", None, &checker);
        found(&mut cache, "a teh b\nteh. a teh teh!", None, &checker);
        assert_eq!((cache.asked(), checker.last(), cache.owes()), (7, "a teh b".to_string(), false));
    }

    /// What comes in whole is asked at once: a paste into a slow paragraph leaves only its two ends for later.
    #[test]
    fn lines_pasted_into_a_slow_paragraph_are_asked_in_one_call() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        found(&mut cache, SLOW, None, &checker);
        let text = "a teh b and\nteh one\n\nteh teh teh two\nmore teh c teh d";
        assert_eq!(found(&mut cache, text, None, &checker).len(), 7);
        assert_eq!((cache.asked(), checker.last()), (2, "teh one\n\nteh teh teh two".to_string()));
        assert!(cache.owes());
        // A slow text all new, as well.
        let long = [SLOW; 5].join(" more\n");
        cache.start_over();
        assert_eq!(found(&mut cache, &long, None, &checker).len(), 15);
        assert_eq!((cache.asked(), cache.owes()), (3, false));
    }

    /// One call for many lines says only how long all of them took.
    #[test]
    fn what_a_call_took_is_shared_among_its_lines() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        let mut text: Vec<String> = (0..40).map(|i| format!("line {i} teh and a good many words that it knows")).collect();
        text[20] = format!("{SLOW} teh");
        found(&mut cache, &text.join("\n"), None, &checker);
        text[19].push('!');
        text[21].push('!');
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!((cache.asked(), cache.owes()), (3, false));
        text[20].push('!');
        found(&mut cache, &text.join("\n"), None, &checker);
        assert_eq!((cache.asked(), cache.owes()), (3, true));
    }

    /// Composed text is never asked, at a key or after the pause; and a paragraph is as slow after it as before.
    #[test]
    fn a_slow_paragraph_being_composed_in_is_not_asked_nor_owed() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        found(&mut cache, SLOW, None, &checker);
        let composing = format!("{SLOW} teh");
        let hold = Some(SLOW.len() + 1..composing.len());
        assert!(found(&mut cache, &composing, hold.clone(), &checker).is_empty());
        assert_eq!((cache.asked(), cache.owes()), (1, false), "nothing to wait for while it lasts");
        assert!(cache.settle(&composing, hold, &checker).is_empty());
        assert_eq!(cache.asked(), 1);
        // Committed as it stands, it has its words again, and is owed.
        assert_eq!(found(&mut cache, &composing, None, &checker).len(), 3);
        assert_eq!((cache.asked(), cache.owes()), (1, true));
        assert_eq!(cache.settle(&composing, None, &checker).len(), 4);
        assert_eq!((cache.asked(), checker.last()), (2, composing.clone()));
        // One owed line is asked while another is composed in.
        let text = format!("{SLOW}x\nteh");
        found(&mut cache, &text, None, &checker);
        let asked = cache.asked();
        cache.settle(&text, Some(text.len() - 3..text.len()), &checker);
        assert_eq!((cache.asked(), checker.last()), (asked + 1, format!("{SLOW}x")));
    }

    #[test]
    fn learn_ignore_and_another_text_owe_nothing() {
        let (mut cache, checker) = (ParaCache::new(), Teh::default());
        for forget in [ParaCache::clear as fn(&mut ParaCache), ParaCache::start_over] {
            cache.clear();
            found(&mut cache, SLOW, None, &checker);
            let (text, asked) = (format!("{SLOW}!"), cache.asked());
            found(&mut cache, &text, None, &checker);
            assert!(cache.owes());
            forget(&mut cache);
            assert!(!cache.owes());
            assert_eq!(found(&mut cache, &text, None, &checker).len(), 3);
            assert_eq!((cache.asked(), cache.owes()), (asked + 1, false), "asked at once");
        }
    }

    /// Edits at random, on lines fast and slow. What is given is always a word the checker flags, in its place, and after
    /// the pause it is all of them.
    #[test]
    fn any_edits_keep_the_words_in_their_places() {
        const PIECES: [&str; 12] = ["teh", " teh ", " ", "\n", "x", "é", "👩", "👩‍👩‍👧", "`", "日本", ",", "teh teh teh"];
        let mut seed = 7_u64;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let (mut cache, checker, mut text) = (ParaCache::new(), Teh::default(), String::new());
        let mut owed = 0;
        for step in 0..20_000 {
            let places: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
            let from = random(places.len());
            let to = if random(3) == 0 { (from + random(6)).min(places.len() - 1) } else { from };
            let piece = if random(4) == 0 { "" } else { PIECES[random(PIECES.len())] };
            text.replace_range(places[from]..places[to], piece);
            if text.len() > 300 {
                text = text.chars().take(40).collect();
            }
            let hold = (random(5) == 0 && !piece.is_empty() && text.get(places[from]..).is_some_and(|t| t.starts_with(piece)))
                .then(|| places[from]..places[from] + piece.len());
            let given = found(&mut cache, &text, hold.clone(), &checker);
            let all = found(&mut ParaCache::new(), &text, hold.clone(), &Teh::default());
            assert!(given.iter().all(|w| all.contains(w)), "{step}: {text:?} {given:?} not all of {all:?}");
            assert!(cache.owes() || given == all, "{step}: {text:?} {given:?} {all:?}, and nothing owed");
            owed += usize::from(cache.owes());
            if random(6) == 0 {
                assert_eq!(cache.settle(&text, hold, &checker), all, "{step}: {text:?}");
                assert!(!cache.owes());
            }
        }
        assert!(owed > 2000, "{owed}");
    }
}

//! Spell checking that asks about one paragraph an edit: what was found in a line is remembered by the line's text.
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;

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

/// The misspelled words of a text, asked of the checker one paragraph an edit.
pub struct ParaCache {
    /// Each line's words, byte ranges into the line. Those in code are among them: the lines around it say what is code.
    words: LineCache<Vec<Range<usize>>>,
    asked: usize,
}

impl Default for ParaCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ParaCache {
    pub fn new() -> Self {
        ParaCache { words: LineCache::new(512), asked: 0 }
    }

    /// The misspelled words of `text`, byte ranges into it, in order, those that touch code (`md::code_ranges`) left
    /// out. A remembered line isn't asked again. Lines in a row that aren't remembered go to `checker` as one text, which
    /// takes it half the time they take one by one. A line that overlaps `hold` (text an input method is composing) is
    /// neither asked nor remembered, and gives none.
    pub fn check(&mut self, text: &str, hold: Option<Range<usize>>, checker: &dyn SpellChecker) -> Vec<Range<usize>> {
        self.words.fit(text.split('\n').count());
        let hold = hold.filter(|h| !h.is_empty());
        let mut found = Vec::new();
        // The lines in a row to ask about.
        let mut run: Vec<Range<usize>> = Vec::new();
        let mut next = 0;
        for s in text.split('\n') {
            let line = next..next + s.len();
            next = line.end + 1;
            let held = hold.as_ref().is_some_and(|h| h.start < line.end && line.start < h.end);
            // A blank line has no words, and asks for no second call when it stands between two paragraphs.
            if !held && s.trim().is_empty() {
                continue;
            }
            let known = if held { Some(Vec::new()) } else { self.words.get(s) };
            let Some(words) = known else {
                run.push(line);
                continue;
            };
            self.ask(text, &mut run, checker, &mut found);
            found.extend(words.into_iter().map(|w| line.start + w.start..line.start + w.end));
        }
        self.ask(text, &mut run, checker, &mut found);
        if !found.is_empty() {
            let code = md::code_ranges(text);
            // In order and apart, so only the first that ends past a word's start can touch it.
            let touching = |w: &Range<usize>| code.get(code.partition_point(|c| c.end <= w.start)).is_some_and(|c| c.start < w.end);
            found.retain(|w| !touching(w));
        }
        found
    }

    /// Asks `checker` about the lines of `run` in one call, remembers what it says of each, and adds it to `found`.
    /// Leaves `run` empty.
    fn ask(&mut self, text: &str, run: &mut Vec<Range<usize>>, checker: &dyn SpellChecker, found: &mut Vec<Range<usize>>) {
        let (Some(first), Some(last)) = (run.first(), run.last()) else { return };
        let start = first.start;
        self.asked += 1;
        let words = checker.misspelled(&text[start..last.end]);
        let mut words = words.into_iter().map(|w| start + w.start..start + w.end).peekable();
        for line in run.drain(..) {
            let mut own = Vec::new();
            // A word that isn't within one line is no line's.
            while let Some(w) = words.next_if(|w| w.start < line.end) {
                if line.start <= w.start && w.end <= line.end {
                    own.push(w.start - line.start..w.end - line.start);
                    found.push(w);
                }
            }
            self.words.put(&text[line], own);
        }
    }

    /// Forgets every line: after Learn or Ignore, whose word may be in any.
    pub fn clear(&mut self) {
        self.words.clear();
    }

    /// How many calls `checker` got.
    pub fn asked(&self) -> usize {
        self.asked
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use notrino_core::md::{style_spans_line, Style};

    use super::*;

    /// Flags every "teh", and records what it is asked.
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
}

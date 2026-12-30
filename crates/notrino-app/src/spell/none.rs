//! No spell checking (Windows and others): no squiggles, no suggestions.
use std::ops::Range;

use super::SpellChecker;

pub struct NoSpell;

impl SpellChecker for NoSpell {
    fn available(&self) -> bool {
        false
    }
    fn misspelled(&self, _: &str) -> Vec<Range<usize>> {
        Vec::new()
    }
    fn guesses(&self, _: &str, _: Range<usize>) -> Vec<String> {
        Vec::new()
    }
    fn learn(&self, _: &str) {}
    fn ignore(&self, _: &str) {}
}

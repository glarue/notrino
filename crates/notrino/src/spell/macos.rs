//! NSSpellChecker: the system language, the user's learned words, per-session ignores.
use std::ops::Range;

use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{NSRange, NSString};

use super::map::{utf16_to_utf8, utf8_to_utf16};
use super::SpellChecker;

const NOT_FOUND: usize = isize::MAX as usize; // NSNotFound
const MAX_GUESSES: usize = 5;

pub struct MacSpell {
    /// Spell document tag: scopes "Ignore Spelling" to this editor.
    tag: isize,
}

impl MacSpell {
    pub fn new() -> Self {
        Self { tag: NSSpellChecker::uniqueSpellDocumentTag() }
    }
}

impl SpellChecker for MacSpell {
    fn misspelled(&self, text: &str) -> Vec<Range<usize>> {
        let sc = NSSpellChecker::sharedSpellChecker();
        let ns = NSString::from_str(text);
        let (mut out, mut from) = (Vec::new(), 0usize);
        loop {
            let r = unsafe {
                sc.checkSpellingOfString_startingAt_language_wrap_inSpellDocumentWithTag_wordCount(
                    &ns,
                    from as isize,
                    None,
                    false,
                    self.tag,
                    std::ptr::null_mut(),
                )
            };
            if r.location == NOT_FOUND || r.length == 0 {
                break;
            }
            let Some(bytes) = utf16_to_utf8(text, r.location..r.location + r.length) else { break };
            out.push(bytes);
            from = r.location + r.length;
        }
        out
    }

    fn guesses(&self, text: &str, word: Range<usize>) -> Vec<String> {
        let Some(units) = utf8_to_utf16(text, word) else { return Vec::new() };
        let sc = NSSpellChecker::sharedSpellChecker();
        sc.guessesForWordRange_inString_language_inSpellDocumentWithTag(
            NSRange::new(units.start, units.len()),
            &NSString::from_str(text),
            None,
            self.tag,
        )
        .map(|a| a.iter().take(MAX_GUESSES).map(|s| s.to_string()).collect())
        .unwrap_or_default()
    }

    fn learn(&self, word: &str) {
        NSSpellChecker::sharedSpellChecker().learnWord(&NSString::from_str(word));
    }

    fn ignore(&self, word: &str) {
        NSSpellChecker::sharedSpellChecker().ignoreWord_inSpellDocumentWithTag(&NSString::from_str(word), self.tag);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_misspellings() {
        let t = "Ths is mispelled";
        let words: Vec<&str> = MacSpell::new().misspelled(t).into_iter().map(|r| &t[r]).collect();
        assert_eq!(words, ["Ths", "mispelled"]);
    }

    #[test]
    fn guesses_include_this() {
        let t = "Ths is fine";
        let g = MacSpell::new().guesses(t, 0..3);
        assert!(g.iter().any(|s| s == "This"), "{g:?}");
        assert!(g.len() <= MAX_GUESSES);
    }
}

//! Spell checking behind a small trait: NSSpellChecker on macOS, ISpellChecker on Windows, nothing elsewhere.
//! All ranges are UTF-8 byte ranges into the text handed in (what Slint's text offsets use).
use std::ops::Range;
use std::time::{Duration, Instant};

pub mod map;
pub mod none;
pub mod para;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;

pub trait SpellChecker: Send {
    /// Whether it checks anything: `NoSpell` doesn't, so the app offers no spelling at all.
    fn available(&self) -> bool {
        true
    }
    /// Byte ranges of the misspelled words in `text`, in order.
    fn misspelled(&self, text: &str) -> Vec<Range<usize>>;
    /// The same, and how long it took. A test's checker says what it likes, so that no test goes by the machine's speed.
    fn misspelled_timed(&self, text: &str) -> (Vec<Range<usize>>, Duration) {
        let start = Instant::now();
        let words = self.misspelled(text);
        (words, start.elapsed())
    }
    /// Up to five suggestions for the word at `word` (a byte range into `text`).
    fn guesses(&self, text: &str, word: Range<usize>) -> Vec<String>;
    /// Adds the word to the user's dictionary (persists system-wide).
    fn learn(&self, word: &str);
    /// Ignores the word for the rest of this session.
    fn ignore(&self, word: &str);
}

/// The platform's spell checker. On Windows `NoSpell` when the system has none to give (`WinSpell::new`).
pub fn system() -> Box<dyn SpellChecker> {
    #[cfg(target_os = "macos")]
    return Box::new(macos::MacSpell::new());
    #[cfg(windows)]
    return match self::windows::WinSpell::new() {
        Some(s) => Box::new(s),
        None => Box::new(none::NoSpell),
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    return Box::new(none::NoSpell);
}

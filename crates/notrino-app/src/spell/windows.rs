//! The Windows spell checker (`ISpellChecker`): the first of the user's languages it knows, else en-US; the user's added
//! words; per-session ignores.
//!
//! Its COM objects can't leave the thread that made them, and the app's checker must be `Send`: they live on a thread
//! of their own, which each call asks and waits for.
//!
//! A word learned or ignored stops being flagged at once, as on the Mac. The system's checker may flag it a while
//! longer: the user's word lists are files kept by a spell-checking service outside this process, which says when it
//! has taken a change in (`SpellCheckerChanged`). So the session's own words are left out here as well.
use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::thread;

use ::windows::core::{HSTRING, PWSTR};
use ::windows::Win32::Foundation::S_OK;
use ::windows::Win32::Globalization::{
    GetUserPreferredUILanguages, ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory, CORRECTIVE_ACTION,
    CORRECTIVE_ACTION_DELETE, MUI_LANGUAGE_NAME,
};
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use super::map::utf16_to_utf8;
use super::SpellChecker;

const MAX_GUESSES: usize = 5;
/// When none of the user's languages has a dictionary.
const FALLBACK: &str = "en-US";

type Job = Box<dyn FnOnce(&ISpellChecker) + Send>;

pub struct WinSpell {
    jobs: Sender<Job>,
    /// The words learned or ignored in this session.
    known: Mutex<HashSet<String>>,
    /// An `Add` failed and was logged; the next one to fail isn't.
    add_failed: AtomicBool,
}

impl WinSpell {
    /// `None` when COM or the system's checker can't be had, or no dictionary is installed for the user's languages or
    /// en-US.
    pub fn new() -> Option<WinSpell> {
        let (jobs, inbox) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let spawned = thread::Builder::new().name("spell".into()).spawn(move || serve(inbox, ready));
        if let Err(e) = spawned {
            log::warn!("no spell checker: its thread didn't start ({e})");
            return None;
        }
        match opened.recv() {
            Ok(Ok(())) => Some(WinSpell { jobs, known: Mutex::default(), add_failed: AtomicBool::new(false) }),
            Ok(Err(why)) => {
                log::warn!("no spell checker: {why}");
                None
            }
            Err(_) => {
                log::warn!("no spell checker: its thread stopped while opening it");
                None
            }
        }
    }

    /// Runs `job` on the checker's thread and waits for its answer. `None` if that thread is gone.
    fn ask<T: Send + 'static>(&self, job: impl FnOnce(&ISpellChecker) -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.jobs.send(Box::new(move |c| _ = tx.send(job(c)))).ok()?;
        rx.recv().ok()
    }

    fn know(&self, word: &str) {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).insert(word.to_owned());
    }
}

/// The checker's thread: opens it, answers the jobs, and lets COM go once the `WinSpell` is dropped.
fn serve(inbox: Receiver<Job>, ready: Sender<Result<(), String>>) {
    // A multithreaded apartment of this thread's own. GPUI's thread keeps the one it made (OLE's) to itself.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if let Err(e) = init.ok() {
        _ = ready.send(Err(format!("COM didn't start ({e})")));
        return;
    }
    match open() {
        Ok(checker) => {
            _ = ready.send(Ok(()));
            for job in inbox {
                job(&checker);
            }
        }
        Err(why) => _ = ready.send(Err(why)),
    }
    // The checker went at the end of its arm, before COM.
    unsafe { CoUninitialize() };
}

fn open() -> Result<ISpellChecker, String> {
    let factory: ISpellCheckerFactory = unsafe { CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("the system's spell checker didn't start ({e})"))?;
    let tags = user_languages();
    let language = tags
        .iter()
        .map(String::as_str)
        .chain([FALLBACK])
        .map(HSTRING::from)
        .find(|tag| unsafe { factory.IsSupported(tag) }.is_ok_and(|b| b.as_bool()))
        .ok_or_else(|| format!("no dictionary for {tags:?} or {FALLBACK}"))?;
    unsafe { factory.CreateSpellChecker(&language) }.map_err(|e| format!("{language} didn't open ({e})"))
}

/// The user's display languages, most wanted first (BCP 47 tags such as `en-GB`).
fn user_languages() -> Vec<String> {
    let (mut count, mut len) = (0u32, 0u32);
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut len) }.is_err() {
        return Vec::new();
    }
    // Tags, each ended by a NUL, then one more NUL.
    let mut tags = vec![0u16; len as usize];
    let filled =
        unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(PWSTR(tags.as_mut_ptr())), &mut len) };
    if filled.is_err() {
        return Vec::new();
    }
    tags.split(|&u| u == 0).filter(|t| !t.is_empty()).map(String::from_utf16_lossy).collect()
}

fn check(c: &ISpellChecker, text: &str) -> Vec<Range<usize>> {
    errors(c, text)
        .into_iter()
        // A repeated word ("the the"), which it would delete, is no misspelling: as on the Mac.
        .filter(|(_, action)| *action != CORRECTIVE_ACTION_DELETE)
        .filter_map(|(units, _)| utf16_to_utf8(text, units))
        .collect()
}

/// What the system's checker finds in `text`: each error's UTF-16 range, and what it would do about it.
fn errors(c: &ISpellChecker, text: &str) -> Vec<(Range<usize>, CORRECTIVE_ACTION)> {
    let Ok(errors) = (unsafe { c.Check(&HSTRING::from(text)) }) else { return Vec::new() };
    let mut out = Vec::new();
    loop {
        let mut error = None;
        // S_FALSE once there are no more.
        if unsafe { errors.Next(&mut error) } != S_OK {
            break;
        }
        let Some(error) = error else { break };
        let (Ok(start), Ok(len)) = (unsafe { error.StartIndex() }, unsafe { error.Length() }) else { continue };
        let action = unsafe { error.CorrectiveAction() }.unwrap_or_default();
        out.push((start as usize..start as usize + len as usize, action));
    }
    out
}

fn suggest(c: &ISpellChecker, word: &str) -> Vec<String> {
    let Ok(list) = (unsafe { c.Suggest(&HSTRING::from(word)) }) else { return Vec::new() };
    let mut got = [PWSTR::null(); MAX_GUESSES];
    let mut n = 0u32;
    // S_FALSE when it has fewer: `n` says how many it gave.
    if unsafe { list.Next(&mut got, Some(&mut n)) }.is_err() {
        return Vec::new();
    }
    let guesses = got.iter().take(n as usize).filter_map(|p| {
        let guess = unsafe { p.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
        guess
    });
    // A word it knows comes back as its own suggestion.
    guesses.filter(|g| g != word).collect()
}

impl SpellChecker for WinSpell {
    fn misspelled(&self, text: &str) -> Vec<Range<usize>> {
        let owned = text.to_owned();
        let found = self.ask(move |c| check(c, &owned)).unwrap_or_default();
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        found.into_iter().filter(|r| text.get(r.clone()).is_none_or(|w| !known.contains(w))).collect()
    }

    fn guesses(&self, text: &str, word: Range<usize>) -> Vec<String> {
        let Some(word) = text.get(word).map(str::to_owned) else { return Vec::new() };
        self.ask(move |c| suggest(c, &word)).unwrap_or_default()
    }

    /// Known at once for this session; kept for later ones by the system's `Add`.
    fn learn(&self, word: &str) {
        self.know(word);
        let w = HSTRING::from(word);
        if let Some(Err(e)) = self.ask(move |c| unsafe { c.Add(&w) }) {
            if !self.add_failed.swap(true, Ordering::Relaxed) {
                log::warn!("the system's spell checker didn't keep a learned word ({e}); it is known until the app quits");
            }
        }
    }

    fn ignore(&self, word: &str) {
        self.know(word);
        let w = HSTRING::from(word);
        self.ask(move |c| _ = unsafe { c.Ignore(&w) });
    }
}

#[cfg(test)]
impl WinSpell {
    /// Takes a learned word back out of the user's dictionary (`ISpellChecker2::Remove`, Windows 10 on). False if it
    /// couldn't.
    fn forget(&self, word: &str) -> bool {
        use ::windows::core::Interface;
        use ::windows::Win32::Globalization::ISpellChecker2;
        let word = HSTRING::from(word);
        self.ask(move |c| c.cast::<ISpellChecker2>().and_then(|c| unsafe { c.Remove(&word) }).is_ok()).unwrap_or(false)
    }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init, reason = "a list of one byte range is the answer expected")]
mod tests {
    use std::io::Write;
    use std::time::{Duration, Instant};

    use super::*;

    fn flagged<'t>(s: &WinSpell, t: &'t str) -> Vec<&'t str> {
        s.misspelled(t).into_iter().map(|r| &t[r]).collect()
    }

    #[test]
    fn the_ci_runner_has_a_speller() {
        let s = WinSpell::new().expect("no Windows spell checker on this machine, so the other tests here checked nothing");
        let line = "The quick brown fox jumps over the lazy dog while the band plays a tset of old songs in the park, and \
                    everyone nearby stops to listen for a minute before they walk home along the river in the evening.";
        assert_eq!(line.chars().count(), 200);
        let mut times: Vec<Duration> = (0..100)
            .map(|_| {
                let (words, took) = s.misspelled_timed(line);
                assert_eq!(words, [67..71], "only \"tset\"");
                took
            })
            .collect();
        times.sort();
        let median = (times[49] + times[50]) / 2;
        // Straight to stderr, past the test harness's capture, so that CI's log shows it when the test passes.
        let _ = writeln!(std::io::stderr(), "WinSpell: one check of a 200-character line, median of 100: {median:?}");
    }

    #[test]
    fn finds_misspellings() {
        let Some(s) = WinSpell::new() else {
            eprintln!("no speller on this machine");
            return;
        };
        let t = "This is a tset";
        assert_eq!(s.misspelled(t), [10..14]);
        assert_eq!(flagged(&s, t), ["tset"]);
    }

    #[test]
    fn guesses_are_at_most_five_and_include_test() {
        let Some(s) = WinSpell::new() else {
            eprintln!("no speller on this machine");
            return;
        };
        let g = s.guesses("This is a tset", 10..14);
        assert!(g.len() <= MAX_GUESSES, "{g:?}");
        assert!(g.iter().any(|w| w == "test"), "{g:?}");
    }

    #[test]
    fn ranges_are_bytes_after_an_emoji() {
        let Some(s) = WinSpell::new() else {
            eprintln!("no speller on this machine");
            return;
        };
        // The family emoji is 18 bytes and 8 UTF-16 units (three people and two joiners), then a space.
        let t = "👩‍👩‍👧 tset";
        assert_eq!(s.misspelled(t), [19..23]);
        assert_eq!(flagged(&s, t), ["tset"]);
        let g = s.guesses(t, 19..23);
        assert!(g.iter().any(|w| w == "test"), "{g:?}");
    }

    #[test]
    fn a_doubled_word_is_no_misspelling() {
        let Some(s) = WinSpell::new() else {
            eprintln!("no speller on this machine");
            return;
        };
        let t = "I saw the the cat";
        // The system's checker does flag the second "the", to be deleted: leaving it out is ours to do.
        let found = s.ask(move |c| errors(c, t)).unwrap();
        assert!(found.iter().any(|(_, action)| *action == CORRECTIVE_ACTION_DELETE), "{found:?}");
        assert_eq!(s.misspelled(t), Vec::<Range<usize>>::new());
    }

    /// Takes the word back out of the user's dictionary when dropped, even when an assertion stops the test.
    struct Forget<'a> {
        s: &'a WinSpell,
        word: &'static str,
        /// Whether a failed `Remove` fails the test: only when the word went in.
        must: bool,
    }

    impl Drop for Forget<'_> {
        fn drop(&mut self) {
            let removed = self.s.forget(self.word);
            if self.must && !thread::panicking() {
                assert!(removed, "{} couldn't be taken back out of the user's dictionary", self.word);
            }
        }
    }

    /// How long the system's own checker took to stop flagging `word` in `t`, polled for 3 s; `None` if it still does.
    fn system_drops(s: &WinSpell, t: &'static str, word: &'static str) -> Option<Duration> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let flags = move |c: &ISpellChecker| {
                errors(c, t).into_iter().any(|(units, _)| utf16_to_utf8(t, units).is_some_and(|r| &t[r] == word))
            };
            if !s.ask(flags).unwrap() {
                return Some(start.elapsed());
            }
            thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn after(took: Option<Duration>) -> String {
        match took {
            Some(d) => format!("stopped flagging it after {d:?}"),
            None => "still flagged it after 3 s".into(),
        }
    }

    #[test]
    fn learn_and_ignore_stop_the_flag() {
        let Some(s) = WinSpell::new() else {
            eprintln!("no speller on this machine");
            return;
        };
        // Words of this test's own, so that no other test sees them learned.
        let (t, word) = ("a notrinotestlearned word", "notrinotestlearned");
        assert_eq!(flagged(&s, t), [word], "before Learn");
        let mut forget = Forget { s: &s, word, must: true };
        s.learn(word);
        let at_once = flagged(&s, t);
        // What the system makes of it (CI's log shows it): `Add` again, to see what it says, and the system's own checker.
        let added = s.ask(move |c| unsafe { c.Add(&HSTRING::from(word)) }).unwrap();
        forget.must = added.is_ok();
        let took = system_drops(&s, t, word);
        let _ = writeln!(std::io::stderr(), "WinSpell: Learn: Add gave {added:?}; the system's checker {}", after(took));
        assert_eq!(at_once, [] as [&str; 0], "at once after Learn");

        let (t, word) = ("a notrinotestignored word", "notrinotestignored");
        assert_eq!(flagged(&s, t), [word], "before Ignore");
        s.ignore(word);
        let at_once = flagged(&s, t);
        let took = system_drops(&s, t, word);
        let _ = writeln!(std::io::stderr(), "WinSpell: Ignore: the system's checker {}", after(took));
        assert_eq!(at_once, [] as [&str; 0], "at once after Ignore");
    }
}

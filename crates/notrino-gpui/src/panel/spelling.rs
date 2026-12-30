//! Spelling in the editor: the app's checker behind the library's hook, asked for one paragraph an edit and never for
//! text an input method is composing; and the editor's right-click menu, which begins with what a misspelled word may
//! have meant.
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::{App, SharedString};
use gpui_component::input::{self, Copy, CorrectSpelling, Cut, LearnSpelling, Misspelling, Paste, Rope, SelectAll};
use notrino_app::spell::para::ParaCache;
use notrino_app::spell::SpellChecker;

use super::menu::Item;
use crate::keys::{AttachPicture, IgnoreSpelling, NoKey, ToggleSpelling};

/// The app's checker for one editor. The `Editor` tells it what its field holds (`set_hold`); the library asks it about
/// that through `Hook`.
pub struct Speller {
    checker: Box<dyn SpellChecker>,
    found: RefCell<ParaCache>,
    on: Cell<bool>,
    held: RefCell<Held>,
    /// It was asked about a text it hadn't been told of, and gave no word (`check`).
    early: Cell<bool>,
}

/// The field, as the `Editor` last read it.
#[derive(Default)]
struct Held {
    /// All of its text, with what is being composed.
    text: Rope,
    composing: Option<Range<usize>>,
}

impl Speller {
    /// `on` is the setting's.
    pub fn new(checker: Box<dyn SpellChecker>, on: bool) -> Rc<Speller> {
        Rc::new(Speller {
            checker,
            found: RefCell::default(),
            on: Cell::new(on),
            held: RefCell::default(),
            early: Cell::new(false),
        })
    }

    /// False over `NoSpell`: then the app offers no spelling, in the menu or in the settings.
    pub fn available(&self) -> bool {
        self.checker.available()
    }

    pub fn is_on(&self) -> bool {
        self.on.get()
    }

    /// Turned on, it asks about everything again: a word may have been learned in another app since.
    pub fn set_on(&self, on: bool) {
        if on && !self.on.get() {
            self.found.borrow_mut().clear();
        }
        self.on.set(on);
    }

    /// The field holds `text`, and `composing` in it isn't committed. The editor says so at every change, both read at
    /// once.
    ///
    /// True when the library's answer for this text may be wrong, so that it must be made to ask again: it asks once for
    /// each text, and it asked before this, or the same text was composed and is committed now.
    pub fn set_hold(&self, text: &Rope, composing: Option<Range<usize>>) -> bool {
        let mut held = self.held.borrow_mut();
        let another_hold = held.composing != composing && held.text == *text;
        *held = Held { text: text.clone(), composing };
        self.early.take() || another_hold
    }

    /// The misspelled words of `text`; none while off.
    ///
    /// The library asks as it draws the field, and in the update that marks a text that can be before the editor has
    /// heard of it (its observers run once the update ends). Nothing in the field's value says what is composed. So only
    /// the text `set_hold` was told of goes to the checker, without the lines composed in; any other gives no word, and
    /// `set_hold` has the library ask again.
    pub fn check(&self, text: &str) -> Vec<Range<usize>> {
        if !self.is_on() || !self.available() {
            return Vec::new();
        }
        let held = self.held.borrow();
        if held.text != *text {
            self.early.set(true);
            return Vec::new();
        }
        self.found.borrow_mut().check(text, held.composing.clone(), &*self.checker)
    }

    /// `word` isn't marked any more, for the rest of this session.
    pub fn ignore(&self, word: &str) {
        self.checker.ignore(word);
        self.found.borrow_mut().clear();
    }

    /// Asks the checker for a word nobody waits for. The Mac's takes tens of milliseconds over the first ones it is asked
    /// for, which would be the first keys typed.
    pub fn warm_up(&self) {
        if self.is_on() && self.available() {
            let word = "wrold";
            self.checker.misspelled(word);
            self.checker.guesses(word, 0..word.len());
        }
    }

    /// How many times the checker was asked for a text's words.
    pub fn asked(&self) -> usize {
        self.found.borrow().asked()
    }
}

/// How many guesses the menu lists.
const MAX_GUESSES: usize = 5;

/// The library's hook over a `Speller`.
pub struct Hook(pub Rc<Speller>);

impl input::SpellChecker for Hook {
    fn misspelled_words(&self, text: &str, _: &App) -> Vec<Range<usize>> {
        self.0.check(text)
    }

    fn guesses(&self, word: &str, _: &App) -> Vec<SharedString> {
        let guesses = self.0.checker.guesses(word, 0..word.len());
        guesses.into_iter().take(MAX_GUESSES).map(SharedString::from).collect()
    }

    fn learn(&self, word: &str, _: &mut App) {
        self.0.checker.learn(word);
        self.0.found.borrow_mut().clear();
    }
}

/// The editor's right-click menu, in the Slint app's words. `word`: the misspelled word it was opened on.
pub fn menu_items(word: Option<&Misspelling>, speller: &Speller, can_attach: bool) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(word) = word {
        if word.guesses.is_empty() {
            // Grayed, so its action is never sent.
            items.push(Item::row("No guesses found", NoKey).enabled(false));
        }
        let guess = |g: &SharedString| Item::row(g.clone(), CorrectSpelling { replacement: g.clone() });
        items.extend(word.guesses.iter().take(MAX_GUESSES).map(guess));
        items.push(Item::row("Learn Spelling", LearnSpelling));
        items.push(Item::row("Ignore Spelling", IgnoreSpelling));
        items.push(Item::Separator);
    }
    items.push(Item::row("Cut", Cut));
    items.push(Item::row("Copy", Copy));
    items.push(Item::row("Paste", Paste));
    items.push(Item::row("Attach Picture…", AttachPicture).enabled(can_attach));
    items.push(Item::Separator);
    items.push(Item::row("Select All", SelectAll));
    if speller.available() {
        items.push(Item::Separator);
        items.push(Item::row("Check Spelling", ToggleSpelling).checked(speller.is_on()));
    }
    items
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gpui::{div, point, prelude::*, px, Action, Context, Entity, EntityInputHandler as _, Modifiers, MouseButton, TestAppContext};
    use gpui::{VisualTestContext, Window};
    use gpui_component::input::TextareaState;
    use notrino_app::spell::none::NoSpell;
    use notrino_core::Settings;

    use super::*;
    use crate::keys;
    use crate::panel::editor::Editor;
    use crate::panel::menu::labels;
    use crate::panel::view::tests::deps;
    use crate::panel::view::PanelView;
    use crate::settings::SettingsGlobal;
    use crate::testrig::{commit_text, keys as press, mark_text, open, type_text};

    /// What a `Fake` was asked and told.
    #[derive(Default)]
    pub(crate) struct Heard {
        pub(crate) asked: Vec<String>,
        learned: Vec<String>,
        ignored: Vec<String>,
    }

    /// Flags every "teh" until it is ignored or learned, and has seven guesses for it.
    #[derive(Clone, Default)]
    pub(crate) struct Fake(pub(crate) Arc<Mutex<Heard>>);

    const GUESSES: [&str; 7] = ["the", "tech", "ten", "tea", "eh", "meh", "teeth"];

    impl SpellChecker for Fake {
        fn misspelled(&self, text: &str) -> Vec<Range<usize>> {
            let mut heard = self.0.lock().unwrap();
            heard.asked.push(text.to_string());
            if heard.learned.iter().chain(&heard.ignored).any(|w| w == "teh") {
                return Vec::new();
            }
            text.match_indices("teh").map(|(i, w)| i..i + w.len()).collect()
        }
        fn guesses(&self, text: &str, word: Range<usize>) -> Vec<String> {
            if &text[word] == "teh" { GUESSES.map(str::to_string).to_vec() } else { Vec::new() }
        }
        fn learn(&self, word: &str) {
            self.0.lock().unwrap().learned.push(word.into());
        }
        fn ignore(&self, word: &str) {
            self.0.lock().unwrap().ignored.push(word.into());
        }
    }

    impl Fake {
        fn saw(&self, word: &str) -> bool {
            self.0.lock().unwrap().asked.iter().any(|t| t.contains(word))
        }

        fn last(&self) -> String {
            self.0.lock().unwrap().asked.last().cloned().unwrap_or_default()
        }
    }

    struct Fixture(Entity<Editor>);

    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(div().w(px(600.)).child(self.0.clone()))
        }
    }

    /// The editor over a fake checker, focused, spelling on.
    struct Rig<'a> {
        editor: Entity<Editor>,
        field: Entity<TextareaState>,
        speller: Rc<Speller>,
        fake: Fake,
        cx: &'a mut VisualTestContext,
    }

    fn rig(cx: &mut TestAppContext) -> Rig<'_> {
        let fake = Fake::default();
        let speller = Speller::new(Box::new(fake.clone()), true);
        let s = speller.clone();
        let (view, cx) = open(cx, |window, cx| {
            keys::bind_editor(cx);
            Fixture(cx.new(|cx| Editor::new(Duration::from_secs(1), "".into(), s, window, cx)))
        });
        let editor = view.read_with(cx, |v, _| v.0.clone());
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let mut r = Rig { editor, field, speller, fake, cx };
        r.with(|e, window, cx| {
            e.set_height(px(300.), cx);
            e.focus(window, cx);
        });
        r
    }

    impl Rig<'_> {
        fn with<R>(&mut self, f: impl FnOnce(&mut Editor, &mut Window, &mut Context<Editor>) -> R) -> R {
            let r = self.cx.update(|window, cx| self.editor.update(cx, |e, cx| f(e, window, cx)));
            self.cx.run_until_parked();
            r
        }

        fn load(&mut self, text: &str) {
            self.with(|e, window, cx| e.load(text, window, cx));
        }

        fn text(&mut self) -> String {
            self.editor.read_with(self.cx, |e, cx| e.text(cx))
        }

        fn select(&mut self, range: Range<usize>) {
            self.field.update(self.cx, |f, cx| f.set_selected_range(range, cx));
            self.cx.run_until_parked();
        }

        fn act(&mut self, action: impl Action) {
            self.cx.dispatch_action(action);
            self.cx.run_until_parked();
        }

        /// A right-click in the middle of `range`, moved right by `past` px. The menu's rows. (On the Mac and Windows
        /// GPUI's test window opens no menu. On Linux the library draws one, which Esc closes.)
        fn right_click(&mut self, range: Range<usize>, past: f32) -> Vec<Option<String>> {
            let at = self.field.read_with(self.cx, |f, _| f.range_to_bounds(&range)).expect("drawn").center();
            right_click(self.cx, at + point(px(past), px(0.)));
            self.with(|e, window, cx| e.focus(window, cx));
            self.editor.read_with(self.cx, |e, cx| labels(&e.menu(cx)))
        }

        /// Whether the menu on `range` is a misspelled word's.
        fn flagged(&mut self, range: Range<usize>) -> bool {
            self.right_click(range, 0.).iter().any(|l| l.as_deref() == Some("Learn Spelling"))
        }
    }

    pub(crate) fn right_click(cx: &mut VisualTestContext, at: gpui::Point<gpui::Pixels>) {
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        if cfg!(not(any(target_os = "macos", windows))) {
            press(cx, "escape");
        }
    }

    fn some(labels: &[&str]) -> Vec<Option<String>> {
        labels.iter().map(|l| (*l != "-").then(|| l.to_string())).collect()
    }

    // --- what the checker is asked

    #[gpui::test]
    fn typing_in_a_long_draft_checks_and_styles_one_paragraph(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        let lines: Vec<String> = (0..300).map(|i| format!("{:<59}.", format!("line {i} with **bold** and teh"))).collect();
        assert_eq!(lines.join("").len(), 18_000);
        r.load(&lines.join("\n"));
        let made = |r: &mut Rig| r.editor.read_with(r.cx, |e, _| e.styler().made());
        assert_eq!((r.speller.asked(), made(&mut r)), (1, 300));
        type_text(r.cx, "x");
        assert_eq!((r.speller.asked(), made(&mut r)), (2, 301));
        assert_eq!(r.fake.last(), format!("{}x", lines[299]), "the last line alone");
    }

    #[gpui::test]
    fn spelling_off_asks_nothing_and_on_asks_again(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("teh is ok");
        assert!(r.flagged(0..3));
        r.with(|e, _, cx| e.set_spelling(false, cx));
        assert!(!r.speller.is_on());
        let asked = r.speller.asked();
        assert!(!r.flagged(0..3), "off clears at once");
        r.select(9..9);
        type_text(r.cx, " teh ");
        assert_eq!(r.speller.asked(), asked, "off asks nothing");
        r.with(|e, _, cx| e.set_spelling(true, cx));
        assert_eq!(r.speller.asked(), asked + 1, "on asks at once");
        assert!(r.flagged(0..3));
        r.with(|e, _, cx| e.set_spelling(false, cx));
        r.with(|e, _, cx| e.set_spelling(true, cx));
        assert_eq!(r.speller.asked(), asked + 2, "and again for a text it has seen");
    }

    #[gpui::test]
    fn text_being_composed_is_never_asked(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("one teh\ntwo ");
        let asked = r.speller.asked();
        mark_text(r.cx, &r.field, "zug");
        mark_text(r.cx, &r.field, "zugz");
        assert!(!r.fake.saw("zug"));
        assert_eq!(r.speller.asked(), asked, "the other line is remembered");
        let text = "one teh\ntwo zugz";
        let words: Vec<&str> = r.speller.check(text).into_iter().map(|w| &text[w]).collect();
        assert_eq!(words, ["teh"], "and keeps its word");
        commit_text(r.cx, &r.field, "zug");
        assert_eq!(r.fake.last(), "two zug", "committed, it is asked");
    }

    /// The library asks for the field's text as it draws, and the editor hears of a mark only once the update that made
    /// it ends. A frame drawn inside that update comes first.
    #[gpui::test]
    fn a_frame_drawn_before_the_editor_hears_of_the_mark_asks_nothing(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("teh ");
        let (field, asked) = (r.field.clone(), r.speller.asked());
        r.cx.update(|window, cx| {
            for text in ["zug", "zugz"] {
                field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, text, None, window, cx));
                window.draw(cx).clear(cx);
            }
        });
        r.cx.run_until_parked();
        assert!(!r.fake.saw("zug"), "{:?}", r.fake.0.lock().unwrap().asked);
        assert_eq!(r.speller.asked(), asked);
        // The composition moves to another line in one update: what was held is no longer what is composed.
        r.load("one\ntwo");
        r.cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_and_mark_text_in_range(None, "a", None, window, cx));
        });
        r.cx.run_until_parked();
        r.cx.update(|window, cx| {
            field.update(cx, |f, cx| {
                f.replace_text_in_range(None, "b", window, cx);
                f.set_selected_range(0..0, cx);
                f.replace_and_mark_text_in_range(None, "zugzw", None, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        r.cx.run_until_parked();
        assert!(!r.fake.saw("zug"), "{:?}", r.fake.0.lock().unwrap().asked);
        // The library was told of no word then, and keeps an answer for as long as the text stays: it is made to ask
        // again.
        r.load("");
        r.cx.update(|window, cx| {
            field.update(cx, |f, cx| f.replace_text_in_range(None, "teh and", window, cx));
            window.draw(cx).clear(cx);
        });
        r.cx.run_until_parked();
        assert!(r.flagged(0..3));
    }

    /// An input method may end by leaving its text as it stands: the same text, now committed.
    #[gpui::test]
    fn a_word_left_by_the_input_method_is_checked_then(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        mark_text(r.cx, &r.field, "teh and");
        assert_eq!(r.speller.asked(), 0);
        r.cx.update(|window, cx| r.field.update(cx, |f, cx| f.unmark_text(window, cx)));
        r.cx.run_until_parked();
        assert_eq!(r.fake.last(), "teh and");
        assert!(r.flagged(0..3));
    }

    /// The Slint app's: after another text comes in, nothing of the old one's is marked.
    #[gpui::test]
    fn squiggles_go_at_once_when_the_text_is_replaced(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("teh is ok");
        assert!(r.flagged(0..3));
        let asked = r.speller.asked();
        r.load("teh is ok");
        assert_eq!(r.speller.asked(), asked, "the same text keeps them");
        assert!(r.flagged(0..3));
        r.load("all fine here");
        assert!(!r.flagged(0..3));
    }

    /// The Slint app's.
    #[gpui::test]
    fn words_in_code_are_never_flagged(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("`teh` and teh");
        assert!(!r.flagged(1..4) && r.flagged(10..13), "the bare word, not the one in backticks");
        r.load("```\nteh\n```\nteh");
        assert!(!r.flagged(4..7) && r.flagged(12..15), "the fourth line's word");
    }

    // --- what is picked in the menu

    #[gpui::test]
    fn a_guess_picked_replaces_the_word_as_one_undo_step(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("I teh it");
        r.select(3..3);
        r.act(CorrectSpelling { replacement: "the".into() });
        assert_eq!(r.text(), "I the it");
        press(r.cx, "secondary-z");
        assert_eq!(r.text(), "I teh it");
        assert_eq!(r.editor.read_with(r.cx, |e, cx| e.selection(cx)), 3..3, "the caret back, nothing selected");
        // Apart from the typing before and after it, and on the word clicked, not the one at the caret.
        r.load("");
        type_text(r.cx, "teh é teh");
        assert_eq!(r.right_click(0..3, 0.)[0].as_deref(), Some("the"));
        r.act(CorrectSpelling { replacement: "the".into() });
        type_text(r.cx, "!");
        assert_eq!(r.text(), "the! é teh");
        for text in ["the é teh", "teh é teh", ""] {
            press(r.cx, "secondary-z");
            assert_eq!(r.text(), text);
        }
    }

    #[gpui::test]
    fn ignore_stops_marking_the_word_and_learn_reaches_the_checker(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("a teh b\nteh c");
        assert!(r.flagged(2..5) && r.flagged(8..11));
        r.act(IgnoreSpelling);
        assert_eq!(r.fake.0.lock().unwrap().ignored, ["teh"]);
        assert!(!r.flagged(2..5) && !r.flagged(8..11), "on every line, with no edit");
        let mut r = rig(cx);
        r.load("a teh b\nteh c");
        assert!(r.flagged(2..5));
        r.act(LearnSpelling);
        assert_eq!(r.fake.0.lock().unwrap().learned, ["teh"]);
        assert!(!r.flagged(2..5) && !r.flagged(8..11));
        assert_eq!(r.text(), "a teh b\nteh c");
    }

    // --- the menu

    #[gpui::test]
    fn the_menu_opens_on_the_word_under_the_click(cx: &mut TestAppContext) {
        let mut r = rig(cx);
        r.load("teh fine\nand teh");
        let word = some(&["the", "tech", "ten", "tea", "eh", "Learn Spelling", "Ignore Spelling", "-"]);
        assert_eq!(r.right_click(0..3, 0.)[..8], word);
        assert_eq!(r.right_click(13..16, 0.)[..8], word, "on the second line");
        assert_eq!(r.right_click(4..8, 0.)[0].as_deref(), Some("Cut"), "on another word");
        assert_eq!(r.right_click(13..16, 100.)[0].as_deref(), Some("Cut"), "in the space after the line");
        // The click leaves the keyboard in the field, where it was made.
        type_text(r.cx, "!");
        assert_eq!(r.text(), "teh fine\nand teh!");
        // With a selection the click keeps it, and the word is still the one clicked.
        r.select(0..8);
        assert_eq!(r.right_click(0..3, 0.)[..8], word);
        assert_eq!(r.editor.read_with(r.cx, |e, cx| e.selection(cx)), 0..8);
    }

    #[test]
    fn the_menu_on_a_misspelled_word_lists_five_guesses_then_learn_and_ignore() {
        let speller = Speller::new(Box::new(Fake::default()), true);
        let guesses = GUESSES.iter().take(5).map(|g| SharedString::from(*g)).collect();
        let word = Misspelling { range: 0..3, word: "teh".into(), guesses };
        let items = menu_items(Some(&word), &speller, false);
        let after = ["Cut", "Copy", "Paste", "Attach Picture…", "-", "Select All", "-", "Check Spelling"];
        let mut all = vec!["the", "tech", "ten", "tea", "eh", "Learn Spelling", "Ignore Spelling", "-"];
        all.extend(after);
        assert_eq!(labels(&items), some(&all));
        let row = |items: &[Item], name: &str| {
            let found = items.iter().find_map(|i| match i {
                Item::Row { label, enabled, checked, .. } if label == name => Some((*enabled, *checked)),
                _ => None,
            });
            found.unwrap_or_else(|| panic!("no {name}"))
        };
        assert_eq!(row(&items, "Check Spelling"), (true, Some(true)));
        assert_eq!(row(&items, "the"), (true, None));
        assert_eq!(row(&items, "Attach Picture…"), (false, None));
        assert_eq!(row(&menu_items(None, &speller, true), "Attach Picture…"), (true, None));
        speller.set_on(false);
        assert_eq!(row(&menu_items(None, &speller, true), "Check Spelling"), (true, Some(false)));
        let picked = |name: &str| {
            let found = items.iter().find_map(|i| match i {
                Item::Row { label, action, .. } if label == name => Some(action.boxed_clone()),
                _ => None,
            });
            found.expect("the row")
        };
        assert!(picked("ten").partial_eq(&CorrectSpelling { replacement: "ten".into() }));
        assert!(picked("Learn Spelling").partial_eq(&LearnSpelling));
        assert!(picked("Ignore Spelling").partial_eq(&IgnoreSpelling));
        assert!(picked("Check Spelling").partial_eq(&ToggleSpelling));
    }

    #[test]
    fn with_no_guesses_the_menu_says_so_and_off_a_word_it_starts_at_cut() {
        let speller = Speller::new(Box::new(Fake::default()), true);
        let word = Misspelling { range: 0..3, word: "teh".into(), guesses: Vec::new() };
        let items = menu_items(Some(&word), &speller, false);
        assert_eq!(labels(&items)[..5], some(&["No guesses found", "Learn Spelling", "Ignore Spelling", "-", "Cut"]));
        assert!(matches!(items[0], Item::Row { enabled: false, .. }));
        assert_eq!(labels(&menu_items(None, &speller, false))[0].as_deref(), Some("Cut"));
    }

    #[test]
    fn without_a_checker_there_is_no_spelling_item() {
        let speller = Speller::new(Box::new(NoSpell), true);
        assert!(!speller.available());
        let after = some(&["Cut", "Copy", "Paste", "Attach Picture…", "-", "Select All"]);
        assert_eq!(labels(&menu_items(None, &speller, false)), after);
    }

    // --- the setting

    /// The panel with `settings`, shown, with the keyboard in its field.
    fn panel(cx: &mut TestAppContext, settings: Settings) -> (Entity<PanelView>, Fake, tempfile::TempDir, &mut VisualTestContext) {
        let fake = Fake::default();
        let (dir, deps) = deps(settings, Box::new(fake.clone()));
        let (view, cx) = open(cx, move |window, cx| {
            keys::bind_panel(cx);
            PanelView::new(Rc::new(|_| {}), deps, window, cx)
        });
        cx.update(|window, cx| view.update(cx, |v, cx| v.focus_field(window, cx)));
        cx.run_until_parked();
        fake.0.lock().unwrap().asked.clear();
        (view, fake, dir, cx)
    }

    /// The menu after a right-click on the text's first characters.
    fn menu_at_the_start(view: &Entity<PanelView>, cx: &mut VisualTestContext) -> Vec<Option<String>> {
        let editor = view.read_with(cx, |v, _| v.editor().clone());
        let field = editor.read_with(cx, |e, _| e.field().clone());
        let at = field.read_with(cx, |f, _| f.range_to_bounds(&(0..3))).expect("drawn").center();
        right_click(cx, at);
        cx.update(|window, cx| editor.update(cx, |e, cx| e.focus(window, cx)));
        cx.run_until_parked();
        editor.read_with(cx, |e, cx| labels(&e.menu(cx)))
    }

    #[gpui::test]
    fn check_spelling_flips_the_setting_and_saves_it(cx: &mut TestAppContext) {
        let (view, _, dir, cx) = panel(cx, Settings { max_list_h: 300, ..Settings::default() });
        type_text(cx, "teh is ok");
        assert_eq!(menu_at_the_start(&view, cx)[0].as_deref(), Some("the"));
        let file = dir.path().join("settings.toml");
        let state = |cx: &mut VisualTestContext| {
            let (on, st) = view.read_with(cx, |v, _| (v.speller().is_on(), v.state().settings.get().spell_check));
            let global = cx.update(|_, cx| cx.global::<SettingsGlobal>().0.spell_check);
            let saved = std::fs::read_to_string(&file).expect("the settings file");
            assert!(saved.contains("max_list_h = 300"), "the other settings stay: {saved}");
            (on, st, global, saved.contains("spell_check = false"), saved.contains("spell_check = true"))
        };
        cx.dispatch_action(ToggleSpelling);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, false, false, true, false));
        let menu = menu_at_the_start(&view, cx);
        assert_eq!((menu[0].as_deref(), menu.last()), (Some("Cut"), Some(&Some("Check Spelling".into()))));
        cx.dispatch_action(ToggleSpelling);
        cx.run_until_parked();
        assert_eq!(state(cx), (true, true, true, false, true));
        assert_eq!(menu_at_the_start(&view, cx)[0].as_deref(), Some("the"));
    }

    /// The file is the person's too: what they changed in it since the launch stays.
    #[gpui::test]
    fn check_spelling_keeps_a_hand_edit_of_the_settings_file(cx: &mut TestAppContext) {
        let (_view, _, dir, cx) = panel(cx, Settings::default());
        let file = dir.path().join("settings.toml");
        std::fs::write(&file, "max_list_h = 321\n").unwrap();
        cx.dispatch_action(ToggleSpelling);
        cx.run_until_parked();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("max_list_h = 321") && saved.contains("spell_check = false"), "{saved}");
    }

    /// The Slint app's.
    #[gpui::test]
    fn a_launch_with_spelling_off_never_checks(cx: &mut TestAppContext) {
        let (view, fake, _dir, cx) = panel(cx, Settings { spell_check: false, ..Settings::default() });
        type_text(cx, "teh is ok");
        assert!(!view.read_with(cx, |v, _| v.speller().is_on()));
        assert_eq!(menu_at_the_start(&view, cx)[0].as_deref(), Some("Cut"));
        assert_eq!(view.read_with(cx, |v, _| v.speller().asked()), 0);
        assert!(fake.0.lock().unwrap().asked.is_empty());
    }

    /// The Slint app's.
    #[gpui::test]
    fn right_click_while_off_shows_no_guesses(cx: &mut TestAppContext) {
        let (view, _, _dir, cx) = panel(cx, Settings::default());
        type_text(cx, "teh is ok");
        assert_eq!(menu_at_the_start(&view, cx)[0].as_deref(), Some("the"));
        cx.update(|_, cx| crate::settings::set(cx, Settings { spell_check: false, ..Settings::default() }));
        cx.run_until_parked();
        assert_eq!(menu_at_the_start(&view, cx)[0].as_deref(), Some("Cut"));
    }
}

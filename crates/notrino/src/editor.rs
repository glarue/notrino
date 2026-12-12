//! Editor-side glue between the Slint editor and the rest of the app: the one undoable text
//! replacement, grouped undo for it, and the spell-check squiggles and menu (in the single editor, or in each run of a
//! column while one shows the note).
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::spell::{self, SpellChecker};
use crate::{EditorBridge, PanelWindow, Seg};

/// Recheck spelling this long after the last edit, unless the edit finished a word.
pub const SPELL_DELAY: Duration = Duration::from_millis(100);
/// Text line height: font size times the editor's `line-height-factor`.
const LINE_H: f32 = 15.0 * 1.17;
/// Smallest width given to the last character of a wrapped run, where its right edge is unknown.
const MIN_LAST_CHAR_W: f32 = 6.0;

// ---- undoable replacement -------------------------------------------------------------------

/// Whether `TextInput` would refuse to insert `s`: it drops text holding control characters other
/// than `\n` (a tab, the `\r` of a CRLF, DEL...), and a leading tab would move focus instead.
pub fn has_uninsertable(s: &str) -> bool {
    s.chars().any(|c| c.is_control() && c != '\n')
}

/// Replaces `range` (bytes) of the editor text with `new` so that it lands in the editor's own undo
/// stack: select the range, then type `new` as one synthetic key event. Setting `text` instead would
/// wipe the undo history. Returns how many undo steps it really added: 0 when nothing was done or the
/// editor did not take the insert, else 1 (pure insert) or 2 (a delete plus an insert).
///
/// `TextInput` ignores typed text while a control modifier is down, so with `cmd_held` (a ⌘ shortcut
/// triggered this) ⌘ is released around the insert and pressed again after.
pub fn replace_undoable(ui: &PanelWindow, range: Range<usize>, new: &str, cmd_held: bool) -> usize {
    let before = ui.get_text().to_string();
    let Some(old) = before.get(range.clone()) else { return 0 };
    if new.is_empty() || old == new || has_uninsertable(new) {
        return 0;
    }
    ui.invoke_set_selection(range.start as i32, range.end as i32);
    let w = ui.window();
    let cmd = || slint::SharedString::from(Key::Control);
    if cmd_held {
        w.dispatch_event(WindowEvent::KeyReleased { text: cmd() });
    }
    w.dispatch_event(WindowEvent::KeyPressed { text: new.into() });
    w.dispatch_event(WindowEvent::KeyReleased { text: new.into() });
    if cmd_held {
        w.dispatch_event(WindowEvent::KeyPressed { text: cmd() });
    }
    ui.invoke_focus_panel();
    let expected = format!("{}{new}{}", &before[..range.start], &before[range.end..]);
    if ui.get_text() != expected {
        return 0; // the editor ignored it: no undo items were added
    }
    if range.is_empty() { 1 } else { 2 }
}

/// A multi-step edit made by `replace_undoable`, which ⌘Z should undo (and ⌘⇧Z redo) in one go.
#[derive(Clone)]
struct Group {
    before: String,
    after: String,
    steps: usize,
}

/// Remembers the last grouped edit. A group only applies while the text is still exactly what it
/// left, so any other edit in between makes ⌘Z fall back to a single step.
#[derive(Default)]
pub struct UndoGroups {
    undo: Option<Group>,
    redo: Option<Group>,
}

impl UndoGroups {
    pub fn record(&mut self, before: &str, after: &str, steps: usize) {
        if steps == 0 || before == after {
            return; // nothing happened: the earlier group and edits stay as they were
        }
        self.undo = (steps > 1).then(|| Group { before: before.into(), after: after.into(), steps });
        self.redo = None;
    }

    /// Nothing is grouped: ⌘Z and ⌘⇧Z are one editor step each.
    #[cfg(test)]
    pub fn is_clear(&self) -> bool {
        self.undo.is_none() && self.redo.is_none()
    }

    /// Any edit that did not come through `record`/`undo_steps`/`redo_steps`.
    pub fn forget(&mut self) {
        self.undo = None;
        self.redo = None;
    }

    /// How many editor undo steps one ⌘Z is, with the editor showing `current`.
    pub fn undo_steps(&mut self, current: &str) -> usize {
        match self.undo.take() {
            Some(g) if g.after == current => {
                let n = g.steps;
                self.redo = Some(g);
                n
            }
            _ => {
                self.redo = None;
                1
            }
        }
    }

    /// How many editor redo steps one ⌘⇧Z is, with the editor showing `current`.
    pub fn redo_steps(&mut self, current: &str) -> usize {
        match self.redo.take() {
            Some(g) if g.before == current => {
                let n = g.steps;
                self.undo = Some(g);
                n
            }
            _ => 1,
        }
    }
}

// ---- spelling -------------------------------------------------------------------------------

/// A flagged line run on screen, in editor-content coordinates, and the word it belongs to, in text `text` of what is
/// checked (`Texts`: 0 in the single editor, the row of its run in a column).
struct Hit {
    text: usize,
    word: Range<usize>,
    x: f32,
    y: f32,
    w: f32,
}

/// The word the open context menu is about, in the run right-clicked (`None`: the single editor).
struct MenuTarget {
    run: Option<usize>,
    word: Range<usize>,
    text: String,
    guesses: Vec<String>,
}

/// What spelling checks: the single editor's text, or while a column shows the note each of its rows' (a picture's
/// `None`). Each run of a column is an editor of its own: its squiggles go to its row, measured in its text.
#[derive(Clone, Debug, PartialEq)]
struct Texts {
    column: bool,
    texts: Vec<Option<String>>,
}

impl Texts {
    fn of(ui: &PanelWindow) -> Texts {
        if !ui.get_column_mode() {
            return Texts { column: false, texts: vec![Some(ui.get_text().into())] };
        }
        let texts = ui.get_pieces().iter().map(|r| (r.kind == 0).then(|| r.text.to_string())).collect();
        Texts { column: true, texts }
    }

    /// The same texts laid out alike: in the same mode, with as many rows, the pictures in the same rows.
    fn alike(&self, other: &Texts) -> bool {
        self.column == other.column && self.texts.len() == other.texts.len() && self.texts.iter().zip(&other.texts).all(|(a, b)| a.is_some() == b.is_some())
    }
}

pub struct Spelling {
    checker: Box<dyn SpellChecker>,
    ui: slint::Weak<PanelWindow>,
    timer: slint::Timer,
    hits: RefCell<Vec<Hit>>,
    menu: RefCell<Option<MenuTarget>>,
    /// The run whose menu was right-clicked last (`None`: the single editor's).
    menu_run: Cell<Option<usize>>,
    /// Latest caret position the hidden twin reported.
    probed: Cell<(f32, f32)>,
    /// The texts the current squiggles were computed for.
    checked: RefCell<Texts>,
    /// Whether the panel checks spelling at all (the `spell_check` setting).
    enabled: Cell<bool>,
    /// Handle to itself for the timer closure.
    this: std::rc::Weak<Spelling>,
}

impl Spelling {
    pub fn new(ui: slint::Weak<PanelWindow>) -> Rc<Self> {
        Self::with_checker(ui, spell::system())
    }

    pub fn with_checker(ui: slint::Weak<PanelWindow>, checker: Box<dyn SpellChecker>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            checker,
            ui,
            timer: slint::Timer::default(),
            hits: RefCell::default(),
            menu: RefCell::default(),
            menu_run: Cell::new(None),
            probed: Cell::new((0.0, 0.0)),
            // As though an empty editor had been checked.
            checked: RefCell::new(Texts { column: false, texts: vec![Some(String::new())] }),
            enabled: Cell::new(true),
            this: this.clone(),
        })
    }

    /// Whether spelling is being checked.
    pub fn enabled(&self) -> bool {
        self.enabled.get()
    }

    /// Turns checking on or off. Off: the squiggles go at once and nothing is asked of the checker; on: the texts are
    /// checked at once.
    pub fn set_enabled(&self, on: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<EditorBridge>().set_spell_check(on);
        }
        if self.enabled.replace(on) == on {
            return;
        }
        if on {
            self.recompute();
        } else {
            self.timer.stop();
            self.hits.borrow_mut().clear();
            self.publish();
        }
    }

    /// Wires the editor's bridge callbacks that only concern spelling. `replace(run, range, word, guess)` performs the
    /// undoable replacement of `word` at `range` in the single editor (`run` `None`) or in a column's run (it lives in
    /// `Ctl`, which also keeps undo groups). `toggle(on)` is the menu's Check Spelling asking for the setting to become
    /// `on`; this never flips itself, the setting comes back through `set_enabled`.
    pub fn connect(
        self: &Rc<Self>,
        ui: &PanelWindow,
        replace: impl Fn(Option<usize>, Range<usize>, &str, &str) + 'static,
        toggle: impl Fn(bool) + 'static,
    ) {
        let bridge = ui.global::<EditorBridge>();
        bridge.set_segs(ModelRc::from(Rc::new(VecModel::<Seg>::default())));
        let s = self.clone();
        bridge.on_twin_pos(move |p| s.probed.set((p.x, p.y)));
        let s = self.clone();
        bridge.on_layout_changed(move || s.schedule());
        let s = self.clone();
        bridge.on_right_click(move |x, y| s.right_click(None, x, y));
        let s = self.clone();
        bridge.on_run_right_click(move |i, x, y| usize::try_from(i).is_ok_and(|i| s.right_click(Some(i), x, y)));
        let s = self.clone();
        bridge.on_guess_picked(move |i| {
            if let Some((run, range, word, guess)) = s.pick_guess(i as usize) {
                replace(run, range, &word, &guess);
            }
        });
        let s = self.clone();
        bridge.on_learn(move || s.learn_or_ignore(true));
        let s = self.clone();
        bridge.on_ignore(move || s.learn_or_ignore(false));
        let s = self.clone();
        bridge.on_toggle_spell_check(move || toggle(!s.enabled()));
    }

    /// Rechecks `SPELL_DELAY` after the last call.
    pub fn schedule(&self) {
        self.schedule_in(SPELL_DELAY);
    }

    /// The texts were replaced from code (another note, back to compose, a save, a column's rows moved): squiggles drawn
    /// for other texts than those on show go at once, so none sits under text it wasn't measured for while the recheck
    /// (`schedule`) waits. The same texts keep theirs.
    pub fn text_replaced(&self) {
        if !self.enabled.get() {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            let stale = !self.hits.borrow().is_empty() && Texts::of(&ui) != *self.checked.borrow();
            if stale {
                self.hits.borrow_mut().clear();
                self.publish();
            }
        }
        self.schedule();
    }

    /// The user edited the text (the single editor's, or a column's: any of its runs, or its rows). Squiggles from the
    /// edit point on may now sit under the wrong letters, so they go until the recheck, as do all of a column's once its
    /// rows moved; finishing a word (a space or punctuation typed) rechecks on the next event-loop turn, anything else
    /// after `SPELL_DELAY`.
    pub fn on_edit(&self) {
        if !self.enabled.get() {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        let now = Texts::of(&ui);
        let (stale, finished_word) = {
            let checked = self.checked.borrow();
            let alike = checked.alike(&now);
            // Per text, where the edit begins and what it inserted (`None`: unchanged, or the rows moved).
            let spans: Vec<Option<(usize, &str)>> = checked
                .texts
                .iter()
                .zip(&now.texts)
                .map(|(old, new)| match (old, new) {
                    (Some(old), Some(new)) if alike && old != new => Some(edit_span(old, new)),
                    _ => None,
                })
                .collect();
            // Per text, whether it is unchanged: compared once each, not once per squiggle (and not at all when the rows
            // moved, which drops every squiggle).
            let unchanged: Vec<bool> =
                if alike { (0..checked.texts.len().max(now.texts.len())).map(|k| checked.texts.get(k) == now.texts.get(k)).collect() } else { Vec::new() };
            let mut hits = self.hits.borrow_mut();
            let n = hits.len();
            hits.retain(|h| {
                alike
                    && match spans.get(h.text) {
                        Some(Some((from, _))) => h.word.end < *from,
                        // An unchanged text keeps its squiggles.
                        _ => unchanged.get(h.text).copied().unwrap_or(true),
                    }
            });
            let mut edited = spans.iter().flatten();
            let finished = match (edited.next(), edited.next()) {
                (Some((_, inserted)), None) => inserted.chars().last().is_some_and(|c| !c.is_alphanumeric() && c != '\'' && c != '’'),
                _ => false,
            };
            (hits.len() != n, finished)
        };
        if stale {
            self.publish();
        }
        self.schedule_in(if finished_word { Duration::ZERO } else { SPELL_DELAY });
    }

    fn schedule_in(&self, delay: Duration) {
        let this = self.this.clone();
        self.timer.start(slint::TimerMode::SingleShot, delay, move || {
            if let Some(s) = this.upgrade() {
                s.recompute();
            }
        });
    }

    /// Checks the texts and rebuilds the squiggles: for each flagged word the twin (the editor's, or the column's for a
    /// run) reports the caret position at every character boundary, which gives each line run's left edge and width.
    pub fn recompute(&self) {
        self.timer.stop();
        let Some(ui) = self.ui.upgrade() else { return };
        let checked = Texts::of(&ui);
        let mut hits = Vec::new();
        // Off: nothing is asked of the checker, and the squiggles are cleared below.
        if self.enabled.get() {
            for (i, text) in checked.texts.iter().enumerate() {
                let Some(text) = text else { continue };
                let run = checked.column.then_some(i);
                let code = notrino_core::md::code_ranges(text);
                let words = self.checker.misspelled(text);
                for word in words.into_iter().filter(|w| !code.iter().any(|c| w.start < c.end && c.start < w.end)) {
                    let mut at: Vec<usize> = text[word.clone()].char_indices().map(|(i, _)| word.start + i).collect();
                    at.push(word.end);
                    let pts: Vec<(f32, f32)> = at.iter().map(|&k| self.probe(&ui, run, k, text.len())).collect();
                    for (x, y, w) in runs(&pts) {
                        hits.push(Hit { text: i, word: word.clone(), x, y, w });
                    }
                }
            }
        }
        *self.hits.borrow_mut() = hits;
        *self.checked.borrow_mut() = checked;
        self.publish();
    }

    /// Draws the squiggles for the current hits: in the single editor, or in a column each run's under it (its row
    /// takes them; a row whose squiggles are the same is left alone).
    fn publish(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let hits = self.hits.borrow();
        let segs = |text: Option<usize>| -> Vec<Seg> {
            hits.iter()
                .filter(|h| text.is_none_or(|t| h.text == t))
                .map(|h| Seg { x: h.x, y: h.y + LINE_H - 3.0, w: h.w, cmds: zigzag(h.w).into() })
                .collect()
        };
        let bridge = ui.global::<EditorBridge>();
        if !ui.get_column_mode() {
            bridge.set_segs(ModelRc::from(Rc::new(VecModel::from(segs(None)))));
            return;
        }
        // A column: the hidden editor draws none.
        if bridge.get_segs().row_count() > 0 {
            bridge.set_segs(ModelRc::from(Rc::new(VecModel::<Seg>::default())));
        }
        let rows = ui.get_pieces();
        for i in 0..rows.row_count() {
            let Some(mut row) = rows.row_data(i).filter(|r| r.kind == 0) else { continue };
            let mine = segs(Some(i));
            if row.segs.iter().eq(mine.iter().cloned()) {
                continue;
            }
            // The row holds the run's text as it is (the run writes it there as it is typed): only its squiggles change.
            row.segs = ModelRc::from(Rc::new(VecModel::from(mine)));
            rows.set_row_data(i, row);
        }
    }

    /// The caret position at byte `at` of the single editor's text (`run` `None`) or of run `run`'s, `len` long.
    fn probe(&self, ui: &PanelWindow, run: Option<usize>, at: usize, len: usize) -> (f32, f32) {
        let other = if at == 0 { len as i32 } else { 0 };
        match run {
            Some(i) => ui.invoke_probe_run(i as i32, at as i32, other),
            None => ui.invoke_probe(at as i32, other),
        }
        self.probed.get()
    }

    /// The flagged word under an editor-local point of text `text`.
    fn hit_test(&self, text: usize, x: f32, y: f32) -> Option<Range<usize>> {
        let hits = self.hits.borrow();
        hits.iter().find(|h| h.text == text && x >= h.x - 1.0 && x <= h.x + h.w + 1.0 && y >= h.y && y <= h.y + LINE_H).map(|h| h.word.clone())
    }

    /// The text the menu acts on: the single editor's (`run` `None`), or run `run`'s while a column shows the note.
    fn text_of(ui: &PanelWindow, run: Option<usize>) -> Option<String> {
        match run {
            None => Some(ui.get_text().into()),
            Some(i) => ui.get_pieces().row_data(i).filter(|r| r.kind == 0).map(|r| r.text.into()),
        }
    }

    /// Fills the context menu for a right click at an editor-local point of the single editor (`run` `None`) or of
    /// run `run`. Always shows the menu, except for an editor that isn't on show (the single editor while a column
    /// shows the note, a run while none does).
    fn right_click(&self, run: Option<usize>, x: f32, y: f32) -> bool {
        let Some(ui) = self.ui.upgrade() else { return false };
        if ui.get_column_mode() != run.is_some() {
            return false;
        }
        // The squiggles are stale: the edit is newer than the last check (or a column's rows moved since).
        if self.enabled.get() && (self.timer.running() || (run.is_some() && Texts::of(&ui) != *self.checked.borrow())) {
            self.recompute();
        }
        let Some(text) = Self::text_of(&ui, run) else { return false };
        // Off, no hit is left to find.
        let target = self.hit_test(run.unwrap_or(0), x, y).and_then(|word| {
            let w = text.get(word.clone())?.to_string();
            let guesses = self.checker.guesses(&text, word.clone());
            Some(MenuTarget { run, word, text: w, guesses })
        });
        let bridge = ui.global::<EditorBridge>();
        bridge.set_menu_word(target.as_ref().map(|t| t.text.as_str()).unwrap_or("").into());
        let shown: Vec<slint::SharedString> = target.iter().flat_map(|t| t.guesses.iter().map(|g| g.as_str().into())).collect();
        bridge.set_guesses(ModelRc::from(Rc::new(VecModel::from(shown))));
        *self.menu.borrow_mut() = target;
        self.menu_run.set(run);
        true
    }

    /// The run whose spelling menu was right-clicked last (`None`: the single editor's): where the menu shows.
    pub fn menu_run(&self) -> Option<usize> {
        self.menu_run.get()
    }

    /// The run (`None`: the single editor), range, word and text for guess `i`, if the word is still where the menu
    /// found it.
    fn pick_guess(&self, i: usize) -> Option<(Option<usize>, Range<usize>, String, String)> {
        let ui = self.ui.upgrade()?;
        let menu = self.menu.borrow();
        let t = menu.as_ref()?;
        let guess = t.guesses.get(i)?.clone();
        let now = Self::text_of(&ui, t.run).filter(|_| ui.get_column_mode() == t.run.is_some())?;
        (now.get(t.word.clone()) == Some(t.text.as_str())).then(|| (t.run, t.word.clone(), t.text.clone(), guess))
    }

    fn learn_or_ignore(&self, learn: bool) {
        if let Some(t) = self.menu.borrow().as_ref() {
            if learn {
                self.checker.learn(&t.text);
            } else {
                self.checker.ignore(&t.text);
            }
        }
        self.recompute();
    }
}

/// Line runs `(x, y, width)` from the caret positions at each character boundary of one word
/// (`pts.len()` = characters + 1). A word that wraps gives one run per line.
/// Where `new` first differs from `old` (a byte offset on a char boundary of both) and the text inserted there.
fn edit_span<'a>(old: &str, new: &'a str) -> (usize, &'a str) {
    let from = old.char_indices().zip(new.chars()).find(|((_, a), b)| a != b).map_or(old.len().min(new.len()), |((i, _), _)| i);
    let suffix = old[from..].chars().rev().zip(new[from..].chars().rev()).take_while(|(a, b)| a == b).map(|(c, _)| c.len_utf8()).sum::<usize>();
    (from, &new[from..new.len() - suffix])
}

fn runs(pts: &[(f32, f32)]) -> Vec<(f32, f32, f32)> {
    let n = pts.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < n {
        let (x0, y) = pts[i];
        let mut j = i;
        while j + 1 < n && (pts[j + 1].1 - y).abs() < 1.0 {
            j += 1;
        }
        // On a wrapped line the last char's right edge is not measurable (its end boundary reports as the
        // next line's start), so it gets the width of the char before it.
        let w = if j == n - 1 { pts[j].0 - x0 } else { (pts[j].0 - x0) + (pts[j].0 - pts[j.saturating_sub(1).max(i)].0).max(MIN_LAST_CHAR_W) };
        if w > 0.5 {
            out.push((x0, y, w));
        }
        i = j + 1;
    }
    out
}

/// Path commands for a zig-zag `w` wide (2px steps, 2px amplitude).
fn zigzag(w: f32) -> String {
    let mut cmds = String::from("M 0 0");
    let (mut x, mut up) = (0.0f32, false);
    while x < w {
        x += 2.0;
        cmds += &format!(" L {} {}", x.min(w), if up { 0 } else { 2 });
        up = !up;
    }
    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_span_finds_the_insert_point_and_text() {
        assert_eq!(edit_span("teh", "teh "), (3, " "));
        assert_eq!(edit_span("a b", "a xb"), (2, "x"));
        assert_eq!(edit_span("abc", "ac"), (1, ""));
        assert_eq!(edit_span("", "hi"), (0, "hi"));
        assert_eq!(edit_span("same", "same"), (4, ""));
        assert_eq!(edit_span("café x", "café, x"), (5, ","));
        assert_eq!(edit_span("aa", "aaa"), (2, "a"));
    }

    #[test]
    fn group_undoes_in_one_step_while_text_is_untouched() {
        let mut g = UndoGroups::default();
        g.record("a Ths b", "a This b", 2);
        assert_eq!(g.undo_steps("a This b"), 2);
        assert_eq!(g.redo_steps("a Ths b"), 2);
        assert_eq!(g.undo_steps("a This b"), 2, "redo re-arms the group");
    }

    #[test]
    fn group_is_dropped_once_the_text_moved_on() {
        let mut g = UndoGroups::default();
        g.record("a Ths b", "a This b", 2);
        assert_eq!(g.undo_steps("a This bx"), 1);
        assert_eq!(g.redo_steps("a Ths b"), 1);
        g.record("x", "y", 1);
        assert_eq!(g.undo_steps("y"), 1, "a single-step edit needs no group");
    }

    #[test]
    fn runs_split_at_line_wraps() {
        // "abc" on one line: boundaries 0, 8, 16, 24.
        assert_eq!(runs(&[(10.0, 0.0), (18.0, 0.0), (26.0, 0.0), (34.0, 0.0)]), [(10.0, 0.0, 24.0)]);
        // "abcd" wrapping after "ab": the third boundary starts the next line at x = 0.
        let r = runs(&[(100.0, 0.0), (108.0, 0.0), (116.0, 0.0), (0.0, 17.55), (8.0, 17.55)]);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], (100.0, 0.0, 16.0 + 8.0));
        assert_eq!(r[1], (0.0, 17.55, 8.0));
    }

    #[test]
    fn zigzag_ends_at_the_width() {
        assert_eq!(zigzag(5.0), "M 0 0 L 2 2 L 4 0 L 5 2");
    }
}

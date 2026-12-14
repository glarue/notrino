//! Deleting a note from the panel, on `Ctl`, and the waiting a reopened draft's discard shares with it
//! (`draft_discard`: the same button, prompt and Undo line, one waiting at a time, either kind: `Pending`). While a
//! note is open in edit mode with its text here, the ⋯ menu's "Delete Note", the footer's red trash button ("Delete")
//! and ⇧⌘⌫ each ask first (`ask_trash`): a prompt names the note, says where it goes (Recently Deleted for the days
//! set, or the Trash) and counts the notes that link to it; Return or its red Delete confirms, and Esc, Cancel, a click
//! outside or a hide answers no. Confirmed, the delete leaves the note without its drafts (its typing goes with it) and
//! lands on a bare new note, as ⌘N does; the footer line says `Deleted "<name>"` (and how many notes link to it) with
//! Undo for `UNDO_DELETE_MS`, and nothing on disk changes meanwhile. While the delete waits, and until its commit
//! lands, the note is left out of Recent and search (`hide_note`). Undo (the line's button) opens the note again;
//! opening the note any other way drops the delete (`note_opened`). The delete commits (`trash_note_logic`; the waiting
//! part is shared with browse: `crate::trash_wait`) once that time is over, another delete starts, or the panel hides,
//! on the I/O worker as a save runs; as the app quits, here on the main thread. A note that changed since is kept, and
//! the line says so; a failure says so in red. A note with a sync conflict still to settle isn't deleted: the line says
//! so before any prompt, and the panel stays on it.
//!
//! Browse hears of the delete as it begins and ends (`TrashNews`: its pages leave the note out meanwhile), and the panel
//! hears of browse's (`other_trash`): Recent and search leave its note out until it ends, and show the notes as they
//! are once it left the folder.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{log_notice, Ctl, CTL};
use crate::appstate::AppState;
use crate::error::{AppError, Notice, Op};
use crate::note_actions::{has_open_conflict, Trashed};
use crate::panel::compose::{PanelTrash, Pending, Reopen};
use crate::service::NoteRefDto;
use crate::trash_wait::{self, Refused, TrashNews, SETTLE_FIRST, UNDO_DELETE_MS};

/// What a write sent from the panel (a delete's commit, Resolve…'s hold, a save's note now in the index) brings back to
/// the main thread once it is done (`TrashHop`).
pub(super) type TrashDelivery = Box<dyn FnOnce(&Ctl) + Send>;

/// Takes a write sent from the panel from the I/O worker to the main thread as it lands (`Ctl::trash_hop`,
/// `Ctl::land_sent`).
pub(super) type TrashHop = Arc<dyn Fn(TrashDelivery) + Send + Sync>;

/// The app's `TrashHop`: through the event loop to the panel's `Ctl` (`CTL`), as a late note save comes back.
pub(super) fn event_loop_hop() -> TrashHop {
    Arc::new(|d: TrashDelivery| {
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ctl) = CTL.with(|c| c.borrow().clone()) {
                d(&ctl);
            }
        });
    })
}

/// How many notes link to the note at `rel` (its "← N"), as the index counts them; 0 when it can't.
fn links_to(st: &AppState, rel: &Path) -> u32 {
    let rels = [rel.to_path_buf()];
    match st.with_reader(|ix| ix.backlink_counts(&rels)) {
        Ok(counts) => counts.get(rel).copied().unwrap_or(0),
        Err(e) => {
            log::warn!("the index can't count the links to a note to delete: {e}");
            0
        }
    }
}

impl Ctl {
    /// Delete, from the ⋯ menu's item (6), the footer's red trash button or ⇧⌘⌫: asks first, none of them deletes. With
    /// no note open in edit mode, they are Discard (`ask_discard`: a draft reopened into the box). A note whose text
    /// isn't here yet (`NoteLevel::fetch` is `Some`) asks nothing. A note with a sync conflict still to settle is
    /// refused before any prompt: the line says so in red. Otherwise the prompt opens (any other popup closes), naming
    /// the note by its whole title (`trash_wait::full_name`), saying where it goes by the `deleted_days` setting as it
    /// is now (`trash_wait::where_line`), counting the notes that link to it, its red button saying Delete;
    /// `confirm_answered` takes its answer, and a yes hides the note from Recent and search while its delete waits
    /// (`trash_note`).
    pub(super) fn ask_trash(self: &Rc<Self>) {
        let Some(level) = self.nav.trashable() else { return self.ask_discard() };
        if level.fetch.is_some() {
            return;
        }
        let rel = notrino_core::links::from_slash_path(&level.target.rel_path);
        if has_open_conflict(&self.st, &rel) {
            return self.notify(Notice::Blocked(SETTLE_FIRST.into()));
        }
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_confirm_title(format!("Delete \"{}\"?", trash_wait::full_name(Some(&level.title), &rel)).into());
        ui.set_confirm_place(trash_wait::where_line(self.st.settings.get().deleted_days).into());
        ui.set_confirm_links(trash_wait::links_line(self.links_to(&rel)).into());
        ui.set_confirm_action("Delete".into());
        self.nav.open_confirm();
    }

    /// The prompt's answer (Return or its red button: yes; Cancel: no): it closes, a yes moves the note (`trash_note`)
    /// or, with no note in edit mode on top, discards the reopened draft (`discard_draft`), and the editor gets the
    /// keyboard back, as after a ⋯ menu item (`refocus_editor`).
    pub(super) fn confirm_answered(self: &Rc<Self>, yes: bool) {
        if !self.nav.confirm_open() {
            return;
        }
        self.nav.close_popup();
        if yes {
            if self.nav.trashable().is_some() {
                self.trash_note();
            } else {
                self.discard_draft();
            }
        }
        self.refocus_editor();
    }

    /// How many notes link to the note at `rel` (`links_to`).
    fn links_to(&self, rel: &Path) -> u32 {
        links_to(&self.st, rel)
    }

    /// The prompt's yes: deletes the note. Nothing unless a note is open in edit mode with its text here
    /// (`NoteLevel::fetch` is `None`); one that can't be edited is deleted all the same. A note with a sync conflict
    /// still to settle, or a file that can't be stat'ed, is refused: the line says so in red, and the panel stays on
    /// the note. Otherwise the note is left without its drafts for a bare new note (`NavCtl::leave_for_trash`), and
    /// the delete waits for its Undo until `UNDO_DELETE_MS` from now, its line naming the note by its title and
    /// counting the notes that link to it. A delete still waiting commits now (`commit_trash`).
    pub(super) fn trash_note(self: &Rc<Self>) {
        let Some(level) = self.nav.trashable().filter(|l| l.fetch.is_none()) else { return };
        let rel = notrino_core::links::from_slash_path(&level.target.rel_path);
        let wait = match trash_wait::begin(&self.st, &rel, trash_wait::note_name(Some(&level.title), &rel)) {
            Ok(w) => w,
            Err(Refused::Conflict) => return self.notify(Notice::Blocked(SETTLE_FIRST.into())),
            Err(Refused::Unreadable(e)) => return self.notify(Notice::Blocked(e.message())),
        };
        if self.nav.leave_for_trash().is_none() {
            return;
        }
        let back = self.links_to(&rel);
        let line = trash_wait::deleted_line(&wait.name, back);
        let full = trash_wait::deleted_line(&trash_wait::full_name(Some(&level.title), &rel), back);
        let reopen = Reopen { target: level.target, title: level.title, created: level.created };
        let until = Instant::now() + Duration::from_millis(UNDO_DELETE_MS);
        self.hide_note(&reopen.target);
        let what = Pending::Note { wait, reopen };
        let replaced = self.compose.borrow_mut().start_trash(PanelTrash { what, line, full, until });
        if let Some(t) = replaced {
            self.commit_trash(t);
        }
        self.render();
        self.kick();
    }

    /// The footer line's Undo: the delete waiting is dropped, its line goes, and its note opens again in edit mode by
    /// the normal open path (the new note's text, if any, parked under it as when any note opens). Nothing on disk
    /// changed. A discard's Undo puts its draft back (`undo_discard`). False when none waits.
    pub(super) fn undo_trash(self: &Rc<Self>) -> bool {
        let Some(t) = self.take_trash() else { return false };
        match t.what {
            Pending::Note { reopen: Reopen { target, title, created }, .. } => {
                self.unhide_note(&target, false);
                self.nav.open_note(target, title, created, false);
            }
            Pending::Draft { id } => {
                self.undo_discard(id);
            }
        }
        self.render();
        true
    }

    /// From the tick timer (`on_tick`): a delete whose Undo is over at `now` commits (`commit_trash`), and its line
    /// goes.
    pub(super) fn trash_tick(&self, now: Instant) {
        let due = self.compose.borrow_mut().due_trash(now);
        let Some(t) = due else { return };
        self.commit_trash(t);
        self.render();
    }

    /// A note opened on top (`NavCtl::set_on_opened`, `rel` its slash path): when it is the one whose delete waits, the
    /// delete is dropped, as an Undo that doesn't open it again (it is open): nothing on disk changes, and its line
    /// goes. Else the delete would trash the note under its open editor.
    pub(super) fn note_opened(&self, rel: &str) {
        let path = notrino_core::links::from_slash_path(rel);
        let waits = |t: &PanelTrash| matches!(&t.what, Pending::Note { wait, .. } if wait.rel == path);
        let reopened = self.compose.borrow().waiting_trash().is_some_and(waits);
        if reopened {
            if let Some(PanelTrash { what: Pending::Note { reopen, .. }, .. }) = self.take_trash() {
                self.unhide_note(&reopen.target, false);
            }
            self.render();
        }
    }

    /// The delete waiting for its Undo, taken (to be undone or committed), its line with it.
    pub(super) fn take_trash(&self) -> Option<PanelTrash> {
        self.compose.borrow_mut().take_trash()
    }

    /// Commits the delete `t` on the I/O worker, sent as a save is (`trash_wait::commit_run`), and nothing waits for
    /// it: it lands once it is done, through `trash_hop` (`land_sent`), in `trash_landed`, a write that never started
    /// (an earlier one is stalled) among them, at once. Not landed in time, the stalled line shows until it does. A
    /// discard commits here and now (`commit_discard`).
    pub(super) fn commit_trash(&self, t: PanelTrash) {
        match t.what {
            Pending::Note { wait, reopen } => {
                let run = trash_wait::commit_run(&self.st, &wait);
                let (name, target) = (wait.name, reopen.target);
                self.land_sent(Op::TrashNote, run, move |c, r| c.trash_landed(&target, &name, r.and_then(|r| r)));
            }
            Pending::Draft { id } => self.commit_discard(id),
        }
    }

    /// The delete of the note `target` named `name` committed with `r`: its delete is over (`unhide_note`), and the
    /// notice its outcome calls for (`trash_wait::outcome`: a note kept because it changed, a failure; none when done or
    /// already gone) goes on the footer line while the panel shows, else on the menu-bar icon.
    fn trash_landed(&self, target: &NoteRefDto, name: &str, r: Result<Trashed, AppError>) {
        self.unhide_note(target, trash_wait::gone(&r));
        if let Err(e) = &r {
            log::warn!("{e}");
        }
        let Some(n) = trash_wait::outcome(name, &r) else { return };
        if self.visible.get() {
            self.notify(n);
        } else {
            self.notify_hidden(n);
        }
    }

    /// As the app quits (`flush_before_exit`): the delete waiting commits now, here on the main thread
    /// (`trash_wait::commit_now`), so it lands before the app goes. Its notice (a note kept, a failure) has nowhere
    /// left to show: it is logged. Its delete is over (`unhide_note`). A discard commits as it always does
    /// (`commit_discard`).
    pub(super) fn trash_now(&self) {
        let Some(t) = self.take_trash() else { return };
        match t.what {
            Pending::Note { wait, reopen } => {
                let r = trash_wait::commit_now(&self.st, &wait);
                if let Some(n) = trash_wait::outcome(&wait.name, &r) {
                    log_notice(&n);
                }
                self.unhide_note(&reopen.target, trash_wait::gone(&r));
            }
            Pending::Draft { id } => self.commit_discard(id),
        }
    }

    /// The note `target` leaves Recent and search until its delete is over (`unhide_note`), and browse hears of it.
    fn hide_note(&self, target: &NoteRefDto) {
        self.trash_hidden.borrow_mut().insert(target.rel_path.clone());
        self.push_hidden();
        self.news(TrashNews::Began { id: target.id.clone(), rel: target.rel_path.clone() });
    }

    /// The delete of the note `target` is over (undone, dropped, or committed with any outcome: a note kept is listed
    /// again, a note trashed is out of the index already), so the note may be listed; browse hears of it (`gone`: the
    /// note left the folder).
    fn unhide_note(&self, target: &NoteRefDto, gone: bool) {
        if self.trash_hidden.borrow_mut().remove(&target.rel_path) {
            self.push_hidden();
        }
        self.news(TrashNews::Ended { id: target.id.clone(), rel: target.rel_path.clone(), gone });
    }

    /// Tells browse of the panel's delete (`trash_news`).
    fn news(&self, n: TrashNews) {
        let f = self.trash_news.borrow().clone();
        f(n);
    }

    /// Browse's delete (`TrashNews`): as it begins, its note leaves Recent and search (`browse_hidden`); as it ends,
    /// the note may be listed again, and once it left the folder the panel shows the notes as they are now
    /// (`notes_changed`).
    pub(crate) fn other_trash(&self, n: &TrashNews) {
        match n {
            TrashNews::Began { rel, .. } => {
                if self.browse_hidden.borrow_mut().insert(rel.clone()) {
                    self.push_hidden();
                }
            }
            TrashNews::Ended { rel, gone, .. } => {
                if self.browse_hidden.borrow_mut().remove(rel) {
                    self.push_hidden();
                }
                if *gone {
                    self.notes_changed();
                }
            }
        }
    }

    /// Hands Recent and search the notes whose delete waits (or whose commit is still out) in either window.
    fn push_hidden(&self) {
        let mut set = self.trash_hidden.borrow().clone();
        set.extend(self.browse_hidden.borrow().iter().cloned());
        self.history.set_hidden(set.clone());
        self.search.set_hidden(set);
    }

    /// Where the news of the panel's delete goes (the app: browse's `BrowseCtl::other_trash`), as it begins and ends.
    pub(crate) fn set_trash_news(&self, f: impl Fn(TrashNews) + 'static) {
        *self.trash_news.borrow_mut() = Rc::new(f);
    }

    /// Replaces where a delete's commit still out goes once it is done (`trash_hop`).
    #[cfg(test)]
    pub(super) fn set_trash_hop(&self, f: impl Fn(TrashDelivery) + Send + Sync + 'static) {
        *self.trash_hop.borrow_mut() = Arc::new(f);
        self.note.set_indexed(self.indexed_hook()); // a note save's lists reload through it too
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    use notrino_core::syncer::Syncer;
    use slint::platform::Key;
    use slint::ComponentHandle;

    use super::*;
    use crate::app::key_tests::{captured, chord, focus_run, land, open, open_column_note, seed_note, typed, wired_with};
    use crate::appstate::AppState;
    use crate::error::{Cause, Op};
    use crate::note_actions::waiting;
    use crate::panel::nav::NavKey;
    use crate::panel::stack::Fetch;
    use crate::service::{self, NoteRefDto, NoteSummaryDto};
    use crate::sync::TestHooks;
    use crate::trash_wait::UNDO_DELETE_MS;
    use crate::PanelWindow;

    /// The text the tests' note is seeded with: its first line names it.
    const TRIP: &str = "Trip notes\nday one";
    /// The Undo line of `TRIP`'s delete.
    const DELETED: &str = "Deleted \"Trip notes\"";

    /// A moment past the Undo's wait, for a delete started now.
    fn past_the_wait() -> Instant {
        Instant::now() + Duration::from_millis(UNDO_DELETE_MS + 1)
    }

    /// The panel on a temp notes folder, shown, with `prep` run on its state first; the engine's Trash is `TestHooks`'
    /// folder.
    fn rig_with(prep: impl FnOnce(&mut AppState)) -> (tempfile::TempDir, PanelWindow, Rc<Ctl>, Arc<TestHooks>) {
        let hooks = Arc::new(TestHooks::new());
        let h = hooks.clone();
        let (d, ui, ctl) = wired_with(move |st| {
            st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), h));
            prep(st);
        });
        ctl.fresh_show();
        (d, ui, ctl, hooks)
    }

    /// `rig_with`, nothing to prepare.
    fn rig() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>, Arc<TestHooks>) {
        rig_with(|_| {})
    }

    /// The note's file.
    fn file(ctl: &Ctl, n: &NoteSummaryDto) -> PathBuf {
        ctl.st.store.root().join(&n.rel_path)
    }

    /// The recent note whose first line is `first`.
    fn named(ctl: &Ctl, first: &str) -> NoteSummaryDto {
        service::recent_logic(&ctl.st, None, 10).unwrap().into_iter().find(|n| n.first_line == first).unwrap()
    }

    /// The seeded note `TRIP`, open for edit.
    fn trip_open(ctl: &Ctl) -> NoteSummaryDto {
        let n = seed_note(ctl, TRIP);
        open(ctl, &n, false);
        n
    }

    /// The panel's element named `label` for accessibility. "Delete" is two buttons: the footer's, then the
    /// prompt's (`prompt_trash`, `footer_trash`).
    fn element(ui: &PanelWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no element {label:?}"))
    }

    /// Deletes the open note: the ⋯ menu's item asks, and the prompt is answered yes.
    fn trash(ctl: &Rc<Ctl>) {
        ctl.menu_pick(6);
        assert!(ctl.nav.confirm_open(), "the prompt asks");
        ctl.confirm_answered(true);
    }

    /// The path of the note whose delete waits, if one does.
    fn waiting_rel(ctl: &Ctl) -> Option<PathBuf> {
        match &ctl.compose.borrow().waiting_trash()?.what {
            Pending::Note { wait, .. } => Some(wait.rel.clone()),
            Pending::Draft { .. } => None,
        }
    }

    /// The confirm prompt is open, in the router and in the window.
    fn prompt_open(ctl: &Ctl, ui: &PanelWindow) -> bool {
        assert_eq!(ctl.nav.confirm_open(), ui.get_confirm_open(), "the window follows the router");
        ui.get_confirm_open()
    }

    /// The late commits' landings, held for the test to run as the event loop would.
    fn hops(ctl: &Ctl) -> mpsc::Receiver<TrashDelivery> {
        let (tx, rx) = mpsc::channel::<TrashDelivery>();
        let tx = Mutex::new(tx);
        ctl.set_trash_hop(move |d| {
            let _ = tx.lock().unwrap().send(d);
        });
        rx
    }

    /// Delete leaves the note for a bare new note, with the Undo line; nothing on disk changes until the wait is
    /// over, and then the note is in Recently Deleted and the line goes.
    #[test]
    fn delete_lands_on_a_new_note_and_commits_after_the_wait() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        assert_eq!(ctl.nav.top_view(), 0);
        assert_eq!(ui.get_text(), "", "a bare new note");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), (DELETED, false));
        assert_eq!(ui.get_toast_action(), "Undo");
        assert!(file(&ctl, &n).exists());
        assert!(waiting(&ctl.st).is_empty());
        ctl.trash_tick(past_the_wait());
        assert!(!file(&ctl, &n).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
    }

    /// The line counts the notes that link to the note, as browse's does.
    #[test]
    fn the_line_counts_the_notes_that_link_to_it() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = seed_note(&ctl, TRIP);
        let stem = PathBuf::from(&n.rel_path).file_stem().unwrap().to_string_lossy().into_owned();
        seed_note(&ctl, &format!("see [[{stem}]]"));
        open(&ctl, &n, false);
        trash(&ctl);
        assert_eq!(ui.get_toast(), format!("{DELETED} · 1 note links to it"));
    }

    /// Undo opens the note again in edit mode, as it was; nothing is trashed after the wait.
    #[test]
    fn undo_reopens_the_note_untouched() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = seed_note(&ctl, TRIP);
        let before = std::fs::read(file(&ctl, &n)).unwrap();
        open(&ctl, &n, false);
        let body = ui.get_text();
        trash(&ctl);
        assert!(ctl.undo_trash());
        assert_eq!((ctl.nav.top_view(), ui.get_note_mode()), (3, 0), "the note, in edit mode");
        assert_eq!(ctl.nav.note_path().as_deref(), Some(n.rel_path.as_str()));
        assert_eq!(ui.get_text(), body);
        assert_eq!(ui.get_toast_action(), "");
        assert!(!ctl.undo_trash(), "none waits");
        ctl.trash_tick(past_the_wait());
        assert!(waiting(&ctl.st).is_empty());
        assert_eq!(std::fs::read(file(&ctl, &n)).unwrap(), before);
    }

    /// A note saved again while the delete waits is kept, and the line says so.
    #[test]
    fn a_note_saved_again_in_the_wait_is_kept() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        let f = file(&ctl, &n);
        let more = format!("{}more text\n", std::fs::read_to_string(&f).unwrap());
        std::fs::write(&f, more).unwrap();
        ctl.trash_tick(past_the_wait());
        assert!(f.exists());
        assert!(waiting(&ctl.st).is_empty());
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Kept \"Trip notes\": it changed", false));
    }

    /// A note with a sync conflict still to settle is refused when asked, before any prompt: the line says so in red,
    /// and the panel stays on it.
    #[test]
    fn a_conflict_is_refused_before_the_prompt() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = seed_note(&ctl, TRIP);
        crate::sync::leave_a_choice(&ctl.st, &notrino_core::links::from_slash_path(&n.rel_path), "day");
        open(&ctl, &n, false);
        ctl.menu_pick(6);
        assert!(!prompt_open(&ctl, &ui), "no prompt");
        assert_eq!(ctl.nav.top_view(), 3);
        assert_eq!(ctl.nav.note_path().as_deref(), Some(n.rel_path.as_str()));
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Settle its sync conflict first", true));
        assert_eq!(ui.get_toast_action(), "");
        ctl.trash_tick(past_the_wait());
        assert!(waiting(&ctl.st).is_empty());
        assert!(file(&ctl, &n).exists());
    }

    /// The panel hiding commits the delete at once; the next show has no Undo.
    #[test]
    fn hiding_commits_and_the_next_show_has_no_undo() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        ctl.hidden(|| {});
        assert_eq!(waiting(&ctl.st).len(), 1, "at once");
        assert!(!file(&ctl, &n).exists());
        ctl.fresh_show();
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
    }

    /// The ⋯ menu's Delete Note shows only while a note is open in edit mode, off while its text isn't here; a note
    /// that can't be edited can be deleted.
    #[test]
    fn the_menu_item_shows_only_in_an_edit_and_waits_for_a_download() {
        let (d, ui, ctl, _hooks) = rig();
        let menu = || {
            ctl.nav.close_popup();
            ctl.menu_toggle();
            assert!(ctl.nav.menu_open());
            (ui.get_trash_visible(), ui.get_trash_enabled())
        };
        assert!(!menu().0, "at Compose");
        let n = seed_note(&ctl, TRIP);
        ctl.nav.close_popup();
        open(&ctl, &n, true);
        assert!(!menu().0, "in an append");
        ctl.nav.close_popup();
        ctl.nav.on_key(NavKey::Esc, false);
        open(&ctl, &n, false);
        assert_eq!(menu(), (true, true), "in an edit");
        ctl.nav.set_note_fetch(Some(Fetch::Downloading));
        assert_eq!(menu(), (true, false), "while its text downloads");
        ctl.menu_pick(6);
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (3, ""), "nothing happens");
        assert!(!prompt_open(&ctl, &ui), "no prompt");
        ctl.nav.close_popup();
        ctl.nav.on_key(NavKey::Esc, false);
        std::fs::write(d.path().join("bad.md"), "---\nid: [unclosed\n---\nbody text\n").unwrap();
        let t = NoteRefDto { id: "01JBAD00000000000000000000".into(), rel_path: "bad.md".into() };
        assert!(ctl.nav.open_note(t, "bad".into(), None, false));
        assert!(ui.get_read_only());
        assert_eq!(menu(), (true, true), "a note that can't be edited");
        trash(&ctl);
        assert_eq!((ctl.nav.top_view(), ui.get_toast().as_str()), (0, "Deleted \"bad\""));
    }

    /// The menu's row, the prompt's buttons and the footer line's button reach the delete and its Undo.
    #[test]
    fn the_menu_row_and_the_line_button_move_and_undo() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        let ask = || {
            element(&ui, "More actions").invoke_accessible_default_action();
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in
            element(&ui, "Delete Note ⇧⌘⌫").invoke_accessible_default_action();
            assert!(prompt_open(&ctl, &ui));
        };
        ask();
        element(&ui, "Cancel").invoke_accessible_default_action();
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (3, ""));
        ask();
        prompt_trash(&ui).invoke_accessible_default_action();
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (0, "Undo"));
        element(&ui, "Undo").invoke_accessible_default_action();
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (3, ""));
    }

    /// The Undo button takes a mouse click (it sits over the footer's drag area).
    #[test]
    fn the_undo_button_takes_a_mouse_click() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        trash(&ctl);
        let undo = element(&ui, "Undo");
        let (at, size) = (undo.absolute_position(), undo.size());
        let position = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (3, ""));
    }

    /// The note's unsaved typing goes with it: no draft is left.
    #[test]
    fn unsaved_typing_in_the_deleted_note_leaves_no_draft() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        typed(ui.window(), "more");
        assert!(ui.get_text().contains("more"));
        trash(&ctl);
        assert!(service::list_drafts_logic(&ctl.st).unwrap().is_empty());
    }

    /// Undo with text typed in the new note: the note opens over it, and leaving the note brings the text back.
    #[test]
    fn undo_after_typing_a_new_note_parks_it() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        trash(&ctl);
        typed(ui.window(), "fresh");
        assert!(ctl.undo_trash());
        assert_eq!((ctl.nav.top_view(), ui.get_note_mode()), (3, 0));
        ctl.nav.on_key(NavKey::Esc, false);
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, "fresh"));
    }

    /// A second delete commits the first at once; Undo then brings back the second only.
    #[test]
    fn a_second_delete_commits_the_first() {
        let (_d, ui, ctl, _hooks) = rig();
        let a = seed_note(&ctl, "Alpha");
        seed_note(&ctl, "Beta");
        let b = named(&ctl, "Beta");
        open(&ctl, &a, false);
        trash(&ctl);
        open(&ctl, &b, false);
        trash(&ctl);
        assert!(!file(&ctl, &a).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!(ui.get_toast(), "Deleted \"Beta\"");
        assert!(ctl.undo_trash());
        assert_eq!(ctl.nav.note_path().as_deref(), Some(b.rel_path.as_str()));
        ctl.trash_tick(past_the_wait());
        assert_eq!(waiting(&ctl.st).len(), 1, "nothing more");
        assert!(file(&ctl, &b).exists());
    }

    /// Keeps the draft `text` and reopens it into the box, as a click on its row does.
    fn reopen_draft(ctl: &Rc<Ctl>, text: &str) {
        let now = chrono::Local::now().fixed_offset();
        let d = ctl.st.drafts.push(text, None, notrino_core::drafts::DraftMode::New, None, None, &[], now).unwrap().unwrap();
        assert!(ctl.restore_draft(Some(&d.id.to_string())));
    }

    /// The one waiting slot: a discard while a note's delete waits commits the delete, and the discard waits.
    #[test]
    fn a_discard_commits_a_waiting_delete() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        reopen_draft(&ctl, "my draft");
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), "Discard \"my draft\"?");
        ctl.confirm_answered(true);
        assert!(!file(&ctl, &n).exists(), "the delete committed");
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("Discarded \"my draft\"", "Undo"));
        assert!(matches!(ctl.compose.borrow().waiting_trash().map(|t| &t.what), Some(Pending::Draft { .. })), "the discard waits");
        assert_eq!(ctl.st.drafts.list().unwrap().len(), 1, "parked");
    }

    /// The one waiting slot: a note's delete while a discard waits commits the discard (its parked draft is gone), and
    /// the delete waits.
    #[test]
    fn a_delete_commits_a_waiting_discard() {
        let (_d, ui, ctl, _hooks) = rig();
        reopen_draft(&ctl, "my draft");
        ctl.menu_pick(6);
        ctl.confirm_answered(true);
        assert_eq!(ctl.st.drafts.list().unwrap().len(), 1, "parked");
        let n = trip_open(&ctl);
        trash(&ctl);
        assert!(ctl.st.drafts.list().unwrap().is_empty(), "the discard committed");
        assert_eq!(ctl.st.drafts.parked(), None);
        assert_eq!(waiting_rel(&ctl), Some(PathBuf::from(&n.rel_path)), "the delete waits");
        assert!(file(&ctl, &n).exists());
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), (DELETED, "Undo"));
    }

    /// The drafts folder refusing a discard's park while a note's delete waits: the delete still waits, its note on
    /// disk, and its Undo opens the note again.
    #[test]
    fn a_refused_park_leaves_the_waiting_delete() {
        let (_d, _ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        reopen_draft(&ctl, "my draft");
        ctl.st.refuse_drafts();
        ctl.menu_pick(6);
        ctl.confirm_answered(true);
        assert_eq!(waiting_rel(&ctl), Some(PathBuf::from(&n.rel_path)), "the delete still waits");
        assert!(file(&ctl, &n).exists());
        ctl.st.allow_drafts();
        assert!(ctl.undo_trash(), "its Undo");
        assert_eq!(ctl.nav.note_path().as_deref(), Some(n.rel_path.as_str()));
    }

    /// The notes folder not answering as the delete commits: past `timeouts.save` the stalled line shows, and the
    /// delete lands once it's done, through the event loop, with no Kept or error line.
    #[test]
    fn a_late_commit_lands_through_the_event_loop() {
        let (_d, ui, ctl, _hooks) = rig_with(|st| st.timeouts.save = Duration::from_millis(20));
        let rx = hops(&ctl);
        let n = trip_open(&ctl);
        trash(&ctl);
        let hold = ctl.st.io.hold();
        ctl.trash_tick(past_the_wait());
        std::thread::sleep(Duration::from_millis(30));
        service::poll_stalled();
        let stalled = service::stalled(Op::TrashNote, ctl.st.store.root(), Some(ctl.st.timeouts.save)).message();
        assert_eq!((ui.get_toast().to_string(), ui.get_toast_error()), (stalled, true));
        assert!(file(&ctl, &n).exists());
        drop(hold);
        let land = rx.recv_timeout(Duration::from_secs(10)).expect("the delete lands");
        land(&ctl);
        assert!(!file(&ctl, &n).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("", false));
    }

    /// The note opened again while its delete waits (from Recent, search or a draft, in either mode) drops the delete,
    /// as an Undo that doesn't open it again: nothing is deleted, at its time or as the panel hides.
    #[test]
    fn reopening_the_note_in_the_wait_drops_the_delete() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        open(&ctl, &n, false);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
        ctl.trash_tick(past_the_wait());
        assert!(waiting(&ctl.st).is_empty());
        trash(&ctl);
        assert_eq!(ui.get_toast_action(), "Undo");
        open(&ctl, &n, true);
        assert_eq!(ui.get_toast_action(), "", "an append too");
        ctl.trash_tick(past_the_wait());
        ctl.hidden(|| {});
        assert!(file(&ctl, &n).exists());
        assert!(waiting(&ctl.st).is_empty());
    }

    /// A refusal while another delete waits shows over its Undo line, red; once a keystroke clears it, the Undo line
    /// is back.
    #[test]
    fn a_refusal_while_a_delete_waits_shows_over_its_undo_line() {
        let (_d, ui, ctl, _hooks) = rig();
        let a = seed_note(&ctl, "Alpha");
        seed_note(&ctl, TRIP);
        let b = named(&ctl, "Trip notes");
        crate::sync::leave_a_choice(&ctl.st, &notrino_core::links::from_slash_path(&b.rel_path), "day");
        open(&ctl, &a, false);
        trash(&ctl);
        open(&ctl, &b, false);
        ctl.menu_pick(6);
        assert_eq!(ctl.nav.top_view(), 3);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Settle its sync conflict first", true));
        assert_eq!(ui.get_toast_action(), "");
        typed(ui.window(), "x");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Deleted \"Alpha\"", false));
        assert_eq!(ui.get_toast_action(), "Undo");
    }

    /// A late commit that fails while the panel is hidden: the line that said the notes folder wasn't responding
    /// goes (it would greet the next show), and the failure goes to the menu-bar icon.
    #[cfg(unix)]
    #[test]
    fn a_late_commit_that_fails_while_hidden_leaves_no_stalled_line() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, _ui, ctl, _hooks) = rig_with(|st| st.timeouts.save = Duration::from_millis(20));
        let rx = hops(&ctl);
        let n = trip_open(&ctl);
        trash(&ctl);
        let hold = ctl.st.io.hold();
        ctl.hidden(|| {});
        std::thread::sleep(Duration::from_millis(30));
        service::poll_stalled();
        let stalled = service::stalled(Op::TrashNote, ctl.st.store.root(), Some(ctl.st.timeouts.save)).message();
        assert_eq!(ctl.compose.borrow().line(), Some(stalled.as_str()));
        let dir = file(&ctl, &n).parent().unwrap().to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        drop(hold);
        let land = rx.recv_timeout(Duration::from_secs(10)).expect("the delete lands");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        land(&ctl);
        assert!(file(&ctl, &n).exists() && waiting(&ctl.st).is_empty());
        assert_eq!(ctl.compose.borrow().line(), None);
        assert_eq!(captured(), ["Notes folder can't be written to · note not deleted"]);
    }

    /// Quitting while a delete waits commits it before the app goes (`flush_before_exit`).
    #[test]
    fn quitting_commits_the_waiting_delete() {
        let (_d, _ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        crate::app::flush_before_exit(&ctl);
        assert!(!file(&ctl, &n).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!(ctl.compose.borrow().line_action(), "");
    }

    /// A note kept (it changed) as the hide commits its delete: the Kept line goes to the menu-bar icon, not the
    /// footer.
    #[test]
    fn a_kept_delete_landing_while_hidden_goes_to_the_icon() {
        let (_d, _ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        let f = file(&ctl, &n);
        std::fs::write(&f, format!("{}more text\n", std::fs::read_to_string(&f).unwrap())).unwrap();
        ctl.hidden(|| {});
        assert!(f.exists() && waiting(&ctl.st).is_empty());
        assert_eq!(captured(), ["Kept \"Trip notes\": it changed"]);
        assert_eq!(ctl.compose.borrow().line(), None);
    }

    /// A note whose file went since it opened can't be deleted: the line says so in red, and the panel stays on it.
    #[test]
    fn a_note_whose_file_is_gone_is_refused() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        std::fs::remove_file(file(&ctl, &n)).unwrap();
        trash(&ctl);
        let want = AppError::new(Op::TrashNote, Cause::Gone).message();
        assert_eq!(ctl.nav.top_view(), 3);
        assert_eq!((ui.get_toast().to_string(), ui.get_toast_error()), (want, true));
        assert_eq!(ui.get_toast_action(), "");
    }

    /// Opens Recent (from a note, back to Compose first) as the ⋯ menu's first item does, the notes it lists, newest
    /// first; closed again.
    fn recent_texts(ctl: &Rc<Ctl>) -> Vec<String> {
        if ctl.nav.top_view() == 3 {
            ctl.nav.on_key(NavKey::Esc, false);
        }
        ctl.menu_pick(0);
        let texts = ctl.history.note_texts();
        ctl.nav.on_key(NavKey::Esc, false);
        texts
    }

    /// The first lines of what a search for `q` finds, best first (from Compose).
    fn found(ctl: &Rc<Ctl>, ui: &PanelWindow, q: &str) -> Vec<String> {
        use slint::Model;
        if ctl.nav.top_view() == 3 {
            ctl.nav.on_key(NavKey::Esc, false);
        }
        assert!(ctl.nav.on_key(NavKey::CmdF, false));
        ctl.search.on_query(q.into());
        ctl.search.tick_at(f64::MAX);
        let rows = ui.get_search_rows();
        let found = (0..rows.row_count()).map(|i| rows.row_data(i).unwrap().parts.iter().map(|p| p.text.to_string()).collect::<String>()).collect();
        ctl.nav.on_key(NavKey::Esc, false);
        found
    }

    /// From the delete's start the note is left out of Recent and search; no file changes.
    #[test]
    fn the_note_leaves_recent_and_search_while_its_delete_waits() {
        let (_d, ui, ctl, _hooks) = rig();
        seed_note(&ctl, "Alpha notes");
        let n = trip_open(&ctl);
        assert_eq!(found(&ctl, &ui, "notes").len(), 2);
        open(&ctl, &n, false);
        trash(&ctl);
        assert_eq!(ctl.trash_hidden.borrow().iter().collect::<Vec<_>>(), [&n.rel_path]);
        assert_eq!(recent_texts(&ctl), ["Alpha notes"]);
        assert_eq!(found(&ctl, &ui, "notes"), ["Alpha notes"]);
        assert!(file(&ctl, &n).exists());
    }

    /// Undo lists the note again, in Recent and search.
    #[test]
    fn undo_brings_it_back() {
        let (_d, ui, ctl, _hooks) = rig();
        seed_note(&ctl, "Alpha notes");
        trip_open(&ctl);
        trash(&ctl);
        assert!(ctl.undo_trash());
        assert!(ctl.trash_hidden.borrow().is_empty());
        assert_eq!(recent_texts(&ctl), ["Trip notes", "Alpha notes"]);
        assert_eq!(found(&ctl, &ui, "notes").len(), 2);
    }

    /// A note kept (it changed in the wait) is listed again once the delete's outcome lands.
    #[test]
    fn a_kept_outcome_brings_it_back() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        trash(&ctl);
        let f = file(&ctl, &n);
        std::fs::write(&f, format!("{}more text\n", std::fs::read_to_string(&f).unwrap())).unwrap();
        ctl.trash_tick(past_the_wait());
        assert_eq!(ui.get_toast(), "Kept \"Trip notes\": it changed");
        assert!(ctl.trash_hidden.borrow().is_empty());
        assert_eq!(recent_texts(&ctl), ["Trip notes"]);
    }

    /// A delete whose commit is late stays hidden until it lands, and a second delete's note too.
    #[test]
    fn a_second_delete_keeps_the_first_hidden_until_it_lands() {
        let (_d, _ui, ctl, _hooks) = rig_with(|st| st.timeouts.save = Duration::from_millis(20));
        let rx = hops(&ctl);
        let a = trip_open(&ctl);
        seed_note(&ctl, "Beta");
        let b = named(&ctl, "Beta");
        trash(&ctl);
        open(&ctl, &b, false);
        let hold = ctl.st.io.hold();
        trash(&ctl);
        assert!(recent_texts(&ctl).is_empty(), "both are out of Recent");
        drop(hold);
        let land = rx.recv_timeout(Duration::from_secs(10)).expect("the first delete lands");
        land(&ctl);
        assert!(!file(&ctl, &a).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!(ctl.trash_hidden.borrow().iter().collect::<Vec<_>>(), [&b.rel_path], "only the one still waiting");
        assert!(recent_texts(&ctl).is_empty());
    }

    /// Recent opened after the delete leaves the note out, and the selection isn't on it.
    #[test]
    fn recent_opened_after_the_delete_leaves_the_note_out() {
        let (_d, _ui, ctl, _hooks) = rig();
        seed_note(&ctl, "Alpha notes");
        seed_note(&ctl, TRIP);
        ctl.menu_pick(0);
        assert!(ctl.nav.on_key(NavKey::Enter, false));
        assert_eq!(ctl.nav.top_view(), 3, "the newest note, from Recent");
        trash(&ctl);
        ctl.menu_pick(0);
        assert_eq!(ctl.history.note_texts(), ["Alpha notes"]);
        assert_ne!(ctl.history.snapshot().selected_text.as_deref(), Some("Trip notes"));
    }

    /// The quit path lands the delete and lists nothing hidden after.
    #[test]
    fn quitting_unhides_the_note() {
        let (_d, _ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        trash(&ctl);
        crate::app::flush_before_exit(&ctl);
        assert!(ctl.trash_hidden.borrow().is_empty());
    }

    /// The ⋯ menu's Delete Note asks first: the prompt opens over the note, which stays open, and nothing waits.
    #[test]
    fn the_menu_item_asks_first() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        ctl.menu_pick(6);
        assert!(prompt_open(&ctl, &ui));
        assert!(!ui.get_overflow_open(), "the menu closed");
        assert_eq!((ctl.nav.top_view(), ctl.nav.note_path()), (3, Some(n.rel_path.clone())), "the note, still open");
        assert!(ctl.compose.borrow().waiting_trash().is_none(), "nothing waits");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
        assert!(ctl.trash_hidden.borrow().is_empty(), "still listed");
        ctl.trash_tick(past_the_wait());
        assert!(file(&ctl, &n).exists() && waiting(&ctl.st).is_empty());
    }

    /// The prompt names the note by its whole first line, and counts the notes that link to it; none, no count.
    #[test]
    fn the_prompt_names_the_note_and_its_links() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), "Delete \"Trip notes\"?");
        assert_eq!(ui.get_confirm_links(), "");
        ctl.confirm_answered(false);
        let long = "A first line well past the forty characters the Undo line keeps";
        let n = seed_note(&ctl, &format!("{long}\nday one"));
        let stem = PathBuf::from(&n.rel_path).file_stem().unwrap().to_string_lossy().into_owned();
        seed_note(&ctl, &format!("see [[{stem}]]"));
        seed_note(&ctl, &format!("and [[{stem}]] too"));
        open(&ctl, &n, false);
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), format!("Delete \"{long}\"?"));
        assert_eq!(ui.get_confirm_links(), "2 notes link to it");
    }

    /// The prompt asks `Delete "<title>"?`, then says where the note goes, by the `deleted_days` setting as it stands
    /// when it opens: Recently Deleted for that many days, or the Trash at 0. Its red button is "Delete".
    #[test]
    fn the_prompt_names_the_note_and_where_it_goes() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), "Delete \"Trip notes\"?");
        assert_eq!(ui.get_confirm_place(), "It stays in Recently Deleted for 30 days");
        element(&ui, "It stays in Recently Deleted for 30 days");
        let buttons: Vec<_> = trash_buttons(&ui).iter().map(|b| b.accessible_label().unwrap_or_default()).collect();
        assert_eq!(buttons, ["Delete", "Delete"], "the footer's and the prompt's");
        ctl.confirm_answered(false);
        ctl.st.set_settings(notrino_core::Settings { deleted_days: 0, ..ctl.st.settings.get() });
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_place(), "It goes to the Trash");
        element(&ui, "It goes to the Trash");
        ctl.confirm_answered(false);
        ctl.st.set_settings(notrino_core::Settings { deleted_days: 1, ..ctl.st.settings.get() });
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_place(), "It stays in Recently Deleted for 1 day");
        prompt_trash(&ui).invoke_accessible_default_action();
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), (DELETED, "Undo"));
    }

    /// The prompt's place line sits under its title, and there is none when it's empty: the buttons come up by a line.
    #[test]
    fn the_place_line_shows_under_the_title_and_not_when_empty() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        ctl.menu_pick(6);
        let title = element(&ui, "Delete \"Trip notes\"?");
        let below_title = title.absolute_position().y + title.size().height;
        let place = element(&ui, "It stays in Recently Deleted for 30 days");
        assert!(place.absolute_position().y >= below_title, "under the title");
        let gap = || {
            let (t, c) = (element(&ui, "Delete \"Trip notes\"?"), element(&ui, "Cancel"));
            c.absolute_position().y - (t.absolute_position().y + t.size().height)
        };
        let with = gap();
        ui.set_confirm_place("".into());
        let without = gap();
        assert!(with - without > place.size().height * 0.8, "a line less: {with} against {without}");
    }

    /// A long title wraps, and is cut after three lines.
    #[test]
    fn a_long_title_wraps_and_is_cut_after_three_lines() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        ctl.menu_pick(6);
        let height = |title: &str| {
            ui.set_confirm_title(title.into());
            element(&ui, title).size().height
        };
        let one = height("Delete \"Trip notes\"?");
        let two = height(&format!("Delete \"{}\"?", "a long first line ".repeat(4)));
        let step = two - one;
        assert!(step > one * 0.5, "wrapped to a second line: {two} against {one}");
        let long = height(&format!("Delete \"{}\"?", "a long first line ".repeat(30)));
        assert!((long - (two + step)).abs() < 1.0, "three lines: {long} against {one}, {two}");
    }

    /// A note with no first line (a screenshot only) is named by its file's stem.
    #[test]
    fn the_prompt_names_an_untitled_note_by_its_stem() {
        let (d, ui, ctl, _hooks) = rig();
        std::fs::write(d.path().join("0941-screenshot.md"), "\n").unwrap();
        let t = NoteRefDto { id: "01JSHOT0000000000000000000".into(), rel_path: "0941-screenshot.md".into() };
        assert!(ctl.nav.open_note(t, String::new(), None, false));
        ctl.menu_pick(6);
        assert!(prompt_open(&ctl, &ui));
        assert_eq!(ui.get_confirm_title(), "Delete \"0941-screenshot\"?");
    }

    /// Yes moves the note as before the prompt: a bare new note, the Undo line, the file untouched until the wait.
    #[test]
    fn confirming_moves_it_as_before() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        ctl.menu_pick(6);
        ctl.confirm_answered(true);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, ""), "a bare new note");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), (DELETED, "Undo"));
        assert!(file(&ctl, &n).exists() && waiting(&ctl.st).is_empty());
        ctl.trash_tick(past_the_wait());
        assert!(!file(&ctl, &n).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
    }

    /// No, Esc and a click outside each close the prompt and leave the note open, with no line; nothing goes, at the
    /// wait's end or as the panel hides.
    #[test]
    fn cancelling_leaves_it() {
        use slint::platform::Key;
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        let before = std::fs::read(file(&ctl, &n)).unwrap();
        let left = |how: &str| {
            assert!(!prompt_open(&ctl, &ui), "{how}: closed");
            assert_eq!((ctl.nav.top_view(), ctl.nav.note_path()), (3, Some(n.rel_path.clone())), "{how}: the note");
            assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""), "{how}: no line");
            assert!(ctl.compose.borrow().waiting_trash().is_none(), "{how}: nothing waits");
        };
        ctl.menu_pick(6);
        ctl.confirm_answered(false);
        left("no");
        ctl.menu_pick(6);
        chord(ui.window(), &[], Key::Escape);
        left("Esc");
        ctl.menu_pick(6);
        ui.invoke_popup_dismiss();
        left("a click outside");
        ctl.trash_tick(past_the_wait());
        ctl.hidden(|| {});
        assert!(waiting(&ctl.st).is_empty());
        assert_eq!(std::fs::read(file(&ctl, &n)).unwrap(), before);
    }

    /// Return in the prompt confirms, and types nothing: the delete waits, and the new note is bare.
    #[test]
    fn return_confirms_and_types_nothing() {
        use slint::platform::Key;
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        ctl.menu_pick(6);
        chord(ui.window(), &[], Key::Return);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!(waiting_rel(&ctl), Some(PathBuf::from(&n.rel_path)));
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, ""), "no newline in the new note");
        assert_eq!(ui.get_toast_action(), "Undo");
    }

    /// In column mode (a note with a picture), with a run holding the keyboard, Return confirms all the same and
    /// types nothing.
    #[test]
    fn return_confirms_in_column_mode_and_types_nothing() {
        use slint::platform::Key;
        let (_d, ui, ctl, _hooks) = rig();
        open_column_note(&ctl, &ui, "Trip notes\n![s](n.assets/s.png)\nday one");
        let rel = PathBuf::from(ctl.nav.note_path().unwrap());
        ctl.menu_pick(6);
        assert!(prompt_open(&ctl, &ui));
        focus_run(&ui, 2, 3);
        chord(ui.window(), &[], Key::Return);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!(waiting_rel(&ctl), Some(rel));
        assert_eq!((ctl.nav.top_view(), ui.get_text().as_str()), (0, ""), "no newline in the new note");
    }

    /// With the prompt open, keys do nothing: typing, Backspace, ⌘N and ⌘E leave the note as it was, and the prompt
    /// stays; in column mode too.
    #[test]
    fn typing_with_the_prompt_open_changes_nothing() {
        use slint::platform::Key;
        let (_d, ui, ctl, _hooks) = rig();
        let keys = |ui: &PanelWindow| {
            let w = ui.window();
            typed(w, "xyz");
            chord(w, &[], Key::Backspace);
            chord(w, &[], Key::Tab);
            chord(w, &[Key::Control], "n");
            chord(w, &[Key::Control], "e");
        };
        trip_open(&ctl);
        let body = ui.get_text();
        ctl.menu_pick(6);
        keys(&ui);
        assert_eq!(ui.get_text(), body);
        assert!(prompt_open(&ctl, &ui), "still open");
        assert_eq!((ctl.nav.top_view(), ui.get_note_mode()), (3, 0), "the note, in edit mode");
        ctl.confirm_answered(false);
        ctl.nav.on_key(NavKey::Esc, false);
        let body = open_column_note(&ctl, &ui, "Trip notes\n![s](n.assets/s.png)\nday one");
        ctl.menu_pick(6);
        focus_run(&ui, 2, 3);
        keys(&ui);
        assert_eq!(ui.get_text(), body);
        assert!(prompt_open(&ctl, &ui), "still open");
    }

    /// The panel hiding with the prompt open answers no: nothing waits or goes, and the next show has no prompt.
    #[test]
    fn hiding_with_the_prompt_open_deletes_nothing() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        ctl.menu_pick(6);
        ctl.hidden(|| {});
        assert!(ctl.compose.borrow().waiting_trash().is_none());
        assert!(file(&ctl, &n).exists() && waiting(&ctl.st).is_empty());
        ctl.fresh_show();
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
    }

    /// Quitting with the prompt open deletes nothing.
    #[test]
    fn quitting_with_the_prompt_open_deletes_nothing() {
        let (_d, _ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        ctl.menu_pick(6);
        crate::app::flush_before_exit(&ctl);
        assert!(file(&ctl, &n).exists() && waiting(&ctl.st).is_empty());
    }

    /// The prompt's buttons take a mouse click (they sit over the click-outside area), and a click on the card between
    /// them does nothing.
    #[test]
    fn the_prompts_buttons_take_a_mouse_click() {
        use slint::platform::{PointerEventButton, WindowEvent};
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        let click = |label: &str, dx: f32| {
            let el = if label == "Delete" { prompt_trash(&ui) } else { element(&ui, label) };
            let (at, size) = (el.absolute_position(), el.size());
            let position = slint::LogicalPosition::new(at.x + size.width / 2.0 + dx, at.y + size.height / 2.0);
            let button = PointerEventButton::Left;
            let w = ui.window();
            w.dispatch_event(WindowEvent::PointerMoved { position });
            w.dispatch_event(WindowEvent::PointerMoved { position });
            w.dispatch_event(WindowEvent::PointerPressed { position, button });
            w.dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        ctl.menu_pick(6);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in
        click("Cancel", -(element(&ui, "Cancel").size().width / 2.0 + 4.0)); // just left of it, on the card
        assert!(prompt_open(&ctl, &ui), "the card takes the click");
        click("Cancel", 0.0);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (3, ""));
        ctl.menu_pick(6);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200));
        click("Delete", 0.0);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_toast_action().as_str()), (0, "Undo"));
    }

    /// The footer's trash button: of the two buttons named "Delete", the first in the tree.
    fn footer_trash(ui: &PanelWindow) -> i_slint_backend_testing::ElementHandle {
        trash_buttons(ui).into_iter().next().expect("the footer's trash button")
    }

    /// The prompt's red button: the last of the two.
    fn prompt_trash(ui: &PanelWindow) -> i_slint_backend_testing::ElementHandle {
        trash_buttons(ui).into_iter().last().expect("the prompt's trash button")
    }

    fn trash_buttons(ui: &PanelWindow) -> Vec<i_slint_backend_testing::ElementHandle> {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, "Delete")
            .filter(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Button))
            .collect()
    }

    /// The ⋯ menu's item reads "Delete Note ⇧⌘⌫", and the footer's red button is "Delete"; nothing in the panel says
    /// "Move to Trash".
    #[test]
    fn the_menu_and_button_say_delete() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        assert_eq!(footer_trash(&ui).accessible_label().unwrap_or_default(), "Delete");
        ctl.menu_toggle();
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in
        element(&ui, "Delete Note ⇧⌘⌫");
        let old = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Move to Trash").count()
            + i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Move to Trash ⇧⌘⌫").count();
        assert_eq!(old, 0, "no Move to Trash");
    }

    /// The button shows only while a note is open in edit mode.
    #[test]
    fn the_button_shows_only_in_edit_mode() {
        let (_d, ui, ctl, _hooks) = rig();
        assert!(!ui.get_trash_visible(), "compose");
        let n = seed_note(&ctl, TRIP);
        open(&ctl, &n, true);
        assert!(!ui.get_trash_visible(), "an append");
        ctl.nav.on_key(NavKey::Esc, false);
        open(&ctl, &n, false);
        assert!(ui.get_trash_visible(), "an edit");
        ctl.nav.on_key(NavKey::Esc, false);
        assert!(!ui.get_trash_visible(), "back at compose");
    }

    /// The button is off while the note's text downloads, on once it lands.
    #[test]
    fn the_button_waits_for_the_download() {
        let (_d, ui, ctl, _hooks) = rig();
        let n = trip_open(&ctl);
        assert!(ui.get_trash_enabled());
        ctl.nav.set_note_fetch(Some(Fetch::Downloading));
        assert!(ui.get_trash_visible() && !ui.get_trash_enabled());
        ctl.nav.fetched(&crate::fetch::Fetched { rel: PathBuf::from(&n.rel_path), ok: true });
        assert!(ui.get_trash_visible() && ui.get_trash_enabled());
    }

    /// The button's default action opens the prompt.
    #[test]
    fn the_button_asks() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        assert!(!prompt_open(&ctl, &ui));
        footer_trash(&ui).invoke_accessible_default_action();
        assert!(prompt_open(&ctl, &ui));
        assert_eq!(ui.get_confirm_title(), "Delete \"Trip notes\"?");
    }

    /// ⇧⌘⌫ opens the prompt in the single editor, leaving the text as it was.
    #[test]
    fn cmd_shift_backspace_asks() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        let body = ui.get_text();
        chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace);
        assert!(prompt_open(&ctl, &ui));
        assert_eq!(ui.get_text(), body);
    }

    /// ... and in column mode.
    #[test]
    fn cmd_shift_backspace_asks_in_column_mode() {
        let (_d, ui, ctl, _hooks) = rig();
        let body = open_column_note(&ctl, &ui, "Trip notes\n![s](n.assets/s.png)\nday one");
        focus_run(&ui, 2, 3);
        chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace);
        assert!(prompt_open(&ctl, &ui));
        assert_eq!(ui.get_text(), body);
    }

    /// At compose and in an append it does nothing, and the editor never sees it.
    #[test]
    fn cmd_shift_backspace_does_nothing_elsewhere() {
        let (_d, ui, ctl, _hooks) = rig();
        typed(ui.window(), "hello");
        chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!(ui.get_text(), "hello");
        ctl.nav.on_key(NavKey::Esc, false);
        let n = seed_note(&ctl, TRIP);
        open(&ctl, &n, true);
        let body = ui.get_text();
        chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!(ui.get_text(), body);
    }

    /// Return confirms only once the prompt is drawn: while the window still grows for it (`popup-granted` false, room
    /// short), Return does nothing, and does not reach the editor either.
    #[test]
    fn return_waits_for_the_prompt_to_be_drawn() {
        let (_d, ui, ctl, _hooks) = rig();
        trip_open(&ctl);
        let body = ui.get_text();
        chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace);
        // As if the prompt reached past the room the window has: it waits to grow.
        ui.set_push_limit(1000.0);
        ui.set_popup_granted(false);
        assert!(ui.get_popup_over_bottom() > 0.0, "short of room");
        chord(ui.window(), &[], Key::Return);
        assert!(prompt_open(&ctl, &ui), "not answered");
        assert_eq!(ui.get_text(), body);
        ui.set_popup_granted(true);
        chord(ui.window(), &[], Key::Return);
        assert!(!prompt_open(&ctl, &ui));
    }

    // ---- the full line

    /// A title past the `NAME_CHARS` a delete's line names its note by.
    const LONG: &str = "Packing list for the long drive up the coast to the north end";

    /// Seeds a note titled `LONG`, opens it for edit and deletes it: its line names it cut.
    fn long_trashed(ctl: &Rc<Ctl>) {
        let n = seed_note(ctl, &format!("{LONG}\nday one"));
        open(ctl, &n, false);
        trash(ctl);
    }

    /// The full line's bubble is open, in the router and in the window.
    fn bubble_open(ctl: &Ctl, ui: &PanelWindow) -> bool {
        assert_eq!(ctl.nav.line_open(), ui.get_line_open(), "the window follows the router");
        ui.get_line_open()
    }

    /// The bubble's text reading `text` (the cut line, a button, reads it too).
    fn bubble_text(ui: &PanelWindow, text: &str) -> i_slint_backend_testing::ElementHandle {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, text)
            .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Text))
            .unwrap_or_else(|| panic!("no bubble text {text:?}"))
    }

    /// A left click at the middle of `el`, as a mouse sends it.
    fn click_middle(ui: &PanelWindow, el: &i_slint_backend_testing::ElementHandle) {
        use slint::platform::{PointerEventButton, WindowEvent};
        let (at, size) = (el.absolute_position(), el.size());
        let position = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        let w = ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    /// A click on a delete's line whose name is cut opens the bubble with the whole line, the note named in full; a
    /// second click closes it, and the line stays with its Undo.
    #[test]
    fn a_cut_line_opens_in_full() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        assert!(ui.get_toast().contains('…') && !ui.get_toast().contains(LONG), "cut: {}", ui.get_toast());
        assert!(!bubble_open(&ctl, &ui));
        ui.invoke_toast_clicked();
        assert!(bubble_open(&ctl, &ui));
        assert_eq!(ui.get_toast_full(), format!("Deleted \"{LONG}\""));
        ui.invoke_toast_clicked();
        assert!(!bubble_open(&ctl, &ui), "a second click closes it");
        assert_eq!(ui.get_toast_action(), "Undo", "the line stays, its Undo with it");
    }

    /// With the mouse: a click on the cut line opens the bubble above it, the whole line in it; the next click on the
    /// line lands on the click-outside area and closes it.
    #[test]
    fn a_mouse_click_on_the_cut_line_opens_it_above() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        let line = element(&ui, &ui.get_toast());
        click_middle(&ui, &line);
        assert!(bubble_open(&ctl, &ui));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in
        let whole = bubble_text(&ui, &format!("Deleted \"{LONG}\""));
        assert!(whole.computed_opacity() > 0.99, "shown");
        let (at, size) = (whole.absolute_position(), whole.size());
        assert!(size.height > 0.0 && at.y + size.height <= line.absolute_position().y, "above the line");
        assert!(size.width <= 360.0 && at.x >= 4.0 && at.x + size.width <= 636.0, "wrapped, inside the window: {at:?} {size:?}");
        click_middle(&ui, &line);
        assert!(!bubble_open(&ctl, &ui));
    }

    /// The wait runs on while the bubble is open, and the bubble closes as the line ends.
    #[test]
    fn the_bubble_closes_when_the_line_ends() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        ctl.trash_tick(Instant::now() + Duration::from_millis(UNDO_DELETE_MS / 2));
        assert!(bubble_open(&ctl, &ui), "open while the line lasts");
        ctl.trash_tick(past_the_wait());
        assert!(!bubble_open(&ctl, &ui));
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_full().as_str()), ("", ""));
        assert_eq!(waiting(&ctl.st).len(), 1, "the delete committed at its time");
    }

    /// The bubble closes as the line changes: a blocked line raised over the delete's.
    #[test]
    fn the_bubble_closes_when_the_line_changes() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        ctl.notify(Notice::Blocked(SETTLE_FIRST.into()));
        assert!(!bubble_open(&ctl, &ui));
        assert_eq!(ui.get_toast_full(), SETTLE_FIRST);
    }

    /// Esc closes the bubble, not the panel; the next Esc hides as ever.
    #[test]
    fn esc_closes_the_bubble_not_the_panel() {
        let (_d, ui, ctl, _hooks) = rig();
        let esc = Rc::new(std::cell::Cell::new(0));
        let e = esc.clone();
        ui.on_escape(move || e.set(e.get() + 1));
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        chord(ui.window(), &[], Key::Escape);
        assert!(!bubble_open(&ctl, &ui));
        assert_eq!((esc.get(), ctl.nav.top_view()), (0, 0), "the panel stays, on the new note");
        assert_eq!(ui.get_toast_action(), "Undo", "the line stays");
        chord(ui.window(), &[], Key::Escape);
        assert_eq!(esc.get(), 1, "the next Esc hides");
    }

    /// A click elsewhere (the click-outside area) closes it; the line stays.
    #[test]
    fn a_click_elsewhere_closes_it() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        ui.invoke_popup_dismiss();
        assert!(!bubble_open(&ctl, &ui));
        assert_eq!(ui.get_toast_action(), "Undo");
    }

    /// One mouse click on Undo with the bubble open closes the bubble and undoes: the note is open again in edit mode,
    /// and nothing is deleted.
    #[test]
    fn one_click_on_undo_under_the_bubble_undoes() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        click_middle(&ui, &element(&ui, &ui.get_toast()));
        assert!(bubble_open(&ctl, &ui));
        click_middle(&ui, &element(&ui, "Undo"));
        assert!(!bubble_open(&ctl, &ui));
        assert_eq!((ctl.nav.top_view(), ui.get_note_mode()), (3, 0), "the note, in edit mode");
        assert_eq!(ui.get_toast_action(), "");
        ctl.trash_tick(past_the_wait());
        assert!(waiting(&ctl.st).is_empty());
    }

    /// With the bubble open, typing a `#word` opens the tag popup in its place.
    #[test]
    fn a_tag_typed_under_the_bubble_opens_its_popup() {
        let (_d, ui, ctl, _hooks) = rig();
        seed_note(&ctl, "a #work");
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        typed(ui.window(), "#wo");
        assert!(ui.get_tag_popup_open(), "the tag popup opens");
        assert!(!bubble_open(&ctl, &ui), "in the bubble's place");
        assert_eq!(ui.get_toast_action(), "Undo", "the line stays");
    }

    /// With the bubble open, column mode's keys still reach the column: ← at a run's start selects the picture before
    /// it.
    #[test]
    fn column_keys_go_on_under_the_bubble() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        open_column_note(&ctl, &ui, "Trip notes\n![s](n.assets/s.png)\nday one");
        ui.invoke_toast_clicked();
        assert!(bubble_open(&ctl, &ui));
        focus_run(&ui, 2, 0);
        chord(ui.window(), &[], Key::LeftArrow);
        assert_eq!(ctl.note.column().selected(), Some(1), "the picture before the run");
    }

    /// A screen reader finds the cut line as a button named by the whole line; its action opens the bubble.
    #[test]
    fn the_cut_line_is_a_button_for_a_screen_reader() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        let whole = format!("Deleted \"{LONG}\"");
        let line = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, &whole)
            .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Button))
            .expect("the cut line, a button");
        line.invoke_accessible_default_action();
        assert!(bubble_open(&ctl, &ui));
    }

    /// The bubble is cut after eight lines.
    #[test]
    fn the_bubble_is_cut_after_eight_lines() {
        let (_d, ui, ctl, _hooks) = rig();
        long_trashed(&ctl);
        ui.invoke_toast_clicked();
        let height = |text: &str| {
            ui.set_toast_full(text.into());
            bubble_text(&ui, text).size().height
        };
        let one = height("Deleted \"Trip notes\"");
        let two = height(&format!("Deleted \"{}\"", "a long first line ".repeat(4)));
        let step = two - one;
        assert!(step > 5.0, "wrapped to a second line: {two} against {one}");
        let long = height(&format!("Deleted \"{}\"", "a long first line ".repeat(60)));
        assert_eq!(((long - one) / step).round(), 7.0, "eight lines: {long} against {one}, {two}");
    }

    // ---- Phase 2's stall tests (spec §1): each is ignored until the task that fixes its stall; their numbers are in
    // `docs/notes/responsiveness.md`.

    /// The prompt's backlink count, with a write held on the index.
    #[test]
    fn stall_index_backlink_count() {
        let (_d, _ui, ctl, _hooks) = rig();
        let n = seed_note(&ctl, TRIP);
        let stem = PathBuf::from(&n.rel_path).file_stem().unwrap().to_string_lossy().into_owned();
        seed_note(&ctl, &format!("see [[{stem}]]"));
        seed_note(&ctl, "a third note");
        let (st, rel) = (&*ctl.st, notrino_core::links::from_slash_path(&n.rel_path));
        let back = crate::stall::off_thread("index_backlink_count", || st.hold_index_write(), || links_to(st, &rel));
        assert_eq!(back, 1);
    }

    /// §4: a delete's commit is sent and nothing waits for it: with the I/O worker held, the tick returns at once, with
    /// no stalled line. Past `timeouts.save` from its send the poll raises the line (real time); it goes as the delete
    /// lands, through the panel's hop.
    #[test]
    fn a_delete_commit_never_waits_and_its_stalled_line_follows_the_limit() {
        // A tick that waited would wait out the limit: twice the bound, however busy the machine.
        let bound = crate::stall::time_limit(500);
        let (_d, ui, ctl, _hooks) = rig_with(|st| {
            st.io = crate::io_worker::IoWorker::new();
            st.timeouts.save = bound * 2;
        });
        let n = trip_open(&ctl);
        trash(&ctl);
        let hold = ctl.st.io.hold();
        let start = Instant::now();
        ctl.trash_tick(past_the_wait());
        assert!(start.elapsed() < bound, "waited {} ms", start.elapsed().as_millis());
        assert_eq!(ctl.st.io.queued(), 1, "sent");
        let toast = || (ui.get_toast().to_string(), ui.get_toast_error());
        assert_eq!(toast(), (String::new(), false), "no line");
        service::poll_stalled();
        assert_eq!(toast(), (String::new(), false), "not past its limit yet");
        std::thread::sleep(ctl.st.timeouts.save + Duration::from_millis(50));
        service::poll_stalled();
        assert_eq!(toast(), ("Notes folder isn't responding · note not deleted".to_string(), true));
        assert!(file(&ctl, &n).exists());
        drop(hold);
        land(&ctl);
        assert!(!file(&ctl, &n).exists());
        assert_eq!(waiting(&ctl.st).len(), 1);
        assert_eq!(toast(), (String::new(), false), "it landed");
    }

    /// Undo over search: the note opens again, over the search it was asked from, as its read lands.
    #[test]
    fn undo_over_search_reopens_the_note() {
        use crate::panel::nav::NavKey;
        let (_d, _ui, ctl, _hooks) = rig();
        seed_note(&ctl, "another note");
        let n = trip_open(&ctl);
        trash(&ctl);
        assert!(ctl.nav.on_key(NavKey::CmdF, false));
        assert_eq!(ctl.nav.top_view(), 2, "search shows");
        assert!(ctl.undo_trash());
        assert_eq!(ctl.nav.top_view(), 3, "the note is open again");
        assert_eq!(ctl.nav.note_path().as_deref(), Some(n.rel_path.as_str()));
    }

    /// A delete's commit, with the notes folder held.
    #[test]
    fn stall_folder_panel_delete_commit() {
        let (_d, _ui, ctl, _hooks) = rig_with(|st| st.io = crate::io_worker::IoWorker::new());
        seed_note(&ctl, "a second note");
        seed_note(&ctl, "a third note");
        trip_open(&ctl);
        trash(&ctl);
        let t = ctl.take_trash().expect("the delete waits");
        let st = &*ctl.st;
        crate::stall::on_window("folder_panel_delete_commit", || st.hold_notes_folder(), || ctl.commit_trash(t));
    }
}

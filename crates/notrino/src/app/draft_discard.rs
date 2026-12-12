//! Discarding a reopened draft from the panel, on `Ctl`. While the compose box holds a draft reopened from the list
//! (`Compose::discardable`), with Compose or Recent on top, the footer's red trash button reads "Discard draft", the ⋯
//! menu's last item "Discard Draft", and ⇧⌘⌫ does it; each asks first (`ask_discard`, through `ask_trash`): a prompt
//! names the draft by its first line (`trash_wait::discard_question`), and Return or its red Discard confirms, as for a
//! note's Delete. Confirmed (`discard_draft`), the box goes back to the drafts folder as an entry the lists leave out
//! (`Compose::park_for_discard`), the box empties, and the footer line says `Discarded "<name>"` with Undo for
//! `UNDO_DELETE_MS`, the panel's one waiting delete or discard (`PanelTrash`, `Pending::Draft`). Undo
//! (`undo_discard`) restores that entry into an empty box, or lists it again under typing; Restore draft (⌘Z, ↺, the
//! menu) on an empty box in the wait is that Undo, and ↺ and the menu's item show for it (`Compose::can_restore`). The
//! wait over, a hide, a quit, or another delete or discard commits it (`commit_discard`): the entry is deleted with its
//! pictures, here on the main thread (drafts are this computer's; nothing waits on the notes folder). While it waits,
//! the drafts limit never counts its entry (`Drafts::park`): a draft kept meanwhile (a note left, a save that hides, a
//! hide) prunes no other draft. A hide commits it first all the same.

use std::rc::Rc;
use std::time::{Duration, Instant};

use super::Ctl;
use crate::error::Notice;
use crate::panel::compose::{PanelTrash, Pending};
use crate::service;
use crate::trash_wait::{self, UNDO_DELETE_MS};

impl Ctl {
    /// Discard applies now: Compose or Recent is on top (no note), and the box holds a draft reopened from the list.
    pub(super) fn discard_shown(&self) -> bool {
        matches!(self.nav.top_view(), 0 | 1) && self.compose.borrow().discardable()
    }

    /// Discard, from the trash button, ⇧⌘⌫ or the ⋯ menu (through `ask_trash`): asks first. Nothing unless it applies
    /// (`discard_shown`). The prompt (any other popup closes) names the draft by its first line in full, "the draft"
    /// when it has no text, with no place or link line, and its red button says Discard; `confirm_answered` takes the
    /// answer.
    pub(super) fn ask_discard(&self) {
        if !self.discard_shown() {
            return;
        }
        self.sync_text();
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_confirm_title(trash_wait::discard_question(&self.compose.borrow().text).into());
        ui.set_confirm_place("".into());
        ui.set_confirm_links("".into());
        ui.set_confirm_action("Discard".into());
        self.nav.open_confirm();
    }

    /// The prompt's yes: the box is parked first (`Compose::park_for_discard`) and empties; once it is, a delete or
    /// discard still waiting commits (an earlier discard's commit unparks only its own entry, so this one stays
    /// parked), and this discard waits for its Undo until `UNDO_DELETE_MS` from now, its line naming the draft (cut, and
    /// whole for the line's bubble). A park the drafts folder refuses changes nothing: the box keeps the draft, the red
    /// line says so, and a delete or discard waiting still waits, with its Undo.
    pub(super) fn discard_draft(self: &Rc<Self>) {
        if !self.discard_shown() {
            return;
        }
        self.sync_text();
        let text = self.compose.borrow().text.clone();
        let parked = self.compose.borrow_mut().park_for_discard(&self.st);
        match parked {
            Ok(Some(id)) => {
                if let Some(t) = self.take_trash() {
                    self.commit_trash(t);
                }
                let (line, full) = (trash_wait::discarded_line(&text, false), trash_wait::discarded_line(&text, true));
                let until = Instant::now() + Duration::from_millis(UNDO_DELETE_MS);
                let t = PanelTrash { what: Pending::Draft { id }, line, full, until };
                let replaced = self.compose.borrow_mut().start_trash(t);
                if let Some(t) = replaced {
                    self.commit_trash(t); // none: it was taken above
                }
                self.groups.borrow_mut().forget(); // the box emptied from code: ⌘Z must not cross it
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("{e}");
                self.notify(Notice::DraftBlocked(e.message()));
            }
        }
        self.render_all();
        self.kick();
    }

    /// The discard of the draft `id` undone (its line taken already): its entry is listed again, then restored into the
    /// box as a restore does (its pictures and screenshot with it) when the box holds nothing and no note is on top.
    /// Otherwise it stays a row in the list (Recent shows it now), and what was typed stays. True when it went back
    /// into the box.
    pub(super) fn undo_discard(self: &Rc<Self>, id: ulid::Ulid) -> bool {
        service::unpark_draft_logic(&self.st, id);
        let empty = self.nav.top_view() != 3 && {
            self.sync_text();
            !self.compose.borrow().can_save()
        };
        if empty && self.restore_draft(Some(&id.to_string())) {
            return true;
        }
        self.compose.borrow_mut().refresh_drafts(&self.st);
        self.nav.notes_changed();
        false
    }

    /// The discard waiting for its Undo, taken with its line: the id of the entry it parked. `None`, and nothing taken,
    /// when none waits or a note's delete does.
    pub(super) fn take_discard(&self) -> Option<ulid::Ulid> {
        let id = match self.compose.borrow().waiting_trash()?.what {
            Pending::Draft { id } => id,
            Pending::Note { .. } => return None,
        };
        self.take_trash();
        Some(id)
    }

    /// Commits the discard of the draft `id`: its entry is deleted, pictures and screenshot with it, here on the main
    /// thread, as the drafts limit deletes one (drafts never go to the Trash). ↺ follows the list as it is now.
    pub(super) fn commit_discard(&self, id: ulid::Ulid) {
        service::unpark_draft_logic(&self.st, id);
        service::discard_draft_logic(&self.st, id);
        self.compose.borrow_mut().refresh_drafts(&self.st);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use notrino_core::drafts::DraftMode;
    use notrino_core::store::PictureSource;
    use slint::platform::Key;
    use slint::ComponentHandle;

    use crate::app::key_tests::{chord, land, open, seed_note, typed, wired};
    use crate::app::Ctl;
    use crate::panel::compose::Pending;
    use crate::panel::nav::NavKey;
    use crate::service;
    use crate::trash_wait::UNDO_DELETE_MS;
    use crate::PanelWindow;

    /// The prompt for the tests' draft, `my draft`.
    const PROMPT: &str = "Discard \"my draft\"?";
    /// The Undo line of its discard.
    const DISCARDED: &str = "Discarded \"my draft\"";

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    /// A moment past the Undo's wait, for a discard started now.
    fn past_the_wait() -> Instant {
        Instant::now() + Duration::from_millis(UNDO_DELETE_MS + 1)
    }

    /// The panel on a temp notes folder, shown.
    fn rig() -> (tempfile::TempDir, PanelWindow, Rc<Ctl>) {
        let (d, ui, ctl) = wired();
        ctl.fresh_show();
        (d, ui, ctl)
    }

    /// A pasted picture, as a draft keeps it.
    fn pasted() -> PictureSource {
        PictureSource::Pasted { bytes: Arc::new(b"pasted png".to_vec()), ext: "png".into() }
    }

    /// A real (tiny) PNG, for a draft's screenshot.
    fn screenshot_png() -> Vec<u8> {
        let f = notrino_core::image::Frame { width: 2, height: 2, rgba: vec![200u8; 16].into() };
        notrino_core::image::encode_png(&f).unwrap().to_vec()
    }

    /// Keeps a dismissed draft of `text` (with `shot` as its screenshot and `pictures`), dismissed `ago` seconds before
    /// now; its id.
    fn seed_draft(ctl: &Ctl, text: &str, shot: Option<&[u8]>, pictures: &[PictureSource], ago: i64) -> String {
        let at = now() - chrono::Duration::seconds(ago);
        let d = ctl.st.drafts.push(text, None, DraftMode::New, None, shot, pictures, at).unwrap();
        d.expect("a draft").id.to_string()
    }

    /// Keeps the draft `text` and reopens it from the list, as a click on its row does; its id.
    fn reopened(ctl: &Rc<Ctl>, text: &str) -> String {
        let id = seed_draft(ctl, text, None, &[], 0);
        assert!(ctl.restore_draft(Some(&id)));
        id
    }

    /// The panel's element named `label` for accessibility.
    fn element(ui: &PanelWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).next().unwrap_or_else(|| panic!("no element {label:?}"))
    }

    /// How many elements are named `label` for accessibility.
    fn count(ui: &PanelWindow, label: &str) -> usize {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label).count()
    }

    /// The ⋯ menu, opened (and drawn), for its items.
    fn menu(ctl: &Ctl) {
        ctl.nav.close_popup();
        ctl.menu_toggle();
        assert!(ctl.nav.menu_open());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(200)); // the fade-in
    }

    /// The confirm prompt is open, in the router and in the window.
    fn prompt_open(ctl: &Ctl, ui: &PanelWindow) -> bool {
        assert_eq!(ctl.nav.confirm_open(), ui.get_confirm_open(), "the window follows the router");
        ui.get_confirm_open()
    }

    /// Discards the draft in the box: the footer's button asks, and the prompt is answered yes.
    fn discard(ctl: &Rc<Ctl>, ui: &PanelWindow) {
        ui.invoke_trash_clicked();
        assert!(prompt_open(ctl, ui), "the prompt asks");
        ctl.confirm_answered(true);
    }

    /// The entry the discard parked, if any.
    fn parked(ctl: &Ctl) -> Option<ulid::Ulid> {
        ctl.st.drafts.parked()
    }

    /// The drafts the lists show (Recent's rows, Restore draft), newest first, by their text.
    fn listed(ctl: &Ctl) -> Vec<String> {
        service::list_drafts_logic(&ctl.st).unwrap().into_iter().map(|d| d.text.trim().to_string()).collect()
    }

    /// The dismissed drafts on disk, a parked one among them.
    fn on_disk(ctl: &Ctl) -> usize {
        ctl.st.drafts.list().unwrap().len()
    }

    /// Nothing waits for its Undo.
    fn none_waits(ctl: &Ctl) -> bool {
        ctl.compose.borrow().waiting_trash().is_none()
    }

    /// The picture chips.
    fn chips(ui: &PanelWindow) -> usize {
        slint::Model::row_count(&ui.get_pictures())
    }

    /// A draft reopened from the list shows the red trash button as Discard; the box emptied by hand ends it, and fresh
    /// typing never shows it.
    #[test]
    fn a_reopened_draft_shows_discard_and_fresh_typing_does_not() {
        let (_d, ui, ctl) = rig();
        assert!(!ui.get_trash_visible() && !ui.get_trash_draft(), "a blank box");
        reopened(&ctl, "my draft");
        assert!(ui.get_trash_visible() && ui.get_trash_enabled() && ui.get_trash_draft());
        let button = element(&ui, "Discard draft");
        assert_eq!(button.accessible_role(), Some(i_slint_core::items::AccessibleRole::Button));
        assert_eq!(count(&ui, "Delete"), 0, "not Delete");
        typed(ui.window(), " more");
        assert!(ui.get_trash_draft(), "more typing");
        chord(ui.window(), &[Key::Control], "a");
        chord(ui.window(), &[], Key::Backspace);
        assert_eq!(ui.get_text(), "");
        assert!(!ui.get_trash_visible() && !ui.get_trash_draft(), "emptied by hand");
        typed(ui.window(), "fresh");
        assert!(!ui.get_trash_visible() && !ui.get_trash_draft(), "fresh typing");
        ui.invoke_trash_clicked();
        assert!(!prompt_open(&ctl, &ui), "nothing to discard");
    }

    /// The button, ⇧⌘⌫ and the menu item each ask first, naming the draft; Esc and a hide answer no: nothing is parked,
    /// and Esc leaves the draft in the box.
    #[test]
    fn the_button_the_hotkey_and_the_menu_ask_first() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        let asks: [(&str, &dyn Fn()); 4] = [
            ("the button", &|| ui.invoke_trash_clicked()),
            ("the button, by its label", &|| element(&ui, "Discard draft").invoke_accessible_default_action()),
            ("⇧⌘⌫", &|| chord(ui.window(), &[Key::Control, Key::Shift], Key::Backspace)),
            ("the menu", &|| ctl.menu_pick(6)),
        ];
        for (how, ask) in asks {
            ask();
            assert!(prompt_open(&ctl, &ui), "{how}: the prompt");
            assert_eq!(ui.get_confirm_title(), PROMPT, "{how}");
            assert_eq!(ui.get_confirm_action(), "Discard", "{how}");
            assert_eq!((ui.get_confirm_place().as_str(), ui.get_confirm_links().as_str()), ("", ""), "{how}");
            assert_eq!(ui.get_text().trim(), "my draft", "{how}: asking changes nothing");
            chord(ui.window(), &[], Key::Escape);
            assert!(!prompt_open(&ctl, &ui), "{how}: Esc closes it");
            assert_eq!(parked(&ctl), None, "{how}");
            assert!(none_waits(&ctl), "{how}");
            assert_eq!(ui.get_text().trim(), "my draft", "{how}: still in the box");
            assert_eq!(ui.get_toast_action(), "", "{how}");
        }
        ui.invoke_trash_clicked();
        assert!(prompt_open(&ctl, &ui));
        ctl.hidden(|| {});
        assert!(!prompt_open(&ctl, &ui), "a hide closes it");
        assert_eq!(parked(&ctl), None);
        assert!(none_waits(&ctl));
        assert_eq!(listed(&ctl), ["my draft"], "kept as a draft, as any hide keeps the box");
    }

    /// Return discards: the box empties, the line says so with Undo, and the draft is out of the list but on disk until
    /// the wait is over; then it is gone, and so is the line.
    #[test]
    fn return_discards_with_undo_and_the_wait_deletes_it() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        ui.invoke_trash_clicked();
        chord(ui.window(), &[], Key::Return);
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!(ui.get_text(), "", "emptied, and no newline typed");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), (DISCARDED, false));
        assert_eq!(ui.get_toast_action(), "Undo");
        assert!(listed(&ctl).is_empty(), "out of the list");
        assert!(ui.get_has_drafts(), "Restore draft is its Undo");
        assert_eq!(on_disk(&ctl), 1, "on disk while it waits");
        assert!(!ui.get_trash_visible() && !ui.get_trash_draft(), "an empty box");
        ctl.trash_tick(Instant::now() + Duration::from_millis(UNDO_DELETE_MS / 2));
        assert_eq!((on_disk(&ctl), ui.get_toast_action().as_str()), (1, "Undo"), "still waiting");
        ctl.trash_tick(past_the_wait());
        assert_eq!(on_disk(&ctl), 0, "gone");
        assert_eq!(parked(&ctl), None);
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
        assert!(!ui.get_has_drafts(), "nothing to restore");
    }

    /// Cancel on the prompt changes nothing: the draft stays in the box, Discard still shows, nothing is parked.
    #[test]
    fn cancel_on_the_prompt_changes_nothing() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        ui.invoke_trash_clicked();
        assert!(prompt_open(&ctl, &ui));
        element(&ui, "Cancel").invoke_accessible_default_action();
        assert!(!prompt_open(&ctl, &ui), "Cancel closes it");
        assert_eq!(ui.get_text().trim(), "my draft");
        assert_eq!((parked(&ctl), on_disk(&ctl)), (None, 0));
        assert!(none_waits(&ctl));
        assert!(ui.get_trash_visible() && ui.get_trash_draft(), "still Discard");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
    }

    /// While a discard waits, ↺ and the menu's Restore draft show even with no other draft listed, as ⌘Z on the blank
    /// box does: each is its Undo. Committed, there is nothing to restore.
    #[test]
    fn restore_shows_while_a_discard_waits() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        assert!(!ui.get_has_drafts(), "no other draft");
        discard(&ctl, &ui);
        assert!(ui.get_has_drafts(), "↺ and Restore draft");
        element(&ui, "Restore draft").invoke_accessible_default_action();
        assert_eq!(ui.get_text().trim(), "my draft", "↺ takes the Undo");
        assert!(none_waits(&ctl));
        assert!(!ui.get_has_drafts());
        discard(&ctl, &ui);
        ctl.trash_tick(past_the_wait());
        assert!(!ui.get_has_drafts(), "committed: nothing to restore");
        assert_eq!(count(&ui, "Restore draft"), 0, "no ↺");
    }

    /// Restore draft with text in the box while a discard waits does as it always did (the editor isn't empty): the
    /// discard keeps waiting, out of the list.
    #[test]
    fn restore_with_text_in_the_box_leaves_the_discard_waiting() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        discard(&ctl, &ui);
        typed(ui.window(), "new");
        assert!(!ctl.restore_draft(None));
        assert_eq!(ui.get_text(), "new", "the typing stays");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), ("Editor isn't empty · clear it to restore", true));
        assert!(!none_waits(&ctl), "the discard keeps waiting");
        assert!(parked(&ctl).is_some());
        assert!(listed(&ctl).is_empty(), "out of the list");
        ctl.trash_tick(past_the_wait());
        assert_eq!(on_disk(&ctl), 0, "the wait over, gone");
    }

    /// Undo puts the draft back in the box with its screenshot and picture, Discard showing again; nothing is parked or
    /// deleted.
    #[test]
    fn undo_puts_it_back_with_its_pictures() {
        let (_d, ui, ctl) = rig();
        let png = screenshot_png();
        let id = seed_draft(&ctl, "my draft", Some(&png), &[pasted()], 0);
        assert!(ctl.restore_draft(Some(&id)));
        assert!(ui.get_shot_on() && chips(&ui) == 1, "the draft's screenshot and picture");
        discard(&ctl, &ui);
        assert!(!ui.get_shot_on() && chips(&ui) == 0, "they leave the box with it");
        assert!(ctl.undo_trash());
        assert_eq!(ui.get_text().trim(), "my draft");
        assert!(ctl.compose.borrow().shot.is_some() && ui.get_shot_on(), "the screenshot chip");
        assert_eq!(ctl.compose.borrow().pictures, [pasted()]);
        assert_eq!(chips(&ui), 1, "the picture chip");
        assert!(ui.get_trash_visible() && ui.get_trash_draft(), "Discard shows again");
        assert_eq!(parked(&ctl), None);
        assert_eq!(on_disk(&ctl), 0, "in the box, not the list");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""));
        ctl.trash_tick(past_the_wait());
        assert_eq!(ui.get_text().trim(), "my draft", "nothing commits");
    }

    /// Undo with something typed in the box since: the typing stays, and the draft is a row in the list again.
    #[test]
    fn undo_after_typing_returns_it_as_a_row() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        discard(&ctl, &ui);
        typed(ui.window(), "new");
        assert!(ctl.undo_trash());
        assert_eq!(ui.get_text(), "new");
        assert_eq!(listed(&ctl), ["my draft"]);
        assert!(ui.get_has_drafts(), "Restore draft has it");
        assert_eq!(parked(&ctl), None);
        assert!(!ui.get_trash_draft(), "the typing is fresh");
        assert_eq!(ui.get_toast_action(), "");
        ctl.trash_tick(past_the_wait());
        assert_eq!(listed(&ctl), ["my draft"], "nothing commits");
    }

    /// Restore draft (⌥⌘Z, ↺, the menu) while a discard waits is its Undo: the discarded draft comes back, not the
    /// newest in the list, and its line goes.
    #[test]
    fn restore_in_the_wait_is_undo() {
        let (_d, ui, ctl) = rig();
        seed_draft(&ctl, "older", None, &[], 60);
        reopened(&ctl, "my draft");
        discard(&ctl, &ui);
        assert_eq!(listed(&ctl), ["older"]);
        assert!(ctl.restore_draft(None));
        assert_eq!(ui.get_text().trim(), "my draft");
        assert_eq!(listed(&ctl), ["older"], "still listed");
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""), "no line");
        assert!(none_waits(&ctl));
        assert_eq!(parked(&ctl), None);
        assert!(ui.get_trash_draft());
    }

    /// The panel hiding commits the discard at once, as quitting does.
    #[test]
    fn hiding_commits_and_quitting_commits() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        discard(&ctl, &ui);
        ctl.hidden(|| {});
        assert_eq!(on_disk(&ctl), 0, "at once");
        assert_eq!(parked(&ctl), None);
        assert!(listed(&ctl).is_empty());
        ctl.fresh_show();
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("", ""), "no Undo at the next show");
        reopened(&ctl, "another draft");
        discard(&ctl, &ui);
        ctl.trash_now();
        assert_eq!(on_disk(&ctl), 0);
        assert_eq!(parked(&ctl), None);
        assert_eq!(ctl.compose.borrow().line_action(), "");
    }

    /// A second discard commits the first at once; the second waits, out of the list.
    #[test]
    fn a_second_discard_commits_the_first() {
        let (_d, ui, ctl) = rig();
        let first = seed_draft(&ctl, "first draft", None, &[], 60);
        let second = seed_draft(&ctl, "second draft", None, &[], 0);
        assert!(ctl.restore_draft(Some(&first)));
        discard(&ctl, &ui);
        assert!(ctl.restore_draft(Some(&second)));
        discard(&ctl, &ui);
        let disk = ctl.st.drafts.list().unwrap();
        let texts: Vec<&str> = disk.iter().map(|d| d.text.trim()).collect();
        assert_eq!(texts, ["second draft"], "the first is gone, the second waits");
        assert_eq!(parked(&ctl), Some(disk[0].id), "the second's entry is the one parked");
        assert!(listed(&ctl).is_empty(), "the second is out of the list while it waits");
        assert!(!ctl.compose.borrow().has_drafts, "none listed: ↺ shows for the Undo alone");
        assert_eq!(ui.get_toast(), "Discarded \"second draft\"");
        assert!(ctl.undo_trash());
        assert_eq!(ui.get_text().trim(), "second draft", "Undo brings back the second");
        assert_eq!(on_disk(&ctl), 0);
    }

    /// The park never prunes, and its commit takes only the discarded draft: at the drafts limit, the other drafts
    /// stay, after the wait and after a hide that keeps new typing too, in the box or in a note edited on top (the
    /// commit lands before the hide keeps either).
    #[test]
    fn discard_leaves_other_drafts_alone() {
        let keep = |ctl: &Ctl, n: usize| {
            ctl.st.set_settings(notrino_core::Settings { drafts_keep: n, ..ctl.st.settings.get() });
        };
        let (_d, ui, ctl) = rig();
        seed_draft(&ctl, "one", None, &[], 120);
        seed_draft(&ctl, "two", None, &[], 60);
        reopened(&ctl, "my draft");
        keep(&ctl, 2);
        discard(&ctl, &ui);
        assert_eq!(listed(&ctl), ["two", "one"], "the park pruned none");
        ctl.trash_tick(past_the_wait());
        assert_eq!(listed(&ctl), ["two", "one"], "the commit took only the discarded draft");
        // The hide: typed text and the two others fill the limit; the parked entry, gone first, never counts.
        let (_d, ui, ctl) = rig();
        seed_draft(&ctl, "one", None, &[], 120);
        seed_draft(&ctl, "two", None, &[], 60);
        reopened(&ctl, "my draft");
        keep(&ctl, 3);
        discard(&ctl, &ui);
        typed(ui.window(), "something new");
        ctl.hidden(|| {});
        assert_eq!(listed(&ctl), ["something new", "two", "one"]);
        assert_eq!(on_disk(&ctl), 3);
        // The hide with a note edited on top: the note's typing, kept as its draft as the note is left, and the two
        // others fill the limit; the parked entry is gone before the note is left, so it never counts.
        let (_d, ui, ctl) = rig();
        let n = seed_note(&ctl, "Trip notes\nday one");
        seed_draft(&ctl, "one", None, &[], 120);
        seed_draft(&ctl, "two", None, &[], 60);
        reopened(&ctl, "my draft");
        keep(&ctl, 3);
        discard(&ctl, &ui);
        open(&ctl, &n, false);
        typed(ui.window(), " more");
        ctl.hidden(|| {});
        let after = listed(&ctl);
        assert_eq!(after.len(), 3, "{after:?}");
        assert!(after[0].starts_with("Trip notes") && after[0].ends_with("more"), "the note's typing: {after:?}");
        assert_eq!(after[1..], ["two", "one"], "both others stay");
        assert_eq!(on_disk(&ctl), 3);
    }

    /// A draft kept while a discard waits never counts the parked entry toward the drafts limit: leaving an edited note
    /// with Esc (its typing kept as its draft), or a note save that hides (the box's text kept as a draft), prunes no
    /// other draft, before the commit or after it.
    #[test]
    fn a_draft_kept_in_the_wait_prunes_no_other_draft() {
        let keep = |ctl: &Ctl, n: usize| {
            ctl.st.set_settings(notrino_core::Settings { drafts_keep: n, ..ctl.st.settings.get() });
        };
        // Esc out of an edited note.
        let (_d, ui, ctl) = rig();
        let n = seed_note(&ctl, "Trip notes\nday one");
        seed_draft(&ctl, "one", None, &[], 120);
        seed_draft(&ctl, "two", None, &[], 60);
        reopened(&ctl, "my draft");
        keep(&ctl, 3);
        discard(&ctl, &ui);
        open(&ctl, &n, false);
        typed(ui.window(), " more");
        assert!(ctl.nav.on_key(NavKey::Esc, false));
        assert_eq!(ctl.nav.top_view(), 0, "back at the box");
        let during = listed(&ctl);
        assert_eq!(during.len(), 3, "{during:?}");
        assert!(during[0].starts_with("Trip notes") && during[0].ends_with("more"), "the note's typing: {during:?}");
        assert_eq!(during[1..], ["two", "one"], "both others stay");
        assert_eq!(on_disk(&ctl), 4, "the parked entry too, while it waits");
        ctl.trash_tick(past_the_wait());
        assert_eq!(listed(&ctl), during, "the commit took only the discarded draft");
        assert_eq!(on_disk(&ctl), 3);
        // A note save that hides: the box's fresh typing, parked under the note, is kept as a draft. The save keeps its
        // own text as a draft until it lands, so the limit is 4 here: the two others, that one and the box's.
        let (_d, ui, ctl) = rig();
        let n = seed_note(&ctl, "Trip notes\nday one");
        seed_draft(&ctl, "one", None, &[], 120);
        seed_draft(&ctl, "two", None, &[], 60);
        reopened(&ctl, "my draft");
        keep(&ctl, 4);
        discard(&ctl, &ui);
        typed(ui.window(), "fresh");
        open(&ctl, &n, true);
        typed(ui.window(), "more");
        ui.invoke_save();
        land(&ctl);
        assert_eq!(listed(&ctl), ["fresh", "two", "one"], "both others stay");
        assert_eq!(on_disk(&ctl), 4, "the parked entry too, while it waits");
        ctl.hidden(|| {}); // what the save's hide does next
        assert_eq!(listed(&ctl), ["fresh", "two", "one"]);
        assert_eq!(on_disk(&ctl), 3, "the discarded draft gone");
    }

    /// The drafts folder refusing a second discard's park: the discard waiting before it still waits, out of the list,
    /// and its Undo still brings it back.
    #[test]
    fn a_refused_park_leaves_the_earlier_discard_waiting() {
        let (_d, ui, ctl) = rig();
        let first = seed_draft(&ctl, "first draft", None, &[], 60);
        let second = seed_draft(&ctl, "second draft", None, &[], 0);
        assert!(ctl.restore_draft(Some(&first)));
        discard(&ctl, &ui);
        let waiting = parked(&ctl).expect("the first parked");
        assert!(ctl.restore_draft(Some(&second)));
        ctl.st.refuse_drafts();
        discard(&ctl, &ui);
        assert_eq!(ui.get_text().trim(), "second draft", "the box keeps it");
        assert!(ui.get_toast_error(), "the refusal's line");
        let still = matches!(ctl.compose.borrow().waiting_trash().map(|t| &t.what), Some(Pending::Draft { id }) if *id == waiting);
        assert!(still, "the first still waits");
        assert_eq!(parked(&ctl), Some(waiting));
        ctl.st.allow_drafts();
        assert_eq!(on_disk(&ctl), 1, "the first, on disk");
        assert!(listed(&ctl).is_empty(), "and out of the list");
        assert!(ctl.undo_trash(), "its Undo");
        assert_eq!(listed(&ctl), ["first draft"], "a row again: the box holds the second");
        assert_eq!(ui.get_text().trim(), "second draft");
    }

    /// Typing just before a discard (its autosave still pending) leaves no current draft behind once the draft writer
    /// is done, and no draft at all once the wait is over.
    #[test]
    fn typing_just_before_a_discard_leaves_no_current_draft() {
        let (_d, ui, ctl) = rig();
        ctl.st.draft_writer.start(&ctl.st); // writes off the window's thread, as in the app
        reopened(&ctl, "my draft");
        typed(ui.window(), "x");
        assert!(ctl.compose.borrow().needs_tick(), "its autosave is pending");
        discard(&ctl, &ui);
        assert!(ctl.st.draft_writer.flush(Duration::from_secs(5)));
        let current = std::fs::read_to_string(ctl.st.drafts_dir().join("draft.md")).unwrap_or_default();
        assert!(!current.contains("my draft"), "no current draft: {current:?}");
        ctl.trash_tick(past_the_wait());
        assert!(ctl.st.draft_writer.flush(Duration::from_secs(5)));
        assert_eq!(ctl.st.drafts.count().unwrap(), 0);
    }

    /// A note open in edit mode over the reopened draft: the button and the menu item are the note's Delete; back at
    /// the box, they are Discard again.
    #[test]
    fn a_note_over_the_draft_shows_delete_then_discard_again() {
        let (_d, ui, ctl) = rig();
        let n = seed_note(&ctl, "Trip notes\nday one");
        reopened(&ctl, "my draft");
        open(&ctl, &n, false);
        assert!(ui.get_trash_visible() && !ui.get_trash_draft(), "the note's");
        menu(&ctl);
        element(&ui, "Delete Note ⇧⌘⌫");
        assert_eq!(count(&ui, "Discard Draft ⇧⌘⌫"), 0);
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), "Delete \"Trip notes\"?", "the note's prompt");
        assert_eq!(ui.get_confirm_action(), "Delete");
        ctl.confirm_answered(false);
        ctl.nav.on_key(NavKey::Esc, false);
        assert_eq!((ctl.nav.top_view(), ui.get_text().trim()), (0, "my draft"), "back at the box");
        assert!(ui.get_trash_visible() && ui.get_trash_draft());
        menu(&ctl);
        element(&ui, "Discard Draft ⇧⌘⌫");
        assert_eq!(count(&ui, "Delete Note ⇧⌘⌫"), 0);
        ctl.menu_pick(6);
        assert_eq!(ui.get_confirm_title(), PROMPT);
    }

    /// A draft of only a picture is "the draft": in the prompt and in the line.
    #[test]
    fn a_draft_with_no_text_is_the_draft() {
        let (_d, ui, ctl) = rig();
        let id = seed_draft(&ctl, "", None, &[pasted()], 0);
        assert!(ctl.restore_draft(Some(&id)));
        assert!(ui.get_trash_draft() && chips(&ui) == 1);
        ui.invoke_trash_clicked();
        assert_eq!(ui.get_confirm_title(), "Discard the draft?");
        let yes = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Discard")
            .find(|e| e.accessible_role() == Some(i_slint_core::items::AccessibleRole::Button))
            .expect("the prompt's red button");
        yes.invoke_accessible_default_action();
        assert!(!prompt_open(&ctl, &ui));
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_action().as_str()), ("Discarded the draft", "Undo"));
        assert_eq!(chips(&ui), 0);
        assert!(listed(&ctl).is_empty());
    }

    /// The drafts folder refusing the park: the box keeps the draft, the line says so in red, and nothing waits.
    #[test]
    fn a_refused_park_keeps_the_draft() {
        let (_d, ui, ctl) = rig();
        reopened(&ctl, "my draft");
        ctl.st.refuse_drafts();
        discard(&ctl, &ui);
        assert_eq!(ui.get_text().trim(), "my draft");
        let refused = "Draft couldn't be saved anywhere · text kept here";
        assert_eq!((ui.get_toast().as_str(), ui.get_toast_error()), (refused, true));
        assert_eq!(ui.get_toast_action(), "");
        assert!(none_waits(&ctl));
        assert_eq!(parked(&ctl), None);
        assert!(ui.get_trash_draft(), "still the draft, to discard once the folder takes it");
        ctl.st.allow_drafts();
    }
}

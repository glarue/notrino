//! Deleting a note, on `BrowseCtl`. "Delete" on the note's menu, or ⌘⌫ on its selected block, takes the block off the
//! page at once (`PageModel::hide`: off every page until the delete is done) and puts "Deleted "Trip notes" · Undo"
//! (the note named by its first line) on the status line for `UNDO_DELETE_MS`; nothing on disk changes meanwhile. Undo
//! (the line's button, or ⌘Z while nothing is edited) brings the block back. The delete commits (`trash_note_logic`:
//! the note, then its pictures no other note shows, into Recently Deleted, or the Trash at 0 days) once that time is
//! over (`tick`), or another delete or a tag rename starts, on the I/O worker as a save runs; and as the window hides
//! or the app quits, here on the main thread, so it lands before they go (`flush_for_exit`). A note that changed since
//! (its size or modified time) is kept, and the line says so; a failure brings the block back with the blocked line. A
//! note with a sync conflict still to settle isn't deleted: the line says so, with Show (the Conflicts page at the
//! note).
//!
//! The panel hears of the delete as it begins and ends (`TrashNews`: its Recent and search leave the note out
//! meanwhile), and this window hears of the panel's (`other_trash`): its note leaves the pages as it begins, and comes
//! back as it ends, or, gone, the page loads again without it.
//!
//! The status line's lines with a button are here too (`set_line`), one at a time: a delete's Undo; a bulk tag change's
//! (`bulk.rs`), for the same time; a conflict's or a restore's Show. ⌘Z is the Undo on show: under the change's line, a
//! delete waiting there (made while the change ran) isn't undone by it, and commits as the change's Undo starts.

use std::path::{Path, PathBuf};

use notrino_core::blocks::LineKind;
use notrino_core::links::slash_path;

use super::add::takes_actions;
use super::{BrowseCtl, Load};
use crate::browse::model::{Item, PageModel};
use crate::error::{AppError, Notice, Op};
use crate::note_actions::Trashed;
use crate::trash_wait::{self, Refused, TrashNews, WaitingTrash, SETTLE_FIRST, UNDO_DELETE_MS};

/// A delete waiting for its Undo (at most one): the note's row key, the delete itself (`WaitingTrash`: its path, its
/// name from its block's first line, its file's stamp as the delete started), and when it commits (`now_ms`).
pub(super) struct PendingTrash {
    key: String,
    wait: WaitingTrash,
    until_ms: u64,
}

/// A line with a button (`set_line`), shown over the status line's own while it is up (`show_line`): its text, red
/// when `error`, and what its button does.
pub(super) struct ButtonLine {
    text: String,
    error: bool,
    pub(super) action: LineAction,
}

/// What the status line's button does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LineAction {
    /// "Undo": the delete waiting is undone.
    Undo,
    /// "Undo": the bulk change waiting is taken back (`undo_bulk`).
    UndoBulk,
    /// "Show": the Conflicts page opens at the note at this path.
    Show(PathBuf),
    /// "Show": the note at this path opens on its Day page, at it (`open_note`): a note Restore put back.
    Open(PathBuf),
}

impl LineAction {
    /// The button's word.
    pub(super) fn label(&self) -> &'static str {
        match self {
            LineAction::Undo | LineAction::UndoBulk => "Undo",
            LineAction::Show(_) | LineAction::Open(_) => "Show",
        }
    }
}

/// The name the Undo and Kept lines give the note at `rel` whose block shows `items`: its first line of text as the
/// block shows it (an app-made note's file, `HHMM-slug.md`, is no name to read), named by `trash_wait::note_name`.
fn note_name(items: &[Item], rel: &Path) -> String {
    let first = items.iter().find_map(|it| match it {
        Item::Line(l) if l.kind != LineKind::AppendMark => l.text.lines().map(str::trim).find(|t| !t.is_empty()),
        _ => None,
    });
    trash_wait::note_name(first, rel)
}

impl BrowseCtl {
    /// ⌘⌫ (`Action::TrashNote`): the selected note is deleted (`trash_note`). False with no note selected, or
    /// with the selected note being edited (its column without the keyboard): ⌘⌫ never ends an edit to delete its note.
    pub(super) fn trash_selected(&self) -> bool {
        let key = {
            let m = self.model.borrow();
            m.selected().filter(|r| takes_actions(r) && m.editing() != Some(r.key.as_str())).map(|r| r.key.clone())
        };
        let Some(key) = key else { return false };
        self.trash_note(&key);
        true
    }

    /// The note of row `key` is deleted. The block being edited is finished first (`commit_then`); until it
    /// is, nothing changes. Then the line up goes, as for the user's next request (`request_page`; a line under one
    /// with a button was never seen, and stays). A note with a sync conflict still to settle is refused: the line says
    /// so, with Show. Otherwise a delete still waiting commits now (`commit_trash`), the note's file is stat'ed (its
    /// stamp, never its bytes), its row goes off the page (and the panel hears of it: `TrashNews::Began`), and the line
    /// says so with Undo until `UNDO_DELETE_MS` from now. A file that can't be stat'ed says so on the blocked line, and
    /// nothing is hidden.
    pub(super) fn trash_note(&self, key: &str) {
        let again = key.to_owned();
        if !self.commit_then(move |b| b.trash_note(&again)) {
            return;
        }
        let row = {
            let m = self.model.borrow();
            let row = m.index_of(key).map(|i| &m.rows()[i]).filter(|r| takes_actions(r));
            let items = m.note(key).map_or(&[][..], |n| &n.items[..]);
            row.and_then(|r| Some((r.rel_path.clone()?, r.back))).map(|(rel, back)| (note_name(items, &rel), rel, back))
        };
        let Some((name, rel, back)) = row else { return };
        if !self.button_holds() {
            self.clear_status();
        }
        let wait = match trash_wait::begin(&self.st, &rel, name) {
            Ok(w) => w,
            Err(Refused::Conflict) => return self.set_line(SETTLE_FIRST, true, LineAction::Show(rel)),
            Err(Refused::Unreadable(e)) => return self.set_kept_status(&e.message(), Op::TrashNote),
        };
        if let Some(p) = self.take_trash() {
            self.commit_trash(p);
        }
        let until_ms = self.now_ms().saturating_add(UNDO_DELETE_MS);
        self.change(|m| m.hide(key));
        self.news(TrashNews::Began { id: key.to_owned(), rel: slash_path(&wait.rel) });
        let line = trash_wait::deleted_line(&wait.name, back);
        *self.trash.borrow_mut() = Some(PendingTrash { key: key.to_owned(), wait, until_ms });
        self.set_line(&line, false, LineAction::Undo);
    }

    /// Undo (the line's button, or ⌘Z while nothing is edited): the delete waiting is dropped, its row comes back, and
    /// its line goes (`take_trash`), and the panel hears of it (`ended`). Nothing on disk changed. False when none
    /// waits.
    pub(super) fn undo_trash(&self) -> bool {
        let Some(p) = self.take_trash() else { return false };
        self.change(|m| m.unhide(&p.key));
        self.ended(&p, false);
        true
    }

    /// The delete waiting for its Undo, taken to be undone or committed, and its line with it: the status line's own
    /// shows again (`end_button`). A conflict's Show up in its place stays.
    pub(super) fn take_trash(&self) -> Option<PendingTrash> {
        let p = self.trash.take()?;
        let undo = self.button_line.borrow().as_ref().is_some_and(|b| b.action == LineAction::Undo);
        if undo {
            self.end_button();
        }
        Some(p)
    }

    /// The status line's button: Undo undoes the delete waiting (`undo_trash`), or the bulk change (`undo_bulk`); Show
    /// opens the Conflicts page at the note (`open_conflicts`), or a restored note's Day page at it (`open_note`).
    pub(super) fn line_action_clicked(&self) {
        let action = self.button_line.borrow().as_ref().map(|b| b.action.clone());
        match action {
            Some(LineAction::Undo) => {
                self.undo_trash();
            }
            Some(LineAction::UndoBulk) => {
                self.undo_bulk();
            }
            Some(LineAction::Show(rel)) => self.open_conflicts(Some(rel)),
            Some(LineAction::Open(rel)) => self.open_note(&rel),
            None => {}
        }
    }

    /// The panel's delete (`TrashNews`), whether the window shows or not: the model's hidden notes outlive it
    /// (`opened` keeps them). As it begins, its note goes off every page; a block of it being edited is finished first
    /// (`commit_quietly`: its typing saved, so the delete finds the note changed and keeps it), and when it can't be,
    /// the block stays with its editor (whatever it saves later is a write the delete sees, or a new note). As it ends,
    /// the note comes back; gone, it stays off until a load no longer lists it (`PageModel::trashed`), and the page on
    /// show loads again. Gone while the window is hidden, it is kept off no more (`PageModel::trashed_unseen`: the next
    /// show's load no longer lists it).
    pub fn other_trash(&self, n: &TrashNews) {
        match n {
            TrashNews::Began { id, .. } => {
                let edited = self.session.borrow().as_ref().is_some_and(|s| s.key() == id.as_str());
                if edited && !self.commit_quietly() {
                    return;
                }
                self.change_kept(|m| m.hide(id));
            }
            TrashNews::Ended { id, gone: false, .. } => self.change_kept(|m| m.unhide(id)),
            TrashNews::Ended { id, gone: true, .. } if !self.open.get() => self.model.borrow_mut().trashed_unseen(id),
            TrashNews::Ended { id, gone: true, .. } => {
                self.model.borrow_mut().trashed(id);
                self.reload_on_show();
            }
        }
    }

    /// `change` while the window shows; while it is hidden, the model alone (its rows go onto the window as it opens).
    fn change_kept(&self, f: impl FnOnce(&mut PageModel)) {
        if self.open.get() {
            self.change(f);
        } else {
            f(&mut self.model.borrow_mut());
        }
    }

    /// Tells the panel of this window's delete (`trash_news`).
    fn news(&self, n: TrashNews) {
        let f = self.trash_news.borrow().clone();
        f(n);
    }

    /// The delete `p` is over (`gone`: its note left the folder): the panel hears of it.
    fn ended(&self, p: &PendingTrash, gone: bool) {
        self.news(TrashNews::Ended { id: p.key.clone(), rel: slash_path(&p.wait.rel), gone });
    }

    /// From `tick`: a delete whose Undo is over commits (`commit_trash`).
    pub(super) fn trash_tick(&self, now_ms: u64) {
        let due = self.trash.borrow().as_ref().is_some_and(|p| now_ms >= p.until_ms);
        if !due {
            return;
        }
        if let Some(p) = self.take_trash() {
            self.commit_trash(p);
        }
    }

    /// Before the window hides (`closed`) or the app quits (`flush_for_exit`): the delete waiting commits now, here on
    /// the main thread (`trash_note_logic`), so it lands before they go (`landed_hidden`).
    pub(super) fn trash_now(&self) {
        let Some(p) = self.take_trash() else { return };
        let r = trash_wait::commit_now(&self.st, &p.wait);
        self.landed_hidden(&p, r);
    }

    /// Commits the delete `p` on the I/O worker, sent as a save is (`trash_wait::commit_run`, as `Op::TrashNote`), and
    /// nothing waits for it: it lands when it's done, through the hop, the window hidden since or not; not landed in
    /// time, the stalled line shows (kept: `set_kept_status`) until it does (`land_sent`). Every outcome lands in
    /// `trash_landed`, a write that never started (an earlier one is stalled) among them, at once.
    pub(super) fn commit_trash(&self, p: PendingTrash) {
        let run = trash_wait::commit_run(&self.st, &p.wait);
        self.land_sent(Op::TrashNote, run, move |b, r| b.trash_landed(&p, r.and_then(|r| r)));
    }

    /// The delete `p` committed with `r` while the window hides or is hidden (`trash_now`; a late commit landing once
    /// it hid): done, or the note was gone, it is kept off no more (`PageModel::trashed_unseen`: no page on show could
    /// flash it back, and the next show's load no longer lists it); else it is listed again. The panel hears of it
    /// (`ended`), and a note kept (it changed) or a failure is told where notices go while the window is hidden
    /// (`hidden_notice`: the menu-bar icon, in the app).
    fn landed_hidden(&self, p: &PendingTrash, r: Result<Trashed, AppError>) {
        let gone = trash_wait::gone(&r);
        if gone {
            self.model.borrow_mut().trashed_unseen(&p.key);
        } else {
            self.model.borrow_mut().unhide(&p.key);
        }
        self.ended(p, gone);
        if let Some(n) = trash_wait::outcome(&p.wait.name, &r) {
            let f = self.hidden_notice.borrow().clone();
            f(n);
        }
    }

    /// The delete `p` committed with `r` (while the window is hidden: `landed_hidden`), and the panel hears of it
    /// (`ended`). Done, or the note was gone: its row stays off the page until a load no longer lists it
    /// (`PageModel::trashed`), and a stalled or blocked line of the delete goes (a line with a button up over it stays:
    /// a newer delete's Undo, a conflict's Show). Kept (it changed since): its row comes back, and the line says so for
    /// a while (`timed_status`). Failed: its row comes back, with the blocked line. Either line is kept through reloads
    /// nobody asked for (`kept`), isn't the editor's, and waits under a line with a button until it ends. Then the page
    /// on show loads again from where it is.
    fn trash_landed(&self, p: &PendingTrash, r: Result<Trashed, AppError>) {
        if !self.open.get() {
            return self.landed_hidden(p, r);
        }
        self.ended(p, trash_wait::gone(&r));
        match r {
            Ok(Trashed::Done | Trashed::Gone) => {
                self.model.borrow_mut().trashed(&p.key);
                if self.kept.get() == Some(Op::TrashNote) {
                    self.clear_status();
                }
            }
            Ok(Trashed::Kept) => {
                self.change(|m| m.unhide(&p.key));
                self.timed_status(&Notice::Degraded(trash_wait::kept_line(&p.wait.name)));
                self.kept.set(Some(Op::TrashNote));
            }
            Err(e) => {
                self.change(|m| m.unhide(&p.key));
                self.set_kept_status(&e.message(), Op::TrashNote);
            }
        }
        self.reload_on_show();
    }

    /// A delete or a restore landed: the page on show, while the window shows, loads again from where it is, and the
    /// sidebar with it (`page_arrived`), so Recently Deleted's count follows. A page still on its way brings the
    /// sidebar as it arrives.
    pub(super) fn reload_on_show(&self) {
        let page = self.shown.borrow().clone();
        if let Some(page) = page.filter(|_| self.open.get() && self.on_show()) {
            let seek = self.refresh_seek();
            self.request_page(page, seek, Load::Refresh, false);
        }
    }

    /// `text` on the status line (red when `error`) with the button `action`, up over the status line's own until it
    /// ends (`end_button`): a delete's Undo as its delete is taken (`take_trash`: undone or committed), a bulk change's
    /// as it is taken or its time is over (`undo_bulk`, `drop_bulk_undo`), a Show (a conflict's, a restore's) as the
    /// user moves on (`end_show`); any as another takes its place (a bulk change's Undo goes with its line), or as the
    /// window hides. Nothing else takes it down: no reload, keystroke or other write's line. Those go under it
    /// (`set_status`), and a notice's time stops there until it shows again.
    pub(super) fn set_line(&self, text: &str, error: bool, action: LineAction) {
        if action != LineAction::UndoBulk {
            self.bulk_undo.borrow_mut().take();
        }
        if self.status_until.get().is_some() {
            self.status_until.set(Some(u64::MAX));
        }
        *self.button_line.borrow_mut() = Some(ButtonLine { text: text.to_owned(), error, action });
        self.show_line();
    }

    /// The line with a button is up and its action still holds: a delete or a bulk change waits for the Undo; a Show
    /// does.
    pub(super) fn button_holds(&self) -> bool {
        match self.button_line.borrow().as_ref().map(|b| &b.action) {
            Some(LineAction::Undo) => self.trash.borrow().is_some(),
            Some(LineAction::UndoBulk) => self.bulk_undo.borrow().is_some(),
            Some(LineAction::Show(_) | LineAction::Open(_)) => true,
            None => false,
        }
    }

    /// The user moved on (a page asked for, a block entered): a Show line (a conflict's, a restore's) goes, and what
    /// went under it shows. A delete's or a bulk change's Undo stays its time.
    pub(super) fn end_show(&self) {
        if self.button_line.borrow().as_ref().is_some_and(|b| matches!(b.action, LineAction::Show(_) | LineAction::Open(_))) {
            self.end_button();
        }
    }

    /// The line with a button ends: the status line's own shows again, a notice's time starting now.
    pub(super) fn end_button(&self) {
        if self.button_line.take().is_none() {
            return;
        }
        if self.status_until.get() == Some(u64::MAX) {
            let lasts = self.status_lasts.get().unwrap_or(0);
            self.status_until.set(Some(self.now_ms().saturating_add(lasts)));
        }
        self.show_line();
    }

    /// The window's status line: the line with a button while it holds (`button_holds`), else the status line's own.
    pub(super) fn show_line(&self) {
        let Some(w) = self.win.upgrade() else { return };
        let holds = self.button_holds();
        let button = self.button_line.borrow();
        match button.as_ref().filter(|_| holds) {
            Some(b) => {
                w.set_status(b.text.as_str().into());
                w.set_status_error(b.error);
                w.set_status_action(b.action.label().into());
            }
            None => {
                w.set_status(self.line_text.borrow().as_str().into());
                w.set_status_error(self.line_red.get());
                w.set_status_action("".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::model::Picture;
    use crate::trash_wait::NAME_CHARS;
    use notrino_core::blocks::Line;

    fn line(kind: LineKind, text: &str) -> Item {
        Item::Line(Line::plain(kind, text))
    }

    /// A note is named by its block's first line of text, trimmed: past pictures, an append marker and blank lines,
    /// cut to `NAME_CHARS` with `…`. A note with no line of text is named by its file's stem.
    #[test]
    fn a_note_is_named_by_its_first_line() {
        let rel = Path::new("2026/11/0941-trip-notes.md");
        let trip = [line(LineKind::Heading(1), "Trip notes"), line(LineKind::Paragraph, "day one")];
        assert_eq!(note_name(&trip, rel), "Trip notes");
        let pic = Item::Picture(Picture {
            path: "2026/11/0941-trip-notes.assets/a.png".into(),
            px: (4, 4),
            stored_w: None,
            label: "a.png".into(),
            in_cloud: false,
        });
        let items = [
            pic.clone(),
            line(LineKind::AppendMark, "2026-11-18 09:41"),
            line(LineKind::Code, "\n   \n  let x = 1;  \nmore"),
        ];
        assert_eq!(note_name(&items, rel), "let x = 1;");
        let long = "A very long first line that goes on and on past forty characters";
        let cut = note_name(&[line(LineKind::Paragraph, long)], rel);
        assert_eq!(cut, "A very long first line that goes on and…");
        assert!(cut.chars().count() <= NAME_CHARS + 1, "{cut}");
        let spaced = [line(LineKind::Paragraph, "a long first line ending in spaces here        and more")];
        assert_eq!(note_name(&spaced, rel), "a long first line ending in spaces here…", "no space before the …");
        assert_eq!(note_name(&[pic], rel), "0941-trip-notes", "a screenshot only");
        assert_eq!(note_name(&[], rel), "0941-trip-notes", "nothing read yet (still in the cloud)");
    }
}

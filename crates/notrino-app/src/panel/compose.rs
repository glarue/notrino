//! Compose view-model: editor text mirror, draft autosave, save, dismiss, restore, screenshot chip, picture chips, and
//! the footer's status line.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset};
use notrino_core::store::PictureSource;

use crate::appstate::AppState;
use crate::attach;
use crate::capture::{Asked, PendingShot};
use crate::error::{capture_notice, AppError, Cause, Notice, Op};
use crate::platform::CaptureError;
use crate::service::{self, Dismissed, Kept, NoteRefDto, SaveShot, Sent, ShotDto};
use crate::trash_wait::WaitingTrash;

/// Debounce before the text is stored as the current draft (the WebKit panel's value).
pub const AUTOSAVE_DELAY: Duration = Duration::from_millis(300);

/// What a hide whose dismissal the drafts folder refused holds for the next show.
#[derive(Debug)]
pub struct Retained {
    pub text: String,
    /// The screenshot the dismissal took from `AppState::shots`.
    pub shot: Option<PendingShot>,
    /// The pictures that were attached.
    pub pictures: Vec<PictureSource>,
    /// The draft line the dismissal raised.
    pub line: Notice,
}

/// The dismissed draft a hide kept while a save was out, for that save to take back once it saved all the draft holds.
#[derive(Debug)]
struct HideKept {
    id: ulid::Ulid,
    text: String,
    pictures: Vec<PictureSource>,
    /// It holds a screenshot: the one the save carries (no other is kept for a save to take back).
    shot: bool,
}

/// What a save that landed wrote, for the draft kept for it (`take_back`): its text, its pictures, and whether it wrote
/// a screenshot.
pub type Landed<'a> = (&'a str, &'a [PictureSource], bool);

/// A save carrying pictures that is out on the copy thread (`Compose::attaching`).
#[derive(Debug)]
struct Attaching {
    /// It is an append's (`start_attaching`), not this one's own (`save`).
    append: bool,
    /// It is an append that carries the screenshot attached here: once it saved, the chip goes.
    shot: bool,
    /// This one's own save: the screenshot it took as it went. A hide's draft keeps it too while the editor still
    /// holds what the save carries (`dismiss`), so it outlives a failure or a quit.
    took: Option<PendingShot>,
    /// This one's own save: a hide took the text and pictures it carries out of the editor since, and no restore
    /// brought them back, so what the editor holds now is a newer show's (`late_saved`).
    away: bool,
    /// The dismissed draft a hide kept meanwhile.
    kept: Option<HideKept>,
}

/// A compose save without pictures sent to the I/O worker (`Compose::save`), until it lands (`save_landed`).
#[derive(Debug)]
struct Out {
    /// Which save it is (`Compose::save` numbers them).
    seq: u64,
    /// The text it saves.
    text: String,
    /// The editor still holds its text: no hide took it (the drafts folder refused it at ⌘↩, so the panel stayed). Its
    /// landing clears the editor if it still holds that text (`late_saved`).
    stays: bool,
    /// The screenshot it took as it went (`SaveShot::Taken`). A hide's draft keeps it too while the editor still holds
    /// its text (`dismiss`), so it outlives a failure or a quit.
    took: Option<PendingShot>,
    /// A hide kept the screenshot it took (`took`), as a dismissed draft or for the next show (`retained`): the one it
    /// hands back as it fails is a copy (`shot_kept`).
    shot_kept: bool,
    /// The dismissed draft a hide kept of its text, with the screenshot it took or none (a screenshot still being taken
    /// that it claimed is its own): its landing takes it back once the note has it all (`save_landed`).
    kept: Option<HideKept>,
}

/// What Undo opens again: the deleted note, in edit mode by the normal open path.
#[derive(Debug)]
pub struct Reopen {
    pub target: NoteRefDto,
    pub title: String,
    pub created: Option<String>,
}

/// What the panel's waiting slot holds (one at a time, either kind).
#[derive(Debug)]
pub enum Pending {
    /// A note's delete: the waiting delete, and the note Undo reopens.
    Note { wait: WaitingTrash, reopen: Reopen },
    /// A reopened draft's discard: the entry it parked (`park_for_discard`), deleted once due.
    Draft { id: ulid::Ulid },
}

/// The panel's delete or discard waiting for its Undo: what waits, the line it shows (`deleted_line`,
/// `discarded_line`) and that line naming the note or draft in full (what a click on it opens), and when it is due to
/// commit.
#[derive(Debug)]
pub struct PanelTrash {
    pub what: Pending,
    pub line: String,
    pub full: String,
    pub until: Instant,
}

/// Takes back `kept`, the draft a hide kept while a save was out, once that save `saved` what it holds: when it holds
/// nothing the save didn't write (its text blank or the one saved, no picture the save didn't take, and a screenshot only
/// if the save wrote one), it goes. Otherwise it stays (it holds what is newer; a duplicate at worst). True when it stays.
fn take_back(st: &AppState, kept: HideKept, (text, pictures, shot): Landed) -> bool {
    let mut rest = kept.pictures;
    drop_saved(&mut rest, pictures);
    if rest.is_empty() && (kept.text.trim().is_empty() || kept.text == text) && (!kept.shot || shot) {
        service::discard_draft_logic(st, kept.id);
        return false;
    }
    true
}

/// What the footer line's button does (`Compose::line_button`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineAction {
    /// Undo the delete or discard that waits (`Ctl::undo_trash`).
    Undo,
    /// Restart to Update (`UpdateCtl::restart`).
    Restart,
}

impl LineAction {
    pub fn label(self) -> &'static str {
        match self {
            LineAction::Undo => "Undo",
            LineAction::Restart => "Restart",
        }
    }
}

#[derive(Default)]
pub struct Compose {
    pub text: String,
    pub has_drafts: bool,
    /// One of the drafts listed is a new note's (it has no note of its own): the only kind the GPUI panel's compose
    /// restores while it has no note view.
    pub has_new_note_drafts: bool,
    pub shot: Option<ShotDto>,
    /// The attached pictures, one chip each, in the order attached: a file by its path, pasted data in memory, until a
    /// save copies them into the note. They follow the screenshot: kept with a dismissed draft, back with a restore.
    pub pictures: Vec<PictureSource>,
    /// Auto-screenshot for this show: starts at the `screenshot_default` setting, the ⋯ menu flips it.
    pub auto_shot: bool,
    autosave_due: Option<Instant>,
    /// A `Success` (or `Saved`), `Degraded` or `Ready` notice, until it ends.
    timed: Option<(Notice, Instant)>,
    /// A `Blocked` or `DraftBlocked` line: it stays until its own clearing event, across a hide and show too.
    blocked: Option<Notice>,
    show_seq: u64,
    /// Set by a dismissal the drafts folder refused; the next show brings it back (`reset_for_show`).
    pub retained: Option<Retained>,
    /// Screen Recording turned off was said this session (`apply_capture`); a show leaves it, so it is said once.
    revoke_told: bool,
    /// The screenshot was taken off this show (📷 again): one a failed save hands back doesn't return to it (`shot_back`).
    shot_dropped: bool,
    /// A save carrying pictures is out on the copy thread (this one's, or an append's: `start_attaching`): until it
    /// lands (`attach_landed`), the line says `attach::ATTACHING` and no other save starts.
    attaching: Option<Attaching>,
    /// This one's saves without pictures that are out on the I/O worker, in the order sent (`save`, `save_landed`).
    outs: Vec<Out>,
    /// The number the last save sent was given (`save`).
    seq: u64,
    /// The screenshot asked for for compose, and the show it was asked in, until it lands (`capture_asked`,
    /// `apply_capture`) or a save claims it (`claim_capture`: then it is that save's alone).
    capturing: Option<(u64, Arc<Asked>)>,
    /// A delete or discard waiting for its Undo (`start_trash`): the line is its own, with the Undo action, until it is
    /// taken.
    trash: Option<PanelTrash>,
    /// The blocked line was raised while the delete waits: it shows over the delete's line until it clears.
    blocked_over: bool,
    /// The box holds a draft reopened from the list (`restore_draft`), for Discard (`discardable`): until the box comes
    /// to hold nothing, a save sends it, a dismissal the drafts folder took keeps it, a discard parks it
    /// (`park_for_discard`), or a new show starts blank.
    reopened: bool,
}

impl Compose {
    /// The editor changed: the draft autosave runs 300 ms after the last edit. A keystroke clears a `Blocked` line.
    /// The box emptied holds no reopened draft any more (`unmark_if_empty`).
    pub fn on_edit(&mut self, text: &str, now: Instant) {
        self.text = text.to_string();
        self.autosave_due = Some(now + AUTOSAVE_DELAY);
        self.clear_blocked();
        self.unmark_if_empty();
    }

    /// Discard applies: the box holds a draft reopened from the list (`reopened`), and holds something (text, a picture
    /// or a screenshot).
    pub fn discardable(&self) -> bool {
        self.reopened && self.can_save()
    }

    /// The box holds nothing: a draft reopened into it is over, and typing from here is fresh.
    fn unmark_if_empty(&mut self) {
        if !self.can_save() {
            self.reopened = false;
        }
    }

    /// The discard's yes: the box (its text, pictures and pending screenshot) goes back to the drafts folder as an
    /// entry the lists leave out (`service::park_draft_logic`), and, parked, the box empties as after a save (a pending
    /// autosave too: it would bring the text back as the current draft). The parked entry's id; `None` when the box
    /// held nothing. Refused by the drafts folder, nothing changes (the screenshot is pending again) and it is `Err`.
    pub fn park_for_discard(&mut self, st: &AppState) -> Result<Option<ulid::Ulid>, AppError> {
        let taken = if self.shot.is_some() { st.shots.take_gen(Duration::ZERO) } else { None };
        let png = taken.as_ref().map(|(s, _)| &s.png[..]);
        match service::park_draft_logic(st, &self.text, png, &self.pictures, chrono::Local::now().fixed_offset()) {
            Ok(id) => {
                if id.is_some() {
                    self.draft_ok(); // a draft write the folder took: a draft line is over
                    self.autosave_due = None;
                    self.text.clear();
                    self.shot = None;
                    self.pictures.clear();
                    self.reopened = false;
                    self.refresh_drafts(st);
                }
                Ok(id)
            }
            Err(e) => {
                if let Some((s, gen)) = taken {
                    let _ = st.shots.put_back(s, gen);
                }
                Err(e)
            }
        }
    }

    /// Raises `n`: a timed notice for its policy time, a blocked line until it is acknowledged. A new blocked line shows
    /// at once, where the action happened: it ends a timed notice showing over it. The same line raised again (an
    /// autosave that fails again) leaves the timed notice be. While a delete waits for its Undo, a timed notice waits
    /// under its line and shows once the delete is taken; a blocked line shows over it, without the Undo, until it
    /// clears (the delete keeps waiting).
    pub fn notify(&mut self, n: Notice, now: Instant) {
        match n.lasts() {
            Some(d) => self.timed = Some((n, now + d)),
            None => {
                if self.blocked.as_ref() != Some(&n) {
                    self.timed = None;
                }
                self.blocked = Some(n);
                self.blocked_over = self.trash.is_some();
            }
        }
    }

    /// The footer's status line: while a delete waits for its Undo, a blocked line raised since (`over_trash`), else
    /// the delete's; else the timed notice while it lasts, else `attach::ATTACHING` while a save carrying pictures is
    /// out, else the blocked line (none erases what is under it).
    pub fn line(&self) -> Option<&str> {
        if let Some(t) = &self.trash {
            return Some(self.over_trash().map_or(t.line.as_str(), Notice::text));
        }
        self.shown().map(Notice::text).or(self.attaching.as_ref().map(|_| attach::ATTACHING))
    }

    /// The footer's status line whole, for the bubble a click on a cut one opens: what `line` shows, except that a
    /// waiting delete's own line names its note in full (`PanelTrash::full`).
    pub fn line_full(&self) -> Option<String> {
        match &self.trash {
            Some(t) if self.over_trash().is_none() => Some(t.full.clone()),
            _ => self.line().map(str::to_owned),
        }
    }

    /// The line shows a `Blocked` or `DraftBlocked` notice (red): while a delete waits, only one raised since.
    pub fn line_is_error(&self) -> bool {
        let shown = if self.trash.is_some() { self.over_trash() } else { self.shown() };
        matches!(shown, Some(Notice::Blocked(_) | Notice::DraftBlocked(_)))
    }

    /// The line's button for the line that shows: Undo while a delete waits and its line shows, Restart while the ready
    /// update's line shows (`Notice::Ready`), else none.
    pub fn line_button(&self) -> Option<LineAction> {
        if self.trash.is_some() {
            return self.over_trash().is_none().then_some(LineAction::Undo);
        }
        matches!(self.shown(), Some(Notice::Ready(_))).then_some(LineAction::Restart)
    }

    /// The word on the line's button (`line_button`); empty for none.
    pub fn line_action(&self) -> &'static str {
        self.line_button().map_or("", LineAction::label)
    }

    /// The update isn't ready any more: its line ends, if it shows or waits under a delete's. True when it did.
    pub fn end_ready_hint(&mut self) -> bool {
        let ends = matches!(self.timed, Some((Notice::Ready(_), _)));
        if ends {
            self.timed = None;
        }
        ends
    }

    /// The blocked line raised while the delete waits, which shows over its line (unless `attaching` covers it, as it
    /// covers any blocked line); `None` when no delete waits.
    fn over_trash(&self) -> Option<&Notice> {
        let over = self.trash.is_some() && self.blocked_over && self.attaching.is_none();
        self.blocked.as_ref().filter(|_| over)
    }

    /// A delete starts waiting for its Undo: the line is its own until it is taken, and the one it replaces comes
    /// back (the caller commits it). A timed notice showing now was seen, and ends; a blocked line up now waits under
    /// the delete's line.
    pub fn start_trash(&mut self, t: PanelTrash) -> Option<PanelTrash> {
        if self.trash.is_none() {
            self.timed = None;
        }
        self.blocked_over = false;
        self.trash.replace(t)
    }

    /// The delete waiting for its Undo, if one does.
    pub fn waiting_trash(&self) -> Option<&PanelTrash> {
        self.trash.as_ref()
    }

    /// Takes the waiting delete (Undo, a hide, a quit): what waited under its line shows now.
    pub fn take_trash(&mut self) -> Option<PanelTrash> {
        self.untrash(Instant::now())
    }

    /// Takes the waiting delete once it is due (`now` at or past its `until`), for the caller to commit.
    pub fn due_trash(&mut self, now: Instant) -> Option<PanelTrash> {
        if self.trash.as_ref().is_some_and(|t| now >= t.until) {
            return self.untrash(now);
        }
        None
    }

    /// The waiting delete goes at `now`: a timed notice that waited under its line shows from now, for its full time.
    fn untrash(&mut self, now: Instant) -> Option<PanelTrash> {
        let t = self.trash.take()?;
        self.blocked_over = false;
        if let Some((n, until)) = self.timed.as_mut() {
            if let Some(d) = n.lasts() {
                *until = now + d;
            }
        }
        Some(t)
    }

    /// The notice the line shows: the timed one, else the blocked one unless `attaching` covers it.
    fn shown(&self) -> Option<&Notice> {
        self.timed.as_ref().map(|(n, _)| n).or(self.blocked.as_ref().filter(|_| self.attaching.is_none()))
    }

    /// A save carrying pictures is out on the copy thread (`start_attaching`): none other starts until it lands.
    pub fn attaching(&self) -> bool {
        self.attaching.is_some()
    }

    /// A save carrying pictures went out on the copy thread: an append (this one's own saves start it themselves), `shot`
    /// when it carries the screenshot attached here. Until it lands (`attach_landed`), the line says so and no other
    /// save starts (`save` refuses; the caller refuses an append or an edit's save).
    pub fn start_attaching(&mut self, shot: bool) {
        self.attaching = Some(Attaching { append: true, shot, took: None, away: false, kept: None });
    }

    /// The save carrying pictures (`attaching`) landed, `saved` with what it wrote (the compose text it saved, blank for
    /// an append's, the pictures, and whether it wrote a screenshot), or failed (`None`): the line goes, and saves start
    /// again. Saved, an append's screenshot chip goes, and the dismissed draft a hide kept meanwhile goes too when it
    /// holds nothing the save didn't write (`take_back`). Otherwise, or failed, it stays (it holds what is newer, or what
    /// didn't save; a duplicate at worst). True when it stays and the save was this one's own: nothing said it was kept
    /// (`kept_for_its_save`), so the caller says so now (`DRAFT_KEPT`). Nothing when no such save was out.
    pub fn attach_landed(&mut self, st: &AppState, saved: Option<Landed>) -> bool {
        let Some(a) = self.attaching.take() else { return false };
        if a.shot && saved.is_some() {
            self.shot = None;
            self.unmark_if_empty();
        }
        let Some(kept) = a.kept else { return false };
        let stays = match saved {
            Some(saved) => take_back(st, kept, saved),
            None => true,
        };
        self.refresh_drafts(st);
        stays && !a.append
    }

    /// Dismissed draft `id`, which a hide just kept, is one a save of this one's own that is out may still write all of
    /// (carrying pictures, or one of `outs`): `Ctl::dismiss` says nothing of it yet (`DRAFT_KEPT`); the save's landing
    /// does if it stays (`attach_landed`, `save_landed`).
    pub fn kept_for_its_save(&self, id: ulid::Ulid) -> bool {
        let attaching = self.attaching.as_ref().filter(|a| !a.append).and_then(|a| a.kept.as_ref());
        attaching.into_iter().chain(self.outs.iter().filter_map(|o| o.kept.as_ref())).any(|k| k.id == id)
    }

    /// The draft a hide kept of what save `seq` (one of `outs`) carries, if one did: a screenshot the save hands back
    /// as it fails joins it (`shot_back`).
    pub fn kept_of(&self, seq: u64) -> Option<ulid::Ulid> {
        self.out(seq).and_then(|o| o.kept.as_ref()).map(|k| k.id)
    }

    /// A hide took the text of save `seq` (one of `outs`) out of the editor into a kept draft: its landing leaves the
    /// editor be, and its notices are for the icon while the panel is hidden.
    pub fn let_go(&self, seq: u64) -> bool {
        self.out(seq).is_some_and(|o| !o.stays)
    }

    /// A hide kept the screenshot save `seq` (one of `outs`) took, as a dismissed draft or for the next show: the one
    /// it hands back as it fails is a copy, for nothing to take.
    pub fn shot_kept(&self, seq: u64) -> bool {
        self.out(seq).is_some_and(|o| o.shot_kept)
    }

    fn out(&self, seq: u64) -> Option<&Out> {
        self.outs.iter().find(|o| o.seq == seq)
    }

    /// Draft `id` was restored into the editor: if a hide kept it while a save was out, that save no longer takes it
    /// back. One carrying pictures clears the editor as it lands if it holds nothing newer, and the next hide's draft is
    /// the one it takes back. One of `outs` leaves the editor be (saving it again makes the note twice; nothing is
    /// lost), and takes back the next hide's draft of the same text.
    fn restored_kept(&mut self, id: ulid::Ulid) {
        if let Some(a) = self.attaching.as_mut().filter(|a| a.kept.as_ref().is_some_and(|k| k.id == id)) {
            a.kept = None;
            a.away = false;
        }
        for o in self.outs.iter_mut().filter(|o| o.kept.as_ref().is_some_and(|k| k.id == id)) {
            o.kept = None;
        }
    }

    /// Save `seq` (one of `outs`) landed, `saved` with what it wrote, or failed (`None`); call it after `shot_back`,
    /// which gives the draft a hide kept meanwhile the screenshot a failed save hands back. Saved, that draft goes when it
    /// holds nothing the save didn't write (`take_back`): it never duplicates the new note. True when it stays (it holds
    /// newer text, or the save failed). Nothing when no such save was out, or no draft was kept for it.
    pub fn save_landed(&mut self, st: &AppState, seq: u64, saved: Option<Landed>) -> bool {
        let Some(at) = self.outs.iter().position(|o| o.seq == seq) else { return false };
        let Some(kept) = self.outs.remove(at).kept else { return false };
        let stays = match saved {
            Some(saved) => take_back(st, kept, saved),
            None => true,
        };
        self.refresh_drafts(st);
        stays
    }

    /// The line `n` goes, if it is the one up (the line a save that landed raised as it ran past its limit).
    pub fn clear_line(&mut self, n: &Notice) {
        if self.blocked.as_ref() == Some(n) {
            self.blocked = None;
        }
    }

    /// A keystroke or a retry: a `Blocked` line goes (a `DraftBlocked` one waits for a draft write that succeeds).
    pub fn clear_blocked(&mut self) {
        if matches!(self.blocked, Some(Notice::Blocked(_))) {
            self.blocked = None;
        }
    }

    /// A draft write succeeded: a `DraftBlocked` line goes.
    pub fn draft_ok(&mut self) {
        if matches!(self.blocked, Some(Notice::DraftBlocked(_))) {
            self.blocked = None;
        }
    }

    /// Hands a due autosave to the draft writer (`service::hand_draft_logic`), which writes it off the window's thread
    /// and reports where it landed through the panel (`Ctl::draft_written`); an inline writer (test rigs) has written it
    /// already, and that is reported here, as `flush_autosave` reports. Expires the timed notice; one waiting under a
    /// delete's line doesn't expire (its time starts once the delete is taken).
    pub fn tick(&mut self, st: &AppState, now: Instant) {
        if self.trash.is_none() && self.timed.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.timed = None;
        }
        if self.autosave_due.is_some_and(|t| now >= t) {
            self.autosave_due = None;
            if let Some(kept) = service::hand_draft_logic(st, &self.text, None, None, None) {
                self.report(&kept);
            }
        }
    }

    /// Something is scheduled (autosave, a timed notice's end, or a waiting delete's): the UI timer keeps running.
    pub fn needs_tick(&self) -> bool {
        self.autosave_due.is_some() || self.timed.is_some() || self.trash.is_some()
    }

    pub fn can_save(&self) -> bool {
        !self.text.trim().is_empty() || self.shot.is_some() || !self.pictures.is_empty()
    }

    /// Attaches `ps` after the pictures already attached.
    pub fn add_pictures(&mut self, ps: Vec<PictureSource>) {
        self.pictures.extend(ps);
    }

    /// Attaches the pictures among `files` (`attach::sort_files`); the rest are counted in a notice.
    pub fn add_files(&mut self, files: Vec<PathBuf>, now: Instant) {
        let (kept, skipped) = attach::sort_files(files);
        self.add_pictures(kept.into_iter().map(PictureSource::File).collect());
        if let Some(n) = attach::skipped_notice(skipped) {
            self.notify(n, now);
        }
    }

    /// Removes picture `i` (its chip's ×); one already gone is ignored.
    pub fn remove_picture(&mut self, i: usize) {
        if i < self.pictures.len() {
            self.pictures.remove(i);
            self.unmark_if_empty();
        }
    }

    /// An append with a note open took the screenshot and the pictures (an edit never does): they leave the box.
    pub fn taken_by_append(&mut self) {
        self.shot = None;
        self.pictures.clear();
        self.unmark_if_empty();
    }

    /// Stores the text as the current draft now, if an autosave is pending. One the drafts folder refused raises its
    /// draft line; one it took clears one.
    pub fn flush_autosave(&mut self, st: &AppState) {
        if self.autosave_due.take().is_some() {
            let kept = service::draft_autosave_logic(st, &self.text, None, None, None);
            self.report(&kept);
        }
    }

    /// Before a hide (`Ctl::release`): stores the text as the current draft now, due or not (the drafts folder may have
    /// refused the last autosave), and reports where it landed as an autosave does. True when the text is on disk, or
    /// blank (nothing to keep). The text and screenshot stay: the dismissal after the hide takes them.
    pub fn release(&mut self, st: &AppState) -> bool {
        if self.text.trim().is_empty() {
            return true;
        }
        self.autosave_due = None;
        let kept = service::draft_autosave_logic(st, &self.text, None, None, None);
        self.report(&kept);
        kept.safe()
    }

    /// Before a restore (`Ctl::restore_draft`): a restore sets the current draft aside, so the editor text must be that
    /// draft first. Writes it now, due or not (as `release` does: the drafts folder may have refused the last autosave).
    /// True when the restore may go on: the text reached the drafts folder (a draft line goes), or it is blank (nothing to
    /// keep; a pending clear runs, whatever it does). Otherwise nothing may be restored, and the line says why (a
    /// `RestoreDraft` error of the write's cause); the text stays in the editor.
    pub fn ready_to_restore(&mut self, st: &AppState) -> bool {
        if self.text.trim().is_empty() {
            self.flush_autosave(st);
            return true;
        }
        self.autosave_due = None;
        match service::draft_autosave_logic(st, &self.text, None, None, None) {
            Kept::Folder => {
                self.draft_ok();
                true
            }
            Kept::Nowhere(e) => {
                let cause = e.cause;
                self.raise(&AppError::new(Op::RestoreDraft, cause).because(e));
                false
            }
        }
    }

    /// Where the draft write of the editor text landed: on disk it clears a draft line (`draft_ok`); refused, it logs
    /// and raises it. A blank text's write is only a clear: one refused is logged, with no line raised or cleared (there
    /// is no draft to keep).
    fn report(&mut self, kept: &Kept) {
        match kept {
            Kept::Folder => self.draft_ok(),
            Kept::Nowhere(e) if self.text.trim().is_empty() => log::warn!("clearing the current draft: {e}"),
            Kept::Nowhere(e) => self.raise(e),
        }
    }

    /// Logs `e` and raises its notice, if it has one.
    fn raise(&mut self, e: &AppError) {
        log::warn!("{e}");
        if let Some(n) = e.notice() {
            self.notify(n, Instant::now());
        }
    }

    /// Sends the text (and the screenshot) to be saved as a note, on the I/O worker (`service::send_save`), and returns
    /// at once: nothing waits for it. A `Blocked` line goes first: this is its retry. Refused (an earlier write is out
    /// past its limit), the screenshot is pending again, the error's line is raised, and the text stays: it is `Err`.
    /// Sent, it is this save's number (several may be out) and its result to come, which the caller lands
    /// (`late_saved`, then `save_landed`). The text stays in the editor until the hide that follows takes it into a
    /// kept draft (`dismiss`); a finished screenshot goes with the save at once (`SaveShot::Taken`), and that hide's
    /// draft keeps it too (`Out::took`). One still being taken for this show is claimed (`claim_capture`): it is the
    /// save's alone, which waits for it on the worker (`SaveShot::Claimed`), and neither the hide nor the next show
    /// touches it. Refused, a claimed one is the show's again (`unclaim_capture`). The note it may create has this
    /// show's app context, taken now.
    ///
    /// A save carrying pictures runs on the copy thread instead (`service::run_save_on_copy_thread`): copying them may
    /// take long. Its line says `attach::ATTACHING` until it lands (`attach_landed`), and the pictures stay attached until
    /// then. It takes the pending screenshot as it goes (`SaveShot::Taken`): it may wait behind another copy, and the
    /// hide that follows (`Ctl::save`) must not drop it; that hide's draft keeps it too (`dismiss`). No save starts while
    /// one carrying pictures is out: it is refused, and the line stays.
    pub fn save(&mut self, st: &Arc<AppState>, now: DateTime<FixedOffset>) -> Result<(u64, Sent), AppError> {
        if self.attaching.is_some() {
            return Err(AppError::new(Op::SaveNote, Cause::Other).because("a save carrying pictures is still out"));
        }
        self.clear_blocked();
        let carried = self.pictures.clone();
        let claim = if self.shot.is_none() && carried.is_empty() { self.claim_capture(st) } else { None };
        let shot = match (self.shot.is_some(), &claim) {
            (true, _) => SaveShot::Taken(st.shots.take_gen(Duration::ZERO)),
            (false, Some(asked)) => SaveShot::Claimed(asked.clone()),
            (false, None) => SaveShot::None,
        };
        let taken = match &shot {
            SaveShot::Taken(Some(t)) => Some(t.clone()),
            _ => None,
        };
        let (job_st, text, pictures, ctx) = (st.clone(), self.text.clone(), carried.clone(), st.show_ctx.current());
        // A screenshot it wrote is queued for OCR where it ran, so a save that finishes late queues it too.
        let job = move || service::save_shot_in(&job_st, &text, None, shot, &pictures, ctx.as_ref(), now).inspect(|s| crate::ocrjob::queue_saved(&job_st, s));
        let sent = if carried.is_empty() { service::send_save(st, job) } else { service::run_save_on_copy_thread(st, job) };
        let sent = match sent {
            Ok(sent) => sent,
            Err(e) => {
                if let Some((s, gen)) = taken {
                    let _ = st.shots.put_back(s, gen);
                }
                if let Some(asked) = claim {
                    self.unclaim_capture(st, asked);
                }
                self.raise(&e);
                return Err(e);
            }
        };
        self.seq += 1;
        self.reopened = false; // the save has the box now
        let took = taken.map(|(s, _)| s);
        if carried.is_empty() {
            self.outs.push(Out { seq: self.seq, text: self.text.clone(), stays: true, took, shot_kept: false, kept: None });
        } else {
            self.attaching = Some(Attaching { append: false, shot: false, took, away: false, kept: None });
        }
        Ok((self.seq, sent))
    }

    /// A save claims the screenshot asked for this show that the chip doesn't show yet (`capture_asked`), when no other
    /// is attached (`Shots::claim`): it is that save's alone, its handle given back. The save waits for it on the worker;
    /// it never lands on the chip (`Ctl::start_capture`) nor is pending for another show.
    pub fn claim_capture(&mut self, st: &AppState) -> Option<Arc<Asked>> {
        if self.shot.is_some() {
            return None;
        }
        let asked = self.capturing.as_ref().filter(|(seq, _)| *seq == self.show_seq).map(|(_, a)| a.clone())?;
        if !st.shots.claim(&asked) {
            return None;
        }
        self.capturing = None;
        Some(asked)
    }

    /// The save that claimed `asked` (`claim_capture`) never went: the screenshot is this show's again. Here already,
    /// it is pending again, on the chip; still being taken, it lands on the chip as any does.
    pub fn unclaim_capture(&mut self, st: &AppState, asked: Arc<Asked>) {
        match st.shots.unclaim(&asked) {
            Some(s) => {
                self.shot = Some(ShotDto::from(&s));
                st.shots.set(s);
            }
            None => self.capturing = Some((self.show_seq, asked)),
        }
    }

    /// A screenshot for this show is asked for (`Ctl::start_capture`): until it lands (`apply_capture`), a save may
    /// claim it (`claim_capture`). The handle its capture and that save share.
    pub fn capture_asked(&mut self) -> Arc<Asked> {
        let asked = Arc::new(Asked::default());
        self.capturing = Some((self.show_seq, asked.clone()));
        asked
    }

    /// A save the editor kept the text of (carrying pictures, or one the panel stayed for: `Out::stays`) saved `text`
    /// and `pictures` (`saved`). The pictures it carried leave the editor and the draft the last hide kept for the next
    /// show (`retained`): the note has them. Pictures attached meanwhile stay. When the editor still holds that text, it
    /// is cleared as a save would clear it. When `retained` holds it, that goes (`saved_away`). Newer text stays in the
    /// editor, and is written as the current draft again (a write refused meanwhile is tried again), unless a hide kept
    /// it already. The screenshot goes with the text only when it is the one the save wrote: one taken since (the save
    /// wrote none, or this show's was taken off) stays. When a hide took what this one's own save carrying pictures
    /// carried out of the editor since it went (`away`), the editor holds a newer show's text and screenshot: they stay,
    /// and only the pictures it saved go. Either way a `Blocked` line goes: the folder answered. True when the editor's
    /// text was cleared.
    pub fn late_saved(&mut self, text: &str, pictures: &[PictureSource], saved: &service::Saved) -> bool {
        self.clear_blocked();
        self.saved_away(text, pictures);
        if self.attaching.as_ref().is_some_and(|a| a.away) {
            self.drop_from_box(pictures);
            return false;
        }
        let its_shot = saved.shot && !self.shot_dropped;
        if self.text == text {
            let shot = self.shot.take();
            self.cleared_by_save(pictures);
            if !its_shot {
                self.shot = shot;
            }
            return true;
        }
        if its_shot {
            self.shot = None;
        }
        self.drop_from_box(pictures);
        if self.retained.is_none() && !self.text.trim().is_empty() {
            self.autosave_due = Some(Instant::now());
        }
        false
    }

    /// A save of `text` and `pictures` landed: the draft the last hide kept for the next show (`retained`) loses what the
    /// note has. Holding that text and no other picture, it goes, with its line, so the saved text never comes back as
    /// a draft; one that still holds pictures attached meanwhile stays for them, without the text. The editor is left
    /// be: a save whose text a hide took into a kept draft calls only this (what the editor holds since is newer, or a
    /// restore of that draft).
    pub fn saved_away(&mut self, text: &str, pictures: &[PictureSource]) {
        if let Some(r) = self.retained.as_mut() {
            drop_saved(&mut r.pictures, pictures);
        }
        if let Some(r) = self.retained.take_if(|r| r.text == text && r.pictures.is_empty()) {
            if self.blocked.as_ref() == Some(&r.line) {
                self.blocked = None;
            }
        } else if let Some(r) = self.retained.as_mut().filter(|r| r.text == text) {
            r.text.clear();
        }
    }

    /// The editor's text and screenshot were saved, with the `saved` pictures: they go (pictures attached since stay),
    /// with a pending autosave (it would resurrect the saved text as a draft) and a draft line (there is no draft left to
    /// keep).
    fn cleared_by_save(&mut self, saved: &[PictureSource]) {
        self.draft_ok();
        self.autosave_due = None;
        self.text.clear();
        self.shot = None;
        self.drop_from_box(saved);
    }

    /// Takes the `saved` pictures out of the box (`drop_saved`): the box emptied holds no reopened draft any more.
    fn drop_from_box(&mut self, saved: &[PictureSource]) {
        drop_saved(&mut self.pictures, saved);
        self.unmark_if_empty();
    }

    /// Another save wrote `saved` pictures into a note (an append, or a save that finished while a note was on top):
    /// they leave the editor and the draft kept for the next show, so they are never attached again. Pictures attached
    /// since stay.
    pub fn drop_saved_pictures(&mut self, saved: &[PictureSource]) {
        self.drop_from_box(saved);
        if let Some(r) = self.retained.as_mut() {
            drop_saved(&mut r.pictures, saved);
        }
    }

    /// Esc/hide: keeps the text (and screenshot and pictures) as a dismissed draft, flushing any pending autosave.
    /// Never a note. While the editor still holds what this one's own save carried (one carrying pictures, or one of
    /// `outs` whose text it holds), its screenshot is the one that save took as it went: the draft keeps it too, so it
    /// outlives a failure or a quit, and that save's failure hands back a copy (`Out::shot_kept`). When the drafts
    /// folder took the draft, the editor is cleared, and so is a draft line (the caller shows `DRAFT_KEPT` for an
    /// entry, unless it is `kept_for_its_save`); while a save is out, an entry is remembered for it to take back once
    /// it saved what the entry holds (`attach_landed`, `save_landed`), or, failed, to give back the screenshot it held
    /// (`shot_back`): for one carrying pictures, an entry without a screenshot or with only the one it carries; for one
    /// of `outs`, one with that save's text, without a screenshot or with only the one it took, and its text is no
    /// longer the editor's (`Out::stays`). Otherwise the text stays in `text`, and with the screenshot, the pictures
    /// and the draft line, in `retained`, for the next show. An entry the folder took logs the trace event `draft-kept`
    /// with its id.
    pub fn dismiss(&mut self, st: &AppState) -> Dismissed {
        self.autosave_due = None; // the final text below replaces it
        let attached = self.attaching.as_ref().filter(|a| !a.away).and_then(|a| a.took.clone());
        let took = attached.clone().or_else(|| self.outs.iter().filter(|o| o.stays && o.text == self.text).find_map(|o| o.took.clone()));
        // No waiting: an unfinished capture is simply dropped.
        let shot = if self.shot.is_some() { st.shots.take(Duration::ZERO).or_else(|| took.clone()) } else { None };
        let png = shot.as_ref().map(|s| &s.png[..]);
        let d = service::dismiss_logic(st, Some(&self.text), None, None, None, png, &self.pictures, chrono::Local::now().fixed_offset());
        self.refresh_drafts(st);
        // Whether `t` is the screenshot this hide keeps.
        let kept_shot = |t: &Option<PendingShot>| shot.as_ref().zip(t.as_ref()).is_some_and(|(s, t)| *s.png == *t.png);
        for o in self.outs.iter_mut().filter(|o| kept_shot(&o.took)) {
            o.shot_kept = true;
        }
        match &d.kept {
            Kept::Folder => {
                if let Some(id) = d.entry {
                    // The smoke run waits on it.
                    crate::trace::log_with("draft-kept", || serde_json::json!({ "id": id.to_string() }));
                    let kept = || Some(HideKept { id, text: self.text.clone(), pictures: self.pictures.clone(), shot: shot.is_some() });
                    let text = &self.text;
                    if let Some(a) = self.attaching.as_mut().filter(|a| a.kept.is_none() && (shot.is_none() || kept_shot(&attached))) {
                        a.kept = kept();
                    } else if let Some(o) = self.outs.iter_mut().find(|o| o.kept.is_none() && o.text == *text && (shot.is_none() || kept_shot(&o.took))) {
                        o.kept = kept();
                    }
                }
                if let Some(a) = self.attaching.as_mut().filter(|a| !a.append) {
                    a.away = true;
                }
                for o in self.outs.iter_mut().filter(|o| o.text == self.text) {
                    o.stays = false;
                }
                self.draft_ok(); // the draft is on disk: its line is over
                self.text.clear();
                self.shot = None;
                self.pictures.clear();
                self.retained = None;
                self.reopened = false;
            }
            Kept::Nowhere(e) => {
                log::warn!("{e}");
                let line = d.kept.notice().unwrap_or_else(|| Notice::DraftBlocked(e.message()));
                self.retained = Some(Retained { text: self.text.clone(), shot, pictures: self.pictures.clone(), line });
            }
        }
        d
    }

    /// Takes the newest dismissed draft into a blank editor (⌘Z on blank, the ↺ button).
    pub fn restore_last_draft(&mut self, st: &AppState) -> bool {
        self.restore_draft(st, None)
    }

    /// Takes dismissed draft `id` (the newest when `None`) into a blank editor: it is the current draft before its entry
    /// goes (`service::take_draft_logic`), and its pictures join any attached. A current draft the restore set aside can
    /// only be one a blank editor left behind (a clear that failed, or drafts waiting in memory): it stays in the list.
    /// The box holds a reopened draft now (`discardable`).
    pub fn restore_draft(&mut self, st: &AppState, id: Option<&str>) -> bool {
        if !self.text.trim().is_empty() {
            self.notify(Notice::Blocked("Editor isn't empty · clear it to restore".into()), Instant::now());
            return false;
        }
        let id = match id {
            Some(id) => id.to_string(),
            None => match service::list_drafts_logic(st).ok().and_then(|v| v.into_iter().next()) {
                Some(newest) => newest.id,
                None => return false,
            },
        };
        let Ok(id) = ulid::Ulid::from_string(&id) else { return false };
        let taken = service::take_draft_logic(st, id, chrono::Local::now().fixed_offset());
        self.refresh_drafts(st);
        match taken {
            Ok(Some(d)) => {
                self.restored_kept(id);
                self.on_edit(&d.text, Instant::now()); // the restored text is the current draft again
                self.shot = d.screenshot;
                self.pictures.extend(d.pictures);
                self.reopened = true;
                self.unmark_if_empty(); // a draft that brought nothing back (its screenshot unreadable)
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.raise(&e);
                false
            }
        }
    }

    /// Attaches a screenshot, or removes the attached one. Captures synchronously: the app calls
    /// `service::capture_logic` off the main thread and hands the result to `apply_capture` instead.
    pub fn toggle_shot(&mut self, st: &AppState, now: DateTime<FixedOffset>) {
        if self.shot.take().is_some() {
            st.shots.clear();
            self.shot_dropped = true;
            self.unmark_if_empty();
        } else {
            self.apply_capture(self.show_seq, service::capture_logic(st, false, now), Instant::now());
        }
    }

    /// Fresh-show counter: a capture started in an earlier show must not attach to this one.
    pub fn show_seq(&self) -> u64 {
        self.show_seq
    }

    /// A capture finished: its screenshot attaches, or its failure raises a degraded notice (none for a capture the
    /// hide discarded, nor for Screen Recording turned off once that was said this session).
    pub fn apply_capture(&mut self, seq: u64, r: Result<ShotDto, CaptureError>, now: Instant) {
        if self.capturing.as_ref().is_some_and(|(s, _)| *s == seq) {
            self.capturing = None;
        }
        if seq != self.show_seq {
            return;
        }
        match r {
            Ok(s) => self.shot = Some(s),
            Err(CaptureError::Revoked) if self.revoke_told => {}
            Err(e) => {
                if let Some(n) = capture_notice(&e) {
                    log::warn!("screenshot failed: {e:?}");
                    self.revoke_told |= e == CaptureError::Revoked;
                    self.notify(n, now);
                }
            }
        }
    }

    /// Auto-screenshot is on and nothing is attached: a capture should be taken as 📷 would.
    pub fn auto_shot_wanted(&self) -> bool {
        self.auto_shot && self.shot.is_none()
    }

    /// The ⋯ menu's Auto-screenshot item; returns the new state.
    pub fn toggle_auto_shot(&mut self) -> bool {
        self.auto_shot = !self.auto_shot;
        self.auto_shot
    }

    /// A new panel opens blank, holding no reopened draft, unless the drafts folder refused the last hide's dismissal
    /// (`retained`): then its text, screenshot and pictures come back (`bring_back`), a reopened draft still. A timed
    /// notice from the last show is over; a blocked line stays until its own clearing event, so one raised while the
    /// panel was hidden is seen now.
    pub fn reset_for_show(&mut self, st: &AppState) {
        self.show_seq += 1;
        self.shot_dropped = false;
        self.auto_shot = st.settings.get().screenshot_default;
        self.timed = None;
        self.autosave_due = None;
        match self.retained.take() {
            Some(r) => self.bring_back(st, r),
            None => {
                self.text.clear();
                self.shot = None;
                self.pictures.clear();
                self.reopened = false;
            }
        }
        self.refresh_drafts(st);
    }

    /// Puts a retained draft back: the text in the editor, the screenshot pending again, the pictures attached, and its
    /// line raised again. The text is the current draft again at once; where that write landed decides the line, as for
    /// any autosave.
    fn bring_back(&mut self, st: &AppState, r: Retained) {
        self.text = r.text;
        self.shot = r.shot.as_ref().map(ShotDto::from);
        self.pictures = r.pictures;
        if let Some(s) = r.shot {
            st.shots.set(s);
        }
        self.notify(r.line, Instant::now());
        let kept = service::draft_autosave_logic(st, &self.text, None, None, None);
        self.report(&kept);
    }

    /// A save that failed late hands back the screenshot it took (`AppError::take_shot`): the show it was taken in had
    /// ended, so the hide kept the text without it. It goes with that text: onto `kept`, the dismissed draft kept of
    /// what the save carries (`kept_of`, or a note save's), which a restore then brings back with it; or into the draft
    /// kept for the next show (`retained`). Else, while a show is live (`live`) with nothing attached (and the
    /// screenshot wasn't taken off it), it is pending again. False when none takes it.
    pub fn shot_back(&mut self, st: &AppState, shot: PendingShot, live: bool, kept: Option<ulid::Ulid>) -> bool {
        if let Some(id) = kept {
            match st.drafts.attach_screenshot(id, &shot.png[..]) {
                Ok(true) => return true,
                Ok(false) => log::warn!("the draft {id} is gone or has a screenshot: the one a failed save handed back can't join it"),
                Err(e) => log::warn!("the draft {id} stays without the screenshot a failed save handed back: {e}"),
            }
        }
        if let Some(r) = self.retained.as_mut().filter(|r| r.shot.is_none()) {
            r.shot = Some(shot);
            return true;
        }
        if live && self.shot.is_none() && !self.shot_dropped {
            self.shot = Some(ShotDto::from(&shot));
            st.shots.set(shot);
            return true;
        }
        false
    }

    /// Lists the drafts for the ↺ button.
    pub fn refresh_drafts(&mut self, st: &AppState) {
        let listed = service::list_drafts_logic(st).unwrap_or_default();
        self.has_drafts = !listed.is_empty();
        self.has_new_note_drafts = listed.iter().any(|d| d.target.is_none());
    }

    /// ↺ and the ⋯ menu's Restore draft have a draft to bring back: one listed (`has_drafts`), or the one a discard
    /// waiting for its Undo parked (Restore draft on an empty box is that Undo, as ⌘Z there is: `Ctl::restore_draft`).
    pub fn can_restore(&self) -> bool {
        self.has_drafts || self.discard_waits()
    }

    /// `can_restore` for a new note's draft alone (`has_new_note_drafts`), or the discard's.
    pub fn can_restore_new_note(&self) -> bool {
        self.has_new_note_drafts || self.discard_waits()
    }

    /// A discard waits for its Undo: its parked entry is what a restore brings back first.
    fn discard_waits(&self) -> bool {
        matches!(self.trash, Some(PanelTrash { what: Pending::Draft { .. }, .. }))
    }
}

/// Takes out of `pictures` one of each picture in `saved` (pictures a save wrote into a note).
pub fn drop_saved(pictures: &mut Vec<PictureSource>, saved: &[PictureSource]) {
    for p in saved {
        if let Some(i) = pictures.iter().position(|q| q == p) {
            pictures.remove(i);
        }
    }
}

/// Wraps bytes `start..end` of `text` in `marker` (⌘B `**`, ⌘I `*`). Returns the new text and the
/// selection to restore: around the same characters, or between an empty pair of markers.
pub fn wrap_selection(text: &str, start: usize, end: usize, marker: &str) -> (String, usize, usize) {
    let (a, b) = (start.min(end).min(text.len()), start.max(end).min(text.len()));
    let (a, b) = (floor_boundary(text, a), floor_boundary(text, b));
    let m = marker.len();
    let out = format!("{}{marker}{}{marker}{}", &text[..a], &text[a..b], &text[b..]);
    (out, a + m, b + m)
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::fakes::FakeCapture;
    use crate::service::Saved;
    use notrino_core::Settings;

    fn state() -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        (d, st)
    }

    fn now() -> DateTime<FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    /// The save `r` sent, waited for (nothing holds the worker in these tests, or the hold went first).
    fn done(r: Result<(u64, Sent), AppError>) -> Result<Saved, AppError> {
        r?.1.wait()
    }

    /// Sends `c`'s save (no pictures), and hides as `Ctl::save` does: the text the current draft (`release`), then a
    /// kept draft (`dismiss`). Waits for the save and lands it as the app does (`Ctl::late_saved`). What it saved.
    fn save_and_hide(c: &mut Compose, st: &Arc<AppState>) -> Result<Saved, AppError> {
        let text = c.text.clone();
        let (seq, sent) = c.save(st, now())?;
        assert!(c.release(st));
        c.dismiss(st);
        let r = sent.wait();
        if r.is_ok() {
            c.saved_away(&text, &[]);
        }
        c.save_landed(st, seq, r.as_ref().ok().map(|s| (text.as_str(), &[][..], s.shot)));
        r
    }

    /// Saves `c`, which carries pictures: on the copy thread, so the save is late, and what it saved is taken in once it
    /// lands, as the app does (`Ctl::late_saved`).
    fn save_landed(c: &mut Compose, st: &Arc<AppState>) -> Saved {
        let (text, pictures) = (c.text.clone(), c.pictures.clone());
        let (_, late) = c.save(st, now()).expect("sent");
        let saved = late.wait().unwrap();
        c.attach_landed(st, Some((&text, &pictures, saved.shot)));
        c.late_saved(&text, &pictures, &saved);
        saved
    }

    /// The autosaved current draft file, if any.
    fn current_draft(st: &AppState) -> Option<String> {
        std::fs::read_to_string(st.drafts_dir().join("draft.md")).ok()
    }

    fn md_count(root: &std::path::Path) -> usize {
        fn walk(p: &std::path::Path, n: &mut usize) {
            for e in std::fs::read_dir(p).unwrap().flatten() {
                let p = e.path();
                if p.file_name().is_some_and(|f| f == notrino_core::hidden::DIR) {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, n);
                } else if p.extension().is_some_and(|x| x == "md") {
                    *n += 1;
                }
            }
        }
        let mut n = 0;
        walk(root, &mut n);
        n
    }

    /// ⌘↩ sends the save and the hide takes the text into a kept draft; once it lands, the note has it and the draft
    /// goes.
    #[test]
    fn save_creates_note_and_clears_text() {
        let (d, st) = state();
        let st = Arc::new(st);
        let mut c = Compose::default();
        c.on_edit("hello world", Instant::now());
        let r = save_and_hide(&mut c, &st).unwrap();
        assert_eq!(service::save_toast(&r.result), Notice::Saved);
        assert_eq!(md_count(d.path()), 1);
        assert_eq!(c.text, "");
        // The pending autosave must not resurrect the saved text as a draft.
        c.tick(&st, Instant::now() + Duration::from_secs(1));
        assert!(current_draft(&st).is_none());
        assert!(service::list_drafts_logic(&st).unwrap().is_empty(), "the save took its draft back");
        assert!(c.line().is_none(), "the save's notice goes to the icon, not the footer");
    }

    /// A save refused (an earlier write is out past its limit) keeps the text and raises its line; nothing is sent.
    #[test]
    fn save_error_keeps_text() {
        let (_d, mut st) = state();
        st.timeouts.save = Duration::from_millis(20);
        let st = Arc::new(st);
        let hold = st.io.hold();
        let earlier = service::send_save(&st, || Ok::<(), AppError>(()));
        std::thread::sleep(Duration::from_millis(30));
        let mut c = Compose::default();
        c.on_edit("keep me", Instant::now());
        assert!(c.save(&st, now()).is_err());
        assert_eq!(c.text, "keep me");
        assert_eq!(c.line(), Some("Notes folder isn't responding · text kept here"));
        assert!(c.line_is_error());
        drop((hold, earlier));
    }

    #[test]
    fn esc_never_writes_note_file() {
        let (d, st) = state();
        let mut c = Compose::default();
        c.on_edit("keep me out of the notes", Instant::now());
        c.dismiss(&st);
        assert_eq!(md_count(d.path()), 0);
    }

    #[test]
    fn esc_flushes_pending_autosave_into_draft() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.on_edit("abc", t0);
        c.tick(&st, t0 + Duration::from_millis(100)); // not due yet
        assert!(current_draft(&st).is_none());
        c.dismiss(&st);
        let ds = service::list_drafts_logic(&st).unwrap();
        assert!(ds.iter().any(|d| d.text.trim() == "abc"), "{ds:?}");
        assert!(!c.needs_tick());
    }

    #[test]
    fn autosave_runs_when_due() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.on_edit("abc", t0);
        assert!(c.needs_tick());
        c.tick(&st, t0 + AUTOSAVE_DELAY);
        assert!(current_draft(&st).unwrap().contains("abc"));
        assert!(!c.needs_tick());
    }

    #[test]
    fn cmd_z_restores_last_dismissed_draft() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.on_edit("lost thought", Instant::now());
        c.dismiss(&st);
        c.reset_for_show(&st);
        assert!(c.restore_last_draft(&st));
        assert_eq!(c.text.trim(), "lost thought");
        assert!(!c.has_drafts, "the draft was taken");
        assert!(!c.restore_last_draft(&st), "nothing left");
    }

    #[test]
    fn restore_refuses_over_existing_text() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.on_edit("one", Instant::now());
        c.dismiss(&st);
        c.reset_for_show(&st);
        c.on_edit("typing", Instant::now());
        assert!(!c.restore_last_draft(&st));
        assert_eq!(c.text, "typing");
        assert!(c.has_drafts);
        assert_eq!(c.line(), Some("Editor isn't empty · clear it to restore"));
        assert!(c.line_is_error());
    }

    #[test]
    fn new_show_is_blank() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.on_edit("something", Instant::now());
        c.dismiss(&st);
        c.reset_for_show(&st);
        assert_eq!(c.text, "");
        assert!(c.shot.is_none() && c.line().is_none());
    }

    #[test]
    fn undo_button_visible_only_with_drafts() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.reset_for_show(&st);
        assert!(!c.has_drafts);
        c.on_edit("x", Instant::now());
        c.dismiss(&st);
        assert!(c.has_drafts);
        c.reset_for_show(&st);
        assert!(c.has_drafts);
    }

    #[test]
    fn shot_toggle_attaches_and_removes() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        let mut c = Compose::default();
        c.toggle_shot(&st, now());
        assert!(c.shot.is_some());
        c.toggle_shot(&st, now());
        assert!(c.shot.is_none());
        assert!(st.shots.take(Duration::ZERO).is_none());
    }

    #[test]
    fn save_with_shot_attaches_it() {
        let (d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        let st = Arc::new(st);
        let mut c = Compose::default();
        c.toggle_shot(&st, now());
        c.on_edit("with picture", Instant::now());
        let r = save_and_hide(&mut c, &st).unwrap();
        assert!(r.result.note.has_attachments);
        assert!(c.shot.is_none());
        assert_eq!(md_count(d.path()), 1);
    }

    /// A file `name` holding `bytes` in `dir` (somewhere outside the notes folder), as a picture to attach.
    fn picture(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PictureSource {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        PictureSource::File(p)
    }

    fn pasted(bytes: &[u8]) -> PictureSource {
        PictureSource::Pasted { bytes: Arc::new(bytes.to_vec()), ext: "png".into() }
    }

    /// The saved note's text and its `.assets` folder's name, as its lines name it.
    fn saved_note(st: &AppState, rel: &std::path::Path) -> (String, String) {
        let text = std::fs::read_to_string(st.store.root().join(rel)).unwrap();
        (text, format!("{}.assets", rel.file_stem().unwrap().to_string_lossy()))
    }

    #[test]
    fn pictures_make_a_note_saveable() {
        let (d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let mut c = Compose::default();
        assert!(!c.can_save());
        c.add_pictures(vec![picture(&src, "a.heic", b"heic")]);
        assert!(c.can_save(), "a picture alone is content");
        let r = save_landed(&mut c, &st);
        let (text, assets) = saved_note(&st, &r.rel);
        assert!(text.trim_end().ends_with(&format!("![]({assets}/a.heic)")), "{text}");
        assert_eq!(md_count(d.path()), 1);
    }

    #[test]
    fn saving_copies_pictures_and_puts_their_lines_at_the_end() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let (a, b) = (picture(&src, "a.heic", b"heic bytes"), picture(&src, "b.jpg", b"jpeg bytes"));
        let mut c = Compose::default();
        c.on_edit("hi", Instant::now());
        c.add_pictures(vec![a, b]);
        let r = save_landed(&mut c, &st);
        let (text, assets) = saved_note(&st, &r.rel);
        assert!(text.trim_end().ends_with(&format!("hi\n\n![]({assets}/a.heic)\n![]({assets}/b.jpg)")), "{text}");
        let folder = st.store.root().join(r.rel.parent().unwrap()).join(&assets);
        assert_eq!(std::fs::read(folder.join("a.heic")).unwrap(), b"heic bytes");
        assert_eq!(std::fs::read(folder.join("b.jpg")).unwrap(), b"jpeg bytes");
        assert!(c.pictures.is_empty() && c.text.is_empty(), "the save took them");
        assert_eq!(std::fs::read(src.path().join("a.heic")).unwrap(), b"heic bytes", "the source is untouched");
        assert_eq!(std::fs::read(src.path().join("b.jpg")).unwrap(), b"jpeg bytes");
        assert_eq!(c.line(), None, "every picture went in: nothing to say");
    }

    #[test]
    fn a_picture_gone_by_save_is_skipped_with_a_notice() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let mut c = Compose::default();
        c.on_edit("hi", Instant::now());
        c.add_pictures(vec![picture(&src, "a.heic", b"heic"), picture(&src, "b.jpg", b"jpeg")]);
        std::fs::remove_file(src.path().join("a.heic")).unwrap();
        let r = save_landed(&mut c, &st);
        assert_eq!(r.pictures_failed, [("a.heic".to_string(), std::io::ErrorKind::NotFound)]);
        let (text, assets) = saved_note(&st, &r.rel);
        assert!(text.trim_end().ends_with(&format!("hi\n\n![]({assets}/b.jpg)")), "{text}");
        assert!(!text.contains("a.heic"), "{text}");
        assert!(c.pictures.is_empty(), "neither is attached again");
    }

    #[test]
    fn removing_a_chip_drops_that_picture() {
        let src = tempfile::tempdir().unwrap();
        let (a, b, p) = (picture(&src, "a.heic", b"a"), picture(&src, "b.jpg", b"b"), pasted(b"p"));
        let mut c = Compose::default();
        c.add_pictures(vec![a.clone(), b]);
        c.add_pictures(vec![p.clone()]);
        c.remove_picture(1);
        assert_eq!(c.pictures, [a.clone(), p.clone()]);
        c.remove_picture(7); // a chip already gone
        assert_eq!(c.pictures, [a, p]);
        c.remove_picture(0);
        c.remove_picture(0);
        assert!(c.pictures.is_empty() && !c.can_save());
    }

    #[test]
    fn adding_files_keeps_pictures_and_counts_the_rest() {
        let src = tempfile::tempdir().unwrap();
        let PictureSource::File(png) = picture(&src, "shot.png", b"png") else { unreachable!() };
        let PictureSource::File(pdf) = picture(&src, "paper.pdf", b"pdf") else { unreachable!() };
        let mut c = Compose::default();
        c.add_files(vec![png.clone(), pdf], Instant::now());
        assert_eq!(c.pictures, [PictureSource::File(png)]);
        assert_eq!(c.line(), Some("Didn't attach 1 file · it isn't a picture"));
        assert!(!c.line_is_error());
    }

    #[test]
    fn dismissed_pictures_come_back_with_the_draft() {
        let (_d, st) = state();
        let src = tempfile::tempdir().unwrap();
        let pictures = vec![picture(&src, "a.heic", b"heic"), pasted(b"pasted png")];
        let mut c = Compose::default();
        c.on_edit("with pictures", Instant::now());
        c.add_pictures(pictures.clone());
        assert!(matches!(c.dismiss(&st).kept, Kept::Folder));
        assert!(c.pictures.is_empty(), "kept with the draft");
        c.reset_for_show(&st);
        assert!(c.pictures.is_empty());
        assert!(c.restore_last_draft(&st));
        assert_eq!(c.text.trim(), "with pictures");
        assert_eq!(c.pictures, pictures);
    }

    /// A draft the folder kept with an entry logs `draft-kept` with that entry's id.
    #[test]
    fn a_kept_draft_writes_draft_kept() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.on_edit("a draft kept for the trace", Instant::now());
        let d = c.dismiss(&st);
        assert!(matches!(d.kept, Kept::Folder));
        let id = d.entry.expect("an entry").to_string();
        let logged = crate::trace::take_logged();
        assert_eq!(logged.iter().filter(|e| e["ev"] == "draft-kept" && e["id"] == id.as_str()).count(), 1);
    }

    #[test]
    fn a_draft_of_only_pictures_is_kept() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.add_pictures(vec![pasted(b"pasted png")]);
        assert!(c.dismiss(&st).entry.is_some(), "kept, as one with only a screenshot is");
        c.reset_for_show(&st);
        assert!(c.restore_last_draft(&st));
        assert_eq!(c.pictures, [pasted(b"pasted png")]);
    }

    #[test]
    fn appending_puts_pictures_after_the_appended_text() {
        let (_d, st) = state();
        let src = tempfile::tempdir().unwrap();
        let first = service::save_logic(&st, "first", None, false, &[], now()).unwrap();
        let target = service::NoteRefDto { id: first.result.note.id.clone(), rel_path: first.result.note.rel_path.clone() };
        let pictures = [picture(&src, "a.heic", b"heic"), pasted(b"pasted png")];
        let r = service::save_logic(&st, "more", Some(&target), false, &pictures, now()).unwrap();
        assert_eq!(r.result.kind, service::SaveKind::Appended);
        let (text, assets) = saved_note(&st, &r.rel);
        assert!(text.contains("first"), "{text}");
        assert!(text.trim_end().ends_with(&format!("more\n\n![]({assets}/a.heic)\n![]({assets}/pasted-1-{}.png)", &blake3::hash(b"pasted png").to_hex()[..6])), "{text}");
    }

    #[test]
    fn discarding_a_draft_leaves_no_assets_folder() {
        let (d, st) = state();
        let src = tempfile::tempdir().unwrap();
        let mut c = Compose::default();
        c.on_edit("never saved", Instant::now());
        c.add_pictures(vec![picture(&src, "a.heic", b"heic"), pasted(b"pasted png")]);
        let id = c.dismiss(&st).entry.expect("kept");
        service::discard_draft_logic(&st, id);
        assert!(service::list_drafts_logic(&st).unwrap().is_empty());
        fn walk(p: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(p).unwrap().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.ends_with(".assets") || name.starts_with("pasted") || name.ends_with(".heic") {
                    found.push(e.path());
                }
                if e.path().is_dir() {
                    walk(&e.path(), found);
                }
            }
        }
        let mut found = Vec::new();
        walk(d.path(), &mut found);
        assert!(found.is_empty(), "nothing of the pictures is left in the notes folder: {found:?}");
        assert_eq!(md_count(d.path()), 0);
        assert!(src.path().join("a.heic").is_file(), "the source is untouched");
    }

    /// A save that took the screenshot is out with the panel staying (the drafts folder refused the text at ⌘↩); the
    /// user types on, then it lands. The chip goes with the screenshot it saved, so the next save neither asks for one
    /// nor says it dropped one.
    #[test]
    fn a_late_save_that_took_the_screenshot_drops_its_chip() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        let st = Arc::new(st);
        let mut c = Compose::default();
        c.toggle_shot(&st, now());
        c.on_edit("a", Instant::now());
        let hold = st.io.hold();
        let (seq, late) = c.save(&st, now()).expect("sent");
        assert!(st.shots.take(Duration::ZERO).is_none(), "the save took it as it went");
        c.on_edit("ab", Instant::now());
        drop(hold);
        let saved = late.wait().unwrap();
        assert!(saved.result.note.has_attachments);
        assert!(!c.late_saved("a", &[], &saved));
        c.save_landed(&st, seq, Some(("a", &[], saved.shot)));
        assert_eq!(c.text, "ab");
        assert!(c.shot.is_none(), "the note has it");
        assert!(!done(c.save(&st, now())).unwrap().result.screenshot_dropped);
    }

    /// A screenshot still being taken (slow here) when the save goes is claimed: the save waits for it on the worker, and
    /// it is the save's alone: never pending (the next show's screenshots are its own), and the note has it.
    #[test]
    fn a_save_claims_a_screenshot_still_being_taken() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture { delay: Duration::from_millis(100), ..FakeCapture::granted() });
        let st = Arc::new(st);
        let mut c = Compose::default();
        c.reset_for_show(&st);
        c.on_edit("a", Instant::now());
        let asked = c.capture_asked();
        let (a, shots) = (asked.clone(), st.clone());
        let capture = std::thread::spawn(move || service::capture_asked_logic(&shots, &a, false, now()));
        std::thread::sleep(Duration::from_millis(20)); // under way
        let hold = st.io.hold();
        let (_, late) = c.save(&st, now()).expect("sent");
        assert!(asked.claimed());
        assert!(capture.join().unwrap().is_ok());
        assert!(st.shots.take(Duration::ZERO).is_none(), "never pending");
        drop(hold);
        let saved = late.wait().unwrap();
        assert!(saved.shot && !saved.result.screenshot_dropped);
    }

    /// A save that claimed a screenshot still being taken is refused (an earlier write is out past its limit): the
    /// screenshot is the show's again, on the chip once taken.
    #[test]
    fn a_refused_save_gives_its_claimed_screenshot_back_to_the_show() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        st.timeouts.save = Duration::from_millis(20);
        let st = Arc::new(st);
        let hold = st.io.hold();
        let earlier = service::send_save(&st, || Ok::<(), AppError>(()));
        std::thread::sleep(Duration::from_millis(30));
        let mut c = Compose::default();
        c.reset_for_show(&st);
        c.on_edit("a", Instant::now());
        let asked = c.capture_asked();
        assert!(service::capture_asked_logic(&st, &asked, false, now()).is_ok(), "taken, not on the chip yet");
        assert!(c.save(&st, now()).is_err());
        assert!(!asked.claimed());
        assert!(c.shot.is_some(), "on the chip");
        assert!(st.shots.take(Duration::ZERO).is_some(), "pending again: a save attaches it");
        drop((hold, earlier));
    }

    /// A save carrying a picture is out (its copy is slow); the user adds another, takes a screenshot and types on, then
    /// it lands. The picture it saved leaves the editor, as a screenshot it saved would; what came meanwhile stays.
    #[test]
    fn a_late_save_drops_the_pictures_it_saved() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let a = picture(&src, "a.heic", b"heic");
        let mut c = Compose::default();
        c.add_pictures(vec![a.clone()]);
        c.on_edit("a", Instant::now());
        let go = attach::hold_copy_thread(&st);
        let (_, late) = c.save(&st, now()).expect("sent");
        c.add_pictures(vec![pasted(b"later")]);
        c.toggle_shot(&st, now());
        c.on_edit("ab", Instant::now());
        drop(go);
        let saved = late.wait().unwrap();
        c.attach_landed(&st, Some(("a", std::slice::from_ref(&a), saved.shot)));
        assert!(!c.late_saved("a", &[a], &saved));
        assert_eq!(c.pictures, [pasted(b"later")]);
        assert!(c.shot.is_some(), "the save had no screenshot: the one taken meanwhile stays");
    }

    /// A save carrying P is out; Q is pasted meanwhile, the text left as it was; then the save lands. The text goes, as
    /// for any save, and so does P (the note has it); Q stays attached.
    #[test]
    fn a_late_save_keeps_pictures_attached_while_it_was_out() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let p = picture(&src, "p.heic", b"heic");
        let mut c = Compose::default();
        c.on_edit("a", Instant::now());
        c.add_pictures(vec![p.clone()]);
        let go = attach::hold_copy_thread(&st);
        let (_, late) = c.save(&st, now()).expect("sent");
        c.add_pictures(vec![pasted(b"q")]);
        drop(go);
        let saved = late.wait().unwrap();
        c.attach_landed(&st, Some(("a", std::slice::from_ref(&p), saved.shot)));
        assert!(c.late_saved("a", &[p], &saved));
        assert_eq!(c.text, "");
        assert_eq!(c.pictures, [pasted(b"q")]);
    }

    /// As above, with Esc between while the drafts folder refuses the draft: the hide kept "a" with P and Q for the next
    /// show. When the save lands, that draft stays for Q, without the saved text and P; the next show has Q alone.
    #[test]
    fn a_late_save_after_a_hide_keeps_pictures_attached_while_it_was_out() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let p = picture(&src, "p.heic", b"heic");
        let mut c = Compose::default();
        c.reset_for_show(&st);
        c.on_edit("a", Instant::now());
        c.add_pictures(vec![p.clone()]);
        let go = attach::hold_copy_thread(&st);
        let (_, late) = c.save(&st, now()).expect("sent");
        c.add_pictures(vec![pasted(b"q")]);
        st.refuse_drafts();
        assert!(matches!(c.dismiss(&st).kept, Kept::Nowhere(_)));
        assert_eq!(c.retained.as_ref().unwrap().pictures, [p.clone(), pasted(b"q")]);
        st.allow_drafts();
        drop(go);
        let saved = late.wait().unwrap();
        c.attach_landed(&st, Some(("a", std::slice::from_ref(&p), saved.shot)));
        c.late_saved("a", &[p], &saved);
        let kept = c.retained.as_ref().expect("kept for Q");
        assert_eq!((kept.text.as_str(), kept.pictures.as_slice()), ("", &[pasted(b"q")][..]));
        c.reset_for_show(&st);
        assert_eq!((c.text.as_str(), c.pictures.as_slice()), ("", &[pasted(b"q")][..]));
    }

    /// A save carrying a picture runs on the copy thread (held here, as a large file's copy would hold it) and nothing
    /// waits for it: it is late at once, its line says the pictures are being attached (never that the notes folder
    /// isn't responding), and the notes folder goes on answering. No other save starts until it lands, which clears the
    /// editor and the line.
    #[test]
    fn a_save_carrying_pictures_waits_for_nothing_and_holds_other_saves_back() {
        let (d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let p = picture(&src, "a.heic", b"heic");
        let mut c = Compose::default();
        c.on_edit("a", Instant::now());
        c.add_pictures(vec![p.clone()]);
        let go = attach::hold_copy_thread(&st);
        let (_, late) = c.save(&st, now()).expect("sent: nothing waited for its copy");
        assert_eq!((c.line(), c.line_is_error()), (Some(crate::attach::ATTACHING), false));
        assert!(!st.io.stalled(), "the notes folder answers");
        assert!(matches!(service::draft_autosave_logic(&st, "a", None, None, None), Kept::Folder), "drafts reach it");
        c.notify(Notice::Blocked("a line from before".into()), Instant::now());
        assert_eq!(c.line(), Some(crate::attach::ATTACHING), "over a blocked line");
        assert!(c.save(&st, now()).is_err(), "no other save starts");
        assert_eq!(c.line(), Some(crate::attach::ATTACHING));
        drop(go);
        let saved = late.wait().unwrap();
        c.attach_landed(&st, Some(("a", std::slice::from_ref(&p), saved.shot)));
        assert!(c.late_saved("a", &[p], &saved));
        assert_eq!((c.text.as_str(), c.pictures.len(), c.line()), ("", 0, None));
        assert_eq!(md_count(d.path()), 1, "one note");
    }

    /// A save carrying pictures takes the pending screenshot as it goes (it may wait behind another copy, held here), so
    /// a hide meanwhile can't drop it, and the note gets it. Refused before it went (an earlier save is out past its
    /// limit), its screenshot is pending again.
    #[test]
    fn a_save_carrying_pictures_takes_the_screenshot_as_it_goes() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        st.timeouts.save = Duration::from_millis(20);
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let mut c = Compose::default();
        c.toggle_shot(&st, now());
        c.on_edit("a", Instant::now());
        c.add_pictures(vec![picture(&src, "a.heic", b"heic")]);
        let hold = st.io.hold();
        let mut other = Compose::default();
        other.on_edit("b", Instant::now());
        let (_, stalled) = other.save(&st, now()).expect("sent");
        std::thread::sleep(Duration::from_millis(30));
        assert!(c.save(&st, now()).is_err(), "refused while the notes folder stalls");
        let pending = st.shots.take(Duration::ZERO).expect("pending again");
        st.shots.set(pending);
        drop(hold);
        stalled.wait().unwrap();
        let go = attach::hold_copy_thread(&st);
        let (_, late) = c.save(&st, now()).expect("sent");
        assert!(st.shots.take(Duration::ZERO).is_none(), "the save has it");
        drop(go);
        let saved = late.wait().unwrap();
        assert!(saved.shot && !saved.result.screenshot_dropped);
    }

    /// A save carrying P is out; Esc keeps "a" with P as a draft (only the copy is slow).
    /// Once the save lands, that draft goes: the note has all it held. Kept with Q attached meanwhile, or with newer
    /// text, it stays; and a save that fails leaves it, with everything.
    #[test]
    fn a_draft_a_hide_kept_while_pictures_were_attached_goes_once_the_save_has_it_all() {
        let (d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let p = picture(&src, "p.heic", b"heic");
        let drafts = || service::list_drafts_logic(&st).unwrap();
        // Failing first: no note has made the year folder yet.
        for (more, text, fails, stays) in [(None, "a", true, true), (None, "a", false, false), (Some(pasted(b"q")), "a", false, true), (None, "ab", false, true)] {
            let mut c = Compose::default();
            c.reset_for_show(&st);
            c.on_edit("a", Instant::now());
            c.add_pictures(vec![p.clone()]);
            let go = attach::hold_copy_thread(&st);
            let (_, late) = c.save(&st, now()).expect("sent");
            c.add_pictures(more.into_iter().collect());
            c.on_edit(text, Instant::now());
            assert!(matches!(c.dismiss(&st).kept, Kept::Folder));
            assert_eq!(drafts().len(), 1);
            // Failing: its year folder can't be made.
            let in_the_way = d.path().join(now().format("%Y").to_string());
            if fails {
                std::fs::write(&in_the_way, "in the way").unwrap();
            }
            drop(go);
            match late.wait() {
                Ok(saved) => {
                    c.attach_landed(&st, Some(("a", std::slice::from_ref(&p), saved.shot)));
                    c.late_saved("a", std::slice::from_ref(&p), &saved);
                }
                Err(_) => {
                    assert!(fails);
                    std::fs::remove_file(&in_the_way).unwrap();
                    assert!(c.attach_landed(&st, None), "failed: the draft stays, to be said");
                }
            }
            assert_eq!(drafts().len(), usize::from(stays), "{text} {fails}");
            assert!(!c.attaching());
            for d in drafts() {
                service::discard_draft_logic(&st, ulid::Ulid::from_string(&d.id).unwrap());
            }
        }
    }

    /// A picture file that is there but can't be read is left out as one that's gone is: the note saves without it,
    /// and the line says why.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_picture_is_skipped_with_a_notice() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, st) = state();
        let st = Arc::new(st);
        let src = tempfile::tempdir().unwrap();
        let a = picture(&src, "a.heic", b"heic");
        std::fs::set_permissions(src.path().join("a.heic"), std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(src.path().join("a.heic")).is_ok() {
            return; // run as root: every file reads
        }
        let mut c = Compose::default();
        c.on_edit("hi", Instant::now());
        c.add_pictures(vec![a, picture(&src, "b.jpg", b"jpeg")]);
        let r = save_landed(&mut c, &st);
        assert_eq!(r.pictures_failed, [("a.heic".to_string(), std::io::ErrorKind::PermissionDenied)]);
        let (text, assets) = saved_note(&st, &r.rel);
        assert!(text.trim_end().ends_with(&format!("hi\n\n![]({assets}/b.jpg)")), "{text}");
        assert!(!text.contains("a.heic"), "{text}");
    }

    /// A save that lands late still queues its screenshot for OCR: the queueing runs where the save ran.
    #[test]
    fn a_late_save_with_a_screenshot_is_read_on_the_ocr_worker() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        st.ocr = Arc::new(crate::capture::fakes::FakeOcr("marigold".into()));
        st.timeouts.save = Duration::from_millis(20);
        let st = Arc::new(st);
        assert!(st.ocr_jobs.set(crate::ocrjob::OcrQueue::start(st.clone())).is_ok());
        let mut c = Compose::default();
        c.toggle_shot(&st, now());
        c.on_edit("a", Instant::now());
        let hold = st.io.hold();
        let (_, late) = c.save(&st, now()).expect("sent");
        drop(hold);
        let saved = late.wait().unwrap();
        assert!(saved.shot);
        st.ocr_jobs.get().unwrap().settle();
        let n = st.store.read(&saved.rel).unwrap();
        assert!(st.store.ocr_text(&n).contains("marigold"));
    }

    #[test]
    fn screenshot_default_attaches_on_a_fresh_show() {
        let d = tempfile::tempdir().unwrap();
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), screenshot_default: true, ..Default::default() }).unwrap();
        st.capturer = Arc::new(FakeCapture::granted());
        let mut c = Compose::default();
        c.reset_for_show(&st);
        assert!(c.auto_shot_wanted());
        let seq = c.show_seq();
        c.apply_capture(seq, service::capture_logic(&st, false, now()), Instant::now());
        assert!(c.shot.is_some());
        assert!(!c.auto_shot_wanted(), "already attached");
        // A show that ended before the capture finished does not take it.
        c.reset_for_show(&st);
        c.apply_capture(seq, service::capture_logic(&st, false, now()), Instant::now());
        assert!(c.shot.is_none());
    }

    #[test]
    fn screenshot_default_off_attaches_nothing() {
        let (_d, _st) = state();
        assert!(!Compose::default().auto_shot_wanted());
    }

    #[test]
    fn capture_errors_become_degraded_notices_and_discarded_is_silent() {
        let (_d, st) = state();
        let mut c = Compose::default();
        for (e, want) in [
            (CaptureError::NeedsPermission, Some("Screen recording isn't allowed · allow it in System Settings")),
            (CaptureError::NeedsRelaunch, Some("Screen recording was just allowed · relaunch to use it")),
            (CaptureError::Failed("boom".into()), Some("Screenshot failed · the note saves without it")),
            (CaptureError::Failed("discarded".into()), None),
        ] {
            c.reset_for_show(&st);
            c.apply_capture(c.show_seq(), Err(e.clone()), Instant::now());
            assert_eq!(c.line(), want, "{e:?}");
            assert!(!c.line_is_error(), "degraded, not blocked");
        }
    }

    /// Screen Recording turned off: the first capture of the session says so, and later ones (an auto-screenshot at
    /// every show) don't say it again. Other failures still show.
    #[test]
    fn a_revoke_is_said_once_per_session() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.reset_for_show(&st);
        c.apply_capture(c.show_seq(), Err(CaptureError::Revoked), Instant::now());
        assert_eq!(c.line(), Some("Screen recording was turned off · turn it on in System Settings"));
        assert!(!c.line_is_error(), "degraded, not blocked");
        c.reset_for_show(&st);
        assert!(c.revoke_told, "a new show leaves it");
        c.apply_capture(c.show_seq(), Err(CaptureError::Revoked), Instant::now());
        assert_eq!(c.line(), None, "said once per session");
        c.apply_capture(c.show_seq(), Err(CaptureError::Failed("boom".into())), Instant::now());
        assert_eq!(c.line(), Some("Screenshot failed · the note saves without it"));
    }

    #[test]
    fn save_then_dismiss_leaves_no_draft() {
        let (d, st) = state();
        let st = Arc::new(st);
        let mut c = Compose::default();
        c.on_edit("saved thought", Instant::now());
        save_and_hide(&mut c, &st).unwrap();
        assert!(service::list_drafts_logic(&st).unwrap().is_empty());
        assert!(current_draft(&st).is_none());
        assert_eq!(md_count(d.path()), 1);
    }

    /// The app on a temp dir with a capturer that always grants.
    fn granted_state() -> (tempfile::TempDir, AppState) {
        let (d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        (d, st)
    }

    /// Types `text` with a screenshot attached, in a fresh show.
    fn typed_with_shot(c: &mut Compose, st: &AppState, text: &str) -> String {
        c.reset_for_show(st);
        c.toggle_shot(st, now());
        c.on_edit(text, Instant::now());
        c.shot.as_ref().unwrap().thumb.clone()
    }

    /// The pending screenshot, if any, left pending.
    fn pending(st: &AppState) -> Option<crate::capture::PendingShot> {
        let s = st.shots.take(Duration::ZERO)?;
        st.shots.set(s.clone());
        Some(s)
    }

    /// The line a draft write the drafts folder refused raises.
    const NOWHERE: &str = "Draft couldn't be saved anywhere · text kept here";

    #[test]
    fn a_failed_dismiss_keeps_text_and_screenshot_for_the_next_show() {
        let (_d, st) = granted_state();
        let mut c = Compose::default();
        let thumb = typed_with_shot(&mut c, &st, "typing");
        st.refuse_drafts();
        let r = c.dismiss(&st);
        assert!(matches!(r.kept, Kept::Nowhere(_)) && r.entry.is_none(), "{r:?}");
        assert_eq!(c.text, "typing");
        let kept = c.retained.as_ref().unwrap();
        assert_eq!((kept.text.as_str(), &kept.line), ("typing", &Notice::DraftBlocked(NOWHERE.into())));
        assert!(kept.shot.is_some(), "the screenshot it took");
        assert!(st.unsaved.lock().unwrap().is_empty(), "the editor keeps it, not the unsaved list");
        st.shots.clear(); // what the hide does next
        c.reset_for_show(&st);
        assert_eq!(c.text, "typing");
        assert_eq!(c.shot.as_ref().map(|s| s.thumb.clone()), Some(thumb.clone()));
        assert_eq!(pending(&st).map(|s| s.thumb), Some(thumb.clone()), "pending again: a save attaches it");
        assert_eq!((c.line(), c.line_is_error()), (Some(NOWHERE), true));
        // Still refused: kept for the next show again.
        assert!(matches!(c.dismiss(&st).kept, Kept::Nowhere(_)));
        st.shots.clear();
        c.reset_for_show(&st);
        assert_eq!(c.text, "typing");
        assert_eq!(pending(&st).map(|s| s.thumb), Some(thumb));
        assert_eq!((c.line(), c.line_is_error()), (Some(NOWHERE), true));
    }

    /// Pictures go where the screenshot goes when the drafts folder refuses the draft: back into the next show.
    #[test]
    fn pictures_a_refused_dismissal_kept_come_back_at_the_next_show() {
        let (_d, st) = granted_state();
        let src = tempfile::tempdir().unwrap();
        let pictures = vec![picture(&src, "a.heic", b"heic"), pasted(b"pasted png")];
        let mut c = Compose::default();
        typed_with_shot(&mut c, &st, "typing");
        c.add_pictures(pictures.clone());
        st.refuse_drafts();
        assert!(matches!(c.dismiss(&st).kept, Kept::Nowhere(_)));
        assert_eq!(c.retained.as_ref().unwrap().pictures, pictures);
        st.shots.clear(); // the hide
        c.reset_for_show(&st);
        assert_eq!(c.pictures, pictures);
        assert!(c.shot.is_some());
    }

    /// The drafts folder takes drafts again while one is retained: the next show brings it back and writes it as the
    /// current draft, with no dismissed copy, and its line goes.
    #[test]
    fn a_retained_draft_returns_once_the_drafts_folder_takes_it_without_a_duplicate() {
        let (_d, st) = granted_state();
        let mut c = Compose::default();
        let thumb = typed_with_shot(&mut c, &st, "typing");
        st.refuse_drafts();
        assert!(matches!(c.dismiss(&st).kept, Kept::Nowhere(_)));
        st.shots.clear(); // the hide
        st.allow_drafts();
        c.reset_for_show(&st);
        assert_eq!(c.text, "typing");
        assert_eq!(c.shot.as_ref().map(|s| s.thumb.clone()), Some(thumb.clone()));
        assert_eq!(pending(&st).map(|s| s.thumb), Some(thumb));
        assert!(current_draft(&st).unwrap().contains("typing"));
        assert!(service::list_drafts_logic(&st).unwrap().is_empty(), "no dismissed copy");
        assert_eq!(c.line(), None, "the drafts folder took it: the line is gone");
        assert!(c.retained.is_none());
    }

    /// Emptying the editor while the drafts folder refuses writes has no draft to keep: it raises no line, nor clears
    /// one that is up.
    #[test]
    fn emptying_the_editor_while_drafts_are_refused_raises_no_line() {
        let (_d, st) = state();
        st.refuse_drafts();
        let mut c = Compose::default();
        let t0 = Instant::now();
        let autosave = |c: &mut Compose, text: &str| {
            c.on_edit(text, t0);
            c.tick(&st, t0 + AUTOSAVE_DELAY);
        };
        autosave(&mut c, "");
        assert_eq!(c.line(), None, "no draft, so nothing to say");
        autosave(&mut c, "typing");
        assert_eq!(c.line(), Some(NOWHERE));
        autosave(&mut c, " ");
        assert_eq!(c.line(), Some(NOWHERE), "nor does it clear the line");
    }

    /// An autosave the drafts folder refused raises the draft line; once it takes drafts again, a save of that text, or a
    /// dismissal it takes, ends it: it never greets the next show over an empty editor.
    #[test]
    fn a_save_or_a_dismissal_the_folder_takes_ends_the_draft_line() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let mut c = Compose::default();
        let missed = |c: &mut Compose, text: &str| {
            c.reset_for_show(&st);
            st.refuse_drafts();
            let t0 = Instant::now();
            c.on_edit(text, t0);
            c.tick(&st, t0 + AUTOSAVE_DELAY);
            assert_eq!(c.line(), Some(NOWHERE), "{text}");
            st.allow_drafts();
        };
        missed(&mut c, "saved");
        save_and_hide(&mut c, &st).unwrap();
        c.reset_for_show(&st);
        assert_eq!((c.text.as_str(), c.line()), ("", None), "after a save");
        missed(&mut c, "dismissed");
        assert!(matches!(c.dismiss(&st).kept, Kept::Folder));
        c.reset_for_show(&st);
        assert_eq!((c.text.as_str(), c.line()), ("", None), "after a dismissal");
    }

    /// Where a screenshot a failed save hands back goes, with no draft kept for the next show: into a live show with
    /// nothing attached, pending again; not into one that has its own, nor one the screenshot was taken off, nor while
    /// hidden.
    #[test]
    fn a_handed_back_screenshot_goes_to_a_live_show_with_nothing_attached() {
        let (_d, mut st) = state();
        st.capturer = Arc::new(FakeCapture::granted());
        let mut c = Compose::default();
        c.reset_for_show(&st);
        c.toggle_shot(&st, now());
        let shot = st.shots.take(Duration::ZERO).unwrap();
        assert!(!c.shot_back(&st, shot.clone(), true, None), "this show has its own");
        c.toggle_shot(&st, now()); // taken off
        assert!(!c.shot_back(&st, shot.clone(), true, None), "taken off this show");
        assert!(!c.shot_back(&st, shot.clone(), false, None), "hidden, with no draft kept");
        c.reset_for_show(&st);
        assert!(c.shot_back(&st, shot.clone(), true, None));
        assert_eq!(c.shot.as_ref().map(|s| s.thumb.clone()), Some(shot.thumb.clone()));
        assert_eq!(st.shots.take(Duration::ZERO).map(|s| s.thumb), Some(shot.thumb), "pending again");
    }

    #[test]
    fn a_dismissal_the_folder_takes_keeps_nothing_back() {
        let (_d, st) = state();
        let mut c = Compose::default();
        c.on_edit("typing", Instant::now());
        let r = c.dismiss(&st);
        assert!(matches!(r.kept, Kept::Folder) && r.entry.is_some(), "{r:?}");
        assert!(c.retained.is_none() && c.text.is_empty());
    }

    #[test]
    fn stale_capture_is_ignored() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let seq = c.show_seq();
        c.reset_for_show(&st);
        c.apply_capture(seq, Ok(ShotDto { thumb: String::new(), captured: String::new() }), Instant::now());
        assert!(c.shot.is_none());
    }

    #[test]
    fn wrap_selection_wraps_and_keeps_selection() {
        assert_eq!(wrap_selection("say hi now", 4, 6, "**"), ("say **hi** now".to_string(), 6, 8));
        // Empty selection: caret lands between the markers.
        assert_eq!(wrap_selection("ab", 1, 1, "*"), ("a**b".to_string(), 2, 2));
        // Reversed anchor/cursor, multibyte text.
        assert_eq!(wrap_selection("é-x", 3, 0, "*"), ("*é-*x".to_string(), 1, 4));
    }

    #[test]
    fn a_blocked_line_stays_until_the_next_keystroke() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Blocked("x".into()), t0);
        assert!(!c.needs_tick(), "no timer for a line that waits for the user");
        c.tick(&st, t0 + Duration::from_secs(60));
        assert_eq!(c.line(), Some("x"));
        assert!(c.line_is_error());
        c.on_edit("a", t0 + Duration::from_secs(61));
        assert_eq!(c.line(), None);
        assert!(!c.line_is_error());
    }

    #[test]
    fn a_draft_line_outlives_typing_and_goes_when_a_draft_write_succeeds() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::DraftBlocked("d".into()), t0);
        c.on_edit("typing", t0);
        assert_eq!(c.line(), Some("d"), "typing doesn't clear it");
        assert!(c.line_is_error());
        c.tick(&st, t0 + AUTOSAVE_DELAY); // the autosave lands in the notes folder
        assert_eq!(c.line(), None);
        c.notify(Notice::DraftBlocked("d".into()), t0);
        c.draft_ok();
        assert_eq!(c.line(), None);
    }

    #[test]
    fn a_new_blocked_line_replaces_a_showing_notice() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Degraded("Screen recording isn't allowed · allow it in System Settings".into()), t0);
        c.notify(Notice::Blocked("Notes folder isn't available · text kept here".into()), t0 + Duration::from_millis(500));
        assert_eq!(c.line(), Some("Notes folder isn't available · text kept here"), "at once, not after the 4 s");
        assert!(c.line_is_error());
        assert!(!c.needs_tick(), "the timed notice is over");
    }

    #[test]
    fn the_same_draft_line_raised_again_keeps_the_notice() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        let draft = Notice::DraftBlocked("Draft couldn't be saved anywhere · text kept here".into());
        c.notify(draft.clone(), t0);
        c.notify(Notice::Degraded("Screenshot failed · the note saves without it".into()), t0);
        c.notify(draft.clone(), t0 + Duration::from_millis(300)); // the next autosave fails the same way
        assert_eq!(c.line(), Some("Screenshot failed · the note saves without it"));
        assert!(!c.line_is_error());
        c.tick(&st, t0 + Duration::from_millis(4000));
        assert_eq!(c.line(), Some(draft.text()), "the draft line is still under it");
        assert!(c.line_is_error());
    }

    #[test]
    fn timed_notices_last_their_policy_time_and_uncover_the_blocked_line() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Blocked("b".into()), t0);
        c.notify(Notice::Degraded("g".into()), t0);
        assert_eq!(c.line(), Some("g"));
        assert!(!c.line_is_error());
        assert!(c.needs_tick());
        c.tick(&st, t0 + Duration::from_millis(3900));
        assert_eq!(c.line(), Some("g"));
        c.tick(&st, t0 + Duration::from_millis(4000));
        assert_eq!(c.line(), Some("b"), "the timed notice never erased the blocked line");
        assert!(c.line_is_error());
        assert!(!c.needs_tick());
        let t1 = t0 + Duration::from_secs(10);
        c.notify(Notice::Success("s".into()), t1);
        c.tick(&st, t1 + Duration::from_millis(1199));
        assert_eq!(c.line(), Some("s"));
        c.tick(&st, t1 + Duration::from_millis(1200));
        assert_eq!(c.line(), Some("b"));
    }

    /// A panel delete waiting for its Undo until `until`, its line `line`.
    fn trash(line: &str, until: Instant) -> PanelTrash {
        let seen = crate::note_actions::Stamp { len: 0, modified: std::time::SystemTime::UNIX_EPOCH };
        let wait = WaitingTrash { rel: PathBuf::from("a.md"), name: "a".into(), seen };
        let target = NoteRefDto { id: "a".into(), rel_path: "a.md".into() };
        let what = Pending::Note { wait, reopen: Reopen { target, title: "a".into(), created: None } };
        PanelTrash { what, line: line.into(), full: line.into(), until }
    }

    /// A waiting delete of a long title: its line cuts the name at `NAME_CHARS`, the full line has it whole; a blocked
    /// line over it is the same in both, and once the delete goes there is no line.
    #[test]
    fn line_full_gives_the_uncut_delete_line() {
        use crate::trash_wait::{full_name, deleted_line, note_name};
        let mut c = Compose::default();
        let t0 = Instant::now();
        let title = "Packing list for the long drive up the coast to the north end";
        let rel = std::path::Path::new("a.md");
        let mut t = trash(&deleted_line(&note_name(Some(title), rel), 0), t0 + Duration::from_secs(8));
        t.full = deleted_line(&full_name(Some(title), rel), 0);
        c.start_trash(t);
        let whole = format!("Deleted \"{title}\"");
        assert_eq!(c.line(), Some("Deleted \"Packing list for the long drive up the c…\""));
        assert_eq!(c.line_full(), Some(whole.clone()));
        c.notify(Notice::Blocked("x".into()), t0);
        assert_eq!((c.line(), c.line_full().as_deref()), (Some("x"), Some("x")), "a blocked line over it");
        c.clear_blocked();
        assert_eq!(c.line_full(), Some(whole), "the delete's line is back");
        assert!(c.take_trash().is_some());
        assert_eq!((c.line(), c.line_full()), (None, None));
        c.notify(Notice::Success("Saved".into()), t0);
        assert_eq!(c.line_full().as_deref(), Some("Saved"), "any other line is itself");
    }

    #[test]
    fn a_waiting_delete_holds_the_line_with_undo_until_it_is_due() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        let wait = Duration::from_millis(crate::trash_wait::UNDO_DELETE_MS);
        c.notify(Notice::Blocked("x".into()), t0);
        assert!(c.start_trash(trash("Deleted \"a\"", t0 + wait)).is_none());
        assert_eq!(c.line(), Some("Deleted \"a\""));
        assert_eq!(c.line_action(), "Undo");
        assert!(!c.line_is_error());
        assert!(c.needs_tick());
        assert!(c.due_trash(t0 + Duration::from_millis(7_999)).is_none());
        assert!(c.due_trash(t0 + wait).is_some());
        assert_eq!(c.line(), Some("x"), "the blocked line waited under it");
        assert_eq!(c.line_action(), "");
        assert!(c.line_is_error());
        assert!(!c.needs_tick());
    }

    #[test]
    fn a_second_delete_replaces_the_first_and_hands_it_back() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        assert!(c.start_trash(trash("a", t0 + Duration::from_secs(8))).is_none());
        let first = c.start_trash(trash("b", t0 + Duration::from_secs(9)));
        assert_eq!(first.map(|t| t.line), Some("a".to_string()));
        assert_eq!(c.line(), Some("b"));
        assert_eq!(c.take_trash().map(|t| t.line), Some("b".to_string()));
        assert_eq!(c.line_action(), "");
        assert_eq!(c.line(), None);
        assert!(c.take_trash().is_none());
    }

    #[test]
    fn a_timed_notice_raised_under_a_waiting_delete_shows_once_it_goes() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.start_trash(trash("Deleted \"b\"", t0 + Duration::from_secs(8)));
        c.notify(Notice::Degraded("Kept \"a\": it changed".into()), t0);
        c.tick(&st, t0 + Duration::from_secs(5));
        assert_eq!(c.line(), Some("Deleted \"b\""));
        let t1 = t0 + Duration::from_secs(8);
        assert!(c.due_trash(t1).is_some());
        assert_eq!(c.line(), Some("Kept \"a\": it changed"), "its time begins as it shows");
        c.tick(&st, t1 + Duration::from_millis(3_999));
        assert_eq!(c.line(), Some("Kept \"a\": it changed"));
        c.tick(&st, t1 + Duration::from_millis(4_000));
        assert_eq!(c.line(), None);
    }

    /// A blocked line raised while a delete waits shows over its line, red and without Undo; the delete keeps waiting,
    /// and once the blocked line clears, the Undo line is back.
    #[test]
    fn a_blocked_line_raised_under_a_waiting_delete_shows_over_it() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.start_trash(trash("Deleted \"a\"", t0 + Duration::from_secs(8)));
        c.notify(Notice::Blocked("Settle its sync conflict first".into()), t0);
        assert_eq!(c.line(), Some("Settle its sync conflict first"));
        assert!(c.line_is_error());
        assert_eq!(c.line_action(), "");
        assert!(c.needs_tick(), "the delete still waits");
        c.clear_blocked();
        assert_eq!((c.line(), c.line_is_error(), c.line_action()), (Some("Deleted \"a\""), false, "Undo"));
        c.notify(Notice::DraftBlocked("d".into()), t0);
        assert_eq!((c.line(), c.line_is_error(), c.line_action()), (Some("d"), true, ""));
        c.draft_ok();
        assert_eq!((c.line(), c.line_action()), (Some("Deleted \"a\""), "Undo"));
        assert!(c.due_trash(t0 + Duration::from_secs(8)).is_some(), "it commits at its time");
        assert_eq!(c.line(), None);
    }

    /// A blocked line up before a delete began stays under its line, a second delete's too; raised again while the
    /// delete waits, it shows over it.
    #[test]
    fn a_blocked_line_up_before_the_delete_stays_under_it() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.start_trash(trash("a", t0 + Duration::from_secs(8)));
        c.notify(Notice::Blocked("x".into()), t0);
        assert_eq!(c.line(), Some("x"), "over the first delete's line");
        assert!(c.start_trash(trash("b", t0 + Duration::from_secs(9))).is_some());
        assert_eq!((c.line(), c.line_is_error(), c.line_action()), (Some("b"), false, "Undo"), "under the second's");
        assert!(c.take_trash().is_some());
        assert_eq!((c.line(), c.line_is_error()), (Some("x"), true));
        c.start_trash(trash("c", t0 + Duration::from_secs(8)));
        assert_eq!(c.line(), Some("c"));
        c.notify(Notice::Blocked("x".into()), t0);
        assert_eq!((c.line(), c.line_action()), (Some("x"), ""), "raised again while it waits: over it");
    }

    /// A timed notice already showing as a delete begins was seen: it doesn't come back once the delete goes.
    #[test]
    fn a_timed_notice_showing_as_a_delete_begins_is_over() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Success("Saved".into()), t0);
        assert_eq!(c.line(), Some("Saved"));
        c.start_trash(trash("Deleted \"a\"", t0 + Duration::from_secs(8)));
        assert!(c.take_trash().is_some());
        assert_eq!(c.line(), None);
    }

    /// Pushes a dismissed draft of `text` and `pictures` and reopens it into `c`'s blank box, as a click on its row
    /// does.
    fn reopen(c: &mut Compose, st: &AppState, text: &str, pictures: &[PictureSource]) {
        let d = st.drafts.push(text, None, notrino_core::drafts::DraftMode::New, None, None, pictures, now()).unwrap();
        assert!(c.restore_draft(st, Some(&d.expect("a draft").id.to_string())));
    }

    /// A draft reopened from the list stays discardable through more typing, until the box holds nothing; typing after
    /// that is fresh.
    #[test]
    fn a_restored_draft_is_discardable_until_the_box_is_empty() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[]);
        assert!(c.discardable());
        let t = Instant::now();
        c.on_edit("my draft more", t);
        assert!(c.discardable(), "more typing");
        c.on_edit("", t);
        assert!(!c.discardable(), "emptied by hand");
        c.on_edit("x", t);
        assert!(!c.discardable(), "fresh typing now");
    }

    #[test]
    fn fresh_typing_is_not_discardable() {
        let mut c = Compose::default();
        c.on_edit("x", Instant::now());
        assert!(!c.discardable());
    }

    /// A dismissal the drafts folder took ends it, and so does a new show: typing after either is fresh.
    #[test]
    fn a_dismissal_or_a_new_show_ends_it() {
        let (_d, st) = state();
        let mut c = Compose::default();
        let t = Instant::now();
        reopen(&mut c, &st, "my draft", &[]);
        assert!(matches!(c.dismiss(&st).kept, Kept::Folder));
        assert!(!c.discardable());
        c.on_edit("x", t);
        assert!(!c.discardable(), "typing after the dismissal");
        c.on_edit("", t);
        assert!(c.restore_last_draft(&st));
        assert!(c.discardable(), "restored again");
        c.reset_for_show(&st);
        assert!(!c.discardable());
        c.on_edit("x", t);
        assert!(!c.discardable(), "typing in the new show");
    }

    /// A dismissal the drafts folder refused keeps the box for the next show: it comes back still discardable.
    #[test]
    fn a_retained_draft_comes_back_discardable() {
        let (_d, st) = state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[]);
        st.refuse_drafts();
        assert!(matches!(c.dismiss(&st).kept, Kept::Nowhere(_)));
        c.reset_for_show(&st);
        assert_eq!(c.text.trim(), "my draft");
        assert!(c.discardable());
    }

    /// A save sends the box: it ends it, though the text stays in the box until the hide that follows.
    #[test]
    fn a_save_ends_it() {
        let (_d, st) = state();
        let st = Arc::new(st);
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[]);
        let (_, sent) = c.save(&st, now()).expect("sent");
        assert_eq!(c.text.trim(), "my draft");
        assert!(!c.discardable());
        sent.wait().unwrap();
    }

    /// The last thing in the box leaving it (a picture's ×, the screenshot taken off, a save that wrote the pictures,
    /// an append that took them) ends it: typing after is fresh.
    #[test]
    fn the_last_picture_or_screenshot_leaving_ends_it() {
        let (_d, st) = granted_state();
        let t = Instant::now();
        let p = [pasted(b"pasted png")];
        let mut c = Compose::default();
        let mut gone = |how: &str, leave: &dyn Fn(&mut Compose)| {
            c.on_edit("", t);
            reopen(&mut c, &st, "", &p);
            assert!(c.discardable(), "{how}: a draft of only a picture");
            leave(&mut c);
            c.on_edit("x", t);
            assert!(!c.discardable(), "{how}: typing after is fresh");
        };
        gone("its ×", &|c| c.remove_picture(0));
        gone("a save wrote it", &|c| c.drop_saved_pictures(&p));
        gone("an append took it", &|c| c.taken_by_append());
        c.on_edit("", t);
        reopen(&mut c, &st, "", &p);
        c.toggle_shot(&st, now());
        c.remove_picture(0);
        assert!(c.discardable(), "the screenshot is still in the box");
        c.toggle_shot(&st, now());
        c.on_edit("x", t);
        assert!(!c.discardable(), "the screenshot taken off");
    }

    /// The discard's park takes the box (text, pictures, screenshot) into a hidden entry and empties it, a pending
    /// autosave too.
    #[test]
    fn park_for_discard_empties_the_box() {
        let (_d, st) = granted_state();
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &[pasted(b"pasted png")]);
        c.toggle_shot(&st, now());
        assert!(c.needs_tick(), "an autosave is pending");
        let id = c.park_for_discard(&st).unwrap().expect("parked");
        assert!(c.text.is_empty() && c.pictures.is_empty() && c.shot.is_none());
        assert!(!c.discardable());
        assert!(!c.needs_tick(), "no autosave left");
        assert!(!c.has_drafts);
        assert!(st.shots.take(Duration::ZERO).is_none(), "the parked entry has the screenshot");
        assert!(service::list_drafts_logic(&st).unwrap().iter().all(|d| d.id != id.to_string()));
        let all = st.drafts.list().unwrap();
        let parked = all.iter().find(|d| d.id == id).expect("on disk");
        assert_eq!((parked.text.trim(), parked.has_screenshot, parked.pictures.len()), ("my draft", true, 1));
    }

    /// A park the drafts folder refuses changes nothing: the box keeps its text, pictures and screenshot (pending
    /// again), and stays discardable.
    // Unix only: Unix permission bits make the folder refuse the write; std has no Windows equivalent.
    #[cfg(unix)]
    #[test]
    fn a_refused_park_keeps_the_box() {
        use std::os::unix::fs::PermissionsExt;
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let (_d, st) = granted_state();
        let p = [pasted(b"pasted png")];
        let mut c = Compose::default();
        reopen(&mut c, &st, "my draft", &p);
        c.toggle_shot(&st, now());
        let thumb = c.shot.as_ref().unwrap().thumb.clone();
        // The folder dismissed entries go in refuses a new one.
        let entries = st.drafts_dir().join("drafts");
        std::fs::create_dir_all(&entries).unwrap();
        let _restore = Restore(entries.clone());
        std::fs::set_permissions(&entries, std::fs::Permissions::from_mode(0o555)).unwrap();
        let e = c.park_for_discard(&st).unwrap_err();
        assert_eq!(e.message(), NOWHERE);
        assert_eq!(c.text.trim(), "my draft");
        assert_eq!(c.pictures, p);
        assert_eq!(c.shot.as_ref().map(|s| s.thumb.clone()), Some(thumb.clone()));
        assert_eq!(pending(&st).map(|s| s.thumb), Some(thumb), "pending again");
        assert!(c.discardable());
        assert_eq!(st.drafts.parked(), None);
    }

    /// Phase 2's stall test (spec §1): the 300 ms autosave with the draft write held. Its numbers are in
    /// `docs/notes/responsiveness.md`. The draft writer's thread is started: the inline writer would write here.
    #[test]
    fn stall_draft_autosave() {
        let (_d, st) = state();
        let st = Arc::new(st);
        st.draft_writer.start(&st);
        for body in ["note one", "note two", "note three"] {
            let r = crate::service::save_logic(&st, body, None, false, &[], now()).unwrap();
            crate::service::index_saved(&st, &r.rel);
        }
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.on_edit("typing", t0);
        let drafts = &st.drafts;
        crate::stall::on_window("draft_autosave", || drafts.hold_writes(), || c.tick(&st, t0 + AUTOSAVE_DELAY));
        assert!(st.draft_writer.flush(Duration::from_millis(1500)), "written once the hold went");
        assert!(current_draft(&st).is_some_and(|d| d.contains("typing")));
    }

    /// The ready update's line (`Notice::Ready`) carries Restart and lasts `READY_HINT_MS`. A delete waiting for its
    /// Undo wins: started over the line, it ends it as it ends any timed line; raised while one waits, the line waits
    /// under the delete's, with Undo on the button, and once the delete is taken it shows, with Restart, for its full
    /// time.
    #[test]
    fn the_ready_line_offers_restart_and_a_waiting_delete_wins() {
        const LINE: &str = "Nōtrino 0.1.1 is ready";
        let lasts = Duration::from_millis(crate::error::READY_HINT_MS);
        let (_d, st) = state();
        let trash = |until: Instant| PanelTrash { what: Pending::Draft { id: ulid::Ulid::new() }, line: "Discarded".into(), full: "Discarded".into(), until };
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Ready(LINE.into()), t0);
        assert_eq!((c.line(), c.line_button(), c.line_action()), (Some(LINE), Some(LineAction::Restart), "Restart"));
        assert!(!c.line_is_error());
        assert!(c.needs_tick());
        c.tick(&st, t0 + lasts - Duration::from_millis(1));
        assert_eq!(c.line(), Some(LINE));
        c.tick(&st, t0 + lasts);
        assert_eq!((c.line(), c.line_button(), c.line_action()), (None, None, ""));

        c.notify(Notice::Ready(LINE.into()), t0);
        assert!(c.start_trash(trash(t0 + lasts)).is_none());
        assert_eq!((c.line(), c.line_button(), c.line_action()), (Some("Discarded"), Some(LineAction::Undo), "Undo"));
        assert!(c.take_trash().is_some());
        assert_eq!(c.line(), None, "seen, it ended");

        assert!(c.start_trash(trash(t0 + lasts)).is_none());
        c.notify(Notice::Ready(LINE.into()), t0);
        assert_eq!((c.line(), c.line_button()), (Some("Discarded"), Some(LineAction::Undo)));
        let t1 = t0 + lasts;
        assert!(c.due_trash(t1).is_some());
        assert_eq!((c.line(), c.line_button()), (Some(LINE), Some(LineAction::Restart)));
        c.tick(&st, t1 + lasts - Duration::from_millis(1));
        assert_eq!(c.line(), Some(LINE), "its full time from then");
        c.tick(&st, t1 + lasts);
        assert_eq!(c.line(), None);
    }

    /// The ready update's line ends early once the update isn't ready (`end_ready_hint`); another line is left be.
    #[test]
    fn the_ready_line_ends_when_the_update_is_not_ready() {
        let mut c = Compose::default();
        let t0 = Instant::now();
        c.notify(Notice::Ready("Nōtrino 0.1.1 is ready".into()), t0);
        assert!(c.end_ready_hint());
        assert_eq!((c.line(), c.line_button()), (None, None));
        c.notify(Notice::Success("Saved".into()), t0);
        assert!(!c.end_ready_hint());
        assert_eq!(c.line(), Some("Saved"));
    }
}

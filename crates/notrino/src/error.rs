//! The app's typed error vocabulary and the policy wording shown to the user.
//!
//! `Display` on [`AppError`] is the log form (op, cause, path, OS error);
//! [`AppError::message`] is the UI form (no paths, no digits).

use crate::platform::CaptureError;
use notrino_core::store::StoreError;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How loudly a failure is surfaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Blocked,
    Degraded,
    Background,
    Fatal,
}

/// What the app was doing when it failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    SaveNote,
    /// A project's rule file or the dismissed list, written in the notes folder (`projects`).
    SaveProject,
    /// A note pinned to a page or unpinned from it (`notrino_pins`), from the browse window.
    PinNote,
    /// A tag added to a note or removed from it (`tags` and its text), from the browse window.
    TagNote,
    /// A tag renamed in every note that has it, and in what points at its page, from the browse window.
    RenameTag,
    /// A tag added to or removed from every note a page lists, from the browse window.
    BulkTag,
    /// Such a change undone in the notes it changed, from the browse window. A failed one comes back with its line, so
    /// its words say to Undo again.
    UndoBulkTag,
    /// A note and its pictures deleted (into Recently Deleted, or the Trash at 0 days) once its Undo time ran out.
    TrashNote,
    /// A note in Recently Deleted put back in the notes folder (Restore, from the browse window).
    Restore,
    /// Notes in Recently Deleted sent to the Trash now (Delete Now, Empty), from the browse window.
    EmptyDeleted,
    /// One of the Conflicts page's actions (Save, Undo, a duplicate's buttons), run by the sync engine in the notes
    /// folder.
    Settle,
    /// This computer's drafts folder refused a draft: it is kept only in memory.
    KeepDraftNowhere,
    OpenNote,
    RestoreDraft,
    /// A browse page, its sidebar or a note on it, read on the browse window's loader.
    BrowsePage,
    Index,
    ListDrafts,
    Ocr,
    StateFile,
}

/// Why it failed, in terms the wording cares about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Unavailable,
    Stalled,
    Full,
    ReadOnly,
    Gone,
    Empty,
    Other,
}

impl Op {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Op::SaveNote => "save note",
            Op::SaveProject => "save project",
            Op::PinNote => "pin note",
            Op::TagNote => "tag note",
            Op::RenameTag => "rename tag",
            Op::BulkTag => "tag notes",
            Op::UndoBulkTag => "undo tag notes",
            Op::TrashNote => "move note to Trash",
            Op::Restore => "restore note",
            Op::EmptyDeleted => "move Recently Deleted to Trash",
            Op::Settle => "settle conflict",
            Op::KeepDraftNowhere => "keep draft nowhere",
            Op::OpenNote => "open note",
            Op::RestoreDraft => "restore draft",
            Op::BrowsePage => "browse page",
            Op::Index => "index",
            Op::ListDrafts => "list drafts",
            Op::Ocr => "ocr",
            Op::StateFile => "state file",
        }
    }
}

impl Cause {
    fn word(self) -> &'static str {
        match self {
            Cause::Unavailable => "unavailable",
            Cause::Stalled => "stalled",
            Cause::Full => "full",
            Cause::ReadOnly => "read only",
            Cause::Gone => "gone",
            Cause::Empty => "empty",
            Cause::Other => "other",
        }
    }
}

pub struct AppError {
    pub op: Op,
    pub cause: Cause,
    pub path: Option<PathBuf>,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
    /// A failed save's screenshot that couldn't go back to the show it was taken in (that show ended while the save
    /// ran): the caller hands it on (`take_shot`).
    shot: Option<crate::capture::PendingShot>,
}

impl AppError {
    pub fn new(op: Op, cause: Cause) -> Self {
        AppError { op, cause, path: None, source: None, shot: None }
    }

    /// Carries `shot`, a failed save's screenshot its show no longer takes (`Shots::put_back`).
    pub fn with_shot(mut self, shot: Option<crate::capture::PendingShot>) -> Self {
        self.shot = shot;
        self
    }

    /// The screenshot the failed save carries (`with_shot`), taken out.
    pub fn take_shot(&mut self) -> Option<crate::capture::PendingShot> {
        self.shot.take()
    }

    pub fn at(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn because(mut self, e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        self.source = Some(e.into());
        self
    }

    pub fn from_io(op: Op, e: io::Error, path: Option<&Path>) -> Self {
        let mut err = AppError::new(op, cause_of(&e)).because(e);
        err.path = path.map(Path::to_path_buf);
        err
    }

    pub fn from_store(op: Op, e: StoreError, path: Option<&Path>) -> Self {
        match e {
            StoreError::Io(e) => AppError::from_io(op, e, path),
            other => {
                let cause = match other {
                    StoreError::TargetMissing => Cause::Gone,
                    StoreError::EmptyNote => Cause::Empty,
                    StoreError::InCloud => Cause::Unavailable,
                    _ => Cause::Other,
                };
                let mut err = AppError::new(op, cause).because(other);
                err.path = path.map(Path::to_path_buf);
                err
            }
        }
    }

    pub fn kind(&self) -> Kind {
        match self.op {
            Op::SaveNote
            | Op::SaveProject
            | Op::PinNote
            | Op::TagNote
            | Op::RenameTag
            | Op::BulkTag
            | Op::UndoBulkTag
            | Op::TrashNote
            | Op::Restore
            | Op::EmptyDeleted
            | Op::Settle
            | Op::KeepDraftNowhere
            | Op::OpenNote
            | Op::RestoreDraft
            | Op::BrowsePage => Kind::Blocked,
            Op::Index | Op::ListDrafts | Op::Ocr | Op::StateFile => Kind::Background,
        }
    }

    /// The UI wording: no paths, no OS error numbers.
    pub fn message(&self) -> String {
        use Cause::*;
        let m = match (self.op, self.cause) {
            (Op::SaveNote, Unavailable) => "Notes folder isn't available · text kept here",
            (Op::SaveNote, Stalled) => "Notes folder isn't responding · text kept here",
            (Op::SaveNote, Full) => "Disk is full · text kept here",
            (Op::SaveNote, ReadOnly) => "Notes folder can't be written to · text kept here",
            (Op::SaveNote, Empty) => "Can't save an empty note",
            (Op::SaveNote, _) => "Note couldn't be saved · text kept here",

            (Op::SaveProject, Unavailable) => "Notes folder isn't available · project not saved",
            (Op::SaveProject, Stalled) => "Notes folder isn't responding · project not saved",
            (Op::SaveProject, Full) => "Disk is full · project not saved",
            (Op::SaveProject, ReadOnly) => "Notes folder can't be written to · project not saved",
            (Op::SaveProject, _) => "Project couldn't be saved · try again",

            (Op::PinNote, Unavailable) => "Notes folder isn't available · note not pinned",
            (Op::PinNote, Stalled) => "Notes folder isn't responding · note not pinned",
            (Op::PinNote, Full) => "Disk is full · note not pinned",
            (Op::PinNote, ReadOnly) => "Notes folder can't be written to · note not pinned",
            (Op::PinNote, Gone) => "That note was moved or deleted · not pinned",
            (Op::PinNote, _) => "Note couldn't be pinned · it was left as it is",

            // A note still in the cloud (`StoreError::InCloud`) is `Unavailable`, as a folder that is away is: worded
            // for the note, true of both.
            (Op::TagNote, Unavailable) => "That note isn't available · tags not changed",
            (Op::TagNote, Stalled) => "Notes folder isn't responding · tags not changed",
            (Op::TagNote, Full) => "Disk is full · tags not changed",
            (Op::TagNote, ReadOnly) => "Notes folder can't be written to · tags not changed",
            (Op::TagNote, Gone) => "That note was moved or deleted · tags not changed",
            (Op::TagNote, _) => "Tags couldn't be changed · the note was left as it is",

            // A rename may stop partway: renaming again finishes it (a note already renamed has nothing to change).
            (Op::RenameTag, Unavailable) => "Notes folder isn't available · rename again when it's back",
            (Op::RenameTag, Stalled) => "Notes folder isn't responding · rename again in a moment",
            (Op::RenameTag, Full) => "Disk is full · rename again once there's room",
            (Op::RenameTag, ReadOnly) => "Notes folder can't be written to · rename again later",
            (Op::RenameTag, _) => "Tag couldn't be renamed everywhere · rename again to finish",

            // A bulk change may stop partway too: running it again finishes it.
            (Op::BulkTag, Unavailable) => "Notes folder isn't available · tag again when it's back",
            (Op::BulkTag, Stalled) => "Notes folder isn't responding · tag again in a moment",
            (Op::BulkTag, Full) => "Disk is full · tag again once there's room",
            (Op::BulkTag, ReadOnly) => "Notes folder can't be written to · tag again later",
            (Op::BulkTag, _) => "Tags couldn't be changed in every note · run it again to finish",

            // An Undo that failed comes back for the notes it didn't undo: Undo again finishes it.
            (Op::UndoBulkTag, Unavailable) => "Notes folder isn't available · Undo again when it's back",
            (Op::UndoBulkTag, Stalled) => "Notes folder isn't responding · Undo again in a moment",
            (Op::UndoBulkTag, Full) => "Disk is full · Undo again once there's room",
            (Op::UndoBulkTag, ReadOnly) => "Notes folder can't be written to · Undo again later",
            (Op::UndoBulkTag, _) => "Tags couldn't be changed back in every note · Undo again to finish",

            (Op::TrashNote, Unavailable) => "Notes folder isn't available · note not deleted",
            (Op::TrashNote, Stalled) => "Notes folder isn't responding · note not deleted",
            (Op::TrashNote, ReadOnly) => "Notes folder can't be written to · note not deleted",
            (Op::TrashNote, _) => "Note couldn't be deleted · it was left as it is",

            (Op::Restore, Unavailable) => "Notes folder isn't available · note not restored",
            (Op::Restore, Stalled) => "Notes folder isn't responding · note not restored",
            (Op::Restore, ReadOnly) => "Notes folder can't be written to · note not restored",
            (Op::Restore, Gone) => GONE_FROM_RECENTLY_DELETED,
            (Op::Restore, _) => "Note couldn't be restored · it's still in Recently Deleted",

            (Op::EmptyDeleted, Unavailable) => "Notes folder isn't available · nothing moved to the Trash",
            (Op::EmptyDeleted, Stalled) => "Notes folder isn't responding · nothing moved to the Trash",
            (Op::EmptyDeleted, ReadOnly) => "Notes folder can't be written to · nothing moved to the Trash",
            (Op::EmptyDeleted, _) => "Couldn't move it to the Trash · it's still in Recently Deleted",

            (Op::Settle, Unavailable) => "Notes folder isn't available · try again when it's back",
            (Op::Settle, Stalled) => "Notes folder isn't responding · try again in a moment",
            (Op::Settle, Full) => "Disk is full · try again once there's room",
            (Op::Settle, ReadOnly) => "Notes folder can't be written to · try again later",
            (Op::Settle, _) => "Couldn't do that · try again in a moment",

            (Op::KeepDraftNowhere, _) => "Draft couldn't be saved anywhere · text kept here",

            (Op::OpenNote, Unavailable) => "Notes folder isn't available · try again when it's back",
            (Op::OpenNote, Stalled) => "Notes folder isn't responding · try again in a moment",
            (Op::OpenNote, Gone) => "Can't open that note · it was moved or deleted",
            (Op::OpenNote, _) => "Can't open that note · it couldn't be read",

            (Op::RestoreDraft, Unavailable) => {
                "Notes folder isn't available · the draft stays in the list"
            }
            (Op::RestoreDraft, Stalled) => "Notes folder isn't responding · the draft stays in the list",
            (Op::RestoreDraft, _) => "Draft couldn't be restored · it stays in the list",

            (Op::BrowsePage, Stalled) => "Notes folder isn't responding · showing what's already loaded",
            (Op::BrowsePage, _) => "This page couldn't be loaded · try again in a moment",

            (Op::Index, _) => "Search isn't up to date · Nōtrino keeps retrying",
            (Op::ListDrafts, _) => "Drafts couldn't be listed · see the log",
            (Op::Ocr, _) => "Screenshot text isn't being read · see the log",
            (Op::StateFile, _) => "Nōtrino can't save its state · see the log",
        };
        m.to_string()
    }

    /// A note still in the cloud refused the write (`StoreError::InCloud`): it's `Unavailable`, as a folder that is
    /// away is, and this tells the two apart.
    pub fn in_cloud(&self) -> bool {
        self.source.as_deref().and_then(|s| s.downcast_ref::<StoreError>()).is_some_and(|e| matches!(e, StoreError::InCloud))
    }

    pub fn notice(&self) -> Option<Notice> {
        match self.op {
            Op::KeepDraftNowhere => Some(Notice::DraftBlocked(self.message())),
            _ if self.kind() == Kind::Blocked => Some(Notice::Blocked(self.message())),
            _ => None,
        }
    }

    /// The line of a panel save that failed once the panel let go of its text, which a kept draft holds: its own line,
    /// its ` · text kept here` shortened to ` · text kept` (there is no panel to point at), then how to get it back
    /// (`toast::RESTORE_HINT`).
    pub fn restore_notice(&self) -> Notice {
        let m = self.message();
        let m = m.strip_suffix(" · text kept here").map_or(m.clone(), |head| format!("{head} · text kept"));
        Notice::Blocked(format!("{m}{}", crate::toast::RESTORE_HINT))
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.op.word(), self.cause.word())?;
        if let Some(p) = &self.path {
            write!(f, " at {}", p.display())?;
        }
        if let Some(s) = &self.source {
            write!(f, ": {s}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as &(dyn std::error::Error + 'static))
    }
}

pub fn cause_of(e: &io::Error) -> Cause {
    use io::ErrorKind::*;
    // Its kind is `NotFound`: told apart before any other.
    if notrino_core::fsutil::is_root_gone(e) {
        return Cause::Unavailable;
    }
    match e.kind() {
        StorageFull | QuotaExceeded => Cause::Full,
        ReadOnlyFilesystem | PermissionDenied => Cause::ReadOnly,
        TimedOut => Cause::Stalled,
        _ => Cause::Other,
    }
}

pub const SUCCESS_MS: u64 = 1200;
pub const DEGRADED_MS: u64 = 4000;
/// How long the panel's line for a ready update (`Notice::Ready`) shows.
pub const READY_HINT_MS: u64 = 8_000;

/// Restore's line for a note no longer waiting there (`Op::Restore`, `Gone`): another Mac cleared it out, or restored
/// it.
pub const GONE_FROM_RECENTLY_DELETED: &str = "That note is no longer in Recently Deleted";

/// The status line a failure or success raises, with its clearing policy, or the line a ready update shows once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Success(String),
    /// A plain save ("Saved"): a success everywhere, except that a menu-bar icon that can pulse (macOS) pulses for it
    /// instead of saying it (`Toaster::show`).
    Saved,
    Degraded(String),
    /// Clears at the next keystroke or a retry.
    Blocked(String),
    /// Raised by a draft write; clears when a later draft write succeeds.
    DraftBlocked(String),
    /// An update is ready (`UpdateCtl::take_ready_hint`): the panel's footer says so at the first show after, with
    /// Restart on its button, for `READY_HINT_MS`.
    Ready(String),
}

impl Notice {
    pub fn text(&self) -> &str {
        match self {
            Notice::Success(t) | Notice::Degraded(t) | Notice::Blocked(t) | Notice::DraftBlocked(t) | Notice::Ready(t) => t,
            Notice::Saved => "Saved",
        }
    }

    pub fn lasts(&self) -> Option<Duration> {
        match self {
            Notice::Success(_) | Notice::Saved => Some(Duration::from_millis(SUCCESS_MS)),
            Notice::Degraded(_) => Some(Duration::from_millis(DEGRADED_MS)),
            Notice::Ready(_) => Some(Duration::from_millis(READY_HINT_MS)),
            Notice::Blocked(_) | Notice::DraftBlocked(_) => None,
        }
    }
}

pub fn capture_notice(e: &CaptureError) -> Option<Notice> {
    let t = match e {
        CaptureError::NeedsPermission => "Screen recording isn't allowed · allow it in System Settings",
        CaptureError::NeedsRelaunch => "Screen recording was just allowed · relaunch to use it",
        CaptureError::Revoked => "Screen recording was turned off · turn it on in System Settings",
        CaptureError::Unsupported => "Screenshots aren't supported here · notes save without them",
        CaptureError::Failed(m) if m == "discarded" => return None,
        CaptureError::Failed(_) | CaptureError::Environment(_) => "Screenshot failed · the note saves without it",
    };
    Some(Notice::Degraded(t.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::CaptureError;
    use std::io;

    const OPS: [Op; 19] = [
        Op::SaveNote,
        Op::SaveProject,
        Op::PinNote,
        Op::TagNote,
        Op::RenameTag,
        Op::BulkTag,
        Op::UndoBulkTag,
        Op::TrashNote,
        Op::Restore,
        Op::EmptyDeleted,
        Op::Settle,
        Op::KeepDraftNowhere,
        Op::OpenNote,
        Op::RestoreDraft,
        Op::BrowsePage,
        Op::Index,
        Op::ListDrafts,
        Op::Ocr,
        Op::StateFile,
    ];
    // Order: Unavailable, Stalled, Full, ReadOnly, Gone, Empty, Other. "" = the row's Other.
    const CAUSES: [Cause; 7] = [
        Cause::Unavailable,
        Cause::Stalled,
        Cause::Full,
        Cause::ReadOnly,
        Cause::Gone,
        Cause::Empty,
        Cause::Other,
    ];

    #[cfg(unix)]
    const DISK_FULL: i32 = 28;
    #[cfg(windows)]
    const DISK_FULL: i32 = 112; // ERROR_DISK_FULL

    fn disk_full() -> io::Error {
        io::Error::from_raw_os_error(DISK_FULL)
    }

    fn table() -> Vec<(Op, [&'static str; 7])> {
        vec![
            (Op::SaveNote, [
                "Notes folder isn't available · text kept here",
                "Notes folder isn't responding · text kept here",
                "Disk is full · text kept here",
                "Notes folder can't be written to · text kept here",
                "",
                "Can't save an empty note",
                "Note couldn't be saved · text kept here",
            ]),
            (Op::SaveProject, [
                "Notes folder isn't available · project not saved",
                "Notes folder isn't responding · project not saved",
                "Disk is full · project not saved",
                "Notes folder can't be written to · project not saved",
                "", "",
                "Project couldn't be saved · try again",
            ]),
            (Op::PinNote, [
                "Notes folder isn't available · note not pinned",
                "Notes folder isn't responding · note not pinned",
                "Disk is full · note not pinned",
                "Notes folder can't be written to · note not pinned",
                "That note was moved or deleted · not pinned",
                "",
                "Note couldn't be pinned · it was left as it is",
            ]),
            (Op::TagNote, [
                "That note isn't available · tags not changed",
                "Notes folder isn't responding · tags not changed",
                "Disk is full · tags not changed",
                "Notes folder can't be written to · tags not changed",
                "That note was moved or deleted · tags not changed",
                "",
                "Tags couldn't be changed · the note was left as it is",
            ]),
            (Op::RenameTag, [
                "Notes folder isn't available · rename again when it's back",
                "Notes folder isn't responding · rename again in a moment",
                "Disk is full · rename again once there's room",
                "Notes folder can't be written to · rename again later",
                "", "",
                "Tag couldn't be renamed everywhere · rename again to finish",
            ]),
            (Op::BulkTag, [
                "Notes folder isn't available · tag again when it's back",
                "Notes folder isn't responding · tag again in a moment",
                "Disk is full · tag again once there's room",
                "Notes folder can't be written to · tag again later",
                "", "",
                "Tags couldn't be changed in every note · run it again to finish",
            ]),
            (Op::UndoBulkTag, [
                "Notes folder isn't available · Undo again when it's back",
                "Notes folder isn't responding · Undo again in a moment",
                "Disk is full · Undo again once there's room",
                "Notes folder can't be written to · Undo again later",
                "", "",
                "Tags couldn't be changed back in every note · Undo again to finish",
            ]),
            (Op::TrashNote, [
                "Notes folder isn't available · note not deleted",
                "Notes folder isn't responding · note not deleted",
                "",
                "Notes folder can't be written to · note not deleted",
                "", "",
                "Note couldn't be deleted · it was left as it is",
            ]),
            (Op::Restore, [
                "Notes folder isn't available · note not restored",
                "Notes folder isn't responding · note not restored",
                "",
                "Notes folder can't be written to · note not restored",
                "That note is no longer in Recently Deleted",
                "",
                "Note couldn't be restored · it's still in Recently Deleted",
            ]),
            (Op::EmptyDeleted, [
                "Notes folder isn't available · nothing moved to the Trash",
                "Notes folder isn't responding · nothing moved to the Trash",
                "",
                "Notes folder can't be written to · nothing moved to the Trash",
                "", "",
                "Couldn't move it to the Trash · it's still in Recently Deleted",
            ]),
            (Op::Settle, [
                "Notes folder isn't available · try again when it's back",
                "Notes folder isn't responding · try again in a moment",
                "Disk is full · try again once there's room",
                "Notes folder can't be written to · try again later",
                "", "",
                "Couldn't do that · try again in a moment",
            ]),
            (Op::KeepDraftNowhere, ["", "", "", "", "", "",
                "Draft couldn't be saved anywhere · text kept here"]),
            (Op::OpenNote, [
                "Notes folder isn't available · try again when it's back",
                "Notes folder isn't responding · try again in a moment",
                "",
                "",
                "Can't open that note · it was moved or deleted",
                "",
                "Can't open that note · it couldn't be read",
            ]),
            (Op::RestoreDraft, [
                "Notes folder isn't available · the draft stays in the list",
                "Notes folder isn't responding · the draft stays in the list",
                "", "", "", "",
                "Draft couldn't be restored · it stays in the list",
            ]),
            (Op::BrowsePage, ["",
                "Notes folder isn't responding · showing what's already loaded",
                "", "", "", "",
                "This page couldn't be loaded · try again in a moment"]),
            (Op::Index, ["", "", "", "", "", "", "Search isn't up to date · Nōtrino keeps retrying"]),
            (Op::ListDrafts, ["", "", "", "", "", "", "Drafts couldn't be listed · see the log"]),
            (Op::Ocr, ["", "", "", "", "", "", "Screenshot text isn't being read · see the log"]),
            (Op::StateFile, ["", "", "", "", "", "", "Nōtrino can't save its state · see the log"]),
        ]
    }

    #[test]
    fn every_message_matches_the_table() {
        let t = table();
        assert_eq!(t.len(), OPS.len());
        for (op, row) in t {
            let other = row[6];
            assert!(!other.is_empty());
            for (cause, want) in CAUSES.iter().zip(row) {
                let want = if want.is_empty() { other } else { want };
                assert_eq!(AppError::new(op, *cause).message(), want, "{op:?} {cause:?}");
            }
        }
    }

    /// A delete that failed says the note wasn't deleted, never that it wasn't moved to the Trash: it may have been on
    /// its way to Recently Deleted.
    #[test]
    fn trash_note_failures_say_not_deleted() {
        let said = |cause| AppError::new(Op::TrashNote, cause).message();
        assert_eq!(said(Cause::Unavailable), "Notes folder isn't available · note not deleted");
        assert_eq!(said(Cause::Stalled), "Notes folder isn't responding · note not deleted");
        assert_eq!(said(Cause::ReadOnly), "Notes folder can't be written to · note not deleted");
        assert_eq!(said(Cause::Other), "Note couldn't be deleted · it was left as it is");
        assert!(CAUSES.iter().all(|c| !said(*c).contains("Trash")), "no cause names the Trash");
    }

    #[test]
    fn kinds_follow_the_op() {
        for op in [Op::SaveNote, Op::SaveProject, Op::PinNote, Op::TagNote, Op::RenameTag, Op::BulkTag, Op::UndoBulkTag, Op::TrashNote, Op::Restore, Op::EmptyDeleted, Op::Settle, Op::KeepDraftNowhere, Op::OpenNote, Op::RestoreDraft, Op::BrowsePage] {
            assert_eq!(AppError::new(op, Cause::Other).kind(), Kind::Blocked, "{op:?}");
        }
        for op in [Op::Index, Op::ListDrafts, Op::Ocr, Op::StateFile] {
            assert_eq!(AppError::new(op, Cause::Other).kind(), Kind::Background, "{op:?}");
        }
    }

    /// A browse page that couldn't be read says so in the browse window, as a Blocked line: one wording for a notes
    /// folder that doesn't answer (the page on screen stays), one for anything else. The words are the table's row.
    #[test]
    fn browse_read_errors_are_worded_by_the_policy() {
        let (_, row) = table().into_iter().find(|(op, _)| *op == Op::BrowsePage).unwrap();
        let worded: Vec<usize> = (0..row.len()).filter(|&i| !row[i].is_empty()).collect();
        assert_eq!(worded, [1, 6], "Stalled and Other only");
        for (cause, want) in [(Cause::Stalled, row[1]), (Cause::Other, row[6]), (Cause::Unavailable, row[6])] {
            let e = AppError::new(Op::BrowsePage, cause);
            assert_eq!(e.kind(), Kind::Blocked, "{cause:?}");
            assert_eq!(e.notice(), Some(Notice::Blocked(want.to_string())), "{cause:?}");
        }
        assert_eq!(AppError::new(Op::BrowsePage, Cause::Other).to_string(), "browse page: other");
    }

    /// A rule write that failed is Blocked: a red line in the browse window, worded by the policy. Nothing was written,
    /// so it says the project wasn't saved; anything not named is "try again" (writing a rule file is idempotent).
    #[test]
    fn project_save_errors_are_worded_by_the_policy() {
        let words = [
            (Cause::Unavailable, "Notes folder isn't available · project not saved"),
            (Cause::Stalled, "Notes folder isn't responding · project not saved"),
            (Cause::Full, "Disk is full · project not saved"),
            (Cause::ReadOnly, "Notes folder can't be written to · project not saved"),
            (Cause::Other, "Project couldn't be saved · try again"),
            (Cause::Gone, "Project couldn't be saved · try again"),
            (Cause::Empty, "Project couldn't be saved · try again"),
        ];
        for (cause, want) in words {
            let e = AppError::new(Op::SaveProject, cause);
            assert_eq!(e.kind(), Kind::Blocked, "{cause:?}");
            assert_eq!(e.notice(), Some(Notice::Blocked(want.to_string())), "{cause:?}");
        }
        let full = AppError::from_store(Op::SaveProject, StoreError::Io(disk_full()), None);
        assert_eq!(full.message(), "Disk is full · project not saved");
        assert_eq!(AppError::new(Op::SaveProject, Cause::Stalled).to_string(), "save project: stalled");
    }

    /// A pin or unpin that failed is Blocked: a red line in the browse window, worded by the policy. The note is as it
    /// was, so it says it wasn't pinned; anything not named leaves it as it is.
    #[test]
    fn pin_errors_are_worded_by_the_policy() {
        let words = [
            (Cause::Unavailable, "Notes folder isn't available · note not pinned"),
            (Cause::Stalled, "Notes folder isn't responding · note not pinned"),
            (Cause::Full, "Disk is full · note not pinned"),
            (Cause::ReadOnly, "Notes folder can't be written to · note not pinned"),
            (Cause::Gone, "That note was moved or deleted · not pinned"),
            (Cause::Other, "Note couldn't be pinned · it was left as it is"),
            (Cause::Empty, "Note couldn't be pinned · it was left as it is"),
        ];
        for (cause, want) in words {
            let e = AppError::new(Op::PinNote, cause);
            assert_eq!(e.kind(), Kind::Blocked, "{cause:?}");
            assert_eq!(e.notice(), Some(Notice::Blocked(want.to_string())), "{cause:?}");
        }
        let gone = AppError::from_store(Op::PinNote, StoreError::TargetMissing, None);
        assert_eq!(gone.message(), "That note was moved or deleted · not pinned");
        assert_eq!(AppError::new(Op::PinNote, Cause::Stalled).to_string(), "pin note: stalled");
    }

    #[test]
    fn io_errors_map_to_causes() {
        assert_eq!(cause_of(&disk_full()), Cause::Full);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::StorageFull)), Cause::Full);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::QuotaExceeded)), Cause::Full);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::ReadOnlyFilesystem)), Cause::ReadOnly);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::PermissionDenied)), Cause::ReadOnly);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::TimedOut)), Cause::Stalled);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::Other)), Cause::Other);
        assert_eq!(cause_of(&io::Error::from(io::ErrorKind::NotFound)), Cause::Other);
        assert_eq!(cause_of(&notrino_core::fsutil::root_gone(Path::new("/n"))), Cause::Unavailable);
    }

    #[test]
    fn store_errors_map_to_causes() {
        use notrino_core::store::StoreError;
        let g = AppError::from_store(Op::OpenNote, StoreError::TargetMissing, None);
        assert_eq!(g.cause, Cause::Gone);
        let e = AppError::from_store(Op::SaveNote, StoreError::EmptyNote, None);
        assert_eq!(e.cause, Cause::Empty);
        let f = AppError::from_store(Op::SaveNote, StoreError::Io(disk_full()), None);
        assert_eq!(f.cause, Cause::Full);
        let o = AppError::from_store(Op::SaveNote, StoreError::Conflict, None);
        assert_eq!(o.cause, Cause::Other);
        let c = AppError::from_store(Op::TagNote, StoreError::InCloud, None);
        assert_eq!((c.cause, c.message().as_str()), (Cause::Unavailable, "That note isn't available · tags not changed"));
        assert!(c.in_cloud(), "told apart from a folder that is away");
        assert!(!AppError::new(Op::TagNote, Cause::Unavailable).in_cloud());
        assert!(!AppError::from_io(Op::Restore, io::Error::other("x"), None).in_cloud());
    }

    /// The browse window's note actions log under their own words.
    #[test]
    fn note_actions_log_their_op() {
        assert_eq!(AppError::new(Op::TagNote, Cause::Stalled).to_string(), "tag note: stalled");
        assert_eq!(AppError::new(Op::RenameTag, Cause::Other).to_string(), "rename tag: other");
        assert_eq!(AppError::new(Op::UndoBulkTag, Cause::Unavailable).to_string(), "undo tag notes: unavailable");
        assert_eq!(AppError::new(Op::TrashNote, Cause::ReadOnly).to_string(), "move note to Trash: read only");
    }

    #[test]
    fn the_log_form_has_path_and_os_error_and_the_ui_form_has_neither() {
        let e = AppError::from_io(Op::SaveNote, disk_full(), Some("/n/a.md".as_ref()));
        let log = e.to_string();
        assert!(log.contains("/n/a.md"), "{log}");
        assert!(log.contains(&format!("os error {DISK_FULL}")), "{log}");
        assert!(log.starts_with("save note: full at /n/a.md: "), "{log}");
        let ui = e.message();
        assert!(!ui.contains("/n/a.md"));
        assert!(!ui.chars().any(|c| c.is_ascii_digit()), "{ui}");
        assert_eq!(AppError::new(Op::Index, Cause::Unavailable).to_string(), "index: unavailable");
    }

    #[test]
    fn draft_errors_raise_draft_lines_and_background_errors_raise_nothing() {
        let n = |op| AppError::new(op, Cause::Other).notice();
        assert!(matches!(n(Op::KeepDraftNowhere), Some(Notice::DraftBlocked(_))));
        for op in [Op::SaveNote, Op::OpenNote, Op::RestoreDraft] {
            assert!(matches!(n(op), Some(Notice::Blocked(_))), "{op:?}");
        }
        for op in [Op::Index, Op::ListDrafts, Op::Ocr, Op::StateFile] {
            assert_eq!(n(op), None, "{op:?}");
        }
        assert_eq!(
            AppError::new(Op::SaveNote, Cause::Full).notice().unwrap().text(),
            "Disk is full · text kept here"
        );
    }

    /// A panel save that failed after the panel let go of its text: its own line, the text kept in a draft, and the
    /// way back. A line that doesn't say where the text is gets the way back all the same.
    #[test]
    fn a_restore_notice_says_the_text_is_kept_and_how_to_get_it_back() {
        let n = |cause| AppError::new(Op::SaveNote, cause).restore_notice();
        assert_eq!(n(Cause::Unavailable), Notice::Blocked("Notes folder isn't available · text kept · ⌥⌘Z to restore".into()));
        assert_eq!(n(Cause::Stalled).text(), crate::toast::SAVE_STUCK_HIDDEN);
        assert_eq!(n(Cause::Empty), Notice::Blocked("Can't save an empty note · ⌥⌘Z to restore".into()));
    }

    #[test]
    fn notices_last_their_policy_time() {
        use std::time::Duration;
        assert_eq!(Notice::Success("x".into()).lasts(), Some(Duration::from_millis(1200)));
        assert_eq!(Notice::Degraded("x".into()).lasts(), Some(Duration::from_millis(4000)));
        assert_eq!(Notice::Blocked("x".into()).lasts(), None);
        assert_eq!(Notice::DraftBlocked("x".into()).lasts(), None);
    }

    /// A plain save's notice says "Saved" and lasts as a success does (only the menu-bar icon shows it differently).
    #[test]
    fn a_plain_save_is_a_success() {
        assert_eq!(Notice::Saved.text(), "Saved");
        assert_eq!(Notice::Saved.lasts(), Notice::Success("x".into()).lasts());
    }

    #[test]
    fn capture_notices_are_degraded_and_say_what_to_do() {
        let d = |e| capture_notice(&e);
        let s = |t: &str| Some(Notice::Degraded(t.to_string()));
        assert_eq!(d(CaptureError::NeedsPermission), s("Screen recording isn't allowed · allow it in System Settings"));
        assert_eq!(d(CaptureError::NeedsRelaunch), s("Screen recording was just allowed · relaunch to use it"));
        assert_eq!(d(CaptureError::Revoked), s("Screen recording was turned off · turn it on in System Settings"));
        assert_eq!(d(CaptureError::Unsupported), s("Screenshots aren't supported here · notes save without them"));
        assert_eq!(d(CaptureError::Failed("discarded".into())), None);
        assert_eq!(d(CaptureError::Failed("timeout".into())), s("Screenshot failed · the note saves without it"));
        assert_eq!(d(CaptureError::Environment("ocr spawn".into())), s("Screenshot failed · the note saves without it"));
    }
}

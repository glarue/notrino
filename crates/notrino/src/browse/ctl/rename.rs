//! Renaming a tag in every note, on `BrowseCtl`. "Rename tag…" (a Tag page's ⋯ menu, a pill's menu, a sidebar tag
//! row's right-click) opens the tag field (`add.rs`) on the tag as it shows there, selected. The line under it says
//! what the name typed would do, from the loader's count (`Request::RenameCount`): "Renames #hobby in 12 notes", or, when
//! notes have the new tag already, "Merges #soup into #hobby, which 5 notes already have" (a merge can't be split back).
//! Rename runs `rename_tag_logic` on the copy thread (`Op::RenameTag`), one note at a time, each one write under the
//! note's lock: the window never waits for it, and other saves go on meanwhile. While it runs, the status line counts
//! the notes done ("Renaming… 4 of 12": `rename_tick`). Once it lands, the line says how many notes changed and how
//! many couldn't be, and the new tag's page takes the old one's place.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use notrino_core::tags::valid_tag_name;

use super::add::{field_name, item, FieldFor, MenuAction};
use super::BrowseCtl;
use crate::browse::loader::Request;
use crate::browse::model::{MENU_RENAME, TAG_MENU};
use crate::browse::nav::Page;
use crate::browse::sidebar::SideKind;
use crate::error::{AppError, Notice, Op};
use crate::note_actions::{rename_tag_logic, RenameProgress, Renamed};
use crate::service;

/// The menu item that renames a tag, on each menu that offers it.
pub(super) const RENAME_TAG: &str = TAG_MENU[MENU_RENAME];
/// The line under the field until the loader first counts (a bulk change's too).
pub(super) const COUNTING: &str = "Counting…";

/// Rename takes `name` (the field's: `field_name`) for the tag `key`, which the field opened on as `display`: it is a
/// tag (`valid_tag_name`), it isn't the tag as it is, and it isn't under it (a tag can't go inside itself). A change of
/// case only is a rename.
pub(super) fn rename_ok(key: &str, display: &str, name: &str) -> bool {
    valid_tag_name(name) && name != display && !name.to_lowercase().starts_with(&format!("{key}/"))
}

/// "1 note", "12 notes".
pub(super) fn notes(n: usize) -> String {
    if n == 1 {
        "1 note".into()
    } else {
        format!("{n} notes")
    }
}

/// The line under the field for `display` renamed `name`: the notes it rewrites (`touched`), or, when `merged` notes
/// have the new tag already, the merge.
fn rename_line(display: &str, name: &str, touched: usize, merged: usize) -> String {
    match merged {
        0 => format!("Renames #{display} in {}", notes(touched)),
        1 => format!("Merges #{display} into #{name}, which 1 note already has"),
        n => format!("Merges #{display} into #{name}, which {n} notes already have"),
    }
}

/// The line a landed rename leaves: how many notes changed, and how many couldn't be (renaming again finishes them).
fn renamed_notice(r: Renamed) -> Notice {
    match r.skipped {
        0 => Notice::Success(format!("Renamed in {}", notes(r.changed))),
        n => Notice::Degraded(format!("Renamed in {} · {n} couldn't be changed", notes(r.changed))),
    }
}

impl BrowseCtl {
    /// A right-click on sidebar row `i`: a tag's menu opens at `x`, `y` in the window, "Rename tag…" (for the tag as
    /// the row shows it). No other row has one.
    pub(crate) fn side_menu(&self, i: usize, x: f32, y: f32) {
        let tag = {
            let s = self.side.borrow();
            let row = s.row(i).filter(|r| r.kind == SideKind::Tag);
            row.and_then(|r| r.label.strip_prefix('#')).map(str::to_owned)
        };
        if let Some(tag) = tag {
            self.show_menu(None, vec![item(RENAME_TAG, MenuAction::RenameTag(tag))], x, y);
        }
    }

    /// The tag field opens at `x`, `y` in the window to rename the tag `display` (its key is it lowercased) in every
    /// note, holding it, selected: typing replaces it.
    pub(super) fn open_rename(&self, display: &str, x: f32, y: f32) {
        let for_ = FieldFor::RenameTag { key: display.to_lowercase(), display: display.to_owned() };
        self.open_tag_field(for_, display, x, y);
    }

    /// The loader is asked what renaming the tag `key` to `name` would touch (`Request::RenameCount`). Until it first
    /// answers, the line says "Counting…"; after, the last answer stays until the next.
    pub(super) fn count_rename(&self, key: &str, name: &str) {
        let gen = self.rename_gen.get() + 1;
        self.rename_gen.set(gen);
        if let Some(w) = self.win.upgrade().filter(|w| w.get_tag_field_line().is_empty()) {
            w.set_tag_field_line(COUNTING.into());
        }
        self.loader.request(Request::RenameCount { gen, old: key.to_owned(), new_key: name.to_lowercase() });
    }

    /// The loader's count for the newest request (an older one's is dropped), while the tag field is open for a rename:
    /// the line under it says what Rename would do to the name in the field (`rename_line`), and the field keeps the
    /// notes it rewrites for Rename's progress. A failed count (logged) leaves no line.
    pub(super) fn rename_counted(&self, gen: u64, counts: Result<(usize, usize), AppError>) {
        if gen != self.rename_gen.get() {
            return;
        }
        let Some(w) = self.win.upgrade() else { return };
        let line = {
            let mut field = self.field.borrow_mut();
            let Some(f) = field.as_mut() else { return };
            let FieldFor::RenameTag { display, .. } = &f.for_ else { return };
            match counts {
                Ok((touched, merged)) => {
                    let line = rename_line(display, field_name(&w.get_tag_field_text()), touched, merged);
                    f.touched = Some(touched);
                    line
                }
                Err(_) => String::new(),
            }
        };
        w.set_tag_field_line(line.into());
    }

    /// Rename takes `name` for the tag `key`: the block being edited is finished first (`commit_then`; until it is,
    /// nothing is renamed), and a delete waiting for its Undo commits now (`commit_trash`, as another delete does: a
    /// rename rewriting its note would change its stamp, and the delete would keep it). Then `rename_tag_logic` runs on
    /// the copy thread (`copy_run`, as `Op::RenameTag`) once the I/O worker has run that commit
    /// (`wait_for_io_sent`), and nothing waits for it. It counts the notes it
    /// has done, out of the field's count (`touched`) until it counts them itself, and the next tick puts that on the
    /// line (`rename_tick`: a short rename lands first, with no count shown); it lands through the hop
    /// (`rename_landed`). Done, or failed once it got past its first note (it stopped partway: notes changed), the app
    /// hears of it, the window open or not (`tell_notes_written`); one that wrote nothing (its index read failed, the
    /// folder stopped at its first note, its job never ran) tells it nothing. One that never started (a write the notes
    /// folder hasn't answered still runs, the delete's commit among them) says so, as a failed one does.
    pub(super) fn rename_tag(&self, key: &str, name: String, touched: Option<usize>) {
        let (again, name_again) = (key.to_owned(), name.clone());
        if !self.commit_then(move |b| b.rename_tag(&again, name_again, touched)) {
            return;
        }
        if let Some(p) = self.take_trash() {
            self.commit_trash(p);
        }
        let progress = Arc::new(RenameProgress::default());
        progress.total.store(touched.unwrap_or(0), Ordering::Relaxed);
        let (old, new_key) = (key.to_owned(), name.to_lowercase());
        let (st, p, k) = (self.st.clone(), progress.clone(), old.clone());
        let job = move || {
            // The delete committed above runs on the I/O worker: it goes first.
            service::wait_for_io_sent(&st);
            rename_tag_logic(&st, &k, &name, &p)
        };
        match service::copy_run(&self.st, Op::RenameTag) {
            Err(e) => self.rename_landed(&old, &new_key, Err(e)),
            Ok(copy) => {
                *self.renaming.borrow_mut() = Some(progress.clone());
                let hop = self.hop();
                // Landing from the copy thread however soon it ends (`run_then`).
                copy.run_then(job, move |r| {
                    hop(Box::new(move |b: &BrowseCtl| {
                        // Its own count: another rename sent after it may still be running.
                        let mut renaming = b.renaming.borrow_mut();
                        if renaming.as_ref().is_some_and(|q| Arc::ptr_eq(q, &progress)) {
                            renaming.take();
                        }
                        drop(renaming);
                        // Done, or stopped past its first note: notes may have changed.
                        let wrote = r.is_ok() || progress.done.load(Ordering::Relaxed) > 0;
                        b.rename_landed(&old, &new_key, r);
                        if wrote {
                            b.tell_notes_written();
                        }
                    }))
                });
            }
        }
    }

    /// From `tick`: while a rename runs, the status line counts the notes it has done ("Renaming… 4 of 12"), kept
    /// through reloads nobody asked for (`kept`). It takes a free line or the stalled one, never another write's.
    pub(super) fn rename_tick(&self) {
        let Some(p) = self.renaming.borrow().clone() else { return };
        if !(self.kept.get() == Some(Op::RenameTag) || self.stalled.get() || self.line_text.borrow().is_empty()) {
            return;
        }
        let line = format!("Renaming… {} of {}", p.done.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed));
        self.set_status(&line, false);
        self.stalled.set(false);
        self.kept.set(Some(Op::RenameTag));
    }

    /// A rename of the tag `old` to the key `new_key` landed. Done, the old tag's page, while it is the current page,
    /// is replaced by the new one's in the history (Back never leads to the emptied page), once the block being edited
    /// is finished (`commit_quietly`; a change of case only loads it again); else the page on show loads again where it
    /// is, and the sidebar with it (`notes_changed`). The line says how many notes changed (a success notice) and how
    /// many couldn't be (a degraded one, which lasts longer), for its time (`timed_status`). Failed, the page loads
    /// again where it is (notes may have changed: renaming again finishes it) and the blocked line says why. Either line
    /// is kept through the reload (`kept`). While the window is hidden, the line goes where notices go then
    /// (`hidden_notice`).
    fn rename_landed(&self, old: &str, new_key: &str, r: Result<Renamed, AppError>) {
        if !self.open.get() {
            let f = self.hidden_notice.borrow().clone();
            return f(r.map_or_else(|e| Notice::Blocked(e.message()), renamed_notice));
        }
        match r {
            Ok(r) => {
                let on_old = self.history.borrow().current().page == Page::Tag(old.to_owned());
                if on_old && new_key != old && self.commit_quietly() {
                    self.history.borrow_mut().replace_current(Page::Tag(new_key.to_owned()));
                    self.show_current();
                } else {
                    self.notes_changed();
                }
                // Not the editor's line (`notice`): typing, entering a block or a save landing leaves it.
                self.timed_status(&renamed_notice(r));
                self.kept.set(Some(Op::RenameTag));
            }
            Err(e) => {
                self.notes_changed();
                self.set_kept_status(&e.message(), Op::RenameTag);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rename is off for no tag, the tag as it is, and a tag under it; a change of case, another tag that starts the
    /// same, and a tag that holds the old one's name further down are renames.
    #[test]
    fn rename_takes_a_new_tag_never_the_same_or_one_inside_it() {
        for name in ["", "a b", "12", "hobby", "hobby/x", "HOBBY/x", "hobby-"] {
            assert!(!rename_ok("hobby", "hobby", name), "{name:?}");
        }
        for name in ["HOBBY", "hobbyx", "art/hobby", "art"] {
            assert!(rename_ok("hobby", "hobby", name), "{name:?}");
        }
        assert!(rename_ok("hobby", "HOBBY", "hobby"), "back to lower case");
    }

    /// The line, singular for one note.
    #[test]
    fn the_lines_count_notes() {
        assert_eq!(rename_line("hobby", "art", 1, 0), "Renames #hobby in 1 note");
        assert_eq!(rename_line("hobby", "art", 12, 0), "Renames #hobby in 12 notes");
        assert_eq!(rename_line("soup", "hobby", 3, 1), "Merges #soup into #hobby, which 1 note already has");
        assert_eq!(rename_line("soup", "hobby", 3, 5), "Merges #soup into #hobby, which 5 notes already have");
        assert_eq!(renamed_notice(Renamed { changed: 1, skipped: 0 }), Notice::Success("Renamed in 1 note".into()));
        assert_eq!(
            renamed_notice(Renamed { changed: 10, skipped: 2 }),
            Notice::Degraded("Renamed in 10 notes · 2 couldn't be changed".into())
        );
    }
}

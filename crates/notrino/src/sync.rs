//! The sync worker (`notrino_app::sync`), with its tests that need the app wired (`app::key_tests`).
pub use notrino_app::sync::*;

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::app::key_tests::{captured, wired_with};
    use crate::watch;
    use notrino_core::syncer::Ran;
    use std::path::PathBuf;
    use std::time::Duration;

    /// A merge the engine writes is an own write the watcher skips: the worker indexes it, then tells the app.
    #[test]
    fn a_merge_reaches_the_index_and_the_ui() {
        let (s, x, y) = (note("one\ntwo\n"), note("one\ntwo\nwalrus\n"), note("one\nkestrel\ntwo\n"));
        let (d, _ui, ctl) = wired_with(|st| {
            st.history.set_seeded(0);
            pair(st, &s, &x, &y);
        });
        let st = ctl.st.clone();
        let rx = worker(&st);
        watch::on_batch(&st, &landed(), || {});
        let ran = rx.recv_timeout(Duration::from_secs(5)).expect("the worker told the app");
        assert!(ran.written.contains(&PathBuf::from(NOTE)), "{ran:?}");
        assert_eq!((found(&st, "walrus"), found(&st, "kestrel")), (1, 1), "the index holds both lines");
        assert!(!d.path().join(COPY).exists(), "the copy went to the Trash");
        ctl.sync_ran(!ran.new_choices.is_empty());
        assert!(captured().is_empty(), "a merge is silent");
    }

    /// A pair that waits for a choice toasts once: a later run that finds it again says nothing.
    #[test]
    fn a_new_choice_toasts_once() {
        let s = note("one\ntwo\nthree\n");
        let (x, y) = (note("one\ntwo from there\nthree\n"), note("one\ntwo from here\nthree\n"));
        let (_d, _ui, ctl) = wired_with(|st| {
            st.history.set_seeded(0);
            pair(st, &s, &x, &y);
        });
        let st = ctl.st.clone();
        let rx = worker(&st);
        let toasts = || captured().iter().filter(|t| *t == NEEDS_CHOICE).count();
        watch::on_batch(&st, &landed(), || {});
        jobs(&st).settle();
        for ran in rx.try_iter() {
            ctl.sync_ran(!ran.new_choices.is_empty());
        }
        assert_eq!((st.syncer.choices().len(), toasts()), (1, 1), "{:?}", captured());
        // The watcher hears the pair again: it's found again, and nothing new is told.
        watch::on_batch(&st, &landed(), || {});
        jobs(&st).settle();
        let again: Vec<Ran> = rx.try_iter().collect();
        assert!(again.iter().all(|r| r.new_choices.is_empty()), "{again:?}");
        for ran in again {
            ctl.sync_ran(!ran.new_choices.is_empty());
        }
        assert_eq!((st.syncer.choices().len(), toasts()), (1, 1), "{:?}", captured());
    }
}

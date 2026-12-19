//! Background OCR of saved screenshots, on its own thread (`OcrQueue`): Vision can take many seconds, so never on the
//! main thread, nor on the notes folder's I/O worker, where saves would wait behind it. A save that wrote a screenshot
//! queues its note (`queue_saved`); at launch, once the catch-up has filled the index, a sweep reads up to `SWEEP_CAP`
//! screenshots still pending (after a crash, say). A screenshot OCR failed on `OCR_TRIES` times is no longer pending; a
//! recognizer that couldn't run at all (`CaptureError::Environment`) fails no screenshot.
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, OnceLock, Weak};
use std::thread;

use notrino_core::store::OCR_TRIES;

use crate::appstate::AppState;
use crate::health::Area;
use crate::platform::CaptureError;
use crate::service::{index_saved, Saved};

/// How many screenshots one sweep reads at most: the launch's, and each `OcrQueue::sweep_again`.
pub const SWEEP_CAP: usize = 50;

/// What `run_up_to` did.
struct Ran {
    /// Images the recognizer gave a result for (text, or that it can't read them).
    tried: usize,
    /// Nothing else is worth trying now: this platform has no recognizer (`CaptureError::Unsupported`), or it couldn't
    /// run (`CaptureError::Environment`).
    stop: bool,
    /// The note was indexed again.
    reindexed: bool,
}

/// OCRs every screenshot of `note_rel` still pending (`NoteStore::pending_ocr`), then reindexes the note. Returns how
/// many images it tried. A recognizer that fails an image counts a try in the screenshot's failure marker
/// (`NoteStore::note_ocr_failure`) and one against OCR (`Area::Ocr`), and a reading clears that count; a platform
/// without a recognizer is neither. A recognizer that couldn't run (its helper didn't start, timed out, or ended
/// without a result: `CaptureError::Environment`) says nothing about the image: it counts against OCR, writes no
/// marker, tries nothing more, and the screenshot is read again next time. So is one whose sidecar can't be written.
/// Errors are logged and skipped. Nothing while `ocr_enabled` is off.
pub fn run_for(st: &AppState, note_rel: &Path) -> usize {
    run_up_to(st, note_rel, usize::MAX).tried
}

/// `run_for`, trying at most `limit` images. The note is indexed again when a sidecar was written, when a screenshot
/// reached its last try, or when nothing was pending: the index then stops listing it as pending.
fn run_up_to(st: &AppState, note_rel: &Path, limit: usize) -> Ran {
    let mut ran = Ran { tried: 0, stop: false, reindexed: false };
    if limit == 0 || !st.settings.get().ocr_enabled {
        return ran;
    }
    let note = match st.parse_file(note_rel) {
        Ok(n) => n,
        Err(e) => {
            log::warn!("ocr read {}: {e}", note_rel.display());
            return ran;
        }
    };
    let pending = st.store.pending_ocr(&note);
    let mut reindex = pending.is_empty();
    for a in pending {
        if ran.tried == limit {
            break;
        }
        let Some(png_path) = st.store.attachment_path(note_rel, &a.file) else { continue };
        let text = match st.ocr.recognize_path(&png_path) {
            Ok(t) => {
                st.health.ok(Area::Ocr);
                t
            }
            Err(CaptureError::Unsupported) => {
                ran.stop = true;
                break;
            }
            Err(CaptureError::Environment(e)) => {
                log::warn!("ocr {}: the recognizer couldn't run ({e}); trying again later", png_path.display());
                st.health.failed(Area::Ocr);
                ran.stop = true;
                break;
            }
            Err(e) => {
                ran.tried += 1;
                log::warn!("ocr {}: {e:?}", png_path.display());
                st.health.failed(Area::Ocr);
                match st.store.note_ocr_failure(note_rel, &a) {
                    Ok(n) if n >= OCR_TRIES => {
                        log::warn!("ocr {}: gave up after {n} tries", png_path.display());
                        reindex = true;
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("ocr failure marker {}: {e}", png_path.display()),
                }
                continue;
            }
        };
        ran.tried += 1;
        match st.store.write_ocr(note_rel, &a, text.trim()) {
            Ok(()) => reindex = true,
            Err(e) => log::warn!("ocr write {}: {e}", note_rel.display()),
        }
    }
    if reindex {
        index_saved(st, note_rel);
        ran.reindexed = true;
    }
    ran
}

/// A sweep: OCRs what the index lists as still pending, oldest note first, until `cap` images were tried or the
/// recognizer can't go on (`run_up_to`'s `stop`). Returns how many were. Nothing while `ocr_enabled` is off.
pub fn sweep(st: &AppState, cap: usize) -> usize {
    if cap == 0 || !st.settings.get().ocr_enabled {
        return 0;
    }
    let pending = match st.with_index(|ix| ix.ocr_pending()) {
        Ok(v) => v,
        Err(e) => {
            log::warn!("ocr sweep: {e}");
            return 0;
        }
    };
    let mut tried = 0;
    for rel in pending {
        if tried >= cap {
            break;
        }
        let ran = run_up_to(st, &rel, cap - tried);
        tried += ran.tried;
        if ran.stop {
            break;
        }
    }
    tried
}

/// Queues the note of a save that wrote a screenshot (`Saved::shot`) on the OCR worker (`AppState::ocr_jobs`). Called
/// where the save ran, as it returns, so a save that finished late queues its note too. Without a worker (tests) it
/// does nothing.
pub fn queue_saved(st: &AppState, saved: &Saved) {
    if saved.shot {
        queue_note(st, &saved.rel);
    }
}

/// Queues `rel`, a note a save just wrote a screenshot into, on the OCR worker (`AppState::ocr_jobs`): compose's and an
/// append's (`queue_saved`), or an edit's a screenshot went into (`NoteCtl::save`). Without a worker (tests) it does
/// nothing.
pub fn queue_note(st: &AppState, rel: &Path) {
    if let Some(q) = st.ocr_jobs.get() {
        q.enqueue(rel.to_path_buf());
    }
}

/// One job for the worker.
enum Job {
    /// `run_for` the note.
    Note(PathBuf),
    /// `sweep` up to `SWEEP_CAP`.
    Sweep,
    /// Answers once the jobs sent before it have run (`OcrQueue::settle`).
    #[cfg(any(test, feature = "test-support"))]
    Settle(mpsc::Sender<()>),
}

/// What the worker runs once a job indexed a note again (`OcrQueue::set_on_indexed`), on its thread.
type OnIndexed = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

/// The OCR worker: one thread, `notrino-ocr`, one job at a time in the order queued. It holds the state weakly (the
/// state holds the queue: `AppState::ocr_jobs`) and ends once the queue is dropped.
pub struct OcrQueue {
    tx: mpsc::Sender<Job>,
    st: Weak<AppState>,
    on_indexed: OnIndexed,
}

impl OcrQueue {
    /// Starts `notrino-ocr`. It serves `enqueue` at once; its sweeps wait to be asked for: the launch sweep, of up to
    /// `SWEEP_CAP` images, once the launch catch-up has filled the index (`launch_sweep`), and, after it, a sweep for
    /// what its cap left (`sweep_again`).
    pub fn start(st: Arc<AppState>) -> OcrQueue {
        let (tx, rx) = mpsc::channel();
        let weak = Arc::downgrade(&st);
        let (w, on_indexed) = (weak.clone(), OnIndexed::default());
        let hook = on_indexed.clone();
        // As the I/O worker's: a process that can't start a thread can't run the app.
        thread::Builder::new().name("notrino-ocr".into()).spawn(move || serve(&w, rx, &hook)).expect("start the OCR thread");
        OcrQueue { tx, st: weak, on_indexed }
    }

    /// What runs, on the worker, once a job indexed a note again (the text it read is searchable): in the app, the
    /// browse window reloads its page. Set once.
    pub fn set_on_indexed(&self, f: impl Fn() + Send + Sync + 'static) {
        if self.on_indexed.set(Box::new(f)).is_err() {
            log::warn!("the OCR worker's indexed hook was already set");
        }
    }

    /// Queues `rel`, a note a save wrote a screenshot into, unless `ocr_enabled` is off.
    pub fn enqueue(&self, rel: PathBuf) {
        if self.st.upgrade().is_some_and(|st| st.settings.get().ocr_enabled) {
            let _ = self.tx.send(Job::Note(rel));
        }
    }

    /// Queues the launch sweep (`sweep(SWEEP_CAP)`): `watch::spawn_launch_work` asks for it once its catch-up has filled
    /// the index, which lists what is pending only from then on (a fresh one, or one in memory, is empty before).
    pub fn launch_sweep(&self) {
        let _ = self.tx.send(Job::Sweep);
    }

    /// Queues one more sweep of up to `SWEEP_CAP` images: what the last one's cap left, and what failed since (the
    /// wake sweep).
    pub fn sweep_again(&self) {
        let _ = self.tx.send(Job::Sweep);
    }

    /// Waits until the jobs queued before have run.
    #[cfg(any(test, feature = "test-support"))]
    pub fn settle(&self) {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Job::Settle(tx)).unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(60)).expect("the OCR worker settles");
    }
}

/// The worker's loop: each job runs with the state, while there is one, and `on_indexed` after a job that indexed a note
/// again (a sweep that read any screenshot counts). A job's panic is logged and never ends it.
fn serve(st: &Weak<AppState>, rx: mpsc::Receiver<Job>, on_indexed: &OnIndexed) {
    for job in rx {
        #[cfg(any(test, feature = "test-support"))]
        if let Job::Settle(done) = job {
            let _ = done.send(());
            continue;
        }
        let Some(st) = st.upgrade() else { return };
        let ran = panic::catch_unwind(AssertUnwindSafe(|| match job {
            Job::Note(rel) => run_up_to(&st, &rel, usize::MAX).reindexed,
            Job::Sweep => sweep(&st, SWEEP_CAP) > 0,
            #[cfg(any(test, feature = "test-support"))]
            Job::Settle(_) => false,
        }));
        match ran {
            Ok(true) => {
                if let Some(f) = on_indexed.get() {
                    f();
                }
            }
            Ok(false) => {}
            Err(_) => log::error!("an OCR job panicked"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::fakes::{FakeCapture, FakeOcr};
    use crate::platform::{CaptureError, TextRecognizer};
    use crate::service;
    use notrino_core::store::{NewAttachment, OCR_TRIES};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn state(ocr_enabled: bool) -> (tempfile::TempDir, AppState) {
        let d = tempfile::tempdir().unwrap();
        let settings = notrino_core::Settings { root: d.path().to_path_buf(), ocr_enabled, ..Default::default() };
        let mut st = AppState::open(settings).unwrap();
        st.ocr = Arc::new(FakeOcr("marigold".into()));
        st.capturer = Arc::new(FakeCapture::granted());
        (d, st)
    }

    fn note_with_shot(st: &AppState) -> std::path::PathBuf {
        let now = chrono::Local::now().fixed_offset();
        let png = notrino_core::image::encode_png(&notrino_core::image::Frame { width: 2, height: 2, rgba: vec![9; 16].into() }).unwrap();
        let r = st.store.create("cell stuff", &[NewAttachment::Screenshot { png: std::sync::Arc::new(png), captured: now }], None, now).unwrap();
        r.rel_path
    }

    /// A recognizer that fails every image, counting its calls.
    struct Failing(AtomicUsize, CaptureError);

    impl TextRecognizer for Failing {
        fn recognize_png(&self, _png: &[u8]) -> Result<String, CaptureError> {
            self.0.fetch_add(1, SeqCst);
            Err(self.1.clone())
        }
    }

    /// The app on a temp folder, shared like `app::run`'s, with its OCR worker started.
    fn queued(ocr_enabled: bool) -> (tempfile::TempDir, Arc<AppState>) {
        let (d, st) = state(ocr_enabled);
        let st = Arc::new(st);
        assert!(st.ocr_jobs.set(OcrQueue::start(st.clone())).is_ok());
        (d, st)
    }

    /// A compose save with a fresh screenshot, queued for OCR as the app queues it.
    fn save_with_shot(st: &AppState) -> service::Saved {
        st.shots.capture(&*st.capturer, false, chrono::Local::now().fixed_offset()).unwrap();
        let saved = service::save_logic(st, "look at this", None, true, &[], chrono::Local::now().fixed_offset()).unwrap();
        assert!(saved.shot);
        service::index_saved(st, &saved.rel);
        queue_saved(st, &saved);
        saved
    }

    #[test]
    fn ocr_job_writes_sidecar_and_indexes() {
        let (_d, st) = state(true);
        let rel = note_with_shot(&st);
        index_saved(&st, &rel);
        assert!(st.index().search("marigold", 10).unwrap().is_empty());
        assert_eq!(run_for(&st, &rel), 1);
        let hits = st.index().search("marigold", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].in_ocr);
        assert!(st.index().ocr_pending().unwrap().is_empty());
        assert_eq!(run_for(&st, &rel), 0, "nothing left to read");
    }

    /// A note the worker indexes again after reading its screenshot runs the hook (`set_on_indexed`: in the app, the
    /// browse window reloads its page); a sweep that finds nothing to read doesn't.
    #[test]
    fn a_reindex_after_ocr_runs_the_indexed_hook() {
        let (_d, st) = queued(true);
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let q = st.ocr_jobs.get().unwrap();
        q.set_on_indexed(move || {
            n2.fetch_add(1, SeqCst);
        });
        save_with_shot(&st);
        q.settle();
        assert_eq!(n.load(SeqCst), 1);
        assert_eq!(st.index().search("marigold", 10).unwrap().len(), 1, "after the index has the text");
        q.sweep_again();
        q.settle();
        assert_eq!(n.load(SeqCst), 1, "nothing was pending");
    }

    #[test]
    fn ocr_disabled_skips() {
        let (_d, st) = state(false);
        let rel = note_with_shot(&st);
        index_saved(&st, &rel);
        assert_eq!(run_for(&st, &rel), 0);
        assert_eq!(sweep(&st, SWEEP_CAP), 0);
        assert!(st.index().search("marigold", 10).unwrap().is_empty());
        let n = st.store.read(&rel).unwrap();
        assert_eq!(st.store.pending_ocr(&n).len(), 1);
        // A save with a screenshot is not queued either.
        let (_d, st) = queued(false);
        let saved = save_with_shot(&st);
        st.ocr_jobs.get().unwrap().settle();
        let n = st.store.read(&saved.rel).unwrap();
        assert_eq!(st.store.pending_ocr(&n).len(), 1, "no sidecar");
        assert!(service::search_logic(&st, "marigold", 5).unwrap().is_empty());
    }

    #[test]
    fn sweep_handles_missing_sidecar_after_crash() {
        let (_d, st) = state(true);
        let rel = note_with_shot(&st); // "crashed" before OCR ran
        index_saved(&st, &rel);
        assert_eq!(st.index().ocr_pending().unwrap().len(), 1);
        assert_eq!(sweep(&st, SWEEP_CAP), 1);
        let n = st.store.read(&rel).unwrap();
        assert!(st.store.pending_ocr(&n).is_empty());
        assert!(st.store.ocr_text(&n).contains("marigold"));
    }

    #[test]
    fn a_png_that_keeps_failing_is_marked_after_three_tries() {
        let (_d, mut st) = state(true);
        let fails = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Failed("unreadable".into())));
        st.ocr = fails.clone();
        let rel = note_with_shot(&st);
        index_saved(&st, &rel);
        let tried: Vec<usize> = (0..4).map(|_| run_for(&st, &rel)).collect();
        assert_eq!(tried, [1, 1, 1, 0]);
        assert_eq!(fails.0.load(SeqCst), 3);
        let n = st.store.read(&rel).unwrap();
        assert_eq!(st.store.ocr_failures(&rel, &n.attachments[0]), OCR_TRIES);
        assert!(st.index().ocr_pending().unwrap().is_empty(), "the index stops listing it as pending");
        assert_eq!(sweep(&st, SWEEP_CAP), 0);
    }

    /// Each recognizer failure counts against OCR, and `STREAK` in a row raise its line; a reading clears it. A platform
    /// without a recognizer is neither.
    #[test]
    fn recognizer_failures_count_against_ocr_and_a_reading_clears_them() {
        use crate::error::{AppError, Cause, Op};
        use crate::health::STREAK;
        let (_d, mut st) = state(true);
        st.ocr = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Failed("unreadable".into())));
        let notes: Vec<_> = (0..STREAK).map(|_| note_with_shot(&st)).collect();
        for rel in &notes[..STREAK as usize - 1] {
            run_for(&st, rel);
        }
        assert_eq!(st.health.line(), None);
        st.ocr = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Unsupported));
        run_for(&st, &notes[0]);
        assert_eq!(st.health.line(), None, "no recognizer: not a failure");
        st.ocr = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Failed("unreadable".into())));
        run_for(&st, &notes[STREAK as usize - 1]);
        assert_eq!(st.health.line(), Some(AppError::new(Op::Ocr, Cause::Other).message()), "nor a success");
        st.ocr = Arc::new(FakeOcr("marigold".into()));
        assert_eq!(run_for(&st, &notes[0]), 1);
        assert_eq!(st.health.line(), None);
    }

    /// A recognizer that can't run (its helper didn't start, timed out, or ended without a result) says nothing about
    /// the images: no try is counted and no marker written, the run or sweep stops at the first image, and it counts
    /// against OCR. Once it runs again, the images are read.
    #[test]
    fn a_recognizer_that_cannot_run_marks_nothing_and_stops_the_sweep() {
        use crate::error::{AppError, Cause, Op};
        use crate::health::STREAK;
        let (_d, mut st) = state(true);
        let broken = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Environment("ocr timeout".into())));
        st.ocr = broken.clone();
        let notes: Vec<_> = (0..2)
            .map(|_| {
                let rel = note_with_shot(&st);
                index_saved(&st, &rel);
                rel
            })
            .collect();
        for _ in 0..STREAK {
            assert_eq!(sweep(&st, SWEEP_CAP), 0, "nothing was tried");
        }
        assert_eq!(broken.0.load(SeqCst), STREAK as usize, "each sweep stops at the first image");
        assert_eq!(run_for(&st, &notes[1]), 0);
        assert_eq!(broken.0.load(SeqCst), STREAK as usize + 1);
        for rel in &notes {
            let n = st.store.read(rel).unwrap();
            assert_eq!(st.store.ocr_failures(rel, &n.attachments[0]), 0, "no marker");
            assert_eq!(st.store.pending_ocr(&n).len(), 1);
        }
        assert_eq!(st.index().ocr_pending().unwrap().len(), 2, "both still pending");
        assert_eq!(st.health.line(), Some(AppError::new(Op::Ocr, Cause::Other).message()));
        st.ocr = Arc::new(FakeOcr("marigold".into()));
        assert_eq!(sweep(&st, SWEEP_CAP), 2);
        assert_eq!(st.health.line(), None);
        assert!(st.index().ocr_pending().unwrap().is_empty());
    }

    #[test]
    fn a_recognizer_this_platform_lacks_marks_nothing() {
        let (_d, mut st) = state(true);
        let none = Arc::new(Failing(AtomicUsize::new(0), CaptureError::Unsupported));
        st.ocr = none.clone();
        let rel = note_with_shot(&st);
        index_saved(&st, &rel);
        let other = note_with_shot(&st);
        index_saved(&st, &other);
        assert_eq!((run_for(&st, &rel), run_for(&st, &rel)), (0, 0));
        assert_eq!(sweep(&st, SWEEP_CAP), 0);
        let n = st.store.read(&rel).unwrap();
        assert_eq!(st.store.ocr_failures(&rel, &n.attachments[0]), 0);
        assert_eq!(st.store.pending_ocr(&n).len(), 1);
        assert_eq!(none.0.load(SeqCst), 3, "a sweep stops at the first note");
    }

    #[test]
    fn the_launch_sweep_stops_at_the_cap() {
        let (_d, st) = state(true);
        for _ in 0..3 {
            let rel = note_with_shot(&st);
            index_saved(&st, &rel);
        }
        assert_eq!(st.index().ocr_pending().unwrap().len(), 3);
        assert_eq!(sweep(&st, 2), 2);
        assert_eq!(st.index().ocr_pending().unwrap().len(), 1, "one note still pending");
        assert_eq!(sweep(&st, 2), 1);
        assert!(st.index().ocr_pending().unwrap().is_empty());
        assert_eq!(SWEEP_CAP, 50);
    }

    #[test]
    fn a_save_with_a_screenshot_is_read_on_the_ocr_worker() {
        let (_d, st) = queued(true);
        save_with_shot(&st);
        let deadline = Instant::now() + Duration::from_secs(5);
        while service::search_logic(&st, "marigold", 5).unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the OCR worker didn't read the screenshot within 5 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_launch_sweep_waits_for_the_catch_up() {
        let (_d, st) = queued(true);
        // Written after the index was built, as a fresh or in-memory index is before the catch-up fills it.
        let rel = note_with_shot(&st);
        assert!(st.index().ocr_pending().unwrap().is_empty());
        crate::watch::spawn_launch_work(st.clone(), || {}).join().unwrap();
        st.ocr_jobs.get().unwrap().settle();
        let n = st.store.read(&rel).unwrap();
        assert!(st.store.ocr_text(&n).contains("marigold"));
        assert_eq!(service::search_logic(&st, "marigold", 5).unwrap().len(), 1);
    }

    #[test]
    fn the_worker_ends_with_the_app() {
        let (_d, st) = queued(true);
        let weak = Arc::downgrade(&st);
        st.ocr_jobs.get().unwrap().settle();
        drop(st);
        assert!(weak.upgrade().is_none(), "the worker holds the app weakly");
    }
}

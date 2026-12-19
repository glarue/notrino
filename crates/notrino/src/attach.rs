//! Pictures coming in to be attached: where they come in from (`WaysIn`: the picker and the pasteboard), what a paste
//! attaches (`choose_paste`), which of the files offered are kept, the notices for those skipped and for those that
//! couldn't be copied, and copying them into a note being edited on a thread of their own (`CopyThread`,
//! `attach_to_note`).
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};

use notrino_core::pictures::is_picture_name;
use notrino_core::store::{AttachOutcome, PictureSource, StoreError};

use crate::appstate::AppState;
use crate::error::Notice;
use crate::uiloop::Ui;

/// The line while pictures are being attached and what would follow waits for them: a save carrying them in the panel
/// (`service::run_save_on_copy_thread`), a Browse edit's note being created with them, or their copies into it.
pub const ATTACHING: &str = "Attaching pictures…";

/// What a job on the copy thread gives back, to run on the main thread with the controller `C` that sent it: a copy's
/// lines go into the column, a note created with pictures is taken in.
pub type Landed<C> = Box<dyn FnOnce(&C) + Send>;

/// A job for the copy thread (`CopyThread`): a copy, or a note created with pictures, and what then happens on the main
/// thread.
pub type CopyJob<C> = Box<dyn FnOnce(&AppState) -> Landed<C> + Send>;

/// Runs the controller `C`'s copy jobs on the copy thread, and what each gives back on the main thread: in the app,
/// `on_copy_thread`, reaching the controller through the app's thread-locals; tests hold the jobs and run them when they
/// say (`Held`).
pub type Copier<C> = Rc<dyn Fn(CopyJob<C>)>;

/// A job for the copy thread.
type Job = Box<dyn FnOnce() + Send>;

/// The thread pictures are copied on (`notrino-copy`), started on first use: one job at a time, in the order sent.
/// Nobody waits for a job, and it is apart from the notes folder's other writes (the I/O worker): a copy never holds up
/// a save or a draft, however long it takes (a large RAW, a file in iCloud or on a share). A copy into a note being
/// edited writes only into its `.assets` folder, and its line goes into the note through the column once it lands, so it
/// needs no order with the note's saves. A save that carries pictures runs here whole (a compose save, an append:
/// `service::run_save_on_copy_thread`; a Browse note created with them): the window never waits for it, and its owner
/// starts no other save until it lands.
#[derive(Default)]
pub struct CopyThread {
    tx: Mutex<Option<mpsc::Sender<Job>>>,
    /// Tests: `send` returns only once its job has run (`ends_first`).
    #[cfg(test)]
    ends_first: std::sync::atomic::AtomicBool,
}

impl CopyThread {
    /// Runs `job` on the thread after the jobs sent before it. A job's panic is logged by the panic hook, and the thread
    /// goes on.
    pub fn send(&self, job: impl FnOnce() + Send + 'static) {
        #[cfg(test)]
        if self.ends_first.load(std::sync::atomic::Ordering::Relaxed) {
            let (ran, done) = mpsc::channel::<()>();
            self.send_job(Box::new(move || {
                job();
                let _ = ran.send(());
            }));
            // A job that panicked drops `ran`: this returns then too.
            let _ = done.recv();
            return;
        }
        self.send_job(Box::new(job));
    }

    fn send_job(&self, job: Job) {
        let mut tx = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        // Never `Err`: the thread runs as long as its sender, and a job's panic never ends it.
        let _ = tx.get_or_insert_with(start_copy_thread).send(job);
    }

    /// Tests: from now on, `send` returns only once its job has run there, as when the copy thread outruns the window
    /// (whatever the window does next, the job has ended). Only for jobs that end without the test's help.
    #[cfg(test)]
    pub(crate) fn ends_first(&self) {
        self.ends_first.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Starts the copy thread: it runs each job sent, until its sender is dropped.
fn start_copy_thread() -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    // As `thread::spawn` would: a process that can't start a thread can't run the app.
    std::thread::Builder::new()
        .name("notrino-copy".into())
        .spawn(move || {
            for job in rx {
                let _ = panic::catch_unwind(AssertUnwindSafe(job));
            }
        })
        .expect("start the picture copy thread");
    tx
}

/// Runs `job` on the copy thread (`AppState::copies`), and hands what it gives to `land` on the event loop `ui`
/// (`UiLoop::post`).
pub fn on_copy_thread<T: Send + 'static>(st: &Arc<AppState>, ui: &Ui, job: impl FnOnce(&AppState) -> T + Send + 'static, land: impl FnOnce(T) + Send + 'static) {
    let (worker, ui) = (st.clone(), ui.clone());
    st.copies.send(move || {
        let out = job(&worker);
        ui.post(Box::new(move || land(out)));
    });
}

/// What the pasteboard offers for a paste (`platform::read_paste`): the files on it, whether it holds plain text, and
/// image data, each by its type (a UTI) with its bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasteOffer {
    pub files: Vec<PathBuf>,
    pub has_text: bool,
    pub images: Vec<(String, Vec<u8>)>,
}

/// Pictures a paste brings (`choose_paste`): files, to sort (`sort_files`), or image data pasted.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    Files(Vec<PathBuf>),
    Pasted(PictureSource),
}

/// The types of image data a paste keeps as they are, in the order it takes them, each with the extension it is saved
/// under.
pub const PASTE_IMAGE_TYPES: &[(&str, &str)] =
    &[("public.heic", "heic"), ("public.jpeg", "jpg"), ("public.png", "png"), ("org.webmproject.webp", "webp"), ("com.compuserve.gif", "gif")];

/// Raw TIFF data: a paste takes it only when none of `PASTE_IMAGE_TYPES` is there, as a PNG.
pub const PASTE_TIFF: &str = "public.tiff";

/// What gets the files picked in the dialog (`WaysIn::pick`): none when it was canceled.
pub type Picked = Box<dyn FnOnce(Vec<PathBuf>)>;

/// Asks for pictures in a dialog that is a sheet on the window given (`WaysIn::pick`).
pub type Pick = Rc<dyn Fn(&slint::Window, Picked)>;

/// Where pictures come in from outside the app for "Attach Picture…" and a paste: the system's open dialog
/// (`platform::pick_pictures`) and the pasteboard (`platform::read_paste`). Tests stand in for both (`FakeWaysIn`).
#[derive(Clone)]
pub struct WaysIn {
    /// Asks for pictures in a dialog that is a sheet on the window given.
    pub pick: Pick,
    /// What the pasteboard offers.
    pub paste: Rc<dyn Fn() -> PasteOffer>,
}

impl Default for WaysIn {
    /// The system's. In tests, `FakeWaysIn`'s: a dialog canceled and a pasteboard with nothing on it, so that no test
    /// reaches the system's.
    fn default() -> Self {
        #[cfg(not(test))]
        let ways = WaysIn { pick: Rc::new(crate::platform::pick_pictures), paste: Rc::new(crate::platform::read_paste) };
        #[cfg(test)]
        let ways = Rc::new(FakeWaysIn::default()).ways_in();
        ways
    }
}

/// What a paste of `offer` attaches, in the spec's order: files that include a picture (a Finder copy) are all taken,
/// for `sort_files` to count the rest; files with none paste as text. With no files and no plain text, the first image
/// data in `PASTE_IMAGE_TYPES` order is pasted as it is, else TIFF data, as a PNG. `None`: the paste goes on as text.
pub fn choose_paste(offer: PasteOffer) -> Option<Incoming> {
    let PasteOffer { files, has_text, mut images } = offer;
    if !files.is_empty() {
        let any = files.iter().any(|p| p.file_name().is_some_and(|n| is_picture_name(&n.to_string_lossy())));
        return any.then_some(Incoming::Files(files));
    }
    if has_text {
        return None;
    }
    for (uti, ext) in PASTE_IMAGE_TYPES {
        if let Some(i) = images.iter().position(|(u, _)| u == uti) {
            let bytes = Arc::new(images.swap_remove(i).1);
            return Some(Incoming::Pasted(PictureSource::Pasted { bytes, ext: (*ext).to_string() }));
        }
    }
    let (_, tiff) = images.into_iter().find(|(u, _)| u == PASTE_TIFF)?;
    let png = tiff_to_png(&tiff)?;
    Some(Incoming::Pasted(PictureSource::Pasted { bytes: Arc::new(png), ext: "png".to_string() }))
}

/// TIFF data as a PNG of the same picture: its orientation applied, its color profile kept, quickly compressed (a paste
/// waits for it). `None` when it doesn't decode.
fn tiff_to_png(tiff: &[u8]) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::{DynamicImage, ImageDecoder, ImageEncoder};
    let converted = (|| -> image::ImageResult<Vec<u8>> {
        let mut decoder = image::codecs::tiff::TiffDecoder::new(std::io::Cursor::new(tiff))?;
        let icc = decoder.icc_profile().ok().flatten();
        let orientation = decoder.orientation()?;
        let mut picture = DynamicImage::from_decoder(decoder)?;
        picture.apply_orientation(orientation);
        let mut png = Vec::new();
        let mut encoder = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive);
        if let Some(icc) = icc {
            // Without it the picture still pastes, its colors read as sRGB.
            let _ = encoder.set_icc_profile(icc);
        }
        picture.write_with_encoder(encoder)?;
        Ok(png)
    })();
    converted.inspect_err(|e| log::warn!("pasted TIFF data didn't convert: {e}")).ok()
}

/// Sorts the files offered for attaching (a pick, a paste, a drop): keeps, in order, the regular files (a link counts as
/// what it points to) whose name is a picture's (`is_picture_name`), and counts the rest: folders, other files and
/// anything that isn't there.
pub fn sort_files(files: Vec<PathBuf>) -> (Vec<PathBuf>, usize) {
    let offered = files.len();
    let kept: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| p.file_name().is_some_and(|n| is_picture_name(&n.to_string_lossy())) && std::fs::metadata(p).is_ok_and(|m| m.is_file()))
        .collect();
    let skipped = offered - kept.len();
    (kept, skipped)
}

/// The notice for `n` files skipped because they aren't pictures (`sort_files`); `None` for none.
pub fn skipped_notice(n: usize) -> Option<Notice> {
    let text = match n {
        0 => return None,
        1 => "Didn't attach 1 file · it isn't a picture".to_string(),
        n => format!("Didn't attach {n} files · they aren't pictures"),
    };
    Some(Notice::Degraded(text))
}

/// The notice for the pictures that couldn't be copied, each by its name and the kind of its error: one is named, with
/// why; several are counted. `None` for none.
pub fn failed_notice(failed: &[(String, io::ErrorKind)]) -> Option<Notice> {
    let text = match failed {
        [] => return None,
        [(name, kind)] => {
            let why = match kind {
                io::ErrorKind::NotFound => "it's gone",
                io::ErrorKind::PermissionDenied => "it couldn't be read",
                io::ErrorKind::StorageFull => "the disk is full",
                _ => "it couldn't be copied",
            };
            format!("Couldn't attach {name} · {why}")
        }
        several => format!("Couldn't attach {} pictures", several.len()),
    };
    Some(Notice::Degraded(text))
}

/// The notice for `sources` that were never copied (the note they waited for wasn't made, or its edit ended first): each
/// couldn't be copied (`failed_notice`). `None` for none.
pub fn uncopied_notice(sources: &[PictureSource]) -> Option<Notice> {
    failed_notice(&failed_all(sources, io::ErrorKind::Other).failed)
}

/// The notice for the pictures named `names`, attached to a note that left the editor before their copy landed: one is
/// named, several are counted. `None` for none.
pub fn closed_notice(names: &[String]) -> Option<Notice> {
    let text = match names {
        [] => return None,
        [name] => format!("Didn't attach {name} · the note was closed"),
        several => format!("Didn't attach {} pictures · the note was closed", several.len()),
    };
    Some(Notice::Degraded(text))
}

/// Removes `copies` (`AttachOutcome::copies`), the files an attach made, and nothing else: an attach whose note left
/// the editor before it landed (`NoteStore::take_back`). They are the app's own, just made; the originals are
/// untouched, and so is a copy another attach or a save linked since. One already gone is logged. Runs on the copy
/// thread, after every copy sent before it.
pub fn remove_copies(st: &AppState, copies: &[PathBuf]) {
    st.store.take_back(copies);
}

/// Copies `sources` into the `.assets` folder of the note at `note_rel` (`NoteStore::attach_pictures`). A store error
/// (the path is no note's, the notes folder is gone, the folder can't be made) is an outcome whose `failed` lists every
/// source with that error's kind.
pub fn copy_pictures(st: &AppState, note_rel: &Path, sources: &[PictureSource]) -> AttachOutcome {
    st.store.attach_pictures(note_rel, sources).unwrap_or_else(|e| {
        log::warn!("attaching {} pictures to {}: {e}", sources.len(), note_rel.display());
        failed_all(sources, kind_of(&e))
    })
}

/// Copies `sources` into the `.assets` folder of the note at `note_rel` on the copy thread (`copy_pictures`), without
/// waiting for it; `done` gets the outcome on the event loop `ui` (`on_copy_thread`).
pub fn attach_to_note(st: &Arc<AppState>, ui: &Ui, note_rel: PathBuf, sources: Vec<PictureSource>, done: impl FnOnce(AttachOutcome) + Send + 'static) {
    on_copy_thread(st, ui, move |st| copy_pictures(st, &note_rel, &sources), done);
}

/// An outcome with no lines, every source in `failed` with `kind`.
fn failed_all(sources: &[PictureSource], kind: io::ErrorKind) -> AttachOutcome {
    AttachOutcome { failed: sources.iter().map(|s| (s.name(), kind)).collect(), ..Default::default() }
}

/// The kind of error a store error stands for: an I/O error's own, a path that is no note's `InvalidInput`.
fn kind_of(e: &StoreError) -> io::ErrorKind {
    match e {
        StoreError::Io(e) => e.kind(),
        StoreError::InvalidPath => io::ErrorKind::InvalidInput,
        _ => io::ErrorKind::Other,
    }
}

/// A dialog and a pasteboard for tests (`WaysIn`): the dialog picks `picks` and counts how often it was asked, at once
/// or, while `hold` is on, when the test `answer`s; the pasteboard offers `offer`. By default, a dialog canceled at once
/// and a pasteboard with nothing on it.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeWaysIn {
    pub(crate) picks: std::cell::RefCell<Vec<PathBuf>>,
    pub(crate) asked: std::cell::Cell<usize>,
    pub(crate) offer: std::cell::RefCell<PasteOffer>,
    pub(crate) hold: std::cell::Cell<bool>,
    held: std::cell::RefCell<Option<Picked>>,
}

#[cfg(test)]
impl FakeWaysIn {
    /// These stand-ins, as the ways in.
    pub(crate) fn ways_in(self: &Rc<Self>) -> WaysIn {
        let (p, o) = (self.clone(), self.clone());
        WaysIn {
            pick: Rc::new(move |_, done| {
                p.asked.set(p.asked.get() + 1);
                if p.hold.get() {
                    *p.held.borrow_mut() = Some(done);
                } else {
                    done(p.picks.borrow().clone());
                }
            }),
            paste: Rc::new(move || o.offer.borrow().clone()),
        }
    }

    /// The dialog held open picks `picks` now.
    pub(crate) fn answer(&self) {
        let done = self.held.borrow_mut().take().expect("a dialog held open");
        done(self.picks.borrow().clone());
    }
}

/// Holds the copy thread (`AppState::copies`) until the sender is dropped: what is sent to it meanwhile (a save carrying
/// pictures) waits, as behind a large file's copy.
#[cfg(test)]
pub(crate) fn hold_copy_thread(st: &AppState) -> mpsc::Sender<()> {
    let (go, wait) = mpsc::channel::<()>();
    st.copies.send(move || {
        let _ = wait.recv();
    });
    go
}

/// Copy jobs held until a test runs them (`Copier`): each runs on the test's thread when it says, and what it gives back
/// runs at once, as the copy thread and the event loop would.
#[cfg(test)]
pub(crate) struct Held<C> {
    st: Arc<AppState>,
    jobs: Rc<std::cell::RefCell<std::collections::VecDeque<CopyJob<C>>>>,
}

#[cfg(test)]
impl<C: 'static> Held<C> {
    pub(crate) fn new(st: &Arc<AppState>) -> Self {
        Held { st: st.clone(), jobs: Rc::default() }
    }

    /// A copier (`Copier`) that holds each job here.
    pub(crate) fn copier(&self) -> impl Fn(CopyJob<C>) + 'static {
        let jobs = self.jobs.clone();
        move |job| jobs.borrow_mut().push_back(job)
    }

    /// The oldest job runs, and what it gives back runs on `c`.
    pub(crate) fn land(&self, c: &C) {
        let job = self.jobs.borrow_mut().pop_front().expect("a copy job waiting");
        job(&self.st)(c);
    }

    /// How many jobs are waiting.
    pub(crate) fn len(&self) -> usize {
        self.jobs.borrow().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    fn file(d: &tempfile::TempDir, name: &str) -> PathBuf {
        let p = d.path().join(name);
        std::fs::write(&p, name.as_bytes()).unwrap();
        p
    }

    #[test]
    fn sort_files_keeps_pictures_in_order_and_counts_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let (png, pdf, heic) = (file(&d, "shot.png"), file(&d, "paper.pdf"), file(&d, "IMG_1234.HEIC"));
        let folder = d.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(sort_files(vec![png.clone(), pdf, folder, heic.clone()]), (vec![png, heic], 2));
    }

    #[test]
    fn a_folder_named_like_a_picture_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("Shots.png");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(sort_files(vec![folder.clone()]), (vec![], 1));
        #[cfg(unix)]
        {
            let link = d.path().join("Link.png");
            std::os::unix::fs::symlink(&folder, &link).unwrap();
            assert_eq!(sort_files(vec![link]), (vec![], 1), "a link is what it points to");
            let to_file = d.path().join("Linked.png");
            std::os::unix::fs::symlink(file(&d, "real.png"), &to_file).unwrap();
            assert_eq!(sort_files(vec![to_file.clone()]), (vec![to_file], 0));
        }
    }

    /// The store refusing the attach fails every picture with its error's kind; a note's pictures copy into its
    /// `.assets` folder, each a line, in order.
    #[test]
    fn a_store_error_fails_every_picture_with_its_kind() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let src = tempfile::tempdir().unwrap();
        let png = PictureSource::File(file(&src, "shot.png"));
        let pasted = PictureSource::Pasted { bytes: std::sync::Arc::new(b"bytes".to_vec()), ext: "png".into() };
        let both = [png.clone(), pasted.clone()];
        let refused = copy_pictures(&st, Path::new("../outside.md"), &both);
        let invalid = |n: &str| (n.to_string(), ErrorKind::InvalidInput);
        assert_eq!(refused, AttachOutcome { failed: vec![invalid("shot.png"), invalid("Pasted picture")], ..Default::default() });
        let r = st.store.create("a note", &[], None, chrono::Local::now().fixed_offset()).unwrap();
        let stem = r.rel_path.file_stem().unwrap().to_string_lossy().into_owned();
        let mark = &blake3::hash(b"bytes").to_hex()[..6];
        let lines = vec![format!("![]({stem}.assets/shot.png)"), format!("![]({stem}.assets/pasted-1-{mark}.png)")];
        let assets = d.path().join(r.rel_path.with_extension("assets"));
        let copies = vec![assets.join("shot.png"), assets.join(format!("pasted-1-{mark}.png"))];
        assert_eq!(copy_pictures(&st, &r.rel_path, &both), AttachOutcome { lines, copies, failed: vec![] });
    }

    /// A copy runs on its own thread, in the order sent: a save sent to the I/O worker while one runs isn't queued
    /// behind it, and the worker never stalls for it.
    #[test]
    fn a_copy_runs_on_its_own_thread_and_holds_up_no_save() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (tx, rx) = std::sync::mpsc::channel();
        let t = tx.clone();
        st.copies.send(move || {
            let _ = wait.recv();
            t.send(1).unwrap();
        });
        st.copies.send(move || tx.send(2).unwrap());
        let save = st.io.send(std::time::Duration::from_secs(5), || 7).expect("not refused");
        assert_eq!(save.wait(), 7, "the save isn't behind the copy");
        assert!(!st.io.stalled());
        assert!(rx.try_recv().is_err(), "the copy is still running");
        go.send(()).unwrap();
        let wait = std::time::Duration::from_secs(60);
        assert_eq!((rx.recv_timeout(wait), rx.recv_timeout(wait)), (Ok(1), Ok(2)), "one at a time, in order");
    }

    /// A copy that landed after its note left the editor is taken back: its file goes, its source stays; the notice
    /// says why.
    #[test]
    fn copies_taken_back_leave_the_originals() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let src = tempfile::tempdir().unwrap();
        let original = file(&src, "my shot (1).png");
        let r = st.store.create("a note", &[], None, chrono::Local::now().fixed_offset()).unwrap();
        let o = copy_pictures(&st, &r.rel_path, &[PictureSource::File(original.clone())]);
        let copy = d.path().join(r.rel_path.with_extension("assets")).join("my shot (1).png");
        assert!(copy.is_file());
        remove_copies(&st, &o.copies);
        assert!(!copy.exists() && original.is_file());
        let degraded = |t: &str| Some(Notice::Degraded(t.into()));
        assert_eq!(closed_notice(&[]), None);
        assert_eq!(closed_notice(&["IMG_1.heic".into()]), degraded("Didn't attach IMG_1.heic · the note was closed"));
        assert_eq!(closed_notice(&["a.png".into(), "b.png".into()]), degraded("Didn't attach 2 pictures · the note was closed"));
    }

    /// A picture the note already had is linked, not copied again, so taking that attach back leaves it; so does taking
    /// back the attach that made it, as the later line links it.
    #[test]
    fn taking_back_a_reused_picture_leaves_it() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let src = tempfile::tempdir().unwrap();
        let original = file(&src, "p.png");
        let r = st.store.create("a note", &[], None, chrono::Local::now().fixed_offset()).unwrap();
        let first = copy_pictures(&st, &r.rel_path, &[PictureSource::File(original.clone())]);
        let second = copy_pictures(&st, &r.rel_path, &[PictureSource::File(original)]);
        assert_eq!(first.lines, second.lines);
        assert!(second.copies.is_empty());
        remove_copies(&st, &second.copies);
        assert!(first.copies[0].is_file());
        remove_copies(&st, &first.copies);
        assert!(first.copies[0].is_file(), "the second attach's line links it");
    }

    /// Taking copies back removes the files the attach made and nothing else: once a copy is gone, never another file
    /// its line could also name (another note's `.assets` folder of the same name at the root).
    #[test]
    fn copies_taken_back_are_exactly_those_made() {
        let d = tempfile::tempdir().unwrap();
        let st = AppState::open(notrino_core::Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let src = tempfile::tempdir().unwrap();
        let r = st.store.create("a note", &[], None, chrono::Local::now().fixed_offset()).unwrap();
        let o = copy_pictures(&st, &r.rel_path, &[PictureSource::File(file(&src, "p.png"))]);
        let copy = d.path().join(r.rel_path.with_extension("assets")).join("p.png");
        let stem = r.rel_path.file_stem().unwrap().to_string_lossy().into_owned();
        let other = d.path().join(format!("{stem}.assets")).join("p.png");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, b"another note's").unwrap();
        assert_eq!(o.copies, std::slice::from_ref(&copy));
        std::fs::remove_file(&copy).unwrap();
        remove_copies(&st, &o.copies);
        assert!(other.is_file(), "another note's file stays");
    }

    // ---- what a paste attaches (`choose_paste`), from a fake pasteboard

    /// Image data of type `uti`.
    fn image(uti: &str, bytes: &[u8]) -> (String, Vec<u8>) {
        (uti.to_string(), bytes.to_vec())
    }

    /// A Finder copy of picture files: all the files it holds are taken, the one that isn't a picture too (`sort_files`
    /// counts it), whatever else is on the pasteboard.
    #[test]
    fn picture_files_are_attached() {
        let files = vec![PathBuf::from("/a/IMG_1.HEIC"), PathBuf::from("/a/paper.pdf"), PathBuf::from("/a/shot.png")];
        let offer = PasteOffer { files: files.clone(), has_text: true, images: vec![image("public.tiff", b"icon")] };
        assert_eq!(choose_paste(offer), Some(Incoming::Files(files)));
    }

    /// A Finder copy of a PDF puts the file, its name as text and its icon on the pasteboard: the name pastes as text,
    /// and the icon isn't attached.
    #[test]
    fn a_finder_copy_of_a_pdf_pastes_as_text() {
        let offer = PasteOffer { files: vec![PathBuf::from("/a/paper.pdf")], has_text: true, images: vec![image("public.tiff", b"icon")] };
        assert_eq!(choose_paste(offer), None);
    }

    /// Image data alone is pasted in the first of `PASTE_IMAGE_TYPES` there, whatever the pasteboard's order (JPEG before
    /// PNG), its bytes as they are; TIFF data is taken after any of them.
    #[test]
    fn image_data_without_text_is_pasted_in_its_own_format() {
        let offer = PasteOffer { files: vec![], has_text: false, images: vec![image("public.png", b"png bytes"), image("public.jpeg", b"jpeg bytes")] };
        let pasted = PictureSource::Pasted { bytes: Arc::new(b"jpeg bytes".to_vec()), ext: "jpg".into() };
        assert_eq!(choose_paste(offer), Some(Incoming::Pasted(pasted)));
        for (uti, ext) in PASTE_IMAGE_TYPES {
            let offer = PasteOffer { images: vec![image(PASTE_TIFF, b"tiff"), image(uti, b"data")], ..Default::default() };
            let pasted = PictureSource::Pasted { bytes: Arc::new(b"data".to_vec()), ext: (*ext).into() };
            assert_eq!(choose_paste(offer), Some(Incoming::Pasted(pasted)), "{uti}");
        }
    }

    #[test]
    fn image_data_with_text_pastes_as_text() {
        let offer = PasteOffer { files: vec![], has_text: true, images: vec![image("public.png", b"png bytes")] };
        assert_eq!(choose_paste(offer), None);
    }

    #[test]
    fn text_alone_pastes_as_text() {
        assert_eq!(choose_paste(PasteOffer { files: vec![], has_text: true, images: vec![] }), None);
        assert_eq!(choose_paste(PasteOffer::default()), None, "an empty pasteboard");
    }

    /// Raw TIFF data alone becomes a PNG of the same picture; TIFF data that doesn't decode pastes nothing.
    #[test]
    fn tiff_data_alone_becomes_a_png() {
        let picture = image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([x as u8 * 80, y as u8 * 120, 7, 255]));
        let mut tiff = Vec::new();
        picture.write_to(&mut std::io::Cursor::new(&mut tiff), image::ImageFormat::Tiff).unwrap();
        let offer = PasteOffer { images: vec![image(PASTE_TIFF, &tiff)], ..Default::default() };
        let Some(Incoming::Pasted(PictureSource::Pasted { bytes, ext })) = choose_paste(offer) else { panic!("not pasted") };
        assert_eq!(ext, "png");
        assert_eq!(image::guess_format(&bytes).unwrap(), image::ImageFormat::Png);
        let png = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(png, picture, "the same picture");
        let damaged = PasteOffer { images: vec![image(PASTE_TIFF, b"II*\0 not a tiff")], ..Default::default() };
        assert_eq!(choose_paste(damaged), None);
    }

    #[test]
    fn the_notices_read_as_the_spec_says() {
        let degraded = |t: &str| Some(Notice::Degraded(t.into()));
        assert_eq!(skipped_notice(0), None);
        assert_eq!(skipped_notice(1), degraded("Didn't attach 1 file · it isn't a picture"));
        assert_eq!(skipped_notice(2), degraded("Didn't attach 2 files · they aren't pictures"));
        assert_eq!(failed_notice(&[]), None);
        for (kind, why) in [
            (ErrorKind::NotFound, "it's gone"),
            (ErrorKind::PermissionDenied, "it couldn't be read"),
            (ErrorKind::StorageFull, "the disk is full"),
            (ErrorKind::InvalidInput, "it couldn't be copied"),
            (ErrorKind::Other, "it couldn't be copied"),
        ] {
            assert_eq!(failed_notice(&[("IMG_1234.heic".into(), kind)]), degraded(&format!("Couldn't attach IMG_1234.heic · {why}")), "{kind:?}");
        }
        let two = [("a.heic".to_string(), ErrorKind::NotFound), ("b.jpg".to_string(), ErrorKind::StorageFull)];
        assert_eq!(failed_notice(&two), degraded("Couldn't attach 2 pictures"));
    }
}

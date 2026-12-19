//! Decoding the viewer's pictures on a worker thread of its own, apart from the thumbnail queue: the largest cached
//! thumbnail first, then the copy shown at fit, and the full picture on request, uploaded to the window's GPU when the
//! request carries a handle. The worker holds nothing between jobs; work for a picture already left delivers nothing.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe, UnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::geometry::MAX_TEXTURE;
use super::gpu::{GpuHandle, GpuPicture, UploadError};
use crate::picture_decode::{self, DecodeError};
use crate::pixels::SlintPixels;
use crate::thumbs;

/// Why a picture can't be shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    /// Its file isn't there.
    Gone,
    /// Its file couldn't be read.
    Unreadable,
    /// Its file was read but doesn't decode.
    Damaged,
    /// Its type has no decoder here.
    Unsupported,
}

impl Fail {
    /// The line the viewer shows in place of the picture.
    pub fn line(self) -> &'static str {
        match self {
            Fail::Gone => "Can't show this picture · it's gone",
            Fail::Unreadable => "Can't show this picture · it couldn't be read",
            Fail::Damaged => "Can't show this picture · its file is damaged",
            Fail::Unsupported => "Can't show this picture · its type isn't supported here",
        }
    }
}

impl From<DecodeError> for Fail {
    fn from(e: DecodeError) -> Fail {
        match e {
            DecodeError::Gone => Fail::Gone,
            DecodeError::Unreadable => Fail::Unreadable,
            DecodeError::Damaged => Fail::Damaged,
            DecodeError::Unsupported => Fail::Unsupported,
        }
    }
}

/// What the worker delivers, for the picture `open` named `id`.
pub enum Decoded {
    /// The largest cached thumbnail, ahead of the fit copy.
    Placeholder { id: u64, buf: SharedPixelBuffer<Rgba8Pixel> },
    /// The copy shown at fit: the picture within the size `open` asked for (EXIF applied), never enlarged.
    Fit { id: u64, buf: SharedPixelBuffer<Rgba8Pixel> },
    /// The full picture, as `full` asked: its own size (EXIF applied), or smaller for one longer than a texture.
    Full { id: u64, buf: SharedPixelBuffer<Rgba8Pixel> },
    /// The full picture, as `full` asked with a handle: uploaded on that handle's device, of device generation
    /// `generation`. Only a window still on that generation may draw it.
    FullTexture { id: u64, generation: u64, pic: GpuPicture },
    /// The full picture `full` asked for can't be decoded (its file changed or went since it opened).
    FullFailed { id: u64 },
    /// The picture can't be shown, and why.
    Failed { id: u64, why: Fail },
}

/// The size a picture's buffer has: its own, or scaled so its longer side is `MAX_TEXTURE`.
pub fn capped(px: (u32, u32)) -> (u32, u32) {
    picture_decode::capped(px, MAX_TEXTURE)
}

/// What `decode` makes of `path` for the viewer, or why it can't be shown. A decoder that panics costs that picture, not
/// the worker: it is `Damaged`.
fn decoded(
    path: &Path,
    decode: impl FnOnce() -> Result<SharedPixelBuffer<Rgba8Pixel>, DecodeError> + UnwindSafe,
) -> Result<SharedPixelBuffer<Rgba8Pixel>, Fail> {
    match catch_unwind(decode) {
        Ok(got) => got.map_err(|e| {
            log::debug!("viewer: can't decode {}: {e:?}", path.display());
            Fail::from(e)
        }),
        Err(_) => {
            log::warn!("viewer: decoding {} panicked", path.display());
            Err(Fail::Damaged)
        }
    }
}

/// The copy of `path` shown at fit: within `w` × `h` device px, never enlarged.
fn fit(path: &Path, (w, h): (u32, u32)) -> Result<SharedPixelBuffer<Rgba8Pixel>, Fail> {
    decoded(path, || picture_decode::thumbnail::<SlintPixels>(path, w, h).map(|(buf, _)| buf.0))
}

/// `path` at full size, capped to one texture.
fn full(path: &Path) -> Result<SharedPixelBuffer<Rgba8Pixel>, Fail> {
    decoded(path, || picture_decode::full::<SlintPixels>(path, MAX_TEXTURE).map(|(buf, _)| buf.0))
}

/// `buf` uploaded on `gpu`'s device. An upload that panics costs that texture, not the worker: it is an error.
fn uploaded(gpu: &GpuHandle, buf: &SharedPixelBuffer<Rgba8Pixel>) -> Result<GpuPicture, UploadError> {
    catch_unwind(AssertUnwindSafe(|| gpu.upload(buf))).unwrap_or_else(|_| Err(UploadError::Device("the upload panicked".into())))
}

enum Job {
    Open(u64, PathBuf, (u32, u32)),
    Full(u64, PathBuf, Option<GpuHandle>),
}

/// The worker's side of a `Decoder`.
struct Worker<F> {
    thumbs_dir: Option<PathBuf>,
    current: Arc<AtomicU64>,
    deliver: F,
}

impl<F: Fn(Decoded)> Worker<F> {
    fn run(self, rx: Receiver<Job>) {
        for job in rx {
            match job {
                Job::Open(id, path, size) => self.open(id, &path, size),
                Job::Full(id, path, gpu) => self.full_picture(id, &path, gpu),
            }
        }
    }

    /// Picture `id` is still the one on screen.
    fn is_current(&self, id: u64) -> bool {
        self.current.load(Ordering::SeqCst) == id
    }

    /// Hands `d` over unless picture `id` was left. A `deliver` that panics costs that delivery, not the worker.
    fn send(&self, id: u64, d: Decoded) {
        if self.is_current(id) && catch_unwind(AssertUnwindSafe(|| (self.deliver)(d))).is_err() {
            log::warn!("viewer: the delivery for picture {id} panicked");
        }
    }

    /// The placeholder, then the copy shown at fit, within `size`.
    fn open(&self, id: u64, path: &Path, size: (u32, u32)) {
        if !self.is_current(id) {
            return;
        }
        // A decoder that panics costs that picture, not the worker.
        let cached = self.thumbs_dir.as_deref().and_then(|d| catch_unwind(|| thumbs::largest_cached::<SlintPixels>(d, path).map(|b| b.0)).ok().flatten());
        if let Some(buf) = cached {
            self.send(id, Decoded::Placeholder { id, buf });
        }
        if !self.is_current(id) {
            return;
        }
        match fit(path, size) {
            Ok(buf) => self.send(id, Decoded::Fit { id, buf }),
            Err(why) => self.send(id, Decoded::Failed { id, why }),
        }
    }

    /// The full picture, or word that it can't be decoded. With `gpu`, it goes to the GPU and comes as a texture, or as
    /// the buffer when the upload fails. The buffer and `gpu` go when the job ends, after the delivery.
    fn full_picture(&self, id: u64, path: &Path, gpu: Option<GpuHandle>) {
        if !self.is_current(id) {
            return;
        }
        let buf = match full(path) {
            Ok(buf) => buf,
            Err(_) => {
                self.send(id, Decoded::FullFailed { id });
                return;
            }
        };
        let Some(gpu) = gpu else {
            self.send(id, Decoded::Full { id, buf });
            return;
        };
        // Left while it decoded: no upload.
        if !self.is_current(id) {
            return;
        }
        match uploaded(&gpu, &buf) {
            // Left during the upload: `send` drops the texture.
            Ok(pic) => self.send(id, Decoded::FullTexture { id, generation: gpu.generation(), pic }),
            Err(e) => {
                log::debug!("viewer: picture {id} stays a buffer, its upload failed: {e:?}");
                self.send(id, Decoded::Full { id, buf });
            }
        }
    }
}

/// Decodes the viewer's pictures on the thread `viewer`, one at a time. Dropping it stops the worker once its queue is
/// empty.
pub struct Decoder {
    tx: Sender<Job>,
    /// The id `open` last named, or 0 after `release`: work for any other is stale.
    current: Arc<AtomicU64>,
    /// How many times `full` was called.
    fulls: Cell<u64>,
}

impl Decoder {
    /// Starts the thread `viewer`. `deliver` runs on it. `thumbs_dir`: where placeholders come from.
    pub fn spawn(thumbs_dir: Option<PathBuf>, deliver: impl Fn(Decoded) + Send + 'static) -> Decoder {
        let (tx, rx) = channel();
        let current = Arc::new(AtomicU64::new(0));
        let worker = Worker { thumbs_dir, current: current.clone(), deliver };
        std::thread::Builder::new().name("viewer".into()).spawn(move || worker.run(rx)).expect("viewer thread");
        Decoder { tx, current, fulls: Cell::new(0) }
    }

    /// Picture `id` is on screen now, its copy at fit within `size` device px: every earlier id is stale from this call on.
    pub fn open(&self, id: u64, path: PathBuf, size: (u32, u32)) {
        self.current.store(id, Ordering::SeqCst);
        let _ = self.tx.send(Job::Open(id, path, size));
    }

    /// Picture `id` at full size: uploaded on `gpu`'s device when given (`FullTexture`, or `Full` if the upload fails),
    /// else a buffer (`Full`). Nothing for an id that is stale by the time the worker comes to it. The worker holds `gpu`
    /// only until that job ends.
    pub fn full(&self, id: u64, path: PathBuf, gpu: Option<GpuHandle>) {
        self.fulls.set(self.fulls.get() + 1);
        let _ = self.tx.send(Job::Full(id, path, gpu));
    }

    /// The viewer closed: every picture is stale from this call on (ids start at 1).
    pub fn release(&self) {
        self.current.store(0, Ordering::SeqCst);
    }

    /// How many times `full` was called. For tests.
    pub fn fulls_asked(&self) -> u64 {
        self.fulls.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbs::{self, ThumbCache, THUMB_CACHE_BYTES};
    use crate::viewer::gpu::GpuHandle;
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
    use std::time::Duration;

    /// The longest a test waits on the worker.
    const WAIT: Duration = Duration::from_secs(10);

    /// A delivery and the name of the thread that made it.
    type Got = (Decoded, Option<String>);

    /// A decoder whose deliveries come to the receiver; `after` runs on each one's id once it's sent.
    fn rig_with(thumbs_dir: Option<PathBuf>, after: impl Fn(u64) + Send + 'static) -> (Decoder, Receiver<Got>) {
        let (tx, rx) = mpsc::channel();
        let d = Decoder::spawn(thumbs_dir, move |got| {
            let id = id_of(&got);
            let _ = tx.send((got, std::thread::current().name().map(String::from)));
            after(id);
        });
        (d, rx)
    }

    fn rig(thumbs_dir: Option<PathBuf>) -> (Decoder, Receiver<Got>) {
        rig_with(thumbs_dir, |_| {})
    }

    fn next(rx: &Receiver<Got>) -> Got {
        rx.recv_timeout(WAIT).expect("a delivery within 10 s")
    }

    /// Everything the worker delivers from here on: it stops once `d` is dropped and its queue is empty.
    fn rest(d: Decoder, rx: &Receiver<Got>) -> Vec<String> {
        drop(d);
        let mut out = Vec::new();
        loop {
            match rx.recv_timeout(WAIT) {
                Ok((got, _)) => out.push(what(&got)),
                Err(RecvTimeoutError::Disconnected) => return out,
                Err(RecvTimeoutError::Timeout) => panic!("the worker didn't stop within 10 s"),
            }
        }
    }

    fn id_of(d: &Decoded) -> u64 {
        match *d {
            Decoded::Placeholder { id, .. }
            | Decoded::Fit { id, .. }
            | Decoded::Full { id, .. }
            | Decoded::FullTexture { id, .. }
            | Decoded::FullFailed { id }
            | Decoded::Failed { id, .. } => id,
        }
    }

    /// A delivery in words, its buffer by size.
    fn what(d: &Decoded) -> String {
        let wh = |b: &SharedPixelBuffer<Rgba8Pixel>| format!("{}x{}", b.width(), b.height());
        match d {
            Decoded::Placeholder { id, buf } => format!("Placeholder {id} buf {}", wh(buf)),
            Decoded::Fit { id, buf } => format!("Fit {id} buf {}", wh(buf)),
            Decoded::Full { id, buf } => format!("Full {id} buf {}", wh(buf)),
            Decoded::FullTexture { id, generation, pic } => {
                format!("FullTexture {id} generation {generation} {}x{}", pic.size().0, pic.size().1)
            }
            Decoded::FullFailed { id } => format!("FullFailed {id}"),
            Decoded::Failed { id, why } => format!("Failed {id} {why:?}"),
        }
    }

    /// A blank `w` × `h` PNG named `name` in `dir`.
    fn picture(dir: &Path, name: &str, w: u32, h: u32) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, thumbs::test_png(w, h)).unwrap();
        p
    }

    #[test]
    fn a_picture_opens_at_the_size_asked_on_the_viewer_thread() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 300, 200);
        let (d, rx) = rig(None);
        d.open(1, p.clone(), (150, 100));
        let (got, thread) = next(&rx);
        assert_eq!(what(&got), "Fit 1 buf 150x100");
        assert_eq!(thread.as_deref(), Some("viewer"));
        d.open(2, p, (600, 400));
        assert_eq!(what(&next(&rx).0), "Fit 2 buf 300x200", "never enlarged");
    }

    #[test]
    fn the_full_picture_comes_only_when_asked() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 300, 200);
        let (d, rx) = rig(None);
        d.open(1, p.clone(), (150, 100));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 150x100");
        assert_eq!(d.fulls_asked(), 0);
        d.full(1, p, None);
        assert_eq!(what(&next(&rx).0), "Full 1 buf 300x200");
        assert_eq!(d.fulls_asked(), 1);
    }

    #[test]
    fn a_full_decode_that_fails_says_so_and_nothing_else() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 30, 20);
        let (d, rx) = rig(None);
        d.open(1, p.clone(), (15, 10));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 15x10");
        std::fs::remove_file(&p).unwrap();
        d.full(1, p, None);
        assert_eq!(what(&next(&rx).0), "FullFailed 1");
        assert!(rest(d, &rx).is_empty());
    }

    #[test]
    fn exif_orientation_is_applied() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.jpg");
        thumbs::test_jpeg_with_orientation(&p, 40, 20, 6);
        let (d, rx) = rig(None);
        d.open(1, p.clone(), (20, 40));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 20x40");
        d.full(1, p, None);
        assert_eq!(what(&next(&rx).0), "Full 1 buf 20x40");
    }

    #[test]
    fn a_picture_longer_than_one_texture_is_capped() {
        assert_eq!(capped((1000, 20000)), (819, 16384));
        assert_eq!(capped((300, 200)), (300, 200));
        let t = tempfile::tempdir().unwrap();
        let long = picture(t.path(), "long.png", 20000, 1);
        let (d, rx) = rig(None);
        d.open(1, long.clone(), (100, 1));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 100x1");
        d.full(1, long, None);
        assert_eq!(what(&next(&rx).0), "Full 1 buf 16384x1");
    }

    #[test]
    fn the_largest_cached_thumbnail_comes_first() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 3000, 2000);
        let cache = t.path().join("cache");
        let c = ThumbCache::new(cache.clone(), THUMB_CACHE_BYTES);
        for w in [200, 900] {
            let (tx, made) = mpsc::channel();
            c.request(p.clone(), w, Box::new(move |b: Option<SlintPixels>| tx.send(b.is_some()).unwrap()));
            assert!(made.recv_timeout(WAIT).unwrap());
        }
        let (d, rx) = rig(Some(cache));
        d.open(1, p.clone(), (1500, 1000));
        assert_eq!(what(&next(&rx).0), "Placeholder 1 buf 960x640");
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 1500x1000");

        let empty = t.path().join("empty");
        fs::create_dir(&empty).unwrap();
        for dir in [Some(empty), None] {
            let (d, rx) = rig(dir);
            d.open(1, p.clone(), (1500, 1000));
            assert_eq!(what(&next(&rx).0), "Fit 1 buf 1500x1000");
        }
    }

    #[test]
    fn a_picture_that_cant_be_read_says_why() {
        let t = tempfile::tempdir().unwrap();
        let (d, rx) = rig(None);
        d.open(1, t.path().join("missing.png"), (30, 20));
        assert_eq!(what(&next(&rx).0), "Failed 1 Gone");
        let bad = t.path().join("bad.png");
        fs::write(&bad, b"not a picture").unwrap();
        d.open(2, bad, (30, 20));
        assert_eq!(what(&next(&rx).0), "Failed 2 Damaged");
        // A file that ends partway through is damaged, though the PNG decoder reports it as an I/O error.
        let png = thumbs::test_png(300, 200);
        let cut = t.path().join("cut.png");
        fs::write(&cut, &png[..png.len() / 2]).unwrap();
        d.open(3, cut, (30, 20));
        assert_eq!(what(&next(&rx).0), "Failed 3 Damaged");
        #[cfg(unix)]
        {
            d.open(4, t.path().to_path_buf(), (30, 20));
            assert_eq!(what(&next(&rx).0), "Failed 4 Unreadable");
        }
        // A type the decoder may not read: unsupported where it doesn't, damaged where it does. It's there either way.
        let heic = t.path().join("x.heic");
        fs::write(&heic, b"not a picture").unwrap();
        d.open(5, heic, (30, 20));
        let got = next(&rx).0;
        assert!(matches!(got, Decoded::Failed { id: 5, why: Fail::Unsupported | Fail::Damaged }), "{}", what(&got));
        assert_eq!(Fail::Gone.line(), "Can't show this picture · it's gone");
        assert_eq!(Fail::Unreadable.line(), "Can't show this picture · it couldn't be read");
        assert_eq!(Fail::Damaged.line(), "Can't show this picture · its file is damaged");
        assert_eq!(Fail::Unsupported.line(), "Can't show this picture · its type isn't supported here");
        for f in [Fail::Gone, Fail::Unreadable, Fail::Damaged, Fail::Unsupported] {
            assert_eq!(f.line().matches(" · ").count(), 1, "{f:?}");
        }
    }

    #[test]
    fn a_decode_for_a_picture_left_is_dropped() {
        let t = tempfile::tempdir().unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|n| picture(t.path(), &format!("{n}.png"), 30, 20));
        let (go, gate) = mpsc::channel::<()>();
        let (d, rx) = rig_with(None, move |id| {
            if id == 1 {
                let _ = gate.recv();
            }
        });
        d.open(1, a.clone(), (30, 20));
        // The worker is held inside the delivery for 1 while its full picture is asked for, then 2 and 3 are opened.
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 30x20");
        d.full(1, a, None);
        d.open(2, b, (30, 20));
        d.open(3, c, (30, 20));
        go.send(()).unwrap();
        assert_eq!(rest(d, &rx), ["Fit 3 buf 30x20"]);
    }

    #[test]
    fn release_makes_every_picture_stale() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 30, 20);
        let (go, gate) = mpsc::channel::<()>();
        let (d, rx) = rig_with(None, move |id| {
            if id == 1 {
                let _ = gate.recv();
            }
        });
        d.open(1, p.clone(), (30, 20));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 30x20"); // the worker now waits inside that delivery
        d.full(1, p, None);
        d.release();
        go.send(()).unwrap();
        assert!(rest(d, &rx).is_empty(), "nothing for the picture closed");
    }

    /// A full picture asked for with a handle comes as a texture on its device, in its generation; one the handle can't
    /// upload comes as the buffer. The worker lets go of each handle as its job ends.
    #[test]
    fn a_full_with_a_handle_comes_as_a_texture_and_the_job_lets_go_of_it() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 300, 200);
        let missing = t.path().join("missing.png");
        let (d, rx) = rig(None);
        d.open(1, p.clone(), (150, 100));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 150x100");
        let (h, alive) = GpuHandle::fake(7, false);
        d.full(1, p.clone(), Some(h));
        assert_eq!(what(&next(&rx).0), "FullTexture 1 generation 7 300x200");
        let (h, failing) = GpuHandle::fake(7, true);
        assert!(failing.strong_count() > 0);
        d.full(1, p, Some(h));
        assert_eq!(what(&next(&rx).0), "Full 1 buf 300x200", "a failed upload sends the buffer");
        // A round trip: once a later job is answered, the ones before it are over.
        d.open(2, missing, (1, 1));
        assert_eq!(what(&next(&rx).0), "Failed 2 Gone");
        assert_eq!((alive.strong_count(), failing.strong_count()), (0, 0));
    }

    /// A full picture asked for with a handle, for a picture left before the worker came to it: nothing, no upload, and
    /// the handle let go of.
    #[test]
    fn a_stale_full_with_a_handle_delivers_nothing_and_lets_go_of_it() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 30, 20);
        let (go, gate) = mpsc::channel::<()>();
        let (d, rx) = rig_with(None, move |id| {
            if id == 1 {
                let _ = gate.recv();
            }
        });
        d.open(1, p.clone(), (30, 20));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 30x20"); // the worker now waits inside that delivery
        let (h, alive) = GpuHandle::fake(1, false);
        d.full(1, p.clone(), Some(h));
        d.open(2, p, (30, 20));
        assert!(alive.strong_count() > 0, "the job holds it");
        go.send(()).unwrap();
        assert_eq!(what(&next(&rx).0), "Fit 2 buf 30x20");
        assert_eq!(alive.strong_count(), 0);
        assert!(rest(d, &rx).is_empty());
    }

    #[test]
    fn a_panicking_delivery_does_not_stop_the_worker() {
        let t = tempfile::tempdir().unwrap();
        let p = picture(t.path(), "a.png", 30, 20);
        let (d, rx) = rig_with(None, |id| assert_ne!(id, 1, "a bad delivery"));
        d.open(1, p.clone(), (30, 20));
        assert_eq!(what(&next(&rx).0), "Fit 1 buf 30x20");
        d.open(2, p, (30, 20));
        assert_eq!(what(&next(&rx).0), "Fit 2 buf 30x20");
    }
}

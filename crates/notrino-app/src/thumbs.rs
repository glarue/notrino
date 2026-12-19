//! Thumbnails of the pictures in notes: decoded and downscaled on one worker thread, cached on disk as PNGs.

use std::fs;
use std::io::BufReader;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::SystemTime;

use image::codecs::png::PngDecoder;
use image::{ColorType, DynamicImage, ExtendedColorType, ImageDecoder, ImageFormat};
use notrino_core::cloud;

use crate::picture_decode;
use crate::pixels::Pixels;

/// The most the thumbnail cache keeps on disk.
pub const THUMB_CACHE_BYTES: u64 = 200 * 1024 * 1024;
/// Requested widths are rounded up to a multiple of this, so near sizes share a cache file.
const BUCKET: u32 = 64;
/// The widest bucket `largest_cached` looks for.
const LARGEST_BUCKET: u32 = 4096;

type Deliver<B> = Box<dyn FnOnce(Option<B>) + Send>;

/// A count of openings, shared with the worker, and the one a job is for (`request_while`).
type Gen = (Arc<AtomicU64>, u64);

/// What the worker keeps between jobs.
struct WorkerState {
    dir: Option<PathBuf>,
    total: u64,
    max_bytes: u64,
    decodes: Arc<AtomicUsize>,
}

/// A job's decode, of whatever buffer type it was asked for.
type Run = Box<dyn FnOnce(Option<&mut WorkerState>) + Send>;

/// The worker is one thread for every buffer type, so a job carries its own decode.
enum Job {
    /// `run(Some(state))` decodes, caches and delivers; `run(None)` delivers `None` at once.
    Decode { gen: Option<Gen>, run: Run },
    Prune,
}

/// The tallest a thumbnail gets, whatever the picture's shape.
const MAX_HEIGHT: u32 = 2048;

/// Decodes, downscales and caches thumbnails. Dropping it stops the worker once its queue is empty.
pub struct ThumbCache {
    tx: Sender<Job>,
    decodes: Arc<AtomicUsize>,
    dir: Option<PathBuf>,
}

/// The size of the image as shown (EXIF orientation applied), read from its header. It runs on the main thread as a note
/// opens, so a picture still in the cloud (`cloud::stand_in_at`) is never read: its read would wait for it to download.
/// `None` then, as for a file that can't be read.
pub fn image_size(path: &Path) -> Option<(u32, u32)> {
    size_unless(path, cloud::stand_in_at)
}

/// `image_size`, telling a picture still in the cloud with `stand_in`.
fn size_unless(path: &Path, stand_in: impl Fn(&Path) -> bool) -> Option<(u32, u32)> {
    if stand_in(path) {
        return None;
    }
    picture_decode::size(path)
}

fn bucket(px_w: u32) -> u32 {
    px_w.max(1).div_ceil(BUCKET) * BUCKET
}

/// What `path` is now, for naming its cache files: its mtime in nanoseconds and its length. `None` when they can't be
/// read.
fn stamp(path: &Path) -> Option<(u128, u64)> {
    let m = fs::metadata(path).ok()?;
    Some((m.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos(), m.len()))
}

/// The version of how thumbnails are made, part of every cache file's name, so ones made before a change are made again.
/// 2: colors are converted to sRGB.
pub const CACHE_VERSION: u8 = 2;

/// The name of `path`'s cache file at `bucket` wide, for the file as `stamp` read it.
fn stamped_name(path: &Path, (nanos, len): (u128, u64), bucket: u32) -> String {
    let mut h = blake3::Hasher::new();
    h.update(&[CACHE_VERSION]);
    h.update(path.as_os_str().as_encoded_bytes());
    h.update(&[0]);
    h.update(&nanos.to_le_bytes());
    h.update(&len.to_le_bytes());
    h.update(&bucket.to_le_bytes());
    format!("{}.png", h.finalize().to_hex())
}

/// The cache file for `path` as it is now: its mtime and length are in the name. `None` when they can't be read (the
/// picture is then decoded without caching).
fn cache_name(path: &Path, bucket: u32) -> Option<String> {
    Some(stamped_name(path, stamp(path)?, bucket))
}

/// The widest thumbnail of `path` (as it is now) in the cache folder `dir`, if any: buckets from 4096 px down.
pub fn largest_cached<B: Pixels>(dir: &Path, path: &Path) -> Option<B> {
    let stamp = stamp(path)?;
    (1..=LARGEST_BUCKET / BUCKET).rev().find_map(|i| read_cached(&dir.join(stamped_name(path, stamp, i * BUCKET))))
}

/// The cache file `file`, decoded. Thumbnails are cached as 8-bit RGBA PNGs, which decode straight into the caller's
/// buffer; any other file is converted.
fn read_cached<B: Pixels>(file: &Path) -> Option<B> {
    let decoder = PngDecoder::new(BufReader::new(fs::File::open(file).ok()?)).ok()?;
    let (w, h) = decoder.dimensions();
    if decoder.color_type() != ColorType::Rgba8 {
        let img = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
        return Some(B::clone_from_slice(img.as_raw(), w, h));
    }
    let mut buf = B::new(w, h);
    decoder.read_image(buf.make_mut_bytes()).ok()?;
    Some(buf)
}

/// Files of the cache folder as (path, size, mtime), oldest first.
fn cache_files(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect();
    v.sort_by_key(|f| f.2);
    v
}

/// Deletes the oldest files until the total is at most `max_bytes`; returns the total left.
fn prune_dir(dir: &Path, max_bytes: u64) -> u64 {
    let files = cache_files(dir);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    for (p, len, _) in files {
        if total <= max_bytes {
            break;
        }
        // Gone already (the launch prune and a call can overlap) counts as removed.
        if fs::remove_file(&p).is_ok() || !p.exists() {
            total = total.saturating_sub(len);
        }
    }
    total
}

fn make<B: Pixels>(dir: &Option<PathBuf>, total: &mut u64, max_bytes: u64, decodes: &AtomicUsize, path: &Path, px_w: u32) -> Option<B> {
    let target = bucket(px_w);
    let file = dir.as_ref().and_then(|d| Some(d.join(cache_name(path, target)?)));
    if let Some(b) = file.as_deref().and_then(read_cached) {
        return Some(b);
    }
    decodes.fetch_add(1, Ordering::SeqCst);
    let (img, shrunk) = match picture_decode::thumbnail::<B>(path, target, MAX_HEIGHT) {
        Ok(t) => t,
        Err(e) => {
            log::debug!("thumbnail: can't decode {}: {e:?}", path.display());
            return None;
        }
    };
    if let (Some(d), Some(f), true) = (dir, &file, shrunk) {
        let tmp = f.with_extension("tmp");
        let save = || image::save_buffer_with_format(&tmp, img.as_bytes(), img.width(), img.height(), ExtendedColorType::Rgba8, ImageFormat::Png);
        let wrote = fs::create_dir_all(d).and_then(|_| save().map_err(std::io::Error::other)).and_then(|_| fs::rename(&tmp, f));
        match wrote {
            Ok(()) => {
                *total += fs::metadata(f).map_or(0, |m| m.len());
                if *total > max_bytes {
                    *total = prune_dir(d, max_bytes);
                }
            }
            Err(e) => {
                log::warn!("thumbnail cache: can't write {}: {e}", f.display());
                let _ = fs::remove_file(&tmp);
            }
        }
    }
    Some(img)
}

fn worker(dir: Option<PathBuf>, max_bytes: u64, decodes: Arc<AtomicUsize>, rx: std::sync::mpsc::Receiver<Job>) {
    let total = dir.as_deref().map_or(0, |d| prune_dir(d, max_bytes)); // once per launch
    let mut state = WorkerState { dir, total, max_bytes, decodes };
    for job in rx {
        match job {
            Job::Prune => {
                if let Some(d) = &state.dir {
                    state.total = prune_dir(d, max_bytes);
                }
            }
            Job::Decode { gen, run } => {
                // A job for an opening that ended is never read: its delivery comes at once, empty (and is dropped there).
                let stale = gen.is_some_and(|(now, asked)| now.load(Ordering::SeqCst) != asked);
                run(if stale { None } else { Some(&mut state) });
            }
        }
    }
}

/// Decodes `path` at `px_w` with the worker's state and hands the result to `deliver`; without the state (a job that is
/// stale, or never reached the worker) hands it `None`.
fn decode_job<B: Pixels>(state: Option<&mut WorkerState>, path: &Path, px_w: u32, deliver: Deliver<B>) {
    // A decoder, the encoder or the callback that panics costs that picture, not the worker.
    let out = state.and_then(|s| {
        catch_unwind(AssertUnwindSafe(|| make::<B>(&s.dir, &mut s.total, s.max_bytes, &s.decodes, path, px_w))).unwrap_or_else(|_| {
            log::warn!("thumbnail: decoding {} panicked", path.display());
            None
        })
    });
    if catch_unwind(AssertUnwindSafe(|| deliver(out))).is_err() {
        log::warn!("thumbnail: the callback for {} panicked", path.display());
    }
}

impl ThumbCache {
    pub fn new(dir: PathBuf, max_bytes: u64) -> ThumbCache {
        Self::with_dir(Some(dir), max_bytes)
    }

    /// `None`: decode without caching.
    pub fn with_dir(dir: Option<PathBuf>, max_bytes: u64) -> ThumbCache {
        let (tx, rx) = channel();
        let decodes = Arc::new(AtomicUsize::new(0));
        let (d, c) = (dir.clone(), decodes.clone());
        std::thread::Builder::new().name("thumbs".into()).spawn(move || worker(d, max_bytes, c, rx)).expect("thumbs thread");
        ThumbCache { tx, decodes, dir }
    }

    /// The folder thumbnails are cached in: `None` when they aren't.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Decodes `path` at no more than `px_w` (rounded up to 64) wide, off the main thread, never upscaling. `deliver` runs
    /// on the worker thread: `None` for an image that can't be read.
    pub fn request<B: Pixels>(&self, path: PathBuf, px_w: u32, deliver: Deliver<B>) {
        self.send(path, px_w, None, deliver);
    }

    /// As `request`, for opening `gen.1` of a count of openings (`gen.0`): a job that reaches the worker after the count
    /// moved on reads nothing, and `deliver` gets `None` at once.
    pub fn request_while<B: Pixels>(&self, path: PathBuf, px_w: u32, gen: (Arc<AtomicU64>, u64), deliver: Deliver<B>) {
        self.send(path, px_w, Some(gen), deliver);
    }

    fn send<B: Pixels>(&self, path: PathBuf, px_w: u32, gen: Option<Gen>, deliver: Deliver<B>) {
        let run = Box::new(move |state: Option<&mut WorkerState>| decode_job(state, &path, px_w, deliver));
        if let Err(e) = self.tx.send(Job::Decode { gen, run }) {
            if let Job::Decode { run, .. } = e.0 {
                run(None);
            }
        }
    }

    /// Deletes the oldest cached files until the total is at most `max_bytes`. Queued on the worker, so it never overlaps
    /// a write.
    pub fn prune(&self) {
        let _ = self.tx.send(Job::Prune);
    }

    /// How many source images were decoded (cache misses). For tests.
    pub fn decode_count(&self) -> usize {
        self.decodes.load(Ordering::SeqCst)
    }
}

/// A blank `w` × `h` PNG's bytes, for tests that write pictures beside notes.
#[cfg(any(test, feature = "test-support"))]
pub fn test_png(w: u32, h: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::new(w, h).write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A `w` × `h` PNG's bytes whose first pixels hold `mark`'s bytes, the rest blank: PNGs of other marks are other files.
#[cfg(any(test, feature = "test-support"))]
pub fn test_png_marked(w: u32, h: u32, mark: &[u8]) -> Vec<u8> {
    let mut picture = image::RgbaImage::new(w, h);
    assert!(mark.len() <= picture.len(), "a {w} x {h} PNG holds {} bytes, not {}", picture.len(), mark.len());
    picture.iter_mut().zip(mark).for_each(|(px, b)| *px = *b);
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Writes a `w` × `h` JPEG to `path` whose EXIF says `orientation`, for tests of turned pictures.
#[cfg(any(test, feature = "test-support"))]
pub fn test_jpeg_with_orientation(path: &Path, w: u32, h: u32, orientation: u16) {
    test_jpeg_of(path, &image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30])), orientation);
}

/// Writes `img` to `path` as a JPEG whose EXIF says `orientation`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_jpeg_of(path: &Path, img: &image::RgbImage, orientation: u16) {
    let mut jpg = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg).unwrap();
    // APP1 "Exif\0\0", TIFF header (little endian), one IFD entry: tag 0x0112, type 3 (short), count 1, value.
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    tiff.extend([1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0]);
    tiff.extend(orientation.to_le_bytes());
    tiff.extend([0, 0, 0, 0, 0, 0]);
    let mut seg = b"Exif\0\0".to_vec();
    seg.extend(tiff);
    let mut out = jpg[..2].to_vec();
    out.extend([0xFF, 0xE1]);
    out.extend(((seg.len() + 2) as u16).to_be_bytes());
    out.extend(seg);
    out.extend(&jpg[2..]);
    fs::write(path, out).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::VecPixels;
    use std::fs::File;
    use std::sync::mpsc;
    use std::time::Duration;

    fn png(path: &Path, w: u32, h: u32) {
        image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 7, 255])).save(path).unwrap();
    }

    fn set_mtime(path: &Path, secs: u64) {
        File::options().write(true).open(path).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    fn get(c: &ThumbCache, p: &Path, w: u32) -> Option<VecPixels> {
        let (tx, rx) = mpsc::channel();
        c.request(p.to_path_buf(), w, Box::new(move |b| tx.send(b).unwrap()));
        rx.recv().unwrap()
    }

    #[test]
    fn a_thumbnail_is_downscaled_and_cached() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 1000, 500);
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        let b = get(&c, &p, 300).unwrap();
        assert!(b.width() <= 320 && b.width() > 256, "{}", b.width());
        assert_eq!(c.decode_count(), 1);
        let again = get(&c, &p, 300).unwrap();
        assert_eq!(again.width(), b.width());
        assert_eq!(c.decode_count(), 1);
    }

    #[test]
    fn a_changed_file_misses_the_cache() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 800, 400);
        set_mtime(&p, 1000);
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        get(&c, &p, 300).unwrap();
        png(&p, 800, 400);
        set_mtime(&p, 2000);
        get(&c, &p, 300).unwrap();
        assert_eq!(c.decode_count(), 2);
    }

    #[test]
    fn small_images_are_never_upscaled() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 100, 50);
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        let b = get(&c, &p, 600).unwrap();
        assert_eq!((b.width(), b.height()), (100, 50));
    }

    #[test]
    fn a_corrupt_image_delivers_none() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        fs::write(&p, "not an image").unwrap();
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        assert!(get(&c, &p, 300).is_none());
    }

    #[test]
    fn prune_keeps_the_cache_under_its_bound() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        for (i, n) in ["old", "mid", "new"].iter().enumerate() {
            let f = cache.join(format!("{n}.png"));
            fs::write(&f, vec![0u8; 100]).unwrap();
            set_mtime(&f, 1000 + i as u64);
        }
        let c = ThumbCache::new(cache.clone(), 150);
        c.prune();
        barrier(&c);
        assert!(!cache.join("old.png").exists());
        assert!(!cache.join("mid.png").exists());
        assert!(cache.join("new.png").exists());
    }

    /// Waits until the worker has run everything queued before this call.
    fn barrier(c: &ThumbCache) {
        assert!(get(c, Path::new("/no/such/picture.png"), 64).is_none());
    }

    #[test]
    fn a_panicking_callback_does_not_stop_the_worker() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 100, 50);
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        c.request(p.clone(), 64, Box::new(|_: Option<VecPixels>| panic!("a bad callback")));
        assert!(get(&c, &p, 64).is_some());
    }

    #[test]
    fn a_write_past_the_bound_prunes_the_oldest() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            let f = cache.join(format!("{n}.png"));
            fs::write(&f, vec![0u8; 2000]).unwrap();
            set_mtime(&f, 1000 + i as u64);
        }
        let c = ThumbCache::new(cache.clone(), 6001);
        let p = d.path().join("big.png");
        image::RgbaImage::from_pixel(1000, 500, image::Rgba([1, 2, 3, 255])).save(&p).unwrap();
        get(&c, &p, 300).unwrap();
        assert!(!cache.join("a.png").exists());
        assert!(cache.join("c.png").exists());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 3, "b, c and the new thumbnail");
    }

    #[test]
    fn a_file_of_another_length_misses_the_cache() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 800, 400);
        set_mtime(&p, 1000);
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        get(&c, &p, 300).unwrap();
        png(&p, 801, 401);
        set_mtime(&p, 1000);
        get(&c, &p, 300).unwrap();
        assert_eq!(c.decode_count(), 2);
    }

    /// A picture still in the cloud is never read for its size: its read would wait for it to download. (A file can't
    /// be made a stand-in here, so the check is given: `b.png` is one, `a.png` isn't; both read.)
    #[test]
    fn image_size_skips_a_stand_in() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a.png"), d.path().join("b.png"));
        png(&a, 3, 2);
        png(&b, 5, 4);
        assert_eq!((image_size(&a), image_size(&b)), (Some((3, 2)), Some((5, 4))), "neither is in the cloud");
        let in_cloud = |q: &Path| q == b;
        assert_eq!((size_unless(&a, in_cloud), size_unless(&b, in_cloud)), (Some((3, 2)), None));
    }

    #[test]
    fn exif_orientation_is_applied() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.jpg");
        test_jpeg_with_orientation(&p, 2, 1, 6);
        assert_eq!(image_size(&p), Some((1, 2)));
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        let b = get(&c, &p, 64).unwrap();
        assert_eq!((b.width(), b.height()), (1, 2));
    }

    #[test]
    fn a_thumbnail_cached_before_this_version_is_made_again() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 800, 400);
        let cache = d.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        // The name its thumbnail 300 px wide had before the version was part of it.
        let (nanos, len) = stamp(&p).unwrap();
        let mut h = blake3::Hasher::new();
        h.update(p.as_os_str().as_encoded_bytes());
        h.update(&[0]);
        h.update(&nanos.to_le_bytes());
        h.update(&len.to_le_bytes());
        h.update(&bucket(300).to_le_bytes());
        png(&cache.join(format!("{}.png", h.finalize().to_hex())), 320, 160);
        let c = ThumbCache::new(cache, THUMB_CACHE_BYTES);
        get(&c, &p, 300).unwrap();
        assert_eq!(c.decode_count(), 1);
    }

    #[test]
    fn without_a_folder_pictures_decode_every_time() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 800, 400);
        let c = ThumbCache::with_dir(None, THUMB_CACHE_BYTES);
        assert!(get(&c, &p, 300).is_some());
        assert!(get(&c, &p, 300).is_some());
        assert_eq!(c.decode_count(), 2);
    }

    #[test]
    fn a_tall_picture_is_capped_in_height_and_a_small_one_leaves_no_file() {
        let d = tempfile::tempdir().unwrap();
        let cache = d.path().join("cache");
        let c = ThumbCache::new(cache.clone(), THUMB_CACHE_BYTES);
        let tall = d.path().join("tall.png");
        png(&tall, 200, 6000);
        let b = get(&c, &tall, 300).unwrap();
        assert!(b.height() <= 2048 && b.width() < 200, "{}x{}", b.width(), b.height());
        let small = d.path().join("small.png");
        png(&small, 100, 50);
        get(&c, &small, 300).unwrap();
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 1, "only the downscaled one is cached");
    }

    #[test]
    fn a_job_for_an_opening_left_is_never_decoded() {
        let d = tempfile::tempdir().unwrap();
        let c = ThumbCache::new(d.path().join("cache"), THUMB_CACHE_BYTES);
        let gen = Arc::new(AtomicU64::new(1));
        // The worker is held on a first job until note A's are queued behind it.
        let held = d.path().join("held.png");
        png(&held, 100, 50);
        let (go, wait) = mpsc::channel::<()>();
        c.request(held, 64, Box::new(move |_: Option<VecPixels>| {
            let _ = wait.recv();
        }));
        let mut got = Vec::new();
        for i in 0..3 {
            let p = d.path().join(format!("a{i}.png"));
            png(&p, 800, 400);
            let (tx, rx) = mpsc::channel();
            c.request_while(p, 300, (gen.clone(), 1), Box::new(move |b: Option<VecPixels>| tx.send(b).unwrap()));
            got.push(rx);
        }
        gen.store(2, Ordering::SeqCst); // note A was left
        go.send(()).unwrap();
        for rx in got {
            assert!(rx.recv().unwrap().is_none(), "its delivery comes, empty");
        }
        assert_eq!(c.decode_count(), 1, "only the first job was decoded");
        // A job for the opening on show is.
        let p = d.path().join("b.png");
        png(&p, 800, 400);
        let (tx, rx) = mpsc::channel();
        c.request_while(p, 300, (gen.clone(), 2), Box::new(move |b: Option<VecPixels>| tx.send(b).unwrap()));
        assert!(rx.recv().unwrap().is_some());
        assert_eq!(c.decode_count(), 2);
    }

    #[test]
    fn the_largest_cached_thumbnail_is_found() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        fs::write(&p, test_png(3000, 2000)).unwrap();
        let cache = d.path().join("cache");
        let c = ThumbCache::new(cache.clone(), THUMB_CACHE_BYTES);
        assert_eq!(c.dir(), Some(cache.as_path()));
        assert_eq!(ThumbCache::with_dir(None, THUMB_CACHE_BYTES).dir(), None);
        get(&c, &p, 200).unwrap();
        get(&c, &p, 900).unwrap();
        assert_eq!(largest_cached::<VecPixels>(&cache, &p).map(|b| b.width()), Some(960));
        let other = d.path().join("b.png");
        fs::write(&other, test_png(3000, 2000)).unwrap();
        assert!(largest_cached::<VecPixels>(&cache, &other).is_none(), "a picture never asked for");
        set_mtime(&p, 1000);
        assert!(largest_cached::<VecPixels>(&cache, &p).is_none(), "the picture changed");
    }
}

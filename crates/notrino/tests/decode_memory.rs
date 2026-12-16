//! Opening a large picture, in the viewer or as a thumbnail, holds few full-size copies at once and leaves none behind.
//! Measured as the system counts memory it can't reclaim: the process's physical footprint. A test target of its own, so
//! nothing else runs in its process while it measures.
#![cfg(target_os = "macos")]

use std::borrow::Cow;
use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::{GenericImageView, ImageEncoder, Rgb};
use notrino::picture_decode;
use notrino::thumbs::{ThumbCache, THUMB_CACHE_BYTES};
use notrino::viewer::decode::{Decoded, Decoder};
use objc2_core_graphics::CGColorSpace;

const W: u32 = 3000;
const H: u32 = 2000;
/// One full-size RGBA copy of the test picture.
const COPY: u64 = W as u64 * H as u64 * 4;
/// How many times each way of opening it runs.
const ROUNDS: usize = 4;
const WAIT: Duration = Duration::from_secs(30);
/// The panorama: wider than any display, and the box it's opened in, so its fit copy is `PANO_FIT`.
const PANO: (u32, u32) = (11207, 4803);
const PANO_BOX: (u32, u32) = (2570, 1600);
const PANO_FIT: (u32, u32) = (2570, 1101);
/// The most the footprint may rise opening the panorama at fit: well above the measured 64-76 MB,
/// as a guard against a full-size decode at open.
const OPEN_PEAK: u64 = 128 * 1024 * 1024;
const MB: f64 = 1024.0 * 1024.0;

/// `task_vm_info` up to its rev 3 ledgers.
#[repr(C)]
#[derive(Default)]
struct TaskVmInfo {
    virtual_size: u64,
    region_count: i32,
    page_size: i32,
    /// `resident_size` to `compressed_lifetime`.
    sizes: [u64; 16],
    phys_footprint: u64,
    min_address: u64,
    max_address: u64,
    ledger_phys_footprint_peak: i64,
    ledgers: [i64; 20],
}

#[repr(C)]
#[derive(Default)]
struct MallocStatistics {
    blocks_in_use: u32,
    size_in_use: usize,
    max_size_in_use: usize,
    size_allocated: usize,
}

extern "C" {
    static mach_task_self_: u32;
    fn task_info(task: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    fn malloc_default_purgeable_zone() -> *mut c_void;
    fn malloc_zone_statistics(zone: *mut c_void, stats: *mut MallocStatistics);
}

const TASK_VM_INFO: i32 = 22;

/// The process's physical footprint, bytes.
fn footprint() -> u64 {
    let mut info = TaskVmInfo::default();
    let mut count = (std::mem::size_of::<TaskVmInfo>() / 4) as u32;
    // SAFETY: `info` is `count` natural_t long, laid out as the kernel's rev 3 `task_vm_info`.
    let kr = unsafe { task_info(mach_task_self_, TASK_VM_INFO, (&mut info as *mut TaskVmInfo).cast(), &mut count) };
    assert_eq!(kr, 0, "task_info");
    info.phys_footprint
}

/// Bytes in use in the default purgeable malloc zone, where ImageIO and CoreGraphics keep decoded pictures.
fn purgeable_in_use() -> u64 {
    let mut s = MallocStatistics::default();
    // SAFETY: the zone is the system's; the statistics are written into `s`.
    unsafe { malloc_zone_statistics(malloc_default_purgeable_zone(), &mut s) };
    s.size_in_use as u64
}

/// Samples the footprint every 200 µs on a thread of its own, keeping the highest since `reset`.
struct Peak {
    max: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Peak {
    fn start() -> Peak {
        let (max, stop) = (Arc::new(AtomicU64::new(footprint())), Arc::new(AtomicBool::new(false)));
        let (m, s) = (max.clone(), stop.clone());
        thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                m.fetch_max(footprint(), Ordering::SeqCst);
                thread::sleep(Duration::from_micros(200));
            }
        });
        Peak { max, stop }
    }

    fn reset(&self) {
        self.max.store(footprint(), Ordering::SeqCst);
    }

    fn get(&self) -> u64 {
        self.max.load(Ordering::SeqCst).max(footprint())
    }
}

impl Drop for Peak {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Writes a `w` × `h` RGBA PNG to `path` a row at a time, so no full-size copy of it is ever in memory, its colors
/// tagged with `icc` when given.
fn write_png(path: &Path, w: u32, h: u32, icc: Option<Vec<u8>>) {
    let mut info = png::Info::with_size(w, h);
    info.color_type = png::ColorType::Rgba;
    info.bit_depth = png::BitDepth::Eight;
    info.icc_profile = icc.map(Cow::Owned);
    let mut enc = png::Encoder::with_info(BufWriter::new(File::create(path).unwrap()), info).unwrap();
    enc.set_compression(png::Compression::Fast);
    let mut out = enc.write_header().unwrap().into_stream_writer().unwrap();
    let mut row = vec![0u8; w as usize * 4];
    for y in 0..h {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let x = x as u32;
            px.copy_from_slice(&[(x * 7 + y) as u8, (y * 5) as u8, (x ^ y) as u8, 255]);
        }
        out.write_all(&row).unwrap();
    }
    out.finish().unwrap();
}

/// A picture whose pixels are computed as they're read, so encoding it needs no copy of it in memory.
struct Computed(u32, u32);

impl GenericImageView for Computed {
    type Pixel = Rgb<u8>;

    fn dimensions(&self) -> (u32, u32) {
        (self.0, self.1)
    }

    fn get_pixel(&self, x: u32, y: u32) -> Rgb<u8> {
        Rgb([(x * 7 + y) as u8, (y * 5) as u8, (x ^ y) as u8])
    }
}

/// Writes a `w` × `h` JPEG to `path` whose EXIF orientation is `orientation`, a block at a time, so no full-size copy
/// of it is ever in memory.
fn write_jpeg(path: &Path, w: u32, h: u32, orientation: u16) {
    // A TIFF header (little endian) and one IFD entry: tag 0x0112, type 3 (short), count 1, the value.
    let mut exif = b"II*\0\x08\0\0\0".to_vec();
    exif.extend([1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0]);
    exif.extend(orientation.to_le_bytes());
    exif.extend([0, 0, 0, 0, 0, 0]);
    let mut enc = JpegEncoder::new_with_quality(BufWriter::new(File::create(path).unwrap()), 90);
    enc.set_exif_metadata(exif).unwrap();
    enc.encode_image(&Computed(w, h)).unwrap();
}

fn display_p3_icc() -> Vec<u8> {
    // SAFETY: CoreGraphics's own constant string.
    let space = CGColorSpace::with_name(Some(unsafe { objc2_core_graphics::kCGColorSpaceDisplayP3 })).unwrap();
    CGColorSpace::icc_data(Some(&space)).unwrap().to_vec()
}

/// The viewer's decoder, its deliveries reduced to what arrived: the buffer's size, or the failure. Each buffer is
/// dropped on arrival, as a closed viewer drops it.
fn viewer() -> (Decoder, Receiver<String>) {
    let (tx, rx) = mpsc::channel();
    let d = Decoder::spawn(None, move |got| {
        let s = match got {
            Decoded::Fit { buf, .. } => format!("fit {}x{}", buf.width(), buf.height()),
            Decoded::Full { buf, .. } => format!("full {}x{}", buf.width(), buf.height()),
            Decoded::FullFailed { .. } => "full failed".into(),
            Decoded::Failed { why, .. } => format!("failed {why:?}"),
            Decoded::Placeholder { .. } => "placeholder".into(),
        };
        let _ = tx.send(s);
    });
    (d, rx)
}

/// Opens `path` in the viewer as picture `id` at `shown`, its own size as it's shown, so its fit copy is the whole
/// picture; waits for it, closes the viewer and waits until the decoder is done with it.
fn view_once(d: &Decoder, rx: &Receiver<String>, id: u64, (path, shown): (&Path, (u32, u32)), missing: &Path) {
    d.open(id, path.to_path_buf(), shown);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), format!("fit {}x{}", shown.0, shown.1));
    d.release();
    // A round trip: once a later open is answered, the worker has finished the one before it.
    d.open(id + 1_000_000, missing.to_path_buf(), (1, 1));
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), "failed Gone");
}

/// Opens `path` in the viewer as picture `id` in a box of `shown`, expecting a fit copy of `fit`; asks for the full
/// picture too when `full` is its size. Closes the viewer and waits until the decoder is done with it.
fn view_in_box(d: &Decoder, rx: &Receiver<String>, id: u64, (path, shown): (&Path, (u32, u32)), (fit, full): ((u32, u32), Option<(u32, u32)>), missing: &Path) {
    d.open(id, path.to_path_buf(), shown);
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), format!("fit {}x{}", fit.0, fit.1));
    if let Some(full) = full {
        d.full(id, path.to_path_buf());
        assert_eq!(rx.recv_timeout(WAIT).unwrap(), format!("full {}x{}", full.0, full.1));
    }
    d.release();
    d.open(id + 1_000_000, missing.to_path_buf(), (1, 1));
    assert_eq!(rx.recv_timeout(WAIT).unwrap(), "failed Gone");
}

/// A thumbnail of `path` at `px_w` wide through the app's thumbnail queue, dropped on arrival.
fn thumb_once(c: &ThumbCache, path: &Path, px_w: u32) {
    let (tx, rx) = mpsc::channel();
    c.request(path.to_path_buf(), px_w, Box::new(move |b| tx.send(b.map(|b| b.width())).unwrap()));
    assert!(rx.recv_timeout(WAIT).unwrap().is_some());
}

/// What one way of opening the picture cost over `ROUNDS` openings, against the footprint before them: the highest
/// footprint while they ran, the footprint after, and what the purgeable zone held after that it didn't before, per
/// opening. CoreGraphics keeps what it draws there, volatile: outside the footprint once the system purges it, in it until
/// then.
struct Cost {
    name: &'static str,
    /// The bytes of one copy of what the case decodes.
    copy: u64,
    /// The most the peak may be.
    peak_limit: u64,
    /// The most the purgeable zone may keep per opening.
    kept_limit: u64,
    peak: u64,
    settled: u64,
    kept: u64,
}

impl Cost {
    fn copies(&self, bytes: u64) -> f64 {
        bytes as f64 / self.copy as f64
    }

    fn line(&self) -> String {
        let mb = |b: u64| b as f64 / MB;
        format!(
            "{:<44} peak +{:>5.1} MB ({:.2} copies)  settled +{:>5.1} MB ({:.2} copies)  kept {:>5.1} MB ({:.2} copies) per opening",
            self.name,
            mb(self.peak),
            self.copies(self.peak),
            mb(self.settled),
            self.copies(self.settled),
            mb(self.kept),
            self.copies(self.kept),
        )
    }
}

fn measure(name: &'static str, copy: u64, peak_limit: u64, kept_limit: u64, peak: &Peak, mut run: impl FnMut()) -> Cost {
    // Lets ImageIO's and malloc's own deferred work settle before and after.
    thread::sleep(Duration::from_millis(300));
    let (before, held) = (footprint(), purgeable_in_use());
    peak.reset();
    for _ in 0..ROUNDS {
        run();
    }
    let top = peak.get();
    thread::sleep(Duration::from_millis(300));
    let kept = purgeable_in_use().saturating_sub(held) / ROUNDS as u64;
    Cost { name, copy, peak_limit, kept_limit, peak: top.saturating_sub(before), settled: footprint().saturating_sub(before), kept }
}

#[test]
fn opening_a_large_picture_holds_few_full_size_copies_and_keeps_none() {
    // The app runs with `MallocLargeCache=0` (set by `scripts/lib/bundle.sh`): freed large blocks go back to the system
    // at once instead of being cached. libmalloc reads it only at process start, so run this test again in a process
    // that has it, and measure there.
    if std::env::var_os("MallocLargeCache").is_none() {
        let name = "opening_a_large_picture_holds_few_full_size_copies_and_keeps_none";
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env("MallocLargeCache", "0")
            .output()
            .unwrap();
        eprint!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "the measuring run failed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.png");
    let p3 = dir.path().join("p3.png");
    // A camera's portrait photo: stored landscape, its EXIF saying to turn it a quarter clockwise.
    let turned = dir.path().join("turned.jpg");
    let small: PathBuf = dir.path().join("small.png");
    let small_turned = dir.path().join("small.jpg");
    let missing = dir.path().join("missing.png");
    write_png(&plain, W, H, None);
    write_png(&p3, W, H, Some(display_p3_icc()));
    write_jpeg(&turned, W, H, 6);
    let half = dir.path().join("half.jpg");
    write_jpeg(&half, W, H, 3);
    write_png(&small, 64, 48, Some(display_p3_icc()));
    write_jpeg(&small_turned, 64, 48, 6);
    let pano = dir.path().join("pano.jpg");
    write_jpeg(&pano, PANO.0, PANO.1, 1);

    // Loads ImageIO, CoreGraphics and the threads before anything is measured. In a test binary the first image ImageIO
    // makes costs some 280 MB that stays: CoreGraphics asks for the main bundle's Info.plist, and CoreFoundation reads
    // the folder the binary is in, target/debug/deps, as that bundle. An app bundle's folder is small.
    let (d, rx) = viewer();
    let thumbs = ThumbCache::with_dir(None, THUMB_CACHE_BYTES);
    view_once(&d, &rx, 1, (&small, (64, 48)), &missing);
    view_once(&d, &rx, 2, (&small_turned, (48, 64)), &missing);
    thumb_once(&thumbs, &small, 32);
    picture_decode::full(&small, 16_384).unwrap();

    let peak = Peak::start();
    let id = std::cell::Cell::new(10);
    let view = |path: &Path, shown: (u32, u32)| {
        id.set(id.get() + 1);
        view_once(&d, &rx, id.get(), (path, shown), &missing);
    };
    let view_pano = |full: Option<(u32, u32)>| {
        id.set(id.get() + 1);
        view_in_box(&d, &rx, id.get(), (&pano, PANO_BOX), (PANO_FIT, full), &missing);
    };
    let (fit_copy, full_copy) = (PANO_FIT.0 as u64 * PANO_FIT.1 as u64 * 4, PANO.0 as u64 * PANO.1 as u64 * 4);
    let costs = [
        measure("viewer, untagged", COPY, COPY * 5 / 2, COPY / 2, &peak, || view(&plain, (W, H))),
        measure("viewer, Display P3", COPY, COPY * 5 / 2, COPY / 2, &peak, || view(&p3, (W, H))),
        measure("viewer, JPEG turned", COPY, COPY * 5 / 2, COPY / 2, &peak, || view(&turned, (H, W))),
        measure("picture_decode::full", COPY, COPY * 5 / 2, COPY / 2, &peak, || drop(picture_decode::full(&p3, 16_384).unwrap())),
        measure("thumbnail 1792, untagged", COPY, COPY * 5 / 2, COPY / 2, &peak, || thumb_once(&thumbs, &plain, 1792)),
        measure("thumbnail 1792, Display P3", COPY, COPY * 5 / 2, COPY / 2, &peak, || thumb_once(&thumbs, &p3, 1792)),
        // The thumbnail ImageIO makes at the fit size leaves one copy of that size in the purgeable zone.
        measure("viewer open, panorama", fit_copy, OPEN_PEAK, fit_copy * 3 / 2, &peak, || view_pano(None)),
        // A full decode holds the picture twice: ImageIO's hardware decoder and the buffer, not a third.
        measure("viewer zoom, panorama", full_copy, full_copy * 5 / 2, full_copy / 2, &peak, || view_pano(Some(PANO))),
        measure("picture_decode::full, JPEG turned a half", COPY, COPY * 5 / 2, COPY / 2, &peak, || drop(picture_decode::full(&half, 16_384).unwrap())),
        measure("picture_decode::full, JPEG turned a quarter", COPY, COPY * 5 / 2, COPY / 2, &peak, || drop(picture_decode::full(&turned, 16_384).unwrap())),
    ];
    let table = costs.iter().map(Cost::line).collect::<Vec<_>>().join("\n");
    eprintln!("{table}");
    for c in &costs {
        // Each case's peak stays under its own limit, set where the case is measured.
        assert!(
            c.peak < c.peak_limit,
            "{}: the peak is {:.2} copies, over its limit of {:.0} MB\n{table}",
            c.name,
            c.copies(c.peak),
            c.peak_limit as f64 / MB
        );
        // Once dropped, nothing stays in the footprint but what malloc keeps of the blocks freed: the buffer handed over.
        assert!(c.settled < c.copy * 3 / 2, "{}: {:.2} copies stay\n{table}", c.name, c.copies(c.settled));
        // No full-size copy is kept for later: a thumbnail made by ImageIO leaves one of its own size, no more.
        assert!(c.kept < c.kept_limit, "{}: {:.2} copies kept per opening\n{table}", c.name, c.copies(c.kept));
    }
}

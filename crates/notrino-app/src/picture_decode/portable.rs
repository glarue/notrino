//! The decoder that runs everywhere: the `image` crate's, for the types in `DECODES`.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, ErrorKind, Read, Seek};
use std::path::Path;

use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};
use super::DecodeError;
use crate::pixels::Pixels;

/// The types this decoder reads, lowercase; a name matches in any case.
pub const DECODES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff"];

/// How much of a file `size` reads at first, then before falling back to the whole file.
const HEADER_PREFIXES: [u64; 2] = [4 * 1024, 256 * 1024];

/// `path`'s extension is one of `DECODES`.
fn decodes(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| DECODES.iter().any(|d| e.eq_ignore_ascii_case(d)))
}

fn size_from(reader: impl BufRead + Seek) -> Option<(u32, u32)> {
    let mut decoder = ImageReader::new(reader).with_guessed_format().ok()?.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    let o = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    use Orientation::*;
    Some(if matches!(o, Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH) { (h, w) } else { (w, h) })
}

/// The size of the picture at `path` as shown (EXIF orientation applied). It runs on the main thread as a note opens, so
/// it reads a small prefix of the file first, a larger one when the headers don't parse from that (decoders such as the
/// JPEG one read everything they are given), and the whole file only when they don't parse from that either.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    if !decodes(path) {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut prefix = Vec::new();
    for want in HEADER_PREFIXES {
        (&mut file).take(want - prefix.len() as u64).read_to_end(&mut prefix).ok()?;
        #[cfg(test)]
        tests::HEADER_READ.with(|r| r.set(prefix.len() as u64));
        if let Some(size) = size_from(Cursor::new(&prefix)) {
            return Some(size);
        }
        if (prefix.len() as u64) < want {
            return None; // that was the whole file
        }
    }
    size_from(BufReader::new(File::open(path).ok()?))
}

/// What an I/O failure means for a picture.
fn io_error(e: &std::io::Error) -> DecodeError {
    match e.kind() {
        ErrorKind::NotFound => DecodeError::Gone,
        // The file was read to its end, which came too soon.
        ErrorKind::UnexpectedEof => DecodeError::Damaged,
        _ => DecodeError::Unreadable,
    }
}

/// What a decoding failure means for a picture: an I/O one as `io_error` says, any other is damage.
fn decode_error(e: &image::ImageError) -> DecodeError {
    match e {
        image::ImageError::IoError(io) => io_error(io),
        _ => DecodeError::Damaged,
    }
}

/// Opens `path` for decoding. A path that isn't there is `Gone`, and one that isn't a file (a folder) is `Unreadable`;
/// a type this decoder doesn't read is `Unsupported`.
fn open(path: &Path) -> Result<File, DecodeError> {
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(DecodeError::Gone),
        Ok(m) if !m.is_file() => return Err(DecodeError::Unreadable),
        _ => {}
    }
    if !decodes(path) {
        return Err(DecodeError::Unsupported);
    }
    File::open(path).map_err(|e| io_error(&e))
}

/// Decodes `file` whole, EXIF orientation applied.
fn decode_oriented(file: File) -> image::ImageResult<DynamicImage> {
    let mut decoder = ImageReader::new(BufReader::new(file)).with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder)?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// Decodes `path` whole, EXIF orientation applied.
fn decode(path: &Path) -> Result<DynamicImage, DecodeError> {
    decode_oriented(open(path)?).map_err(|e| decode_error(&e))
}

/// The picture at `path` fitted within `max_w` × `max_h`, never enlarged. The flag says it was shrunk.
pub fn thumbnail<B: Pixels>(path: &Path, max_w: u32, max_h: u32) -> Result<(B, bool), DecodeError> {
    let mut img = decode(path)?;
    let (w, h) = (img.width(), img.height());
    let shrunk = w > max_w || h > max_h;
    if shrunk {
        img = img.thumbnail(max_w.min(w), max_h.min(h));
    }
    Ok((buffer(&img.into_rgba8()), shrunk))
}

/// The picture at `path` with no side longer than `max_side`, shrunk with the Catmull-Rom filter (which averages over the
/// pixels it shrinks), and its own size before that cap.
pub fn full<B: Pixels>(path: &Path, max_side: u32) -> Result<(B, (u32, u32)), DecodeError> {
    let img = decode(path)?.into_rgba8();
    let px = img.dimensions();
    let (w, h) = super::capped(px, max_side);
    let img = if (w, h) == px { img } else { imageops::resize(&img, w, h, FilterType::CatmullRom) };
    Ok((buffer(&img), px))
}

/// `img`'s pixels in the caller's buffer: a copy, as the `image` crate decodes into buffers of its own.
fn buffer<B: Pixels>(img: &RgbaImage) -> B {
    B::clone_from_slice(img.as_raw(), img.width(), img.height())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixels::VecPixels;
    use std::cell::Cell;
    use std::fs;

    thread_local! {
        /// How many bytes of its file the last `size` on this thread read into its prefix.
        pub(super) static HEADER_READ: Cell<u64> = const { Cell::new(0) };
    }

    fn png(path: &Path, w: u32, h: u32) {
        image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 7, 255])).save(path).unwrap();
    }

    /// A noisy picture, so its file is far longer than its headers.
    fn noisy_png(path: &Path, w: u32, h: u32) {
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * y % 251) as u8, (x ^ y) as u8, (x * 7 + y * 13) as u8])).save(path).unwrap();
    }

    /// A JPEG whose frame header comes after `n` APP2 segments of 60000 bytes each.
    fn jpeg_with_padding(path: &Path, n: usize) {
        let mut jpg = Vec::new();
        image::RgbImage::from_pixel(64, 32, image::Rgb([9, 90, 200])).write_to(&mut std::io::Cursor::new(&mut jpg), image::ImageFormat::Jpeg).unwrap();
        let mut out = jpg[..2].to_vec();
        for _ in 0..n {
            out.extend([0xFF, 0xE2]);
            out.extend(60002u16.to_be_bytes());
            out.extend(std::iter::repeat_n(0u8, 60000));
        }
        out.extend(&jpg[2..]);
        fs::write(path, out).unwrap();
    }

    #[test]
    fn image_size_reads_the_header_only() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 3000, 2000);
        assert_eq!(size(&p), Some((3000, 2000)));
        let t = d.path().join("t.png");
        fs::write(&t, "just words").unwrap();
        assert_eq!(size(&t), None);
    }

    #[test]
    fn image_size_needs_only_a_prefix_of_the_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 3000, 2000);
        let cut = d.path().join("cut.png");
        fs::write(&cut, &fs::read(&p).unwrap()[..1024]).unwrap();
        assert_eq!(size(&cut), Some((3000, 2000)));
        let j = d.path().join("a.jpg");
        image::RgbImage::from_pixel(640, 480, image::Rgb([9, 9, 9])).save(&j).unwrap();
        let cutj = d.path().join("cut.jpg");
        // A noisy picture, so the file is much longer than its headers; the cut keeps the tables and loses the scan.
        image::RgbImage::from_fn(640, 480, |x, y| image::Rgb([(x * y % 251) as u8, (x ^ y) as u8, (x + y) as u8])).save(&j).unwrap();
        let full = fs::read(&j).unwrap();
        assert!(full.len() > 4096);
        fs::write(&cutj, &full[..2048]).unwrap();
        assert_eq!(size(&cutj), Some((640, 480)));
    }

    #[test]
    fn image_size_reads_4_kib_first_then_256_kib_then_the_whole_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        noisy_png(&p, 1500, 1000);
        assert!(fs::metadata(&p).unwrap().len() > 256 * 1024);
        assert_eq!(size(&p), Some((1500, 1000)));
        assert!(HEADER_READ.get() <= 4096, "a PNG's header is in its first 4 KiB: {} bytes read", HEADER_READ.get());
        // Headers past 4 KiB, and past 256 KiB, still read.
        let j = d.path().join("one.jpg");
        jpeg_with_padding(&j, 1);
        assert_eq!(size(&j), Some((64, 32)));
        let j = d.path().join("five.jpg");
        jpeg_with_padding(&j, 5);
        assert!(fs::metadata(&j).unwrap().len() > 256 * 1024);
        assert_eq!(size(&j), Some((64, 32)));
        // A short file that isn't an image reads once, whole.
        let t = d.path().join("t.png");
        fs::write(&t, "just words").unwrap();
        assert_eq!(size(&t), None);
    }

    #[test]
    fn bmp_and_tiff_decode() {
        let d = tempfile::tempdir().unwrap();
        for name in ["a.bmp", "b.tif", "C.TIFF"] {
            let p = d.path().join(name);
            image::RgbImage::from_fn(30, 20, |x, y| image::Rgb([(x * 8) as u8, (y * 12) as u8, 90])).save(&p).unwrap();
            assert_eq!(size(&p), Some((30, 20)), "{name}");
            let (thumb, shrunk) = thumbnail::<VecPixels>(&p, 15, 2048).unwrap();
            assert_eq!((thumb.width(), shrunk), (15, true), "{name}");
            let (img, px) = full::<VecPixels>(&p, 16_384).unwrap();
            assert_eq!(((img.width(), img.height()), px), ((30, 20), (30, 20)), "{name}");
        }
    }

    #[test]
    fn a_type_without_a_decoder_is_unsupported() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.heic");
        image::RgbImage::from_pixel(30, 20, image::Rgb([9, 90, 200])).save_with_format(&p, image::ImageFormat::Jpeg).unwrap();
        assert_eq!(thumbnail::<VecPixels>(&p, 64, 64).err(), Some(DecodeError::Unsupported));
        assert_eq!(full::<VecPixels>(&p, 16_384).err(), Some(DecodeError::Unsupported));
        assert_eq!(size(&p), None);
        let missing = d.path().join("y.heic");
        assert_eq!(thumbnail::<VecPixels>(&missing, 64, 64).err(), Some(DecodeError::Gone));
        assert_eq!(full::<VecPixels>(&missing, 16_384).err(), Some(DecodeError::Gone));
    }

    #[test]
    fn full_is_capped_at_max_side() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 300, 100);
        let (img, px) = full::<VecPixels>(&p, 150).unwrap();
        assert_eq!(((img.width(), img.height()), px), ((150, 50), (300, 100)));
    }
}

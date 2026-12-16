//! The macOS decoder: ImageIO, which reads every picture type, and vImage, which converts its pixels from the file's
//! profile to sRGB straight into the buffer Slint takes. Animated pictures give their first frame. ImageIO decodes as much
//! of a file cut short as there is without saying so; a PNG cut short is found here and is `Damaged`, and other types cut
//! short show what was read.
//!
//! Nothing decoded outlives a call: ImageIO is told not to cache, and pixels are converted by vImage rather than drawn by
//! CoreGraphics, which keeps a full-size copy of what it draws after the picture is released.
//!
//! A full-size decode peaks at two copies of the picture, not three: ImageIO's hardware decoders hold it twice while
//! decoding, so the buffer is filled only after they finish (see `upright`).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::ptr;

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, CFURL};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGColorRenderingIntent, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGInterpolationQuality,
};
use objc2_image_io::{
    kCGImagePropertyOrientation, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCache, kCGImageSourceThumbnailMaxPixelSize, CGImageSource,
};
use slint::{Rgba8Pixel, SharedPixelBuffer};

use super::DecodeError;

/// The bytes every PNG file starts with.
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// vImage's `vImage_Buffer`: pixels it reads or writes.
#[repr(C)]
struct VImageBuffer {
    data: *mut c_void,
    height: usize,
    width: usize,
    row_bytes: usize,
}

/// vImage's `vImage_CGImageFormat`: a pixel format as CoreGraphics describes one.
#[repr(C)]
struct VImageFormat {
    bits_per_component: u32,
    bits_per_pixel: u32,
    color_space: *const CGColorSpace,
    bitmap_info: u32,
    version: u32,
    decode: *const f64,
    rendering_intent: i32,
}

/// `kvImageNoAllocate`: vImage writes into the buffer it's given.
const VIMAGE_NO_ALLOCATE: u32 = 512;
/// `kRotate90DegreesClockwise` and `kRotate270DegreesClockwise`.
const ROTATE_90_CW: u8 = 3;
const ROTATE_270_CW: u8 = 1;

#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    fn vImageBuffer_InitWithCGImage(buf: *mut VImageBuffer, format: *mut VImageFormat, background: *const f64, image: &CGImage, flags: u32) -> isize;
    fn vImageRotate90_ARGB8888(src: &VImageBuffer, dest: &VImageBuffer, rotation: u8, background: &[u8; 4], flags: u32) -> isize;
}

/// Memory mapped for one picture's pixels, unmapped when dropped: the system takes it back at once, where malloc would
/// keep a freed block this large in the footprint.
struct Scratch {
    ptr: ptr::NonNull<u8>,
    len: usize,
}

impl Scratch {
    fn new(len: usize) -> Option<Scratch> {
        // SAFETY: a new private anonymous mapping, which nothing else refers to.
        let p = unsafe { libc::mmap(ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(Scratch { ptr: ptr::NonNull::new(p.cast())?, len })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is `len` bytes, readable and writable, and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made, unmapped once.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

/// ImageIO options: `pairs`, and `kCGImageSourceShouldCache` false, so ImageIO keeps nothing it decodes.
fn uncached(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary<CFString, CFType>> {
    let no: &CFType = CFBoolean::new(false);
    // SAFETY: ImageIO's own constant string.
    let mut keys = vec![unsafe { kCGImageSourceShouldCache }];
    let mut values = vec![no];
    for &(k, v) in pairs {
        keys.push(k);
        values.push(v);
    }
    CFDictionary::from_slices(&keys, &values)
}

/// Opens the picture at `path`: its file, checked as every decoder checks it (a path that isn't there is `Gone`, and one
/// that isn't a file, such as a folder, or can't be opened is `Unreadable`), and an ImageIO source reading it.
fn open(path: &Path) -> Result<(File, CFRetained<CGImageSource>), DecodeError> {
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(DecodeError::Gone),
        Ok(m) if !m.is_file() => return Err(DecodeError::Unreadable),
        _ => {}
    }
    let file = File::open(path).map_err(|e| if e.kind() == ErrorKind::NotFound { DecodeError::Gone } else { DecodeError::Unreadable })?;
    let url = CFURL::from_file_path(path).ok_or(DecodeError::Unreadable)?;
    let options = uncached(&[]);
    // SAFETY: the options are the documented key with a value of its documented type.
    let source = unsafe { CGImageSource::with_url(&url, Some((*options).as_ref())) }.ok_or(DecodeError::Damaged)?;
    Ok((file, source))
}

/// Opens the picture at `path` to decode it, as `open` does. A PNG that ends partway through is `Damaged`: ImageIO
/// decodes as much of it as there is and doesn't say the rest is missing.
fn open_to_decode(path: &Path) -> Result<CFRetained<CGImageSource>, DecodeError> {
    let (file, source) = open(path)?;
    if is_cut_png(file) {
        return Err(DecodeError::Damaged);
    }
    Ok(source)
}

/// `file` is a PNG that ends before its last chunk, `IEND`, found by reading each chunk's header and skipping its data.
/// A file that isn't a PNG isn't cut.
fn is_cut_png(mut file: File) -> bool {
    let mut head = [0u8; 8];
    if file.read_exact(&mut head).is_err() || head != PNG_SIGNATURE {
        return false;
    }
    loop {
        // A chunk: its data's length, its type, its data and a CRC.
        if file.read_exact(&mut head).is_err() {
            return true;
        }
        if &head[4..] == b"IEND" {
            return false;
        }
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        if file.seek(SeekFrom::Current(i64::from(len) + 4)).is_err() {
            return true;
        }
    }
}

/// How `source`'s first image is shown.
#[derive(Clone, Copy)]
struct Shown {
    /// Its width and height in pixels, swapped for an EXIF orientation that turns it a quarter (5 to 8).
    size: (u32, u32),
    /// Its EXIF orientation, 1 to 8 (1 when it has none): how it's turned or mirrored as stored. `None` for a value
    /// EXIF doesn't define.
    turn: Option<u8>,
}

/// How `source`'s first image is shown. `None` when its properties don't say its size.
fn shown(source: &CGImageSource) -> Option<Shown> {
    // SAFETY: no options.
    let props = unsafe { source.properties_at_index(0, None) }?;
    // SAFETY: an image's properties are keyed by strings; their values are only read as `CFType`s.
    let props = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(props) };
    let number = |key: &CFString| props.get(key)?.downcast_ref::<CFNumber>()?.as_i64();
    // SAFETY: ImageIO's own constant strings.
    let (w, h, orientation) = unsafe { (kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight, kCGImagePropertyOrientation) };
    let (w, h) = (u32::try_from(number(w)?).ok()?, u32::try_from(number(h)?).ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let turn = match number(orientation) {
        None => Some(1),
        Some(o @ 1..=8) => Some(o as u8),
        Some(_) => None,
    };
    let size = if matches!(turn, Some(5..=8)) { (h, w) } else { (w, h) };
    Some(Shown { size, turn })
}

/// `px` scaled to fit within `max_w` × `max_h` as the `image` crate's thumbnails are: by the smaller of the two ratios,
/// each side rounded and at least 1.
fn fit((w, h): (u32, u32), max_w: u32, max_h: u32) -> (u32, u32) {
    let ratio = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
    let side = |n: u32| ((f64::from(n) * ratio).round() as u32).max(1);
    (side(w), side(h))
}

/// `source`'s first image as stored, decoded only when its pixels are read.
fn stored(source: &CGImageSource) -> Option<CFRetained<CGImage>> {
    let options = uncached(&[]);
    // SAFETY: the options are the documented key with a value of its documented type.
    unsafe { source.image_at_index(0, Some((*options).as_ref())) }
}

/// `source`'s first image made by ImageIO with its longer side at the longer of `w` and `h`, EXIF orientation applied,
/// from the full image, never an embedded preview.
fn made(source: &CGImageSource, (w, h): (u32, u32)) -> Option<CFRetained<CGImage>> {
    let yes: &CFType = CFBoolean::new(true);
    let longer = CFNumber::new_i64(i64::from(w.max(h)));
    // SAFETY: ImageIO's own constant strings.
    let options = unsafe {
        uncached(&[(kCGImageSourceCreateThumbnailFromImageAlways, yes), (kCGImageSourceCreateThumbnailWithTransform, yes), (kCGImageSourceThumbnailMaxPixelSize, &longer)])
    };
    // SAFETY: the options are the documented keys with values of their documented types.
    unsafe { source.thumbnail_at_index(0, Some((*options).as_ref())) }
}

/// Converts `image` into `bytes`, `w` × `h` pixels, by vImage: its colors from its profile to sRGB, 8-bit RGBA, not
/// premultiplied, and fully transparent pixels (0, 0, 0, 0) whatever color the file keeps under them, as drawing made
/// them. False when the image isn't that size or vImage can't read it; `bytes` hold nothing certain then.
fn convert(image: &CGImage, bytes: &mut [u8], (w, h): (u32, u32)) -> bool {
    let (w, h) = (w as usize, h as usize);
    if bytes.len() != w * h * 4 || (CGImage::width(Some(image)), CGImage::height(Some(image))) != (w, h) {
        return false;
    }
    // SAFETY: CoreGraphics's own constant string.
    let Some(space) = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })) else { return false };
    let mut format = VImageFormat {
        bits_per_component: 8,
        bits_per_pixel: 32,
        color_space: &*space,
        bitmap_info: CGImageAlphaInfo::Last.0,
        version: 0,
        decode: ptr::null(),
        rendering_intent: CGColorRenderingIntent::RenderingIntentDefault.0,
    };
    let mut out = VImageBuffer { data: bytes.as_mut_ptr().cast(), height: h, width: w, row_bytes: w * 4 };
    // SAFETY: `out` is the w*h*4 `bytes`, rows of w*4 bytes, and the image is w × h; vImage writes the pixels there and
    // allocates nothing for them. `format` names a color space that outlives the call and no decode array.
    if unsafe { vImageBuffer_InitWithCGImage(&mut out, &mut format, ptr::null(), image, VIMAGE_NO_ALLOCATE) } != 0 {
        return false;
    }
    let opaque = [CGImageAlphaInfo::None, CGImageAlphaInfo::NoneSkipFirst, CGImageAlphaInfo::NoneSkipLast];
    if !opaque.contains(&CGImage::alpha_info(Some(image))) {
        for px in bytes.chunks_exact_mut(4).filter(|px| px[3] == 0) {
            px[..3].fill(0);
        }
    }
    true
}

/// Mirrors rows of `w` pixels left to right.
fn mirror(px: &mut [Rgba8Pixel], w: u32) {
    px.chunks_exact_mut(w as usize).for_each(<[_]>::reverse);
}

/// Turns rows of `w` pixels upside down.
fn flip(px: &mut [Rgba8Pixel], w: u32) {
    let w = w as usize;
    let rows = px.len() / w;
    for top in 0..rows / 2 {
        let (upper, lower) = px.split_at_mut((rows - 1 - top) * w);
        upper[top * w..(top + 1) * w].swap_with_slice(&mut lower[..w]);
    }
}

/// `image`, stored turned or mirrored as the EXIF orientation `turn` (1 to 8) says, converted by `convert` and set upright
/// at `(w, h)`, its size as shown. Always converted into memory of its own first, which is unmapped once its pixels are
/// in the buffer. The order matters: ImageIO's hardware decoders hold the picture twice while decoding, so a buffer filled
/// before they run makes three full-size copies at once; converting into scratch nobody has touched keeps it at two. One
/// mirrored or turned a half is then set upright in place; one turned a quarter is turned into the buffer. `None` when it
/// can't be.
fn upright(image: &CGImage, turn: u8, (w, h): (u32, u32)) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    if turn > 4 {
        return upright_quarter(image, turn, (w, h));
    }
    let mut stored = Scratch::new(w as usize * h as usize * 4)?;
    if !convert(image, stored.bytes(), (w, h)) {
        return None;
    }
    let mut buf = SharedPixelBuffer::clone_from_slice(stored.bytes(), w, h);
    drop(stored);
    let px = buf.make_mut_slice();
    match turn {
        2 => mirror(px, w),
        3 => px.reverse(),
        4 => flip(px, w),
        _ => {}
    }
    Some(buf)
}

/// `upright` for an image stored turned a quarter (`turn` 5 to 8): stored `h` wide and `w` tall, converted into scratch,
/// then turned into the buffer.
fn upright_quarter(image: &CGImage, turn: u8, (w, h): (u32, u32)) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut stored = Scratch::new(w as usize * h as usize * 4)?;
    if !convert(image, stored.bytes(), (h, w)) {
        return None;
    }
    let mut buf = SharedPixelBuffer::new(w, h);
    let src = VImageBuffer { data: stored.ptr.as_ptr().cast(), height: w as usize, width: h as usize, row_bytes: h as usize * 4 };
    let dest = VImageBuffer { data: buf.make_mut_bytes().as_mut_ptr().cast(), height: h as usize, width: w as usize, row_bytes: w as usize * 4 };
    // 5 to 7 are turned back a quarter clockwise (5 and 7 then mirrored), 8 a quarter the other way.
    let quarter = if turn == 8 { ROTATE_270_CW } else { ROTATE_90_CW };
    // SAFETY: both buffers are w*h*4 bytes laid out as described, apart, and alive for the call.
    if unsafe { vImageRotate90_ARGB8888(&src, &dest, quarter, &[0; 4], 0) } != 0 {
        return None;
    }
    drop(stored);
    let px = buf.make_mut_slice();
    match turn {
        5 => mirror(px, w),
        7 => flip(px, w),
        _ => {}
    }
    Some(buf)
}

/// Draws `image` into `buf`, cleared first, by CoreGraphics, fitted to its size, which converts its colors from its
/// profile to sRGB: 8-bit RGBA, not premultiplied. For an image `convert` can't take.
fn draw(image: &CGImage, buf: &mut SharedPixelBuffer<Rgba8Pixel>) -> Result<(), DecodeError> {
    let (w, h) = (buf.width(), buf.height());
    // SAFETY: CoreGraphics's own constant string.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).ok_or(DecodeError::Damaged)?;
    let bytes = buf.make_mut_bytes();
    bytes.fill(0);
    // SAFETY: the buffer is w*h*4 bytes, matches the declared geometry, and outlives `ctx`.
    let ctx = unsafe {
        CGBitmapContextCreate(bytes.as_mut_ptr().cast(), w as usize, h as usize, 8, w as usize * 4, Some(&space), CGImageAlphaInfo::PremultipliedLast.0)
    }
    .ok_or(DecodeError::Damaged)?;
    CGContext::set_interpolation_quality(Some(&ctx), CGInterpolationQuality::High);
    let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: f64::from(w), height: f64::from(h) } };
    CGContext::draw_image(Some(&ctx), rect, Some(image));
    drop(ctx);
    unpremultiply(bytes);
    Ok(())
}

/// Divides each RGBA pixel's colors by its alpha, undoing the premultiplying a bitmap context does.
fn unpremultiply(bytes: &mut [u8]) {
    for px in bytes.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// `source`'s first image, shown as `shown` says, at `size` (its size as shown, or smaller in proportion), in 8-bit sRGB
/// RGBA, not premultiplied. One at its own size is decoded once, into scratch memory, copied into the buffer and set
/// upright there (see `upright` for why the buffer isn't filled first); one smaller is first made by ImageIO at that size
/// and orientation. `Damaged` when ImageIO can't decode it.
fn decode(source: &CGImageSource, size: (u32, u32), shown: Shown) -> Result<SharedPixelBuffer<Rgba8Pixel>, DecodeError> {
    if size == shown.size {
        if let Some(buf) = shown.turn.zip(stored(source)).and_then(|(turn, image)| upright(&image, turn, size)) {
            return Ok(buf);
        }
    }
    let image = made(source, size).ok_or(DecodeError::Damaged)?;
    let mut buf = SharedPixelBuffer::new(size.0, size.1);
    if !convert(&image, buf.make_mut_bytes(), size) {
        draw(&image, &mut buf)?;
    }
    Ok(buf)
}

/// The size of the picture at `path` as shown (EXIF orientation applied), read from its header. ImageIO doesn't describe
/// a file that ends before its image data starts, so the `image` crate's header reader is asked then: a picture cut
/// short still has its size, and its thumbnail fails as damaged.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    autoreleasepool(|_| {
        let (_, source) = open(path).ok()?;
        shown(&source).map(|s| s.size).or_else(|| super::portable::size(path))
    })
}

/// The picture at `path` fitted within `max_w` × `max_h`, never enlarged. The flag says it was shrunk.
pub fn thumbnail(path: &Path, max_w: u32, max_h: u32) -> Result<(SharedPixelBuffer<Rgba8Pixel>, bool), DecodeError> {
    autoreleasepool(|_| {
        let source = open_to_decode(path)?;
        let shown = shown(&source).ok_or(DecodeError::Damaged)?;
        let px = shown.size;
        let shrunk = px.0 > max_w || px.1 > max_h;
        let fitted = if shrunk { fit(px, max_w, max_h) } else { px };
        Ok((decode(&source, fitted, shown)?, shrunk))
    })
}

/// The picture at `path` with no side longer than `max_side`, and its own size (EXIF orientation applied) before that cap.
pub fn full(path: &Path, max_side: u32) -> Result<(SharedPixelBuffer<Rgba8Pixel>, (u32, u32)), DecodeError> {
    autoreleasepool(|_| {
        let source = open_to_decode(path)?;
        let shown = shown(&source).ok_or(DecodeError::Damaged)?;
        Ok((decode(&source, super::capped(shown.size, max_side), shown)?, shown.size))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbs;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use image::{Rgba, RgbaImage};
    use objc2_core_foundation::{CFData, CFString, CFURL};
    use objc2_core_graphics::{CGBitmapInfo, CGDataProvider};
    use objc2_image_io::CGImageDestination;

    /// Writes `rgba` to `path` through ImageIO as the type `uti` (`public.heic`, `public.avif`, `public.png`), its colors
    /// tagged with the color space named `color_space` (`kCGColorSpaceSRGB`, `kCGColorSpaceDisplayP3`).
    fn write_with_imageio(path: &Path, uti: &str, rgba: &RgbaImage, color_space: &str) {
        write_turned_with_imageio(path, uti, rgba, color_space, None);
    }

    /// As `write_with_imageio`, with the EXIF orientation `orientation` when given.
    fn write_turned_with_imageio(path: &Path, uti: &str, rgba: &RgbaImage, color_space: &str, orientation: Option<i64>) {
        let space = CGColorSpace::with_name(Some(&CFString::from_str(color_space))).expect("a color space of that name");
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        let provider = CGDataProvider::with_cf_data(Some(&CFData::from_bytes(rgba.as_raw()))).unwrap();
        // SAFETY: the data is w*h*4 bytes of RGBA, as declared; no decode array.
        let image = unsafe {
            CGImage::new(w, h, 8, 32, w * 4, Some(&space), CGBitmapInfo(CGImageAlphaInfo::Last.0), Some(&provider), ptr::null(), false, CGColorRenderingIntent::RenderingIntentDefault)
        }
        .unwrap();
        let url = CFURL::from_file_path(path).unwrap();
        let turn = orientation.map(CFNumber::new_i64);
        // SAFETY: ImageIO's own constant string.
        let props = turn.as_ref().map(|n| CFDictionary::<CFString, CFNumber>::from_slices(&[unsafe { kCGImagePropertyOrientation }], &[n]));
        // SAFETY: no options; the properties are the documented key with a value of its documented type.
        unsafe {
            let dest = CGImageDestination::with_url(&url, &CFString::from_str(uti), 1, None).unwrap_or_else(|| panic!("ImageIO writes {uti}"));
            dest.add_image(&image, props.as_ref().map(|p| (**p).as_ref()));
            assert!(dest.finalize(), "ImageIO wrote {}", path.display());
        }
    }

    fn gradient(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| Rgba([(x * 6) as u8, (y * 8) as u8, 90, 255]))
    }

    fn png(path: &Path, w: u32, h: u32) {
        gradient(w, h).save(path).unwrap();
    }

    fn dims(b: &SharedPixelBuffer<Rgba8Pixel>) -> (u32, u32) {
        (b.width(), b.height())
    }

    fn rgba(p: &Rgba8Pixel) -> [u8; 4] {
        [p.r, p.g, p.b, p.a]
    }

    /// The pixel at the middle of the picture at `path`, decoded whole.
    fn center(path: &Path) -> [u8; 4] {
        let (img, _) = full(path, 16_384).unwrap();
        rgba(&img.as_slice()[(img.height() / 2 * img.width() + img.width() / 2) as usize])
    }

    /// The picture at `path` at its own size as ImageIO makes it, drawn by CoreGraphics: how pictures were decoded before
    /// vImage, which `full` still matches.
    fn drawn(path: &Path) -> Result<SharedPixelBuffer<Rgba8Pixel>, DecodeError> {
        autoreleasepool(|_| {
            let source = open_to_decode(path)?;
            let size = shown(&source).ok_or(DecodeError::Damaged)?.size;
            let image = made(&source, size).ok_or(DecodeError::Damaged)?;
            let mut buf = SharedPixelBuffer::new(size.0, size.1);
            draw(&image, &mut buf)?;
            Ok(buf)
        })
    }

    /// The largest difference of any channel of any pixel of `a` and `b`, which are the same size.
    fn max_diff(a: &SharedPixelBuffer<Rgba8Pixel>, b: &SharedPixelBuffer<Rgba8Pixel>) -> u8 {
        assert_eq!(dims(a), dims(b));
        a.as_bytes().iter().zip(b.as_bytes()).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
    }

    #[test]
    fn heic_avif_tiff_and_bmp_decode() {
        let d = tempfile::tempdir().unwrap();
        let rgba = gradient(40, 30);
        write_with_imageio(&d.path().join("a.heic"), "public.heic", &rgba, "kCGColorSpaceSRGB");
        write_with_imageio(&d.path().join("b.avif"), "public.avif", &rgba, "kCGColorSpaceSRGB");
        image::DynamicImage::ImageRgba8(rgba.clone()).into_rgb8().save(d.path().join("c.tiff")).unwrap();
        image::DynamicImage::ImageRgba8(rgba).into_rgb8().save(d.path().join("d.bmp")).unwrap();
        for name in ["a.heic", "b.avif", "c.tiff", "d.bmp"] {
            let p = d.path().join(name);
            assert_eq!(size(&p), Some((40, 30)), "{name}");
            let (thumb, shrunk) = thumbnail(&p, 20, 2048).unwrap();
            assert_eq!((dims(&thumb), shrunk), ((20, 15), true), "{name}");
            let (img, px) = full(&p, 16_384).unwrap();
            assert_eq!((dims(&img), px), ((40, 30), (40, 30)), "{name}");
        }
    }

    #[test]
    fn exif_orientation_is_applied() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.jpg");
        thumbs::test_jpeg_with_orientation(&p, 40, 20, 6);
        assert_eq!(size(&p), Some((20, 40)));
        let (img, px) = full(&p, 16_384).unwrap();
        assert_eq!((dims(&img), px), ((20, 40), (20, 40)));
    }

    #[test]
    fn a_display_p3_picture_is_converted_to_srgb() {
        let d = tempfile::tempdir().unwrap();
        let rgba = RgbaImage::from_pixel(9, 9, Rgba([200, 100, 50, 255]));
        let (p3, srgb) = (d.path().join("p3.png"), d.path().join("srgb.png"));
        write_with_imageio(&p3, "public.png", &rgba, "kCGColorSpaceDisplayP3");
        write_with_imageio(&srgb, "public.png", &rgba, "kCGColorSpaceSRGB");
        let (a, b) = (center(&p3), center(&srgb));
        assert!(a.iter().zip(b).take(3).any(|(x, y)| x.abs_diff(y) > 3), "P3 {a:?}, sRGB {b:?}");
    }

    #[test]
    fn an_untagged_picture_keeps_its_values() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        let colors = [[200, 100, 50, 255], [10, 20, 30, 255], [255, 255, 255, 255], [0, 128, 64, 255], [17, 230, 140, 255]];
        let img = RgbaImage::from_fn(colors.len() as u32, 1, |x, _| Rgba(colors[x as usize]));
        img.save(&p).unwrap();
        let (img, _) = full(&p, 16_384).unwrap();
        for (got, want) in img.as_slice().iter().map(rgba).zip(colors) {
            assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "{got:?} for {want:?}");
        }
    }

    #[test]
    fn alpha_comes_out_not_premultiplied() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        write_with_imageio(&p, "public.png", &RgbaImage::from_pixel(9, 9, Rgba([200, 100, 50, 128])), "kCGColorSpaceSRGB");
        let got = center(&p);
        assert!(got.iter().zip([200, 100, 50, 128]).all(|(g, w)| g.abs_diff(w) <= 2), "{got:?}");
    }

    #[test]
    fn the_pixels_are_what_coregraphics_drew_before() {
        let d = tempfile::tempdir().unwrap();
        let (w, h) = (61, 47);
        let noisy = RgbaImage::from_fn(w, h, |x, y| Rgba([(x * 37 + y * 11) as u8, (x * y) as u8, (x ^ (y * 3)) as u8, 255]));
        let see_through = RgbaImage::from_fn(w, h, |x, y| Rgba([(x * 4) as u8, (y * 5) as u8, 200, 128 + ((x + y) % 128) as u8]));
        let put = |name: &str| d.path().join(name);
        noisy.save(put("untagged.png")).unwrap();
        write_with_imageio(&put("srgb.png"), "public.png", &noisy, "kCGColorSpaceSRGB");
        write_with_imageio(&put("p3.png"), "public.png", &noisy, "kCGColorSpaceDisplayP3");
        write_with_imageio(&put("adobe.png"), "public.png", &noisy, "kCGColorSpaceAdobeRGB1998");
        write_with_imageio(&put("p3.heic"), "public.heic", &noisy, "kCGColorSpaceDisplayP3");
        write_with_imageio(&put("alpha.png"), "public.png", &see_through, "kCGColorSpaceSRGB");
        image::DynamicImage::ImageRgba8(noisy.clone()).into_luma8().save(put("gray.png")).unwrap();
        image::DynamicImage::ImageRgba8(noisy.clone()).into_rgba16().save(put("deep.png")).unwrap();
        image::DynamicImage::ImageRgba8(noisy.clone()).into_rgb8().save(put("a.jpg")).unwrap();
        image::DynamicImage::ImageRgba8(noisy.clone()).into_rgb8().save(put("a.tiff")).unwrap();
        // Fully transparent pixels whose file keeps a color under them, between opaque and translucent ones.
        let clear = RgbaImage::from_fn(w, h, |x, y| match (x + y) % 3 {
            0 => Rgba([200, 100, 50, 0]),
            1 => Rgba([(x * 4) as u8, (y * 5) as u8, 90, 255]),
            _ => Rgba([30, 220, (x * 3) as u8, 160]),
        });
        clear.save(put("clear.png")).unwrap();
        let rgb = image::DynamicImage::ImageRgba8(noisy).into_rgb8();
        for o in 1..=8 {
            thumbs::test_jpeg_of(&put(&format!("turned{o}.jpg")), &rgb, o);
            write_turned_with_imageio(&put(&format!("turned{o}.tiff")), "public.tiff", &clear, "kCGColorSpaceSRGB", Some(i64::from(o)));
        }
        let turned = (1..=8).flat_map(|o| [format!("turned{o}.jpg"), format!("turned{o}.tiff")]);
        let names = ["untagged.png", "srgb.png", "p3.png", "adobe.png", "p3.heic", "alpha.png", "clear.png", "gray.png", "deep.png", "a.jpg", "a.tiff"];
        for name in names.into_iter().map(String::from).chain(turned) {
            let p = put(&name);
            let (got, want) = (full(&p, 16_384).unwrap().0, drawn(&p).unwrap());
            // Colors premultiplied by alpha at 8 bits and divided again, as drawing did, lost a little; and Adobe RGB's
            // colors outside sRGB are clipped a step apart.
            let most = if name.starts_with("alpha") || name.starts_with("clear") || name.ends_with(".tiff") || name == "adobe.png" { 2 } else { 1 };
            assert!(max_diff(&got, &want) <= most, "{name}: {} apart", max_diff(&got, &want));
        }
    }

    #[test]
    fn a_draw_starts_from_a_clear_buffer() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        write_with_imageio(&p, "public.png", &RgbaImage::from_pixel(9, 9, Rgba([200, 100, 50, 128])), "kCGColorSpaceSRGB");
        let image = made(&open_to_decode(&p).unwrap(), (9, 9)).unwrap();
        let (mut fresh, mut used) = (SharedPixelBuffer::new(9, 9), SharedPixelBuffer::<Rgba8Pixel>::new(9, 9));
        used.make_mut_bytes().fill(255);
        draw(&image, &mut fresh).unwrap();
        draw(&image, &mut used).unwrap();
        let first = |b: &SharedPixelBuffer<Rgba8Pixel>| rgba(&b.as_slice()[0]);
        assert!(fresh.as_bytes() == used.as_bytes(), "what a failed conversion left shows through: {:?}, not {:?}", first(&used), first(&fresh));
    }

    #[test]
    fn a_png_whose_data_is_garbled_decodes_as_before() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 300, 200);
        let mut bytes = fs::read(&p).unwrap();
        let at = bytes.windows(4).position(|x| x == b"IDAT").unwrap() + 40;
        bytes[at..at + 64].fill(0xA5);
        fs::write(&p, bytes).unwrap();
        match (full(&p, 16_384), drawn(&p)) {
            (Ok((got, _)), Ok(want)) => assert!(max_diff(&got, &want) <= 1),
            (got, want) => assert_eq!(got.err(), want.err()),
        }
    }

    #[test]
    fn errors_map_to_decode_errors() {
        let d = tempfile::tempdir().unwrap();
        let fails = |p: &Path| (thumbnail(p, 64, 64).err(), full(p, 16_384).err());
        let missing = d.path().join("missing.png");
        assert_eq!(fails(&missing), (Some(DecodeError::Gone), Some(DecodeError::Gone)));
        assert_eq!(size(&missing), None);
        let locked = d.path().join("locked.png");
        png(&locked, 30, 20);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(fails(&locked), (Some(DecodeError::Unreadable), Some(DecodeError::Unreadable)));
        assert_eq!(size(&locked), None);
        assert_eq!(fails(d.path()), (Some(DecodeError::Unreadable), Some(DecodeError::Unreadable)), "a folder");
        let garbage = d.path().join("x.png");
        fs::write(&garbage, b"not a picture").unwrap();
        assert_eq!(fails(&garbage), (Some(DecodeError::Damaged), Some(DecodeError::Damaged)));
        assert_eq!(size(&garbage), None);
        let whole = d.path().join("whole.png");
        png(&whole, 300, 200);
        let bytes = fs::read(&whole).unwrap();
        let cut = d.path().join("cut.png");
        fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(fails(&cut), (Some(DecodeError::Damaged), Some(DecodeError::Damaged)));
        assert_eq!(size(&cut), Some((300, 200)));
        // Cut just after its header, where ImageIO can't say its size: the header still does.
        let at = bytes.windows(4).position(|x| x == b"IDAT").unwrap();
        fs::write(&cut, &bytes[..at + 6]).unwrap();
        assert_eq!(fails(&cut), (Some(DecodeError::Damaged), Some(DecodeError::Damaged)));
        assert_eq!(size(&cut), Some((300, 200)));
    }

    #[test]
    fn full_is_capped_at_max_side() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.png");
        png(&p, 300, 100);
        let (img, px) = full(&p, 150).unwrap();
        assert_eq!((dims(&img), px), ((150, 50), (300, 100)));
    }
}

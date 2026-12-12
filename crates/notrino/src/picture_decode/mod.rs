//! Decoding pictures: their size, a thumbnail and the full picture, through one interface whatever decoder is behind it.
//! Every decoder follows the same rules: a path that doesn't exist is `Gone`; a type it has no decoder for, judged by the
//! file's extension, is `Unsupported`; a file that can't be opened is `Unreadable`; and a file of a supported type whose
//! content doesn't decode, a truncated one included, is `Damaged`. Pixels come in the buffer Slint takes: 8-bit sRGB
//! RGBA, not premultiplied.

use std::path::Path;

use slint::{Rgba8Pixel, SharedPixelBuffer};

#[cfg(target_os = "macos")]
pub mod macos;
pub mod portable;

// The decoder behind the interface: ImageIO on macOS, the `image` crate's elsewhere.
#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(not(target_os = "macos"))]
use portable as imp;

/// Why a picture doesn't decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Its file isn't there.
    Gone,
    /// Its file couldn't be opened or read.
    Unreadable,
    /// Its file was read but doesn't decode.
    Damaged,
    /// Its type has no decoder here.
    Unsupported,
}

/// The size of the picture at `path` as shown (EXIF orientation applied), read from its header. `None` when it can't be
/// read.
pub fn size(path: &Path) -> Option<(u32, u32)> {
    imp::size(path)
}

/// The picture at `path` fitted within `max_w` × `max_h`, never enlarged. The flag says it was shrunk.
pub fn thumbnail(path: &Path, max_w: u32, max_h: u32) -> Result<(SharedPixelBuffer<Rgba8Pixel>, bool), DecodeError> {
    imp::thumbnail(path, max_w, max_h)
}

/// The picture at `path` with no side longer than `max_side`, and its own size (EXIF orientation applied) before that cap.
pub fn full(path: &Path, max_side: u32) -> Result<(SharedPixelBuffer<Rgba8Pixel>, (u32, u32)), DecodeError> {
    imp::full(path, max_side)
}

/// The size a picture of `px` has with no side longer than `max_side`: its own, or scaled so its longer side is
/// `max_side`.
pub fn capped(px: (u32, u32), max_side: u32) -> (u32, u32) {
    let long = px.0.max(px.1);
    if long <= max_side {
        return px;
    }
    let side = |n: u32| ((f64::from(n) * f64::from(max_side) / f64::from(long)).round() as u32).clamp(1, max_side);
    (side(px.0), side(px.1))
}

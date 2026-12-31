//! The pixel seam: the buffer the decoders (`picture_decode`, `thumbs`) fill is the UI's own, named by a type parameter,
//! so a picture goes from its file to the screen without a copy in between.

use rgb::bytemuck::allocation::cast_vec;
use rgb::bytemuck::{cast_slice, cast_slice_mut};

/// One pixel: 8-bit red, green, blue and alpha. The type Slint calls `Rgba8Pixel`.
pub type Rgba8 = rgb::RGBA8;

/// What a decoder fills: 8-bit sRGB RGBA, not premultiplied, rows top down. Each UI implements it for its own
/// buffer, so a decoded picture reaches the screen without a copy. The method names are Slint's `SharedPixelBuffer`'s.
pub trait Pixels: Sized + Send + 'static {
    /// A `width` × `height` buffer, every byte 0.
    fn new(width: u32, height: u32) -> Self;
    /// A `width` × `height` buffer holding a copy of `bytes`, 4 to a pixel. Panics unless `bytes` is that long.
    fn clone_from_slice(bytes: &[u8], width: u32, height: u32) -> Self;
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// The pixels as bytes, red first.
    fn as_bytes(&self) -> &[u8];
    fn as_slice(&self) -> &[Rgba8];
    /// The pixels as bytes, red first, to write.
    fn make_mut_bytes(&mut self) -> &mut [u8];
    fn make_mut_slice(&mut self) -> &mut [Rgba8];
}

/// A plain heap buffer: the tests', and the GPUI app's later.
#[derive(Clone, Debug, PartialEq)]
pub struct VecPixels {
    width: u32,
    height: u32,
    px: Vec<Rgba8>,
}

impl VecPixels {
    /// The pixels as bytes, red first, in the same allocation.
    pub fn into_vec(self) -> Vec<u8> {
        cast_vec(self.px)
    }
}

impl Pixels for VecPixels {
    fn new(width: u32, height: u32) -> Self {
        VecPixels { width, height, px: vec![Rgba8::default(); width as usize * height as usize] }
    }

    fn clone_from_slice(bytes: &[u8], width: u32, height: u32) -> Self {
        assert_eq!(bytes.len() as u64, u64::from(width) * u64::from(height) * 4, "{} bytes aren't {width} x {height} pixels", bytes.len());
        VecPixels { width, height, px: cast_slice(bytes).to_vec() }
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn as_bytes(&self) -> &[u8] {
        cast_slice(&self.px)
    }

    fn as_slice(&self) -> &[Rgba8] {
        &self.px
    }

    fn make_mut_bytes(&mut self) -> &mut [u8] {
        cast_slice_mut(&mut self.px)
    }

    fn make_mut_slice(&mut self) -> &mut [Rgba8] {
        &mut self.px
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_buffer_is_zeroed_and_sized() {
        let b = VecPixels::new(3, 2);
        assert_eq!((b.width(), b.height(), b.as_bytes().len(), b.as_slice().len()), (3, 2, 24, 6));
        assert!(b.as_bytes().iter().all(|&x| x == 0));
    }

    #[test]
    fn bytes_and_pixels_are_one_buffer() {
        let mut b = VecPixels::clone_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1);
        assert_eq!(b.as_slice()[1], Rgba8 { r: 5, g: 6, b: 7, a: 8 });
        b.make_mut_slice()[0].a = 9;
        b.make_mut_bytes()[4] = 0;
        assert_eq!(b.as_bytes(), [1, 2, 3, 9, 0, 6, 7, 8]);
    }

    #[test]
    fn into_vec_gives_the_bytes_red_first() {
        let b = VecPixels::clone_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1);
        assert_eq!(b.into_vec(), [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}

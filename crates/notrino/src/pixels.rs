//! The Slint app's side of the pixel seam (`notrino_app::pixels`): the decoders fill Slint's own buffer, which goes to
//! the screen as it is.

use notrino_app::pixels::{Pixels, Rgba8};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Slint's pixel buffer, for the decoders to fill. Its `.0` is what `slint::Image::from_rgba8` takes.
pub struct SlintPixels(pub SharedPixelBuffer<Rgba8Pixel>);

impl Pixels for SlintPixels {
    fn new(width: u32, height: u32) -> Self {
        SlintPixels(SharedPixelBuffer::new(width, height))
    }

    fn clone_from_slice(bytes: &[u8], width: u32, height: u32) -> Self {
        SlintPixels(SharedPixelBuffer::clone_from_slice(bytes, width, height))
    }

    fn width(&self) -> u32 {
        self.0.width()
    }

    fn height(&self) -> u32 {
        self.0.height()
    }

    fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }

    fn as_slice(&self) -> &[Rgba8] {
        self.0.as_slice()
    }

    fn make_mut_bytes(&mut self) -> &mut [u8] {
        self.0.make_mut_bytes()
    }

    fn make_mut_slice(&mut self) -> &mut [Rgba8] {
        self.0.make_mut_slice()
    }
}

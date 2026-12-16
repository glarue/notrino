//! The viewer's way onto the GPU for a big picture: the decode worker uploads it into a texture on the viewer window's
//! own device, a strip at a time, and the window draws that texture, so no CPU copy of it stays behind. macOS only
//! (wgpu on Metal). Elsewhere, and for a picture whose full copy is `GPU_MIN_BYTES` or less, the window gets the buffer.
//!
//! A `GpuHandle` carries the window's device and queue, and the device generation they belong to. A worker holds a clone
//! only for its job, and a `GpuPicture` holds its texture only until the window wraps it, so neither keeps a device,
//! queue or texture past its use.

use std::ops::Range;
use std::sync::Arc;

#[cfg(target_os = "macos")]
use slint::wgpu_30::wgpu;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// A picture whose full copy is larger than this goes to the GPU; a smaller one stays a buffer.
pub const GPU_MIN_BYTES: usize = 64 * 1024 * 1024;
/// The most source bytes one strip of an upload writes. wgpu stages each strip until it's on the GPU, so an upload holds
/// about this much on top of the picture and its texture.
pub const STRIP_BYTES: usize = 16 * 1024 * 1024;

/// The rows of a picture `height` rows tall, `row_bytes` each, in strips of at most `max` bytes, in order. A row longer
/// than `max` goes alone.
pub fn strips(height: u32, row_bytes: usize, max: usize) -> Vec<Range<u32>> {
    let rows = (max / row_bytes.max(1)).clamp(1, height.max(1) as usize) as u32;
    (0..height).step_by(rows as usize).map(|y| y..y.saturating_add(rows).min(height)).collect()
}

/// Whether a picture of `size` fits in one texture whose sides are at most `max_side`.
pub fn fits(size: (u32, u32), max_side: u32) -> bool {
    size.0 <= max_side && size.1 <= max_side
}

/// Why a picture didn't reach the GPU. The viewer shows its buffer instead.
#[derive(Debug)]
pub enum UploadError {
    /// A side is longer than the device's largest texture.
    TooBig,
    /// wgpu failed: out of memory, an invalid texture, a wait that timed out.
    Device(String),
    /// Slint wouldn't wrap the texture.
    Import(String),
}

/// The viewer window's device and queue (or a test's fake), and the device generation they belong to. Its clones share
/// them.
#[derive(Clone)]
pub struct GpuHandle {
    generation: u64,
    backend: Arc<Backend>,
}

/// Where a handle's uploads go. Off macOS, outside tests, there's none, so no handle can be made there.
enum Backend {
    #[cfg(target_os = "macos")]
    Wgpu { device: wgpu::Device, queue: wgpu::Queue },
    #[cfg(test)]
    Fake { fails: bool, refused: bool, _alive: Arc<()> },
}

impl GpuHandle {
    /// The window's device and queue, as the rendering notifier's `BeforeRendering` hands them out, in device generation `generation`.
    #[cfg(target_os = "macos")]
    pub fn wgpu(device: wgpu::Device, queue: wgpu::Queue, generation: u64) -> GpuHandle {
        GpuHandle { generation, backend: Arc::new(Backend::Wgpu { device, queue }) }
    }

    /// A handle with no GPU behind it: an upload is a copy of the picture, or fails when `fails`. The `Weak` lives as long
    /// as some clone of the handle does.
    #[cfg(test)]
    pub fn fake(generation: u64, fails: bool) -> (GpuHandle, std::sync::Weak<()>) {
        Self::fake_with(generation, fails, false)
    }

    /// A fake handle whose uploads succeed, but whose pictures Slint won't wrap: `into_image` is an `Import` error.
    #[cfg(test)]
    pub fn fake_refused(generation: u64) -> (GpuHandle, std::sync::Weak<()>) {
        Self::fake_with(generation, false, true)
    }

    #[cfg(test)]
    fn fake_with(generation: u64, fails: bool, refused: bool) -> (GpuHandle, std::sync::Weak<()>) {
        let alive = Arc::new(());
        let weak = Arc::downgrade(&alive);
        (GpuHandle { generation, backend: Arc::new(Backend::Fake { fails, refused, _alive: alive }) }, weak)
    }

    /// The device generation the handle's device and queue belong to.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// `buf` uploaded into a new texture, a strip of at most `STRIP_BYTES` at a time, each waited for. `TooBig` when a side
    /// is longer than the device's largest texture, `Device` when wgpu fails. It blocks until the texture is written: for a
    /// worker, not the UI thread.
    pub fn upload(&self, buf: &SharedPixelBuffer<Rgba8Pixel>) -> Result<GpuPicture, UploadError> {
        // Off macOS, outside tests, there's no backend to hand it to.
        #[cfg(not(any(target_os = "macos", test)))]
        let _ = buf;
        match *self.backend {
            #[cfg(target_os = "macos")]
            Backend::Wgpu { ref device, ref queue } => texture::upload(device, queue, buf).map(|t| GpuPicture(Picture::Texture(t))),
            #[cfg(test)]
            Backend::Fake { fails: true, .. } => Err(UploadError::Device("fake failure".into())),
            #[cfg(test)]
            Backend::Fake { fails: false, refused: true, .. } => Ok(GpuPicture(Picture::Refused(buf.width(), buf.height()))),
            #[cfg(test)]
            Backend::Fake { fails: false, refused: false, .. } => {
                Ok(GpuPicture(Picture::Fake(SharedPixelBuffer::clone_from_slice(buf.as_bytes(), buf.width(), buf.height()))))
            }
        }
    }
}

/// A picture `GpuHandle::upload` put on the GPU, until the window wraps it (`into_image`). It holds the texture, and
/// through it the device.
pub struct GpuPicture(Picture);

enum Picture {
    #[cfg(target_os = "macos")]
    Texture(wgpu::Texture),
    #[cfg(test)]
    Fake(SharedPixelBuffer<Rgba8Pixel>),
    /// A fake picture of this size that Slint won't wrap.
    #[cfg(test)]
    Refused(u32, u32),
}

impl GpuPicture {
    /// Its width and height in pixels.
    pub fn size(&self) -> (u32, u32) {
        match self.0 {
            #[cfg(target_os = "macos")]
            Picture::Texture(ref t) => (t.width(), t.height()),
            #[cfg(test)]
            Picture::Fake(ref buf) => (buf.width(), buf.height()),
            #[cfg(test)]
            Picture::Refused(w, h) => (w, h),
        }
    }

    /// The image the window draws: the texture itself, not a copy. Only on the UI thread, and only while the device it was
    /// made on is still the window's (its generation is current): drawing a texture whose device is gone aborts the app.
    pub fn into_image(self) -> Result<Image, UploadError> {
        match self.0 {
            #[cfg(target_os = "macos")]
            Picture::Texture(t) => Image::try_from(t).map_err(|e| UploadError::Import(e.to_string())),
            #[cfg(test)]
            Picture::Fake(buf) => Ok(Image::from_rgba8(buf)),
            #[cfg(test)]
            Picture::Refused(..) => Err(UploadError::Import("fake refusal".into())),
        }
    }
}

// The worker sends a picture to the UI thread, and a handle goes to the worker.
const _: fn() = || {
    fn send<T: Send>() {}
    fn send_sync<T: Send + Sync>() {}
    send::<GpuPicture>();
    send_sync::<GpuHandle>();
};

#[cfg(target_os = "macos")]
mod texture {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use slint::wgpu_30::wgpu;
    use slint::{Rgba8Pixel, SharedPixelBuffer};

    use super::{fits, strips, UploadError, STRIP_BYTES};

    /// How long one strip may take to reach the GPU.
    const STRIP_WAIT: Duration = Duration::from_secs(10);

    /// `buf` in a new texture on `device`, written a strip at a time, each submitted and waited for, so wgpu stages one
    /// strip at most.
    pub(super) fn upload(device: &wgpu::Device, queue: &wgpu::Queue, buf: &SharedPixelBuffer<Rgba8Pixel>) -> Result<wgpu::Texture, UploadError> {
        let (w, h) = (buf.width(), buf.height());
        if !fits((w, h), device.limits().max_texture_dimension_2d) {
            return Err(UploadError::TooBig);
        }
        // wgpu's handler for an error no scope catches panics. These catch every kind raised on this thread, and are popped
        // innermost first.
        let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("viewer picture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            // Slint wraps only a texture it could also draw into.
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let written = write(device, queue, &texture, buf);
        let caught = [popped(internal), popped(validation), popped(out_of_memory)];
        written?;
        for c in caught {
            if let Some(e) = c? {
                return Err(UploadError::Device(e.to_string()));
            }
        }
        Ok(texture)
    }

    fn write(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, buf: &SharedPixelBuffer<Rgba8Pixel>) -> Result<(), UploadError> {
        let w = buf.width();
        let row = w as usize * 4;
        for rows in strips(buf.height(), row, STRIP_BYTES) {
            let mut at = texture.as_image_copy();
            at.origin.y = rows.start;
            queue.write_texture(
                at,
                &buf.as_bytes()[rows.start as usize * row..rows.end as usize * row],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: rows.end - rows.start, depth_or_array_layers: 1 },
            );
            let submitted = queue.submit(std::iter::empty());
            device
                .poll(wgpu::PollType::Wait { submission_index: Some(submitted), timeout: Some(STRIP_WAIT) })
                .map_err(|e| UploadError::Device(e.to_string()))?;
        }
        Ok(())
    }

    /// The error `scope` caught, if any. wgpu-core resolves a pop at once; one left unresolved fails the upload.
    fn popped(scope: wgpu::ErrorScopeGuard) -> Result<Option<wgpu::Error>, UploadError> {
        match pin!(scope.pop()).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(e) => Ok(e),
            Poll::Pending => Err(UploadError::Device("error scope unresolved".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_cover_every_row_once_in_order() {
        let row = 44_828;
        let s = strips(4803, row, STRIP_BYTES);
        assert_eq!(s.first().map(|r| r.start), Some(0));
        assert_eq!(s.last().map(|r| r.end), Some(4803));
        for pair in s.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        for r in &s {
            assert!(!r.is_empty());
            assert!(r.len() * row <= STRIP_BYTES, "{r:?}");
        }
    }

    #[test]
    fn a_row_wider_than_a_strip_still_goes_alone() {
        assert_eq!(strips(3, 20_000_000, STRIP_BYTES), vec![0..1, 1..2, 2..3]);
    }

    #[test]
    fn a_fake_handle_is_let_go_with_its_last_clone() {
        let (handle, alive) = GpuHandle::fake(7, false);
        let clone = handle.clone();
        let worker = std::thread::spawn(move || clone.generation());
        drop(handle);
        assert_eq!(worker.join().unwrap(), 7);
        assert!(alive.upgrade().is_none());
    }

    #[test]
    fn a_failing_fake_upload_is_an_error() {
        let (handle, _alive) = GpuHandle::fake(1, true);
        let buf = SharedPixelBuffer::<Rgba8Pixel>::new(4, 2);
        assert!(matches!(handle.upload(&buf), Err(UploadError::Device(_))));
    }

    #[test]
    fn a_fake_upload_is_a_copy_of_the_picture() {
        let (handle, _alive) = GpuHandle::fake(1, false);
        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(3, 2);
        for (i, b) in buf.make_mut_bytes().iter_mut().enumerate() {
            *b = i as u8;
        }
        let pic = handle.upload(&buf).unwrap();
        assert_eq!(pic.size(), (3, 2));
        let img = pic.into_image().unwrap();
        assert_eq!(img.to_rgba8().unwrap().as_bytes(), buf.as_bytes());
    }

    #[test]
    fn a_refused_fake_picture_uploads_but_wont_wrap() {
        let (handle, _alive) = GpuHandle::fake_refused(1);
        let pic = handle.upload(&SharedPixelBuffer::<Rgba8Pixel>::new(3, 2)).unwrap();
        assert_eq!(pic.size(), (3, 2));
        assert!(matches!(pic.into_image(), Err(UploadError::Import(_))));
    }

    #[test]
    fn a_picture_over_the_device_limit_is_refused() {
        assert!(fits((16_384, 100), 16_384));
        assert!(!fits((16_385, 100), 16_384));
        assert!(!fits((100, 16_385), 16_384));
    }
}

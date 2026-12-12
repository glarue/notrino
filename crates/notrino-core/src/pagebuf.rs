//! Byte buffers for full-screen images. On macOS, a freed multi-MB `malloc` block stays counted in the
//! process footprint, and marking its pages reusable behind the allocator's back makes things worse (the
//! block is handed out again and re-dirtied). Large buffers here are mapped straight from the OS and
//! unmapped on drop, so the memory is gone the moment the buffer is. Small ones (and non-Unix) use a Vec.
use std::io;
use std::ops::{Deref, DerefMut};

/// Buffers at least this big are mapped (Unix only).
pub const MAP_MIN: usize = 1 << 20;

pub struct PageBuf(Inner);

enum Inner {
    Heap(Vec<u8>),
    #[cfg(unix)]
    Mapped { ptr: *mut u8, len: usize, cap: usize },
}

// SAFETY: the mapping is owned exclusively by this value, like a Vec's allocation.
unsafe impl Send for PageBuf {}
unsafe impl Sync for PageBuf {}

#[cfg(unix)]
fn map(cap: usize) -> io::Result<*mut u8> {
    // SAFETY: anonymous private mapping; no file, no fixed address. Pages are zero-filled and cost nothing
    // until touched.
    let p = unsafe {
        libc::mmap(std::ptr::null_mut(), cap, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
    };
    if p == libc::MAP_FAILED {
        Err(io::Error::last_os_error())
    } else {
        Ok(p.cast())
    }
}

impl PageBuf {
    /// An empty buffer that can take `cap` bytes without growing.
    pub fn with_capacity(cap: usize) -> PageBuf {
        #[cfg(unix)]
        if cap >= MAP_MIN {
            if let Ok(ptr) = map(cap) {
                return PageBuf(Inner::Mapped { ptr, len: 0, cap });
            }
        }
        PageBuf(Inner::Heap(Vec::with_capacity(cap)))
    }

    /// `len` zero bytes.
    pub fn zeroed(len: usize) -> PageBuf {
        let mut b = PageBuf::with_capacity(len);
        match &mut b.0 {
            Inner::Heap(v) => v.resize(len, 0),
            #[cfg(unix)]
            Inner::Mapped { len: l, .. } => *l = len, // fresh anonymous pages are already zero
        }
        b
    }

    pub fn is_mapped(&self) -> bool {
        !matches!(self.0, Inner::Heap(_))
    }
}

impl std::fmt::Debug for PageBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PageBuf({} bytes{})", self.len(), if self.is_mapped() { ", mapped" } else { "" })
    }
}

impl PartialEq for PageBuf {
    fn eq(&self, o: &PageBuf) -> bool {
        self[..] == o[..]
    }
}

impl From<Vec<u8>> for PageBuf {
    fn from(v: Vec<u8>) -> PageBuf {
        PageBuf(Inner::Heap(v))
    }
}

impl Deref for PageBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match &self.0 {
            Inner::Heap(v) => v,
            // SAFETY: `len` bytes from `ptr` are inside the live mapping and initialized (zero or written).
            #[cfg(unix)]
            Inner::Mapped { ptr, len, .. } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
        }
    }
}

impl DerefMut for PageBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        match &mut self.0 {
            Inner::Heap(v) => v,
            // SAFETY: as in `deref`; `&mut self` makes the access exclusive.
            #[cfg(unix)]
            Inner::Mapped { ptr, len, .. } => unsafe { std::slice::from_raw_parts_mut(*ptr, *len) },
        }
    }
}

impl io::Write for PageBuf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Inner::Heap(v) => v.extend_from_slice(buf),
            #[cfg(unix)]
            Inner::Mapped { ptr, len, cap } => {
                let need = *len + buf.len();
                if need > *cap {
                    let ncap = need.max(*cap * 2);
                    let np = map(ncap)?;
                    // SAFETY: both ranges are valid and disjoint; the old mapping is released after the copy.
                    unsafe {
                        std::ptr::copy_nonoverlapping(*ptr, np, *len);
                        libc::munmap((*ptr).cast(), *cap);
                    }
                    (*ptr, *cap) = (np, ncap);
                }
                // SAFETY: `need <= cap`, so the destination is inside the mapping.
                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), ptr.add(*len), buf.len()) };
                *len = need;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PageBuf {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Inner::Mapped { ptr, cap, .. } = self.0 {
            // SAFETY: `ptr`/`cap` describe a mapping this value owns; nothing borrows it any more.
            unsafe { libc::munmap(ptr.cast(), cap) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn small_buffers_use_the_heap() {
        assert!(!PageBuf::with_capacity(100).is_mapped());
        assert!(!PageBuf::from(vec![1, 2, 3]).is_mapped());
    }

    #[cfg(unix)]
    #[test]
    fn large_buffers_are_mapped_and_zeroed() {
        let mut b = PageBuf::zeroed(3 * MAP_MIN + 5);
        assert!(b.is_mapped());
        assert_eq!(b.len(), 3 * MAP_MIN + 5);
        assert!(b.iter().all(|&x| x == 0));
        b[7] = 9;
        assert_eq!(b[7], 9);
    }

    #[test]
    fn write_appends_and_grows_past_capacity() {
        for cap in [16, MAP_MIN] {
            let mut b = PageBuf::with_capacity(cap);
            let chunk: Vec<u8> = (0..=255).collect();
            for _ in 0..(cap / 256 + 3) {
                b.write_all(&chunk).unwrap();
            }
            assert_eq!(b.len(), (cap / 256 + 3) * 256);
            assert!(b.chunks(256).all(|c| c == chunk.as_slice()));
        }
    }
}

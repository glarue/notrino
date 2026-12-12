//! Where the running bundle sits, and whether Nōtrino can replace itself there. An app opened from Downloads while
//! still quarantined runs translocated (Gatekeeper's read-only copy at a random path), one opened from the DMG runs
//! from a read-only disk image, and one in a folder this user can't write can't be replaced either.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Nōtrino can replace itself where it is.
    Writable,
    /// Running from Gatekeeper's read-only copy; `original` is the bundle where the user put it.
    Translocated { original: PathBuf },
    /// Running from a read-only disk image (the DMG).
    DiskImage,
    /// The bundle, or the folder it sits in, can't be written.
    ReadOnly,
}

/// The questions [`classify`] asks about a bundle.
pub trait PlaceProbe {
    /// The bundle where the user put it, when `bundle` runs translocated.
    fn translocated_original(&self, bundle: &Path) -> Option<PathBuf>;
    /// Whether `bundle` is on a read-only disk image.
    fn on_disk_image(&self, bundle: &Path) -> bool;
    /// Whether `bundle` and the folder it sits in can be written.
    fn writable(&self, bundle: &Path) -> bool;
}

/// Where `bundle` runs, by `p`'s answers in order: translocated, then on a disk image, then writable; each is asked
/// only when the ones before it said no.
pub fn classify(bundle: &Path, p: &dyn PlaceProbe) -> Placement {
    if let Some(original) = p.translocated_original(bundle) {
        Placement::Translocated { original }
    } else if p.on_disk_image(bundle) {
        Placement::DiskImage
    } else if p.writable(bundle) {
        Placement::Writable
    } else {
        Placement::ReadOnly
    }
}

/// The real probe. macOS: Security's translocation calls, `statfs` and `access`. Elsewhere every bundle is writable,
/// where it was put.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacProbe;

#[cfg(target_os = "macos")]
impl PlaceProbe for MacProbe {
    /// Only a path with `/AppTranslocation/` in it (where Gatekeeper puts its copies) is asked of Security.
    fn translocated_original(&self, bundle: &Path) -> Option<PathBuf> {
        if !bundle.to_string_lossy().contains("/AppTranslocation/") {
            return None;
        }
        mac::original_of(bundle)
    }

    /// Under `/Volumes/`, on a read-only mount.
    fn on_disk_image(&self, bundle: &Path) -> bool {
        bundle.starts_with("/Volumes") && mac::read_only_mount(bundle)
    }

    /// `access(W_OK)` on the bundle and on its folder.
    fn writable(&self, bundle: &Path) -> bool {
        mac::may_write(bundle) && bundle.parent().is_some_and(mac::may_write)
    }
}

#[cfg(not(target_os = "macos"))]
impl PlaceProbe for MacProbe {
    fn translocated_original(&self, _: &Path) -> Option<PathBuf> {
        None
    }

    fn on_disk_image(&self, _: &Path) -> bool {
        false
    }

    fn writable(&self, _: &Path) -> bool {
        true
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2_core_foundation::{CFRetained, CFURL};
    use std::ffi::{c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr::{self, NonNull};

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        /// `Boolean SecTranslocateIsTranslocatedURL(CFURLRef, bool *, CFErrorRef *)`: true when it could tell.
        fn SecTranslocateIsTranslocatedURL(path: &CFURL, is_translocated: *mut bool, error: *mut *mut c_void) -> u8;
        /// `CFURLRef SecTranslocateCreateOriginalPathForURL(CFURLRef, CFErrorRef *)`: Create rule, or null.
        fn SecTranslocateCreateOriginalPathForURL(translocated: &CFURL, error: *mut *mut c_void) -> *mut CFURL;
    }

    /// The bundle where the user put `bundle`, when Security says `bundle` runs translocated.
    pub(super) fn original_of(bundle: &Path) -> Option<PathBuf> {
        let url = CFURL::from_file_path(bundle)?;
        let mut translocated = false;
        // SAFETY: a live URL and a live `bool`; the error out-parameter may be null.
        let told = unsafe { SecTranslocateIsTranslocatedURL(&url, &mut translocated, ptr::null_mut()) };
        if told == 0 || !translocated {
            return None;
        }
        // SAFETY: a live URL and a null error out-parameter. The result follows the Create rule (or is null): one
        // reference that is ours to release.
        let original = NonNull::new(unsafe { SecTranslocateCreateOriginalPathForURL(&url, ptr::null_mut()) })?;
        // SAFETY: that one reference moves into `CFRetained`.
        unsafe { CFRetained::from_raw(original) }.to_file_path()
    }

    /// Whether `path` is on a read-only mount (`statfs`'s `MNT_RDONLY`); false when it can't tell.
    pub(super) fn read_only_mount(path: &Path) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
        // SAFETY: `statfs` fills a zeroed (valid) `statfs` from a live C string.
        unsafe {
            let mut st: libc::statfs = std::mem::zeroed();
            libc::statfs(c.as_ptr(), &mut st) == 0 && st.f_flags & libc::MNT_RDONLY as u32 != 0
        }
    }

    /// Whether this user may write `path` (`access(W_OK)`, which a read-only mount refuses too).
    pub(super) fn may_write(path: &Path) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
        // SAFETY: `access` on a live C string.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Answers as told, and logs what it was asked.
    struct Fake {
        bundle: PathBuf,
        original: Option<PathBuf>,
        disk_image: bool,
        writable: bool,
        asked: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn new(original: Option<&str>, disk_image: bool, writable: bool) -> Fake {
            Fake {
                bundle: PathBuf::from("/Somewhere/Nōtrino.app"),
                original: original.map(PathBuf::from),
                disk_image,
                writable,
                asked: RefCell::default(),
            }
        }

        fn ask(&self, bundle: &Path, what: &'static str) {
            assert_eq!(bundle, self.bundle, "asked about the bundle");
            self.asked.borrow_mut().push(what);
        }
    }

    impl PlaceProbe for Fake {
        fn translocated_original(&self, bundle: &Path) -> Option<PathBuf> {
            self.ask(bundle, "translocated");
            self.original.clone()
        }
        fn on_disk_image(&self, bundle: &Path) -> bool {
            self.ask(bundle, "disk image");
            self.disk_image
        }
        fn writable(&self, bundle: &Path) -> bool {
            self.ask(bundle, "writable");
            self.writable
        }
    }

    /// Each check is asked only when the ones before it said no.
    #[test]
    fn classify_orders_translocated_then_disk_image_then_writable() {
        let original = "/Users/someone/Downloads/Nōtrino.app";
        let cases = [
            (
                Fake::new(Some(original), true, true),
                Placement::Translocated { original: original.into() },
                &["translocated"][..],
            ),
            (Fake::new(None, true, true), Placement::DiskImage, &["translocated", "disk image"][..]),
            (Fake::new(None, false, true), Placement::Writable, &["translocated", "disk image", "writable"][..]),
            (Fake::new(None, false, false), Placement::ReadOnly, &["translocated", "disk image", "writable"][..]),
        ];
        for (fake, want, asked) in cases {
            assert_eq!(classify(&fake.bundle, &fake), want);
            assert_eq!(*fake.asked.borrow(), asked, "{want:?}");
        }
    }

    /// A bundle in a temp folder is where it was put, not on a disk image, and writable. Under a folder named
    /// `AppTranslocation` Security is asked, and it isn't fooled by the name.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_probe_sees_a_temp_folder_as_writable() {
        let d = tempfile::tempdir().unwrap();
        for bundle in [d.path().join("Nōtrino.app"), d.path().join("AppTranslocation").join("Nōtrino.app")] {
            std::fs::create_dir_all(&bundle).unwrap();
            assert_eq!(classify(&bundle, &MacProbe), Placement::Writable, "{}", bundle.display());
        }
    }

    /// Writable means the bundle and the folder it sits in.
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_probe_needs_the_bundle_and_its_folder_writable() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().join("Apps");
        let bundle = folder.join("Nōtrino.app");
        std::fs::create_dir_all(&bundle).unwrap();
        mode(&bundle, 0o555);
        let locked_bundle = MacProbe.writable(&bundle);
        mode(&bundle, 0o755);
        mode(&folder, 0o555);
        let locked_folder = MacProbe.writable(&bundle);
        mode(&folder, 0o755);
        assert!(!locked_bundle, "a read-only bundle");
        assert!(!locked_folder, "a read-only folder");
        assert!(MacProbe.writable(&bundle));
    }
}

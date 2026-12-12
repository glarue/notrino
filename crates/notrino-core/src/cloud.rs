//! Files still in the cloud: the stand-ins (dataless placeholders) iCloud Drive, Dropbox and OneDrive leave until a
//! file is opened. Reading one blocks until it downloads, so they are told apart from metadata alone, never contents.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// macOS `st_flags`: the file's data isn't on this computer.
pub const SF_DATALESS: u32 = 0x4000_0000;
/// Windows file attributes: recall on data access, recall on open, offline.
pub const WINDOWS_RECALL: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;

/// From metadata only: macOS `st_flags & SF_DATALESS`; Windows `file_attributes & WINDOWS_RECALL`; else false.
#[cfg(target_os = "macos")]
pub fn is_stand_in(meta: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    meta.st_flags() & SF_DATALESS != 0
}

/// From metadata only: macOS `st_flags & SF_DATALESS`; Windows `file_attributes & WINDOWS_RECALL`; else false.
#[cfg(windows)]
pub fn is_stand_in(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & WINDOWS_RECALL != 0
}

/// From metadata only: macOS `st_flags & SF_DATALESS`; Windows `file_attributes & WINDOWS_RECALL`; else false.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn is_stand_in(_meta: &fs::Metadata) -> bool {
    false
}

/// ".<name>.icloud" → "<name>".
pub fn icloud_stub_of(name: &str) -> Option<&str> {
    let name = name.strip_prefix('.')?.strip_suffix(".icloud")?;
    (!name.is_empty()).then_some(name)
}

/// The iCloud stub `.<name>.icloud` beside `abs`, which stands for it on macOS 13 while it is in the cloud.
pub fn icloud_stub(abs: &Path) -> Option<PathBuf> {
    let name = abs.file_name()?.to_str()?;
    Some(abs.with_file_name(format!(".{name}.icloud")))
}

/// `abs` is a stand-in, or is missing while `.<name>.icloud` sits beside it.
pub fn stand_in_at(abs: &Path) -> bool {
    match fs::metadata(abs) {
        Ok(meta) => is_stand_in(&meta),
        Err(e) if e.kind() == io::ErrorKind::NotFound => icloud_stub(abs).is_some_and(|stub| fs::symlink_metadata(stub).is_ok()),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_file_is_not_a_stand_in() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.md");
        fs::write(&p, "text").unwrap();
        assert!(!is_stand_in(&fs::metadata(&p).unwrap()));
        assert!(!stand_in_at(&p));
        assert!(!stand_in_at(&d.path().join("missing.md")), "missing, with no stub");
    }

    #[test]
    fn icloud_stub_names() {
        assert_eq!(icloud_stub_of(".a.md.icloud"), Some("a.md"));
        assert_eq!(icloud_stub_of(".0942-hi.md.icloud"), Some("0942-hi.md"));
        for name in ["a.md.icloud", ".a.md", ".icloud", "..icloud"] {
            assert_eq!(icloud_stub_of(name), None, "{name}");
        }
        assert_eq!(icloud_stub(Path::new("/n/Inbox/a.md")), Some(PathBuf::from("/n/Inbox/.a.md.icloud")));
    }

    #[test]
    fn a_missing_file_with_a_stub_is_a_stand_in() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        fs::write(d.path().join(".a.md.icloud"), "a plist")?;
        assert!(stand_in_at(&d.path().join("a.md")));
        // The file arrived: it is read as itself, and the stub left behind no longer counts.
        fs::write(d.path().join("a.md"), "text")?;
        assert!(!stand_in_at(&d.path().join("a.md")));
        Ok(())
    }
}

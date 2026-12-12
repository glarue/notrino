//! The files side of syncing on macOS: the Trash, iCloud's hidden conflict versions of a note, and starting the
//! download of a note still in iCloud. Each call runs in its own autorelease pool: the sync engine calls them from its
//! own threads.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use notrino_core::cloud;
use notrino_core::fsutil::hex_hash;
use notrino_core::syncer::HiddenVersion;
use objc2::msg_send;
use objc2::rc::{autoreleasepool, Retained};
use objc2_foundation::{NSCocoaErrorDomain, NSError, NSFileManager, NSFileVersion, NSPOSIXErrorDomain, NSURL};
use objc2_foundation::{NSFileNoSuchFileError, NSFileReadNoSuchFileError};

/// Moves the file at `path` to the Trash (`trashItemAtURL:resultingItemURL:error:`).
pub fn trash(path: &Path) -> io::Result<()> {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("no file URL for {}", path.display())));
        };
        NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None).map_err(|e| io_error(&e))
    })
}

/// iCloud's unresolved conflict versions of the item at `path`, each read as text; none for an item not in iCloud. A
/// version whose file is gone, still in the cloud or can't be read, or isn't UTF-8 text, is left out, with a log line.
pub fn icloud_versions(path: &Path) -> Vec<HiddenVersion> {
    autoreleasepool(|_| conflict_versions(path).iter().filter_map(|v| hidden_version(v)).collect())
}

/// Marks each of iCloud's unresolved conflict versions of the item at `path` that `versions` lists (by id, from its
/// file read again) resolved, and removes it. Any other version, and one that can't be read, is left alone, and nothing
/// is done to an item not in iCloud.
pub fn resolve_icloud_versions(path: &Path, versions: &[HiddenVersion]) -> io::Result<()> {
    autoreleasepool(|_| {
        for v in conflict_versions(path) {
            let listed = read_version(&v).is_some_and(|(_, bytes, ms)| {
                let id = version_id(&bytes, ms);
                versions.iter().any(|h| h.id == id)
            });
            if listed {
                v.setResolved(true);
                v.removeAndReturnError().map_err(|e| io_error(&e))?;
            }
        }
        Ok(())
    })
}

/// Whether the item at `path` is in iCloud (`isUbiquitousItemAtURL:`).
pub fn in_icloud(path: &Path) -> bool {
    autoreleasepool(|_| NSURL::from_file_path(path).is_some_and(|url| NSFileManager::defaultManager().isUbiquitousItemAtURL(&url)))
}

/// Asks iCloud to download the item at `path` (`startDownloadingUbiquitousItemAtURL:error:`); true when it was asked.
pub fn start_download(path: &Path) -> bool {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else { return false };
        match NSFileManager::defaultManager().startDownloadingUbiquitousItemAtURL_error(&url) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("sync: starting the download of {}: {}", path.display(), e.localizedDescription());
                false
            }
        }
    })
}

/// iCloud's unresolved conflict versions of the item at `path`. An item not in iCloud (`isUbiquitousItemAtURL:`) has
/// none, and `NSFileVersion` isn't asked.
fn conflict_versions(path: &Path) -> Vec<Retained<NSFileVersion>> {
    let Some(url) = NSURL::from_file_path(path) else { return Vec::new() };
    if !NSFileManager::defaultManager().isUbiquitousItemAtURL(&url) {
        return Vec::new();
    }
    NSFileVersion::unresolvedConflictVersionsOfItemAtURL(&url).map(|a| a.to_vec()).unwrap_or_default()
}

/// The version `v` as the engine sees it: its id (`version_id`), its file's text and its modification time.
fn hidden_version(v: &NSFileVersion) -> Option<HiddenVersion> {
    let (file, bytes, ms) = read_version(v)?;
    let id = version_id(&bytes, ms);
    let Ok(text) = String::from_utf8(bytes) else {
        log::warn!("sync: iCloud's version {} isn't UTF-8 text; left out", file.display());
        return None;
    };
    let modified = ms.and_then(DateTime::from_timestamp_millis).map(|d| d.with_timezone(&Local).fixed_offset());
    Some(HiddenVersion { id, text, modified })
}

/// The version `v`'s file in iCloud's version store, its bytes, and its modification time in Unix milliseconds. `None`
/// when the file is still in the cloud or can't be read (`version_bytes`); `None` once the version's storage is deleted
/// (its `URL` is nil then).
fn read_version(v: &NSFileVersion) -> Option<(PathBuf, Vec<u8>, Option<i64>)> {
    // SAFETY: `URL` takes no arguments and returns an `NSURL`, or nil once the version's storage is deleted
    // (NSFileVersion.h), so it's read as optional: the binding declares it nonnull and would panic on nil.
    let url: Option<Retained<NSURL>> = unsafe { msg_send![v, URL] };
    let file = url?.to_file_path()?;
    let bytes = version_bytes(&file, &cloud::stand_in_at)?;
    let ms = v.modificationDate().map(|d| (d.timeIntervalSince1970() * 1000.0).round() as i64);
    Some((file, bytes, ms))
}

/// The bytes of a version's file. `None` while it's still in the cloud (`in_cloud`), and it isn't read: the version is
/// left out, and asked about again later. `None`, with a log line, when it can't be read.
fn version_bytes(file: &Path, in_cloud: &dyn Fn(&Path) -> bool) -> Option<Vec<u8>> {
    if in_cloud(file) {
        log::info!("sync: iCloud's version {} is still in the cloud: left out for now", file.display());
        return None;
    }
    match fs::read(file) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            log::warn!("sync: reading iCloud's version {}: {e}", file.display());
            None
        }
    }
}

/// The id of a version whose file holds `bytes`, modified at `ms` (Unix milliseconds): the bytes' hex hash, `|`, then
/// the time, empty when there's none. A version's bytes and time never change, so it's found by its id again; two with
/// the same bytes and time are one text, merged already.
fn version_id(bytes: &[u8], ms: Option<i64>) -> String {
    format!("{}|{}", hex_hash(bytes), ms.map(|ms| ms.to_string()).unwrap_or_default())
}

/// `e` as an `io::Error`: a POSIX error by its errno; otherwise with Foundation's description, `NotFound` for a
/// missing file and `Other` for the rest.
fn io_error(e: &NSError) -> io::Error {
    // SAFETY: Foundation's error domain constants are immutable `NSString`s, valid for the life of the process.
    let (posix, cocoa) = unsafe { (NSPOSIXErrorDomain, NSCocoaErrorDomain) };
    let domain = e.domain();
    if domain.isEqualToString(posix) {
        return io::Error::from_raw_os_error(e.code() as i32);
    }
    let missing_codes = [NSFileNoSuchFileError, NSFileReadNoSuchFileError];
    let missing = domain.isEqualToString(cocoa) && missing_codes.contains(&e.code());
    let kind = if missing { io::ErrorKind::NotFound } else { io::ErrorKind::Other };
    io::Error::new(kind, e.localizedDescription().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version's id is its bytes' hash and its time in Unix milliseconds, the time empty when it has none.
    #[test]
    fn a_version_id_is_its_hash_and_time() {
        assert_eq!(version_id(b"words", Some(1_763_923_200_123)), format!("{}|1763923200123", hex_hash(b"words")));
        assert_eq!(version_id(b"words", None), format!("{}|", hex_hash(b"words")));
    }

    /// A version's file still in the cloud isn't read (it's left out, and asked about again later); one here is.
    #[test]
    fn a_version_file_in_the_cloud_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("version.md");
        fs::write(&file, "words").unwrap();
        assert_eq!(version_bytes(&file, &|_: &Path| true), None);
        assert_eq!(version_bytes(&file, &|_: &Path| false).as_deref(), Some(&b"words"[..]));
        assert_eq!(version_bytes(&d.path().join("gone.md"), &|_: &Path| false), None, "a file that can't be read");
    }

    /// A POSIX error keeps its errno; Cocoa's missing file is `NotFound`.
    #[test]
    fn foundation_errors_become_io_errors() {
        // SAFETY: Foundation's error domain constants are immutable `NSString`s, valid for the life of the process.
        let (posix, cocoa) = unsafe { (NSPOSIXErrorDomain, NSCocoaErrorDomain) };
        let e = io_error(&NSError::new(libc::EACCES as isize, posix));
        assert_eq!(e.raw_os_error(), Some(libc::EACCES));
        assert_eq!(io_error(&NSError::new(NSFileNoSuchFileError, cocoa)).kind(), io::ErrorKind::NotFound);
        assert_eq!(io_error(&NSError::new(NSFileReadNoSuchFileError, cocoa)).kind(), io::ErrorKind::NotFound);
        assert_eq!(io_error(&NSError::new(1, cocoa)).kind(), io::ErrorKind::Other);
    }
}

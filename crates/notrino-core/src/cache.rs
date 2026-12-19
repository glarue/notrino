//! The per-machine index cache: `<cache dir>/Notrino/<folder key>/`.

use std::io;
use std::path::{Path, PathBuf};

pub const HOME: &str = "Notrino";
pub const INDEX_FILE: &str = "index.sqlite";

/// `<cache dir>/Notrino` (`~/Library/Caches/Notrino` on macOS).
pub fn home() -> PathBuf {
    crate::places::cache_dir().unwrap_or_else(std::env::temp_dir).join(HOME)
}

/// First 16 hex chars of blake3 over the canonical path (or the path as given).
pub fn folder_key(root: &Path) -> String {
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let hash = blake3::hash(canon.as_os_str().as_encoded_bytes());
    hash.to_hex()[..16].to_string()
}

/// Makes `home/<key>/`, records the notes folder in `home/<key>/folder` when
/// missing, and returns `home/<key>/index.sqlite`.
pub fn index_path(home: &Path, root: &Path) -> io::Result<PathBuf> {
    let dir = home.join(folder_key(root));
    std::fs::create_dir_all(&dir)?;
    let named = dir.join("folder");
    if !named.exists() {
        std::fs::write(&named, root.to_string_lossy().as_bytes())?;
    }
    Ok(dir.join(INDEX_FILE))
}

/// This Mac has opened the notes folder `root` before: `home/<key>/folder` (`index_path`'s record) is there.
pub fn seen(home: &Path, root: &Path) -> bool {
    home.join(folder_key(root)).join("folder").exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn one_folder_one_key() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        let b = t.path().join("b");
        fs::create_dir_all(a.join("x")).unwrap();
        fs::create_dir_all(&b).unwrap();
        assert_eq!(folder_key(&a), folder_key(&a.join("x/..")));
        assert_ne!(folder_key(&a), folder_key(&b));
        let k = folder_key(&a);
        assert_eq!(k.len(), 16);
        assert!(k.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_folder_shares_its_key() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        let l = t.path().join("l");
        fs::create_dir_all(&a).unwrap();
        std::os::unix::fs::symlink(&a, &l).unwrap();
        assert_eq!(folder_key(&l), folder_key(&a));
    }

    #[test]
    fn index_path_makes_its_folder_and_names_the_notes_folder() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let root = t.path().join("notes");
        fs::create_dir_all(&root).unwrap();
        let p = index_path(&home, &root).unwrap();
        assert_eq!(p, home.join(folder_key(&root)).join("index.sqlite"));
        assert!(p.parent().unwrap().is_dir());
        let named = fs::read_to_string(home.join(folder_key(&root)).join("folder")).unwrap();
        assert_eq!(named, root.to_string_lossy());
    }

    #[test]
    fn a_folder_is_seen_once_its_cache_folder_names_it() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join("home");
        let (root, other) = (t.path().join("notes"), t.path().join("other"));
        fs::create_dir_all(root.join("x")).unwrap();
        fs::create_dir_all(&other).unwrap();
        assert!(!seen(&home, &root), "no cache yet");
        index_path(&home, &root).unwrap();
        assert!(seen(&home, &root) && seen(&home, &root.join("x/..")), "the same folder, however it is spelled");
        assert!(!seen(&home, &other));
        fs::remove_file(home.join(folder_key(&root)).join("folder")).unwrap();
        assert!(!seen(&home, &root), "a cache folder that doesn't name it");
    }

    #[test]
    fn the_cache_home_is_notrino() {
        assert!(home().ends_with("Notrino"));
    }
}

//! This computer's own data folder, which no sync program shares, and the id that tells this computer's files from
//! another's.

use std::io;
use std::path::{Path, PathBuf};

use ulid::Ulid;

use crate::fsutil::atomic_write;

/// The file in the data folder that holds the computer id.
pub const COMPUTER_ID: &str = "computer-id";
/// The folder in the data folder that holds this computer's drafts: the current one and the dismissed ones.
pub const DRAFTS: &str = "drafts";
/// The file in the data folder that lists the notes folders whose drafts moved into `DRAFTS`, one folder key
/// (`cache::folder_key`) per line.
pub const DRAFTS_MOVED: &str = "drafts-moved";
/// The folder in the data folder that holds this computer's version history of each notes folder
/// (`history`): `<folder key>.sqlite`, the key `cache::folder_key`.
pub const HISTORY: &str = "history";

/// This computer's own data folder: `places::data_local_dir()/Notrino` (temp dir + "Notrino" when there is none).
pub fn data_home() -> PathBuf {
    crate::places::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Notrino")
}

/// The computer id in `<data>/computer-id`, made once with `Ulid::new()` and written atomically; a file that doesn't
/// hold a ULID is replaced.
pub fn computer_id(data: &Path) -> io::Result<Ulid> {
    let file = data.join(COMPUTER_ID);
    if let Some(id) = std::fs::read_to_string(&file).ok().and_then(|s| Ulid::from_string(s.trim()).ok()) {
        return Ok(id);
    }
    std::fs::create_dir_all(data)?;
    let id = Ulid::new();
    atomic_write(&file, id.to_string().as_bytes())?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computer_id_is_made_once_and_kept() {
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("data");
        let a = computer_id(&data).unwrap();
        assert_eq!(computer_id(&data).unwrap(), a);
        assert_eq!(std::fs::read_to_string(data.join(COMPUTER_ID)).unwrap().trim(), a.to_string());
    }

    #[test]
    fn a_damaged_computer_id_is_replaced() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(COMPUTER_ID), "junk").unwrap();
        let id = computer_id(d.path()).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join(COMPUTER_ID)).unwrap().trim(), id.to_string());
    }
}

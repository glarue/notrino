//! Nōtrino's own small state, `state-notrino.toml` (the Tauri app never reads it): the panel-open counter, the last
//! notes folder that opened, where Settings was, and the browse window's frame and choices. Every key is optional, and
//! one this build doesn't know (an older build's `draft_move`) is ignored; a missing, unreadable or malformed file reads
//! as empty. Every write is a read-modify-write under one process-wide
//! lock ([`update`]), so a writer never drops a field it does not touch.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// How many times the panel has opened.
    #[serde(default)]
    pub opens: u32,
    /// The last configured notes folder that opened at launch (a fallback is never recorded here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_good_root: Option<PathBuf>,
    /// Where the Settings window was when it last hid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_window: Option<WinSpot>,
    /// The browse window: where it was when it last hid, and its choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browse: Option<BrowseState>,
}

/// What the browse window keeps between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowseState {
    /// Its frame when it last hid (`None` until then: it opens centered).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<WinFrame>,
    /// Pages show as rows (else as blocks).
    #[serde(default)]
    pub rows: bool,
    /// The sidebar is collapsed to its rail of icons.
    #[serde(default)]
    pub rail: bool,
}

/// A window's outer frame on a display (`platform::displays()`'s id), in placement units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinFrame {
    #[serde(default)]
    pub display: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub w: i32,
    #[serde(default)]
    pub h: i32,
}

/// A window's outer top-left on a display (`platform::displays()`'s id), in placement units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinSpot {
    pub display: String,
    pub x: i32,
    pub y: i32,
}

/// `state-notrino.toml` in the config home (`notrino_core::config::home`). Only `AppState::init` asks for it: tests
/// pass their own path.
pub fn default_path() -> PathBuf {
    notrino_core::config::home().join("state-notrino.toml")
}

/// The state at `path`; empty when the file is missing, unreadable or malformed.
pub fn load(path: &Path) -> State {
    std::fs::read_to_string(path).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
}

/// Serializes every [`update`] in the process. Only in the process: two Nōtrino processes would interleave their
/// updates, and the later rename would win. They never run side by side: a second launch hands off to the one holding
/// the instance lock (`instance`) and exits, and a relaunched one waits, before it reads any state, for the old one to
/// exit (its writes done) and let go of the lock. Only a launch that goes on without the lock (`Claim::Unlocked`,
/// `Claim::TookOver`) can run beside another.
static LOCK: Mutex<()> = Mutex::new(());

/// Loads the state at `path`, runs `f` on it, and when that changed it writes it back (a temp file beside it, then a
/// rename; no fsync). `Ok(true)` when it wrote. Makes the parent folder. A state that can't be serialized (a path that
/// is not UTF-8) is an `Err`, and nothing is written.
pub fn update(path: &Path, f: impl FnOnce(&mut State)) -> std::io::Result<bool> {
    let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let was = load(path);
    let mut now = was.clone();
    f(&mut now);
    if now == was {
        return Ok(false);
    }
    let text = toml::to_string(&now).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let wrote = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path));
    if wrote.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    wrote.map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_keeps_the_fields_it_does_not_touch() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("Notrino/state-notrino.toml");
        let odd = PathBuf::from("/Users/a b/Nōtes & <x>");
        assert!(update(&p, |s| s.last_good_root = Some(odd.clone())).unwrap());
        assert!(update(&p, |s| s.opens = 7).unwrap());
        assert!(update(&p, |s| s.settings_window = Some(WinSpot { display: "a".into(), x: -40, y: 33 })).unwrap());
        let s = load(&p);
        assert_eq!((s.opens, s.last_good_root), (7, Some(odd)));
        assert_eq!(s.settings_window, Some(WinSpot { display: "a".into(), x: -40, y: 33 }));
        assert!(!update(&p, |s| s.opens = 7).unwrap(), "nothing changed: nothing written");
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, ["state-notrino.toml"], "no temp file left");
    }

    /// The browse window's state comes back as written, an update of another field keeps it, an older build's file
    /// reads without it, and a partial one reads with the missing fields at their defaults.
    #[test]
    fn the_browse_state_round_trips_and_old_files_read_without_it() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state-notrino.toml");
        let frame = WinFrame { display: "37D8832A-2D66".into(), x: -1200, y: 40, w: 1040, h: 748 };
        let browse = BrowseState { frame: Some(frame), rows: true, rail: false };
        update(&p, |s| s.browse = Some(browse.clone())).unwrap();
        update(&p, |s| s.opens = 3).unwrap();
        assert_eq!(load(&p).browse, Some(browse));
        std::fs::write(&p, "opens = 41\n[settings_window]\ndisplay = \"a\"\nx = 1\ny = 2\n").unwrap();
        let old = load(&p);
        assert_eq!((old.opens, old.browse), (41, None), "a file from before the browse window");
        std::fs::write(&p, "[browse]\nrail = true\n").unwrap();
        assert_eq!(load(&p).browse, Some(BrowseState { frame: None, rows: false, rail: true }));
    }

    /// Older builds kept a draft move here: its table is ignored, and the other fields still load.
    #[test]
    fn an_old_state_file_with_a_draft_move_still_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state-notrino.toml");
        std::fs::write(&p, "opens = 7\n[draft_move]\nfrom = \"/a\"\nto = \"/b\"\n").unwrap();
        assert_eq!(load(&p).opens, 7);
    }

    #[test]
    fn a_malformed_file_reads_as_empty_and_the_next_update_replaces_it() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state-notrino.toml");
        for text in ["opens = 41\n", "= = not toml", "opens = \"many\"\n[settings_window]\nx = 3\n"] {
            std::fs::write(&p, text).unwrap();
            let s = load(&p);
            assert_eq!((s.last_good_root, s.settings_window), (None, None), "{text}");
        }
        std::fs::write(&p, "opens = 41\n").unwrap();
        assert_eq!(load(&p).opens, 41, "an older build's file");
        std::fs::write(&p, "= = not toml").unwrap();
        update(&p, |s| s.opens = 1).unwrap();
        assert_eq!(load(&p), State { opens: 1, ..Default::default() });
    }
}

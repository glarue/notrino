//! The updater's own record, `update.json` beside `settings.toml`: when the feed last answered a check, the version a
//! restart handed off to, and an update that failed to apply. A key this build doesn't know is ignored, a missing one
//! is empty, and a missing, unreadable or malformed file reads as empty.
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The record's file name, beside `settings.toml`.
pub const FILE: &str = "update.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// When the feed last answered a check; whole unix seconds in the file.
    #[serde(with = "unix_secs", skip_serializing_if = "Option::is_none")]
    pub last_check: Option<SystemTime>,
    /// The version a restart handed off to. The next launch settles it ([`launch_outcome`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updating_to: Option<String>,
    /// An update that didn't apply. While it is here, nothing applies at launch (`update::apply_at_launch`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<Failed>,
}

/// An update that didn't apply: the old version started again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    pub version: String,
    /// The local date it failed, `YYYY-MM-DD`.
    pub day: String,
}

/// What became of the update a restart handed off to ([`launch_outcome`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It applied: this version is running.
    Updated(String),
    /// The update to this version didn't apply.
    Failed(String),
}

/// `update.json` beside `settings.toml`, in the config home. Tests pass their own path.
pub fn path() -> PathBuf {
    path_in(&notrino_core::config::Settings::default_path())
}

/// `update.json` beside the settings file `settings_file`.
fn path_in(settings_file: &Path) -> PathBuf {
    settings_file.with_file_name(FILE)
}

/// The record at `path`; empty when the file is missing, unreadable or malformed (logged, unless it's missing).
pub fn load(path: &Path) -> Record {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log::warn!("couldn't read the update record {}: {e}", path.display());
            }
            return Record::default();
        }
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        log::warn!("the update record {} is malformed ({e}); starting afresh", path.display());
        Record::default()
    })
}

/// Writes `r` to `path` atomically (a temp file beside it, then a rename), making its folder.
pub fn save(path: &Path, r: &Record) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(r).map_err(io::Error::other)?;
    json.push(b'\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    notrino_core::fsutil::atomic_write(path, &json)
}

/// Settles, at launch, the update a restart handed off to, with `current` the running version and `today` the local
/// date (`YYYY-MM-DD`). Versions compare as `x.y.z` numbers (one that isn't `x.y.z` is only equal or not):
/// - `current` is that version → `Updated`, and any earlier failure is cleared;
/// - `current` is newer (installed by hand) → no outcome, and any earlier failure is cleared;
/// - else the old version started again → `Failed`, recorded with `today`.
///
/// Each way `updating_to` is cleared. Without one, the record is returned as it was and there is no outcome.
pub fn launch_outcome(r: &Record, current: &str, today: &str) -> (Record, Option<Outcome>) {
    let Some(version) = &r.updating_to else {
        return (r.clone(), None);
    };
    let mut after = Record { updating_to: None, failed: None, ..r.clone() };
    let order = match (x_y_z(current), x_y_z(version)) {
        (Some(c), Some(v)) => c.cmp(&v),
        _ if current == version => Ordering::Equal,
        _ => Ordering::Less,
    };
    let outcome = match order {
        Ordering::Equal => Some(Outcome::Updated(version.clone())),
        Ordering::Greater => None,
        Ordering::Less => {
            after.failed = Some(Failed { version: version.clone(), day: today.to_owned() });
            Some(Outcome::Failed(version.clone()))
        }
    };
    (after, outcome)
}

/// The record to write just before Velopack's startup hook applies a downloaded update, as Restart writes it before its
/// hand-off: `updating_to` names the version `pending`, so the next launch settles that apply (`launch_outcome`: one
/// that failed is recorded, and `update::apply_at_launch` doesn't try it again). Only when the hook `will_apply` and
/// `pending` is newer than `current` (as `x.y.z` numbers; a version that isn't is newer when it differs, as Velopack
/// found it newer); `None` when there is nothing to write.
pub fn record_launch_apply(r: &Record, will_apply: bool, pending: Option<&str>, current: &str) -> Option<Record> {
    let pending = pending.filter(|_| will_apply)?;
    let newer = match (x_y_z(pending), x_y_z(current)) {
        (Some(p), Some(c)) => p > c,
        _ => pending != current,
    };
    if !newer || r.updating_to.as_deref() == Some(pending) {
        return None;
    }
    Some(Record { updating_to: Some(pending.to_owned()), ..r.clone() })
}

/// `v` as `[x, y, z]` when it is three dot-separated runs of digits.
fn x_y_z(v: &str) -> Option<[u64; 3]> {
    // Digits only: `parse` alone would take a leading `+`.
    let number = |p: &str| if p.bytes().all(|b| b.is_ascii_digit()) { p.parse().ok() } else { None };
    let mut parts = v.split('.').map(number);
    let n = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(n)
}

/// `Option<SystemTime>` as whole unix seconds; a time before 1970 is written as 0, and one too far out to be a time
/// doesn't load.
mod unix_secs {
    use serde::{de, Deserialize, Deserializer, Serializer};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub fn serialize<S: Serializer>(t: &Option<SystemTime>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_some(&t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SystemTime>, D::Error> {
        let Some(secs) = Option::<u64>::deserialize(d)? else { return Ok(None) };
        UNIX_EPOCH.checked_add(Duration::from_secs(secs)).map(Some).ok_or_else(|| de::Error::custom("not a time"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    const TODAY: &str = "2026-12-12";

    fn checked() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_765_500_000)
    }

    fn failed(version: &str, day: &str) -> Option<Failed> {
        Some(Failed { version: version.into(), day: day.into() })
    }

    /// The update applied: the record forgets it, and an earlier failure with it.
    #[test]
    fn launch_outcome_clears_a_finished_update() {
        let r = Record {
            last_check: Some(checked()),
            updating_to: Some("0.1.1".into()),
            failed: failed("0.1.0", "2026-12-11"),
        };
        let (after, outcome) = launch_outcome(&r, "0.1.1", TODAY);
        assert_eq!(outcome, Some(Outcome::Updated("0.1.1".into())));
        assert_eq!(after.updating_to, None);
        assert_eq!(after.failed, None, "a good update ends the failed state");
        assert_eq!(after.last_check, Some(checked()));
    }

    /// The old version came back: the failure is recorded with today's date.
    #[test]
    fn launch_outcome_records_a_failed_update() {
        let r = Record { last_check: Some(checked()), updating_to: Some("0.1.1".into()), failed: None };
        let (after, outcome) = launch_outcome(&r, "0.1.0", TODAY);
        assert_eq!(outcome, Some(Outcome::Failed("0.1.1".into())));
        assert_eq!(after, Record { last_check: Some(checked()), updating_to: None, failed: failed("0.1.1", TODAY) });
    }

    #[test]
    fn launch_outcome_without_an_update_changes_nothing() {
        let with_failure =
            Record { last_check: Some(checked()), updating_to: None, failed: failed("0.1.1", "2026-12-11") };
        for r in [Record::default(), with_failure] {
            assert_eq!(launch_outcome(&r, "0.1.0", TODAY), (r.clone(), None));
        }
    }

    /// A newer version than the one handed off to is running (installed by hand): nothing to report, and the record
    /// forgets both the update and any failure. Versions compare as numbers.
    #[test]
    fn launch_outcome_after_a_newer_hand_install_is_quiet() {
        for (updating_to, current) in [("0.1.1", "0.1.2"), ("0.1.9", "0.1.10"), ("0.9.0", "1.0.0")] {
            let r = Record {
                last_check: Some(checked()),
                updating_to: Some(updating_to.into()),
                failed: failed("0.1.0", "2026-12-11"),
            };
            let want = Record { last_check: Some(checked()), ..Record::default() };
            assert_eq!(launch_outcome(&r, current, TODAY), (want, None), "{updating_to} → {current}");
        }
        let r = Record { updating_to: Some("0.1.10".into()), ..Record::default() };
        assert_eq!(launch_outcome(&r, "0.1.9", TODAY).1, Some(Outcome::Failed("0.1.10".into())), "10 is above 9");
    }

    /// A version that isn't `x.y.z` is only ever equal or not: equal applied, anything else failed.
    #[test]
    fn launch_outcome_without_x_y_z_compares_exactly() {
        let r = Record { updating_to: Some("0.2.0-beta.1".into()), ..Record::default() };
        assert_eq!(launch_outcome(&r, "0.2.0-beta.1", TODAY).1, Some(Outcome::Updated("0.2.0-beta.1".into())));
        assert_eq!(launch_outcome(&r, "0.2.0", TODAY).1, Some(Outcome::Failed("0.2.0-beta.1".into())));
        let r = Record { updating_to: Some("0.1.1".into()), ..Record::default() };
        assert_eq!(launch_outcome(&r, "0.1.2-dev", TODAY).1, Some(Outcome::Failed("0.1.1".into())));
        assert_eq!(launch_outcome(&r, "0.1.+2", TODAY).1, Some(Outcome::Failed("0.1.1".into())), "digits only");
    }

    /// Before Velopack's startup hook applies a downloaded update, the record names it (`updating_to`), as a Restart
    /// does: only when the hook will apply, and the package is newer than the running version (as numbers).
    #[test]
    fn a_launch_apply_is_recorded_before_it_runs() {
        let r = Record { last_check: Some(checked()), failed: None, updating_to: None };
        let to = |v: &str| Some(Record { updating_to: Some(v.into()), ..r.clone() });
        assert_eq!(record_launch_apply(&r, true, Some("0.1.1"), "0.1.0"), to("0.1.1"));
        assert_eq!(record_launch_apply(&r, true, Some("0.1.10"), "0.1.9"), to("0.1.10"));
        assert_eq!(record_launch_apply(&r, true, Some("0.2.0-beta.1"), "0.1.9"), to("0.2.0-beta.1"), "Velopack found it newer");
        let never = [
            (false, Some("0.1.1"), "the hook won't apply: told not to, or restarted"),
            (true, Some("0.1.0"), "the same version"),
            (true, Some("0.0.9"), "an older one"),
            (true, None, "nothing downloaded"),
        ];
        for (will_apply, pending, why) in never {
            assert_eq!(record_launch_apply(&r, will_apply, pending, "0.1.0"), None, "{why}");
        }
        let named = to("0.1.1").unwrap();
        assert_eq!(record_launch_apply(&named, true, Some("0.1.1"), "0.1.0"), None, "it says so already");
    }

    /// What `save` writes, `load` reads back, with times as unix seconds and no temp file left.
    #[test]
    fn record_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("Notrino").join(FILE);
        let r =
            Record { last_check: Some(checked()), updating_to: Some("0.1.1".into()), failed: failed("0.1.0", TODAY) };
        save(&p, &r).unwrap();
        assert_eq!(load(&p), r);
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(json["last_check"], 1_765_500_000);
        save(&p, &Record::default()).unwrap();
        assert_eq!(load(&p), Record::default());
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap()).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, [FILE], "no temp file left");
    }

    #[test]
    fn a_missing_or_corrupt_record_is_default() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(FILE);
        assert_eq!(load(&p), Record::default(), "missing");
        let corrupt = [
            "",
            "not json",
            "[1, 2]",
            r#"{"last_check": "yesterday"}"#,
            r#"{"last_check": -5}"#,
            r#"{"last_check": 18446744073709551615}"#,
        ];
        for text in corrupt {
            std::fs::write(&p, text).unwrap();
            assert_eq!(load(&p), Record::default(), "{text:?}");
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::create_dir(&p).unwrap();
        assert_eq!(load(&p), Record::default(), "a folder in its place");
    }

    /// A key this build doesn't know is ignored, and a missing one is at its default.
    #[test]
    fn a_record_loads_the_keys_it_knows() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(FILE);
        std::fs::write(&p, r#"{"updating_to": "0.1.1", "a_newer_key": true}"#).unwrap();
        assert_eq!(load(&p), Record { updating_to: Some("0.1.1".into()), ..Record::default() });
    }

    #[test]
    fn the_record_sits_beside_settings_toml() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("Notrino");
        assert_eq!(path_in(&home.join("settings.toml")), home.join(FILE));
    }
}

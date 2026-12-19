//! In-app updates: where Nōtrino looks for a newer version, when it checks, what it shows, and whether a downloaded
//! update may apply at launch. This is the part without UI or network: the feed is read through a [`Backend`].
use std::time::{Duration, SystemTime};

pub mod ctl;
pub mod mover;
pub mod place;
pub mod record;
pub mod velo;

use place::Placement;

/// Where releases are published: the latest GitHub release's assets.
pub const FEED_URL: &str = "https://github.com/glarue/notrino/releases/latest/download";
/// The GitHub releases, each at `tag/v<version>`.
pub const RELEASES_URL: &str = "https://github.com/glarue/notrino/releases";
/// How long after launch the first automatic check waits.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
/// How long after the last check, by the wall clock, the next automatic one is due.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often a due check is looked for.
pub const TICK: Duration = Duration::from_secs(60 * 60);

/// What the updater is doing, as the About card shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// A development build: no updater in the bundle.
    Off,
    /// Nōtrino can't replace itself where it runs.
    Paused(Placement),
    /// Nothing checked yet.
    Idle,
    Checking,
    /// The feed has nothing newer, as of `at`.
    UpToDate { at: SystemTime },
    /// Downloading this version.
    Downloading(String),
    /// This version is downloaded and applies on restart.
    Ready(String),
    /// Why the last check, download or update failed.
    Failed(String),
}

/// The feed and the updater. A check and a download block (network, disk), so they run off the UI thread; a hand-off
/// only starts the updater, so Restart runs it on the UI thread and quits right after.
pub trait Backend: Send + Sync + 'static {
    /// The newer version on the feed, if any. It is remembered for [`download`](Backend::download).
    fn check(&self) -> Result<Option<String>, String>;
    /// Downloads the version the last `check` found. Once downloaded, it is the one [`hand_off`](Backend::hand_off)
    /// hands off, whatever later checks find.
    fn download(&self) -> Result<(), String>;
    /// Hands the last update downloaded to the updater, which applies it once Nōtrino exits and then starts it with
    /// `args`.
    fn hand_off(&self, args: &[String]) -> Result<(), String>;
}

/// The release notes of `version`: its GitHub release.
pub fn release_notes_url(version: &str) -> String {
    format!("{RELEASES_URL}/tag/v{version}")
}

/// Whether an automatic check is due: never in the first [`FIRST_CHECK_DELAY`] after launch, then once per launch,
/// then whenever [`CHECK_INTERVAL`] has passed on the wall clock since `last_check` (so a Mac that slept through it is
/// due on wake). So it is due when nothing was checked yet, when `last_check` is from before this launch (earlier
/// than `now - since_launch`), when a day has passed, or when `last_check` is after `now` (the clock was set back, and
/// checks never stop).
pub fn due(last_check: Option<SystemTime>, now: SystemTime, since_launch: Duration) -> bool {
    if since_launch < FIRST_CHECK_DELAY {
        return false;
    }
    match last_check.map(|t| now.duration_since(t)) {
        None | Some(Err(_)) => true,
        Some(Ok(ago)) => ago > since_launch || ago >= CHECK_INTERVAL,
    }
}

/// Whether a downloaded update may apply as Nōtrino starts: only when no other Nōtrino is running (a second launch or
/// the OCR helper must never replace the app under it), it runs where it can replace itself (`placement`: a copy
/// opened from the disk image or translocated would fail at every launch), no update has failed to apply, and none
/// handed off or applied at launch is still to be settled (`record::launch_outcome`: an apply that failed is found out
/// first, so a bad one never loops, whether or not the updater marks the old version's relaunch as its own).
pub fn apply_at_launch(another_running: bool, placement: &Placement, rec: &record::Record) -> bool {
    !another_running && *placement == Placement::Writable && rec.failed.is_none() && rec.updating_to.is_none()
}

#[cfg(test)]
mod tests {
    use super::record::{Failed, Record};
    use super::*;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(60 * 60);
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    /// Long past the first minute.
    const UP: Duration = Duration::from_secs(3 * 60 * 60);

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    #[test]
    fn the_feed_and_the_schedule() {
        assert_eq!(FEED_URL, "https://github.com/glarue/notrino/releases/latest/download");
        assert_eq!((FIRST_CHECK_DELAY, CHECK_INTERVAL, TICK), (MINUTE, DAY, HOUR));
        assert!(FEED_URL.starts_with(RELEASES_URL));
        assert_eq!(release_notes_url("0.1.1"), "https://github.com/glarue/notrino/releases/tag/v0.1.1");
    }

    /// Nothing is checked in the first minute, even when the last check is days old.
    #[test]
    fn due_waits_a_minute_after_launch() {
        assert!(!due(None, now(), Duration::from_secs(59)));
        assert!(due(None, now(), Duration::from_secs(60)));
        assert!(!due(Some(now() - 5 * DAY), now(), Duration::from_secs(59)));
    }

    /// Within one launch, the day is wall-clock time since the last check, so a Mac that slept through it is due on
    /// wake.
    #[test]
    fn due_after_a_day_by_the_wall_clock() {
        let up = 30 * DAY;
        assert!(!due(Some(now() - (DAY - MINUTE)), now(), up));
        assert!(due(Some(now() - DAY), now(), up));
        assert!(due(Some(now() - 5 * DAY), now(), up), "after days asleep");
    }

    /// Each launch checks once after its first minute, however recent an earlier run's check.
    #[test]
    fn due_once_per_launch_even_after_a_recent_check() {
        assert!(due(Some(now() - HOUR), now(), MINUTE));
        assert!(due(Some(now() - 2 * MINUTE), now(), Duration::from_secs(90)));
    }

    /// The check this launch made counts: the next is a day after it.
    #[test]
    fn due_not_again_soon_after_this_launchs_check() {
        assert!(!due(Some(now() - HOUR), now(), 2 * HOUR));
        assert!(!due(Some(now() - 2 * HOUR), now(), 2 * HOUR), "checked the moment it launched");
    }

    /// A last check in the future (the clock was set back) is due now, so checks never stop.
    #[test]
    fn due_with_a_clock_set_back() {
        assert!(due(Some(now() + HOUR), now(), UP));
        assert!(due(Some(now() + 400 * DAY), now(), UP));
    }

    #[test]
    fn apply_at_launch_only_alone_and_without_a_failure() {
        let failed = Record {
            failed: Some(Failed { version: "0.1.1".into(), day: "2026-12-12".into() }),
            ..Record::default()
        };
        let unsettled = Record { updating_to: Some("0.1.1".into()), ..Record::default() };
        let here = &Placement::Writable;
        assert!(apply_at_launch(false, here, &Record::default()));
        assert!(!apply_at_launch(true, here, &Record::default()), "another Nōtrino is running");
        assert!(!apply_at_launch(false, here, &failed), "an update failed to apply");
        assert!(!apply_at_launch(true, here, &failed));
        assert!(!apply_at_launch(false, here, &unsettled), "an apply that hasn't been settled yet: it may have failed");
    }

    /// Only where Nōtrino can replace itself: a copy opened from the disk image, a translocated one or one in a folder
    /// it can't write leaves the downloaded update for the installed app.
    #[test]
    fn apply_at_launch_only_where_it_can_replace_itself() {
        let elsewhere = [
            Placement::DiskImage,
            Placement::Translocated { original: "/Users/someone/Downloads/Nōtrino.app".into() },
            Placement::ReadOnly,
        ];
        for p in elsewhere {
            assert!(!apply_at_launch(false, &p, &Record::default()), "{p:?}");
        }
    }
}

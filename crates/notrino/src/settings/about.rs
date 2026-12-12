//! What Settings' About section says: the build (`build.rs` stamps its commit and day), the system, where Nōtrino keeps
//! things, the project's page, and the block Copy Info puts on the clipboard. The app gathers it (`app::about_info`);
//! `about_facts` makes the About card's facts of it, and `SettingsCtl::set_about` shows them.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::{ModelRc, VecModel};

/// Each place's button: "Show in Finder" (Windows: "Show in Explorer").
pub const SHOW_IN: &str = if cfg!(windows) { "Show in Explorer" } else { "Show in Finder" };
/// Copy Info's success notice; it lasts `Notice::Success`'s time.
pub const COPIED: &str = "Copied";
/// The project page's row.
pub const LINK_LABEL: &str = "GitHub";
/// The most characters of a place's path the card shows: a longer one keeps its two ends around a `…`.
pub const PATH_CHARS: usize = 48;

/// The commit and the day the app was built from.
#[derive(Clone, Debug, PartialEq)]
pub struct Build {
    /// The short commit hash; empty without git.
    pub hash: String,
    /// Tracked files had uncommitted changes.
    pub dirty: bool,
    /// `YYYY-MM-DD`.
    pub date: String,
}

impl Build {
    /// This app's, as `build.rs` stamped it.
    pub fn stamped() -> Build {
        Build { hash: env!("NOTRINO_BUILD_HASH").into(), dirty: !env!("NOTRINO_BUILD_DIRTY").is_empty(), date: env!("NOTRINO_BUILD_DATE").into() }
    }

    /// "3c9722c", "3c9722c+" from a tree with uncommitted changes, "unknown" without a hash.
    pub fn commit(&self) -> String {
        match (self.hash.as_str(), self.dirty) {
            ("", _) => "unknown".into(),
            (h, true) => format!("{h}+"),
            (h, false) => h.into(),
        }
    }

    /// "Nov 18, 2026" (the date as given when it isn't `YYYY-MM-DD`).
    pub fn day(&self) -> String {
        chrono::NaiveDate::parse_from_str(&self.date, "%Y-%m-%d").map_or_else(|_| self.date.clone(), |d| d.format("%b %-d, %Y").to_string())
    }

    /// "Build 3c9722c+ · Nov 18, 2026".
    pub fn line(&self) -> String {
        format!("Build {} · {}", self.commit(), self.day())
    }
}

/// A place Nōtrino keeps things, and its row's label.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub label: &'static str,
    pub path: PathBuf,
}

/// Everything the About card shows.
#[derive(Clone, Debug, PartialEq)]
pub struct AboutInfo {
    pub version: String,
    pub build: Build,
    /// "macOS 27.0 · Apple silicon" (`system_line`).
    pub system: String,
    pub places: Vec<Place>,
    /// The project's page (`CARGO_PKG_REPOSITORY`, empty until it is set); only an `https://` one shows.
    pub repository: String,
    /// The home folder, which the places' paths abbreviate to `~`.
    pub home: Option<PathBuf>,
}

impl AboutInfo {
    /// The project's page when it is an `https://` URL, the only kind the card links to.
    pub fn link(&self) -> Option<&str> {
        let url = self.repository.trim();
        crate::platform::is_https_url(url).then_some(url)
    }

    /// Copy Info's block: `Nōtrino {version} (build {commit}, {day})`, the system line, then each place's
    /// `label: full path`, then the project's page when there is one.
    pub fn copy_text(&self) -> String {
        let mut t = format!("{} {} (build {}, {})\n{}\n", crate::DISPLAY_NAME, self.version, self.build.commit(), self.build.day(), self.system);
        for p in &self.places {
            t += &format!("{}: {}\n", p.label, p.path.display());
        }
        if let Some(url) = self.link() {
            t += &format!("{LINK_LABEL}: {url}\n");
        }
        t
    }
}

/// "macOS 27.0 · Apple silicon"; without a version, "linux · x86_64".
pub fn system_line(name: &str, version: &str, arch: &str) -> String {
    if version.is_empty() {
        format!("{name} · {arch}")
    } else {
        format!("{name} {version} · {arch}")
    }
}

/// `p` with the home folder `home` as `~` ("~/Notes"); any other path as it is.
pub fn abbreviate(p: &Path, home: Option<&Path>) -> String {
    let rest = home.filter(|h| !h.as_os_str().is_empty()).and_then(|h| p.strip_prefix(h).ok());
    match rest {
        Some(r) if r.as_os_str().is_empty() => "~".into(),
        Some(r) => format!("~{}{}", std::path::MAIN_SEPARATOR, r.display()),
        None => p.display().to_string(),
    }
}

/// `s` in at most `max` characters: a longer one keeps its start and its (longer) end around a `…`.
pub fn elide_middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max == 0 {
        return s.into();
    }
    let head = (max - 1) / 2;
    let tail = max - 1 - head;
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}

/// A link as the card shows it: without `https://` or a trailing `/`.
pub fn link_shown(url: &str) -> &str {
    let u = url.trim();
    let u = u.strip_prefix("https://").unwrap_or(u);
    u.strip_suffix('/').unwrap_or(u)
}

/// The About card's facts for `info`: the build and system lines, each place (home as `~`, a long path cut in its
/// middle to `PATH_CHARS`, `full` uncut, which is read) with its button's text, and the project's page as shown (empty
/// unless it is an `https://` one) under its label.
pub(crate) fn about_facts(info: &AboutInfo) -> crate::AboutFacts {
    let places: Vec<crate::AboutPlace> = info
        .places
        .iter()
        .map(|p| {
            let full = abbreviate(&p.path, info.home.as_deref());
            crate::AboutPlace { label: p.label.into(), path: elide_middle(&full, PATH_CHARS).into(), full: full.into() }
        })
        .collect();
    crate::AboutFacts {
        build: info.build.line().into(),
        system: info.system.clone().into(),
        places: ModelRc::from(Rc::new(VecModel::from(places))),
        show_in: SHOW_IN.into(),
        link: info.link().map(link_shown).unwrap_or_default().into(),
        link_label: LINK_LABEL.into(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `line` is "Build <7+ hex digits>[+] · <Mon> <D>, <YYYY>", or "Build unknown · <Mon> <D>, <YYYY>".
    pub(crate) fn is_build_line(line: &str) -> bool {
        let Some(rest) = line.strip_prefix("Build ") else { return false };
        let Some((commit, day)) = rest.split_once(" · ") else { return false };
        let hash = commit.strip_suffix('+').unwrap_or(commit);
        let commit_ok = commit == "unknown" || (hash.len() >= 7 && hash.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        let Some((md, year)) = day.split_once(", ") else { return false };
        let Some((mon, d)) = md.split_once(' ') else { return false };
        let mon_ok = mon.len() == 3 && mon.starts_with(|c: char| c.is_ascii_uppercase()) && mon[1..].chars().all(|c| c.is_ascii_lowercase());
        let d_ok = (1..=2).contains(&d.len()) && d.chars().all(|c| c.is_ascii_digit());
        let y_ok = year.len() == 4 && year.chars().all(|c| c.is_ascii_digit());
        commit_ok && mon_ok && d_ok && y_ok
    }

    fn build(hash: &str, dirty: bool, date: &str) -> Build {
        Build { hash: hash.into(), dirty, date: date.into() }
    }

    pub(crate) fn info(home: &Path) -> AboutInfo {
        AboutInfo {
            version: "1.2.3".into(),
            build: build("3c9722c", true, "2026-11-18"),
            system: "macOS 27.0 · Apple silicon".into(),
            places: vec![
                Place { label: "Notes folder", path: home.join("Notes") },
                Place { label: "Index and picture cache", path: "/var/cache/notrino/0123456789abcdef".into() },
                Place { label: "Drafts", path: home.join("Notes/.notrino") },
                Place { label: "Log file", path: home.join("Library/Logs/Notrino/notrino.log") },
            ],
            repository: String::new(),
            home: Some(home.to_path_buf()),
        }
    }

    #[test]
    fn the_cards_words_are_pinned() {
        assert_eq!((COPIED, LINK_LABEL), ("Copied", "GitHub"));
        assert_eq!(SHOW_IN, if cfg!(windows) { "Show in Explorer" } else { "Show in Finder" });
    }

    #[test]
    fn the_build_line_names_the_commit_and_the_day() {
        assert_eq!(build("3c9722c", false, "2026-11-18").line(), "Build 3c9722c · Nov 18, 2026");
        assert_eq!(build("3c9722c", true, "2026-01-05").line(), "Build 3c9722c+ · Jan 5, 2026");
        assert_eq!(build("", false, "2026-11-18").line(), "Build unknown · Nov 18, 2026");
        assert_eq!(build("", true, "2026-11-18").line(), "Build unknown · Nov 18, 2026", "no hash, nothing to mark");
        assert_eq!(build("abc1234", false, "someday").day(), "someday", "a date that isn't YYYY-MM-DD shows as given");
        for b in [build("3c9722c", false, "2026-11-18"), build("3c9722c", true, "2026-11-18"), build("", false, "2026-11-18")] {
            assert!(is_build_line(&b.line()), "{}", b.line());
        }
        assert!(is_build_line(&Build::stamped().line()), "this build's: {}", Build::stamped().line());
        assert!(!is_build_line("Build 3c97 · Nov 18, 2026") && !is_build_line("Build 3c9722c · 2026-11-18"));
    }

    #[test]
    fn the_system_line_is_name_version_and_processor() {
        assert_eq!(system_line("macOS", "27.0", "Apple silicon"), "macOS 27.0 · Apple silicon");
        assert_eq!(system_line("macOS", "15.1.1", "Intel"), "macOS 15.1.1 · Intel");
        assert_eq!(system_line("Windows", "11 (build 26100)", "ARM64"), "Windows 11 (build 26100) · ARM64");
        assert_eq!(system_line("linux", "", "x86_64"), "linux · x86_64");
    }

    #[cfg(unix)]
    #[test]
    fn paths_under_home_abbreviate_to_a_tilde() {
        let home = Path::new("/Users/sam");
        assert_eq!(abbreviate(Path::new("/Users/sam/Notes"), Some(home)), "~/Notes");
        assert_eq!(abbreviate(home, Some(home)), "~");
        assert_eq!(abbreviate(Path::new("/Users/samantha/Notes"), Some(home)), "/Users/samantha/Notes", "a sibling isn't home");
        assert_eq!(abbreviate(Path::new("/Volumes/Notes"), Some(home)), "/Volumes/Notes");
        assert_eq!(abbreviate(Path::new("/Users/sam/Notes"), None), "/Users/sam/Notes");
        assert_eq!(abbreviate(Path::new("/x"), Some(Path::new(""))), "/x", "an empty home abbreviates nothing");
    }

    #[test]
    fn a_long_path_keeps_its_ends() {
        assert_eq!(elide_middle("~/Notes", 10), "~/Notes");
        assert_eq!(elide_middle("abcdefghij", 10), "abcdefghij");
        assert_eq!(elide_middle("abcdefghijk", 10), "abcd…ghijk", "ten characters, the end the longer part");
        let long = "~/Library/Mobile Documents/com~apple~CloudDocs/Notes/Work/2026";
        let shown = elide_middle(long, PATH_CHARS);
        assert_eq!(shown.chars().count(), PATH_CHARS);
        assert!(shown.starts_with("~/Library/Mobile") && shown.ends_with("Notes/Work/2026") && shown.contains('…'), "{shown}");
        assert_eq!(elide_middle("ééééééééééé", 10).chars().count(), 10, "characters, not bytes");
    }

    #[test]
    fn only_an_https_page_links() {
        let d = info(Path::new("/Users/sam"));
        assert_eq!(d.link(), None, "no repository yet");
        let with = |r: &str| AboutInfo { repository: r.into(), ..d.clone() };
        assert_eq!(with("https://github.com/example/notrino").link(), Some("https://github.com/example/notrino"));
        for r in ["http://github.com/example/notrino", "file:///etc", "javascript:alert(1)", "  ", "https://"] {
            assert_eq!(with(r).link(), None, "{r}");
        }
        assert_eq!(link_shown("https://github.com/example/notrino/"), "github.com/example/notrino");
        assert_eq!(link_shown("https://github.com/example/notrino"), "github.com/example/notrino");
    }

    #[cfg(unix)]
    #[test]
    fn about_facts_builds_what_the_card_shows() {
        use slint::Model;
        let home = Path::new("/Users/sam");
        let long = "/var/folders/xy/0123456789abcdef/T/notrino/cache/0123456789abcdef";
        assert!(long.chars().count() > PATH_CHARS);
        let places = vec![Place { label: "Notes folder", path: home.join("Notes") }, Place { label: "Index and picture cache", path: long.into() }];
        let d = AboutInfo { places, ..info(home) };
        let f = about_facts(&d);
        assert_eq!((f.build.as_str(), f.system.as_str()), (d.build.line().as_str(), d.system.as_str()));
        let shown: Vec<crate::AboutPlace> = f.places.iter().collect();
        assert_eq!(shown.len(), 2);
        assert!(shown[0].path.starts_with("~/"), "{}", shown[0].path);
        assert!(shown[1].path.chars().count() == PATH_CHARS && shown[1].path.contains('…'), "{}", shown[1].path);
        for (p, s) in d.places.iter().zip(&shown) {
            assert_eq!((s.label.as_str(), s.full.as_str()), (p.label, abbreviate(&p.path, Some(home)).as_str()), "the full path, uncut");
        }
        assert_eq!((f.show_in.as_str(), f.link_label.as_str()), (SHOW_IN, LINK_LABEL));
        assert_eq!(f.link, "", "no repository yet");
        let with = |r: &str| about_facts(&AboutInfo { repository: r.into(), ..d.clone() }).link;
        assert_eq!(with("http://x.org"), "", "only an https:// page links");
        assert_eq!(with("https://github.com/x/y"), "github.com/x/y");
    }

    #[test]
    fn copy_info_is_the_version_the_system_and_full_paths() {
        let home = Path::new("/Users/sam");
        let d = info(home);
        let full = |p: &str| home.join(p).display().to_string();
        let want = format!(
            "Nōtrino 1.2.3 (build 3c9722c+, Nov 18, 2026)\nmacOS 27.0 · Apple silicon\nNotes folder: {}\n\
             Index and picture cache: /var/cache/notrino/0123456789abcdef\nDrafts: {}\nLog file: {}\n",
            full("Notes"),
            full("Notes/.notrino"),
            full("Library/Logs/Notrino/notrino.log"),
        );
        assert_eq!(d.copy_text(), want);
        let linked = AboutInfo { repository: "https://github.com/example/notrino".into(), ..d };
        assert_eq!(linked.copy_text(), format!("{want}GitHub: https://github.com/example/notrino\n"));
    }
}

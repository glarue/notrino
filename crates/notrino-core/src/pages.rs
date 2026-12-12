//! Page addresses: `notrino://<kind>/<key>`, the links Nōtrino writes for pages and the URLs other apps
//! open it with. Pages are views over metadata, never files.

use chrono::NaiveDate;

use crate::note::AppContext;

/// A page: a day, a tag key, an app key (`app_key`) or a project slug.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PageUri {
    Day(NaiveDate),
    Tag(String),
    App(String),
    Project(String),
}

const DAY_FORMAT: &str = "%Y-%m-%d";

impl PageUri {
    pub const SCHEME: &'static str = "notrino";
    /// Longer input is never parsed: a URL from another app can be any size.
    pub const MAX_LEN: usize = 2048;

    /// The page `s` addresses, or `None` for anything malformed: another scheme, an unknown kind, an
    /// empty key, a bad percent escape, a key that isn't UTF-8, a date that doesn't exist, an app or
    /// project key that isn't one name (`one_name`), or more than `MAX_LEN` bytes. A trailing `/`, a
    /// `?query` and a `#fragment` are ignored, and a tag key is lowercased. The scheme and the kind (a
    /// URL's scheme and host) match in any case.
    pub fn parse(s: &str) -> Option<PageUri> {
        if s.len() > Self::MAX_LEN {
            return None;
        }
        let (scheme, rest) = s.split_once("://")?;
        if !scheme.eq_ignore_ascii_case(Self::SCHEME) {
            return None;
        }
        let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
        let (kind, key) = rest.split_once('/')?;
        let key = percent_decode(key.strip_suffix('/').unwrap_or(key))?;
        if key.is_empty() {
            return None;
        }
        match kind.to_ascii_lowercase().as_str() {
            "day" => NaiveDate::parse_from_str(&key, DAY_FORMAT).ok().map(PageUri::Day),
            "tag" => Some(PageUri::Tag(key.to_lowercase())),
            "app" => one_name(key).map(PageUri::App),
            "project" => one_name(key).map(PageUri::Project),
            _ => None,
        }
    }

    /// The canonical address: the key percent-encoded byte by byte, except ASCII letters, digits and
    /// `-._~/` (so a nested tag reads `notrino://tag/work/q3`).
    pub fn to_uri(&self) -> String {
        let (kind, key) = match self {
            PageUri::Day(d) => ("day", d.format(DAY_FORMAT).to_string()),
            PageUri::Tag(k) => ("tag", k.clone()),
            PageUri::App(k) => ("app", k.clone()),
            PageUri::Project(k) => ("project", k.clone()),
        };
        format!("{}://{kind}/{}", Self::SCHEME, percent_encode(&key))
    }
}

/// The key an app's notes are grouped under: the bundle id, else `app:<display name, lowercased>`, with
/// `/` and `\` as `-` and control characters dropped, so its page address parses. An empty bundle id
/// counts as none.
pub fn app_key(ctx: &AppContext) -> String {
    match ctx.bundle.as_deref().filter(|b| !b.is_empty()) {
        Some(b) => b.to_string(),
        None => {
            let name: String = ctx
                .app
                .to_lowercase()
                .chars()
                .filter(|c| !c.is_control())
                .map(|c| if matches!(c, '/' | '\\') { '-' } else { c })
                .collect();
            format!("app:{name}")
        }
    }
}

/// An app or project key names one thing (a project is the file `notrino/projects/<slug>.md`, and these
/// URLs come from other apps): no `/` or `\`, no control character, and not `.` or `..`.
fn one_name(key: String) -> Option<String> {
    let bad = key == "." || key == ".." || key.contains(['/', '\\']) || key.chars().any(char::is_control);
    (!bad).then_some(key)
}

fn percent_encode(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for &b in key.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Strict: every `%` starts a two-digit hex escape, and the bytes must be UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_uris_round_trip() {
        let day = PageUri::Day(NaiveDate::from_ymd_opt(2026, 11, 5).unwrap());
        for x in [
            day.clone(),
            PageUri::Tag("work/q3".into()),
            PageUri::Tag("caf\u{e9}".into()),
            PageUri::App("com.apple.Terminal".into()),
            PageUri::App("app:my editor".into()),
            PageUri::Project("note-app".into()),
        ] {
            assert_eq!(PageUri::parse(&x.to_uri()), Some(x.clone()), "{x:?} via {}", x.to_uri());
        }
        assert_eq!(PageUri::Tag("caf\u{e9}".into()).to_uri(), "notrino://tag/caf%C3%A9");
        assert_eq!(PageUri::Tag("work/q3".into()).to_uri(), "notrino://tag/work/q3");
        assert_eq!(day.to_uri(), "notrino://day/2026-11-05");
        assert_eq!(PageUri::App("app:my editor".into()).to_uri(), "notrino://app/app%3Amy%20editor");
    }

    #[test]
    fn a_malformed_page_uri_never_parses() {
        let long = format!("notrino://tag/{}", "a".repeat(3000));
        for s in [
            "",
            "notrino://",
            "notrino://day/2026-13-40",
            "notrino://day/",
            "notrino://tag/",
            "notrino://moon/x",
            // The old scheme never parses (the one literal of it the code base allows).
            "jot://tag/x",
            "notrino://tag/%ZZ",
            "notrino://tag/%FF",
            "notrino://tag/%2",
            "notrino://tag/%+1",
            &long,
        ] {
            assert_eq!(PageUri::parse(s), None, "{s}");
        }
        for s in ["notrino://tag/Work/", "notrino://tag/work?x=1#y"] {
            assert_eq!(PageUri::parse(s), Some(PageUri::Tag("work".into())), "{s}");
        }
    }

    #[test]
    fn an_app_or_project_key_is_one_name() {
        for kind in ["app", "project"] {
            for key in ["..%2F..%2Fx", "a/b", "a%2Fb", "a%5Cb", "a%0Ab", "%7F", ".", "..", "%2E%2E", "../"] {
                let s = format!("notrino://{kind}/{key}");
                assert_eq!(PageUri::parse(&s), None, "{s}");
            }
        }
        assert_eq!(PageUri::parse("notrino://project/note-app/"), Some(PageUri::Project("note-app".into())));
        assert_eq!(PageUri::parse("notrino://app/..x"), Some(PageUri::App("..x".into())));
        // Tag keys keep their rule: nested tags have a `/`.
        assert_eq!(PageUri::parse("notrino://tag/work/q3"), Some(PageUri::Tag("work/q3".into())));
    }

    #[test]
    fn an_app_without_a_bundle_id_is_keyed_by_its_name() {
        let ctx = AppContext { app: "My Editor".into(), bundle: None, window: None };
        assert_eq!(app_key(&ctx), "app:my editor");
        let ctx = AppContext { bundle: Some("com.x.y".into()), ..ctx };
        assert_eq!(app_key(&ctx), "com.x.y");
    }

    #[test]
    fn every_app_key_makes_a_page_address_that_parses() {
        for (name, key) in [("AC/DC Player", "app:ac-dc player"), ("A\\B\u{7}\n C", "app:a-b c"), (".", "app:.")] {
            let ctx = AppContext { app: name.into(), bundle: None, window: None };
            assert_eq!(app_key(&ctx), key, "{name:?}");
            let page = PageUri::App(app_key(&ctx));
            assert_eq!(PageUri::parse(&page.to_uri()), Some(page), "{name:?}");
        }
    }
}

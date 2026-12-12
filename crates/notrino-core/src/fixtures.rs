//! Obsidian-shaped test inputs. Every task's tests use them where they fit, so some are
//! unused for now.
#![allow(dead_code)]

pub const BLOCK_LISTS: &str = "---\ntags:\n  - work\n  - reading\naliases:\n  - GC windows\ncreated: 2026-11-08T09:42\ncssclasses:\n  - wide\n---\nHerb patch windows\n";
pub const BLOCK_MAP: &str = "---\ncreated: 2026-11-08T09:42\nsource:\n  app: Safari\n  url: https://example.org/a?b=c\n  window: \"Sourdough — Wikipedia\"\ntags:\n  - work\n---\nRead about sourdough starters\n";
pub const COMMENTED_LIST: &str = "---\ntags:\n  - work\n# reading list below\n  - reading\nstatus: draft\n---\nNotes on pruning roses\n";
pub const STRING_TAGS: &str = "---\ntags: work, reading\ncreated: 2026-11-08\n---\nPlain string tags\n";
pub const NO_FRONT_MATTER: &str = "# Marigold notes\n\nNo front matter at all.\n";
pub const BOM_NOTE: &str = "\u{feff}---\ntags:\n  - work\n---\nWith a byte order mark\n";

/// One stretch of `dense_megabyte`: a picture, an append marker and a code block in 150 bytes. The code
/// block holds a picture line and a marker too, which count for nothing.
pub const DENSE_CHUNK: &str = "## Heading\n\nlorem **ipsum** [[amet]] #tag\n- [ ] task\n\n![](n.assets/screen-1.png)\n\n\
                               *+ 2026-11-07 10:15*\n```\n![](in-code.png)\n*+ 2026-11-09 10:00*\n```\n\n";

/// About 1 MB of `DENSE_CHUNK`s: as many pictures, markers and code blocks as a note can hold.
pub fn dense_megabyte() -> String {
    DENSE_CHUNK.repeat(1_000_000 / DENSE_CHUNK.len() + 1)
}

/// The factor CI sets in `NOTRINO_TIME_SCALE` so a shared runner's slower clock doesn't fail a wall-clock limit: a whole
/// number of 1 or more, else 1 (unset, empty, junk, 0). Pure, so a test needn't touch the process environment.
fn time_scale_from(var: Option<&str>) -> u64 {
    var.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n >= 1).unwrap_or(1)
}

/// A wall-clock limit of `ms` milliseconds, times `NOTRINO_TIME_SCALE` (1 when unset). Every test that asserts a measured
/// time against a constant goes through this; waits and inputs to the code under test don't.
pub fn time_limit(ms: u64) -> std::time::Duration {
    std::time::Duration::from_millis(ms.saturating_mul(time_scale_from(std::env::var("NOTRINO_TIME_SCALE").ok().as_deref())))
}

#[cfg(test)]
mod time_limit_tests {
    use super::*;

    #[test]
    fn the_scale_is_one_unless_the_variable_says_more() {
        assert_eq!(time_scale_from(None), 1);
        assert_eq!(time_scale_from(Some("3")), 3);
        assert_eq!(time_scale_from(Some(" 3 ")), 3);
        for bad in ["", "junk", "0", "-2", "1.5"] {
            assert_eq!(time_scale_from(Some(bad)), 1, "{bad:?}");
        }
    }
}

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

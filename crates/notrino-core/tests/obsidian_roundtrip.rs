//! Obsidian-written files arriving through the `pub` API: saves keep what the app does not own, and
//! the parse sees links, tags and pins.

use chrono::{DateTime, FixedOffset};
use notrino_core::index::Index;
use notrino_core::links::{LinkKind, RawLink};
use notrino_core::note::NoteRef;
use notrino_core::pages::PageUri;
use notrino_core::store::NoteStore;
use std::path::PathBuf;

const LF: &str = "---\naliases: [GC, \"collector, the\"]\ntags: work\ncssclasses:\n  - wide\ncreated: 2026-11-05T09:42\ncustom:\n  nested: {a: 1}\nnotrino_pins: [notrino://tag/sailing]\n---\n# GC windows\n\nSee [[Daily/2026-11-04|yesterday]] and ![[diagram.png]] %%hidden%% #gc\n\n> [!note] A callout\n> with a [relative](../2026-11-04/0900-plan.md) link ^block1\n";

fn now() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-11-08T09:42:13-08:00").unwrap()
}

fn setup(text: &str) -> (tempfile::TempDir, NoteStore, NoteRef) {
    let d = tempfile::tempdir().unwrap();
    let rel = PathBuf::from("2026/11/2026-11-05/0942-gc-windows.md");
    std::fs::create_dir_all(d.path().join(&rel).parent().unwrap()).unwrap();
    std::fs::write(d.path().join(&rel), text).unwrap();
    let s = NoteStore::open(d.path()).unwrap();
    let n = s.read(&rel).unwrap();
    let r = NoteRef { id: n.id, rel_path: rel };
    (d, s, r)
}

fn fm_and_body(text: &str) -> (Vec<String>, String) {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<&str> = text.split(nl).collect();
    assert_eq!(lines.remove(0), "---");
    let end = lines.iter().position(|l| *l == "---").expect("closing fence");
    let fm = lines[..end].iter().map(|s| s.to_string()).collect();
    (fm, lines[end + 1..].join(nl))
}

fn variants() -> Vec<String> {
    vec![LF.to_string(), LF.replace('\n', "\r\n")]
}

#[test]
fn an_obsidian_file_survives_an_append_and_an_edit() {
    for text in variants() {
        let crlf = text.contains("\r\n");
        let (d, s, r) = setup(&text);
        let (_, body0) = fm_and_body(&text);
        let r = s.append(&r, "more", &[], now()).unwrap();
        let (n, hash) = s.read_for_edit(&r.rel_path).unwrap();
        let edited = format!("{}\n#gc extra line", n.body);
        s.replace_body(&r, &hash, &edited, &[], now()).unwrap();

        let out = std::fs::read_to_string(d.path().join(&r.rel_path)).unwrap();
        let (fm0, _) = fm_and_body(&text);
        let (fm1, body1) = fm_and_body(&out);
        // Every original line other than tags/updated is byte-identical and in its place.
        let keep = |l: &&String| !(l.starts_with("tags:") || l.starts_with("updated:"));
        let a: Vec<&String> = fm0.iter().filter(keep).collect();
        let b: Vec<&String> = fm1.iter().filter(keep).collect();
        assert_eq!(a, b, "only tags and updated change, and no key is added crlf={crlf}\n{out}");
        // The tags line holds the old tag and the one the edit added.
        let tags_line = fm1.iter().find(|l| l.starts_with("tags:")).expect("a tags line");
        let written: Vec<&str> = tags_line["tags:".len()..].trim().trim_matches(['[', ']']).split(',').map(str::trim).collect();
        assert!(written.contains(&"work") && written.contains(&"gc"), "{tags_line:?} crlf={crlf}");
        for k in ["aliases: [GC, \"collector, the\"]", "  - wide", "custom:", "  nested: {a: 1}", "notrino_pins: [notrino://tag/sailing]", "created: 2026-11-05T09:42"] {
            assert!(fm1.iter().any(|l| l == k), "missing {k:?} crlf={crlf}\n{out}");
        }
        // Original body lines survive in order.
        let nl = if crlf { "\r\n" } else { "\n" };
        let ob = body0.trim_end_matches(nl);
        assert!(body1.contains(ob), "body changed crlf={crlf}\n{out:?}");
        assert!(body1.contains("more") && body1.contains("extra line"));
        if crlf {
            assert!(!out.replace("\r\n", "").contains('\n'), "bare LF in CRLF file: {out:?}");
        }
        let n = s.read(&r.rel_path).unwrap();
        let keys: Vec<&str> = n.tags.iter().map(|t| t.key.as_str()).collect();
        assert!(keys.contains(&"work") && keys.contains(&"gc"), "{keys:?}");
    }
}

#[test]
fn an_obsidian_file_indexes_its_links_tags_and_pins() {
    for text in variants() {
        let (d, s, r) = setup(&text);
        let n = s.read(&r.rel_path).unwrap();
        assert_eq!(n.first_line, "GC windows");
        let mut ix = Index::open(&d.path().join("index.db")).unwrap();
        ix.upsert_pending(&n, "", 0).unwrap();

        // The links as stored, in document order.
        let link = |kind, path: Option<&str>, name: &str, embed, text: &str| RawLink {
            kind,
            target_path: path.map(Into::into),
            target_name: Some(name.into()),
            subpath: None,
            embed,
            text: text.into(),
        };
        assert_eq!(
            ix.links_from(&r.rel_path).unwrap(),
            [
                link(LinkKind::Wiki, Some("Daily/2026-11-04.md"), "2026-11-04", false, "yesterday"),
                // A bare name has no path; it resolves by name, extension kept for non-notes.
                link(LinkKind::Wiki, None, "diagram.png", true, "diagram.png"),
                link(LinkKind::Markdown, Some("2026/11/2026-11-04/0900-plan.md"), "0900-plan", false, "relative"),
            ]
        );

        // The tags: the front matter's and the body's.
        let tags: Vec<(String, u32)> = ix.tags().unwrap().into_iter().map(|t| (t.key, t.count)).collect();
        assert_eq!(tags, [("gc".to_string(), 1), ("work".to_string(), 1)]);
        assert_eq!(ix.search("#work #gc", 10).unwrap().len(), 1);

        // The pin, and it is not a link: the note is pinned to the page, not linked from it.
        let row = ix.dump().unwrap().pop().unwrap();
        assert_eq!(row.rsplit('|').next(), Some("notrino://tag/sailing"), "{row}");
        assert!(ix.linked_here(&PageUri::Tag("sailing".into())).unwrap().is_empty());
    }
}

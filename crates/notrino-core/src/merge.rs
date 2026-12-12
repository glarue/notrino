//! Merging two versions of a note: its body line by line, three-way against a base both sides started from or
//! two-way without one, and its front matter key by key. An automatic merge may keep a deleted line, but it never
//! drops a line someone added.

use crate::dates::parse_lenient;
use crate::frontmatter::{self, yaml_scalar, FrontMatter};
use crate::note::{
    append_stamp, attachments_block, attachments_understood, fm_attachments, list_understood, pins, Attachment,
    PINS_KEY,
};
use serde_yaml::{Mapping, Value};
use similar::{capture_diff_slices, capture_diff_slices_deadline, Algorithm, DiffOp, DiffTag};
use std::cmp::Reverse;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// A run of a merge's lines: the same on both sides, or a choice between the two sides' lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    /// Lines the merge keeps as they are.
    Same(Vec<String>),
    /// Lines that differ: x's and y's, kept as a `Pick` says.
    Choice { x: Vec<String>, y: Vec<String> },
}

/// A merge that waits for a choice: its regions in order, and the line endings its text is written with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub regions: Vec<Region>,
    pub crlf: bool,
    pub final_newline: bool,
}

/// A merge's outcome: the merged text, or the regions that wait for a choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    Clean(String),
    Conflicted(Conflict),
}

/// Which sides this computer wrote (history `here`/`merged`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Written {
    pub x: bool,
    pub y: bool,
}

/// Lines in no `arrived`/`seen` version are this computer's alone: a region that would drop one is a choice. And
/// `older`, when there are candidates seen before the base, holds the lines every one of the newest of them has
/// (`merge_note`): a region where one side is the base's and the other lacks some of its lines drops them only when
/// `older` holds them too, or it's a choice.
#[derive(Clone, Copy)]
pub struct Guard<'a> {
    pub written: Written,
    pub shared: &'a HashSet<String>,
    pub older: Option<&'a HashSet<String>>,
}

/// What one `Choice` region keeps: one side's lines, or both sides' in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    X,
    Y,
    XThenY,
    YThenX,
}

/// A version of the note the other side is known to have had (history `arrived`/`seen`, or the note's first), and
/// when this computer saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub seen_ms: i64,
}

/// What `merge_note` merges: the file at the note's name (`x`) and its copy (`y`), the history's base candidates,
/// which sides this computer wrote, and the lines the history's `arrived`/`seen` versions hold.
pub struct Inputs<'a> {
    pub x: &'a str,
    pub y: &'a str,
    pub candidates: &'a [Candidate],
    pub written: Written,
    pub shared: &'a HashSet<String>,
}

/// How many candidates `choose_base` diffs in full: the ones whose lines share the most with x and y.
pub const BASE_FULL_DIFFS: usize = 20;

/// The time a candidate's two diffs get (`distance_by`) before `similar` settles for a coarser one.
pub const BASE_DIFF_DEADLINE: Duration = Duration::from_millis(50);

/// The candidate with the lowest `distance(C, x) + distance(C, y)`, ties to the smaller `seen_ms`; candidates whose
/// text equals x or y don't count. Only the `BASE_FULL_DIFFS` candidates sharing the most lines with x and y are
/// diffed, each under `BASE_DIFF_DEADLINE`.
pub fn choose_base<'a>(x: &str, y: &str, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    choose_base_within(x, y, candidates, BASE_DIFF_DEADLINE)
}

/// `choose_base` with `per` as each candidate's deadline.
pub fn choose_base_within<'a>(x: &str, y: &str, candidates: &'a [Candidate], per: Duration) -> Option<&'a Candidate> {
    best(x, y, candidates.iter(), per)
}

#[cfg(any(test, feature = "test-seams"))]
thread_local! {
    /// How many candidates `best` diffed in full on this thread: a test checks the cap.
    pub static FULL_DIFFS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The lines of `text` (`lines`), each as a hash, as a set.
fn line_hashes(text: &str) -> HashSet<u64> {
    lines(text)
        .iter()
        .map(|l| {
            let mut h = DefaultHasher::new();
            l.hash(&mut h);
            h.finish()
        })
        .collect()
}

/// `choose_base` among `candidates`: the `BASE_FULL_DIFFS` with the most lines in common with x and with y (older
/// first among equals) are diffed, and the lowest `(distance sum, seen_ms)` wins.
fn best<'a>(x: &str, y: &str, candidates: impl Iterator<Item = &'a Candidate>, per: Duration) -> Option<&'a Candidate> {
    let (xs, ys) = (line_hashes(x), line_hashes(y));
    let mut scored: Vec<(usize, &Candidate)> = candidates
        .filter(|c| c.text != x && c.text != y)
        .map(|c| {
            let own = line_hashes(&c.text);
            (own.intersection(&xs).count() + own.intersection(&ys).count(), c)
        })
        .collect();
    scored.sort_by_key(|(shared, c)| (Reverse(*shared), c.seen_ms));
    scored.truncate(BASE_FULL_DIFFS);
    scored
        .into_iter()
        .min_by_key(|(_, c)| {
            #[cfg(any(test, feature = "test-seams"))]
            FULL_DIFFS.with(|n| n.set(n.get() + 1));
            let deadline = Instant::now() + per;
            (distance_by(&c.text, x, deadline) + distance_by(&c.text, y, deadline), c.seen_ms)
        })
        .map(|(_, c)| c)
}

/// How many of the candidates seen before the base a drop is checked against (`merge_note`).
const OLDER: usize = 5;

/// The `OLDER` newest candidates seen before `base`, newest first; candidates whose text equals x or y don't count.
fn older_than<'a>(x: &str, y: &str, candidates: &'a [Candidate], base: &Candidate) -> Vec<&'a Candidate> {
    let mut older: Vec<&Candidate> =
        candidates.iter().filter(|c| c.seen_ms < base.seen_ms && c.text != x && c.text != y).collect();
    older.sort_by_key(|c| std::cmp::Reverse(c.seen_ms));
    older.truncate(OLDER);
    older
}

/// The lines every one of `texts` has; `None` for no texts.
fn lines_in_all<'a>(texts: impl IntoIterator<Item = &'a str>) -> Option<HashSet<String>> {
    texts.into_iter().map(|t| lines(t).into_iter().collect::<HashSet<String>>()).reduce(|all, next| &all & &next)
}

/// Merges a note's two versions against the best shared base among the candidates (`choose_base`): the front matter
/// key by key (`merge_heads`), the body line by line (`merge_body`, guarded). Both merge with CRLF read as LF, and
/// the result follows x's line endings. Front matter that can't settle waits for a choice: a first `Choice` region
/// between the two sides' whole front matter, fences included, then the body's regions. When a version's front
/// matter doesn't parse, the whole texts merge as bodies.
///
/// When both sides changed the same line, a candidate carrying one side's edit can score closer than the version both
/// started from, and win as the base: that side then looks unchanged, and its edit would be dropped. Older versions
/// can carry that edit too. So whatever a side that equals the base would lose (lines, a key's value, a set's items)
/// must be in every one of the `OLDER` newest candidates seen before the base, or it waits for a choice. With no older
/// candidate, nothing more is checked.
pub fn merge_note(inp: &Inputs<'_>) -> Merged {
    merge_note_based(inp).0
}

/// `merge_note`, and the base it chose (`choose_base`), if any.
pub fn merge_note_based<'a>(inp: &Inputs<'a>) -> (Merged, Option<&'a Candidate>) {
    let chosen = choose_base(inp.x, inp.y, inp.candidates);
    (merge_with_base(inp, chosen), chosen)
}

/// `merge_note` against `chosen`, the base already picked.
fn merge_with_base(inp: &Inputs<'_>, chosen: Option<&Candidate>) -> Merged {
    let lf = |text: &str| text.replace("\r\n", "\n");
    let older = chosen.map(|b| older_than(inp.x, inp.y, inp.candidates, b)).unwrap_or_default();
    let older: Vec<String> = older.iter().map(|c| lf(&c.text)).collect();
    let base = chosen.map(|c| lf(&c.text));
    let (x, y) = (lf(inp.x), lf(inp.y));
    let parsed = (frontmatter::parse(&x), frontmatter::parse(&y), base.as_deref().map(frontmatter::parse).transpose());
    let (Ok(xd), Ok(yd), Ok(bd)) = parsed else {
        let older_lines = lines_in_all(older.iter().map(String::as_str));
        let guard = Some(Guard { written: inp.written, shared: inp.shared, older: older_lines.as_ref() });
        return merge_body(base.as_deref(), inp.x, inp.y, guard);
    };
    // The older candidates' front matter and bodies; one that doesn't parse is all body, with no keys.
    let od: Vec<frontmatter::Document> = older
        .iter()
        .map(|text| frontmatter::parse(text).unwrap_or(frontmatter::Document { fm: None, body: text.to_string() }))
        .collect();
    let older_lines = lines_in_all(od.iter().map(|d| d.body.as_str()));
    let guard = Some(Guard { written: inp.written, shared: inp.shared, older: older_lines.as_ref() });
    let older_heads: Vec<Option<&FrontMatter>> = od.iter().map(|d| d.fm.as_ref()).collect();
    let head = merge_heads(bd.as_ref().and_then(|d| d.fm.as_ref()), xd.fm.as_ref(), yd.fm.as_ref(), &older_heads);
    let body = merge_body(bd.as_ref().map(|d| d.body.as_str()), &xd.body, &yd.body, guard);
    let crlf = first_break_crlf(inp.x);
    let (head, body) = match (head, body) {
        (Some(mut text), Merged::Clean(body)) => {
            if !text.is_empty() && !text.ends_with('\n') && !body.is_empty() {
                text.push('\n'); // x's closing fence ended its file.
            }
            text.push_str(&body);
            return Merged::Clean(if crlf { text.replace('\n', "\r\n") } else { text });
        }
        unsettled => unsettled,
    };
    let heads = (&x[..x.len() - xd.body.len()], &y[..y.len() - yd.body.len()]);
    Merged::Conflicted(note_regions(head, body, heads, crlf))
}

/// A note's two versions side by side, for a choice that waits with no merge tried (a held copy, or a copy present at
/// the first run). The front matter merges key by key with no base (`merge_heads`: `updated` takes the later, sets
/// join, a key only one side has is kept), or, when it can't settle, is one `Choice` region between the two sides'
/// whole front matter, fences included. The bodies are compared two-way (`compare`). Lines are compared with CRLF read
/// as LF, and the text follows x's line endings. When a version's front matter doesn't parse, the whole texts are
/// compared.
pub fn compare_note(x: &str, y: &str) -> Conflict {
    let (xl, yl) = (x.replace("\r\n", "\n"), y.replace("\r\n", "\n"));
    let (Ok(xd), Ok(yd)) = (frontmatter::parse(&xl), frontmatter::parse(&yl)) else { return compare(x, y) };
    let head = merge_heads(None, xd.fm.as_ref(), yd.fm.as_ref(), &[]);
    let body = if xd.body == yd.body {
        Merged::Clean(xd.body.clone())
    } else {
        Merged::Conflicted(compare(&xd.body, &yd.body))
    };
    let heads = (&xl[..xl.len() - xd.body.len()], &yl[..yl.len() - yd.body.len()]);
    note_regions(head, body, heads, first_break_crlf(x))
}

/// A note's regions, for a choice: its front matter's first, `head` when it settled, otherwise a `Choice` between
/// `heads`, the two sides' whole front matter (fences included); then the body's (`body`). `Same` runs join, but the
/// front matter's choice stays a region of its own.
fn note_regions(head: Option<String>, body: Merged, heads: (&str, &str), crlf: bool) -> Conflict {
    // The front matter's region, and whether its text ends with a line break.
    let (first, ends) = match head {
        Some(text) => (Region::Same(lines(&text)), text.ends_with('\n')),
        None => {
            let (hx, hy) = heads;
            (Region::Choice { x: lines(hx), y: lines(hy) }, hx.ends_with('\n') || hy.ends_with('\n'))
        }
    };
    let (rest, final_newline) = match body {
        Merged::Conflicted(c) => (c.regions, c.final_newline),
        Merged::Clean(t) if t.is_empty() => (Vec::new(), ends),
        // A body that's one line break is one empty line after the closing fence.
        Merged::Clean(t) if t == "\n" => (vec![Region::Same(vec![String::new()])], true),
        Merged::Clean(t) => (vec![Region::Same(lines(&t))], t.ends_with('\n')),
    };
    let mut regions = tidy(vec![first]);
    for region in rest {
        match (regions.last_mut(), region) {
            (Some(Region::Same(prev)), Region::Same(more)) => prev.extend(more),
            (_, region) => regions.push(region),
        }
    }
    Conflict { regions, crlf, final_newline }
}

/// The front matter of x and y merged key by key against the base's (`merge_keys`), with x's fences, or y's when x
/// has none. Front matter whose text is the same on both sides is kept as written. Empty when neither side has
/// front matter; `None` when it can't settle. `older` is the front matter of each candidate a drop is checked against
/// (`merge_note`), none when there's no older candidate.
fn merge_heads(
    base: Option<&FrontMatter>,
    x: Option<&FrontMatter>,
    y: Option<&FrontMatter>,
    older: &[Option<&FrontMatter>],
) -> Option<String> {
    let Some(fenced) = x.or(y) else { return Some(String::new()) };
    let yaml = match (x, y) {
        (Some(x), Some(y)) if x.to_yaml() == y.to_yaml() => x.to_yaml(),
        _ => merge_keys(base, x, y, older)?,
    };
    let (open, close) = fenced.fences();
    Some(format!("{open}{yaml}{close}"))
}

/// The keys of x's and y's front matter, each merged against the base's (`merge_key`), as YAML text: in the base's
/// key order (without base front matter, the byte-smaller side's), then the rest in byte order. `None` when a key
/// can't settle, when a side has text outside its keys' lines, or when the text doesn't read back as the merged keys.
/// An older candidate's front matter that can't be read has no keys.
fn merge_keys(
    base: Option<&FrontMatter>,
    x: Option<&FrontMatter>,
    y: Option<&FrontMatter>,
    older: &[Option<&FrontMatter>],
) -> Option<String> {
    let (b, xs, ys) = (Keys::read(base)?, Keys::read(x)?, Keys::read(y)?);
    let older: Vec<Keys> = older.iter().map(|fm| Keys::read(*fm).unwrap_or_default()).collect();
    if xs.loose() || ys.loose() {
        return None;
    }
    let mut names: Vec<&String> = xs.names.iter().chain(&ys.names).collect();
    names.sort();
    names.dedup();
    let mut kept = Vec::new();
    for name in names {
        match merge_key(name, &b, &xs, &ys, &older) {
            Outcome::Dropped => {}
            Outcome::Kept(text, value) => kept.push((name.as_str(), text, value)),
            Outcome::Unsettled => return None,
        }
    }
    let order = match (base, x, y) {
        (Some(_), _, _) => &b.names,
        (None, Some(fx), Some(fy)) if fy.to_yaml() < fx.to_yaml() => &ys.names,
        (None, None, Some(_)) => &ys.names,
        _ => &xs.names,
    };
    kept.sort_by_key(|(name, ..)| (order.iter().position(|o| o == name).unwrap_or(usize::MAX), *name));
    let yaml: String = kept.iter().map(|(_, text, _)| text.as_str()).collect();
    let written = FrontMatter::from_raw(&yaml);
    let back = Keys::read(Some(&written))?;
    let reads_back =
        back.values.len() == kept.len() && kept.iter().all(|(name, _, value)| back.values.get(*name) == Some(value));
    reads_back.then_some(yaml)
}

/// What a merge does with one front-matter key.
enum Outcome {
    /// Leaves it out: absent on both sides, or removed on one and unchanged on the other.
    Dropped,
    /// Writes it with this text, which reads as this value.
    Kept(String, Value),
    /// Can't settle it: the front matter waits for a choice.
    Unsettled,
}

/// One version's front-matter keys: their names in file order, their values, and the front matter they're from.
#[derive(Default)]
struct Keys<'a> {
    fm: Option<&'a FrontMatter>,
    names: Vec<String>,
    values: HashMap<String, Value>,
}

impl<'a> Keys<'a> {
    /// `fm`'s keys (none without front matter); `None` when one of them isn't a name `FrontMatter::keys` gives, or
    /// two give the same name.
    fn read(fm: Option<&'a FrontMatter>) -> Option<Keys<'a>> {
        let Some(f) = fm else { return Some(Keys::default()) };
        let map = match serde_yaml::from_str::<Value>(&f.to_yaml()).ok()? {
            Value::Mapping(m) => m,
            Value::Null => Mapping::new(),
            _ => return None,
        };
        let (names, count) = (f.keys(), map.len());
        let values: HashMap<String, Value> = names.iter().cloned().zip(map.into_iter().map(|(_, v)| v)).collect();
        (names.len() == count && values.len() == count).then_some(Keys { fm, names, values })
    }

    fn value(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    /// Whether the front matter has text outside its keys' lines (a comment before the first key, or after a key's
    /// last line), which a merge that writes the keys alone would lose.
    fn loose(&self) -> bool {
        let Some(f) = self.fm else { return false };
        let solid = |text: &str| text.lines().filter(|l| !l.trim().is_empty()).count();
        let keyed: usize = self.names.iter().filter_map(|n| f.key_text(n)).map(|t| solid(&t)).sum();
        keyed != solid(&f.to_yaml())
    }

    /// Key `name`'s text on this side, verbatim (`FrontMatter::key_text`).
    fn text(&self, name: &str) -> Option<String> {
        self.fm.and_then(|f| f.key_text(name))
    }

    /// Key `name` as this side has it: its text, verbatim, and value; dropped when this side hasn't the key.
    fn take(&self, name: &str) -> Outcome {
        match (self.value(name), self.text(name)) {
            (None, _) => Outcome::Dropped,
            (Some(value), Some(text)) => Outcome::Kept(text, value.clone()),
            (Some(_), None) => Outcome::Unsettled,
        }
    }
}

/// Key `name` merged from its values in the base (`b`), x and y: a change on one side, or the same change on both,
/// is taken; a removal on one side and no change on the other drops it; `updated` takes the later time; `tags`,
/// `attachments` and `notrino_pins` merge as sets (`merge_set`). Anything else changed both ways can't settle, and
/// neither can a key whose text on the side not taken holds a comment that side added and the merged text lacks
/// (`over`), nor a change over the base's value that an older candidate never had (`drops_recent`).
fn merge_key(name: &str, b: &Keys, x: &Keys, y: &Keys, older: &[Keys]) -> Outcome {
    let (bv, xv, yv) = (b.value(name), x.value(name), y.value(name));
    if xv == yv {
        return either(name, b, x, y);
    }
    if xv == bv {
        return if drops_recent(name, b, y, older) { Outcome::Unsettled } else { over(name, b, y, x) };
    }
    if yv == bv {
        return if drops_recent(name, b, x, older) { Outcome::Unsettled } else { over(name, b, x, y) };
    }
    let (Some(xv), Some(yv)) = (xv, yv) else { return Outcome::Unsettled };
    if name == "updated" {
        let time = |v: &Value| v.as_str().and_then(parse_lenient);
        return match (time(xv), time(yv)) {
            (Some(tx), Some(ty)) if tx < ty => over(name, b, y, x),
            (Some(tx), Some(ty)) if tx > ty => over(name, b, x, y),
            (Some(_), Some(_)) => either(name, b, x, y),
            _ => Outcome::Unsettled,
        };
    }
    merge_set(name, b, x, y, older)
}

/// Whether taking key `name` as `kept` has it, over a side that holds the base's value, drops something one of the
/// older candidates (`older`) never had: the base's value, or for a set key (`set_items`) one of the base's items. The
/// base may be a version carrying the other side's recent edit. `updated` takes the later time and drops nothing;
/// without an older candidate, or a base value, nothing counts.
fn drops_recent(name: &str, b: &Keys, kept: &Keys, older: &[Keys]) -> bool {
    let Some(bv) = b.value(name) else { return false };
    if name == "updated" {
        return false;
    }
    older.iter().any(|o| match (set_items(name, b), set_items(name, kept), set_items(name, o)) {
        (Some(base), Some(kept), Some(old)) => base.iter().any(|i| !kept.contains(i) && !old.contains(i)),
        _ => o.value(name) != Some(bv),
    })
}

/// Set key `name`'s items on side `k`, as `merge_set` matches them; `None` for a key that isn't a set.
fn set_items(name: &str, k: &Keys) -> Option<HashSet<String>> {
    let fm = k.fm;
    Some(match name {
        "tags" => fm.map(|f| f.get_tags()).unwrap_or_default().iter().map(|t| t.to_lowercase()).collect(),
        PINS_KEY => fm.map(pins).unwrap_or_default().into_iter().collect(),
        "attachments" => {
            let items = fm.map(fm_attachments).unwrap_or_default();
            items.iter().map(|a| attachments_block(std::slice::from_ref(a))).collect()
        }
        _ => return None,
    })
}

/// Key `name` from the side whose text for it is byte-smaller (x's when they're the same), for a value both sides
/// hold (`over`).
fn either(name: &str, b: &Keys, x: &Keys, y: &Keys) -> Outcome {
    if y.text(name) < x.text(name) {
        over(name, b, y, x)
    } else {
        over(name, b, x, y)
    }
}

/// Key `name` as `kept` has it, unless `other`'s text for it holds a comment `other` added (one the base's text
/// lacks) that `kept`'s lacks too: taking it would lose the comment, so it can't settle. A comment the base had is
/// one `kept` deleted, which the merge may honor.
fn over(name: &str, b: &Keys, kept: &Keys, other: &Keys) -> Outcome {
    let text = |k: &Keys| k.text(name).unwrap_or_default();
    if loses_comment(&text(kept), &text(other), &text(b)) {
        return Outcome::Unsettled;
    }
    kept.take(name)
}

/// Whether `from` holds a comment (`comments`) that neither `to` nor `base` holds, counting repeats: one `from`'s side
/// added, which taking `to` would lose. Without a base (`base` empty), every comment counts as added.
fn loses_comment(to: &str, from: &str, base: &str) -> bool {
    let mut left = comments(to);
    left.extend(comments(base));
    comments(from).into_iter().any(|c| match left.iter().position(|l| *l == c) {
        Some(i) => {
            left.swap_remove(i);
            false
        }
        None => true,
    })
}

/// The comments in a key's YAML `text`: on each line, from the first `#` that starts one to the line's end. A `#`
/// starts one at the line's start or after a space or a tab, when cutting the line there leaves the text's value as
/// it was (inside a quoted or block value it doesn't).
fn comments(text: &str) -> Vec<&str> {
    if !text.contains('#') {
        return Vec::new();
    }
    let value = serde_yaml::from_str::<Value>(text).ok();
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let end = line.trim_end_matches(['\n', '\r']).len();
        let starts = line[..end]
            .char_indices()
            .filter(|&(i, c)| c == '#' && (i == 0 || line[..i].ends_with([' ', '\t'])))
            .map(|(i, _)| i);
        for i in starts {
            let cut = format!("{}{}", &text[..at + i], &text[at + end..]);
            if serde_yaml::from_str::<Value>(&cut).ok() == value {
                out.push(line[i..end].trim_end());
                break;
            }
        }
        at += line.len();
    }
    out
}

/// A set key's items merged (`merge_items`) and written as the store writes them: `tags` and `notrino_pins` as flow
/// lists, `attachments` as a block of flow maps. `tags` match case-insensitively, as the store's tag keys do; the
/// others match exactly. Unsettled for any other key, when a side holds a value the store doesn't read in full, when
/// a side's text for the key holds a comment it added that the written text lacks (`loses_comment`), and when a side
/// removes one of the base's items that one of the older candidates (`older`) never had.
fn merge_set(name: &str, b: &Keys, x: &Keys, y: &Keys, older: &[Keys]) -> Outcome {
    let items = |k: &Keys| set_items(name, k).unwrap_or_default();
    let (base, xs, ys) = (items(b), items(x), items(y));
    for old in older.iter().map(items) {
        if base.iter().filter(|i| !old.contains(*i)).any(|i| !xs.contains(i) || !ys.contains(i)) {
            return Outcome::Unsettled;
        }
    }
    let sides = [b.fm, x.fm, y.fm];
    let mut fm = FrontMatter::new_empty();
    match name {
        "tags" | PINS_KEY => {
            if !sides.into_iter().flatten().all(|f| list_understood(f, name)) {
                return Outcome::Unsettled;
            }
            let read =
                |k: &Keys| k.fm.map(|f| if name == PINS_KEY { pins(f) } else { f.get_tags() }).unwrap_or_default();
            let key = |item: &String| if name == PINS_KEY { item.clone() } else { item.to_lowercase() };
            let items = merge_items(&read(b), &read(x), &read(y), key, |item| yaml_scalar(item));
            fm.set_flow_list(name, &items);
        }
        "attachments" => {
            if !sides.into_iter().flatten().all(attachments_understood) {
                return Outcome::Unsettled;
            }
            let read = |k: &Keys| k.fm.map(fm_attachments).unwrap_or_default();
            let text = |item: &Attachment| attachments_block(std::slice::from_ref(item));
            let items = merge_items(&read(b), &read(x), &read(y), text, text);
            fm.set_block(name, &if items.is_empty() { "[]".to_string() } else { attachments_block(&items) });
        }
        _ => return Outcome::Unsettled,
    }
    let text = |k: &Keys| k.text(name).unwrap_or_default();
    let built = Keys::read(Some(&fm)).map(|k| (text(&k), k.take(name)));
    match built {
        Some((written, kept)) if [x, y].iter().all(|k| !loses_comment(&written, &text(k), &text(b))) => kept,
        _ => Outcome::Unsettled,
    }
}

/// A set's items merged: the base's that both sides kept, in base order, then those either side added, in the byte
/// order of their YAML text (`text`), each once. Items with the same `key` are one item, written as the
/// byte-smallest of x's and y's spellings of it.
fn merge_items<T: Clone>(
    base: &[T],
    x: &[T],
    y: &[T],
    key: impl Fn(&T) -> String,
    text: impl Fn(&T) -> String,
) -> Vec<T> {
    let keys = |items: &[T]| items.iter().map(&key).collect::<HashSet<String>>();
    let (in_base, in_x, in_y) = (keys(base), keys(x), keys(y));
    let mut spelled: HashMap<String, (String, &T)> = HashMap::new();
    for item in x.iter().chain(y) {
        let t = text(item);
        match spelled.get(&key(item)) {
            Some((best, _)) if *best <= t => {}
            _ => {
                spelled.insert(key(item), (t, item));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut out: Vec<T> = Vec::new();
    for item in base {
        let k = key(item);
        if in_x.contains(&k) && in_y.contains(&k) && seen.insert(k.clone()) {
            out.push(spelled[&k].1.clone());
        }
    }
    let mut added: Vec<&(String, &T)> = spelled.iter().filter(|(k, _)| !in_base.contains(*k)).map(|(_, s)| s).collect();
    added.sort_by(|p, q| p.0.cmp(&q.0));
    out.extend(added.into_iter().map(|(_, item)| (*item).clone()));
    out
}

/// Lines inserted plus lines deleted in a line diff (`similar`, Myers).
pub fn distance(a: &str, b: &str) -> usize {
    let (a, b) = (lines(a), lines(b));
    edit_size(&capture_diff_slices(Algorithm::Myers, &a, &b))
}

/// `distance` that stops refining at `deadline`: past it `similar` returns a coarser diff, and its count stands.
fn distance_by(a: &str, b: &str, deadline: Instant) -> usize {
    let (a, b) = (lines(a), lines(b));
    edit_size(&capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(deadline)))
}

/// Lines inserted plus lines deleted in a diff's ops.
fn edit_size(ops: &[DiffOp]) -> usize {
    ops.iter()
        .map(|op| match op.as_tag_tuple() {
            (DiffTag::Equal, _, _) => 0,
            (_, old, new) => old.len() + new.len(),
        })
        .sum()
}

/// Merges `x` and `y` line by line: three-way against `base` when there is one, otherwise two-way. It's clean when
/// every region settles; changes that can't both apply, or that would drop a line `guard` says only this computer
/// had or an older candidate never had, wait for a choice. Lines are compared with CRLF read as LF; the result
/// follows x's line endings and keeps a final line break either side has. Ties break by byte order, so swapping x and
/// y (and `written`) gives the same bytes when their line endings match.
///
/// `base` is a version from the history, which may be older than the one both sides started from; `merge_exact` takes
/// a base known to be that one.
pub fn merge_body(base: Option<&str>, x: &str, y: &str, guard: Option<Guard<'_>>) -> Merged {
    let (xl, yl) = (lines(x), lines(y));
    let regions = match base {
        Some(base) => three_way(&lines(base), &xl, &yl, guard, false),
        None => two_way(&xl, &yl).unwrap_or_else(|| between(&xl, &yl)),
    };
    settle(Conflict::new(regions, x, y))
}

/// Merges `x` and `y` line by line, three-way against `base`, the exact text both sides started from (an open note's
/// body as its editor opened it), as `merge_body` does otherwise. An exact base can't be older than that text, so two
/// insertions at one place can't be one edit read against it twice: they go one after the other (`combine`) even when
/// they aren't Nōtrino appends, unless their middles share a non-blank line, which both in would write twice.
pub fn merge_exact(base: &str, x: &str, y: &str) -> Merged {
    settle(Conflict::new(three_way(&lines(base), &lines(x), &lines(y), None, true), x, y))
}

/// `c`'s text when every region settles, otherwise `c` waiting for a choice.
fn settle(c: Conflict) -> Merged {
    match c.assemble(&[]) {
        Some(text) => Merged::Clean(text),
        None => Merged::Conflicted(c),
    }
}

/// Two-way regions (equal runs `Same`, differing runs `Choice`), for showing a pair that waits for a choice.
pub fn compare(x: &str, y: &str) -> Conflict {
    Conflict::new(between(&lines(x), &lines(y)), x, y)
}

impl Conflict {
    /// `regions`, tidied, written in x's line endings (CRLF when x's first line break is, as
    /// `note::replace_body_text_with` decides it) and with a final line break when either side ends with one.
    fn new(regions: Vec<Region>, x: &str, y: &str) -> Conflict {
        let crlf = first_break_crlf(x);
        let final_newline = x.ends_with('\n') || y.ends_with('\n');
        Conflict { regions: tidy(regions), crlf, final_newline }
    }

    /// Whether region `i` is the choice between the two sides' front matter: the first region, a `Choice` with a side
    /// that opens with a fence. Keeping both of it would write two front matters into the note: only one side may be
    /// kept.
    pub fn is_head(&self, i: usize) -> bool {
        let fence = |side: &[String]| side.first().is_some_and(|l| l.trim_start_matches('\u{feff}') == "---");
        i == 0 && matches!(self.regions.first(), Some(Region::Choice { x, y }) if fence(x) || fence(y))
    }

    /// How many `Choice` regions there are.
    pub fn choices(&self) -> usize {
        self.regions.iter().filter(|r| matches!(r, Region::Choice { .. })).count()
    }

    /// The text with one pick per `Choice` region, in order; `None` when the count is wrong.
    pub fn assemble(&self, picks: &[Pick]) -> Option<String> {
        if picks.len() != self.choices() {
            return None;
        }
        let mut picks = picks.iter();
        let mut lines: Vec<&str> = Vec::new();
        for region in &self.regions {
            let (first, second): (&[String], &[String]) = match region {
                Region::Same(same) => (same, &[]),
                Region::Choice { x, y } => match picks.next()? {
                    Pick::X => (x, &[]),
                    Pick::Y => (y, &[]),
                    Pick::XThenY => (x, y),
                    Pick::YThenX => (y, x),
                },
            };
            lines.extend(first.iter().chain(second).map(String::as_str));
        }
        let br = if self.crlf { "\r\n" } else { "\n" };
        let mut text = lines.join(br);
        if self.final_newline {
            text.push_str(br);
        }
        Some(text)
    }
}

/// Whether `text`'s first line break is CRLF: then its text is written with CRLF, as `note::replace_body_text_with`
/// decides it.
fn first_break_crlf(text: &str) -> bool {
    text.find('\n').is_some_and(|i| text[..i].ends_with('\r'))
}

/// `text`'s lines: CRLF read as LF, split on LF after dropping one final line break. An empty text has none.
fn lines(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    if text.is_empty() {
        return Vec::new();
    }
    text.split('\n').map(String::from).collect()
}

/// `regions` without empty `Same` runs, with neighbors of one kind joined.
fn tidy(regions: Vec<Region>) -> Vec<Region> {
    let mut out: Vec<Region> = Vec::new();
    for region in regions {
        match (out.last_mut(), region) {
            (_, Region::Same(lines)) if lines.is_empty() => {}
            (Some(Region::Same(prev)), Region::Same(lines)) => prev.extend(lines),
            (Some(Region::Choice { x: px, y: py }), Region::Choice { x, y }) => {
                px.extend(x);
                py.extend(y);
            }
            (_, region) => out.push(region),
        }
    }
    out
}

/// Where each of `old`'s lines sits in `new`, when the line diff keeps it.
fn kept(old: &[String], new: &[String]) -> Vec<Option<usize>> {
    let mut at = vec![None; old.len()];
    for op in capture_diff_slices(Algorithm::Myers, old, new) {
        if let (DiffTag::Equal, o, n) = op.as_tag_tuple() {
            for (i, j) in o.zip(n) {
                at[i] = Some(j);
            }
        }
    }
    at
}

/// The two-way regions between `x` and `y`: their line diff's equal runs and differing runs.
fn between(x: &[String], y: &[String]) -> Vec<Region> {
    capture_diff_slices(Algorithm::Myers, x, y)
        .iter()
        .map(|op| match op.as_tag_tuple() {
            (DiffTag::Equal, o, _) => Region::Same(x[o].to_vec()),
            (_, o, n) => Region::Choice { x: x[o].to_vec(), y: y[n].to_vec() },
        })
        .collect()
}

/// Without a base: when one side's lines are a subsequence of the other's, the longer side; when they share a
/// non-empty run of leading lines, that run, then both tails combined (`combine`, whose shared leading lines are that
/// run; with no base, none is exact, so two tails that both hold a non-blank line ask, unless they're Nōtrino
/// appends with no stamp line in common). Otherwise `None`.
fn two_way(x: &[String], y: &[String]) -> Option<Vec<Region>> {
    if leftmost(x, y).is_some() {
        Some(vec![Region::Same(y.to_vec())])
    } else if leftmost(y, x).is_some() {
        Some(vec![Region::Same(x.to_vec())])
    } else {
        x.first().is_some_and(|l| y.first() == Some(l)).then(|| combine(x, y, false))
    }
}

/// diff3: base lines that both diffs keep, with x's and y's positions advancing alongside, are stable `Same` runs;
/// each chunk between them is decided by `chunk`. `exact` when `base` is the text both sides started from
/// (`merge_exact`).
fn three_way(base: &[String], x: &[String], y: &[String], guard: Option<Guard<'_>>, exact: bool) -> Vec<Region> {
    let (in_x, in_y) = (kept(base, x), kept(base, y));
    let mut out = Vec::new();
    let (mut o, mut a, mut b) = (0, 0, 0);
    loop {
        let stable = (o..base.len()).take_while(|&k| in_x[k] == Some(a + k - o) && in_y[k] == Some(b + k - o)).count();
        if stable > 0 {
            out.push(Region::Same(base[o..o + stable].to_vec()));
            (o, a, b) = (o + stable, a + stable, b + stable);
            continue;
        }
        // The chunk runs to the next base line both diffs keep, or to the ends.
        let (o2, a2, b2) =
            (o..base.len()).find_map(|k| Some((k, in_x[k]?, in_y[k]?))).unwrap_or((base.len(), x.len(), y.len()));
        if (o2, a2, b2) == (o, a, b) {
            return out;
        }
        out.extend(chunk(&base[o..o2], &x[a..a2], &y[b..b2], guard, exact));
        (o, a, b) = (o2, a2, b2);
    }
}

/// One unstable chunk, from the base's lines `o`, x's `a` and y's `b`, by the first rule that fits: both sides
/// agree; one side is unchanged, so the other's change applies (unless the guard keeps a line it would drop); both
/// only inserted, so the insertions combine gap by gap (`combine`: where both sides inserted non-blank lines it asks,
/// unless both start with a stamp of their own and share no stamp line, or, against an `exact` base, both start with a
/// stamp or they share no non-blank line); otherwise a choice.
fn chunk(o: &[String], a: &[String], b: &[String], guard: Option<Guard<'_>>, exact: bool) -> Vec<Region> {
    let choice = || vec![Region::Choice { x: a.to_vec(), y: b.to_vec() }];
    let same = |lines: &[String]| vec![Region::Same(lines.to_vec())];
    // Whether taking `to` over `from`, the side this computer wrote when `mine`, drops a line only it had; or, `from`
    // being the base's, a line an older candidate never had.
    let guarded = |mine: bool, from: &[String], to: &[String]| {
        guard.is_some_and(|g| {
            (mine && drops_unshared(from, to, g.shared)) || g.older.is_some_and(|older| drops_unshared(from, to, older))
        })
    };
    let written = guard.map(|g| g.written).unwrap_or_default();
    if a == b {
        return same(a);
    }
    if a == o {
        return if guarded(written.x, a, b) { choice() } else { same(b) };
    }
    if b == o {
        return if guarded(written.y, b, a) { choice() } else { same(a) };
    }
    let (Some(in_a), Some(in_b)) = (leftmost(o, a), leftmost(o, b)) else {
        return choice();
    };
    let mut out = Vec::new();
    for (k, (ga, gb)) in gaps(a, &in_a).into_iter().zip(gaps(b, &in_b)).enumerate() {
        if k > 0 {
            out.push(Region::Same(vec![o[k - 1].clone()]));
        }
        out.extend(combine(ga, gb, exact));
    }
    tidy(out)
}

/// Whether `to` lacks a line of `from` (counting repeats) that `shared` doesn't hold either.
fn drops_unshared(from: &[String], to: &[String], shared: &HashSet<String>) -> bool {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in to {
        *left.entry(line).or_default() += 1;
    }
    from.iter().any(|line| match left.get_mut(line.as_str()) {
        Some(n) if *n > 0 => {
            *n -= 1;
            false
        }
        _ => !shared.contains(line),
    })
}

/// Where each of `sub`'s lines sits in `of`, each matched as early as it can be, when `sub` is a subsequence of `of`.
fn leftmost(sub: &[String], of: &[String]) -> Option<Vec<usize>> {
    let mut at = Vec::with_capacity(sub.len());
    let mut from = 0;
    for line in sub {
        let i = from + of[from..].iter().position(|l| l == line)?;
        at.push(i);
        from = i + 1;
    }
    Some(at)
}

/// The runs of `lines` around the positions `at`: before the first, between each pair, and after the last.
fn gaps<'s>(lines: &'s [String], at: &[usize]) -> Vec<&'s [String]> {
    let mut out = Vec::with_capacity(at.len() + 1);
    let mut from = 0;
    for &i in at {
        out.push(&lines[from..i]);
        from = i + 1;
    }
    out.push(&lines[from..]);
    out
}

/// Two runs inserted at the same place (a's from x, b's from y), combined: their shared leading lines once, their
/// middles, then their shared trailing lines once. Middles of which one is empty or only blank lines double nothing:
/// they go one after the other. Two middles that both hold a non-blank line may be one edit read twice against a base
/// older than the version both sides started from, and putting both in would double it: they're compared two-way
/// (`between`), each run that differs a choice. That holds after a stamp in the shared leading lines too, where an
/// edit to the latest entry and two appends made in the same minute look the same. The exception is two Nōtrino
/// appends, both middles starting with a stamp of their own: they go one after the other, unless they hold a stamp line
/// in common, an entry both have, which both in would write twice.
///
/// When the base is `exact`, the text both sides started from (`merge_exact`), it can't make two insertions of one
/// edit: two middles go one after the other unless they don't both start with a stamp and they share a non-blank
/// line, which both in would write twice.
///
/// Middles that go one after the other go in order (`goes_first`), with one blank line between them when the first
/// doesn't end with one and the second starts with an append stamp. Under a stamp, at the middles' start or in the
/// shared leading lines, nothing trailing is shared: appends keep all their lines.
fn combine(a: &[String], b: &[String], exact: bool) -> Vec<Region> {
    let lead = a.iter().zip(b).take_while(|(p, q)| p == q).count();
    let stamped = first_stamp(&a[lead..]).is_some() && first_stamp(&b[lead..]).is_some();
    let same_minute = a[..lead].iter().any(|l| append_stamp(l).is_some());
    let room = if stamped || same_minute { 0 } else { a.len().min(b.len()) - lead };
    let trail = a.iter().rev().zip(b.iter().rev()).take(room).take_while(|(p, q)| p == q).count();
    let (ma, mb) = (&a[lead..a.len() - trail], &b[lead..b.len() - trail]);
    let filled = |m: &[String]| m.iter().any(|l| !l.trim().is_empty());
    let asks = if stamped {
        !exact && ma.iter().any(|l| append_stamp(l).is_some() && mb.contains(l))
    } else if exact {
        ma.iter().any(|l| !l.trim().is_empty() && mb.contains(l))
    } else {
        filled(ma) && filled(mb)
    };
    let mut out = vec![Region::Same(a[..lead].to_vec())];
    if asks {
        out.extend(between(ma, mb));
    } else {
        let (first, second) = if goes_first(ma, mb) { (ma, mb) } else { (mb, ma) };
        let mut lines = first.to_vec();
        if first.last().is_some_and(|l| !l.trim().is_empty()) && first_stamp(second).is_some() {
            lines.push(String::new());
        }
        lines.extend_from_slice(second);
        out.push(Region::Same(lines));
    }
    out.push(Region::Same(a[a.len() - trail..].to_vec()));
    out
}

/// Whether middle `a` goes before middle `b`: by stamp text when both start with an append stamp, otherwise (or on
/// a tie) by the byte order of their joined text.
fn goes_first(a: &[String], b: &[String]) -> bool {
    match (first_stamp(a), first_stamp(b)) {
        (Some(sa), Some(sb)) if sa != sb => sa < sb,
        _ => a.join("\n") <= b.join("\n"),
    }
}

/// The append stamp `lines` starts with, if it starts with one.
fn first_stamp(lines: &[String]) -> Option<&str> {
    lines.first().and_then(|l| append_stamp(l))
}

#[cfg(test)]
mod tests {
    use super::Region::{Choice, Same};
    use super::*;

    fn s(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    fn set(lines: &[&str]) -> HashSet<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    /// Merges `x` and `y`, then `y` and `x` with `written` swapped too, and returns the text after asserting both are
    /// clean with the same bytes.
    fn both_ways(base: Option<&str>, x: &str, y: &str, guard: Option<Guard<'_>>) -> String {
        let swapped = guard.map(|g| Guard { written: Written { x: g.written.y, y: g.written.x }, ..g });
        let xy = match merge_body(base, x, y, guard) {
            Merged::Clean(t) => t,
            other => panic!("x then y isn't clean: {other:?}"),
        };
        let yx = match merge_body(base, y, x, swapped) {
            Merged::Clean(t) => t,
            other => panic!("y then x isn't clean: {other:?}"),
        };
        assert_eq!(xy, yx, "swapping x and y changed the bytes");
        xy
    }

    fn conflicted(m: Merged) -> Conflict {
        match m {
            Merged::Conflicted(c) => c,
            other => panic!("expected a conflict: {other:?}"),
        }
    }

    /// Asserts that picking every choice of `c` from one side gives that side's text, `x` or `y`.
    fn rebuilds_each_side(c: &Conflict, x: &str, y: &str) {
        assert_eq!(c.assemble(&vec![Pick::X; c.choices()]).as_deref(), Some(x), "{c:?}");
        assert_eq!(c.assemble(&vec![Pick::Y; c.choices()]).as_deref(), Some(y), "{c:?}");
    }

    /// Asserts that merging `x` and `y`, either way round, waits for a choice, and that picking every choice from one
    /// side gives that side's text.
    fn asks_for_each_side(base: Option<&str>, x: &str, y: &str) {
        for (x, y) in [(x, y), (y, x)] {
            rebuilds_each_side(&conflicted(merge_body(base, x, y, None)), x, y);
        }
    }

    #[test]
    fn identical_sides_are_clean() {
        assert_eq!(both_ways(Some("a\nb"), "a\nc\n", "a\nc\n", None), "a\nc\n");
        assert_eq!(both_ways(None, "a\nc", "a\nc", None), "a\nc");
    }

    #[test]
    fn one_side_only_appended() {
        let x = "a\nb\n\n*+ 2026-11-23 10:42*\nmore";
        assert_eq!(both_ways(Some("a\nb"), x, "a\nb", None), x);
    }

    #[test]
    fn both_appended_with_stamps_go_in_stamp_order() {
        let x = "a\n\n*+ 2026-11-23 10:47*\nfrom x";
        let y = "a\n\n*+ 2026-11-23 10:42*\nfrom y";
        assert_eq!(
            both_ways(Some("a"), x, y, None),
            "a\n\n*+ 2026-11-23 10:42*\nfrom y\n\n*+ 2026-11-23 10:47*\nfrom x"
        );
        // After an earlier entry, whose stamp the shared leading lines then hold: against the note's first version as
        // the base, as on the computer that grew the note, and with no base.
        let pre = "T\n\n*+ 2026-11-20 09:00*\nA\n";
        let x = format!("{pre}\n*+ 2026-11-23 10:47*\nfrom x\n");
        let y = format!("{pre}\n*+ 2026-11-23 10:42*\nfrom y\n");
        let both = format!("{pre}\n*+ 2026-11-23 10:42*\nfrom y\n\n*+ 2026-11-23 10:47*\nfrom x\n");
        for base in [Some("T\n"), None] {
            assert_eq!(both_ways(base, &x, &y, None), both);
        }
    }

    #[test]
    fn stamped_appends_with_the_same_last_line_both_keep_it() {
        let x = "a\n\n*+ 2026-11-23 10:42*\nok";
        let y = "a\n\n*+ 2026-11-23 10:47*\nok";
        let merged = "a\n\n*+ 2026-11-23 10:42*\nok\n\n*+ 2026-11-23 10:47*\nok";
        assert_eq!(both_ways(Some("a"), x, y, None), merged);
        assert_eq!(both_ways(None, x, y, None), merged);
    }

    #[test]
    fn both_appended_without_stamps_ask() {
        let c = conflicted(merge_body(Some("a"), "a\nzebra", "a\napple", None));
        assert_eq!(c.regions, vec![Same(s(&["a"])), Choice { x: s(&["zebra"]), y: s(&["apple"]) }]);
        asks_for_each_side(Some("a"), "a\nzebra", "a\napple");
    }

    /// An exact base is the text both sides started from, so two plain insertions at one place can't be one edit read
    /// twice: where a history base asks, `merge_exact` puts both in, in byte order. Unless they share a non-blank
    /// line, which both in would write twice: then it asks too.
    #[test]
    fn an_exact_base_combines_plain_insertions_that_share_no_line() {
        let (x, y) = ("a\nzebra", "a\napple");
        asks_for_each_side(Some("a"), x, y);
        assert_eq!(merge_exact("a", x, y), Merged::Clean("a\napple\nzebra".into()));
        assert_eq!(merge_exact("a", y, x), Merged::Clean("a\napple\nzebra".into()));
        let (x, y) = ("a\nfoo\nbar\nqux\n", "a\nbaz\nbar\nquux\n");
        let choice = |x: &str, y: &str| Choice { x: s(&[x]), y: s(&[y]) };
        let regions = vec![Same(s(&["a"])), choice("foo", "baz"), Same(s(&["bar"])), choice("qux", "quux")];
        assert_eq!(conflicted(merge_exact("a\n", x, y)).regions, regions);
        for (x, y) in [(x, y), (y, x)] {
            rebuilds_each_side(&conflicted(merge_exact("a\n", x, y)), x, y);
        }
    }

    #[test]
    fn changes_in_different_places_both_apply() {
        let merged = both_ways(Some("1\n2\n3\n4\n5"), "1x\n2\n3\n4\n5", "1\n2\n3\n4\n5y", None);
        assert_eq!(merged, "1x\n2\n3\n4\n5y");
    }

    #[test]
    fn the_same_line_changed_both_ways_is_a_choice() {
        let c = conflicted(merge_body(Some("a\nb\nc"), "a\nB1\nc", "a\nB2\nc", None));
        assert_eq!(c.regions, vec![Same(s(&["a"])), Choice { x: s(&["B1"]), y: s(&["B2"]) }, Same(s(&["c"]))]);
    }

    #[test]
    fn repeated_blank_lines_keep_each_sides_edits_in_place() {
        let base = "one\n\ntwo\n\n\nthree\n\nfour";
        let x = "one\n\nTWO\n\n\nthree\n\nfour";
        let y = "one\n\ntwo\n\n\nthree\n\nFOUR";
        assert_eq!(both_ways(Some(base), x, y, None), "one\n\nTWO\n\n\nthree\n\nFOUR");
        // x drops one of the doubled blank lines; y inserts a line after the first blank line.
        let x = "one\n\ntwo\n\nthree\n\nfour";
        let y = "one\n\nnew\ntwo\n\n\nthree\n\nfour";
        assert_eq!(both_ways(Some(base), x, y, None), "one\n\nnew\ntwo\n\nthree\n\nfour");
    }

    #[test]
    fn a_deletion_on_one_side_applies() {
        assert_eq!(both_ways(Some("a\nb\nc"), "a\nc", "a\nb\nc", None), "a\nc");
    }

    #[test]
    fn the_guard_keeps_a_line_only_this_computer_had() {
        let written = Written { x: true, y: false };
        let some = set(&["a", "c"]);
        let guard = Guard { written, shared: &some, older: None };
        let c = conflicted(merge_body(Some("a\nb\nc"), "a\nb\nc", "a\nc", Some(guard)));
        assert_eq!(c.regions, vec![Same(s(&["a"])), Choice { x: s(&["b"]), y: vec![] }, Same(s(&["c"]))]);
        let swapped = Guard { written: Written { x: false, y: true }, shared: &some, older: None };
        let c = conflicted(merge_body(Some("a\nb\nc"), "a\nc", "a\nb\nc", Some(swapped)));
        assert_eq!(c.regions, vec![Same(s(&["a"])), Choice { x: vec![], y: s(&["b"]) }, Same(s(&["c"]))]);

        let all = set(&["a", "b", "c"]);
        let guard = Guard { written, shared: &all, older: None };
        assert_eq!(both_ways(Some("a\nb\nc"), "a\nb\nc", "a\nc", Some(guard)), "a\nc");
    }

    #[test]
    fn both_only_inserted_is_decided_gap_by_gap() {
        // A chunk whose base line survives on both sides, with insertions around it.
        let o = s(&["m"]);
        // A gap one side left empty, or filled with a blank line alone, takes both: nothing can be doubled.
        for (a, b, merged) in [
            (s(&["p", "m"]), s(&["m", "t"]), s(&["p", "m", "t"])),
            (s(&["p", "m"]), s(&["", "m"]), s(&["", "p", "m"])),
        ] {
            assert_eq!(chunk(&o, &a, &b, None, false), vec![Same(merged.clone())]);
            assert_eq!(chunk(&o, &b, &a, None, false), vec![Same(merged)]);
        }
        // Gaps both sides filled with plain lines ask, either way round, and each side's picks give that side back.
        let (a, b) = (s(&["p", "m", "q"]), s(&["r", "m", "t"]));
        let choice = |x: &str, y: &str| Choice { x: s(&[x]), y: s(&[y]) };
        assert_eq!(chunk(&o, &a, &b, None, false), vec![choice("p", "r"), Same(o.clone()), choice("q", "t")]);
        assert_eq!(chunk(&o, &b, &a, None, false), vec![choice("r", "p"), Same(o.clone()), choice("t", "q")]);
        for (a, b) in [(&a, &b), (&b, &a)] {
            rebuilds_each_side(&Conflict::new(chunk(&o, a, b, None, false), "", ""), &a.join("\n"), &b.join("\n"));
        }
    }

    #[test]
    fn the_guard_counts_repeated_lines() {
        // A chunk where y keeps one of x's two `b` lines: the other is dropped, and only shared lines may be.
        let (o, two, one) = (s(&["b", "b"]), s(&["b", "b"]), s(&["b"]));
        let none = set(&[]);
        let guard = Guard { written: Written { x: true, y: false }, shared: &none, older: None };
        assert_eq!(chunk(&o, &two, &one, Some(guard), false), vec![Choice { x: two.clone(), y: one.clone() }]);
        let mirrored = Guard { written: Written { x: false, y: true }, shared: &none, older: None };
        assert_eq!(chunk(&o, &one, &two, Some(mirrored), false), vec![Choice { x: one.clone(), y: two.clone() }]);
        let b = set(&["b"]);
        let guard = Guard { written: Written { x: true, y: false }, shared: &b, older: None };
        assert_eq!(chunk(&o, &two, &one, Some(guard), false), vec![Same(one)]);
    }

    #[test]
    fn crlf_follows_x() {
        // Line endings differ, so swapping the sides changes the bytes: each order follows its own x.
        assert_eq!(merge_body(Some("a\nb"), "a\r\nb\r\nx", "y\na\nb", None), Merged::Clean("y\r\na\r\nb\r\nx".into()));
        assert_eq!(merge_body(Some("a\nb"), "y\na\nb", "a\r\nb\r\nx", None), Merged::Clean("y\na\nb\nx".into()));
    }

    #[test]
    fn a_final_line_break_stays_when_either_side_has_one() {
        assert_eq!(both_ways(Some("a\n"), "a\nb\n", "a", None), "a\nb\n");
        assert_eq!(both_ways(Some("a"), "a\r\nb\r\n", "a\r\n", None), "a\r\nb\r\n");
    }

    #[test]
    fn no_base_keeps_the_longer() {
        assert_eq!(both_ways(None, "a\nb", "a\nb\nc", None), "a\nb\nc");
        assert_eq!(both_ways(None, "", "a\n", None), "a\n");
    }

    #[test]
    fn no_base_plain_tails_after_a_shared_beginning_ask() {
        let c = conflicted(merge_body(None, "a\nx1", "a\ny1", None));
        assert_eq!(c.regions, vec![Same(s(&["a"])), Choice { x: s(&["x1"]), y: s(&["y1"]) }]);
        asks_for_each_side(None, "a\nx1", "a\ny1");
    }

    #[test]
    fn no_base_with_nothing_shared_is_a_choice() {
        let c = conflicted(merge_body(None, "p", "q", None));
        let regions = vec![Choice { x: s(&["p"]), y: s(&["q"]) }];
        assert_eq!(c, Conflict { regions, crlf: false, final_newline: false });
    }

    #[test]
    fn compare_splits_a_pair_into_runs() {
        let c = compare("a\r\nb\r\nc\r\n", "a\nB\nc\nd");
        assert_eq!(
            c.regions,
            vec![
                Same(s(&["a"])),
                Choice { x: s(&["b"]), y: s(&["B"]) },
                Same(s(&["c"])),
                Choice { x: vec![], y: s(&["d"]) },
            ]
        );
        assert!(c.crlf && c.final_newline);
        assert_eq!(c.choices(), 2);
        assert_eq!(c.assemble(&[Pick::YThenX, Pick::Y]).as_deref(), Some("a\r\nB\r\nb\r\nc\r\nd\r\n"));
    }

    #[test]
    fn assemble_builds_the_picked_text() {
        let c = conflicted(merge_body(Some("a\nb\nc"), "a\nB1\nc", "a\nB2\nc", None));
        assert_eq!(c.choices(), 1);
        assert_eq!(c.assemble(&[Pick::Y]).as_deref(), Some("a\nB2\nc"));
        assert_eq!(c.assemble(&[Pick::XThenY]).as_deref(), Some("a\nB1\nB2\nc"));
        assert_eq!(c.assemble(&[]), None);
    }

    #[test]
    fn distance_counts_inserted_and_deleted_lines() {
        assert_eq!(distance("a\nb", "a\nc"), 2);
    }

    /// Candidates seen in order: the first at 1 ms, the next at 2 ms, and so on.
    fn chain(texts: &[&str]) -> Vec<Candidate> {
        texts.iter().zip(1..).map(|(t, ms)| Candidate { text: t.to_string(), seen_ms: ms }).collect()
    }

    /// `merge_note` with x and y, then with them (and `written`) swapped; returns the text after asserting both are
    /// clean with the same bytes.
    fn note_both_ways(
        x: &str,
        y: &str,
        candidates: &[Candidate],
        written: Written,
        shared: &HashSet<String>,
    ) -> String {
        let swapped = Written { x: written.y, y: written.x };
        let xy = match merge_note(&Inputs { x, y, candidates, written, shared }) {
            Merged::Clean(t) => t,
            other => panic!("x then y isn't clean: {other:?}"),
        };
        let yx = match merge_note(&Inputs { x: y, y: x, candidates, written: swapped, shared }) {
            Merged::Clean(t) => t,
            other => panic!("y then x isn't clean: {other:?}"),
        };
        assert_eq!(xy, yx, "swapping x and y changed the bytes");
        xy
    }

    /// `note_both_ways` with neither side written here.
    fn merged(x: &str, y: &str, candidates: &[Candidate]) -> String {
        note_both_ways(x, y, candidates, Written::default(), &set(&[]))
    }

    /// `merge_note`'s conflict, with neither side written here.
    fn note_conflict(x: &str, y: &str, candidates: &[Candidate]) -> Conflict {
        conflicted(merge_note(&Inputs { x, y, candidates, written: Written::default(), shared: &HashSet::new() }))
    }

    #[test]
    fn updated_takes_the_later_time() {
        let at = |updated: &str| format!("---\nid: 1\nupdated: {updated}\n---\na\n");
        let base = at("2026-11-20T10:00:00+01:00");
        // y's time is later (09:30 UTC against 09:00), though its text sorts first.
        let (x, y) = (at("2026-11-22T10:00:00+01:00"), at("2026-11-22T09:30:00+00:00"));
        assert_eq!(merged(&x, &y, &chain(&[&base])), y);
    }

    #[test]
    fn tags_merge_as_sets() {
        let base = "---\nid: 1\ntags: [a, b]\n---\nbody\n";
        let x = "---\nid: 1\ntags: [a, b, c]\n---\nbody\n";
        let y = "---\nid: 1\ntags:\n  - b\n  - d\n---\nbody\n";
        assert_eq!(merged(x, y, &chain(&[base])), "---\nid: 1\ntags: [b, c, d]\n---\nbody\n");
    }

    #[test]
    fn tags_differing_only_in_case_merge_to_one() {
        let at = |tags: &str| format!("---\nid: 1\n{tags}---\nbody\n");
        let base = at("");
        assert_eq!(merged(&at("tags: [Work]\n"), &at("tags: [work]\n"), &chain(&[&base])), at("tags: [Work]\n"));
        assert_eq!(merged(&at("tags: [a, Work]\n"), &at("tags: [work, b]\n"), &[]), at("tags: [Work, a, b]\n"));
        // A tag both sides kept, spelled differently on each: the byte-smallest spelling.
        let base = at("tags: [Work]\n");
        let want = at("tags: [WORK, c, d]\n");
        assert_eq!(merged(&at("tags: [work, c]\n"), &at("tags: [WORK, d]\n"), &chain(&[&base])), want);
    }

    #[test]
    fn a_comment_added_in_a_key_is_never_dropped() {
        let at = |key: &str| format!("---\nid: 1\n{key}---\nbody\n");
        let cases = [
            // x's value is the base's, so y's text would be taken over x's.
            ("tags:\n  - a\n", "tags:\n  # keep sorted\n  - a\n", "tags: [a, b]\n"),
            // Both sides change the set, so it would be rebuilt.
            ("tags:\n  - a\n", "tags:\n  # keep sorted\n  - a\n  - c\n", "tags: [a, b]\n"),
            // The other side changes the value.
            ("title: Foo\n", "title: Foo # working title\n", "title: Bar\n"),
            // The same value both ways, and the byte-smaller text has no comment.
            ("title: Foo\nn: 1\n", "title: Foo # working title\nn: 1\n", "title: Foo\nn: 2\n"),
        ];
        for (base, x, y) in cases {
            let (base, x, y) = (at(base), at(x), at(y));
            for (x, y) in [(&x, &y), (&y, &x)] {
                let c = note_conflict(x, y, &chain(&[&base]));
                assert!(matches!(&c.regions[0], Choice { .. }), "{x:?} and {y:?}: {c:?}");
            }
        }
        // A `#` inside a quoted value is no comment.
        let (base, x) = (at("title: \"Issue #42\"\nn: 1\n"), at("title: \"Issue #42\"\nn: 2\n"));
        let y = at("title: \"Issue #43\"\nn: 1\n");
        assert_eq!(merged(&x, &y, &chain(&[&base])), at("title: \"Issue #43\"\nn: 2\n"));
    }

    #[test]
    fn a_comment_one_side_removed_merges_cleanly() {
        let at = |key: &str| format!("---\nid: 1\n{key}---\nbody\n");
        let base = at("title: Foo # working title\nn: 1\n");
        let x = at("title: Foo # working title\nn: 2\n");
        // y's property editor dropped the comment: a deletion, which the merge may honor.
        let y = at("title: Foo\nn: 1\n");
        assert_eq!(merged(&x, &y, &chain(&[&base])), at("title: Foo\nn: 2\n"));
    }

    #[test]
    fn attachments_and_pins_merge_as_sets() {
        let at = |files: &[&str], pins: &str| {
            let list: String = files.iter().map(|f| format!("  - {{file: n.assets/{f}.png}}\n")).collect();
            format!("---\nid: 1\nattachments:\n{list}notrino_pins: {pins}\n---\nbody\n")
        };
        let base = at(&["a"], "[notrino://day/2026-11-20]");
        let x = at(&["a", "c"], "[notrino://day/2026-11-20, notrino://tag/work]");
        // y drops the day pin and pins a project instead.
        let y = at(&["b", "a"], "[notrino://project/q3]");
        let want = at(&["a", "b", "c"], "[notrino://project/q3, notrino://tag/work]");
        assert_eq!(merged(&x, &y, &chain(&[&base])), want);
    }

    #[test]
    fn a_key_changed_both_ways_is_a_choice() {
        let base = chain(&["---\nid: 1\ntitle: O\n---\nbody\n"]);
        let (x, y) = ("---\nid: 1\ntitle: A\n---\nbody\n", "---\nid: 1\ntitle: B\n---\nbody\n");
        let c = note_conflict(x, y, &base);
        let fm = |title: &str| s(&["---", "id: 1", title, "---"]);
        assert_eq!(c.regions, vec![Choice { x: fm("title: A"), y: fm("title: B") }, Same(s(&["body"]))]);
        assert_eq!(c.assemble(&[Pick::X]).as_deref(), Some(x));
        // Without a base, too.
        assert_eq!(note_conflict(x, y, &[]).regions[0], Choice { x: fm("title: A"), y: fm("title: B") });
        // A key removed on one side and changed on the other.
        let c = note_conflict(x, "---\nid: 1\n---\nbody\n", &base);
        assert_eq!(c.regions[0], Choice { x: fm("title: A"), y: s(&["---", "id: 1", "---"]) });
    }

    #[test]
    fn unknown_keys_are_kept() {
        let base = "---\nid: 1\ncustom: {x: 1}\n---\na\n";
        let x = "---\nid: 1\ncustom: {x: 2}\nzeta: z\n---\na\n";
        let y = "---\nid: 1\nalpha: a\ncustom: {x: 1}\n---\na\n";
        // The base's order, then the keys it lacks in byte order.
        assert_eq!(merged(x, y, &chain(&[base])), "---\nid: 1\ncustom: {x: 2}\nalpha: a\nzeta: z\n---\na\n");
        // Without a base, keys on one side are kept: the byte-smaller side's order, then the rest in byte order.
        let (x, y) = ("---\nid: 1\nb_only: 1\n---\na\n", "---\nid: 1\na_only: 2\n---\na\n");
        assert_eq!(merged(x, y, &[]), "---\nid: 1\na_only: 2\nb_only: 1\n---\na\n");
    }

    #[test]
    fn a_base_is_chosen_from_a_chain_of_five() {
        let v = |body: &str| format!("---\nid: 1\n---\n{body}");
        let texts =
            ["one\n", "one\ntwo\n", "one\ntwo\nthree\n", "one\ntwo\nthree\nfour\n", "one\ntwo\nthree\nfour\nfive\n"];
        let versions: Vec<String> = texts.iter().map(|b| v(b)).collect();
        let x = v("ONE\ntwo\nthree\n");
        let y = v("one\ntwo\nthree\n\n*+ 2026-11-23 10:42*\nmore\n");
        // Newest first, as the history lists them, plus x itself seen earliest: a candidate equal to a side doesn't
        // count.
        let mut candidates: Vec<Candidate> = chain(&versions.iter().map(String::as_str).collect::<Vec<_>>());
        candidates.reverse();
        candidates.push(Candidate { text: x.clone(), seen_ms: 0 });
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.seen_ms), Some(3));
        assert_eq!(merged(&x, &y, &candidates), v("ONE\ntwo\nthree\n\n*+ 2026-11-23 10:42*\nmore\n"));
    }

    #[test]
    fn an_outside_edit_in_the_chain() {
        let v = |updated: &str, body: &str| format!("---\nid: 1\nupdated: {updated}\n---\n{body}");
        let older = v("2026-11-20T09:00:00+01:00", "one\nthree\n");
        let shared = v("2026-11-21T09:00:00+01:00", "one\ntwo\nthree\n");
        // Obsidian on the phone adds a line and leaves the front matter alone; the phone then appends.
        let outside = v("2026-11-21T09:00:00+01:00", "one\ntwo\nmiddle\nthree\n");
        let y = v("2026-11-21T09:00:00+01:00", "one\ntwo\nmiddle\nthree\n\n*+ 2026-11-23 10:42*\nmore\n");
        let x = v("2026-11-23T10:00:00+01:00", "ONE\ntwo\nthree\n");
        // The outside edit scores the same as the shared version: the tie goes to the older.
        let candidates = chain(&[&older, &shared, &outside]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(shared.as_str()));
        let want = v("2026-11-23T10:00:00+01:00", "ONE\ntwo\nmiddle\nthree\n\n*+ 2026-11-23 10:42*\nmore\n");
        assert_eq!(merged(&x, &y, &candidates), want);
    }

    #[test]
    fn the_guard_keeps_a_line_only_this_computer_ever_had() {
        let fm = "---\nid: 01JD5ZK3W8Q2V7N4R6T9X1Y3Z5\n---\n";
        let first = format!("{fm}a\nmine\nz");
        let (x, y) = (format!("{fm}a\nother\nz"), format!("{fm}a\nmine\nz\nmore"));
        let (candidates, shared) = (chain(&[&first]), set(&[]));
        for (x, y, written) in [(&x, &y, Written { x: false, y: true }), (&y, &x, Written { x: true, y: false })] {
            let c = conflicted(merge_note(&Inputs { x, y, candidates: &candidates, written, shared: &shared }));
            let lines: Vec<String> = c
                .regions
                .iter()
                .flat_map(|r| match r {
                    Same(l) => l.clone(),
                    Choice { x, y } => [x.as_slice(), y].concat(),
                })
                .collect();
            for line in ["mine", "other", "more"] {
                assert!(lines.iter().any(|l| l == line), "{line} is missing: {c:?}");
            }
            assert_eq!(c.choices(), 1, "{c:?}");
        }
    }

    #[test]
    fn this_computers_edit_that_became_the_copy_is_kept() {
        let v = |updated: &str, body: &str| format!("---\nid: 1\nupdated: {updated}\n---\n{body}");
        let s = v("2026-11-23T09:00:00+01:00", "Groceries\n");
        let x = v("2026-11-23T10:47:00+01:00", "Groceries\n\n*+ 2026-11-23 10:47*\nfrom the other device\n");
        let y = v("2026-11-23T10:42:00+01:00", "Groceries\n\n*+ 2026-11-23 10:42*\nfrom here\n");
        let shared = set(&["---", "id: 1", "updated: 2026-11-23T09:00:00+01:00", "Groceries"]);
        let text = note_both_ways(&x, &y, &chain(&[&s]), Written { x: false, y: true }, &shared);
        let both = "Groceries\n\n*+ 2026-11-23 10:42*\nfrom here\n\n*+ 2026-11-23 10:47*\nfrom the other device\n";
        assert_eq!(text, v("2026-11-23T10:47:00+01:00", both));
    }

    #[test]
    fn a_crlf_note_and_an_lf_copy_merge_without_doubling() {
        let s = "---\nid: 1\n---\nshared\n";
        let x = "---\r\nid: 1\r\n---\r\nshared\r\n\r\n*+ 2026-11-23 10:47*\r\nfrom x\r\n";
        let y = "---\nid: 1\n---\nshared\n\n*+ 2026-11-23 10:42*\nfrom y\n";
        let want = "---\r\nid: 1\r\n---\r\nshared\r\n\r\n*+ 2026-11-23 10:42*\r\nfrom y\r\n\r\n\
                    *+ 2026-11-23 10:47*\r\nfrom x\r\n";
        let (shared, candidates) = (set(&[]), chain(&[s]));
        let written = Written::default();
        let xy = merge_note(&Inputs { x, y, candidates: &candidates, written, shared: &shared });
        assert_eq!(xy, Merged::Clean(want.into()));
        // The other way round, the LF copy's endings lead.
        let yx = merge_note(&Inputs { x: y, y: x, candidates: &candidates, written, shared: &shared });
        assert_eq!(yx, Merged::Clean(want.replace("\r\n", "\n")));
    }

    #[test]
    fn front_matter_that_doesnt_parse_merges_as_text() {
        let base = "---\ntags: [a\n---\nbody\n";
        let (x, y) = (base.replace("body", "from x\nbody"), format!("{base}from y\n"));
        assert_eq!(merged(&x, &y, &chain(&[base])), "---\ntags: [a\n---\nfrom x\nbody\nfrom y\n");
    }

    #[test]
    fn front_matter_that_doesnt_split_into_keys_waits_for_a_choice() {
        // `tags` is the string "a, b: c": its second line looks like a key of its own, so its text can't be moved.
        let base = "---\ntags: \"a,\nb: c\"\nn: 1\n---\nbody\n";
        let x = "---\ntags: \"a,\nb: c\"\nn: 1\np: 1\n---\nbody\n";
        let y = "---\ntags: \"a,\nb: c\"\nn: 1\nq: 2\n---\nbody\n";
        let c = note_conflict(x, y, &chain(&[base]));
        assert!(matches!(&c.regions[0], Choice { .. }), "{c:?}");
        assert_eq!(c.assemble(&[Pick::Y]).as_deref(), Some(y));
        // A comment between keys belongs to no key, so writing the keys alone would lose it.
        let (base, x, y) = ("---\nn: 1\n---\nbody\n", "---\nn: 1\n# why\np: 1\n---\nbody\n", "---\nn: 2\n---\nbody\n");
        assert!(matches!(&note_conflict(x, y, &chain(&[base])).regions[0], Choice { .. }));
        assert_eq!(merged("---\nn: 1\np: 1\n---\nbody\n", y, &chain(&[base])), "---\nn: 2\np: 1\n---\nbody\n");
    }

    /// The lines of a conflict's regions, both sides of each choice.
    fn region_lines(c: &Conflict) -> Vec<String> {
        c.regions
            .iter()
            .flat_map(|r| match r {
                Same(l) => l.clone(),
                Choice { x, y } => [x.as_slice(), y].concat(),
            })
            .collect()
    }

    /// When both sides changed the same line, a newer candidate carrying one side's edit scores closer than the shared
    /// version and wins as the base; against it the other side's edit looks like an edit of that line. The older
    /// candidate never had the line it would drop, so the merge asks, and every line stays.
    #[test]
    fn a_base_carrying_one_sides_edit_is_checked_against_an_older_one() {
        let s = "one\ntwo\nthree\n";
        let x_old = "one\ntwo from there\nthree\n";
        let (x, y) = ("one\ntwo from there\nthree\nfour\n", "one\ntwo from here\nthree\n");
        let candidates = chain(&[s, x_old]);
        assert_eq!(choose_base(x, y, &candidates).map(|c| c.text.as_str()), Some(x_old), "the newer scores closer");
        for (x, y) in [(x, y), (y, x)] {
            let c = note_conflict(x, y, &candidates);
            let lines = region_lines(&c);
            for line in ["two from there", "two from here", "four"] {
                assert!(lines.iter().any(|l| l == line), "{line} is missing: {c:?}");
            }
        }
    }

    /// A line the base and x have, which y deleted, is dropped only when the older candidate had it too: one it never
    /// had may be x's recent edit, carried by the base.
    #[test]
    fn a_recent_line_the_other_side_deleted_asks() {
        let (older, base) = ("a\nc\n", "a\ne\nc\nd\n");
        let (x, y) = ("a\ne\nc\nd\nmore\n", "a\nc\nd\nfrom y\n");
        let candidates = chain(&[older, base]);
        assert_eq!(choose_base(x, y, &candidates).map(|c| c.text.as_str()), Some(base));
        for (x, y) in [(x, y), (y, x)] {
            let c = note_conflict(x, y, &candidates);
            assert!(c.regions.iter().any(|r| matches!(r, Choice { x, y } if [x, y].contains(&&vec!["e".to_string()]))), "{c:?}");
            let lines = region_lines(&c);
            for line in ["e", "more", "from y"] {
                assert!(lines.iter().any(|l| l == line), "{line} is missing: {c:?}");
            }
        }
    }

    #[test]
    fn an_old_line_the_other_side_deleted_merges() {
        let (older, base) = ("a\ne\nc\n", "a\ne\nc\nd\n");
        let (x, y) = ("a\ne\nc\nd\nmore\n", "a\nc\nfrom y\nd\n");
        let candidates = chain(&[older, base]);
        assert_eq!(choose_base(x, y, &candidates).map(|c| c.text.as_str()), Some(base));
        assert_eq!(merged(x, y, &candidates), "a\nc\nfrom y\nd\nmore\n");
    }

    /// A key's change over the base's value is taken only when the older candidate had that value too: here the base
    /// carries x's title, and y changed the older title, so the front matter waits for a choice.
    #[test]
    fn a_title_the_base_carries_from_one_side_is_unsettled() {
        let v = |title: &str, body: &str| format!("---\nid: 1\ntitle: {title}\n---\n{body}");
        let (older, base) = (v("T0", "one\n"), v("T1", "one\n"));
        let (x, y) = (v("T1", "one\ntwo\n"), v("T2", "one\n"));
        let candidates = chain(&[&older, &base]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(base.as_str()));
        for (x, y) in [(&x, &y), (&y, &x)] {
            let c = note_conflict(x, y, &candidates);
            let Choice { x: hx, y: hy } = &c.regions[0] else { panic!("the front matter is settled: {c:?}") };
            let titles: Vec<&String> = hx.iter().chain(hy).filter(|l| l.starts_with("title:")).collect();
            assert_eq!(titles.len(), 2, "{c:?}");
            assert!(["title: T1", "title: T2"].iter().all(|t| titles.iter().any(|l| l == t)), "{c:?}");
        }
        // Without the older candidate, y's change is taken.
        assert_eq!(merged(&x, &y, &chain(&[&base])), v("T2", "one\ntwo\n"));
    }

    /// A set's item the base holds is removed only when the older candidate had it too, whether one side or both
    /// changed the set.
    #[test]
    fn a_tag_the_base_carries_from_one_side_is_unsettled() {
        let v = |tags: &str, body: &str| format!("---\nid: 1\ntags: {tags}\n---\n{body}");
        let unsettled = |x: &str, y: &str, candidates: &[Candidate]| {
            let c = note_conflict(x, y, candidates);
            assert!(matches!(&c.regions[0], Choice { .. }), "the front matter is settled: {c:?}");
        };
        // x added `b`, which the base carries; y changed the older tags.
        let (older, base) = (v("[a]", "one\n"), v("[a, b]", "one\n"));
        let (x, y) = (v("[a, b]", "one\ntwo\n"), v("[a, c]", "one\n"));
        let candidates = chain(&[&older, &base]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(base.as_str()));
        unsettled(&x, &y, &candidates);
        unsettled(&y, &x, &candidates);
        // Both changed the set: the base's `b` would go with y's change.
        let (older, base) = (v("[a]", "one\n"), v("[a, b]", "one\nshared\n"));
        let (x, y) = (v("[a, b, d]", "one\nshared\n"), v("[a, c]", "one\nshared\n"));
        let candidates = chain(&[&older, &base]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(base.as_str()));
        unsettled(&x, &y, &candidates);
        // A tag the older candidate had is y's to remove.
        let (older, base) = (v("[a, b]", "one\n"), v("[a, b, c]", "one\n"));
        let (x, y) = (v("[a, b, c]", "one\ntwo\n"), v("[a, c]", "one\n"));
        assert_eq!(merged(&x, &y, &chain(&[&older, &base])), v("[a, c]", "one\ntwo\n"));
    }

    /// A base older than the version both sides started from (here the note's first version, `l1` alone) makes each
    /// side's edit read as a block inserted after it, and the two blocks share most of their lines. Combining them
    /// would write those lines twice: the merge asks instead, every line of both sides in its regions, each shared line
    /// once. Without a base, the same.
    #[test]
    fn a_stale_base_never_doubles_a_block() {
        let head = "---\nid: 01ARZ3NDEKTSV4RRFFQ69G5FAV\ncreated: 2026-11-01T10:00:00-08:00";
        let v = |updated: &str, body: &str| format!("{head}\nupdated: {updated}\n---\n{body}");
        let body = |l3: &str, l9: &str| format!("l1\nl2\n{l3}\nl4\nl5\nl6\nl7\nl8\n{l9}\nl10\n");
        let first = v("2026-11-01T10:00:00-08:00", "l1\n");
        let x = v("2026-11-23T10:47:00-08:00", &body("l3 THEIRS", "l9"));
        let y = v("2026-11-23T10:42:00-08:00", &body("l3", "l9 MINE"));
        let shared: HashSet<String> = [&first, &x].iter().flat_map(|t| t.lines().map(String::from)).collect();
        let written = Written { x: false, y: true };
        for (candidates, shared) in [(chain(&[&first]), shared), (Vec::new(), HashSet::new())] {
            let c = conflicted(merge_note(&Inputs { x: &x, y: &y, candidates: &candidates, written, shared: &shared }));
            let lines = region_lines(&c);
            for line in x.lines().chain(y.lines()).filter(|l| !l.starts_with("updated:")) {
                assert!(lines.iter().any(|l| l == line), "{line} is missing: {c:?}");
            }
            assert_eq!(lines.iter().filter(|l| *l == "l5").count(), 1, "a shared line twice: {c:?}");
        }
    }

    /// Against a base older than the version both sides started from (the note's first line alone), edits to two
    /// adjacent lines read as two blocks inserted after it, with middles that share no line. Neither is an append, so
    /// the merge asks rather than write both blocks. Without a base, the same.
    #[test]
    fn edits_to_adjacent_lines_against_a_stale_base_ask() {
        let (x, y) = ("l1\nl2\nl3 THEIRS\nl4\nl5\nl6\n", "l1\nl2\nl3\nl4 MINE\nl5\nl6\n");
        asks_for_each_side(Some("l1\n"), x, y);
        asks_for_each_side(None, x, y);
    }

    /// The same for edits to two paragraphs a blank line apart: the blank line is all their middles share.
    #[test]
    fn edits_to_two_paragraphs_against_a_stale_base_ask() {
        let (x, y) = ("title\n\nfirst para THEIRS\n\nsecond para\n", "title\n\nfirst para\n\nsecond para MINE\n");
        asks_for_each_side(Some("title\n"), x, y);
        asks_for_each_side(None, x, y);
    }

    /// Against the note's first version as the base, an entry another device fixed and the same entry with a new one
    /// appended after it read as two insertions after the entry's stamp, which their shared leading lines then hold.
    /// Under a base from the history (or none) that doesn't make them appends: the merge asks rather than keep the old
    /// line and the fix both.
    #[test]
    fn an_edit_to_the_last_entry_against_a_stale_base_asks() {
        let x = "title\n\n*+ 2026-11-20 09:00*\nbuy oat milk\n";
        let y = "title\n\n*+ 2026-11-20 09:00*\nbuy milk\n\n*+ 2026-11-23 10:42*\ncall mom\n";
        asks_for_each_side(Some("title\n"), x, y);
        asks_for_each_side(None, x, y);
    }

    /// The same for edits to two adjacent lines of one entry.
    #[test]
    fn edits_to_adjacent_lines_of_one_entry_against_a_stale_base_ask() {
        let entry = |a: &str, b: &str| format!("title\n\n*+ 2026-11-20 09:00*\n{a}\n{b}\n");
        let (x, y) = (entry("eggs X", "milk"), entry("eggs", "milk Y"));
        asks_for_each_side(Some("title\n"), &x, &y);
        asks_for_each_side(None, &x, &y);
    }

    /// Against a stale base, x deleted an entry that y kept and appended after: both start with a stamp, but they hold
    /// the same entry's stamp line, so putting both in would write that entry twice. The merge asks.
    #[test]
    fn stamped_insertions_that_share_a_stamp_line_ask() {
        let x = "T\n\n*+ 2026-11-20 09:00*\nA\n";
        let y = "T\n\n*+ 2026-11-19 09:00*\nOLD\n\n*+ 2026-11-20 09:00*\nA\n\n*+ 2026-11-23 10:42*\nC\n";
        asks_for_each_side(Some("T\n"), x, y);
    }

    /// Two appends made in the same minute start with the same stamp line, which their shared leading lines then hold.
    /// Under a base from the history (or none), that looks just like an edit to the latest entry against a stale base
    /// (`an_edit_to_the_last_entry_against_a_stale_base_asks`): the merge asks, whether or not they share a line. An
    /// exact base can't make one edit of them: there they go in, in byte order.
    #[test]
    fn same_minute_appends_ask() {
        let (x, y) = ("a\n\n*+ 2026-11-23 10:42*\nfrom x\n", "a\n\n*+ 2026-11-23 10:42*\nfrom y\n");
        for base in [Some("a\n"), None] {
            asks_for_each_side(base, x, y);
            asks_for_each_side(base, &format!("{x}ok\n"), &format!("{y}ok\n"));
        }
        let both = "a\n\n*+ 2026-11-23 10:42*\nfrom x\nfrom y\n";
        assert_eq!(merge_exact("a\n", x, y), Merged::Clean(both.into()));
        assert_eq!(merge_exact("a\n", y, x), Merged::Clean(both.into()));
        // Different stamps are two appends that keep all their lines, as before.
        let (x, y) = ("a\n\n*+ 2026-11-23 10:42*\nfrom x\nok\n", "a\n\n*+ 2026-11-23 10:47*\nfrom y\nok\n");
        let both = "a\n\n*+ 2026-11-23 10:42*\nfrom x\nok\n\n*+ 2026-11-23 10:47*\nfrom y\nok\n";
        assert_eq!(both_ways(Some("a\n"), x, y, None), both);
    }

    /// The base is the newest of a chain of versions that carry x's edit of `k` (`k2`), so x looks unchanged there and
    /// y's `k3` would replace it. The newest version older than the base carries `k2` too; the shared version before it
    /// doesn't. A drop is checked against each of the newest older versions: `k2` stays, and the merge asks.
    #[test]
    fn a_sibling_chain_never_drops_a_line() {
        let v = |body: &str| format!("---\nid: 1\nupdated: 2026-11-01T10:00:00-08:00\n---\n{body}");
        let (s, x00, x0) = (v("a\nk\nc\n"), v("a\nk2\nc\n"), v("a\nk2\nc\nz\n"));
        let (x, y) = (v("a\nk2\nc\nz\ne\n"), v("a\nk3\nc\nz\n"));
        let candidates = chain(&[&s, &x00, &x0]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(x0.as_str()));
        let shared: HashSet<String> = [&s, &x00, &x0, &x].iter().flat_map(|t| t.lines().map(String::from)).collect();
        for (x, y, written) in [(&x, &y, Written { x: false, y: true }), (&y, &x, Written { x: true, y: false })] {
            let c = conflicted(merge_note(&Inputs { x, y, candidates: &candidates, written, shared: &shared }));
            let lines = region_lines(&c);
            for line in ["k2", "k3", "e"] {
                assert!(lines.iter().any(|l| l == line), "{line} is missing: {c:?}");
            }
        }
    }

    /// The same chain for a key: the base and the newest older version carry x's title, the one before them the old
    /// title, so y's change asks; and for a tag x added, which y's set lacks.
    #[test]
    fn a_sibling_chain_never_drops_a_key_or_a_tag() {
        let v = |head: &str, body: &str| format!("---\nid: 1\n{head}---\n{body}");
        let (s, x00, x0) = (v("title: T0\n", "a\n"), v("title: T1\n", "a\n"), v("title: T1\n", "a\nz\n"));
        let (x, y) = (v("title: T1\n", "a\nz\ne\n"), v("title: T2\n", "a\nz\n"));
        let candidates = chain(&[&s, &x00, &x0]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(x0.as_str()));
        assert!(matches!(&note_conflict(&x, &y, &candidates).regions[0], Choice { .. }), "the title is settled");
        let (s, x00, x0) = (v("tags: [a]\n", "a\n"), v("tags: [a, b]\n", "a\n"), v("tags: [a, b]\n", "a\nz\n"));
        let (x, y) = (v("tags: [a, b]\n", "a\nz\ne\n"), v("tags: [a, c]\n", "a\nz\n"));
        let candidates = chain(&[&s, &x00, &x0]);
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(x0.as_str()));
        assert!(matches!(&note_conflict(&x, &y, &candidates).regions[0], Choice { .. }), "the tags are settled");
    }

    /// Side by side, the front matter merges as with no base: `updated` takes the later, tags join, and nothing is
    /// asked of it. A key changed both ways asks about the whole front matter, the one region whose sides can't both be
    /// kept (`is_head`).
    #[test]
    fn compare_note_merges_the_front_matter() {
        let v = |head: &str, body: &str| format!("---\nid: 1\n{head}---\n{body}");
        let x = v("updated: 2026-11-20T09:00:00-08:00\ntags: [a]\n", "same\nmine\n");
        let y = v("updated: 2026-11-23T10:42:05-08:00\ntags: [b]\n", "same\ntheirs\n");
        let c = compare_note(&x, &y);
        let head = s(&["---", "id: 1", "updated: 2026-11-23T10:42:05-08:00", "tags: [a, b]", "---", "same"]);
        assert_eq!(c.regions, vec![Same(head), Choice { x: s(&["mine"]), y: s(&["theirs"]) }]);
        assert!(!c.is_head(0) && !c.is_head(1));
        let c = compare_note(&v("title: A\n", "body\n"), &v("title: B\n", "body\n"));
        let fm = |title: &str| s(&["---", "id: 1", title, "---"]);
        assert_eq!(c.regions, vec![Choice { x: fm("title: A"), y: fm("title: B") }, Same(s(&["body"]))]);
        assert!(c.is_head(0) && !c.is_head(1));
        // A front matter that doesn't read: the whole texts, compared.
        let (x, y) = (v("title: A\n", "body\n"), v("title: [B\n", "body\n"));
        assert_eq!(compare_note(&x, &y), compare(&x, &y));
    }

    #[test]
    fn a_note_without_front_matter_merges_on_its_body() {
        let base = "# List\n\nmilk\n";
        let (x, y) = ("# List\n\nmilk\neggs\n", "# List\n\nbread\nmilk\n");
        assert_eq!(merged(x, y, &chain(&[base])), "# List\n\nbread\nmilk\neggs\n");
    }

    /// Phase 2's count (§6): choosing a base among 200 earlier versions diffs at most 20 of them in full.
    #[test]
    fn base_choice_diffs_at_most_20_in_full() {
        let body = |last: &str| format!("one\ntwo\nthree\n{last}\n");
        let (x, y) = (body("mine"), body("theirs"));
        let candidates: Vec<Candidate> = (0..200).map(|i| Candidate { text: body(&format!("version {i}")), seen_ms: i }).collect();
        FULL_DIFFS.with(|n| n.set(0));
        assert!(choose_base(&x, &y, &candidates).is_some());
        let diffs = FULL_DIFFS.with(|n| n.get());
        println!("count base_choice_diffs_at_most_20_in_full: {diffs} (candidates diffed in full)");
        assert!(diffs <= 20, "{diffs} candidates diffed in full");
    }

    #[test]
    fn the_prefilter_keeps_the_true_base() {
        let body = |last: &str| format!("one\ntwo\nthree\nfour\n{last}\n");
        let base = body("shared");
        let (x, y) = (format!("{base}mine\n"), format!("{base}theirs\n"));
        let mut candidates: Vec<Candidate> =
            (0..199).map(|i| Candidate { text: format!("noise {i}\nmore noise {i}\n"), seen_ms: i }).collect();
        candidates.push(Candidate { text: base.clone(), seen_ms: 150 });
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.text.as_str()), Some(base.as_str()));
    }

    #[test]
    fn a_diff_past_its_deadline_still_yields_a_base() {
        let body = |last: &str| format!("one\ntwo\nthree\n{last}\n");
        let (x, y) = (body("mine"), body("theirs"));
        let candidates = vec![Candidate { text: body("base"), seen_ms: 1 }];
        assert!(choose_base_within(&x, &y, &candidates, Duration::ZERO).is_some());
    }

    #[test]
    fn ties_still_go_to_the_older_candidate() {
        let body = |last: &str| format!("one\ntwo\nthree\n{last}\n");
        let (x, y) = (body("mine"), body("theirs"));
        let candidates = vec![
            Candidate { text: body("base"), seen_ms: 9 },
            Candidate { text: body("base"), seen_ms: 4 },
            Candidate { text: body("base"), seen_ms: 7 },
        ];
        assert_eq!(choose_base(&x, &y, &candidates).map(|c| c.seen_ms), Some(4));
    }

    #[test]
    fn merge_note_based_returns_the_base_it_used() {
        let v = |body: &str| format!("---\nid: 1\n---\n{body}");
        let base = v("one\ntwo\nthree\n");
        let (x, y) = (v("ONE\ntwo\nthree\n"), v("one\ntwo\nTHREE\n"));
        let candidates = chain(&[&base]);
        let inp = Inputs { x: &x, y: &y, candidates: &candidates, written: Written::default(), shared: &HashSet::new() };
        let (m, chosen) = merge_note_based(&inp);
        assert_eq!(chosen.map(|c| c.text.as_str()), Some(base.as_str()));
        assert_eq!(m, merge_note(&inp));
        assert!(matches!(m, Merged::Clean(_)));
        assert_eq!(merge_note_based(&Inputs { candidates: &[], ..inp }).1, None);
    }
}

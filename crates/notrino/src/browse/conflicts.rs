//! The Conflicts page's rows (spec "The Conflicts page"): the copies waiting for a choice, region by region; the
//! duplicates; and the automatic merges of the last 7 days. Pure: the loader reads what they're built from
//! (`ConflictsData`), and `ctl` draws them. A button's row key names what it acts on: a region's pick (`pick`), the
//! choice Save writes (`to_save`), a duplicate (`duplicate`) or a merge Undo can put back (`undoable`).

use std::collections::HashMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Local, NaiveDate, TimeZone};
use notrino_core::links::slash_path;
use notrino_core::merge::{Pick, Region};
use notrino_core::syncer::{Choice, CopyRef};

use super::loader::ConflictsData;
use super::model::{Row, RowKind};

/// The page's name, and its sidebar row's.
pub const CONFLICTS: &str = "Conflicts";

const KEY_CHOICES: &str = "section:choices";
const KEY_DUPLICATES: &str = "section:duplicates";
const KEY_MERGED: &str = "section:merged";

/// Region picks the page holds per copy: key `copy_key(&CopyRef)`, one entry per `Choice` region.
pub type Picks = HashMap<String, Vec<Option<Pick>>>;

/// How the page knows a copy (`Picks`, its rows' keys): a file by its path from the notes folder, iCloud's hidden
/// version `n` of a note as `<note path>#<n>`.
pub fn copy_key(c: &CopyRef) -> String {
    match c {
        CopyRef::File(p) => slash_path(p),
        CopyRef::Hidden { note, n } => format!("{}#{n}", slash_path(note)),
    }
}

/// A side's label: "This computer" when its text was written here, else "Another device", with when its file was
/// modified, if known.
pub fn side_label(here: bool, modified: Option<DateTime<FixedOffset>>, today: NaiveDate) -> String {
    let who = if here { "This computer" } else { "Another device" };
    match modified {
        Some(t) => format!("{who} · {}", time(&t, today)),
        None => who.into(),
    }
}

/// A time as the page shows it: `10:42` today, `Nov 21 10:47` on another day.
fn time<Tz: TimeZone>(t: &DateTime<Tz>, today: NaiveDate) -> String
where
    Tz::Offset: Display,
{
    t.format(if t.date_naive() == today { "%H:%M" } else { "%b %-d %H:%M" }).to_string()
}

/// The page's rows: under "Needs your choice", each copy waiting for one (`choice_rows`); under "Duplicates", each
/// duplicate, as `<title> · <note path> and <its file name>`; under "Merged automatically · last 7 days", each merge,
/// as `<title> · <time> · from another device`, dim once Undo can't put the note back. Keys: `c:<copy_key>…` for a
/// copy's rows, `d:<duplicate's path>`, `m:<merge id>`. A section with nothing in it is left out.
pub fn conflict_rows(d: &ConflictsData, picks: &Picks, today: NaiveDate) -> Vec<Row> {
    let mut rows = Vec::new();
    if !d.choices.is_empty() {
        rows.push(Row::new(RowKind::Section, KEY_CHOICES, "Needs your choice"));
        for (c, title) in &d.choices {
            let key = copy_key(&c.copy);
            let picked = picks.get(&key).map_or(&[][..], Vec::as_slice);
            rows.extend(choice_rows(c, &key, title, picked, today));
        }
    }
    if !d.duplicates.is_empty() {
        rows.push(Row::new(RowKind::Section, KEY_DUPLICATES, "Duplicates"));
        for (dup, note, title) in &d.duplicates {
            let name = dup.file_name().unwrap_or_default().to_string_lossy();
            let text = format!("{title} · {} and {name}", slash_path(note));
            rows.push(Row::new(RowKind::Duplicate, format!("d:{}", slash_path(dup)), text));
        }
    }
    if !d.merged.is_empty() {
        rows.push(Row::new(RowKind::Section, KEY_MERGED, "Merged automatically · last 7 days"));
        for (m, title) in &d.merged {
            let at = Local.timestamp_millis_opt(m.at_ms).single().map(|t| time(&t, today)).unwrap_or_default();
            let mut r = Row::new(RowKind::MergedItem, format!("m:{}", m.id), format!("{title} · {at} · from another device"));
            r.dim = !m.undoable;
            rows.push(r);
        }
    }
    rows
}

/// One copy's rows, `key` its `copy_key`: its note, titled, its sides' labels in `meta`, left then right, and its path
/// (Resolve… finds the note's row by it); its regions in order, by their index (`c:<key>:<i>`): lines both sides have,
/// collapsed to a count, and each choice with its left text and label, its right text and label, its pick (`picks`,
/// this copy's, one per choice), and whether it's the front matter's (`Conflict::is_head`: no Keep both); then Save
/// (`c:<key>:save`), dim until every choice is picked. The left side is the one written on this computer when only one
/// is, else X.
fn choice_rows(c: &Choice, key: &str, title: &str, picks: &[Option<Pick>], today: NaiveDate) -> Vec<Row> {
    let left_is_y = c.y_here && !c.x_here;
    let (x, y) = (side_label(c.x_here, c.x_modified, today), side_label(c.y_here, c.y_modified, today));
    let (left_label, right_label) = if left_is_y { (y, x) } else { (x, y) };
    let mut note = Row::new(RowKind::ConflictNote, format!("c:{key}"), title);
    note.meta = format!("{left_label}  ·  {right_label}");
    note.rel_path = Some(c.note.clone());
    let mut rows = vec![note];
    let mut choices = 0;
    let mut every = true;
    for (i, region) in c.conflict.regions.iter().enumerate() {
        let key = format!("c:{key}:{i}");
        rows.push(match region {
            Region::Same(lines) => {
                let n = lines.len();
                Row::new(RowKind::ConflictSame, key, format!("⋯ {n} {} the same ⋯", if n == 1 { "line" } else { "lines" }))
            }
            Region::Choice { x, y } => {
                let (left, right) = if left_is_y { (y, x) } else { (x, y) };
                let mut r = Row::new(RowKind::ConflictRegion, key, left.join("\n"));
                r.alt = right.join("\n");
                (r.meta, r.alt_meta) = (left_label.clone(), right_label.clone());
                r.pick = picks.get(choices).copied().flatten().map(|p| button(p, left_is_y));
                r.front_matter = c.conflict.is_head(i);
                every &= r.pick.is_some();
                choices += 1;
                r
            }
        });
    }
    let mut save = Row::new(RowKind::ConflictSave, format!("c:{key}:save"), "");
    save.dim = !every;
    rows.push(save);
    rows
}

/// The button a pick reads as: 0 "Keep this" (the left side), 1 "Keep other" (the right), 2 "Keep both".
fn button(p: Pick, left_is_y: bool) -> i32 {
    match (p, left_is_y) {
        (Pick::X, false) | (Pick::Y, true) => 0,
        (Pick::Y, false) | (Pick::X, true) => 1,
        (Pick::XThenY | Pick::YThenX, _) => 2,
    }
}

/// The pick a region's button makes (`button`'s inverse): 0 keeps the left side, 1 the right, 2 both, the left first.
fn pick_of(button: i32, left_is_y: bool) -> Option<Pick> {
    Some(match (button, left_is_y) {
        (0, false) | (1, true) => Pick::X,
        (1, false) | (0, true) => Pick::Y,
        (2, false) => Pick::XThenY,
        (2, true) => Pick::YThenX,
        _ => return None,
    })
}

/// The choice of the copy `copy` (its `copy_key`) as `d` lists it.
fn choice_of<'a>(d: &'a ConflictsData, copy: &str) -> Option<&'a Choice> {
    d.choices.iter().map(|(c, _)| c).find(|c| copy_key(&c.copy) == copy)
}

/// Picks `button` for the region row `key` in `picks`. False, and nothing picked, when `key` isn't a region to choose
/// in a copy `d` lists, or `button` isn't one: Keep both isn't, on the front matter's region (`Conflict::is_head`).
pub fn pick(d: &ConflictsData, picks: &mut Picks, key: &str, button: i32) -> bool {
    let Some((copy, i)) = key.strip_prefix("c:").and_then(|k| k.rsplit_once(':')) else { return false };
    let (Some(c), Ok(i)) = (choice_of(d, copy), i.parse::<usize>()) else { return false };
    let regions = &c.conflict.regions;
    if !matches!(regions.get(i), Some(Region::Choice { .. })) || (button == 2 && c.conflict.is_head(i)) {
        return false;
    }
    let Some(p) = pick_of(button, c.y_here && !c.x_here) else { return false };
    let n = c.conflict.choices();
    let picked = picks.entry(copy.to_owned()).or_default();
    if picked.len() != n {
        *picked = vec![None; n];
    }
    picked[regions[..i].iter().filter(|r| matches!(r, Region::Choice { .. })).count()] = Some(p);
    true
}

/// What the Save row `key` saves: its copy's choice as the page loaded it, and a pick for each of its regions; `None`
/// until every region is picked.
pub fn to_save(d: &ConflictsData, picks: &Picks, key: &str) -> Option<(Choice, Vec<Pick>)> {
    let copy = key.strip_prefix("c:")?.strip_suffix(":save")?;
    let c = choice_of(d, copy)?;
    let picked: Vec<Pick> = picks.get(copy)?.iter().copied().collect::<Option<_>>()?;
    (picked.len() == c.conflict.choices()).then(|| (c.clone(), picked))
}

/// The duplicate the row `key` names, and its note.
pub fn duplicate(d: &ConflictsData, key: &str) -> Option<(PathBuf, PathBuf)> {
    let dup = key.strip_prefix("d:")?;
    d.duplicates.iter().find(|(p, _, _)| slash_path(p) == dup).map(|(p, note, _)| (p.clone(), note.clone()))
}

/// The merge the row `key` names, and its note, while Undo can put the note back.
pub fn undoable(d: &ConflictsData, key: &str) -> Option<(i64, PathBuf)> {
    let id: i64 = key.strip_prefix("m:")?.parse().ok()?;
    d.merged.iter().map(|(m, _)| m).find(|m| m.id == id && m.undoable).map(|m| (m.id, m.note.clone()))
}

/// Keeps a copy's picks only while its choice is the one they were made on: `was` is what the page listed before a
/// reload, `now` what it lists after.
pub fn keep_picks(picks: &mut Picks, was: &ConflictsData, now: &ConflictsData) {
    picks.retain(|copy, _| choice_of(was, copy).is_some_and(|c| choice_of(now, copy) == Some(c)));
}

/// Drops the picks of each copy of `note` that `d` lists.
pub fn clear_picks(picks: &mut Picks, d: &ConflictsData, note: &Path) {
    for (c, _) in d.choices.iter().filter(|(c, _)| c.note == note) {
        picks.remove(&copy_key(&c.copy));
    }
}

#[cfg(test)]
mod tests {
    use notrino_core::merge::Conflict;
    use notrino_core::syncer::MergedItem;

    use super::*;
    use crate::browse::model::RowKind::{self, *};

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 23).unwrap()
    }

    /// `h:m` on November `day`, 2026, an hour east of UTC.
    fn at(day: u32, h: u32, m: u32) -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600).unwrap().with_ymd_and_hms(2026, 11, day, h, m, 0).unwrap()
    }

    fn same(n: usize) -> Region {
        Region::Same((0..n).map(|i| format!("line {i}")).collect())
    }

    fn differ(x: &str, y: &str) -> Region {
        Region::Choice { x: vec![x.into()], y: vec![y.into()] }
    }

    /// A choice on `Grocery list.md` with `regions`: X written here, at 10:42 today; Y on another device, at 10:47.
    fn choice(regions: Vec<Region>) -> Choice {
        Choice {
            note: PathBuf::from("Grocery list.md"),
            copy: CopyRef::File(PathBuf::from("Grocery list (notrino conflict 2026-11-23 104700).md")),
            conflict: Conflict { regions, crlf: false, final_newline: true },
            x_hash: "x".into(),
            y_hash: "y".into(),
            x_here: true,
            y_here: false,
            x_modified: Some(at(23, 10, 42)),
            y_modified: Some(at(23, 10, 47)),
        }
    }

    fn choices(c: Choice) -> ConflictsData {
        ConflictsData { choices: vec![(c, "Grocery list".into())], ..Default::default() }
    }

    fn dup() -> (PathBuf, PathBuf, String) {
        ("2026/11/02/Trip notes copy.md".into(), "2026/11/02/trip.md".into(), "Trip notes".into())
    }

    /// The merge `id` of `log.md`, "Daily log", at 10:47 on November `day` here.
    fn merge(id: i64, day: u32, undoable: bool) -> (MergedItem, String) {
        let at_ms = Local.with_ymd_and_hms(2026, 11, day, 10, 47, 0).unwrap().timestamp_millis();
        (MergedItem { id, note: "log.md".into(), at_ms, undoable }, "Daily log".into())
    }

    fn kinds(rows: &[Row]) -> Vec<RowKind> {
        rows.iter().map(|r| r.kind).collect()
    }

    fn titles(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|r| r.title.as_str()).collect()
    }

    fn save(rows: &[Row]) -> &Row {
        rows.iter().find(|r| r.kind == ConflictSave).unwrap()
    }

    #[test]
    fn rows_follow_the_sketch() {
        let c = choice(vec![same(12), differ("- eggs (dozen)", "- eggs ×12"), same(3)]);
        let k = copy_key(&c.copy);
        let d = ConflictsData { duplicates: vec![dup()], merged: vec![merge(7, 23, true)], ..choices(c) };
        let rows = conflict_rows(&d, &Picks::new(), today());
        let choice = [ConflictNote, ConflictSame, ConflictRegion, ConflictSame, ConflictSave];
        assert_eq!(kinds(&rows), [&[Section][..], &choice, &[Section, Duplicate, Section, MergedItem]].concat());
        let want = [
            "Needs your choice",
            "Grocery list",
            "⋯ 12 lines the same ⋯",
            "- eggs (dozen)",
            "⋯ 3 lines the same ⋯",
            "",
            "Duplicates",
            "Trip notes · 2026/11/02/trip.md and Trip notes copy.md",
            "Merged automatically · last 7 days",
            "Daily log · 10:47 · from another device",
        ];
        assert_eq!(titles(&rows), want);
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        let c = |s: &str| format!("c:{k}{s}");
        let want = [
            "section:choices".into(),
            c(""),
            c(":0"),
            c(":1"),
            c(":2"),
            c(":save"),
            "section:duplicates".into(),
            "d:2026/11/02/Trip notes copy.md".into(),
            "section:merged".into(),
            "m:7".to_owned(),
        ];
        assert_eq!(keys, want);
        let note = &rows[1];
        assert_eq!(note.meta, "This computer · 10:42  ·  Another device · 10:47");
        assert_eq!(note.rel_path, Some(PathBuf::from("Grocery list.md")), "Resolve… finds the note's first row by it");
        let region = &rows[3];
        assert_eq!((region.alt.as_str(), region.pick), ("- eggs ×12", None));
        assert_eq!((region.meta.as_str(), region.alt_meta.as_str()), ("This computer · 10:42", "Another device · 10:47"), "its boxes' labels");
        assert!(save(&rows).dim, "nothing is picked yet");
        assert!(!rows[9].dim, "Undo can put the note back");
    }

    #[test]
    fn save_is_selectable_only_when_every_region_is_picked() {
        let c = choice(vec![differ("a", "b"), same(2), differ("c", "d")]);
        let k = copy_key(&c.copy);
        let d = choices(c);
        let with = |picks: Vec<Option<Pick>>| conflict_rows(&d, &Picks::from([(k.clone(), picks)]), today());
        assert!(save(&conflict_rows(&d, &Picks::new(), today())).dim, "nothing picked");
        assert!(save(&with(vec![Some(Pick::X), None])).dim, "one region of two");
        let other = Picks::from([("another copy".to_owned(), vec![Some(Pick::X), Some(Pick::Y)])]);
        assert!(save(&conflict_rows(&d, &other, today())).dim, "another copy's picks");
        let rows = with(vec![Some(Pick::Y), Some(Pick::XThenY)]);
        assert!(!save(&rows).dim, "every region");
        let picks: Vec<Option<i32>> = rows.iter().filter(|r| r.kind == ConflictRegion).map(|r| r.pick).collect();
        assert_eq!(picks, [Some(1), Some(2)], "the right side, then both");
    }

    /// The left side is the one written on this computer when only one is; otherwise X. Its picks read the same way:
    /// 0 keeps the left side, 1 the right, 2 both.
    #[test]
    fn the_side_written_here_is_on_the_left() {
        let mut c = choice(vec![differ("mine", "theirs"), differ("x2", "y2"), differ("x3", "y3")]);
        (c.x_here, c.y_here) = (false, true);
        let k = copy_key(&c.copy);
        let picks = Picks::from([(k, vec![Some(Pick::Y), Some(Pick::X), Some(Pick::YThenX)])]);
        let rows = conflict_rows(&choices(c.clone()), &picks, today());
        assert_eq!(rows[1].meta, "This computer · 10:47  ·  Another device · 10:42");
        let regions: Vec<(&str, &str, Option<i32>)> =
            rows.iter().filter(|r| r.kind == ConflictRegion).map(|r| (r.title.as_str(), r.alt.as_str(), r.pick)).collect();
        assert_eq!(regions, [("theirs", "mine", Some(0)), ("y2", "x2", Some(1)), ("y3", "x3", Some(2))]);
        assert_eq!((rows[2].meta.as_str(), rows[2].alt_meta.as_str()), ("This computer · 10:47", "Another device · 10:42"));
        // Both written here, or neither: X is on the left.
        for here in [true, false] {
            (c.x_here, c.y_here) = (here, here);
            let rows = conflict_rows(&choices(c.clone()), &Picks::new(), today());
            assert_eq!((rows[2].title.as_str(), rows[2].alt.as_str()), ("mine", "theirs"));
        }
        assert_eq!(conflict_rows(&choices(c), &Picks::new(), today())[1].meta, "Another device · 10:42  ·  Another device · 10:47");
    }

    #[test]
    fn labels_say_this_computer_or_another_device() {
        assert_eq!(side_label(true, Some(at(23, 10, 42)), today()), "This computer · 10:42");
        assert_eq!(side_label(false, Some(at(21, 10, 47)), today()), "Another device · Nov 21 10:47");
        assert_eq!(side_label(false, None, today()), "Another device", "no time known");
    }

    #[test]
    fn one_line_the_same_says_line() {
        let rows = conflict_rows(&choices(choice(vec![same(1), differ("a", "b"), same(2)])), &Picks::new(), today());
        assert_eq!(titles(&rows)[2..5], ["⋯ 1 line the same ⋯", "a", "⋯ 2 lines the same ⋯"]);
    }

    #[test]
    fn empty_sections_are_left_out() {
        assert!(conflict_rows(&ConflictsData::default(), &Picks::new(), today()).is_empty());
        let only = |d: ConflictsData| kinds(&conflict_rows(&d, &Picks::new(), today()));
        assert_eq!(only(ConflictsData { duplicates: vec![dup()], ..Default::default() }), [Section, Duplicate]);
        let rows = conflict_rows(&ConflictsData { merged: vec![merge(3, 23, false)], ..Default::default() }, &Picks::new(), today());
        assert_eq!(titles(&rows), ["Merged automatically · last 7 days", "Daily log · 10:47 · from another device"]);
        assert!(rows[1].dim, "the note changed since: Undo is off");
        assert_eq!(only(choices(choice(vec![differ("a", "b")]))), [Section, ConflictNote, ConflictRegion, ConflictSave]);
    }

    #[test]
    fn a_merge_from_another_day_says_its_date() {
        let rows = conflict_rows(&ConflictsData { merged: vec![merge(4, 21, true)], ..Default::default() }, &Picks::new(), today());
        assert_eq!(rows[1].title, "Daily log · Nov 21 10:47 · from another device");
    }

    #[test]
    fn a_copy_key_names_the_file_or_the_version() {
        assert_eq!(copy_key(&CopyRef::File("a/n copy.md".into())), "a/n copy.md");
        assert_eq!(copy_key(&CopyRef::Hidden { note: "a/n.md".into(), n: 2 }), "a/n.md#2");
    }

    /// A region's buttons pick its side among the copy's regions to choose: 0 the left side, 1 the right, 2 both, left
    /// first. A row that isn't a region to choose, or a button that isn't one, picks nothing.
    #[test]
    fn a_button_picks_its_region_of_the_copy() {
        let mut c = choice(vec![differ("a", "b"), same(2), differ("c", "d")]);
        let k = copy_key(&c.copy);
        let d = choices(c.clone());
        let region = |i: usize| format!("c:{k}:{i}");
        let mut picks = Picks::new();
        assert!(pick(&d, &mut picks, &region(2), 1));
        assert_eq!(picks[&k], [None, Some(Pick::Y)], "the second region to choose; X is on the left");
        assert!(pick(&d, &mut picks, &region(0), 2));
        assert_eq!(picks[&k], [Some(Pick::XThenY), Some(Pick::Y)]);
        let before = picks.clone();
        for key in [region(1), region(3), format!("c:{k}:save"), format!("c:{k}"), "c:another copy:0".into(), "d:x.md".into()] {
            assert!(!pick(&d, &mut picks, &key, 0), "{key}");
        }
        assert!(!pick(&d, &mut picks, &region(0), 3), "no such button");
        assert_eq!(picks, before);
        // Y on the left: its buttons pick Y, X, and Y before X.
        (c.x_here, c.y_here) = (false, true);
        let d = choices(c);
        let mut picks = Picks::new();
        for (b, want) in [(0, Pick::Y), (1, Pick::X), (2, Pick::YThenX)] {
            assert!(pick(&d, &mut picks, &region(0), b));
            assert_eq!(picks[&k][0], Some(want), "button {b}");
        }
    }

    /// The front matter's region keeps one side: keeping both would write two front matters. Its row says so, and its
    /// "Keep both" picks nothing; the body's region below it keeps both as ever.
    #[test]
    fn keep_both_is_not_offered_on_front_matter() {
        let fm = |title: &str| vec!["---".to_string(), format!("title: {title}"), "---".into()];
        let c = choice(vec![Region::Choice { x: fm("A"), y: fm("B") }, differ("a", "b")]);
        let k = copy_key(&c.copy);
        let d = choices(c);
        let rows = conflict_rows(&d, &Picks::new(), today());
        let regions: Vec<bool> = rows.iter().filter(|r| r.kind == ConflictRegion).map(|r| r.front_matter).collect();
        assert_eq!(regions, [true, false]);
        let mut picks = Picks::new();
        assert!(!pick(&d, &mut picks, &format!("c:{k}:0"), 2), "no Keep both");
        assert!(picks.is_empty());
        assert!(pick(&d, &mut picks, &format!("c:{k}:0"), 1));
        assert!(pick(&d, &mut picks, &format!("c:{k}:1"), 2));
        assert_eq!(picks[&k], [Some(Pick::Y), Some(Pick::XThenY)]);
    }

    #[test]
    fn save_takes_the_choice_as_loaded_once_every_region_is_picked() {
        let c = choice(vec![differ("a", "b"), same(2), differ("c", "d")]);
        let k = copy_key(&c.copy);
        let d = choices(c.clone());
        let save = format!("c:{k}:save");
        let mut picks = Picks::new();
        assert_eq!(to_save(&d, &picks, &save), None, "nothing picked");
        pick(&d, &mut picks, &format!("c:{k}:0"), 0);
        assert_eq!(to_save(&d, &picks, &save), None, "one region of two");
        pick(&d, &mut picks, &format!("c:{k}:2"), 1);
        assert_eq!(to_save(&d, &picks, &save), Some((c, vec![Pick::X, Pick::Y])));
        assert_eq!(to_save(&d, &picks, &format!("c:{k}:0")), None, "a region's row");
        assert_eq!(to_save(&ConflictsData::default(), &picks, &save), None, "a copy no longer listed");
    }

    #[test]
    fn a_row_key_names_its_duplicate_or_its_merge() {
        let d = ConflictsData { duplicates: vec![dup()], merged: vec![merge(7, 23, true), merge(8, 23, false)], ..Default::default() };
        let (dup, note) = (PathBuf::from("2026/11/02/Trip notes copy.md"), PathBuf::from("2026/11/02/trip.md"));
        assert_eq!(duplicate(&d, "d:2026/11/02/Trip notes copy.md"), Some((dup, note)));
        assert_eq!(duplicate(&d, "d:2026/11/02/trip.md"), None, "the note isn't the duplicate");
        assert_eq!(undoable(&d, "m:7"), Some((7, PathBuf::from("log.md"))));
        assert_eq!(undoable(&d, "m:8"), None, "the note changed since");
        assert_eq!(undoable(&d, "m:9"), None, "no such merge");
    }

    #[test]
    fn picks_hold_only_for_the_choice_they_were_made_on() {
        let c = choice(vec![differ("a", "b")]);
        let k = copy_key(&c.copy);
        let was = choices(c.clone());
        let picked = Picks::from([(k, vec![Some(Pick::X)])]);
        let mut picks = picked.clone();
        keep_picks(&mut picks, &was, &was.clone());
        assert_eq!(picks, picked, "the same choice");
        let again = Choice { x_hash: "x2".into(), ..c };
        keep_picks(&mut picks, &was, &choices(again));
        assert!(picks.is_empty(), "made again from other bytes");
        let mut picks = picked.clone();
        keep_picks(&mut picks, &was, &ConflictsData::default());
        assert!(picks.is_empty(), "no longer listed");
        let mut picks = picked.clone();
        clear_picks(&mut picks, &was, Path::new("elsewhere.md"));
        assert_eq!(picks, picked, "another note's");
        clear_picks(&mut picks, &was, Path::new("Grocery list.md"));
        assert!(picks.is_empty());
    }
}

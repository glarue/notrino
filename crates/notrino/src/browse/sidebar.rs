//! The browse window's sidebar rows: Today, then the sections the index has something for (spec §6: empty sections
//! are hidden), Projects first, then Conflicts and Recently Deleted when something waits there, then the health line.
//! Pure: `ctl` draws them, with the month heat map between Today and the sections.

use super::conflicts::CONFLICTS;
use super::deleted::RECENTLY_DELETED;
use super::loader::SidebarData;
use super::nav::Page;

/// Tags listed before "Show all".
pub const TOP_TAGS: usize = 8;
/// Apps listed before "Show all".
pub const TOP_APPS: usize = 8;
/// Suggestions listed before "+N more" (spec §6).
pub const SUGGESTION_ROWS: usize = 2;

/// The Projects section's note when Screen Recording isn't granted (spec §9): a click opens the setting.
const TITLES_DENIED: &str = "Projects need window titles · allow Screen Recording in System Settings";

/// A sidebar row's kind, as `BSideRow.kind` carries it.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideKind {
    Today = 0,
    Head = 1,
    Tag = 2,
    App = 3,
    ShowAll = 4,
    Health = 5,
    Project = 6,
    Suggestion = 7,
    /// Projects' note when window titles aren't allowed (`TITLES_DENIED`).
    Note = 8,
    /// The Conflicts page, with how many choices and duplicates wait there.
    Conflicts = 9,
    /// Recently Deleted, with how many notes wait there.
    Deleted = 10,
    /// The Untagged page, with how many notes have no tag; the first row of Tags.
    Untagged = 11,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SideRow {
    pub kind: SideKind,
    pub label: String,
    pub count: String,
    /// What a click opens; `None` for a head, "Show all", the health line and Projects' note.
    pub page: Option<Page>,
    /// The row is the page on show.
    pub current: bool,
}

/// The rail's buttons, by the code `rail-clicked` sends.
pub mod rail {
    pub const TODAY: i32 = 0;
    pub const CALENDAR: i32 = 1;
    pub const PROJECTS: i32 = 2;
    pub const TAGS: i32 = 3;
    pub const APPS: i32 = 4;
}

/// The rows beside `current`: Today; Projects (`project_rows`); Untagged, first of the tags while a note has no tag, and
/// the tags, most used first, `TOP_TAGS` of them and "Show all" unless `all_tags`; the apps the same way; Conflicts, when a choice or a duplicate waits; Recently
/// Deleted, when a note waits there; and the health line, last, when there is one. A section with nothing in it is left
/// out.
pub fn side_rows(d: &SidebarData, current: &Page, all_tags: bool, all_apps: bool, all_suggestions: bool) -> Vec<SideRow> {
    let row = |kind, label: String, count: String, page: Option<Page>| SideRow {
        current: page.as_ref() == Some(current),
        kind,
        label,
        count,
        page,
    };
    let mut rows = vec![row(SideKind::Today, "Today".into(), String::new(), Some(Page::Today))];
    rows.extend(project_rows(d, all_suggestions, &row));
    let mut section = |head: &str, items: Vec<SideRow>, top: usize, all: bool| {
        if items.is_empty() {
            return;
        }
        let more = !all && items.len() > top;
        rows.push(row(SideKind::Head, head.into(), String::new(), None));
        rows.extend(items.into_iter().take(if all { usize::MAX } else { top }));
        if more {
            rows.push(row(SideKind::ShowAll, "Show all".into(), String::new(), None));
        }
    };
    let lead = (d.untagged > 0).then(|| row(SideKind::Untagged, "Untagged".into(), d.untagged.to_string(), Some(Page::Untagged)));
    let tags = d.tags.iter().map(|t| {
        let page = Some(Page::Tag(t.key.clone()));
        row(SideKind::Tag, format!("#{}", t.display), t.count.to_string(), page)
    });
    let top = TOP_TAGS + usize::from(lead.is_some());
    section("Tags", lead.into_iter().chain(tags).collect(), top, all_tags);
    let apps = d.apps.iter().map(|a| {
        let page = Some(Page::App(a.key.clone()));
        row(SideKind::App, a.display.clone(), a.count.to_string(), page)
    });
    section("Apps", apps.collect(), TOP_APPS, all_apps);
    if d.conflicts > 0 {
        rows.push(row(SideKind::Conflicts, CONFLICTS.into(), d.conflicts.to_string(), Some(Page::Conflicts)));
    }
    if d.deleted > 0 {
        rows.push(row(SideKind::Deleted, RECENTLY_DELETED.into(), d.deleted.to_string(), Some(Page::Deleted)));
    }
    if let Some(line) = &d.health {
        rows.push(row(SideKind::Health, line.clone(), String::new(), None));
    }
    rows
}

/// The Projects section, shown when there is a project, a suggestion, or no Screen Recording: its head; each project
/// (its name, its page's count); then `SUGGESTION_ROWS` suggestions and "+N more" (all of them when `all_suggestions`),
/// or without Screen Recording, in their place, the note that says why.
fn project_rows(
    d: &SidebarData,
    all_suggestions: bool,
    row: &dyn Fn(SideKind, String, String, Option<Page>) -> SideRow,
) -> Vec<SideRow> {
    if d.projects.is_empty() && d.suggestions.is_empty() && !d.titles_denied {
        return Vec::new();
    }
    let mut rows = vec![row(SideKind::Head, "Projects".into(), String::new(), None)];
    for (rule, count) in &d.projects {
        rows.push(row(SideKind::Project, rule.name.clone(), count.to_string(), Some(Page::Project(rule.slug.clone()))));
    }
    if d.titles_denied {
        rows.push(row(SideKind::Note, TITLES_DENIED.into(), String::new(), None));
        return rows;
    }
    let shown = if all_suggestions { d.suggestions.len() } else { SUGGESTION_ROWS.min(d.suggestions.len()) };
    for c in &d.suggestions[..shown] {
        let label = format!("{} · suggested · {} notes", c.name, c.notes);
        rows.push(row(SideKind::Suggestion, label, String::new(), Some(Page::Suggested(c.name.clone()))));
    }
    if shown < d.suggestions.len() {
        rows.push(row(SideKind::ShowAll, format!("+{} more", d.suggestions.len() - shown), String::new(), None));
    }
    rows
}

/// What `r` draws: the part of its label that elides when the sidebar is narrow, then the part drawn whole after it. A
/// suggestion keeps " · suggested · N notes" whole and elides its name; any other row elides all of its label.
pub fn label_parts(r: &SideRow) -> (&str, &str) {
    if let (SideKind::Suggestion, Some(Page::Suggested(name))) = (r.kind, &r.page) {
        if let Some(tail) = r.label.strip_prefix(name.as_str()) {
            return (name, tail);
        }
    }
    (&r.label, "")
}

/// The head of the section whose first row is one of `kinds` (Tag; App; Project, Suggestion or Note): the row just
/// above it.
pub fn section_head(rows: &[SideRow], kinds: &[SideKind]) -> Option<usize> {
    rows.iter().position(|r| kinds.contains(&r.kind)).and_then(|i| i.checked_sub(1))
}

#[cfg(test)]
mod tests {
    use notrino_core::index::AppCount;
    use notrino_core::projects::{Candidate, ProjectRule};

    use super::*;
    use crate::service::TagCountDto;

    fn tag(key: &str, count: u32) -> TagCountDto {
        TagCountDto { display: key.to_uppercase(), key: key.into(), count }
    }

    fn app(key: &str, count: u32) -> AppCount {
        AppCount { display: format!("App {key}"), key: key.into(), count }
    }

    fn rule(slug: &str, name: &str) -> ProjectRule {
        let bundles = vec!["com.apple.Terminal".into()];
        ProjectRule { slug: slug.into(), name: name.into(), matches: name.to_lowercase(), bundles, tag: None }
    }

    fn cand(name: &str, notes: u32) -> Candidate {
        Candidate { name: name.into(), bundles: vec!["com.apple.Terminal".into()], notes, days: 2, tag: None }
    }

    fn kinds(rows: &[SideRow]) -> Vec<SideKind> {
        rows.iter().map(|r| r.kind).collect()
    }

    fn today_row(current: bool) -> SideRow {
        SideRow { kind: SideKind::Today, label: "Today".into(), count: String::new(), page: Some(Page::Today), current }
    }

    #[test]
    fn empty_sections_are_hidden() {
        assert_eq!(side_rows(&SidebarData::default(), &Page::Today, false, false, false), [today_row(true)]);
        assert_eq!(side_rows(&SidebarData::default(), &Page::Tag("x".into()), true, true, true), [today_row(false)]);
    }

    #[test]
    fn the_top_eight_tags_then_show_all() {
        use SideKind::*;
        let d = SidebarData { tags: (0..11u32).map(|i| tag(&format!("t{i}"), 20 - i)).collect(), ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, Tag, Tag, Tag, Tag, Tag, Tag, Tag, Tag, ShowAll]);
        assert_eq!(rows[1], SideRow { kind: Head, label: "Tags".into(), count: String::new(), page: None, current: false });
        let t0 = SideRow { kind: Tag, label: "#T0".into(), count: "20".into(), page: Some(Page::Tag("t0".into())), current: false };
        assert_eq!(rows[2], t0);
        assert_eq!(rows[9].label, "#T7");
        assert_eq!((rows[10].label.as_str(), &rows[10].page), ("Show all", &None));
        let all = side_rows(&d, &Page::Today, true, false, false);
        assert_eq!(kinds(&all), [vec![Today, Head], vec![Tag; 11]].concat(), "all of them, and no Show all");
        // Apps the same way, after the tags; exactly eight needs no Show all.
        let d = SidebarData {
            tags: (0..8u32).map(|i| tag(&format!("t{i}"), 9)).collect(),
            apps: (0..9u32).map(|i| app(&format!("a{i}"), 9 - i)).collect(),
            ..Default::default()
        };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(kinds(&rows), [vec![Today, Head], vec![Tag; 8], vec![Head], vec![App; 8], vec![ShowAll]].concat());
        assert_eq!(rows[10].label, "Apps");
        let a0 = SideRow { kind: App, label: "App a0".into(), count: "9".into(), page: Some(Page::App("a0".into())), current: false };
        assert_eq!(rows[11], a0);
        assert_eq!(kinds(&side_rows(&d, &Page::Today, false, true, false))[11..], [App; 9]);
    }

    #[test]
    fn the_current_page_is_marked() {
        let d = SidebarData { tags: vec![tag("a", 2), tag("b", 1)], apps: vec![app("x", 1)], ..Default::default() };
        let marked = |page: Page| -> Vec<String> {
            side_rows(&d, &page, false, false, false).into_iter().filter(|r| r.current).map(|r| r.label).collect()
        };
        assert_eq!(marked(Page::Today), ["Today"]);
        assert_eq!(marked(Page::Tag("b".into())), ["#B"]);
        assert_eq!(marked(Page::App("x".into())), ["App x"]);
        assert!(marked(Page::Day(chrono::NaiveDate::from_ymd_opt(2026, 11, 5).unwrap())).is_empty());
        assert!(marked(Page::Search("a".into())).is_empty());
    }

    #[test]
    fn the_health_line_is_the_last_row_only_when_there_is_one() {
        let line = "Search isn't up to date · Nōtrino keeps retrying";
        let d = SidebarData { tags: vec![tag("a", 1)], apps: vec![app("x", 1)], health: Some(line.into()), ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        let health = SideRow { kind: SideKind::Health, label: line.into(), count: String::new(), page: None, current: false };
        assert_eq!(rows.last(), Some(&health));
        assert_eq!(rows.iter().filter(|r| r.kind == SideKind::Health).count(), 1);
        let none = SidebarData { health: None, ..d };
        assert!(side_rows(&none, &Page::Today, false, false, false).iter().all(|r| r.kind != SideKind::Health));
        let alone = SidebarData { health: Some(line.into()), ..Default::default() };
        assert_eq!(kinds(&side_rows(&alone, &Page::Today, false, false, false)), [SideKind::Today, SideKind::Health]);
    }

    #[test]
    fn the_conflicts_row_shows_only_with_something_to_do() {
        let line = "Search isn't up to date · Nōtrino keeps retrying";
        let d = SidebarData { apps: vec![app("x", 1)], health: Some(line.into()), ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert!(rows.iter().all(|r| r.kind != SideKind::Conflicts), "nothing to do");
        let d = SidebarData { conflicts: 2, ..d };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        let page = Some(Page::Conflicts);
        let row = SideRow { kind: SideKind::Conflicts, label: "Conflicts".into(), count: "2".into(), page, current: false };
        let at = rows.iter().position(|r| r.kind == SideKind::Health).unwrap();
        assert_eq!(rows[at - 1], row, "just before Health");
        assert_eq!(kinds(&rows), [SideKind::Today, SideKind::Head, SideKind::App, SideKind::Conflicts, SideKind::Health]);
        let rows = side_rows(&SidebarData { health: None, ..d }, &Page::Conflicts, false, false, false);
        assert_eq!(rows.last(), Some(&SideRow { current: true, ..row }), "last without Health, and marked on its page");
    }

    /// Recently Deleted's row shows only while a note waits there, with their count, after Conflicts (and before the
    /// health line); it opens `Page::Deleted`, and is marked on it.
    #[test]
    fn the_sidebar_row_shows_only_while_something_waits() {
        use SideKind::*;
        let line = "Search isn't up to date · Nōtrino keeps retrying";
        let d = SidebarData { apps: vec![app("x", 1)], conflicts: 1, health: Some(line.into()), ..Default::default() };
        assert!(side_rows(&d, &Page::Today, false, false, false).iter().all(|r| r.kind != Deleted), "nothing waits");
        let d = SidebarData { deleted: 2, ..d };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, App, Conflicts, Deleted, Health]);
        let row = SideRow { kind: Deleted, label: "Recently Deleted".into(), count: "2".into(), page: Some(Page::Deleted), current: false };
        assert_eq!(rows[4], row);
        let rows = side_rows(&SidebarData { conflicts: 0, health: None, ..d }, &Page::Deleted, false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, App, Deleted]);
        assert_eq!(rows.last(), Some(&SideRow { current: true, ..row }), "marked on its page");
    }

    #[test]
    fn untagged_is_the_first_row_of_tags_while_it_has_notes() {
        use SideKind::*;
        let d = SidebarData { tags: vec![tag("a", 3)], untagged: 4, ..Default::default() };
        let rows = side_rows(&d, &Page::Untagged, false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, Untagged, Tag]);
        assert_eq!(rows[2], SideRow { kind: Untagged, label: "Untagged".into(), count: "4".into(), page: Some(Page::Untagged), current: true });
        let only = SidebarData { untagged: 1, ..Default::default() };
        assert_eq!(kinds(&side_rows(&only, &Page::Today, false, false, false)), [Today, Head, Untagged], "no tags yet: still listed");
        let none = SidebarData { tags: (0..9u32).map(|i| tag(&format!("t{i}"), 9 - i)).collect(), ..Default::default() };
        let rows = side_rows(&none, &Page::Today, false, false, false);
        assert!(!kinds(&rows).contains(&Untagged), "none untagged: no row");
        let with = side_rows(&SidebarData { untagged: 2, ..none }, &Page::Today, false, false, false);
        assert_eq!(with.iter().filter(|r| r.kind == Tag).count(), TOP_TAGS, "not one of the top tags");
        assert_eq!(section_head(&with, &[Untagged, Tag]), Some(1));
    }

    #[test]
    fn a_section_head_is_found_by_its_rows() {
        let d = SidebarData { tags: vec![tag("a", 1)], apps: vec![app("x", 1), app("y", 1)], ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(section_head(&rows, &[SideKind::Tag]), Some(1));
        assert_eq!(section_head(&rows, &[SideKind::App]), Some(3));
        let rows = side_rows(&SidebarData { tags: vec![], ..d }, &Page::Today, false, false, false);
        assert_eq!(section_head(&rows, &[SideKind::Tag]), None);
        assert_eq!(section_head(&rows, &[SideKind::App]), Some(1));
        // Rows with no head above their first: none, not an underflow.
        let headless = [SideRow { kind: SideKind::Tag, label: "#a".into(), count: "1".into(), page: None, current: false }];
        assert_eq!(section_head(&headless, &[SideKind::Tag]), None);
        // Projects' first row is a project, a suggestion or the note, whichever comes first.
        let projects = [SideKind::Project, SideKind::Suggestion, SideKind::Note];
        let d = SidebarData { suggestions: vec![cand("dotfiles", 6)], tags: vec![tag("a", 1)], ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!((section_head(&rows, &projects), section_head(&rows, &[SideKind::Tag])), (Some(1), Some(3)));
        let rows = side_rows(&SidebarData { titles_denied: true, ..d }, &Page::Today, false, false, false);
        assert_eq!((section_head(&rows, &projects), section_head(&rows, &[SideKind::Tag])), (Some(1), Some(3)));
    }

    /// Spec §6: the confirmed projects with their counts, then at most two suggestions and "+N more"; the section comes
    /// before the tags. "+N more" lists them all.
    #[test]
    fn projects_then_two_suggestions_then_more() {
        use SideKind::*;
        let d = SidebarData {
            projects: vec![(rule("note-app", "Note App"), 7)],
            suggestions: ["dotfiles", "okapi", "zebra", "yak", "gnu"].iter().map(|n| cand(n, 6)).collect(),
            tags: vec![tag("a", 1)],
            ..Default::default()
        };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, Project, Suggestion, Suggestion, ShowAll, Head, Tag]);
        assert_eq!(rows[1], SideRow { kind: Head, label: "Projects".into(), count: String::new(), page: None, current: false });
        let page = Some(Page::Project("note-app".into()));
        assert_eq!(rows[2], SideRow { kind: Project, label: "Note App".into(), count: "7".into(), page, current: false });
        let suggested = |name: &str| Some(Page::Suggested(name.into()));
        assert_eq!((&rows[3].page, &rows[4].page), (&suggested("dotfiles"), &suggested("okapi")));
        assert_eq!(rows[5], SideRow { kind: ShowAll, label: "+3 more".into(), count: String::new(), page: None, current: false });
        assert_eq!(rows[6].label, "Tags");
        let all = side_rows(&d, &Page::Today, false, false, true);
        assert_eq!(kinds(&all), [vec![Today, Head, Project], vec![Suggestion; 5], vec![Head, Tag]].concat(), "all five, and no +N more");
        // Exactly two need no "+N more"; the page on show is marked.
        let two = SidebarData { suggestions: d.suggestions[..2].to_vec(), ..d.clone() };
        let rows = side_rows(&two, &Page::Suggested("okapi".into()), false, false, false);
        assert_eq!(kinds(&rows), [Today, Head, Project, Suggestion, Suggestion, Head, Tag]);
        assert_eq!(rows.iter().filter(|r| r.current).map(|r| r.label.as_str()).collect::<Vec<_>>(), ["okapi · suggested · 6 notes"]);
        let rows = side_rows(&two, &Page::Project("note-app".into()), false, false, false);
        assert_eq!(rows.iter().filter(|r| r.current).map(|r| r.label.as_str()).collect::<Vec<_>>(), ["Note App"]);
    }

    #[test]
    fn a_suggestion_row_reads_name_suggested_count() {
        let d = SidebarData { suggestions: vec![cand("dotfiles", 6)], ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        let want = SideRow {
            kind: SideKind::Suggestion,
            label: "dotfiles · suggested · 6 notes".into(),
            count: String::new(),
            page: Some(Page::Suggested("dotfiles".into())),
            current: false,
        };
        let head = SideRow { kind: SideKind::Head, label: "Projects".into(), count: String::new(), page: None, current: false };
        assert_eq!(rows[1..], [head, want]);
    }

    /// A suggestion row draws its name, which elides in a narrow sidebar, then " · suggested · N notes" whole (a " · "
    /// in the name too); every other row is its label, all of it eliding.
    #[test]
    fn a_suggestion_label_elides_its_name_only() {
        let d = SidebarData {
            projects: vec![(rule("note-app", "Note App"), 7)],
            suggestions: vec![cand("dotfiles", 6), cand("a · b", 5)],
            ..Default::default()
        };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        let parts: Vec<(&str, &str)> = rows[1..5].iter().map(label_parts).collect();
        let want = [("Projects", ""), ("Note App", ""), ("dotfiles", " · suggested · 6 notes"), ("a · b", " · suggested · 5 notes")];
        assert_eq!(parts, want);
    }

    /// Spec §9: without Screen Recording there are no window titles, so no suggestions: the section says why, in one
    /// row that opens the setting (`ctl`). Confirmed projects still show.
    #[test]
    fn without_screen_recording_the_section_says_why_and_suggests_nothing() {
        use SideKind::*;
        let why = "Projects need window titles · allow Screen Recording in System Settings";
        let note = SideRow { kind: Note, label: why.into(), count: String::new(), page: None, current: false };
        let d = SidebarData {
            projects: vec![(rule("note-app", "Note App"), 7)],
            suggestions: vec![cand("dotfiles", 6), cand("okapi", 6), cand("zebra", 6)],
            titles_denied: true,
            ..Default::default()
        };
        for all in [false, true] {
            let rows = side_rows(&d, &Page::Today, false, false, all);
            assert_eq!(kinds(&rows), [Today, Head, Project, Note]);
            assert_eq!(rows[3], note);
        }
        let alone = SidebarData { titles_denied: true, ..Default::default() };
        let rows = side_rows(&alone, &Page::Today, false, false, false);
        let head = SideRow { kind: Head, label: "Projects".into(), count: String::new(), page: None, current: false };
        assert_eq!(rows[1..], [head, note]);
    }

    #[test]
    fn no_projects_no_suggestions_and_permission_hides_the_section() {
        let d = SidebarData { tags: vec![tag("a", 1)], apps: vec![app("x", 1)], ..Default::default() };
        let rows = side_rows(&d, &Page::Today, false, false, false);
        assert_eq!(kinds(&rows), [SideKind::Today, SideKind::Head, SideKind::Tag, SideKind::Head, SideKind::App]);
        assert!(rows.iter().all(|r| r.label != "Projects"));
        assert_eq!(side_rows(&SidebarData::default(), &Page::Today, false, false, true), [today_row(true)]);
    }
}

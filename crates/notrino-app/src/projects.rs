//! The project set in the app: the rule files under `notrino/projects/` in the notes folder, read off the main thread
//! (`reload`), and confirmed, dismissed and removed through the I/O worker, their tags renamed with a tag rename's. No
//! note file is opened or written here.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use notrino_core::links::{from_slash_path, name_key};
use notrino_core::projects::{self, Candidate, FileRead, ProjectRule, ProjectSet, PROJECTS_DIR};
use notrino_core::store::{NoteStore, StoreError};
use notrino_core::tags::tag_matches;

use crate::appstate::AppState;
use crate::error::{AppError, Op};
use crate::service::{self, Sent};

/// The project set as last read: empty until the launch work reads it (`loaded`).
pub fn current(st: &AppState) -> Arc<ProjectSet> {
    loaded(st).unwrap_or_default()
}

/// The project set as last read, `None` until a reload has read it once: until then any name may be a project's or
/// dismissed, so nothing is suggested.
pub fn loaded(st: &AppState) -> Option<Arc<ProjectSet>> {
    st.projects.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The `(slug, name)` of each project, for the `[[` picker and the jump box (`linkpick::Sources::projects`).
pub fn pick_list(st: &AppState) -> Vec<(String, String)> {
    current(st).rules.iter().map(|r| (r.slug.clone(), r.name.clone())).collect()
}

/// Reads the rule files again into `st.projects`; never on the main thread. A rule file still in the cloud
/// (`NoteStore::is_stand_in`) isn't read: what the last read found in it stays (`projects::load_over`). A notes folder
/// that is away (it reads as no rule files) or a folder that can't be listed leaves the set as it was (logged); each
/// file skipped is logged once per run. Reloads run one at a time (`AppState::projects_reload`). True when the projects
/// or the dismissed names changed (from none, before the first read).
pub fn reload(st: &AppState) -> bool {
    let mut logged = st.projects_reload.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = st.store.check_root() {
        log::warn!("project rules not read: {e}");
        return false;
    }
    let before = loaded(st);
    let in_cloud = |abs: &std::path::Path| st.store.is_stand_in(abs);
    let set = match projects::load_over(st.store.root(), before.as_deref(), &in_cloud) {
        Ok(set) => set,
        Err(e) => {
            log::warn!("project rules couldn't be read: {e}");
            return false;
        }
    };
    for (rel, why) in &set.skipped {
        if logged.insert(rel.clone()) {
            log::warn!("project rule file {} skipped: {why}", rel.display());
        }
    }
    let mut cur = st.projects.write().unwrap_or_else(|e| e.into_inner());
    let was = cur.as_deref().map_or((&[][..], &[][..]), |c| (&c.rules[..], &c.dismissed[..]));
    let changed = was != (&set.rules[..], &set.dismissed[..]);
    *cur = Some(Arc::new(set));
    changed
}

/// The rule confirming `c` makes: its name and apps, its tag when `with_tag`, and a slug no rule in `set` has.
pub fn rule_for(c: &Candidate, with_tag: bool, set: &ProjectSet) -> ProjectRule {
    let taken: Vec<String> = set.rules.iter().map(|r| r.slug.clone()).collect();
    ProjectRule {
        slug: projects::slug(&c.name, &taken),
        name: c.name.clone(),
        matches: name_key(&c.name),
        bundles: c.bundles.clone(),
        tag: c.tag.clone().filter(|_| with_tag),
    }
}

/// Writes `rule`'s file on the I/O worker. A rule for the same match already there (synced from another Mac since the
/// suggestion showed) is returned as it is, with nothing written; a dismissed name is no obstacle. The slug is the
/// next free one when another rule has it or a file has its name. The set is read again after.
pub fn confirm(st: &Arc<AppState>, rule: ProjectRule) -> Result<Sent<ProjectRule>, AppError> {
    change(st, move |store, set| {
        let matches = name_key(rule.matches.trim());
        if let Some(known) = set.rules.iter().find(|r| r.matches == matches) {
            return Ok(known.clone());
        }
        let rule = ProjectRule { slug: free_slug(store, set, &rule), matches, ..rule };
        store.write_aux(&projects::rule_rel(&rule.slug), &projects::render_rule(&rule))?;
        Ok(rule)
    })
}

/// Adds `name` to the dismissed list on the I/O worker, then reads the set again.
pub fn dismiss(st: &Arc<AppState>, name: &str) -> Result<Sent<()>, AppError> {
    let name = name.to_string();
    change(st, move |store, set| write_dismissed(store, set, &name))
}

/// Removes the project `slug` on the I/O worker: its match is dismissed, then every file holding its rule goes
/// (`projects::files_of`: a conflict copy too, or it would come back; a file with the slug for another name is another
/// rule, and stays). Dismissing first means a removal that fails midway leaves the project there for a retry. A project
/// already gone is done. The set is read again after.
pub fn remove(st: &Arc<AppState>, slug: &str) -> Result<Sent<()>, AppError> {
    let slug = slug.to_string();
    change(st, move |store, set| {
        let Some(rule) = set.by_slug(&slug) else { return Ok(()) };
        write_dismissed(store, set, &rule.matches)?;
        for rel in projects::files_of(store.root(), rule)? {
            store.remove_aux(&rel)?;
        }
        Ok(())
    })
}

/// Renames the tag `old_key` (a key) and the tags under it to `new` in every project rule's `notrino_tag`
/// (`projects::rename_tag_in_rule`: the rest of each file kept byte for byte), each file written as the app's own
/// (`NoteStore::write_aux`), a conflict copy of a rule too (else it could win back with the old tag). Then the set is
/// read again, as `change` does, also after a file failed; a notes folder that is away, or rule files that can't be
/// listed, fail before anything is written, and the set isn't read again. Inline: it runs inside a tag rename's job on
/// the copy thread (`note_actions::rename_tag_logic`), never sent to the I/O worker. A rule file still in the cloud is
/// never read: it keeps its tag (logged), and renaming again finishes it. How many files were written; a failure is
/// `Op::RenameTag`'s.
pub fn rename_tag_in_rules(st: &AppState, old_key: &str, new: &str) -> Result<usize, AppError> {
    let store = &st.store;
    let dir = store.root().join(from_slash_path(PROJECTS_DIR));
    let failed = |e| AppError::from_io(Op::RenameTag, e, Some(&dir));
    store.check_root().map_err(failed)?;
    let in_cloud = |abs: &Path| store.is_stand_in(abs);
    let set = projects::load_over(store.root(), loaded(st).as_deref(), &in_cloud).map_err(failed)?;
    let mut written = 0;
    let mut rename = || -> Result<(), AppError> {
        for (rel, read) in &set.reads {
            let FileRead::Rule(_, ProjectRule { tag: Some(tag), .. }) = read else { continue };
            if !tag_matches(old_key, &tag.trim().to_lowercase()) {
                continue;
            }
            let abs = store.root().join(rel);
            if store.is_stand_in(&abs) {
                log::warn!("project rule file {} is in the cloud: its tag stays {tag}", rel.display());
                continue;
            }
            let text = match fs::read_to_string(&abs) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(AppError::from_io(Op::RenameTag, e, Some(&abs))),
            };
            let Some(out) = projects::rename_tag_in_rule(&text, old_key, new) else { continue };
            store.write_aux(rel, &out).map_err(|e| AppError::from_store(Op::RenameTag, e, Some(&abs)))?;
            written += 1;
        }
        Ok(())
    };
    let done = rename();
    reload(st);
    done.map(|()| written)
}

/// Sends `f` to the I/O worker (`service::send_save_as`, `Op::SaveProject`), to run with the rule files as they are
/// then, read again there: a rule that arrived by sync meanwhile is seen. A notes folder that is away is checked first
/// (it reads as no rule files). The set is reloaded after `f`, so a write updates it as it lands. One that never starts
/// (an earlier write is stalled) is `Err`.
fn change<T: Send + 'static>(
    st: &Arc<AppState>,
    f: impl FnOnce(&NoteStore, &ProjectSet) -> Result<T, StoreError> + Send + 'static,
) -> Result<Sent<T>, AppError> {
    let job = st.clone();
    service::send_save_as(st, Op::SaveProject, move || {
        let store = &job.store;
        let dir = store.root().join(from_slash_path(PROJECTS_DIR));
        let failed = |e| AppError::from_io(Op::SaveProject, e, Some(&dir));
        store.check_root().map_err(failed)?;
        let set = projects::load(store.root()).map_err(failed)?;
        let done = f(store, &set).map_err(|e| AppError::from_store(Op::SaveProject, e, Some(&dir)));
        reload(&job);
        done
    })
}

/// `rule`'s slug, or the next free one when another rule in `set` has it or a file has its name (a rule file renamed,
/// one that doesn't read): a confirm never overwrites a file.
fn free_slug(store: &NoteStore, set: &ProjectSet, rule: &ProjectRule) -> String {
    let mut taken: Vec<String> = set.rules.iter().map(|r| r.slug.clone()).collect();
    let mut slug = rule.slug.clone();
    while taken.contains(&slug) || fs::symlink_metadata(store.root().join(projects::rule_rel(&slug))).is_ok() {
        taken.push(slug);
        slug = projects::slug(&rule.name, &taken);
    }
    slug
}

/// Writes the dismissed list: the names in `set` (the list's and its conflict copies', which stay) and `name`, into
/// `dismissed.md` with its body and other keys kept, or a fallback beside it when that file doesn't read
/// (`projects::dismissed_write`): no file is overwritten that would lose anything.
fn write_dismissed(store: &NoteStore, set: &ProjectSet, name: &str) -> Result<(), StoreError> {
    let mut names = set.dismissed.clone();
    names.push(name.to_string());
    let (rel, text) = projects::dismissed_write(store.root(), set, &names)?;
    store.write_aux(&rel, &text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use notrino_core::projects::{dismissed_rel, parse_dismissed, render_dismissed, render_rule, rule_rel, DIR, PROJECTS_DIR};
    use notrino_core::links::from_slash_path;
    use notrino_core::Settings;

    use crate::error::{Cause, Kind};
    use crate::linkpick;

    /// The app on `root`; its writes wait up to a minute for the notes folder (no test races the 4 s timeout) unless `f`
    /// says otherwise.
    fn state_with(root: &Path, f: impl FnOnce(&mut AppState)) -> Arc<AppState> {
        let mut st = AppState::open(Settings { root: root.to_path_buf(), ..Default::default() }).unwrap();
        st.timeouts.save = Duration::from_secs(60);
        f(&mut st);
        Arc::new(st)
    }

    fn state(root: &Path) -> Arc<AppState> {
        state_with(root, |_| {})
    }

    /// `n` notes captured from Code with `note_app` in the window title, on two days, tagged `jot`; their paths.
    fn notes(root: &Path, n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| {
                let p = root.join(format!("n{i}.md"));
                let fm = "app_context: {app: Code, bundle: com.microsoft.VSCode, window: \"lib.rs — note_app\"}\ntags:\n  - jot\n";
                fs::write(&p, format!("---\ncreated: 2026-11-{:02}T09:00:00+01:00\n{fm}---\nnote {i}\n", 5 + i % 2)).unwrap();
                p
            })
            .collect()
    }

    fn candidate(st: &AppState) -> Candidate {
        st.index().candidate("note_app").unwrap().expect("a candidate")
    }

    fn rule(slug: &str, name: &str, bundles: &[&str]) -> ProjectRule {
        ProjectRule {
            slug: slug.into(),
            name: name.into(),
            matches: name.into(),
            bundles: bundles.iter().map(|b| b.to_string()).collect(),
            tag: None,
        }
    }

    /// Writes `text` to `notrino/projects/<name>` under `root`, as a sync or a hand edit would.
    fn put(root: &Path, name: &str, text: &str) -> PathBuf {
        let dir = root.join(from_slash_path(PROJECTS_DIR));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(name), text).unwrap();
        dir.join(name)
    }

    /// The file names in `notrino/projects`, sorted.
    fn listed(root: &Path) -> Vec<String> {
        let Ok(dir) = fs::read_dir(root.join(from_slash_path(PROJECTS_DIR))) else { return Vec::new() };
        let mut v: Vec<String> = dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    /// The write `r` sent, landed: its result (one refused as it was sent, its error).
    fn done<T: Send + 'static>(r: Result<Sent<T>, AppError>) -> Result<T, AppError> {
        r?.wait()
    }

    fn stamps(files: &[PathBuf]) -> Vec<(Vec<u8>, SystemTime)> {
        files.iter().map(|p| (fs::read(p).unwrap(), fs::metadata(p).unwrap().modified().unwrap())).collect()
    }

    /// A reload (the watcher thread's) never reads a rule file still in the cloud: the rules it held stay until it's
    /// here, then it's read.
    #[test]
    fn a_reload_keeps_the_rules_of_a_file_in_the_cloud() {
        let d = tempfile::tempdir().unwrap();
        let st = state(d.path());
        put(d.path(), "note-app.md", &render_rule(&rule("note-app", "note_app", &["A"])));
        assert!(reload(&st));
        put(d.path(), "note-app.md", &render_rule(&rule("note-app", "note_app", &["B"])));
        st.store.set_stand_in_check(Arc::new(|abs: &Path| abs.ends_with("note-app.md")));
        assert!(!reload(&st), "nothing changed");
        assert_eq!(current(&st).rules, [rule("note-app", "note_app", &["A"])]);
        st.store.set_stand_in_check(Arc::new(|_: &Path| false));
        assert!(reload(&st));
        assert_eq!(current(&st).rules, [rule("note-app", "note_app", &["B"])]);
    }

    /// The rule for a candidate: its name, apps and a slug no rule in the set has; its tag only when asked for.
    #[test]
    fn a_rule_for_a_candidate_takes_a_free_slug_and_the_tag_only_when_asked() {
        let d = tempfile::tempdir().unwrap();
        notes(d.path(), 5);
        let st = state(d.path());
        let c = candidate(&st);
        let want = ProjectRule { tag: None, ..rule("note-app", "note_app", &["com.microsoft.VSCode"]) };
        assert_eq!(rule_for(&c, false, &ProjectSet::default()), want);
        assert_eq!(rule_for(&c, true, &ProjectSet::default()).tag.as_deref(), Some("jot"));
        let taken = ProjectSet { rules: vec![rule("note-app", "note app", &[])], ..Default::default() };
        assert_eq!(rule_for(&c, false, &taken).slug, "note-app-2");
    }

    #[test]
    fn confirming_writes_one_rule_file_and_touches_no_note() {
        let d = tempfile::tempdir().unwrap();
        let files = notes(d.path(), 5);
        let st = state(d.path());
        let before = stamps(&files);
        let rule = done(confirm(&st, rule_for(&candidate(&st), true, &current(&st)))).unwrap();
        assert_eq!(rule.slug, "note-app");
        assert!(d.path().join(rule_rel("note-app")).is_file());
        assert_eq!(listed(d.path()), ["note-app.md"]);
        assert_eq!(current(&st).rules, [rule]);
        assert_eq!(stamps(&files), before, "no note written");
        let src = linkpick::load_sources(&st).unwrap();
        assert_eq!(src.projects, [("note-app".to_string(), "note_app".to_string())], "the [[ picker offers it");
    }

    #[test]
    fn confirming_twice_is_one_project() {
        let d = tempfile::tempdir().unwrap();
        notes(d.path(), 5);
        let st = state(d.path());
        let c = candidate(&st);
        let first = done(confirm(&st, rule_for(&c, false, &current(&st)))).unwrap();
        // The second made before the first landed: the same rule, the same slug.
        let second = done(confirm(&st, rule_for(&c, false, &ProjectSet::default()))).unwrap();
        assert_eq!(second, first);
        assert_eq!(listed(d.path()), ["note-app.md"]);
        assert_eq!(current(&st).rules.len(), 1);
    }

    /// The job reads the rule files again before it writes: a rule that arrived by sync since the suggestion showed is
    /// never overwritten. The same match (in another case) is that project; a slug another name has, or a file there
    /// that doesn't read, gets the next free one.
    #[test]
    fn a_name_that_arrived_by_sync_is_not_overwritten() {
        let d = tempfile::tempdir().unwrap();
        notes(d.path(), 5);
        let st = state(d.path());
        let mine = rule_for(&candidate(&st), false, &current(&st));
        let theirs = "---\nnotrino_slug: note-app-mac2\nnotrino_project: Note_App\nnotrino_match: Note_App\nnotrino_bundles: [com.apple.Terminal]\n---\n";
        let file = put(d.path(), "note-app-mac2.md", theirs);
        let got = done(confirm(&st, mine.clone())).unwrap();
        assert_eq!(got, ProjectRule { slug: "note-app-mac2".into(), name: "Note_App".into(), ..rule("", "note_app", &["com.apple.Terminal"]) });
        assert_eq!(listed(d.path()), ["note-app-mac2.md"], "no second file");
        assert_eq!(fs::read_to_string(file).unwrap(), theirs);
        assert_eq!(current(&st).rules, [got]);

        // Another name with the slug, or a file there that doesn't read: the next free slug.
        for (other, why) in [(render_rule(&rule("note-app", "note app", &["a.b"])), "another name"), ("---\n[broken\n---\n".to_string(), "no rule")] {
            let d = tempfile::tempdir().unwrap();
            notes(d.path(), 5);
            let st = state(d.path());
            let mine = rule_for(&candidate(&st), false, &current(&st));
            let file = put(d.path(), "note-app.md", &other);
            let got = done(confirm(&st, mine.clone())).unwrap();
            assert_eq!(got, ProjectRule { slug: "note-app-2".into(), ..mine }, "{why}");
            assert_eq!(listed(d.path()), ["note-app-2.md", "note-app.md"], "{why}");
            assert_eq!(fs::read_to_string(file).unwrap(), other, "{why}");
        }
    }

    #[test]
    fn dismissing_adds_the_name_and_keeps_the_others() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "dismissed.md", &render_dismissed(&["a".into(), "b".into()]));
        let copy = "dismissed.sync-conflict-20261117-101500-ABC.md";
        let copy_text = render_dismissed(&["c".into()]);
        put(d.path(), copy, &copy_text);
        let st = state(d.path());
        done(dismiss(&st, "Note_App")).unwrap();
        let written = fs::read_to_string(d.path().join(dismissed_rel())).unwrap();
        assert_eq!(parse_dismissed(&written), ["a", "b", "c", "note_app"], "the union, and the name");
        assert_eq!(listed(d.path()), ["dismissed.md", copy]);
        assert_eq!(fs::read_to_string(d.path().join(from_slash_path(PROJECTS_DIR)).join(copy)).unwrap(), copy_text, "the copy is left");
        assert_eq!(current(&st).dismissed, ["a", "b", "c", "note_app"]);
    }

    /// A dismissed list that doesn't read (its front matter broken by a hand edit or a sync) is never overwritten: the
    /// names go to one fallback list beside it, `dismissed 2.md`, which the next dismiss writes again.
    #[test]
    fn a_broken_dismissed_list_is_never_overwritten() {
        let d = tempfile::tempdir().unwrap();
        let broken = "---\nnotrino_dismissed: [a, b\n---\nmine\n";
        let file = put(d.path(), "dismissed.md", broken);
        let st = state(d.path());
        done(dismiss(&st, "one")).unwrap();
        done(dismiss(&st, "two")).unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), broken, "left as it was");
        assert_eq!(listed(d.path()), ["dismissed 2.md", "dismissed.md"], "one fallback");
        assert_eq!(current(&st).dismissed, ["one", "two"]);
    }

    /// Rewriting the dismissed list keeps what else is in it: its body and the keys added in Obsidian.
    #[test]
    fn dismissing_keeps_the_lists_body_and_other_keys() {
        let d = tempfile::tempdir().unwrap();
        let file = put(d.path(), "dismissed.md", "---\naliases: [Not projects]\nnotrino_dismissed: [a]\n---\nMy own note on these.\n");
        let st = state(d.path());
        done(dismiss(&st, "b")).unwrap();
        let text = fs::read_to_string(file).unwrap();
        assert_eq!(text, "---\naliases: [Not projects]\nnotrino_dismissed: [a, b]\n---\nMy own note on these.\n");
        assert_eq!(current(&st).dismissed, ["a", "b"]);
    }

    /// Every file holding the rule goes (a conflict copy too, or the project comes back), its name is dismissed, and
    /// other projects stay. A dismissed name confirmed again is a project again; the dismissed list is left alone.
    #[test]
    fn removing_deletes_the_rule_and_dismisses_its_name() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "note-app.md", &render_rule(&rule("note-app", "note_app", &["A"])));
        put(d.path(), "note-app.sync-conflict-20261117-101500-ABC.md", &render_rule(&rule("note-app", "note_app", &["A", "B"])));
        put(d.path(), "other.md", &render_rule(&rule("other", "other", &["A"])));
        let st = state(d.path());
        assert!(reload(&st));
        done(remove(&st, "note-app")).unwrap();
        assert_eq!(listed(d.path()), ["dismissed.md", "other.md"]);
        assert_eq!(current(&st).rules, [rule("other", "other", &["A"])]);
        assert_eq!(current(&st).dismissed, ["note_app"]);

        let dismissed = fs::read(d.path().join(dismissed_rel())).unwrap();
        let again = done(confirm(&st, rule("note-app", "note_app", &["A"]))).unwrap();
        assert_eq!(again, rule("note-app", "note_app", &["A"]));
        assert_eq!(listed(d.path()), ["dismissed.md", "note-app.md", "other.md"]);
        assert_eq!(fs::read(d.path().join(dismissed_rel())).unwrap(), dismissed);
        assert_eq!(current(&st).rules.len(), 2);
    }

    /// Two files with one slug for different names (a rule file duplicated in Obsidian, two Macs whose names slugify
    /// alike): removing the project read deletes its file only. The other, a rule of its own, stays byte for byte and is
    /// read next.
    #[test]
    fn removing_leaves_a_file_with_the_slug_for_another_name() {
        let d = tempfile::tempdir().unwrap();
        let other = put(d.path(), "note-app.md", &render_rule(&rule("note-app", "note app", &["B"])));
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options().write(true).open(&other).unwrap().set_modified(hour_ago).unwrap();
        let read = put(d.path(), "note-app 2.md", &render_rule(&rule("note-app", "note_app", &["A"])));
        let before = stamps(std::slice::from_ref(&other));
        let st = state(d.path());
        assert!(reload(&st));
        assert_eq!(current(&st).rules, [rule("note-app", "note_app", &["A"])]);
        done(remove(&st, "note-app")).unwrap();
        assert!(!read.exists());
        assert_eq!(stamps(&[other]), before, "the other name's file is left as it was");
        assert_eq!(current(&st).rules, [rule("note-app", "note app", &["B"])]);
        assert_eq!(current(&st).dismissed, ["note_app"]);
    }

    /// Unix only: Windows won't rename a folder with the index open in it.
    #[cfg(unix)]
    #[test]
    fn a_confirm_with_the_folder_gone_is_blocked_and_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("vault");
        fs::create_dir(&root).unwrap();
        notes(&root, 5);
        let st = state(&root);
        let rule = rule_for(&candidate(&st), false, &current(&st));
        let away = d.path().join("away");
        fs::rename(&root, &away).unwrap();
        let r = confirm(&st, rule);
        fs::rename(&away, &root).unwrap();
        let Err(e) = done(r) else { panic!("not blocked") };
        assert_eq!((e.kind(), e.message().as_str()), (Kind::Blocked, "Notes folder isn't available · project not saved"));
        assert!(current(&st).rules.is_empty());
        assert!(!root.join(DIR).exists(), "nothing written");
    }

    /// The notes folder away reads as no rule files: the set stays as it was, so no known name is suggested again.
    #[cfg(unix)]
    #[test]
    fn a_reload_with_the_folder_away_keeps_the_set() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("vault");
        fs::create_dir(&root).unwrap();
        put(&root, "note-app.md", &render_rule(&rule("note-app", "note_app", &["A"])));
        let st = state(&root);
        assert!(current(&st).rules.is_empty(), "empty until loaded");
        assert!(reload(&st));
        let before = current(&st);
        let away = d.path().join("away");
        fs::rename(&root, &away).unwrap();
        let changed = reload(&st);
        fs::rename(&away, &root).unwrap();
        assert!(!changed);
        assert_eq!(*current(&st), *before);
        assert!(!reload(&st), "nothing changed");
    }

    /// The set counts as read only once a reload has read it: a first one with the notes folder away leaves it unread
    /// (the sidebar suggests nothing until then), and the next that reads it, even empty, reads it.
    #[cfg(unix)]
    #[test]
    fn the_set_is_unread_until_a_reload_reads_it() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("vault");
        fs::create_dir(&root).unwrap();
        let st = state(&root);
        assert!(loaded(&st).is_none());
        let away = d.path().join("away");
        fs::rename(&root, &away).unwrap();
        assert!(!reload(&st));
        fs::rename(&away, &root).unwrap();
        assert!(loaded(&st).is_none(), "the folder was away");
        assert!(!reload(&st), "an empty set: nothing to tell");
        assert_eq!(loaded(&st).as_deref(), Some(&ProjectSet::default()));
    }

    /// Review Focus 5: the notes folder stalls during "Make a project". The confirm is out past its limit; one sent
    /// meanwhile is refused (Stalled); the first lands once: one file, one rule.
    #[test]
    fn a_stalled_confirm_lands_once() {
        let d = tempfile::tempdir().unwrap();
        notes(d.path(), 5);
        let st = state_with(d.path(), |st| st.timeouts.save = Duration::ZERO);
        let rule = rule_for(&candidate(&st), false, &current(&st));
        let hold = st.io.hold();
        let Ok(late) = confirm(&st, rule.clone()) else { panic!("not sent") };
        let Err(e) = confirm(&st, rule.clone()) else { panic!("not refused") };
        assert_eq!((e.op, e.cause), (Op::SaveProject, Cause::Stalled));
        assert_eq!(e.message(), "Notes folder isn't responding · project not saved");
        drop(hold);
        assert_eq!(late.wait().unwrap(), rule);
        assert_eq!(listed(d.path()), ["note-app.md"]);
        assert_eq!(current(&st).rules, [rule]);
    }
}

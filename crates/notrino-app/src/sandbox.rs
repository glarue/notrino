//! The smoke run's sandbox (debug and bench builds only). `NOTRINO_SANDBOX=<dir>` stops the app at launch, before the
//! log, the config migration or the instance lock, unless every path it would use is inside `<dir>`, `<dir>` is a
//! folder of its own in a temp folder (strictly below `/private/var/folders` or `/private/tmp`, where `mktemp -d` makes
//! one) and apart from the account's real home (neither it, a folder above it nor a folder in it, by path or by
//! identity), and the settings it loaded can't reach outside it (no shortcut, no screen capture, no hide on
//! click-away); nothing is read until the paths have passed. A launch it lets through says so on stderr
//! (`notrino sandbox: on <dir>`) and in the trace (`sandbox-on`). `NOTRINO_TRASH_DIR=<dir>`, which the sandbox
//! requires, sends every trash (`SyncHooks::trash`) into that folder instead of the OS Trash. A release build with
//! either set refuses to start, so the packaged app is never half-sandboxed. Without either, nothing changes, except in
//! a bench build (the `bench` feature: optimized, for hand checks and timing runs), which refuses to start without
//! them, and with them runs every check a debug build runs. On Windows `NOTRINO_HOME` stands for `HOME` and `TEMP` and
//! `TMP` for `TMPDIR`, and `<dir>` is a folder of its own strictly below the system's `LocalAppData\Temp` that neither
//! is nor holds the account's profile folder (`windows_rules`).

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use notrino_core::config::WindowBehavior;
use notrino_core::syncer::SyncHooks;
use notrino_core::{cache, config, local, Settings};

use crate::{appstate, logfile, platform, statefile, trace};

/// The sandbox folder: the app runs only when everything it would use is inside it.
pub const SANDBOX: &str = "NOTRINO_SANDBOX";
/// The scratch trash folder, inside the sandbox: every trash goes there instead of the OS Trash.
pub const TRASH_DIR: &str = "NOTRINO_TRASH_DIR";
/// A hand check's opt-in (`1`): with it, a sandboxed run may use `window_behavior = hide_on_click_away`. Only
/// `scripts/handcheck.sh` and `scripts/handcheck.ps1` set it; the smoke run and the bench run never do.
pub const HANDCHECK: &str = "NOTRINO_SANDBOX_HANDCHECK";
/// The gesture recorder's folder (`motion::record::Recorder::from_env`): inside the sandbox when it is set.
pub const RECORD_GESTURES: &str = "NOTRINO_RECORD_GESTURES";
/// The exit code of a refusal (`EX_CONFIG`).
pub const REFUSED_EXIT: i32 = 78;

/// What kind of build asks. `main` decides: the `bench` feature, else `debug_assertions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// A development build: the sandbox is optional.
    Debug,
    /// The packaged app: the sandbox's variables refuse.
    Release,
    /// An optimized build for hand checks and timing runs: it runs only in a sandbox.
    Bench,
}

/// The process env the guard looks at, each as `var_os` reads it (`None` when unset). On Windows (`process_env`)
/// `home` is `NOTRINO_HOME`, `tmpdir` is `TEMP`, `tmp` is `TMP`, and `cf_home` is unused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    pub sandbox: Option<OsString>,
    pub trash_dir: Option<OsString>,
    pub home: Option<OsString>,
    pub cf_home: Option<OsString>,
    pub tmpdir: Option<OsString>,
    /// Windows' `TMP` (its `TEMP` is `tmpdir`); unused on unix.
    pub tmp: Option<OsString>,
    /// `NOTRINO_RECORD_GESTURES`, a folder the gesture recorder writes to (empty is off).
    pub record_gestures: Option<OsString>,
    /// `NOTRINO_SANDBOX_HANDCHECK`: `1` lets the settings hide the panel on click-away (`check_settings`).
    pub handcheck: Option<OsString>,
}

/// Every folder the app would use, as it builds them from the env.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Places {
    pub config_home: PathBuf,
    pub cache_home: PathBuf,
    pub data_home: PathBuf,
    pub log_dir: PathBuf,
    pub trace_dir: PathBuf,
    pub default_root: PathBuf,
    pub last_good_root: Option<PathBuf>,
    pub bundle: Option<PathBuf>,
    /// The account's own home, from the user database (`getpwuid_r`), not `HOME` (which the sandbox sets); on Windows
    /// the system's profile folder (`places::system_home_dir`), not `NOTRINO_HOME`.
    pub account_home: Option<PathBuf>,
}

/// What the guard decided: nothing asked for (`Off`), or a sandbox that holds everything: the sandbox and its scratch
/// trash folder (both canonical).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Off,
    Sandboxed { dir: PathBuf, trash_dir: PathBuf },
}

/// `Off` when neither `NOTRINO_SANDBOX` nor `NOTRINO_TRASH_DIR` is set, which a bench build refuses (`asked`).
/// Otherwise `Sandboxed` only when, in order: this isn't a release build (`build`); both are set; `HOME` is non-empty
/// and absolute, `CFFIXED_USER_HOME` equals it and `TMPDIR` is set; the sandbox (canonical) is strictly below a temp
/// folder (`in_a_temp_folder`: not `/`, no hidden first folder, not under `/System/Volumes`) and apart from the
/// account's home (`places.account_home`, which must be known): neither is, holds nor is inside it, by path or by
/// identity; `HOME`, `TMPDIR`, the trash folder, a gesture folder, the path-only `places` (the config, cache and data
/// homes, the log and trace folders, the default root), then the last good root and the loaded `settings.root` are
/// inside the sandbox (canonical; a path not made yet is judged by its deepest existing ancestor, so a link inside that
/// points outside fails), and `HOME` isn't the account's home by another name; there is no bundle; and the settings
/// were readable, with both shortcuts empty, precapture, the screenshot default and OCR off, and no hide on click-away.
/// Err names the first escape. `loaded` is `settings_or_last_good`'s (settings, unreadable). On Windows the env steps
/// are `windows_rules::check_env`'s.
pub fn check(env: &Env, places: &Places, loaded: &(Settings, bool), build: Build) -> Result<Verdict, String> {
    let Some(sandbox) = check_env(env, places.account_home.as_deref(), build)? else { return Ok(Verdict::Off) };
    check_paths(&sandbox, places)?;
    if let Some(p) = &places.last_good_root {
        inside("the last good root", p, &sandbox.dir)?;
    }
    inside("the settings' notes root", &loaded.0.root, &sandbox.dir)?;
    check_settings(loaded, env.handcheck.as_deref() == Some(OsStr::new("1")))?;
    Ok(Verdict::Sandboxed { dir: sandbox.dir, trash_dir: sandbox.trash })
}

/// The places known from the env alone, with nothing read: the path-only ones are inside the sandbox, and there is no
/// bundle. `decide_with` runs it before the state and settings files are read.
fn check_paths(sandbox: &Sandbox, places: &Places) -> Result<(), String> {
    let named = [
        ("the config home", &places.config_home),
        ("the cache home", &places.cache_home),
        ("the data home", &places.data_home),
        ("the log folder", &places.log_dir),
        ("the trace folder", &places.trace_dir),
        ("the default root", &places.default_root),
    ];
    for (what, path) in named {
        inside(what, path, &sandbox.dir)?;
    }
    if let Some(b) = &places.bundle {
        return Err(format!("it runs from the bundle {}: a sandboxed run is the bare binary", b.display()));
    }
    Ok(())
}

/// What the env alone settles (`check`'s steps up to the places): `None` when neither variable is set.
struct Sandbox {
    /// The sandbox, canonical.
    dir: PathBuf,
    /// The scratch trash folder as resolved (`resolve`).
    trash: PathBuf,
}

/// Whether the env asks for the sandbox: either variable set. With neither, nothing is checked (false), except that a
/// bench build refuses: it runs only in a sandbox. `check_env` and `decide_with` ask it first, before anything is read.
fn asked(env: &Env, build: Build) -> Result<bool, String> {
    if env.sandbox.is_some() || env.trash_dir.is_some() {
        return Ok(true);
    }
    match build {
        Build::Bench => Err(format!("this is a bench build, which runs only in a sandbox ({SANDBOX} and {TRASH_DIR} aren't set)")),
        Build::Debug | Build::Release => Ok(false),
    }
}

/// `check`'s env steps, with the account's home (`Places::account_home`): nothing on disk is read, only the sandbox's
/// own paths and the account home's folders are looked at, so `decide_with` runs it before it builds the places
/// (which, with `HOME` empty or a sandbox that holds the real home, would be the real home's).
#[cfg(unix)]
fn check_env(env: &Env, account_home: Option<&Path>, build: Build) -> Result<Option<Sandbox>, String> {
    if !asked(env, build)? {
        return Ok(None);
    }
    if build == Build::Release {
        return Err(format!("{SANDBOX} and {TRASH_DIR} are for debug builds, and this is a release build"));
    }
    let Some(dir) = &env.sandbox else { return Err(format!("{TRASH_DIR} is set without {SANDBOX}")) };
    let Some(trash) = &env.trash_dir else { return Err(format!("{SANDBOX} is set without {TRASH_DIR}")) };
    let home = match &env.home {
        None => return Err("HOME isn't set".into()),
        Some(h) if h.is_empty() => return Err("HOME is empty (the app would use the account's real home)".into()),
        Some(h) if !Path::new(h).is_absolute() => return Err(format!("HOME ({}) isn't absolute", show(h))),
        Some(h) => h,
    };
    if env.cf_home.as_ref() != Some(home) {
        let cf = env.cf_home.as_deref().map_or_else(|| "unset".into(), show);
        return Err(format!("CFFIXED_USER_HOME ({cf}) isn't HOME ({})", show(home)));
    }
    let Some(tmpdir) = &env.tmpdir else { return Err("TMPDIR isn't set".into()) };
    let dir = sandbox_dir(dir)?;
    in_a_temp_folder(&dir)?;
    let account = apart_from_the_account(&dir, account_home)?;
    let home_at = inside("HOME", Path::new(home), &dir)?;
    if same_folder(&home_at, &account) {
        return Err(format!("HOME ({}) is the account's home ({}) by another name", show(home), account.display()));
    }
    inside("TMPDIR", Path::new(tmpdir), &dir)?;
    let trash = inside(TRASH_DIR, Path::new(trash), &dir)?;
    if let Some(g) = env.record_gestures.as_ref().filter(|g| !g.is_empty()) {
        inside(RECORD_GESTURES, Path::new(g), &dir)?;
    }
    Ok(Some(Sandbox { dir, trash }))
}

/// The sandbox `dir`, canonical: an absolute folder that exists.
fn sandbox_dir(dir: &OsStr) -> Result<PathBuf, String> {
    if dir.is_empty() {
        return Err(format!("{SANDBOX} is empty"));
    }
    if !Path::new(dir).is_absolute() {
        return Err(format!("{SANDBOX} ({}) isn't absolute", show(dir)));
    }
    match std::fs::canonicalize(dir) {
        Ok(c) if c.is_dir() => Ok(c),
        Ok(c) => Err(format!("{SANDBOX} ({}) isn't a folder", c.display())),
        Err(e) => Err(format!("{SANDBOX} ({}) can't be resolved: {e}", show(dir))),
    }
}

/// Where macOS names its own volumes again (`/System/Volumes/Data` is the data volume that `/Users`, `/private` and
/// the rest are firmlinked to): `canonicalize` keeps these names, so `/System/Volumes/Data/Users/<me>` is the home
/// under a path that doesn't start with it.
#[cfg(unix)]
const SYSTEM_VOLUMES: &str = "/System/Volumes";

/// The folders a sandbox may be made in, as canonical paths: where `mktemp -d` makes one (`TMPDIR`'s
/// `/private/var/folders/…`, else `/private/tmp`). A sandbox is a folder strictly below one of them.
#[cfg(unix)]
const TEMP_ROOTS: [&str; 2] = ["/private/var/folders", "/private/tmp"];

/// Err unless the sandbox `dir` (canonical) is a folder of its own in a temp folder (`TEMP_ROOTS`, strictly below one).
/// Anywhere else it could hold the real home under some name `canonicalize` keeps, which no rule about names could
/// list in full (`/System`, `/.nofollow/…`, `/System/Volumes/Data/…`). `/`, a first folder whose name starts with `.`
/// (`/.nofollow`, `/.vol`, `/.resolve`: the system's other ways in) and `/System/Volumes` are refused first, with
/// their own reasons.
#[cfg(unix)]
fn in_a_temp_folder(dir: &Path) -> Result<(), String> {
    if dir.parent().is_none() {
        return Err(format!("{SANDBOX} is {} (it would hold everything)", dir.display()));
    }
    if let Some(Component::Normal(first)) = dir.components().nth(1) {
        if first.as_encoded_bytes().starts_with(b".") {
            let first = first.to_string_lossy();
            return Err(format!("{SANDBOX} ({}) starts with the hidden folder /{first}, another way into the system's paths", dir.display()));
        }
    }
    if folded(dir).starts_with(folded(Path::new(SYSTEM_VOLUMES))) {
        return Err(format!("{SANDBOX} ({}) is under {SYSTEM_VOLUMES}, which names the system's volumes again", dir.display()));
    }
    if !TEMP_ROOTS.iter().any(|root| dir.starts_with(root) && dir != Path::new(root)) {
        return Err(format!(
            "{SANDBOX} ({}) isn't a folder of its own under {} (where `mktemp -d` makes one)",
            dir.display(),
            TEMP_ROOTS.join(" or ")
        ));
    }
    Ok(())
}

/// The account's home `account`, resolved, when the sandbox `dir` (canonical) is apart from it: neither is nor holds it,
/// nor is inside it, by path (letter case folded too, so a case-insensitive volume can only refuse more) or by identity
/// (`holders`, of each: a firmlink or a mount's other name). Err for any of those, or when the home is unknown: in such
/// a sandbox `HOME` could be the real home, or a folder of it, and every later check would pass.
#[cfg(unix)]
fn apart_from_the_account(dir: &Path, account: Option<&Path>) -> Result<PathBuf, String> {
    let Some(account) = account else {
        return Err(format!("the account's home can't be found, so {SANDBOX} can't be told apart from it"));
    };
    let home = resolve(account).map_err(|why| format!("the account's home ({}) {why}", account.display()))?;
    let Some(sandbox) = ident(dir) else {
        return Err(format!("{SANDBOX} ({}) can't be looked at", dir.display()));
    };
    if home.starts_with(dir) || folded(&home).starts_with(folded(dir)) || holders(&home).contains(&sandbox) {
        return Err(format!("{SANDBOX} ({}) is or holds the account's home ({})", dir.display(), home.display()));
    }
    let inside = dir.starts_with(&home) || folded(dir).starts_with(folded(&home));
    if inside || ident(&home).is_some_and(|h| holders(dir).contains(&h)) {
        return Err(format!("{SANDBOX} ({}) is inside the account's home ({})", dir.display(), home.display()));
    }
    Ok(home)
}

fn folded(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// A folder's identity, its device and inode: the same under any name that reaches it (a firmlink, a mount's other
/// path), where `canonicalize` may give each name its own path.
#[cfg(unix)]
type Ident = (u64, u64);

/// `p`'s identity (`Ident`), following links; `None` when nothing is there or it can't be looked at.
#[cfg(unix)]
fn ident(p: &Path) -> Option<Ident> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// Whether `a` and `b` are one folder by identity; false when either can't be looked at.
#[cfg(unix)]
fn same_folder(a: &Path, b: &Path) -> bool {
    ident(a).is_some_and(|i| ident(b) == Some(i))
}

/// The identities of `home` (resolved) and every folder that holds it, up to `/`: each of its ancestors that exists,
/// by name, and from the deepest that exists its `..`, `../..` and on, the folders it is really in whatever its path
/// says.
#[cfg(unix)]
fn holders(home: &Path) -> Vec<Ident> {
    let mut out: Vec<Ident> = home.ancestors().filter_map(ident).collect();
    let Some(start) = home.ancestors().find(|a| ident(a).is_some()) else { return out };
    let (mut up, mut last) = (start.to_path_buf(), ident(start));
    // `/`'s `..` is itself, a few levels up; the bound is only against a loop.
    for _ in 0..64 {
        up.push("..");
        let Some(i) = ident(&up) else { break };
        if !out.contains(&i) {
            out.push(i);
        }
        if last == Some(i) {
            break;
        }
        last = Some(i);
    }
    out
}

/// The account's home from the user database (`getpwuid_r(getuid())`), whatever `HOME` says; `None` when it has none.
#[cfg(unix)]
fn account_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; 1024];
    loop {
        // SAFETY: an all-zero `passwd` is a valid out value (null pointers, zero ids).
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to a live local, and `buf.len()` is the buffer's real size.
        let rc = unsafe { libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr().cast(), buf.len(), &mut found) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            let more = buf.len() * 2;
            buf.resize(more, 0);
            continue;
        }
        if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: a found entry's `pw_dir` is a NUL-terminated string in `buf`, which outlives this borrow.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
        return (!dir.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(dir)));
    }
}

/// `check_env` on Windows: its rules (`windows_rules::check_env`), with the system's temp root (`temp_root`).
#[cfg(windows)]
fn check_env(env: &Env, account_home: Option<&Path>, build: Build) -> Result<Option<Sandbox>, String> {
    windows_rules::check_env(env, account_home, build, temp_root)
}

/// The folder a Windows sandbox is made in: the system's `LocalAppData\Temp` (`places::system_data_local_dir`, the
/// known folder, whatever `NOTRINO_HOME`, `TEMP` or `TMP` say), canonical. Err when the system names none (or a
/// relative one) or it can't be resolved.
#[cfg(windows)]
fn temp_root() -> Result<PathBuf, String> {
    let Some(local) = notrino_core::places::system_data_local_dir().filter(|l| l.is_absolute()) else {
        return Err(format!("the system's LocalAppData folder can't be found, so {SANDBOX} can't be placed"));
    };
    let root = local.join("Temp");
    std::fs::canonicalize(&root).map_err(|e| format!("the system's temp folder ({}) can't be resolved: {e}", root.display()))
}

/// The account's home on Windows: its profile folder, from the system (`places::system_home_dir`), whatever
/// `NOTRINO_HOME` says; `None` when unknown, which a sandbox refuses.
#[cfg(windows)]
fn account_home() -> Option<PathBuf> {
    notrino_core::places::system_home_dir()
}

/// The guard's env steps on Windows, where `HOME`, `CFFIXED_USER_HOME` and `TMPDIR` don't move the app's folders and
/// `NOTRINO_HOME`, `TEMP` and `TMP` do. Where they look (the account's home, the temp root) is given, so they are built
/// for tests on every system and checked there too; only Windows runs them.
#[cfg(any(windows, test))]
mod windows_rules {
    use std::path::{Path, PathBuf};

    use notrino_core::places::HOME_OVERRIDE;

    use super::{asked, folded, inside, resolve, sandbox_dir, show, Build, Env, Sandbox, RECORD_GESTURES, SANDBOX, TRASH_DIR};

    /// `check_env` on Windows: `None` when neither variable is set. Otherwise, in order: this isn't a release build;
    /// both are set; `NOTRINO_HOME` (`env.home`) is non-empty and absolute (else the app's folders are the account's
    /// real ones), and `TEMP` (`env.tmpdir`) and `TMP` (`env.tmp`) are set; the sandbox (canonical) is strictly below
    /// `temp_root()` (`in_a_temp_folder`), which is asked only then; it neither is nor holds the account's home
    /// (`apart_from_the_account`); `NOTRINO_HOME`, `TEMP`, `TMP`, the trash folder and a gesture folder are inside it,
    /// and `NOTRINO_HOME` isn't the account's home. Nothing on disk is read: only the sandbox's own paths, the temp root
    /// and the account's home are looked at.
    pub(super) fn check_env(
        env: &Env,
        account_home: Option<&Path>,
        build: Build,
        temp_root: impl FnOnce() -> Result<PathBuf, String>,
    ) -> Result<Option<Sandbox>, String> {
        if !asked(env, build)? {
            return Ok(None);
        }
        if build == Build::Release {
            return Err(format!("{SANDBOX} and {TRASH_DIR} are for debug builds, and this is a release build"));
        }
        let Some(dir) = &env.sandbox else { return Err(format!("{TRASH_DIR} is set without {SANDBOX}")) };
        let Some(trash) = &env.trash_dir else { return Err(format!("{SANDBOX} is set without {TRASH_DIR}")) };
        let home = match &env.home {
            Some(h) if Path::new(h).is_absolute() => h,
            unusable => {
                let why = match unusable {
                    None => "isn't set".to_string(),
                    Some(h) if h.is_empty() => "is empty".into(),
                    Some(h) => format!("({}) isn't absolute", show(h)),
                };
                return Err(format!("{HOME_OVERRIDE} {why}: the app would use the account's real folders"));
            }
        };
        let Some(temp) = &env.tmpdir else { return Err("TEMP isn't set".into()) };
        let Some(tmp) = &env.tmp else { return Err("TMP isn't set".into()) };
        let dir = sandbox_dir(dir)?;
        in_a_temp_folder(&dir, &temp_root()?)?;
        let account = apart_from_the_account(&dir, account_home)?;
        let home_at = inside(HOME_OVERRIDE, Path::new(home), &dir)?;
        if folded(&home_at) == folded(&account) {
            return Err(format!("{HOME_OVERRIDE} ({}) is the account's home ({})", show(home), account.display()));
        }
        inside("TEMP", Path::new(temp), &dir)?;
        inside("TMP", Path::new(tmp), &dir)?;
        let trash = inside(TRASH_DIR, Path::new(trash), &dir)?;
        if let Some(g) = env.record_gestures.as_ref().filter(|g| !g.is_empty()) {
            inside(RECORD_GESTURES, Path::new(g), &dir)?;
        }
        Ok(Some(Sandbox { dir, trash }))
    }

    /// Err unless the sandbox `dir` is a folder of its own in the temp root `root` (both canonical): strictly below
    /// it, by whole names in exact case. Both come from the same resolver, which names a folder one way, so a
    /// difference in case is another folder (Windows can make a folder case-sensitive), and refuses.
    pub(super) fn in_a_temp_folder(dir: &Path, root: &Path) -> Result<(), String> {
        if dir.starts_with(root) && dir != root {
            return Ok(());
        }
        Err(format!(
            "{SANDBOX} ({}) isn't a folder of its own under {} (the system's temp folder, where a sandbox is made)",
            dir.display(),
            root.display()
        ))
    }

    /// The account's home `account`, resolved, when the sandbox `dir` (canonical) neither is nor holds it, by path
    /// (letter case folded too, so it can only refuse more). Inside it is allowed: Windows keeps its temp folder there,
    /// and `in_a_temp_folder` has already pinned where in it. No identities: Windows has no firmlinks, and
    /// `canonicalize` resolves junctions and links. Err for either, or when the home is unknown.
    pub(super) fn apart_from_the_account(dir: &Path, account: Option<&Path>) -> Result<PathBuf, String> {
        let Some(account) = account else {
            return Err(format!("the account's home can't be found, so {SANDBOX} can't be told apart from it"));
        };
        let home = resolve(account).map_err(|why| format!("the account's home ({}) {why}", account.display()))?;
        if is_or_holds(dir, &home) {
            return Err(format!("{SANDBOX} ({}) is or holds the account's home ({})", dir.display(), home.display()));
        }
        Ok(home)
    }

    /// Whether the folder `dir` is or holds `home`, by whole names, as named or with letter case folded.
    fn is_or_holds(dir: &Path, home: &Path) -> bool {
        home.starts_with(dir) || folded(home).starts_with(folded(dir))
    }

    /// The rules on any system, with a stand-in temp root and account home laid out as Windows lays them out.
    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;

        /// A stand-in account home `me` holding a stand-in temp root `me/AppData/Local/Temp` (`root`, canonical), a
        /// sandbox `sb` below it with `home`, `tmp` and `trash` made, and the env all inside the sandbox.
        struct Rig {
            top: tempfile::TempDir,
            me: PathBuf,
            root: PathBuf,
            sb: PathBuf,
            env: Env,
        }

        impl Rig {
            /// `check_env` in a debug build: the sandbox and the trash folder it passed (canonical), or why not.
            fn check(&self) -> Result<Option<(PathBuf, PathBuf)>, String> {
                check_env(&self.env, Some(&self.me), Build::Debug, || Ok(self.root.clone())).map(|s| s.map(|s| (s.dir, s.trash)))
            }

            fn refused(&self) -> String {
                self.check().expect_err("refused")
            }
        }

        fn rig() -> Rig {
            let top = tempfile::tempdir().unwrap();
            let me = top.path().join("me");
            let root = me.join("AppData").join("Local").join("Temp");
            let sb = root.join("sb");
            for d in ["home", "tmp", "trash"] {
                fs::create_dir_all(sb.join(d)).unwrap();
            }
            let env = Env {
                sandbox: Some(sb.clone().into()),
                trash_dir: Some(sb.join("trash").into()),
                home: Some(sb.join("home").into()),
                cf_home: None,
                tmpdir: Some(sb.join("tmp").into()),
                tmp: Some(sb.join("tmp").into()),
                record_gestures: None,
                handcheck: None,
            };
            let root = fs::canonicalize(root).unwrap();
            Rig { top, me, root, sb, env }
        }

        /// The reason a refusal gives; panics on a pass.
        fn why(v: Result<Option<Sandbox>, String>) -> String {
            match v {
                Err(why) => why,
                Ok(s) => panic!("passed: {:?}", s.map(|s| s.dir)),
            }
        }

        #[test]
        fn a_sandbox_below_the_temp_root_passes() {
            // Inside the account's home, where Windows keeps its temp folder: allowed.
            let mut r = rig();
            let sb = fs::canonicalize(&r.sb).unwrap();
            assert_eq!(r.check(), Ok(Some((sb.clone(), sb.join("trash")))));
            r.env.record_gestures = Some(r.sb.join("gestures").into());
            assert_eq!(r.check(), Ok(Some((sb.clone(), sb.join("trash")))), "with a gesture folder inside");
            let bench = check_env(&r.env, Some(&r.me), Build::Bench, || Ok(r.root.clone()));
            assert!(matches!(bench, Ok(Some(_))), "a bench build too");
        }

        #[test]
        fn a_sandbox_not_strictly_below_the_temp_root_is_refused() {
            // The env stays in the rig's sandbox: only where the sandbox is refuses.
            let mut r = rig();
            let beside = r.me.join("AppData").join("Local").join("Temp2").join("sb");
            let elsewhere = r.top.path().join("elsewhere");
            for d in [&beside, &elsewhere] {
                fs::create_dir_all(d).unwrap();
            }
            for sandbox in [r.root.clone(), r.root.parent().unwrap().to_path_buf(), r.me.clone(), beside, elsewhere] {
                r.env.sandbox = Some(sandbox.clone().into());
                let why = r.refused();
                assert!(why.starts_with(SANDBOX) && why.contains("isn't a folder of its own under"), "{}: {why}", sandbox.display());
            }
        }

        #[test]
        fn the_temp_root_is_matched_by_whole_names_in_exact_case() {
            let root = Path::new("/Users/me/AppData/Local/Temp");
            assert_eq!(in_a_temp_folder(&root.join("sb"), root), Ok(()));
            assert_eq!(in_a_temp_folder(&root.join("sb").join("deeper"), root), Ok(()));
            let out = [
                "/Users/me/AppData/Local/Temp",
                "/Users/me/AppData/Local",
                "/Users/me/AppData/Local/Temp2/sb",
                "/Users/me/AppData/Local/temp/sb",
                "/Users/me",
                "/",
            ];
            for dir in out {
                assert!(in_a_temp_folder(Path::new(dir), root).is_err(), "{dir}");
            }
        }

        #[test]
        fn the_account_home_is_matched_by_whole_names_in_any_case() {
            let home = Path::new("/Users/Me");
            for dir in ["/Users/Me", "/users/me", "/USERS", "/"] {
                assert!(is_or_holds(Path::new(dir), home), "{dir} is or holds it");
            }
            for dir in ["/Users/Me/AppData/Local/Temp/sb", "/users/me/appdata", "/Users/Me2", "/Users/Other"] {
                assert!(!is_or_holds(Path::new(dir), home), "{dir} neither is nor holds it");
            }
        }

        #[test]
        fn a_sandbox_that_is_or_holds_the_account_home_is_refused() {
            let mut r = rig();
            r.me = r.sb.clone();
            assert!(r.refused().contains("is or holds the account's home"), "{}", r.refused());
            fs::create_dir(r.sb.join("me")).unwrap();
            r.me = r.sb.join("me");
            assert!(r.refused().contains("is or holds the account's home"), "a folder down: {}", r.refused());
            // In other letter case: the same folder where names fold, as on Windows, and refused wherever they don't.
            r.me = PathBuf::from(fs::canonicalize(&r.sb).unwrap().to_string_lossy().to_uppercase());
            assert!(r.refused().contains("is or holds the account's home"), "other case: {}", r.refused());
        }

        #[test]
        fn an_unknown_account_home_is_refused() {
            let r = rig();
            let sb = fs::canonicalize(&r.sb).unwrap();
            let unknown = why(check_env(&r.env, None, Build::Debug, || Ok(r.root.clone())));
            assert!(unknown.contains("account's home can't be found"), "{unknown}");
            let empty = apart_from_the_account(&sb, Some(Path::new(""))).expect_err("an empty home");
            assert!(empty.contains("account's home"), "{empty}");
        }

        /// Breaks one variable of the rig's env, given a folder outside the sandbox.
        type Break = fn(&mut Env, &Path);

        #[test]
        fn each_variable_unset_empty_relative_or_outside_is_refused() {
            let out = tempfile::tempdir().unwrap();
            let cases: [(&str, Break); 15] = [
                (SANDBOX, |e, _| e.sandbox = Some("".into())),
                (SANDBOX, |e, _| e.sandbox = Some("sb".into())),
                (HOME_OVERRIDE, |e, _| e.home = None),
                (HOME_OVERRIDE, |e, _| e.home = Some("".into())),
                (HOME_OVERRIDE, |e, _| e.home = Some("home".into())),
                (HOME_OVERRIDE, |e, o| e.home = Some(o.into())),
                ("TEMP", |e, _| e.tmpdir = None),
                ("TEMP", |e, _| e.tmpdir = Some("".into())),
                ("TEMP", |e, o| e.tmpdir = Some(o.into())),
                ("TMP", |e, _| e.tmp = None),
                ("TMP", |e, _| e.tmp = Some("".into())),
                ("TMP", |e, _| e.tmp = Some("tmp".into())),
                ("TMP", |e, o| e.tmp = Some(o.into())),
                (TRASH_DIR, |e, o| e.trash_dir = Some(o.into())),
                (RECORD_GESTURES, |e, o| e.record_gestures = Some(o.into())),
            ];
            for (i, (name, break_it)) in cases.into_iter().enumerate() {
                let mut r = rig();
                break_it(&mut r.env, out.path());
                let why = r.refused();
                assert!(why.starts_with(name), "case {i} ({name}): {why}");
            }
        }

        #[test]
        fn the_temp_root_is_looked_up_only_once_the_env_has_passed() {
            let r = rig();
            let unlooked = || -> Result<PathBuf, String> { panic!("the temp root was looked up") };
            assert!(matches!(check_env(&Env::default(), None, Build::Debug, unlooked), Ok(None)), "neither variable: off");
            let release = why(check_env(&r.env, Some(&r.me), Build::Release, unlooked));
            assert!(release.contains("release build"), "{release}");
            let bench = why(check_env(&Env::default(), None, Build::Bench, unlooked));
            assert!(bench.contains("bench build"), "{bench}");
            let alone = why(check_env(&Env { sandbox: None, ..r.env.clone() }, Some(&r.me), Build::Debug, unlooked));
            assert!(alone.contains(SANDBOX), "the trash alone: {alone}");
            let no_tmp = why(check_env(&Env { tmp: None, ..r.env.clone() }, Some(&r.me), Build::Debug, unlooked));
            assert!(no_tmp.starts_with("TMP"), "{no_tmp}");
            let lost = why(check_env(&r.env, Some(&r.me), Build::Debug, || Err("no temp folder here".into())));
            assert!(lost.contains("no temp folder here"), "{lost}");
        }
    }
}

/// `path` resolved (`resolve`), when that is inside `sandbox` (canonical); else an Err naming it as `what`.
fn inside(what: &str, path: &Path, sandbox: &Path) -> Result<PathBuf, String> {
    let at = resolve(path).map_err(|why| format!("{what} ({}) {why}", path.display()))?;
    if at.starts_with(sandbox) {
        Ok(at)
    } else {
        Err(format!("{what} ({}) is outside the sandbox ({}): it resolves to {}", path.display(), sandbox.display(), at.display()))
    }
}

/// `path` as the OS would resolve it once made: canonical when it exists; when it doesn't, its deepest existing
/// ancestor canonical with the rest appended, so a link on the way is followed. The Err (a phrase to follow the path)
/// is for a path that can't be judged: empty or relative, something there that doesn't resolve (a link to nothing, a
/// loop, no permission), or a part not made yet that isn't a plain name (a `..` that would climb out once made).
fn resolve(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("is empty".into());
    }
    if !path.is_absolute() {
        return Err("isn't absolute".into());
    }
    let mut rest: Vec<&OsStr> = Vec::new();
    let mut at = path;
    loop {
        match std::fs::canonicalize(at) {
            Ok(mut found) => {
                found.extend(rest.iter().rev());
                return Ok(found);
            }
            // Only nothing there at all is judged by the folder above it.
            Err(e) => match std::fs::symlink_metadata(at) {
                Err(m) if m.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(format!("can't be resolved: {} ({e})", at.display())),
            },
        }
        match (at.components().next_back(), at.parent()) {
            (Some(Component::Normal(name)), Some(parent)) => {
                rest.push(name);
                at = parent;
            }
            _ => return Err(format!("has a part not made yet that isn't a plain name: {}", at.display())),
        }
    }
}

/// The loaded settings' part of `check`: readable, and nothing that reaches outside the sandbox (a global shortcut,
/// a screen capture) or hides the panel on a focus blip (which would commit a waiting delete). The last rule protects
/// the automated runs (smoke, bench), which no one watches; a hand check is driven by hand and tests exactly that
/// behavior, so `handcheck` (the `NOTRINO_SANDBOX_HANDCHECK=1` opt-in) lifts it, and only it.
fn check_settings((s, unreadable): &(Settings, bool), handcheck: bool) -> Result<(), String> {
    let why = if *unreadable {
        "the settings file can't be read (the defaults would turn on the shortcut and screen capture)".to_string()
    } else if !s.hotkey.is_empty() {
        format!("the settings' hotkey is {:?}: a sandboxed run registers no shortcut", s.hotkey)
    } else if !s.hotkey_screenshot.is_empty() {
        format!("the settings' hotkey_screenshot is {:?}: a sandboxed run registers no shortcut", s.hotkey_screenshot)
    } else if s.precapture {
        "the settings' precapture is on: a sandboxed run never captures the screen".into()
    } else if s.screenshot_default {
        "the settings' screenshot_default is on: a sandboxed run never captures the screen".into()
    } else if s.ocr_enabled {
        "the settings' ocr_enabled is on: a sandboxed run never captures the screen".into()
    } else if s.window_behavior == WindowBehavior::HideOnClickAway && !handcheck {
        "the settings' window_behavior is hide_on_click_away: a focus blip would hide the panel".into()
    } else {
        return Ok(());
    };
    Err(why)
}

fn show(s: &OsStr) -> String {
    Path::new(s).display().to_string()
}

/// The scratch trash folder `enforce` kept: set only when the sandbox passed.
static TRASH: OnceLock<PathBuf> = OnceLock::new();

/// Reads the process's env and places and judges them for `build`; on Err prints "notrino sandbox: refusing: <why>" to
/// stderr and exits REFUSED_EXIT; on Sandboxed keeps the trash dir for `trash_dir`, then prints "notrino sandbox: on
/// <sandbox>" to stderr and logs the trace event `sandbox-on` `{"dir"}`. `main` runs it first, before the log, the
/// config migration and the instance lock, once `platform::app_paths` is known. It looks in the order `decide_with`
/// says.
pub fn enforce(build: Build) {
    match decide_with(&process_env(), build, account_home, process_places, process_loaded) {
        Ok(Verdict::Off) => {}
        Ok(Verdict::Sandboxed { dir, trash_dir }) => {
            let _ = TRASH.set(trash_dir);
            // The guard is on: the smoke script waits for this line, or the trace event, before any input. The trace
            // (when `NOTRINO_TRACE=1`) opens on its first event, here, in its folder just judged inside the sandbox.
            eprintln!("{}", on_line(&dir));
            trace::log_at("sandbox-on", trace::now_us(), &trace::extra_fragment(&on_event(&dir)));
        }
        Err(why) => {
            eprintln!("{}", refusal_line(&why));
            std::process::exit(REFUSED_EXIT);
        }
    }
}

/// Whether a helper run (`notrino --ocr <png>`, which `main` starts before `enforce`) may go on: always, as it always
/// has, except in a bench build, which needs both of the sandbox's variables set (and not empty). The helper reads only
/// the picture it is given, and a sandboxed app never starts it (the guard keeps OCR off), so a bench build has no
/// other reason to run it.
pub fn check_helper(env: &Env, build: Build) -> Result<(), String> {
    let set = |v: &Option<OsString>| v.as_ref().is_some_and(|v| !v.is_empty());
    if build != Build::Bench || (set(&env.sandbox) && set(&env.trash_dir)) {
        return Ok(());
    }
    Err(format!("this is a bench build, whose --ocr helper runs only in a sandbox ({SANDBOX} and {TRASH_DIR} aren't both set)"))
}

/// `check_helper` on the process's env: on Err prints "notrino sandbox: refusing: <why>" to stderr and exits
/// REFUSED_EXIT. `main` runs it first in its `--ocr` branch.
pub fn enforce_helper(build: Build) {
    if let Err(why) = check_helper(&process_env(), build) {
        eprintln!("{}", refusal_line(&why));
        std::process::exit(REFUSED_EXIT);
    }
}

/// The process env the guard looks at (`Env`).
#[cfg(unix)]
fn process_env() -> Env {
    Env {
        sandbox: std::env::var_os(SANDBOX),
        trash_dir: std::env::var_os(TRASH_DIR),
        home: std::env::var_os("HOME"),
        cf_home: std::env::var_os("CFFIXED_USER_HOME"),
        tmpdir: std::env::var_os("TMPDIR"),
        tmp: None,
        record_gestures: std::env::var_os(RECORD_GESTURES),
        handcheck: std::env::var_os(HANDCHECK),
    }
}

/// The process env the guard looks at (`Env`), on Windows: `NOTRINO_HOME` (which moves the app's folders, as `HOME`
/// does on unix) as `home`, `TEMP` as `tmpdir` and `TMP` as `tmp`; no `cf_home`.
#[cfg(windows)]
fn process_env() -> Env {
    Env {
        sandbox: std::env::var_os(SANDBOX),
        trash_dir: std::env::var_os(TRASH_DIR),
        home: std::env::var_os(notrino_core::places::HOME_OVERRIDE),
        cf_home: None,
        tmpdir: std::env::var_os("TEMP"),
        tmp: std::env::var_os("TMP"),
        record_gestures: std::env::var_os(RECORD_GESTURES),
        handcheck: std::env::var_os(HANDCHECK),
    }
}

/// The stderr line of a launch the guard let through: `notrino sandbox: on <the sandbox, canonical>`.
fn on_line(dir: &Path) -> String {
    format!("notrino sandbox: on {}", dir.display())
}

/// The stderr line of a refusal: `notrino sandbox: refusing: <why>`.
fn refusal_line(why: &str) -> String {
    format!("notrino sandbox: refusing: {why}")
}

/// The `sandbox-on` trace event's fields: `{"dir": <the sandbox, canonical>}`.
fn on_event(dir: &Path) -> serde_json::Value {
    serde_json::json!({ "dir": dir.to_string_lossy() })
}

/// `check`, looking only as far as each step allows: with neither variable set, nothing at all (a bench build refuses
/// then, before anything is looked at). Then the account's home (`account`) and the env (`check_env`); then the
/// path-only places (`places`, given the canonical sandbox), which must be inside the sandbox, with no bundle
/// (`check_paths`); only then are the state and settings files read (`loaded`: the last good root, and
/// `settings_or_last_good`'s pair). Until a step passes, what the next would read could be the real home's (an empty
/// `HOME`, a sandbox that holds the home, a link out of the sandbox).
fn decide_with(
    env: &Env,
    build: Build,
    account: impl FnOnce() -> Option<PathBuf>,
    places: impl FnOnce(&Path) -> Places,
    loaded: impl FnOnce() -> (Option<PathBuf>, (Settings, bool)),
) -> Result<Verdict, String> {
    if !asked(env, build)? {
        return Ok(Verdict::Off);
    }
    let account = account();
    let Some(sandbox) = check_env(env, account.as_deref(), build)? else { return Ok(Verdict::Off) };
    let mut places = Places { account_home: account, ..places(&sandbox.dir) };
    check_paths(&sandbox, &places)?;
    let (last_good, loaded) = loaded();
    places.last_good_root = last_good;
    check(env, &places, &loaded, build)
}

/// The process's path-only places, from the env (`places`), given the canonical `sandbox`. Nothing is read, and only the
/// config home looks at anything: it asks whether `Notrino` or `jot` is a folder in its folder, so it is asked only
/// once that folder is inside the sandbox (outside, the path alone is enough for the check to refuse).
fn process_places(sandbox: &Path) -> Places {
    let base = notrino_core::places::config_dir().unwrap_or_default();
    let config_home = if inside("", &base, sandbox).is_ok() { config::home() } else { base.join(config::HOME) };
    Places {
        config_home,
        cache_home: cache::home(),
        data_home: local::data_home(),
        log_dir: logfile::default_dir(),
        // No home: an empty path, which the check refuses.
        trace_dir: trace::dir().unwrap_or_default(),
        default_root: Settings::default().root,
        last_good_root: None,
        bundle: platform::app_paths().bundle.clone(),
        account_home: None,
    }
}

/// The process's state file's last good root, and its settings as `AppState::init` reads them.
fn process_loaded() -> (Option<PathBuf>, (Settings, bool)) {
    let state = statefile::load(&statefile::default_path());
    let loaded = appstate::settings_or_last_good(Settings::load(&Settings::default_path()), state.last_good_root.as_deref());
    (state.last_good_root, loaded)
}

/// The scratch trash folder of a sandboxed run (`enforce` passed: a debug or bench build); `None` otherwise, and so
/// always in a release build, whose guard never passes a sandbox.
pub fn trash_dir() -> Option<&'static Path> {
    TRASH.get().map(PathBuf::as_path)
}

/// `SyncHooks` whose `trash` renames into its folder as `<n>-<name>` (n from 0, skipping taken names), made when
/// missing. A name is never reused: nothing in the folder is replaced. iCloud's hidden versions are none, and no folder
/// is in iCloud (the trait's defaults).
pub struct ScratchTrash {
    dir: PathBuf,
    /// Held from picking a name to the rename, so two trashes at once never pick the same one.
    lock: Mutex<()>,
}

impl ScratchTrash {
    pub fn new(dir: PathBuf) -> ScratchTrash {
        ScratchTrash { dir, lock: Mutex::new(()) }
    }
}

impl SyncHooks for ScratchTrash {
    fn trash(&self, abs: &Path) -> io::Result<()> {
        let Some(name) = abs.file_name() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} has no name to trash it under", abs.display())));
        };
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // Nothing to move: the error a caller reads as gone, before the folder is made or a name taken.
        std::fs::symlink_metadata(abs)?;
        std::fs::create_dir_all(&self.dir)?;
        for n in 0u64.. {
            let mut free = OsString::from(format!("{n}-"));
            free.push(name);
            let to = self.dir.join(free);
            match std::fs::symlink_metadata(&to) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return std::fs::rename(abs, &to),
                Err(e) => return Err(e),
                Ok(_) => {}
            }
        }
        unreachable!("a free name below u64::MAX")
    }
}

/// The sync engine's hooks at launch: a scratch trash on `trash` when there is one (`trash_dir`), never asking `os`;
/// else `os()`, the system's.
pub fn launch_hooks(trash: Option<&Path>, os: impl FnOnce() -> Arc<dyn SyncHooks>) -> Arc<dyn SyncHooks> {
    match trash {
        Some(dir) => Arc::new(ScratchTrash::new(dir.to_path_buf())),
        None => os(),
    }
}

// macOS only: the unix guard's temp roots are macOS's (/private/var/folders, /private/tmp), so on Linux it refuses every
// sandbox. Windows has its own rules (`windows_rules`, `windows_tests`).
#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use notrino_core::config::WindowBehavior;
    use notrino_core::syncer::Syncer;

    use crate::appstate::AppState;
    use crate::note_actions::{stamp_of, trash_note_logic, Trashed};

    /// A sandbox `S` with `home`, `tmp`, `trash`, `notes` and the config home made, and the env, the places and the
    /// loaded settings all inside it. The other places aren't made yet. The account's home is a folder of its own,
    /// outside it.
    struct Fixture {
        s: tempfile::TempDir,
        _account: tempfile::TempDir,
        env: Env,
        places: Places,
        loaded: (Settings, bool),
    }

    impl Fixture {
        fn path(&self, rel: &str) -> PathBuf {
            self.s.path().join(rel)
        }

        fn check(&self) -> Result<Verdict, String> {
            check(&self.env, &self.places, &self.loaded, Build::Debug)
        }

        fn refused(&self) -> String {
            self.check().expect_err("refused")
        }
    }

    fn fixture() -> Fixture {
        fixture_at(tempfile::tempdir().unwrap())
    }

    /// `fixture`, with the sandbox `s`.
    fn fixture_at(s: tempfile::TempDir) -> Fixture {
        let p = s.path();
        let account = tempfile::tempdir().unwrap();
        fs::create_dir(account.path().join("me")).unwrap();
        for d in ["home", "tmp", "trash", "notes", "home/Library/Application Support/Notrino"] {
            fs::create_dir_all(p.join(d)).unwrap();
        }
        let home = p.join("home");
        let lib = home.join("Library");
        let env = Env {
            sandbox: Some(p.into()),
            trash_dir: Some(p.join("trash").into()),
            home: Some(home.clone().into()),
            cf_home: Some(home.clone().into()),
            tmpdir: Some(p.join("tmp").into()),
            tmp: None,
            record_gestures: None,
            handcheck: None,
        };
        let places = Places {
            config_home: lib.join("Application Support/Notrino"),
            cache_home: lib.join("Caches/Notrino"),
            data_home: lib.join("Application Support/Notrino"),
            log_dir: lib.join("Logs/Notrino"),
            trace_dir: lib.join("Logs/jot-spike"),
            default_root: home.join("Notrino"),
            last_good_root: None,
            bundle: None,
            account_home: Some(account.path().join("me")),
        };
        let settings = Settings {
            root: p.join("notes"),
            hotkey: String::new(),
            hotkey_screenshot: String::new(),
            precapture: false,
            screenshot_default: false,
            ocr_enabled: false,
            window_behavior: WindowBehavior::Normal,
            ..Default::default()
        };
        Fixture { s, _account: account, env, places, loaded: (settings, false) }
    }

    #[test]
    fn everything_inside_passes() {
        let mut f = fixture();
        f.places.last_good_root = Some(f.path("notes"));
        f.env.record_gestures = Some(f.path("gestures").into());
        let (dir, trash) = (fs::canonicalize(f.s.path()).unwrap(), fs::canonicalize(f.path("trash")).unwrap());
        assert_eq!(f.check(), Ok(Verdict::Sandboxed { dir, trash_dir: trash }));
    }

    #[test]
    fn without_either_variable_nothing_is_checked() {
        let out = tempfile::tempdir().unwrap();
        let o = out.path();
        let env = Env { home: Some("".into()), ..Default::default() };
        let places = Places {
            config_home: o.join("config"),
            cache_home: o.join("cache"),
            data_home: o.join("data"),
            log_dir: o.join("log"),
            trace_dir: o.join("trace"),
            default_root: o.join("Notrino"),
            last_good_root: Some(o.join("notes")),
            bundle: Some(o.join("Notrino.app")),
            account_home: None,
        };
        let unsafe_settings = Settings { root: o.join("notes"), precapture: true, ..Default::default() };
        assert_eq!(check(&env, &places, &(unsafe_settings.clone(), true), Build::Debug), Ok(Verdict::Off));
        assert_eq!(check(&env, &places, &(unsafe_settings, true), Build::Release), Ok(Verdict::Off), "a release build too");
    }

    #[test]
    fn a_trash_dir_without_the_sandbox_is_refused() {
        let mut f = fixture();
        f.env.sandbox = None;
        assert!(f.refused().contains(SANDBOX), "{}", f.refused());
    }

    #[test]
    fn the_sandbox_without_a_trash_dir_is_refused() {
        let mut f = fixture();
        f.env.trash_dir = None;
        assert!(f.refused().contains(TRASH_DIR), "{}", f.refused());
    }

    #[test]
    fn an_empty_home_is_refused() {
        let mut f = fixture();
        (f.env.home, f.env.cf_home) = (Some("".into()), Some("".into()));
        assert!(f.refused().contains("HOME"), "{}", f.refused());
        (f.env.home, f.env.cf_home) = (None, None);
        assert!(f.refused().contains("HOME"), "unset: {}", f.refused());
    }

    #[test]
    fn a_relative_home_is_refused() {
        let mut f = fixture();
        (f.env.home, f.env.cf_home) = (Some("home".into()), Some("home".into()));
        assert!(f.refused().contains("HOME"), "{}", f.refused());
    }

    #[test]
    fn a_home_outside_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let mut f = fixture();
        (f.env.home, f.env.cf_home) = (Some(out.path().into()), Some(out.path().into()));
        let why = f.refused();
        assert!(why.contains("HOME") && why.contains("outside"), "{why}");
    }

    #[test]
    fn a_cf_home_unlike_home_is_refused() {
        let mut f = fixture();
        f.env.cf_home = Some(f.path("home2").into());
        assert!(f.refused().contains("CFFIXED_USER_HOME"), "{}", f.refused());
        f.env.cf_home = None;
        assert!(f.refused().contains("CFFIXED_USER_HOME"), "unset: {}", f.refused());
    }

    #[test]
    fn an_unset_tmpdir_is_refused() {
        let mut f = fixture();
        f.env.tmpdir = None;
        assert!(f.refused().contains("TMPDIR"), "{}", f.refused());
        f.env.tmpdir = Some("".into());
        assert!(f.refused().contains("TMPDIR"), "empty: {}", f.refused());
    }

    #[test]
    fn a_tmpdir_outside_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let mut f = fixture();
        f.env.tmpdir = Some(out.path().into());
        let why = f.refused();
        assert!(why.contains("TMPDIR") && why.contains("outside"), "{why}");
    }

    /// Puts one place somewhere else.
    type SetPlace = fn(&mut Places, PathBuf);

    #[test]
    fn each_place_outside_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let o = out.path().join("x");
        let cases: [(&str, SetPlace); 7] = [
            ("config home", |p, o| p.config_home = o),
            ("cache home", |p, o| p.cache_home = o),
            ("data home", |p, o| p.data_home = o),
            ("log folder", |p, o| p.log_dir = o),
            ("trace folder", |p, o| p.trace_dir = o),
            ("default root", |p, o| p.default_root = o),
            ("last good root", |p, o| p.last_good_root = Some(o)),
        ];
        for (name, set) in cases {
            let mut f = fixture();
            set(&mut f.places, o.clone());
            let why = f.refused();
            assert!(why.contains(name) && why.contains("outside"), "{name}: {why}");
        }
    }

    #[test]
    fn a_relative_place_is_refused() {
        let mut f = fixture();
        f.places.cache_home = PathBuf::from("Library/Caches/Notrino");
        assert!(f.refused().contains("cache home"), "{}", f.refused());
        let mut f = fixture();
        f.places.trace_dir = PathBuf::new();
        assert!(f.refused().contains("trace folder"), "empty: {}", f.refused());
    }

    #[test]
    fn a_notes_root_outside_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let mut f = fixture();
        f.loaded.0.root = out.path().to_path_buf();
        let why = f.refused();
        assert!(why.contains("notes root") && why.contains("outside"), "{why}");
    }

    #[test]
    fn a_root_symlinked_out_of_the_sandbox_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let f = fixture();
        fs::remove_dir(f.path("notes")).unwrap();
        symlink(out.path(), f.path("notes")).unwrap();
        let why = f.refused();
        assert!(why.contains("notes root") && why.contains("outside"), "{why}");
    }

    #[test]
    fn a_dangling_symlink_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let f = fixture();
        fs::remove_dir(f.path("notes")).unwrap();
        symlink(out.path().join("missing"), f.path("notes")).unwrap();
        assert!(f.refused().contains("notes root"), "a link to nothing yet: {}", f.refused());
        let mut f = fixture();
        symlink(out.path().join("missing"), f.path("link")).unwrap();
        f.places.cache_home = f.path("link/Notrino");
        assert!(f.refused().contains("cache home"), "a path through it: {}", f.refused());
    }

    #[test]
    fn a_trash_dir_symlinked_out_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let f = fixture();
        fs::remove_dir(f.path("trash")).unwrap();
        symlink(out.path(), f.path("trash")).unwrap();
        let why = f.refused();
        assert!(why.contains(TRASH_DIR) && why.contains("outside"), "{why}");
    }

    #[test]
    fn places_not_yet_made_are_judged_by_their_parent() {
        let out = tempfile::tempdir().unwrap();
        let f = fixture();
        fs::create_dir_all(f.path("home/Library/Caches")).unwrap();
        assert!(!f.places.cache_home.exists());
        assert!(matches!(f.check(), Ok(Verdict::Sandboxed { .. })), "{:?}", f.check());
        let mut f = fixture();
        f.places.cache_home = out.path().join("Caches/Notrino");
        assert!(f.refused().contains("cache home"), "under an outside parent: {}", f.refused());
        // A missing place under a link inside that points outside: judged where the link points.
        let f = fixture();
        symlink(out.path(), f.path("home/Library/Caches")).unwrap();
        assert!(f.refused().contains("cache home"), "under a linked parent: {}", f.refused());
    }

    #[test]
    fn a_missing_tail_that_climbs_out_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let mut f = fixture();
        // `S/missing/../..` names S's parent once `missing` is made.
        let climb = f.s.path().join("missing").join("..").join("..").join(out.path().file_name().unwrap());
        f.places.default_root = climb;
        assert!(f.refused().contains("default root"), "{}", f.refused());
    }

    #[test]
    fn a_sandbox_that_isnt_a_real_folder_is_refused() {
        let mut f = fixture();
        f.env.sandbox = Some("".into());
        assert!(f.refused().contains(SANDBOX), "empty: {}", f.refused());
        f.env.sandbox = Some("sandbox".into());
        assert!(f.refused().contains(SANDBOX), "relative: {}", f.refused());
        f.env.sandbox = Some(f.path("missing").into());
        assert!(f.refused().contains(SANDBOX), "missing: {}", f.refused());
    }

    #[test]
    fn a_gesture_folder_outside_is_refused() {
        let out = tempfile::tempdir().unwrap();
        let mut f = fixture();
        f.env.record_gestures = Some(out.path().into());
        let why = f.refused();
        assert!(why.contains(RECORD_GESTURES) && why.contains("outside"), "{why}");
        f.env.record_gestures = Some("".into());
        assert!(f.check().is_ok(), "empty is off, as the recorder reads it: {:?}", f.check());
    }

    #[test]
    fn a_sandbox_at_the_root_is_refused() {
        let mut f = fixture();
        f.env.sandbox = Some("/".into());
        let why = f.refused();
        assert!(why.contains(SANDBOX) && why.contains("is /"), "{why}");
    }

    #[test]
    fn a_sandbox_that_holds_the_account_home_is_refused() {
        // Everything else is inside the sandbox: only the account's home, one level down, gives it away.
        let mut f = fixture();
        fs::create_dir(f.path("me")).unwrap();
        f.places.account_home = Some(f.path("me"));
        let why = f.refused();
        assert!(why.contains("account's home"), "{why}");
    }

    #[test]
    fn a_sandbox_that_is_the_account_home_is_refused() {
        let mut f = fixture();
        f.places.account_home = Some(f.s.path().to_path_buf());
        let why = f.refused();
        assert!(why.contains("account's home"), "{why}");
        // Named another way (a trailing `/.`, in other letter case): still the same folder.
        f.places.account_home = Some(f.s.path().join("."));
        assert!(f.refused().contains("account's home"), "{}", f.refused());
        let upper = PathBuf::from(fs::canonicalize(f.s.path()).unwrap().to_string_lossy().to_uppercase());
        f.places.account_home = Some(upper);
        assert!(f.check().is_err(), "other case: {:?}", f.check());
    }

    #[test]
    fn a_sandbox_inside_the_account_home_is_refused() {
        // A folder of the account's home is the account's: the home is the temp folder the sandbox is made in.
        let mut f = fixture();
        f.places.account_home = Some(f.s.path().parent().unwrap().to_path_buf());
        let why = f.refused();
        assert!(why.contains("is inside the account's home"), "{why}");
    }

    #[test]
    fn a_sandbox_inside_the_account_home_by_another_name_is_refused() {
        // The home named by its data-volume path: only identity sees the sandbox is in it.
        let mut f = fixture();
        let parent = fs::canonicalize(f.s.path().parent().unwrap()).unwrap();
        let mut alias = PathBuf::from("/System/Volumes/Data");
        alias.extend(parent.components().skip(1));
        if !alias.is_dir() {
            return eprintln!("no /System/Volumes/Data here; skipped");
        }
        f.places.account_home = Some(alias);
        let why = f.refused();
        assert!(why.contains("is inside the account's home"), "{why}");
    }

    #[test]
    fn a_sandbox_outside_the_temp_folders_is_refused() {
        // Each holds the real home under some name, or is one of the temp roots itself.
        let tmp = tempfile::tempdir().unwrap();
        let in_tmp = format!("/.nofollow{}", fs::canonicalize(tmp.path()).unwrap().display());
        let cases = [
            ("/System", "isn't a folder of its own under"),
            ("/private/tmp", "isn't a folder of its own under"),
            ("/private/var/folders", "isn't a folder of its own under"),
            ("/private/var", "isn't a folder of its own under"),
            ("/.nofollow", "starts with the hidden folder"),
            ("/.nofollow/System", "starts with the hidden folder"),
            ("/.nofollow/System/Volumes/Data", "starts with the hidden folder"),
            (in_tmp.as_str(), "starts with the hidden folder"),
            ("/.vol", "starts with the hidden folder"),
        ];
        for (sandbox, said) in cases {
            if !Path::new(sandbox).is_dir() {
                eprintln!("no {sandbox} here; skipped");
                continue;
            }
            let mut f = fixture();
            named_under(&mut f, Path::new(sandbox));
            let why = f.refused();
            assert!(why.contains(said), "{sandbox}: {why}");
        }
    }

    #[test]
    fn a_sandbox_in_either_temp_folder_passes() {
        // `tempfile::tempdir()` is under /private/var/folders here (TMPDIR); `mktemp -d` with no TMPDIR, /private/tmp.
        let f = fixture();
        assert!(fs::canonicalize(f.s.path()).unwrap().starts_with("/private/var/folders"), "{}", f.s.path().display());
        assert!(matches!(f.check(), Ok(Verdict::Sandboxed { .. })), "{:?}", f.check());
        let f = fixture_at(tempfile::tempdir_in("/private/tmp").unwrap());
        assert!(matches!(f.check(), Ok(Verdict::Sandboxed { .. })), "{:?}", f.check());
    }

    #[test]
    fn an_unknown_account_home_is_refused() {
        let mut f = fixture();
        f.places.account_home = None;
        assert!(f.refused().contains("account's home"), "{}", f.refused());
        f.places.account_home = Some("".into());
        assert!(f.refused().contains("account's home"), "empty: {}", f.refused());
    }

    #[test]
    fn the_account_home_comes_from_the_user_database() {
        // Only the user database is read, never the folder.
        let home = account_home().expect("this account has a home");
        assert!(home.is_absolute(), "{}", home.display());
    }

    /// The sandbox's own folder under its `/System/Volumes/Data` name (macOS firmlinks the data volume's folders there),
    /// or `None` where there is no such name.
    fn data_volume_name(f: &Fixture) -> Option<PathBuf> {
        let canonical = fs::canonicalize(f.s.path()).unwrap();
        let mut alias = PathBuf::from("/System/Volumes/Data");
        alias.extend(canonical.components().skip(1));
        alias.is_dir().then_some(alias)
    }

    #[test]
    fn identity_sees_through_a_firmlink() {
        let f = fixture();
        let Some(alias) = data_volume_name(&f) else { return eprintln!("no /System/Volumes/Data here; skipped") };
        assert_ne!(fs::canonicalize(&alias).unwrap(), fs::canonicalize(f.s.path()).unwrap(), "canonicalize keeps the alias");
        assert!(same_folder(&alias, f.s.path()));
        fs::create_dir(f.path("me")).unwrap();
        let home = fs::canonicalize(f.path("me")).unwrap();
        assert!(holders(&home).contains(&ident(&alias).unwrap()), "the alias holds the home, by identity");
        assert!(!holders(&home).contains(&ident(&f.path("home")).unwrap()), "a folder beside it doesn't");
    }

    #[test]
    fn a_firmlink_alias_of_the_account_home_is_refused() {
        let mut f = fixture();
        let Some(alias) = data_volume_name(&f) else { return eprintln!("no /System/Volumes/Data here; skipped") };
        f.places.account_home = Some(f.s.path().to_path_buf());
        named_under(&mut f, &alias);
        assert!(f.refused().contains(SANDBOX), "{}", f.refused());
        // Inside it too, the account's home a folder down: still the home's folder.
        fs::create_dir(f.path("me")).unwrap();
        f.places.account_home = Some(f.path("me"));
        assert!(f.refused().contains(SANDBOX), "{}", f.refused());
    }

    /// The fixture's env all named under `alias`, the sandbox's other name.
    fn named_under(f: &mut Fixture, alias: &Path) {
        f.env.sandbox = Some(alias.into());
        (f.env.home, f.env.cf_home) = (Some(alias.join("home").into()), Some(alias.join("home").into()));
        f.env.tmpdir = Some(alias.join("tmp").into());
        f.env.trash_dir = Some(alias.join("trash").into());
    }

    #[test]
    fn a_sandbox_under_system_volumes_is_refused() {
        // The account's home is the fixture's own, unrelated folder, and the env is all under the sandbox: the path
        // alone refuses.
        let mut f = fixture();
        let Some(alias) = data_volume_name(&f) else { return eprintln!("no /System/Volumes/Data here; skipped") };
        named_under(&mut f, &alias);
        let why = f.refused();
        assert!(why.contains(&format!("is under {SYSTEM_VOLUMES}")), "{why}");
    }

    #[test]
    fn an_account_home_named_through_a_firmlink_is_still_held() {
        // The user database could name the home by its data-volume path: the sandbox holds it all the same.
        let mut f = fixture();
        let Some(alias) = data_volume_name(&f) else { return eprintln!("no /System/Volumes/Data here; skipped") };
        f.places.account_home = Some(alias.join("me"));
        fs::create_dir(f.path("me")).unwrap();
        let why = f.refused();
        assert!(why.contains("is or holds the account's home"), "{why}");
    }

    #[test]
    fn a_link_out_of_the_sandbox_is_refused_before_anything_is_read() {
        // `S/home/Library` points at another folder (in a real run, it could be the real `~/Library`): the config home
        // is refused, and neither the state file nor the settings are read.
        let out = tempfile::tempdir().unwrap();
        let f = fixture();
        fs::remove_dir_all(f.path("home/Library")).unwrap();
        symlink(out.path(), f.path("home/Library")).unwrap();
        let read = || -> (Option<PathBuf>, (Settings, bool)) { panic!("the state or settings were read") };
        let why = decide_with(&f.env, Build::Debug, || f.places.account_home.clone(), |_| f.places.clone(), read).unwrap_err();
        assert!(why.contains("the config home") && why.contains("outside"), "{why}");
    }

    #[test]
    fn a_bundle_is_refused_before_anything_is_read() {
        let mut f = fixture();
        f.places.bundle = Some(f.path("Notrino.app"));
        let read = || -> (Option<PathBuf>, (Settings, bool)) { panic!("the state or settings were read") };
        let why = decide_with(&f.env, Build::Debug, || f.places.account_home.clone(), |_| f.places.clone(), read).unwrap_err();
        assert!(why.contains("bundle"), "{why}");
    }

    #[test]
    fn the_state_and_settings_are_read_once_the_paths_pass() {
        let f = fixture();
        let given = std::cell::Cell::new(None);
        let sandbox = fs::canonicalize(f.s.path()).unwrap();
        let places = |dir: &Path| {
            given.set(Some(dir.to_path_buf()));
            f.places.clone()
        };
        let read = || (Some(f.path("notes")), f.loaded.clone());
        let v = decide_with(&f.env, Build::Debug, || f.places.account_home.clone(), places, read);
        assert!(matches!(v, Ok(Verdict::Sandboxed { ref dir, .. }) if *dir == sandbox), "{v:?}");
        assert_eq!(given.take(), Some(sandbox), "the places are given the canonical sandbox");
        // What was read is still judged: an outside last good root, or unsafe settings.
        let out = tempfile::tempdir().unwrap();
        let read = || (Some(out.path().to_path_buf()), f.loaded.clone());
        let why = decide_with(&f.env, Build::Debug, || f.places.account_home.clone(), |_| f.places.clone(), read).unwrap_err();
        assert!(why.contains("last good root"), "{why}");
        let unsafe_settings = (Settings { precapture: true, ..f.loaded.0.clone() }, false);
        let read = || (None, unsafe_settings.clone());
        let why = decide_with(&f.env, Build::Debug, || f.places.account_home.clone(), |_| f.places.clone(), read).unwrap_err();
        assert!(why.contains("precapture"), "{why}");
    }

    #[test]
    fn without_either_variable_nothing_is_looked_up() {
        let env = Env { home: Some("".into()), ..Default::default() };
        let v = decide_with(
            &env,
            Build::Release,
            || panic!("the account's home was looked up"),
            |_| panic!("the places were built"),
            || panic!("the state or settings were read"),
        );
        assert_eq!(v, Ok(Verdict::Off));
    }

    #[test]
    fn the_guard_says_it_is_on() {
        let dir = Path::new("/private/var/folders/x/T/tmp.abc");
        assert_eq!(on_line(dir), "notrino sandbox: on /private/var/folders/x/T/tmp.abc");
        assert_eq!(refusal_line("HOME isn't set"), "notrino sandbox: refusing: HOME isn't set");
        let line: serde_json::Value =
            serde_json::from_str(&format!("{{\"ev\":\"sandbox-on\"{}}}", crate::trace::extra_fragment(&on_event(dir)))).unwrap();
        assert_eq!(line["dir"], "/private/var/folders/x/T/tmp.abc");
    }

    #[test]
    fn a_bundle_is_refused() {
        let mut f = fixture();
        f.places.bundle = Some(f.path("Notrino.app"));
        assert!(f.refused().contains("bundle"), "{}", f.refused());
    }

    #[test]
    fn unreadable_settings_are_refused() {
        let mut f = fixture();
        f.loaded.1 = true;
        assert!(f.refused().contains("settings"), "{}", f.refused());
    }

    /// Turns one setting unsafe.
    type SetSetting = fn(&mut Settings);

    #[test]
    fn each_unsafe_setting_is_refused() {
        let cases: [(&str, SetSetting); 6] = [
            ("hotkey", |s| s.hotkey = "CmdOrCtrl+Shift+Space".into()),
            ("hotkey_screenshot", |s| s.hotkey_screenshot = "CmdOrCtrl+Shift+S".into()),
            ("precapture", |s| s.precapture = true),
            ("screenshot_default", |s| s.screenshot_default = true),
            ("ocr_enabled", |s| s.ocr_enabled = true),
            ("window_behavior", |s| s.window_behavior = WindowBehavior::HideOnClickAway),
        ];
        for (name, set) in cases {
            let mut f = fixture();
            set(&mut f.loaded.0);
            let why = f.refused();
            assert!(why.contains(name), "{name}: {why}");
        }
        let mut f = fixture();
        f.loaded.0.window_behavior = WindowBehavior::AlwaysOnTop;
        assert!(f.check().is_ok(), "always on top is fine: {:?}", f.check());
    }

    #[test]
    fn a_hand_check_may_hide_on_click_away_and_nothing_else_is_relaxed() {
        let mut f = fixture();
        f.loaded.0.window_behavior = WindowBehavior::HideOnClickAway;
        assert!(f.refused().contains("window_behavior"), "{}", f.refused());
        f.env.handcheck = Some("1".into());
        assert!(f.check().is_ok(), "the opt-in allows it: {:?}", f.check());
        // Only the value 1 counts, and no other rule is relaxed.
        f.env.handcheck = Some("0".into());
        assert!(f.refused().contains("window_behavior"), "{}", f.refused());
        f.env.handcheck = Some("1".into());
        f.loaded.0.hotkey = "CmdOrCtrl+Shift+Space".into();
        assert!(f.refused().contains("hotkey"), "{}", f.refused());
        f.loaded.0.hotkey.clear();
        f.loaded.0.ocr_enabled = true;
        assert!(f.refused().contains("ocr_enabled"), "{}", f.refused());
    }

    #[test]
    fn a_release_build_refuses_either_variable() {
        let f = fixture();
        let release = |env: &Env| check(env, &f.places, &f.loaded, Build::Release);
        assert!(release(&f.env).unwrap_err().contains("release"), "everything inside");
        assert!(release(&Env { trash_dir: None, ..f.env.clone() }).unwrap_err().contains("release"), "the sandbox alone");
        assert!(release(&Env { sandbox: None, ..f.env.clone() }).unwrap_err().contains("release"), "the trash alone");
    }

    #[test]
    fn a_bench_build_refuses_without_a_sandbox() {
        let f = fixture();
        let read = || -> (Option<PathBuf>, (Settings, bool)) { panic!("nothing is read before the refusal") };
        let why = decide_with(&Env::default(), Build::Bench, || panic!("nor the account"), |_| f.places.clone(), read).unwrap_err();
        assert!(why.contains("bench build") && why.contains(SANDBOX), "{why}");
    }

    #[test]
    fn a_bench_build_runs_where_a_debug_build_would() {
        let f = fixture();
        let dir = fs::canonicalize(f.s.path()).unwrap();
        assert_eq!(check(&f.env, &f.places, &f.loaded, Build::Bench), Ok(Verdict::Sandboxed { trash_dir: dir.join("trash"), dir }));
        assert!(check(&f.env, &f.places, &f.loaded, Build::Release).is_err(), "a release build without the feature still refuses");
    }

    #[test]
    fn a_bench_build_checks_everything_a_debug_build_checks() {
        let mut f = fixture();
        f.loaded.0.hotkey = "CmdOrCtrl+Shift+Space".into();
        assert!(check(&f.env, &f.places, &f.loaded, Build::Bench).unwrap_err().contains("hotkey"));
    }

    /// The env steps are where the build is asked (`check_env`): a bench build runs them all, as a debug build does.
    #[test]
    fn a_bench_build_refuses_an_escape_in_the_env() {
        let bench = |f: &Fixture| check(&f.env, &f.places, &f.loaded, Build::Bench);
        let mut f = fixture();
        (f.env.home, f.env.cf_home) = (Some("".into()), Some("".into()));
        assert!(bench(&f).unwrap_err().contains("HOME"), "an empty HOME: {:?}", bench(&f));
        let mut f = fixture();
        f.env.sandbox = None;
        assert!(bench(&f).unwrap_err().contains(SANDBOX), "the trash alone: {:?}", bench(&f));
        let mut f = fixture();
        named_under(&mut f, Path::new("/private/tmp"));
        assert!(bench(&f).unwrap_err().contains("isn't a folder of its own under"), "a temp root itself: {:?}", bench(&f));
    }

    #[test]
    fn a_bench_helper_runs_only_under_the_sandbox_env() {
        let f = fixture();
        for build in [Build::Debug, Build::Release] {
            assert_eq!(check_helper(&Env::default(), build), Ok(()), "{build:?}, bare: as today");
            assert_eq!(check_helper(&f.env, build), Ok(()), "{build:?}, sandboxed: as today");
        }
        let why = check_helper(&Env::default(), Build::Bench).unwrap_err();
        assert!(why.contains("bench build") && why.contains("--ocr") && why.contains(SANDBOX), "{why}");
        assert!(check_helper(&Env { trash_dir: None, ..f.env.clone() }, Build::Bench).is_err(), "the sandbox alone");
        assert!(check_helper(&Env { sandbox: None, ..f.env.clone() }, Build::Bench).is_err(), "the trash alone");
        assert!(check_helper(&Env { sandbox: Some("".into()), ..f.env.clone() }, Build::Bench).is_err(), "an empty sandbox");
        assert_eq!(check_helper(&f.env, Build::Bench), Ok(()), "under the sandbox's env");
    }

    #[test]
    fn a_scratch_trash_moves_into_its_folder() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("trash")).unwrap();
        fs::write(d.path().join("n.md"), "note").unwrap();
        ScratchTrash::new(d.path().join("trash")).trash(&d.path().join("n.md")).unwrap();
        assert_eq!(fs::read_to_string(d.path().join("trash/0-n.md")).unwrap(), "note");
        assert!(!d.path().join("n.md").exists());
    }

    #[test]
    fn a_taken_name_gets_the_next_number() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("trash")).unwrap();
        fs::write(d.path().join("trash/0-n.md"), "older").unwrap();
        fs::write(d.path().join("n.md"), "newer").unwrap();
        let trash = ScratchTrash::new(d.path().join("trash"));
        trash.trash(&d.path().join("n.md")).unwrap();
        assert_eq!(fs::read_to_string(d.path().join("trash/0-n.md")).unwrap(), "older", "never replaced");
        assert_eq!(fs::read_to_string(d.path().join("trash/1-n.md")).unwrap(), "newer");
        fs::create_dir(d.path().join("n.md")).unwrap();
        trash.trash(&d.path().join("n.md")).unwrap();
        assert!(d.path().join("trash/2-n.md").is_dir(), "a folder too");
    }

    #[test]
    fn a_missing_item_is_not_found() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("trash")).unwrap();
        let e = ScratchTrash::new(d.path().join("trash")).trash(&d.path().join("n.md")).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(fs::read_dir(d.path().join("trash")).unwrap().count(), 0);
    }

    #[test]
    fn launch_hooks_with_a_trash_dir_never_ask_the_os() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("trash")).unwrap();
        fs::write(d.path().join("n.md"), "note").unwrap();
        let hooks = launch_hooks(Some(&d.path().join("trash")), || panic!("the OS hooks were asked for"));
        hooks.trash(&d.path().join("n.md")).unwrap();
        assert!(d.path().join("trash/0-n.md").is_file() && !d.path().join("n.md").exists());
        assert!(!hooks.in_icloud(d.path()) && hooks.hidden_versions(&d.path().join("trash/0-n.md")).is_empty());
    }

    /// Hooks that count their trash calls and touch nothing.
    struct Counting(AtomicUsize);

    impl SyncHooks for Counting {
        fn trash(&self, _abs: &Path) -> std::io::Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[test]
    fn launch_hooks_without_one_use_the_os() {
        let d = tempfile::tempdir().unwrap();
        let os = Arc::new(Counting(AtomicUsize::new(0)));
        let given = os.clone();
        let hooks = launch_hooks(None, move || given as Arc<dyn SyncHooks>);
        hooks.trash(&d.path().join("n.md")).unwrap();
        assert_eq!(os.0.load(Ordering::SeqCst), 1);
    }

    /// At 0 days a delete goes to the Trash: here, the scratch one.
    #[test]
    fn a_delete_with_the_scratch_trash_lands_in_its_folder() {
        const A: &str = "2026/11/a.md";
        let (d, bin) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir_all(d.path().join("2026/11/a.assets")).unwrap();
        fs::write(d.path().join(A), "Trip\n\n![](a.assets/x.png)\n").unwrap();
        fs::write(d.path().join("2026/11/a.assets/x.png"), "png x").unwrap();
        let s = Settings { root: d.path().to_path_buf(), deleted_days: 0, ..Default::default() };
        let mut st = AppState::open(s).unwrap();
        let hooks: Arc<dyn SyncHooks> = Arc::new(ScratchTrash::new(bin.path().to_path_buf()));
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), hooks));
        let seen = stamp_of(&d.path().join(A)).unwrap();
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(fs::read_to_string(bin.path().join("0-a.md")).unwrap(), "Trip\n\n![](a.assets/x.png)\n");
        // Numbered per name: the folder's first is 0 too.
        assert_eq!(fs::read_to_string(bin.path().join("0-a.assets/x.png")).unwrap(), "png x");
        assert!(!d.path().join(A).exists() && !d.path().join("2026/11/a.assets").exists());
    }

    /// At the default 30 days (the smoke run's), the scratch trash stays empty: the note and its pictures wait in
    /// Recently Deleted, in the notes folder.
    #[test]
    fn a_delete_at_30_days_leaves_the_scratch_trash_empty() {
        const A: &str = "2026/11/a.md";
        let (d, bin) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir_all(d.path().join("2026/11/a.assets")).unwrap();
        fs::write(d.path().join(A), "Trip\n\n![](a.assets/x.png)\n").unwrap();
        fs::write(d.path().join("2026/11/a.assets/x.png"), "png x").unwrap();
        let mut st = AppState::open(Settings { root: d.path().to_path_buf(), ..Default::default() }).unwrap();
        let hooks: Arc<dyn SyncHooks> = Arc::new(ScratchTrash::new(bin.path().to_path_buf()));
        st.syncer = Arc::new(Syncer::new(st.store.clone(), st.history.clone(), hooks));
        let seen = stamp_of(&d.path().join(A)).unwrap();
        assert_eq!(trash_note_logic(&st, Path::new(A), &seen).unwrap(), Trashed::Done);
        assert_eq!(fs::read_dir(bin.path()).unwrap().count(), 0, "the scratch trash is empty");
        assert_eq!(crate::note_actions::waiting(&st), ["2026/11/a.assets/x.png", A]);
        assert!(!d.path().join(A).exists() && !d.path().join("2026/11/a.assets").exists());
    }
}

// Windows only: the system's own temp root (`LocalAppData\Temp`) and profile folder, through `check`.
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::fs;

    use notrino_core::config::WindowBehavior;
    use notrino_core::places;

    /// A sandbox under the system's real temp root with `home`, `tmp`, `trash`, `notes` and the config home made, and
    /// the env, the places (Windows' folders under `home`) and the loaded settings all inside it. The account's home is
    /// the system's.
    struct Fixture {
        _s: tempfile::TempDir,
        env: Env,
        places: Places,
        loaded: (Settings, bool),
    }

    fn fixture() -> Fixture {
        let s = tempfile::tempdir_in(places::system_data_local_dir().unwrap().join("Temp")).unwrap();
        let p = s.path();
        let home = p.join("home");
        let (roaming, local) = (home.join("AppData").join("Roaming"), home.join("AppData").join("Local"));
        for d in [home.clone(), p.join("tmp"), p.join("trash"), p.join("notes"), roaming.join("Notrino")] {
            fs::create_dir_all(d).unwrap();
        }
        let env = Env {
            sandbox: Some(p.into()),
            trash_dir: Some(p.join("trash").into()),
            home: Some(home.clone().into()),
            cf_home: None,
            tmpdir: Some(p.join("tmp").into()),
            tmp: Some(p.join("tmp").into()),
            record_gestures: None,
            handcheck: None,
        };
        let places = Places {
            config_home: roaming.join("Notrino"),
            cache_home: local.join("Notrino"),
            data_home: local.join("Notrino"),
            log_dir: local.join("Notrino").join("logs"),
            trace_dir: home.join("Library").join("Logs").join("jot-spike"),
            default_root: home.join("Notrino"),
            last_good_root: None,
            bundle: None,
            account_home: account_home(),
        };
        let settings = Settings {
            root: p.join("notes"),
            hotkey: String::new(),
            hotkey_screenshot: String::new(),
            precapture: false,
            screenshot_default: false,
            ocr_enabled: false,
            window_behavior: WindowBehavior::Normal,
            ..Default::default()
        };
        Fixture { _s: s, env, places, loaded: (settings, false) }
    }

    #[test]
    fn a_sandbox_under_the_temp_folder_passes() {
        let f = fixture();
        assert!(matches!(check(&f.env, &f.places, &f.loaded, Build::Debug), Ok(Verdict::Sandboxed { .. })));
    }

    /// Each made first, so the refusal is the Temp rule's and can't be that the folder doesn't resolve.
    #[test]
    fn a_sandbox_outside_the_temp_folder_is_refused() {
        let mut f = fixture();
        let outside = tempfile::tempdir_in(places::system_data_local_dir().unwrap()).unwrap();
        for (dir, what) in [(places::system_home_dir().unwrap(), "the account's home itself"), (outside.path().to_path_buf(), "a folder of its own outside Temp")] {
            assert!(dir.is_dir(), "{what}: {}", dir.display());
            f.env.sandbox = Some(dir.into());
            let why = check(&f.env, &f.places, &f.loaded, Build::Debug).expect_err(what);
            assert!(why.starts_with(SANDBOX) && why.contains("isn't a folder of its own under") && why.contains("the system's temp folder"), "{what}: {why}");
        }
    }

    /// The sandbox named another way: verbatim (`\\?\C:\…`) or with the drive letter in the other case, it is the
    /// same sandbox as by its plain name; through a share (`\\localhost\C$\…`) it is refused.
    #[test]
    fn a_verbatim_or_case_differing_root_is_the_same_sandbox() {
        let mut f = fixture();
        let plain = check(&f.env, &f.places, &f.loaded, Build::Debug).expect("by its plain name");
        let canonical = fs::canonicalize(f.env.sandbox.clone().unwrap()).unwrap();
        let drive_path = canonical.to_str().unwrap().strip_prefix(r"\\?\").expect("a canonical drive path is verbatim").to_string();
        let (drive, rest) = drive_path.split_at(1);
        let other = if drive == drive.to_uppercase() { drive.to_lowercase() } else { drive.to_uppercase() };
        for named in [format!(r"\\?\{drive_path}"), format!("{other}{rest}")] {
            f.env.sandbox = Some(named.clone().into());
            assert_eq!(check(&f.env, &f.places, &f.loaded, Build::Debug), Ok(plain.clone()), "{named}");
        }
        let share = format!(r"\\localhost\{drive}${}", rest.strip_prefix(':').unwrap());
        f.env.sandbox = Some(share.clone().into());
        let why = check(&f.env, &f.places, &f.loaded, Build::Debug).expect_err(&share);
        assert!(why.starts_with(SANDBOX), "{share}: {why}");
    }

    #[test]
    fn each_missing_or_outside_variable_is_refused() {
        for break_it in [
            (|e: &mut Env| e.home = None) as fn(&mut Env),
            |e| e.home = Some("home".into()),
            |e| e.tmpdir = None,
            |e| e.tmp = None,
            |e| e.tmp = Some(std::env::temp_dir().into()),
            |e| e.home = places::system_home_dir().map(Into::into),
        ] {
            let mut f = fixture();
            break_it(&mut f.env);
            assert!(check(&f.env, &f.places, &f.loaded, Build::Debug).is_err());
        }
    }

    #[test]
    fn a_place_outside_the_sandbox_is_refused() {
        let mut f = fixture();
        f.places.cache_home = places::system_data_local_dir().unwrap().join("Notrino");
        assert!(check(&f.env, &f.places, &f.loaded, Build::Debug).unwrap_err().contains("cache home"));
    }
}

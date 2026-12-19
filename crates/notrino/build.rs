//! Compiles the UI and stamps the build for Settings' About section: `NOTRINO_BUILD_HASH` (the short commit hash, empty
//! without git), `NOTRINO_BUILD_DIRTY` (`1` when tracked files had uncommitted changes, else empty; release builds only)
//! and `NOTRINO_BUILD_DATE` (the local day it ran, `YYYY-MM-DD`, or `SOURCE_DATE_EPOCH`'s).
//!
//! It runs again when a `.slint` file changes (slint-build's triggers) and when HEAD moves (a commit, a checkout, a
//! reset: the git dir's `HEAD`, its reflog and the branch's ref, which a worktree keeps in the common dir). A release
//! build also checks the tree for uncommitted changes, so it runs again when a source file of this crate, `notrino-app`
//! or `notrino-core` changes (those rebuild the app anyway); a debug build skips the check and those triggers, so an
//! edit costs no Slint compile. Staging changes neither the hash nor the check's answer, so the index is no trigger.
//! Nothing `cargo test` touches is among them, so a test run that changed nothing rebuilds nothing; git's own reads
//! here take no lock and never rewrite the index (`GIT_OPTIONAL_LOCKS=0`).

use std::path::PathBuf;
use std::process::Command;

fn main() {
    // Debug info is what lets the testing backend's element queries find items; debug builds only.
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let cfg = slint_build::CompilerConfiguration::new().with_debug_info(profile == "debug");
    slint_build::compile_with_config("ui/app.slint", cfg).unwrap();
    stamp(profile == "release");
}

/// `git <args>` in this crate's folder: its trimmed output when it ran and succeeded.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).env("GIT_OPTIONAL_LOCKS", "0").current_dir(manifest_dir()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default())
}

/// Stamps the build; `release` also checks the tree for uncommitted changes (and watches the sources for them).
fn stamp(release: bool) {
    let hash = git(&["rev-parse", "--short=7", "HEAD"]).filter(|h| h.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or_default();
    let dirty = release && !hash.is_empty() && git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    println!("cargo:rustc-env=NOTRINO_BUILD_HASH={hash}");
    println!("cargo:rustc-env=NOTRINO_BUILD_DIRTY={}", if dirty { "1" } else { "" });
    println!("cargo:rustc-env=NOTRINO_BUILD_DATE={}", date());
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");
    let here = manifest_dir();
    let mut watched = vec![here.join("build.rs")];
    if release {
        watched.extend([here.join("src"), here.join("ui"), here.join("../notrino-app/src"), here.join("../notrino-core/src")]);
    }
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        // `--git-dir` and `--git-common-dir` may be relative to this folder; a worktree's `.git` is a file naming its
        // git dir, and the branches live in the common dir.
        let (dir, common) = (here.join(dir), here.join(git(&["rev-parse", "--git-common-dir"]).unwrap_or_default()));
        watched.extend([dir.join("HEAD"), dir.join("logs").join("HEAD"), common.join("packed-refs")]);
        if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
            watched.push(common.join(branch));
        }
    }
    // A path that doesn't exist would rerun the script at every build.
    for p in watched.iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", p.display());
    }
}

/// `YYYY-MM-DD`: the local day now, or `SOURCE_DATE_EPOCH`'s (UTC) when set, for a reproducible build.
fn date() -> String {
    let epoch = std::env::var("SOURCE_DATE_EPOCH").ok().and_then(|s| s.trim().parse::<i64>().ok());
    match epoch.and_then(|s| chrono::DateTime::from_timestamp(s, 0)) {
        Some(at) => at.format("%Y-%m-%d").to_string(),
        None => chrono::Local::now().format("%Y-%m-%d").to_string(),
    }
}

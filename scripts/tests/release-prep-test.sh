#!/bin/bash
# Runs scripts/release-prep.sh against throwaway git repos (NOTRINO_RELEASE_ROOT), never this one. Each refusal exits 1
# with a one-line reason and leaves the repo as it was. A good run bumps both crates and the lock (unless they're at the
# version already: the first release), dates the CHANGELOG section, makes one commit and an annotated tag, and pushes
# nothing.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
prep="$root/scripts/release-prep.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

[ -f "$prep" ] || fail "scripts/release-prep.sh does not exist"

# Git without the user's own config (signing, hooks), so the fixtures behave the same everywhere.
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$tmp/gitconfig"
git config --file "$GIT_CONFIG_GLOBAL" user.name "Release Test"
git config --file "$GIT_CONFIG_GLOBAL" user.email "release-test@example.com"
git config --file "$GIT_CONFIG_GLOBAL" init.defaultBranch main
git config --file "$GIT_CONFIG_GLOBAL" advice.detachedHead false
export CARGO_NET_OFFLINE=true

today="$(date +%Y-%m-%d)"
trailer='Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>'
nl='
'

# changelog_with <section text>: the fixture's committed CHANGELOG with <section text> (may be empty) above 0.1.0's.
changelog_with() {
    printf '# Changelog\n\n%s## 0.1.0 — 2026-11-01\n\n- The first release.\n' "$1"
}

# make_fixture <dir> <version>: <dir>/repo on main with a two-crate workspace at <version>, its Cargo.lock and a
# CHANGELOG, all committed; <dir>/origin.git, a bare copy of it, is its 'origin'. Nothing is pushed or fetched.
make_fixture() {
    local dir="$1" version="$2" crate
    mkdir -p "$dir/repo"
    printf '[workspace]\nresolver = "2"\nmembers = ["crates/notrino-core", "crates/notrino"]\n' > "$dir/repo/Cargo.toml"
    for crate in notrino-core notrino; do
        mkdir -p "$dir/repo/crates/$crate/src"
        printf '[package]\nname = "%s"\nversion = "%s"\nedition = "2021"\n\n[dependencies]\n' "$crate" "$version" \
            > "$dir/repo/crates/$crate/Cargo.toml"
        : > "$dir/repo/crates/$crate/src/lib.rs"
    done
    changelog_with "" > "$dir/repo/CHANGELOG.md"
    (
        cd "$dir/repo" &&
            cargo generate-lockfile --offline -q &&
            git init -q &&
            git add -A &&
            git commit -q -m "Start" &&
            git clone -q --bare . ../origin.git &&
            git remote add origin ../origin.git &&
            git update-ref refs/remotes/origin/main HEAD
    ) || fail "cannot make the fixture in $dir"
}

# state <dir>: everything a refusal must leave alone: refs, HEAD, status, the remote's refs, and every file's content.
state() {
    (
        cd "$1/repo" || exit 1
        git symbolic-ref -q HEAD || echo "detached"
        git rev-parse HEAD
        git for-each-ref
        git status --porcelain=v1 --untracked-files=all
        git --git-dir ../origin.git for-each-ref
        find . -path ./.git -prune -o -type f -print0 | sort -z | xargs -0 shasum
    )
}

# run_prep <dir> <args...>: runs release-prep in <dir>/repo; stdout in $tmp/out, stderr in $tmp/err, exit in $status.
run_prep() {
    local dir="$1"
    shift
    status=0
    NOTRINO_RELEASE_ROOT="$dir/repo" bash "$prep" "$@" >"$tmp/out" 2>"$tmp/err" || status=$?
}

# refuse <dir> <why> <reason pattern> <args...>: exit 1, one line on stderr matching <reason pattern>, nothing changed.
refuse() {
    local dir="$1" why="$2" pattern="$3" before after
    shift 3
    before="$(state "$dir")"
    run_prep "$dir" "$@"
    after="$(state "$dir")"
    [ "$status" -eq 1 ] || fail "$why: exit $status, expected 1 ($(cat "$tmp/err"))"
    [ "$(wc -l <"$tmp/err" | tr -d ' ')" = 1 ] || fail "$why: reason is not one line: $(cat "$tmp/err")"
    grep -q -i -E -e "$pattern" "$tmp/err" || fail "$why: reason '$(cat "$tmp/err")' doesn't match /$pattern/"
    [ "$before" = "$after" ] || fail "$why: the repo changed:$nl$(diff <(echo "$before") <(echo "$after"))"
    echo "ok: refuses $why: $(cat "$tmp/err")"
}

# --- Refusals: fixture a at 0.1.0, with an uncommitted 0.2.0 section in CHANGELOG.md (allowed) ---
a="$tmp/a"
make_fixture "$a" 0.1.0
changelog_with "## 0.2.0 — unreleased$nl$nl- Second.$nl$nl" > "$a/repo/CHANGELOG.md"
git_a() { git -C "$a/repo" "$@"; }

run_prep "$a"
[ "$status" -eq 2 ] || fail "no version: exit $status, expected 2"
echo "ok: no version exits 2"

git_a checkout -q -b topic
refuse "$a" "off main" "main" 0.2.0
git_a checkout -q main && git_a branch -q -D topic

git_a checkout -q --detach
refuse "$a" "a detached HEAD" "main" 0.2.0
git_a checkout -q main

touch "$a/repo/stray.txt"
refuse "$a" "an untracked file" "clean" 0.2.0
rm "$a/repo/stray.txt"

echo "// edit" >> "$a/repo/crates/notrino/src/lib.rs"
refuse "$a" "a modified file" "clean" 0.2.0
git_a checkout -q -- crates/notrino/src/lib.rs

echo "// edit" >> "$a/repo/Cargo.lock"
git_a add Cargo.lock
refuse "$a" "a staged file" "clean" 0.2.0
git_a reset -q -- Cargo.lock && git_a checkout -q -- Cargo.lock

for bad in 0.2 v0.2.0 0.2.0-rc.1 01.2.0 0.2.0.1 abc ""; do
    refuse "$a" "version '$bad'" "x\.y\.z" "$bad"
done

refuse "$a" "a version lower than Cargo.toml's" "lower than crates/notrino/Cargo\.toml" 0.0.9
refuse "$a" "another version lower than Cargo.toml's" "lower than crates/notrino/Cargo\.toml" 0.0.10

git_a tag v0.1.1
refuse "$a" "the newest tag's version" "tag v0\.1\.1 already exists" 0.1.1
refuse "$a" "a version below the newest tag" "not greater than the newest tag v0\.1\.1" 0.1.0
git_a tag -d v0.1.1 >/dev/null

refuse "$a" "a missing CHANGELOG section" "CHANGELOG" 0.3.0

changelog_with "## 0.4.0 — unreleased$nl$nl" > "$a/repo/CHANGELOG.md"
refuse "$a" "an empty CHANGELOG section" "CHANGELOG" 0.4.0
changelog_with "## 0.2.0 — unreleased$nl$nl- Second.$nl$nl" > "$a/repo/CHANGELOG.md"

git_a tag v0.2.0
refuse "$a" "an existing tag" "tag" 0.2.0
git_a tag -d v0.2.0 >/dev/null

# --- A good run on fixture a: 0.1.0 → 0.2.0 ---
base="$(git_a rev-parse HEAD)"
remote_before="$(git -C "$a/origin.git" for-each-ref; git_a for-each-ref refs/remotes)"
cp "$a/repo/crates/notrino/Cargo.toml" "$tmp/notrino.toml"
cp "$a/repo/crates/notrino-core/Cargo.toml" "$tmp/notrino-core.toml"
cp "$a/repo/Cargo.lock" "$tmp/Cargo.lock"

run_prep "$a" 0.2.0
[ "$status" -eq 0 ] || fail "0.2.0: exit $status ($(cat "$tmp/err"))"
[ "$(tail -n1 "$tmp/out")" = "git push --atomic origin main v0.2.0" ] ||
    fail "0.2.0: last line is '$(tail -n1 "$tmp/out")', expected the push command"
echo "ok: 0.2.0 ran and printed the push command"

for crate in notrino notrino-core; do
    sed 's/^version = "0.1.0"$/version = "0.2.0"/' "$tmp/$crate.toml" | diff -u - "$a/repo/crates/$crate/Cargo.toml" ||
        fail "crates/$crate/Cargo.toml isn't the old one with version 0.2.0"
done
echo "ok: both crates at 0.2.0"

for crate in notrino notrino-core; do
    got="$(grep -A1 "^name = \"$crate\"\$" "$a/repo/Cargo.lock" | sed -n 's/^version = "\(.*\)"$/\1/p')"
    [ "$got" = 0.2.0 ] || fail "Cargo.lock has $crate at '$got'"
done
cmp -s "$tmp/Cargo.lock" "$a/repo/Cargo.lock" && fail "Cargo.lock unchanged"
echo "ok: Cargo.lock updated"

changelog_with "## 0.2.0 — $today$nl$nl- Second.$nl$nl" | diff -u - "$a/repo/CHANGELOG.md" ||
    fail "CHANGELOG.md isn't the 0.2.0 section dated $today"
echo "ok: section dated $today"

[ "$(git_a rev-list --count "$base..HEAD")" = 1 ] || fail "expected exactly one new commit"
[ "$(git_a rev-parse HEAD^)" = "$base" ] || fail "the new commit's parent isn't the old HEAD"
[ "$(git_a log -1 --format=%B)" = "Release 0.2.0$nl$nl$trailer" ] || fail "commit message: $(git_a log -1 --format=%B)"
files="$(git_a show --name-only --format= HEAD | LC_ALL=C sort)"
[ "$files" = "$(printf 'CHANGELOG.md\nCargo.lock\ncrates/notrino-core/Cargo.toml\ncrates/notrino/Cargo.toml')" ] ||
    fail "the commit holds: $files"
[ -z "$(git_a status --porcelain=v1 --untracked-files=all)" ] || fail "tree not clean: $(git_a status --short)"
[ "$(git_a symbolic-ref --short HEAD)" = main ] || fail "not on main afterwards"
echo "ok: one commit 'Release 0.2.0' with the trailer, tree clean"

[ "$(git_a cat-file -t v0.2.0)" = tag ] || fail "v0.2.0 isn't an annotated tag"
[ "$(git_a rev-parse 'v0.2.0^{commit}')" = "$(git_a rev-parse HEAD)" ] || fail "v0.2.0 doesn't point at HEAD"
[ "$(git_a tag -l --format='%(contents)' v0.2.0)" = "Nōtrino 0.2.0" ] ||
    fail "tag message: $(git_a tag -l --format='%(contents)' v0.2.0)"
[ "$(git_a tag -l)" = v0.2.0 ] || fail "tags: $(git_a tag -l | tr '\n' ' ')"
echo "ok: annotated tag v0.2.0 'Nōtrino 0.2.0'"

[ "$remote_before" = "$(git -C "$a/origin.git" for-each-ref; git_a for-each-ref refs/remotes)" ] ||
    fail "the remote or its tracking refs changed"
echo "ok: no remote touched"

# --- A good run on fixture b: a dated, committed section; 0.9.0 → 0.10.0 needs a version sort ---
b="$tmp/b"
make_fixture "$b" 0.9.0
changelog_with "## 0.10.0 — 2026-01-02$nl$nl- Tenth.$nl$nl" > "$b/repo/CHANGELOG.md"
git -C "$b/repo" commit -q -a -m "Notes for 0.10.0"

run_prep "$b" 0.10.0
[ "$status" -eq 0 ] || fail "0.10.0: exit $status ($(cat "$tmp/err"))"
changelog_with "## 0.10.0 — $today$nl$nl- Tenth.$nl$nl" | diff -u - "$b/repo/CHANGELOG.md" ||
    fail "the dated 0.10.0 section isn't dated $today"
for crate in notrino notrino-core; do
    grep -q '^version = "0.10.0"$' "$b/repo/crates/$crate/Cargo.toml" || fail "$crate isn't at 0.10.0"
done
[ "$(git -C "$b/repo" cat-file -t v0.10.0)" = tag ] || fail "no annotated v0.10.0"
[ -z "$(git -C "$b/repo" status --porcelain=v1 --untracked-files=all)" ] || fail "tree not clean after 0.10.0"
echo "ok: 0.9.0 → 0.10.0 from a dated section"

# --- The first release on fixture c: crates already at 0.1.0, no tags, a committed unreleased section ---
c="$tmp/c"
make_fixture "$c" 0.1.0
git_c() { git -C "$c/repo" "$@"; }
printf '# Changelog\n\n## 0.1.0 — unreleased\n\n- The first release.\n' > "$c/repo/CHANGELOG.md"
git_c commit -q -a -m "Notes for 0.1.0"
base="$(git_c rev-parse HEAD)"
kept_before="$(cd "$c/repo" && shasum Cargo.lock crates/notrino/Cargo.toml crates/notrino-core/Cargo.toml)"

run_prep "$c" 0.1.0
[ "$status" -eq 0 ] || fail "first release: exit $status ($(cat "$tmp/err"))"
[ "$(tail -n1 "$tmp/out")" = "git push --atomic origin main v0.1.0" ] ||
    fail "first release: last line is '$(tail -n1 "$tmp/out")', expected the push command"
[ "$kept_before" = "$(cd "$c/repo" && shasum Cargo.lock crates/notrino/Cargo.toml crates/notrino-core/Cargo.toml)" ] ||
    fail "first release: the manifests or the lock changed"
printf '# Changelog\n\n## 0.1.0 — %s\n\n- The first release.\n' "$today" | diff -u - "$c/repo/CHANGELOG.md" ||
    fail "first release: CHANGELOG.md isn't the 0.1.0 section dated $today"
[ "$(git_c rev-list --count "$base..HEAD")" = 1 ] || fail "first release: expected exactly one new commit"
[ "$(git_c log -1 --format=%B)" = "Release 0.1.0$nl$nl$trailer" ] || fail "first release: commit message: $(git_c log -1 --format=%B)"
[ "$(git_c show --name-only --format= HEAD)" = CHANGELOG.md ] ||
    fail "first release: the commit holds: $(git_c show --name-only --format= HEAD | tr '\n' ' ')"
[ -z "$(git_c status --porcelain=v1 --untracked-files=all)" ] || fail "first release: tree not clean: $(git_c status --short)"
[ "$(git_c cat-file -t v0.1.0)" = tag ] || fail "first release: v0.1.0 isn't an annotated tag"
[ "$(git_c rev-parse 'v0.1.0^{commit}')" = "$(git_c rev-parse HEAD)" ] || fail "first release: v0.1.0 doesn't point at HEAD"
[ "$(git_c tag -l --format='%(contents)' v0.1.0)" = "Nōtrino 0.1.0" ] ||
    fail "first release: tag message: $(git_c tag -l --format='%(contents)' v0.1.0)"
echo "ok: the first release, 0.1.0 at Cargo's version: only the CHANGELOG committed, manifests and lock untouched, tagged"

echo "PASS: release-prep-test"

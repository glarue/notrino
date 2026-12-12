#!/usr/bin/env bash
# Prepares release <x.y.z> on main: dates its CHANGELOG.md section with today, sets both crates' version (and
# Cargo.lock), commits "Release <x.y.z>" and makes the annotated tag v<x.y.z>. It never pushes; it prints the command.
# Usage: scripts/release-prep.sh <x.y.z>
# Refuses (exit 1, one line why), changing nothing:
#   - off main;
#   - with any change besides CHANGELOG.md;
#   - for a version that isn't x.y.z, or isn't greater than crates/notrino/Cargo.toml's;
#   - without a `## <x.y.z> — unreleased` or dated CHANGELOG section with notes in it (scripts/release/notes.sh);
#   - when the tag v<x.y.z> exists.
# NOTRINO_RELEASE_ROOT: the repo to work in (default: this one); scripts/tests/release-prep-test.sh points it at a
# throwaway repo.
set -euo pipefail

TRAILER="Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"

usage() {
  echo "usage: scripts/release-prep.sh <x.y.z>" >&2
  exit 2
}
refuse() {
  echo "release-prep: $*" >&2
  exit 1
}

[[ $# -eq 1 ]] || usage
VERSION="$1"
NOTES="$(cd "$(dirname "$0")" && pwd)/release/notes.sh"
ROOT="${NOTRINO_RELEASE_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"
cd "$ROOT"

branch="$(git symbolic-ref -q --short HEAD || true)"
[[ "$branch" == main ]] || refuse "not on main (on ${branch:-a detached HEAD})"

others="$(git status --porcelain=v1 --untracked-files=all | grep -v -x -e '.. CHANGELOG.md' || true)"
if [[ -n "$others" ]]; then
  refuse "the tree isn't clean apart from CHANGELOG.md ($(printf '%s\n' "$others" | wc -l | tr -d ' ') other" \
    "changes, the first: '$(printf '%s\n' "$others" | head -n1)')"
fi

semver_re='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
[[ "$VERSION" =~ $semver_re ]] || refuse "'$VERSION' is not a version x.y.z"

current="$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/notrino/Cargo.toml | head -n1)"
highest="$(printf '%s\n%s\n' "$current" "$VERSION" | sort -V | tail -n1)"
[[ "$VERSION" != "$current" && "$highest" == "$VERSION" ]] ||
  refuse "$VERSION is not greater than the current version $current"

bash "$NOTES" "$VERSION" "$ROOT/CHANGELOG.md" >/dev/null 2>&1 ||
  refuse "CHANGELOG.md has no '## $VERSION — unreleased' or dated section with notes in it"

if git rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null; then
  refuse "the tag v$VERSION already exists"
fi

scratch="$(mktemp)"
trap 'rm -f "$scratch"' EXIT

# rewrite <file> <awk args...>: replaces <file>'s content with awk's output, keeping the file itself (its mode).
rewrite() {
  local file="$1"
  shift
  awk "$@" "$file" > "$scratch"
  cat "$scratch" > "$file"
}

# 1. The section's heading gets today's date (it matches as in notes.sh).
heading="^## ${VERSION//./[.]} — (unreleased|[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9])\$"
rewrite CHANGELOG.md -v heading="$heading" -v dated="## $VERSION — $(date +%Y-%m-%d)" \
  '!done && $0 ~ heading { print dated; done = 1; next } { print }'

# 2. Both crates' [package] version, then the lock.
for manifest in crates/notrino/Cargo.toml crates/notrino-core/Cargo.toml; do
  rewrite "$manifest" -v version="$VERSION" '
    /^\[/ { in_package = ($0 == "[package]") }
    in_package && !done && /^version = "/ { print "version = \"" version "\""; done = 1; next }
    { print }'
  grep -q -x "version = \"$VERSION\"" "$manifest" || { echo "error: no [package] version in $manifest" >&2; exit 1; }
done
cargo update --workspace --offline

# 3. The commit, 4. the tag.
git add CHANGELOG.md Cargo.lock crates/notrino/Cargo.toml crates/notrino-core/Cargo.toml
git commit -q -m "Release $VERSION" -m "$TRAILER"
git tag -a "v$VERSION" -m "Nōtrino $VERSION"

echo "Committed 'Release $VERSION' and tagged v$VERSION on main. Nothing is pushed; to publish the release:"
echo "git push --atomic origin main v$VERSION"

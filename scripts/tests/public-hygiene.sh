#!/usr/bin/env bash
# Fails (exit 1) if a text file holds private material: Claude links, session trailers,
# the author's home path, Claude scratchpad paths, a personal email, or a claude: meta tag.
# In a git work tree it scans `git ls-files`; elsewhere (an extracted `git archive` folder) it scans every
# regular file below the current folder except .git/. Exits 2 if the file list can't be built or is empty.
# Prints each hit as path:line: why. Skips docs/superpowers/ and itself.
# Portable to macOS bash 3.2 and BSD grep; no GNU-only flags.
set -u
cd "$(dirname "$0")/../.." || exit 2

SELF="scripts/tests/public-hygiene.sh"
list="$(mktemp "${TMPDIR:-/tmp}/hygiene.XXXXXX")" || exit 2
trap '/bin/rm -f "$list"' EXIT

if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git ls-files -z > "$list" || { echo "public-hygiene: git ls-files failed" >&2; exit 2; }
else
  find . -path ./.git -prune -o -type f -print0 > "$list" || { echo "public-hygiene: find failed" >&2; exit 2; }
fi
# Drop the private folder, the script itself and anything that isn't a regular file; one file name per NUL.
files="$(mktemp "${TMPDIR:-/tmp}/hygiene.XXXXXX")" || exit 2
trap '/bin/rm -f "$list" "$files"' EXIT
tr '\0' '\n' < "$list" | sed -e 's|^\./||' | grep -v -e '^docs/superpowers/' -e "^$SELF\$" \
  | while IFS= read -r f; do [ -f "$f" ] && printf '%s\0' "$f"; done > "$files"
[ -s "$files" ] || { echo "public-hygiene: no files to scan" >&2; exit 2; }

hits=0

check() { # regex, why
  local out
  out="$(xargs -0 < "$files" grep -H -I -n -E -e "$1" 2>/dev/null \
    | sed -E "s/^([^:]+:[0-9]+):.*/\1: $2/")"
  if [ -n "$out" ]; then
    printf '%s\n' "$out"
    hits=$((hits + 1))
  fi
}

check 'claude\.ai/' 'private Claude link'
check 'Claude-Session:' 'Claude-Session trailer'
check '/Users/graham([^A-Za-z0-9_]|$)' 'personal home path'
check '/private/tmp/claude-' 'Claude scratchpad path'
check '@gmail\.com' 'personal email'
check '<meta name="claude:' 'claude: meta tag'

[ "$hits" -eq 0 ] || exit 1
echo "public-hygiene: clean"

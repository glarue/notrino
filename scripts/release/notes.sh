#!/usr/bin/env bash
# Prints one version's release notes: the body of its CHANGELOG section, headed `## <x.y.z> — unreleased` or
# `## <x.y.z> — <YYYY-MM-DD>`, up to the next `## ` heading, without leading or trailing blank lines.
# Usage: scripts/release/notes.sh <x.y.z> [changelog]   (default: CHANGELOG.md at the repo root)
# Exits 1 when the section is missing or empty, 2 on bad arguments.
set -euo pipefail

usage() {
  echo "usage: scripts/release/notes.sh <x.y.z> [changelog]" >&2
  exit 2
}

[[ $# -ge 1 && $# -le 2 ]] || usage
version="$1"
version_re='^[0-9]+\.[0-9]+\.[0-9]+$'
[[ "$version" =~ $version_re ]] || usage
changelog="${2:-$(cd "$(dirname "$0")/../.." && pwd)/CHANGELOG.md}"
if [[ ! -f "$changelog" ]]; then
  echo "error: no changelog at $changelog" >&2
  exit 1
fi

# The dots are matched literally; awk's -v would mangle a backslash, a bracket needs none.
heading="^## ${version//./[.]} — (unreleased|[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9])\$"
status=0
body="$(awk -v heading="$heading" '
  in_section && /^## / { exit }
  in_section { lines[++n] = $0; next }
  $0 ~ heading { in_section = 1; found = 1 }
  END {
    if (!found) exit 3
    first = 1
    while (first <= n && lines[first] ~ /^[[:space:]]*$/) first++
    last = n
    while (last >= first && lines[last] ~ /^[[:space:]]*$/) last--
    if (first > last) exit 4
    for (i = first; i <= last; i++) print lines[i]
  }' "$changelog")" || status=$?

case "$status" in
  0) printf '%s\n' "$body" ;;
  3) echo "error: $changelog has no '## $version — unreleased' or '## $version — <YYYY-MM-DD>' section" >&2; exit 1 ;;
  4) echo "error: the $version section of $changelog is empty" >&2; exit 1 ;;
  *) echo "error: cannot read $changelog" >&2; exit 1 ;;
esac

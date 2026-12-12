#!/bin/bash
# Checks scripts/release/notes.sh against a fixture changelog: the right section's body, trimmed, for unreleased and
# dated headings; exit 1 for a missing, empty or malformed section; exit 2 for bad arguments.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
notes="$root/scripts/release/notes.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

[ -f "$notes" ] || fail "scripts/release/notes.sh does not exist"

log="$tmp/CHANGELOG.md"
cat > "$log" <<'EOF'
# Changelog

## 0.3.0 — unreleased

- Third.

## 0.2.0 — 2026-11-02


- Second, first line.
- Second, second line.

  Indented continuation.


## 0.1.10 — 2026-10-01

- Ten.

## 0.1.1 — 2026-09-01

- One-one.

## 0.1.0 — 2026-08-01
## 0.0.9 — 2026-07-01


## 0.0.8 - 2026-06-15

- A hyphen, not an em dash.

## 0.0.1 — 2026-06-01
- Last section, no blank line after its heading.
EOF

# expect <version> <expected body>
expect() {
    local got
    got="$(bash "$notes" "$1" "$log" 2>"$tmp/err")" || fail "$1: exit $? ($(cat "$tmp/err"))"
    [ "$got" = "$2" ] || fail "$1: got
$got
--- expected
$2"
    [ ! -s "$tmp/err" ] || fail "$1: wrote to stderr: $(cat "$tmp/err")"
    echo "ok: $1"
}

# refuse <code> <why> <args...>: exit <code>, nothing on stdout, a reason on stderr.
refuse() {
    local code="$1" why="$2" status=0
    shift 2
    bash "$notes" "$@" >"$tmp/out" 2>"$tmp/err" || status=$?
    [ "$status" -eq "$code" ] || fail "$why: exit $status, expected $code"
    [ ! -s "$tmp/out" ] || fail "$why: printed $(cat "$tmp/out")"
    [ -s "$tmp/err" ] || fail "$why: no reason on stderr"
    echo "ok: exits $code for $why"
}

expect 0.2.0 '- Second, first line.
- Second, second line.

  Indented continuation.'
expect 0.3.0 '- Third.'
expect 0.1.10 '- Ten.'
expect 0.1.1 '- One-one.'
expect 0.0.1 '- Last section, no blank line after its heading.'

refuse 1 "a missing section" 0.4.0 "$log"
refuse 1 "an empty section (the next heading follows at once)" 0.1.0 "$log"
refuse 1 "an empty section (blank lines only)" 0.0.9 "$log"
refuse 1 "a hyphen where the em dash goes" 0.0.8 "$log"
refuse 1 "a missing changelog" 0.2.0 "$tmp/missing.md"
refuse 2 "no arguments"
refuse 2 "version 0.1" 0.1 "$log"
refuse 2 "version v0.2.0" v0.2.0 "$log"
refuse 2 "an extra argument" 0.2.0 "$log" extra

# Without a changelog argument it reads the repo's CHANGELOG.md, which has a section for the current version.
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/crates/notrino/Cargo.toml" | head -n1)"
out="$(bash "$notes" "$version")" || fail "no section for $version in the repo's CHANGELOG.md"
[ -n "$out" ] || fail "empty notes for $version"
echo "ok: the repo's CHANGELOG.md has notes for $version"

echo "PASS: notes-test"

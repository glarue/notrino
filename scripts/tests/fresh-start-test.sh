#!/usr/bin/env bash
# Test scripts/fresh-start.sh against a temporary HOME. Never touches the real home folder.
set -uo pipefail

REAL_HOME="$HOME"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$ROOT/scripts/fresh-start.sh"

TMP="$(mktemp -d)" && [ -d "$TMP" ] || { echo "refusing: no temp dir" >&2; exit 2; }
TMP="$(cd "$TMP" && pwd -P)" || exit 2
trap 'rm -rf "$TMP"' EXIT
export HOME="$TMP/home"
export NOTRINO_APPS_DIR="$TMP/apps"
export NOTRINO_FRESH_START_TEST=1
case "$HOME" in
  "$TMP"/*) ;;
  *) echo "refusing: HOME is not under the temp dir" >&2; exit 2 ;;
esac
if [ "$HOME" = "$REAL_HOME" ] || [ -z "$TMP" ] || [ "$TMP" = "/" ]; then
  echo "refusing: HOME is the real one" >&2; exit 2
fi
APPS="$NOTRINO_APPS_DIR"

fails=0
fail() { echo "FAIL: $*"; fails=$((fails + 1)); }
check() { local msg="$1"; shift; "$@" || fail "$msg"; }

P_SUPPORT="$HOME/Library/Application Support/Notrino"
P_LOGS="$HOME/Library/Logs/Notrino"
P_PLIST="$HOME/Library/LaunchAgents/dev.notrino.login.plist"
P_APP="$APPS/Nōtrino.app"
P_DOCS="$HOME/Notrino"
P_JOT="$HOME/Library/Application Support/jot"
P_CACHE="$HOME/Library/Caches/Notrino"

seed() {
  rm -rf "$HOME" "$APPS"
  mkdir -p "$P_SUPPORT" "$P_LOGS" "$P_JOT" "$P_CACHE" "$HOME/Library/LaunchAgents" "$P_APP/Contents" "$APPS/Other.app" "$HOME/Notes" "$P_DOCS"
  : > "$P_SUPPORT/settings.toml"
  : > "$P_LOGS/notrino.log"
  : > "$P_PLIST"
  : > "$HOME/Library/LaunchAgents/other.plist"
  : > "$P_APP/Contents/x"
  : > "$APPS/Other.app/x"
  : > "$HOME/Notes/a.md"
  : > "$P_DOCS/b.md"
  : > "$P_JOT/old.toml"
  : > "$P_CACHE/index.bin"
}
all_present() {
  [ -f "$P_SUPPORT/settings.toml" ] && [ -f "$P_LOGS/notrino.log" ] && [ -f "$P_PLIST" ] &&
  [ -f "$P_APP/Contents/x" ] && [ -f "$P_DOCS/b.md" ] && [ -f "$P_JOT/old.toml" ] && [ -f "$P_CACHE/index.bin" ] && [ -f "$HOME/Library/LaunchAgents/other.plist" ] &&
  [ -f "$APPS/Other.app/x" ] && [ -f "$HOME/Notes/a.md" ]
}

if [ ! -f "$SCRIPT" ]; then
  echo "FAIL: $SCRIPT does not exist"
  exit 1
fi

# Declined answers
for answer in no YES ""; do
  seed
  out="$(printf '%s\n' "$answer" | bash "$SCRIPT" 2>&1)"; rc=$?
  check "input '$answer' exits 0" [ "$rc" -eq 0 ]
  check "input '$answer' prints Nothing changed." grep -qF "Nothing changed." <<<"$out"
  check "input '$answer' leaves files" all_present
done
seed
out="$(bash "$SCRIPT" </dev/null 2>&1)"; rc=$?
check "no input exits 0" [ "$rc" -eq 0 ]
check "no input prints Nothing changed." grep -qF "Nothing changed." <<<"$out"
check "no input leaves files" all_present

# Listing before the prompt
before="${out%%Type yes to move these to the Trash*}"
for p in "$P_SUPPORT" "$P_LOGS" "$P_PLIST" "$P_APP" "$P_DOCS" "$P_JOT" "$P_CACHE"; do
  check "lists $p" grep -qxF -- "$p" <<<"$before"
done
check "does not name Notes" bash -c '! grep -qF "/Notes" <<<"$1"' _ "$before"
check "does not name other.plist" bash -c '! grep -qF "other.plist" <<<"$1"' _ "$before"
check "prompt is shown" grep -qF "Type yes to move these to the Trash: " <<<"$out"

# yes
seed
out="$(echo yes | bash "$SCRIPT" 2>&1)"; rc=$?
check "yes exits 0" [ "$rc" -eq 0 ]
for p in "$P_SUPPORT" "$P_LOGS" "$P_PLIST" "$P_APP" "$P_DOCS" "$P_JOT" "$P_CACHE"; do
  check "$p is gone" [ ! -e "$p" ]
done
count="$(ls -A "$HOME/.Trash" | wc -l | tr -d ' ')"
check "Trash holds seven entries (got $count)" [ "$count" -eq 7 ]
n=0
for d in "$HOME/.Trash"/Notrino\ *; do [ -d "$d" ] && n=$((n + 1)); done
check "four Notrino entries (got $n)" [ "$n" -eq 4 ]
for f in settings.toml notrino.log b.md index.bin old.toml; do
  c="$(find "$HOME/.Trash" -type f -name "$f" | wc -l | tr -d ' ')"
  check "exactly one $f in Trash (got $c)" [ "$c" -eq 1 ]
  top="$(find "$HOME/.Trash" -mindepth 2 -maxdepth 2 -name "$f" | wc -l | tr -d ' ')"
  check "$f sits directly in its entry" [ "$top" -eq 1 ]
done
check "jot entry" compgen -G "$HOME/.Trash/jot *" >/dev/null
check "plist entry" compgen -G "$HOME/.Trash/dev.notrino.login.plist *" >/dev/null
check "app entry" compgen -G "$HOME/.Trash/Nōtrino.app *" >/dev/null
check "Notes untouched" [ -f "$HOME/Notes/a.md" ]
check "other.plist untouched" [ -f "$HOME/Library/LaunchAgents/other.plist" ]
check "Other.app untouched" [ -f "$APPS/Other.app/x" ]
check "output has skipped (test): tccutil" grep -qF "skipped (test): tccutil" <<<"$out"

# second yes
out="$(echo yes | bash "$SCRIPT" 2>&1)"; rc=$?
check "second run exits 0" [ "$rc" -eq 0 ]
check "second run says nothing to clear" grep -qi "nothing to clear" <<<"$out"
count="$(ls -A "$HOME/.Trash" | wc -l | tr -d ' ')"
check "second run moves nothing (got $count)" [ "$count" -eq 7 ]

# a move that fails: the others still move, it is reported, the reminder prints, exit is 1
seed
rm -rf "$HOME/.Trash"
chmod 555 "$HOME/Library/Logs"
out="$(echo yes | bash "$SCRIPT" 2>&1)"; rc=$?
chmod 755 "$HOME/Library/Logs"
check "failed move exits 1 (got $rc)" [ "$rc" -eq 1 ]
check "failed move is reported" grep -qF "Could not move $P_LOGS:" <<<"$out"
check "failed path stays" [ -f "$P_LOGS/notrino.log" ]
for p in "$P_SUPPORT" "$P_PLIST" "$P_APP" "$P_DOCS" "$P_JOT" "$P_CACHE"; do
  check "$p still moved" [ ! -e "$p" ]
done
check "failed move still skips tccutil step" grep -qF "skipped (test): tccutil" <<<"$out"
check "failed move still prints the reminder" grep -qF "turn it off in System Settings" <<<"$out"

not_match() { ! notrino_cmdline_matches "$1"; }
# the cargo-run binary pattern
. "$ROOT/scripts/lib/fresh-start-match.sh"
for c in "target/release/notrino" "/Users/x/code/target/debug/notrino" "target/release/notrino --flag"; do
  check "matches: $c" notrino_cmdline_matches "$c"
done
for c in "vim /x/target/debug/notrino" "less target/release/notrino" "/x/target/release/notrino-helper"; do
  check "does not match: $c" not_match "$c"
done

# the script never signals a process
check "script has no pkill" bash -c '! grep -q pkill "$1"' _ "$SCRIPT"
check "moves are shown as src -> dest" grep -qF -- " -> $HOME/.Trash/" <<<"$out"

if [ "$fails" -eq 0 ]; then echo "PASS: fresh-start"; else echo "$fails check(s) failed"; exit 1; fi

#!/usr/bin/env bash
# Reset this Mac to a first run of Nōtrino: after you confirm, quit it, move its data, app and login item to the Trash,
# and reset its privacy grants. Nothing is deleted. ~/Notes is never touched.
# Env: NOTRINO_APPS_DIR (default /Applications), NOTRINO_FRESH_START_TEST=1 (skip quit and tccutil).
set -euo pipefail

APPS="${NOTRINO_APPS_DIR:-/Applications}"
BUNDLE_ID="dev.notrino.app"
TEST="${NOTRINO_FRESH_START_TEST:-}"
# shellcheck source=lib/fresh-start-match.sh
source "$(cd "$(dirname "$0")" && pwd)/lib/fresh-start-match.sh"

bundle_running() {
  osascript -e "application id \"$BUNDLE_ID\" is running" 2>/dev/null | grep -q true
}

# Quit a running bundle (AppleScript, up to 5 s). Never signals a process: a cargo run copy is left to the user.
quit_notrino() {
  if [ "$TEST" = "1" ]; then
    echo "skipped (test): quit Nōtrino"
    return 0
  fi
  if bundle_running; then
    osascript -e "tell application id \"$BUNDLE_ID\" to quit" >/dev/null 2>&1 || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      bundle_running || break
      sleep 0.5
    done
    if bundle_running; then
      echo "Nōtrino is still running; quit it and run this again."
      exit 1
    fi
  fi
  pid="$(pgrep -f "$NOTRINO_CARGO_BIN_RE" 2>/dev/null | head -n 1 || true)"
  if [ -n "$pid" ]; then
    echo "Nōtrino is running from cargo run (pid $pid); quit it from its menu and run this again."
    exit 1
  fi
}

# Reset privacy grants. Runs before the moves: tccutil looks the bundle ID up through LaunchServices.
reset_privacy() {
  if [ "$TEST" = "1" ]; then
    echo "skipped (test): tccutil reset All $BUNDLE_ID"
  elif ! tccutil reset All "$BUNDLE_ID"; then
    echo "Could not reset Nōtrino's privacy permissions (tccutil failed)."
    status=1
  fi
}

# List what exists.
candidates=(
  "$HOME/Library/Application Support/Notrino"
  "$HOME/Library/Logs/Notrino"
  "$HOME/Library/LaunchAgents/dev.notrino.login.plist"
  "$APPS/Nōtrino.app"
  "$HOME/Notrino"
  "$HOME/Library/Application Support/jot"
  "$HOME/Library/Caches/Notrino"
)
found=()
status=0
for p in "${candidates[@]}"; do
  if [ -e "$p" ] || [ -L "$p" ]; then found+=("$p"); fi
done

if [ "${#found[@]}" -eq 0 ]; then
  echo "Nothing to clear."
  reset_privacy
else
  printf '%s\n' "${found[@]}"
  # 3. Ask.
  printf 'Type yes to move these to the Trash: '
  answer=""
  read -r answer || true
  echo
  if [ "$answer" != "yes" ]; then
    echo "Nothing changed."
    exit 0
  fi
  quit_notrino
  reset_privacy
  # Move each into the Trash under a unique name.
  trash="$HOME/.Trash"
  mkdir -p "$trash"
  stamp="$(date '+%Y-%m-%d %H%M%S')"
  moved=()
  failed=()
  for p in "${found[@]}"; do
    base="$(basename "$p")"
    dest="$trash/$base $stamp"
    n=2
    while [ -e "$dest" ] || [ -L "$dest" ]; do
      dest="$trash/$base $stamp $n"
      n=$((n + 1))
    done
    if err="$(mv "$p" "$dest" 2>&1)"; then
      moved+=("$p -> $dest")
    else
      echo "Could not move $p: $err"
      failed+=("$p")
    fi
  done
  if [ "${#moved[@]}" -gt 0 ]; then
    echo "Moved to the Trash:"
    printf '  %s\n' "${moved[@]}"
  fi
  if [ "${#failed[@]}" -gt 0 ]; then
    echo "Not moved:"
    printf '  %s\n' "${failed[@]}"
    status=1
  fi
fi

# Reminder.
echo "If you turned on Launch at login from any Nōtrino.app (including a dev bundle), turn it off in System Settings › General › Login Items."
exit "$status"

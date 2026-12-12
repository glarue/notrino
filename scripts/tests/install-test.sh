#!/bin/bash
# Checks notrino_install (scripts/lib/bundle.sh) against a scratch Applications folder: the new bundle replaces the old
# one whole, and nothing is left beside it. NOTRINO_INSTALL_TEST=1 skips quitting and relaunching the real app.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# shellcheck source=../lib/bundle.sh
source "$root/scripts/lib/bundle.sh"
declare -F notrino_install >/dev/null || fail "notrino_install is not defined"

src="$tmp/build/Nōtrino.app"
apps="$tmp/Applications"
mkdir -p "$src/Contents/MacOS" "$apps/Nōtrino.app/Contents/MacOS"
echo new >"$src/Contents/MacOS/notrino"
echo old >"$apps/Nōtrino.app/Contents/MacOS/notrino"
echo stale >"$apps/Nōtrino.app/Contents/stale"

out="$(NOTRINO_APPS_DIR="$apps" NOTRINO_INSTALL_TEST=1 notrino_install "$src" 2>&1)" || fail "notrino_install failed: $out"

[ "$(cat "$apps/Nōtrino.app/Contents/MacOS/notrino")" = new ] || fail "the installed binary is not the new one"
[ ! -e "$apps/Nōtrino.app/Contents/stale" ] || fail "a file of the old bundle is left in the new one"
[ "$(ls -A "$apps")" = "Nōtrino.app" ] || fail "Applications holds: $(ls -A "$apps" | tr '\n' ' ')"
grep -q "skipped (test): quit Nōtrino" <<<"$out" || fail "no quit skip line: $out"
grep -q "skipped (test): open " <<<"$out" || fail "no open skip line: $out"
grep -q "Installed $apps/Nōtrino.app" <<<"$out" || fail "no Installed line: $out"

# A first install: nothing there yet.
/bin/rm -rf "$apps/Nōtrino.app"
NOTRINO_APPS_DIR="$apps" NOTRINO_INSTALL_TEST=1 notrino_install "$src" >/dev/null 2>&1 || fail "a first install failed"
[ "$(cat "$apps/Nōtrino.app/Contents/MacOS/notrino")" = new ] || fail "a first install has no new binary"

# Not an app bundle: refused, nothing touched.
if NOTRINO_APPS_DIR="$apps" NOTRINO_INSTALL_TEST=1 notrino_install "$tmp/missing.app" >/dev/null 2>&1; then
    fail "a missing bundle was installed"
fi
[ "$(cat "$apps/Nōtrino.app/Contents/MacOS/notrino")" = new ] || fail "a refused install touched the installed app"

echo "PASS: install-test"

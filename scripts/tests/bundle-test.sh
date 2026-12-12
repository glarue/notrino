#!/bin/bash
# Builds an unsigned bundle from a dummy executable (never run), wraps it with notrino_dmg and checks both.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
tmp="$(mktemp -d)"
mnt="$tmp/mnt"
mkdir -p "$mnt"
cleanup() {
    hdiutil detach "$mnt" -quiet >/dev/null 2>&1 || hdiutil detach "$mnt" -force -quiet >/dev/null 2>&1 || true
    rm -rf "$tmp"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

# shellcheck source=../lib/bundle.sh
source "$root/scripts/lib/bundle.sh"
version="$(notrino_version)"
[ -n "$version" ] || fail "no version in crates/notrino/Cargo.toml"

cp /usr/bin/true "$tmp/dummy"
app="$tmp/Nōtrino.app"
notrino_bundle "$tmp/dummy" "$app" "" || fail "notrino_bundle with an empty identity failed"
[ -x "$app/Contents/MacOS/notrino" ] || fail "no executable at Contents/MacOS/notrino"

plist="$app/Contents/Info.plist"
check() {
    local got
    got="$(plutil -extract "$1" raw "$plist" 2>&1)" || fail "plutil cannot read $1: $got"
    [ "$got" = "$2" ] || fail "$1 = '$got', expected '$2'"
}
check CFBundleIdentifier dev.notrino.app
check CFBundleIconFile AppIcon
check NSHumanReadableCopyright '© 2026 Graham Larue'
check LSApplicationCategoryType public.app-category.productivity
check LSUIElement true
check CFBundleURLTypes.0.CFBundleURLSchemes.0 notrino
check CFBundleShortVersionString "$version"
check CFBundleVersion "$version"
cmp -s "$app/Contents/Resources/AppIcon.icns" "$root/crates/notrino/assets/AppIcon.icns" || fail "bundled icon differs from the committed one"
echo "ok: unsigned bundle"

if codesign -v "$app" >/dev/null 2>&1; then fail "bundle verifies, but it should be unsigned"; fi
echo "ok: bundle is unsigned"

dmg="$tmp/out.dmg"
echo stale > "$dmg"
notrino_dmg "$app" "$dmg" || fail "notrino_dmg failed"
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg" >/dev/null 2>&1 || fail "cannot attach the dmg"
volname="$(diskutil info "$mnt" | sed -n 's/^ *Volume Name: *//p' | iconv -f UTF-8-MAC -t UTF-8)"
[ "$volname" = "Nōtrino" ] || fail "volume name is '$volname'"
[ "$(ls -A "$mnt" | sort)" = "$(printf 'Applications\nNōtrino.app')" ] || fail "volume holds: $(ls -A "$mnt" | tr '\n' ' ')"
[ -L "$mnt/Applications" ] || fail "Applications is not a symlink"
[ "$(readlink "$mnt/Applications")" = "/Applications" ] || fail "Applications points to $(readlink "$mnt/Applications")"
echo "ok: dmg contents"

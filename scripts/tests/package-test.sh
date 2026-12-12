#!/bin/bash
# Runs scripts/package.sh twice, mounts the disk image and checks the volume, signature, Info.plist and icon.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root" || exit 1
tmp="$(mktemp -d)"
mnt="$tmp/mnt"
mkdir -p "$mnt"
cleanup() {
    hdiutil detach "$mnt" -quiet >/dev/null 2>&1 || hdiutil detach "$mnt" -force -quiet >/dev/null 2>&1
    rm -rf "$tmp"
}
trap cleanup EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' crates/notrino/Cargo.toml | head -n1)"
[ -n "$version" ] || fail "no version in crates/notrino/Cargo.toml"

[ -f scripts/package.sh ] || fail "scripts/package.sh does not exist"
for run in 1 2; do
    bash scripts/package.sh >"$tmp/out$run" 2>"$tmp/err$run" || { cat "$tmp/err$run" >&2; fail "package.sh run $run exited non-zero"; }
done

last="$(tail -n1 "$tmp/out2")"
[ "$last" = "target/release/Nōtrino-$version.dmg" ] || fail "last line is '$last'"
[ -f "$last" ] || fail "$last does not exist"

hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$last" >/dev/null 2>&1 || fail "cannot attach $last"

# diskutil prints the name decomposed (o + combining macron); iconv composes it to match.
volname="$(diskutil info "$mnt" | sed -n 's/^ *Volume Name: *//p' | iconv -f UTF-8-MAC -t UTF-8)"
[ "$volname" = "Nōtrino" ] || fail "volume name is '$volname'"

[ "$(ls -A "$mnt" | sort)" = "$(printf 'Applications\nNōtrino.app')" ] || fail "volume holds: $(ls -A "$mnt" | tr '\n' ' ')"
[ -L "$mnt/Applications" ] || fail "Applications is not a symlink"
[ "$(readlink "$mnt/Applications")" = "/Applications" ] || fail "Applications points to $(readlink "$mnt/Applications")"

app="$mnt/Nōtrino.app"
codesign --verify --strict "$app" || fail "codesign --verify --strict failed"
details="$(codesign -dv "$app" 2>&1)"
grep -qx 'Identifier=dev.notrino.app' <<<"$details" || fail "signature identifier is not dev.notrino.app"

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

cmp -s "$app/Contents/Resources/AppIcon.icns" crates/notrino/assets/AppIcon.icns || fail "bundled icon differs from the committed one"

echo "PASS: package-test"

#!/bin/bash
# Checks the committed AppIcon.icns: iconset contents, sizes, margin and body pixels.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
icns="$root/crates/notrino/assets/AppIcon.icns"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
iconset=$tmp/AppIcon.iconset

fail() { echo "FAIL: $*" >&2; exit 1; }

[ -f "$icns" ] || fail "$icns does not exist"
iconutil -c iconset "$icns" -o "$iconset" >/dev/null 2>&1 || fail "iconutil cannot read $icns"

expected="icon_16x16.png 16
icon_16x16@2x.png 32
icon_32x32.png 32
icon_32x32@2x.png 64
icon_128x128.png 128
icon_128x128@2x.png 256
icon_256x256.png 256
icon_256x256@2x.png 512
icon_512x512.png 512
icon_512x512@2x.png 1024"

[ "$(ls "$iconset" | sort)" = "$(echo "$expected" | cut -d' ' -f1 | sort)" ] \
    || fail "iconset files differ: $(ls "$iconset" | tr '\n' ' ')"

while read -r file px; do
    w=$(sips -g pixelWidth "$iconset/$file" | awk '/pixelWidth/ {print $2}')
    h=$(sips -g pixelHeight "$iconset/$file" | awk '/pixelHeight/ {print $2}')
    [ "$w" = "$px" ] && [ "$h" = "$px" ] || fail "$file is ${w}x${h}, expected $px"
done <<< "$expected"

pixel() { swift "$root/scripts/tests/png-pixel.swift" "$iconset/$1" "$2" "$3"; }

big=icon_512x512@2x.png
for xy in "50 50" "512 50"; do
    set -- $xy
    read -r _ _ _ a <<< "$(pixel $big "$1" "$2")"
    [ "$a" = 0 ] || fail "$big ($1,$2) alpha is $a, expected 0"
done

read -r r g b a <<< "$(pixel $big 150 512)"
[ "$a" = 255 ] || fail "$big (150,512) alpha is $a, expected 255"
for pair in "$r 22" "$g 24" "$b 27"; do
    set -- $pair
    d=$(( $1 > $2 ? $1 - $2 : $2 - $1 ))
    [ "$d" -le 2 ] || fail "$big (150,512) is $r $g $b, expected within 2 of 22 24 27"
done

read -r _ _ _ a <<< "$(pixel icon_16x16@2x.png 1 1)"
[ "$a" = 0 ] || fail "icon_16x16@2x.png (1,1) alpha is $a, expected 0"

echo "PASS: app icon"

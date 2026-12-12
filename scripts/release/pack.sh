#!/usr/bin/env bash
# Packs notarized release <x.y.z> of Nōtrino into target/release/dist/ for .github/workflows/release.yml to publish:
# the DMG, Velopack's feed files and packages, and notes.md (the CHANGELOG section).
# Run by CI, and by hand only for a release candidate: it builds, signs with a Developer ID and uploads to Apple's
# notary service.
# Usage: scripts/release/pack.sh <x.y.z>   (prints the dist folder, relative to the repo root, as its last line)
# Environment:
#   NOTRINO_SIGN_IDENTITY   the codesigning identity (default: the first 'Developer ID Application:' identity)
#   NOTRINO_NOTARY_PROFILE  the notarytool keychain profile (default: notrino-notary)
#   VPK                     the vpk command (default: vpk)
#   NOTRINO_KEYCHAIN        a keychain file holding the identity and the notary profile; codesign, notarytool and
#                           vpk then read only it (CI sets it; default: the user's keychain search list)
#   GITHUB_TOKEN            when set, authenticates vpk's download of the last release (CI sets it)
set -euo pipefail

usage() {
  echo "usage: scripts/release/pack.sh <x.y.z>" >&2
  exit 2
}
die() {
  echo "error: $*" >&2
  exit 1
}

[[ $# -eq 1 ]] || usage
VERSION="$1"
version_re='^[0-9]+\.[0-9]+\.[0-9]+$'
[[ "$VERSION" =~ $version_re ]] || usage

NOTARY_PROFILE="${NOTRINO_NOTARY_PROFILE:-notrino-notary}"
VPK="${VPK:-vpk}"
# Passed on as ${KEYCHAIN:+--keychain "$KEYCHAIN"}: nothing when unset, one quoted path when set.
KEYCHAIN="${NOTRINO_KEYCHAIN:-}"
[[ "$(uname -m)" == arm64 ]] || die "releases are arm64 only; run this on Apple Silicon, not under Rosetta"
command -v "$VPK" >/dev/null || die "'$VPK' not found (dotnet tool install -g vpk --version 1.2.161, or set VPK)"
[[ -z "$KEYCHAIN" || -f "$KEYCHAIN" ]] || die "NOTRINO_KEYCHAIN names no keychain file: $KEYCHAIN"
IDENTITY="${NOTRINO_SIGN_IDENTITY:-}"
if [[ -z "$IDENTITY" ]]; then
  IDENTITY="$(security find-identity -v -p codesigning ${KEYCHAIN:+"$KEYCHAIN"} |
    sed -n 's/.*"\(Developer ID Application:[^"]*\)".*/\1/p' | head -n1 || true)"
  [[ -n "$IDENTITY" ]] || die "no 'Developer ID Application:' codesigning identity found (or set NOTRINO_SIGN_IDENTITY)"
fi
# With .NET 11 installed, vpk 1.2.161 (built for an older .NET) needs this; elsewhere it changes nothing.
export DOTNET_ROLL_FORWARD=Major

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
# shellcheck source=../lib/bundle.sh
source "$ROOT/scripts/lib/bundle.sh"
cd "$ROOT"

# 1. The tag's version is the crate's, and the CHANGELOG has notes for it (notes.sh says why not).
CARGO_VERSION="$(notrino_version)"
[[ "$VERSION" == "$CARGO_VERSION" ]] || die "$VERSION is not crates/notrino/Cargo.toml's version ($CARGO_VERSION)"
NOTES="$(bash "$ROOT/scripts/release/notes.sh" "$VERSION")" || exit 1

APP="$ROOT/target/release/package/Nōtrino.app"
VELOPACK="$ROOT/target/release/velopack"
PORTABLE="$ROOT/target/release/portable"
DIST="$ROOT/target/release/dist"
DMG="$DIST/Notrino-$VERSION.dmg"
rm -rf "$VELOPACK" "$PORTABLE" "$DIST"
mkdir -p "$VELOPACK" "$PORTABLE" "$DIST"
printf '%s\n' "$NOTES" > "$DIST/notes.md"

# 2–3. The release binary in an unsigned bundle (vpk signs it).
cargo build -p notrino --release
notrino_bundle "$ROOT/target/release/notrino" "$APP" ""

# 4. The last release's packages, so vpk can make a delta. Before the first release there are none.
# A shared runner's unauthenticated GitHub API calls hit the rate limit, so CI's token goes along when there is one.
download=(download github --repoUrl https://github.com/glarue/notrino -o "$VELOPACK")
if [[ -n "${GITHUB_TOKEN:-}" ]]; then
  download+=(--token "$GITHUB_TOKEN")
fi
if ! "$VPK" "${download[@]}"; then
  echo "warning: no earlier release downloaded; packing without a delta" >&2
fi

# 5. Sign (hardened runtime, our entitlements), notarize and staple the app, and make the packages and feed files.
"$VPK" pack --yes --skip-updates -u Notrino -v "$VERSION" -p "$APP" -e notrino --packTitle "Nōtrino" \
  --signAppIdentity "$IDENTITY" \
  --signEntitlements "$ROOT/crates/notrino/assets/notrino.entitlements" \
  --notaryProfile "$NOTARY_PROFILE" ${KEYCHAIN:+--keychain "$KEYCHAIN"} \
  --releaseNotes "$DIST/notes.md" \
  -o "$VELOPACK"

# 6. The DMG holds the packed app, taken from the portable zip (ditto keeps its signature and staple intact).
[[ -f "$VELOPACK/Notrino-osx-Portable.zip" ]] || die "vpk made no Notrino-osx-Portable.zip"
ditto -x -k "$VELOPACK/Notrino-osx-Portable.zip" "$PORTABLE"
PACKED_APP="$(find "$PORTABLE" -maxdepth 1 -name '*.app' -type d)"
[[ -n "$PACKED_APP" && -d "$PACKED_APP" ]] || die "Notrino-osx-Portable.zip doesn't hold exactly one .app"
notrino_dmg "$PACKED_APP" "$DMG"

# 7. Sign, notarize and staple the DMG. A submission whose status isn't Accepted (failed, timed out, Invalid) stops
# here, with Apple's log of it when there is one.
codesign --sign "$IDENTITY" ${KEYCHAIN:+--keychain "$KEYCHAIN"} --timestamp "$DMG"
status=0
submitted="$(xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" ${KEYCHAIN:+--keychain "$KEYCHAIN"} \
  --wait --timeout 1h --output-format json)" || status=$?
printf '%s\n' "$submitted"
result="$(plutil -extract status raw -o - - <<<"$submitted" 2>/dev/null || true)"
if [[ "$status" -ne 0 || "$result" != Accepted ]]; then
  submission="$(plutil -extract id raw -o - - <<<"$submitted" 2>/dev/null || true)"
  if [[ -n "$submission" ]]; then
    echo "Apple's log (xcrun notarytool log $submission --keychain-profile $NOTARY_PROFILE):" >&2
    xcrun notarytool log "$submission" --keychain-profile "$NOTARY_PROFILE" ${KEYCHAIN:+--keychain "$KEYCHAIN"} >&2 ||
      echo "(no log yet; run that command again later)" >&2
  fi
  die "the DMG wasn't notarized (status: ${result:-none}, notarytool exit $status)"
fi
xcrun stapler staple "$DMG"

# Verify both, failing on any miss.
out="$(spctl -a -t exec -vv "$PACKED_APP" 2>&1)" || die "spctl rejects the app: $out"
[[ "$out" == *"source=Notarized Developer ID"* ]] || die "the app isn't a notarized Developer ID app: $out"
out="$(spctl -a -t open --context context:primary-signature -vv "$DMG" 2>&1)" || die "spctl rejects the DMG: $out"
xcrun stapler validate "$PACKED_APP" || die "the app has no valid stapled ticket"
xcrun stapler validate "$DMG" || die "the DMG has no valid stapled ticket"

# The feed files and this version's packages join the DMG and notes.md.
for file in releases.osx.json assets.osx.json RELEASES-osx "Notrino-$VERSION-osx-full.nupkg"; do
  [[ -f "$VELOPACK/$file" ]] || die "vpk made no $file"
  cp "$VELOPACK/$file" "$DIST/"
done
if [[ -f "$VELOPACK/Notrino-$VERSION-osx-delta.nupkg" ]]; then
  cp "$VELOPACK/Notrino-$VERSION-osx-delta.nupkg" "$DIST/"
else
  echo "note: no delta package (no earlier release to diff against)" >&2
fi

ls -l "$DIST"
echo "target/release/dist"

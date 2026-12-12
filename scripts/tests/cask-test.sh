#!/bin/bash
# Checks scripts/release/cask.sh: the exact cask for a version and sha256, Ruby syntax (skipped without ruby), and
# exit 2 for bad arguments.
set -uo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cask="$root/scripts/release/cask.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

[ -f "$cask" ] || fail "scripts/release/cask.sh does not exist"

sha="0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
cat > "$tmp/expected.rb" <<'EOF'
cask "notrino" do
  version "0.1.0"
  sha256 "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

  url "https://github.com/glarue/notrino/releases/download/v#{version}/Notrino-#{version}.dmg"
  name "Nōtrino"
  desc "Menu-bar notes with a global hotkey, kept as Markdown"
  homepage "https://github.com/glarue/notrino"

  auto_updates true
  depends_on arch: :arm64
  depends_on macos: ">= :ventura"

  app "Nōtrino.app"

  uninstall quit: "dev.notrino.app"

  zap trash: [
    "~/Library/Application Support/Notrino",
    "~/Library/Caches/Notrino",
    "~/Library/Caches/velopack/Notrino",
    "~/Library/Logs/Notrino",
    "~/Library/Preferences/dev.notrino.app.plist",
  ]
end
EOF

bash "$cask" 0.1.0 "$sha" >"$tmp/notrino.rb" 2>"$tmp/err" || fail "cask.sh exited $? ($(cat "$tmp/err"))"
diff -u "$tmp/expected.rb" "$tmp/notrino.rb" || fail "cask differs from the expected text"
echo "ok: exact cask"

if command -v ruby >/dev/null 2>&1; then
    ruby -c "$tmp/notrino.rb" >/dev/null || fail "ruby -c rejects the cask"
    echo "ok: ruby -c"
else
    echo "note: ruby not found; skipped the syntax check"
fi

# refuse <args...>: exit 2, nothing on stdout.
refuse() {
    local status=0
    bash "$cask" "$@" >"$tmp/out" 2>/dev/null || status=$?
    [ "$status" -eq 2 ] || fail "cask.sh $*: exit $status, expected 2"
    [ ! -s "$tmp/out" ] || fail "cask.sh $*: printed $(cat "$tmp/out")"
}
refuse
refuse 0.1.0
refuse v0.1.0 "$sha"
refuse 0.1.0 "${sha%?}"
refuse 0.1.0 "$(echo "$sha" | tr a-f A-F)"
refuse 0.1.0 "$sha" extra
echo "ok: bad arguments exit 2"

echo "PASS: cask-test"

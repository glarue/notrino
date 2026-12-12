# Shared by scripts/notrino-app.sh and scripts/package.sh: the app's identity, version, signed bundle, quit and install.
# Sourced, never run: it defines functions and does nothing else.

NOTRINO_BUNDLE_ID="dev.notrino.app"
NOTRINO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# Prints the first 'Apple Development:' codesigning identity, or fails.
notrino_identity() {
  local identity
  identity="$(security find-identity -v -p codesigning | sed -n 's/.*"\(Apple Development:[^"]*\)".*/\1/p' | head -n1)"
  if [[ -z "$identity" ]]; then
    echo "error: no 'Apple Development:' codesigning identity found (see docs/notes/signing.md)" >&2
    return 1
  fi
  echo "$identity"
}

# Prints the version from crates/notrino/Cargo.toml.
notrino_version() {
  sed -n 's/^version = "\(.*\)"$/\1/p' "$NOTRINO_ROOT/crates/notrino/Cargo.toml" | head -n1
}

# notrino_bundle <binary> <app-path> <identity>: a fresh signed bundle at <app-path>; an empty <identity> leaves it
# unsigned (Velopack signs it).
# A fresh bundle each time: copying over the binary of a running Nōtrino would rewrite the file it runs from.
# LSEnvironment MallocLargeCache=0: libmalloc otherwise keeps freed large blocks (a 30 MB screenshot decode)
# charged to the app. It reads the variable only at process start, so it has to come from the launch; re-executing
# the binary to set it gives the process a new pid version, and the menu bar then refuses its status item.
notrino_bundle() {
  local binary="$1" app="$2" identity="$3" version
  version="$(notrino_version)"
  rm -rf "$app"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  cp "$binary" "$app/Contents/MacOS/notrino"
  cp "$NOTRINO_ROOT/crates/notrino/assets/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
  cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>$NOTRINO_BUNDLE_ID</string>
	<key>CFBundleName</key>
	<string>Nōtrino</string>
	<key>CFBundleDisplayName</key>
	<string>Nōtrino</string>
	<key>CFBundleExecutable</key>
	<string>notrino</string>
	<key>CFBundleIconFile</key>
	<string>AppIcon</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>$NOTRINO_BUNDLE_ID</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>notrino</string>
			</array>
		</dict>
	</array>
	<key>LSEnvironment</key>
	<dict>
		<key>MallocLargeCache</key>
		<string>0</string>
	</dict>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.productivity</string>
	<key>LSMinimumSystemVersion</key>
	<string>13.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSHumanReadableCopyright</key>
	<string>© 2026 Graham Larue</string>
</dict>
</plist>
PLIST
  if [[ -n "$identity" ]]; then
    codesign --force --sign "$identity" --identifier "$NOTRINO_BUNDLE_ID" "$app"
    codesign --verify --strict "$app"
  fi
}

# notrino_dmg <app-path> <dmg-path>: a UDZO image named Nōtrino holding Nōtrino.app and an Applications symlink,
# replacing any image already at <dmg-path>.
notrino_dmg() {
  local app="$1" dmg="$2" stage
  stage="$(mktemp -d)"
  ditto "$app" "$stage/Nōtrino.app"
  ln -s /Applications "$stage/Applications"
  # `diskutil image` replaces `hdiutil create` (deprecated) where it exists; older macOS has only hdiutil. Neither
  # overwrites, so the last image goes first.
  rm -f "$dmg"
  if diskutil image create from --help >/dev/null 2>&1; then
    diskutil image create from --format UDZO --volumeName "Nōtrino" "$stage" "$dmg" >/dev/null || { rm -rf "$stage"; return 1; }
  else
    hdiutil create -volname "Nōtrino" -srcfolder "$stage" -format UDZO "$dmg" >/dev/null || { rm -rf "$stage"; return 1; }
  fi
  rm -rf "$stage"
}

# Whether a Nōtrino with this bundle id is running (asked of the OS by AppleScript; never a process signal).
notrino_is_running() {
  [[ "$(osascript -e "application id \"$NOTRINO_BUNDLE_ID\" is running" 2>/dev/null || true)" == "true" ]]
}

# Quits a running Nōtrino the way its own Quit does (AppleScript), so it stores its drafts first, and waits up to
# 5 s for it to go. Fails, with a warning, when it is still running.
notrino_quit_running() {
  notrino_is_running || return 0
  osascript -e "tell application id \"$NOTRINO_BUNDLE_ID\" to quit" >/dev/null 2>&1 || true
  for _ in $(seq 1 25); do
    notrino_is_running || return 0
    sleep 0.2
  done
  echo "warning: Nōtrino ($NOTRINO_BUNDLE_ID) is still running after 5s" >&2
  return 1
}

# notrino_install <app-path>: replaces Nōtrino.app in ${NOTRINO_APPS_DIR:-/Applications} with <app-path> and
# launches it, with no disk image to mount. The running copy is quit first (`notrino_quit_running`); the new bundle
# is copied beside the old one and swapped in, so a failed copy leaves the old app in place.
# NOTRINO_INSTALL_TEST=1 skips the quit and the launch (scripts/tests/install-test.sh).
notrino_install() {
  local app="$1" dest stage
  dest="${NOTRINO_APPS_DIR:-/Applications}/Nōtrino.app"
  stage="$dest.installing"
  if [[ ! -d "$app/Contents" ]]; then
    echo "error: $app is not an app bundle" >&2
    return 1
  fi
  if [[ "${NOTRINO_INSTALL_TEST:-}" == 1 ]]; then
    echo "skipped (test): quit Nōtrino"
  else
    notrino_quit_running || return 1
  fi
  rm -rf "$stage"
  ditto "$app" "$stage" || { rm -rf "$stage"; return 1; }
  rm -rf "$dest"
  mv "$stage" "$dest"
  echo "Installed $dest"
  if [[ "${NOTRINO_INSTALL_TEST:-}" == 1 ]]; then
    echo "skipped (test): open $dest"
  else
    open "$dest"
  fi
}

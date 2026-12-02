#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")"

INSTALL=0
for arg in "$@"; do
  case "$arg" in
    --install) INSTALL=1 ;;
    -h|--help)
      echo "Usage: $0 [--install]"
      echo "  --install   Move Paddock.app into /Applications and launch it"
      exit 0
      ;;
  esac
done

echo "› Building release binary…"
swift build -c release

# The app drives `paddock`, which drives `paddockd` — none of which the bundle used to
# contain. A downloaded Paddock.app therefore worked only on a machine that
# also had this repo checked out and built. Ship them together.
echo "› Building CLI + daemon…"
(cd .. && cargo build --release)

# One source of truth for the version: the workspace Cargo.toml. Sparkle
# compares CFBundleVersion between the running app and the appcast, so the
# app, the tag, and the appcast must all agree on this string.
VERSION=$(grep -m1 '^version' ../Cargo.toml | cut -d'"' -f2)
echo "› Version $VERSION (from Cargo.toml)"

# Generate the icon if missing or older than its generator.
if [ ! -f AppIcon.icns ] || [ make-icon.swift -nt AppIcon.icns ]; then
  echo "› Generating AppIcon.icns…"
  swift make-icon.swift
fi

# Where the finished bundle lands. Decided up front so the staged copy moves
# to its final home in one hop: an install must never transit the Desktop.
if [ "$INSTALL" = "1" ]; then
  DEST="/Applications/Paddock.app"
else
  DEST="$HOME/Desktop/Paddock.app"
fi

# Assemble and sign in the build directory, then move into place.
#
# The Desktop is iCloud-synced on some machines, and the file provider stamps
# `com.apple.FinderInfo` onto anything that lands there. codesign refuses to
# sign — or verify — a bundle carrying it, so signing *in situ* on the Desktop
# fails outright. Staging on the repo's own volume keeps the artifact clean at
# the moment it is created and signed, which is the moment that matters for the
# DMG.
#
# Staging alone is not enough, though. This used to move stage → Desktop →
# /Applications, so an installed bundle picked up the file provider's xattrs in
# passing and arrived unverifiable — after the verify below had already passed
# on a copy that was no longer the one being installed. Hence the single hop,
# and the re-verify at the destination.
APP="$PWD/.build/stage/Paddock.app"
echo "› Assembling $DEST"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks" \
         "$APP/Contents/Helpers"

cp .build/release/Paddock "$APP/Contents/MacOS/Paddock"
cp AppIcon.icns             "$APP/Contents/Resources/AppIcon.icns"

# Contents/Helpers is Apple's location for auxiliary executables. `paddock` finds
# `paddockd` and `paddock-helper` beside itself, so all three have to travel together.
for bin in paddock paddockd paddock-helper; do
  cp "../target/release/$bin" "$APP/Contents/Helpers/$bin"
done

# Sparkle rides in Contents/Frameworks; the binary's rpath
# (@executable_path/../Frameworks, set in Package.swift) finds it there.
cp -R .build/release/Sparkle.framework "$APP/Contents/Frameworks/"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>                 <string>Paddock</string>
    <key>CFBundleDisplayName</key>          <string>Paddock</string>
    <key>CFBundleIdentifier</key>           <string>dev.paddock.app</string>
    <key>CFBundleVersion</key>              <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>   <string>${VERSION}</string>
    <key>CFBundleExecutable</key>           <string>Paddock</string>
    <key>CFBundlePackageType</key>          <string>APPL</string>
    <key>CFBundleSupportedPlatforms</key>   <array><string>MacOSX</string></array>
    <key>CFBundleIconFile</key>             <string>AppIcon</string>
    <key>CFBundleIconName</key>             <string>AppIcon</string>
    <key>LSMinimumSystemVersion</key>       <string>14.0</string>
    <key>NSHighResolutionCapable</key>      <true/>
    <key>NSHumanReadableCopyright</key>     <string>© 2026 Tom Shafer</string>
    <!-- Sparkle self-updates: the feed is an asset on the latest GitHub
         Release; updates are EdDSA-signed in CI (release.yml). -->
    <key>SUFeedURL</key>                    <string>https://github.com/shaferllc/dply-local/releases/latest/download/appcast.xml</string>
    <key>SUPublicEDKey</key>                <string>u0R+xh/MzqvsEHAtfH6BV5OuqAU022QuO4KhtGVoZKQ=</string>
    <key>SUEnableAutomaticChecks</key>      <true/>
    <key>SUScheduledCheckInterval</key>     <integer>86400</integer>
</dict>
</plist>
PLIST

# Ad-hoc sign for a stable identity.
#
# Two things this has to get right, both of which were silently wrong before:
#
# 1. Extended attributes. A bundle assembled on the Desktop picks up
#    `com.apple.FinderInfo`, and codesign refuses it outright ("resource fork,
#    Finder information, or similar detritus not allowed"). The failure was
#    swallowed by `|| true`, leaving a half-signed bundle that failed
#    `codesign --verify` — which is also what Gatekeeper checks.
#
# 2. Signing order. `--deep` is deprecated and doesn't reliably seal nested
#    code; Apple's rule is inside-out. Now that Contents/Helpers holds three
#    executables, that stopped being optional.
xattr -cr "$APP"
for bin in "$APP"/Contents/Helpers/*; do
  codesign --force --sign - "$bin" 2>/dev/null
done
codesign --force --sign - "$APP/Contents/Frameworks/Sparkle.framework" 2>/dev/null
codesign --force --sign - "$APP"
# Fail loudly rather than shipping a bundle Gatekeeper will reject. Checked here,
# on the staged copy, because this is the artifact the DMG is cut from.
codesign --verify --deep --strict "$APP"
echo "› Signed and verified"

if [ "$INSTALL" = "1" ]; then
  echo "› Installing to $DEST (will quit any running Paddock first)"
  /usr/bin/pkill -x Paddock 2>/dev/null || true
  /bin/sleep 0.3
fi

rm -rf "$DEST"
mv "$APP" "$DEST"
APP="$DEST"
touch "$APP"

# Verify the artifact that actually landed, not the one we signed. A bundle can
# acquire `com.apple.FinderInfo` in transit — the iCloud file provider stamps
# anything arriving on a synced Desktop — and codesign then refuses the whole
# bundle, which is precisely what Gatekeeper does too. Stripping xattrs does not
# disturb the signature: they are not sealed, they are what stops it being read.
xattr -cr "$DEST"
if codesign --verify --deep --strict "$DEST" 2>/dev/null; then
  echo "› Verified at $DEST"
else
  # A synced Desktop can re-stamp at any moment, so this is a warning there and
  # a hard failure for an install, which has to be launchable.
  if [ "$INSTALL" = "1" ]; then
    echo "✗ $DEST failed signature verification after install" >&2
    exit 1
  fi
  echo "! $DEST carries file-provider xattrs; re-run 'xattr -cr' before cutting a DMG" >&2
fi

if [ "$INSTALL" = "1" ]; then
  open "$DEST"
  echo "› Installed and launched."
else
  echo "› Done. Open with:  open '$APP'"
  echo "  Or run:  $0 --install   to drop it in /Applications."
fi

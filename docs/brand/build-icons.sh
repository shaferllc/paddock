#!/usr/bin/env bash
# Rebuilds every Paddock icon asset from docs/brand/paddock-icon.svg and
# paddock-tray.svg. Needs rsvg-convert and `cargo tauri` (cargo install tauri-cli).
# The SwiftUI icon (gui/make-icon.swift) draws the same geometry natively.
set -euo pipefail
cd "$(dirname "$0")"
OUT=../../app/src-tauri/icons
TMP=$(mktemp -d)
rsvg-convert -w 1024 -h 1024 paddock-icon.svg -o "$TMP/master.png"
cp paddock-icon.svg "$OUT/icon.svg"
(cd ../../app && cargo tauri icon "$TMP/master.png" -o "$TMP/out" >/dev/null)
# Keep only what tauri.conf.json and the bundlers use (no android/ios sets).
for f in 32x32.png 64x64.png 128x128.png 128x128@2x.png icon.png icon.icns icon.ico \
         Square*Logo.png StoreLogo.png; do cp "$TMP"/out/$f "$OUT/"; done
# macOS menu-bar template: black on transparent, macOS recolours it.
rsvg-convert -w 18 -h 18 paddock-tray.svg -o "$OUT/trayTemplate.png"
rsvg-convert -w 36 -h 36 paddock-tray.svg -o "$OUT/trayTemplate@2x.png"
# Linux PNG sizes.
rsvg-convert -w 256 -h 256 paddock-icon.svg -o "$OUT/256x256.png"
rsvg-convert -w 512 -h 512 paddock-icon.svg -o "$OUT/512x512.png"
rm -rf "$TMP"

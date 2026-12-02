#!/usr/bin/env bash
# Build dpl, dpld and dpl-helper from the workspace and stage them where
# `tauri build` bundles them (bundle.externalBin -> src-tauri/binaries/<name>-<target-triple>).
# Tauri puts them next to the app executable (macOS: Contents/MacOS), which is the
# first place the app looks for `dpl`, so the bundle works on a machine without the repo.
#
#   scripts/stage-binaries.sh            # build + copy
#   SKIP_CARGO=1 scripts/stage-binaries.sh   # copy existing target/release binaries only
set -euo pipefail

APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(cd "$APP_DIR/.." && pwd)"
OUT="$APP_DIR/src-tauri/binaries"
TRIPLE="${TAURI_ENV_TARGET_TRIPLE:-${TARGET_TRIPLE:-$(rustc -vV | sed -n 's/^host: //p')}}"
EXT=""; case "$TRIPLE" in *windows*) EXT=".exe";; esac

cd "$ROOT"
if [ -z "${SKIP_CARGO:-}" ]; then
  if [ "$TRIPLE" = "$(rustc -vV | sed -n 's/^host: //p')" ]; then
    cargo build --release -p dpl -p dpld -p dpl-helper
    SRC="$ROOT/target/release"
  else
    cargo build --release --target "$TRIPLE" -p dpl -p dpld -p dpl-helper
    SRC="$ROOT/target/$TRIPLE/release"
  fi
else
  SRC="$ROOT/target/release"
fi

mkdir -p "$OUT"
for bin in dpl dpld dpl-helper; do
  [ -f "$SRC/$bin$EXT" ] || { echo "missing $SRC/$bin$EXT" >&2; exit 1; }
  cp -f "$SRC/$bin$EXT" "$OUT/$bin-$TRIPLE$EXT"
  chmod +x "$OUT/$bin-$TRIPLE$EXT"
  echo "staged $bin-$TRIPLE$EXT"
done

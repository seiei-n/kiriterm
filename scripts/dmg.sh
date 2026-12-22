#!/bin/bash
# Create a macOS drag-and-drop .dmg containing KiriTerm.app and an /Applications symlink.
#
# Usage: scripts/dmg.sh [path/to/KiriTerm.app] [output.dmg]
# Env:
#   CODESIGN_IDENTITY  Optional Developer ID Application identity to sign the .dmg.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP="${1:-target/KiriTerm.app}"
OUT="${2:-target/KiriTerm-${VERSION}-macos-arm64.dmg}"

if [ ! -d "$APP" ]; then
  echo "error: $APP not found (run scripts/bundle.sh release first)" >&2
  exit 1
fi

STAGE=$(mktemp -d "${TMPDIR:-/tmp}/kiriterm-dmg.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT

# Copy with ditto to preserve symlinks, permissions, and code signatures.
ditto "$APP" "$STAGE/KiriTerm.app"
ln -s /Applications "$STAGE/Applications"

rm -f "$OUT"
hdiutil create \
  -volname "KiriTerm ${VERSION}" \
  -srcfolder "$STAGE" \
  -ov \
  -format UDZO \
  -imagekey zlib-level=9 \
  "$OUT" >/dev/null

if [ -n "${CODESIGN_IDENTITY:-}" ] && [ "${CODESIGN_IDENTITY}" != "-" ]; then
  codesign --force --timestamp --sign "$CODESIGN_IDENTITY" "$OUT"
fi

echo "built $OUT ($(du -h "$OUT" | awk '{print $1}'))"

#!/bin/bash
# Release build + bundle, with optional Developer ID signing and notarization.
#
# Usage: scripts/release.sh
# Env:
#   CODESIGN_IDENTITY   "Developer ID Application: Name (TEAMID)" for signing.
#                       Defaults to ad-hoc "-" (local use only, not notarizable).
#   NOTARY_PROFILE      Keychain profile created with:
#                         xcrun notarytool store-credentials <profile> \
#                           --apple-id ... --team-id ... --password ...
#                       When set and a Developer ID identity is used, the app
#                       is submitted to notarytool and stapled.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -z "${CODESIGN_IDENTITY:-}" ]; then
  echo "CODESIGN_IDENTITY is not set: building an ad-hoc signed app (local use only)." >&2
fi
scripts/bundle.sh release

APP="target/KiriTerm.app"

if [ -n "${NOTARY_PROFILE:-}" ] && [ -n "${CODESIGN_IDENTITY:-}" ] && [ "$CODESIGN_IDENTITY" != "-" ]; then
  ZIP="target/KiriTerm-notarize.zip"
  ditto -c -k --keepParent "$APP" "$ZIP"
  xcrun notarytool submit "$ZIP" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
  rm -f "$ZIP"
  spctl --assess --type execute --verbose "$APP" || true
else
  echo "Skipping notarization (set CODESIGN_IDENTITY and NOTARY_PROFILE to enable)."
fi

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DMG="target/KiriTerm-${VERSION}-macos-arm64.dmg"
scripts/dmg.sh "$APP" "$DMG"

if [ -n "${NOTARY_PROFILE:-}" ] && [ -n "${CODESIGN_IDENTITY:-}" ] && [ "$CODESIGN_IDENTITY" != "-" ]; then
  xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
fi

echo "Release app: $APP"
echo "Release dmg: $DMG"

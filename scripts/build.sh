#!/bin/bash
# Baut Fluester.app und signiert sie mit einem festen lokalen Zertifikat.
# Dadurch bleiben die macOS-Freigaben (Bedienungshilfen, Mikrofon) über
# Neubauten hinweg erhalten – bei Ad-hoc-Signatur verfallen sie jedes Mal.
set -euo pipefail
cd "$(dirname "$0")/.."
KC="$HOME/Library/Keychains/fluester-signing.keychain-db"
ID="Fluester Local Signing"
APP="src-tauri/target/release/bundle/macos/Fluester.app"

npx tauri build
if [ -f "$KC" ]; then
  security unlock-keychain -p fluester "$KC"
  codesign --force --options runtime --entitlements src-tauri/entitlements.plist \
    --keychain "$KC" -s "$ID" "$APP"
  codesign --verify --strict "$APP"
  codesign -d -r- "$APP" 2>&1 | tail -1
else
  echo "Hinweis: Signatur-Keychain fehlt, App bleibt ad-hoc signiert." >&2
fi
if [ "${1:-}" = "--install" ]; then
  pkill -x fluester || true
  rm -rf /Applications/Fluester.app
  ditto "$APP" /Applications/Fluester.app
  open /Applications/Fluester.app
fi

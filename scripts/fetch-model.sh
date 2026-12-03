#!/bin/bash
# Lädt Parakeet TDT 0.6b v3 (int8, ONNX) nach src-tauri/resources/model
set -euo pipefail
dest="$(cd "$(dirname "$0")/.." && pwd)/src-tauri/resources/model"
tmp="$(mktemp -d)"
curl -fL --retry 3 -o "$tmp/m.tar.gz" https://blob.handy.computer/parakeet-v3-int8.tar.gz
tar -xzf "$tmp/m.tar.gz" -C "$tmp"
mkdir -p "$dest"
find "$tmp" -type f \( -name '*.onnx' -o -name 'vocab.txt' \) -exec mv {} "$dest/" \;
rm -rf "$tmp"
ls -lh "$dest"

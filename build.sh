#!/bin/bash
# Builds "dist/Last Commit.app". Pass --install to also copy it to /Applications and open it.
set -euo pipefail
cd "$(dirname "$0")"

export MACOSX_DEPLOYMENT_TARGET=14.4
cargo build --release

app="dist/Last Commit.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp Info.plist "$app/Contents/"
cp target/release/last-commit "$app/Contents/MacOS/"
codesign --force --sign - "$app"
echo "Built $app"

if [[ "${1:-}" == "--install" ]]; then
  pkill -x last-commit || true
  rm -rf "/Applications/Last Commit.app"
  cp -R "$app" /Applications/
  open "/Applications/Last Commit.app"
  echo "Installed to /Applications"
fi

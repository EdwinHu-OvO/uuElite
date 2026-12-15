#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
app="$PWD/uuElite Capture Probe.app"
mkdir -p "$app/Contents/MacOS"
cp target/debug/macos-capture-probe "$app/Contents/MacOS/"
cp platform/macos/Info.plist "$app/Contents/Info.plist"
# Development-only stable designated requirement: avoid binding TCC to each build's cdhash.
# Distribution must use a real Developer ID identity, not this local ad-hoc signature.
codesign --force --sign - --requirements '=designated => identifier "dev.uuelite.capture-probe"' "$app"
printf '%s\n' "$app"

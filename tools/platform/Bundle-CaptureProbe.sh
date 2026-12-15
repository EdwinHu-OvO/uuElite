#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
app="$PWD/uuElite Capture Probe.app"
mkdir -p "$app/Contents/MacOS"
profile="${1:-debug}"
case "$profile" in debug|release) ;; *) echo "profile must be debug or release" >&2; exit 2 ;; esac
cp "target/$profile/macos-capture-probe" "$app/Contents/MacOS/"
cp platform/macos/Info.plist "$app/Contents/Info.plist"
# Development-only stable designated requirement: avoid binding TCC to each build's cdhash.
# Distribution must use a real Developer ID identity, not this local ad-hoc signature.
codesign --force --sign - --requirements '=designated => identifier "dev.uuelite.capture-probe"' "$app"
printf '%s\n' "$app"

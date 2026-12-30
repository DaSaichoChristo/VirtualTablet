#!/usr/bin/env bash
# Build (unless --no-build) and install the debug APK on the connected tablet.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "${1:-}" != "--no-build" ]]; then
  ./scripts/build-android.sh
fi

APK="android/app/build/outputs/apk/debug/app-debug.apk"
if [[ ! -f "$APK" ]]; then
  echo "APK not found at $APK; run ./scripts/build-android.sh first" >&2
  exit 1
fi

adb install -r "$APK"

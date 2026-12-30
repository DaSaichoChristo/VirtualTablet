#!/usr/bin/env bash
# Build the Virtual Tablet Android debug APK.
set -euo pipefail
cd "$(dirname "$0")/.."

export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"

cd android
exec ./gradlew --console=plain assembleDebug "$@"

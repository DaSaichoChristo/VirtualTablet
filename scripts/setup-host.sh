#!/usr/bin/env bash
# Check the host build/run prerequisites without installing or changing anything.
#
# Usage: scripts/setup-host.sh [--help]
# Exit codes: 0 all required tools present; 1 missing/incompatible prerequisite;
#             2 usage error.
# No sudo, apt, network, ADB server, or tablet access is performed.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/setup-host.sh [--help]

Read-only host prerequisite check for Virtual Tablet M4. Prints per-tool
status and actionable install guidance. Never runs sudo, package managers, or
modifies the system.

Checked:
  - rustc/cargo (Rust toolchain)
  - ffmpeg with h264_vaapi and/or libx264
  - ffprobe (optional verification tool)
  - hyprctl/Hyprland 0.57.2+
  - adb (android-tools)
  - JDK 17
  - /dev/uinput writability/group guidance for real M4 input (warn only)
  - Android SDK platform 35 and build-tools 35 (ANDROID_HOME or ~/Android/Sdk)

Exit codes: 0 ready; 1 missing/incompatible prerequisite; 2 usage error.
EOF
}

if [[ "${1:-}" == "--help" || "${1:-}" == "-h" ]]; then
  usage
  exit 0
fi
if [[ $# -gt 0 ]]; then
  echo "setup-host: unknown argument: $1" >&2
  usage >&2
  exit 2
fi

failures=0
warnings=0

ok() { printf '[ OK ] %s\n' "$*"; }
warn() { printf '[WARN] %s\n' "$*"; warnings=$((warnings + 1)); }
miss() {
  printf '[FAIL] %s\n' "$*"
  failures=$((failures + 1))
}

guidance() {
  printf '       guidance: %s\n' "$*"
}

# ---------------------------------------------------------------------------
# Rust toolchain
# ---------------------------------------------------------------------------
if command -v rustc >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
  ok "rustc $(rustc --version | awk '{print $2}'), $(cargo --version)"
else
  miss "rustc/cargo not found in PATH"
  guidance "install Rust via https://rustup.rs or your distro's rust/cargo packages"
fi

# ---------------------------------------------------------------------------
# FFmpeg + at least one H.264 encoder
# ---------------------------------------------------------------------------
if command -v ffmpeg >/dev/null 2>&1; then
  encoders="$(ffmpeg -hide_banner -encoders 2>/dev/null || true)"
  has_vaapi=0
  has_x264=0
  grep -qE '^[[:space:]]*V[A-Z.]*[[:space:]]+h264_vaapi([[:space:]]|$)' <<<"$encoders" && has_vaapi=1
  grep -qE '^[[:space:]]*V[A-Z.]*[[:space:]]+libx264([[:space:]]|$)' <<<"$encoders" && has_x264=1
  if (( has_vaapi || has_x264 )); then
    ok "ffmpeg $(ffmpeg -version 2>/dev/null | awk 'NR==1 {print $3}') encoders: h264_vaapi=$has_vaapi libx264=$has_x264"
    if (( has_vaapi == 0 )); then
      warn "h264_vaapi encoder not reported; host will use libx264 fallback"
      guidance "AMD/Intel VAAPI hosts usually need FFmpeg built with VAAPI and /dev/dri/renderD128 access"
    fi
  else
    miss "ffmpeg found but neither h264_vaapi nor libx264 is available"
    guidance "install an FFmpeg build with h264_vaapi and/or libx264 (e.g. distro ffmpeg package)"
  fi
else
  miss "ffmpeg not found in PATH"
  guidance "install FFmpeg with h264_vaapi and/or libx264 (e.g. sudo pacman -S ffmpeg on Omarchy)"
fi

if command -v ffprobe >/dev/null 2>&1; then
  ok "ffprobe $(ffprobe -version 2>/dev/null | awk 'NR==1 {print $3}')"
else
  warn "ffprobe not found in PATH (needed for color/stream verification, not for streaming)"
  guidance "install ffprobe with the FFmpeg package"
fi

# ---------------------------------------------------------------------------
# Hyprland / hyprctl (0.57.2+)
# ---------------------------------------------------------------------------
MIN_HYPRLAND="0.57.2"
if command -v hyprctl >/dev/null 2>&1; then
  hypr_version="$(hyprctl version 2>/dev/null | sed -n 's/^Hyprland \([0-9][0-9.]*\).*/\1/p' | head -n 1 || true)"
  if [[ -z "$hypr_version" ]]; then
    # Some builds print just a version string on the first line.
    hypr_version="$(hyprctl version 2>/dev/null | head -n 1 | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -n 1 || true)"
  fi
  if [[ -n "$hypr_version" ]]; then
    if [[ "$(printf '%s\n%s\n' "$MIN_HYPRLAND" "$hypr_version" | sort -V | head -n 1)" == "$MIN_HYPRLAND" ]]; then
      ok "hyprctl (Hyprland $hypr_version >= $MIN_HYPRLAND)"
    else
      miss "Hyprland $hypr_version is older than required $MIN_HYPRLAND"
      guidance "update Hyprland to 0.57.2 or newer (Omarchy packages)"
    fi
  else
    warn "hyprctl found but Hyprland version could not be determined (is Hyprland running?)"
    guidance "run from an active Hyprland session; M3 requires Hyprland $MIN_HYPRLAND+ with hl.monitor support"
  fi
else
  miss "hyprctl not found in PATH"
  guidance "install/start Hyprland $MIN_HYPRLAND+ (Omarchy desktop session)"
fi

# ---------------------------------------------------------------------------
# adb
# ---------------------------------------------------------------------------
if command -v adb >/dev/null 2>&1; then
  ok "adb $(adb version 2>/dev/null | awk 'NR==1 {print $5}')"
else
  miss "adb not found in PATH"
  guidance "install android-tools/platform-tools and ensure adb is in PATH"
fi

# ---------------------------------------------------------------------------
# JDK 17
# ---------------------------------------------------------------------------
if command -v java >/dev/null 2>&1; then
  java_line="$(java -version 2>&1 | head -n 1 || true)"
  java_major="$(sed -nE 's/.*version "([0-9]+)(\.[0-9]+)*.*/\1/p' <<<"$java_line" | head -n 1 || true)"
  if [[ "$java_major" == "17" ]]; then
    ok "JDK 17 ($java_line)"
  else
    miss "JDK 17 required, found: ${java_line:-java version unknown}"
    guidance "install JDK 17 and set JAVA_HOME/alternatives to it (Android Gradle Plugin 8.7 requires 17)"
  fi
else
  miss "java not found in PATH"
  guidance "install JDK 17 (e.g. openjdk-17 / jdk17-openjdk / temurin-17)"
fi

# ---------------------------------------------------------------------------
# /dev/uinput for real touch/stylus input (M4; optional for video/fake sink)
# ---------------------------------------------------------------------------
if [[ -e /dev/uinput ]]; then
  if [[ -w /dev/uinput ]]; then
    ok "/dev/uinput writable for M4 input devices"
  else
    warn "/dev/uinput exists but is not writable by $(id -un); real touch/stylus input will be unavailable"
    guidance "load the uinput module (e.g. /etc/modules-load.d/uinput.conf -> uinput), add udev rule KERNEL==\"uinput\", SUBSYSTEM==\"misc\", GROUP=\"input\", MODE=\"0660\", add the user to group input, then re-login; never run vt-host as root (fake sink/video-only still work)"
  fi
else
  warn "/dev/uinput not present; real touch/stylus input will be unavailable (video-only/fake sink still work)"
  guidance "load the uinput kernel module and install the udev rule KERNEL==\"uinput\", SUBSYSTEM==\"misc\", GROUP=\"input\", MODE=\"0660\" plus user membership in group input"
fi

# ---------------------------------------------------------------------------
# Android SDK platform 35 + build-tools 35
# ---------------------------------------------------------------------------
SDK="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
if [[ -d "$SDK" ]]; then
  if [[ -d "$SDK/platforms/android-35" ]]; then
    ok "Android SDK platform 35 at $SDK/platforms/android-35"
  else
    miss "Android SDK platform 35 missing under $SDK/platforms"
    guidance "set ANDROID_HOME to an SDK with platforms;android-35 (sdkmanager 'platforms;android-35')"
  fi
  if compgen -G "$SDK/build-tools/35.*" >/dev/null; then
    bt="$(find "$SDK/build-tools" -maxdepth 1 -mindepth 1 -type d -name '35.*' -printf '%f\n' 2>/dev/null | sort -V | tail -n 1)"
    ok "Android SDK build-tools $bt at $SDK/build-tools/$bt"
  else
    miss "Android SDK build-tools 35.* missing under $SDK/build-tools"
    guidance "install build-tools;35.0.0 via sdkmanager and set ANDROID_HOME"
  fi
else
  miss "Android SDK directory not found (ANDROID_HOME=${ANDROID_HOME:-unset}, fallback $HOME/Android/Sdk)"
  guidance "install Android SDK command-line tools, platform 35, build-tools 35, and set ANDROID_HOME"
fi

if (( failures == 0 )); then
  printf 'setup-host: ready (%d warning(s))\n' "$warnings"
  exit 0
fi
printf 'setup-host: not ready (%d missing/incompatible prerequisite(s), %d warning(s))\n' "$failures" "$warnings"
exit 1

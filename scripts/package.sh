#!/usr/bin/env bash
# Build and stage a self-contained Virtual Tablet M3 distribution.
#
# Usage: scripts/package.sh [--no-build] [--help]
# Output: dist/virtualtablet-<version>/
# Exit codes: 0 success; 1 missing prerequisite/build/package failure;
#             2 usage error.
# Never prompts, never uses sudo, and excludes secrets/state/logs/build caches.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

usage() {
  cat <<'EOF'
Usage: scripts/package.sh [--no-build] [--help]

Builds the release host binary (cargo build --release) and the debug Android
APK (scripts/build-android.sh), then writes:

  dist/virtualtablet-<version>/
    vt-host
    virtualtablet.apk
    README.md
    protocol/README.md
    docs/
    scripts/setup-host.sh
    scripts/build-android.sh
    scripts/install-android.sh
    scripts/stimulus.sh
    manifest.txt
    SHA256SUMS

--no-build uses existing target/release/vt-host and
android/app/build/outputs/apk/debug/app-debug.apk (both must exist).

Exit codes: 0 success; 1 missing prerequisite/build/package failure;
            2 usage error.
No interactive prompts, no sudo, no ADB/tablet access.
EOF
}

BUILD=1
while [[ $# -gt 0 ]]; do
  case "$1" in
    --help|-h)
      usage
      exit 0
      ;;
    --no-build)
      BUILD=0
      shift
      ;;
    *)
      echo "package: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

die() {
  echo "package: error: $*" >&2
  exit 1
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "missing prerequisite: $1"
}

require_cmd cargo
require_cmd rustc
require_cmd sha256sum

VERSION="$(sed -nE 's/^version[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$ROOT/host/Cargo.toml" | head -n 1)"
[[ -n "$VERSION" ]] || die "could not read host version from host/Cargo.toml"
GRADLE_VERSION="$(sed -nE 's/.*versionName[[:space:]]*=[[:space:]]*"([^"]+)".*/\1/p' "$ROOT/android/app/build.gradle.kts" | head -n 1)"
[[ -n "$GRADLE_VERSION" ]] || die "could not read Android versionName from android/app/build.gradle.kts"
if [[ "$GRADLE_VERSION" != "$VERSION" ]]; then
  die "version mismatch: host/Cargo.toml=$VERSION android/app/build.gradle.kts=$GRADLE_VERSION"
fi

HOST_BIN="$ROOT/target/release/vt-host"
APK_SRC="$ROOT/android/app/build/outputs/apk/debug/app-debug.apk"

if (( BUILD == 1 )); then
  echo "package: building vt-host $VERSION (release)"
  cargo build --release --manifest-path "$ROOT/Cargo.toml" || die "cargo build --release failed"
  [[ -x "$ROOT/scripts/build-android.sh" ]] || die "missing executable scripts/build-android.sh"
  echo "package: building Android APK $VERSION (debug)"
  CI=true "$ROOT/scripts/build-android.sh" || die "Android APK build failed"
fi

[[ -x "$HOST_BIN" ]] || die "missing release host binary: $HOST_BIN (run without --no-build first)"
[[ -f "$APK_SRC" ]] || die "missing Android APK: $APK_SRC (run without --no-build first)"

DIST_ROOT="$ROOT/dist"
DIST_DIR="$DIST_ROOT/virtualtablet-$VERSION"
TMP_DIR="$DIST_ROOT/.virtualtablet-$VERSION.tmp.$$"
mkdir -p "$DIST_ROOT"
rm -rf "$TMP_DIR"
cleanup_tmp() {
  rm -rf "$TMP_DIR"
}
trap cleanup_tmp EXIT

mkdir -p "$TMP_DIR/scripts" "$TMP_DIR/docs" "$TMP_DIR/protocol"
install -m 0755 "$HOST_BIN" "$TMP_DIR/vt-host"
install -m 0644 "$APK_SRC" "$TMP_DIR/virtualtablet.apk"
install -m 0644 "$ROOT/README.md" "$TMP_DIR/README.md"
install -m 0644 "$ROOT/protocol/README.md" "$TMP_DIR/protocol/README.md"

for doc in m3-architecture.md m2-architecture.md architecture.md m1-findings.md m0-findings.md; do
  if [[ -f "$ROOT/docs/$doc" ]]; then
    install -m 0644 "$ROOT/docs/$doc" "$TMP_DIR/docs/$doc"
  fi
done
for script in setup-host.sh build-android.sh install-android.sh stimulus.sh; do
  if [[ -f "$ROOT/scripts/$script" ]]; then
    install -m 0755 "$ROOT/scripts/$script" "$TMP_DIR/scripts/$script"
  fi
done

BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat >"$TMP_DIR/manifest.txt" <<EOF
package=virtualtablet
version=$VERSION
built_at=$BUILT_AT
host_binary=vt-host
apk=virtualtablet.apk
apk_build=debug
source=clean-checkout
EOF

# SHA256SUMS covers every staged payload file including manifest.txt.
(
  cd "$TMP_DIR"
  find . -type f ! -name 'SHA256SUMS' -printf '%P\n' \
    | LC_ALL=C sort \
    | xargs -r sha256sum > SHA256SUMS
  sha256sum -c --quiet SHA256SUMS
) || die "failed to write/verify SHA256SUMS"

# Cleanliness guard: never ship state, logs, caches, VCS metadata or secrets.
forbidden="$(find "$TMP_DIR" \( \
  -name '.git' -o -name 'target' -o -name '.gradle' -o -name 'build' \
  -o -name 'state.json' -o -name 'host.lock' -o -name '*.log' \
  -o -name '*.h264' -o -name '.env' -o -name '.env.*' \
  -o -name 'id_rsa*' -o -name '*.pem' -o -name '*.key' \
  -o -name '*token*' -o -name '*secret*' \) -print 2>/dev/null || true)"
if [[ -n "$forbidden" ]]; then
  die "distribution contains forbidden file(s): $forbidden"
fi
rm -rf "$DIST_DIR"
mv "$TMP_DIR" "$DIST_DIR"
trap - EXIT

# Final self-check of the staged directory.
(cd "$DIST_DIR" && sha256sum -c --quiet SHA256SUMS) || die "staged SHA256SUMS verification failed"

echo "package: virtualtablet-$VERSION"
echo "dist: $DIST_DIR"
echo "apk: $DIST_DIR/virtualtablet.apk"
echo "host: $DIST_DIR/vt-host"
exit 0

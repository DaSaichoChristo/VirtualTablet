#!/usr/bin/env bash
# Launch a deterministic stimulus window on an existing vt-* Hyprland output.
#
# Usage: scripts/stimulus.sh [--mode animate|chart] [--output vt-PID-HEX]
#        scripts/stimulus.sh --print-command [--mode animate|chart]
#
# animate: ffplay testsrc2 (moving bars/counter, 60 fps) for the one-hour soak.
# chart:   ffplay smptebars (SMPTE color bars) for host PPM vs tablet color check.
#
# This only focuses the target monitor and starts ffplay; it never creates,
# removes, or reconfigures outputs and never touches ADB/tablet.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: scripts/stimulus.sh [--mode animate|chart] [--output NAME]
       scripts/stimulus.sh --print-command [--mode animate|chart] [--output NAME]

  --mode animate|chart  animate=testsrc2 at 60 fps (soak); chart=smptebars (color)
  --output NAME         existing Hyprland vt-* output (default: auto-detect the
                        unique vt-* output from `hyprctl -j monitors`)
  --print-command       print the ffplay command instead of running it
  --help                show this help

The window opens on --output after `hyprctl dispatch focusmonitor <name>`.
EOF
}

MODE="animate"
OUTPUT=""
PRINT_ONLY=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --mode)
      [[ $# -ge 2 ]] || { echo "stimulus: --mode requires animate|chart" >&2; exit 2; }
      MODE="$2"
      shift 2
      ;;
    --output)
      [[ $# -ge 2 ]] || { echo "stimulus: --output requires a monitor name" >&2; exit 2; }
      OUTPUT="$2"
      shift 2
      ;;
    --print-command)
      PRINT_ONLY=1
      shift
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "stimulus: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$MODE" in
  animate) SOURCE="testsrc2=size=960x540:rate=60" ;;
  chart) SOURCE="smptebars=size=960x540:rate=1" ;;
  *) echo "stimulus: invalid --mode '$MODE' (expected animate|chart)" >&2; exit 2 ;;
esac

if [[ -z "$OUTPUT" ]]; then
  command -v hyprctl >/dev/null 2>&1 || { echo "stimulus: hyprctl not found in PATH" >&2; exit 1; }
  OUTPUT="$(hyprctl -j monitors 2>/dev/null | python3 -c '
import json, sys
mons = json.load(sys.stdin)
names = [m.get("name", "") for m in mons if str(m.get("name", "")).startswith("vt-")]
if len(names) != 1:
    print("", end="")
else:
    print(names[0], end="")
' || true)"
  if [[ -z "$OUTPUT" ]]; then
    echo "stimulus: could not auto-detect a unique vt-* output; pass --output NAME (see hyprctl -j monitors)" >&2
    exit 1
  fi
fi
if [[ ! "$OUTPUT" =~ ^vt-[0-9]+-[0-9a-f]{8,}$ ]]; then
  echo "stimulus: refusing non-vt output name: $OUTPUT" >&2
  exit 2
fi

FFPLAY_ARGS=(
  -hide_banner -loglevel error
  -f lavfi -i "$SOURCE"
  -an -x 960 -y 540
  -window_title "VT stimulus ($MODE)"
)

if (( PRINT_ONLY )); then
  printf 'hyprctl dispatch focusmonitor %q\n' "$OUTPUT"
  printf 'ffplay'
  printf ' %q' "${FFPLAY_ARGS[@]}"
  printf '\n'
  exit 0
fi

command -v hyprctl >/dev/null 2>&1 || { echo "stimulus: hyprctl not found in PATH" >&2; exit 1; }
command -v ffplay >/dev/null 2>&1 || { echo "stimulus: ffplay not found in PATH (install ffmpeg/ffplay)" >&2; exit 1; }
hyprctl dispatch focusmonitor "$OUTPUT" >/dev/null
exec ffplay "${FFPLAY_ARGS[@]}"

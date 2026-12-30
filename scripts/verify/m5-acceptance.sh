#!/usr/bin/env bash
# Virtual Tablet M5 independent acceptance runner (Verification team).
#
# Device-free acceptance for M5 keyboard + two-finger scroll gestures on top of
# M4 touch/stylus input. ALL automated modes use --no-adb --input-sink fake
# --input-log <run>/<name>.actions.jsonl only; never adb/device/sudo, never
# real cursor movement, never /dev/uinput or /dev/input access, never
# builds/installs. Hosts are launched by scripts/verify/m5_loopback.py with
# fake adb/hyprctl shims; this script validates their action JSONL and host log
# markers and compares safety snapshots before/after.
#
# Modes:
#   fake-sink    Deterministic JSONL assertions for keyboard down/up/repeat
#                (`key`), two-finger scroll signed deltas (`scroll`), modifier
#                order, invalid key rejection, release_all clears keys,
#                buttons and scroll state (bye + disconnect + fresh reconnect).
#   capability   Keyboard grant matrix: granted only when requested+available;
#                keyboard-only request emits stream_start.input even when
#                touch is unavailable/blocked; --input off omits grant;
#                --force-no-input keyboard|all omits/narrows keyboard while
#                video streams; old client (no hello.input) gets no keyboard;
#                key before ready rejected; malformed keys non-fatal.
#   gesture      One contact stays pointer; two-contact scroll threshold/
#                deadzone (--scroll-threshold-px 10); palm guard suppresses
#                two-finger scroll while pen is in range and during guard.
#   concurrency  Flood keys + touch/pen input + two-finger scroll while
#                streaming video; compare fps/drops against baseline; verify
#                keys/scroll_events counters match emitted key/scroll actions.
#
# Pinned contract references:
#   docs/m5-architecture.md (key/scroll protocol, markers, CLI)
#   docs/m4-architecture.md (input contract, fake-sink base schema)
#   protocol/README.md sections "Input (M4, additive)" and
#   "Keyboard (M5, additive)".
#
# Safety invariants (non-negotiable):
#   - Automated modes force --input-sink fake --input-log <run-dir> (0600) and
#     --no-adb; real input is never enabled or exercised.
#   - Never kills pre-existing processes; only helper-spawned host PID groups
#     are cleaned up by m5_loopback.py. Pre-existing unrelated vt-host/ffmpeg
#     processes using other runtime dirs are recorded as WARN, never signalled.
#   - Never removes/modifies ADB reverse mappings or Hyprland outputs.
#   - Never runs adb, installs APKs, or touches the tablet/device.
#
# Results/exit codes:
#   PASS (0) only when zero FAIL and zero PENDING checks.
#   FAIL (1) when any check fails.
#   --allow-pending exits 0 if only PENDING remain (no device-free mode emits
#   PENDING; real-device/deferred checks live in docs/verification/m5-report.md).
#
# Usage:
#   scripts/verify/m5-acceptance.sh <mode> [options]
# Options:
#   --seconds N          concurrency duration (default 30; report notes smoke)
#   --log-root DIR       log root (default /tmp/vt-verify-m5)
#   --runtime-dir DIR    host state/lock dir override (default user runtime)
#   --allow-pending      compatibility flag (no-op for M5 automated modes)
#
# Environment equivalents: VT_HOST_BIN, VT_APK_PATH, VT_LOG_ROOT,
# VT_RUNTIME_DIR, VT_CONCURRENCY_SECONDS, VT_ALLOW_PENDING,
# VT_EXPECTED_VERSION, VT_EXPECTED_APK_SHA256.
set -euo pipefail

export LC_ALL=C
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
LOOPBACK_HELPER="$ROOT_DIR/scripts/verify/m5_loopback.py"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify-m5}"
RUNTIME_DIR_OVERRIDE="${VT_RUNTIME_DIR:-}"
EXPECTED_VERSION="${VT_EXPECTED_VERSION:-0.5.0-m5}"
EXPECTED_APK_SHA256="${VT_EXPECTED_APK_SHA256:-d2d495f5f15f9e386f04704d78de64dc1b79cac6421f2db5cc7ac810ef1a1498}"
CONCURRENCY_SECONDS="${VT_CONCURRENCY_SECONDS:-30}"
ALLOW_PENDING="${VT_ALLOW_PENDING:-0}"

MODE=""
HOST_PID=""
RUN_DIR=""
SUMMARY_FILE=""
CHECKS_FILE=""
RUNTIME_DIR=""
HOST_VERSION=""
HOST_SHA256=""
APK_SHA256=""
HOST_RUN=0
HOST_M5_READY=0
HOST_M5_MISSING=""

# ---------------------------------------------------------------------------
# Reporting / checks / cleanup
# ---------------------------------------------------------------------------
usage() {
  sed -n '2,/^set -euo pipefail$/p' "${BASH_SOURCE[0]}" | sed '$d' | sed 's/^# \{0,1\}//'
}

die() {
  local msg="$1"
  printf 'ERROR: %s\n' "$msg" >&2
  if [[ -n "$CHECKS_FILE" ]]; then
    printf 'FAIL\tfatal\t%s\n' "$msg" >> "$CHECKS_FILE"
  fi
  exit 1
}

report() {
  if [[ -n "$SUMMARY_FILE" ]]; then
    printf '%s\n' "$*" | tee -a "$SUMMARY_FILE"
  else
    printf '%s\n' "$*"
  fi
}

report_command() {
  local line
  line="$(printf '%q ' "$@")"
  line="${line% }"
  if [[ -n "$RUN_DIR" ]]; then
    printf '%s\n' "$line" >> "$RUN_DIR/commands.log"
  fi
  printf 'command: %s\n' "$line"
}

record_check() {
  printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$CHECKS_FILE"
}
pass() { record_check PASS "$1" "$2"; }
warn() { record_check WARN "$1" "$2"; }
fail() { record_check FAIL "$1" "$2"; }
pending() { record_check PENDING "$1" "$2"; }

record_tsv() {
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    record_check "$level" "$name" "${detail:-}"
  done
}

pid_alive() {
  local pid="${1:-}"
  [[ -n "$pid" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  if [[ -r "/proc/$pid/stat" ]]; then
    local state
    state="$(awk '{print $3}' "/proc/$pid/stat" 2>/dev/null || true)"
    [[ "$state" != "Z" ]] || return 1
  fi
  return 0
}

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
  fi
  HOST_PID=""
  exit "$rc"
}
trap cleanup EXIT INT TERM

init_run_dir() {
  local mode="$1" base dir n=1
  mkdir -p "$LOG_ROOT"
  base="$LOG_ROOT/$(date -u +%Y%m%dT%H%M%SZ)-$mode"
  dir="$base"
  while [[ -e "$dir" ]]; do
    dir="${base}-$n"
    n=$((n + 1))
  done
  mkdir -p "$dir"
  RUN_DIR="$dir"
  SUMMARY_FILE="$RUN_DIR/summary.txt"
  CHECKS_FILE="$RUN_DIR/checks.tsv"
  : > "$CHECKS_FILE"
  : > "$SUMMARY_FILE"
  : > "$RUN_DIR/commands.log"
}

runtime_state_dir() {
  if [[ -n "$RUNTIME_DIR_OVERRIDE" ]]; then
    printf '%s\n' "$RUNTIME_DIR_OVERRIDE"
  elif [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
    printf '%s\n' "$XDG_RUNTIME_DIR/virtualtablet"
  else
    printf '%s\n' "/tmp/virtualtablet-$(id -u)"
  fi
}

checks_have_fail() {
  awk -F'\t' '$1 == "FAIL" { f = 1 } END { exit(f ? 0 : 1) }' "$CHECKS_FILE"
}

checks_have_pending() {
  awk -F'\t' '$1 == "PENDING" { f = 1 } END { exit(f ? 0 : 1) }' "$CHECKS_FILE"
}

# ---------------------------------------------------------------------------
# Pinned schema / marker validators (M4 7.5 + M5 key/scroll extensions)
# ---------------------------------------------------------------------------
validate_actions_jsonl() { # path [prefix]
  local path="$1" prefix="${2:-fake_action}"
  if [[ ! -f "$path" ]]; then
    fail "${prefix}_missing" "action log not present: $path"
    return 0
  fi
  python3 - "$path" "$prefix" <<'PY' | record_tsv
import json
import re
import stat
import sys
from pathlib import Path

path = Path(sys.argv[1])
prefix = sys.argv[2]

def emit(level, name, detail):
    detail = str(detail).replace("\t", " ").replace("\r", " ").replace("\n", " ")
    print(f"{level}\t{name}\t{detail}")

try:
    text = path.read_text(errors="replace")
    mode = stat.S_IMODE(path.stat().st_mode)
except OSError as exc:
    emit("FAIL", f"{prefix}_read", f"cannot read {path}: {exc}")
    raise SystemExit(0)

emit(
    "PASS" if mode == 0o600 else "FAIL",
    f"{prefix}_permissions",
    f"mode={oct(mode)} expected=0o600 path={path}",
)

lines = [line for line in text.splitlines() if line.strip()]
parsed = []
bad = []
for idx, line in enumerate(lines, 1):
    try:
        obj = json.loads(line)
    except Exception as exc:  # noqa: BLE001
        bad.append(f"line{idx}:{exc}")
        continue
    if not isinstance(obj, dict):
        bad.append(f"line{idx}:not_object")
        continue
    parsed.append((idx, obj))

emit(
    "PASS" if parsed and not bad else "FAIL",
    f"{prefix}_jsonl_parse",
    f"actions={len(parsed)} bad={len(bad)} sample={bad[:3]}",
)

def is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)

common = {"seq", "session", "action"}
schemas = {
    "pointer_move": common | {"x", "y"},
    "pointer_button": common | {"button", "pressed"},
    "modifiers": common | {"keys", "pressed"},
    "tablet": common | {
        "tool", "phase", "x", "y", "pressure", "tilt_x", "tilt_y", "mapping"
    },
    "key": common | {"keycode", "phase", "modifiers"},
    "scroll": common | {"dx", "dy"},
    "release_all": common | {"reason"},
}
reasons = {"session_end", "disconnect", "bye", "stop", "superseded"}
modifier_keys = {"shift", "ctrl", "alt", "meta"}
tools = {"pen", "eraser"}
phases = {"hover", "down", "move", "up", "cancel"}
key_phases = {"down", "up", "repeat"}

errs = []
prev_seq = None
sessions = set()
counts = {}
for idx, obj in parsed:
    seq = obj.get("seq")
    if not is_int(seq):
        errs.append(f"line{idx}:seq_type")
    else:
        if prev_seq is not None and seq <= prev_seq:
            errs.append(f"line{idx}:seq_not_increasing({prev_seq}->{seq})")
        prev_seq = seq
    sess = obj.get("session")
    if not isinstance(sess, str) or not re.fullmatch(r"[0-9a-f]{8,32}", sess):
        errs.append(f"line{idx}:session={sess!r}")
    else:
        sessions.add(sess)
    action = obj.get("action")
    if action not in schemas:
        errs.append(f"line{idx}:unknown_action={action!r}")
        continue
    counts[action] = counts.get(action, 0) + 1
    keys = set(obj.keys())
    if keys != schemas[action]:
        errs.append(
            f"line{idx}:{action}:keys_missing={sorted(schemas[action] - keys)}"
            f":keys_extra={sorted(keys - schemas[action])}"
        )
    if action == "pointer_move":
        if not is_int(obj.get("x")) or not is_int(obj.get("y")):
            errs.append(f"line{idx}:pointer_move:xy_not_int")
    elif action == "pointer_button":
        if obj.get("button") != "left" or not isinstance(obj.get("pressed"), bool):
            errs.append(f"line{idx}:pointer_button:invalid")
    elif action == "modifiers":
        keys_v = obj.get("keys")
        if (
            not isinstance(keys_v, list)
            or any(k not in modifier_keys for k in keys_v)
            or len(set(keys_v)) != len(keys_v)
            or not isinstance(obj.get("pressed"), bool)
        ):
            errs.append(f"line{idx}:modifiers:invalid keys={keys_v!r}")
    elif action == "tablet":
        if (
            obj.get("tool") not in tools
            or obj.get("phase") not in phases
            or not is_int(obj.get("x"))
            or not is_int(obj.get("y"))
            or not is_int(obj.get("pressure"))
            or not (0 <= obj.get("pressure", -1) <= 8192)
            or not is_int(obj.get("tilt_x"))
            or not is_int(obj.get("tilt_y"))
            or not (-9000 <= obj.get("tilt_x", -99999) <= 9000)
            or not (-9000 <= obj.get("tilt_y", -99999) <= 9000)
            or obj.get("mapping") not in ("output", "layout")
        ):
            errs.append(f"line{idx}:tablet:invalid")
    elif action == "key":
        kc = obj.get("keycode")
        mods = obj.get("modifiers")
        if (
            not is_int(kc)
            or not (1 <= kc <= 0x2ff)
            or obj.get("phase") not in key_phases
            or not isinstance(mods, list)
            or any(m not in modifier_keys for m in mods)
            or len(set(mods)) != len(mods)
        ):
            errs.append(
                f"line{idx}:key:invalid keycode={kc!r} phase={obj.get('phase')!r} "
                f"modifiers={mods!r}"
            )
    elif action == "scroll":
        if not is_int(obj.get("dx")) or not is_int(obj.get("dy")):
            errs.append(f"line{idx}:scroll:dxdy_not_int")
        elif obj.get("dx") == 0 and obj.get("dy") == 0:
            errs.append(f"line{idx}:scroll:zero_delta")
    elif action == "release_all":
        if obj.get("reason") not in reasons:
            errs.append(f"line{idx}:release_all:reason={obj.get('reason')!r}")

emit(
    "PASS" if parsed and not errs else "FAIL",
    f"{prefix}_schema",
    f"sessions={sorted(sessions)} counts={counts} errors={len(errs)} sample={errs[:4]}",
)

secret_re = re.compile(r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])")
leak = bool(secret_re.search(text))
emit(
    "PASS" if not leak else "FAIL",
    f"{prefix}_no_secrets",
    f"token_or_32hex_present={leak} bytes={len(text)}",
)
PY
}

validate_empty_action_log() { # path prefix
  local path="$1" prefix="$2"
  if [[ ! -f "$path" ]]; then
    fail "${prefix}_missing" "action log not present: $path"
    return 0
  fi
  python3 - "$path" "$prefix" <<'PY' | record_tsv
import re
import stat
import sys
from pathlib import Path

path = Path(sys.argv[1])
prefix = sys.argv[2]

def emit(level, name, detail):
    detail = str(detail).replace("\t", " ").replace("\r", " ").replace("\n", " ")
    print(f"{level}\t{name}\t{detail}")

try:
    text = path.read_text(errors="replace")
    mode = stat.S_IMODE(path.stat().st_mode)
except OSError as exc:
    emit("FAIL", f"{prefix}_empty_0600", f"cannot read {path}: {exc}")
    raise SystemExit(0)

secret_re = re.compile(r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])")
leak = bool(secret_re.search(text))
ok = mode == 0o600 and text == "" and not leak
emit(
    "PASS" if ok else "FAIL",
    f"{prefix}_empty_0600",
    f"mode={oct(mode)} size={len(text)} secret_present={leak} path={path}",
)
PY
}

validate_input_markers() { # host_log [prefix]
  local log="$1" prefix="${2:-input_markers}"
  if [[ ! -f "$log" ]]; then
    fail "${prefix}_missing" "host log not present: $log"
    return 0
  fi
  python3 - "$log" "$prefix" <<'PY' | record_tsv
import math
import re
import sys
from pathlib import Path

text = Path(sys.argv[1]).read_text(errors="replace")
prefix = sys.argv[2]

def emit(level, name, detail):
    detail = str(detail).replace("\t", " ").replace("\r", " ").replace("\n", " ")
    print(f"{level}\t{name}\t{detail}")

backend_re = re.compile(
    r"^input: backend touch=(hyprland-pointer|unavailable) "
    r"pen=(uinput-tablet|unavailable) eraser=(yes|no) "
    r"keyboard=(on|off|unavailable) gesture=(scroll|off) "
    r"max_contacts=(\d+) status=(ready|unavailable|disabled) reason=(.*)$"
)
session_re = re.compile(
    r"^input: session session=([0-9a-f]+) touch=(on|off) pen=(on|off) "
    r"eraser=(on|off) max_contacts=(\d+) keyboard=(on|off) gesture=(scroll|off)$"
)
mapping_re = re.compile(
    r"^input: pen mapping=(output|layout) rect=(-?\d+),(-?\d+),(\d+),(\d+)$"
)
released_re = re.compile(
    r"^input: released session=([0-9a-f]+) contacts=(\d+) "
    r"reason=(session_end|disconnect|bye|stop|superseded)$"
)
stats_re = re.compile(
    r"^input (stats|summary): session=([0-9a-f]+) events=(\d+) "
    r"accepted=(\d+) rejected=(\d+) dropped=(\d+) suppressed_touch=(\d+) "
    r"keys=(\d+) scroll_events=(\d+) "
    r"input_latency_avg_ms=([0-9]+(?:\.[0-9]+)?) "
    r"input_latency_max_ms=([0-9]+(?:\.[0-9]+)?)$"
)

counts = {
    "backend": 0,
    "session": 0,
    "pen_mapping": 0,
    "released": 0,
    "stats": 0,
    "summary": 0,
    "diagnostic": 0,
}
errors = []
latency_errors = []
counter_errors = []
lat_samples = []
backend_session_lines = []
stats_summary_lines = []

for lineno, line in enumerate(text.splitlines(), 1):
    if not line.startswith("input"):
        continue
    if line.startswith("input: backend "):
        counts["backend"] += 1
        backend_session_lines.append(line)
        if not backend_re.match(line):
            errors.append(f"line{lineno}:backend")
    elif line.startswith("input: session "):
        counts["session"] += 1
        backend_session_lines.append(line)
        if not session_re.match(line):
            errors.append(f"line{lineno}:session")
    elif line.startswith("input: pen mapping="):
        counts["pen_mapping"] += 1
        if not mapping_re.match(line):
            errors.append(f"line{lineno}:pen_mapping")
    elif line.startswith("input: released "):
        counts["released"] += 1
        if not released_re.match(line):
            errors.append(f"line{lineno}:released")
    elif line.startswith("input stats:") or line.startswith("input summary:"):
        m = stats_re.match(line)
        kind = line.split()[1].rstrip(":")
        counts[kind] += 1
        stats_summary_lines.append(line)
        if not m:
            errors.append(f"line{lineno}:{kind}")
            continue
        avg = float(m.group(10))
        mx = float(m.group(11))
        lat_samples.append((kind, avg, mx))
        if not (math.isfinite(avg) and math.isfinite(mx) and avg >= 0 and mx >= 0):
            latency_errors.append(f"line{lineno}:{kind}:nonfinite_or_negative")
        if avg > mx:
            latency_errors.append(f"line{lineno}:{kind}:avg>max({avg}>{mx})")
        vals = [int(m.group(i)) for i in range(3, 10)]
        if any(v < 0 for v in vals):
            counter_errors.append(f"line{lineno}:{kind}:negative")
    elif line.startswith("input:"):
        counts["diagnostic"] += 1
    else:
        errors.append(f"line{lineno}:unexpected_input_prefix")

present = sum(
    counts[k]
    for k in ("backend", "session", "pen_mapping", "released", "stats", "summary")
)
emit(
    "PASS" if present > 0 else "FAIL",
    f"{prefix}_present",
    f"counts={counts}",
)
emit(
    "PASS" if not errors else "FAIL",
    f"{prefix}_schema",
    f"errors={len(errors)} sample={errors[:5]} diagnostics={counts['diagnostic']}",
)
emit(
    "PASS" if not latency_errors else "FAIL",
    f"{prefix}_latency_schema",
    f"stats_summary_samples={len(lat_samples)} errors={len(latency_errors)} "
    f"sample={latency_errors[:3]}",
)
emit(
    "PASS" if not counter_errors else "FAIL",
    f"{prefix}_counter_schema",
    f"errors={len(counter_errors)} sample={counter_errors[:3]}",
)

kg_bad = [
    ln for ln in backend_session_lines
    if " keyboard=" not in ln or " gesture=" not in ln
]
emit(
    "PASS" if backend_session_lines and not kg_bad else "FAIL",
    f"{prefix}_keyboard_gesture_fields",
    f"backend_session_lines={len(backend_session_lines)} missing_fields={len(kg_bad)} "
    f"sample={[ln[:80] for ln in kg_bad[:2]]}",
)
ks_bad = [
    ln for ln in stats_summary_lines
    if " keys=" not in ln or " scroll_events=" not in ln
]
emit(
    "PASS" if not ks_bad else "FAIL",
    f"{prefix}_keys_scroll_fields",
    f"stats_summary_lines={len(stats_summary_lines)} missing_fields={len(ks_bad)} "
    f"sample={[ln[:80] for ln in ks_bad[:2]]}",
)

# No-secret rule: the random 32-hex auth token appears only on the transient
# startup stdout line `auth token: <hex>`; stable markers must not contain
# token/secret/password/32-hex.
token_match = re.search(r"^auth token: ([0-9a-f]{32})$", text, re.M)
token = token_match.group(1) if token_match else ""
token_lines = [ln for ln in text.splitlines() if token and token in ln]
token_outside_setup = any(ln != f"auth token: {token}" for ln in token_lines)
stable_marker_lines = [
    ln
    for ln in text.splitlines()
    if ln.startswith(
        (
            "input: backend ",
            "input: session ",
            "input: pen mapping=",
            "input: released ",
            "input stats:",
            "input summary:",
        )
    )
]
marker_text = "\n".join(stable_marker_lines)
secret_re = re.compile(r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])")
leak = token_outside_setup or bool(secret_re.search(marker_text))
emit(
    "PASS" if not leak else "FAIL",
    f"{prefix}_no_secrets",
    f"token_outside_startup_line={token_outside_setup} "
    f"marker_secret_present={bool(secret_re.search(marker_text))} "
    f"stable_marker_lines={len(stable_marker_lines)}",
)
PY
}

# ---------------------------------------------------------------------------
# Feature / artifact probes
# ---------------------------------------------------------------------------
host_start_help() { "$HOST_BIN" start --help 2>&1 || true; }

host_start_has_flag() { # flag
  host_start_help | grep -qE -- "(^|[[:space:]])$1([[:space:]=]|$)"
}

missing_m5_host_features() {
  local missing=""
  for flag in --input --input-sink --input-log --palm-rejection --palm-guard-ms \
              --scroll-threshold-px --force-no-input; do
    host_start_has_flag "$flag" || missing+="start$flag "
  done
  printf '%s' "$missing"
}

require_host_binary() {
  if [[ ! -x "$HOST_BIN" ]]; then
    fail artifact_host "host binary missing or not executable: $HOST_BIN"
    return 0
  fi
  HOST_SHA256="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  {
    echo "$HOST_SHA256  $HOST_BIN"
    stat -c '%n size=%s mtime=%y' "$HOST_BIN"
  } >> "$RUN_DIR/artifacts.sha256"
  pass artifact_host "sha256=$HOST_SHA256 size=$(stat -c %s "$HOST_BIN") mtime=$(stat -c %y "$HOST_BIN")"
}

record_apk_artifact() {
  if [[ -f "$APK_PATH" ]]; then
    APK_SHA256="$(sha256sum "$APK_PATH" | awk '{print $1}')"
    {
      echo "$APK_SHA256  $APK_PATH"
      stat -c '%n size=%s mtime=%y' "$APK_PATH"
    } >> "$RUN_DIR/artifacts.sha256"
    pass artifact_apk "sha256=$APK_SHA256 size=$(stat -c %s "$APK_PATH") mtime=$(stat -c %y "$APK_PATH")"
    if [[ "$APK_SHA256" == "$EXPECTED_APK_SHA256" ]]; then
      pass artifact_apk_expected_sha256 "sha256=$APK_SHA256 matches expected $EXPECTED_APK_SHA256"
    else
      fail artifact_apk_expected_sha256 "sha256=$APK_SHA256 expected=$EXPECTED_APK_SHA256"
    fi
  else
    fail artifact_apk "local APK not present at $APK_PATH"
  fi
}

check_m5_host_readiness() {
  require_host_binary
  record_apk_artifact
  if [[ ! -x "$HOST_BIN" ]]; then
    return 0
  fi
  local version
  version="$("$HOST_BIN" --version 2>&1 || true)"
  HOST_VERSION="$version"
  if [[ "$version" == *"$EXPECTED_VERSION"* ]]; then
    pass host_version "version=$version expected=$EXPECTED_VERSION"
  else
    fail host_version "version='$version' expected='$EXPECTED_VERSION'"
  fi
  HOST_M5_MISSING="$(missing_m5_host_features)"
  if [[ -z "$HOST_M5_MISSING" ]]; then
    pass host_m5_cli "M5 flags present: --input --input-sink --input-log --palm-rejection --palm-guard-ms --scroll-threshold-px --force-no-input"
    if [[ "$version" == *"$EXPECTED_VERSION"* ]]; then
      HOST_M5_READY=1
    fi
  else
    fail host_m5_cli "M5 start flags missing: $HOST_M5_MISSING"
  fi
}

# ---------------------------------------------------------------------------
# Read-only snapshots / safety
# ---------------------------------------------------------------------------
relevant_processes() {
  {
    pgrep -a -x vt-host 2>/dev/null || true
    pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true
  } | sort -n
}

snapshot_monitors() { # outfile
  if command -v hyprctl >/dev/null 2>&1; then
    hyprctl -j monitors > "$1" 2> "$1.err" || true
  else
    : > "$1.err"
  fi
}

snapshot_cursor() { # outfile
  if command -v hyprctl >/dev/null 2>&1; then
    hyprctl cursorpos > "$1" 2> "$1.err" || true
  else
    : > "$1"
  fi
}

snapshot_input_devices() { # outfile
  {
    echo "dev_uinput:"
    if [[ -e /dev/uinput ]]; then
      stat -c '%n mode=%a major=%t minor=%T' /dev/uinput 2>/dev/null || true
    else
      echo "absent"
    fi
    echo "dev_input:"
    find /dev/input -mindepth 1 -maxdepth 1 -printf '%f mode=%m\n' 2>/dev/null | sort || true
    echo "sys_class_input:"
    for d in /sys/class/input/*; do
      [[ -e "$d" ]] || continue
      printf '%s name=%s\n' "$(basename "$d")" "$(cat "$d/name" 2>/dev/null || true)"
    done | sort
  } > "$1"
}

snapshot_processes() { # outfile
  relevant_processes > "$1" || true
}

preflight_safety() {
  if command -v hyprctl >/dev/null 2>&1; then
    snapshot_monitors "$RUN_DIR/monitors-before.json"
    if python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$RUN_DIR/monitors-before.json" 2>/dev/null; then
      local count
      count="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' "$RUN_DIR/monitors-before.json")"
      pass hyprland_snapshot "monitors-before captured ($count output(s); read-only)"
    else
      warn hyprland_snapshot "hyprctl -j monitors unavailable/invalid; monitors-before not captured"
    fi
    snapshot_cursor "$RUN_DIR/cursor-before.txt"
    if [[ -s "$RUN_DIR/cursor-before.txt" ]]; then
      pass cursor_snapshot "cursor-before=$(tr '\n' ' ' < "$RUN_DIR/cursor-before.txt" | sed 's/[[:space:]]*$//')"
    else
      warn cursor_snapshot "hyprctl cursorpos unavailable; cursor-before empty"
    fi
  else
    warn hyprland_snapshot "hyprctl not found; monitors/cursor snapshots unavailable"
    : > "$RUN_DIR/monitors-before.json.err"
    : > "$RUN_DIR/cursor-before.txt"
  fi
  snapshot_input_devices "$RUN_DIR/input-devices-before.txt"
  pass input_devices_snapshot "input-devices-before captured (dev/input + sysfs names; read-only)"
  snapshot_processes "$RUN_DIR/processes-before.txt"
  RUNTIME_DIR="$(runtime_state_dir)"
  echo "runtime_dir=$RUNTIME_DIR" > "$RUN_DIR/state-dir.txt"

  # Pre-existing vt-host/ffmpeg processes in other worktrees/runtime dirs are
  # never signalled; record them as WARN and fail only if one references our
  # exact runtime dir (would conflict with our locks/state).
  local stray_hosts conflict_hosts
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  conflict_hosts="$(printf '%s\n' "$stray_hosts" | grep -F -- "--runtime-dir $RUNTIME_DIR" || true)"
  if [[ -n "$conflict_hosts" ]]; then
    fail pre_existing_vt_host_conflict "pre-existing vt-host uses this runtime dir (not killing it): $conflict_hosts"
  elif [[ -n "$stray_hosts" ]]; then
    warn pre_existing_vt_host "pre-existing unrelated vt-host process(es) left untouched: $(printf '%s\n' "$stray_hosts" | grep -v '^$' | wc -l) process(es); details in processes-before.txt"
  else
    pass no_stray_vt_host "no vt-host process before run"
  fi
  local stray_enc
  stray_enc="$(pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true)"
  if [[ -n "$stray_enc" ]]; then
    warn pre_existing_encoder "pre-existing unrelated encoder process(es) left untouched: details in processes-before.txt"
  else
    pass no_stray_encoder "no encoder ffmpeg process before run"
  fi

  local state="$RUNTIME_DIR/state.json"
  if [[ -e "$state" ]]; then
    cp -a "$state" "$RUN_DIR/state-before.json" 2>/dev/null || true
    fail state_preflight_clean "pre-existing state file at $state; resolve manually (script does not modify it)"
  else
    pass state_preflight_clean "no pre-existing state.json at $RUNTIME_DIR"
  fi
}

preflight_abort_if_failed() { # title
  if checks_have_fail; then
    report "preflight failed; aborting without host/device side effects (see checks/summary)"
    local fin=0
    finish_run "$1" || fin=$?
    return "$fin"
  fi
  return 0
}

check_contract_docs() {
  local prot="$ROOT_DIR/protocol/README.md" arch="$ROOT_DIR/docs/m5-architecture.md"
  local readme="$ROOT_DIR/README.md" setup="$ROOT_DIR/scripts/setup-host.sh"
  if [[ -f "$prot" ]] \
    && grep -q 'Input (M4, additive)' "$prot" \
    && grep -q 'Keyboard (M5, additive)' "$prot" \
    && grep -q '"type":"key"' "$prot" \
    && grep -q '"keycode":30' "$prot" \
    && grep -q '"phase":"down"' "$prot" \
    && grep -q '"keyboard":true' "$prot" \
    && grep -q 'Two-finger gestures' "$prot" \
    && grep -q 'Protocol version stays' "$prot" \
    && grep -q 'Old host + new client' "$prot" \
    && grep -q 'New host + old client' "$prot"; then
    pass contract_protocol_docs_m5 "protocol/README.md pins M5 key schema, keyboard capability, gesture note, protocol v1 compatibility"
  else
    fail contract_protocol_docs_m5 "protocol/README.md missing M5 key/capability/gesture contract text"
  fi
  if [[ -f "$arch" ]] \
    && grep -q 'keycode' "$arch" \
    && grep -q 'keyboard=' "$arch" \
    && grep -q 'gesture=' "$arch" \
    && grep -q 'keys=' "$arch" \
    && grep -q 'scroll_events=' "$arch" \
    && grep -q -- '--scroll-threshold-px' "$arch" \
    && grep -q -- '--force-no-input' "$arch" \
    && grep -q 'release_all' "$arch" \
    && grep -q 'palm' "$arch"; then
    pass contract_m5_arch_docs "docs/m5-architecture.md pins key protocol, keyboard/gesture markers, keys/scroll counters, CLI, palm/gesture rules"
  else
    fail contract_m5_arch_docs "docs/m5-architecture.md missing M5 contract details"
  fi
  local missing_docs=""
  [[ -f "$readme" ]] \
    && grep -q -- '--scroll-threshold-px' "$readme" \
    && grep -q 'keyboard=' "$readme" \
    && grep -q 'gesture=' "$readme" \
    && grep -q 'keys=' "$readme" \
    && grep -q 'scroll_events=' "$readme" \
    && grep -q -- '--force-no-input' "$readme" \
    && grep -q '/dev/uinput' "$readme" || missing_docs+="README "
  [[ -f "$setup" ]] && grep -q '/dev/uinput' "$setup" && grep -q 'uinput' "$setup" || missing_docs+="setup-host.sh "
  if [[ -z "$missing_docs" ]]; then
    pass contract_setup_docs_m5 "README/setup-host document M5 flags, keyboard/gesture/keys/scroll markers, /dev/uinput"
  else
    fail contract_setup_docs_m5 "docs/setup missing M5 fields: $missing_docs"
  fi
}

# ---------------------------------------------------------------------------
# Helper invocation / finish
# ---------------------------------------------------------------------------
run_m5_helper() { # mode [seconds]
  local mode="$1"
  local seconds="${2:-$CONCURRENCY_SECONDS}"
  local -a cmd=(
    python3 "$LOOPBACK_HELPER" "$mode"
    --host-bin "$HOST_BIN"
    --run-dir "$RUN_DIR"
    --runtime-dir "$RUNTIME_DIR"
    --seconds "$seconds"
  )
  report_command "${cmd[@]}"
  local rc=0
  "${cmd[@]}" | record_tsv || rc=$?
  if (( rc != 0 )); then
    fail "${mode}_helper" "m5_loopback.py exited rc=$rc"
  fi
  HOST_RUN=1
}

finish_run() {
  local title="$1"
  local pass_n warn_n fail_n pending_n
  pass_n=$(awk -F'\t' '$1 == "PASS" {c++} END {print c + 0}' "$CHECKS_FILE")
  warn_n=$(awk -F'\t' '$1 == "WARN" {c++} END {print c + 0}' "$CHECKS_FILE")
  fail_n=$(awk -F'\t' '$1 == "FAIL" {c++} END {print c + 0}' "$CHECKS_FILE")
  pending_n=$(awk -F'\t' '$1 == "PENDING" {c++} END {print c + 0}' "$CHECKS_FILE")

  report "=== summary: $title ==="
  report "run_dir=$RUN_DIR"
  report "finished_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "checks: PASS=$pass_n WARN=$warn_n FAIL=$fail_n PENDING=$pending_n"
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    report "  [$level] $name: $detail"
  done < "$CHECKS_FILE"
  if [[ -f "$RUN_DIR/artifacts.sha256" ]]; then
    report "artifacts:"
    sed 's/^/  /' "$RUN_DIR/artifacts.sha256" | tee -a "$SUMMARY_FILE" >/dev/null
  fi
  if (( fail_n > 0 )); then
    report "RESULT: FAIL ($fail_n failing check(s); $warn_n warning(s); $pending_n pending)"
    return 1
  fi
  if (( pending_n > 0 )); then
    if [[ "$ALLOW_PENDING" == "1" ]]; then
      report "RESULT: PENDING ($pending_n pending check(s); allowed by --allow-pending; $warn_n warning(s))"
      return 0
    fi
    report "RESULT: PENDING ($pending_n pending check(s))"
    return 2
  fi
  report "RESULT: PASS ($warn_n warning(s))"
  return 0
}

post_common_snapshots() {
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  snapshot_cursor "$RUN_DIR/cursor-after.txt"
  snapshot_input_devices "$RUN_DIR/input-devices-after.txt"
  snapshot_processes "$RUN_DIR/processes-after.txt"
  if (( HOST_RUN == 1 )); then
    if [[ -e "$RUNTIME_DIR/state.json" ]]; then
      cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-after.json" 2>/dev/null || true
      echo yes > "$RUN_DIR/state-after-exists.txt"
    else
      echo no > "$RUN_DIR/state-after-exists.txt"
    fi
    set +e
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" status > "$RUN_DIR/status-after.txt" 2>&1
    local rc=$?
    set -e
    echo "$rc" > "$RUN_DIR/status-after.rc"
  fi
}

analyze_safety() {
  local mon_b="$RUN_DIR/monitors-before.json" mon_a="$RUN_DIR/monitors-after.json"
  if [[ -s "$mon_b" && -s "$mon_a" ]] && python3 -c 'import json,sys; json.load(open(sys.argv[1])); json.load(open(sys.argv[2]))' "$mon_b" "$mon_a" 2>/dev/null; then
    python3 - "$mon_b" "$mon_a" "$HOST_RUN" <<'PY' | record_tsv
import json
import sys
from pathlib import Path

before = json.loads(Path(sys.argv[1]).read_text())
after = json.loads(Path(sys.argv[2]).read_text())
host_run = sys.argv[3] == "1"

def emit(level, name, detail):
    print(f"{level}\t{name}\t{detail}")

def key(m):
    return (
        m.get("width"), m.get("height"),
        round(float(m.get("refreshRate", 0)), 3),
        round(float(m.get("scale", 0)), 3),
        m.get("transform"), m.get("x"), m.get("y"),
    )

b = {m.get("name"): key(m) for m in before if m.get("name")}
a = {m.get("name"): key(m) for m in after if m.get("name")}
protected = [n for n in ("DP-2", "DP-3", "DP-5") if n in b]
preserved = all(n in a and a[n] == b[n] for n in b)
extras = sorted(set(a) - set(b))
missing = sorted(set(b) - set(a))
if not host_run:
    emit("PENDING", "safety_monitors_preserved", f"no host launched; baseline={sorted(b)}")
else:
    emit("PASS" if preserved and not extras and not missing else "FAIL",
         "safety_monitors_preserved",
         f"before={sorted(b)} after={sorted(a)} unchanged={preserved} "
         f"missing={missing} new={extras}")
    emit("PASS" if not extras else "FAIL", "safety_no_leftover_outputs",
         f"new_remaining={extras}")
if protected:
    ok = host_run and all(n in a and a[n] == b[n] for n in protected)
    emit("PASS" if ok else ("PENDING" if not host_run else "FAIL"),
         "safety_protected_outputs",
         f"protected={protected} unchanged={all(n in a and a[n] == b[n] for n in protected)}")
else:
    emit("WARN", "safety_protected_outputs",
         "DP-2/DP-3/DP-5 not present at baseline (still never touched)")
PY
  else
    warn safety_monitors_preserved "monitors before/after snapshots unavailable or invalid (no Hyprland?)"
  fi

  local cur_b="$RUN_DIR/cursor-before.txt" cur_a="$RUN_DIR/cursor-after.txt"
  if [[ -s "$cur_b" && -s "$cur_a" ]] && [[ "$(cat "$cur_b")" == "$(cat "$cur_a")" ]]; then
    pass safety_cursor_unchanged "cursor position identical before/after fake-sink run: $(tr '\n' ' ' < "$cur_b" | sed 's/[[:space:]]*$//')"
  elif [[ -s "$cur_b" && -s "$cur_a" ]]; then
    fail safety_cursor_unchanged "cursor moved during fake-sink run: before=$(cat "$cur_b") after=$(cat "$cur_a")"
  else
    warn safety_cursor_unchanged "cursor snapshots unavailable/empty; cannot prove cursor unchanged"
  fi

  local dev_b="$RUN_DIR/input-devices-before.txt" dev_a="$RUN_DIR/input-devices-after.txt"
  if [[ -f "$dev_b" && -f "$dev_a" ]] && cmp -s "$dev_b" "$dev_a"; then
    pass safety_input_devices_unchanged "input device snapshot identical before/after (no /dev/uinput or sysfs leak)"
  elif [[ -f "$dev_b" && -f "$dev_a" ]]; then
    fail safety_input_devices_unchanged "input device snapshot changed during run: $(diff -u "$dev_b" "$dev_a" 2>/dev/null | head -n 6 | tr '\n' ' ')"
  else
    fail safety_input_devices_unchanged "input device snapshot missing"
  fi

  local procs_b="$RUN_DIR/processes-before.txt" procs_a="$RUN_DIR/processes-after.txt"
  if [[ -f "$procs_b" && -f "$procs_a" ]]; then
    if [[ -z "$(comm -13 "$procs_b" "$procs_a" 2>/dev/null || true)" ]]; then
      pass safety_no_new_orphan_processes "no new vt-host/encoder processes remain (pre-existing=$(wc -l < "$procs_b" | tr -d ' '))"
    else
      fail safety_no_new_orphan_processes "new relevant processes remain: $(comm -13 "$procs_b" "$procs_a" 2>/dev/null | tr '\n' ' ' | head -c 240)"
    fi
  else
    fail safety_no_new_orphan_processes "process snapshot missing"
  fi

  if (( HOST_RUN == 0 )); then
    pending safety_cleanup_state "no host launched"
  else
    local st="$RUN_DIR/state-after-exists.txt" status_rc="$RUN_DIR/status-after.rc" status_txt="$RUN_DIR/status-after.txt"
    if [[ -f "$st" && "$(cat "$st")" == "no" ]]; then
      pass safety_cleanup_state "state.json absent after cleanup"
    else
      fail safety_cleanup_state "state.json still present or marker missing"
    fi
    if [[ -f "$status_rc" && "$(cat "$status_rc")" == "3" && -f "$status_txt" ]] && grep -q 'status: stopped' "$status_txt"; then
      pass safety_status_stopped "vt-host status exit=3 status: stopped"
    else
      fail safety_status_stopped "vt-host status not stopped (rc=$(cat "$status_rc" 2>/dev/null || echo missing))"
    fi
  fi
  warn safety_reverse_protected "host-only --no-adb run; adb never invoked; real tcp:27100 reverse mapping is operator/device-run scope"
}

# ---------------------------------------------------------------------------
# Mode: fake-sink
# ---------------------------------------------------------------------------
run_fake_sink_mode() {
  init_run_dir fake-sink
  report "=== Virtual Tablet M5 acceptance: fake-sink (keyboard + gestures) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m5_host_readiness
  check_contract_docs
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "fake-sink" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  if (( HOST_M5_READY == 1 )); then
    run_m5_helper fake-sink "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/fake-main.actions.jsonl" "m5_fake_main_action"
    validate_actions_jsonl "$RUN_DIR/fake-release.actions.jsonl" "m5_fake_release_action"
    validate_input_markers "$RUN_DIR/fake-main.host.log" "m5_fake_main_markers"
    validate_input_markers "$RUN_DIR/fake-release.host.log" "m5_fake_release_markers"
  fi
  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "fake-sink" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: capability
# ---------------------------------------------------------------------------
run_capability_mode() {
  init_run_dir capability
  report "=== Virtual Tablet M5 acceptance: keyboard capability matrix ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m5_host_readiness
  check_contract_docs
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "capability" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  if (( HOST_M5_READY == 1 )); then
    run_m5_helper capability "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/cap-matrix.actions.jsonl" "m5_cap_matrix_action"
    validate_actions_jsonl "$RUN_DIR/cap-force-keyboard.actions.jsonl" "m5_cap_force_keyboard_action"
    validate_actions_jsonl "$RUN_DIR/cap-kbd-only-touch-blocked.actions.jsonl" "m5_cap_kbd_only_touch_blocked_action"
    validate_empty_action_log "$RUN_DIR/cap-input-off.actions.jsonl" "m5_cap_input_off_action"
    validate_empty_action_log "$RUN_DIR/cap-force-all.actions.jsonl" "m5_cap_force_all_action"
    validate_input_markers "$RUN_DIR/cap-matrix.host.log" "m5_cap_matrix_markers"
    validate_input_markers "$RUN_DIR/cap-input-off.host.log" "m5_cap_input_off_markers"
    validate_input_markers "$RUN_DIR/cap-force-keyboard.host.log" "m5_cap_force_keyboard_markers"
    validate_input_markers "$RUN_DIR/cap-force-all.host.log" "m5_cap_force_all_markers"
    validate_input_markers "$RUN_DIR/cap-kbd-only-touch-blocked.host.log" "m5_cap_kbd_only_touch_blocked_markers"
  fi
  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "capability" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: gesture
# ---------------------------------------------------------------------------
run_gesture_mode() {
  init_run_dir gesture
  report "=== Virtual Tablet M5 acceptance: two-finger gesture policy ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m5_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "gesture" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  if (( HOST_M5_READY == 1 )); then
    run_m5_helper gesture "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/gesture-threshold.actions.jsonl" "m5_gesture_threshold_action"
    validate_actions_jsonl "$RUN_DIR/gesture-palm.actions.jsonl" "m5_gesture_palm_action"
    validate_input_markers "$RUN_DIR/gesture-threshold.host.log" "m5_gesture_threshold_markers"
    validate_input_markers "$RUN_DIR/gesture-palm.host.log" "m5_gesture_palm_markers"
  fi
  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "gesture" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: concurrency
# ---------------------------------------------------------------------------
run_concurrency_mode() {
  init_run_dir concurrency
  report "=== Virtual Tablet M5 acceptance: key+input+scroll concurrency ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "requested_seconds=$CONCURRENCY_SECONDS full_acceptance_requires>=600"
  check_m5_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "concurrency" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  if (( HOST_M5_READY == 1 )); then
    run_m5_helper concurrency "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/conc-flood.actions.jsonl" "m5_conc_flood_action"
    validate_empty_action_log "$RUN_DIR/conc-baseline.actions.jsonl" "m5_conc_baseline_action"
    validate_input_markers "$RUN_DIR/conc-flood.host.log" "m5_conc_flood_markers"
    validate_input_markers "$RUN_DIR/conc-baseline.host.log" "m5_conc_baseline_markers"
  fi
  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "concurrency" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Argument parsing / dispatch
# ---------------------------------------------------------------------------
while [[ $# -gt 0 ]]; do
  case "$1" in
    --help|-h)
      usage
      exit 0
      ;;
    --seconds)
      shift
      [[ $# -gt 0 ]] || die "--seconds requires a value"
      [[ "$1" =~ ^[0-9]+$ ]] || die "--seconds must be an integer"
      if (( $1 < 1 || $1 > 7200 )); then
        die "--seconds must be in 1..7200"
      fi
      CONCURRENCY_SECONDS="$1"
      ;;
    --log-root)
      shift
      [[ $# -gt 0 ]] || die "--log-root requires a directory"
      LOG_ROOT="$1"
      ;;
    --runtime-dir)
      shift
      [[ $# -gt 0 ]] || die "--runtime-dir requires a directory"
      RUNTIME_DIR_OVERRIDE="$1"
      ;;
    --allow-pending)
      ALLOW_PENDING=1
      ;;
    -*)
      die "unknown option: $1 (run --help)"
      ;;
    *)
      if [[ -n "$MODE" ]]; then
        die "unexpected argument: $1 (mode already set to $MODE)"
      fi
      MODE="$1"
      ;;
  esac
  shift
done

if [[ -z "$MODE" ]]; then
  usage >&2
  exit 1
fi

case "$MODE" in
  fake-sink) run_fake_sink_mode ;;
  capability) run_capability_mode ;;
  gesture) run_gesture_mode ;;
  concurrency) run_concurrency_mode ;;
  *) die "unknown mode: $MODE (valid: fake-sink capability gesture concurrency)" ;;
esac

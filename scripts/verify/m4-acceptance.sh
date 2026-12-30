#!/usr/bin/env bash
# Virtual Tablet M4 independent acceptance runner (Verification team).
#
# SAFE SKELETON with explicit PENDING placeholders. M4 is approved and under
# implementation; this script does not assume M4 host/Android artifacts exist.
# When the M4 host is missing/mismatched it records PENDING scenario checks and
# exits 2 (or 0 with --allow-pending, for dry runs only); it never moves the
# real cursor, never opens real input devices in automated modes, and never
# runs builds/installs/adb/device commands.
#
# Modes:
#   fake-sink    Core automated safety path (device-free, host, fake sink):
#                deterministic JSONL action assertions for touch pointer/click/
#                drag/modifiers, pen/eraser pressure/tilt/hover/up/cancel,
#                palm rejection, contact state, markers/latency; validates
#                pinned actions.jsonl schema and input: markers. Never moves
#                the real cursor or touches /dev/input.
#   capability   Protocol/capability/compatibility matrix (device-free, host,
#                fake sink / --input off): schema/docs checks plus loopback
#                cases for old host+new client, new host+old client,
#                --input off hard disable, unavailable backend, intersection
#                grants, malformed/unready/ungranted input non-fatal.
#   lifecycle    release_all on session end/disconnect/bye/stop/signals/
#                SIGKILL, no stuck button/pen, no /dev/uinput leak, stale
#                recovery, M3 cleanup/protected resources (fake sink; real
#                uinput SIGKILL probe is operator-only).
#   concurrency  Flood input while streaming video (fake sink): mixed touch/pen/
#                palm/cancel bursts, assert video fps/drops unaffected versus
#                baseline, counters bounded, latency avg/max honest, cleanup.
#   touch        Real-device touch (operator-assisted, scratch workspace):
#                PENDING placeholder for accuracy/orientation/edges/letterbox/
#                clamp/click-drag/palm/lifecycle; no adb/device calls.
#   pen          Real-device stylus (operator-assisted, scratch workspace):
#                PENDING placeholder for mapping/pressure/tilt/hover/eraser/
#                latency; no adb/device calls.
#
# Pinned contract references:
#   docs/m4-architecture.md sections 2 (protocol), 3-6 (mapping/state/palm),
#   7.5 (fake-sink JSONL action log), 7.6 (input: text markers).
#   protocol/README.md "Input (M4, additive)".
#
# Safety invariants (non-negotiable):
#   - Automated modes MUST use --input-sink fake --input-log <run>/actions.jsonl
#     and --no-adb. This script has no auto/real sink path and never sends real
#     pointer/tablet events. It snapshots cursor position, monitors,
#     /dev/input and /sys/class/input before/after and compares them.
#   - Never removes/modifies ADB reverse mappings or Hyprland outputs. The
#     protected tcp:27100 mapping and DP-2/DP-3/DP-5 are snapshot-only.
#   - Never kills processes it did not start. Pre-existing vt-host/encoder
#     processes fail preflight; only own host PIDs are ever signalled.
#   - Never builds, installs, clears logcat, reboots, toggles USB, or rotates
#     the tablet. Device modes are operator-driven placeholders and do not issue
#     adb/device commands in this skeleton.
#   - --input off is a hard-disable probe: no stream_start.input, no grant, no
#     device open, no cursor movement, input lines rejected/counted.
#
# Results/exit codes:
#   PASS (0) only when zero FAIL and zero PENDING checks.
#   PENDING (2) when placeholders remain and no FAIL.
#   FAIL (1) when any check fails.
#   --allow-pending makes PENDING exit 0 (pre-implementation dry runs only).
#
# Usage:
#   scripts/verify/m4-acceptance.sh <mode> [options]
# Options:
#   --seconds N          concurrency duration (default 30; full acceptance >=600)
#   --log-root DIR       log root (default /tmp/vt-verify-m4)
#   --runtime-dir DIR    host state/lock dir override (default user runtime)
#   --serial SERIAL      reserved tablet serial (default XCD1101AC825403908;
#                        unused by automated modes, no adb calls)
#   --allow-pending      exit 0 if only PENDING checks remain (dry run)
#
# Environment equivalents: VT_HOST_BIN, VT_APK_PATH, VT_SERIAL, VT_LOG_ROOT,
# VT_RUNTIME_DIR, VT_CONCURRENCY_SECONDS, VT_ALLOW_PENDING,
# VT_EXPECTED_VERSION, VT_M4_ACTIONS, VT_M4_HOST_LOG.
set -euo pipefail

export LC_ALL=C
export PYTHONDONTWRITEBYTECODE=1

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
LOOPBACK_HELPER="$ROOT_DIR/scripts/verify/m4_loopback.py"
DEFAULT_SERIAL="XCD1101AC825403908"
SERIAL="${VT_SERIAL:-$DEFAULT_SERIAL}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify-m4}"
RUNTIME_DIR_OVERRIDE="${VT_RUNTIME_DIR:-}"
EXPECTED_VERSION="${VT_EXPECTED_VERSION:-0.4.0-m4}"
CONCURRENCY_SECONDS="${VT_CONCURRENCY_SECONDS:-30}"
ALLOW_PENDING="${VT_ALLOW_PENDING:-0}"
PROTECTED_PORT=27100
APP_PACKAGE="dev.virtualtablet"

MODE=""
HOST_PID=""
RUN_DIR=""
SUMMARY_FILE=""
CHECKS_FILE=""
RUNTIME_DIR=""
HOST_SHA256=""
APK_SHA256=""
HOST_RUN=0
HOST_M4_READY=0
HOST_M4_MISSING=""
HOST_VERSION=""
CONCURRENCY_SECONDS_CLI=0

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

wait_for_pid() { # pid timeout_seconds
  local pid="$1" timeout="$2" waited=0
  while pid_alive "$pid"; do
    if (( waited >= timeout )); then
      return 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
  return 0
}

# Only ever signals the host PID started by this script. Never removes outputs,
# mappings, state files, or unrelated processes.
cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
    if ! wait_for_pid "$HOST_PID" 12; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      if ! wait_for_pid "$HOST_PID" 3; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
      fi
    fi
    wait "$HOST_PID" 2>/dev/null || true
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
# Pinned schema / marker validators (docs/m4-architecture.md 7.5 and 7.6)
# ---------------------------------------------------------------------------
validate_actions_jsonl() { # path [prefix]
  local path="$1" prefix="${2:-fake_action}"
  if [[ ! -f "$path" ]]; then
    pending fake_action_log "action log not present: $path"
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
    emit("FAIL", "fake_action_read", f"cannot read {path}: {exc}")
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
    "release_all": common | {"reason"},
}
reasons = {"session_end", "disconnect", "bye", "stop", "superseded"}
modifier_keys = {"shift", "ctrl", "alt", "meta"}
tools = {"pen", "eraser"}
phases = {"hover", "down", "move", "up", "cancel"}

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

validate_input_markers() { # host_log [prefix]
  local log="$1" prefix="${2:-input_markers}"
  if [[ ! -f "$log" ]]; then
    pending input_markers "host log not present: $log"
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
    r"pen=(uinput-tablet|unavailable) eraser=(yes|no) max_contacts=(\d+) "
    r"status=(ready|unavailable|disabled) reason=(.*)$"
)
session_re = re.compile(
    r"^input: session session=([0-9a-f]+) touch=(on|off) pen=(on|off) "
    r"eraser=(on|off) max_contacts=(\d+)$"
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

for lineno, line in enumerate(text.splitlines(), 1):
    if not line.startswith("input"):
        continue
    if line.startswith("input: backend "):
        counts["backend"] += 1
        if not backend_re.match(line):
            errors.append(f"line{lineno}:backend")
    elif line.startswith("input: session "):
        counts["session"] += 1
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
        if not m:
            errors.append(f"line{lineno}:{kind}")
            continue
        avg = float(m.group(8))
        mx = float(m.group(9))
        lat_samples.append((kind, avg, mx))
        if not (math.isfinite(avg) and math.isfinite(mx) and avg >= 0 and mx >= 0):
            latency_errors.append(f"line{lineno}:{kind}:nonfinite_or_negative")
        if avg > mx:
            latency_errors.append(f"line{lineno}:{kind}:avg>max({avg}>{mx})")
        vals = [int(m.group(i)) for i in range(3, 8)]
        if any(v < 0 for v in vals):
            counter_errors.append(f"line{lineno}:{kind}:negative")
    elif line.startswith("input:"):
        counts["diagnostic"] += 1
    else:
        # e.g. "input_latency..." lines should not exist; only "input" markers.
        errors.append(f"line{lineno}:unexpected_input_prefix")

present = sum(counts[k] for k in ("backend", "session", "pen_mapping", "released", "stats", "summary"))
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
    f"stats_summary_samples={len(lat_samples)} errors={len(latency_errors)} sample={latency_errors[:3]}",
)
emit(
    "PASS" if not counter_errors else "FAIL",
    f"{prefix}_counter_schema",
    f"errors={len(counter_errors)} sample={counter_errors[:3]}",
)
# No-secret rule (contract §7.4 / plan §2.9): the randomly generated 32-hex
# auth token appears ONLY on the transient startup stdout line
# `auth token: <hex>`; it must not appear anywhere else in the host log, and
# the stable input marker lines must contain no token/secret/password/32-hex.
# (The startup auth line itself is excluded by contract; a benign
# "token bucket" phrase in an optional rate-limit diagnostic is allowed as
# long as the actual token never leaks.)
token_match = re.search(r"^auth token: ([0-9a-f]{32})$", text, re.M)
token = token_match.group(1) if token_match else ""
token_lines = [ln for ln in text.splitlines() if token and token in ln]
token_outside_setup = any(ln != f"auth token: {token}" for ln in token_lines)
stable_marker_lines = [
    ln
    for ln in text.splitlines()
    if ln.startswith(("input: backend ", "input: session ", "input: pen mapping=",
                      "input: released ", "input stats:", "input summary:"))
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
host_help() { "$HOST_BIN" --help 2>&1 || true; }
host_sub_help() { "$HOST_BIN" "$1" --help 2>&1 || true; }
host_start_help() { host_sub_help start; }

host_start_has_flag() { # flag
  host_start_help | grep -qE -- "(^|[[:space:]])$1([[:space:]=]|$)"
}

missing_m4_host_features() {
  local missing=""
  host_start_has_flag '--input' || missing+="start--input "
  host_start_has_flag '--input-sink' || missing+="start--input-sink "
  host_start_has_flag '--input-log' || missing+="start--input-log "
  host_start_has_flag '--palm-rejection' || missing+="start--palm-rejection "
  host_start_has_flag '--palm-guard-ms' || missing+="start--palm-guard-ms "
  printf '%s' "$missing"
}

require_host_binary() {
  if [[ ! -x "$HOST_BIN" ]]; then
    fail artifact_host "host binary missing or not executable: $HOST_BIN (M4 build/freeze is an operator pre-step; script never builds)"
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
  else
    warn artifact_apk "local APK not present at $APK_PATH (required for device modes/freeze; automated modes are host-only)"
  fi
}

check_m4_host_readiness() {
  require_host_binary
  record_apk_artifact
  if [[ ! -x "$HOST_BIN" ]]; then
    return 0
  fi
  local version ver_ok=0
  version="$("$HOST_BIN" --version 2>&1 || true)"
  HOST_VERSION="$version"
  if [[ "$version" == *"$EXPECTED_VERSION"* ]]; then
    pass host_version "version=$version expected=$EXPECTED_VERSION"
    ver_ok=1
  else
    pending host_version "version='$version' does not contain expected=$EXPECTED_VERSION (M4 artifacts not frozen/implemented yet)"
  fi
  HOST_M4_MISSING="$(missing_m4_host_features)"
  if [[ -z "$HOST_M4_MISSING" ]]; then
    pass host_m4_cli "M4 flags present: --input --input-sink --input-log --palm-rejection --palm-guard-ms"
    if (( ver_ok == 1 )); then
      HOST_M4_READY=1
    else
      HOST_M4_READY=0
    fi
  elif (( ver_ok == 1 )); then
    fail host_m4_cli "M4 version present but start flags missing: $HOST_M4_MISSING"
  else
    pending host_m4_cli "M4 start flags missing: $HOST_M4_MISSING (host M4 implementation pending)"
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
      warn cursor_snapshot "hyprctl cursorpos unavailable; cursor-before empty (fake sink must never move cursor)"
    fi
  else
    warn hyprland_snapshot "hyprctl not found; monitors/cursor snapshots unavailable (device-free host-only environment)"
    : > "$RUN_DIR/monitors-before.json.err"
    : > "$RUN_DIR/cursor-before.txt"
  fi
  snapshot_input_devices "$RUN_DIR/input-devices-before.txt"
  pass input_devices_snapshot "input-devices-before captured (dev/input + sysfs names; read-only)"
  snapshot_processes "$RUN_DIR/processes-before.txt"
  local stray_hosts stray_enc
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  if [[ -n "$stray_hosts" ]]; then
    fail no_stray_vt_host "pre-existing vt-host process running; not killing it: $stray_hosts"
  else
    pass no_stray_vt_host "no vt-host process before run"
  fi
  stray_enc="$(pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true)"
  if [[ -n "$stray_enc" ]]; then
    fail no_stray_encoder "pre-existing encoder process running; not killing it: $stray_enc"
  else
    pass no_stray_encoder "no encoder ffmpeg process before run"
  fi
  RUNTIME_DIR="$(runtime_state_dir)"
  echo "runtime_dir=$RUNTIME_DIR" > "$RUN_DIR/state-dir.txt"
  local state="$RUNTIME_DIR/state.json"
  if [[ -e "$state" ]]; then
    cp -a "$state" "$RUN_DIR/state-before.json" 2>/dev/null || true
    fail state_preflight_clean "pre-existing state file at $state; resolve with vt-host status/stop manually (script does not modify it)"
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

# Pinned docs/contract checks applicable before host implementation exists.
check_contract_docs() {
  local prot="$ROOT_DIR/protocol/README.md" arch="$ROOT_DIR/docs/m4-architecture.md"
  local readme="$ROOT_DIR/README.md" setup="$ROOT_DIR/scripts/setup-host.sh"
  if [[ -f "$prot" ]] \
    && grep -q 'Input (M4, additive)' "$prot" \
    && grep -q '"type":"input"' "$prot" \
    && grep -q '"max_contacts"' "$prot" \
    && grep -q '"coordinate_space"' "$prot" \
    && grep -q 'video_content' "$prot" \
    && grep -q 'tilt_x' "$prot" \
    && grep -q 'tilt_y' "$prot" \
    && grep -q 'timestamp_us' "$prot" \
    && grep -q 'modifiers' "$prot" \
    && grep -q 'Old host + new client' "$prot" \
    && grep -q 'New host + old client' "$prot" \
    && grep -q -- '--input off' "$prot"; then
    pass contract_protocol_docs "protocol/README.md pins M4 input schema, fields, capabilities, compatibility rules"
  else
    fail contract_protocol_docs "protocol/README.md missing M4 input schema/capability/compatibility text"
  fi
  if [[ -f "$arch" ]] \
    && grep -q 'input: backend' "$arch" \
    && grep -q 'input: session' "$arch" \
    && grep -q 'input: pen mapping=' "$arch" \
    && grep -q 'input: released' "$arch" \
    && grep -q 'input stats:' "$arch" \
    && grep -q 'input summary:' "$arch" \
    && grep -q '"action":"pointer_move"' "$arch" \
    && grep -q '"action":"release_all"' "$arch"; then
    pass contract_action_marker_docs "docs/m4-architecture.md pins fake-sink JSONL schema and input: text markers"
  else
    fail contract_action_marker_docs "docs/m4-architecture.md missing pinned action schema or input markers"
  fi
  local missing_docs=""
  [[ -f "$readme" ]] && grep -q -- '--input-sink' "$readme" && grep -q '/dev/uinput' "$readme" && grep -q -- '--palm-rejection' "$readme" || missing_docs+="README "
  [[ -f "$setup" ]] && grep -q '/dev/uinput' "$setup" && grep -q 'uinput' "$setup" || missing_docs+="setup-host.sh "
  if [[ -z "$missing_docs" ]]; then
    pass contract_setup_docs "README and setup-host.sh document /dev/uinput, --input-sink, --palm-rejection"
  elif (( HOST_M4_READY == 1 )); then
    fail contract_setup_docs "M4 host ready but docs/setup missing uinput/input documentation: $missing_docs"
  else
    pending contract_setup_docs "M4 docs/setup updates pending (host M4 not ready): $missing_docs"
  fi
}

pending_reason() {
  if (( HOST_M4_READY == 1 )); then
    printf 'skeleton placeholder: host M4 artifacts present; harness assertions not wired yet'
  elif [[ -n "$HOST_M4_MISSING" ]]; then
    printf 'M4 host implementation pending: missing start flags: %s' "$HOST_M4_MISSING"
  else
    printf 'M4 host artifacts pending: version=%s expected=%s' "${HOST_VERSION:-unknown}" "$EXPECTED_VERSION"
  fi
}

# Compares before/after safety snapshots. Emits PENDING for host-effect checks
# when no host was actually launched in this skeleton run (dry-run honesty).
analyze_safety() {
  local reason
  reason="$(pending_reason)"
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
    emit("PENDING", "safety_monitors_preserved", f"no host launched yet; baseline={sorted(b)}")
    emit("PENDING", "safety_no_leftover_outputs", f"no host launched yet; new_remaining={extras}")
else:
    emit("PASS" if preserved and not extras and not missing else "FAIL", "safety_monitors_preserved",
         f"before={sorted(b)} after={sorted(a)} unchanged={preserved} missing={missing} new={extras}")
    emit("PASS" if not extras else "FAIL", "safety_no_leftover_outputs",
         f"new_remaining={extras}")
if protected:
    ok = host_run and all(n in a and a[n] == b[n] for n in protected)
    emit("PASS" if ok else ("PENDING" if not host_run else "FAIL"), "safety_protected_outputs",
         f"protected={protected} unchanged={all(n in a and a[n] == b[n] for n in protected)}")
else:
    emit("WARN", "safety_protected_outputs", "DP-2/DP-3/DP-5 not present at baseline (still never touched)")
PY
  else
    warn safety_monitors_preserved "monitors before/after snapshots unavailable or invalid (no Hyprland?)"
  fi

  local cur_b="$RUN_DIR/cursor-before.txt" cur_a="$RUN_DIR/cursor-after.txt"
  if (( HOST_RUN == 0 )); then
    pending safety_cursor_unchanged "no host launched yet ($reason); cursor-before=$(tr '\n' ' ' < "$cur_b" 2>/dev/null | sed 's/[[:space:]]*$//')"
  elif [[ -s "$cur_b" && -s "$cur_a" ]] && [[ "$(cat "$cur_b")" == "$(cat "$cur_a")" ]]; then
    pass safety_cursor_unchanged "cursor position identical before/after fake-sink run: $(tr '\n' ' ' < "$cur_b" | sed 's/[[:space:]]*$//')"
  elif [[ -s "$cur_b" && -s "$cur_a" ]]; then
    fail safety_cursor_unchanged "cursor moved during fake-sink run: before=$(cat "$cur_b") after=$(cat "$cur_a")"
  else
    fail safety_cursor_unchanged "cursor snapshots missing/unreadable; cannot prove no real pointer movement"
  fi

  local dev_b="$RUN_DIR/input-devices-before.txt" dev_a="$RUN_DIR/input-devices-after.txt"
  if (( HOST_RUN == 0 )); then
    pending safety_input_devices_unchanged "no host launched yet ($reason)"
  elif [[ -f "$dev_b" && -f "$dev_a" ]] && cmp -s "$dev_b" "$dev_a"; then
    pass safety_input_devices_unchanged "input device snapshot identical before/after (no /dev/uinput or sysfs leak)"
  elif [[ -f "$dev_b" && -f "$dev_a" ]]; then
    fail safety_input_devices_unchanged "input device snapshot changed during run: $(diff -u "$dev_b" "$dev_a" 2>/dev/null | head -n 6 | tr '\n' ' ')"
  else
    fail safety_input_devices_unchanged "input device snapshot missing"
  fi

  local procs_after="$RUN_DIR/processes-after.txt"
  if [[ -f "$procs_after" ]] && [[ -z "$(grep -v "m4-acceptance\.sh" "$procs_after" 2>/dev/null || true)" ]]; then
    pass safety_no_orphan_processes "no leftover vt-host/encoder processes"
  elif [[ -f "$procs_after" ]]; then
    fail safety_no_orphan_processes "relevant processes remain: $(tr '\n' ' ' < "$procs_after" | head -c 240)"
  else
    pending safety_no_orphan_processes "post-run process snapshot missing"
  fi

  if (( HOST_RUN == 0 )); then
    pending safety_cleanup_state "no host launched yet ($reason)"
    pending safety_reverse_protected "no adb tunnel/protected mapping exercised in host-only skeleton; operator/device run required"
    pending safety_status_stopped "no host launched yet"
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
    if [[ -f "$RUN_DIR/reverse-before.txt" && -f "$RUN_DIR/reverse-after.txt" ]]; then
      python3 - "$RUN_DIR/reverse-before.txt" "$RUN_DIR/reverse-after.txt" <<'PY' | record_tsv
import sys
from pathlib import Path
before = [l.strip() for l in Path(sys.argv[1]).read_text().splitlines() if l.strip()]
after = [l.strip() for l in Path(sys.argv[2]).read_text().splitlines() if l.strip()]
def emit(level, name, detail):
    print(f"{level}\t{name}\t{detail}")
emit("PASS" if before == after else "FAIL", "safety_reverse_mappings_preserved",
     f"before={before} after={after}")
pb = [l for l in before if "tcp:27100" in l]
pa = [l for l in after if "tcp:27100" in l]
if pb:
    emit("PASS" if pb == pa else "FAIL", "safety_protected_mapping_27100",
         f"before={pb} after={pa} byte_identical={pb == pa}")
else:
    emit("WARN", "safety_protected_mapping_27100", f"tcp:27100 absent at baseline; after={pa}")
PY
    else
      warn safety_reverse_protected "no reverse mapping snapshots in host-only --no-adb run; adb was never invoked by the fake-sink host (operator/device run snapshots tcp:27100)"
    fi
  fi
}

# ---------------------------------------------------------------------------
# Finish / summary
# ---------------------------------------------------------------------------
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
    report "RESULT: PENDING ($pending_n pending check(s); rerun with --allow-pending only for dry runs)"
    return 2
  fi
  report "RESULT: PASS ($warn_n warning(s))"
  return 0
}

# Host execution helpers reserved for the next skeleton fill-in step. They are
# intentionally unused until M4 host artifacts exist; any use MUST force fake
# sink + --no-adb and write the action log into the current run directory.
assert_fake_sink_argv() {
  local saw_sink=0 saw_log=0 saw_noadb=0 a
  for a in "$@"; do
    case "$a" in
      --no-adb) saw_noadb=1 ;;
    esac
  done
  if printf '%s\n' "$@" | grep -q -- '--input-sink'; then saw_sink=1; fi
  if printf '%s\n' "$@" | grep -q -- '--input-log'; then saw_log=1; fi
  if printf '%s\n' "$@" | grep -A1 -- '--input-sink' | grep -qE '(^|[[:space:]])auto([[:space:]]|$)'; then
    die "refusing non-fake --input-sink in automated acceptance"
  fi
  if ! printf '%s\n' "$@" | grep -A1 -- '--input-sink' | grep -qE '(^|[[:space:]])fake([[:space:]]|$)'; then
    die "refusing automated host argv without --input-sink fake"
  fi
  if (( saw_sink != 1 || saw_log != 1 || saw_noadb != 1 )); then
    die "automated host argv must include --input-sink fake --input-log <run>/actions.jsonl --no-adb"
  fi
}

launch_fake_host_bg() { # logfile args...
  local logfile="$1"
  shift
  local -a cmd=("$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start
    --input-sink fake --input-log "$RUN_DIR/actions.jsonl" --no-adb "$@")
  assert_fake_sink_argv "${cmd[@]}"
  report_command "${cmd[@]}"
  "${cmd[@]}" > "$logfile" 2>&1 &
  HOST_PID=$!
  sleep 0.2
  if ! pid_alive "$HOST_PID"; then
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=""
    return 1
  fi
  HOST_RUN=1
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

# ---------------------------------------------------------------------------
# Device-free loopback helper invocation
# ---------------------------------------------------------------------------
run_m4_helper() { # mode [seconds]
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
    fail "${mode}_helper" "m4_loopback.py exited rc=$rc"
  fi
  # Helper launched at least one fake-sink host run; enable host-effect
  # before/after safety checks.
  HOST_RUN=1
}

# ---------------------------------------------------------------------------
# Mode: fake-sink (core automated safety path)
# ---------------------------------------------------------------------------
run_fake_sink_mode() {
  init_run_dir fake-sink
  report "=== Virtual Tablet M4 acceptance: fake-sink (automated safe path) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m4_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "fake-sink" || aborted=1
  if (( aborted == 1 )); then return 1; fi

  if (( HOST_M4_READY == 1 )); then
    run_m4_helper fake-sink "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/fake-main.actions.jsonl" "fake_main_action"
    validate_actions_jsonl "$RUN_DIR/fake-palm.actions.jsonl" "fake_palm_action"
    validate_actions_jsonl "$RUN_DIR/fake-palm-off.actions.jsonl" "fake_palm_off_action"
    validate_input_markers "$RUN_DIR/fake-main.host.log" "fake_main_markers"
    validate_input_markers "$RUN_DIR/fake-palm.host.log" "fake_palm_markers"
    validate_input_markers "$RUN_DIR/fake-palm-off.host.log" "fake_palm_off_markers"
  else
    local reason
    reason="$(pending_reason)"
    if [[ -n "${VT_M4_ACTIONS:-}" ]]; then
      validate_actions_jsonl "$VT_M4_ACTIONS"
    else
      pending fake_sink_touch_actions "deterministic pointer_move/pointer_button JSONL assertions for down/move/up/cancel/drag ($reason)"
      pending fake_sink_multitouch_duplicate_orphan "primary-only multi-touch, duplicate down release, unknown move/up rejected ($reason)"
      pending fake_sink_pen_pressure_tilt "tablet action assertions: hover/down/move/up/cancel, 0/2048/4096/8192 pressure, tilt ±9000, eraser, mapping ($reason)"
      pending fake_sink_palm_modifiers "pen-priority palm suppression+guard, modifiers press before button down/release ($reason)"
      pending fake_sink_actions_schema "pinned JSONL action schema monotonic seq/session, 0600, no secrets ($reason)"
      pending fake_sink_no_real_cursor "cursor + /dev/input + /sys/class/input unchanged under --input-sink fake ($reason)"
    fi
    if [[ -n "${VT_M4_HOST_LOG:-}" ]]; then
      validate_input_markers "$VT_M4_HOST_LOG"
    else
      pending fake_sink_markers_latency "input: backend/session/pen mapping/released/input stats/input summary markers + latency avg/max ($reason)"
      pending fake_sink_latency_honest "host receive→inject latency parsed and reported avg≤10ms/max≤50ms targets with actuals ($reason)"
    fi
  fi

  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "fake-sink" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: capability (protocol/capability/compatibility matrix)
# ---------------------------------------------------------------------------
run_capability_mode() {
  init_run_dir capability
  report "=== Virtual Tablet M4 acceptance: capability matrix ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m4_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "capability" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  check_contract_docs

  if (( HOST_M4_READY == 1 )); then
    run_m4_helper capability "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/cap-matrix.actions.jsonl" "cap_matrix_action"
    validate_actions_jsonl "$RUN_DIR/cap-force-touch.actions.jsonl" "cap_force_touch_action"
    validate_actions_jsonl "$RUN_DIR/cap-force-pen.actions.jsonl" "cap_force_pen_action"
    validate_input_markers "$RUN_DIR/cap-matrix.host.log" "cap_matrix_markers"
    validate_input_markers "$RUN_DIR/cap-input-off.host.log" "cap_input_off_markers"
    validate_input_markers "$RUN_DIR/cap-force-touch.host.log" "cap_force_touch_markers"
    validate_input_markers "$RUN_DIR/cap-force-pen.host.log" "cap_force_pen_markers"
    validate_input_markers "$RUN_DIR/cap-force-all.host.log" "cap_force_all_markers"
  else
    local reason
    reason="$(pending_reason)"
    pending capability_new_host_new_client "hello.input ↔ stream_start.input intersection grant, coordinate_space=video_content, input: session marker ($reason)"
    pending capability_old_host_new_client "M3 host ignores hello.input, omits stream_start.input; client sends zero input lines ($reason)"
    pending capability_new_host_old_client "no hello.input → no stream_start.input, M3-identical streaming ($reason)"
    pending capability_input_off_hard_disable "--input off: backend status=disabled, no grant, no device open/cursor move, input lines rejected/counted ($reason)"
    pending capability_unavailable_backend "Hyprland-pointer/uinput-tablet unavailable: partial intersection/no grant, reason logged, video unaffected ($reason)"
    pending capability_partial_grants "touch-only / pen-only request and wrong/missing version/max_contacts clamp behavior ($reason)"
    pending capability_malformed_nondegrading "malformed/nonfinite/out-of-range/contact>=max/unknown lines rejected+counted rate-limited, video continues ($reason)"
    pending capability_pre_ready_ungranted "input before ready/without grant ignored/rejected; pre-hello keeps fatal protocol error ($reason)"
    pending capability_video_framing_unchanged "protocol v1 binary framing/SPS/PPS/frame order/stream_start required fields unchanged vs M3 ($reason)"
  fi

  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "capability" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: lifecycle (release_all, cleanup, SIGKILL, no leaks)
# ---------------------------------------------------------------------------
run_lifecycle_mode() {
  init_run_dir lifecycle
  report "=== Virtual Tablet M4 acceptance: lifecycle/cleanup ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  check_m4_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "lifecycle" || aborted=1
  if (( aborted == 1 )); then return 1; fi

  if (( HOST_M4_READY == 1 )); then
    run_m4_helper lifecycle "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/life-disconnect.actions.jsonl" "life_disconnect_action"
    validate_actions_jsonl "$RUN_DIR/life-session-end.actions.jsonl" "life_session_end_action"
    validate_actions_jsonl "$RUN_DIR/life-sigint.actions.jsonl" "life_sigint_action"
    validate_actions_jsonl "$RUN_DIR/life-sigterm.actions.jsonl" "life_sigterm_action"
    validate_actions_jsonl "$RUN_DIR/life-sighup.actions.jsonl" "life_sighup_action"
    validate_actions_jsonl "$RUN_DIR/life-stop-command.actions.jsonl" "life_stop_command_action"
    validate_actions_jsonl "$RUN_DIR/life-sigkill.actions.jsonl" "life_sigkill_action"
    local lname lprefix
    for lname in life-disconnect life-session-end life-sigint life-sigterm life-sighup life-stop-command life-sigkill life-sigkill-recover; do
      lprefix="${lname//-/_}_markers"
      validate_input_markers "$RUN_DIR/$lname.host.log" "$lprefix"
    done
  else
    local reason
    reason="$(pending_reason)"
    pending lifecycle_session_end_disconnect "Bye/EOF/disconnect during active touch+pen: release_all reason=session_end|disconnect|bye, input: released, no actions after ($reason)"
    pending lifecycle_stop_signals "SIGINT/SIGTERM/SIGHUP/vt-host stop: release_all reason=stop, exit 0 ≤5s, exact M3 cleanup, no input thread/process leak ($reason)"
    pending lifecycle_sigkill_stale "SIGKILL active fake-input session: no stuck process/state, stale exit 3, next start/stop recovers, fresh capabilities ($reason)"
    pending lifecycle_no_stuck_pointer_pen "release_all releases button/modifiers/pen tool/pressure; no ghost click/drag or stuck tool ($reason)"
    pending lifecycle_no_uinput_leak "/sys/class/input + /dev/input show no leftover Virtual Tablet devices or /dev/uinput fd leak ($reason)"
    pending lifecycle_real_sigkill_uinput "operator-only real /dev/uinput SIGKILL probe: kernel removes devices, compositor sees no stuck state ($reason)"
    pending lifecycle_m3_protected_resources "state schema/status/stop unchanged; protected outputs DP-2/DP-3/DP-5 and tcp:27100 mapping untouched ($reason)"
  fi

  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "lifecycle" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Mode: concurrency (input flood while streaming video)
# ---------------------------------------------------------------------------
run_concurrency_mode() {
  init_run_dir concurrency
  report "=== Virtual Tablet M4 acceptance: input+video concurrency ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "requested_seconds=$CONCURRENCY_SECONDS full_acceptance_requires>=600"
  check_m4_host_readiness
  preflight_safety
  local aborted=0
  preflight_abort_if_failed "concurrency" || aborted=1
  if (( aborted == 1 )); then return 1; fi

  if (( HOST_M4_READY == 1 )); then
    run_m4_helper concurrency "$CONCURRENCY_SECONDS"
    validate_actions_jsonl "$RUN_DIR/conc-flood.actions.jsonl" "conc_flood_action"
    validate_input_markers "$RUN_DIR/conc-flood.host.log" "conc_flood_markers"
    validate_input_markers "$RUN_DIR/conc-baseline.host.log" "conc_baseline_markers"
  else
    local reason
    reason="$(pending_reason)"
    pending concurrency_input_flood "loopback video stream + continuous mixed input (120Hz touch + 240Hz pen/history/palm/cancel/bursts) for ${CONCURRENCY_SECONDS}s ($reason)"
    pending concurrency_video_fps_unaffected "video send/capture/tablet fps within 58–62 and no sustained drop versus baseline while flooding input ($reason)"
    pending concurrency_video_drops_unaffected "capture drops steady-state bounded/no degradation; stream summary valid; no host errors/panics ($reason)"
    pending concurrency_input_counters_bounded "bounded queue/rate limit: accepted/rejected/dropped/suppressed_touch consistent with sent events, single session ($reason)"
    pending concurrency_latency_honest "input stats/summary latency avg/max parse and report actuals honestly against avg≤10ms/max≤50ms targets ($reason)"
    pending concurrency_cleanup_safety "stop releases all (release_all), fake-sink cursor/sysfs/monitors unchanged, M3 cleanup exact ($reason)"
  fi

  post_common_snapshots
  analyze_safety
  local fin=0
  finish_run "concurrency" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Modes: touch / pen (real-device operator-assisted PENDING placeholders)
# ---------------------------------------------------------------------------
run_touch_mode() {
  init_run_dir touch
  report "=== Virtual Tablet M4 acceptance: real-device touch (OPERATOR, PENDING placeholder) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "NOTE: no adb/device commands issued; dedicated scratch workspace on owned vt-* output only; operator confirms cursor placement before any click"
  pending touch_operator_preflight "operator-assisted frozen APK/host, owned vt-* output focused, scratch test window on it, cursor/input/monitor/reverse snapshots (no adb from script yet)"
  pending touch_accuracy_edges "E1: center/corners/edges/quadrants within ≤2 logical px / 0.5%, reverse landscape orientation, no cursor on DP-2/3/5"
  pending touch_letterbox_clamp "E1: letterbox bars ignored, active drag into bars clamps at edge, content-rect recomputed on stream_start/surfaceChange"
  pending touch_click_drag_lifecycle "E2: tap/click/drag from touch point, release on lift/cancel/disconnect/background/stop, reconnect works, no stuck button"
  pending touch_multitouch_policy "E2: second finger does not move/click/scroll; primary-lift no ghost drag"
  pending touch_palm_rejection "E3: palm rest while pen hover/draw produces no pointer jump/click/scroll; suppressed_touch increases; touch resumes after guard"
  pending touch_logs_cleanup "D3/M: VTInput logs concise, no VT/decoder/fatal errors, cleanup/protected outputs/mappings unchanged"
  local fin=0
  finish_run "touch" || fin=$?
  return "$fin"
}

run_pen_mode() {
  init_run_dir pen
  report "=== Virtual Tablet M4 acceptance: real-device stylus (OPERATOR, PENDING placeholder) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "NOTE: no adb/device commands issued; dedicated scratch workspace on owned vt-* output only; operator confirms cursor/tablet mapping before drawing"
  pending pen_operator_preflight "operator-assisted frozen APK/host, uinput module/permissions/group, owned vt-* output + scratch drawing surface, snapshots (no adb from script yet)"
  pending pen_device_capabilities "F1: sysfs/evtest Virtual Tablet Stylus has BTN_TOOL_PEN/RUBBER/TOUCH, ABS_X/Y/PRESSURE(0..8192)/TILT(±9000)/DISTANCE, INPUT_PROP_DIRECT; input: pen mapping logged"
  pending pen_mapping_accuracy "F1: hover/contact center/corners/edges lands on owned output only ≤2 logical px/0.5%, clamped edges, no strokes on DP-2/3/5"
  pending pen_pressure_tilt "F2: pressure 0.25/0.5/1.0 → 2048/4096/8192 monotonic stroke width; tilt signs/centidegrees ±9000 clamp; hover no ink; up/cancel zeroes pressure/lifts tool"
  pending pen_eraser_tool_switch "F2/F3: eraser works if advertised/granted; pen↔eraser switch lifts previous tool; no stuck pressure/tool after lift/background/disconnect/stop"
  pending pen_latency_rate "F3: input stats latency actuals reported honestly vs avg≤10ms/max≤50ms; video remains 58–62 fps 0 decoder/fatal errors"
  local fin=0
  finish_run "pen" || fin=$?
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
      CONCURRENCY_SECONDS_CLI=1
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
    --serial)
      shift
      [[ $# -gt 0 ]] || die "--serial requires a value"
      SERIAL="$1"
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
  lifecycle) run_lifecycle_mode ;;
  concurrency) run_concurrency_mode ;;
  touch) run_touch_mode ;;
  pen) run_pen_mode ;;
  *) die "unknown mode: $MODE (valid: fake-sink capability lifecycle concurrency touch pen)" ;;
esac

#!/usr/bin/env bash
# Virtual Tablet M3 independent acceptance runner (Verification team).
#
# Modes:
#   setup-check        Read-only preflight + setup/package script checks, M3 CLI
#                      probes, docs/protocol checks, device-free loopback
#                      negotiation tests. Clean-checkout build evidence can be
#                      supplied via VT_CLEAN_CHECKOUT_DIR.
#   soak (one-hour)    Real tablet: one continuous session at negotiated native
#                      resolution (default 3600 s), animated stimulus, full-hour
#                      host log/logcat/stats file, metrics + safety assertions.
#   rotation           Real tablet + operator: documented rotation contract,
#                      operator rotates via adb Settings/UI; script records
#                      lifecycle/surface logs, stream survival and cleanup.
#   background-sleep   Real tablet + operator: operator backgrounds/foregrounds
#                      the app twice and sleeps/wakes once; script checks
#                      decoder teardown/reconnect logs and cleanup.
#   adb-replug         Real tablet + operator: operator unplugs/replugs USB-C;
#                      script checks device lost/return, tunnel restore,
#                      relaunch, reconnection and safety. With
#                      --simulate-adb-unplug uses a fake ADB double to execute
#                      the same host contract device-free.
#   host-restart       Real tablet: SIGKILL own host -> stale status -> next
#                      start recovers; SIGKILL -> stop recovery; normal restart.
#   color-check        Synthetic x264/vaapi records, live native records,
#                      live stream with SMPTE chart, host/stats color markers,
#                      decoder color metadata, PPM vs adb screencap comparison.
#   package-check      Inspect dist/virtualtablet-<version>/ layout, manifest,
#                      checksums, cleanliness, docs; run dist host --version and
#                      device-free record smoke, compare dist APK with device.
#
# Safety invariants (non-negotiable):
#   - Never removes or modifies ADB reverse mappings; the host owns exact
#     tcp:<port> cleanup. Snapshots only; protected tcp:27100 must stay
#     byte-identical.
#   - Never removes or reconfigures Hyprland outputs; the host owns its exact
#     vt-<pid>-<hex> output lifecycle. The script only snapshots monitors and
#     focuses an output for stimulus (restoring focus afterwards).
#   - Never kills processes it did not start. Pre-existing vt-host/encoder
#     processes fail preflight. Only own host/logcat/stimulus PIDs are
#     signalled; SIGKILL is only used on the own host PID in host-restart.
#   - Never reboots/wakes/toggles the tablet, rotates it, backgrounds it, or
#     unplugs USB from the script. Those are operator actions in real-device
#     lifecycle tests; the script waits for an operator marker file.
#   - Never clears logcat, builds, or installs; packaging/builds are operator
#     pre-steps. Uses only the reserved serial by default.
#   - Does not issue broad mapping removal (never passes any remove-all flag).
#
# Results/exit codes:
#   PASS (0) only when zero FAIL and zero PENDING checks.
#   PENDING (2) when placeholders remain and no FAIL.
#   FAIL (1) when any check fails.
#   --allow-pending makes PENDING exit 0.
#
# Usage:
#   scripts/verify/m3-acceptance.sh <mode> [options]
# Options:
#   --seconds N              soak duration (default 3600, max 7200)
#   --serial SERIAL          ADB serial (default XCD1101AC825403908)
#   --log-root DIR           log root (default /tmp/vt-verify)
#   --runtime-dir DIR        host state/lock dir override (default user runtime)
#   --operator-timeout N     seconds to wait for operator/lifecycle markers
#                            (default 180)
#   --simulate-adb-unplug    adb-replug mode: use fake ADB double (device-free)
#   --allow-pending          exit 0 if only PENDING checks remain
#
# Environment equivalents: VT_HOST_BIN, VT_APK_PATH, VT_SERIAL, VT_LOG_ROOT,
# VT_RUNTIME_DIR, VT_SOAK_SECONDS, VT_ALLOW_PENDING, VT_EXPECTED_VERSION,
# VT_DIST_ROOT, VT_COLOR_SECONDS, VT_CLEAN_CHECKOUT_DIR, VT_OPERATOR_TIMEOUT.
set -euo pipefail

export LC_ALL=C

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
DIST_ROOT="${VT_DIST_ROOT:-$ROOT_DIR/dist}"
CLEAN_CHECKOUT_DIR="${VT_CLEAN_CHECKOUT_DIR:-}"
MARKER_DIR="$ROOT_DIR/scripts/verify"
ANALYZER="$MARKER_DIR/m3_analyze.py"
LOOPBACK="$MARKER_DIR/m3_loopback.py"

DEFAULT_SERIAL="XCD1101AC825403908"
SERIAL="${VT_SERIAL:-$DEFAULT_SERIAL}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify}"
RUNTIME_DIR_OVERRIDE="${VT_RUNTIME_DIR:-}"
PROTECTED_PORT=27100
APP_PACKAGE="dev.virtualtablet"
EXPECTED_VERSION="${VT_EXPECTED_VERSION:-0.3.0-m3}"
SOAK_SECONDS="${VT_SOAK_SECONDS:-3600}"
COLOR_SECONDS="${VT_COLOR_SECONDS:-5}"
ALLOW_PENDING="${VT_ALLOW_PENDING:-0}"
OPERATOR_TIMEOUT="${VT_OPERATOR_TIMEOUT:-180}"
SIMULATE_ADB_UNPLUG=0

HOST_PID=""
LOGCAT_PID=""
STIMULUS_PID=""
RUN_DIR=""
SUMMARY_FILE=""
CHECKS_FILE=""
RUNTIME_DIR=""
HOST_EXIT_RC=""
HOST_SHA256=""
APK_SHA256=""
HOST_PRE_ARGS=()
FOCUS_BEFORE=""
OUTPUT_NAME=""
HOST_PORT=""
HOST_SESSION=""
CLIENT_PORT=""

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

stop_logcat() {
  if [[ -n "$LOGCAT_PID" ]]; then
    if pid_alive "$LOGCAT_PID"; then
      kill -TERM "$LOGCAT_PID" 2>/dev/null || true
      local i=0
      while pid_alive "$LOGCAT_PID" && (( i < 20 )); do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_alive "$LOGCAT_PID"; then
        kill -KILL "$LOGCAT_PID" 2>/dev/null || true
      fi
    fi
    wait "$LOGCAT_PID" 2>/dev/null || true
    LOGCAT_PID=""
  fi
}

stop_stimulus() {
  if [[ -n "$STIMULUS_PID" ]]; then
    if pid_alive "$STIMULUS_PID"; then
      kill -TERM "$STIMULUS_PID" 2>/dev/null || true
      local i=0
      while pid_alive "$STIMULUS_PID" && (( i < 20 )); do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_alive "$STIMULUS_PID"; then
        kill -KILL "$STIMULUS_PID" 2>/dev/null || true
      fi
    fi
    wait "$STIMULUS_PID" 2>/dev/null || true
    STIMULUS_PID=""
  fi
}

restore_focus() {
  if [[ -n "$FOCUS_BEFORE" && "$FOCUS_BEFORE" != vt-* ]] && command -v hyprctl >/dev/null 2>&1; then
    hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$FOCUS_BEFORE\" }))" >/dev/null 2>&1 || true
  fi
}

# Only signals PIDs started by this script. Never removes outputs, tunnels,
# state files, or unrelated processes.
cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  stop_stimulus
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
  stop_logcat
  restore_focus
  exit "$rc"
}

init_run_dir() {
  local mode="$1" base dir n=1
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

mapping_lines() { # file port
  awk -v m="tcp:$2" '{ for (i = 1; i <= NF; i++) if ($i == m) { print; next } }' "$1"
}

get_metric() { # file key
  awk -F= -v k="$2" '$1 == k { sub(/^[^=]*=/, ""); print; exit }' "$1"
}

state_field() { # state_file key
  python3 - "$1" "$2" <<'PY'
import json, sys
try:
    data = json.load(open(sys.argv[1]))
    v = data.get(sys.argv[2], "")
    print("" if v is None else v)
except Exception:
    print("")
PY
}

checks_have_fail() {
  awk -F'\t' '$1 == "FAIL" { f = 1 } END { exit(f ? 0 : 1) }' "$CHECKS_FILE"
}

run_analyzer() { # cmd...
  local out="$RUN_DIR/.analyzer.$$.tsv"
  if ! "$@" > "$out" 2>> "$RUN_DIR/analyzer.err"; then
    fail "analyzer_failed_$1" "analyzer command failed: $*; $(tail -n 1 "$RUN_DIR/analyzer.err" 2>/dev/null || true)"
  fi
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    record_check "$level" "$name" "${detail:-}"
  done < "$out"
  rm -f "$out"
}

# ---------------------------------------------------------------------------
# Feature / artifact probes
# ---------------------------------------------------------------------------
host_help() { "$HOST_BIN" --help 2>&1 || true; }
host_sub_help() { "$HOST_BIN" "$1" --help 2>&1 || true; }

host_supports_subcommand() { # name
  host_help | grep -qE "^[[:space:]]+$1([[:space:]]|$)"
}

host_has_flag() { # flag
  { host_help; host_sub_help start; host_sub_help record; } 2>/dev/null \
    | grep -q -- "$1"
}

host_start_supports_source() { host_sub_help start | grep -q -- '--source'; }
host_start_supports_mode() { host_sub_help start | grep -q -- '--mode'; }
host_start_supports_target_fps() { host_sub_help start | grep -q -- '--target-fps'; }
host_start_supports_max_dims() {
  local h
  h="$(host_sub_help start)"
  grep -q -- '--max-width' <<< "$h" && grep -q -- '--max-height' <<< "$h"
}
host_supports_stats_file() { host_sub_help start | grep -q -- '--stats-file'; }
host_supports_stats_interval() { host_sub_help start | grep -q -- '--stats-interval'; }
host_supports_verbose() { host_has_flag '--verbose'; }

missing_m3_host_features() {
  local missing=""
  host_supports_subcommand status || missing+="status "
  host_supports_subcommand stop || missing+="stop "
  host_supports_subcommand record || missing+="record "
  host_supports_subcommand capture || missing+="capture "
  host_start_supports_source || missing+="start--source "
  host_start_supports_mode || missing+="start--mode "
  host_start_supports_target_fps || missing+="start--target-fps "
  host_start_supports_max_dims || missing+="start--max-width/height "
  host_supports_stats_file || missing+="start--stats-file "
  host_supports_stats_interval || missing+="start--stats-interval "
  host_supports_verbose || missing+="verbose "
  printf '%s' "$missing"
}

require_host_binary() {
  if [[ ! -x "$HOST_BIN" ]]; then
    die "host binary missing or not executable: $HOST_BIN (build M3 with cargo build --release first)"
  fi
  HOST_SHA256="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  {
    echo "$HOST_SHA256  $HOST_BIN"
    stat -c '%n size=%s mtime=%y' "$HOST_BIN"
  } >> "$RUN_DIR/artifacts.sha256"
  pass artifact_host "sha256=$HOST_SHA256 size=$(stat -c %s "$HOST_BIN") mtime=$(stat -c %y "$HOST_BIN")"
  local v
  v="$("$HOST_BIN" --version 2>&1 || true)"
  if [[ "$v" == *"$EXPECTED_VERSION"* ]]; then
    pass host_version "version=$v expected=$EXPECTED_VERSION"
  else
    fail host_version "version='$v' does not contain expected=$EXPECTED_VERSION"
  fi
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
    fail artifact_apk "local APK not found at $APK_PATH"
  fi
}

# ---------------------------------------------------------------------------
# Read-only snapshots / preflight
# ---------------------------------------------------------------------------
relevant_processes() {
  {
    pgrep -a -x vt-host 2>/dev/null || true
    pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true
    pgrep -a -x ffplay 2>/dev/null | grep -E 'VT M3|smptebars|testsrc2' || true
    pgrep -a -x foot 2>/dev/null | grep -E 'vt-m3-stim' || true
    pgrep -af '^(/bin/)?sh .*/anim-(soak|rotation|background|host1|host2|dist)\.sh$' 2>/dev/null || true
  } | sort -n
}

preflight_processes() {
  local stray_hosts stray_enc
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  if [[ -n "$stray_hosts" ]]; then
    printf '%s\n' "$stray_hosts" > "$RUN_DIR/stray-before.txt"
    fail no_stray_vt_host "pre-existing vt-host process running; not killing it: $stray_hosts"
  else
    pass no_stray_vt_host "no vt-host process before run"
  fi
  stray_enc="$(pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true)"
  if [[ -n "$stray_enc" ]]; then
    printf '%s\n' "$stray_enc" > "$RUN_DIR/stray-encoder-before.txt"
    fail no_stray_encoder "pre-existing encoder process running; not killing it: $stray_enc"
  else
    pass no_stray_encoder "no encoder ffmpeg process before run"
  fi
  relevant_processes > "$RUN_DIR/processes-before.txt" || true
}

preflight_state_clean() {
  RUNTIME_DIR="$(runtime_state_dir)"
  echo "runtime_dir=$RUNTIME_DIR" > "$RUN_DIR/state-dir.txt"
  local state="$RUNTIME_DIR/state.json"
  if [[ -e "$state" ]]; then
    cp -a "$state" "$RUN_DIR/state-before.json" 2>/dev/null || true
    fail state_preflight_clean "pre-existing state file at $state; resolve with vt-host status/stop or inspect manually before acceptance (script does not modify it)"
  else
    pass state_preflight_clean "no pre-existing state.json at $RUNTIME_DIR"
  fi
}

preflight_hyprland_readonly() {
  if ! command -v hyprctl >/dev/null 2>&1; then
    fail hyprland_available "hyprctl not found in PATH"
    return 0
  fi
  if ! hyprctl -j monitors > "$RUN_DIR/monitors-before.json" 2> "$RUN_DIR/monitors-before.err"; then
    fail hyprland_monitors "hyprctl -j monitors failed: $(tr '\n' ' ' < "$RUN_DIR/monitors-before.err" 2>/dev/null || true)"
    return 0
  fi
  if ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$RUN_DIR/monitors-before.json" 2>/dev/null; then
    fail hyprland_monitors "hyprctl -j monitors did not produce valid JSON: $RUN_DIR/monitors-before.json"
    return 0
  fi
  local count protected
  count="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' "$RUN_DIR/monitors-before.json")"
  pass hyprland_snapshot "monitors-before captured ($count output(s))"
  protected="$(python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json, sys
mons = json.load(open(sys.argv[1]))
print(" ".join(sorted(m.get("name", "") for m in mons if m.get("name") in ("DP-2", "DP-3", "DP-5"))))
PY
)"
  echo "protected_present=${protected:-none}" > "$RUN_DIR/protected-outputs-before.txt"
  if [[ -n "$protected" ]]; then
    pass protected_outputs_before "protected outputs present: $protected"
  else
    warn protected_outputs_before "none of DP-2/DP-3/DP-5 present at preflight (still never touched)"
  fi
  FOCUS_BEFORE="$(python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json, sys
mons = json.load(open(sys.argv[1]))
for m in mons:
    if m.get("focused"):
        print(m.get("name", ""))
        break
PY
)"
  echo "focus_before=$FOCUS_BEFORE" > "$RUN_DIR/focus-before.txt"
}

preflight_device_readonly() {
  if ! command -v adb >/dev/null 2>&1; then
    fail adb_available "adb not found in PATH"
    return 0
  fi
  local state
  state="$(adb -s "$SERIAL" get-state 2>&1 | tr -d '\r' || true)"
  if [[ "$state" != "device" ]]; then
    fail adb_device "ADB device $SERIAL not ready (get-state: ${state:-empty})"
    return 0
  fi
  pass adb_device "serial=$SERIAL state=device"

  {
    echo "serial=$SERIAL"
    adb -s "$SERIAL" shell \
      'getprop ro.product.manufacturer; getprop ro.product.model; getprop ro.build.version.release; getprop ro.build.version.sdk; wm size; wm density' \
      2>&1 | tr -d '\r' || true
  } > "$RUN_DIR/device.txt"

  {
    echo "boot_id=$(adb -s "$SERIAL" shell cat /proc/sys/kernel/random/boot_id 2>/dev/null | tr -d '\r' || true)"
    echo "uptime=$(adb -s "$SERIAL" shell cat /proc/uptime 2>/dev/null | tr -d '\r' || true)"
    echo "boot_completed=$(adb -s "$SERIAL" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r' || true)"
  } > "$RUN_DIR/tablet-boot.txt"
  if grep -q '^boot_id=.\+' "$RUN_DIR/tablet-boot.txt"; then
    pass tablet_boot_recorded "$(tr '\n' ' ' < "$RUN_DIR/tablet-boot.txt")"
  else
    fail tablet_boot_recorded "could not read tablet boot id/uptime"
  fi

  local reverse_raw
  reverse_raw="$(adb -s "$SERIAL" reverse --list 2>&1 || true)"
  printf '%s\n' "$reverse_raw" > "$RUN_DIR/reverse-before.txt"
  mapping_lines "$RUN_DIR/reverse-before.txt" "$PROTECTED_PORT" > "$RUN_DIR/protected-before.txt"
  if [[ -s "$RUN_DIR/protected-before.txt" ]]; then
    pass protected_mapping_preflight "tcp:$PROTECTED_PORT present before run (unrelated, protected)"
  else
    warn protected_mapping_preflight "tcp:$PROTECTED_PORT absent before run (still protected from removal)"
  fi

  adb -s "$SERIAL" shell dumpsys display 2>/dev/null | tr -d '\r' \
    | grep -E 'mActiveModeId|mMode|refreshRate|DisplayMode|mDefaultModeId|mSupportedModes' 2>/dev/null \
    | head -n 120 > "$RUN_DIR/display-before.txt" || true

  if [[ -f "$APK_PATH" ]]; then
    local apk_hash pm_path apk_on_device dev_hash version_name
    apk_hash="$(sha256sum "$APK_PATH" | awk '{print $1}')"
    pm_path="$(adb -s "$SERIAL" shell pm path "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk '/^package:/{print; exit}' || true)"
    if [[ "$pm_path" != package:* ]]; then
      fail apk_installed "APK $APP_PACKAGE not installed on $SERIAL"
    else
      apk_on_device="${pm_path#package:}"
      dev_hash="$(adb -s "$SERIAL" shell sha256sum "$apk_on_device" 2>/dev/null | tr -d '\r' | awk '{print $1}' || true)"
      version_name="$(adb -s "$SERIAL" shell dumpsys package "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk -F= '/versionName=/{print $2; exit}' || true)"
      {
        echo "pm_path=$pm_path"
        echo "version_name=$version_name"
        echo "local_apk_sha256=$apk_hash"
        echo "device_apk_sha256=$dev_hash"
      } > "$RUN_DIR/apk-preflight.txt"
      if [[ -n "$dev_hash" && "$dev_hash" == "$apk_hash" ]]; then
        pass apk_installed "installed base.apk sha256 matches local APK (${apk_hash:0:16}...)"
      elif [[ -z "$dev_hash" ]]; then
        fail apk_installed "could not hash device base.apk (local=${apk_hash:0:16}...)"
      else
        fail apk_installed "installed base.apk sha256=$dev_hash != local APK $apk_hash (stale APK installed)"
      fi
      if [[ "$version_name" == "$EXPECTED_VERSION" ]]; then
        pass apk_version "versionName=$EXPECTED_VERSION"
      else
        fail apk_version "versionName=${version_name:-unknown} (expected $EXPECTED_VERSION)"
      fi
    fi
  else
    fail apk_installed "local APK missing; cannot compare installed base.apk"
  fi
}

mode_preflight_common() {
  require_host_binary
  record_apk_artifact
  preflight_processes
  preflight_state_clean
  preflight_hyprland_readonly
  preflight_device_readonly
  local missing
  missing="$(missing_m3_host_features)"
  if [[ -n "$missing" ]]; then
    fail host_m3_cli "M3 host features missing: ${missing}"
  else
    pass host_m3_cli "M3 host CLI features detected"
  fi
}

preflight_abort_if_failed() { # title
  if checks_have_fail; then
    report "preflight failed; aborting device run without side effects (see checks/summary)"
    local fin=0
    finish_run "$1" || fin=$?
    return "$fin"
  fi
  return 0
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

# ---------------------------------------------------------------------------
# Host / device / stimulus helpers
# ---------------------------------------------------------------------------
start_logcat() { # outfile
  local out="$1"
  : > "$out"
  adb -s "$SERIAL" logcat -v threadtime -T 1 '*:S' \
    VTMain:V VTSession:V CCodec:V CCodecBuffers:V MediaCodec:V MediaCodecList:V \
    BLASTBufferQueue:V SurfaceView:V AndroidRuntime:E DEBUG:F libc:F \
    > "$out" 2>&1 &
  LOGCAT_PID=$!
  sleep 0.4
  if ! pid_alive "$LOGCAT_PID"; then
    fail logcat_runner "logcat process exited immediately (see $out)"
    LOGCAT_PID=""
  else
    pass logcat_runner "filtered logcat capture running (pid=$LOGCAT_PID, no clear)"
  fi
}

launch_host_bg() { # logfile args...
  local logfile="$1"
  shift
  local -a cmd=("$HOST_BIN" --runtime-dir "$RUNTIME_DIR")
  if (( ${#HOST_PRE_ARGS[@]} > 0 )); then
    cmd+=("${HOST_PRE_ARGS[@]}")
  fi
  cmd+=(start "$@")
  report_command "${cmd[@]}"
  "${cmd[@]}" > "$logfile" 2>&1 &
  HOST_PID=$!
  sleep 0.2
  if ! pid_alive "$HOST_PID"; then
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=""
    return 1
  fi
  return 0
}

wait_log_pattern() { # file pattern timeout_seconds
  local file="$1" pattern="$2" timeout="$3" waited=0
  while (( waited < timeout * 5 )); do
    if [[ -f "$file" ]] && grep -qE -- "$pattern" "$file"; then
      return 0
    fi
    if [[ -n "$HOST_PID" ]] && ! pid_alive "$HOST_PID"; then
      return 1
    fi
    sleep 0.2
    waited=$((waited + 1))
  done
  return 1
}

wait_host_ready() { # logfile
  local log="$1"
  if ! wait_log_pattern "$log" '^listening: 127\.0\.0\.1:' 20; then
    return 1
  fi
  if ! wait_log_pattern "$log" '^(launched:|  adb -s .* am start)' 10 && ! grep -q '--no-adb' <<< "$(cat "$log")"; then
    # launch line may already be present with listening; accept if tunnel line present
    grep -q '^adb tunnel:' "$log" || return 1
  fi
  return 0
}

wait_stream_started() { # logfile timeout
  local log="$1" timeout="$2"
  wait_log_pattern "$log" '^started streaming to tablet' "$timeout" || return 1
  wait_log_pattern "$log" '^stream_start: session=' 5 || return 1
  return 0
}

stream_session_from_log() { # logfile
  grep -E '^stream_start: session=' "$1" | head -n 1 | sed -nE 's/^stream_start: session=([0-9a-f]+).*/\1/p'
}

stream_count_from_log() { # logfile
  awk '/^stream_start: session=/{c++} END{print c+0}' "$1"
}

host_port_from_log() { # logfile
  sed -nE 's/^listening: 127\.0\.0\.1:([0-9]+).*/\1/p' "$1" | head -n 1
}

host_output_from_state() {
  state_field "$RUNTIME_DIR/state.json" output
}

focus_output() { # output
  local output="$1"
  if command -v hyprctl >/dev/null 2>&1; then
    hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$output\" }))" >/dev/null 2>&1 || true
  fi
}

monitor_id_for_output() { # output
  hyprctl -j monitors 2>/dev/null | python3 -c '
import json, sys
try:
    for m in json.load(sys.stdin):
        if m.get("name") == sys.argv[1]:
            print(m.get("id", ""))
            raise SystemExit
except Exception:
    pass
print("")
' "$1"
}

start_stimulus() { # mode(animate|chart) output tag
  local mode="$1" output="$2" tag="$3"
  local log="$RUN_DIR/stimulus-$tag.log"
  focus_output "$output"
  sleep 0.3
  local mid waited_mid=0
  mid="$(monitor_id_for_output "$output")"
  # The output is created asynchronously by Hyprland; wait briefly for its id.
  while [[ -z "$mid" ]] && (( waited_mid < 50 )); do
    sleep 0.1
    waited_mid=$((waited_mid + 1))
    mid="$(monitor_id_for_output "$output")"
  done
  if [[ "$mode" == "animate" ]]; then
    local script="$RUN_DIR/anim-$tag.sh"
    cat > "$script" <<'SH'
#!/bin/sh
while :; do
  clear
  printf '\033[?25l   VIRTUAL TABLET M3 ACCEPTANCE\n\n   STIMULUS TIME %s\n\n   0123456789 0123456789 0123456789\n' "$(date +%H:%M:%S.%3N)"
  sleep 0.05
done
SH
    chmod 755 "$script"
    foot -a vt-m3-stim -T "VT M3 STIM $tag" -o font=monospace:size=24 -e sh "$script" \
      > "$log" 2>&1 &
    STIMULUS_PID=$!
  else
    ffplay -hide_banner -loglevel error -fs -f lavfi \
      -i 'smptebars=size=1920x1200:rate=1' -an -window_title "VT M3 CHART" \
      > "$log" 2>&1 &
    STIMULUS_PID=$!
  fi
  local waited=0 ok=0
  # Allow up to 15s for the window to map (foot startup under load can exceed 6s).
  while (( waited < 150 )); do
    if ! pid_alive "$STIMULUS_PID"; then
      break
    fi
    if hyprctl -j clients 2>/dev/null | python3 -c '
import json, sys
mode, mid, out = sys.argv[1], sys.argv[2], sys.argv[3]
try:
    clients = json.load(sys.stdin)
except Exception:
    raise SystemExit(1)
for c in clients:
    if mid and str(c.get("monitor", "")) != str(mid):
        continue
    title = str(c.get("title", ""))
    cls = str(c.get("class", ""))
    if mode == "animate":
        if cls == "vt-m3-stim" and "VT M3 STIM" in title:
            print("ok")
            raise SystemExit(0)
    else:
        if title == "VT M3 CHART":
            print("ok")
            raise SystemExit(0)
raise SystemExit(1)
' "$mode" "$mid" "$output"
    then
      ok=1
      break
    fi
    sleep 0.1
    waited=$((waited + 1))
  done
  if (( ok == 1 )); then
    pass "stimulus_${tag}" "window visible on focused output $output (mode=$mode, monitor_id=$mid, pid=$STIMULUS_PID)"
    hyprctl -j clients > "$RUN_DIR/clients-$tag.json" 2>/dev/null || true
  else
    fail "stimulus_${tag}" "stimulus window did not appear (mode=$mode monitor_id=$mid pid=$STIMULUS_PID); log=$(cat "$log" 2>/dev/null | head -c 200)"
  fi
}

snapshot_monitors() { # outfile
  hyprctl -j monitors > "$1" 2> "$1.err" || true
}

snapshot_reverse() { # outfile
  adb -s "$SERIAL" reverse --list > "$1" 2>&1 || true
}

snapshot_processes() { # outfile
  relevant_processes > "$1" || true
}

write_state_after() {
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-after.json" 2>/dev/null || true
    echo yes > "$RUN_DIR/state-after-exists.txt"
  else
    echo no > "$RUN_DIR/state-after-exists.txt"
  fi
}

capture_status_after() {
  local out="$RUN_DIR/status-after.txt" rcfile="$RUN_DIR/status-after.rc"
  set +e
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" status > "$out" 2>&1
  local rc=$?
  set -e
  echo "$rc" > "$rcfile"
}

wait_host_exit() { # timeout_seconds [sleep_interval]
  local timeout="$1" interval="${2:-1}" start=$SECONDS
  while pid_alive "$HOST_PID"; do
    if (( SECONDS - start >= timeout )); then
      return 1
    fi
    sleep "$interval"
  done
  set +e
  wait "$HOST_PID"
  HOST_EXIT_RC=$?
  set -e
  HOST_PID=""
  return 0
}

stop_host_sigint() { # timeout
  local timeout="${1:-12}"
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
    if ! wait_host_exit "$timeout" 1; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      if ! wait_host_exit 5 1; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
        wait_host_exit 2 1 || true
      fi
    fi
  fi
}

kill_own_host_sigkill() {
  if [[ -z "$HOST_PID" ]] || ! pid_alive "$HOST_PID"; then
    return 1
  fi
  kill -KILL "$HOST_PID" 2>/dev/null || true
  set +e
  wait "$HOST_PID" 2>/dev/null
  HOST_EXIT_RC=$?
  set -e
  HOST_PID=""
  return 0
}

collect_common_post_run() { # prefix
  local prefix="$1"
  snapshot_monitors "$RUN_DIR/monitors-$prefix.json"
  snapshot_reverse "$RUN_DIR/reverse-$prefix.txt"
  snapshot_processes "$RUN_DIR/processes-$prefix.txt"
  write_state_after
  capture_status_after
  restore_focus
}

assert_app_alive() {
  local pids
  pids="$(adb -s "$SERIAL" shell pidof "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | xargs || true)"
  echo "pid=$pids" > "$RUN_DIR/app-alive.txt"
  if [[ -n "$pids" ]]; then
    pass app_alive "dev.virtualtablet process alive after run (pid=$pids)"
  else
    fail app_alive "dev.virtualtablet process not alive after run"
  fi
}

artifact_hashes_unchanged() {
  local host_now apk_now
  host_now="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  apk_now="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  if [[ "$host_now" == "$HOST_SHA256" && "$apk_now" == "$APK_SHA256" ]]; then
    pass artifacts_unchanged "host and APK hashes identical before/after run"
  else
    fail artifacts_unchanged "artifact changed during run: host=$host_now vs $HOST_SHA256 apk=$apk_now vs $APK_SHA256"
  fi
}

record_rss_checkpoints() { # logfile seconds while host alive
  local out="$RUN_DIR/rss.tsv"
  echo -e "utc\thost_rss_kb\tffmpeg_rss_kb\ttablet_rss_kb" > "$out"
  local start=$SECONDS last=$SECONDS
  local host_rss enc_rss tab_rss tab_pid
  while pid_alive "$HOST_PID"; do
    if (( SECONDS - last >= 300 || SECONDS - start == 0 )); then
      host_rss="$(awk '/^VmRSS:/{print $2}' "/proc/$HOST_PID/status" 2>/dev/null || echo 0)"
      enc_rss="$(ps -o rss= --ppid "$HOST_PID" 2>/dev/null | awk '{s+=$1} END{print s+0}')"
      tab_pid="$(adb -s "$SERIAL" shell pidof "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk '{print $1}' || true)"
      tab_rss=0
      if [[ -n "$tab_pid" ]]; then
        tab_rss="$(adb -s "$SERIAL" shell "cat /proc/$tab_pid/status 2>/dev/null | grep VmRSS" 2>/dev/null | tr -d '\r' | awk '{print $2}' || true)"
        tab_rss="${tab_rss:-0}"
      fi
      printf '%s\t%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "${host_rss:-0}" "${enc_rss:-0}" "${tab_rss:-0}" >> "$out"
      last=$SECONDS
    fi
    if (( SECONDS - start >= SOAK_SECONDS + 240 )); then
      return 1
    fi
    sleep 2
  done
  return 0
}

# ---------------------------------------------------------------------------
# setup-check (with device-free loopback negotiation matrix)
# ---------------------------------------------------------------------------
run_loopback_case() { # name mode_arg device_json expect_json extra_args...
  local name="$1" mode_arg="$2" device_json="$3" expect_json="$4"
  shift 4
  local dir="$RUN_DIR/loopback-$name"
  local rt="$dir/runtime"
  local log="$dir/host.log"
  mkdir -p "$dir"
  local -a cmd=("$HOST_BIN" --runtime-dir "$rt" start --source test-pattern --no-adb \
    --port 0 --encoder x264 --bitrate 400000 --stats-interval 1 --once --seconds 1 \
    --mode "$mode_arg")
  if [[ -n "$mode_arg" && "$mode_arg" != "fixed" ]]; then
    cmd+=(--target-fps "${LOOPBACK_TARGET_FPS:-60}")
  fi
  cmd+=("$@")
  report_command "${cmd[@]}"
  "${cmd[@]}" > "$log" 2>&1 &
  local hp=$!
  local i token port ok=0
  for i in $(seq 1 50); do
    if grep -q '^auth token:' "$log" && grep -q '^listening: 127\.0\.0\.1:' "$log"; then
      ok=1
      break
    fi
    if ! pid_alive "$hp"; then
      break
    fi
    sleep 0.1
  done
  if (( ok == 0 )); then
    fail "loopback_${name}" "host did not become ready; log=$(tr '\n' ' ' < "$log" | head -c 240)"
    kill -INT "$hp" 2>/dev/null || true
    wait "$hp" 2>/dev/null || true
    return 0
  fi
  token="$(sed -n 's/^auth token: //p' "$log" | head -n1)"
  port="$(sed -nE 's/^listening: 127\.0\.0\.1:([0-9]+).*/\1/p' "$log" | head -n1)"
  local result="$dir/client.json"
  python3 "$LOOPBACK" --port "$port" --token "$token" --device-json "$device_json" \
    --ready --drain-frames 4 > "$result" 2> "$dir/client.err" || true
  # Expect either {} or mode_unavailable special error
  local rc=0
  if [[ "${EXPECT_ERROR:-0}" == "1" ]]; then
    # host stays listening after rejected hello; stop it now
    kill -INT "$hp" 2>/dev/null || true
    set +e
    wait "$hp" 2>/dev/null
    rc=$?
    set -e
  else
    set +e
    wait "$hp" 2>/dev/null
    rc=$?
    set -e
  fi
  RESULT_JSON="$(cat "$result" 2>/dev/null || echo '{}')"
  RESULT_LOG="$log"
  RESULT_RC="$rc"
  RESULT_DIR="$dir"
}

check_loopback_stream() { # name expect_w expect_h expect_fps expect_reason
  local name="$1" ew="$2" eh="$3" efps="$4" ereason="$5"
  python3 - "$name" "$ew" "$eh" "$efps" "$ereason" "$RESULT_JSON" "$RESULT_LOG" "$RESULT_RC" <<'PY' | while IFS=$'\t' read -r lvl n d; do record_check "$lvl" "$n" "$d"; done
import json, sys, re
name, ew, eh, efps, ereason, result_json, log, rc = sys.argv[1:9]
try:
    r = json.loads(result_json)
except Exception:
    r = {}
log_text = open(log, errors="replace").read() if __import__("os").path.exists(log) else ""
ok = (
    r.get("ok") is True
    and r.get("width") == int(ew)
    and r.get("height") == int(eh)
    and r.get("fps") == int(efps)
)
col = r.get("color")
if isinstance(col, dict):
    ok = ok and all(col.get(k) == v for k, v in {"primaries": "bt709", "transfer": "bt709", "matrix": "bt709", "range": "tv"}.items())
else:
    ok = False
reason = ""
m = re.search(r"negotiation:.*reason=(\w+)", log_text)
if m:
    reason = m.group(1)
ok = ok and reason == ereason and str(rc) == "0"
print(f"{'PASS' if ok else 'FAIL'}\tloopback_{name}\tw={r.get('width')} h={r.get('height')} fps={r.get('fps')} reason={reason} rc={rc} client={r}")
PY
}

run_setup_check_mode() {
  init_run_dir setup-check
  report "=== Virtual Tablet M3 acceptance: setup-check ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local setup_script="$ROOT_DIR/scripts/setup-host.sh"
  local package_script="$ROOT_DIR/scripts/package.sh"

  if [[ -x "$setup_script" ]]; then
    pass setup_host_script "present and executable: scripts/setup-host.sh"
    local rc=0
    "$setup_script" > "$RUN_DIR/setup-host.log" 2>&1 || rc=$?
    if (( rc == 0 )); then
      pass setup_host_run "scripts/setup-host.sh exit 0: $(tail -n 1 "$RUN_DIR/setup-host.log")"
    else
      fail setup_host_run "scripts/setup-host.sh exit $rc: $(tail -n 3 "$RUN_DIR/setup-host.log" | tr '\n' ' ')"
    fi
    rc=0
    (cd /tmp && "$setup_script") > "$RUN_DIR/setup-host-other-cwd.log" 2>&1 || rc=$?
    if (( rc == 0 )); then
      pass setup_host_other_cwd "runs from /tmp with exit 0"
    else
      fail setup_host_other_cwd "exit $rc from /tmp"
    fi
    rc=0
    "$setup_script" --help > "$RUN_DIR/setup-host-help.txt" 2>&1 || rc=$?
    if (( rc == 0 )) && grep -q 'Exit codes' "$RUN_DIR/setup-host-help.txt"; then
      pass setup_host_help "--help exits 0 and documents check-only exit codes"
    else
      fail setup_host_help "--help exit $rc or missing contract text"
    fi
    local ebin="$RUN_DIR/empty-tools-bin"
    mkdir -p "$ebin"
    local c
    for c in awk sed grep sort head find tail; do
      ln -sf "$(command -v "$c")" "$ebin/$c"
    done
    set +e
    env PATH="$ebin" /bin/bash "$setup_script" > "$RUN_DIR/setup-host-missing.log" 2>&1
    local miss_rc=$?
    set -e
    if (( miss_rc == 1 )) && grep -q 'guidance:' "$RUN_DIR/setup-host-missing.log"; then
      pass setup_host_missing_tool "missing-tool PATH exits 1 with actionable guidance (no sudo/system mutation)"
    else
      fail setup_host_missing_tool "missing-tool PATH exit=$miss_rc; expected 1 with guidance"
    fi
    if grep -vE '^[[:space:]]*(#|guidance([[:space:]]|$))' "$setup_script" | grep -qiE 'sudo |apt(-get)? install|pacman -S|sdkmanager '; then
      fail setup_host_no_system_mutation "script executes/references package/sudo commands outside guidance text"
    else
      pass setup_host_no_system_mutation "check-only helper contains no executed sudo/package mutation commands (guidance text mentions suggested install commands only)"
    fi
  else
    fail setup_host_script "scripts/setup-host.sh missing or not executable"
  fi

  if [[ -x "$package_script" ]]; then
    pass package_script "present and executable: scripts/package.sh"
    "$package_script" --help > "$RUN_DIR/package-help.txt" 2>&1 || true
    if grep -q 'dist/virtualtablet-<version>' "$RUN_DIR/package-help.txt"; then
      pass package_help "package.sh --help documents dist layout and exit codes"
    else
      fail package_help "package.sh --help missing documented layout"
    fi
  else
    fail package_script "scripts/package.sh missing or not executable"
  fi

  for name in status stop record capture; do
    if host_supports_subcommand "$name"; then
      pass "host_subcommand_$name" "vt-host $name available"
    else
      fail "host_subcommand_$name" "vt-host $name missing"
    fi
  done
  if host_start_supports_mode; then pass host_flag_mode "start --mode (auto|native|fixed) available"; else fail host_flag_mode "start --mode missing"; fi
  if host_start_supports_target_fps; then pass host_flag_target_fps "start --target-fps available"; else fail host_flag_target_fps "start --target-fps missing"; fi
  if host_start_supports_max_dims; then pass host_flag_max_dims "start --max-width/--max-height available"; else fail host_flag_max_dims "start --max-width/--max-height missing"; fi
  if host_supports_stats_file; then pass host_flag_stats_file "start --stats-file available"; else fail host_flag_stats_file "start --stats-file missing"; fi
  if host_supports_stats_interval; then pass host_flag_stats_interval "start --stats-interval available"; else fail host_flag_stats_interval "start --stats-interval missing"; fi
  if host_supports_verbose; then pass host_flag_verbose "--verbose available"; else fail host_flag_verbose "--verbose missing"; fi

  # Documentation checks
  if [[ -f "$ROOT_DIR/README.md" ]] \
    && grep -qiE 'clean[- ]checkout' "$ROOT_DIR/README.md" \
    && grep -q 'setup-host.sh' "$ROOT_DIR/README.md" \
    && grep -q 'package.sh' "$ROOT_DIR/README.md" \
    && grep -qiE 'troubleshoot' "$ROOT_DIR/README.md" \
    && grep -qiE 'reboot' "$ROOT_DIR/README.md" \
    && grep -qiE 'landscape-only' "$ROOT_DIR/README.md" \
    && grep -q 'tunnel restored' "$ROOT_DIR/README.md" \
    && grep -q -- '--stats-file' "$ROOT_DIR/README.md"; then
    pass readme_m3_docs "README covers clean checkout/setup, packaging, reboot, troubleshooting, rotation limitation, ADB replug contract, stats"
  else
    fail readme_m3_docs "README missing one or more M3 sections"
  fi
  if [[ -f "$ROOT_DIR/protocol/README.md" ]] \
    && grep -q 'display_mode_width' "$ROOT_DIR/protocol/README.md" \
    && grep -q 'display_mode_height' "$ROOT_DIR/protocol/README.md" \
    && grep -q 'supported_refresh_rates' "$ROOT_DIR/protocol/README.md" \
    && grep -q 'preferred_refresh_rate' "$ROOT_DIR/protocol/README.md"; then
    pass protocol_m3_docs "protocol/README.md documents optional DeviceInfo mode/refresh fields"
  else
    fail protocol_m3_docs "protocol/README.md missing DeviceInfo fields"
  fi
  if grep -q 'display_mode_width' "$ROOT_DIR/host/src/protocol.rs" \
    && grep -q 'displayModeWidth' "$ROOT_DIR/android/app/src/main/java/dev/virtualtablet/MainActivity.kt" \
    && grep -q 'display_mode_width' "$ROOT_DIR/android/app/src/main/java/dev/virtualtablet/stream/StreamSession.kt"; then
    pass protocol_impl_alignment "host and Android both implement DeviceInfo M3 capability fields"
  else
    fail protocol_impl_alignment "host/Android protocol field mismatch"
  fi
  if [[ -n "$CLEAN_CHECKOUT_DIR" ]]; then
    if [[ -d "$CLEAN_CHECKOUT_DIR" && -x "$CLEAN_CHECKOUT_DIR/scripts/setup-host.sh" ]] \
      && [[ ! -e "$CLEAN_CHECKOUT_DIR/target" && ! -e "$CLEAN_CHECKOUT_DIR/android/app/build" && ! -e "$CLEAN_CHECKOUT_DIR/dist" ]]; then
      pass clean_checkout_setup "clean copy verified at $CLEAN_CHECKOUT_DIR (no target/android build/dist; setup-host.sh present)"
      if [[ -f "$RUN_DIR/clean-checkout.log" ]]; then
        pass clean_checkout_setup_log "clean checkout evidence log present: $RUN_DIR/clean-checkout.log"
      fi
    else
      fail clean_checkout_setup "VT_CLEAN_CHECKOUT_DIR=$CLEAN_CHECKOUT_DIR is missing, has build artifacts, or lacks setup-host.sh"
    fi
  else
    warn clean_checkout_setup "VT_CLEAN_CHECKOUT_DIR not supplied; clean-copy build evidence recorded separately by operator"
  fi

  # Invalid argument rejection (no side effects; validation before lock)
  set +e
  "$HOST_BIN" start --source test-pattern --no-adb --mode fixed --width 1921 --height 1200 --fps 60 > "$RUN_DIR/invalid-odd-dims.log" 2>&1
  local bad1=$?
  "$HOST_BIN" start --source test-pattern --no-adb --stats-interval 0 > "$RUN_DIR/invalid-stats-interval.log" 2>&1
  local bad2=$?
  "$HOST_BIN" start --source test-pattern --no-adb --mode native --max-width 1921 > "$RUN_DIR/invalid-cap.log" 2>&1
  local bad3=$?
  set -e
  if (( bad1 != 0 )) && (( bad2 != 0 )) && (( bad3 != 0 )); then
    pass cli_invalid_args "odd fixed width, stats-interval 0, and odd cap rejected nonzero"
  else
    fail cli_invalid_args "invalid argument validation missing (rc=$bad1/$bad2/$bad3)"
  fi

  # Device-free loopback negotiation matrix against the final host binary.
  LOOPBACK_TARGET_FPS=60
  EXPECT_ERROR=0 run_loopback_case "legacy_fallback" "auto" "{}" "" --max-width 160 --max-height 120
  check_loopback_stream "legacy_fallback" 160 120 60 "fallback"
  LOOPBACK_TARGET_FPS=75 run_loopback_case "native_portrait_tie" "native" '{"display_mode_width":120,"display_mode_height":160,"supported_refresh_rates":[60.0,90.0],"preferred_refresh_rate":90.0}' "" --max-width 160 --max-height 120
  check_loopback_stream "native_portrait_tie" 160 120 60 "native"
  LOOPBACK_TARGET_FPS=90 run_loopback_case "auto_target90" "auto" '{"display_mode_width":160,"display_mode_height":120,"supported_refresh_rates":[60.0,90.0],"preferred_refresh_rate":90.0}' "" --max-width 160 --max-height 120
  # auto_target90 encodes 160x120@90 for 1s
  check_loopback_stream "auto_target90" 160 120 90 "native"
  LOOPBACK_TARGET_FPS=60 run_loopback_case "caps" "auto" '{"display_mode_width":160,"display_mode_height":120,"supported_refresh_rates":[60.0,90.0],"preferred_refresh_rate":60.0}' "" --max-width 128 --max-height 96
  check_loopback_stream "caps" 128 96 60 "cap"
  LOOPBACK_TARGET_FPS=60 run_loopback_case "fixed" "fixed" '{"display_mode_width":160,"display_mode_height":120,"supported_refresh_rates":[60.0,90.0],"preferred_refresh_rate":90.0}' "" --width 160 --height 120 --fps 30
  check_loopback_stream "fixed" 160 120 30 "fixed"
  # Native with invalid dimensions returns fatal mode_unavailable, host stays alive
  local ndir="$RUN_DIR/loopback-native_invalid" nlog ndir_rt ndport ntoken npclient
  mkdir -p "$ndir"
  ndir_rt="$ndir/runtime"
  nlog="$ndir/host.log"
  "$HOST_BIN" --runtime-dir "$ndir_rt" start --source test-pattern --no-adb --port 0 --encoder x264 --bitrate 400000 --mode native --target-fps 60 > "$nlog" 2>&1 &
  local nhp=$!
  for i in $(seq 1 50); do
    grep -q '^auth token:' "$nlog" && grep -q '^listening:' "$nlog" && break
    pid_alive "$nhp" || break
    sleep 0.1
  done
  ntoken="$(sed -n 's/^auth token: //p' "$nlog" | head -n1)"
  ndport="$(sed -nE 's/^listening: 127\.0\.0\.1:([0-9]+).*/\1/p' "$nlog" | head -n1)"
  python3 "$LOOPBACK" --port "$ndport" --token "$ntoken" --device-json '{"display_mode_width":0,"display_mode_height":0}' > "$ndir/client.json" 2>/dev/null || true
  kill -INT "$nhp" 2>/dev/null || true
  set +e
  wait "$nhp" 2>/dev/null
  local nrc=$?
  set -e
  if python3 - "$ndir/client.json" "$nlog" "$nrc" <<'PY'
import json, sys
r = json.load(open(sys.argv[1]))
log = open(sys.argv[2], errors="replace").read()
ok = r.get("type") == "error" and r.get("code") == "mode_unavailable" and r.get("fatal") is True and "mode negotiation failed" in log and sys.argv[3] == "0"
raise SystemExit(0 if ok else 1)
PY
  then
    pass loopback_native_invalid "invalid tablet dims -> fatal mode_unavailable, host kept listening and then exited 0 on SIGINT"
  else
    fail loopback_native_invalid "native invalid dims response/log mismatch: client=$(cat "$ndir/client.json")"
  fi

  # Clean checkout operator log capture if present in run dir
  if [[ -f "$RUN_DIR/clean-checkout.log" ]]; then
    if grep -q 'clean-checkout' "$RUN_DIR/clean-checkout.log" && grep -q 'setup-host: ready' "$RUN_DIR/clean-checkout.log"; then
      pass clean_checkout_log "clean-checkout build/setup log shows ready + successful build"
    else
      fail clean_checkout_log "clean-checkout log missing expected markers"
    fi
  fi

  local fin=0
  finish_run "setup-check" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# soak (one-hour native session)
# ---------------------------------------------------------------------------
run_soak_mode() {
  init_run_dir soak
  report "=== Virtual Tablet M3 acceptance: one-hour soak (${SOAK_SECONDS}s, auto/native resolution) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "soak" || aborted=1
  if (( aborted == 1 )); then
    return 1
  fi

  start_logcat "$RUN_DIR/logcat.txt"
  if ! launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 5 \
    --stats-file "$RUN_DIR/host-stats.jsonl" --once --seconds "$SOAK_SECONDS"; then
    fail soak_host_start "host exited immediately (see host.log)"
    finish_run "soak" || true
    return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host.log"; then
    fail soak_host_ready "host did not become ready/listen within 20s: $(tail -n 3 "$RUN_DIR/host.log" 2>/dev/null | tr '\n' ' ')"
    stop_host_sigint 12
    stop_logcat
    finish_run "soak" || true
    return 1
  fi
  if ! wait_stream_started "$RUN_DIR/host.log" 50; then
    fail soak_stream_started "authenticated stream did not start within 50s: $(tail -n 6 "$RUN_DIR/host.log" 2>/dev/null | tr '\n' ' ')"
    stop_host_sigint 12
    stop_logcat
    finish_run "soak" || true
    return 1
  fi
  pass soak_stream_started "authenticated native stream started"
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  HOST_SESSION="$(stream_session_from_log "$RUN_DIR/host.log")"
  OUTPUT_NAME="$(host_output_from_state)"
  report "host_pid=$HOST_PID output=$OUTPUT_NAME port=$HOST_PORT session=$HOST_SESSION"
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  snapshot_reverse "$RUN_DIR/reverse-during.txt"
  if [[ -n "$HOST_PORT" ]] && grep -q "tcp:$HOST_PORT" "$RUN_DIR/reverse-during.txt"; then
    pass soak_tunnel_created "adb reverse tcp:$HOST_PORT created"
  else
    fail soak_tunnel_created "expected tcp:$HOST_PORT in reverse-during (port='$HOST_PORT')"
  fi
  if [[ -n "$OUTPUT_NAME" ]]; then
    start_stimulus animate "$OUTPUT_NAME" soak
  else
    fail stimulus_soak "no virtual output name in state before stimulus"
  fi
  sleep 2
  report "soak running: waiting up to $((SOAK_SECONDS + 240))s for --once session to end"
  if ! record_rss_checkpoints "$RUN_DIR/host.log"; then
    fail soak_timeout "host did not exit within $((SOAK_SECONDS + 240))s"
    stop_host_sigint 12
  else
    set +e
    wait_host_exit 1 1
    set -e
  fi
  # ensure HOST_PID cleared/wait status
  if [[ -n "$HOST_PID" ]]; then
    stop_host_sigint 12
  fi
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass soak_host_exit "host exited 0 after --once session"
  else
    fail soak_host_exit "host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" soak "$RUN_DIR" "$SOAK_SECONDS" 5
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"

  local fin=0
  finish_run "soak" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# rotation (documented landscape-only limitation or real support)
# ---------------------------------------------------------------------------
run_rotation_mode() {
  init_run_dir rotation
  report "=== Virtual Tablet M3 acceptance: rotation ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "rotation" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  start_logcat "$RUN_DIR/logcat.txt"
  if ! launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host-stats.jsonl"; then
    fail rotation_host_start "host exited immediately"
    finish_run "rotation" || true
    return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host.log" || ! wait_stream_started "$RUN_DIR/host.log" 50; then
    fail rotation_stream "stream did not start"
    stop_host_sigint 12
    stop_logcat
    finish_run "rotation" || true
    return 1
  fi
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  HOST_SESSION="$(stream_session_from_log "$RUN_DIR/host.log")"
  OUTPUT_NAME="$(host_output_from_state)"
  start_stimulus animate "$OUTPUT_NAME" rotation
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  report "OPERATOR_PHASE=rotation_ready run_dir=$RUN_DIR output=$OUTPUT_NAME"
  printf '%s\n' "rotate the tablet via Settings/adb user_rotation both directions, verify landscape-only behavior, then touch operator_done" > "$RUN_DIR/operator-instruction.txt"
  : > "$RUN_DIR/rotation-ready"
  local start=$SECONDS
  while [[ ! -e "$RUN_DIR/operator_done" ]]; do
    if ! pid_alive "$HOST_PID"; then
      fail rotation_host_died "host exited during rotation test"
      break
    fi
    if (( SECONDS - start >= OPERATOR_TIMEOUT )); then
      fail rotation_operator_timeout "operator_done marker not created within ${OPERATOR_TIMEOUT}s"
      break
    fi
    sleep 0.5
  done
  sleep 2
  if pid_alive "$HOST_PID"; then
    pass rotation_host_alive "host stayed running through operator rotation actions"
  else
    fail rotation_host_alive "host exited during rotation actions"
  fi
  snapshot_monitors "$RUN_DIR/monitors-before-stop.json"
  stop_host_sigint 12
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass rotation_host_exit "host exit 0"
  else
    fail rotation_host_exit "host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" rotation "$RUN_DIR" "$ROOT_DIR/README.md"
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
  local fin=0
  finish_run "rotation" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# background-sleep
# ---------------------------------------------------------------------------
run_background_sleep_mode() {
  init_run_dir background-sleep
  report "=== Virtual Tablet M3 acceptance: background/sleep ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "background-sleep" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  start_logcat "$RUN_DIR/logcat.txt"
  if ! launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host-stats.jsonl"; then
    fail background_host_start "host exited immediately"
    finish_run "background-sleep" || true
    return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host.log" || ! wait_stream_started "$RUN_DIR/host.log" 50; then
    fail background_stream "stream did not start"
    stop_host_sigint 12
    stop_logcat
    finish_run "background-sleep" || true
    return 1
  fi
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  OUTPUT_NAME="$(host_output_from_state)"
  start_stimulus animate "$OUTPUT_NAME" background
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  report "OPERATOR_PHASE=background_ready run_dir=$RUN_DIR output=$OUTPUT_NAME"
  printf '%s\n' "perform 2 background/foreground cycles (Home + relaunch) and 1 sleep/wake cycle, then touch operator_done" > "$RUN_DIR/operator-instruction.txt"
  : > "$RUN_DIR/background-ready"
  local start=$SECONDS
  while [[ ! -e "$RUN_DIR/operator_done" ]]; do
    if ! pid_alive "$HOST_PID"; then
      fail background_host_died "host exited during background/sleep test"
      break
    fi
    if (( SECONDS - start >= OPERATOR_TIMEOUT )); then
      fail background_operator_timeout "operator_done marker not created within ${OPERATOR_TIMEOUT}s"
      break
    fi
    sleep 0.5
  done
  # allow final foreground reconnect to settle
  local waited=0
  while (( waited < 20 * 5 )); do
    if (( $(stream_count_from_log "$RUN_DIR/host.log") >= 3 )); then
      break
    fi
    pid_alive "$HOST_PID" || break
    sleep 0.2
    waited=$((waited + 1))
  done
  sleep 5
  snapshot_monitors "$RUN_DIR/monitors-before-stop.json"
  if pid_alive "$HOST_PID"; then
    pass background_host_alive "host stayed running across background/sleep cycles"
  else
    fail background_host_alive "host exited during background/sleep test"
  fi
  stop_host_sigint 12
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass background_host_exit "host exit 0"
  else
    fail background_host_exit "host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" background "$RUN_DIR"
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
  local fin=0
  finish_run "background-sleep" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# adb-replug (real operator unplug/replug or fake-adb simulation)
# ---------------------------------------------------------------------------
run_adb_replug_simulated() {
  init_run_dir adb-replug
  report "=== Virtual Tablet M3 acceptance: ADB unplug/replug (simulated fake-adb) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  # No real device/adb side effects in simulation; still check host artifact/processes.
  require_host_binary
  record_apk_artifact
  preflight_processes
  RUNTIME_DIR="$RUN_DIR/fake-runtime"
  mkdir -p "$RUNTIME_DIR"
  echo "runtime_dir=$RUNTIME_DIR" > "$RUN_DIR/state-dir.txt"
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    fail adb_sim_state_clean "fake runtime has pre-existing state"
  else
    pass adb_sim_state_clean "isolated fake runtime clean"
  fi
  local fdir="$RUN_DIR/fake-adb"
  mkdir -p "$fdir"
  printf 'present\n' > "$fdir/device_present"
  printf 'UsbFfs tcp:27100 tcp:27100\n' > "$fdir/reverse"
  cat > "$fdir/fake-adb" <<'SH'
#!/usr/bin/env bash
set -u
DIR="$(cd "$(dirname "$0")" && pwd)"
printf '%s\n' "$*" >> "$DIR/adb-invocations.log"
if [[ "${1:-}" == "devices" ]]; then
  echo "List of devices attached"
  if [[ -f "$DIR/device_present" ]]; then
    echo "XCD1101AC825403908 device product:MagicNotePad_NOEEA model:MNP1095 device:MagicNotePad transport_id:3"
  fi
  exit 0
fi
if [[ "${1:-}" == "-s" && "${2:-}" == "XCD1101AC825403908" ]]; then
  shift 2
  case "${1:-}" in
    reverse)
      case "${2:-}" in
        --list)
          [[ -f "$DIR/reverse" ]] && cat "$DIR/reverse"
          exit 0
          ;;
        --remove)
          if [[ -f "$DIR/reverse" ]]; then
            grep -vxF -- "${3:-}" "$DIR/reverse" > "$DIR/reverse.tmp" || true
            grep -v -- "${3:-}" "$DIR/reverse" > "$DIR/reverse.tmp" || true
            mv "$DIR/reverse.tmp" "$DIR/reverse"
          fi
          exit 0
          ;;
        *)
          if [[ -n "${2:-}" && -n "${3:-}" ]]; then
            printf '%s %s\n' "$2" "$3" >> "$DIR/reverse"
          fi
          exit 0
          ;;
      esac
      ;;
    shell)
      exit 0
      ;;
  esac
fi
exit 0
SH
  chmod 755 "$fdir/fake-adb"
  HOST_PRE_ARGS=(--adb "$fdir/fake-adb")
  if launch_host_bg "$RUN_DIR/host.log" --source test-pattern --device "$SERIAL" --port 0 \
    --mode fixed --width 160 --height 120 --fps 10 --encoder x264 --bitrate 400000 \
    --stats-interval 1; then
    :
  else
    fail adb_sim_host_start "fake-adb host exited immediately"
    finish_run "adb-replug" || true
    return 1
  fi
  if ! wait_log_pattern "$RUN_DIR/host.log" '^listening: 127\.0\.0\.1:' 20; then
    fail adb_sim_host_ready "host not ready"
    stop_host_sigint 12
    finish_run "adb-replug" || true
    return 1
  fi
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  local initial_reverse
  initial_reverse="$(cat "$fdir/reverse" 2>/dev/null || true)"
  if [[ "$initial_reverse" == *"tcp:27100 tcp:27100"* && "$initial_reverse" == *"tcp:$HOST_PORT tcp:$HOST_PORT"* ]]; then
    pass adb_sim_initial_tunnel "fake reverse has protected tcp:27100 and host tcp:$HOST_PORT"
  else
    fail adb_sim_initial_tunnel "fake reverse missing expected mappings: $initial_reverse"
  fi
  # Simulate unplug: device disappears and adb daemon loses reverse mappings.
  rm -f "$fdir/device_present"
  printf 'UsbFfs tcp:27100 tcp:27100\n' > "$fdir/reverse"
  if wait_log_pattern "$RUN_DIR/host.log" '^device lost:' 10; then
    pass adb_sim_device_lost "host logged device lost"
  else
    fail adb_sim_device_lost "host did not log device lost"
  fi
  sleep 1
  # Simulate replug: device returns with only the unrelated protected mapping.
  printf 'present\n' > "$fdir/device_present"
  local ok=0
  for i in $(seq 1 75); do
    if grep -q '^device returned:' "$RUN_DIR/host.log" && grep -q "^tunnel restored: tcp:$HOST_PORT" "$RUN_DIR/host.log" && grep -q '^app relaunched:' "$RUN_DIR/host.log"; then
      ok=1
      break
    fi
    pid_alive "$HOST_PID" || break
    sleep 0.2
  done
  if (( ok == 1 )); then
    pass adb_sim_device_returned_restored_relaunched "host logged device returned + tunnel restored tcp:$HOST_PORT + app relaunched"
  else
    fail adb_sim_device_returned_restored_relaunched "restore markers missing: $(tail -n 6 "$RUN_DIR/host.log" | tr '\n' ' ')"
  fi
  local restored_reverse
  restored_reverse="$(cat "$fdir/reverse" 2>/dev/null || true)"
  if [[ "$restored_reverse" == *"tcp:27100 tcp:27100"* && "$restored_reverse" == *"tcp:$HOST_PORT tcp:$HOST_PORT"* ]]; then
    pass adb_sim_reverse_exact_restore "fake reverse restored exact tcp:$HOST_PORT; protected tcp:27100 preserved"
  else
    fail adb_sim_reverse_exact_restore "fake reverse after restore: $restored_reverse"
  fi
  if grep -q -- "--remove""-all" "$fdir/adb-invocations.log"; then
    fail adb_sim_no_broad_removal "fake adb log contains forbidden broad mapping removal"
  else
    pass adb_sim_no_broad_removal "fake adb invocations contain no broad mapping removal"
  fi
  stop_host_sigint 12
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass adb_sim_host_exit "host exit 0"
  else
    fail adb_sim_host_exit "host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  local after_reverse
  after_reverse="$(cat "$fdir/reverse" 2>/dev/null || true)"
  if [[ "$after_reverse" == *"tcp:27100 tcp:27100"* && "$after_reverse" != *"tcp:$HOST_PORT"* ]]; then
    pass adb_sim_cleanup "host cleanup removed own tcp:$HOST_PORT; protected tcp:27100 preserved"
  else
    fail adb_sim_cleanup "fake reverse after stop: $after_reverse"
  fi
  if [[ ! -e "$RUNTIME_DIR/state.json" ]]; then
    pass adb_sim_state_removed "fake runtime state.json removed"
  else
    fail adb_sim_state_removed "fake runtime state.json left behind"
  fi
  cp "$fdir/adb-invocations.log" "$RUN_DIR/adb-invocations.log" 2>/dev/null || true
  cp "$fdir/reverse" "$RUN_DIR/fake-reverse-after.txt" 2>/dev/null || true
  # Provide reverse-before/after to generic analyzer safely from fake files (baseline only protected)
  printf 'UsbFfs tcp:27100 tcp:27100\n' > "$RUN_DIR/reverse-before.txt"
  cp "$RUN_DIR/fake-reverse-after.txt" "$RUN_DIR/reverse-after.txt" 2>/dev/null || true
  run_analyzer python3 "$ANALYZER" adb-replug "$RUN_DIR" fake
  HOST_PRE_ARGS=()
  local fin=0
  finish_run "adb-replug" || fin=$?
  return "$fin"
}

run_adb_replug_mode() {
  if [[ "$SIMULATE_ADB_UNPLUG" == "1" ]]; then
    run_adb_replug_simulated
    return $?
  fi
  init_run_dir adb-replug
  report "=== Virtual Tablet M3 acceptance: ADB unplug/replug (real device, operator unplug/replug) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "adb-replug" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  start_logcat "$RUN_DIR/logcat.txt"
  if ! launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host-stats.jsonl"; then
    fail adb_replug_host_start "host exited immediately"
    finish_run "adb-replug" || true
    return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host.log" || ! wait_stream_started "$RUN_DIR/host.log" 50; then
    fail adb_replug_stream "stream did not start"
    stop_host_sigint 12
    stop_logcat
    finish_run "adb-replug" || true
    return 1
  fi
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  OUTPUT_NAME="$(host_output_from_state)"
  start_stimulus animate "$OUTPUT_NAME" adb
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  report "OPERATOR_PHASE=adb_replug_ready run_dir=$RUN_DIR output=$OUTPUT_NAME port=$HOST_PORT"
  printf '%s\n' "unplug USB-C during streaming, wait ~5s, replug, let host restore tunnel/relaunch/reconnect, then touch operator_done" > "$RUN_DIR/operator-instruction.txt"
  : > "$RUN_DIR/adb-replug-ready"
  if ! wait_log_pattern "$RUN_DIR/host.log" '^device lost:' "$OPERATOR_TIMEOUT"; then
    fail adb_replug_device_lost "host did not log device lost within ${OPERATOR_TIMEOUT}s (operator unplug?)"
    stop_host_sigint 12
    stop_logcat
    finish_run "adb-replug" || true
    return 1
  fi
  pass adb_replug_device_lost "host logged device lost"
  if ! wait_log_pattern "$RUN_DIR/host.log" '^device returned:' 45; then
    fail adb_replug_device_returned "host did not log device returned after replug"
  else
    pass adb_replug_device_returned "host logged device returned"
  fi
  local waited=0 recon=0
  while (( waited < 30 * 5 )); do
    if grep -q '^tunnel restored:' "$RUN_DIR/host.log" && grep -q '^app relaunched:' "$RUN_DIR/host.log" && (( $(stream_count_from_log "$RUN_DIR/host.log") >= 2 )); then
      recon=1
      break
    fi
    pid_alive "$HOST_PID" || break
    sleep 0.2
    waited=$((waited + 1))
  done
  if (( recon == 1 )); then
    pass adb_replug_recovery "host logged tunnel restored + app relaunched and new stream session within 30s"
  else
    fail adb_replug_recovery "recovery markers missing: $(tail -n 8 "$RUN_DIR/host.log" | tr '\n' ' ')"
  fi
  snapshot_reverse "$RUN_DIR/reverse-after-replug.txt"
  if [[ -s "$RUN_DIR/reverse-after-replug.txt" ]] && grep -q "tcp:$HOST_PORT" "$RUN_DIR/reverse-after-replug.txt" && grep -q "tcp:$PROTECTED_PORT" "$RUN_DIR/reverse-after-replug.txt"; then
    pass adb_replug_tunnel_present "restored tcp:$HOST_PORT present; protected tcp:$PROTECTED_PORT present"
  else
    fail adb_replug_tunnel_present "reverse after replug: $(cat "$RUN_DIR/reverse-after-replug.txt" 2>/dev/null | tr '\n' ' ')"
  fi
  # post-replug stability >=60s
  report "post-replug stability: waiting 60s"
  local stable_start=$SECONDS
  while (( SECONDS - stable_start < 60 )); do
    pid_alive "$HOST_PID" || break
    sleep 2
  done
  if pid_alive "$HOST_PID"; then
    pass adb_replug_stability_window "host alive through 60s post-replug stability window"
  else
    fail adb_replug_stability_window "host exited during post-replug stability"
  fi
  snapshot_monitors "$RUN_DIR/monitors-before-stop.json"
  snapshot_reverse "$RUN_DIR/reverse-before-stop.txt"
  stop_host_sigint 12
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass adb_replug_host_exit "host exit 0"
  else
    fail adb_replug_host_exit "host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" adb-replug "$RUN_DIR" real
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
  local fin=0
  finish_run "adb-replug" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# host-restart
# ---------------------------------------------------------------------------
run_host_restart_mode() {
  init_run_dir host-restart
  report "=== Virtual Tablet M3 acceptance: host restart recovery ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "host-restart" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  start_logcat "$RUN_DIR/logcat.txt"

  # --- Host 1: SIGKILL stale recovery via next start ---
  if ! launch_host_bg "$RUN_DIR/host1.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host1-stats.jsonl"; then
    fail host1_start "host1 exited immediately"
    stop_logcat; finish_run "host-restart" || true; return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host1.log" || ! wait_stream_started "$RUN_DIR/host1.log" 50; then
    fail host1_stream "host1 stream did not start"
    stop_host_sigint 12; stop_logcat; finish_run "host-restart" || true; return 1
  fi
  local out1 port1 sess1
  port1="$(host_port_from_log "$RUN_DIR/host1.log")"
  sess1="$(stream_session_from_log "$RUN_DIR/host1.log")"
  out1="$(host_output_from_state)"
  start_stimulus animate "$out1" host1
  sleep 3
  snapshot_monitors "$RUN_DIR/monitors-during1.json"
  snapshot_reverse "$RUN_DIR/reverse-during1.txt"
  # SIGKILL own host PID only
  if kill_own_host_sigkill; then
    pass host1_sigkill "SIGKILL sent to own host1 pid (rc=$HOST_EXIT_RC)"
  else
    fail host1_sigkill "could not SIGKILL own host1 pid"
  fi
  stop_stimulus
  # leave 1s for orphaned encoder child to notice broken pipe
  sleep 2
  snapshot_processes "$RUN_DIR/processes-after-kill.txt"
  snapshot_monitors "$RUN_DIR/monitors-after-kill.json"
  snapshot_reverse "$RUN_DIR/reverse-after-kill.txt"
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    pass host1_state_remains "state.json remains after SIGKILL"
    cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-after-kill.json"
    if grep -q "\"output\": \"$out1\"" "$RUN_DIR/state-after-kill.json"; then
      pass host1_state_output "state still records old output $out1"
    else
      fail host1_state_output "state missing old output"
    fi
  else
    fail host1_state_remains "state.json disappeared after SIGKILL"
  fi
  if python3 - "$RUN_DIR/monitors-after-kill.json" "$out1" <<'PY'
import json, sys
mons = json.load(open(sys.argv[1]))
raise SystemExit(0 if any(m.get("name") == sys.argv[2] for m in mons) else 1)
PY
  then
    pass host1_output_remains "old output $out1 remains after SIGKILL (expected before recovery)"
  else
    fail host1_output_remains "old output $out1 unexpectedly absent"
  fi
  if grep -q "tcp:$port1" "$RUN_DIR/reverse-after-kill.txt"; then
    pass host1_tunnel_remains "old tunnel tcp:$port1 remains after SIGKILL (expected before recovery)"
  else
    fail host1_tunnel_remains "old tunnel tcp:$port1 absent after SIGKILL"
  fi
  cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-before-status.json" 2>/dev/null || true
  set +e
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" status > "$RUN_DIR/status-stale.txt" 2>&1
  local st_rc=$?
  set -e
  echo "$st_rc" > "$RUN_DIR/status-stale.rc"
  if cmp -s "$RUN_DIR/state-before-status.json" "$RUNTIME_DIR/state.json"; then
    pass host1_status_no_mutation "status exited $st_rc without mutating state.json"
  else
    fail host1_status_no_mutation "status mutated state.json"
  fi
  assert_app_alive

  # START recovery: same runtime dir
  if ! launch_host_bg "$RUN_DIR/host2.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host2-stats.jsonl"; then
    fail host2_start "host2 exited immediately: $(tail -n 3 "$RUN_DIR/host2.log" 2>/dev/null | tr '\n' ' ')"
  else
    if ! wait_host_ready "$RUN_DIR/host2.log" || ! wait_stream_started "$RUN_DIR/host2.log" 50; then
      fail host2_stream "host2 did not recover stream: $(tail -n 6 "$RUN_DIR/host2.log" 2>/dev/null | tr '\n' ' ')"
    else
      local port2 sess2 out2
      port2="$(host_port_from_log "$RUN_DIR/host2.log")"
      sess2="$(stream_session_from_log "$RUN_DIR/host2.log")"
      out2="$(host_output_from_state)"
      pass host2_recovery "host2 recovered: output=$out2 port=$port2 session=$sess2 (old output=$out1 port=$port1 session=$sess1)"
      if [[ "$sess2" != "$sess1" && "$port2" != "$port1" && "$out2" != "$out1" ]]; then
        pass host2_new_identity "new session/port/output differ from killed host1"
      else
        fail host2_new_identity "identity did not change: out=$out2 port=$port2 sess=$sess2"
      fi
      start_stimulus animate "$out2" host2
      sleep 6
      snapshot_monitors "$RUN_DIR/monitors-during2.json"
      snapshot_reverse "$RUN_DIR/reverse-during2.txt"
      if python3 - "$RUN_DIR/monitors-during2.json" "$out1" "$out2" <<'PY'
import json, sys
mons = json.load(open(sys.argv[1]))
names = {m.get("name") for m in mons}
raise SystemExit(0 if sys.argv[2] not in names and sys.argv[3] in names else 1)
PY
      then
        pass host2_output_replaced "old output $out1 gone, new output $out2 present"
      else
        fail host2_output_replaced "output replacement wrong; monitors=$(python3 -c 'import json,sys; print([m.get("name") for m in json.load(open(sys.argv[1]))])' "$RUN_DIR/monitors-during2.json")"
      fi
      if grep -q "tcp:$PROTECTED_PORT" "$RUN_DIR/reverse-during2.txt" && ! grep -q "tcp:$port1" "$RUN_DIR/reverse-during2.txt" && grep -q "tcp:$port2" "$RUN_DIR/reverse-during2.txt"; then
        pass host2_tunnel_replaced "old tcp:$port1 gone, new tcp:$port2 present, protected tcp:$PROTECTED_PORT intact"
      else
        fail host2_tunnel_replaced "reverse during host2: $(cat "$RUN_DIR/reverse-during2.txt" | tr '\n' ' ')"
      fi
      stop_host_sigint 12
      stop_stimulus
      if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
        pass host2_exit "host2 exit 0"
      else
        fail host2_exit "host2 exit rc=${HOST_EXIT_RC:-unknown}"
      fi
    fi
  fi
  # --- Host 3: SIGKILL -> stop recovery ---
  stop_stimulus
  if [[ -z "$HOST_PID" ]]; then
    if launch_host_bg "$RUN_DIR/host3.log" --source hyprland --device "$SERIAL" --port 0 \
      --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host3-stats.jsonl"; then
      if wait_host_ready "$RUN_DIR/host3.log" && wait_stream_started "$RUN_DIR/host3.log" 50; then
        local out3 port3
        out3="$(host_output_from_state)"
        port3="$(host_port_from_log "$RUN_DIR/host3.log")"
        pass host3_start "host3 streaming output=$out3 port=$port3"
        kill_own_host_sigkill || true
        sleep 1
        set +e
        "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-stale.txt" 2>&1
        local stop_rc=$?
        set -e
        echo "$stop_rc" > "$RUN_DIR/stop-stale.rc"
        if [[ "$stop_rc" == "0" ]]; then pass host3_stop_recovery "stop after SIGKILL exited 0"; else fail host3_stop_recovery "stop rc=$stop_rc"; fi
        snapshot_monitors "$RUN_DIR/monitors-after-stop3.json"
        snapshot_reverse "$RUN_DIR/reverse-after-stop3.txt"
        set +e
        "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-idempotent.txt" 2>&1
        local stop2_rc=$?
        set -e
        if [[ "$stop2_rc" == "0" ]] && grep -q 'stop: stopped' "$RUN_DIR/stop-idempotent.txt"; then
          pass host3_stop_idempotent "second stop exited 0 and reported stopped"
        else
          fail host3_stop_idempotent "second stop rc=$stop2_rc: $(cat "$RUN_DIR/stop-idempotent.txt" | tr '\n' ' ')"
        fi
      else
        fail host3_start "host3 did not reach stream: $(tail -n 4 "$RUN_DIR/host3.log" 2>/dev/null | tr '\n' ' ')"
        stop_host_sigint 12
      fi
    else
      fail host3_start "host3 exited immediately"
    fi
  else
    fail host3_start "host2 still running, skipping host3"
  fi
  # --- Host 4/5: normal SIGINT cleanup + restart ---
  local n=4
  for n in 4 5; do
    if launch_host_bg "$RUN_DIR/host$n.log" --source hyprland --device "$SERIAL" --port 0 \
      --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host$n-stats.jsonl"; then
      if wait_host_ready "$RUN_DIR/host$n.log" && wait_stream_started "$RUN_DIR/host$n.log" 50; then
        pass "host${n}_stream" "host$n stream started in normal restart cycle"
      else
        fail "host${n}_stream" "host$n did not stream"
      fi
      stop_host_sigint 12
      if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
        pass "host${n}_exit" "host$n SIGINT exit 0"
      else
        fail "host${n}_exit" "host$n exit rc=${HOST_EXIT_RC:-unknown}"
      fi
    else
      fail "host${n}_start" "host$n exited immediately"
    fi
  done
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" host-restart "$RUN_DIR"
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
  local fin=0
  finish_run "host-restart" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# color-check
# ---------------------------------------------------------------------------
run_record_synthetic() { # tag encoder expected_seconds
  local tag="$1" enc="$2" secs="$3"
  local out="$RUN_DIR/record-$tag.h264" log="$RUN_DIR/record-$tag.log" probe="$RUN_DIR/ffprobe-$tag.txt" perr="$RUN_DIR/ffprobe-$tag.err"
  local -a cmd=("$HOST_BIN" record --encoder "$enc" --out "$out" --seconds "$secs")
  report_command "${cmd[@]}"
  local rc=0
  set +e
  timeout --signal=INT --kill-after=10 "$((secs + 60))" "${cmd[@]}" > "$log" 2>&1
  rc=$?
  set -e
  if [[ $rc -eq 0 ]]; then pass "record_${tag}_exit" "exit 0"; else fail "record_${tag}_exit" "exit $rc"; fi
  if [[ -s "$out" ]]; then pass "record_${tag}_file" "size=$(stat -c %s "$out") bytes"; else fail "record_${tag}_file" "missing $out"; return 0; fi
  local frc=0
  set +e
  ffprobe -v error -select_streams v:0 -count_frames \
    -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
    -of default=nw=1 "$out" > "$probe" 2> "$perr"
  frc=$?
  set -e
  if [[ $frc -eq 0 ]]; then pass "record_${tag}_ffprobe" "ffprobe exit 0"; else fail "record_${tag}_ffprobe" "ffprobe exit $frc: $(tr '\n' ' ' < "$perr")"; fi
  local codec profile width height pixfmt nframes crange cspace ctrans cprim
  codec="$(get_metric "$probe" codec_name || true)"; profile="$(get_metric "$probe" profile || true)"
  width="$(get_metric "$probe" width || true)"; height="$(get_metric "$probe" height || true)"
  pixfmt="$(get_metric "$probe" pix_fmt || true)"; nframes="$(get_metric "$probe" nb_read_frames || true)"
  crange="$(get_metric "$probe" color_range || true)"; cspace="$(get_metric "$probe" color_space || true)"
  ctrans="$(get_metric "$probe" color_transfer || true)"; cprim="$(get_metric "$probe" color_primaries || true)"
  report "ffprobe [$tag]: codec=${codec:-?} profile=${profile:-?} size=${width:-?}x${height:-?} pix_fmt=${pixfmt:-?} frames=${nframes:-?} color_range=${crange:-?} space=${cspace:-?} transfer=${ctrans:-?} primaries=${cprim:-?}"
  if [[ "$codec" == "h264" && "${profile,,}" == *main* && "$pixfmt" == "yuv420p" && "$crange" == "tv" && "$cspace" == "bt709" && "$ctrans" == "bt709" && "$cprim" == "bt709" ]]; then
    pass "record_${tag}_bitstream" "h264 Main yuv420p color=tv/bt709/bt709/bt709"
  else
    fail "record_${tag}_bitstream" "codec=$codec profile=$profile pix=$pixfmt color=$crange/$cspace/$ctrans/$cprim"
  fi
  local expected lo hi
  expected=$((secs * 60))
  lo=$((expected - expected * 5 / 100 - 2))
  hi=$((expected + expected * 5 / 100 + 2))
  if [[ "$nframes" =~ ^[0-9]+$ ]] && (( nframes >= lo && nframes <= hi )); then
    pass "record_${tag}_frames" "nb_read_frames=$nframes expected $lo..$hi for ${secs}s@60"
  else
    fail "record_${tag}_frames" "nb_read_frames=${nframes:-?} expected $lo..$hi"
  fi
  if grep -inE '(^|[^a-zA-Z])error:|panicked|failed to |session ended with error' "$log" > "$RUN_DIR/record-${tag}-errors.txt" 2>/dev/null; then
    fail "record_${tag}_log_clean" "$(wc -l < "$RUN_DIR/record-${tag}-errors.txt") error-like line(s)"
  else
    : > "$RUN_DIR/record-${tag}-errors.txt"
    pass "record_${tag}_log_clean" "no error-like lines"
  fi
}

run_record_live() { # tag encoder
  local tag="$1" enc="$2"
  local out="$RUN_DIR/record-live-$tag.h264" log="$RUN_DIR/record-live-$tag.log"
  local probe="$RUN_DIR/ffprobe-live-$tag.txt" perr="$RUN_DIR/ffprobe-live-$tag.err"
  local -a cmd=("$HOST_BIN" record --source hyprland --width 1920 --height 1200 --fps 60 \
    --encoder "$enc" --out "$out" --seconds "$COLOR_SECONDS")
  report_command "${cmd[@]}"
  set +e
  timeout --signal=INT --kill-after=10 "$((COLOR_SECONDS + 40))" "${cmd[@]}" > "$log" 2>&1 &
  local rp=$!
  set -e
  local out_name="" i
  for i in $(seq 1 80); do
    out_name="$(sed -n 's/^output created: //p' "$log" | head -n1 || true)"
    [[ -n "$out_name" ]] && break
    pid_alive "$rp" || break
    sleep 0.1
  done
  if [[ -n "$out_name" ]]; then
    sleep 0.8
    start_stimulus chart "$out_name" "record-$tag"
  fi
  set +e
  wait "$rp"
  local rc=$?
  set -e
  stop_stimulus
  if [[ $rc -eq 0 ]]; then pass "record_live_${tag}_exit" "exit 0"; else fail "record_live_${tag}_exit" "exit $rc log=$(tail -n 2 "$log" | tr '\n' ' ')"; fi
  if [[ -s "$out" ]]; then pass "record_live_${tag}_file" "size=$(stat -c %s "$out") bytes"; else fail "record_live_${tag}_file" "missing $out"; return 0; fi
  local frc=0
  set +e
  ffprobe -v error -select_streams v:0 -count_frames \
    -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
    -of default=nw=1 "$out" > "$probe" 2> "$perr"
  frc=$?
  set -e
  if [[ $frc -eq 0 ]]; then pass "record_live_${tag}_ffprobe" "ffprobe exit 0"; else fail "record_live_${tag}_ffprobe" "ffprobe exit $frc"; fi
  local codec profile width height pixfmt nframes crange cspace ctrans cprim
  codec="$(get_metric "$probe" codec_name || true)"; profile="$(get_metric "$probe" profile || true)"
  width="$(get_metric "$probe" width || true)"; height="$(get_metric "$probe" height || true)"
  pixfmt="$(get_metric "$probe" pix_fmt || true)"; nframes="$(get_metric "$probe" nb_read_frames || true)"
  crange="$(get_metric "$probe" color_range || true)"; cspace="$(get_metric "$probe" color_space || true)"
  ctrans="$(get_metric "$probe" color_transfer || true)"; cprim="$(get_metric "$probe" color_primaries || true)"
  report "ffprobe [live-$tag]: codec=${codec:-?} profile=${profile:-?} size=${width:-?}x${height:-?} pix_fmt=${pixfmt:-?} frames=${nframes:-?} color_range=${crange:-?} space=${cspace:-?} transfer=${ctrans:-?} primaries=${cprim:-?}"
  if [[ "$codec" == "h264" && "${profile,,}" == *main* && "$width" == "1920" && "$height" == "1200" && "$pixfmt" == "yuv420p" && "$crange" == "tv" && "$cspace" == "bt709" && "$ctrans" == "bt709" && "$cprim" == "bt709" ]]; then
    pass "record_live_${tag}_bitstream" "h264 Main 1920x1200 yuv420p color=tv/bt709/bt709/bt709"
  else
    fail "record_live_${tag}_bitstream" "codec=$codec profile=$profile size=${width}x${height} pix=$pixfmt color=$crange/$cspace/$ctrans/$cprim"
  fi
  if [[ "$nframes" =~ ^[0-9]+$ ]]; then
    local nominal=$((COLOR_SECONDS * 60))
    if (( nframes >= nominal * 90 / 100 )); then
      pass "record_live_${tag}_frames" "nb_read_frames=$nframes (nominal $nominal for ${COLOR_SECONDS}s@60)"
    else
      warn "record_live_${tag}_frames" "nb_read_frames=$nframes below 90% of nominal $nominal (startup/chart delay; recorded)"
    fi
  else
    fail "record_live_${tag}_frames" "missing frame count"
  fi
  if grep -inE '(^|[^a-zA-Z])error:|panicked|failed to |session ended with error' "$log" > "$RUN_DIR/record-live-${tag}-errors.txt" 2>/dev/null; then
    fail "record_live_${tag}_log_clean" "$(wc -l < "$RUN_DIR/record-live-${tag}-errors.txt") error-like line(s)"
  else
    pass "record_live_${tag}_log_clean" "no error-like lines"
  fi
  if [[ -n "$out_name" ]] && grep -q "^cleanup: removing output $out_name" "$log" && grep -q '^cleanup complete' "$log"; then
    pass "record_live_${tag}_temp_cleanup" "temporary output $out_name removed; cleanup complete"
  else
    fail "record_live_${tag}_temp_cleanup" "cleanup marker missing or wrong output (out_name='$out_name')"
  fi
  if ! grep -q 'attaching to existing output' "$log"; then
    pass "record_live_${tag}_no_attach" "temporary-output mode (no attach)"
  else
    fail "record_live_${tag}_no_attach" "unexpected attach log in temporary-output record"
  fi
}

run_color_check_mode() {
  init_run_dir color-check
  report "=== Virtual Tablet M3 acceptance: color-check ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  mode_preflight_common
  local aborted=0
  preflight_abort_if_failed "color-check" || aborted=1
  if (( aborted == 1 )); then return 1; fi
  report "color ffprobe/stream seconds=$COLOR_SECONDS"
  # Ensure no other temp outputs from synthetic record exist before baseline already captured.
  run_record_synthetic "x264" "x264" "$COLOR_SECONDS"
  run_record_synthetic "vaapi" "vaapi" "$COLOR_SECONDS"
  snapshot_monitors "$RUN_DIR/monitors-after-synthetic.json"
  if python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-after-synthetic.json" <<'PY'
import json, sys
def ks(p): return {m["name"] for m in json.load(open(p))}
raise SystemExit(0 if ks(sys.argv[1]) == ks(sys.argv[2]) else 1)
PY
  then
    pass synthetic_records_no_output_leak "monitor set unchanged after synthetic records"
  else
    fail synthetic_records_no_output_leak "extra output after synthetic records"
  fi
  run_record_live "x264" "x264"
  run_record_live "vaapi" "vaapi"
  snapshot_monitors "$RUN_DIR/monitors-after-live-records.json"
  if python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-after-live-records.json" <<'PY'
import json, sys
def ks(p): return {m["name"] for m in json.load(open(p))}
raise SystemExit(0 if ks(sys.argv[1]) == ks(sys.argv[2]) else 1)
PY
  then
    pass live_records_no_output_leak "monitor set unchanged after live records (temporary outputs cleaned)"
  else
    fail live_records_no_output_leak "extra output after live records"
  fi

  # Live stream with full SMPTE chart for color markers, decoder metadata and visual comparison.
  start_logcat "$RUN_DIR/logcat.txt"
  local live_secs=$((COLOR_SECONDS + 20))
  if ! launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
    --mode auto --target-fps 60 --stats-interval 1 \
    --stats-file "$RUN_DIR/host-stats.jsonl" --once --seconds "$live_secs"; then
    fail color_stream_host_start "host exited immediately"
    stop_logcat; finish_run "color-check" || true; return 1
  fi
  if ! wait_host_ready "$RUN_DIR/host.log" || ! wait_stream_started "$RUN_DIR/host.log" 50; then
    fail color_stream_start "live color stream did not start"
    stop_host_sigint 12; stop_logcat; finish_run "color-check" || true; return 1
  fi
  HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
  OUTPUT_NAME="$(host_output_from_state)"
  start_stimulus chart "$OUTPUT_NAME" color
  sleep 3
  # Read-only attach capture of the output; never creates/removes the output.
  report_command "$HOST_BIN" capture --output "$OUTPUT_NAME" --frames 2 --out-dir "$RUN_DIR/frames" --no-cursor
  "$HOST_BIN" capture --output "$OUTPUT_NAME" --frames 2 --out-dir "$RUN_DIR/frames" --no-cursor > "$RUN_DIR/capture.log" 2>&1 || true
  if [[ -s "$RUN_DIR/frames/frame-0000.ppm" ]]; then
    pass color_capture_ppm "captured PPM frame-0000.ppm ($(stat -c %s "$RUN_DIR/frames/frame-0000.ppm") bytes)"
  else
    fail color_capture_ppm "no PPM captured: $(tail -n 2 "$RUN_DIR/capture.log" | tr '\n' ' ')"
  fi
  adb -s "$SERIAL" exec-out screencap -p > "$RUN_DIR/tablet-chart.png" 2> "$RUN_DIR/screencap.err" || true
  if [[ -s "$RUN_DIR/tablet-chart.png" ]]; then
    pass color_tablet_screencap "adb screencap captured ($(stat -c %s "$RUN_DIR/tablet-chart.png") bytes)"
  else
    fail color_tablet_screencap "screencap failed: $(cat "$RUN_DIR/screencap.err" 2>/dev/null | tr '\n' ' ')"
  fi
  # Let the static chart stream run at least 10s total; host --once exits at live_secs.
  report "color static chart stream running for $live_secs s"
  wait_host_exit "$((live_secs + 90))" 2 || stop_host_sigint 12
  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
    pass color_stream_host_exit "live color stream host exit 0"
  else
    fail color_stream_host_exit "live color stream host exit rc=${HOST_EXIT_RC:-unknown}"
  fi
  stop_stimulus
  stop_logcat
  collect_common_post_run after
  assert_app_alive
  artifact_hashes_unchanged
  run_analyzer python3 "$ANALYZER" color-logs "$RUN_DIR"
  run_analyzer python3 "$ANALYZER" color-static "$RUN_DIR"
  if [[ -s "$RUN_DIR/tablet-chart.png" && -s "$RUN_DIR/frames/frame-0000.ppm" ]]; then
    ffmpeg -v error -i "$RUN_DIR/tablet-chart.png" -f rawvideo -pix_fmt rgb24 "$RUN_DIR/tablet-chart.rgb" > "$RUN_DIR/ffmpeg-png.log" 2>&1 || true
    run_analyzer python3 "$ANALYZER" visual "$RUN_DIR" "$RUN_DIR/frames/frame-0000.ppm" "$RUN_DIR/tablet-chart.rgb" 1920 1200
  else
    warn visual_comparison "capture or screencap missing; visual comparison not performed"
  fi
  run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
  local fin=0
  finish_run "color-check" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# package-check
# ---------------------------------------------------------------------------
run_package_check_mode() {
  init_run_dir package-check
  report "=== Virtual Tablet M3 acceptance: package-check ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  require_host_binary
  record_apk_artifact
  preflight_processes
  preflight_state_clean
  preflight_hyprland_readonly
  preflight_device_readonly
  local package_script="$ROOT_DIR/scripts/package.sh"
  if [[ -x "$package_script" ]]; then
    pass package_script "scripts/package.sh executable"
  else
    fail package_script "scripts/package.sh missing or not executable"
  fi
  local dist_dir=""
  if [[ -d "$DIST_ROOT" ]]; then
    dist_dir="$(find "$DIST_ROOT" -maxdepth 1 -mindepth 1 -type d -name 'virtualtablet-*' 2>/dev/null | sort | tail -n 1 || true)"
  fi
  if [[ -z "$dist_dir" || ! -d "$dist_dir" ]]; then
    fail package_dist_present "no dist/virtualtablet-<version>/ under $DIST_ROOT (run scripts/package.sh pre-step)"
    finish_run "package-check" || true
    return 1
  fi
  pass package_dist_present "found $(basename "$dist_dir")"
  run_analyzer python3 "$ANALYZER" package "$RUN_DIR" "$dist_dir" "$EXPECTED_VERSION" "$HOST_SHA256" "$APK_SHA256"
  local dist_host="$dist_dir/vt-host"
  local dist_apk="$dist_dir/virtualtablet.apk"
  if [[ -x "$dist_host" ]]; then
    local dv
    dv="$("$dist_host" --version 2>&1 || true)"
    if [[ "$dv" == *"$EXPECTED_VERSION"* ]]; then
      pass package_dist_version "dist vt-host --version: $dv"
    else
      fail package_dist_version "dist vt-host version '$dv' != $EXPECTED_VERSION"
    fi
    report_command "$dist_host" record --encoder x264 --width 320 --height 240 --fps 30 --bitrate 500000 --seconds 2 --out "$RUN_DIR/dist-record.h264"
    set +e
    "$dist_host" record --encoder x264 --width 320 --height 240 --fps 30 --bitrate 500000 --seconds 2 --out "$RUN_DIR/dist-record.h264" > "$RUN_DIR/dist-record.log" 2>&1
    local drc=$?
    set -e
    if [[ $drc -eq 0 && -s "$RUN_DIR/dist-record.h264" ]]; then
      pass package_dist_record_smoke "dist vt-host record exit 0 ($(stat -c %s "$RUN_DIR/dist-record.h264") bytes)"
    else
      fail package_dist_record_smoke "dist vt-host record exit $drc: $(tail -n 2 "$RUN_DIR/dist-record.log" | tr '\n' ' ')"
    fi
    set +e
    ffprobe -v error -select_streams v:0 -count_frames \
      -show_entries stream=codec_name,profile,width,height,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
      -of default=nw=1 "$RUN_DIR/dist-record.h264" > "$RUN_DIR/ffprobe-dist-record.txt" 2>&1
    set -e
    if grep -q 'codec_name=h264' "$RUN_DIR/ffprobe-dist-record.txt" && grep -q 'color_range=tv' "$RUN_DIR/ffprobe-dist-record.txt" && grep -q 'color_space=bt709' "$RUN_DIR/ffprobe-dist-record.txt"; then
      pass package_dist_record_color "dist record ffprobe h264 tv/bt709"
    else
      fail package_dist_record_color "dist record ffprobe mismatch: $(tr '\n' ' ' < "$RUN_DIR/ffprobe-dist-record.txt")"
    fi
  else
    fail package_dist_host "dist vt-host missing/not executable"
  fi
  if [[ -f "$dist_apk" ]]; then
    local dist_apk_hash dev_hash
    dist_apk_hash="$(sha256sum "$dist_apk" | awk '{print $1}')"
    dev_hash=""
    local pm_path apk_on_device
    pm_path="$(adb -s "$SERIAL" shell pm path "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk '/^package:/{print; exit}' || true)"
    if [[ "$pm_path" == package:* ]]; then
      apk_on_device="${pm_path#package:}"
      dev_hash="$(adb -s "$SERIAL" shell sha256sum "$apk_on_device" 2>/dev/null | tr -d '\r' | awk '{print $1}' || true)"
    fi
    if [[ -n "$dev_hash" && "$dev_hash" == "$dist_apk_hash" ]]; then
      pass package_dist_apk_installed "device base.apk sha256 matches dist APK ($dist_apk_hash)"
    else
      fail package_dist_apk_installed "device base.apk=$dev_hash != dist APK=$dist_apk_hash (install dist APK pre-step)"
    fi
  else
    fail package_dist_apk "dist APK missing"
  fi
  # Dist host live stream smoke against tablet (native auto mode, 20s)
  if [[ -x "$dist_host" ]]; then
    local orig_host="$HOST_BIN" orig_host_hash="$HOST_SHA256"
    HOST_BIN="$dist_host"
    HOST_SHA256="$(sha256sum "$dist_host" | awk '{print $1}')"
    start_logcat "$RUN_DIR/logcat.txt"
    if launch_host_bg "$RUN_DIR/host.log" --source hyprland --device "$SERIAL" --port 0 \
      --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host-stats.jsonl" --once --seconds 20; then
      if wait_host_ready "$RUN_DIR/host.log" && wait_stream_started "$RUN_DIR/host.log" 50; then
        HOST_PORT="$(host_port_from_log "$RUN_DIR/host.log")"
        OUTPUT_NAME="$(host_output_from_state)"
        start_stimulus animate "$OUTPUT_NAME" dist
        sleep 2
        snapshot_monitors "$RUN_DIR/monitors-during.json"
        if wait_host_exit 120 2; then
          if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then
            pass package_dist_live_exit "dist host live stream exited 0 after --once session"
          else
            fail package_dist_live_exit "dist host live stream exit rc=${HOST_EXIT_RC:-unknown}"
          fi
        else
          fail package_dist_live_exit "dist host live stream did not finish within 120s"
          stop_host_sigint 12
        fi
        stop_stimulus
        if grep -q '^stream_start: session=' "$RUN_DIR/host.log" && grep -q 'color=bt709/tv' "$RUN_DIR/host.log" && grep -q '^stream summary:' "$RUN_DIR/host.log" && grep -q '^cleanup complete' "$RUN_DIR/host.log"; then
          pass package_dist_live_stream "dist host streamed native mode, color=bt709/tv, summary, clean cleanup"
        else
          fail package_dist_live_stream "dist host log missing expected markers"
        fi
      else
        fail package_dist_live_stream "dist host did not start stream: $(tail -n 4 "$RUN_DIR/host.log" 2>/dev/null | tr '\n' ' ')"
        stop_host_sigint 12
      fi
    else
      fail package_dist_live_stream "dist host exited immediately"
    fi
    stop_logcat
    collect_common_post_run after
    assert_app_alive
    run_analyzer python3 "$ANALYZER" safety "$RUN_DIR"
    HOST_BIN="$orig_host"
    HOST_SHA256="$orig_host_hash"
  fi
  artifact_hashes_unchanged
  local fin=0
  finish_run "package-check" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------
main() {
  local mode="${1:-}"
  if [[ -z "$mode" ]]; then
    usage >&2
    exit 2
  fi
  shift || true
  case "$mode" in
    -h|--help|help)
      usage
      exit 0
      ;;
    setup-check|soak|one-hour|rotation|background-sleep|adb-replug|host-restart|color-check|package-check) ;;
    *)
      printf 'unknown mode: %s\n\n' "$mode" >&2
      usage >&2
      exit 2
      ;;
  esac
  if [[ "$mode" == "one-hour" ]]; then
    mode="soak"
  fi

  local opt_seconds=""
  while (( $# > 0 )); do
    case "$1" in
      --seconds)
        [[ $# -ge 2 ]] || die "--seconds requires a value"
        opt_seconds="$2"
        shift 2
        ;;
      --serial)
        [[ $# -ge 2 ]] || die "--serial requires a value"
        SERIAL="$2"
        shift 2
        ;;
      --log-root)
        [[ $# -ge 2 ]] || die "--log-root requires a value"
        LOG_ROOT="$2"
        shift 2
        ;;
      --runtime-dir)
        [[ $# -ge 2 ]] || die "--runtime-dir requires a value"
        RUNTIME_DIR_OVERRIDE="$2"
        shift 2
        ;;
      --operator-timeout)
        [[ $# -ge 2 ]] || die "--operator-timeout requires a value"
        OPERATOR_TIMEOUT="$2"
        shift 2
        ;;
      --simulate-adb-unplug)
        SIMULATE_ADB_UNPLUG=1
        shift
        ;;
      --allow-pending)
        ALLOW_PENDING=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        printf 'unknown option: %s\n\n' "$1" >&2
        usage >&2
        exit 2
        ;;
    esac
  done

  local int_re='^[1-9][0-9]*$'
  if [[ -n "$opt_seconds" ]]; then
    [[ "$opt_seconds" =~ $int_re ]] || die "--seconds must be a positive integer (got '$opt_seconds')"
    [[ "$mode" == "soak" ]] || die "--seconds applies to soak/one-hour only"
    SOAK_SECONDS="$opt_seconds"
  fi
  [[ "$SOAK_SECONDS" =~ $int_re ]] || die "SOAK_SECONDS must be a positive integer"
  [[ "$COLOR_SECONDS" =~ $int_re ]] || die "COLOR_SECONDS must be a positive integer"
  [[ "$OPERATOR_TIMEOUT" =~ $int_re ]] || die "OPERATOR_TIMEOUT must be a positive integer"
  (( SOAK_SECONDS <= 7200 )) || die "soak seconds must be <= 7200"
  (( COLOR_SECONDS <= 120 )) || die "color seconds must be <= 120"
  [[ "$ALLOW_PENDING" == "0" || "$ALLOW_PENDING" == "1" ]] || die "ALLOW_PENDING must be 0 or 1"

  mkdir -p "$LOG_ROOT"
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  local rc=0
  case "$mode" in
    setup-check) run_setup_check_mode || rc=$? ;;
    soak) run_soak_mode || rc=$? ;;
    rotation) run_rotation_mode || rc=$? ;;
    background-sleep) run_background_sleep_mode || rc=$? ;;
    adb-replug) run_adb_replug_mode || rc=$? ;;
    host-restart) run_host_restart_mode || rc=$? ;;
    color-check) run_color_check_mode || rc=$? ;;
    package-check) run_package_check_mode || rc=$? ;;
  esac
  exit "$rc"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi

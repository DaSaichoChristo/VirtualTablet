#!/usr/bin/env bash
# Virtual Tablet M2 independent acceptance runner (Verification team).
#
# Modes:
#   record            device-free: synthetic vt-host record (x264/vaapi) plus
#                     real Hyprland capture-to-file (x264/vaapi), temp-output
#                     cleanup, attach, and ffprobe/color/frame checks.
#   output-lifecycle  Hyprland, no tablet: live --no-adb output create/configure
#                     (1920x1200@60 scale 1), state/status/lock, capture cursor
#                     on/off + real window, attach record, vt-host stop cleanup,
#                     startup-failure cleanup, test-pattern regression, safety.
#   loopback          Hyprland, no tablet: --no-adb live protocol v1 localhost
#                     client, 3 sessions on one host, per-session SPS/PPS+IDR,
#                     output persists across sessions, SIGINT cleanup.
#   lifecycle         Hyprland (+tablet for tunnel paths): idle/streaming
#                     SIGINT/SIGTERM/SIGHUP, vt-host stop, SIGKILL stale
#                     recovery via stop and next start, status/stop matrix,
#                     malformed/foreign-state refusals, safety snapshots.
#   reconnect         Hyprland + tablet: one host, 3 consecutive sessions,
#                     output persists, decoder/encoder teardown, SPS/PPS+IDR,
#                     clean SIGINT stop, safety snapshots, logcat scan.
#   soak              Hyprland + tablet: default 1800 s steady-state session,
#                     animated stimulus, host/tablet metrics, logcat scan,
#                     output checkpoints, clean cleanup, safety snapshots.
#
# Safety invariants (non-negotiable):
#   - Never runs broad ADB reverse removal or removes/modifies any pre-existing
#     reverse mapping (including protected tcp:27100).
#   - Never invokes Hyprland output removal itself; the host removes only its
#     own exact state-recorded output. Leftovers are reported as FAIL.
#   - Never kills processes it did not start. Only signals its own host,
#     logcat, protocol-client, window, and fixture processes.
#   - Never clears logcat, restarts adb, toggles USB, builds, or installs.
#   - Never repairs host leftovers; failures preserve evidence.
#
# Results/exit codes:
#   PASS (0) only when zero FAIL and zero PENDING checks.
#   PENDING (2) when placeholders remain and no FAIL.
#   FAIL (1) when any check fails.
#
# Usage:
#   scripts/verify/m2-acceptance.sh <mode> [options]
# Options:
#   --seconds N          override soak duration (default 1800)
#   --sessions N         reconnect session count (default 3)
#   --session-seconds N  reconnect per-session seconds (default 8)
#   --record-seconds N   synthetic record duration per encoder (default 5)
#   --serial SERIAL      ADB serial (default XCD1101AC825403908)
#   --log-root DIR       log root (default /tmp/vt-verify)
#   --runtime-dir DIR    host state/lock dir override (for isolation tests)
#   --allow-pending      exit 0 if only PENDING checks remain
#   -h, --help
#
# Environment equivalents: VT_HOST_BIN, VT_APK_PATH, VT_SERIAL, VT_LOG_ROOT,
# VT_RUNTIME_DIR, VT_SOAK_SECONDS, VT_RECONNECT_SESSIONS, VT_RECONNECT_SECONDS,
# VT_RECORD_SECONDS, VT_ALLOW_PENDING, VT_EXPECTED_VERSION,
# VT_EXPECTED_APK_SHA256.
set -euo pipefail

export LC_ALL=C

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
SCRIPT_PATH="$ROOT_DIR/scripts/verify/m2-acceptance.sh"

DEFAULT_SERIAL="XCD1101AC825403908"
SERIAL="${VT_SERIAL:-$DEFAULT_SERIAL}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify}"
RUNTIME_DIR_OVERRIDE="${VT_RUNTIME_DIR:-}"
PROTECTED_PORT=27100
APP_PACKAGE="dev.virtualtablet"
EXPECTED_VERSION="${VT_EXPECTED_VERSION:-0.2.0-m2}"
EXPECTED_APK_SHA256="${VT_EXPECTED_APK_SHA256:-463833f56480a258ad0b58158e98a22dad2af6cd0e3e014d6809f43d6c26c250}"

SOAK_SECONDS="${VT_SOAK_SECONDS:-1800}"
RECORD_SECONDS="${VT_RECORD_SECONDS:-5}"
LIVE_RECORD_SECONDS="${VT_LIVE_RECORD_SECONDS:-5}"
RECONNECT_SESSIONS="${VT_RECONNECT_SESSIONS:-3}"
RECONNECT_SECONDS="${VT_RECONNECT_SECONDS:-8}"
ALLOW_PENDING="${VT_ALLOW_PENDING:-0}"

HOST_PID=""
LOGCAT_PID=""
CLIENT_PID=""
WINDOW_PID=""
MOTION_PID=""
FIXTURE_PID=""
REC_PID=""
RUN_DIR=""
SUMMARY_FILE=""
CHECKS_FILE=""
RUNTIME_DIR=""
BASELINE_FOCUS=""
BASELINE_CURSOR_X=""
BASELINE_CURSOR_Y=""
FOCUS_CHANGED=0
CURSOR_MOVED=0
DEVICE_READY=0
REVERSE_BASELINE=0
LOG_BASELINE=0
WINDOW_CLASS="vt-verify-window"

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

record_check() {
  printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$CHECKS_FILE"
}
pass() { record_check PASS "$1" "$2"; }
warn() { record_check WARN "$1" "$2"; }
fail() { record_check FAIL "$1" "$2"; }
pending() { record_check PENDING "$1" "$2"; }

log_command() {
  [[ -n "$RUN_DIR" ]] || return 0
  printf '%s\n' "$*" >> "$RUN_DIR/commands.log"
}

now_ms() { date +%s%3N; }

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
    (( waited < timeout )) || return 1
    sleep 1
    waited=$((waited + 1))
  done
  return 0
}

wait_pid_gone_ms() { # pid timeout_ms
  local pid="$1" timeout_ms="$2" start now
  start="$(now_ms)"
  while pid_alive "$pid"; do
    now="$(now_ms)"
    (( now - start < timeout_ms )) || return 1
    sleep 0.05
  done
  return 0
}

wait_for_pattern_ms() { # file pattern timeout_ms
  local file="$1" pattern="$2" timeout_ms="$3" start now
  start="$(now_ms)"
  while :; do
    if [[ -f "$file" ]] && grep -q -- "$pattern" "$file" 2>/dev/null; then
      return 0
    fi
    now="$(now_ms)"
    if (( now - start >= timeout_ms )); then
      return 1
    fi
    sleep 0.05
  done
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

close_window() {
  local addr
  addr="$(hyprctl -j clients 2>/dev/null | python3 -c 'import json,sys
try: cs=json.load(sys.stdin)
except Exception: cs=[]
for c in cs:
    if c.get("class")==sys.argv[1]:
        print(c.get("address","")); break
' "$WINDOW_CLASS" 2>/dev/null || true)"
  if [[ -n "$addr" ]]; then
    hyprctl eval "hl.dispatch(hl.dsp.window.close({ window = \"$addr\" }))" >/dev/null 2>&1 || true
  fi
  if [[ -n "$WINDOW_PID" ]] && pid_alive "$WINDOW_PID"; then
    kill -TERM "$WINDOW_PID" 2>/dev/null || true
    local i=0
    while pid_alive "$WINDOW_PID" && (( i < 20 )); do
      sleep 0.1
      i=$((i + 1))
    done
    if pid_alive "$WINDOW_PID"; then
      kill -KILL "$WINDOW_PID" 2>/dev/null || true
    fi
  fi
  if [[ -n "$WINDOW_PID" ]]; then
    wait "$WINDOW_PID" 2>/dev/null || true
  fi
  WINDOW_PID=""
  local j=0
  while (( j < 20 )); do
    if ! hyprctl -j clients 2>/dev/null | python3 -c 'import json,sys
cs=json.load(sys.stdin)
sys.exit(0 if any(c.get("class")==sys.argv[1] for c in cs) else 1)
' "$WINDOW_CLASS" 2>/dev/null; then
      break
    fi
    sleep 0.1
    j=$((j + 1))
  done
}

restore_focus_cursor() {
  if command -v hyprctl >/dev/null 2>&1; then
    if [[ -n "$BASELINE_FOCUS" ]]; then
      hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$BASELINE_FOCUS\" }))" >/dev/null 2>&1 || true
    fi
    if [[ -n "$BASELINE_CURSOR_X" && -n "$BASELINE_CURSOR_Y" ]]; then
      hyprctl eval "hl.dispatch(hl.dsp.cursor.move({ x = $BASELINE_CURSOR_X, y = $BASELINE_CURSOR_Y }))" >/dev/null 2>&1 || true
    fi
  fi
  FOCUS_CHANGED=0
  CURSOR_MOVED=0
}

stop_client() {
  if [[ -n "$CLIENT_PID" ]]; then
    if pid_alive "$CLIENT_PID"; then
      kill -TERM "$CLIENT_PID" 2>/dev/null || true
      local i=0
      while pid_alive "$CLIENT_PID" && (( i < 20 )); do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_alive "$CLIENT_PID"; then
        kill -KILL "$CLIENT_PID" 2>/dev/null || true
      fi
    fi
    wait "$CLIENT_PID" 2>/dev/null || true
    CLIENT_PID=""
  fi
}

stop_cursor_motion() {
  if [[ -n "$MOTION_PID" ]]; then
    if pid_alive "$MOTION_PID"; then
      kill -TERM "$MOTION_PID" 2>/dev/null || true
      local i=0
      while pid_alive "$MOTION_PID" && (( i < 20 )); do
        sleep 0.05
        i=$((i + 1))
      done
      if pid_alive "$MOTION_PID"; then
        kill -KILL "$MOTION_PID" 2>/dev/null || true
      fi
    fi
    wait "$MOTION_PID" 2>/dev/null || true
    MOTION_PID=""
  fi
}

# Only signals PIDs/PGIDs started by this script. Never removes outputs,
# tunnels, state files, or unrelated processes.
cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  stop_client
  stop_cursor_motion
  if [[ -n "$REC_PID" ]] && pid_alive "$REC_PID"; then
    kill -TERM "$REC_PID" 2>/dev/null || true
    if ! wait_for_pid "$REC_PID" 3; then
      kill -KILL "$REC_PID" 2>/dev/null || true
    fi
    wait "$REC_PID" 2>/dev/null || true
  fi
  REC_PID=""
  if [[ -n "$FIXTURE_PID" ]] && pid_alive "$FIXTURE_PID"; then
    kill -TERM "$FIXTURE_PID" 2>/dev/null || true
    wait "$FIXTURE_PID" 2>/dev/null || true
  fi
  FIXTURE_PID=""
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
    if ! wait_for_pid "$HOST_PID" 6; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      if ! wait_for_pid "$HOST_PID" 3; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
      fi
    fi
    wait "$HOST_PID" 2>/dev/null || true
  fi
  HOST_PID=""
  close_window
  restore_focus_cursor
  stop_logcat
  exit "$rc"
}

write_proc_classifier() {
  cat > "$RUN_DIR/classify_procs.py" <<'PY'
#!/usr/bin/env python3
import os, sys
our_rd = os.path.abspath(sys.argv[1]) if len(sys.argv) > 1 and sys.argv[1] else ""
our_host = os.path.abspath(sys.argv[2]) if len(sys.argv) > 2 and sys.argv[2] else ""
def read_cmd(pid):
    try:
        raw = open(f"/proc/{pid}/cmdline", "rb").read()
        return [x.decode("utf-8", "replace") for x in raw.split(b"\0") if x]
    except Exception:
        return []
def read_stat(pid):
    try:
        txt = open(f"/proc/{pid}/stat").read()
        rest = txt.rsplit(")", 1)[1].split()
        return rest[0], int(rest[1])  # state, ppid
    except Exception:
        return "?", 0
hosts = []
external_host_pids = set()
stray_host_pids = set()
for entry in os.listdir("/proc"):
    if not entry.isdigit():
        continue
    pid = int(entry)
    try:
        comm = open(f"/proc/{pid}/comm").read().strip()
    except Exception:
        continue
    if comm != "vt-host":
        continue
    state, ppid = read_stat(pid)
    if state == "Z":
        continue
    cmd = read_cmd(pid)
    args = " ".join(cmd)
    rd = None
    if "--runtime-dir" in cmd:
        i = cmd.index("--runtime-dir")
        if i + 1 < len(cmd):
            rd = cmd[i + 1]
    exe = ""
    try:
        exe = os.path.realpath(f"/proc/{pid}/exe")
    except Exception:
        if cmd: exe = cmd[0]
    external = False
    if rd:
        ar = os.path.abspath(rd)
        fake_tools = ("fake-hyprctl" in args or "fake-adb" in args)
        if ar != our_rd and (ar.startswith("/tmp/") or ar.startswith("/var/tmp/")) and fake_tools:
            external = True
    if external:
        external_host_pids.add(pid)
        print(f"EXTERNAL_HOST|{pid}|{args}")
    else:
        stray_host_pids.add(pid)
        print(f"STRAY_HOST|{pid}|{args}")
for entry in os.listdir("/proc"):
    if not entry.isdigit():
        continue
    pid = int(entry)
    try:
        comm = open(f"/proc/{pid}/comm").read().strip()
    except Exception:
        continue
    if comm != "ffmpeg":
        continue
    state, ppid = read_stat(pid)
    if state == "Z":
        continue
    cmd = read_cmd(pid)
    args = " ".join(cmd)
    looks_encoder = ("pipe:1" in cmd and ("testsrc2" in args or "rawvideo" in args))
    if not looks_encoder:
        continue
    if ppid in external_host_pids:
        print(f"EXTERNAL_ENCODER|{pid}|{ppid}|{args}")
    else:
        print(f"STRAY_ENCODER|{pid}|{ppid}|{args}")
PY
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
  write_proc_classifier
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

mapping_present() { # file port
  [[ -n "$(mapping_lines "$1" "$2")" ]]
}

get_metric() { # file key
  awk -F= -v k="$2" '$1 == k { sub(/^[^=]*=/, ""); print; exit }' "$1"
}

absdiff_le() { # a b limit
  awk -v a="$1" -v b="$2" -v lim="$3" 'BEGIN { d = a - b; if (d < 0) d = -d; exit !(d <= lim) }'
}

between() { # value low high
  awk -v v="$1" -v lo="$2" -v hi="$3" 'BEGIN { exit !(v + 0 >= lo + 0 && v + 0 <= hi + 0) }'
}

json_get() { # file key
  python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); v=d.get(sys.argv[2]); print("" if v is None else v)' "$1" "$2"
}

# ---------------------------------------------------------------------------
# Process / ADB / logcat helpers
# ---------------------------------------------------------------------------
classify_procs() {
  python3 "$RUN_DIR/classify_procs.py" "$RUNTIME_DIR" "$HOST_BIN" 2>/dev/null || true
}

snapshot_processes() { # file
  local tmp="$1.tmp.$$"
  ps -eo pid=,ppid=,args= | awk '/[f]fmpeg|[v]t-host/ {print}' > "$tmp" || true
  local ext_pids
  ext_pids="$(classify_procs | awk -F'|' '$1 == "EXTERNAL_HOST" || $1 == "EXTERNAL_ENCODER" {print $2}' | sort -u)"
  if [[ -n "$ext_pids" ]]; then
    awk -v drop="$ext_pids" 'BEGIN { n=split(drop,a,"\n"); for (i=1;i<=n;i++) if (a[i] != "") d[a[i]]=1 } !($1 in d) { print }' "$tmp" > "$1"
    rm -f "$tmp"
  else
    mv "$tmp" "$1"
  fi
}

start_logcat() {
  local log="$RUN_DIR/logcat.txt"
  : > "$log"
  : > "$RUN_DIR/logcat-adb.err"
  log_command "adb -s $SERIAL logcat -v threadtime -T 1 -s VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V MediaCodec:V BLASTBufferQueue:V '*:S' > logcat.txt"
  adb -s "$SERIAL" logcat -v threadtime -T 1 -s \
    VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V \
    MediaCodec:V BLASTBufferQueue:V '*:S' \
    > "$log" 2> "$RUN_DIR/logcat-adb.err" &
  LOGCAT_PID=$!
  sleep 0.5
  if ! pid_alive "$LOGCAT_PID"; then
    local err
    err="$(cat "$RUN_DIR/logcat-adb.err" 2>/dev/null || true)"
    die "adb logcat exited immediately: ${err:-no stderr}"
  fi
  LOG_BASELINE=1
}

# ---------------------------------------------------------------------------
# Preflight
# ---------------------------------------------------------------------------
preflight_artifacts() {
  if [[ ! -x "$HOST_BIN" ]]; then
    fail artifact_host "host binary missing or not executable: $HOST_BIN"
    die "host binary missing or not executable: $HOST_BIN"
  fi
  local hash stat
  hash="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  stat="$(stat -c '%n size=%s mtime=%y' "$HOST_BIN")"
  {
    echo "$hash  $HOST_BIN"
    echo "$stat"
  } >> "$RUN_DIR/artifacts.sha256"
  pass artifact_host "sha256=$hash"

  if [[ -f "$APK_PATH" ]]; then
    local apk_hash apk_stat
    apk_hash="$(sha256sum "$APK_PATH" | awk '{print $1}')"
    apk_stat="$(stat -c '%n size=%s mtime=%y' "$APK_PATH")"
    {
      echo "$apk_hash  $APK_PATH"
      echo "$apk_stat"
    } >> "$RUN_DIR/artifacts.sha256"
    if [[ -n "$EXPECTED_APK_SHA256" && "$apk_hash" == "$EXPECTED_APK_SHA256" ]]; then
      pass artifact_apk "sha256=$apk_hash (matches pinned final APK)"
    elif [[ -n "$EXPECTED_APK_SHA256" ]]; then
      fail artifact_apk "local APK sha256=$apk_hash != pinned $EXPECTED_APK_SHA256"
    else
      pass artifact_apk "sha256=$apk_hash"
    fi
  else
    fail artifact_apk "local APK not found at $APK_PATH"
  fi
}

preflight_host_surface() {
  local version help start_help record_help capture_help status_help stop_help
  version="$("$HOST_BIN" --version 2>&1 || true)"
  "$HOST_BIN" --help > "$RUN_DIR/host-help.txt" 2>&1 || true
  "$HOST_BIN" start --help > "$RUN_DIR/host-start-help.txt" 2>&1 || true
  "$HOST_BIN" record --help > "$RUN_DIR/host-record-help.txt" 2>&1 || true
  "$HOST_BIN" capture --help > "$RUN_DIR/host-capture-help.txt" 2>&1 || true
  "$HOST_BIN" status --help > "$RUN_DIR/host-status-help.txt" 2>&1 || true
  "$HOST_BIN" stop --help > "$RUN_DIR/host-stop-help.txt" 2>&1 || true
  printf '%s\n' "$version" > "$RUN_DIR/host-version.txt"
  help="$(cat "$RUN_DIR/host-help.txt")"
  local missing=""
  for sub in start status stop record capture; do
    if ! grep -qE "^[[:space:]]+$sub([[:space:]]|$)" "$RUN_DIR/host-help.txt"; then
      missing+="$sub "
    fi
  done
  for sub in start record; do
    if ! grep -q -- '--source' "$RUN_DIR/host-${sub}-help.txt"; then
      missing+="${sub}--source "
    fi
  done
  if ! grep -q -- '--runtime-dir' "$RUN_DIR/host-help.txt"; then
    missing+="--runtime-dir "
  fi
  if ! grep -q -- '--hyprctl' "$RUN_DIR/host-help.txt"; then
    missing+="--hyprctl "
  fi
  if ! grep -q -- '--output' "$RUN_DIR/host-capture-help.txt"; then
    missing+="capture--output "
  fi
  if [[ -n "$missing" ]]; then
    fail host_cli_surface "missing CLI features: $missing"
  else
    pass host_cli_surface "$version; start/status/stop/record/capture, --source, --runtime-dir, --hyprctl present"
  fi
}

preflight_processes() {
  local classified stray_hosts external_hosts stray_enc external_enc
  classified="$(classify_procs)"
  printf '%s\n' "$classified" > "$RUN_DIR/processes-classified-before.txt"
  stray_hosts="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_HOST" {print}')"
  external_hosts="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "EXTERNAL_HOST" {print}')"
  stray_enc="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_ENCODER" {print}')"
  external_enc="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "EXTERNAL_ENCODER" {print}')"
  if [[ -n "$stray_hosts" ]]; then
    printf '%s\n' "$stray_hosts" > "$RUN_DIR/stray-before.txt"
    fail no_stray_vt_host "pre-existing relevant vt-host process running: $stray_hosts"
  else
    pass no_stray_vt_host "none relevant before run"
  fi
  if [[ -n "$external_hosts" || -n "$external_enc" ]]; then
    printf '%s\n' "$external_hosts" "$external_enc" > "$RUN_DIR/external-isolated-before.txt"
    warn external_isolated_activity "$(printf '%s\n%s\n' "$external_hosts" "$external_enc" | grep -c . ) external isolated test process(es) detected (non-conflicting fake-tool/runtime dirs; see processes-classified-before.txt)"
  fi
  if [[ -n "$stray_enc" ]]; then
    printf '%s\n' "$stray_enc" > "$RUN_DIR/stray-encoder-before.txt"
    fail no_stray_encoder "pre-existing relevant vt-host-style encoder running: $stray_enc"
  else
    pass no_stray_encoder "none relevant before run"
  fi
  snapshot_processes "$RUN_DIR/processes-before.txt"
}

preflight_state_clean() {
  RUNTIME_DIR="$(runtime_state_dir)"
  echo "runtime_dir=$RUNTIME_DIR" > "$RUN_DIR/state-dir.txt"
  local state="$RUNTIME_DIR/state.json"
  if [[ -e "$state" ]]; then
    cp -a "$state" "$RUN_DIR/state-before.json" 2>/dev/null || true
    fail state_preflight_clean "pre-existing state file at $state; resolve with vt-host status/stop or inspect manually before acceptance (script does not modify it)"
  else
    pass state_preflight_clean "no pre-existing state.json at $state"
  fi
}

snapshot_monitors() { # file
  local file="$1"
  command -v hyprctl >/dev/null 2>&1 || die "hyprctl not found in PATH"
  hyprctl -j monitors > "$file" 2> "$file.err" || die "hyprctl -j monitors failed: $(cat "$file.err" 2>/dev/null || true)"
  command -v python3 >/dev/null 2>&1 || die "python3 not found in PATH"
  python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$file" || die "hyprctl -j monitors did not produce valid JSON: $file"
}

snapshot_reverse() { # file
  [[ "$DEVICE_READY" == "1" ]] || { : > "$1"; return 0; }
  adb -s "$SERIAL" reverse --list > "$1" 2>&1 || true
}

preflight_hyprland() {
  command -v hyprctl >/dev/null 2>&1 || { fail hyprland_available "hyprctl not found in PATH"; die "hyprctl not found in PATH"; }
  snapshot_monitors "$RUN_DIR/monitors-before.json"
  local count
  count="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' "$RUN_DIR/monitors-before.json")"
  pass hyprland_snapshot "monitors-before captured ($count output(s))"

  BASELINE_FOCUS="$(python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json,sys
ms=json.load(open(sys.argv[1]))
focus=[m.get("name","") for m in ms if m.get("focused")]
print(focus[0] if focus else (ms[0].get("name","") if ms else ""))
PY
)"
  printf '%s\n' "$BASELINE_FOCUS" > "$RUN_DIR/focus-before.txt"
  local cursor
  cursor="$(hyprctl cursorpos 2>/dev/null || true)"
  printf '%s\n' "$cursor" > "$RUN_DIR/cursor-before.txt"
  if [[ "$cursor" =~ ^(-?[0-9]+),[[:space:]]*(-?[0-9]+)$ ]]; then
    BASELINE_CURSOR_X="${BASH_REMATCH[1]}"
    BASELINE_CURSOR_Y="${BASH_REMATCH[2]}"
  fi

  local protected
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
}

preflight_adb() { # required(0|1)
  local required="$1"
  if ! command -v adb >/dev/null 2>&1; then
    if [[ "$required" == "1" ]]; then
      fail adb_device "adb not found in PATH"
      die "adb not found in PATH"
    else
      warn adb_device "adb not found in PATH (device checks skipped; non-device mode)"
    fi
    return 0
  fi
  local state
  state="$(adb -s "$SERIAL" get-state 2>&1 | tr -d '\r' || true)"
  if [[ "$state" != "device" ]]; then
    if [[ "$required" == "1" ]]; then
      fail adb_device "ADB device $SERIAL is not ready (get-state: ${state:-empty})"
      die "ADB device $SERIAL is not ready"
    else
      warn adb_device "ADB device $SERIAL not ready (get-state: ${state:-empty}); reverse baseline skipped"
      : > "$RUN_DIR/reverse-before.txt"
      : > "$RUN_DIR/protected-before.txt"
      return 0
    fi
  fi
  DEVICE_READY=1
  pass adb_device "serial=$SERIAL state=device"

  snapshot_reverse "$RUN_DIR/reverse-before.txt"
  REVERSE_BASELINE=1
  mapping_lines "$RUN_DIR/reverse-before.txt" "$PROTECTED_PORT" > "$RUN_DIR/protected-before.txt"
  if [[ -s "$RUN_DIR/protected-before.txt" ]]; then
    pass protected_mapping_preflight "tcp:$PROTECTED_PORT present before run (unrelated, protected)"
  else
    warn protected_mapping_preflight "tcp:$PROTECTED_PORT absent before run (still protected from removal)"
  fi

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
        pass apk_installed "installed base.apk sha256 matches local final APK (${apk_hash:0:16}...)"
      elif [[ -z "$dev_hash" ]]; then
        warn apk_installed "could not hash device base.apk (local final APK sha256=${apk_hash:0:16}...)"
      else
        fail apk_installed "installed base.apk sha256=$dev_hash != local final APK $apk_hash (stale APK installed)"
      fi
      if [[ "$version_name" == "$EXPECTED_VERSION" ]]; then
        pass apk_version "versionName=$EXPECTED_VERSION"
      else
        warn apk_version "versionName=${version_name:-unknown} (expected $EXPECTED_VERSION; update VT_EXPECTED_VERSION if M2 version differs)"
      fi
    fi
  else
    fail apk_installed "local APK not found at $APK_PATH"
  fi

  {
    echo "serial=$SERIAL"
    adb -s "$SERIAL" shell \
      'getprop ro.product.manufacturer; getprop ro.product.model; getprop ro.build.version.release; getprop ro.build.version.sdk; wm size; wm density' \
      2>&1 | tr -d '\r' || true
  } > "$RUN_DIR/device.txt"
  adb -s "$SERIAL" shell dumpsys display 2>/dev/null | tr -d '\r' \
    | grep -E 'mActiveModeId|mMode|refreshRate|DisplayMode|mDefaultModeId' 2>/dev/null \
    | head -n 80 > "$RUN_DIR/display-before.txt" || true
}

preflight_common() { # hypr(0|1) adb_required(0|1)
  local need_hypr="$1" need_adb="$2"
  preflight_artifacts
  preflight_host_surface
  preflight_processes
  preflight_state_clean
  if [[ "$need_hypr" == "1" ]]; then
    preflight_hyprland
  else
    snapshot_monitors "$RUN_DIR/monitors-before.json"
  fi
  preflight_adb "$need_adb"
}

# ---------------------------------------------------------------------------
# Safety snapshot/compare helpers (read-only; never remove or repair anything)
# ---------------------------------------------------------------------------
check_monitors_after() { # expected_removed_output [after_file]
  local expected="${1:-}"
  local after_file="${2:-$RUN_DIR/monitors-after.json}"
  local out rc=0
  out="$(python3 - "$RUN_DIR/monitors-before.json" "$after_file" "$expected" <<'PY'
import json, sys
try:
    before = json.load(open(sys.argv[1]))
    after = json.load(open(sys.argv[2]))
except Exception as exc:
    print(f"FAIL\tmonitor_snapshot_compare\tcould not parse monitor snapshots: {exc}")
    sys.exit(0)
expected = sys.argv[3] if len(sys.argv) > 3 else ""
bm = {m.get("name"): m for m in before if m.get("name")}
am = {m.get("name"): m for m in after if m.get("name")}
missing = []
changed = []
for name in sorted(bm):
    m = bm[name]
    if name not in am:
        missing.append(name)
        continue
    a = am[name]
    diffs = []
    for field in ("width", "height", "refreshRate", "scale", "transform", "disabled", "mirrorOf", "vrr", "currentFormat"):
        if (field in m or field in a) and m.get(field) != a.get(field):
            diffs.append(f"{field}:{m.get(field)}->{a.get(field)}")
    if diffs:
        changed.append(f"{name}({', '.join(diffs)})")
    pos = []
    for field in ("x", "y", "id"):
        if (field in m or field in a) and m.get(field) != a.get(field):
            pos.append(f"{field}:{m.get(field)}->{a.get(field)}")
    if pos and not diffs:
        print(f"WARN\tsafety_monitor_{name}_position\tpre-existing output {name} position/id changed: {', '.join(pos)}")

prot = [p for p in ("DP-2", "DP-3", "DP-5") if p in bm]
bad_prot = [p for p in prot if p not in am]
if bad_prot:
    print("FAIL\tprotected_outputs\tprotected outputs missing after run: " + ", ".join(bad_prot))
elif prot:
    print("PASS\tprotected_outputs\tprotected outputs present after run: " + ", ".join(prot))

if missing:
    print("FAIL\tsafety_outputs_preserved\tpre-existing outputs missing after run: " + ", ".join(missing))
else:
    print(f"PASS\tsafety_outputs_preserved\tall {len(bm)} pre-existing output(s) still present")
if changed:
    print("FAIL\tsafety_outputs_config_unchanged\tpre-existing output config changed: " + "; ".join(changed))
else:
    print("PASS\tsafety_outputs_config_unchanged\tpre-existing output geometry/scale/transform unchanged")
extra = sorted(set(am) - set(bm))
if extra:
    print("FAIL\tsafety_no_extra_outputs\textra output(s) remain after run: " + ", ".join(extra))
else:
    print("PASS\tsafety_no_extra_outputs\tno new outputs remain after run")
if expected:
    if expected in am:
        print(f"FAIL\toutput_removed\toutput {expected} still present after run")
    else:
        print(f"PASS\toutput_removed\toutput {expected} absent after run")
PY
)" || rc=$?
  if [[ $rc -ne 0 && -z "$out" ]]; then
    fail monitor_snapshot_compare "python monitor comparison failed (rc=$rc)"
    return 0
  fi
  local level name detail
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    record_check "$level" "$name" "$detail"
  done <<< "$out"
}

check_monitors_created() { # during_file output width height fps scale
  local during="$1" output="$2" width="$3" height="$4" fps="$5" scale="$6"
  local out rc=0
  out="$(python3 - "$RUN_DIR/monitors-before.json" "$during" "$output" "$width" "$height" "$fps" "$scale" <<'PY'
import json, sys
try:
    before = json.load(open(sys.argv[1]))
    during = json.load(open(sys.argv[2]))
except Exception as exc:
    print(f"FAIL\toutput_monitor_snapshot\tcould not parse monitor snapshots: {exc}")
    sys.exit(0)
output, width, height, fps, scale = sys.argv[3], float(sys.argv[4]), float(sys.argv[5]), float(sys.argv[6]), float(sys.argv[7])
bm = {m.get("name"): m for m in before if m.get("name")}
dm = {m.get("name"): m for m in during if m.get("name")}
if output not in dm:
    print(f"FAIL\toutput_created\toutput {output} not present in hyprctl monitors")
else:
    m = dm[output]
    problems = []
    if m.get("width") != int(width):
        problems.append(f"width={m.get('width')} (expected {int(width)})")
    if m.get("height") != int(height):
        problems.append(f"height={m.get('height')} (expected {int(height)})")
    rate = m.get("refreshRate")
    if not isinstance(rate, (int, float)) or abs(rate - fps) > 0.5:
        problems.append(f"refreshRate={rate} (expected {fps}+-0.5)")
    sc = m.get("scale")
    if not isinstance(sc, (int, float)) or abs(sc - scale) > 1e-6:
        problems.append(f"scale={sc} (expected {scale})")
    if problems:
        print("FAIL\toutput_configured\toutput " + output + " wrong config: " + "; ".join(problems))
    else:
        print(f"PASS\toutput_configured\toutput {output} present with {int(width)}x{int(height)}@{rate}Hz scale={sc}")
missing = [n for n in bm if n not in dm]
if missing:
    print("FAIL\toutput_preserved_during_run\tpre-existing outputs missing while host ran: " + ", ".join(missing))
else:
    print("PASS\toutput_preserved_during_run\tall pre-existing outputs still present while host ran")
extra = sorted(set(dm) - set(bm) - {output})
if extra:
    print("FAIL\toutput_only_created_one\textra outputs appeared while host ran: " + ", ".join(extra))
else:
    print("PASS\toutput_only_created_one\tno unexpected extra outputs while host ran")
PY
)" || rc=$?
  if [[ $rc -ne 0 && -z "$out" ]]; then
    fail output_monitor_compare "python monitor compare failed (rc=$rc)"
    return 0
  fi
  local level name detail
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    record_check "$level" "$name" "$detail"
  done <<< "$out"
}

check_reverse_after() { # expected_host_port [after_file]
  local host_port="${1:-}"
  local after_file="${2:-$RUN_DIR/reverse-after.txt}"
  if [[ "$REVERSE_BASELINE" != "1" ]]; then
    return 0
  fi
  mapping_lines "$after_file" "$PROTECTED_PORT" > "$RUN_DIR/protected-after.txt"
  if diff -u "$RUN_DIR/protected-before.txt" "$RUN_DIR/protected-after.txt" > "$RUN_DIR/protected-diff.txt" 2>&1; then
    if [[ -s "$RUN_DIR/protected-after.txt" ]]; then
      pass protected_mapping_unchanged "tcp:$PROTECTED_PORT mapping unchanged: $(tr '\n' ';' < "$RUN_DIR/protected-after.txt")"
    else
      pass protected_mapping_unchanged "tcp:$PROTECTED_PORT absent before and after (untouched)"
    fi
  else
    fail protected_mapping_unchanged "tcp:$PROTECTED_PORT mapping changed; see protected-diff.txt"
  fi

  local out rc=0
  out="$(python3 - "$RUN_DIR/reverse-before.txt" "$after_file" "$host_port" <<'PY'
import sys
def lines(path):
    try:
        return [l.strip() for l in open(path) if l.strip()]
    except FileNotFoundError:
        return []
before = lines(sys.argv[1])
after = lines(sys.argv[2])
port = sys.argv[3].strip() if len(sys.argv) > 3 else ""
after_set = set(after)
removed = [l for l in before if l not in after_set]
if removed:
    print("FAIL\tsafety_tunnels_preserved\tpre-existing reverse mapping(s) missing after run: " + "; ".join(removed))
else:
    print(f"PASS\tsafety_tunnels_preserved\tall {len(before)} pre-existing reverse mapping line(s) preserved")
if port:
    marker = f"tcp:{port}"
    leftover = [l for l in after if marker in l.split()]
    if leftover:
        print(f"FAIL\ttunnel_removed\thost reverse mapping {marker} still present after exit (script does not remove it): " + "; ".join(leftover))
    else:
        print(f"PASS\ttunnel_removed\thost reverse mapping {marker} absent after exit")
PY
)" || rc=$?
  if [[ $rc -ne 0 && -z "$out" ]]; then
    fail reverse_snapshot_compare "python reverse comparison failed (rc=$rc)"
    return 0
  fi
  local level name detail
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    record_check "$level" "$name" "$detail"
  done <<< "$out"
}

check_processes_after() {
  local classified stray_hosts external_hosts stray_enc external_enc
  classified="$(classify_procs)"
  printf '%s\n' "$classified" > "$RUN_DIR/processes-classified-after.txt"
  stray_hosts="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_HOST" {print}')"
  external_hosts="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "EXTERNAL_HOST" {print}')"
  stray_enc="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_ENCODER" {print}')"
  external_enc="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "EXTERNAL_ENCODER" {print}')"
  snapshot_processes "$RUN_DIR/processes-after.txt"
  if [[ -n "$stray_hosts" ]]; then
    fail no_lingering_vt_host "$stray_hosts"
  else
    pass no_lingering_vt_host "no relevant vt-host process after run"
  fi
  if [[ -n "$external_hosts" || -n "$external_enc" ]]; then
    printf '%s\n' "$external_hosts" "$external_enc" > "$RUN_DIR/external-isolated-after.txt"
    warn external_isolated_activity_after "$(printf '%s\n%s\n' "$external_hosts" "$external_enc" | grep -c . ) external isolated test process(es) present after run (non-conflicting; see processes-classified-after.txt)"
  fi
  if [[ -n "$stray_enc" ]]; then
    fail no_lingering_encoder_children "relevant encoder process(es) remain after run: $stray_enc"
  else
    pass no_lingering_encoder_children "no relevant new ffmpeg/vt-host process remains after run"
  fi
  local new_procs
  new_procs="$(comm -13 <(cut -d' ' -f1 "$RUN_DIR/processes-before.txt" 2>/dev/null | sort -u) \
                        <(cut -d' ' -f1 "$RUN_DIR/processes-after.txt" 2>/dev/null | sort -u) || true)"
  if [[ -n "$new_procs" ]]; then
    fail no_lingering_processes "new relevant ffmpeg/vt-host process(es) remain after run: $(tr '\n' ' ' <<< "$new_procs") (see processes-after.txt)"
  else
    pass no_lingering_processes "no new relevant ffmpeg/vt-host process remains after run"
  fi
}

check_logged_children_gone() { # logfile
  local log="$1"
  [[ -f "$log" ]] || return 0
  local started stopped cstarted cstopped
  started="$(grep -cE '^encoder: started pid=' "$log" || true)"
  stopped="$(grep -cE '^encoder: stopped pid=' "$log" || true)"
  if [[ "$started" == "$stopped" ]]; then
    pass encoder_log_lifecycle "encoder started/stopped=$started/$stopped"
  else
    fail encoder_log_lifecycle "encoder started=$started but stopped=$stopped"
  fi
  cstarted="$(grep -cE '^capture: started ' "$log" || true)"
  cstopped="$(grep -cE '^capture: stopped ' "$log" || true)"
  if [[ "$cstarted" == "$cstopped" ]]; then
    pass capture_log_lifecycle "capture started/stopped=$cstarted/$cstopped"
  else
    fail capture_log_lifecycle "capture started=$cstarted but stopped=$cstopped"
  fi
  local pid alive=""
  while IFS= read -r pid; do
    [[ -n "$pid" ]] || continue
    if pid_alive "$pid"; then
      alive+="$pid "
    fi
  done < <(grep -oE '^encoder: started pid=[0-9]+' "$log" | sed 's/.*=//' | sort -u)
  if [[ -n "$alive" ]]; then
    fail encoder_pids_gone "encoder pid(s) still alive after host exit: $alive"
  else
    pass encoder_pids_gone "all logged encoder child pid(s) gone after host exit"
  fi
}

check_state_absent() { # label
  local label="$1"
  local state="$RUNTIME_DIR/state.json"
  if [[ -e "$state" ]]; then
    fail "$label" "state.json still exists at $state"
  else
    pass "$label" "state.json absent at $state"
  fi
}

device_apk_hash() {
  local p
  p="$(adb -s "$SERIAL" shell pm path "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk '/^package:/{print; exit}')"
  [[ "$p" == package:* ]] || return 1
  adb -s "$SERIAL" shell sha256sum "${p#package:}" 2>/dev/null | tr -d '\r' | awk '{print $1; exit}'
}

run_status_to() { # file runtime_dir
  local file="$1" dir="${2:-$RUNTIME_DIR}" rc=0
  set +e
  "$HOST_BIN" --runtime-dir "$dir" status > "$file" 2> "$file.err"
  rc=$?
  set -e
  printf '%s\n' "$rc" > "$file.rc"
}

check_status_contract() { # label file expected_status expected_rc pid output mode port serial source stale
  local label="$1" file="$2" exp_status="$3" exp_rc="$4"
  local pid="${5:-}" output="${6:-}" mode="${7:-}" port="${8:-}" serial="${9:-}" source="${10:-}" stale="${11:-}"
  local rc got_rc out rc2=0
  got_rc="$(cat "$file.rc" 2>/dev/null || echo missing)"
  out="$(cat "$file" 2>/dev/null || true)"
  local detail
  detail="$(python3 - "$out" "$exp_status" "$exp_rc" "$got_rc" "$pid" "$output" "$mode" "$port" "$serial" "$source" "$stale" <<'PY'
import sys, re
out, exp_status, exp_rc, got_rc = sys.argv[1:5]
pid, output, mode, port, serial, source, stale = sys.argv[5:12]
line = next((l for l in out.splitlines() if l.startswith("status:")), "")
if not line:
    print("missing status line"); sys.exit(1)
parts = line.split()
if len(parts) < 2 or parts[0] != "status:":
    print(f"malformed status line: {line}"); sys.exit(1)
actual = parts[1]
fields = {}
for tok in parts[2:]:
    if "=" in tok:
        k, v = tok.split("=", 1)
        fields[k] = v
required = ["pid","output","mode","port","serial","started_at","uptime_s","source","stale"]
missing = [k for k in required if k not in fields]
problems = []
if missing: problems.append("missing fields " + ",".join(missing))
if got_rc != exp_rc: problems.append(f"exit={got_rc} expected={exp_rc}")
if actual != exp_status: problems.append(f"state={actual} expected={exp_status}")
for key, exp in (("pid",pid),("output",output),("mode",mode),("port",port),("serial",serial),("source",source),("stale",stale)):
    if exp != "" and fields.get(key) != exp:
        problems.append(f"{key}={fields.get(key)} expected={exp}")
if exp_status == "stopped":
    for key, exp in (("pid","-"),("output","-"),("mode","-"),("port","-"),("serial","-"),("started_at","-"),("uptime_s","0"),("source","-")):
        if fields.get(key) != exp: problems.append(f"{key}={fields.get(key)} expected={exp}")
elif exp_status == "refused":
    for key, exp in (("pid","-"),("output","-"),("mode","-"),("port","-"),("serial","-"),("started_at","-"),("uptime_s","0"),("source","-"),("stale","yes")):
        if fields.get(key) != exp: problems.append(f"{key}={fields.get(key)} expected={exp}")
else:
    if not re.fullmatch(r"[0-9]+", fields.get("started_at","")): problems.append(f"started_at invalid: {fields.get('started_at')}")
    if not re.fullmatch(r"[0-9]+", fields.get("uptime_s","")): problems.append(f"uptime_s invalid: {fields.get('uptime_s')}")
if problems:
    print("; ".join(problems) + f" | {line}"); sys.exit(1)
print(line)
PY
)" || rc2=$?
  if [[ $rc2 -eq 0 ]]; then
    pass "$label" "$detail"
  else
    fail "$label" "$detail"
  fi
}

check_state_running() { # label file host_pid expected_output expected_mode expected_port expected_serial expected_source
  local label="$1" file="$2" hpid="$3" eout="$4" emode="$5" eport="$6" eserial="$7" esrc="$8"
  local detail rc=0
  detail="$(python3 - "$file" "$hpid" "$eout" "$emode" "$eport" "$eserial" "$esrc" <<'PY'
import json, os, re, sys
path, hpid, eout, emode, eport, eserial, esrc = sys.argv[1:8]
try:
    st = json.load(open(path))
except Exception as exc:
    print(f"parse failed: {exc}"); sys.exit(1)
problems = []
required = ["version","pid","pid_start_ticks","boot_id","output","mode","scale","port","serial","started_at","source","output_created","tunnel_added"]
for k in required:
    if k not in st: problems.append(f"missing {k}")
if st.get("version") != 1: problems.append(f"version={st.get('version')}")
if str(st.get("pid")) != hpid: problems.append(f"pid={st.get('pid')} expected={hpid}")
boot = open("/proc/sys/kernel/random/boot_id").read().strip()
if st.get("boot_id") != boot: problems.append("boot_id mismatch")
try:
    txt = open(f"/proc/{hpid}/stat").read()
    rest = txt.rsplit(")",1)[1].split()
    ticks = int(rest[19])
    if st.get("pid_start_ticks") != ticks: problems.append(f"pid_start_ticks={st.get('pid_start_ticks')} expected={ticks}")
except Exception as exc:
    problems.append(f"start ticks error: {exc}")
out = st.get("output")
if not isinstance(out,str) or not re.fullmatch(r"vt-[0-9]+-[0-9a-f]{8,}", out):
    problems.append(f"output invalid: {out}")
elif not out.startswith(f"vt-{st.get('pid')}-"):
    problems.append(f"output pid mismatch: {out} vs pid {st.get('pid')}")
if eout and out != eout: problems.append(f"output={out} expected={eout}")
if st.get("mode") != emode: problems.append(f"mode={st.get('mode')} expected={emode}")
if st.get("scale") != 1.0: problems.append(f"scale={st.get('scale')}")
if str(st.get("port")) != eport: problems.append(f"port={st.get('port')} expected={eport}")
serial = st.get("serial")
if eserial == "-":
    if serial is not None: problems.append(f"serial={serial} expected=null")
elif serial != eserial:
    problems.append(f"serial={serial} expected={eserial}")
if st.get("source") != esrc: problems.append(f"source={st.get('source')} expected={esrc}")
if st.get("output_created") is not True: problems.append(f"output_created={st.get('output_created')}")
if st.get("tunnel_added") is not (eserial != "-"): problems.append(f"tunnel_added={st.get('tunnel_added')} expected={eserial != '-'}")
if not isinstance(st.get("started_at"), int): problems.append(f"started_at invalid: {st.get('started_at')}")
if problems:
    print("; ".join(problems)); sys.exit(1)
print(f"pid={st['pid']} output={out} mode={st['mode']} port={st['port']} serial={serial} source={st['source']} output_created={st['output_created']} tunnel_added={st['tunnel_added']}")
PY
)" || rc=$?
  if [[ $rc -eq 0 ]]; then pass "$label" "$detail"; else fail "$label" "$detail"; fi
}

parse_host_log() { # host_log out_metrics
  local log="$1" out="$2"
  : > "$out"
  [[ -f "$log" ]] || return 0
  awk '
    function next_num(s,    m) {
      REST = ""
      if (match(s, /[0-9]+(\.[0-9]+)?/)) {
        m = substr(s, RSTART, RLENGTH)
        REST = substr(s, RSTART + RLENGTH)
        return m + 0
      }
      return -1
    }
    function kv(s, key,    re, m) {
      re = key "=[0-9]+(\\.[0-9]+)?"
      if (match(s, re)) {
        m = substr(s, RSTART + length(key) + 1, RLENGTH - length(key) - 1)
        return m + 0
      }
      return -1
    }
    function keep_series(i, a, n) {
      vals[i] = a
      if (i == 1 || a < vmin) vmin = a
      if (i == 1 || a > vmax) vmax = a
      vsum += a
    }
    BEGIN {
      ready = 0; streaming = 0; idr = 0; nonidr = 0; summaries = 0;
      sum_frames = 0; sum_mb = 0; sum_dur = 0;
      last_sf = 0; last_smb = 0; last_sdur = 0; last_sfps = 0;
      nstats = 0; fps_min = 0; fps_max = 0; fps_sum = 0;
      da_min = 0; da_max = 0; da_sum = 0;
      dm_min = 0; dm_max = 0; dm_sum = 0;
      last_in = 0; last_ren = 0; last_drp = 0; last_codec = "";
      drop_first = 0; drop_at5 = 0; drop_at15 = 0;
      sess_idx = 0; sessions_with_stats = 0;
      keyreq = 0; last_kreq = 0;
      rlines = 0; missing_fields = 0;
      all_rfps_min = 0; all_rfps_max = 0; all_rfps_sum = 0;
      all_rmbps_min = 0; all_rmbps_max = 0; all_rmbps_sum = 0;
      steady_n = 0;
      s_rfps_min = 0; s_rfps_max = 0; s_rfps_sum = 0;
      s_rmbps_min = 0; s_rmbps_max = 0; s_rmbps_sum = 0;
      s_cfps_min = 0; s_cfps_max = 0; s_cfps_sum = 0;
      s_drops_sum = 0; s_drops_max = 0;
      s_latavg_min = 0; s_latavg_max = 0; s_latavg_sum = 0;
      s_latmax_max = 0; s_over150 = 0;
      summary_missing = 0;
      sm_frames = 0; sm_seconds = 0; sm_send_fps = 0; sm_send_mbps = 0;
      sm_capture_fps = 0; sm_capture_drops = 0; sm_latavg = 0; sm_latmax = 0;
      ended = 0; disconnect = 0; errors = 0; warnings = 0;
      output_created = 0; output_configured = 0; state_lines = 0;
      enc_started = 0; enc_stopped = 0; cap_started = 0; cap_stopped = 0;
      cleanup_output = 0; cleanup_tunnel = 0; cleanup_complete = 0;
      stale_state = 0; stale_cleanup_output = 0; stale_cleanup_tunnel = 0;
      stale_cleared = 0; stale_refused = 0; lock_refused = 0;
      sig_int = 0; sig_term = 0; sig_hup = 0;
      auth_line = 0; listening_line = 0;
    }
    /^tablet ready:/ { ready++; sess_idx++; next }
    /^started streaming to tablet/ {
      streaming++;
      if ($0 ~ /\(first frame: IDR\)/) idr++; else nonidr++;
      next
    }
    /^stream summary:/ {
      summaries++
      s = $0
      sub(/^stream summary: /, "", s)
      sf = next_num(s); s = REST
      smb = next_num(s); s = REST
      sdur = next_num(s); s = REST
      sfps = next_num(s)
      if (sf >= 0) { sum_frames += sf; last_sf = sf }
      if (smb >= 0) { sum_mb += smb; last_smb = smb }
      if (sdur >= 0) { sum_dur += sdur; last_sdur = sdur }
      if (sfps >= 0) last_sfps = sfps
      a = kv($0,"send_fps"); b = kv($0,"send_mbps"); c = kv($0,"capture_fps");
      d = kv($0,"capture_drops"); e = kv($0,"capture_to_send_avg_ms"); f = kv($0,"capture_to_send_max_ms");
      if (a < 0 || b < 0 || c < 0 || d < 0 || e < 0 || f < 0) summary_missing++;
      else { sm_frames = sf; sm_seconds = sdur; sm_send_fps = a; sm_send_mbps = b; sm_capture_fps = c; sm_capture_drops = d; sm_latavg = e; sm_latmax = f }
      next
    }
    /^tablet: / {
      line = $0
      sub(/^tablet: /, "", line)
      np = split(line, parts, /\|/)
      if (np >= 4) {
        s = parts[1]; fps = next_num(s)
        s = parts[2]; davg = next_num(s); s = REST; dmax = next_num(s)
        s = parts[3]; rec = next_num(s); s = REST; ren = next_num(s); s = REST; drp = next_num(s)
        codec = parts[4]
        sub(/^[ \t]+/, "", codec); sub(/[ \t]+$/, "", codec)
        if (fps >= 0 && davg >= 0 && dmax >= 0 && rec >= 0 && ren >= 0 && drp >= 0) {
          if (nstats == 0) {
            fps_min = fps; fps_max = fps; da_min = davg; da_max = davg; dm_min = dmax; dm_max = dmax;
            drop_first = drp;
          } else {
            if (fps < fps_min) fps_min = fps
            if (fps > fps_max) fps_max = fps
            if (davg < da_min) da_min = davg
            if (davg > da_max) da_max = davg
            if (dmax < dm_min) dm_min = dmax
            if (dmax > dm_max) dm_max = dmax
          }
          nstats++
          if (nstats == 5) drop_at5 = drp
          if (nstats == 15) drop_at15 = drp
          fps_sum += fps; da_sum += davg; dm_sum += dmax
          last_in = rec; last_ren = ren; last_drp = drp; last_codec = codec
          if (sess_idx > 0 && !(sess_idx in seen_stats)) { seen_stats[sess_idx] = 1; sessions_with_stats++ }
        }
      }
      next
    }
    /^stream: / {
      rlines++
      s = $0
      sub(/^stream: /, "", s)
      rfps = next_num(s); s = REST
      rmb = next_num(s); s = REST
      rframes = next_num(s); s = REST
      rkreq = next_num(s)
      a = kv($0,"send_fps"); b = kv($0,"send_mbps"); c = kv($0,"capture_fps");
      d = kv($0,"capture_drops_interval"); e = kv($0,"capture_to_send_avg_ms"); f = kv($0,"capture_to_send_max_ms");
      if (a < 0 || b < 0 || c < 0 || d < 0 || e < 0 || f < 0) missing_fields++
      if (rfps >= 0 && rmb >= 0) {
        if (rlines == 1) { all_rfps_min = rfps; all_rfps_max = rfps; all_rmbps_min = rmb; all_rmbps_max = rmb }
        else {
          if (rfps < all_rfps_min) all_rfps_min = rfps
          if (rfps > all_rfps_max) all_rfps_max = rfps
          if (rmb < all_rmbps_min) all_rmbps_min = rmb
          if (rmb > all_rmbps_max) all_rmbps_max = rmb
        }
        all_rfps_sum += rfps; all_rmbps_sum += rmb
      }
      if (rkreq >= 0) last_kreq = rkreq
      if (rlines > 3 && a >= 0 && b >= 0 && c >= 0 && d >= 0 && e >= 0 && f >= 0) {
        steady_n++
        vals_rfps[steady_n] = a; vals_rmbps[steady_n] = b; vals_cfps[steady_n] = c;
        vals_lat[steady_n] = e
        if (steady_n == 1) {
          s_rfps_min = a; s_rfps_max = a; s_rmbps_min = b; s_rmbps_max = b;
          s_cfps_min = c; s_cfps_max = c; s_latavg_min = e; s_latavg_max = e;
        } else {
          if (a < s_rfps_min) s_rfps_min = a
          if (a > s_rfps_max) s_rfps_max = a
          if (b < s_rmbps_min) s_rmbps_min = b
          if (b > s_rmbps_max) s_rmbps_max = b
          if (c < s_cfps_min) s_cfps_min = c
          if (c > s_cfps_max) s_cfps_max = c
          if (e < s_latavg_min) s_latavg_min = e
          if (e > s_latavg_max) s_latavg_max = e
        }
        s_rfps_sum += a; s_rmbps_sum += b; s_cfps_sum += c; s_latavg_sum += e;
        s_drops_sum += d; if (d > s_drops_max) s_drops_max = d;
        if (f > s_latmax_max) s_latmax_max = f
        if (f > 150.0) s_over150++
      }
      next
    }
    /^tablet requested a keyframe/ { keyreq++; next }
    /^encoder finished/ { ended++; next }
    /^tablet disconnected/ { disconnect++; next }
    /^encoder: started pid=/ { enc_started++; next }
    /^encoder: stopped pid=/ { enc_stopped++; next }
    /^capture: started / { cap_started++; next }
    /^capture: stopped / { cap_stopped++; next }
    /^output created:/ { output_created++; next }
    /^output configured:/ { output_configured++; next }
    /^state: / { state_lines++; next }
    /^auth token:/ { auth_line++; next }
    /^listening:/ { listening_line++; next }
    /^cleanup: removing output / { cleanup_output++; next }
    /^cleanup: removing tunnel / { cleanup_tunnel++; next }
    /^cleanup complete/ { cleanup_complete++; next }
    /^stale state: / { stale_state++; next }
    /^stale cleanup: removing output / { stale_cleanup_output++; next }
    /^stale cleanup: removing tunnel / { stale_cleanup_tunnel++; next }
    /^stale state cleared/ { stale_cleared++; next }
    /^stale state refused:|^stop: refused:|^status: .*refused/ { stale_refused++; next }
    /^lock: refused:/ { lock_refused++; next }
    /^signal: SIGINT received/ { sig_int++; next }
    /^signal: SIGTERM received/ { sig_term++; next }
    /^signal: SIGHUP received/ { sig_hup++; next }
    /^(error:|session ended with error|accept failed|rejected client)/ { errors++; next }
    /panicked/ { errors++; next }
    /^warning:/ { warnings++; next }
    END {
      printf "authenticated_sessions=%d\n", ready
      printf "streaming_sessions=%d\n", streaming
      printf "first_frame_idr=%d\n", idr
      printf "first_frame_non_idr=%d\n", nonidr
      printf "stream_summaries=%d\n", summaries
      printf "summary_frames_total=%.0f\n", sum_frames
      printf "summary_mb_total=%.2f\n", sum_mb
      printf "summary_duration_total=%.2f\n", sum_dur
      printf "last_summary_frames=%.0f\n", last_sf
      printf "last_summary_mb=%.2f\n", last_smb
      printf "last_summary_seconds=%.2f\n", last_sdur
      printf "last_summary_fps=%.2f\n", last_sfps
      printf "summary_missing_fields=%d\n", summary_missing
      printf "summary_send_fps=%.2f\n", sm_send_fps
      printf "summary_send_mbps=%.2f\n", sm_send_mbps
      printf "summary_capture_fps=%.2f\n", sm_capture_fps
      printf "summary_capture_drops=%.0f\n", sm_capture_drops
      printf "summary_capture_to_send_avg_ms=%.2f\n", sm_latavg
      printf "summary_capture_to_send_max_ms=%.2f\n", sm_latmax
      printf "stats_lines=%d\n", nstats
      printf "sessions_with_stats=%d\n", sessions_with_stats
      printf "shown_fps_min=%.2f\n", fps_min
      printf "shown_fps_avg=%.2f\n", (nstats > 0 ? fps_sum / nstats : 0)
      printf "shown_fps_max=%.2f\n", fps_max
      printf "decode_avg_ms_min=%.2f\n", da_min
      printf "decode_avg_ms_avg=%.2f\n", (nstats > 0 ? da_sum / nstats : 0)
      printf "decode_avg_ms_max=%.2f\n", da_max
      printf "decode_max_ms_min=%.2f\n", dm_min
      printf "decode_max_ms_avg=%.2f\n", (nstats > 0 ? dm_sum / nstats : 0)
      printf "decode_max_ms_max=%.2f\n", dm_max
      printf "last_frames_in=%d\n", last_in
      printf "last_rendered=%d\n", last_ren
      printf "last_dropped=%d\n", last_drp
      printf "first_stats_dropped=%d\n", drop_first
      printf "steady_state_drop_delta=%d\n", (nstats > 5 ? last_drp - drop_at5 : 0)
      printf "warmup15_drop_delta=%d\n", (nstats > 15 ? last_drp - drop_at15 : 0)
      printf "keyframe_requests=%d\n", keyreq
      printf "last_keyframe_request_total=%d\n", last_kreq
      printf "rate_lines=%d\n", rlines
      printf "rate_missing_fields=%d\n", missing_fields
      printf "rate_fps_min=%.2f\n", all_rfps_min
      printf "rate_fps_avg=%.2f\n", (rlines > 0 ? all_rfps_sum / rlines : 0)
      printf "rate_fps_max=%.2f\n", all_rfps_max
      printf "rate_mbps_min=%.2f\n", all_rmbps_min
      printf "rate_mbps_avg=%.2f\n", (rlines > 0 ? all_rmbps_sum / rlines : 0)
      printf "rate_mbps_max=%.2f\n", all_rmbps_max
      printf "steady_periodic_lines=%d\n", steady_n
      printf "steady_send_fps_min=%.2f\n", s_rfps_min
      printf "steady_send_fps_avg=%.2f\n", (steady_n > 0 ? s_rfps_sum / steady_n : 0)
      printf "steady_send_fps_max=%.2f\n", s_rfps_max
      printf "steady_send_mbps_min=%.2f\n", s_rmbps_min
      printf "steady_send_mbps_avg=%.2f\n", (steady_n > 0 ? s_rmbps_sum / steady_n : 0)
      printf "steady_send_mbps_max=%.2f\n", s_rmbps_max
      printf "steady_capture_fps_min=%.2f\n", s_cfps_min
      printf "steady_capture_fps_avg=%.2f\n", (steady_n > 0 ? s_cfps_sum / steady_n : 0)
      printf "steady_capture_fps_max=%.2f\n", s_cfps_max
      printf "steady_capture_drops_interval_sum=%.0f\n", s_drops_sum
      printf "steady_capture_drops_interval_max=%.0f\n", s_drops_max
      printf "steady_capture_drop_rate_pct=%.4f\n", (s_cfps_sum * 5.0 > 0 ? s_drops_sum / (s_cfps_sum * 5.0) * 100.0 : 0)
      printf "steady_latency_avg_ms_min=%.2f\n", s_latavg_min
      printf "steady_latency_avg_ms_avg=%.2f\n", (steady_n > 0 ? s_latavg_sum / steady_n : 0)
      printf "steady_latency_avg_ms_max=%.2f\n", s_latavg_max
      printf "steady_latency_max_ms=%.2f\n", s_latmax_max
      printf "steady_latency_over150_intervals=%d\n", s_over150
      if (steady_n > 0) {
        third = int(steady_n / 3); if (third < 1) third = 1
        e_sum = 0; e_n = 0; l_sum = 0; l_n = 0
        for (i = 1; i <= steady_n; i++) {
          if (i <= third) { e_sum += vals_lat[i]; e_n++ }
          if (i > steady_n - third) { l_sum += vals_lat[i]; l_n++ }
        }
        printf "steady_latency_first_third_avg_ms=%.2f\n", (e_n > 0 ? e_sum / e_n : 0)
        printf "steady_latency_last_third_avg_ms=%.2f\n", (l_n > 0 ? l_sum / l_n : 0)
      } else {
        printf "steady_latency_first_third_avg_ms=0.00\n"
        printf "steady_latency_last_third_avg_ms=0.00\n"
      }
      printf "encoder_finished_events=%d\n", ended
      printf "tablet_disconnects=%d\n", disconnect
      printf "host_error_lines=%d\n", errors
      printf "host_warning_lines=%d\n", warnings
      printf "last_codec=%s\n", last_codec
      printf "output_created_lines=%d\n", output_created
      printf "output_configured_lines=%d\n", output_configured
      printf "state_lines=%d\n", state_lines
      printf "auth_token_lines=%d\n", auth_line
      printf "listening_lines=%d\n", listening_line
      printf "encoder_started=%d\n", enc_started
      printf "encoder_stopped=%d\n", enc_stopped
      printf "capture_started=%d\n", cap_started
      printf "capture_stopped=%d\n", cap_stopped
      printf "cleanup_output=%d\n", cleanup_output
      printf "cleanup_tunnel=%d\n", cleanup_tunnel
      printf "cleanup_complete=%d\n", cleanup_complete
      printf "stale_state=%d\n", stale_state
      printf "stale_cleanup_output=%d\n", stale_cleanup_output
      printf "stale_cleanup_tunnel=%d\n", stale_cleanup_tunnel
      printf "stale_cleared=%d\n", stale_cleared
      printf "stale_refused=%d\n", stale_refused
      printf "lock_refused=%d\n", lock_refused
      printf "signal_sigint=%d\n", sig_int
      printf "signal_sigterm=%d\n", sig_term
      printf "signal_sighup=%d\n", sig_hup
    }
  ' "$log" > "$out" || true
}

analyze_logcat() { # logcat out_metrics
  local log="$1" out="$2"
  : > "$out"
  : > "$RUN_DIR/logcat-errors.txt"
  : > "$RUN_DIR/logcat-harmless.txt"
  : > "$RUN_DIR/logcat-display.txt"
  : > "$RUN_DIR/logcat-decoder.txt"
  : > "$RUN_DIR/logcat-app.txt"
  [[ -f "$log" ]] || return 0
  awk -v errfile="$RUN_DIR/logcat-errors.txt" \
      -v harmlessfile="$RUN_DIR/logcat-harmless.txt" \
      -v displayfile="$RUN_DIR/logcat-display.txt" \
      -v decoderfile="$RUN_DIR/logcat-decoder.txt" \
      -v appfile="$RUN_DIR/logcat-app.txt" '
    BEGIN {
      total = 0; decoder_errors = 0; fatal_crashes = 0; runtime_errors = 0;
      app_errors = 0; harmless = 0; decoder_lines = 0; stream_started = 0;
      display_lines = 0; display_entries = 0; display_ok = 0; display_fail = 0;
      decoder_warnings = 0; fatal_process_lines = 0; vtmain_fatal = 0;
      setfr_lines = 0; setfr_fail = 0; app_warnings = 0;
    }
    {
      total++
      prio = ""; tag = ""
      if (NF >= 6 && $5 ~ /^[VDIWEFAS]$/) {
        prio = $5
        tag = $6
        sub(/:$/, "", tag)
      }
      if (tag == "VTMain" || tag == "VTSession") print > appfile
      if (tag == "VTMain" && prio == "W") app_warnings++
      if ($0 ~ /MediaCodec: no metrics handle found/) {
        harmless++
        print > harmlessfile
        next
      }
      errline = 0
      if (index($0, "FATAL EXCEPTION") > 0 || index($0, "Fatal signal") > 0) {
        fatal_crashes++
        errline = 1
      }
      if (index($0, "Process: dev.virtualtablet") > 0) {
        fatal_process_lines++
        errline = 1
      }
      if (prio == "E" || prio == "F") {
        if (tag == "CCodec" || tag == "CCodecBuffers" || tag == "MediaCodec" || tag == "BLASTBufferQueue") {
          decoder_errors++
          errline = 1
        } else if (tag == "VTSession" || tag == "VTMain") {
          app_errors++
          errline = 1
          if (tag == "VTMain" && index($0, "fatal:") > 0) vtmain_fatal++
        } else if (tag == "AndroidRuntime") {
          runtime_errors++
          errline = 1
        }
      }
      if (errline) print > errfile
      if (prio ~ /^[WEF]$/ && (tag == "CCodec" || tag == "CCodecBuffers" || tag == "MediaCodec" || tag == "BLASTBufferQueue")) {
        if (prio == "W") decoder_warnings++
      }
      if (tag == "VTSession" && index($0, "decoder=") > 0) {
        decoder_lines++
        print > decoderfile
      }
      if (tag == "VTMain" && index($0, "stream started:") > 0) stream_started++
      if (tag == "VTMain" && index($0, "setFrameRate:") > 0) {
        setfr_lines++
        if (index($0, "setFrameRate: applied") > 0) {} else if (index($0, "setFrameRate: failed") > 0 || index($0, "setFrameRate: skipped") > 0) setfr_fail++
      }
      if (tag == "VTMain" && index($0, "applyRefreshRate:") > 0) {
        display_lines++
        print > displayfile
        if (index($0, "applyRefreshRate: stream=") > 0) display_entries++
        if ($0 ~ /applyRefreshRate: result=(requested|already-current) / && $0 ~ /@60(\.0)? Hz/ && $0 ~ /prefModeIdAttr=/) display_ok++
        if ($0 ~ /applyRefreshRate: result=(no-display|no-current-mode|no-supported-modes|no-matching-mode|failed)/ || $0 ~ /readback mismatch/) display_fail++
      }
    }
    END {
      printf "logcat_lines=%d\n", total
      printf "decoder_errors=%d\n", decoder_errors
      printf "decoder_warnings=%d\n", decoder_warnings
      printf "fatal_crashes=%d\n", fatal_crashes
      printf "runtime_errors=%d\n", runtime_errors
      printf "app_errors=%d\n", app_errors
      printf "app_warnings=%d\n", app_warnings
      printf "harmless_no_metrics_warnings=%d\n", harmless
      printf "decoder_lines=%d\n", decoder_lines
      printf "stream_started_logs=%d\n", stream_started
      printf "display_mode_lines=%d\n", display_lines
      printf "display_entry_lines=%d\n", display_entries
      printf "display_ok_results=%d\n", display_ok
      printf "display_failure_lines=%d\n", display_fail
      printf "set_frame_rate_lines=%d\n", setfr_lines
      printf "set_frame_rate_failures=%d\n", setfr_fail
      printf "fatal_process_lines=%d\n", fatal_process_lines
      printf "vtmain_fatal_lines=%d\n", vtmain_fatal
    }
  ' "$log" > "$out" || true
}

# ---------------------------------------------------------------------------
# Hyprland stimulus / cursor helpers
# ---------------------------------------------------------------------------
monitor_field() { # monitors_file output field
  python3 - "$1" "$2" "$3" <<'PY'
import json,sys
ms=json.load(open(sys.argv[1])); name=sys.argv[2]; field=sys.argv[3]
m=next((x for x in ms if x.get("name")==name), None)
if not m: sys.exit(1)
v=m.get(field)
print("" if v is None else v)
PY
}

focus_output() { # output
  local output="$1"
  log_command "hyprctl eval hl.dispatch(hl.dsp.focus({ monitor = \"$output\" }))"
  hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$output\" }))" >/dev/null 2>&1 || true
  FOCUS_CHANGED=1
}

move_cursor() { # x y
  local x="$1" y="$2"
  log_command "hyprctl eval hl.dispatch(hl.dsp.cursor.move({ x = $x, y = $y }))"
  hyprctl eval "hl.dispatch(hl.dsp.cursor.move({ x = $x, y = $y }))" >/dev/null 2>&1 || true
  CURSOR_MOVED=1
}

get_cursor_xy() {
  hyprctl cursorpos 2>/dev/null | awk -F, '{gsub(/[^0-9-]/,"",$1); gsub(/[^0-9-]/,"",$2); if ($1 != "" && $2 != "") print $1, $2}'
}

point_inside_monitor() { # x y vx vy vw vh
  awk -v x="$1" -v y="$2" -v vx="$3" -v vy="$4" -v vw="$5" -v vh="$6" 'BEGIN { exit !(x >= vx && x < vx + vw && y >= vy && y < vy + vh) }'
}

start_cursor_motion() { # output monitors_file
  local output="$1" mf="$2"
  local x y w h x1 y1 x2
  x="$(monitor_field "$mf" "$output" x)"
  y="$(monitor_field "$mf" "$output" y)"
  w="$(monitor_field "$mf" "$output" width)"
  h="$(monitor_field "$mf" "$output" height)"
  x1=$(( x + 80 ))
  x2=$(( x + w - 80 ))
  y1=$(( y + h / 2 ))
  (
    while :; do
      hyprctl eval "hl.dispatch(hl.dsp.cursor.move({ x = $x1, y = $y1 }))" >/dev/null 2>&1 || true
      sleep 0.025
      hyprctl eval "hl.dispatch(hl.dsp.cursor.move({ x = $x2, y = $y1 }))" >/dev/null 2>&1 || true
      sleep 0.025
    done
  ) &
  MOTION_PID=$!
  CURSOR_MOVED=1
}

write_window_scripts() {
  local sdir="$RUN_DIR/window-scripts"
  mkdir -p "$sdir"
  cat > "$sdir/static.sh" <<'SH'
#!/bin/sh
clear
printf '\033[?25l\n   VIRTUAL TABLET M2 VERIFICATION\n\n   STATIC TEXT 0123456789\n\n   READABLE WINDOW ON VIRTUAL OUTPUT\n'
while :; do sleep 60; done
SH
  cat > "$sdir/animated.sh" <<'SH'
#!/bin/sh
while :; do
  clear
  printf '\033[?25l\n   VIRTUAL TABLET M2 VERIFY\n\n   TIME %s\n\n   READABLE TEXT 0123456789\n' "$(date +%H:%M:%S.%3N)"
  sleep 1
done
SH
  chmod 755 "$sdir/static.sh" "$sdir/animated.sh"
}

start_vt_window() { # output mode(static|animated) tag
  local output="$1" mode="$2" tag="$3"
  local sdir="$RUN_DIR/window-scripts"
  write_window_scripts
  focus_output "$output"
  local title="VT_VERIFY_${tag}"
  log_command "foot -a $WINDOW_CLASS -T $title -o font=monospace:size=24 -e sh $sdir/$mode.sh &"
  foot -a "$WINDOW_CLASS" -T "$title" -o font=monospace:size=24 -e sh "$sdir/$mode.sh" > "$RUN_DIR/foot-$tag.log" 2>&1 &
  WINDOW_PID=$!
  local ok=0 i
  for i in $(seq 1 60); do
    if hyprctl -j clients 2>/dev/null | python3 -c 'import json,sys
cs=json.load(sys.stdin)
sys.exit(0 if any(c.get("class")==sys.argv[1] for c in cs) else 1)
' "$WINDOW_CLASS" 2>/dev/null; then
      ok=1; break
    fi
    sleep 0.1
  done
  if [[ "$ok" == "1" ]]; then
    hyprctl -j clients > "$RUN_DIR/clients-$tag.json" 2>/dev/null || true
    sleep 0.4
    pass "window_${tag}" "foot window class=$WINDOW_CLASS visible on output $output ($mode stimulus)"
  else
    hyprctl -j clients > "$RUN_DIR/clients-$tag.json" 2>/dev/null || true
    fail "window_${tag}" "foot window class=$WINDOW_CLASS did not appear within 6s (see foot-$tag.log)"
  fi
}

stop_vt_window() {
  close_window
}

write_protocol_client() { # path
  cat > "$1" <<'PY'
#!/usr/bin/env python3
import json, socket, struct, sys, time

def find_idr(payload):
    i = 0
    n = len(payload)
    while i + 3 <= n:
        if payload[i:i+4] == b"\x00\x00\x00\x01":
            if i + 4 < n and (payload[i+4] & 0x1f) == 5:
                return True
            i += 4
        elif payload[i:i+3] == b"\x00\x00\x01":
            if i + 3 < n and (payload[i+3] & 0x1f) == 5:
                return True
            i += 3
        else:
            i += 1
    return False

def main():
    if len(sys.argv) < 5:
        print("usage: protocol_client.py port token out_json max_seconds", file=sys.stderr)
        return 64
    port = int(sys.argv[1]); token = sys.argv[2]; out_json = sys.argv[3]
    max_seconds = float(sys.argv[4])
    res = {
        "port": port, "ok": False, "error": None, "stream_start": None,
        "sps_count": 0, "pps_count": 0, "frames": 0, "nonkey_frames": 0,
        "first_frame_key": None, "first_frame_idr": None,
        "sps_before_first_frame": 0, "pps_before_first_frame": 0,
        "bytes": 0, "elapsed_s": 0.0, "closed_by_eof": False, "timed_out": False,
        "first_frame_len": 0, "last_pts": None,
    }
    t0 = time.monotonic()
    s = None
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=5)
        s.settimeout(8)
        def send(obj):
            s.sendall((json.dumps(obj) + "\n").encode())
        def read_exact(n):
            buf = b""
            while len(buf) < n:
                chunk = s.recv(n - len(buf))
                if not chunk:
                    raise EOFError("eof")
                buf += chunk
            return buf
        def read_msg():
            h = read_exact(16)
            mtype, flags, reserved, length, pts = struct.unpack("<BBHIQ", h)
            if mtype == 0 or reserved != 0 or length > 16 * 1024 * 1024:
                raise ValueError(f"bad header type={mtype} reserved={reserved} len={length}")
            payload = read_exact(length) if length else b""
            return mtype, flags, pts, payload
        send({
            "type": "hello", "protocol": 1, "token": token,
            "device": {"manufacturer": "Verify", "model": "Loopback", "android_release": "14",
                       "sdk": 34, "display_width": 1200, "display_height": 1920, "refresh_hz": 60.0},
            "codecs": ["h264"],
        })
        mtype, flags, pts, payload = read_msg()
        if mtype != 16:
            raise ValueError(f"first host message type={mtype}, expected JSON stream_start")
        start = json.loads(payload.decode())
        if start.get("type") != "stream_start":
            raise ValueError(f"first host JSON is not stream_start: {start}")
        res["stream_start"] = start
        send({"type": "ready"})
        while True:
            elapsed = time.monotonic() - t0
            if elapsed >= max_seconds:
                res["timed_out"] = True
                break
            try:
                s.settimeout(min(8.0, max(0.5, max_seconds - elapsed)))
                mtype, flags, pts, payload = read_msg()
            except socket.timeout:
                res["timed_out"] = True
                break
            except EOFError:
                res["closed_by_eof"] = True
                break
            res["bytes"] += 16 + len(payload)
            if mtype == 1:
                res["sps_count"] += 1
            elif mtype == 2:
                res["pps_count"] += 1
            elif mtype == 3:
                if res["frames"] == 0:
                    res["first_frame_key"] = bool(flags & 1)
                    res["first_frame_idr"] = find_idr(payload)
                    res["first_frame_len"] = len(payload)
                    res["sps_before_first_frame"] = res["sps_count"]
                    res["pps_before_first_frame"] = res["pps_count"]
                res["frames"] += 1
                if flags & 1:
                    pass
                else:
                    res["nonkey_frames"] += 1
                res["last_pts"] = pts
            elif mtype == 16:
                pass
            else:
                raise ValueError(f"unexpected message type {mtype}")
    except Exception as exc:
        res["error"] = f"{type(exc).__name__}: {exc}"
    finally:
        res["elapsed_s"] = round(time.monotonic() - t0, 3)
        if s is not None:
            try: s.close()
            except Exception: pass
    start = res.get("stream_start") or {}
    color = start.get("color") or {}
    checks = [
        res["error"] is None,
        start.get("type") == "stream_start",
        start.get("protocol") == 1,
        start.get("codec") == "h264",
        start.get("profile") == "main",
        start.get("width") == 1920,
        start.get("height") == 1200,
        start.get("fps") == 60,
        str(start.get("source", "")).startswith("hyprland/"),
        color.get("primaries") == "bt709" and color.get("transfer") == "bt709" and color.get("matrix") == "bt709" and color.get("range") == "tv",
        res["sps_count"] == 1 and res["pps_count"] == 1,
        res["sps_before_first_frame"] == 1 and res["pps_before_first_frame"] == 1,
        res["frames"] > 0,
        res["first_frame_key"] is True,
        res["first_frame_idr"] is True,
    ]
    res["ok"] = all(checks)
    with open(out_json, "w") as f:
        json.dump(res, f, indent=2, sort_keys=True)
        f.write("\n")
    print(json.dumps({k: res[k] for k in ("ok","error","sps_count","pps_count","frames","first_frame_key","first_frame_idr","elapsed_s","closed_by_eof","timed_out","bytes")}))
    return 0 if res["ok"] else 2

if __name__ == "__main__":
    sys.exit(main())
PY
  chmod 755 "$1"
}

# ---------------------------------------------------------------------------
# Safety / script audit
# ---------------------------------------------------------------------------
script_audit() {
  local out="$RUN_DIR/script-audit.txt"
  python3 - "$SCRIPT_PATH" > "$out" <<'PY'
import sys
path = sys.argv[1]
text = open(path, encoding="utf-8").read()
patterns = [
    "reverse" + " --remove" + "-all",
    "reverse" + " --remove",
    "hyprctl" + " output " + "remove",
    "logcat" + " -c",
    "pk" + "ill",
    "kill" + "all",
]
found = []
for pat in patterns:
    if pat in text:
        found.append(pat)
for pat in found:
    print("FOUND " + pat)
print("audited=" + path)
print("forbidden_count=" + str(len(found)))
sys.exit(0 if not found else 1)
PY
  local rc=$?
  if [[ $rc -eq 0 ]]; then
    pass script_audit "no broad tunnel removal, direct output-removal, logcat clear, or broad kill patterns in $SCRIPT_PATH"
  else
    fail script_audit "forbidden pattern(s) found; see script-audit.txt"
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
    report "RESULT: PENDING ($pending_n pending check(s))"
    return 2
  fi
  report "RESULT: PASS ($warn_n warning(s))"
  return 0
}

# ---------------------------------------------------------------------------
# Record mode
# ---------------------------------------------------------------------------
ffprobe_check() { # label file min_frames max_frames
  local label="$1" file="$2" lo="$3" hi="$4"
  local probe="$RUN_DIR/ffprobe-$label.txt" perr="$RUN_DIR/ffprobe-$label.err"
  local frc=0
  set +e
  ffprobe -v error -select_streams v:0 -count_frames \
    -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
    -of default=nw=1 "$file" > "$probe" 2> "$perr"
  frc=$?
  set -e
  if [[ $frc -eq 0 ]]; then
    pass "record_${label}_ffprobe" "ffprobe exit 0"
  else
    fail "record_${label}_ffprobe" "ffprobe exit $frc: $(tr '\n' ' ' < "$perr")"
    return 0
  fi
  local codec profile width height pixfmt nframes crange cspace ctrans cprim
  codec="$(get_metric "$probe" codec_name || true)"
  profile="$(get_metric "$probe" profile || true)"
  width="$(get_metric "$probe" width || true)"
  height="$(get_metric "$probe" height || true)"
  pixfmt="$(get_metric "$probe" pix_fmt || true)"
  nframes="$(get_metric "$probe" nb_read_frames || true)"
  crange="$(get_metric "$probe" color_range || true)"
  cspace="$(get_metric "$probe" color_space || true)"
  ctrans="$(get_metric "$probe" color_transfer || true)"
  cprim="$(get_metric "$probe" color_primaries || true)"
  report "ffprobe [$label]: codec_name=${codec:-?} profile=${profile:-?} size=${width:-?}x${height:-?} pix_fmt=${pixfmt:-?} nb_read_frames=${nframes:-?} color_range=${crange:-?} color_space=${cspace:-?} color_transfer=${ctrans:-?} color_primaries=${cprim:-?}"
  if [[ "$codec" == "h264" ]]; then pass "record_${label}_codec" "codec_name=h264"; else fail "record_${label}_codec" "codec_name=${codec:-missing} (expected h264)"; fi
  if [[ "${profile,,}" == *main* ]]; then pass "record_${label}_profile" "profile=$profile"; else fail "record_${label}_profile" "profile=${profile:-missing} (expected Main)"; fi
  if [[ "$width" == "1920" && "$height" == "1200" ]]; then pass "record_${label}_dimensions" "1920x1200"; else fail "record_${label}_dimensions" "${width:-?}x${height:-?} (expected 1920x1200)"; fi
  if [[ "$pixfmt" == "yuv420p" ]]; then pass "record_${label}_pixfmt" "yuv420p"; else fail "record_${label}_pixfmt" "${pixfmt:-?} (expected yuv420p)"; fi
  if [[ "$crange" == "tv" && "$cspace" == "bt709" && "$ctrans" == "bt709" && "$cprim" == "bt709" ]]; then
    pass "record_${label}_color" "color_range=$crange color_space=$cspace color_transfer=$ctrans color_primaries=$cprim"
  else
    fail "record_${label}_color" "color_range=${crange:-?} color_space=${cspace:-?} color_transfer=${ctrans:-?} color_primaries=${cprim:-?} (expected tv/bt709/bt709/bt709)"
  fi
  if [[ "$nframes" =~ ^[0-9]+$ ]] && (( nframes >= lo && nframes <= hi )); then
    pass "record_${label}_frame_count" "nb_read_frames=$nframes (expected $lo..$hi)"
  else
    fail "record_${label}_frame_count" "nb_read_frames=${nframes:-missing} (expected $lo..$hi)"
  fi
}

log_clean_check() { # label logfile
  local label="$1" log="$2"
  local errfile="$RUN_DIR/host-errors-$label.txt"
  if grep -inE '(^|[^a-zA-Z])error:|panicked|failed to |session ended with error' "$log" > "$errfile" 2>/dev/null; then
    fail "record_${label}_log_clean" "$(wc -l < "$errfile" | tr -d ' ') error-like line(s) in $(basename "$log")"
    sed -n '1,10p' "$errfile" | sed 's/^/  /' | tee -a "$SUMMARY_FILE" >/dev/null
  else
    : > "$errfile"
    pass "record_${label}_log_clean" "no error-like lines in $(basename "$log")"
  fi
}

run_record_mode() {
  init_run_dir record
  report "=== Virtual Tablet M2 acceptance: record mode ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 0
  command -v ffprobe >/dev/null 2>&1 || die "ffprobe not found in PATH"

  local enc out log rc=0 probe expected_frame lo hi
  for enc in x264 vaapi; do
    out="$RUN_DIR/record-synthetic-$enc.h264"
    log="$RUN_DIR/host-synthetic-$enc.log"
    log_command "$HOST_BIN record --encoder $enc --out $out --seconds $RECORD_SECONDS"
    report "command: $HOST_BIN record --encoder $enc --out $out --seconds $RECORD_SECONDS"
    set +e
    timeout --signal=INT --kill-after=10 "$((RECORD_SECONDS + 60))" \
      "$HOST_BIN" record --encoder "$enc" --out "$out" --seconds "$RECORD_SECONDS" \
      > "$log" 2>&1
    rc=$?
    set -e
    if [[ $rc -eq 0 ]]; then pass "synthetic_${enc}_host_exit" "exit 0"; else fail "synthetic_${enc}_host_exit" "exit $rc (see host-synthetic-$enc.log)"; fi
    if [[ -s "$out" ]]; then pass "synthetic_${enc}_file" "size=$(stat -c %s "$out") bytes"; else fail "synthetic_${enc}_file" "record output missing/empty: $out"; fi
    expected_frame=$((RECORD_SECONDS * 60))
    lo=$((expected_frame - expected_frame * 5 / 100 - 1))
    hi=$((expected_frame + expected_frame * 5 / 100 + 1))
    ffprobe_check "synthetic-$enc" "$out" "$lo" "$hi"
    log_clean_check "synthetic-$enc" "$log"
  done

  local live_enc
  for live_enc in x264 vaapi; do
    out="$RUN_DIR/record-live-$live_enc.h264"
    log="$RUN_DIR/host-live-$live_enc.log"
    log_command "$HOST_BIN record --source hyprland --encoder $live_enc --out $out --seconds $LIVE_RECORD_SECONDS"
    report "command: $HOST_BIN record --source hyprland --encoder $live_enc --out $out --seconds $LIVE_RECORD_SECONDS"
    "$HOST_BIN" record --source hyprland --encoder "$live_enc" --out "$out" --seconds "$LIVE_RECORD_SECONDS" > "$log" 2>&1 &
    REC_PID=$!
    local tempout=""
    if wait_for_pattern_ms "$log" '^output created: vt-' 10000; then
      tempout="$(sed -n 's/^output created: //p' "$log" | head -1)"
      if [[ -n "$tempout" ]]; then
        snapshot_monitors "$RUN_DIR/monitors-live-$live_enc.json"
        check_monitors_created "$RUN_DIR/monitors-live-$live_enc.json" "$tempout" 1920 1200 60 1
        start_vt_window "$tempout" animated "record-live-$live_enc"
      else
        fail "live_${live_enc}_temp_output_marker" "missing temp output name in log"
      fi
    else
      fail "live_${live_enc}_temp_output_marker" "no output created marker within 10s"
    fi
    rc=0
    set +e
    wait "$REC_PID"; rc=$?
    set -e
    REC_PID=""
    stop_vt_window
    restore_focus_cursor
    if [[ $rc -eq 0 ]]; then pass "live_${live_enc}_host_exit" "exit 0"; else fail "live_${live_enc}_host_exit" "exit $rc (see host-live-$live_enc.log)"; fi
    if [[ -s "$out" ]]; then pass "live_${live_enc}_file" "size=$(stat -c %s "$out") bytes"; else fail "live_${live_enc}_file" "record output missing/empty: $out"; fi
    expected_frame=$((LIVE_RECORD_SECONDS * 60))
    lo=$((expected_frame * 40 / 100))
    hi=$((expected_frame + expected_frame * 12 / 100 + 2))
    ffprobe_check "live-$live_enc" "$out" "$lo" "$hi"
    local live_nframes
    live_nframes="$(get_metric "$RUN_DIR/ffprobe-live-$live_enc.txt" nb_read_frames || true)"
    if [[ "$live_nframes" =~ ^[0-9]+$ ]] && (( live_nframes * 100 >= expected_frame * 90 )); then
      pass "live_${live_enc}_frame_rate" "nb_read_frames=$live_nframes for ${LIVE_RECORD_SECONDS}s live record (>=90% of nominal $expected_frame)"
    else
      warn "live_${live_enc}_frame_rate" "nb_read_frames=${live_nframes:-missing} for ${LIVE_RECORD_SECONDS}s live record is below 90% of nominal $expected_frame (record deadline starts before first damage/window startup; see report risks)"
    fi
    log_clean_check "live-$live_enc" "$log"
    local tout
    tout="$(sed -n 's/^output created: //p' "$log" | head -1)"
    if [[ -n "$tout" ]] && grep -qF "cleanup: removing output $tout" "$log" && grep -q '^cleanup complete' "$log"; then
      pass "live_${live_enc}_temp_cleanup_log" "cleanup markers exact for $tout"
    else
      fail "live_${live_enc}_temp_cleanup_log" "missing exact temp-output cleanup markers"
    fi
    if grep -q '^record: attaching' "$log"; then fail "live_${live_enc}_no_attach" "unexpected attach marker without --output"; else pass "live_${live_enc}_no_attach" "temporary-output mode did not log attach"; fi
  done

  # Temp-output cleanup on encoder spawn failure.
  log="$RUN_DIR/host-live-fail.log"
  out="$RUN_DIR/record-live-fail.h264"
  log_command "$HOST_BIN record --source hyprland --encoder x264 --ffmpeg /nonexistent/vt-no-such-ffmpeg --out $out --seconds 1"
  set +e
  timeout --signal=INT --kill-after=5 20 "$HOST_BIN" record --source hyprland --encoder x264 \
    --ffmpeg /nonexistent/vt-no-such-ffmpeg --out "$out" --seconds 1 > "$log" 2>&1
  rc=$?
  set -e
  if [[ $rc -ne 0 ]]; then pass live_fail_exit "nonzero exit ($rc) as expected"; else fail live_fail_exit "expected failure exit, got 0"; fi
  if grep -qE '^output created: vt-' "$log" && grep -qE '^cleanup: removing output vt-' "$log" && grep -q '^cleanup complete' "$log"; then
    pass live_fail_cleanup_log "temp output created then exact cleanup logged on spawn failure"
  else
    fail live_fail_cleanup_log "missing temp output create/cleanup markers in host-live-fail.log"
  fi
  if grep -qiE 'failed to start|error:' "$log"; then pass live_fail_clear_error "clear error logged"; else fail live_fail_clear_error "no clear error in log"; fi

  local stray_hosts stray_ffmpeg classified
  classified="$(classify_procs)"
  stray_hosts="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_HOST" {print}')"
  stray_ffmpeg="$(printf '%s\n' "$classified" | awk -F'|' '$1 == "STRAY_ENCODER" {print}')"
  if [[ -z "$stray_hosts" && -z "$stray_ffmpeg" ]]; then
    pass record_no_lingering_process "no vt-host or vt encoder ffmpeg process remains"
  else
    fail record_no_lingering_process "lingering: ${stray_hosts} ${stray_ffmpeg}"
  fi

  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after ""
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after ""
  check_processes_after
  check_state_absent record_no_state_left
  script_audit

  local fin=0
  finish_run "record" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Output lifecycle mode
# ---------------------------------------------------------------------------
run_output_lifecycle_mode() {
  init_run_dir output-lifecycle
  report "=== Virtual Tablet M2 acceptance: output-lifecycle ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 0

  local host_log="$RUN_DIR/host-start.log"
  local t0 t_ready t_conf output port token
  t0="$(now_ms)"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0"
  report "command: $HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 > "$host_log" 2>&1 &
  HOST_PID=$!

  if ! wait_for_pattern_ms "$host_log" '^listening: 127\.0\.0\.1:' 10000 || ! wait_for_pattern_ms "$host_log" '^output configured:' 10000; then
    fail host_start_ready "host did not reach listening/configured within 10s: $(tail -n 5 "$host_log" 2>/dev/null | tr '\n' ';')"
    die "host did not become ready"
  fi
  t_ready="$(now_ms)"
  if ! pid_alive "$HOST_PID"; then
    fail host_alive_after_start "host exited early (see host-start.log)"
    die "host exited early"
  fi
  pass host_alive_after_start "host pid=$HOST_PID running"
  local ready_ms=$((t_ready - t0))
  if (( ready_ms <= 3000 )); then
    pass host_ready_within_3s "ready in ${ready_ms} ms"
  else
    fail host_ready_within_3s "ready took ${ready_ms} ms (>3000 ms)"
  fi

  local state="$RUNTIME_DIR/state.json"
  if [[ -f "$state" ]]; then
    cp -a "$state" "$RUN_DIR/state-running.json"
    pass state_file_created "state.json created at $state"
  else
    fail state_file_created "state.json missing at $state"
    die "state file missing"
  fi
  output="$(json_get "$RUN_DIR/state-running.json" output)"
  port="$(json_get "$RUN_DIR/state-running.json" port)"
  token="$(sed -n 's/^auth token: //p' "$host_log" | head -1)"
  if [[ -n "$token" && ${#token} -ge 32 ]]; then pass host_auth_token "token printed (${#token} hex chars)"; else fail host_auth_token "auth token missing/short"; fi
  grep -q "^listening: 127.0.0.1:$port\$" "$host_log" && pass host_listening_port "listening on 127.0.0.1:$port matches state" || fail host_listening_port "listening line does not match state port $port"
  check_state_running state_running_fields "$state" "$HOST_PID" "$output" "1920x1200@60" "$port" "-" "hyprland"
  grep -q "^output created: $output\$" "$host_log" && pass host_output_created_marker "output created: $output" || fail host_output_created_marker "missing/incorrect output created marker"
  grep -q "^output configured: $output mode=1920x1200@60 scale=1\$" "$host_log" && pass host_output_configured_marker "output configured marker exact" || fail host_output_configured_marker "missing/incorrect output configured marker"
  local oc_ms
  oc_ms="$(grep -c '^output created:' "$host_log" || true)"
  [[ "$oc_ms" == "1" ]] && pass host_single_output_created "exactly one output created marker" || fail host_single_output_created "output created marker count=$oc_ms"

  snapshot_monitors "$RUN_DIR/monitors-during.json"
  check_monitors_created "$RUN_DIR/monitors-during.json" "$output" 1920 1200 60 1

  # status running
  run_status_to "$RUN_DIR/status-running.txt" "$RUNTIME_DIR"
  check_status_contract status_running "$RUN_DIR/status-running.txt" running 0 "$HOST_PID" "$output" "1920x1200@60" "$port" "-" "hyprland" "no"

  # second start must fail without mutation
  local state_hash_before second_log="$RUN_DIR/second-start.log" second_rc=0
  state_hash_before="$(sha256sum "$state" | awk '{print $1}')"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 (second start)"
  set +e
  timeout 10 "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 > "$second_log" 2>&1
  second_rc=$?
  set -e
  if [[ $second_rc -ne 0 ]]; then pass second_start_refused "exit $second_rc"; else fail second_start_refused "second start exited 0 while lock held"; fi
  if grep -qi 'status' "$second_log" && grep -qi 'stop' "$second_log"; then pass second_start_message "error points to status/stop"; else fail second_start_message "message lacks status/stop guidance"; fi
  local state_hash_after
  state_hash_after="$(sha256sum "$state" | awk '{print $1}')"
  [[ "$state_hash_before" == "$state_hash_after" ]] && pass second_start_state_untouched "state.json unchanged" || fail second_start_state_untouched "state.json changed"
  snapshot_monitors "$RUN_DIR/monitors-second-start.json"
  python3 - "$RUN_DIR/monitors-during.json" "$RUN_DIR/monitors-second-start.json" <<'PY' && pass second_start_monitors_unchanged "monitor list/config unchanged by refused second start" || fail second_start_monitors_unchanged "monitors changed during refused second start"
import json,sys
a=json.load(open(sys.argv[1])); b=json.load(open(sys.argv[2]))
def norm(ms): return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale")) for m in ms}
sys.exit(0 if norm(a)==norm(b) else 1)
PY
  pid_alive "$HOST_PID" && pass first_host_still_alive "first host still alive after second-start refusal" || fail first_host_still_alive "first host died"

  # Real window + cursor capture differential
  start_vt_window "$output" static "output-static"
  local vx vy vw vh tx ty glx gly
  vx="$(monitor_field "$RUN_DIR/monitors-during.json" "$output" x)"
  vy="$(monitor_field "$RUN_DIR/monitors-during.json" "$output" y)"
  vw="$(monitor_field "$RUN_DIR/monitors-during.json" "$output" width)"
  vh="$(monitor_field "$RUN_DIR/monitors-during.json" "$output" height)"
  glx=$(( vx + vw / 2 ))
  gly=$(( vy + vh / 2 ))
  tx=$(( vw / 2 ))
  ty=$(( vh / 2 ))
  local cap_on="$RUN_DIR/cap-cursor-on" cap_off="$RUN_DIR/cap-cursor-off" cap_out="$RUN_DIR/cap-cursor-outside"
  local out_x out_y
  if [[ -n "$BASELINE_CURSOR_X" ]] && ! point_inside_monitor "$BASELINE_CURSOR_X" "$BASELINE_CURSOR_Y" "$vx" "$vy" "$vw" "$vh"; then
    out_x="$BASELINE_CURSOR_X"; out_y="$BASELINE_CURSOR_Y"
  else
    out_x=$(( vx - 100 )); out_y=$(( vy + 300 ))
  fi
  : > "$RUN_DIR/cursor-positions.txt"
  local attempt cursor_ok=0 rc_on=1 rc_off=1 rc_out=1
  local p_ax p_ay p_bx p_by p_cx p_cy p_dx p_dy p_ex p_ey p_fx p_fy
  for attempt in 1 2 3; do
    move_cursor "$glx" "$gly"
    sleep 0.25
    read -r p_ax p_ay <<< "$(get_cursor_xy || true)"
    set +e
    timeout --signal=INT --kill-after=5 20 "$HOST_BIN" capture --output "$output" --frames 2 --out-dir "$cap_on" --cursor on > "$RUN_DIR/capture-on.log" 2>&1
    rc_on=$?
    set -e
    read -r p_bx p_by <<< "$(get_cursor_xy || true)"
    read -r p_cx p_cy <<< "$(get_cursor_xy || true)"
    set +e
    timeout --signal=INT --kill-after=5 20 "$HOST_BIN" capture --output "$output" --frames 2 --out-dir "$cap_off" --cursor off > "$RUN_DIR/capture-off.log" 2>&1
    rc_off=$?
    set -e
    read -r p_dx p_dy <<< "$(get_cursor_xy || true)"
    move_cursor "$out_x" "$out_y"
    sleep 0.25
    read -r p_ex p_ey <<< "$(get_cursor_xy || true)"
    set +e
    timeout --signal=INT --kill-after=5 20 "$HOST_BIN" capture --output "$output" --frames 2 --out-dir "$cap_out" --cursor on > "$RUN_DIR/capture-outside.log" 2>&1
    rc_out=$?
    set -e
    read -r p_fx p_fy <<< "$(get_cursor_xy || true)"
    echo "attempt=$attempt target=($glx,$gly) outside=($out_x,$out_y) on_before=(${p_ax:-?},${p_ay:-?}) on_after=(${p_bx:-?},${p_by:-?}) off_before=(${p_cx:-?},${p_cy:-?}) off_after=(${p_dx:-?},${p_dy:-?}) outside_before=(${p_ex:-?},${p_ey:-?}) outside_after=(${p_fx:-?},${p_fy:-?})" >> "$RUN_DIR/cursor-positions.txt"
    if [[ $rc_on -eq 0 && $rc_off -eq 0 && $rc_out -eq 0 && -n "${p_ax:-}" && -n "${p_bx:-}" && -n "${p_cx:-}" && -n "${p_dx:-}" && -n "${p_ex:-}" && -n "${p_fx:-}" ]]; then
      if point_inside_monitor "$p_ax" "$p_ay" "$vx" "$vy" "$vw" "$vh" \
        && point_inside_monitor "$p_bx" "$p_by" "$vx" "$vy" "$vw" "$vh" \
        && point_inside_monitor "$p_cx" "$p_cy" "$vx" "$vy" "$vw" "$vh" \
        && point_inside_monitor "$p_dx" "$p_dy" "$vx" "$vy" "$vw" "$vh" \
        && ! point_inside_monitor "$p_ex" "$p_ey" "$vx" "$vy" "$vw" "$vh" \
        && ! point_inside_monitor "$p_fx" "$p_fy" "$vx" "$vy" "$vw" "$vh"; then
        if python3 - "$p_ax" "$p_ay" "$p_bx" "$p_by" "$p_cx" "$p_cy" "$p_dx" "$p_dy" <<'PY'
import sys
pts=[(int(sys.argv[i]),int(sys.argv[i+1])) for i in range(1,9,2)]
xs=[p[0] for p in pts]; ys=[p[1] for p in pts]
sys.exit(0 if max(xs)-min(xs)<=24 and max(ys)-min(ys)<=24 else 1)
PY
        then
          cursor_ok=1
          break
        fi
      fi
    fi
  done
  log_command "$HOST_BIN capture --output $output --frames 2 --out-dir $cap_on --cursor on"
  log_command "$HOST_BIN capture --output $output --frames 2 --out-dir $cap_off --cursor off"
  log_command "$HOST_BIN capture --output $output --frames 2 --out-dir $cap_out --cursor on (pointer outside output)"
  if [[ $rc_on -eq 0 && -f "$cap_on/frame-0000.ppm" && -f "$cap_on/frame-0001.ppm" ]]; then
    pass capture_cursor_on "capture --cursor on wrote 2 frames (rc=0)"
  else
    fail capture_cursor_on "capture --cursor on failed rc=$rc_on (see capture-on.log)"
  fi
  if [[ $rc_off -eq 0 && -f "$cap_off/frame-0000.ppm" && -f "$cap_off/frame-0001.ppm" ]]; then
    pass capture_cursor_off "capture --cursor off wrote 2 frames (rc=0)"
  else
    fail capture_cursor_off "capture --cursor off failed rc=$rc_off (see capture-off.log)"
  fi
  if [[ $rc_out -eq 0 && -f "$cap_out/frame-0000.ppm" ]]; then
    pass capture_cursor_outside "capture with pointer outside wrote frames (rc=0)"
  else
    fail capture_cursor_outside "capture outside failed rc=$rc_out"
  fi
  if [[ $cursor_ok -eq 1 ]]; then
    tx=$(( (p_ax + p_bx) / 2 - vx ))
    ty=$(( (p_ay + p_by) / 2 - vy ))
    pass cursor_pointer_placement "pointer stayed inside output during on/off captures and outside during outside capture (local target $tx,$ty; see cursor-positions.txt)"
  else
    fail cursor_pointer_placement "pointer did not remain inside output/still during captures (external cursor movement? see cursor-positions.txt)"
  fi

  if [[ -f "$cap_on/frame-0000.ppm" && -f "$cap_off/frame-0000.ppm" && -f "$cap_out/frame-0000.ppm" ]]; then
    if python3 - "$cap_on/frame-0000.ppm" "$cap_off/frame-0000.ppm" "$cap_off/frame-0001.ppm" "$cap_out/frame-0000.ppm" "$tx" "$ty" "$RUN_DIR" <<'PY'
import sys
outdir=sys.argv[7]
def read_ppm(path):
    data=open(path,'rb').read()
    parts=data.split(b'\n',3)
    if len(parts)<4 or parts[0]!=b'P6': raise ValueError('not P6')
    w,h=map(int,parts[1].split()[:2]); maxv=int(parts[2]); pixels=parts[3]
    if maxv!=255 or len(pixels)!=w*h*3: raise ValueError(f'bad ppm {w}x{h} len={len(pixels)}')
    return w,h,pixels
def box_diff(a,b,w,h,tx,ty,rad=96):
    n=0; minx=10**9; miny=10**9; maxx=-1; maxy=-1; sx=0; sy=0
    for y in range(max(0,ty-rad), min(h,ty+rad+1)):
        for x in range(max(0,tx-rad), min(w,tx+rad+1)):
            i=(y*w+x)*3
            if a[i]!=b[i] or a[i+1]!=b[i+1] or a[i+2]!=b[i+2]:
                n+=1; sx+=x; sy+=y
                if x<minx: minx=x
                if x>maxx: maxx=x
                if y<miny: miny=y
                if y>maxy: maxy=y
    return n, ((minx,miny,maxx,maxy) if n else None), ((sx/n,sy/n) if n else None)
try:
    w,h,on=read_ppm(sys.argv[1]); w2,h2,off=read_ppm(sys.argv[2]); w3,h3,off1=read_ppm(sys.argv[3]); w4,h4,outside=read_ppm(sys.argv[4])
    tx,ty=int(sys.argv[5]),int(sys.argv[6])
    static_diff=sum(1 for i in range(0,len(off),97) if off[i]!=off1[i])
    n_on,bbox_on,cent_on=box_diff(on,outside,w,h,tx,ty)
    n_off,bbox_off,cent_off=box_diff(off,outside,w,h,tx,ty)
    w_on_full = None
    white=sum(1 for i in range(0,len(off),3) if off[i]>180 and off[i+1]>180 and off[i+2]>180)
    nonblack=sum(1 for i in range(0,len(off),3*97) if off[i]>16 or off[i+1]>16 or off[i+2]>16)
    on_problems=[]
    if (w,h)!=(1920,1200): on_problems.append(f'dimensions={w}x{h}')
    if static_diff!=0: on_problems.append(f'static-off-frames-differ-sampled={static_diff}')
    if white<500: on_problems.append(f'white-pixels={white}')
    if nonblack<100: on_problems.append(f'nonblack-sampled={nonblack}')
    if n_on==0: on_problems.append('cursor not visible in on capture vs pointer-outside capture near tracked pointer')
    if n_on>w*h*0.05: on_problems.append(f'cursor diff too large ({n_on})')
    if bbox_on and cent_on:
        cx,cy=cent_on
        if abs(cx-tx)>64 or abs(cy-ty)>64:
            on_problems.append(f'cursor centroid={cent_on} far from tracked target=({tx},{ty})')
    else:
        on_problems.append('no cursor bbox difference')
    on_detail=(f"size={w}x{h} cursor_on_vs_outside_pixels={n_on} bbox={bbox_on} centroid={cent_on} target=({tx},{ty}) off_frames_stable={static_diff==0} white_pixels={white} nonblack_sampled={nonblack}; " + ('; '.join(on_problems) if on_problems else 'ok'))
    off_problems=[]
    if n_off!=0:
        off_problems.append(f'capture --cursor off still contains cursor pixels vs pointer-outside: {n_off} pixels bbox={bbox_off}')
    off_detail=(f"cursor_off_vs_outside_pixels={n_off} bbox={bbox_off}; " + ('; '.join(off_problems) if off_problems else 'ok'))
    open(outdir+'/cursor-on-verdict.txt','w').write(('FAIL ' if on_problems else 'PASS ')+on_detail+'\n')
    open(outdir+'/cursor-off-verdict.txt','w').write(('FAIL ' if off_problems else 'PASS ')+off_detail+'\n')
except Exception as exc:
    open(outdir+'/cursor-on-verdict.txt','w').write(f'FAIL exception: {type(exc).__name__}: {exc}\n')
    open(outdir+'/cursor-off-verdict.txt','w').write(f'FAIL exception: {type(exc).__name__}: {exc}\n')
PY
    then
      :
    else
      echo "FAIL exception: python cursor analysis failed" > "$RUN_DIR/cursor-on-verdict.txt"
      echo "FAIL exception: python cursor analysis failed" > "$RUN_DIR/cursor-off-verdict.txt"
    fi
    local on_verdict off_verdict
    on_verdict="$(cat "$RUN_DIR/cursor-on-verdict.txt" 2>/dev/null || echo 'FAIL missing verdict')"
    off_verdict="$(cat "$RUN_DIR/cursor-off-verdict.txt" 2>/dev/null || echo 'FAIL missing verdict')"
    if [[ "$on_verdict" == PASS* ]]; then
      pass capture_cursor_on_visible "${on_verdict#PASS }"
    else
      fail capture_cursor_on_visible "${on_verdict#FAIL }"
    fi
    if [[ "$off_verdict" == PASS* ]]; then
      pass capture_cursor_off_flag "${off_verdict#PASS }"
    else
      fail capture_cursor_off_flag "${off_verdict#FAIL }"
    fi
  else
    fail capture_cursor_on_visible "missing comparison frames"
    fail capture_cursor_off_flag "missing comparison frames"
  fi

  # Save PNG visual evidence
  local conv=""
  if command -v magick >/dev/null 2>&1; then conv="magick"; elif command -v convert >/dev/null 2>&1; then conv="convert"; fi
  if [[ -n "$conv" && -f "$cap_on/frame-0000.ppm" ]]; then
    "$conv" "$cap_on/frame-0000.ppm" "$RUN_DIR/capture-cursor-on.png" >/dev/null 2>&1 || true
    "$conv" "$cap_off/frame-0000.ppm" "$RUN_DIR/capture-cursor-off.png" >/dev/null 2>&1 || true
    if [[ -s "$RUN_DIR/capture-cursor-on.png" ]]; then pass capture_png "evidence PNG written: $RUN_DIR/capture-cursor-on.png"; else warn capture_png "PNG conversion failed"; fi
  fi
  stop_vt_window
  restore_focus_cursor

  # Attach record to existing output (must never remove it)
  start_vt_window "$output" animated "output-animated"
  local attach_out="$RUN_DIR/record-attach.h264" attach_log="$RUN_DIR/record-attach.log"
  local state_hash_attach
  state_hash_attach="$(sha256sum "$state" | awk '{print $1}')"
  log_command "$HOST_BIN record --source hyprland --output $output --width 1920 --height 1200 --cursor on --out $attach_out --seconds 3"
  set +e
  timeout --signal=INT --kill-after=10 30 "$HOST_BIN" record --source hyprland --output "$output" \
    --width 1920 --height 1200 --cursor on --out "$attach_out" --seconds 3 > "$attach_log" 2>&1
  local attach_rc=$?
  set -e
  if [[ $attach_rc -eq 0 ]]; then pass attach_record_exit "record attach exit 0"; else fail attach_record_exit "exit $attach_rc (see record-attach.log)"; fi
  if [[ -s "$attach_out" ]]; then pass attach_record_file "size=$(stat -c %s "$attach_out") bytes"; else fail attach_record_file "missing/empty $attach_out"; fi
  local expected_attach=180 lo_a hi_a
  lo_a=$((expected_attach * 40 / 100))
  hi_a=$((expected_attach + expected_attach * 12 / 100 + 2))
  ffprobe_check "attach" "$attach_out" "$lo_a" "$hi_a"
  local attach_nframes
  attach_nframes="$(get_metric "$RUN_DIR/ffprobe-attach.txt" nb_read_frames || true)"
  if [[ "$attach_nframes" =~ ^[0-9]+$ ]] && (( attach_nframes * 100 >= expected_attach * 90 )); then
    pass record_attach_frame_rate "nb_read_frames=$attach_nframes for 3s attach record (>=90% of nominal $expected_attach)"
  else
    warn record_attach_frame_rate "nb_read_frames=${attach_nframes:-missing} for 3s attach record below 90% of nominal $expected_attach"
  fi
  grep -q "^record: attaching to existing output $output" "$attach_log" && pass attach_record_log "attach marker exact" || fail attach_record_log "missing attach marker"
  if grep -q '^cleanup: removing output' "$attach_log"; then fail attach_record_no_remove "attach log shows output removal"; else pass attach_record_no_remove "attach did not remove existing output"; fi
  snapshot_monitors "$RUN_DIR/monitors-after-attach.json"
  if python3 - "$RUN_DIR/monitors-after-attach.json" "$output" <<'PY'
import json,sys
ms=json.load(open(sys.argv[1]))
sys.exit(0 if any(m.get("name")==sys.argv[2] for m in ms) else 1)
PY
  then pass attach_output_preserved "output $output still present in monitors after attach record"; else fail attach_output_preserved "output disappeared after attach"; fi
  [[ "$(sha256sum "$state" | awk '{print $1}')" == "$state_hash_attach" ]] && pass attach_state_unchanged "state.json unchanged" || fail attach_state_unchanged "state.json changed"
  stop_vt_window
  restore_focus_cursor

  # Stop running host via vt-host stop
  local stop_start stop_rc=0 elapsed_stop
  stop_start="$(now_ms)"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR stop"
  set +e
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-running.log" 2>&1
  stop_rc=$?
  set -e
  if [[ $stop_rc -eq 0 ]]; then pass stop_running_exit "vt-host stop exit 0"; else fail stop_running_exit "exit $stop_rc (see stop-running.log)"; fi
  grep -q "^stop: stopping pid=$HOST_PID output=$output\$" "$RUN_DIR/stop-running.log" && pass stop_running_log "stop log identifies exact pid/output" || fail stop_running_log "unexpected stop log: $(tr '\n' ';' < "$RUN_DIR/stop-running.log")"
  if ! wait_pid_gone_ms "$HOST_PID" 5000; then
    fail stop_host_exit_bounded "host still alive 5s after stop"
  else
    pass stop_host_exit_bounded "host exited within 5s of stop"
  fi
  local host_rc=0
  set +e
  wait "$HOST_PID"; host_rc=$?
  set -e
  HOST_PID=""
  elapsed_stop=$(( $(now_ms) - stop_start ))
  if [[ $host_rc -eq 0 ]]; then pass stop_host_exit_code "host exit 0 ($elapsed_stop ms)"; else fail stop_host_exit_code "host exit $host_rc"; fi
  if (( elapsed_stop <= 5000 )); then pass stop_bounded_5s "stop+host exit ${elapsed_stop} ms <= 5000 ms"; else fail stop_bounded_5s "stop+host exit ${elapsed_stop} ms > 5000 ms"; fi
  if grep -q '^signal: SIGTERM received' "$host_log"; then pass stop_sent_sigterm "host logged SIGTERM"; else fail stop_sent_sigterm "host did not log SIGTERM"; fi
  grep -q "^cleanup: removing output $output\$" "$host_log" && pass cleanup_output_marker "cleanup removing exact output $output" || fail cleanup_output_marker "missing exact output cleanup marker"
  grep -q '^cleanup complete' "$host_log" && pass cleanup_complete_marker "cleanup complete logged" || fail cleanup_complete_marker "cleanup complete missing"
  check_state_absent stop_state_removed
  run_status_to "$RUN_DIR/status-after-stop.txt" "$RUNTIME_DIR"
  check_status_contract status_after_stop "$RUN_DIR/status-after-stop.txt" stopped 3 "" "" "" "" "" "" ""
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR stop (idempotent)"
  set +e
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-idempotent.log" 2>&1
  local stop2_rc=$?
  set -e
  [[ $stop2_rc -eq 0 ]] && pass stop_idempotent_exit "second stop exit 0" || fail stop_idempotent_exit "second stop exit $stop2_rc"
  check_logged_children_gone "$host_log"
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after "$output"
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after ""

  # Startup failure cleanup (invalid ADB device after output creation)
  local fail_log="$RUN_DIR/startup-fail.log" fail_rc=0
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --port 0 --device VT_NO_SUCH_DEVICE"
  set +e
  timeout 20 "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --port 0 --device VT_NO_SUCH_DEVICE > "$fail_log" 2>&1
  fail_rc=$?
  set -e
  if [[ $fail_rc -ne 0 ]]; then pass startup_fail_exit "nonzero exit ($fail_rc)"; else fail startup_fail_exit "expected nonzero exit"; fi
  grep -qiE 'ADB device.*not found|error:' "$fail_log" && pass startup_fail_message "clear error logged" || fail startup_fail_message "no clear error in startup-fail.log"
  if grep -qE '^output created: vt-' "$fail_log" && grep -qE '^cleanup: removing output vt-' "$fail_log" && grep -q '^cleanup complete' "$fail_log"; then
    pass startup_fail_cleanup_log "output created then exact cleanup logged on failed startup"
  else
    fail startup_fail_cleanup_log "missing create/cleanup markers in startup-fail.log"
  fi
  check_state_absent startup_fail_state_removed
  snapshot_monitors "$RUN_DIR/monitors-after-fail.json"
  if python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-after-fail.json" <<'PY'
import json,sys
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale"),m.get("transform")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) else 1)
PY
  then pass startup_fail_monitors_cleaned "monitors match baseline after failed startup"; else fail startup_fail_monitors_cleaned "monitors differ from baseline after failed startup"; fi
  snapshot_reverse "$RUN_DIR/reverse-after-fail.txt"
  if python3 - "$RUN_DIR/reverse-before.txt" "$RUN_DIR/reverse-after-fail.txt" <<'PY'
import sys
def lines(p): return [l.strip() for l in open(p) if l.strip()]
sys.exit(0 if set(lines(sys.argv[1])) <= set(lines(sys.argv[2])) else 1)
PY
  then pass startup_fail_reverse_preserved "pre-existing reverse mappings preserved"; else fail startup_fail_reverse_preserved "reverse mapping changed"; fi

  # Test-pattern regression (no Hyprland output side effects)
  local tp_log="$RUN_DIR/test-pattern.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source test-pattern --no-adb --port 0"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source test-pattern --no-adb --port 0 > "$tp_log" 2>&1 &
  HOST_PID=$!
  if wait_for_pattern_ms "$tp_log" '^listening: 127\.0\.0\.1:' 10000; then
    pass test_pattern_start "test-pattern --no-adb started and listening"
  else
    fail test_pattern_start "test-pattern did not start"
  fi
  snapshot_monitors "$RUN_DIR/monitors-test-pattern.json"
  if python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-test-pattern.json" <<'PY'
import json,sys
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) else 1)
PY
  then pass test_pattern_no_output "no Hyprland output side effects during test-pattern run"; else fail test_pattern_no_output "monitors changed during test-pattern run"; fi
  if [[ -f "$RUNTIME_DIR/state.json" ]]; then
    local tp_state="$RUNTIME_DIR/state.json"
    if python3 - "$tp_state" <<'PY'
import json,sys
st=json.load(open(sys.argv[1]))
ok = st.get("source")=="test-pattern" and st.get("output") is None and st.get("output_created") is False and st.get("tunnel_added") is False
print("state:", st.get("source"), st.get("output"), st.get("output_created"), st.get("tunnel_added"))
sys.exit(0 if ok else 1)
PY
    then pass test_pattern_state "state source=test-pattern no output/tunnel"; else fail test_pattern_state "unexpected test-pattern state"; fi
  else
    fail test_pattern_state "state missing during test-pattern run"
  fi
  if pid_alive "$HOST_PID"; then
    local tp_t0 tp_rc=0
    tp_t0="$(now_ms)"
    kill -INT "$HOST_PID" 2>/dev/null || true
    if wait_pid_gone_ms "$HOST_PID" 5000; then pass test_pattern_sigint_bounded "exited within 5s"; else fail test_pattern_sigint_bounded "did not exit within 5s"; fi
    set +e
    wait "$HOST_PID"; tp_rc=$?
    set -e
    HOST_PID=""
    [[ $tp_rc -eq 0 ]] && pass test_pattern_sigint_exit "exit 0" || fail test_pattern_sigint_exit "exit $tp_rc"
  else
    fail test_pattern_sigint_exit "test-pattern host died before SIGINT"
  fi
  check_state_absent test_pattern_state_removed
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after ""
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after ""
  check_processes_after
  run_status_to "$RUN_DIR/status-final.txt" "$RUNTIME_DIR"
  check_status_contract status_final "$RUN_DIR/status-final.txt" stopped 3 "" "" "" "" "" "" ""
  script_audit

  local fin=0
  finish_run "output-lifecycle" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Loopback mode (no ADB, local protocol client)
# ---------------------------------------------------------------------------
run_loopback_mode() {
  init_run_dir loopback
  report "=== Virtual Tablet M2 acceptance: loopback (--no-adb live) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 0
  command -v python3 >/dev/null 2>&1 || die "python3 required"
  write_protocol_client "$RUN_DIR/protocol_client.py"

  local host_log="$RUN_DIR/host.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 --seconds 6"
  report "command: $HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 --seconds 6"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 --seconds 6 > "$host_log" 2>&1 &
  HOST_PID=$!
  if ! wait_for_pattern_ms "$host_log" '^listening: 127\.0\.0\.1:' 10000 || ! wait_for_pattern_ms "$host_log" '^output configured:' 10000; then
    fail loopback_host_start "host did not become ready"
    die "loopback host did not become ready"
  fi
  pid_alive "$HOST_PID" && pass loopback_host_start "host running pid=$HOST_PID" || { fail loopback_host_start "host died"; die "host died"; }
  local state="$RUNTIME_DIR/state.json" output port token
  cp -a "$state" "$RUN_DIR/state-running.json" 2>/dev/null || true
  output="$(json_get "$RUN_DIR/state-running.json" output)"
  port="$(json_get "$RUN_DIR/state-running.json" port)"
  token="$(sed -n 's/^auth token: //p' "$host_log" | head -1)"
  check_state_running loopback_state "$state" "$HOST_PID" "$output" "1920x1200@60" "$port" "-" "hyprland"
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  check_monitors_created "$RUN_DIR/monitors-during.json" "$output" 1920 1200 60 1
  start_vt_window "$output" animated "loopback"

  local s i rc
  for s in 1 2 3; do
    local cjson="$RUN_DIR/client-session-$s.json" clog="$RUN_DIR/client-session-$s.log"
    log_command "python3 $RUN_DIR/protocol_client.py $port <token> $cjson 12"
    set +e
    timeout --signal=TERM --kill-after=5 25 python3 "$RUN_DIR/protocol_client.py" "$port" "$token" "$cjson" 12 > "$clog" 2>&1
    rc=$?
    set -e
    if [[ $rc -eq 0 ]]; then
      pass "loopback_session_${s}_protocol" "handshake/SPS/PPS/IDR/frames valid: $(cat "$clog")"
    else
      fail "loopback_session_${s}_protocol" "rc=$rc: $(cat "$clog" 2>/dev/null | tail -2 | tr '\n' ' ')"
    fi
    snapshot_monitors "$RUN_DIR/monitors-after-session-$s.json"
    if python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-after-session-$s.json" "$output" <<'PY'
import json,sys
b=json.load(open(sys.argv[1])); a=json.load(open(sys.argv[2])); out=sys.argv[3]
bm={m.get("name") for m in b}; am={m.get("name"):m for m in a}
ok = set(bm) <= set(am) and out in am and set(am)-set(bm)=={out}
m=am.get(out,{})
ok = ok and m.get("width")==1920 and m.get("height")==1200 and abs(m.get("refreshRate",0)-60)<=0.5 and m.get("scale")==1
sys.exit(0 if ok else 1)
PY
    then
      pass "loopback_output_persists_session_$s" "output $output present and unchanged after session $s"
    else
      fail "loopback_output_persists_session_$s" "output $output missing/changed after session $s"
    fi
    cp -a "$state" "$RUN_DIR/state-after-session-$s.json" 2>/dev/null || true
    pid_alive "$HOST_PID" && pass "loopback_host_alive_after_$s" "host still running between sessions" || { fail "loopback_host_alive_after_$s" "host died after session $s"; break; }
    local summaries
    summaries="$(grep -c '^stream summary:' "$host_log" || true)"
    [[ "$summaries" -ge "$s" ]] && pass "loopback_summary_$s" "stream summary $s logged" || fail "loopback_summary_$s" "summary $s missing (count=$summaries)"
  done

  stop_vt_window
  restore_focus_cursor
  local t0 t_stop
  t0="$(now_ms)"
  kill -INT "$HOST_PID" 2>/dev/null || true
  if wait_pid_gone_ms "$HOST_PID" 5000; then pass loopback_sigint_bounded "host exited within 5s"; else fail loopback_sigint_bounded "host did not exit within 5s"; fi
  local host_rc=0
  set +e
  wait "$HOST_PID"; host_rc=$?
  set -e
  HOST_PID=""
  t_stop=$(( $(now_ms) - t0 ))
  [[ $host_rc -eq 0 ]] && pass loopback_sigint_exit "exit 0 (${t_stop} ms)" || fail loopback_sigint_exit "exit $host_rc"
  grep -q '^signal: SIGINT received' "$host_log" && pass loopback_signal_log "SIGINT marker logged" || fail loopback_signal_log "missing SIGINT marker"
  grep -q "^cleanup: removing output $output\$" "$host_log" && pass loopback_cleanup_output "cleanup exact output marker" || fail loopback_cleanup_output "missing cleanup output marker"
  grep -q '^cleanup complete' "$host_log" && pass loopback_cleanup_complete "cleanup complete logged" || fail loopback_cleanup_complete "missing cleanup complete"
  check_state_absent loopback_state_removed
  run_status_to "$RUN_DIR/status-after.txt" "$RUNTIME_DIR"
  check_status_contract loopback_status_after "$RUN_DIR/status-after.txt" stopped 3 "" "" "" "" "" "" ""
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after "$output"
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after ""
  check_processes_after
  check_logged_children_gone "$host_log"
  parse_host_log "$host_log" "$RUN_DIR/host-metrics.txt"
  python3 - "$RUN_DIR/client-session-1.json" "$RUN_DIR/client-session-2.json" "$RUN_DIR/client-session-3.json" <<'PY'
import json,sys
for p in sys.argv[1:]:
    d=json.load(open(p))
    print(f"{p}: ok={d.get('ok')} frames={d.get('frames')} sps={d.get('sps_count')} pps={d.get('pps_count')} first_key={d.get('first_frame_key')} first_idr={d.get('first_frame_idr')} elapsed={d.get('elapsed_s')} eof={d.get('closed_by_eof')} timed_out={d.get('timed_out')}")
PY
  script_audit
  local fin=0
  finish_run "loopback" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Lifecycle mode
# ---------------------------------------------------------------------------
run_lifecycle_mode() {
  init_run_dir lifecycle
  report "=== Virtual Tablet M2 acceptance: lifecycle ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 1
  command -v python3 >/dev/null 2>&1 || die "python3 required"
  write_protocol_client "$RUN_DIR/protocol_client.py"

  # Empty runtime dir status/stop matrix on isolated directory
  local empty_dir="$RUN_DIR/empty-runtime"
  mkdir -p "$empty_dir"
  run_status_to "$RUN_DIR/status-empty.txt" "$empty_dir"
  check_status_contract status_empty "$RUN_DIR/status-empty.txt" stopped 3 "" "" "" "" "" "" ""
  local stop_rc=0
  set +e
  "$HOST_BIN" --runtime-dir "$empty_dir" stop > "$RUN_DIR/stop-empty-1.log" 2>&1
  stop_rc=$?
  set -e
  [[ $stop_rc -eq 0 ]] && pass stop_empty_1 "stop on empty runtime dir exit 0" || fail stop_empty_1 "exit $stop_rc"
  set +e
  "$HOST_BIN" --runtime-dir "$empty_dir" stop > "$RUN_DIR/stop-empty-2.log" 2>&1
  stop_rc=$?
  set -e
  [[ $stop_rc -eq 0 ]] && pass stop_empty_2 "idempotent stop exit 0" || fail stop_empty_2 "exit $stop_rc"
  [[ ! -e "$empty_dir/state.json" ]] && pass stop_empty_no_state "stop created no state" || fail stop_empty_no_state "state.json unexpectedly created"

  # Idle live signals: SIGINT/SIGTERM/SIGHUP
  local sig name
  for sig in INT TERM HUP; do
    case "$sig" in INT) name=SIGINT;; TERM) name=SIGTERM;; HUP) name=SIGHUP;; esac
    local log="$RUN_DIR/host-idle-$name.log"
    log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 (idle $name)"
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 > "$log" 2>&1 &
    HOST_PID=$!
    if ! wait_for_pattern_ms "$log" '^listening: 127\.0\.0\.1:' 10000; then
      fail "idle_${name}_start" "host did not start"
      kill -KILL "$HOST_PID" 2>/dev/null || true
      wait "$HOST_PID" 2>/dev/null || true
      HOST_PID=""
      continue
    fi
    local state="$RUNTIME_DIR/state.json" out port t0 rc=0
    out="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$state")"
    port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$state")"
    snapshot_monitors "$RUN_DIR/monitors-idle-$name-during.json"
    python3 - "$RUN_DIR/monitors-idle-$name-during.json" "$out" <<'PY' >/dev/null 2>&1 || true
import json,sys
ms=json.load(open(sys.argv[1])); sys.exit(0 if any(m.get("name")==sys.argv[2] for m in ms) else 1)
PY
    t0="$(now_ms)"
    kill -"$sig" "$HOST_PID" 2>/dev/null || true
    if wait_pid_gone_ms "$HOST_PID" 5000; then pass "idle_${name}_bounded" "exited within 5s"; else fail "idle_${name}_bounded" "did not exit within 5s"; fi
    set +e
    wait "$HOST_PID"; rc=$?
    set -e
    HOST_PID=""
    local dt=$(( $(now_ms) - t0 ))
    [[ $rc -eq 0 ]] && pass "idle_${name}_exit" "exit 0 (${dt} ms)" || fail "idle_${name}_exit" "exit $rc"
    grep -q "^signal: $name received" "$log" && pass "idle_${name}_marker" "signal marker logged" || fail "idle_${name}_marker" "missing signal marker"
    grep -q "^cleanup: removing output $out\$" "$log" && pass "idle_${name}_cleanup_output" "exact output cleanup marker" || fail "idle_${name}_cleanup_output" "missing exact output cleanup"
    grep -q '^cleanup complete' "$log" && pass "idle_${name}_cleanup_complete" "cleanup complete logged" || fail "idle_${name}_cleanup_complete" "cleanup complete missing"
    check_state_absent "idle_${name}_state_removed"
    snapshot_monitors "$RUN_DIR/monitors-idle-$name-after.json"
    python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-idle-$name-after.json" "$out" <<'PY' && pass "idle_${name}_monitors_restored" "output removed and baseline outputs preserved" || fail "idle_${name}_monitors_restored" "monitor mismatch after idle $name"
import json,sys
b=json.load(open(sys.argv[1])); a=json.load(open(sys.argv[2])); out=sys.argv[3]
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale"),m.get("transform")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) and out not in {m.get("name") for m in a} else 1)
PY
    snapshot_reverse "$RUN_DIR/reverse-idle-$name-after.txt"
    if python3 - "$RUN_DIR/reverse-before.txt" "$RUN_DIR/reverse-idle-$name-after.txt" <<'PY'
import sys
def lines(p): return [l.strip() for l in open(p) if l.strip()]
sys.exit(0 if set(lines(sys.argv[1])) <= set(lines(sys.argv[2])) else 1)
PY
    then pass "idle_${name}_reverse_preserved" "reverse mappings preserved"; else fail "idle_${name}_reverse_preserved" "reverse mapping changed"; fi
    run_status_to "$RUN_DIR/status-idle-$name.txt" "$RUNTIME_DIR"
    check_status_contract "idle_${name}_status_after" "$RUN_DIR/status-idle-$name.txt" stopped 3 "" "" "" "" "" "" ""
  done

  # Streaming signals through loopback client: SIGINT/SIGTERM/SIGHUP
  for sig in INT TERM HUP; do
    case "$sig" in INT) name=SIGINT;; TERM) name=SIGTERM;; HUP) name=SIGHUP;; esac
    local log="$RUN_DIR/host-stream-$name.log"
    log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 --seconds 30 (streaming $name)"
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 --seconds 30 > "$log" 2>&1 &
    HOST_PID=$!
    if ! wait_for_pattern_ms "$log" '^listening: 127\.0\.0\.1:' 10000 || ! wait_for_pattern_ms "$log" '^output configured:' 10000; then
      fail "stream_${name}_start" "host did not start"
      kill -KILL "$HOST_PID" 2>/dev/null || true; wait "$HOST_PID" 2>/dev/null || true; HOST_PID=""
      continue
    fi
    local state="$RUNTIME_DIR/state.json" out port token cjson="$RUN_DIR/stream-$name-client.json" clog="$RUN_DIR/stream-$name-client.log"
    out="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$state")"
    port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$state")"
    token="$(sed -n 's/^auth token: //p' "$log" | head -1)"
    cp -a "$state" "$RUN_DIR/state-stream-$name.json"
    start_vt_window "$out" animated "stream-$name"
    python3 "$RUN_DIR/protocol_client.py" "$port" "$token" "$cjson" 20 > "$clog" 2>&1 &
    CLIENT_PID=$!
    if wait_for_pattern_ms "$log" '^started streaming to tablet' 8000; then
      pass "stream_${name}_started" "streaming session started"
    else
      fail "stream_${name}_started" "streaming did not start within 8s"
    fi
    sleep 1
    snapshot_monitors "$RUN_DIR/monitors-stream-$name-during.json"
    local t0 rc=0
    t0="$(now_ms)"
    kill -"$sig" "$HOST_PID" 2>/dev/null || true
    if wait_pid_gone_ms "$HOST_PID" 5000; then pass "stream_${name}_bounded" "exited within 5s"; else fail "stream_${name}_bounded" "did not exit within 5s"; fi
    set +e
    wait "$HOST_PID"; rc=$?
    set -e
    HOST_PID=""
    local dt=$(( $(now_ms) - t0 ))
    [[ $rc -eq 0 ]] && pass "stream_${name}_exit" "exit 0 (${dt} ms)" || fail "stream_${name}_exit" "exit $rc"
    if [[ -n "$CLIENT_PID" ]]; then
      if wait_pid_gone_ms "$CLIENT_PID" 3000; then :; else kill -TERM "$CLIENT_PID" 2>/dev/null || true; fi
      wait "$CLIENT_PID" 2>/dev/null || true
      CLIENT_PID=""
    fi
    stop_vt_window
    restore_focus_cursor
    grep -q "^signal: $name received" "$log" && pass "stream_${name}_marker" "signal marker logged" || fail "stream_${name}_marker" "missing signal marker"
    grep -q '^stream summary:' "$log" && pass "stream_${name}_summary" "stream summary emitted on signal" || fail "stream_${name}_summary" "missing stream summary"
    grep -q "^cleanup: removing output $out\$" "$log" && pass "stream_${name}_cleanup_output" "exact output cleanup marker" || fail "stream_${name}_cleanup_output" "missing exact output cleanup"
    grep -q '^cleanup complete' "$log" && pass "stream_${name}_cleanup_complete" "cleanup complete logged" || fail "stream_${name}_cleanup_complete" "cleanup complete missing"
    check_logged_children_gone "$log"
    check_state_absent "stream_${name}_state_removed"
    snapshot_monitors "$RUN_DIR/monitors-stream-$name-after.json"
    python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-stream-$name-after.json" "$out" <<'PY' && pass "stream_${name}_monitors_restored" "output removed and baseline outputs preserved" || fail "stream_${name}_monitors_restored" "monitor mismatch after streaming $name"
import json,sys
b=json.load(open(sys.argv[1])); a=json.load(open(sys.argv[2])); out=sys.argv[3]
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale"),m.get("transform")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) and out not in {m.get("name") for m in a} else 1)
PY
    if python3 - "$cjson" <<'PY'
import json,sys
d=json.load(open(sys.argv[1])); sys.exit(0 if d.get("frames",0)>0 and d.get("sps_count")==1 and d.get("pps_count")==1 and d.get("first_frame_key") and d.get("first_frame_idr") else 1)
PY
    then pass "stream_${name}_client_frames" "client received frames before $name (see stream-$name-client.json)"; else fail "stream_${name}_client_frames" "client summary invalid"; fi
    snapshot_reverse "$RUN_DIR/reverse-stream-$name-after.txt"
    check_reverse_after "" "$RUN_DIR/reverse-stream-$name-after.txt"
    run_status_to "$RUN_DIR/status-stream-$name.txt" "$RUNTIME_DIR"
    check_status_contract "stream_${name}_status_after" "$RUN_DIR/status-stream-$name.txt" stopped 3 "" "" "" "" "" "" ""
  done

  # vt-host stop on a running idle no-adb host
  local log="$RUN_DIR/host-stop.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 (stop running)"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 > "$log" 2>&1 &
  HOST_PID=$!
  if wait_for_pattern_ms "$log" '^listening: 127\.0\.0\.1:' 10000; then
    local state="$RUNTIME_DIR/state.json" out t0 rc=0
    out="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$state")"
    run_status_to "$RUN_DIR/status-before-stop.txt" "$RUNTIME_DIR"
    if grep -q '^status: running ' "$RUN_DIR/status-before-stop.txt"; then pass stop_before_status "status reports running"; else fail stop_before_status "status not running"; fi
    t0="$(now_ms)"
    set +e
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-running.log" 2>&1
    local src=$?
    set -e
    [[ $src -eq 0 ]] && pass lifecycle_stop_running_exit "stop exit 0" || fail lifecycle_stop_running_exit "stop exit $src"
    if wait_pid_gone_ms "$HOST_PID" 5000; then pass lifecycle_stop_bounded "host exited within 5s"; else fail lifecycle_stop_bounded "host did not exit within 5s"; fi
    set +e
    wait "$HOST_PID"; rc=$?
    set -e
    HOST_PID=""
    local dt=$(( $(now_ms) - t0 ))
    [[ $rc -eq 0 ]] && pass lifecycle_stop_host_exit "host exit 0 (${dt} ms)" || fail lifecycle_stop_host_exit "host exit $rc"
    check_state_absent lifecycle_stop_state_removed
    grep -q "^cleanup: removing output $out\$" "$log" && pass lifecycle_stop_cleanup_output "exact output cleanup marker" || fail lifecycle_stop_cleanup_output "missing cleanup marker"
    snapshot_monitors "$RUN_DIR/monitors-stop-after.json"
    python3 - "$RUN_DIR/monitors-before.json" "$RUN_DIR/monitors-stop-after.json" "$out" <<'PY' && pass lifecycle_stop_monitors_restored "output removed and baseline preserved" || fail lifecycle_stop_monitors_restored "monitor mismatch after stop"
import json,sys
b=json.load(open(sys.argv[1])); a=json.load(open(sys.argv[2])); out=sys.argv[3]
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale"),m.get("transform")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) and out not in {m.get("name") for m in a} else 1)
PY
    set +e
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-running-2.log" 2>&1
    local src2=$?
    set -e
    [[ $src2 -eq 0 ]] && pass lifecycle_stop_idempotent "second stop exit 0" || fail lifecycle_stop_idempotent "second stop exit $src2"
  else
    fail lifecycle_stop_start "host did not start for stop test"
    kill -KILL "$HOST_PID" 2>/dev/null || true; wait "$HOST_PID" 2>/dev/null || true; HOST_PID=""
  fi

  # SIGKILL stale recovery via vt-host stop (device tunnel path, --no-launch)
  local kill_log="$RUN_DIR/host-killed-stop.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --device $SERIAL --port 0 --no-launch (kill -> vt-host stop)"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --device "$SERIAL" --port 0 --no-launch > "$kill_log" 2>&1 &
  HOST_PID=$!
  if ! wait_for_pattern_ms "$kill_log" '^listening: 127\.0\.0\.1:' 10000; then
    fail stale_stop_setup "host did not start for kill->stop"
    kill -KILL "$HOST_PID" 2>/dev/null || true; wait "$HOST_PID" 2>/dev/null || true; HOST_PID=""
  else
    sleep 0.3
    local state="$RUNTIME_DIR/state.json" old_output old_port old_pid
    old_pid="$HOST_PID"
    old_output="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$state")"
    old_port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$state")"
    cp -a "$state" "$RUN_DIR/state-before-sigkill-stop.json"
    snapshot_reverse "$RUN_DIR/reverse-stale-stop-before.txt"
    mapping_present "$RUN_DIR/reverse-stale-stop-before.txt" "$old_port" && pass stale_stop_tunnel_present "host mapping tcp:$old_port present before SIGKILL" || fail stale_stop_tunnel_present "host mapping tcp:$old_port missing before SIGKILL"
    kill -KILL "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=""
    sleep 0.2
    [[ -f "$state" ]] && pass stale_stop_state_left "state.json remains after SIGKILL (expected)" || fail stale_stop_state_left "state.json unexpectedly gone after SIGKILL"
    snapshot_monitors "$RUN_DIR/monitors-stale-stop.json"
    python3 - "$RUN_DIR/monitors-stale-stop.json" "$old_output" <<'PY' && pass stale_stop_output_left "output $old_output remains after SIGKILL (expected)" || fail stale_stop_output_left "output unexpectedly gone after SIGKILL"
import json,sys
ms=json.load(open(sys.argv[1])); sys.exit(0 if any(m.get("name")==sys.argv[2] for m in ms) else 1)
PY
    run_status_to "$RUN_DIR/status-stale-stop.txt" "$RUNTIME_DIR"
    check_status_contract stale_stop_status "$RUN_DIR/status-stale-stop.txt" stale 3 "$old_pid" "$old_output" "1920x1200@60" "$old_port" "$SERIAL" "hyprland" "yes"
    local stop_stale_log="$RUN_DIR/stop-stale.log"
    log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR stop (stale recovery)"
    set +e
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$stop_stale_log" 2>&1
    local ss_rc=$?
    set -e
    [[ $ss_rc -eq 0 ]] && pass stale_stop_exit "stop stale exit 0" || fail stale_stop_exit "stop stale exit $ss_rc (see stop-stale.log)"
    grep -q "^stop: stale state pid=$old_pid output=$old_output" "$stop_stale_log" && pass stale_stop_log "stale state reported" || fail stale_stop_log "missing stale state log: $(tr '\n' ';' < "$stop_stale_log")"
    grep -q "^stale cleanup: removing output $old_output\$" "$stop_stale_log" && pass stale_stop_cleanup_output "exact stale output removed" || fail stale_stop_cleanup_output "missing/incorrect stale output cleanup"
    grep -q "^stale cleanup: removing tunnel tcp:$old_port on $SERIAL\$" "$stop_stale_log" && pass stale_stop_cleanup_tunnel "exact stale tunnel removed" || fail stale_stop_cleanup_tunnel "missing/incorrect stale tunnel cleanup"
    grep -q '^stale state cleared' "$stop_stale_log" && pass stale_stop_cleared "stale state cleared logged" || fail stale_stop_cleared "missing stale state cleared"
    check_state_absent stale_stop_state_removed
    snapshot_monitors "$RUN_DIR/monitors-after-stale-stop.json"
    check_monitors_after "$old_output" "$RUN_DIR/monitors-after-stale-stop.json"
    snapshot_reverse "$RUN_DIR/reverse-after-stale-stop.txt"
    check_reverse_after "$old_port" "$RUN_DIR/reverse-after-stale-stop.txt"
    run_status_to "$RUN_DIR/status-after-stale-stop.txt" "$RUNTIME_DIR"
    check_status_contract stale_stop_status_after "$RUN_DIR/status-after-stale-stop.txt" stopped 3 "" "" "" "" "" "" ""
    set +e
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-stale-2.log" 2>&1
    local ss2=$?
    set -e
    [[ $ss2 -eq 0 ]] && pass stale_stop_idempotent "stop after recovery exit 0" || fail stale_stop_idempotent "exit $ss2"
  fi

  # SIGKILL stale recovery via next start (device tunnel path, --no-launch)
  kill_log="$RUN_DIR/host-killed-start.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --device $SERIAL --port 0 --no-launch (kill -> next start)"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --device "$SERIAL" --port 0 --no-launch > "$kill_log" 2>&1 &
  HOST_PID=$!
  if ! wait_for_pattern_ms "$kill_log" '^listening: 127\.0\.0\.1:' 10000; then
    fail stale_start_setup "host did not start for kill->start"
    kill -KILL "$HOST_PID" 2>/dev/null || true; wait "$HOST_PID" 2>/dev/null || true; HOST_PID=""
  else
    sleep 0.3
    local state="$RUNTIME_DIR/state.json" old_output old_port old_pid
    old_pid="$HOST_PID"
    old_output="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$state")"
    old_port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$state")"
    cp -a "$state" "$RUN_DIR/state-before-sigkill-start.json"
    snapshot_reverse "$RUN_DIR/reverse-stale-start-before.txt"
    mapping_present "$RUN_DIR/reverse-stale-start-before.txt" "$old_port" && pass stale_start_tunnel_present "host mapping tcp:$old_port present before SIGKILL" || fail stale_start_tunnel_present "host mapping tcp:$old_port missing before SIGKILL"
    kill -KILL "$HOST_PID" 2>/dev/null || true
    wait "$HOST_PID" 2>/dev/null || true
    HOST_PID=""
    sleep 0.2
    run_status_to "$RUN_DIR/status-stale-start.txt" "$RUNTIME_DIR"
    check_status_contract stale_start_status "$RUN_DIR/status-stale-start.txt" stale 3 "$old_pid" "$old_output" "1920x1200@60" "$old_port" "$SERIAL" "hyprland" "yes"
    pre_hash="$(sha256sum "$state" | awk '{print $1}')"
    snapshot_monitors "$RUN_DIR/monitors-stale-start-before.json"
    snapshot_reverse "$RUN_DIR/reverse-stale-start-before-recovery.txt"
    local recover_log="$RUN_DIR/host-recover-start.log"
    log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --no-adb --port 0 (stale recovery start)"
    "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --no-adb --port 0 > "$recover_log" 2>&1 &
    HOST_PID=$!
    if ! wait_for_pattern_ms "$recover_log" '^listening: 127\.0\.0\.1:' 10000; then
      fail stale_start_recovered "new host did not recover/start"
    else
      pass stale_start_recovered "new host started after stale recovery"
      local new_state="$RUN_DIR/state-after-recover.json"
      cp -a "$RUNTIME_DIR/state.json" "$new_state"
      local new_output new_port
      new_output="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["output"])' "$new_state")"
      new_port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$new_state")"
      [[ "$new_output" != "$old_output" ]] && pass stale_start_new_output "new output $new_output differs from stale $old_output" || fail stale_start_new_output "new output did not change"
      grep -q "^stale state: pid=$old_pid output=$old_output" "$recover_log" && pass stale_start_stale_log "stale state logged with old pid/output" || fail stale_start_stale_log "missing stale state log"
      grep -q "^stale cleanup: removing output $old_output\$" "$recover_log" && pass stale_start_cleanup_output "exact stale output removed by next start" || fail stale_start_cleanup_output "missing stale output cleanup"
      grep -q "^stale cleanup: removing tunnel tcp:$old_port on $SERIAL\$" "$recover_log" && pass stale_start_cleanup_tunnel "exact stale tunnel removed by next start" || fail stale_start_cleanup_tunnel "missing stale tunnel cleanup"
      grep -q '^stale state cleared' "$recover_log" && pass stale_start_cleared "stale state cleared logged" || fail stale_start_cleared "missing stale state cleared"
      snapshot_monitors "$RUN_DIR/monitors-recover-during.json"
      python3 - "$RUN_DIR/monitors-recover-during.json" "$new_output" "$old_output" <<'PY' && pass stale_start_outputs_correct "new output present, old output absent, baseline outputs intact" || fail stale_start_outputs_correct "monitor state wrong during recovered start"
import json,sys
ms=json.load(open(sys.argv[1])); names={m.get("name") for m in ms}
sys.exit(0 if sys.argv[2] in names and sys.argv[3] not in names else 1)
PY
      snapshot_reverse "$RUN_DIR/reverse-after-recover.txt"
      if ! mapping_present "$RUN_DIR/reverse-after-recover.txt" "$old_port" && mapping_present "$RUN_DIR/reverse-after-recover.txt" "$PROTECTED_PORT"; then
        pass stale_start_tunnel_cleaned "old tunnel tcp:$old_port gone; protected tcp:$PROTECTED_PORT present"
      else
        fail stale_start_tunnel_cleaned "tunnel state wrong after recovery (old_port=$old_port)"
      fi
      if python3 - "$RUN_DIR/reverse-before.txt" "$RUN_DIR/reverse-after-recover.txt" <<'PY'
import sys
def lines(p): return [l.strip() for l in open(p) if l.strip()]
sys.exit(0 if set(lines(sys.argv[1])) <= set(lines(sys.argv[2])) else 1)
PY
      then pass stale_start_preexisting_mappings "all pre-existing reverse mappings retained"; else fail stale_start_preexisting_mappings "pre-existing mapping missing after recovery"; fi
      # Stop the recovered host cleanly
      log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR stop (stop recovered host)"
      set +e
      "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" stop > "$RUN_DIR/stop-after-recover.log" 2>&1
      local rec_stop_rc=$?
      set -e
      [[ $rec_stop_rc -eq 0 ]] && pass stale_start_stop_exit "stop recovered host exit 0" || fail stale_start_stop_exit "stop exit $rec_stop_rc"
      if wait_pid_gone_ms "$HOST_PID" 5000; then pass stale_start_stop_bounded "recovered host exited within 5s"; else fail stale_start_stop_bounded "recovered host did not exit"; fi
      local rrc=0
      set +e
      wait "$HOST_PID"; rrc=$?
      set -e
      HOST_PID=""
      [[ $rrc -eq 0 ]] && pass stale_start_stop_exit_code "recovered host exit 0" || fail stale_start_stop_exit_code "recovered host exit $rrc"
      check_state_absent stale_start_state_removed
      snapshot_monitors "$RUN_DIR/monitors-after.json"
      check_monitors_after "$new_output"
    fi
  fi

  # Malformed / foreign state refusals (isolated fixture dirs)
  local fixtures="$RUN_DIR/state-fixtures"
  mkdir -p "$fixtures"
  local boot_id now now_ticks
  boot_id="$(cat /proc/sys/kernel/random/boot_id)"
  now="$(date +%s)"
  snapshot_monitors "$RUN_DIR/monitors-fixtures-before.json"
  snapshot_reverse "$RUN_DIR/reverse-fixtures-before.txt"
  python3 - "$fixtures" "$boot_id" "$now" <<'PY'
import json, os, sys
base, boot, now = sys.argv[1], sys.argv[2], int(sys.argv[3])
def mk(name, st):
    d=os.path.join(base,name); os.makedirs(d,exist_ok=True)
    with open(os.path.join(d,"state.json"),"w") as f:
        if isinstance(st,str): f.write(st)
        else: json.dump(st,f,indent=2)
mk("malformed-json", "{not json")
mk("missing-fields", {"version":1,"pid":1234})
valid = {"version":1,"pid":1234,"pid_start_ticks":12345,"boot_id":boot,"output":"vt-1234-deadbeef","mode":"1920x1200@60","scale":1.0,"port":41234,"serial":"SERIAL","started_at":now,"source":"hyprland","output_created":True,"tunnel_added":False}
mk("bad-version", {**valid, "version":99})
mk("foreign-dp2", {**valid, "output":"DP-2"})
mk("foreign-vtm0", {**valid, "output":"vt-m0"})
PY
  local fname st_log f_rc
  for fname in malformed-json missing-fields bad-version foreign-dp2 foreign-vtm0; do
    local fdir="$fixtures/$fname" state_file hash_before
    state_file="$fdir/state.json"
    hash_before="$(sha256sum "$state_file" | awk '{print $1}')"
    run_status_to "$RUN_DIR/status-fixture-$fname.txt" "$fdir"
    check_status_contract "fixture_${fname}_status_refused" "$RUN_DIR/status-fixture-$fname.txt" refused 1 "" "" "" "" "" "" ""
    set +e
    "$HOST_BIN" --runtime-dir "$fdir" --hyprctl /nonexistent/should-not-run --adb /nonexistent/should-not-run stop > "$RUN_DIR/stop-fixture-$fname.log" 2>&1
    local sfr=$?
    set -e
    [[ $sfr -eq 1 ]] && pass "fixture_${fname}_stop_refused" "stop exit 1 refusal" || fail "fixture_${fname}_stop_refused" "stop exit $sfr"
    set +e
    "$HOST_BIN" --runtime-dir "$fdir" --hyprctl /nonexistent/should-not-run --adb /nonexistent/should-not-run start --source hyprland --no-adb --port 0 > "$RUN_DIR/start-fixture-$fname.log" 2>&1
    local sfstart=$?
    set -e
    [[ $sfstart -eq 1 ]] && pass "fixture_${fname}_start_refused" "start exit 1 refusal" || fail "fixture_${fname}_start_refused" "start exit $sfstart"
    if ! grep -qi 'refused\|malformed' "$RUN_DIR/stop-fixture-$fname.log" "$RUN_DIR/start-fixture-$fname.log" "$RUN_DIR/status-fixture-$fname.txt.err"; then
      fail "fixture_${fname}_refusal_log" "no refused/malformed message in logs"
    else
      pass "fixture_${fname}_refusal_log" "refusal message present"
    fi
    [[ "$(sha256sum "$state_file" | awk '{print $1}')" == "$hash_before" ]] && pass "fixture_${fname}_state_preserved" "state file untouched" || fail "fixture_${fname}_state_preserved" "state file changed"
  done

  # Foreign alive PID fixture
  sleep 300 &
  FIXTURE_PID=$!
  local foreign_pid="$FIXTURE_PID" foreign_ticks fdir="$fixtures/foreign-alive-pid" state_file
  mkdir -p "$fdir"
  foreign_ticks="$(python3 - "$foreign_pid" <<'PY'
import sys
txt=open(f"/proc/{sys.argv[1]}/stat").read()
print(int(txt.rsplit(")",1)[1].split()[19]))
PY
)"
  state_file="$fdir/state.json"
  python3 - "$state_file" "$foreign_pid" "$foreign_ticks" "$boot_id" "$now" <<'PY'
import json,sys
p,pid,ticks,boot,now=sys.argv[1],int(sys.argv[2]),int(sys.argv[3]),sys.argv[4],int(sys.argv[5])
st={"version":1,"pid":pid,"pid_start_ticks":ticks,"boot_id":boot,"output":f"vt-{pid}-deadbeef","mode":"1920x1200@60","scale":1.0,"port":41234,"serial":"SERIAL","started_at":now,"source":"hyprland","output_created":True,"tunnel_added":False}
json.dump(st,open(p,"w"),indent=2)
PY
  local foreign_hash
  foreign_hash="$(sha256sum "$state_file" | awk '{print $1}')"
  run_status_to "$RUN_DIR/status-fixture-foreign-alive-pid.txt" "$fdir"
  check_status_contract fixture_foreign_alive_pid_status "$RUN_DIR/status-fixture-foreign-alive-pid.txt" stale 3 "$foreign_pid" "vt-$foreign_pid-deadbeef" "1920x1200@60" "41234" "SERIAL" "hyprland" "yes"
  set +e
  "$HOST_BIN" --runtime-dir "$fdir" --hyprctl /nonexistent/should-not-run --adb /nonexistent/should-not-run stop > "$RUN_DIR/stop-fixture-foreign-alive-pid.log" 2>&1
  local fp_stop=$?
  set -e
  [[ $fp_stop -eq 1 ]] && pass fixture_foreign_alive_pid_stop_refused "stop exit 1 refusal" || fail fixture_foreign_alive_pid_stop_refused "stop exit $fp_stop"
  grep -qi 'refused' "$RUN_DIR/stop-fixture-foreign-alive-pid.log" && pass fixture_foreign_alive_pid_stop_log "stop refusal logged" || fail fixture_foreign_alive_pid_stop_log "missing refusal log"
  set +e
  "$HOST_BIN" --runtime-dir "$fdir" --hyprctl /nonexistent/should-not-run --adb /nonexistent/should-not-run start --source hyprland --no-adb --port 0 > "$RUN_DIR/start-fixture-foreign-alive-pid.log" 2>&1
  local fp_start=$?
  set -e
  [[ $fp_start -eq 1 ]] && pass fixture_foreign_alive_pid_start_refused "start exit 1 refusal" || fail fixture_foreign_alive_pid_start_refused "start exit $fp_start"
  pid_alive "$foreign_pid" && pass fixture_foreign_alive_pid_preserved "unrelated alive pid not signalled" || fail fixture_foreign_alive_pid_preserved "unrelated process died"
  [[ "$(sha256sum "$state_file" | awk '{print $1}')" == "$foreign_hash" ]] && pass fixture_foreign_alive_pid_state_preserved "state untouched" || fail fixture_foreign_alive_pid_state_preserved "state changed"
  kill -TERM "$FIXTURE_PID" 2>/dev/null || true
  wait "$FIXTURE_PID" 2>/dev/null || true
  FIXTURE_PID=""
  snapshot_monitors "$RUN_DIR/monitors-fixtures-after.json"
  if python3 - "$RUN_DIR/monitors-fixtures-before.json" "$RUN_DIR/monitors-fixtures-after.json" <<'PY'
import json,sys
def norm(p):
    ms=json.load(open(p)); return {m.get("name"):(m.get("width"),m.get("height"),m.get("refreshRate"),m.get("scale"),m.get("transform")) for m in ms}
sys.exit(0 if norm(sys.argv[1])==norm(sys.argv[2]) else 1)
PY
  then pass fixture_refusals_monitors_unchanged "all refusal fixtures left monitors unchanged"; else fail fixture_refusals_monitors_unchanged "monitors changed during refusal fixtures"; fi
  snapshot_reverse "$RUN_DIR/reverse-fixtures-after.txt"
  if python3 - "$RUN_DIR/reverse-fixtures-before.txt" "$RUN_DIR/reverse-fixtures-after.txt" <<'PY'
import sys
def lines(p): return [l.strip() for l in open(p) if l.strip()]
sys.exit(0 if set(lines(sys.argv[1])) == set(lines(sys.argv[2])) else 1)
PY
  then pass fixture_refusals_reverse_unchanged "all refusal fixtures left reverse mappings unchanged"; else fail fixture_refusals_reverse_unchanged "reverse mappings changed during refusal fixtures"; fi

  # Final safety and cleanup
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after ""
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after ""
  check_processes_after
  run_status_to "$RUN_DIR/status-final.txt" "$RUNTIME_DIR"
  check_status_contract lifecycle_status_final "$RUN_DIR/status-final.txt" stopped 3 "" "" "" "" "" "" ""
  script_audit

  local fin=0
  finish_run "lifecycle" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Reconnect mode (tablet)
# ---------------------------------------------------------------------------
run_reconnect_mode() {
  init_run_dir reconnect
  report "=== Virtual Tablet M2 acceptance: reconnect (${RECONNECT_SESSIONS} x ${RECONNECT_SECONDS}s) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 1
  start_logcat

  local host_log="$RUN_DIR/host.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --port 0 --device $SERIAL --seconds $RECONNECT_SECONDS"
  report "command: $HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --port 0 --device $SERIAL --seconds $RECONNECT_SECONDS"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --port 0 --device "$SERIAL" --seconds "$RECONNECT_SECONDS" > "$host_log" 2>&1 &
  HOST_PID=$!
  if ! wait_for_pattern_ms "$host_log" '^listening: 127\.0\.0\.1:' 10000 || ! wait_for_pattern_ms "$host_log" '^output configured:' 10000; then
    fail reconnect_host_start "host did not become ready"
    die "reconnect host did not become ready"
  fi
  pid_alive "$HOST_PID" && pass reconnect_host_start "host pid=$HOST_PID running" || { fail reconnect_host_start "host exited early"; die "host exited early"; }
  local state="$RUNTIME_DIR/state.json" output port
  cp -a "$state" "$RUN_DIR/state-running.json" 2>/dev/null || true
  output="$(json_get "$RUN_DIR/state-running.json" output)"
  port="$(json_get "$RUN_DIR/state-running.json" port)"
  check_state_running reconnect_state "$state" "$HOST_PID" "$output" "1920x1200@60" "$port" "$SERIAL" "hyprland"
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  check_monitors_created "$RUN_DIR/monitors-during.json" "$output" 1920 1200 60 1
  run_status_to "$RUN_DIR/status-running.txt" "$RUNTIME_DIR"
  check_status_contract reconnect_status_running "$RUN_DIR/status-running.txt" running 0 "$HOST_PID" "$output" "1920x1200@60" "$port" "$SERIAL" "hyprland" "no"
  start_vt_window "$output" animated "reconnect"

  local deadline=$(( $(now_ms) + (RECONNECT_SESSIONS * (RECONNECT_SECONDS + 18) + 30) * 1000 ))
  local last_ready=0 last_summary=0 now ready_n summary_n
  while :; do
    ready_n="$(grep -c '^tablet ready:' "$host_log" 2>/dev/null || true)"
    summary_n="$(grep -c '^stream summary:' "$host_log" 2>/dev/null || true)"
    if (( ready_n > last_ready )); then
      last_ready="$ready_n"
      if (( last_ready < RECONNECT_SESSIONS + 1 )); then
        snapshot_monitors "$RUN_DIR/monitors-session-${last_ready}-start.json"
        cp -a "$state" "$RUN_DIR/state-session-${last_ready}-start.json" 2>/dev/null || true
      fi
    fi
    if (( summary_n > last_summary )); then
      last_summary="$summary_n"
      if (( last_summary < RECONNECT_SESSIONS )); then
        snapshot_monitors "$RUN_DIR/monitors-session-${last_summary}-end.json"
        cp -a "$state" "$RUN_DIR/state-session-${last_summary}-end.json" 2>/dev/null || true
      fi
    fi
    if (( summary_n >= RECONNECT_SESSIONS )); then
      break
    fi
    if ! pid_alive "$HOST_PID"; then
      fail reconnect_host_died "host exited before ${RECONNECT_SESSIONS} sessions (summaries=$summary_n)"
      break
    fi
    now="$(now_ms)"
    if (( now >= deadline )); then
      fail reconnect_timeout "timed out waiting for ${RECONNECT_SESSIONS} sessions (summaries=$summary_n, ready=$ready_n)"
      break
    fi
    sleep 0.05
  done

  local summaries_txt="$RUN_DIR/summaries.txt"
  grep '^stream summary:' "$host_log" > "$summaries_txt" || true
  local t0 rc=0
  t0="$(now_ms)"
  kill -INT "$HOST_PID" 2>/dev/null || true
  if wait_pid_gone_ms "$HOST_PID" 5000; then pass reconnect_sigint_bounded "host exited within 5s of SIGINT"; else fail reconnect_sigint_bounded "host did not exit within 5s"; fi
  set +e
  wait "$HOST_PID"; rc=$?
  set -e
  HOST_PID=""
  local dt=$(( $(now_ms) - t0 ))
  [[ $rc -eq 0 ]] && pass reconnect_sigint_exit "host exit 0 (${dt} ms)" || fail reconnect_sigint_exit "host exit $rc"
  stop_vt_window
  restore_focus_cursor
  sleep 0.5
  stop_logcat
  local reconnect_apk_hash reconnect_expected_apk
  reconnect_expected_apk="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  reconnect_apk_hash="$(device_apk_hash || true)"
  if [[ -n "$reconnect_apk_hash" && "$reconnect_apk_hash" == "$reconnect_expected_apk" ]]; then
    pass reconnect_apk_unchanged "installed APK still matches frozen APK after run ($reconnect_apk_hash)"
  else
    fail reconnect_apk_unchanged "installed APK changed during reconnect run (now ${reconnect_apk_hash:-unknown}, expected $reconnect_expected_apk)"
  fi
  grep -q '^signal: SIGINT received' "$host_log" && pass reconnect_signal_log "SIGINT marker logged" || fail reconnect_signal_log "missing SIGINT marker"
  grep -q "^cleanup: removing output $output\$" "$host_log" && pass reconnect_cleanup_output "cleanup exact output marker" || fail reconnect_cleanup_output "missing cleanup output marker"
  grep -q "^cleanup: removing tunnel tcp:$port on $SERIAL\$" "$host_log" && pass reconnect_cleanup_tunnel "cleanup exact tunnel marker" || fail reconnect_cleanup_tunnel "missing cleanup tunnel marker"
  grep -q '^cleanup complete' "$host_log" && pass reconnect_cleanup_complete "cleanup complete logged" || fail reconnect_cleanup_complete "missing cleanup complete"
  check_state_absent reconnect_state_removed
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after "$output"
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after "$port"
  check_processes_after
  check_logged_children_gone "$host_log"
  run_status_to "$RUN_DIR/status-after.txt" "$RUNTIME_DIR"
  check_status_contract reconnect_status_after "$RUN_DIR/status-after.txt" stopped 3 "" "" "" "" "" "" ""

  parse_host_log "$host_log" "$RUN_DIR/host-metrics.txt"
  analyze_logcat "$RUN_DIR/logcat.txt" "$RUN_DIR/logcat-metrics.txt"

  if python3 - "$output" "$RUN_DIR"/monitors-session-*.json "$RUN_DIR/state-session-"*.json <<'PY'
import json,sys,glob
out=sys.argv[1]
problems=[]
for p in sys.argv[2:]:
    if p.endswith(".json"):
        try: d=json.load(open(p))
        except Exception as e: problems.append(f"{p}: {e}"); continue
        if isinstance(d,list):
            if not any(m.get("name")==out for m in d):
                problems.append(f"{p}: output {out} missing")
        elif isinstance(d,dict):
            if d.get("output")!=out: problems.append(f"{p}: state output {d.get('output')} != {out}")
print("; ".join(problems) if problems else "output/state preserved in all session snapshots")
sys.exit(0 if not problems else 1)
PY
  then pass reconnect_output_persists "same output/state present across all session checkpoints"; else fail reconnect_output_persists "output/state changed or missing in session checkpoints"; fi

  local sessions frames_total
  sessions="$(get_metric "$RUN_DIR/host-metrics.txt" authenticated_sessions)"
  streaming="$(get_metric "$RUN_DIR/host-metrics.txt" streaming_sessions)"
  local idr nonidr summaries
  idr="$(get_metric "$RUN_DIR/host-metrics.txt" first_frame_idr)"
  nonidr="$(get_metric "$RUN_DIR/host-metrics.txt" first_frame_non_idr)"
  summaries="$(get_metric "$RUN_DIR/host-metrics.txt" stream_summaries)"
  [[ "$sessions" -ge "$RECONNECT_SESSIONS" && "$streaming" == "$sessions" ]] && pass reconnect_sessions "authenticated=$sessions streaming=$streaming" || fail reconnect_sessions "authenticated=$sessions streaming=$streaming"
  [[ "$idr" == "$RECONNECT_SESSIONS" && "$nonidr" == "0" ]] && pass reconnect_first_frame_idr "first_frame_idr=$idr non_idr=$nonidr" || fail reconnect_first_frame_idr "first_frame_idr=$idr non_idr=$nonidr"
  [[ "$summaries" == "$RECONNECT_SESSIONS" ]] && pass reconnect_summaries "stream_summaries=$summaries" || fail reconnect_summaries "stream_summaries=$summaries"
  local enc_start enc_stop cap_start cap_stop
  enc_start="$(get_metric "$RUN_DIR/host-metrics.txt" encoder_started)"
  enc_stop="$(get_metric "$RUN_DIR/host-metrics.txt" encoder_stopped)"
  cap_start="$(get_metric "$RUN_DIR/host-metrics.txt" capture_started)"
  cap_stop="$(get_metric "$RUN_DIR/host-metrics.txt" capture_stopped)"
  [[ "$enc_start" == "$RECONNECT_SESSIONS" && "$enc_stop" == "$RECONNECT_SESSIONS" ]] && pass reconnect_encoder_teardown "encoder started/stopped=$enc_start/$enc_stop" || fail reconnect_encoder_teardown "encoder started/stopped=$enc_start/$enc_stop"
  [[ "$cap_start" == "$RECONNECT_SESSIONS" && "$cap_stop" == "$RECONNECT_SESSIONS" ]] && pass reconnect_capture_teardown "capture started/stopped=$cap_start/$cap_stop" || fail reconnect_capture_teardown "capture started/stopped=$cap_start/$cap_stop"

  local dec_lines stream_logs disp_ok disp_fail dec_err fatal rt app_err harmless host_err
  dec_lines="$(get_metric "$RUN_DIR/logcat-metrics.txt" decoder_lines)"
  stream_logs="$(get_metric "$RUN_DIR/logcat-metrics.txt" stream_started_logs)"
  disp_ok="$(get_metric "$RUN_DIR/logcat-metrics.txt" display_ok_results)"
  disp_fail="$(get_metric "$RUN_DIR/logcat-metrics.txt" display_failure_lines)"
  dec_err="$(get_metric "$RUN_DIR/logcat-metrics.txt" decoder_errors)"
  fatal="$(get_metric "$RUN_DIR/logcat-metrics.txt" fatal_crashes)"
  rt="$(get_metric "$RUN_DIR/logcat-metrics.txt" runtime_errors)"
  app_err="$(get_metric "$RUN_DIR/logcat-metrics.txt" app_errors)"
  harmless="$(get_metric "$RUN_DIR/logcat-metrics.txt" harmless_no_metrics_warnings)"
  host_err="$(get_metric "$RUN_DIR/host-metrics.txt" host_error_lines)"
  [[ "$dec_lines" -ge "$RECONNECT_SESSIONS" && "$stream_logs" -ge "$RECONNECT_SESSIONS" ]] && pass reconnect_decoder_recreated "VTSession decoder=$dec_lines stream_started=$stream_logs" || fail reconnect_decoder_recreated "VTSession decoder=$dec_lines stream_started=$stream_logs"
  if [[ "$dec_err" == "0" && "$fatal" == "0" && "$rt" == "0" && "$app_err" == "0" ]]; then
    pass reconnect_logcat_clean "decoder_errors=0 fatal=0 runtime=0 app=0 harmless_warnings=$harmless"
  else
    fail reconnect_logcat_clean "decoder_errors=$dec_err fatal=$fatal runtime=$rt app=$app_err (see logcat-errors.txt)"
  fi
  if [[ "$disp_ok" -ge "$RECONNECT_SESSIONS" && "$disp_fail" == "0" ]]; then
    pass reconnect_60hz_confirm "60 Hz applyRefreshRate confirmed $disp_ok times, failures=$disp_fail"
  else
    fail reconnect_60hz_confirm "60 Hz confirmations=$disp_ok failures=$disp_fail"
  fi
  [[ "$host_err" == "0" ]] && pass reconnect_host_log_clean "no host error/panic lines" || fail reconnect_host_log_clean "host error lines=$host_err"

  # Per-session summary frame counts within tolerance of seconds*60
  local lo hi
  lo=$((RECONNECT_SECONDS * 60 - RECONNECT_SECONDS * 60 * 8 / 100 - 2))
  hi=$((RECONNECT_SECONDS * 60 + RECONNECT_SECONDS * 60 * 8 / 100 + 2))
  if python3 - "$RUN_DIR/summaries.txt" "$lo" "$hi" "$RECONNECT_SESSIONS" <<'PY'
import re,sys
text=open(sys.argv[1]).read().splitlines(); lo,hi,n=int(sys.argv[2]),int(sys.argv[3]),int(sys.argv[4])
nums=[]
for l in text:
    m=re.match(r"stream summary: ([0-9]+) frames",l)
    if m: nums.append(int(m.group(1)))
print("frames per session:", nums)
ok=len(nums)>=n and all(lo<=x<=hi for x in nums[:n])
sys.exit(0 if ok else 1)
PY
  then pass reconnect_frame_counts "each session frames in $lo..$hi"; else fail reconnect_frame_counts "per-session frame counts out of range (see summaries.txt)"; fi

  # Keyframe requests (startup) reported, not failed
  local kreq
  kreq="$(get_metric "$RUN_DIR/host-metrics.txt" keyframe_requests)"
  report "reconnect_keyframe_requests=$kreq (informational)"
  script_audit
  local fin=0
  finish_run "reconnect" || fin=$?
  return "$fin"
}

# ---------------------------------------------------------------------------
# Soak mode
# ---------------------------------------------------------------------------
run_soak_mode() {
  init_run_dir soak
  report "=== Virtual Tablet M2 acceptance: soak (${SOAK_SECONDS}s) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_common 1 1
  start_logcat

  local host_log="$RUN_DIR/host.log"
  log_command "$HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --port 0 --device $SERIAL --once --seconds $SOAK_SECONDS"
  report "command: $HOST_BIN --runtime-dir $RUNTIME_DIR start --source hyprland --port 0 --device $SERIAL --once --seconds $SOAK_SECONDS"
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --port 0 --device "$SERIAL" --once --seconds "$SOAK_SECONDS" > "$host_log" 2>&1 &
  HOST_PID=$!
  if ! wait_for_pattern_ms "$host_log" '^listening: 127\.0\.0\.1:' 15000 || ! wait_for_pattern_ms "$host_log" '^output configured:' 10000; then
    fail soak_host_start "host did not become ready"
    die "soak host did not become ready"
  fi
  pid_alive "$HOST_PID" && pass soak_host_start "host pid=$HOST_PID running" || { fail soak_host_start "host exited early"; die "host exited early"; }
  local state="$RUNTIME_DIR/state.json" output port
  cp -a "$state" "$RUN_DIR/state-running.json" 2>/dev/null || true
  output="$(json_get "$RUN_DIR/state-running.json" output)"
  port="$(json_get "$RUN_DIR/state-running.json" port)"
  check_state_running soak_state "$state" "$HOST_PID" "$output" "1920x1200@60" "$port" "$SERIAL" "hyprland"
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  check_monitors_created "$RUN_DIR/monitors-during.json" "$output" 1920 1200 60 1
  start_vt_window "$output" animated "soak"

  local checkpoint_log="$RUN_DIR/soak-checkpoints.txt"
  : > "$checkpoint_log"
  local start_ms deadline_ms next_cp rss enc_pid
  local expected_apk_sha apk_drift=0
  expected_apk_sha="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  start_ms="$(now_ms)"
  deadline_ms=$(( start_ms + (SOAK_SECONDS + 150) * 1000 ))
  next_cp=$(( start_ms + 60000 ))
  echo "started_epoch_ms=$start_ms requested_seconds=$SOAK_SECONDS output=$output" >> "$checkpoint_log"
  local host_rc=0 exited=0
  while pid_alive "$HOST_PID"; do
    local now
    now="$(now_ms)"
    if (( now >= next_cp )); then
      rss="$(ps -o rss= -p "$HOST_PID" 2>/dev/null | tr -d ' ' || true)"
      enc_pid="$(grep -oE '^encoder: started pid=[0-9]+' "$host_log" | tail -1 | sed 's/.*=//' || true)"
      local names
      names="$(hyprctl -j monitors 2>/dev/null | python3 -c 'import json,sys
try: print(",".join(m.get("name","") for m in json.load(sys.stdin)))
except Exception: print("error")' || true)"
      if [[ ",$names," == *",$output,"* ]]; then present=1; else present=0; fi
      local apk_now
      apk_now="$(device_apk_hash || true)"
      echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) elapsed_s=$(( (now - start_ms) / 1000 )) rss_kb=${rss:-?} encoder_pid=${enc_pid:-?} output_present=$present apk_sha=${apk_now:-unknown} monitors=$names" >> "$checkpoint_log"
      if [[ $present -ne 1 ]]; then fail soak_output_checkpoint "output $output missing at $(( (now - start_ms) / 1000 ))s"; fi
      if [[ -n "$apk_now" && "$apk_now" != "$expected_apk_sha" && $apk_drift -eq 0 ]]; then
        apk_drift=1
        fail soak_apk_checkpoint "installed APK changed during soak at $(( (now - start_ms) / 1000 ))s (now $apk_now, expected $expected_apk_sha)"
      fi
      next_cp=$(( now + 60000 ))
    fi
    if (( now >= deadline_ms )); then
      fail soak_timeout "host did not finish within requested duration +150s"
      break
    fi
    sleep 1
  done
  if ! pid_alive "$HOST_PID"; then
    exited=1
    set +e
    wait "$HOST_PID"; host_rc=$?
    set -e
    HOST_PID=""
  fi
  local end_ms duration_ms
  end_ms="$(now_ms)"
  duration_ms=$(( end_ms - start_ms ))
  echo "ended_epoch_ms=$end_ms duration_s=$(( duration_ms / 1000 )) host_exit=$host_rc" >> "$checkpoint_log"

  stop_vt_window
  restore_focus_cursor
  sleep 1
  stop_logcat
  local final_apk_hash
  final_apk_hash="$(device_apk_hash || true)"
  if [[ -n "$final_apk_hash" && "$final_apk_hash" == "$expected_apk_sha" && $apk_drift -eq 0 ]]; then
    pass soak_apk_unchanged "installed APK remained frozen M2 APK throughout soak ($final_apk_hash)"
  elif [[ $apk_drift -eq 0 ]]; then
    fail soak_apk_unchanged "installed APK hash changed/unknown at end (now ${final_apk_hash:-unknown}, expected $expected_apk_sha)"
  fi
  if [[ $exited -eq 1 && $host_rc -eq 0 ]]; then pass soak_host_exit "host exit 0"; else fail soak_host_exit "host did not exit cleanly (exited=$exited rc=$host_rc)"; fi
  local elapsed_s
  elapsed_s=$(( duration_ms / 1000 ))
  if (( elapsed_s >= SOAK_SECONDS - 15 && elapsed_s <= SOAK_SECONDS + 120 )); then
    pass soak_duration "wall duration ${elapsed_s}s for requested ${SOAK_SECONDS}s"
  else
    fail soak_duration "wall duration ${elapsed_s}s for requested ${SOAK_SECONDS}s"
  fi
  grep -q '^started streaming to tablet (first frame: IDR)' "$host_log" && pass soak_first_frame_idr "first streaming frame IDR" || fail soak_first_frame_idr "first streaming frame not IDR/missing"
  grep -q "^cleanup: removing output $output\$" "$host_log" && pass soak_cleanup_output "cleanup exact output marker" || fail soak_cleanup_output "missing cleanup output marker"
  grep -q "^cleanup: removing tunnel tcp:$port on $SERIAL\$" "$host_log" && pass soak_cleanup_tunnel "cleanup exact tunnel marker" || fail soak_cleanup_tunnel "missing cleanup tunnel marker"
  grep -q '^cleanup complete' "$host_log" && pass soak_cleanup_complete "cleanup complete logged" || fail soak_cleanup_complete "missing cleanup complete"
  check_state_absent soak_state_removed
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  check_monitors_after "$output"
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  check_reverse_after "$port"
  check_processes_after
  check_logged_children_gone "$host_log"
  run_status_to "$RUN_DIR/status-after.txt" "$RUNTIME_DIR"
  check_status_contract soak_status_after "$RUN_DIR/status-after.txt" stopped 3 "" "" "" "" "" "" ""

  parse_host_log "$host_log" "$RUN_DIR/host-metrics.txt"
  analyze_logcat "$RUN_DIR/logcat.txt" "$RUN_DIR/logcat-metrics.txt"
  grep '^stream:' "$host_log" > "$RUN_DIR/stream-series.txt" || true
  grep '^stream summary:' "$host_log" > "$RUN_DIR/summaries.txt" || true
  grep '^tablet ready:' "$host_log" > "$RUN_DIR/sessions.txt" || true
  grep '^encoder:' "$host_log" > "$RUN_DIR/encoder-events.txt" || true

  local m="$RUN_DIR/host-metrics.txt"
  local sessions streaming summaries stats sessions_stats
  sessions="$(get_metric "$m" authenticated_sessions)"
  streaming="$(get_metric "$m" streaming_sessions)"
  summaries="$(get_metric "$m" stream_summaries)"
  stats="$(get_metric "$m" stats_lines)"
  sessions_stats="$(get_metric "$m" sessions_with_stats)"
  [[ "$sessions" == "1" && "$streaming" == "1" ]] && pass soak_single_session "authenticated=$sessions streaming=$streaming" || fail soak_single_session "authenticated=$sessions streaming=$streaming"
  [[ "$summaries" == "1" ]] && pass soak_summary_count "stream_summaries=$summaries" || fail soak_summary_count "stream_summaries=$summaries"
  local idr nonidr
  idr="$(get_metric "$m" first_frame_idr)"
  nonidr="$(get_metric "$m" first_frame_non_idr)"
  [[ "$idr" == "1" && "$nonidr" == "0" ]] && pass soak_first_frame_count "first_frame_idr=$idr non_idr=$nonidr" || fail soak_first_frame_count "first_frame_idr=$idr non_idr=$nonidr"

  local sum_frames sum_secs sum_fps sum_cfps sum_drops sum_lat_avg sum_lat_max sum_missing rate_lines rate_missing
  sum_frames="$(get_metric "$m" last_summary_frames)"
  sum_secs="$(get_metric "$m" last_summary_seconds)"
  sum_fps="$(get_metric "$m" last_summary_fps)"
  sum_cfps="$(get_metric "$m" summary_capture_fps)"
  sum_drops="$(get_metric "$m" summary_capture_drops)"
  sum_lat_avg="$(get_metric "$m" summary_capture_to_send_avg_ms)"
  sum_lat_max="$(get_metric "$m" summary_capture_to_send_max_ms)"
  sum_missing="$(get_metric "$m" summary_missing_fields)"
  rate_lines="$(get_metric "$m" rate_lines)"
  rate_missing="$(get_metric "$m" rate_missing_fields)"
  report "soak_summary: frames=$sum_frames seconds=$sum_secs fps_avg=$sum_fps send_fps=$(get_metric "$m" summary_send_fps) send_mbps=$(get_metric "$m" summary_send_mbps) capture_fps=$sum_cfps capture_drops=$sum_drops capture_to_send_avg_ms=$sum_lat_avg capture_to_send_max_ms=$sum_lat_max"
  report "soak_periodic: lines=$rate_lines missing_fields=$rate_missing steady_lines=$(get_metric "$m" steady_periodic_lines)"
  report "soak_steady: send_fps min/avg/max=$(get_metric "$m" steady_send_fps_min)/$(get_metric "$m" steady_send_fps_avg)/$(get_metric "$m" steady_send_fps_max) capture_fps min/avg/max=$(get_metric "$m" steady_capture_fps_min)/$(get_metric "$m" steady_capture_fps_avg)/$(get_metric "$m" steady_capture_fps_max)"
  report "soak_capture_drops_steady: interval_sum=$(get_metric "$m" steady_capture_drops_interval_sum) interval_max=$(get_metric "$m" steady_capture_drops_interval_max) rate_pct=$(get_metric "$m" steady_capture_drop_rate_pct)"
  report "soak_latency_steady: avg_of_interval_avgs min/avg/max=$(get_metric "$m" steady_latency_avg_ms_min)/$(get_metric "$m" steady_latency_avg_ms_avg)/$(get_metric "$m" steady_latency_avg_ms_max) max_interval_max_ms=$(get_metric "$m" steady_latency_max_ms) over150_intervals=$(get_metric "$m" steady_latency_over150_intervals) first_third_avg=$(get_metric "$m" steady_latency_first_third_avg_ms) last_third_avg=$(get_metric "$m" steady_latency_last_third_avg_ms)"
  report "soak_tablet: stats_lines=$stats sessions_with_stats=$sessions_stats shown_fps min/avg/max=$(get_metric "$m" shown_fps_min)/$(get_metric "$m" shown_fps_avg)/$(get_metric "$m" shown_fps_max) decode_avg min/avg/max=$(get_metric "$m" decode_avg_ms_min)/$(get_metric "$m" decode_avg_ms_avg)/$(get_metric "$m" decode_avg_ms_max) decode_max min/avg/max=$(get_metric "$m" decode_max_ms_min)/$(get_metric "$m" decode_max_ms_avg)/$(get_metric "$m" decode_max_ms_max)"
  report "soak_tablet_drops: first=$(get_metric "$m" first_stats_dropped) last=$(get_metric "$m" last_dropped) steady_delta_after5=$(get_metric "$m" steady_state_drop_delta) warmup15_delta=$(get_metric "$m" warmup15_drop_delta)"

  if [[ "$rate_lines" -ge 10 && "$rate_missing" == "0" && "$sum_missing" == "0" ]]; then
    pass soak_instrumentation_present "periodic lines=$rate_lines all required fields present; summary fields present"
  else
    fail soak_instrumentation_present "periodic lines=$rate_lines missing_periodic=$rate_missing missing_summary=$sum_missing"
  fi
  if between "$sum_secs" $((SOAK_SECONDS - 30)) $((SOAK_SECONDS + 30)); then
    pass soak_summary_duration "summary duration ${sum_secs}s within 30s of ${SOAK_SECONDS}s"
  else
    fail soak_summary_duration "summary duration ${sum_secs}s not within 30s of ${SOAK_SECONDS}s"
  fi
  local min_frames
  min_frames="$(awk -v d="$sum_secs" 'BEGIN { printf "%.0f", 0.97 * 60 * d }')"
  if awk -v f="$sum_frames" -v m="$min_frames" 'BEGIN { exit !(f >= m) }'; then
    pass soak_frame_total "summary frames=$sum_frames >= 0.97*60*duration=$min_frames"
  else
    fail soak_frame_total "summary frames=$sum_frames < $min_frames"
  fi

  local steady_send steady_cap
  steady_send="$(get_metric "$m" steady_send_fps_avg)"
  steady_cap="$(get_metric "$m" steady_capture_fps_avg)"
  if between "$steady_send" 58 62; then pass soak_send_fps "steady send_fps avg=$steady_send in 58..62"; else fail soak_send_fps "steady send_fps avg=$steady_send outside 58..62"; fi
  if between "$steady_cap" 58 62; then pass soak_capture_fps "steady capture_fps avg=$steady_cap in 58..62"; else fail soak_capture_fps "steady capture_fps avg=$steady_cap outside 58..62"; fi
  local shown_avg
  shown_avg="$(get_metric "$m" shown_fps_avg)"
  if between "$shown_avg" 58 62; then pass soak_shown_fps "tablet shown_fps avg=$shown_avg in 58..62"; else fail soak_shown_fps "tablet shown_fps avg=$shown_avg outside 58..62"; fi
  if awk -v lo="$(get_metric "$m" shown_fps_min)" -v hi="$(get_metric "$m" shown_fps_max)" 'BEGIN { exit !(lo>=50 && hi<=66) }'; then
    pass soak_shown_fps_extremes "shown_fps min/max=$lo/$hi inside 50..66"
  else
    warn soak_shown_fps_extremes "shown_fps min/max outside 50..66 (WARN per plan)"
  fi

  local steady_drop_delta first_drops last_drops
  steady_drop_delta="$(get_metric "$m" steady_state_drop_delta)"
  first_drops="$(get_metric "$m" first_stats_dropped)"
  last_drops="$(get_metric "$m" last_dropped)"
  if [[ "$steady_drop_delta" == "0" ]]; then
    pass soak_tablet_steady_drops "steady-state drop delta after first 5 stats = 0 (first=$first_drops last=$last_drops)"
  else
    fail soak_tablet_steady_drops "steady-state drop delta=$steady_drop_delta (first=$first_drops last=$last_drops)"
  fi
  if (( first_drops > 120 )); then warn soak_startup_drops "startup dropped=$first_drops > 120 (WARN)"; else pass soak_startup_drops "startup dropped=$first_drops <= 120"; fi

  local drop_sum drop_max drop_rate
  drop_sum="$(get_metric "$m" steady_capture_drops_interval_sum)"
  drop_max="$(get_metric "$m" steady_capture_drops_interval_max)"
  drop_rate="$(get_metric "$m" steady_capture_drop_rate_pct)"
  if [[ "$drop_sum" == "0" ]]; then
    pass soak_capture_drops "zero steady-state capture drops after warmup (summary total=$sum_drops)"
  elif awk -v r="$drop_rate" 'BEGIN { exit !(r > 2.0) }'; then
    fail soak_capture_drops "sustained capture drop rate ${drop_rate}% > 2% (steady interval sum=$drop_sum max=$drop_max, summary total=$sum_drops)"
  else
    warn soak_capture_drops "isolated small steady capture drops: interval_sum=$drop_sum interval_max=$drop_max rate=${drop_rate}% (summary total=$sum_drops)"
  fi

  local lat_avg lat_max over150 first_third last_third
  lat_avg="$(get_metric "$m" steady_latency_avg_ms_avg)"
  lat_max="$(get_metric "$m" steady_latency_max_ms)"
  over150="$(get_metric "$m" steady_latency_over150_intervals)"
  first_third="$(get_metric "$m" steady_latency_first_third_avg_ms)"
  last_third="$(get_metric "$m" steady_latency_last_third_avg_ms)"
  if awk -v a="$lat_avg" 'BEGIN { exit !(a > 80.0) }' || (( over150 >= 3 )); then
    fail soak_latency_bounded "steady avg=$lat_avg ms max=$lat_max ms over150_intervals=$over150"
  elif awk -v a="$lat_avg" 'BEGIN { exit !(a > 35.0) }' || (( over150 > 0 )); then
    warn soak_latency_bounded "steady avg=$lat_avg ms (target <=35) max=$lat_max ms over150_intervals=$over150"
  else
    pass soak_latency_bounded "steady avg=$lat_avg ms <=35 max=$lat_max ms over150_intervals=$over150"
  fi
  if awk -v a="$first_third" -v b="$last_third" 'BEGIN { exit !(a > 0 && b > a * 1.5 && b - a > 10.0) }'; then
    warn soak_latency_trend "late-third avg=$last_third > 1.5x early-third $first_third + 10ms (growth WARN)"
  else
    pass soak_latency_trend "early-third avg=$first_third ms late-third avg=$last_third ms no sustained growth"
  fi

  # Output checkpoint evidence (no missing checks above; summarize)
  local cp_count cp_ok
  cp_count="$(grep -c 'output_present=' "$checkpoint_log" || true)"
  cp_ok="$(grep -c 'output_present=1' "$checkpoint_log" || true)"
  if [[ "$cp_count" -gt 0 && "$cp_count" == "$cp_ok" ]]; then
    pass soak_output_persists "output $output present at all $cp_count minute checkpoint(s)"
  else
    fail soak_output_persists "output checkpoints=$cp_ok/$cp_count present"
  fi

  # Logcat scan
  local dec_err dec_warn fatal rt app_err harmless disp_ok disp_fail dec_lines stream_logs setfr_fail host_err
  dec_err="$(get_metric "$RUN_DIR/logcat-metrics.txt" decoder_errors)"
  dec_warn="$(get_metric "$RUN_DIR/logcat-metrics.txt" decoder_warnings)"
  fatal="$(get_metric "$RUN_DIR/logcat-metrics.txt" fatal_crashes)"
  rt="$(get_metric "$RUN_DIR/logcat-metrics.txt" runtime_errors)"
  app_err="$(get_metric "$RUN_DIR/logcat-metrics.txt" app_errors)"
  harmless="$(get_metric "$RUN_DIR/logcat-metrics.txt" harmless_no_metrics_warnings)"
  disp_ok="$(get_metric "$RUN_DIR/logcat-metrics.txt" display_ok_results)"
  disp_fail="$(get_metric "$RUN_DIR/logcat-metrics.txt" display_failure_lines)"
  dec_lines="$(get_metric "$RUN_DIR/logcat-metrics.txt" decoder_lines)"
  stream_logs="$(get_metric "$RUN_DIR/logcat-metrics.txt" stream_started_logs)"
  setfr_fail="$(get_metric "$RUN_DIR/logcat-metrics.txt" set_frame_rate_failures)"
  host_err="$(get_metric "$m" host_error_lines)"
  if [[ "$dec_err" == "0" && "$fatal" == "0" && "$rt" == "0" && "$app_err" == "0" ]]; then
    pass soak_logcat_clean "decoder_errors=0 fatal=0 runtime=0 app=0 harmless_no_metrics_warnings=$harmless decoder_warnings=$dec_warn"
  else
    fail soak_logcat_clean "decoder_errors=$dec_err fatal=$fatal runtime=$rt app=$app_err (see logcat-errors.txt)"
  fi
  if [[ "$dec_lines" == "1" && "$stream_logs" == "1" ]]; then
    pass soak_decoder_session "VTSession decoder lines=$dec_lines stream_started_logs=$stream_logs"
  else
    fail soak_decoder_session "VTSession decoder lines=$dec_lines stream_started_logs=$stream_logs"
  fi
  if [[ "$disp_ok" -ge 1 && "$disp_fail" == "0" ]]; then
    pass soak_60hz_confirm "60 Hz applyRefreshRate confirmed ($disp_ok ok, failures=$disp_fail)"
  else
    fail soak_60hz_confirm "60 Hz confirmations=$disp_ok failures=$disp_fail"
  fi
  [[ "$host_err" == "0" ]] && pass soak_host_log_clean "no host error/panic lines (warnings=$(get_metric "$m" host_warning_lines))" || fail soak_host_log_clean "host error lines=$host_err"
  report "soak_logcat: decoder_lines=$dec_lines stream_started=$stream_logs display_ok=$disp_ok display_fail=$disp_fail setFrameRate_failures=$setfr_fail harmless_no_metrics=$harmless decoder_warnings=$dec_warn"
  report "soak_decoder_codec=$(get_metric "$m" last_codec)"

  # Static-screen note is recorded via report; output cadence is reported from metrics.
  report "static_behavior_note=soak used animated clock stimulus; static-window capture was exercised in output-lifecycle (see capture logs)"
  script_audit
  local fin=0
  finish_run "soak" || fin=$?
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
    record|output-lifecycle|loopback|lifecycle|reconnect|soak) ;;
    *)
      printf 'unknown mode: %s\n\n' "$mode" >&2
      usage >&2
      exit 2
      ;;
  esac

  local opt_seconds="" opt_sessions="" opt_session_seconds="" opt_record_seconds=""
  while (( $# > 0 )); do
    case "$1" in
      --seconds)
        [[ $# -ge 2 ]] || die "--seconds requires a value"
        opt_seconds="$2"; shift 2 ;;
      --sessions)
        [[ $# -ge 2 ]] || die "--sessions requires a value"
        opt_sessions="$2"; shift 2 ;;
      --session-seconds)
        [[ $# -ge 2 ]] || die "--session-seconds requires a value"
        opt_session_seconds="$2"; shift 2 ;;
      --record-seconds)
        [[ $# -ge 2 ]] || die "--record-seconds requires a value"
        opt_record_seconds="$2"; shift 2 ;;
      --serial)
        [[ $# -ge 2 ]] || die "--serial requires a value"
        SERIAL="$2"; shift 2 ;;
      --log-root)
        [[ $# -ge 2 ]] || die "--log-root requires a value"
        LOG_ROOT="$2"; shift 2 ;;
      --runtime-dir)
        [[ $# -ge 2 ]] || die "--runtime-dir requires a value"
        RUNTIME_DIR_OVERRIDE="$2"; shift 2 ;;
      --allow-pending)
        ALLOW_PENDING=1; shift ;;
      -h|--help)
        usage; exit 0 ;;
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
    [[ "$mode" == "soak" ]] || die "--seconds applies to soak only (use --session-seconds reconnect)"
    SOAK_SECONDS="$opt_seconds"
  fi
  if [[ -n "$opt_sessions" ]]; then
    [[ "$opt_sessions" =~ $int_re ]] || die "--sessions must be a positive integer (got '$opt_sessions')"
    [[ "$mode" == "reconnect" ]] || die "--sessions applies to reconnect only"
    RECONNECT_SESSIONS="$opt_sessions"
  fi
  if [[ -n "$opt_session_seconds" ]]; then
    [[ "$opt_session_seconds" =~ $int_re ]] || die "--session-seconds must be a positive integer (got '$opt_session_seconds')"
    [[ "$mode" == "reconnect" ]] || die "--session-seconds applies to reconnect only"
    RECONNECT_SECONDS="$opt_session_seconds"
  fi
  if [[ -n "$opt_record_seconds" ]]; then
    [[ "$opt_record_seconds" =~ $int_re ]] || die "--record-seconds must be a positive integer (got '$opt_record_seconds')"
    [[ "$mode" == "record" ]] || die "--record-seconds applies to record only"
    RECORD_SECONDS="$opt_record_seconds"
  fi

  [[ "$SOAK_SECONDS" =~ $int_re ]] || die "SOAK_SECONDS must be a positive integer"
  [[ "$RECORD_SECONDS" =~ $int_re ]] || die "RECORD_SECONDS must be a positive integer"
  [[ "$LIVE_RECORD_SECONDS" =~ $int_re ]] || die "LIVE_RECORD_SECONDS must be a positive integer"
  [[ "$RECONNECT_SESSIONS" =~ $int_re ]] || die "RECONNECT_SESSIONS must be a positive integer"
  [[ "$RECONNECT_SECONDS" =~ $int_re ]] || die "RECONNECT_SECONDS must be a positive integer"
  (( RECORD_SECONDS <= 3600 )) || die "record seconds must be <= 3600"
  (( LIVE_RECORD_SECONDS <= 3600 )) || die "live record seconds must be <= 3600"
  (( SOAK_SECONDS <= 7200 )) || die "soak seconds must be <= 7200"
  (( RECONNECT_SESSIONS <= 20 )) || die "reconnect sessions must be <= 20"
  (( RECONNECT_SECONDS >= 2 )) || die "reconnect session seconds must be >= 2"
  [[ "$ALLOW_PENDING" == "0" || "$ALLOW_PENDING" == "1" ]] || die "ALLOW_PENDING must be 0 or 1"

  mkdir -p "$LOG_ROOT"
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  local rc=0
  case "$mode" in
    record) run_record_mode || rc=$? ;;
    output-lifecycle) run_output_lifecycle_mode || rc=$? ;;
    loopback) run_loopback_mode || rc=$? ;;
    lifecycle) run_lifecycle_mode || rc=$? ;;
    reconnect) run_reconnect_mode || rc=$? ;;
    soak) run_soak_mode || rc=$? ;;
  esac
  exit "$rc"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi

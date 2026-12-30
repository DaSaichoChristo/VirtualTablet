#!/usr/bin/env bash
# Verification runner for the latency pass (branch `latency`, tag `latency-rc1`,
# frozen host 0.4.0-m4 + frozen APK).
#
# Runs one real-tablet soak (default 1800 s) with a filtered logcat capture,
# animated stimulus on the host's own virtual output, and the host's JSONL
# stats file. All snapshots are read-only; the script never changes Hyprland
# outputs or ADB reverse mappings itself and never clears logcat. The host owns
# creation/removal of its exact output, tunnel, and state.
#
# Usage:
#   scripts/verify/latency_soak.sh [--seconds 1800] [--serial SERIAL]
#                                  [--log-root DIR]
#
# Outputs under <log-root>/<UTC>-soak/:
#   host.log, host-stats.jsonl, logcat.txt, commands.log, checks.tsv,
#   summary.txt, metrics.json, monitor/reverse/process/state snapshots.
set -euo pipefail

export LC_ALL=C

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
ANALYZER="$ROOT_DIR/scripts/verify/latency_analyze.py"
SERIAL="${VT_SERIAL:-XCD1101AC825403908}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify-latency}"
SECONDS_ARG="${VT_SOAK_SECONDS:-1800}"
PREFLIGHT_DIR="${VT_PREFLIGHT_DIR:-$LOG_ROOT/preflight}"
EXPECTED_VERSION="0.4.0-m4"
EXPECTED_APK_SHA="fc89dbf099747a8782095d01b047c05332617d38705e4f0be5fd63196c166949"
APP_PACKAGE="dev.virtualtablet"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --seconds) SECONDS_ARG="$2"; shift 2 ;;
    --serial) SERIAL="$2"; shift 2 ;;
    --log-root) LOG_ROOT="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -n "${XDG_RUNTIME_DIR:-}" ]]; then
  RUNTIME_DIR="$XDG_RUNTIME_DIR/virtualtablet"
else
  RUNTIME_DIR="/run/user/$(id -u)/virtualtablet"
fi

HOST_PID=""
LOGCAT_PID=""
STIMULUS_PID=""
RUN_DIR=""
FOCUS_BEFORE=""
HOST_PORT=""
OUTPUT_NAME=""
HOST_SESSION=""
START_EPOCH=""
END_EPOCH=""
HOST_EXIT_RC=""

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

stop_stimulus() {
  if [[ -n "$STIMULUS_PID" ]]; then
    if pid_alive "$STIMULUS_PID"; then
      kill -TERM -"$STIMULUS_PID" 2>/dev/null || kill -TERM "$STIMULUS_PID" 2>/dev/null || true
      local i=0
      while pid_alive "$STIMULUS_PID" && (( i < 20 )); do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_alive "$STIMULUS_PID"; then
        kill -KILL -"$STIMULUS_PID" 2>/dev/null || kill -KILL "$STIMULUS_PID" 2>/dev/null || true
      fi
    fi
    wait "$STIMULUS_PID" 2>/dev/null || true
    STIMULUS_PID=""
  fi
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

stop_host() {
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
    local i=0
    while pid_alive "$HOST_PID" && (( i < 120 )); do
      sleep 0.1
      i=$((i + 1))
    done
    if pid_alive "$HOST_PID"; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      i=0
      while pid_alive "$HOST_PID" && (( i < 30 )); do
        sleep 0.1
        i=$((i + 1))
      done
      if pid_alive "$HOST_PID"; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
      fi
    fi
    wait "$HOST_PID" 2>/dev/null || true
  fi
  HOST_PID=""
}

restore_focus() {
  if [[ -n "$FOCUS_BEFORE" && "$FOCUS_BEFORE" != vt-* ]] && command -v hyprctl >/dev/null 2>&1; then
    hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$FOCUS_BEFORE\" }))" >/dev/null 2>&1 || true
  fi
}

cleanup_on_exit() {
  local rc=$?
  trap - EXIT INT TERM
  stop_stimulus
  stop_host
  stop_logcat
  restore_focus
  exit "$rc"
}
trap cleanup_on_exit EXIT INT TERM

record_tsv() { # file level name detail
  printf '%s\t%s\t%s\n' "$2" "$3" "$4" >> "$1"
}

init_run_dir() {
  mkdir -p "$LOG_ROOT"
  local base dir n=1
  base="$LOG_ROOT/$(date -u +%Y%m%dT%H%M%SZ)-soak"
  dir="$base"
  while [[ -e "$dir" ]]; do
    dir="${base}-$n"
    n=$((n + 1))
  done
  mkdir -p "$dir"
  RUN_DIR="$dir"
  : > "$RUN_DIR/commands.log"
  : > "$RUN_DIR/preflight-checks.tsv"
  : > "$RUN_DIR/runtime-checks.tsv"
}

if ! [[ "$SECONDS_ARG" =~ ^[0-9]+$ ]] || (( SECONDS_ARG < 5 || SECONDS_ARG > 7200 )); then
  echo "invalid --seconds: $SECONDS_ARG" >&2
  exit 2
fi

init_run_dir
PF="$RUN_DIR/preflight-checks.tsv"
RT="$RUN_DIR/runtime-checks.tsv"
echo "run_dir=$RUN_DIR"

# ---------------------------------------------------------------------------
# Preflight (read-only + record exact baseline)
# ---------------------------------------------------------------------------
mkdir -p "$LOG_ROOT/preflight"
if [[ -f "$PREFLIGHT_DIR/monitors-before.json" ]]; then
  cp "$PREFLIGHT_DIR/monitors-before.json" "$RUN_DIR/monitors-before.json"
  cp "$PREFLIGHT_DIR/reverse-before.txt" "$RUN_DIR/reverse-before.txt"
else
  hyprctl -j monitors > "$RUN_DIR/monitors-before.json"
  adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-before.txt" 2>&1 || true
fi
ls -la "$RUNTIME_DIR" > "$RUN_DIR/runtime-dir-before.txt" 2>&1 || true

HOST_VERSION="$("$HOST_BIN" --version 2>&1 || true)"
HOST_SHA="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
APK_SHA="$(sha256sum "$APK_PATH" | awk '{print $1}')"
printf '%s\n' "$HOST_VERSION" > "$RUN_DIR/host-version.txt"
printf '%s  %s\n%s  %s\n' "$HOST_SHA" "$HOST_BIN" "$APK_SHA" "$APK_PATH" > "$RUN_DIR/hashes-before.txt"

if [[ "$HOST_VERSION" == *"$EXPECTED_VERSION"* ]]; then
  record_tsv "$PF" PASS artifact_host_version "version=$HOST_VERSION expected=$EXPECTED_VERSION sha256=$HOST_SHA"
else
  record_tsv "$PF" FAIL artifact_host_version "version='$HOST_VERSION' expected=$EXPECTED_VERSION"
fi
if [[ "$APK_SHA" == "$EXPECTED_APK_SHA" ]]; then
  record_tsv "$PF" PASS artifact_apk_sha256 "sha256=$APK_SHA matches pinned frozen APK"
else
  record_tsv "$PF" FAIL artifact_apk_sha256 "sha256=$APK_SHA expected=$EXPECTED_APK_SHA"
fi

# Installed device APK check (read-only).
DEV_APK_PATH="$(adb -s "$SERIAL" shell pm path "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | sed 's/^package://' | head -n 1)"
DEV_APK_SHA=""
if [[ -n "$DEV_APK_PATH" ]]; then
  DEV_APK_SHA="$(adb -s "$SERIAL" exec-out cat "$DEV_APK_PATH" 2>/dev/null | sha256sum | awk '{print $1}')"
fi
DEV_VERSION="$(adb -s "$SERIAL" shell dumpsys package "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | sed -n 's/.*versionName=//p' | head -n 1)"
if [[ "$DEV_APK_SHA" == "$EXPECTED_APK_SHA" && "$DEV_VERSION" == "$EXPECTED_VERSION" ]]; then
  record_tsv "$PF" PASS installed_apk "device_sha256=$DEV_APK_SHA versionName=$DEV_VERSION path=$DEV_APK_PATH"
else
  record_tsv "$PF" FAIL installed_apk "device_sha256=$DEV_APK_SHA expected=$EXPECTED_APK_SHA versionName=$DEV_VERSION path=$DEV_APK_PATH"
fi

# Device present/awake.
DEVICES="$(adb -s "$SERIAL" get-state 2>&1 || true)"
TABLET_STATE="$(adb -s "$SERIAL" shell 'dumpsys power | grep -E "mWakefulness=|mHoldingDisplaySuspendBlocker"; settings get system accelerometer_rotation; settings get system user_rotation; getprop ro.build.version.release; cat /proc/sys/kernel/random/boot_id' 2>/dev/null | tr -d '\r')"
printf '%s\n' "$TABLET_STATE" > "$RUN_DIR/tablet-state-before.txt"
if [[ "$DEVICES" == "device" ]] && grep -q "mWakefulness=Awake" <<< "$TABLET_STATE"; then
  record_tsv "$PF" PASS tablet_ready "state=$DEVICES $(echo "$TABLET_STATE" | tr '\n' ' ')"
else
  record_tsv "$PF" FAIL tablet_ready "state=$DEVICES tablet_state=$(echo "$TABLET_STATE" | tr '\n' ' ')"
fi

# Processes relevant to our run must be absent. Unrelated pre-existing vt-host
# processes (e.g. another worktree's --no-adb test double) are recorded but do
# not belong to this run; processes touching our runtime dir, Hyprland source,
# or tablet serial are treated as stray.
ALL_HOSTS="$(pgrep -af '^([^ ]*/)?vt-host( |$)' 2>/dev/null || true)"
RELEVANT_HOSTS=""
EXTERNAL_HOSTS=""
if [[ -n "$ALL_HOSTS" ]]; then
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    if grep -qE -- "--runtime-dir $RUNTIME_DIR( |$)|--source hyprland|--device $SERIAL|--device=XCD" <<< "$line"; then
      RELEVANT_HOSTS+="$line"$'\n'
    else
      EXTERNAL_HOSTS+="$line"$'\n'
    fi
  done <<< "$ALL_HOSTS"
fi
ENC_STRAY="$(pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true)"
: > "$RUN_DIR/external-processes-before.txt"
if [[ -n "$EXTERNAL_HOSTS" ]]; then
  printf '%s' "$EXTERNAL_HOSTS" > "$RUN_DIR/external-processes-before.txt"
  awk '{print $1}' "$RUN_DIR/external-processes-before.txt" | sort -n | tr '\n' ' ' > "$RUN_DIR/external-pids-before.txt"
fi
if [[ -z "$RELEVANT_HOSTS" && -z "$ENC_STRAY" ]]; then
  detail="no pre-existing run-relevant vt-host/encoder ffmpeg"
  if [[ -n "$EXTERNAL_HOSTS" ]]; then
    detail+="; unrelated pre-existing external processes recorded (not ours): $(echo "$EXTERNAL_HOSTS" | tr '\n' ';')"
  fi
  record_tsv "$PF" PASS no_stray_processes "$detail"
else
  record_tsv "$PF" FAIL no_stray_processes "relevant vt-host='$RELEVANT_HOSTS' encoder='$ENC_STRAY'"
fi

if [[ ! -e "$RUNTIME_DIR/state.json" ]]; then
  record_tsv "$PF" PASS state_preflight_clean "no state.json in $RUNTIME_DIR"
else
  record_tsv "$PF" FAIL state_preflight_clean "pre-existing state.json in $RUNTIME_DIR"
fi

FOCUS_BEFORE="$(python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json, sys
try:
    mons = json.load(open(sys.argv[1]))
    print(next((m.get("name", "") for m in mons if m.get("focused")), ""))
except Exception:
    print("")
PY
)"
echo "focus_before=$FOCUS_BEFORE" > "$RUN_DIR/focus-before.txt"

if grep -q $'\tFAIL\t' "$PF"; then
  echo "preflight FAILED:" >&2
  cat "$PF" >&2
  exit 1
fi

# ---------------------------------------------------------------------------
# Run
# ---------------------------------------------------------------------------
start_logcat() {
  : > "$RUN_DIR/logcat.txt"
  adb -s "$SERIAL" logcat -v threadtime -T 1 '*:S' \
    VTSession:V VTMain:V AndroidRuntime:V CCodec:V CCodecBuffers:V MediaCodec:V \
    BLASTBufferQueue:V > "$RUN_DIR/logcat.txt" 2>&1 &
  LOGCAT_PID=$!
  sleep 0.4
  if pid_alive "$LOGCAT_PID"; then
    record_tsv "$RT" PASS logcat_runner "filtered logcat capture pid=$LOGCAT_PID tags=VTSession,VTMain,AndroidRuntime,CCodec,CCodecBuffers,MediaCodec,BLASTBufferQueue (no clear, -T 1)"
  else
    record_tsv "$RT" FAIL logcat_runner "logcat exited immediately"
    LOGCAT_PID=""
    return 1
  fi
}

wait_log_pattern() { # file regex timeout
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

focus_output() {
  local output="$1"
  command -v hyprctl >/dev/null 2>&1 || return 0
  hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$output\" }))" >/dev/null 2>&1 || \
    hyprctl dispatch focusmonitor "$output" >/dev/null 2>&1 || true
}

monitor_id_for_output() {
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

start_stimulus() { # output
  local output="$1"
  local log="$RUN_DIR/stimulus-soak.log"
  focus_output "$output"
  sleep 0.3
  local mid waited_mid=0
  mid="$(monitor_id_for_output "$output")"
  while [[ -z "$mid" ]] && (( waited_mid < 50 )); do
    sleep 0.1
    waited_mid=$((waited_mid + 1))
    mid="$(monitor_id_for_output "$output")"
  done
  local script="$RUN_DIR/anim-soak.sh"
  cat > "$script" <<'SH'
#!/bin/sh
while :; do
  clear
  printf '\033[?25l   VIRTUAL TABLET LATENCY SOAK\n\n   STIMULUS TIME %s\n\n   0123456789 0123456789 0123456789\n' "$(date +%H:%M:%S.%3N)"
  sleep 0.05
done
SH
  chmod 755 "$script"
  setsid foot -a vt-latency-stim -T "VT LATENCY SOAK" -o font=monospace:size=24 -e sh "$script" \
    > "$log" 2>&1 &
  STIMULUS_PID=$!
  local waited=0 ok=0
  while (( waited < 150 )); do
    if ! pid_alive "$STIMULUS_PID"; then
      break
    fi
    if hyprctl -j clients 2>/dev/null | python3 -c '
import json, sys
mid, out = sys.argv[1], sys.argv[2]
try:
    clients = json.load(sys.stdin)
except Exception:
    raise SystemExit(1)
for c in clients:
    if mid and str(c.get("monitor", "")) != str(mid):
        continue
    if str(c.get("class", "")) == "vt-latency-stim":
        print("ok")
        raise SystemExit(0)
raise SystemExit(1)
' "$mid" "$output"
    then
      ok=1
      break
    fi
    sleep 0.1
    waited=$((waited + 1))
  done
  if (( ok == 1 )); then
    record_tsv "$RT" PASS stimulus_soak "vt-latency-stim window visible on focused output $output (monitor_id=$mid pid=$STIMULUS_PID)"
    hyprctl -j clients > "$RUN_DIR/clients-during.json" 2>/dev/null || true
    return 0
  else
    record_tsv "$RT" FAIL stimulus_soak "stimulus window did not appear (monitor_id=$mid pid=$STIMULUS_PID log=$(head -c 200 "$log" 2>/dev/null || true))"
    return 1
  fi
}

record_rss_checkpoints() {
  local out="$RUN_DIR/rss.tsv"
  local load_out="$RUN_DIR/load.tsv"
  printf 'utc\thost_rss_kb\tffmpeg_rss_kb\ttablet_rss_kb\n' > "$out"
  printf 'utc\tloadavg\tcompiler_procs\n' > "$load_out"
  local start=$SECONDS last=$SECONDS
  local host_rss enc_rss tab_rss tab_pid loadavg comp
  while pid_alive "$HOST_PID"; do
    if (( SECONDS - last >= 300 || SECONDS - start == 0 )); then
      loadavg="$(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || true)"
      comp="$(pgrep -xc 'rustc|cargo|gradle|java' 2>/dev/null | tr '\n' '+' || true)"
      printf '%s\t%s\t%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$loadavg" "${comp:-0}" >> "$load_out"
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
    if (( SECONDS - start >= SECONDS_ARG + 240 )); then
      return 1
    fi
    sleep 2
  done
  return 0
}

start_logcat || exit 1

# Host command (recorded verbatim).
HOST_CMD=("$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland \
  --device "$SERIAL" --port 0 --mode auto --target-fps 60 --stats-interval 5 \
  --stats-file "$RUN_DIR/host-stats.jsonl" --once --seconds "$SECONDS_ARG")
printf '%q ' "${HOST_CMD[@]}" | sed 's/ $//' >> "$RUN_DIR/commands.log"
printf '\n' >> "$RUN_DIR/commands.log"

START_EPOCH="$(date +%s.%N)"
"${HOST_CMD[@]}" > "$RUN_DIR/host.log" 2>&1 &
HOST_PID=$!
sleep 0.2
if ! pid_alive "$HOST_PID"; then
  record_tsv "$RT" FAIL host_started "host exited immediately"
  stop_logcat
  exit 1
fi
record_tsv "$RT" PASS host_started "pid=$HOST_PID command=$(cat "$RUN_DIR/commands.log")"

if ! wait_log_pattern "$RUN_DIR/host.log" '^listening: 127\.0\.0\.1:' 20; then
  record_tsv "$RT" FAIL host_listening "no listening line: $(tail -n 3 "$RUN_DIR/host.log" | tr '\n' ' ')"
  stop_host; stop_logcat
  exit 1
fi
record_tsv "$RT" PASS host_listening "listener up"
if ! wait_log_pattern "$RUN_DIR/host.log" '^started streaming to tablet' 50; then
  record_tsv "$RT" FAIL stream_started "authenticated stream did not start: $(tail -n 6 "$RUN_DIR/host.log" | tr '\n' ' ')"
  stop_host; stop_logcat
  exit 1
fi
record_tsv "$RT" PASS stream_started "authenticated stream at native mode"

HOST_PORT="$(sed -nE 's/^listening: 127\.0\.0\.1:([0-9]+).*/\1/p' "$RUN_DIR/host.log" | head -n 1)"
HOST_SESSION="$(sed -nE 's/^stream_start: session=([0-9a-f]+).*/\1/p' "$RUN_DIR/host.log" | head -n 1)"
OUTPUT_NAME="$(python3 - "$RUNTIME_DIR/state.json" <<'PY'
import json, sys
try:
    print(json.load(open(sys.argv[1])).get("output", ""))
except Exception:
    print("")
PY
)"
echo "host_pid=$HOST_PID host_port=$HOST_PORT host_session=$HOST_SESSION output=$OUTPUT_NAME" | tee "$RUN_DIR/run-ids.txt"
hyprctl -j monitors > "$RUN_DIR/monitors-during.json" 2>/dev/null || true
adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-during.txt" 2>&1 || true

if [[ -n "$HOST_PORT" ]] && grep -q "tcp:$HOST_PORT" "$RUN_DIR/reverse-during.txt"; then
  record_tsv "$RT" PASS tunnel_created "host created adb reverse tcp:$HOST_PORT"
else
  record_tsv "$RT" FAIL tunnel_created "expected tcp:$HOST_PORT in reverse-during: $(cat "$RUN_DIR/reverse-during.txt")"
fi

if [[ -z "$OUTPUT_NAME" ]]; then
  record_tsv "$RT" FAIL stimulus_soak "no virtual output name in state.json"
  stop_host; stop_logcat
  exit 1
fi
if ! start_stimulus "$OUTPUT_NAME"; then
  stop_host; stop_stimulus; stop_logcat
  exit 1
fi

echo "soak running: waiting up to $((SECONDS_ARG + 240))s for host --once session to end"
if ! record_rss_checkpoints; then
  record_tsv "$RT" FAIL host_exit "host did not exit within $((SECONDS_ARG + 240))s"
  stop_host
fi
# Wait for natural exit and capture rc.
if [[ -n "$HOST_PID" ]] && ! pid_alive "$HOST_PID"; then
  set +e
  wait "$HOST_PID"
  HOST_EXIT_RC=$?
  set -e
  HOST_PID=""
fi
if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
  # Timeout path: stop own host.
  stop_host
  HOST_EXIT_RC="timeout"
fi
END_EPOCH="$(date +%s.%N)"
if [[ "${HOST_EXIT_RC:-}" == "0" ]]; then
  record_tsv "$RT" PASS host_exit "host exited 0 after --once deadline"
elif [[ -n "${HOST_EXIT_RC:-}" && "$HOST_EXIT_RC" != "timeout" ]]; then
  record_tsv "$RT" FAIL host_exit "host exit rc=$HOST_EXIT_RC"
fi

# Give tablet/host logs a moment to flush, then tear down our own helpers.
sleep 1
stop_stimulus
sleep 0.5
stop_logcat

# Frontend snapshot after cleanup + focus restore.
restore_focus
sleep 0.5
hyprctl -j monitors > "$RUN_DIR/monitors-after.json" 2>/dev/null || true
adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-after.txt" 2>&1 || true
{
  pgrep -a -x vt-host 2>/dev/null || true
  pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true
  pgrep -af "vt-latency-stim|$RUN_DIR/anim-soak.sh|anim-soak.sh" 2>/dev/null || true
} > "$RUN_DIR/processes-after.txt" || true
# Distinguish our own leftovers from unrelated external vt-host processes that
# already existed before the run (or appeared from another worktree).
OUR_LEFTOVER="$(grep -E -- "--runtime-dir $RUNTIME_DIR( |$)|--source hyprland|--device $SERIAL|vt-latency-stim|$RUN_DIR/anim-soak.sh|anim-soak.sh|h264_vaapi|libx264|rawvideo.*pipe:0" "$RUN_DIR/processes-after.txt" 2>/dev/null || true)"
# Also exclude files that are exactly pre-existing external PIDs if their command
# does not match any of our run markers (double safety).
if [[ -n "$OUR_LEFTOVER" ]]; then
  record_tsv "$RT" FAIL no_leftover_processes "own leftover: $(echo "$OUR_LEFTOVER" | tr '\n' ';')"
else
  extra=""
  if [[ -s "$RUN_DIR/processes-after.txt" ]]; then
    extra="; unrelated external processes still present (not ours): $(tr '\n' ';' < "$RUN_DIR/processes-after.txt")"
  fi
  record_tsv "$RT" PASS no_leftover_processes "no vt-host/encoder/stimulus process from this run remaining$extra"
fi

if [[ -e "$RUNTIME_DIR/state.json" ]]; then
  cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-after.json" 2>/dev/null || true
  echo yes > "$RUN_DIR/state-after-exists.txt"
else
  echo no > "$RUN_DIR/state-after-exists.txt"
fi
ls -la "$RUNTIME_DIR" > "$RUN_DIR/runtime-dir-after.txt" 2>&1 || true
"$HOST_BIN" --runtime-dir "$RUNTIME_DIR" status > "$RUN_DIR/status-after.txt" 2>&1 || true
adb -s "$SERIAL" shell pidof "$APP_PACKAGE" 2>/dev/null | tr -d '\r' > "$RUN_DIR/app-alive.txt" || true

HOST_SHA_AFTER="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
APK_SHA_AFTER="$(sha256sum "$APK_PATH" | awk '{print $1}')"
printf '%s  %s\n%s  %s\n' "$HOST_SHA_AFTER" "$HOST_BIN" "$APK_SHA_AFTER" "$APK_PATH" > "$RUN_DIR/hashes-after.txt"
if [[ "$HOST_SHA_AFTER" == "$HOST_SHA" && "$APK_SHA_AFTER" == "$APK_SHA" ]]; then
  record_tsv "$RT" PASS artifacts_unchanged "host+APK hashes identical before/after"
else
  record_tsv "$RT" FAIL artifacts_unchanged "host=$HOST_SHA_AFTER/$HOST_SHA apk=$APK_SHA_AFTER/$APK_SHA"
fi
if [[ -n "$(cat "$RUN_DIR/app-alive.txt")" ]]; then
  record_tsv "$RT" PASS app_alive "dev.virtualtablet process alive pid=$(cat "$RUN_DIR/app-alive.txt")"
else
  record_tsv "$RT" FAIL app_alive "dev.virtualtablet process not alive"
fi

python3 - "$START_EPOCH" "$END_EPOCH" "$RUN_DIR/process-wall.txt" <<'PY'
import sys, datetime
start = float(sys.argv[1]); end = float(sys.argv[2])
with open(sys.argv[3], "w") as f:
    f.write(f"start_utc={datetime.datetime.utcfromtimestamp(start).strftime('%Y-%m-%dT%H:%M:%S.%fZ')}\n")
    f.write(f"end_utc={datetime.datetime.utcfromtimestamp(end).strftime('%Y-%m-%dT%H:%M:%S.%fZ')}\n")
    f.write(f"wall_seconds={end - start:.3f}\n")
PY

set +e
python3 "$ANALYZER" "$RUN_DIR" "$SECONDS_ARG" > "$RUN_DIR/analyzer.out" 2> "$RUN_DIR/analyzer.err"
ANALYZER_RC=$?
set -e
cat "$RUN_DIR/analyzer.out"
if [[ -s "$RUN_DIR/analyzer.err" ]]; then
  echo "analyzer stderr:" >&2
  cat "$RUN_DIR/analyzer.err" >&2
fi
echo "checks_file=$RUN_DIR/checks.tsv"
echo "metrics_file=$RUN_DIR/metrics.json"
echo "RUN_DIR=$RUN_DIR"
exit "$ANALYZER_RC"

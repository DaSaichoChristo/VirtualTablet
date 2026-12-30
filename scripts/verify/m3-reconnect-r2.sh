#!/usr/bin/env bash
# M3 round-2 independent reconnect verification (Verification team).
#
# One host process, 3 sequential authenticated sessions on the real tablet.
# Uses --seconds N without --once so each session ends server-side and the
# Android app reconnects to the same host/output. Host runs with --verbose so
# per-session SPS/PPS and the first-frame IDR are explicitly evidenced.
# Verifies 0 BLASTBufferQueue E lines and 0 other E/F logcat lines, one stable
# virtual output with no output leak, exact SIGINT cleanup, and safety
# snapshots (pre-existing outputs and protected tcp:27100 unchanged).
#
# Safety: never removes ADB reverse mappings, never removes/reconfigures
# Hyprland outputs, only signals the own host/stimulus/logcat PIDs, never
# clears logcat, never moves the pointer.
set -euo pipefail
export LC_ALL=C

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"
SERIAL="${VT_SERIAL:-XCD1101AC825403908}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify-m3-r2}"
APP_PACKAGE="dev.virtualtablet"
EXPECTED_VERSION="${VT_EXPECTED_VERSION:-0.3.0-m3}"
PINNED_HOST_SHA="69e74851c145cb70d4154fbab1752759f9a9cc89896098107348190d9dff8f75"
PINNED_APK_SHA="3e837bb1665fd9ad718f2d5edd863b2c951d793365b5fe8e8629f71c35adc998"
SESSIONS=3
SESSION_SECONDS=12
TIMEOUT_WAIT=$((SESSIONS * (SESSION_SECONDS + 15)))

HOST_PID=""
LOGCAT_PID=""
STIMULUS_PID=""
RUN_DIR=""
CHECKS_FILE=""
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp}/virtualtablet"
FOCUS_BEFORE=""
OUTPUT_NAME=""
HOST_PORT=""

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

pass() { printf 'PASS\t%s\t%s\n' "$1" "$2" >> "$CHECKS_FILE"; }
warn() { printf 'WARN\t%s\t%s\n' "$1" "$2" >> "$CHECKS_FILE"; }
fail() { printf 'FAIL\t%s\t%s\n' "$1" "$2" >> "$CHECKS_FILE"; }

stop_logcat() {
  if [[ -n "$LOGCAT_PID" ]] && pid_alive "$LOGCAT_PID"; then
    kill -TERM "$LOGCAT_PID" 2>/dev/null || true
    for _ in $(seq 1 20); do pid_alive "$LOGCAT_PID" || break; sleep 0.1; done
    pid_alive "$LOGCAT_PID" && kill -KILL "$LOGCAT_PID" 2>/dev/null || true
  fi
  if [[ -n "$LOGCAT_PID" ]]; then wait "$LOGCAT_PID" 2>/dev/null || true; fi
  LOGCAT_PID=""
}

stop_stimulus() {
  if [[ -n "$STIMULUS_PID" ]] && pid_alive "$STIMULUS_PID"; then
    kill -TERM "$STIMULUS_PID" 2>/dev/null || true
    for _ in $(seq 1 20); do pid_alive "$STIMULUS_PID" || break; sleep 0.1; done
    pid_alive "$STIMULUS_PID" && kill -KILL "$STIMULUS_PID" 2>/dev/null || true
  fi
  if [[ -n "$STIMULUS_PID" ]]; then wait "$STIMULUS_PID" 2>/dev/null || true; fi
  STIMULUS_PID=""
}

restore_focus() {
  if [[ -n "$FOCUS_BEFORE" && "$FOCUS_BEFORE" != vt-* ]] && command -v hyprctl >/dev/null 2>&1; then
    hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$FOCUS_BEFORE\" }))" >/dev/null 2>&1 || true
  fi
}

stop_host_sigint() {
  local timeout="${1:-12}" start=$SECONDS
  HOST_EXIT_RC=""
  HOST_SIGINT_MS=""
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    local t0
    t0="$(date +%s%3N)"
    kill -INT "$HOST_PID" 2>/dev/null || true
    while pid_alive "$HOST_PID"; do
      if (( SECONDS - start >= timeout )); then
        kill -TERM "$HOST_PID" 2>/dev/null || true
        sleep 2
        pid_alive "$HOST_PID" && kill -KILL "$HOST_PID" 2>/dev/null || true
        break
      fi
      sleep 0.05
    done
    set +e
    wait "$HOST_PID" 2>/dev/null
    HOST_EXIT_RC=$?
    set -e
    HOST_SIGINT_MS=$(( $(date +%s%3N) - t0 ))
    HOST_PID=""
  fi
}

relevant_processes() {
  {
    pgrep -a -x vt-host 2>/dev/null || true
    pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true
    pgrep -a -x ffplay 2>/dev/null | grep -E 'VT M3|smptebars|testsrc2' || true
    pgrep -a -x foot 2>/dev/null | grep -E 'vt-m3-stim' || true
    pgrep -af '^(/bin/)?sh .*/anim-reconnect\.sh$' 2>/dev/null || true
  } | sort -n
}

snapshot_monitors() { hyprctl -j monitors > "$1" 2> "$1.err" || true; }
snapshot_reverse() { adb -s "$SERIAL" reverse --list > "$1" 2>&1 || true; }
snapshot_processes() { relevant_processes > "$1" || true; }

start_logcat() {
  local out="$1"
  : > "$out"
  adb -s "$SERIAL" logcat -v threadtime -T 1 '*:S' \
    VTMain:V VTSession:V CCodec:V CCodecBuffers:V MediaCodec:V MediaCodecList:V \
    BLASTBufferQueue:V SurfaceView:V AndroidRuntime:E DEBUG:F libc:F \
    > "$out" 2>&1 &
  LOGCAT_PID=$!
  sleep 0.4
  if pid_alive "$LOGCAT_PID"; then pass logcat_runner "filtered logcat capture running (pid=$LOGCAT_PID, no clear)"; else fail logcat_runner "logcat exited immediately"; fi
}

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  stop_stimulus
  if [[ -n "$HOST_PID" ]] && pid_alive "$HOST_PID"; then
    stop_host_sigint 12
  fi
  stop_logcat
  restore_focus
  exit "$rc"
}

snapshot_state() {
  local tag="$1"
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-$tag.json" 2>/dev/null || true
  fi
}

wait_stream_count() { # file count timeout
  local file="$1" want="$2" timeout="$3" waited=0
  while (( waited < timeout * 20 )); do
    if [[ -f "$file" && "$(grep -c '^started streaming to tablet' "$file" || true)" -ge "$want" ]]; then
      return 0
    fi
    if [[ -n "$HOST_PID" ]] && ! pid_alive "$HOST_PID"; then return 1; fi
    sleep 0.05
    waited=$((waited + 1))
  done
  return 1
}

main() {
  while (( $# > 0 )); do
    case "$1" in
      --seconds) SESSION_SECONDS="$2"; shift 2 ;;
      --sessions) SESSIONS="$2"; shift 2 ;;
      --log-root) LOG_ROOT="$2"; shift 2 ;;
      *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
  done
  TIMEOUT_WAIT=$((SESSIONS * (SESSION_SECONDS + 15)))
  [[ "$SESSION_SECONDS" =~ ^[1-9][0-9]*$ && "$SESSIONS" =~ ^[1-9][0-9]*$ ]] || { echo "bad numeric option" >&2; exit 2; }

  mkdir -p "$LOG_ROOT"
  RUN_DIR="$LOG_ROOT/$(date -u +%Y%m%dT%H%M%SZ)-reconnect-r2"
  while [[ -e "$RUN_DIR" ]]; do RUN_DIR="${RUN_DIR}-1"; done
  mkdir -p "$RUN_DIR"
  CHECKS_FILE="$RUN_DIR/checks.tsv"
  : > "$CHECKS_FILE"
  SUMMARY_FILE="$RUN_DIR/summary.txt"
  : > "$SUMMARY_FILE"
  exec > >(tee -a "$SUMMARY_FILE") 2>&1
  trap cleanup EXIT
  trap 'exit 130' INT

  local started_utc
  started_utc="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "=== M3 r2 reconnect: $SESSIONS sessions x ${SESSION_SECONDS}s on one host ==="
  echo "started_utc=$started_utc"
  echo "run_dir=$RUN_DIR"
  echo "runtime_dir=$RUNTIME_DIR"

  # ---- preflight (read-only) ----
  local hsha asha ver
  hsha="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  asha="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  {
    echo "$hsha  $HOST_BIN"
    stat -c '%n size=%s mtime=%y' "$HOST_BIN"
    echo "$asha  $APK_PATH"
    stat -c '%n size=%s mtime=%y' "$APK_PATH"
  } > "$RUN_DIR/artifacts.sha256"
  if [[ "$hsha" == "$PINNED_HOST_SHA" ]]; then pass artifact_host_pinned "sha256=$hsha"; else fail artifact_host_pinned "sha256=$hsha expected=$PINNED_HOST_SHA"; fi
  if [[ "$asha" == "$PINNED_APK_SHA" ]]; then pass artifact_apk_pinned "sha256=$asha"; else fail artifact_apk_pinned "sha256=$asha expected=$PINNED_APK_SHA"; fi
  ver="$("$HOST_BIN" --version 2>&1 || true)"
  if [[ "$ver" == *"$EXPECTED_VERSION"* ]]; then pass host_version "version=$ver"; else fail host_version "version=$ver expected=$EXPECTED_VERSION"; fi

  local stray
  stray="$(pgrep -a -x vt-host 2>/dev/null || true)"
  if [[ -z "$stray" ]]; then pass no_stray_vt_host "none before run"; else fail no_stray_vt_host "$stray"; fi
  stray="$(pgrep -a -x ffmpeg 2>/dev/null | grep -E 'h264_vaapi|libx264|rawvideo.*pipe:0|pipe:1' || true)"
  if [[ -z "$stray" ]]; then pass no_stray_encoder "none before run"; else fail no_stray_encoder "$stray"; fi
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-before.json" 2>/dev/null || true
    fail state_preflight_clean "pre-existing state at $RUNTIME_DIR/state.json"
  else
    pass state_preflight_clean "no state.json before run"
  fi
  snapshot_monitors "$RUN_DIR/monitors-before.json"
  snapshot_reverse "$RUN_DIR/reverse-before.txt"
  snapshot_processes "$RUN_DIR/processes-before.txt"
  local reverse_before device_state
  reverse_before="$(cat "$RUN_DIR/reverse-before.txt")"
  if grep -q 'tcp:27100' "$RUN_DIR/reverse-before.txt"; then pass protected_mapping_preflight "tcp:27100 present before run"; else warn protected_mapping_preflight "tcp:27100 absent before run"; fi
  device_state="$(adb -s "$SERIAL" get-state 2>&1 | tr -d '\r' || true)"
  if [[ "$device_state" == "device" ]]; then pass adb_device "serial=$SERIAL state=device"; else fail adb_device "get-state=$device_state"; fi
  if python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json, sys
mons = json.load(open(sys.argv[1]))
names = {m.get("name") for m in mons}
raise SystemExit(0 if {"DP-2", "DP-3", "DP-5"} <= names else 1)
PY
  then pass protected_outputs_before "DP-2 DP-3 DP-5 present"; else fail protected_outputs_before "protected outputs missing"; fi
  FOCUS_BEFORE="$(python3 - "$RUN_DIR/monitors-before.json" <<'PY'
import json, sys
for m in json.load(open(sys.argv[1])):
    if m.get("focused"):
        print(m.get("name", "")); break
PY
)"
  echo "focus_before=$FOCUS_BEFORE" > "$RUN_DIR/focus-before.txt"

  if grep -q $'^FAIL\t' "$CHECKS_FILE"; then
    echo "preflight failed; aborting without device side effects"
    exit 1
  fi

  # ---- start logcat + host (no --once) ----
  start_logcat "$RUN_DIR/logcat.txt"
  local -a host_cmd=("$HOST_BIN" --runtime-dir "$RUNTIME_DIR" start --source hyprland --device "$SERIAL" --port 0 --mode auto --target-fps 60 --stats-interval 2 --stats-file "$RUN_DIR/host-stats.jsonl" --seconds "$SESSION_SECONDS" --verbose)
  printf '%q ' "${host_cmd[@]}" > "$RUN_DIR/commands.log"; echo >> "$RUN_DIR/commands.log"
  echo "command: $(cat "$RUN_DIR/commands.log")"
  "${host_cmd[@]}" > "$RUN_DIR/host.log" 2>&1 &
  HOST_PID=$!
  sleep 0.2
  if ! pid_alive "$HOST_PID"; then fail reconnect_host_start "host exited immediately"; exit 1; fi
  local waited=0 ready=0
  while (( waited < 100 )); do
    if grep -q '^listening: 127\.0\.0\.1:' "$RUN_DIR/host.log" && grep -qE '^(launched:|  adb -s )' "$RUN_DIR/host.log"; then ready=1; break; fi
    pid_alive "$HOST_PID" || break
    sleep 0.2; waited=$((waited + 1))
  done
  if (( ready == 1 )); then pass reconnect_host_start "host pid=$HOST_PID listening+launched"; else fail reconnect_host_start "host did not become ready: $(tail -n 3 "$RUN_DIR/host.log" | tr '\n' ' ')"; exit 1; fi
  if ! wait_stream_count "$RUN_DIR/host.log" 1 60; then
    fail reconnect_stream_started "first authenticated stream did not start within 60s"
    exit 1
  fi
  pass reconnect_stream_started "first authenticated stream started"
  HOST_PORT="$(sed -nE 's/^listening: 127\.0\.0\.1:([0-9]+).*/\1/p' "$RUN_DIR/host.log" | head -n1)"
  OUTPUT_NAME="$(python3 - "$RUNTIME_DIR/state.json" <<'PY'
import json, sys
try:
    print(json.load(open(sys.argv[1])).get("output", ""))
except Exception:
    print("")
PY
)"
  echo "host_pid=$HOST_PID output=$OUTPUT_NAME port=$HOST_PORT"
  snapshot_monitors "$RUN_DIR/monitors-during.json"
  snapshot_state "session-1-start"
  snapshot_monitors "$RUN_DIR/monitors-session-1-start.json"

  # ---- animated stimulus on the owned output ----
  if command -v hyprctl >/dev/null 2>&1 && [[ -n "$OUTPUT_NAME" ]]; then
    hyprctl eval "hl.dispatch(hl.dsp.focus({ monitor = \"$OUTPUT_NAME\" }))" >/dev/null 2>&1 || true
  fi
  sleep 0.3
  cat > "$RUN_DIR/anim-reconnect.sh" <<'SH'
#!/bin/sh
while :; do
  clear
  printf '\033[?25l   VIRTUAL TABLET M3 RECONNECT\n\n   STIMULUS TIME %s\n\n   0123456789 0123456789\n' "$(date +%H:%M:%S.%3N)"
  sleep 0.05
done
SH
  chmod 755 "$RUN_DIR/anim-reconnect.sh"
  foot -a vt-m3-stim -T "VT M3 RECONNECT" -o font=monospace:size=24 -e sh "$RUN_DIR/anim-reconnect.sh" > "$RUN_DIR/stimulus-reconnect.log" 2>&1 &
  STIMULUS_PID=$!
  local stim_ok=0 mid
  mid="$(hyprctl -j monitors 2>/dev/null | python3 -c 'import json,sys
try:
    print(next((m.get("id","") for m in json.load(sys.stdin) if m.get("name")==sys.argv[1]), ""))
except Exception:
    print("")' "$OUTPUT_NAME")"
  for _ in $(seq 1 150); do
    if ! pid_alive "$STIMULUS_PID"; then break; fi
    if hyprctl -j clients 2>/dev/null | python3 -c '
import json, sys
mid, = sys.argv[1:2]
for c in json.load(sys.stdin):
    if str(c.get("monitor","")) == str(mid) and str(c.get("class","")) == "vt-m3-stim" and "VT M3 RECONNECT" in str(c.get("title","")):
        raise SystemExit(0)
raise SystemExit(1)
' "$mid"; then stim_ok=1; break; fi
    sleep 0.1
  done
  if (( stim_ok == 1 )); then pass stimulus_reconnect "window visible on output $OUTPUT_NAME (monitor_id=$mid, pid=$STIMULUS_PID)"; else fail stimulus_reconnect "stimulus window not visible"; fi
  hyprctl -j clients > "$RUN_DIR/clients-reconnect.json" 2>/dev/null || true

  # ---- wait for all sessions to complete, snapshotting session boundaries ----
  local deadline=$((SECONDS + TIMEOUT_WAIT)) summaries=0 starts=0 next_end=1 starts_snap=1
  while (( SECONDS < deadline )); do
    summaries="$(grep -c '^stream summary:' "$RUN_DIR/host.log" || true)"
    starts="$(grep -c '^stream_start: session=' "$RUN_DIR/host.log" || true)"
    while (( next_end <= summaries && next_end <= SESSIONS - 1 )); do
      snapshot_monitors "$RUN_DIR/monitors-session-${next_end}-end.json"
      snapshot_state "session-${next_end}-end"
      next_end=$((next_end + 1))
    done
    while (( starts_snap < starts && starts_snap < SESSIONS )); do
      starts_snap=$((starts_snap + 1))
      snapshot_monitors "$RUN_DIR/monitors-session-${starts_snap}-start.json"
      snapshot_state "session-${starts_snap}-start"
    done
    if (( summaries >= SESSIONS )); then break; fi
    if ! pid_alive "$HOST_PID"; then break; fi
    sleep 0.05
  done
  summaries="$(grep -c '^stream summary:' "$RUN_DIR/host.log" || true)"
  snapshot_monitors "$RUN_DIR/monitors-session-${SESSIONS}-end.json"
  snapshot_state "session-${SESSIONS}-end"
  snapshot_monitors "$RUN_DIR/monitors-before-stop.json"
  snapshot_state "last-session"
  if (( summaries >= SESSIONS )); then
    pass reconnect_sessions_completed "completed stream summaries=$summaries (requested $SESSIONS) in $(grep -c '^started streaming to tablet' "$RUN_DIR/host.log" || true) started sessions"
  else
    fail reconnect_sessions_completed "completed stream summaries=$summaries (requested $SESSIONS) after ${TIMEOUT_WAIT}s"
  fi

  # ---- SIGINT cleanup ----
  stop_host_sigint 12
  stop_stimulus
  stop_logcat
  snapshot_monitors "$RUN_DIR/monitors-after.json"
  snapshot_reverse "$RUN_DIR/reverse-after.txt"
  snapshot_processes "$RUN_DIR/processes-after.txt"
  if [[ -e "$RUNTIME_DIR/state.json" ]]; then
    cp -a "$RUNTIME_DIR/state.json" "$RUN_DIR/state-after.json" 2>/dev/null || true
    echo yes > "$RUN_DIR/state-after-exists.txt"
  else
    echo no > "$RUN_DIR/state-after-exists.txt"
  fi
  set +e
  "$HOST_BIN" --runtime-dir "$RUNTIME_DIR" status > "$RUN_DIR/status-after.txt" 2>&1
  local status_rc=$?
  set -e
  echo "$status_rc" > "$RUN_DIR/status-after.rc"
  restore_focus

  if [[ "${HOST_EXIT_RC:-x}" == "0" ]]; then pass sigint_host_exit "host exit 0 after SIGINT in ${HOST_SIGINT_MS} ms"; else fail sigint_host_exit "host exit rc=${HOST_EXIT_RC:-unknown} after ${HOST_SIGINT_MS:-?} ms"; fi
  if grep -q '^signal: SIGINT received' "$RUN_DIR/host.log"; then pass sigint_logged "SIGINT marker logged"; else fail sigint_logged "SIGINT marker missing"; fi
  local hsha_after asha_after
  hsha_after="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  asha_after="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  if [[ "$hsha_after" == "$hsha" && "$asha_after" == "$asha" ]]; then pass artifacts_unchanged "host and APK hashes unchanged"; else fail artifacts_unchanged "artifact changed during run"; fi

  # ---- analysis ----
  python3 "$ROOT_DIR/scripts/verify/m3_reconnect_r2_analyze.py" "$RUN_DIR" "$SESSIONS" | while IFS=$'\t' read -r lvl name detail; do
    printf '%s\t%s\t%s\n' "$lvl" "$name" "$detail" >> "$CHECKS_FILE"
  done
  python3 "$ROOT_DIR/scripts/verify/m3_analyze.py" safety "$RUN_DIR" | while IFS=$'\t' read -r lvl name detail; do
    printf '%s\t%s\t%s\n' "$lvl" "$name" "$detail" >> "$CHECKS_FILE"
  done

  local pass_n warn_n fail_n
  pass_n="$(awk -F'\t' '$1=="PASS"{c++} END{print c+0}' "$CHECKS_FILE")"
  warn_n="$(awk -F'\t' '$1=="WARN"{c++} END{print c+0}' "$CHECKS_FILE")"
  fail_n="$(awk -F'\t' '$1=="FAIL"{c++} END{print c+0}' "$CHECKS_FILE")"
  echo "=== summary: reconnect r2 ==="
  echo "finished_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "checks: PASS=$pass_n WARN=$warn_n FAIL=$fail_n"
  while IFS=$'\t' read -r lvl name detail; do echo "  [$lvl] $name: $detail"; done < "$CHECKS_FILE"
  if (( fail_n > 0 )); then echo "RESULT: FAIL ($fail_n failing)"; exit 1; else echo "RESULT: PASS ($warn_n warning(s))"; exit 0; fi
}

main "$@"

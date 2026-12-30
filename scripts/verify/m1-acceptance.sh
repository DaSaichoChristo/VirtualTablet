#!/usr/bin/env bash
# Virtual Tablet M1 independent acceptance runner (Verification team).
#
# Modes:
#   record      device-free: vt-host record --encoder x264 and --encoder vaapi,
#               5 s each, validated with ffprobe (profile, size, color metadata)
#   smoke       final build: vt-host start --once --seconds 30 (override --seconds)
#   reconnect   one host, 3 consecutive 8 s sessions (no --once), stop with SIGINT
#   soak        final build: vt-host start --once --seconds 600 (override --seconds)
#   all         record, smoke, reconnect, soak sequentially
#
# Safety invariants:
#   - Never runs `adb reverse --remove-all`.
#   - Never touches the unrelated pre-existing `tcp:27100` mapping; always
#     passes `--port 0` to vt-host and asserts the chosen port is not 27100.
#   - Only kills processes started by this run (vt-host / adb logcat).
#   - Does not build, install, or edit production code.
#
# Usage:
#   scripts/verify/m1-acceptance.sh <mode> [options]
# Options:
#   --seconds N          override smoke/soak duration (default 30 / 600)
#   --sessions N         reconnect session count (default 3)
#   --session-seconds N  reconnect per-session seconds (default 8)
#   --serial SERIAL      ADB serial (default XCD1101AC825403908)
#   --log-root DIR       log root (default /tmp/vt-verify)
#
# Environment equivalents: VT_SERIAL, VT_LOG_ROOT, VT_SMOKE_SECONDS,
# VT_SOAK_SECONDS, VT_RECONNECT_SESSIONS, VT_RECONNECT_SECONDS,
# VT_RECORD_SECONDS.
set -euo pipefail

export LC_ALL=C

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN="${VT_HOST_BIN:-$ROOT_DIR/target/release/vt-host}"
APK_PATH="${VT_APK_PATH:-$ROOT_DIR/android/app/build/outputs/apk/debug/app-debug.apk}"

DEFAULT_SERIAL="XCD1101AC825403908"
SERIAL="${VT_SERIAL:-$DEFAULT_SERIAL}"
LOG_ROOT="${VT_LOG_ROOT:-/tmp/vt-verify}"
PROTECTED_PORT=27100
APP_PACKAGE="dev.virtualtablet"
EXPECTED_VERSION="0.1.0-m1"

SMOKE_SECONDS="${VT_SMOKE_SECONDS:-30}"
SOAK_SECONDS="${VT_SOAK_SECONDS:-600}"
RECORD_SECONDS="${VT_RECORD_SECONDS:-5}"
RECONNECT_SESSIONS="${VT_RECONNECT_SESSIONS:-3}"
RECONNECT_SECONDS="${VT_RECONNECT_SECONDS:-8}"

HOST_PID=""
LOGCAT_PID=""
RUN_DIR=""
SUMMARY_FILE=""
CHECKS_FILE=""
HOST_PORT=""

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
  stop_logcat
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

# ---------------------------------------------------------------------------
# ADB / process helpers
# ---------------------------------------------------------------------------
start_logcat() {
  local log="$RUN_DIR/logcat.txt"
  : > "$log"
  : > "$RUN_DIR/logcat-adb.err"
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
}

preflight_host_binary() {
  if [[ ! -x "$HOST_BIN" ]]; then
    die "host binary missing or not executable: $HOST_BIN (build with cargo build --release first)"
  fi
  local hash
  hash="$(sha256sum "$HOST_BIN" | awk '{print $1}')"
  {
    echo "$hash  $HOST_BIN"
    stat -c '%n size=%s mtime=%y' "$HOST_BIN"
  } >> "$RUN_DIR/artifacts.sha256"
  pass artifact_host "sha256=$hash"
}

preflight_device() {
  command -v adb >/dev/null 2>&1 || die "adb not found in PATH"
  if [[ ! -f "$APK_PATH" ]]; then
    die "final APK not found at $APK_PATH"
  fi
  local apk_hash
  apk_hash="$(sha256sum "$APK_PATH" | awk '{print $1}')"
  {
    echo "$apk_hash  $APK_PATH"
    stat -c '%n size=%s mtime=%y' "$APK_PATH"
  } >> "$RUN_DIR/artifacts.sha256"

  local state
  state="$(adb -s "$SERIAL" get-state 2>&1 | tr -d '\r' || true)"
  if [[ "$state" != "device" ]]; then
    die "ADB device $SERIAL is not ready (get-state: ${state:-empty})"
  fi
  pass adb_device "serial=$SERIAL state=device"

  {
    echo "serial=$SERIAL"
    adb -s "$SERIAL" shell \
      'getprop ro.product.manufacturer; getprop ro.product.model; getprop ro.build.version.release; getprop ro.build.version.sdk; wm size; wm density' \
      2>&1 | tr -d '\r' || true
  } > "$RUN_DIR/device.txt"

  # APK installed and matches the local final artifact.
  local pm_path apk_on_device local_hash dev_hash version_name
  pm_path="$(adb -s "$SERIAL" shell pm path "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | awk '/^package:/{print; exit}' || true)"
  if [[ "$pm_path" != package:* ]]; then
    die "APK $APP_PACKAGE is not installed on $SERIAL (pm path empty)"
  fi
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
    warn apk_installed "could not hash device base.apk; local final APK sha256=${apk_hash:0:16}... installed at $pm_path"
  else
    fail apk_installed "installed base.apk sha256=$dev_hash != local final APK $apk_hash (stale APK installed)"
  fi
  if [[ "$version_name" == "$EXPECTED_VERSION" ]]; then
    pass apk_version "versionName=$EXPECTED_VERSION"
  else
    warn apk_version "versionName=${version_name:-unknown} (expected $EXPECTED_VERSION)"
  fi

  # No stray vt-host or vt-host encoder ffmpeg before we start.
  local stray_hosts stray_ffmpeg
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  if [[ -n "$stray_hosts" ]]; then
    printf '%s\n' "$stray_hosts" > "$RUN_DIR/stray-before.txt"
    die "pre-existing vt-host process running: $stray_hosts"
  fi
  pass no_stray_vt_host "none before run"
  stray_ffmpeg="$(pgrep -af 'ffmpeg.*testsrc2.*pipe:1' 2>/dev/null || true)"
  if [[ -n "$stray_ffmpeg" ]]; then
    printf '%s\n' "$stray_ffmpeg" > "$RUN_DIR/encoder-ffmpeg-before.txt"
    die "pre-existing vt-host encoder ffmpeg running: $stray_ffmpeg"
  fi
  pass no_stray_encoder_ffmpeg "none before run"

  # Reverse tunnel snapshot; tcp:27100 is unrelated and protected.
  : > "$RUN_DIR/reverse-before.txt"
  adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-before.txt" 2>&1 || true
  mapping_lines "$RUN_DIR/reverse-before.txt" "$PROTECTED_PORT" > "$RUN_DIR/protected-before.txt"
  if [[ -s "$RUN_DIR/protected-before.txt" ]]; then
    pass protected_mapping_preflight "tcp:$PROTECTED_PORT present before run (unrelated, will not be touched)"
  else
    warn protected_mapping_preflight "tcp:$PROTECTED_PORT not present before run (still protected from removal)"
  fi

  # Display mode baseline (tablet default 90 Hz) - informational.
  adb -s "$SERIAL" shell dumpsys display 2>/dev/null | tr -d '\r' \
    | grep -E 'mActiveModeId|mMode|refreshRate|DisplayMode|mDefaultModeId' 2>/dev/null \
    | head -n 60 > "$RUN_DIR/display-before.txt" || true
}

# ---------------------------------------------------------------------------
# Log parsers
# ---------------------------------------------------------------------------
extract_host_port() {
  local log="$1"
  [[ -f "$log" ]] || return 0
  awk '
    /^adb tunnel: tcp:[0-9]+ -> tcp:[0-9]+/ {
      line = $0
      sub(/^adb tunnel: tcp:/, "", line)
      sub(/[^0-9].*$/, "", line)
      print line
      exit
    }
    /^listening: 127\.0\.0\.1:[0-9]+/ {
      line = $0
      sub(/^listening: 127\.0\.0\.1:/, "", line)
      sub(/[^0-9].*$/, "", line)
      print line
      exit
    }
  ' "$log" 2>/dev/null || true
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
    function flush_session() {
      if (in_session) {
        if (seen_steady) steady_sum += (sess_last_after - base_drop)
        if (sess_first_drop >= 0) first_drop_sum += sess_first_drop
        sessions_with_stats++
      }
    }
    BEGIN {
      ready = 0; streaming = 0; idr = 0; nonidr = 0; summaries = 0;
      sum_frames = 0; sum_mb = 0; sum_dur = 0;
      last_sf = 0; last_smb = 0; last_sdur = 0; last_sfps = 0;
      nstats = 0; fps_min = 0; fps_max = 0; fps_sum = 0;
      da_min = 0; da_max = 0; da_sum = 0;
      dm_min = 0; dm_max = 0; dm_sum = 0;
      last_in = 0; last_ren = 0; last_drp = 0; last_codec = "";
      keyreq = 0; last_kreq = 0;
      nrate = 0; rfps_min = 0; rfps_max = 0; rfps_sum = 0;
      rmb_min = 0; rmb_max = 0; rmb_sum = 0;
      ended = 0; disconnect = 0; errors = 0;
      in_session = 0; sess_stats = 0; seen_steady = 0; base_drop = 0;
      sess_first_drop = -1; sess_last_after = 0;
      steady_sum = 0; first_drop_sum = 0; sessions_with_stats = 0;
    }
    /^tablet ready:/ {
      flush_session()
      in_session = 1; sess_stats = 0; seen_steady = 0; base_drop = 0
      sess_first_drop = -1; sess_last_after = 0
      ready++
      next
    }
    /^started streaming to tablet/ {
      streaming++
      if ($0 ~ /\(first frame: IDR\)/) idr++; else nonidr++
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
            fps_min = fps; fps_max = fps
            da_min = davg; da_max = davg
            dm_min = dmax; dm_max = dmax
          } else {
            if (fps < fps_min) fps_min = fps
            if (fps > fps_max) fps_max = fps
            if (davg < da_min) da_min = davg
            if (davg > da_max) da_max = davg
            if (dmax < dm_min) dm_min = dmax
            if (dmax > dm_max) dm_max = dmax
          }
          nstats++
          fps_sum += fps; da_sum += davg; dm_sum += dmax
          last_in = rec; last_ren = ren; last_drp = drp; last_codec = codec
          if (in_session) {
            sess_stats++
            if (sess_first_drop < 0) sess_first_drop = drp
            if (sess_stats >= 5) {
              if (!seen_steady) { base_drop = drp; seen_steady = 1 }
              sess_last_after = drp
            }
          }
        }
      }
      next
    }
    /^stream: / {
      s = $0
      sub(/^stream: /, "", s)
      rfps = next_num(s); s = REST
      rmb = next_num(s); s = REST
      rframes = next_num(s); s = REST
      rkreq = next_num(s)
      if (rfps >= 0 && rmb >= 0) {
        if (nrate == 0) {
          rfps_min = rfps; rfps_max = rfps
          rmb_min = rmb; rmb_max = rmb
        } else {
          if (rfps < rfps_min) rfps_min = rfps
          if (rfps > rfps_max) rfps_max = rfps
          if (rmb < rmb_min) rmb_min = rmb
          if (rmb > rmb_max) rmb_max = rmb
        }
        nrate++
        rfps_sum += rfps; rmb_sum += rmb
      }
      if (rkreq >= 0) last_kreq = rkreq
      next
    }
    /^tablet requested a keyframe/ { keyreq++; next }
    /^encoder finished/ { ended++; next }
    /^tablet disconnected/ { disconnect++; next }
    /^(error:|session ended with error|accept failed|rejected client)/ { errors++; next }
    /panicked/ { errors++; next }
    END {
      flush_session()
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
      printf "stats_lines=%d\n", nstats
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
      printf "startup_dropped_sum=%d\n", first_drop_sum
      printf "steady_state_drop_delta=%d\n", steady_sum
      printf "sessions_with_stats=%d\n", sessions_with_stats
      printf "keyframe_requests=%d\n", keyreq
      printf "last_keyframe_request_total=%d\n", last_kreq
      printf "rate_lines=%d\n", nrate
      printf "rate_fps_min=%.2f\n", rfps_min
      printf "rate_fps_avg=%.2f\n", (nrate > 0 ? rfps_sum / nrate : 0)
      printf "rate_fps_max=%.2f\n", rfps_max
      printf "rate_mbps_min=%.2f\n", rmb_min
      printf "rate_mbps_avg=%.2f\n", (nrate > 0 ? rmb_sum / nrate : 0)
      printf "rate_mbps_max=%.2f\n", rmb_max
      printf "encoder_finished_events=%d\n", ended
      printf "tablet_disconnects=%d\n", disconnect
      printf "host_error_lines=%d\n", errors
      printf "last_codec=%s\n", last_codec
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
      printf "harmless_no_metrics_warnings=%d\n", harmless
      printf "decoder_lines=%d\n", decoder_lines
      printf "stream_started_logs=%d\n", stream_started
      printf "display_mode_lines=%d\n", display_lines
      printf "display_entry_lines=%d\n", display_entries
      printf "display_ok_results=%d\n", display_ok
      printf "display_failure_lines=%d\n", display_fail
      printf "fatal_process_lines=%d\n", fatal_process_lines
      printf "vtmain_fatal_lines=%d\n", vtmain_fatal
    }
  ' "$log" > "$out" || true
}

# ---------------------------------------------------------------------------
# Post-run collection and shared checks
# ---------------------------------------------------------------------------
common_post_run() {
  local mode="$1"
  stop_logcat
  : > "$RUN_DIR/reverse-after.txt"
  adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-after.txt" 2>&1 || true
  mapping_lines "$RUN_DIR/reverse-after.txt" "$PROTECTED_PORT" > "$RUN_DIR/protected-after.txt"

  HOST_PORT="$(extract_host_port "$RUN_DIR/host.log")"
  if [[ -z "$HOST_PORT" ]]; then
    fail tunnel_removed "could not parse host port from host.log"
  else
    echo "$HOST_PORT" > "$RUN_DIR/host-port.txt"
    if [[ "$HOST_PORT" == "$PROTECTED_PORT" ]]; then
      fail tunnel_removed "host unexpectedly used protected port $PROTECTED_PORT; refusing to remove it"
    elif mapping_present "$RUN_DIR/reverse-after.txt" "$HOST_PORT"; then
      fail tunnel_removed "host reverse mapping tcp:$HOST_PORT still present after host exit"
      # Last-resort hygiene: remove ONLY this run's exact mapping, never 27100.
      adb -s "$SERIAL" reverse --remove "tcp:$HOST_PORT" >/dev/null 2>&1 || true
      adb -s "$SERIAL" reverse --list > "$RUN_DIR/reverse-after-cleanup.txt" 2>&1 || true
      if mapping_present "$RUN_DIR/reverse-after-cleanup.txt" "$HOST_PORT"; then
        warn tunnel_residue_cleanup "could not remove leftover tcp:$HOST_PORT mapping"
      else
        warn tunnel_residue_cleanup "removed leftover tcp:$HOST_PORT mapping created by this run"
      fi
    else
      pass tunnel_removed "host mapping tcp:$HOST_PORT absent after host exit"
    fi
  fi

  if diff -u "$RUN_DIR/protected-before.txt" "$RUN_DIR/protected-after.txt" > "$RUN_DIR/protected-diff.txt" 2>&1; then
    if [[ -s "$RUN_DIR/protected-after.txt" ]]; then
      pass protected_mapping_unchanged "tcp:$PROTECTED_PORT mapping unchanged: $(tr '\n' ';' < "$RUN_DIR/protected-after.txt")"
    else
      pass protected_mapping_unchanged "tcp:$PROTECTED_PORT absent before and after (untouched)"
    fi
  else
    fail protected_mapping_unchanged "tcp:$PROTECTED_PORT mapping changed; see protected-diff.txt"
  fi

  local stray_hosts stray_ffmpeg
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  if [[ -n "$stray_hosts" ]]; then
    fail no_lingering_vt_host "$stray_hosts"
  else
    pass no_lingering_vt_host "no vt-host process after run"
  fi
  stray_ffmpeg="$(pgrep -af 'ffmpeg.*testsrc2.*pipe:1' 2>/dev/null || true)"
  if [[ -n "$stray_ffmpeg" ]]; then
    fail no_lingering_ffmpeg "$stray_ffmpeg"
  else
    pass no_lingering_ffmpeg "no testsrc2/pipe:1 ffmpeg process after run"
  fi

  local app_pid
  app_pid="$(adb -s "$SERIAL" shell pidof "$APP_PACKAGE" 2>/dev/null | tr -d '\r' | tr '\n' ' ' | sed 's/[[:space:]]*$//' || true)"
  echo "app_pid_after=${app_pid:-none}" > "$RUN_DIR/app-process.txt"
  if [[ -n "$app_pid" ]]; then
    pass app_process_alive "dev.virtualtablet still running after stream end (pid=$app_pid)"
  else
    fail app_process_alive "dev.virtualtablet process not running after stream end (possible crash/exit)"
  fi

  grep -inE '(^|[^a-zA-Z])error:|panicked|session ended with error|rejected client|accept failed|failed to ' \
    "$RUN_DIR/host.log" > "$RUN_DIR/host-errors.txt" 2>/dev/null || true
  grep '^stream summary:' "$RUN_DIR/host.log" > "$RUN_DIR/summaries.txt" 2>/dev/null || true

  parse_host_log "$RUN_DIR/host.log" "$RUN_DIR/host-metrics.txt"
  analyze_logcat "$RUN_DIR/logcat.txt" "$RUN_DIR/logcat-metrics.txt"

  # Display mode after run (informational evidence).
  adb -s "$SERIAL" shell dumpsys display 2>/dev/null | tr -d '\r' \
    | grep -E 'mActiveModeId|mMode|refreshRate|DisplayMode|mDefaultModeId' 2>/dev/null \
    | head -n 60 > "$RUN_DIR/display-after.txt" || true

  report ""
  report "host_port=${HOST_PORT:-unknown}"
  report "reverse-before:"
  sed 's/^/  /' "$RUN_DIR/reverse-before.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  report "reverse-after:"
  sed 's/^/  /' "$RUN_DIR/reverse-after.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  report "host-errors.txt lines: $(wc -l < "$RUN_DIR/host-errors.txt" | tr -d ' ')"
  report "stream summaries:"
  sed 's/^/  /' "$RUN_DIR/summaries.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  report "host metrics:"
  sed 's/^/  /' "$RUN_DIR/host-metrics.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  report "logcat metrics:"
  sed 's/^/  /' "$RUN_DIR/logcat-metrics.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  if [[ -s "$RUN_DIR/logcat-display.txt" ]]; then
    report "logcat display-mode lines:"
    sed 's/^/  /' "$RUN_DIR/logcat-display.txt" | tee -a "$SUMMARY_FILE" >/dev/null
  fi
  if [[ -s "$RUN_DIR/logcat-errors.txt" ]]; then
    report "logcat error excerpt:"
    sed -n '1,20p' "$RUN_DIR/logcat-errors.txt" | sed 's/^/  /' | tee -a "$SUMMARY_FILE" >/dev/null
  fi
  if [[ -s "$RUN_DIR/logcat-adb.err" ]]; then
    report "logcat adb stderr:"
    sed -n '1,10p' "$RUN_DIR/logcat-adb.err" | sed 's/^/  /' | tee -a "$SUMMARY_FILE" >/dev/null
  fi
  report ""
}

check_common_logcat() { # expected_stream_started_min
  local expected_min="${1:-1}"
  local m="$RUN_DIR/logcat-metrics.txt"
  local val

  val="$(get_metric "$m" decoder_errors)"; val="${val:-0}"
  if [[ "$val" == "0" ]]; then
    pass logcat_decoder_errors "0 decoder error lines (CCodec/CCodecBuffers/MediaCodec/BLASTBufferQueue E/F)"
  else
    fail logcat_decoder_errors "$val decoder error line(s); see logcat-errors.txt"
  fi

  val="$(get_metric "$m" fatal_crashes)"; val="${val:-0}"
  local fatal_proc vtmain_fatal
  fatal_proc="$(get_metric "$m" fatal_process_lines)"; fatal_proc="${fatal_proc:-0}"
  vtmain_fatal="$(get_metric "$m" vtmain_fatal_lines)"; vtmain_fatal="${vtmain_fatal:-0}"
  if [[ "$val" == "0" && "$fatal_proc" == "0" ]]; then
    pass logcat_fatal_crashes "0 fatal crashes (FATAL EXCEPTION / Fatal signal / Process: dev.virtualtablet)"
  else
    fail logcat_fatal_crashes "fatal crash markers=$val process lines=$fatal_proc; see logcat-errors.txt"
  fi
  if [[ "$vtmain_fatal" == "0" ]]; then
    pass logcat_vtmain_fatal "0 VTMain fatal: lines"
  else
    fail logcat_vtmain_fatal "$vtmain_fatal VTMain fatal: line(s)"
  fi

  val="$(get_metric "$m" runtime_errors)"; val="${val:-0}"
  if [[ "$val" == "0" ]]; then
    pass logcat_runtime_errors "0 AndroidRuntime E/F lines"
  else
    fail logcat_runtime_errors "$val AndroidRuntime E/F line(s); see logcat-errors.txt"
  fi

  val="$(get_metric "$m" app_errors)"; val="${val:-0}"
  if [[ "$val" == "0" ]]; then
    pass logcat_app_errors "0 VTSession/VTMain E/F lines"
  else
    fail logcat_app_errors "$val VTSession/VTMain E/F line(s); see logcat-errors.txt"
  fi

  val="$(get_metric "$m" harmless_no_metrics_warnings)"; val="${val:-0}"
  pass logcat_harmless_media_warnings "MediaCodec: no metrics handle found warnings=$val (reported separately, not errors)"

  val="$(get_metric "$m" decoder_warnings)"; val="${val:-0}"
  if [[ "$val" == "0" ]]; then
    pass logcat_decoder_warnings "0 other decoder W lines"
  else
    warn logcat_decoder_warnings "$val other decoder W line(s) (see logcat.txt)"
  fi

  local logcat_lines stream_started decoder_lines
  logcat_lines="$(get_metric "$m" logcat_lines)"; logcat_lines="${logcat_lines:-0}"
  stream_started="$(get_metric "$m" stream_started_logs)"; stream_started="${stream_started:-0}"
  decoder_lines="$(get_metric "$m" decoder_lines)"; decoder_lines="${decoder_lines:-0}"

  if (( logcat_lines > 0 )); then
    pass logcat_capture "captured $logcat_lines filtered logcat line(s)"
  else
    fail logcat_capture "filtered logcat file is empty (see logcat-adb.err)"
  fi
  if (( stream_started >= expected_min )); then
    pass logcat_stream_started "VTMain stream started lines=$stream_started (expected >= $expected_min)"
  else
    fail logcat_stream_started "VTMain stream started lines=$stream_started (expected >= $expected_min)"
  fi
  if (( decoder_lines >= expected_min )); then
    pass logcat_decoder_created "VTSession decoder= lines=$decoder_lines (expected >= $expected_min)"
  else
    fail logcat_decoder_created "VTSession decoder= lines=$decoder_lines (expected >= $expected_min)"
  fi

  # 60 Hz mode switch evidence from the final app's applyRefreshRate logs.
  # (Host hello reports the pre-switch 90 Hz snapshot and is not a failure.)
  local d_entries d_ok d_fail
  d_entries="$(get_metric "$m" display_entry_lines)"; d_entries="${d_entries:-0}"
  d_ok="$(get_metric "$m" display_ok_results)"; d_ok="${d_ok:-0}"
  d_fail="$(get_metric "$m" display_failure_lines)"; d_fail="${d_fail:-0}"
  if (( d_fail > 0 )); then
    fail display_mode_60hz "VTMain applyRefreshRate reported $d_fail failure line(s); see logcat-display.txt"
  elif (( d_entries < expected_min )); then
    fail display_mode_60hz "applyRefreshRate entry lines=$d_entries (expected >= $expected_min; see logcat-display.txt)"
  elif (( d_ok < expected_min )); then
    fail display_mode_60hz "confirmed 60 Hz applyRefreshRate results=$d_ok (expected >= $expected_min; see logcat-display.txt)"
  else
    pass display_mode_60hz "applyRefreshRate confirmed 60 Hz (entries=$d_entries, ok=$d_ok, requested/already-current)"
  fi
}

check_host_clean_log() {
  local hard grep_count
  hard="$(get_metric "$RUN_DIR/host-metrics.txt" host_error_lines)"
  hard="${hard:-0}"
  grep_count="$(wc -l < "$RUN_DIR/host-errors.txt" | tr -d ' ')"
  if [[ "$hard" == "0" && "$grep_count" == "0" ]]; then
    pass host_log_clean "no error/panicked/session-ended-with-error/rejected-client lines"
  else
    fail host_log_clean "host log error-like lines: parsed=$hard grep=$grep_count (see host-errors.txt)"
  fi
}

# ---------------------------------------------------------------------------
# Finish / summary
# ---------------------------------------------------------------------------
finish_run() {
  local title="$1"
  local pass_n warn_n fail_n
  pass_n=$(awk -F'\t' '$1 == "PASS" {c++} END {print c + 0}' "$CHECKS_FILE")
  warn_n=$(awk -F'\t' '$1 == "WARN" {c++} END {print c + 0}' "$CHECKS_FILE")
  fail_n=$(awk -F'\t' '$1 == "FAIL" {c++} END {print c + 0}' "$CHECKS_FILE")

  report "=== summary: $title ==="
  report "run_dir=$RUN_DIR"
  report "finished_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  report "checks: PASS=$pass_n WARN=$warn_n FAIL=$fail_n"
  while IFS=$'\t' read -r level name detail; do
    [[ -n "${level:-}" ]] || continue
    report "  [$level] $name: $detail"
  done < "$CHECKS_FILE"
  if [[ -f "$RUN_DIR/artifacts.sha256" ]]; then
    report "artifacts:"
    sed 's/^/  /' "$RUN_DIR/artifacts.sha256" | tee -a "$SUMMARY_FILE"
  fi
  if [[ $fail_n -gt 0 ]]; then
    report "RESULT: FAIL ($fail_n failing check(s); $warn_n warning(s))"
    return 1
  fi
  report "RESULT: PASS ($warn_n warning(s))"
  return 0
}

# ---------------------------------------------------------------------------
# Record mode (device-free)
# ---------------------------------------------------------------------------
run_record_mode() {
  init_run_dir record
  report "=== Virtual Tablet M1 acceptance: record mode (x264 + vaapi) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_host_binary
  command -v ffprobe >/dev/null 2>&1 || die "ffprobe not found in PATH"

  local enc
  for enc in x264 vaapi; do
    local out="$RUN_DIR/record-$enc.h264"
    local log="$RUN_DIR/host-$enc.log"
    local probe="$RUN_DIR/ffprobe-$enc.txt"
    local perr="$RUN_DIR/ffprobe-$enc.err"
    report "command: $HOST_BIN record --encoder $enc --out $out --seconds $RECORD_SECONDS"
    local rc=0
    set +e
    timeout --signal=INT --kill-after=10 "$((RECORD_SECONDS + 60))" \
      "$HOST_BIN" record --encoder "$enc" --out "$out" --seconds "$RECORD_SECONDS" \
      > "$log" 2>&1
    rc=$?
    set -e

    if [[ $rc -eq 0 ]]; then
      pass "record_${enc}_host_exit" "exit 0"
    else
      fail "record_${enc}_host_exit" "exit $rc (see host-$enc.log)"
    fi
    if [[ -s "$out" ]]; then
      pass "record_${enc}_file" "size=$(stat -c %s "$out") bytes"
    else
      fail "record_${enc}_file" "record output missing or empty: $out"
    fi

    local frc=0
    set +e
    ffprobe -v error -select_streams v:0 -count_frames \
      -show_entries stream=codec_name,profile,width,height,pix_fmt,nb_read_frames,color_range,color_space,color_transfer,color_primaries \
      -of default=nw=1 "$out" > "$probe" 2> "$perr"
    frc=$?
    set -e
    if [[ $frc -eq 0 ]]; then
      pass "record_${enc}_ffprobe" "ffprobe exit 0"
    else
      fail "record_${enc}_ffprobe" "ffprobe exit $frc: $(tr '\n' ' ' < "$perr")"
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
    report "ffprobe [$enc]: codec_name=${codec:-?} profile=${profile:-?} size=${width:-?}x${height:-?} pix_fmt=${pixfmt:-?} nb_read_frames=${nframes:-?} color_range=${crange:-?} color_space=${cspace:-?} color_transfer=${ctrans:-?} color_primaries=${cprim:-?}"

    if [[ "$codec" == "h264" ]]; then
      pass "record_${enc}_codec" "codec_name=h264"
    else
      fail "record_${enc}_codec" "codec_name=${codec:-missing} (expected h264)"
    fi
    if [[ "${profile,,}" == *main* ]]; then
      pass "record_${enc}_profile" "profile=$profile"
    else
      fail "record_${enc}_profile" "profile=${profile:-missing} (expected Main)"
    fi
    if [[ "$width" == "1920" && "$height" == "1200" ]]; then
      pass "record_${enc}_dimensions" "1920x1200"
    else
      fail "record_${enc}_dimensions" "${width:-?}x${height:-?} (expected 1920x1200)"
    fi
    if [[ "$crange" == "tv" && "$cspace" == "bt709" && "$ctrans" == "bt709" && "$cprim" == "bt709" ]]; then
      pass "record_${enc}_color" "color_range=$crange color_space=$cspace color_transfer=$ctrans color_primaries=$cprim"
    else
      fail "record_${enc}_color" "color_range=${crange:-?} color_space=${cspace:-?} color_transfer=${ctrans:-?} color_primaries=${cprim:-?} (expected tv/bt709/bt709/bt709)"
    fi
    # Raw Annex B H.264 carries no container timing, so ffprobe defaults
    # avg_frame_rate to 25/1; verify 60 fps from the frame count over 5 s.
    local expected_frame lo hi
    expected_frame=$((RECORD_SECONDS * 60))
    lo=$((expected_frame - expected_frame * 5 / 100 - 1))
    hi=$((expected_frame + expected_frame * 5 / 100 + 1))
    if [[ "$nframes" =~ ^[0-9]+$ ]] && (( nframes >= lo && nframes <= hi )); then
      pass "record_${enc}_frame_count" "nb_read_frames=$nframes (expected $lo..$hi for ${RECORD_SECONDS}s@60)"
    else
      fail "record_${enc}_frame_count" "nb_read_frames=${nframes:-missing} (expected $lo..$hi for ${RECORD_SECONDS}s@60)"
    fi

    if grep -inE '(^|[^a-zA-Z])error:|panicked|failed to |session ended with error' "$log" \
      > "$RUN_DIR/host-errors-$enc.txt" 2>/dev/null; then
      fail "record_${enc}_log_clean" "$(wc -l < "$RUN_DIR/host-errors-$enc.txt" | tr -d ' ') error-like line(s) in host-$enc.log"
      sed -n '1,10p' "$RUN_DIR/host-errors-$enc.txt" | sed 's/^/  /' | tee -a "$SUMMARY_FILE" >/dev/null
    else
      : > "$RUN_DIR/host-errors-$enc.txt"
      pass "record_${enc}_log_clean" "no error-like lines in host-$enc.log"
    fi
  done

  local stray_hosts stray_ffmpeg
  stray_hosts="$(pgrep -a -x vt-host 2>/dev/null || true)"
  stray_ffmpeg="$(pgrep -af 'ffmpeg.*testsrc2.*pipe:1' 2>/dev/null || true)"
  if [[ -z "$stray_hosts" && -z "$stray_ffmpeg" ]]; then
    pass record_no_lingering_process "no vt-host or testsrc2/pipe:1 ffmpeg process remains"
  else
    fail record_no_lingering_process "lingering: ${stray_hosts} ${stray_ffmpeg}"
  fi

  local fin=0
  finish_run "record" || fin=1
  return "$fin"
}

# ---------------------------------------------------------------------------
# Single-session modes (smoke / soak)
# ---------------------------------------------------------------------------
check_once_results() { # mode seconds
  local mode="$1" seconds="$2"
  local mf="$RUN_DIR/host-metrics.txt"
  local v

  v="$(get_metric "$mf" authenticated_sessions)"; v="${v:-0}"
  if [[ "$v" == "1" ]]; then pass authenticated_sessions "1 authenticated session"; else fail authenticated_sessions "$v authenticated sessions (expected 1)"; fi

  v="$(get_metric "$mf" streaming_sessions)"; v="${v:-0}"
  if [[ "$v" == "1" ]]; then pass streaming_sessions "1 started streaming event"; else fail streaming_sessions "$v started streaming events (expected 1)"; fi

  v="$(get_metric "$mf" first_frame_idr)"; v="${v:-0}"
  if [[ "$v" == "1" ]]; then pass first_frame_idr "first frame was IDR"; else fail first_frame_idr "first-frame IDR count=$v (expected 1)"; fi

  v="$(get_metric "$mf" first_frame_non_idr)"; v="${v:-0}"
  if [[ "$v" == "0" ]]; then pass first_frame_non_idr "no non-IDR first frame"; else fail first_frame_non_idr "$v session(s) started with non-IDR first frame"; fi

  v="$(get_metric "$mf" stream_summaries)"; v="${v:-0}"
  if [[ "$v" == "1" ]]; then pass stream_summaries "1 stream summary"; else fail stream_summaries "$v stream summaries (expected 1)"; fi

  local dur_min=$((seconds - 3))
  if [[ "$mode" == "soak" ]]; then
    dur_min=$((seconds - 10))
  fi
  local dur fps frames
  dur="$(get_metric "$mf" last_summary_seconds)"; dur="${dur:-0}"
  if between "$dur" "$dur_min" "$((seconds + 30))"; then
    pass summary_duration "summary duration=${dur}s (expected >= ${dur_min}s)"
  else
    fail summary_duration "summary duration=${dur}s (expected ${dur_min}..$((seconds + 30))s)"
  fi

  fps="$(get_metric "$mf" last_summary_fps)"; fps="${fps:-0}"
  if between "$fps" 58 62; then
    pass summary_avg_fps "summary average fps=$fps"
  else
    fail summary_avg_fps "summary average fps=$fps (expected 58..62)"
  fi

  local frames_min
  frames_min="$(awk -v s="$dur_min" 'BEGIN { printf "%d", int(0.97 * 60 * s) }')"
  frames="$(get_metric "$mf" summary_frames_total)"; frames="${frames:-0}"
  if (( frames >= frames_min )); then
    pass summary_frames "summary frames=$frames (minimum $frames_min)"
  else
    fail summary_frames "summary frames=$frames (expected >= $frames_min)"
  fi

  local stats_lines stats_min=5
  [[ "$mode" == "soak" ]] && stats_min=550
  stats_lines="$(get_metric "$mf" stats_lines)"; stats_lines="${stats_lines:-0}"
  if (( stats_lines >= stats_min )); then
    pass tablet_stats_lines "stats snapshots=$stats_lines (expected >= $stats_min)"
  else
    fail tablet_stats_lines "stats snapshots=$stats_lines (expected >= $stats_min; app stats may have stopped)"
  fi

  local last_in last_ren last_drp summary_frames
  last_in="$(get_metric "$mf" last_frames_in)"; last_in="${last_in:-0}"
  last_ren="$(get_metric "$mf" last_rendered)"; last_ren="${last_ren:-0}"
  last_drp="$(get_metric "$mf" last_dropped)"; last_drp="${last_drp:-0}"
  summary_frames="$(get_metric "$mf" last_summary_frames)"; summary_frames="${summary_frames:-0}"
  if absdiff_le "$last_in" "$summary_frames" 120; then
    pass stats_vs_summary_frames "last frames in=$last_in vs summary frames=$summary_frames (gap <= 120)"
  else
    fail stats_vs_summary_frames "last frames in=$last_in vs summary frames=$summary_frames (gap > 2 s of frames)"
  fi

  local startup_drops steady_delta
  startup_drops="$(get_metric "$mf" startup_dropped_sum)"; startup_drops="${startup_drops:-0}"
  steady_delta="$(get_metric "$mf" steady_state_drop_delta)"; steady_delta="${steady_delta:-0}"
  if [[ "$steady_delta" == "0" ]]; then
    pass steady_state_drops "no frame drops after first 5 stats snapshots (startup drops=$startup_drops)"
  elif (( steady_delta > 0 )); then
    fail steady_state_drops "steady-state drop growth=$steady_delta (startup drops=$startup_drops)"
  else
    warn steady_state_drops "steady-state drop delta=$steady_delta (unexpected negative; counter reset?)"
  fi
  if (( startup_drops > 120 )); then
    warn startup_drops "startup drops=$startup_drops (> 2 s of frames)"
  fi

  local keyreq keyreq_last
  keyreq="$(get_metric "$mf" keyframe_requests)"; keyreq="${keyreq:-0}"
  keyreq_last="$(get_metric "$mf" last_keyframe_request_total)"; keyreq_last="${keyreq_last:-0}"
  if (( keyreq <= 1 )); then
    pass keyframe_requests "keyframe requests=$keyreq (startup only allowed)"
  else
    fail keyframe_requests "keyframe requests=$keyreq (expected <= 1 for a single session)"
  fi
  if [[ "$keyreq_last" != "$keyreq" ]]; then
    warn keyframe_requests_cumulative "event count=$keyreq vs last rate-line cumulative=$keyreq_last"
  fi

  local shown_min shown_avg shown_max
  shown_min="$(get_metric "$mf" shown_fps_min)"; shown_avg="$(get_metric "$mf" shown_fps_avg)"; shown_max="$(get_metric "$mf" shown_fps_max)"
  if between "$shown_avg" 58 62; then
    pass shown_fps_avg "shown fps snapshot average=${shown_avg} (min=${shown_min}, max=${shown_max})"
  else
    fail shown_fps_avg "shown fps snapshot average=${shown_avg} (expected 58..62; min=${shown_min}, max=${shown_max})"
  fi
  if awk -v a="$shown_min" 'BEGIN { exit !(a + 0 < 50) }' || awk -v a="$shown_max" 'BEGIN { exit !(a + 0 > 66) }'; then
    warn shown_fps_extremes "shown fps snapshot extremes min=${shown_min}, max=${shown_max}"
  fi

  local davg_max dmax_max
  davg_max="$(get_metric "$mf" decode_avg_ms_max)"; dmax_max="$(get_metric "$mf" decode_max_ms_max)"
  report "decode latency (1 s snapshot stats): avg min/avg/max=$(get_metric "$mf" decode_avg_ms_min)/$(get_metric "$mf" decode_avg_ms_avg)/${davg_max} ms; snapshot max min/avg/max=$(get_metric "$mf" decode_max_ms_min)/$(get_metric "$mf" decode_max_ms_avg)/${dmax_max} ms; codec=$(get_metric "$mf" last_codec)"
  if awk -v a="$davg_max" 'BEGIN { exit !(a + 0 > 60) }'; then
    warn decode_latency "decode avg snapshot max=${davg_max} ms (> 60 ms)"
  fi
  if awk -v a="$dmax_max" 'BEGIN { exit !(a + 0 > 100) }'; then
    warn decode_latency_max "decode max snapshot max=${dmax_max} ms (> 100 ms)"
  fi

  report "throughput rate lines=$(get_metric "$mf" rate_lines): fps min/avg/max=$(get_metric "$mf" rate_fps_min)/$(get_metric "$mf" rate_fps_avg)/$(get_metric "$mf" rate_fps_max), Mbps min/avg/max=$(get_metric "$mf" rate_mbps_min)/$(get_metric "$mf" rate_mbps_avg)/$(get_metric "$mf" rate_mbps_max) (first interval may include startup burst)"
  report "frames: summary=$(get_metric "$mf" summary_frames_total), last stats in=$last_in rendered=$last_ren dropped=$last_drp, startup_drops=$startup_drops, steady_delta=$steady_delta, keyframe_requests=$keyreq"

  check_host_clean_log
  check_common_logcat 1
}

run_once_mode() { # mode seconds
  local mode="$1" seconds="$2"
  init_run_dir "$mode"
  report "=== Virtual Tablet M1 acceptance: $mode (${seconds}s) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_host_binary
  preflight_device
  start_logcat

  local host_log="$RUN_DIR/host.log"
  : > "$host_log"
  report "command: $HOST_BIN start --port 0 --device $SERIAL --once --seconds $seconds"
  "$HOST_BIN" start --port 0 --device "$SERIAL" --once --seconds "$seconds" > "$host_log" 2>&1 &
  HOST_PID=$!

  local timeout=$((seconds + 90))
  local timed_out=0 host_rc=0
  set +e
  if ! wait_for_pid "$HOST_PID" "$timeout"; then
    timed_out=1
    kill -INT "$HOST_PID" 2>/dev/null || true
    if ! wait_for_pid "$HOST_PID" 20; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      if ! wait_for_pid "$HOST_PID" 3; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
      fi
    fi
  fi
  wait "$HOST_PID" 2>/dev/null
  host_rc=$?
  set -e
  HOST_PID=""
  sleep 0.5
  stop_logcat

  if [[ $timed_out -ne 0 ]]; then
    fail host_exit "host did not exit within ${timeout}s; interrupted (rc=$host_rc)"
  elif [[ $host_rc -eq 0 ]]; then
    pass host_exit "exit 0"
  else
    fail host_exit "exit $host_rc (see host.log)"
  fi

  common_post_run "$mode"
  check_once_results "$mode" "$seconds"

  local fin=0
  finish_run "$mode" || fin=1
  return "$fin"
}

# ---------------------------------------------------------------------------
# Reconnect mode
# ---------------------------------------------------------------------------
check_reconnect_results() { # sessions session_seconds
  local sessions="$1" session_seconds="$2"
  local mf="$RUN_DIR/host-metrics.txt"
  local v

  if grep -q 'stopping\.\.\.' "$RUN_DIR/host.log"; then
    pass reconnect_sigint_handled "host logged stopping... after SIGINT"
  else
    fail reconnect_sigint_handled "host did not log stopping... after SIGINT"
  fi
  if grep -q 'stop requested' "$RUN_DIR/host.log"; then
    pass reconnect_stop_requested "host logged stop requested (SIGINT landed inside stream loop)"
  else
    warn reconnect_stop_requested "SIGINT landed in accept loop between sessions; stopping... logged, no stop requested line (expected with SIGINT after summary 3)"
  fi

  v="$(get_metric "$mf" authenticated_sessions)"; v="${v:-0}"
  if (( v == sessions )); then
    pass reconnect_ready_count "tablet ready entries=$v (expected $sessions)"
  elif (( v > sessions )); then
    warn reconnect_ready_count "tablet ready entries=$v (expected $sessions; extra connection raced SIGINT)"
  else
    fail reconnect_ready_count "tablet ready entries=$v (expected $sessions)"
  fi

  v="$(get_metric "$mf" streaming_sessions)"; v="${v:-0}"
  if (( v == sessions )); then
    pass reconnect_streaming_count "started streaming entries=$v (expected $sessions)"
  elif (( v > sessions )); then
    warn reconnect_streaming_count "started streaming entries=$v (expected $sessions; extra session raced SIGINT)"
  else
    fail reconnect_streaming_count "started streaming entries=$v (expected $sessions)"
  fi

  v="$(get_metric "$mf" stream_summaries)"; v="${v:-0}"
  if (( v == sessions )); then
    pass reconnect_summary_count "stream summary entries=$v (expected $sessions)"
  elif (( v > sessions )); then
    warn reconnect_summary_count "stream summary entries=$v (expected $sessions)"
  else
    fail reconnect_summary_count "stream summary entries=$v (expected $sessions)"
  fi

  v="$(get_metric "$mf" first_frame_idr)"; v="${v:-0}"
  if (( v >= sessions )); then
    pass reconnect_first_frame_idr "IDR first-frame sessions=$v (expected >= $sessions)"
  else
    fail reconnect_first_frame_idr "IDR first-frame sessions=$v (expected >= $sessions)"
  fi
  v="$(get_metric "$mf" first_frame_non_idr)"; v="${v:-0}"
  if [[ "$v" == "0" ]]; then
    pass reconnect_first_frame_non_idr "no non-IDR first frame"
  else
    fail reconnect_first_frame_non_idr "$v session(s) started with non-IDR first frame"
  fi

  # Per-session summary duration, frame count, and average fps.
  # The FFmpeg -re startup burst (~59 frames delivered immediately) inflates
  # the summary avg fps of a short 8 s session to ~64-66 while the frame count
  # (480 = 8 s x 60) and shown fps remain correct; allow up to 68 for short
  # sessions and verify frame count separately.
  local fps_hi=62
  if (( session_seconds < 30 )); then fps_hi=68; fi
  local expected_frames=$((session_seconds * 60))
  local frames_lo=$((expected_frames - expected_frames * 5 / 100 - 1))
  local frames_hi=$((expected_frames + expected_frames * 5 / 100 + 1))
  local idx=0 line vals sf smb sdur sfps
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    idx=$((idx + 1))
    vals="$(printf '%s\n' "$line" | awk '
      function next_num(s,    m) {
        REST = ""
        if (match(s, /[0-9]+(\.[0-9]+)?/)) {
          m = substr(s, RSTART, RLENGTH)
          REST = substr(s, RSTART + RLENGTH)
          return m + 0
        }
        return -1
      }
      {
        sub(/^stream summary: /, "", $0)
        f = next_num($0); $0 = REST
        mb = next_num($0); $0 = REST
        d = next_num($0); $0 = REST
        fp = next_num($0)
        printf "%s %s %s %s", f, mb, d, fp
      }')"
    read -r sf smb sdur sfps <<< "$vals"
    if between "$sdur" "$((session_seconds - 2))" "$((session_seconds + 15))" \
       && [[ "$sf" =~ ^[0-9]+$ ]] && (( sf >= frames_lo && sf <= frames_hi )) \
       && between "$sfps" 58 "$fps_hi"; then
      pass "reconnect_session_$idx" "summary frames=$sf MB=$smb duration=${sdur}s avg_fps=$sfps (frames expected $frames_lo..$frames_hi for ${session_seconds}s@60)"
    else
      fail "reconnect_session_$idx" "summary frames=$sf MB=$smb duration=${sdur}s avg_fps=$sfps (expected duration >= $((session_seconds - 2))s, frames $frames_lo..$frames_hi, fps 58..$fps_hi)"
    fi
  done < "$RUN_DIR/summaries.txt"
  if (( idx < sessions )); then
    fail reconnect_per_session_summaries "parsed $idx per-session summaries (expected $sessions)"
  fi

  local keyreq
  keyreq="$(get_metric "$mf" keyframe_requests)"; keyreq="${keyreq:-0}"
  if (( keyreq <= sessions )); then
    pass reconnect_keyframe_requests "keyframe requests=$keyreq (expected <= $sessions, startup only)"
  else
    fail reconnect_keyframe_requests "keyframe requests=$keyreq (expected <= $sessions)"
  fi

  local startup_drops steady_delta
  startup_drops="$(get_metric "$mf" startup_dropped_sum)"; startup_drops="${startup_drops:-0}"
  steady_delta="$(get_metric "$mf" steady_state_drop_delta)"; steady_delta="${steady_delta:-0}"
  if [[ "$steady_delta" == "0" ]]; then
    pass reconnect_steady_state_drops "no steady-state drop growth across sessions (startup drops sum=$startup_drops)"
  elif (( steady_delta > 0 )); then
    fail reconnect_steady_state_drops "steady-state drop growth=$steady_delta (startup drops sum=$startup_drops)"
  else
    warn reconnect_steady_state_drops "steady-state drop delta=$steady_delta"
  fi

  local shown_min shown_avg shown_max
  shown_min="$(get_metric "$mf" shown_fps_min)"; shown_avg="$(get_metric "$mf" shown_fps_avg)"; shown_max="$(get_metric "$mf" shown_fps_max)"
  if between "$shown_avg" 58 62; then
    pass reconnect_shown_fps_avg "shown fps snapshot average=${shown_avg} (min=${shown_min}, max=${shown_max})"
  else
    fail reconnect_shown_fps_avg "shown fps snapshot average=${shown_avg} (expected 58..62; min=${shown_min}, max=${shown_max})"
  fi

  report "decode latency (1 s snapshot stats across sessions): avg min/avg/max=$(get_metric "$mf" decode_avg_ms_min)/$(get_metric "$mf" decode_avg_ms_avg)/$(get_metric "$mf" decode_avg_ms_max) ms; snapshot max min/avg/max=$(get_metric "$mf" decode_max_ms_min)/$(get_metric "$mf" decode_max_ms_avg)/$(get_metric "$mf" decode_max_ms_max) ms; codec=$(get_metric "$mf" last_codec)"
  report "throughput rate lines=$(get_metric "$mf" rate_lines): fps min/avg/max=$(get_metric "$mf" rate_fps_min)/$(get_metric "$mf" rate_fps_avg)/$(get_metric "$mf" rate_fps_max), Mbps min/avg/max=$(get_metric "$mf" rate_mbps_min)/$(get_metric "$mf" rate_mbps_avg)/$(get_metric "$mf" rate_mbps_max)"

  check_host_clean_log
  check_common_logcat "$sessions"
}

run_reconnect_mode() {
  local sessions="$RECONNECT_SESSIONS" session_seconds="$RECONNECT_SECONDS"
  init_run_dir reconnect
  report "=== Virtual Tablet M1 acceptance: reconnect (${sessions} x ${session_seconds}s) ==="
  report "started_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  preflight_host_binary
  preflight_device
  start_logcat

  local host_log="$RUN_DIR/host.log"
  : > "$host_log"
  report "command: $HOST_BIN start --port 0 --device $SERIAL --seconds $session_seconds"
  "$HOST_BIN" start --port 0 --device "$SERIAL" --seconds "$session_seconds" > "$host_log" 2>&1 &
  HOST_PID=$!

  local deadline=$((SECONDS + sessions * (session_seconds + 15) + 60))
  local summaries=0 timed_out=0 early_exit=0
  while true; do
    summaries="$(grep -c '^stream summary:' "$host_log" 2>/dev/null || true)"
    summaries="${summaries:-0}"
    if (( summaries >= sessions )); then
      break
    fi
    if ! pid_alive "$HOST_PID"; then
      early_exit=1
      break
    fi
    if (( SECONDS >= deadline )); then
      timed_out=1
      break
    fi
    sleep 0.1
  done

  local host_rc=0
  set +e
  if pid_alive "$HOST_PID"; then
    kill -INT "$HOST_PID" 2>/dev/null || true
    if ! wait_for_pid "$HOST_PID" 20; then
      kill -TERM "$HOST_PID" 2>/dev/null || true
      if ! wait_for_pid "$HOST_PID" 3; then
        kill -KILL "$HOST_PID" 2>/dev/null || true
      fi
    fi
  fi
  wait "$HOST_PID" 2>/dev/null
  host_rc=$?
  set -e
  HOST_PID=""
  sleep 0.5
  stop_logcat

  if [[ $timed_out -ne 0 ]]; then
    fail host_exit "timed out waiting for $sessions sessions; stopped with SIGINT (rc=$host_rc)"
  elif [[ $early_exit -ne 0 ]]; then
    fail host_exit "host exited before $sessions sessions completed (rc=$host_rc)"
  elif [[ $host_rc -eq 0 ]]; then
    pass host_exit "exit 0 after SIGINT"
  else
    fail host_exit "exit $host_rc after SIGINT"
  fi

  common_post_run reconnect
  check_reconnect_results "$sessions" "$session_seconds"

  local fin=0
  finish_run "reconnect" || fin=1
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
    record|smoke|soak|reconnect|all) ;;
    *)
      printf 'unknown mode: %s\n\n' "$mode" >&2
      usage >&2
      exit 2
      ;;
  esac

  local opt_seconds="" opt_sessions="" opt_session_seconds=""
  while (( $# > 0 )); do
    case "$1" in
      --seconds)
        [[ $# -ge 2 ]] || die "--seconds requires a value"
        opt_seconds="$2"
        shift 2
        ;;
      --sessions)
        [[ $# -ge 2 ]] || die "--sessions requires a value"
        opt_sessions="$2"
        shift 2
        ;;
      --session-seconds)
        [[ $# -ge 2 ]] || die "--session-seconds requires a value"
        opt_session_seconds="$2"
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
    case "$mode" in
      record) RECORD_SECONDS="$opt_seconds" ;;
      smoke) SMOKE_SECONDS="$opt_seconds" ;;
      soak) SOAK_SECONDS="$opt_seconds" ;;
      all) die "--seconds is ambiguous for 'all'; run smoke/soak separately" ;;
    esac
  fi
  if [[ -n "$opt_sessions" ]]; then
    [[ "$opt_sessions" =~ $int_re ]] || die "--sessions must be a positive integer (got '$opt_sessions')"
    [[ "$mode" == "reconnect" || "$mode" == "all" ]] || die "--sessions only applies to reconnect/all"
    RECONNECT_SESSIONS="$opt_sessions"
  fi
  if [[ -n "$opt_session_seconds" ]]; then
    [[ "$opt_session_seconds" =~ $int_re ]] || die "--session-seconds must be a positive integer (got '$opt_session_seconds')"
    [[ "$mode" == "reconnect" || "$mode" == "all" ]] || die "--session-seconds only applies to reconnect/all"
    RECONNECT_SECONDS="$opt_session_seconds"
  fi

  [[ "$SMOKE_SECONDS" =~ $int_re ]] || die "SMOKE_SECONDS must be a positive integer"
  [[ "$SOAK_SECONDS" =~ $int_re ]] || die "SOAK_SECONDS must be a positive integer"
  [[ "$RECORD_SECONDS" =~ $int_re ]] || die "RECORD_SECONDS must be a positive integer"
  [[ "$RECONNECT_SESSIONS" =~ $int_re ]] || die "RECONNECT_SESSIONS must be a positive integer"
  [[ "$RECONNECT_SECONDS" =~ $int_re ]] || die "RECONNECT_SECONDS must be a positive integer"
  (( RECORD_SECONDS <= 3600 )) || die "record seconds must be <= 3600"
  (( SOAK_SECONDS <= 7200 )) || die "soak seconds must be <= 7200"
  (( RECONNECT_SESSIONS <= 20 )) || die "reconnect sessions must be <= 20"
  (( RECONNECT_SECONDS >= 2 )) || die "reconnect session seconds must be >= 2"

  mkdir -p "$LOG_ROOT"
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM

  local rc=0
  case "$mode" in
    record)
      run_record_mode || rc=1
      ;;
    smoke)
      run_once_mode smoke "$SMOKE_SECONDS" || rc=1
      ;;
    soak)
      run_once_mode soak "$SOAK_SECONDS" || rc=1
      ;;
    reconnect)
      run_reconnect_mode || rc=1
      ;;
    all)
      run_record_mode || rc=1
      run_once_mode smoke "$SMOKE_SECONDS" || rc=1
      run_reconnect_mode || rc=1
      run_once_mode soak "$SOAK_SECONDS" || rc=1
      ;;
  esac
  exit "$rc"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi


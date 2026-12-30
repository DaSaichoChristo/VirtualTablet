#!/usr/bin/env python3
"""Analysis helpers for the independent M3 acceptance runner.

Reads evidence files from a run directory and prints TSV check rows
(PASS/WARN/FAIL/PENDING, name, detail) plus a key=value metrics file.
Never mutates host state, outputs, tunnels or the tablet.
"""
import json
import os
import re
import sys
from collections import Counter

HEX32 = re.compile(r"\b[0-9a-f]{32}\b")
TS_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$")
BASE_FIELDS = {
    "type", "timestamp", "session_id", "capture_fps", "capture_drops",
    "send_fps", "send_mbps", "capture_to_send_avg_ms",
    "capture_to_send_max_ms", "color", "width", "height", "fps", "source",
}
SUMMARY_FIELDS = {"frames_sent", "bytes_sent", "duration_s", "keyframe_requests"}


def read(path, default=""):
    try:
        with open(path, "r", errors="replace") as f:
            return f.read()
    except OSError:
        return default


def emit(rows, level, name, detail):
    rows.append((level, name, str(detail).replace("\t", " ").replace("\n", " ")))


def write_checks(run_dir, rows):
    with open(os.path.join(run_dir, "pychecks.tsv"), "a") as f:
        for level, name, detail in rows:
            f.write(f"{level}\t{name}\t{detail}\n")


def parse_host_summary(host_log):
    m = None
    for line in host_log.splitlines():
        if "stream summary:" in line:
            m = line
    if not m:
        return None
    out = {}
    pat = {
        "frames": r"stream summary: (\d+) frames",
        "mb": r", ([0-9.]+) MB sent",
        "duration": r", ([0-9.]+) s,",
        "avg_fps": r", ([0-9.]+) fps average",
        "send_fps": r"send_fps=([0-9.]+)",
        "send_mbps": r"send_mbps=([0-9.]+)",
        "capture_fps": r"capture_fps=([0-9.]+)",
        "capture_drops": r"capture_drops=(\d+)",
        "lat_avg": r"capture_to_send_avg_ms=([0-9.]+)",
        "lat_max": r"capture_to_send_max_ms=([0-9.]+)",
    }
    for k, p in pat.items():
        mm = re.search(p, m)
        if mm:
            out[k] = float(mm.group(1)) if "." in mm.group(1) else int(mm.group(1))
    out["color"] = "color=bt709/tv" in m
    return out


def parse_tablet_stats(host_log):
    rows = []
    rx = re.compile(
        r"tablet: ([0-9.]+) fps shown \| decode ([0-9.]+) ms avg / ([0-9.]+) ms max "
        r"\| frames in (\d+) rendered (\d+) dropped (\d+) \| (\S+)"
    )
    for line in host_log.splitlines():
        m = rx.search(line)
        if m:
            rows.append({
                "fps": float(m.group(1)),
                "dec_avg": float(m.group(2)),
                "dec_max": float(m.group(3)),
                "in": int(m.group(4)),
                "rendered": int(m.group(5)),
                "dropped": int(m.group(6)),
                "codec": m.group(7),
            })
    return rows


def analyze_logcat(logcat, rows, metrics, mode="1920x1200@60"):
    lines = logcat.splitlines()
    metrics["logcat_lines"] = len(lines)
    metrics["logcat_bytes"] = len(logcat)

    err_rx = re.compile(
        r"\s[EF]\s+(AndroidRuntime|VTMain|VTSession|CCodec|CCodecBuffers|MediaCodec|BLASTBufferQueue)\s*:"
    )
    app_errs = [l for l in lines if err_rx.search(l)]
    stdin_fatal = [l for l in lines
                   if ("FATAL EXCEPTION" in l or "Fatal signal" in l
                       or "Process: dev.virtualtablet" in l)]
    vt_fatal = [l for l in lines if "VTMain" in l and "fatal:" in l]
    harmless = [l for l in lines if "no metrics handle found" in l]
    metrics["decoder_app_error_lines"] = len(app_errs)
    metrics["fatal_lines"] = len(stdin_fatal)
    metrics["vtmain_fatal_lines"] = len(vt_fatal)
    metrics["harmless_metrics_handle_lines"] = len(harmless)
    if app_errs or stdin_fatal or vt_fatal:
        sample = (app_errs + stdin_fatal + vt_fatal)[0][:200]
        emit(rows, "FAIL", "logcat_errors",
             f"decoder/app E/F={len(app_errs)} fatal={len(stdin_fatal)} vtmain_fatal={len(vt_fatal)}; first: {sample}")
    else:
        emit(rows, "PASS", "logcat_errors",
             f"0 decoder/app E/F, 0 fatal, 0 VTMain fatal; harmless MediaCodec no-metrics warnings={len(harmless)}")

    decoder_lines = [l for l in lines if "VTSession" in l and "decoder=" in l and "color=" in l]
    m = re.search(r"stream=([0-9]+x[0-9]+@[0-9]+)", mode)
    want_geom = m.group(1) if m else mode
    good_dec = [l for l in decoder_lines if want_geom in l and "c2.mtk.avc.decoder" in l
                and "color=bt709/bt709/bt709/tv" in l]
    if good_dec:
        emit(rows, "PASS", "logcat_decoder_color",
             f"{len(good_dec)} line(s) c2.mtk.avc.decoder {want_geom} color=bt709/bt709/bt709/tv")
    elif decoder_lines:
        emit(rows, "FAIL", "logcat_decoder_color",
             f"decoder line(s) without expected codec/geometry/color: {decoder_lines[0][:220]}")
    else:
        emit(rows, "FAIL", "logcat_decoder_color", "no VTSession decoder=...color= line in logcat")

    started = [l for l in lines if "VTMain" in l and "stream started:" in l]
    good_started = [l for l in started if want_geom in l]
    if good_started:
        emit(rows, "PASS", "logcat_stream_started",
             f"{len(good_started)} stream started line(s) at {want_geom}: {good_started[0][-140:]}")
    else:
        emit(rows, "FAIL", "logcat_stream_started",
             f"no VTMain stream started at {want_geom}; found={len(started)}")
    metrics["logcat_stream_started_lines"] = len(started)

    dev_lines = [l for l in lines if "VTMain" in l and "device:" in l]
    dev_good = [l for l in dev_lines if "display_mode=1920x1200" in l]
    if dev_good:
        emit(rows, "PASS", "logcat_device_info", dev_good[0][-220:])
    elif dev_lines:
        emit(rows, "FAIL", "logcat_device_info",
             f"device line without display_mode=1920x1200: {dev_lines[0][-220:]}")
    else:
        emit(rows, "FAIL", "logcat_device_info", "no VTMain device: line (app did not report capabilities)")

    refresh = [l for l in lines if "applyRefreshRate:" in l]
    refresh_entry = [l for l in refresh if "stream=" in l]
    refresh_bad = [l for l in refresh if re.search(
        r"result=(no-display|no-current-mode|no-supported-modes|no-matching-mode|failed)|readback mismatch", l)]
    refresh_ok = [l for l in refresh if re.search(r"result=(requested|already-current)", l)]
    if refresh_entry and refresh_ok and not refresh_bad:
        emit(rows, "PASS", "logcat_refresh_rate",
             f"{len(refresh_ok)} applyRefreshRate success line(s), 0 failure/readback-mismatch; {refresh_ok[0][-180:]}")
    else:
        emit(rows, "FAIL", "logcat_refresh_rate",
             f"entries={len(refresh_entry)} ok={len(refresh_ok)} bad={len(refresh_bad)}; "
             f"sample={(refresh_bad or refresh or ['none'])[0][-180:]}")
    setfr = [l for l in lines if "setFrameRate: applied" in l]
    if setfr:
        emit(rows, "PASS", "logcat_set_frame_rate", f"{len(setfr)} applied line(s): {setfr[0][-120:]}")
    else:
        emit(rows, "FAIL", "logcat_set_frame_rate", "no VTMain setFrameRate: applied line")
    metrics["applyRefreshRate_lines"] = len(refresh)
    metrics["applyRefreshRate_bad_lines"] = len(refresh_bad)
    metrics["setFrameRate_applied_lines"] = len(setfr)


def analyze_soak(run_dir, expected_seconds):
    rows = []
    metrics = {}
    host_log = read(os.path.join(run_dir, "host.log"))
    logcat = read(os.path.join(run_dir, "logcat.txt"))
    stats_text = read(os.path.join(run_dir, "host-stats.jsonl"))
    status_after = read(os.path.join(run_dir, "status-after.txt"))
    status_rc_text = read(os.path.join(run_dir, "status-after.rc")).strip()
    host_rc_text = read(os.path.join(run_dir, "host-exit.rc")).strip()
    elapsed_text = read(os.path.join(run_dir, "host-elapsed.txt")).strip()
    expected_seconds = int(expected_seconds)

    # ---- Host log markers ----
    for marker, name in [
        ("startup: lock acquired", "flow_lock"),
        ("startup: stale recovery complete", "flow_stale"),
        ("startup: listener bound 127.0.0.1:", "flow_listen"),
        ("startup: provisional state ready mode=", "flow_provisional"),
        ("output configured: ", "flow_output"),
        ("tunnel added: tcp:", "flow_tunnel"),
        ("started streaming to tablet", "flow_streaming"),
        ("negotiation: ", "flow_negotiation"),
        ("stream_start:", "flow_stream_start"),
        ("stream summary:", "flow_summary"),
    ]:
        if marker in host_log:
            emit(rows, "PASS", name, f"marker present: {marker.strip()}")
        else:
            emit(rows, "FAIL", name, f"missing marker: {marker.strip()}")

    # Negotiation / native mode alignment
    neg = [l for l in host_log.splitlines() if l.startswith("negotiation: ")]
    tr = [l for l in host_log.splitlines() if l.startswith("tablet ready:")]
    out_cfg = [l for l in host_log.splitlines() if l.startswith("output configured:")]
    stream_starts = [l for l in host_log.splitlines() if l.startswith("stream_start:")]
    streaming = [l for l in host_log.splitlines() if l.startswith("streaming ")]
    metrics["negotiation_line"] = neg[-1] if neg else ""
    metrics["tablet_ready_line"] = tr[0] if tr else ""
    if neg and "requested_mode=auto" in neg[-1] and "chosen=1920x1200@60" in neg[-1] \
            and "reason=native" in neg[-1]:
        emit(rows, "PASS", "negotiation_native", neg[-1])
    else:
        emit(rows, "FAIL", "negotiation_native",
             f"expected auto/native 1920x1200@60; got {neg[-1] if neg else 'none'}")
    if tr and all(s in tr[0] for s in [
        "mode_w=1920", "mode_h=1200", "reported_mode=1920x1200", "preferred=60"
    ]):
        emit(rows, "PASS", "tablet_capabilities", tr[0])
    else:
        emit(rows, "FAIL", "tablet_capabilities",
             f"missing expected mode_w/mode_h/reported_mode/preferred fields: {tr[0] if tr else 'none'}")
    if out_cfg and "1920x1200@60" in out_cfg[-1]:
        emit(rows, "PASS", "output_mode_match", out_cfg[-1])
    else:
        emit(rows, "FAIL", "output_mode_match", f"output configured not 1920x1200@60: {out_cfg[-1] if out_cfg else 'none'}")
    if len(stream_starts) == 1 and "1920x1200@60" in stream_starts[0] and "color=bt709/tv" in stream_starts[0]:
        emit(rows, "PASS", "stream_start_mode_color", stream_starts[0])
    else:
        emit(rows, "FAIL", "stream_start_mode_color",
             f"stream_start count={len(stream_starts)}; last={stream_starts[-1] if stream_starts else 'none'}")
    if streaming and "1920x1200@60" in streaming[-1] and "color=bt709/tv" in streaming[-1]:
        emit(rows, "PASS", "streaming_mode_color", streaming[-1])
    else:
        emit(rows, "FAIL", "streaming_mode_color", f"server streaming line missing/mismatch: {streaming[-1] if streaming else 'none'}")

    # output recreated should NOT happen during a single-session soak
    if "output recreated:" in host_log or "mode: recreating" in host_log:
        emit(rows, "FAIL", "no_midstream_recreate", "output recreation logged during soak")
    else:
        emit(rows, "PASS", "no_midstream_recreate", "no output recreation marker in soak host.log")

    # Host error scan
    host_bad = []
    for l in host_log.splitlines():
        low = l.lower()
        if ("error:" in low or "panicked" in low or "session ended with error" in low
                or "failed to " in low or "warning:" in low):
            host_bad.append(l)
    if host_bad:
        emit(rows, "FAIL", "host_log_clean", f"{len(host_bad)} error/warning line(s); first: {host_bad[0][:200]}")
    else:
        emit(rows, "PASS", "host_log_clean", "0 host error/warning/panic lines")
    metrics["host_error_lines"] = len(host_bad)

    # One session
    metrics["stream_start_count"] = len(stream_starts)
    if len(stream_starts) == 1 and host_log.count("tablet connection from") == 1:
        emit(rows, "PASS", "one_session", "1 stream_start and 1 tablet connection")
    else:
        emit(rows, "FAIL", "one_session",
             f"stream_start={len(stream_starts)} connections={host_log.count('tablet connection from')}")

    # ---- Host summary vs duration / throughput ----
    summ = parse_host_summary(host_log)
    metrics["host_summary"] = json.dumps(summ or {}, sort_keys=True)
    if not summ:
        emit(rows, "FAIL", "host_summary_parse", "no stream summary line")
        summ = {}
    duration = float(summ.get("duration", 0) or 0)
    metrics["duration_s"] = duration
    if expected_seconds >= 600:
        lo, hi = expected_seconds - 50, expected_seconds + 90
    else:
        lo, hi = max(0, expected_seconds - 5), expected_seconds + 30
    if lo <= duration <= hi:
        emit(rows, "PASS", "session_duration", f"duration_s={duration} (expected {lo}..{hi}; host wall {elapsed_text}s)")
    else:
        emit(rows, "FAIL", "session_duration", f"duration_s={duration} (expected {lo}..{hi}; host wall {elapsed_text}s)")

    for key, label in [("avg_fps", "host_avg_fps"), ("send_fps", "host_send_fps"),
                       ("capture_fps", "host_capture_fps")]:
        val = summ.get(key)
        if val is not None and 58.0 <= float(val) <= 62.0:
            emit(rows, "PASS", label, f"{key}={val}")
        else:
            emit(rows, "FAIL", label, f"{key}={val} (expected 58..62)")
    frames = summ.get("frames", 0)
    metrics["frames_sent"] = frames
    if duration > 0:
        threshold = 0.97 * 60.0 * duration
        if frames >= threshold:
            emit(rows, "PASS", "frame_total", f"{frames} frames >= 0.97*60*duration ({threshold:.0f})")
        else:
            emit(rows, "FAIL", "frame_total", f"{frames} frames < 0.97*60*duration ({threshold:.0f})")
        expected_frames_from_fps = float(summ.get("send_fps", 0)) * duration
        if expected_frames_from_fps and abs(frames - expected_frames_from_fps) <= max(5, 0.01 * expected_frames_from_fps):
            emit(rows, "PASS", "summary_internal_consistency",
                 f"frames={frames} ~= send_fps*duration={expected_frames_from_fps:.1f}")
        else:
            emit(rows, "FAIL", "summary_internal_consistency",
                 f"frames={frames} vs send_fps*duration={expected_frames_from_fps:.1f}")

    # Latency bounded (not monotonically growing): use stats intervals
    lat_avg = summ.get("lat_avg")
    lat_max = summ.get("lat_max")
    if lat_avg is not None:
        metrics["capture_to_send_avg_ms"] = lat_avg
        metrics["capture_to_send_max_ms"] = lat_max
        if float(lat_avg) <= 250.0 and float(lat_max) <= 1000.0:
            emit(rows, "PASS", "capture_to_send_latency",
                 f"avg={lat_avg}ms max={lat_max}ms (bounded; not glass-to-glass)")
        else:
            emit(rows, "FAIL", "capture_to_send_latency",
                 f"avg={lat_avg}ms max={lat_max}ms exceeds bound 250/1000")

    # ---- Stats JSONL schema ----
    stats_lines = [l for l in stats_text.splitlines() if l.strip()]
    records = []
    parse_errors = []
    for i, line in enumerate(stats_lines, 1):
        try:
            obj = json.loads(line)
            if not isinstance(obj, dict):
                raise ValueError("not an object")
            records.append(obj)
        except Exception as e:
            parse_errors.append(f"line {i}: {e}")
    metrics["stats_lines"] = len(stats_lines)
    if stats_lines and not parse_errors:
        emit(rows, "PASS", "stats_jsonl_parse", f"{len(stats_lines)} valid JSON object lines")
    else:
        emit(rows, "FAIL", "stats_jsonl_parse",
             f"lines={len(stats_lines)} errors={len(parse_errors)}: {parse_errors[:2]}")
    if records:
        intervals = [r for r in records if r.get("type") == "interval"]
        summaries = [r for r in records if r.get("type") == "summary"]
        metrics["stats_intervals"] = len(intervals)
        metrics["stats_summaries"] = len(summaries)
        interval_secs = 5.0
        if duration > 0:
            exp_intervals = duration / interval_secs
            if 0.95 * exp_intervals <= len(intervals) <= 1.05 * exp_intervals + 2:
                emit(rows, "PASS", "stats_interval_count",
                     f"{len(intervals)} interval lines for duration {duration:.1f}s @ {interval_secs:.0f}s (expected ~{exp_intervals:.1f})")
            else:
                emit(rows, "FAIL", "stats_interval_count",
                     f"{len(intervals)} interval lines vs expected ~{exp_intervals:.1f}")
        if len(summaries) == 1 and records[-1].get("type") == "summary":
            emit(rows, "PASS", "stats_final_summary", "exactly one final summary line (last record)")
        else:
            emit(rows, "FAIL", "stats_final_summary",
                 f"summaries={len(summaries)} last_type={records[-1].get('type')}")

        schema_bad = []
        for r in records:
            keys = set(r.keys())
            if r.get("type") == "interval":
                if keys != BASE_FIELDS:
                    schema_bad.append(f"interval keys diff {sorted(keys ^ BASE_FIELDS)}")
            elif r.get("type") == "summary":
                if keys != BASE_FIELDS | SUMMARY_FIELDS:
                    schema_bad.append(f"summary keys diff {sorted(keys ^ (BASE_FIELDS | SUMMARY_FIELDS))}")
            else:
                schema_bad.append(f"bad type {r.get('type')}")
            if not TS_RE.match(str(r.get("timestamp", ""))):
                schema_bad.append(f"bad timestamp {r.get('timestamp')}")
            if r.get("color") != "bt709/tv":
                schema_bad.append(f"color={r.get('color')}")
            if (r.get("width"), r.get("height"), r.get("fps")) != (1920, 1200, 60):
                schema_bad.append(f"mode={r.get('width')}x{r.get('height')}@{r.get('fps')}")
            if not isinstance(r.get("capture_drops"), int):
                schema_bad.append("capture_drops not integer")
            if not isinstance(r.get("source"), str) or not r.get("source", "").startswith("hyprland/vt-"):
                schema_bad.append(f"source={r.get('source')}")
            if len(schema_bad) > 8:
                break
        if schema_bad:
            emit(rows, "FAIL", "stats_schema", f"{len(schema_bad)} issue(s): {schema_bad[:4]}")
        else:
            emit(rows, "PASS", "stats_schema",
                 "all lines have exact field set, RFC3339 ms UTC, color=tv/bt709, 1920x1200@60, hyprland/vt source")
        session_ids = sorted({str(r.get("session_id")) for r in records})
        metrics["session_id"] = session_ids[0] if len(session_ids) == 1 else ",".join(session_ids)
        if len(session_ids) == 1 and re.match(r"^[0-9a-f]{16}$", session_ids[0]):
            emit(rows, "PASS", "stats_session_id", f"single 16-hex session_id={session_ids[0]}")
        else:
            emit(rows, "FAIL", "stats_session_id", f"session ids={session_ids}")
        if stats_text and not HEX32.search(stats_text) and "token" not in stats_text.lower():
            emit(rows, "PASS", "stats_no_secret", "no 32-hex token or 'token' string in stats file")
        else:
            emit(rows, "FAIL", "stats_no_secret", "possible token/secret in stats file")
        perms = oct(os.stat(os.path.join(run_dir, "host-stats.jsonl")).st_mode & 0o777)[2:]
        if perms == "600":
            emit(rows, "PASS", "stats_permissions", "mode 0600")
        else:
            emit(rows, "FAIL", "stats_permissions", f"mode {perms} (expected 0600)")

        # summary consistency with last interval and host text summary
        if summaries:
            s = summaries[-1]
            metrics["stats_summary"] = json.dumps(s, sort_keys=True)
            ok = True
            detail = []
            for k, sk in [("frames", "frames_sent"), ("duration", "duration_s")]:
                if k in summ and abs(float(s.get(sk, -1)) - float(summ[k])) > max(2.0, 0.01 * float(summ[k])):
                    ok = False; detail.append(f"{sk}={s.get(sk)} vs log {k}={summ[k]}")
            if abs(float(s.get("send_fps", 0)) - float(summ.get("send_fps", 0))) > 0.2:
                ok = False; detail.append(f"send_fps={s.get('send_fps')} vs log {summ.get('send_fps')}")
            if abs(float(s.get("send_mbps", 0)) - float(summ.get("send_mbps", 0))) > 0.5:
                ok = False; detail.append(f"send_mbps={s.get('send_mbps')} vs log {summ.get('send_mbps')}")
            if abs(float(s.get("capture_to_send_avg_ms", 0)) - float(summ.get("lat_avg", 0))) > 1.0:
                ok = False; detail.append("avg latency differs from text summary")
            if abs(float(s.get("capture_to_send_max_ms", 0)) - float(summ.get("lat_max", 0))) > 1.0:
                ok = False; detail.append("max latency differs from text summary")
            if s.get("color") != "bt709/tv":
                ok = False; detail.append("summary color")
            if ok:
                emit(rows, "PASS", "stats_text_consistency",
                     f"summary matches host text log (frames={s.get('frames_sent')}, duration={s.get('duration_s')}s, fps={s.get('send_fps')})")
            else:
                emit(rows, "FAIL", "stats_text_consistency", "; ".join(detail))
            metrics["keyframe_requests"] = s.get("keyframe_requests")
            kfr = int(s.get("keyframe_requests", 0) or 0)
            if kfr == 0:
                emit(rows, "PASS", "keyframe_requests", "0 keyframe requests in session summary")
            else:
                emit(rows, "WARN", "keyframe_requests", f"{kfr} keyframe request(s) in session summary")
            # bytes/frames consistency
            bytes_sent = float(s.get("bytes_sent", 0) or 0)
            exp_bytes = float(s.get("send_mbps", 0)) * float(s.get("duration_s", 0)) * 1e6 / 8.0
            if exp_bytes and abs(bytes_sent - exp_bytes) <= 0.02 * exp_bytes + 1e6:
                emit(rows, "PASS", "stats_bytes_consistency", f"bytes_sent={int(bytes_sent)} ~= mbps*duration")
            else:
                emit(rows, "FAIL", "stats_bytes_consistency", f"bytes_sent={int(bytes_sent)} vs expected ~{exp_bytes:.0f}")

        # interval periodic color/stream lines
        stream_lines = [l for l in host_log.splitlines() if l.startswith("stream: ")]
        metrics["periodic_stream_lines"] = len(stream_lines)
        missing_color = [l for l in stream_lines if "color=bt709/tv" not in l]
        if stream_lines and not missing_color and len(stream_lines) >= max(1, int(len(intervals) * 0.9)):
            emit(rows, "PASS", "periodic_stream_logs",
                 f"{len(stream_lines)} periodic 'stream:' lines, all color=bt709/tv")
        else:
            emit(rows, "FAIL", "periodic_stream_logs",
                 f"lines={len(stream_lines)} missing_color={len(missing_color)} intervals={len(intervals)}")
        # capture drops
        cap_drops = int(summ.get("capture_drops", 0) or 0)
        cap_fps = float(summ.get("capture_fps", 0) or 0)
        cap_total = cap_fps * duration if duration else 0
        metrics["capture_drops_total"] = cap_drops
        metrics["capture_drops_percent"] = (100.0 * cap_drops / cap_total) if cap_total else 0.0
        if cap_drops == 0:
            emit(rows, "PASS", "capture_drops", "0 capture drops (latest-frame overwrites)")
        elif cap_total and cap_drops / cap_total <= 0.02:
            emit(rows, "WARN", "capture_drops",
                 f"{cap_drops} capture drop(s) = {100.0*cap_drops/cap_total:.3f}% of ~{cap_total:.0f} captured frames (<=2%)")
        else:
            emit(rows, "FAIL", "capture_drops",
                 f"{cap_drops} capture drops = {100.0*cap_drops/cap_total if cap_total else 0:.2f}% (>2%)")
        # latency growth check using interval averages
        if len(intervals) >= 20:
            avgs = [float(r.get("capture_to_send_avg_ms", 0)) for r in intervals]
            q = max(1, len(avgs) // 4)
            first_avg = sum(avgs[:q]) / q
            last_avg = sum(avgs[-q:]) / q
            metrics["latency_first_quarter_avg_ms"] = first_avg
            metrics["latency_last_quarter_avg_ms"] = last_avg
            metrics["latency_interval_max_ms"] = max(float(r.get("capture_to_send_max_ms", 0)) for r in intervals)
            if last_avg <= first_avg + 15.0:
                emit(rows, "PASS", "latency_not_growing",
                     f"first-quarter avg={first_avg:.2f}ms last-quarter avg={last_avg:.2f}ms interval_max={metrics['latency_interval_max_ms']:.2f}ms")
            else:
                emit(rows, "FAIL", "latency_not_growing",
                     f"first-quarter avg={first_avg:.2f}ms last-quarter avg={last_avg:.2f}ms (growth >15ms)")
        else:
            avgs = [float(r.get("capture_to_send_avg_ms", 0)) for r in intervals]
            if avgs:
                metrics["latency_interval_max_ms"] = max(float(r.get("capture_to_send_max_ms", 0)) for r in intervals)
                emit(rows, "PASS", "latency_not_growing",
                     f"short soak ({len(avgs)} intervals): avg range {min(avgs):.2f}..{max(avgs):.2f}ms max={metrics['latency_interval_max_ms']:.2f}ms")
    else:
        emit(rows, "FAIL", "stats_schema", "stats file empty")

    # ---- Tablet stats from host log ----
    tstats = parse_tablet_stats(host_log)
    metrics["tablet_stats_snapshots"] = len(tstats)
    if len(tstats) >= 3:
        warm = tstats[5:] if len(tstats) > 5 else tstats
        fps_vals = [t["fps"] for t in warm]
        avg_fps = sum(fps_vals) / len(fps_vals)
        dec_avg = sum(t["dec_avg"] for t in warm) / len(warm)
        dec_max = max(t["dec_max"] for t in warm)
        metrics["tablet_avg_shown_fps"] = avg_fps
        metrics["tablet_min_shown_fps"] = min(fps_vals)
        metrics["tablet_max_shown_fps"] = max(fps_vals)
        metrics["tablet_decode_avg_ms"] = dec_avg
        metrics["tablet_decode_max_ms"] = dec_max
        metrics["tablet_frames_received"] = tstats[-1]["in"]
        metrics["tablet_frames_rendered"] = tstats[-1]["rendered"]
        metrics["tablet_frames_dropped_total"] = tstats[-1]["dropped"]
        startup_drops = tstats[min(4, len(tstats) - 1)]["dropped"]
        steady_growth = tstats[-1]["dropped"] - startup_drops
        metrics["tablet_startup_drops"] = startup_drops
        metrics["tablet_steady_state_drop_growth"] = steady_growth
        if 58.0 <= avg_fps <= 62.0:
            emit(rows, "PASS", "tablet_shown_fps",
                 f"avg={avg_fps:.2f} min={min(fps_vals):.2f} max={max(fps_vals):.2f} over {len(warm)} post-warmup snapshots")
        else:
            emit(rows, "FAIL", "tablet_shown_fps",
                 f"avg={avg_fps:.2f} min={min(fps_vals):.2f} max={max(fps_vals):.2f} (expected avg 58..62)")
        if steady_growth == 0:
            emit(rows, "PASS", "tablet_steady_drops",
                 f"0 drop growth after first 5 snapshots (startup drops={startup_drops}, total={tstats[-1]['dropped']})")
        else:
            emit(rows, "FAIL", "tablet_steady_drops",
                 f"steady-state drop growth={steady_growth} after first 5 snapshots (startup={startup_drops}, total={tstats[-1]['dropped']})")
        emit(rows, "PASS", "tablet_decode_latency",
             f"decode avg={dec_avg:.2f}ms max={dec_max:.2f}ms (socket-receipt to decoder output; not glass-to-glass)")
        codecs = sorted({t["codec"] for t in tstats})
        metrics["tablet_codec"] = ",".join(codecs)
        if codecs == ["c2.mtk.avc.decoder"]:
            emit(rows, "PASS", "tablet_decoder_active", "c2.mtk.avc.decoder reported in stats")
        else:
            emit(rows, "FAIL", "tablet_decoder_active", f"codecs={codecs}")
        # frames counted by host vs tablet received (allowing in-flight)
        if frames and tstats[-1]["rendered"] >= 0.97 * frames:
            emit(rows, "PASS", "tablet_frames_match_host",
                 f"tablet rendered={tstats[-1]['rendered']} received={tstats[-1]['in']} vs host frames={frames}")
        elif frames:
            emit(rows, "WARN", "tablet_frames_match_host",
                 f"tablet rendered={tstats[-1]['rendered']} received={tstats[-1]['in']} vs host frames={frames}")
    else:
        emit(rows, "FAIL", "tablet_shown_fps", f"only {len(tstats)} tablet stats line(s) in host.log")

    # ---- Logcat ----
    analyze_logcat(logcat, rows, metrics)

    # ---- Cleanup / status ----
    out_names = re.findall(r"^output created: (vt-[0-9]+-[0-9a-f]+)$", host_log, re.M)
    out_name = out_names[-1] if out_names else ""
    metrics["output_name"] = out_name
    ports = re.findall(r"tunnel added: tcp:(\d+) serial=", host_log)
    port = ports[0] if ports else ""
    metrics["host_port"] = port
    if host_rc_text == "0":
        emit(rows, "PASS", "host_exit", "vt-host exited 0 after --once session")
    else:
        emit(rows, "FAIL", "host_exit", f"exit code {host_rc_text or '?'}")
    if elapsed_text:
        try:
            if float(elapsed_text) <= expected_seconds + 30:
                emit(rows, "PASS", "host_exit_bounded", f"wall time {elapsed_text}s (limit {expected_seconds + 30}s)")
            else:
                emit(rows, "FAIL", "host_exit_bounded", f"wall time {elapsed_text}s > {expected_seconds + 30}s")
        except ValueError:
            pass
    for marker in ["cleanup: removing tunnel tcp:", "cleanup: removing output", "cleanup: removing state", "cleanup complete"]:
        if marker in host_log:
            emit(rows, "PASS", "cleanup_" + marker.split(":")[1].strip().replace(" ", "_"),
                 f"marker present: {marker}")
        else:
            emit(rows, "FAIL", "cleanup_" + marker.split(":")[1].strip().replace(" ", "_"),
                 f"missing cleanup marker: {marker}")
    if out_name and f"cleanup: removing output {out_name}" in host_log:
        emit(rows, "PASS", "cleanup_exact_output", f"removed exact owned output {out_name}")
    else:
        emit(rows, "FAIL", "cleanup_exact_output", f"exact output cleanup not logged for {out_name or '?'}")
    if port and f"cleanup: removing tunnel tcp:{port}" in host_log:
        emit(rows, "PASS", "cleanup_exact_tunnel", f"removed exact tunnel tcp:{port}")
    else:
        emit(rows, "FAIL", "cleanup_exact_tunnel", f"exact tunnel cleanup not logged for port {port or '?'}")
    if status_rc_text == "3" and status_after.startswith("status: stopped "):
        emit(rows, "PASS", "status_after_stop", f"exit 3; {status_after.strip()}")
    else:
        emit(rows, "FAIL", "status_after_stop",
             f"exit {status_rc_text or '?'}; line={status_after.strip()}")

    # ---- Safety snapshots ----
    analyze_snapshots(run_dir, rows, metrics, out_name, port)

    # ---- Artifact stability across run ----
    before = read(os.path.join(run_dir, "artifacts-before.sha256")).strip()
    after = read(os.path.join(run_dir, "artifacts-after.sha256")).strip()
    if before and before == after:
        emit(rows, "PASS", "artifacts_unchanged", "host/APK hashes identical before/after soak")
    else:
        emit(rows, "FAIL", "artifacts_unchanged", "host/APK artifact hash changed during soak")
    apk_dev = read(os.path.join(run_dir, "apk-on-device-before.txt")).strip()
    apk_local = read(os.path.join(run_dir, "apk-local-hash.txt")).strip()
    if apk_dev and apk_dev == apk_local:
        emit(rows, "PASS", "on_device_apk_match", f"installed base.apk sha256 == local APK ({apk_local[:16]}...)")
    else:
        emit(rows, "FAIL", "on_device_apk_match", f"device={apk_dev or '?'} local={apk_local or '?'}")
    if "still alive" in read(os.path.join(run_dir, "app-alive-after.txt")) or read(os.path.join(run_dir, "app-pid-after.txt")).strip():
        emit(rows, "PASS", "app_alive_after", "dev.virtualtablet process alive after host session end")
    else:
        emit(rows, "FAIL", "app_alive_after", "dev.virtualtablet not running after session end")
    stim_started = read(os.path.join(run_dir, "stimulus-started.txt")).strip()
    stim_alive_at_end = read(os.path.join(run_dir, "stimulus-alive-at-end.txt")).strip()
    if stim_started and stim_alive_at_end == "yes":
        emit(rows, "PASS", "soak_stimulus", "animated testsrc2 ffplay window was running for the whole session")
    else:
        emit(rows, "FAIL", "soak_stimulus",
             f"animated stimulus not alive for full session (started={stim_started or 'no'} alive_at_end={stim_alive_at_end or '?'})")
    # during-stream monitor snapshot
    analyze_monitors_during(run_dir, rows, metrics, out_name)

    # log volume
    host_bytes = len(host_log)
    stats_bytes = len(stats_text)
    logcat_bytes = len(logcat)
    metrics["host_log_bytes"] = host_bytes
    metrics["stats_file_bytes"] = stats_bytes
    metrics["logcat_bytes"] = logcat_bytes
    # concise logging: no per-frame spam in default host log
    frame_trace = sum(1 for l in host_log.splitlines() if l.startswith("frame: ") or l.startswith("nal: "))
    if frame_trace == 0:
        emit(rows, "PASS", "concise_host_log",
             f"host.log {host_bytes}B, stats {stats_bytes}B, logcat {logcat_bytes}B, 0 verbose frame/nal lines")
    else:
        emit(rows, "FAIL", "concise_host_log", f"{frame_trace} verbose frame/nal lines in default log")

    write_metrics(run_dir, metrics)
    write_checks(run_dir, rows)


def analyze_snapshots(run_dir, rows, metrics, out_name="", port=""):
    def load_json(path):
        try:
            return json.load(open(path))
        except Exception:
            return None
    before = load_json(os.path.join(run_dir, "monitors-before.json"))
    after = load_json(os.path.join(run_dir, "monitors-after.json"))
    if before is not None and after is not None:
        def key(m):
            return m.get("name")
        bmap = {key(m): m for m in before}
        amap = {key(m): m for m in after}
        protected = ["DP-2", "DP-3", "DP-5"]
        fields = ["width", "height", "refreshRate", "scale", "transform", "disabled", "x", "y"]
        probs = []
        for name in protected:
            if name in bmap:
                if name not in amap:
                    probs.append(f"protected output {name} missing after")
                else:
                    for f in fields:
                        if bmap[name].get(f) != amap[name].get(f):
                            probs.append(f"{name}.{f}: {bmap[name].get(f)} -> {amap[name].get(f)}")
        if probs:
            emit(rows, "FAIL", "safety_outputs_preserved", "; ".join(probs[:4]))
        else:
            emit(rows, "PASS", "safety_outputs_preserved",
                 f"pre-existing outputs unchanged: {sorted(n for n in bmap if n in protected)}")
        pre_vt = {n for n in bmap if str(n).startswith("vt-")}
        post_vt = {n for n in amap if str(n).startswith("vt-")}
        leftover = sorted(post_vt - pre_vt)
        if leftover:
            emit(rows, "FAIL", "safety_no_vt_leftover", f"leftover vt outputs after run: {leftover}")
        else:
            emit(rows, "PASS", "safety_no_vt_leftover", "no new vt-* output remains after run")
        if out_name and out_name in amap:
            emit(rows, "FAIL", "output_removed", f"owned output {out_name} still present after run")
        else:
            emit(rows, "PASS", "output_removed", f"owned output {out_name or '(none)'} absent after run")
        metrics["monitors_before"] = [m.get("name") for m in before]
        metrics["monitors_after"] = [m.get("name") for m in after]
    else:
        emit(rows, "FAIL", "safety_outputs_preserved", "monitors-before/after snapshot missing or invalid JSON")

    rb = read(os.path.join(run_dir, "reverse-before.txt"))
    ra = read(os.path.join(run_dir, "reverse-after.txt"))
    pb = read(os.path.join(run_dir, "protected-before.txt")).strip()
    pa = [l.strip() for l in ra.splitlines() if "tcp:27100" in l]
    if pb:
        if pb in [l.strip() for l in ra.splitlines()]:
            emit(rows, "PASS", "protected_mapping_unchanged", f"tcp:27100 byte-identical: {pb}")
        else:
            emit(rows, "FAIL", "protected_mapping_unchanged",
                 f"protected tcp:27100 line changed/absent: before='{pb}' after='{pa}'")
    else:
        emit(rows, "WARN", "protected_mapping_unchanged", "tcp:27100 was absent in baseline (still never removed by script)")
    before_lines = [l.strip() for l in rb.splitlines() if l.strip()]
    after_lines = [l.strip() for l in ra.splitlines() if l.strip()]
    missing = [l for l in before_lines if l not in after_lines]
    if missing:
        emit(rows, "FAIL", "safety_tunnels_preserved", f"pre-existing reverse mapping(s) missing: {missing}")
    else:
        emit(rows, "PASS", "safety_tunnels_preserved", f"all {len(before_lines)} pre-existing reverse mapping line(s) preserved")
    if port:
        host_line = [l for l in after_lines if f"tcp:{port}" in l and "tcp:27100" not in l]
        if host_line:
            emit(rows, "FAIL", "host_tunnel_removed", f"host mapping tcp:{port} still present: {host_line}")
        else:
            emit(rows, "PASS", "host_tunnel_removed", f"owned mapping tcp:{port} absent after run")
        metrics["host_port"] = port
    else:
        emit(rows, "FAIL", "host_tunnel_removed", "host port unknown; cannot verify tunnel cleanup")

    # process leak check: any new vt-host/ffmpeg process after run
    after_procs = read(os.path.join(run_dir, "processes-after.txt"))
    bad = [l for l in after_procs.splitlines()
           if re.search(r"(^|/)(vt-host|ffmpeg)(\s|$)", l)]
    if bad:
        emit(rows, "FAIL", "no_lingering_processes", f"relevant processes remain: {bad[:3]}")
    else:
        emit(rows, "PASS", "no_lingering_processes", "no vt-host/ffmpeg process remains after run")


def analyze_monitors_during(run_dir, rows, metrics, out_name):
    path = os.path.join(run_dir, "monitors-during.json")
    try:
        mons = json.load(open(path))
    except Exception:
        emit(rows, "WARN", "output_during_stream", "monitors-during.json not captured")
        return
    mine = [m for m in mons if m.get("name") == out_name]
    if not mine:
        emit(rows, "FAIL", "output_during_stream", f"owned output {out_name or '?'} not present during stream")
        return
    m = mine[0]
    metrics["monitor_during"] = f"{m.get('name')} {m.get('width')}x{m.get('height')}@{m.get('refreshRate')} scale={m.get('scale')}"
    if (m.get("width"), m.get("height")) == (1920, 1200) and abs(float(m.get("refreshRate", 0)) - 60.0) <= 0.5 \
            and abs(float(m.get("scale", 0)) - 1.0) <= 0.001:
        emit(rows, "PASS", "output_during_stream",
             f"{m.get('name')} 1920x1200@60 scale=1 during stream (native, no scaling)")
    else:
        emit(rows, "FAIL", "output_during_stream", metrics["monitor_during"])


def write_metrics(run_dir, metrics):
    with open(os.path.join(run_dir, "metrics.txt"), "a") as f:
        for k in sorted(metrics):
            f.write(f"{k}={metrics[k]}\n")


def snapshot_check(run_dir):
    """Generic post-run safety checks for short device runs."""
    rows = []
    metrics = {}
    host_log = read(os.path.join(run_dir, "host.log"))
    out_names = re.findall(r"^output created: (vt-[0-9]+-[0-9a-f]+)$", host_log, re.M)
    out_name = out_names[-1] if out_names else ""
    ports = re.findall(r"tunnel added: tcp:(\d+) serial=", host_log)
    port = ports[0] if ports else ""
    metrics["output_name"] = out_name
    metrics["host_port"] = port
    analyze_snapshots(run_dir, rows, metrics, out_name, port)
    status_after = read(os.path.join(run_dir, "status-after.txt"))
    status_rc = read(os.path.join(run_dir, "status-after.rc")).strip()
    if status_rc == "3" and status_after.startswith("status: stopped "):
        emit(rows, "PASS", "status_after_stop", f"exit 3; {status_after.strip()}")
    else:
        emit(rows, "FAIL", "status_after_stop", f"exit {status_rc or '?'}; {status_after.strip()}")
    write_metrics(run_dir, metrics)
    write_checks(run_dir, rows)


def logcat_check(run_dir, mode="1920x1200@60"):
    rows = []
    metrics = {}
    analyze_logcat(read(os.path.join(run_dir, "logcat.txt")), rows, metrics, mode)
    write_metrics(run_dir, metrics)
    write_checks(run_dir, rows)


def main():
    if len(sys.argv) < 3:
        print("usage: m3_analysis.py <soak|snapshot|logcat> <run_dir> [expected_seconds|mode]", file=sys.stderr)
        return 2
    cmd = sys.argv[1]
    run_dir = sys.argv[2]
    if cmd == "soak":
        analyze_soak(run_dir, int(sys.argv[3]) if len(sys.argv) > 3 else 3600)
    elif cmd == "snapshot":
        snapshot_check(run_dir)
    elif cmd == "logcat":
        logcat_check(run_dir, sys.argv[3] if len(sys.argv) > 3 else "1920x1200@60")
    else:
        print(f"unknown command {cmd}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())

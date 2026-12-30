#!/usr/bin/env python3
"""Independent M3 acceptance analyzers (Verification team).

Reads run-directory evidence only and emits TSV check lines:
    LEVEL<TAB>name<TAB>detail
LEVEL is PASS, WARN, FAIL, or PENDING. Never touches the device, Hyprland,
outputs, tunnels, or processes.
"""
import json
import math
import os
import re
import statistics
import sys
from pathlib import Path

TIMESTAMP_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$")
LOGCAT_RE = re.compile(
    r"^\d\d-\d\d \d\d:\d\d:\d\d\.\d+\s+\d+\s+\d+\s+([VDIWEFS])\s+(\S+)\s*:\s?(.*)$"
)


def emit(level, name, detail):
    detail = str(detail).replace("\t", " ").replace("\r", " ").replace("\n", " ")
    print(f"{level}\t{name}\t{detail}")


def read_text(path):
    try:
        return Path(path).read_text(errors="replace")
    except OSError:
        return ""


def read_json(path):
    try:
        return json.loads(Path(path).read_text())
    except Exception:
        return None


def parse_host_log(text):
    d = {}
    m = re.search(
        r"tablet ready: .*?display (\d+)x(\d+) @ ([0-9.]+) Hz, mode_w=(\d+) mode_h=(\d+) reported_mode=(\d+)x(\d+) rates=\[([^\]]*)\] preferred=([0-9.]+)",
        text,
    )
    if m:
        d["tablet"] = {
            "display_w": int(m.group(1)),
            "display_h": int(m.group(2)),
            "refresh_hz": float(m.group(3)),
            "mode_w": int(m.group(4)),
            "mode_h": int(m.group(5)),
            "reported_mode": (int(m.group(6)), int(m.group(7))),
            "rates": m.group(8),
            "preferred": float(m.group(9)),
        }
    m = re.search(
        r"negotiation: requested_mode=(\w+) tablet_mode=(\S+) rates=\[([^\]]*)\] preferred=([0-9.]+) target_fps=(\d+) caps=(\S+) -> chosen=(\d+)x(\d+)@(\d+) requested_fps=(\d+) reason=(\w+) origin=(\w+)",
        text,
    )
    if m:
        d["negotiation"] = {
            "requested_mode": m.group(1),
            "tablet_mode": m.group(2),
            "rates": m.group(3),
            "preferred": float(m.group(4)),
            "target_fps": int(m.group(5)),
            "caps": m.group(6),
            "chosen": (int(m.group(7)), int(m.group(8)), int(m.group(9))),
            "requested_fps": int(m.group(10)),
            "reason": m.group(11),
            "origin": m.group(12),
        }
    d["stream_starts"] = []
    for m in re.finditer(
        r"stream_start: session=([0-9a-f]+) (\d+)x(\d+)@(\d+) codec=(\w+) profile=(\w+) bitrate=(\d+) gop_frames=(\d+) color=(\S+) source=(\S+)",
        text,
    ):
        d["stream_starts"].append(
            {
                "session": m.group(1),
                "width": int(m.group(2)),
                "height": int(m.group(3)),
                "fps": int(m.group(4)),
                "codec": m.group(5),
                "profile": m.group(6),
                "bitrate": int(m.group(7)),
                "gop": int(m.group(8)),
                "color": m.group(9),
                "source": m.group(10),
            }
        )
    d["streaming_lines"] = re.findall(
        r"^streaming (\d+)x(\d+)@(\d+) H\.264 Main \((\w+)\), ([0-9.]+) Mbps, GOP (\d+) frames, color=(\S+), source (.*)$",
        text,
        re.M,
    )
    d["started_streaming"] = len(re.findall(r"^started streaming to tablet", text, re.M))
    d["stream_lines"] = []
    for m in re.finditer(
        r"^stream: ([0-9.]+) fps, ([0-9.]+) Mbps, (\d+) frames total, (\d+) keyframe request\(s\), send_fps=([0-9.]+) send_mbps=([0-9.]+) capture_fps=([0-9.]+) capture_drops=(\d+) capture_drops_interval=(\d+) capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+) color=(\S+)",
        text,
        re.M,
    ):
        d["stream_lines"].append(
            {
                "send_fps": float(m.group(5)),
                "send_mbps": float(m.group(6)),
                "capture_fps": float(m.group(7)),
                "capture_drops": int(m.group(8)),
                "capture_drops_interval": int(m.group(9)),
                "capture_to_send_avg_ms": float(m.group(10)),
                "capture_to_send_max_ms": float(m.group(11)),
                "color": m.group(12),
                "frames_total": int(m.group(3)),
                "keyframe_requests": int(m.group(4)),
            }
        )
    m = re.search(
        r"^stream summary: (\d+) frames, ([0-9.]+) MB sent, ([0-9.]+) s, ([0-9.]+) fps average, send_fps=([0-9.]+) send_mbps=([0-9.]+) capture_fps=([0-9.]+) capture_drops=(\d+) capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+) color=(\S+)",
        text,
        re.M,
    )
    if m:
        d["summary"] = {
            "frames": int(m.group(1)),
            "mb": float(m.group(2)),
            "duration_s": float(m.group(3)),
            "fps_avg": float(m.group(4)),
            "send_fps": float(m.group(5)),
            "send_mbps": float(m.group(6)),
            "capture_fps": float(m.group(7)),
            "capture_drops": int(m.group(8)),
            "capture_to_send_avg_ms": float(m.group(9)),
            "capture_to_send_max_ms": float(m.group(10)),
            "color": m.group(11),
        }
    d["tablet_stats"] = []
    for m in re.finditer(
        r"^tablet: ([0-9.]+) fps shown \| decode ([0-9.]+) ms avg / ([0-9.]+) ms max \| frames in (\d+) rendered (\d+) dropped (\d+) \| (\S+)",
        text,
        re.M,
    ):
        d["tablet_stats"].append(
            {
                "shown_fps": float(m.group(1)),
                "decode_avg_ms": float(m.group(2)),
                "decode_max_ms": float(m.group(3)),
                "received": int(m.group(4)),
                "rendered": int(m.group(5)),
                "dropped": int(m.group(6)),
                "codec": m.group(7),
            }
        )
    d["disconnected"] = len(re.findall(r"^tablet disconnected$", text, re.M))
    d["output_removed"] = len(re.findall(r"^cleanup: removing output ", text, re.M))
    d["tunnel_removed"] = len(re.findall(r"^cleanup: removing tunnel tcp:", text, re.M))
    d["state_removed"] = len(re.findall(r"^cleanup: removing state ", text, re.M))
    d["cleanup_complete"] = len(re.findall(r"^cleanup complete$", text, re.M))
    d["output_recreated"] = len(re.findall(r"^output recreated:", text, re.M))
    d["enc_started"] = len(re.findall(r"^encoder: started ", text, re.M))
    d["enc_stopped"] = len(re.findall(r"^encoder: stopped ", text, re.M))
    d["capture_started"] = len(re.findall(r"^capture: started ", text, re.M))
    d["capture_stopped"] = len(re.findall(r"^capture: stopped ", text, re.M))
    error_patterns = [
        r"(^|\s)error:",
        r"panicked",
        r"session ended with error",
        r"rejected client",
        r"failed to",
        r"^warning:",
    ]
    err_lines = []
    for line in text.splitlines():
        if line.startswith("cleanup complete"):
            continue
        if any(re.search(p, line, re.I) for p in error_patterns):
            err_lines.append(line)
    d["error_lines"] = err_lines
    d["verbose_lines"] = len(re.findall(r"^(frame:|nal:)", text, re.M))
    return d


def parse_logcat(text):
    d = {
        "lines": text.splitlines(),
        "errors": [],
        "warnings": [],
        "tags": {},
        "color_lines": [],
    }
    for line in d["lines"]:
        m = LOGCAT_RE.match(line)
        if not m:
            continue
        level, tag, msg = m.group(1), m.group(2), m.group(3)
        d["tags"][tag] = d["tags"].get(tag, 0) + 1
        if level in ("E", "F"):
            d["errors"].append((level, tag, msg))
        elif level == "W":
            d["warnings"].append((tag, msg))
        if "color-standard" in msg or "color-range" in msg or "android._dataspace" in msg or "color-transfer" in msg:
            d["color_lines"].append((level, tag, msg.strip()))
    d["no_metrics_warn"] = sum(
        1 for _, msg in d["warnings"] if "no metrics handle" in msg
    )
    return d


def analyze_stats(run_dir, host, stats_interval, expected_seconds):
    stats_path = Path(run_dir) / "host-stats.jsonl"
    text = read_text(stats_path)
    records = []
    bad_lines = 0
    for idx, line in enumerate(text.splitlines(), 1):
        if not line.strip():
            continue
        try:
            records.append(json.loads(line))
        except Exception:
            bad_lines += 1
    emit(
        "PASS" if records and bad_lines == 0 else "FAIL",
        "stats_jsonl_parse",
        f"records={len(records)} bad_lines={bad_lines} bytes={len(text)}",
    )
    required = [
        "type",
        "timestamp",
        "session_id",
        "capture_fps",
        "capture_drops",
        "send_fps",
        "send_mbps",
        "capture_to_send_avg_ms",
        "capture_to_send_max_ms",
        "color",
        "width",
        "height",
        "fps",
        "source",
    ]
    missing = []
    bad_types = []
    bad_ts = []
    bad_color = []
    session_ids = set()
    intervals = []
    summaries = []
    for r in records:
        for key in required:
            if key not in r:
                missing.append(key)
        ts = r.get("timestamp")
        if not isinstance(ts, str) or not TIMESTAMP_RE.match(ts):
            bad_ts.append(str(ts))
        if r.get("color") != "bt709/tv":
            bad_color.append(str(r.get("color")))
        for key in [
            "capture_fps",
            "send_fps",
            "send_mbps",
            "capture_to_send_avg_ms",
            "capture_to_send_max_ms",
        ]:
            if not isinstance(r.get(key), (int, float)):
                bad_types.append(key)
        for key in ["capture_drops", "width", "height", "fps"]:
            if not isinstance(r.get(key), int):
                bad_types.append(key)
        if not isinstance(r.get("session_id"), str):
            bad_types.append("session_id")
        session_ids.add(r.get("session_id"))
        if r.get("type") == "interval":
            intervals.append(r)
        elif r.get("type") == "summary":
            summaries.append(r)
    emit(
        "PASS" if not missing else "FAIL",
        "stats_required_fields",
        f"missing={sorted(set(missing))}",
    )
    emit(
        "PASS" if not bad_types else "FAIL",
        "stats_field_types",
        f"bad_types={sorted(set(bad_types))}",
    )
    emit(
        "PASS" if not bad_ts else "FAIL",
        "stats_timestamps",
        f"bad={bad_ts[:3]}",
    )
    emit(
        "PASS" if not bad_color else "FAIL",
        "stats_color_field",
        f"all_bt709_tv={not bad_color} bad={bad_color[:3]}",
    )
    summary = summaries[-1] if summaries else None
    summary_ok = (
        len(summaries) == 1
        and records
        and records[-1].get("type") == "summary"
        and summary is not None
        and all(k in summary for k in ["frames_sent", "bytes_sent", "duration_s", "keyframe_requests"])
    )
    emit(
        "PASS" if summary_ok else "FAIL",
        "stats_final_summary",
        f"summaries={len(summaries)} last_type={records[-1].get('type') if records else 'none'} fields={sorted(summary.keys()) if summary else []}",
    )
    mode_ok = all(
        r.get("width") == 1920 and r.get("height") == 1200 and r.get("fps") == 60
        for r in records
    ) if records else False
    # Width/height/fps are checked against negotiated mode by caller too; here require
    # consistency across every record and among stream_start/negotiation.
    st = host["stream_starts"][0] if host["stream_starts"] else None
    if st:
        mode_ok = mode_ok and all(
            (r.get("width"), r.get("height"), r.get("fps"))
            == (st["width"], st["height"], st["fps"])
            for r in records
        )
    emit(
        "PASS" if mode_ok else "FAIL",
        "stats_mode_matches_negotiated",
        f"record0={(records[0].get('width'), records[0].get('height'), records[0].get('fps')) if records else None} stream_start={(st['width'], st['height'], st['fps']) if st else None}",
    )
    session_ok = (
        len(session_ids) == 1
        and st is not None
        and next(iter(session_ids)) == st["session"]
    )
    emit(
        "PASS" if session_ok else "FAIL",
        "stats_session_matches_log",
        f"stats_session_ids={sorted(str(s) for s in session_ids)} stream_start_session={st['session'] if st else None}",
    )
    token_leak = bool(re.search(r"(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])", text)) or ("token" in text.lower())
    try:
        mode = os.stat(stats_path).st_mode & 0o777
    except OSError:
        mode = -1
    emit(
        "PASS" if (not token_leak and mode == 0o600) else "FAIL",
        "stats_permissions_and_no_secret",
        f"mode={oct(mode)} token_or_32hex_present={token_leak}",
    )

    duration = summary.get("duration_s", 0.0) if summary else 0.0
    if expected_seconds >= 600:
        dur_lo, dur_hi = expected_seconds - 50, expected_seconds + 90
    else:
        dur_lo, dur_hi = max(1, expected_seconds - 5), expected_seconds + 30
    emit(
        "PASS" if summary and dur_lo <= duration <= dur_hi else "FAIL",
        "stats_duration",
        f"duration_s={duration:.3f} allowed={dur_lo}..{dur_hi} expected={expected_seconds}",
    )
    expected_intervals = duration / stats_interval if duration else 0.0
    tol = max(3.0, math.ceil(expected_intervals * 0.05) + 2)
    emit(
        "PASS" if intervals and abs(len(intervals) - expected_intervals) <= tol else "FAIL",
        "stats_interval_count",
        f"interval_lines={len(intervals)} expected~{expected_intervals:.1f} tol=+-{tol:.0f}",
    )
    if intervals:
        iv_send = [r["send_fps"] for r in intervals]
        iv_cap = [r["capture_fps"] for r in intervals]
        iv_mbps = [r["send_mbps"] for r in intervals]
        iv_lat = [r["capture_to_send_avg_ms"] for r in intervals]
        iv_latmax = [r["capture_to_send_max_ms"] for r in intervals]
        iv_drops = [r["capture_drops"] for r in intervals]
        emit(
            "PASS",
            "stats_interval_summary",
            f"send_fps min/avg/max={min(iv_send):.2f}/{statistics.mean(iv_send):.2f}/{max(iv_send):.2f} "
            f"capture_fps={min(iv_cap):.2f}/{statistics.mean(iv_cap):.2f}/{max(iv_cap):.2f} "
            f"mbps={min(iv_mbps):.2f}/{statistics.mean(iv_mbps):.2f}/{max(iv_mbps):.2f} "
            f"lat_avg_ms={min(iv_lat):.2f}/{statistics.mean(iv_lat):.2f}/{max(iv_lat):.2f} "
            f"lat_max_ms_max={max(iv_latmax):.2f} capture_drops_last={iv_drops[-1]}",
        )
        warm = min(5, len(iv_drops) - 1)
        if warm >= 0:
            steady_drop = iv_drops[-1] - iv_drops[warm]
            total_frames = summary.get("frames_sent", 0) if summary else 0
            drop_pct = (steady_drop / total_frames * 100.0) if total_frames else 0.0
            if steady_drop == 0:
                emit("PASS", "host_capture_drops_steady_state", f"warmup_drops={iv_drops[warm]} final={iv_drops[-1]} steady_delta=0")
            elif drop_pct > 2.0:
                emit("FAIL", "host_capture_drops_steady_state", f"steady_delta={steady_drop} ({drop_pct:.2f}% of frames; >2% threshold)")
            else:
                emit("WARN", "host_capture_drops_steady_state", f"steady_delta={steady_drop} ({drop_pct:.3f}% of frames; bounded)")
        q = max(1, len(iv_lat) // 4)
        first_q = statistics.mean(iv_lat[:q])
        last_q = statistics.mean(iv_lat[-q:])
        growth = last_q - first_q
        emit(
            "PASS" if growth <= 15.0 else "FAIL",
            "host_latency_stability",
            f"first_quarter_avg={first_q:.2f}ms last_quarter_avg={last_q:.2f}ms delta={growth:+.2f}ms",
        )
    if summary:
        fps_ok = 58.0 <= summary["send_fps"] <= 62.0 and 58.0 <= summary["capture_fps"] <= 62.0
        emit(
            "PASS" if fps_ok else "FAIL",
            "host_fps_summary",
            f"send_fps={summary['send_fps']:.2f} capture_fps={summary['capture_fps']:.2f} allowed=58..62",
        )
        min_frames = 0.97 * 60.0 * duration
        emit(
            "PASS" if summary["frames_sent"] >= min_frames else "FAIL",
            "host_total_frames",
            f"frames_sent={summary['frames_sent']} minimum={min_frames:.0f} ({summary['frames_sent']/duration if duration else 0:.2f} fps avg)",
        )
        lat_ok = summary["capture_to_send_avg_ms"] <= 100.0 and summary["capture_to_send_max_ms"] <= 1000.0
        emit(
            "PASS" if lat_ok else "FAIL",
            "host_capture_to_send_latency",
            f"avg={summary['capture_to_send_avg_ms']:.2f}ms max={summary['capture_to_send_max_ms']:.2f}ms thresholds avg<=100 max<=1000",
        )
        emit(
            "PASS",
            "host_keyframe_requests",
            f"summary_keyframe_requests={summary.get('keyframe_requests')}",
        )
    return records, intervals, summary


def analyze_soak(run_dir, expected_seconds, stats_interval):
    rd = Path(run_dir)
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    emit(
        "PASS" if not host["error_lines"] else "FAIL",
        "host_log_no_errors",
        f"error_like_lines={len(host['error_lines'])} sample={host['error_lines'][:3]}",
    )
    emit(
        "PASS" if host["verbose_lines"] == 0 else "FAIL",
        "host_log_concise_default",
        f"lines={len(host_text.splitlines())} bytes={len(host_text)} verbose_per_frame_lines={host['verbose_lines']}",
    )
    # A clean --once session ends server-side after the final frame without a
    # client-side "tablet disconnected" line, so do not require it here; one
    # stream_start + one started_streaming + summary already prove one session.
    one_session = (
        len(host["stream_starts"]) == 1
        and host["started_streaming"] == 1
        and "summary" in host
    )
    emit(
        "PASS" if one_session else "FAIL",
        "soak_single_session",
        f"stream_starts={len(host['stream_starts'])} started_streaming={host['started_streaming']} disconnected={host['disconnected']} summary={'yes' if 'summary' in host else 'no'} recreated={host['output_recreated']}",
    )
    # Negotiation / native mode
    neg = host.get("negotiation")
    tab = host.get("tablet")
    st = host["stream_starts"][0] if host["stream_starts"] else None
    if neg and tab and st:
        tablet_mode = (max(tab["reported_mode"]), min(tab["reported_mode"]))
        chosen = (neg["chosen"][0], neg["chosen"][1], neg["chosen"][2])
        native_ok = (
            chosen[0] == tablet_mode[0]
            and chosen[1] == tablet_mode[1]
            and (st["width"], st["height"], st["fps"]) == chosen
            and neg["reason"] == "native"
            and neg["origin"] == "native"
            and chosen[2] == 60
        )
        emit(
            "PASS" if native_ok else "FAIL",
            "negotiation_native_mode",
            f"tablet_reported={tab['reported_mode'][0]}x{tab['reported_mode'][1]} rates=[{tab['rates']}] preferred={tab['preferred']} "
            f"requested={neg['requested_mode']} chosen={chosen[0]}x{chosen[1]}@{chosen[2]} reason={neg['reason']} origin={neg['origin']} "
            f"stream_start={st['width']}x{st['height']}@{st['fps']} bitrate={st['bitrate']} color={st['color']} codec={st['codec']}/{st['profile']}",
        )
        # Panel display check from logcat device marker
        logcat_path = rd / "logcat.txt"
        lc_text = read_text(logcat_path)
        panel_ok = re.search(
            r"VTMain\s*:\s*device: orientation=landscape-locked display_mode=(\d+)x(\d+) refresh_hz=([0-9.]+) supported_rates=\[([^\]]*)\] preferred_rate=([0-9.]+)",
            lc_text,
        )
        if panel_ok:
            pw, ph = int(panel_ok.group(1)), int(panel_ok.group(2))
            emit(
                "PASS" if (pw, ph) == tablet_mode else "FAIL",
                "tablet_panel_mode_reported",
                f"logcat_device_mode={pw}x{ph} host_hello_mode={tab['reported_mode'][0]}x{tab['reported_mode'][1]} rates=[{panel_ok.group(4)}] preferred={panel_ok.group(5)}",
            )
        else:
            emit("WARN", "tablet_panel_mode_reported", "VTMain device marker not found in logcat")
        # Monitors during run
        during = read_json(rd / "monitors-during.json")
        if during is not None:
            output_name = st["source"].split("/", 1)[1] if "/" in st["source"] else ""
            mon = next((m for m in during if m.get("name") == output_name), None)
            if mon:
                ok = (
                    mon.get("width") == chosen[0]
                    and mon.get("height") == chosen[1]
                    and abs(float(mon.get("refreshRate", 0)) - chosen[2]) <= 0.5
                    and abs(float(mon.get("scale", 0)) - 1.0) < 1e-6
                )
                emit(
                    "PASS" if ok else "FAIL",
                    "virtual_output_mode",
                    f"output={output_name} {mon.get('width')}x{mon.get('height')}@{mon.get('refreshRate')} scale={mon.get('scale')} matches_chosen={ok}",
                )
            else:
                emit("FAIL", "virtual_output_mode", f"output {output_name} not present in monitors-during.json")
        else:
            emit("WARN", "virtual_output_mode", "monitors-during.json missing")
    else:
        emit("FAIL", "negotiation_native_mode", f"missing negotiation/tablet/stream_start markers: neg={bool(neg)} tablet={bool(tab)} stream_start={bool(st)}")

    records, intervals, summary = analyze_stats(rd, host, stats_interval, expected_seconds)

    # Tablet stats
    ts = host["tablet_stats"]
    if ts:
        shown = [t["shown_fps"] for t in ts]
        decode_avgs = [t["decode_avg_ms"] for t in ts]
        decode_maxs = [t["decode_max_ms"] for t in ts]
        last = ts[-1]
        avg_shown = statistics.mean(shown)
        emit(
            "PASS" if 58.0 <= avg_shown <= 62.0 else "FAIL",
            "tablet_shown_fps_avg",
            f"avg={avg_shown:.2f} min={min(shown):.2f} max={max(shown):.2f} samples={len(shown)} last={last['shown_fps']:.2f} allowed=58..62",
        )
        emit(
            "PASS" if last["codec"] == "c2.mtk.avc.decoder" else "FAIL",
            "tablet_decoder_codec",
            f"last_codec={last['codec']}",
        )
        warm = min(5, len(ts) - 1)
        if warm >= 0:
            steady_delta = last["dropped"] - ts[warm]["dropped"]
            pct = (steady_delta / last["rendered"] * 100.0) if last["rendered"] else 0.0
            if steady_delta == 0:
                emit("PASS", "tablet_steady_state_drops", f"startup_dropped={ts[warm]['dropped']} final_dropped={last['dropped']} after_first_5_snapshots_delta=0")
            elif pct <= 2.0:
                emit("WARN", "tablet_steady_state_drops", f"delta={steady_delta} ({pct:.2f}%) after first 5 snapshots")
            else:
                emit("FAIL", "tablet_steady_state_drops", f"delta={steady_delta} ({pct:.2f}%) after first 5 snapshots")
        emit(
            "PASS",
            "tablet_counters",
            f"frames_received={last['received']} rendered={last['rendered']} dropped={last['dropped']} startup_dropped={ts[0]['dropped']}",
        )
        if summary:
            diff = abs(last["received"] - summary["frames_sent"])
            emit(
                "PASS" if diff <= max(30, summary["frames_sent"] * 0.02) else "WARN",
                "tablet_received_matches_host_sent",
                f"tablet_received={last['received']} host_frames_sent={summary['frames_sent']} diff={diff}",
            )
        avg_dec = statistics.mean(decode_avgs)
        max_dec = max(decode_maxs)
        emit(
            "PASS" if avg_dec <= 100.0 and max_dec <= 500.0 else "FAIL",
            "tablet_decode_latency",
            f"decode_avg_ms mean={avg_dec:.2f} min={min(decode_avgs):.2f} max={max(decode_avgs):.2f} decode_max_reported_ms={max_dec:.2f} thresholds avg<=100 max<=500",
        )
    else:
        emit("FAIL", "tablet_stats_present", "no 'tablet:' stats lines parsed from host log")
        emit("FAIL", "tablet_shown_fps_avg", "no tablet stats")
        emit("FAIL", "tablet_steady_state_drops", "no tablet stats")

    # Color markers in host log
    stream_colors = [line[6] for line in host["streaming_lines"]]
    stream_line_colors = [x["color"] for x in host["stream_lines"]]
    all_color_ok = (
        bool(host["streaming_lines"])
        and "summary" in host
        and st is not None
        and all(c == "bt709/tv" for c in stream_colors + stream_line_colors + ([host["summary"]["color"]] if "summary" in host else []))
        and st["color"] == "bt709/tv"
    )
    emit(
        "PASS" if all_color_ok else "FAIL",
        "host_color_markers",
        f"streaming={stream_colors[:2]} stream_lines={len(stream_line_colors)} all_bt709_tv={all(c=='bt709/tv' for c in stream_line_colors)} summary_color={host.get('summary',{}).get('color')} stream_start_color={st['color'] if st else None}",
    )

    # Logcat analysis
    lc = parse_logcat(read_text(rd / "logcat.txt"))
    blast_errors = [e for e in lc["errors"] if e[1] == "BLASTBufferQueue"]
    other_errors = [e for e in lc["errors"] if e[1] != "BLASTBufferQueue"]
    emit(
        "PASS" if not blast_errors else "WARN",
        "logcat_blastbufferqueue_errors",
        f"BLASTBufferQueue_E_lines={len(blast_errors)} sample={[(t, m[:100]) for _, t, m in blast_errors[:3]]}",
    )
    emit(
        "PASS" if not other_errors else "FAIL",
        "logcat_other_e_f_errors",
        f"non_BLASTBufferQueue_E/F_lines={len(other_errors)} sample={[(t, m[:90]) for _, t, m in other_errors[:5]]}",
    )
    emit(
        "PASS" if not lc["errors"] else "FAIL",
        "logcat_no_e_f_errors",
        f"E/F_lines={len(lc['errors'])} BLASTBufferQueue={len(blast_errors)} other={len(other_errors)} sample={[(t, m[:90]) for _, t, m in lc['errors'][:5]]}",
    )
    fatal_markers = sum(
        1
        for line in lc["lines"]
        if re.search(r"FATAL EXCEPTION|Fatal signal|Process: dev\.virtualtablet|VTMain fatal:", line)
    )
    emit(
        "PASS" if fatal_markers == 0 else "FAIL",
        "logcat_no_fatal_crash",
        f"fatal_marker_lines={fatal_markers}",
    )
    emit(
        "PASS",
        "logcat_harmless_warnings_counted",
        f"no_metrics_handle_warnings={lc['no_metrics_warn']} total_warning_lines={len(lc['warnings'])}",
    )
    decoder_started = sum(1 for line in lc["lines"] if "VTSession" in line and "decoder=c2.mtk.avc.decoder" in line)
    stream_started = sum(1 for line in lc["lines"] if "VTMain" in line and "stream started:" in line)
    apply_ok = re.findall(r"VTMain\s*:\s*applyRefreshRate: result=(already-current|requested)", "\n".join(lc["lines"]))
    apply_fail = re.findall(r"VTMain\s*:\s*applyRefreshRate: result=(failed|no-display|no-matching-mode|no-current-mode)", "\n".join(lc["lines"]))
    setfr_ok = re.findall(r"VTMain\s*:\s*setFrameRate: applied fps=(\d+)", "\n".join(lc["lines"]))
    setfr_fail = re.findall(r"VTMain\s*:\s*setFrameRate: (failed|skipped)", "\n".join(lc["lines"]))
    markers_ok = (
        decoder_started >= 1
        and stream_started >= 1
        and bool(apply_ok)
        and not apply_fail
        and bool(setfr_ok)
        and not setfr_fail
    )
    emit(
        "PASS" if markers_ok else "FAIL",
        "logcat_lifecycle_refresh_markers",
        f"decoder_lines={decoder_started} stream_started={stream_started} applyRefreshRate_ok={apply_ok[:3]} apply_fail={apply_fail[:3]} setFrameRate_ok={setfr_ok[:3]} setfr_fail={setfr_fail[:3]}",
    )
    lc_text = read_text(rd / "logcat.txt")
    color_meta_ok = (
        "color-standard = 1" in lc_text
        and "color-range = 2" in lc_text
        and "color-transfer = 3" in lc_text
        and "android._dataspace = 260" in lc_text
    )
    emit(
        "PASS" if color_meta_ok else "FAIL",
        "logcat_decoder_color_metadata",
        f"output_format_std1_range2_transfer3_dataspace260={color_meta_ok} color_metadata_lines={len(lc['color_lines'])}",
    )

    # Cleanup markers
    cleanup_ok = (
        host["cleanup_complete"] == 1
        and host["output_removed"] == 1
        and host["tunnel_removed"] == 1
        and host["state_removed"] == 1
        and host["enc_started"] == host["enc_stopped"]
        and host["capture_started"] == host["capture_stopped"]
    )
    emit(
        "PASS" if cleanup_ok else "FAIL",
        "host_cleanup_markers",
        f"cleanup_complete={host['cleanup_complete']} output_removed={host['output_removed']} tunnel_removed={host['tunnel_removed']} state_removed={host['state_removed']} encoder_started/stopped={host['enc_started']}/{host['enc_stopped']} capture={host['capture_started']}/{host['capture_stopped']}",
    )

    # Metrics report for the human report
    lines = []
    lines.append(f"host_log_lines={len(host_text.splitlines())} host_log_bytes={len(host_text)}")
    lines.append(f"logcat_lines={len(lc['lines'])} logcat_bytes={len(read_text(rd/'logcat.txt'))}")
    if summary:
        lines.append(
            "summary="
            + json.dumps(
                {
                    "frames_sent": summary["frames_sent"],
                    "duration_s": summary["duration_s"],
                    "send_fps": summary["send_fps"],
                    "send_mbps": summary["send_mbps"],
                    "capture_fps": summary["capture_fps"],
                    "capture_drops": summary["capture_drops"],
                    "capture_to_send_avg_ms": summary["capture_to_send_avg_ms"],
                    "capture_to_send_max_ms": summary["capture_to_send_max_ms"],
                    "keyframe_requests": summary.get("keyframe_requests"),
                    "color": summary["color"],
                }
            )
        )
    if intervals:
        lines.append(f"interval_count={len(intervals)}")
        for key in ["send_fps", "capture_fps", "send_mbps", "capture_to_send_avg_ms", "capture_to_send_max_ms"]:
            vals = [r[key] for r in intervals]
            lines.append(
                f"interval_{key}_min={min(vals):.3f} interval_{key}_avg={statistics.mean(vals):.3f} interval_{key}_max={max(vals):.3f}"
            )
    if ts:
        lines.append(
            f"tablet_shown_fps_avg={statistics.mean([t['shown_fps'] for t in ts]):.3f} "
            f"tablet_shown_fps_min={min(t['shown_fps'] for t in ts):.3f} max={max(t['shown_fps'] for t in ts):.3f}"
        )
        lines.append(
            f"tablet_decode_avg_mean={statistics.mean([t['decode_avg_ms'] for t in ts]):.3f} "
            f"tablet_decode_max_max={max(t['decode_max_ms'] for t in ts):.3f}"
        )
        lines.append(
            f"tablet_final_received={ts[-1]['received']} rendered={ts[-1]['rendered']} dropped={ts[-1]['dropped']} startup_dropped={ts[0]['dropped']}"
        )
    if neg:
        lines.append(
            f"negotiation_chosen={neg['chosen'][0]}x{neg['chosen'][1]}@{neg['chosen'][2]} reason={neg['reason']} origin={neg['origin']}"
        )
    lines.append(f"logcat_error_lines={len(lc['errors'])} harmless_no_metrics_warnings={lc['no_metrics_warn']}")
    lines.append(f"host_error_lines={len(host['error_lines'])}")
    (rd / "metrics.txt").write_text("\n".join(lines) + "\n")


def safety_snapshots(rd, expect_output_absent=True):
    before_mon = read_json(rd / "monitors-before.json")
    after_mon = read_json(rd / "monitors-after.json")
    if before_mon is not None and after_mon is not None:
        def key(m):
            return (
                m.get("width"),
                m.get("height"),
                round(float(m.get("refreshRate", 0)), 3),
                round(float(m.get("scale", 0)), 3),
                m.get("transform"),
                m.get("x"),
                m.get("y"),
            )

        b = {m["name"]: key(m) for m in before_mon if m.get("name")}
        a = {m["name"]: key(m) for m in after_mon if m.get("name")}
        preserved = all(n in a and a[n] == b[n] for n in b)
        extras = sorted(set(a) - set(b))
        missing = sorted(set(b) - set(a))
        emit(
            "PASS" if preserved and not extras and not missing else "FAIL",
            "safety_monitors_preserved",
            f"before={len(b)} after={len(a)} preexisting_unchanged={preserved} missing={missing} new_remaining={extras}",
        )
        protected = [n for n in b if n in ("DP-2", "DP-3", "DP-5")]
        emit(
            "PASS" if protected and all(n in a and a[n] == b[n] for n in protected) else "WARN",
            "safety_protected_outputs",
            f"protected={protected} unchanged={all(n in a and a[n] == b[n] for n in protected) if protected else False}",
        )
    else:
        emit("FAIL", "safety_monitors_preserved", "monitors-before.json or monitors-after.json missing/invalid JSON")
    rb = read_text(rd / "reverse-before.txt").splitlines()
    ra = read_text(rd / "reverse-after.txt").splitlines()
    rb_clean = [l.strip() for l in rb if l.strip()]
    ra_clean = [l.strip() for l in ra if l.strip()]
    preserved = all(line in ra_clean for line in rb_clean)
    extras = [line for line in ra_clean if line not in rb_clean]
    emit(
        "PASS" if preserved and not extras else "FAIL",
        "safety_reverse_mappings_preserved",
        f"before={rb_clean} after={ra_clean} preexisting_preserved={preserved} new_remaining={extras}",
    )
    protected_b = [l for l in rb_clean if "tcp:27100" in l]
    protected_a = [l for l in ra_clean if "tcp:27100" in l]
    emit(
        "PASS" if bool(protected_b) and protected_b == protected_a else "WARN",
        "safety_protected_mapping_27100",
        f"before={protected_b} after={protected_a} byte_identical={protected_b == protected_a and bool(protected_b)}",
    )
    for name in ["processes-before.txt", "processes-after.txt"]:
        pass
    after_procs = [
        l for l in read_text(rd / "processes-after.txt").splitlines() if l.strip()
    ]
    emit(
        "PASS" if not after_procs else "FAIL",
        "safety_no_orphan_processes",
        f"remaining_relevant_processes={len(after_procs)} sample={after_procs[:4]}",
    )


def analyze_visual(run_dir, ppm_path, raw_rgb_path, width, height):
    try:
        ppm = Path(ppm_path).read_bytes()
        raw = Path(raw_rgb_path).read_bytes()
    except OSError as e:
        emit("WARN", "visual_comparison", f"missing capture/screenshot artifact: {e}")
        return
    # Parse P6
    parts = ppm.split(b"\n", 3)
    if len(parts) < 4 or parts[0] != b"P6":
        emit("WARN", "visual_comparison", "capture is not a P6 PPM")
        return
    pw, ph = map(int, parts[1].split())
    pdata = parts[3]
    if (pw, ph) != (width, height) or len(raw) != width * height * 3:
        emit(
            "WARN",
            "visual_comparison",
            f"size mismatch ppm={pw}x{ph} raw_bytes={len(raw)} expected={width}x{height}x3",
        )
        return

    def pat(data, x, y):
        i = (y * width + x) * 3
        return tuple(data[i : i + 3])

    # SMPTE bars: 7 top bars centered at y=0.25h; bottom row at y=0.72h.
    samples = []
    for yf in (0.25, 0.72):
        for i in range(7):
            x = int(width * (i + 0.5) / 7.0)
            y = int(height * yf)
            samples.append((x, y, f"y{yf:.2f}_bar{i}"))
    diffs = []
    worst = None
    for x, y, name in samples:
        hp = pat(pdata, x, y)
        tp = pat(raw, x, y)
        d = max(abs(hp[c] - tp[c]) for c in range(3))
        diffs.append(d)
        if worst is None or d > worst[0]:
            worst = (d, name, x, y, hp, tp)
    avg = sum(diffs) / len(diffs)
    lines = [
        f"visual_samples={len(samples)} mean_max_channel_diff={avg:.1f} worst_diff={worst[0]} worst={worst[1]}@({worst[2]},{worst[3]}) host_rgb={worst[4]} tablet_rgb={worst[5]}"
    ]
    # Check gross failures (swapped channels/range collapse): require mean diff <= 40
    ok = avg <= 40.0 and worst[0] <= 100
    (Path(run_dir) / "visual-metrics.txt").write_text("\n".join(lines) + "\n")
    emit(
        "PASS" if ok else "FAIL",
        "visual_comparison",
        lines[0],
    )


def analyze_color_logs(run_dir):
    rd = Path(run_dir)
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    ok = (
        "streaming_lines" in host
        and bool(host["streaming_lines"])
        and st_color_ok(host)
        and host.get("summary", {}).get("color") == "bt709/tv"
        and not host["error_lines"]
    )
    emit(
        "PASS" if ok else "FAIL",
        "color_host_markers",
        f"streaming_colors={[x[6] for x in host['streaming_lines']]} stream_line_colors={[x['color'] for x in host['stream_lines'][:3]]} summary_color={host.get('summary',{}).get('color')} stream_start_colors={[s['color'] for s in host['stream_starts']]} errors={len(host['error_lines'])}",
    )
    lc_text = read_text(rd / "logcat.txt")
    lc = parse_logcat(lc_text)
    blast = [e for e in lc["errors"] if e[1] == "BLASTBufferQueue"]
    other = [e for e in lc["errors"] if e[1] != "BLASTBufferQueue"]
    emit(
        "PASS" if not blast else "WARN",
        "color_logcat_blastbufferqueue_errors",
        f"BLASTBufferQueue_E_lines={len(blast)} sample={[(t, m[:80]) for _, t, m in blast[:3]]}",
    )
    emit(
        "PASS" if not other else "FAIL",
        "color_logcat_errors",
        f"non_BLASTBufferQueue_E/F_lines={len(other)} sample={[(t, m[:80]) for _, t, m in other[:3]]}",
    )
    color_meta_ok = (
        "color-standard = 1" in lc_text
        and "color-range = 2" in lc_text
        and "color-transfer = 3" in lc_text
        and "android._dataspace = 260" in lc_text
    )
    decoder_lines = [l for l in lc["lines"] if "VTSession" in l and "decoder=" in l]
    emit(
        "PASS" if color_meta_ok and decoder_lines else "FAIL",
        "color_decoder_metadata",
        f"output_std1_range2_transfer3_dataspace260={color_meta_ok} decoder_lines={decoder_lines[:1]}",
    )


def st_color_ok(host):
    return all(
        st["color"] == "bt709/tv" for st in host["stream_starts"]
    ) and all(line[6] == "bt709/tv" for line in host["streaming_lines"])


def analyze_color_static(run_dir):
    # Verify static chart stream ran without stall/crash (logcat/host checks reused).
    host_text = read_text(Path(run_dir) / "host.log")
    host = parse_host_log(host_text)
    ts = host["tablet_stats"]
    # --once ends server-side cleanly without a client "tablet disconnected" line.
    ok = bool(ts) and "summary" in host and host["cleanup_complete"] == 1 and not host["error_lines"]
    emit(
        "PASS" if ok else "FAIL",
        "static_chart_stream",
        f"tablet_stats_lines={len(ts)} disconnected={host['disconnected']} summary={'yes' if 'summary' in host else 'no'} cleanup_complete={host['cleanup_complete']} host_errors={len(host['error_lines'])} last_shown_fps={ts[-1]['shown_fps'] if ts else None}",
    )


def analyze_package(run_dir, dist_dir, expected_version, host_hash, apk_hash):
    rd = Path(run_dir)
    dd = Path(dist_dir)
    files = sorted(str(p.relative_to(dd)) for p in dd.rglob("*") if p.is_file())
    (rd / "dist-listing.txt").write_text("\n".join(files) + "\n")
    need = [
        "vt-host",
        "virtualtablet.apk",
        "README.md",
        "protocol/README.md",
        "scripts/setup-host.sh",
        "manifest.txt",
        "SHA256SUMS",
    ]
    missing = [f for f in need if f not in files]
    emit("PASS" if not missing else "FAIL", "package_required_files", f"files={len(files)} missing={missing}")
    vt_host = dd / "vt-host"
    emit(
        "PASS" if vt_host.is_file() and os.access(vt_host, os.X_OK) else "FAIL",
        "package_host_executable",
        f"vt-host executable={vt_host.is_file() and os.access(vt_host, os.X_OK)}",
    )
    dist_host_hash = ""
    dist_apk_hash = ""
    if vt_host.is_file():
        import hashlib

        dist_host_hash = hashlib.sha256(vt_host.read_bytes()).hexdigest()
    apk = dd / "virtualtablet.apk"
    if apk.is_file():
        import hashlib

        dist_apk_hash = hashlib.sha256(apk.read_bytes()).hexdigest()
    emit(
        "PASS" if dist_apk_hash == apk_hash else "WARN",
        "package_apk_matches_local_build",
        f"dist_apk_sha256={dist_apk_hash} local_apk_sha256={apk_hash} identical={dist_apk_hash == apk_hash}",
    )
    emit(
        "PASS" if dist_host_hash == host_hash else "WARN",
        "package_host_matches_local_build",
        f"dist_host_sha256={dist_host_hash} local_host_sha256={host_hash} identical={dist_host_hash == host_hash}",
    )
    # Verify SHA256SUMS
    sums = dd / "SHA256SUMS"
    sums_ok = False
    sums_detail = "missing"
    if sums.is_file():
        bad = []
        listed = set()
        for line in sums.read_text().splitlines():
            if not line.strip():
                continue
            parts = line.split("  ", 1)
            if len(parts) != 2:
                bad.append(line)
                continue
            digest, rel = parts
            listed.add(rel.lstrip("./"))
            fp = dd / rel
            if not fp.is_file():
                bad.append(f"missing:{rel}")
                continue
            import hashlib

            actual = hashlib.sha256(fp.read_bytes()).hexdigest()
            if actual != digest:
                bad.append(f"mismatch:{rel}")
        expected_files = set(files) - {"SHA256SUMS"}
        unlisted = sorted(expected_files - listed)
        sums_ok = not bad and not unlisted
        sums_detail = f"checked={len(listed)} bad={bad[:3]} unlisted={unlisted[:3]}"
    emit("PASS" if sums_ok else "FAIL", "package_checksums_verify", sums_detail)
    manifest_txt = read_text(dd / "manifest.txt")
    version_ok = f"version={expected_version}" in manifest_txt
    emit(
        "PASS" if version_ok else "FAIL",
        "package_manifest_version",
        f"expected={expected_version} manifest={manifest_txt.strip().replace(chr(10), '; ')}",
    )
    # Cleanliness
    forbidden_names = {
        ".git",
        "target",
        ".gradle",
        "build",
        "state.json",
        "host.lock",
        ".env",
    }
    forbidden = []
    secret_hits = []
    for p in dd.rglob("*"):
        rel = str(p.relative_to(dd))
        if p.name in forbidden_names or p.suffix in (".log", ".h264", ".key", ".pem") or "token" in p.name.lower() or "secret" in p.name.lower():
            forbidden.append(rel)
        if p.is_file() and p.name not in ("vt-host", "virtualtablet.apk", "SHA256SUMS"):
            try:
                t = p.read_text(errors="ignore")
            except Exception:
                continue
            if re.search(r"(?i)(password|api_key|secret_key|token=)[^\s]{8,}", t):
                secret_hits.append(rel)
    emit(
        "PASS" if not forbidden and not secret_hits else "FAIL",
        "package_cleanliness",
        f"forbidden_files={forbidden[:5]} secret_hits={secret_hits[:5]}",
    )
    # README/doc completeness scan
    readme = read_text(dd / "README.md")
    prot = read_text(dd / "protocol/README.md")
    sections = {
        "clean_checkout": bool(re.search(r"clean[- ]checkout", readme, re.I)),
        "setup_host": "setup-host.sh" in readme,
        "run": "vt-host start" in readme,
        "status": "vt-host status" in readme,
        "stop": "vt-host stop" in readme,
        "troubleshooting": "Troubleshooting" in readme,
        "tablet_reboot": "reboot" in readme.lower(),
        "rotation": "rotation" in readme.lower() and "landscape-only" in readme.lower(),
        "adb_replug": "unplug" in readme.lower() and "tunnel restored" in readme.lower(),
        "negotiation": "--mode" in readme and "native" in readme.lower(),
        "stats_file": "--stats-file" in readme,
        "packaging": "package.sh" in readme,
        "protocol_device_fields": all(
            k in prot for k in ["display_mode_width", "display_mode_height", "supported_refresh_rates", "preferred_refresh_rate"]
        ),
    }
    missing_sections = [k for k, v in sections.items() if not v]
    emit(
        "PASS" if not missing_sections else "FAIL",
        "package_docs_complete",
        f"missing={missing_sections} version_expected={expected_version}",
    )


def analyze_safety(run_dir):
    rd = Path(run_dir)
    safety_snapshots(rd, expect_output_absent=True)
    exists_marker = rd / "state-after-exists.txt"
    if exists_marker.exists():
        exists = read_text(exists_marker).strip()
        emit(
            "PASS" if exists == "no" else "FAIL",
            "state_removed_after_cleanup",
            f"state.json_exists_after={exists}",
        )
    else:
        emit("WARN", "state_removed_after_cleanup", "state-after existence marker missing")
    status_txt = read_text(rd / "status-after.txt")
    status_rc = read_text(rd / "status-after.rc").strip()
    status_ok = status_rc == "3" and "status: stopped" in status_txt
    emit(
        "PASS" if status_ok else "FAIL",
        "status_stopped_after",
        f"exit={status_rc} line={status_txt.strip()[:180]}",
    )


def analyze_rotation(run_dir, readme_path):
    rd = Path(run_dir)
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    lc = parse_logcat(read_text(rd / "logcat.txt"))
    readme = read_text(readme_path)
    low = readme.lower()
    contract = (
        "rotation" in low
        and ("portrait rotation is not supported" in low or "portrait rotation is a documented limitation" in low or "landscape-only" in low)
        and ("landscape" in low and "sensorlandscape" in low)
    )
    emit(
        "PASS" if contract else "FAIL",
        "rotation_contract_documented",
        "README documents landscape-only limitation" if contract else "README landscape-only limitation text missing",
    )
    lifecycle_lines = [
        l for l in lc["lines"] if "VTMain" in l and ("lifecycle:" in l or "surfaceChanged:" in l or "surfaceCreated:" in l or "surfaceDestroyed:" in l)
    ]
    markers = [l for l in lifecycle_lines if "surfaceChanged:" in l]
    emit(
        "PASS" if lifecycle_lines else "FAIL",
        "rotation_surface_lifecycle_logs",
        f"lifecycle_lines={len(lifecycle_lines)} surfaceChanged_lines={len(markers)} sample={lifecycle_lines[:2]}",
    )
    emit(
        "PASS" if not lc["errors"] and not host["error_lines"] else "FAIL",
        "rotation_no_fatal_errors",
        f"logcat_E/F={len(lc['errors'])} host_errors={len(host['error_lines'])}",
    )
    # Landscape-only contract: same session continues or app restarts into landscape;
    # no crash/black screen; host either streams continuously or reconnects cleanly.
    sessions = len(host["stream_starts"])
    disconnect = host["disconnected"]
    resumed = bool(host["stream_lines"])
    ok_stream = sessions >= 1 and resumed and ("summary" in host) and host["cleanup_complete"] == 1
    emit(
        "PASS" if ok_stream else "FAIL",
        "rotation_stream_survived",
        f"sessions={sessions} disconnected_events={disconnect} stream_lines={len(host['stream_lines'])} summary={'yes' if 'summary' in host else 'no'} cleanup_complete={host['cleanup_complete']}",
    )
    mode_lines = [l for l in lc["lines"] if "display_mode=" in l or "surfaceChanged:" in l]
    emit(
        "PASS",
        "rotation_observed_modes",
        f"device_or_surface_lines={len(mode_lines)} sample={mode_lines[:3]}",
    )


def analyze_background(run_dir):
    rd = Path(run_dir)
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    lc = parse_logcat(read_text(rd / "logcat.txt"))
    starts = len(host["stream_starts"])
    disconnects = host["disconnected"]
    enc_bal = host["enc_started"] == host["enc_stopped"] and host["enc_started"] >= 1
    no_recreate = host["output_recreated"] == 0 and host_text.count("mode: recreating virtual output") == 0
    emit(
        "PASS" if not lc["errors"] and not host["error_lines"] else "FAIL",
        "background_no_fatal_errors",
        f"logcat_E/F={len(lc['errors'])} host_errors={len(host['error_lines'])} sample={lc['errors'][:3]}",
    )
    pause_lines = [l for l in lc["lines"] if "VTMain" in l and "lifecycle: onPause" in l]
    stop_lines = [l for l in lc["lines"] if "VTMain" in l and "lifecycle: onStop" in l]
    start_lines = [l for l in lc["lines"] if "VTMain" in l and "lifecycle: onStart" in l]
    resume_lines = [l for l in lc["lines"] if "VTMain" in l and "lifecycle: onResume" in l]
    emit(
        "PASS" if len(pause_lines) >= 1 and len(stop_lines) >= 1 and len(start_lines) >= 1 and len(resume_lines) >= 1 else "FAIL",
        "background_lifecycle_markers",
        f"onPause={len(pause_lines)} onStop={len(stop_lines)} onStart={len(start_lines)} onResume={len(resume_lines)}",
    )
    emit(
        "PASS" if disconnects >= 2 and starts >= 3 else "FAIL",
        "background_host_sessions",
        f"stream_starts={starts} tablet_disconnected={disconnects} expected_sessions>=3 (initial + 2 foreground cycles + sleep recovery if applicable)",
    )
    emit(
        "PASS" if enc_bal and no_recreate else "FAIL",
        "background_encoder_teardown_output_preserved",
        f"encoder_started/stopped={host['enc_started']}/{host['enc_stopped']} capture={host['capture_started']}/{host['capture_stopped']} output_recreated={host['output_recreated']} recreate_lines={host_text.count('mode: recreating virtual output')}",
    )
    decoder_lines = [l for l in lc["lines"] if "VTSession" in l and "decoder=" in l]
    started_lines = [l for l in lc["lines"] if "VTMain" in l and "stream started:" in l]
    emit(
        "PASS" if len(decoder_lines) >= 2 and len(started_lines) >= 2 else "FAIL",
        "background_decoder_recreated",
        f"decoder_lines={len(decoder_lines)} stream_started_lines={len(started_lines)}",
    )
    cleanup_ok = host["cleanup_complete"] == 1 and host["output_removed"] == 1 and host["tunnel_removed"] == 1
    emit(
        "PASS" if cleanup_ok else "FAIL",
        "background_cleanup",
        f"cleanup_complete={host['cleanup_complete']} output_removed={host['output_removed']} tunnel_removed={host['tunnel_removed']} state_removed={host['state_removed']}",
    )


def analyze_adb_replug(run_dir, mode):
    rd = Path(run_dir)
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    lc = parse_logcat(read_text(rd / "logcat.txt")) if (rd / "logcat.txt").exists() else {"errors": [], "lines": []}
    lost = host_text.count("device lost:")
    returned = host_text.count("device returned:")
    restored = host_text.count("tunnel restored:")
    relaunched = host_text.count("app relaunched:")
    starts = len(host["stream_starts"])
    ok_contract = lost >= 1 and returned >= 1 and restored >= 1
    if mode == "real":
        ok_contract = ok_contract and relaunched >= 1 and starts >= 2
    emit(
        "PASS" if ok_contract else "FAIL",
        "adb_replug_contract_events",
        f"mode={mode} device_lost={lost} device_returned={returned} tunnel_restored={restored} app_relaunched={relaunched} stream_starts={starts}",
    )
    emit(
        "PASS" if not host["error_lines"] and not lc["errors"] else "FAIL",
        "adb_replug_no_errors",
        f"host_errors={len(host['error_lines'])} logcat_E/F={len(lc['errors'])} host_sample={host['error_lines'][:2]}",
    )
    if mode == "real":
        fps_ok = False
        if host["tablet_stats"]:
            shown = [t["shown_fps"] for t in host["tablet_stats"]]
            fps_ok = 58.0 <= statistics.mean(shown) <= 62.0
        emit(
            "PASS" if fps_ok else "FAIL",
            "adb_replug_post_resume_fps",
            f"tablet_shown_fps_avg={statistics.mean([t['shown_fps'] for t in host['tablet_stats']]):.2f}" if host["tablet_stats"] else "no tablet stats",
        )
    # test-pattern source (fake-adb simulation) never creates a Hyprland output.
    output_created = bool(re.search(r"^output created: ", host_text, re.M))
    cleanup_ok = host["cleanup_complete"] == 1 and (
        host["output_removed"] == 1 or not output_created
    )
    if mode == "real":
        cleanup_ok = cleanup_ok and host["tunnel_removed"] == 1 and host["state_removed"] == 1
    emit(
        "PASS" if cleanup_ok else "FAIL",
        "adb_replug_cleanup",
        f"cleanup_complete={host['cleanup_complete']} output_removed={host['output_removed']} tunnel_removed={host['tunnel_removed']} state_removed={host['state_removed']}",
    )


def analyze_host_restart(run_dir):
    rd = Path(run_dir)
    issues = []
    details = []
    for name in ["host1.log", "host2.log", "host3.log", "host4.log", "host5.log"]:
        p = rd / name
        if not p.exists():
            issues.append(f"missing {name}")
            continue
        h = parse_host_log(read_text(p))
        details.append(f"{name}:starts={len(h['stream_starts'])} cleanup={h['cleanup_complete']} errors={len(h['error_lines'])}")
        if h["error_lines"]:
            issues.append(f"{name} error lines {h['error_lines'][:1]}")
    h2 = parse_host_log(read_text(rd / "host2.log"))
    h2_text = read_text(rd / "host2.log")
    stale_ok = (
        "stale state:" in h2_text
        and "stale cleanup: removing output" in h2_text
        and "stale cleanup: removing tunnel" in h2_text
        and len(h2["stream_starts"]) == 1
    )
    emit(
        "PASS" if stale_ok else "FAIL",
        "host_restart_stale_recovery",
        f"stale_log={('stale state:' in h2_text)} old_output_removed={('stale cleanup: removing output' in h2_text)} old_tunnel_removed={('stale cleanup: removing tunnel' in h2_text)} new_session_started={len(h2['stream_starts'])==1}",
    )
    stale_status = read_text(rd / "status-stale.txt")
    stale_rc = read_text(rd / "status-stale.rc").strip()
    emit(
        "PASS" if stale_rc == "3" and "status: stale" in stale_status and "stale=yes" in stale_status else "FAIL",
        "host_restart_stale_status",
        f"exit={stale_rc} line={stale_status.strip()[:180]}",
    )
    stop_txt = read_text(rd / "stop-stale.txt")
    stop_rc = read_text(rd / "stop-stale.rc").strip()
    emit(
        "PASS" if stop_rc == "0" and "stop: stale state" in stop_txt else "FAIL",
        "host_restart_stop_stale",
        f"exit={stop_rc} line={stop_txt.strip()[:180]}",
    )
    lc = parse_logcat(read_text(rd / "logcat.txt"))
    emit(
        "PASS" if not lc["errors"] and not issues else "FAIL",
        "host_restart_no_errors",
        f"logcat_E/F={len(lc['errors'])} host_issues={issues} {details}",
    )
    # Encoder kill-9 orphan check snapshot
    orphans = [l for l in read_text(rd / "processes-after-kill.txt").splitlines() if l.strip()]
    emit(
        "PASS" if not orphans else "WARN",
        "host_restart_kill9_encoder_exit",
        f"remaining_relevant_processes_after_kill9={len(orphans)} sample={orphans[:3]}",
    )


def main():
    if len(sys.argv) < 2:
        print("usage: m3_analyze.py <soak|safety|rotation|background|adb-replug|host-restart|visual|color-logs|color-static|package> ...", file=sys.stderr)
        return 2
    cmd = sys.argv[1]
    if cmd == "soak":
        analyze_soak(sys.argv[2], int(sys.argv[3]), int(sys.argv[4]))
    elif cmd == "safety":
        analyze_safety(sys.argv[2])
    elif cmd == "rotation":
        analyze_rotation(sys.argv[2], sys.argv[3])
    elif cmd == "background":
        analyze_background(sys.argv[2])
    elif cmd == "adb-replug":
        analyze_adb_replug(sys.argv[2], sys.argv[3])
    elif cmd == "host-restart":
        analyze_host_restart(sys.argv[2])
    elif cmd == "visual":
        analyze_visual(sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5]), int(sys.argv[6]))
    elif cmd == "color-logs":
        analyze_color_logs(sys.argv[2])
    elif cmd == "color-static":
        analyze_color_static(sys.argv[2])
    elif cmd == "package":
        analyze_package(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6])
    else:
        print(f"unknown analyzer: {cmd}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Analyzer for the 30-minute latency soak (frozen latency-rc1 / 0.4.0-m4).

Reads a run directory produced by scripts/verify/latency_soak.sh and emits:
  - checks.tsv   (PASS/WARN/FAIL TSV, appended after preflight/runtime checks)
  - metrics.json (raw parsed metrics for the report)
  - summary.txt  (human-readable summary)

Exit status: 0 if no FAIL checks, 1 otherwise.
"""

import json
import os
import re
import statistics
import sys
from pathlib import Path

FRAME_RE = re.compile(
    r"^stream: ([0-9.]+) fps, ([0-9.]+) Mbps, (\d+) frames total, "
    r"(\d+) keyframe request\(s\), send_fps=([0-9.]+) send_mbps=([0-9.]+) "
    r"capture_fps=([0-9.]+) capture_drops=(\d+) capture_drops_interval=(\d+) "
    r"capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+) "
    r"capture_ms_avg=([0-9.]+) capture_ms_max=([0-9.]+) "
    r"encode_ms_avg=([0-9.]+) encode_ms_max=([0-9.]+) "
    r"send_ms_avg=([0-9.]+) send_ms_max=([0-9.]+) color=(\S+)"
)

SUMMARY_RE = re.compile(
    r"^stream summary: (\d+) frames, ([0-9.]+) MB sent, ([0-9.]+) s, "
    r"([0-9.]+) fps average, send_fps=([0-9.]+) send_mbps=([0-9.]+) "
    r"capture_fps=([0-9.]+) capture_drops=(\d+) "
    r"capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+) "
    r"capture_ms_avg=([0-9.]+) capture_ms_max=([0-9.]+) "
    r"encode_ms_avg=([0-9.]+) encode_ms_max=([0-9.]+) "
    r"send_ms_avg=([0-9.]+) send_ms_max=([0-9.]+) color=(\S+)"
)

TABLET_RE = re.compile(
    r"^tablet: ([0-9.]+) fps shown \| decode ([0-9.]+) ms avg / "
    r"([0-9.]+) ms max \| frames in (\d+) rendered (\d+) dropped (\d+) \| (\S+)"
)

STREAM_START_RE = re.compile(
    r"^stream_start: session=(\S+) (\d+)x(\d+)@(\d+) codec=(\S+) profile=(\S+) "
    r"bitrate=(\d+) gop_frames=(\d+) color=(\S+) source=(\S+)"
)

NEGOTIATION_RE = re.compile(
    r"^negotiation: .*chosen=(\d+)x(\d+)@(\d+) .*reason=(\S+) origin=(\S+)"
)

# `logcat -v threadtime` format: MM-DD HH:MM:SS.mmm PID TID L TAG: msg
LOGCAT_THREADTIME_RE = re.compile(
    r"^(\d\d-\d\d)\s+(\d\d:\d\d:\d\d\.\d+)\s+\d+\s+\d+\s+([VDIWEF])\s+"
    r"([^:]+?)\s*:\s?(.*)$"
)
# Alternate brief-ish format seen in some earlier captures: L/TAG( PID): msg
LOGCAT_SLASH_RE = re.compile(
    r"^(\d\d-\d\d)\s+(\d\d:\d\d:\d\d\.\d+)\s+([VDIWEF])/([A-Za-z0-9_.-]+)\s*"
    r"\(\s*\d+\):\s?(.*)$"
)


def read_text(path):
    try:
        return Path(path).read_text(errors="replace")
    except FileNotFoundError:
        return ""


def read_json(path):
    try:
        return json.loads(Path(path).read_text())
    except Exception:
        return None


def mean(vals):
    return statistics.mean(vals) if vals else 0.0


def longest_run_true(flags):
    best = cur = 0
    for f in flags:
        cur = cur + 1 if f else 0
        best = max(best, cur)
    return best


def parse_host_log(text):
    h = {
        "lines": text.splitlines(),
        "stream_intervals": [],
        "summary": None,
        "tablet_stats": [],
        "stream_starts": [],
        "streaming_lines": [],
        "error_lines": [],
        "cleanup_complete": text.count("cleanup complete"),
        "output_created": len(re.findall(r"^output created:", text, re.M)),
        "output_recreated": len(re.findall(r"^output recreated:", text, re.M)),
        "output_removed": len(re.findall(r"^cleanup: removing output ", text, re.M)),
        "tunnel_removed": len(re.findall(r"^cleanup: removing tunnel ", text, re.M)),
        "state_removed": len(re.findall(r"^cleanup: removing state ", text, re.M)),
        "enc_started": len(re.findall(r"^encoder: started", text, re.M)),
        "enc_stopped": len(re.findall(r"^encoder: stopped", text, re.M)),
        "capture_started": len(re.findall(r"^capture: started", text, re.M)),
        "capture_stopped": len(re.findall(r"^capture: stopped", text, re.M)),
        "started_streaming": len(re.findall(r"^started streaming to tablet", text, re.M)),
        "duration_limit": re.findall(
            r"^session duration limit reached: wall_clock=(\d+) s", text, re.M
        ),
        "negotiation": None,
        "verbose_lines": len(re.findall(r"^frame: index=", text, re.M)),
        "disconnected": len(re.findall(r"disconnected", text)),
    }
    for line in h["lines"]:
        m = FRAME_RE.match(line)
        if m:
            h["stream_intervals"].append(
                {
                    "fps": float(m.group(1)),
                    "mbps": float(m.group(2)),
                    "frames_total": int(m.group(3)),
                    "keyframe_requests": int(m.group(4)),
                    "send_fps": float(m.group(5)),
                    "send_mbps": float(m.group(6)),
                    "capture_fps": float(m.group(7)),
                    "capture_drops": int(m.group(8)),
                    "capture_drops_interval": int(m.group(9)),
                    "capture_to_send_avg_ms": float(m.group(10)),
                    "capture_to_send_max_ms": float(m.group(11)),
                    "capture_ms_avg": float(m.group(12)),
                    "capture_ms_max": float(m.group(13)),
                    "encode_ms_avg": float(m.group(14)),
                    "encode_ms_max": float(m.group(15)),
                    "send_ms_avg": float(m.group(16)),
                    "send_ms_max": float(m.group(17)),
                    "color": m.group(18),
                }
            )
            continue
        m = SUMMARY_RE.match(line)
        if m:
            h["summary"] = {
                "frames_sent": int(m.group(1)),
                "mb_sent": float(m.group(2)),
                "duration_s": float(m.group(3)),
                "fps_avg": float(m.group(4)),
                "send_fps": float(m.group(5)),
                "send_mbps": float(m.group(6)),
                "capture_fps": float(m.group(7)),
                "capture_drops": int(m.group(8)),
                "capture_to_send_avg_ms": float(m.group(9)),
                "capture_to_send_max_ms": float(m.group(10)),
                "capture_ms_avg": float(m.group(11)),
                "capture_ms_max": float(m.group(12)),
                "encode_ms_avg": float(m.group(13)),
                "encode_ms_max": float(m.group(14)),
                "send_ms_avg": float(m.group(15)),
                "send_ms_max": float(m.group(16)),
                "color": m.group(17),
            }
            continue
        m = TABLET_RE.match(line)
        if m:
            h["tablet_stats"].append(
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
            continue
        m = STREAM_START_RE.match(line)
        if m:
            h["stream_starts"].append(
                {
                    "session": m.group(1),
                    "width": int(m.group(2)),
                    "height": int(m.group(3)),
                    "fps": int(m.group(4)),
                    "codec": m.group(5),
                    "profile": m.group(6),
                    "bitrate": int(m.group(7)),
                    "gop_frames": int(m.group(8)),
                    "color": m.group(9),
                    "source": m.group(10),
                }
            )
            continue
        m = NEGOTIATION_RE.match(line)
        if m and h["negotiation"] is None:
            h["negotiation"] = {
                "chosen": (int(m.group(1)), int(m.group(2)), int(m.group(3))),
                "reason": m.group(4),
                "origin": m.group(5),
            }
            continue
        if line.startswith("streaming "):
            h["streaming_lines"].append(line)
        if re.search(r"(?i)\b(panicked|error|failed|fatal)\b", line):
            h["error_lines"].append(line)
    return h


def parse_logcat(text):
    out = {
        "lines": text.splitlines(),
        "headers": [],
        "errors": [],  # (timestamp, tag, level, message)
        "warnings": [],
        "no_metrics_warn": 0,
    }
    for line in out["lines"]:
        m = LOGCAT_THREADTIME_RE.match(line) or LOGCAT_SLASH_RE.match(line)
        if not m:
            continue
        ts = f"{m.group(1)} {m.group(2)}"
        level = m.group(3)
        tag = m.group(4)
        msg = m.group(5)
        out["headers"].append((ts, level, tag, msg))
        if level in ("E", "F"):
            out["errors"].append((ts, tag, level, msg))
        elif level == "W":
            out["warnings"].append((ts, tag, msg))
            if "no metrics handle found" in msg:
                out["no_metrics_warn"] += 1
    return out


def parse_stats_file(path):
    info = {
        "exists": Path(path).exists(),
        "mode": None,
        "records": [],
        "bad_lines": 0,
        "has_token": False,
        "type_counts": {},
        "last_type": None,
        "has_secret": False,
    }
    if not info["exists"]:
        return info
    info["mode"] = oct(os.stat(path).st_mode & 0o777)
    raw = Path(path).read_text(errors="replace")
    if re.search(r"\btoken\b", raw, re.I):
        info["has_token"] = True
    if re.search(r"\b[0-9a-fA-F]{32,}\b", raw):
        info["has_secret"] = True
    for line in raw.splitlines():
        if not line.strip():
            continue
        try:
            rec = json.loads(line)
        except Exception:
            info["bad_lines"] += 1
            continue
        info["records"].append(rec)
        t = rec.get("type", "?")
        info["type_counts"][t] = info["type_counts"].get(t, 0) + 1
        info["last_type"] = t
    return info


def main():
    if len(sys.argv) < 3:
        print("usage: latency_analyze.py RUN_DIR EXPECTED_SECONDS", file=sys.stderr)
        return 2
    rd = Path(sys.argv[1])
    expected = int(sys.argv[2])
    host_text = read_text(rd / "host.log")
    host = parse_host_log(host_text)
    lc = parse_logcat(read_text(rd / "logcat.txt"))
    stats = parse_stats_file(rd / "host-stats.jsonl")

    checks = []
    metrics = {}
    metrics["expected_seconds"] = expected

    # Include shell-recorded preflight/runtime checks first.
    for name in ("preflight-checks.tsv", "runtime-checks.tsv"):
        p = rd / name
        if p.exists():
            for line in p.read_text(errors="replace").splitlines():
                parts = line.split("\t", 2)
                if len(parts) == 3:
                    checks.append((parts[0], parts[1], parts[2]))

    def add(level, name, detail):
        checks.append((level, name, detail))

    # ---- base / session -------------------------------------------------
    add(
        "PASS" if not host["error_lines"] else "FAIL",
        "host_log_no_errors",
        f"error_like_lines={len(host['error_lines'])} sample={host['error_lines'][:3]}",
    )
    add(
        "PASS" if host["verbose_lines"] == 0 else "FAIL",
        "host_log_concise_default",
        f"host_log_lines={len(host['lines'])} host_log_bytes={len(host_text)} verbose_lines={host['verbose_lines']}",
    )
    summary = host["summary"]
    one_session = (
        len(host["stream_starts"]) == 1
        and host["started_streaming"] == 1
        and summary is not None
        and host["output_created"] == 1
        and host["output_recreated"] == 0
    )
    add(
        "PASS" if one_session else "FAIL",
        "soak_single_session",
        f"stream_starts={len(host['stream_starts'])} started_streaming={host['started_streaming']} "
        f"summary={'yes' if summary else 'no'} output_created={host['output_created']} "
        f"output_recreated={host['output_recreated']} disconnected={host['disconnected']}",
    )

    # ---- duration -------------------------------------------------------
    dur_lo = expected - max(2, expected * 0.01)
    dur_hi = expected + max(5, expected * 0.01)
    duration_ok = False
    duration_detail = "no host summary"
    if summary:
        dur = summary["duration_s"]
        duration_ok = dur_lo <= dur <= dur_hi
        duration_detail = (
            f"summary duration_s={dur:.3f} allowed={dur_lo:.1f}..{dur_hi:.1f} "
            f"session_limit_reached={host['duration_limit']}"
        )
        metrics["duration_s"] = dur
    add("PASS" if duration_ok else "FAIL", "wall_clock_session_duration", duration_detail)

    wall_text = read_text(rd / "process-wall.txt")
    wall_secs = None
    wall_info = {}
    for line in wall_text.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            wall_info[k.strip()] = v.strip()
    if "wall_seconds" in wall_info:
        try:
            wall_secs = float(wall_info["wall_seconds"])
        except ValueError:
            wall_secs = None
    if wall_secs is not None:
        wall_lo = max(0, expected - 5)
        wall_hi = expected + max(60, expected * 0.02)
        wall_ok = wall_lo <= wall_secs <= wall_hi
        detail = f"process_wall_seconds={wall_secs:.3f} allowed={wall_lo:.0f}..{wall_hi:.0f} {wall_info}"
        metrics["process_wall_seconds"] = wall_secs
        add("PASS" if wall_ok else "FAIL", "wall_clock_process", detail)
    else:
        add("FAIL", "wall_clock_process", "process-wall.txt missing")

    # ---- negotiation / stream shape ------------------------------------
    st = host["stream_starts"][0] if host["stream_starts"] else None
    neg = host.get("negotiation")
    if st and neg:
        chosen = neg["chosen"]
        native_ok = (
            (st["width"], st["height"], st["fps"]) == chosen
            and chosen[2] == 60
            and neg["reason"] == "native"
            and neg["origin"] == "native"
        )
        add(
            "PASS" if native_ok else "FAIL",
            "negotiation_native_mode",
            f"chosen={chosen[0]}x{chosen[1]}@{chosen[2]} reason={neg['reason']} origin={neg['origin']} "
            f"stream_start={st['width']}x{st['height']}@{st['fps']} codec={st['codec']}/{st['profile']} "
            f"bitrate={st['bitrate']} color={st['color']} source={st['source']}",
        )
        metrics["stream"] = {
            **st,
            "chosen": list(chosen),
            "reason": neg["reason"],
            "origin": neg["origin"],
        }
    else:
        add("FAIL", "negotiation_native_mode", f"missing negotiation/stream_start markers neg={bool(neg)} st={bool(st)}")

    # ---- host latency summary ------------------------------------------
    if summary:
        s = summary
        avg_ok = 22.0 <= s["capture_to_send_avg_ms"] <= 28.0
        add(
            "PASS" if avg_ok else "FAIL",
            "capture_to_send_avg",
            f"summary avg={s['capture_to_send_avg_ms']:.2f} ms allowed=22..28 ms",
        )
        add(
            "PASS" if s["capture_to_send_max_ms"] <= 1000.0 else "FAIL",
            "capture_to_send_max",
            f"summary max={s['capture_to_send_max_ms']:.2f} ms sanity_limit<=1000 ms",
        )
        stage_sum = s["capture_ms_avg"] + s["encode_ms_avg"] + s["send_ms_avg"]
        stage_ok = abs(stage_sum - s["capture_to_send_avg_ms"]) <= 0.1
        add(
            "PASS" if stage_ok else "FAIL",
            "stage_timings_sum",
            f"capture_ms_avg={s['capture_ms_avg']:.3f} encode_ms_avg={s['encode_ms_avg']:.3f} "
            f"send_ms_avg={s['send_ms_avg']:.3f} sum={stage_sum:.3f} vs total={s['capture_to_send_avg_ms']:.3f}; "
            f"capture_max={s['capture_ms_max']:.2f} encode_max={s['encode_ms_max']:.2f} send_max={s['send_ms_max']:.2f}",
        )
        metrics["summary"] = s
    else:
        for n in ("capture_to_send_avg", "capture_to_send_max", "stage_timings_sum"):
            add("FAIL", n, "no stream summary parsed")

    # ---- interval latency / drift / fps --------------------------------
    iv = host["stream_intervals"]
    if iv:
        lat_avgs = [r["capture_to_send_avg_ms"] for r in iv]
        lat_maxs = [r["capture_to_send_max_ms"] for r in iv]
        mid = len(iv) // 2
        first_avg = mean(lat_avgs[:mid]) if mid > 0 else mean(lat_avgs)
        second_avg = mean(lat_avgs[mid:]) if mid > 0 else mean(lat_avgs)
        drift = second_avg - first_avg
        add(
            "PASS" if abs(drift) <= 2.0 else "FAIL",
            "latency_stability_drift",
            f"first_half_avg={first_avg:.3f} s half_avg={second_avg:.3f} drift={drift:+.3f} ms allowed=+-2.0 ms "
            f"(intervals={len(iv)})",
        )
        metrics["intervals"] = {
            "count": len(iv),
            "capture_to_send_avg_min": min(lat_avgs),
            "capture_to_send_avg_mean": mean(lat_avgs),
            "capture_to_send_avg_max": max(lat_avgs),
            "capture_to_send_max_max": max(lat_maxs),
            "capture_to_send_max_median": statistics.median(lat_maxs),
            "first_half_avg": first_avg,
            "second_half_avg": second_avg,
            "drift_ms": drift,
            "send_fps_min": min(r["send_fps"] for r in iv),
            "send_fps_mean": mean([r["send_fps"] for r in iv]),
            "send_fps_max": max(r["send_fps"] for r in iv),
            "capture_fps_min": min(r["capture_fps"] for r in iv),
            "capture_fps_mean": mean([r["capture_fps"] for r in iv]),
            "capture_fps_max": max(r["capture_fps"] for r in iv),
            "send_fps_below_55": sum(1 for r in iv if r["send_fps"] < 55.0),
            "capture_fps_below_55": sum(1 for r in iv if r["capture_fps"] < 55.0),
        }
        iv_ok = 58.0 <= metrics["intervals"]["send_fps_mean"] <= 62.0 and 58.0 <= metrics["intervals"]["capture_fps_mean"] <= 62.0
        add(
            "PASS" if iv_ok else "FAIL",
            "host_interval_fps",
            f"send_fps mean={metrics['intervals']['send_fps_mean']:.2f} min={metrics['intervals']['send_fps_min']:.2f} "
            f"max={metrics['intervals']['send_fps_max']:.2f} (<55 count={metrics['intervals']['send_fps_below_55']}); "
            f"capture_fps mean={metrics['intervals']['capture_fps_mean']:.2f} min={metrics['intervals']['capture_fps_min']:.2f} "
            f"max={metrics['intervals']['capture_fps_max']:.2f} (<55 count={metrics['intervals']['capture_fps_below_55']})",
        )
    else:
        add("FAIL", "latency_stability_drift", "no stream interval lines parsed")
        add("FAIL", "host_interval_fps", "no stream interval lines parsed")

    if summary:
        fps_ok = 58.0 <= summary["send_fps"] <= 62.0 and 58.0 <= summary["capture_fps"] <= 62.0
        add(
            "PASS" if fps_ok else "FAIL",
            "host_summary_fps",
            f"send_fps={summary['send_fps']:.2f} capture_fps={summary['capture_fps']:.2f} fps_avg={summary['fps_avg']:.2f} allowed=58..62",
        )

    # ---- host capture drops --------------------------------------------
    if summary and iv:
        first_interval_drops = iv[0]["capture_drops_interval"]
        first_interval_cumulative = iv[0]["capture_drops"]
        steady_delta = summary["capture_drops"] - first_interval_cumulative
        add(
            "PASS" if steady_delta == 0 else "FAIL",
            "host_capture_drops_steady_state",
            f"total_capture_drops={summary['capture_drops']} first_interval_drops={first_interval_drops} "
            f"steady_state_delta_after_interval1={steady_delta} "
            f"(startup capture-sink overwrites={summary['capture_drops'] - steady_delta})",
        )
        metrics["capture_drops"] = {
            "total": summary["capture_drops"],
            "first_interval": first_interval_drops,
            "steady_delta": steady_delta,
            "intervals_with_drops": sum(1 for r in iv if r["capture_drops_interval"] > 0),
        }
    elif summary:
        add(
            "PASS" if summary["capture_drops"] == 0 else "FAIL",
            "host_capture_drops_steady_state",
            f"total_capture_drops={summary['capture_drops']} (no interval records)",
        )

    # ---- tablet metrics -------------------------------------------------
    ts = host["tablet_stats"]
    if ts:
        shown = [t["shown_fps"] for t in ts]
        dec_avgs = [t["decode_avg_ms"] for t in ts]
        dec_maxs = [t["decode_max_ms"] for t in ts]
        below55 = [f < 55.0 for f in shown]
        longest_below55 = longest_run_true(below55)
        last = ts[-1]
        avg_shown = mean(shown)
        shown_ok = 58.0 <= avg_shown <= 62.0 and longest_below55 < 10
        add(
            "PASS" if shown_ok else "FAIL",
            "tablet_shown_fps",
            f"avg={avg_shown:.2f} min={min(shown):.2f} max={max(shown):.2f} samples={len(shown)} "
            f"below55_samples={sum(below55)} longest_below55_run={longest_below55} "
            f"(sustained threshold >=10 samples) last={last['shown_fps']:.2f} allowed_avg=58..62",
        )
        drops = [t["dropped"] for t in ts]
        startup_dropped = ts[0]["dropped"]
        total_dropped = last["dropped"]
        max_dropped = max(drops)
        steady_dropped = total_dropped - startup_dropped
        add(
            "PASS" if steady_dropped == 0 and max_dropped == startup_dropped else "FAIL",
            "tablet_startup_and_steady_drops",
            f"startup_dropped(first snapshot)={startup_dropped} steady_state_dropped={steady_dropped} "
            f"final_dropped={total_dropped} max_dropped={max_dropped} "
            f"final_received={last['received']} final_rendered={last['rendered']} (startup drops allowed)",
        )
        # Drop-to-keyframe events: tablet keyframe requests after the startup interval.
        kfr_total = None
        kfr_first = None
        if iv:
            kfr_total = max(r["keyframe_requests"] for r in iv)
            kfr_first = iv[0]["keyframe_requests"]
            kfr_steady = kfr_total - kfr_first
            add(
                "PASS" if kfr_steady == 0 else "FAIL",
                "tablet_keyframe_requests_steady_state",
                f"total_keyframe_requests={kfr_total} startup_interval_requests={kfr_first} "
                f"steady_state_requests={kfr_steady}",
            )
            metrics["keyframe_requests"] = {
                "total": kfr_total,
                "startup_interval": kfr_first,
                "steady_state": kfr_steady,
            }
        add(
            "PASS" if last["codec"] == "c2.mtk.avc.decoder" else "FAIL",
            "tablet_decoder_codec",
            f"last_codec={last['codec']}",
        )
        dec_avg = mean(dec_avgs)
        dec_ok = 25.0 <= dec_avg <= 35.0 and max(dec_maxs) <= 500.0
        add(
            "PASS" if dec_ok else "FAIL",
            "tablet_decode_latency",
            f"decode_avg_ms mean={dec_avg:.2f} (allowed 25..35, expected ~30) min_sample_avg={min(dec_avgs):.2f} "
            f"max_sample_avg={max(dec_avgs):.2f} max_reported_single={max(dec_maxs):.2f} ms",
        )
        # Decode stalls: sustained >60 ms avg or any spike >150 ms.
        over60 = [d > 60.0 for d in dec_avgs]
        sustained_run = longest_run_true(over60)
        spike_indices = [
            i for i, (a, m) in enumerate(zip(dec_avgs, dec_maxs), 1)
            if a > 150.0 or m > 150.0
        ]
        sustained_over60_samples = sum(over60)
        stall_ok = sustained_run < 2 and not spike_indices
        add(
            "PASS" if stall_ok else "FAIL",
            "tablet_decode_stalls",
            f"sustained_avg_over60_samples={sustained_over60_samples} longest_run={sustained_run} "
            f"spike_over150_samples={len(spike_indices)} indices={spike_indices[:20]} "
            f"spike_max_reported={max(dec_maxs):.2f} ms",
        )
        metrics.setdefault("tablet", {})
        metrics["tablet"]["decode_stalls"] = {
            "sustained_over60_samples": sustained_over60_samples,
            "sustained_longest_run": sustained_run,
            "spike_over150_samples": len(spike_indices),
            "spike_indices": spike_indices,
        }
        mid = len(ts) // 2
        dec_first = mean(dec_avgs[:mid]) if mid > 0 else dec_avg
        dec_second = mean(dec_avgs[mid:]) if mid > 0 else dec_avg
        add(
            "PASS" if abs(dec_second - dec_first) <= 5.0 else "FAIL",
            "tablet_decode_stability",
            f"first_half_mean={dec_first:.2f} second_half_mean={dec_second:.2f} drift={dec_second - dec_first:+.2f} ms",
        )
        if summary:
            diff = abs(last["received"] - summary["frames_sent"])
            tol = max(120, summary["frames_sent"] * 0.005)
            diff_ok = diff <= tol
            add(
                "PASS" if diff_ok else "FAIL",
                "tablet_received_matches_host_sent",
                f"tablet_received={last['received']} host_frames_sent={summary['frames_sent']} diff={diff} "
                f"allowed<={tol:.0f} (end-of-session telemetry lag) rendered={last['rendered']} dropped={last['dropped']}",
            )
        metrics["tablet"].update({
            "samples": len(ts),
            "shown_fps_avg": avg_shown,
            "shown_fps_min": min(shown),
            "shown_fps_max": max(shown),
            "shown_below55_samples": sum(below55),
            "longest_below55_run": longest_below55,
            "decode_avg_mean": dec_avg,
            "decode_avg_min": min(dec_avgs),
            "decode_avg_max": max(dec_avgs),
            "decode_max_reported": max(dec_maxs),
            "decode_first_half": dec_first,
            "decode_second_half": dec_second,
            "startup_dropped": startup_dropped,
            "steady_state_dropped": steady_dropped,
            "final_dropped": total_dropped,
            "final_received": last["received"],
            "final_rendered": last["rendered"],
        })
    else:
        for n in (
            "tablet_shown_fps",
            "tablet_startup_and_steady_drops",
            "tablet_keyframe_requests_steady_state",
            "tablet_decoder_codec",
            "tablet_decode_latency",
            "tablet_decode_stalls",
            "tablet_decode_stability",
        ):
            add("FAIL", n, "no tablet stats lines parsed from host log")

    # ---- stats file -----------------------------------------------------
    if stats["exists"]:
        recs = stats["records"]
        summary_last = stats["last_type"] == "summary" and bool(recs)
        expected_intervals = max(1, int(expected / 5) - 2)
        min_intervals = max(0, expected_intervals) if expected >= 30 else 0
        interval_n = stats["type_counts"].get("interval", 0)
        stats_ok = (
            stats["mode"] == "0o600"
            and stats["bad_lines"] == 0
            and summary_last
            and not stats["has_token"]
            and not stats["has_secret"]
            and interval_n >= min_intervals
        )
        add(
            "PASS" if stats_ok else "FAIL",
            "stats_file_schema_safe",
            f"mode={stats['mode']} records={len(recs)} intervals={interval_n} summaries={stats['type_counts'].get('summary', 0)} "
            f"last_type={stats['last_type']} bad_lines={stats['bad_lines']} has_token={stats['has_token']} "
            f"has_secret={stats['has_secret']} min_intervals={min_intervals}",
        )
        metrics["stats_file"] = {
            "mode": stats["mode"],
            "records": len(recs),
            "type_counts": stats["type_counts"],
            "bad_lines": stats["bad_lines"],
        }
        if recs and recs[-1].get("type") == "summary":
            metrics["stats_file"]["summary"] = {
                k: recs[-1].get(k)
                for k in (
                    "duration_s",
                    "frames_sent",
                    "send_fps",
                    "capture_fps",
                    "capture_drops",
                    "capture_to_send_avg_ms",
                    "capture_to_send_max_ms",
                )
                if k in recs[-1]
            }
    else:
        add("FAIL", "stats_file_schema_safe", "host-stats.jsonl missing")

    # ---- logcat errors --------------------------------------------------
    blast_e = [e for e in lc["errors"] if e[1] == "BLASTBufferQueue" and e[2] == "E"]
    blast_f = [e for e in lc["errors"] if e[1] == "BLASTBufferQueue" and e[2] == "F"]
    non_blast = [e for e in lc["errors"] if e[1] != "BLASTBufferQueue"]
    add(
        "PASS" if not blast_e and not blast_f else "FAIL",
        "logcat_blastbufferqueue_errors",
        f"BLASTBufferQueue_E_lines={len(blast_e)} BLASTBufferQueue_F_lines={len(blast_f)} "
        f"sample={[(e[0], e[3][:100]) for e in (blast_e + blast_f)[:3]]}",
    )
    add(
        "PASS" if not non_blast else "FAIL",
        "logcat_non_blast_errors",
        f"non_BLASTBufferQueue_E_F_lines={len(non_blast)} "
        f"sample={[(e[0], e[1], e[2], e[3][:80]) for e in non_blast[:5]]}",
    )
    fatal_markers = sum(
        1
        for line in lc["lines"]
        if re.search(r"FATAL EXCEPTION|Fatal signal|Process: dev\.virtualtablet", line)
    )
    add(
        "PASS" if fatal_markers == 0 else "FAIL",
        "logcat_no_fatal_crash",
        f"fatal_marker_lines={fatal_markers} total_E_F_lines={len(lc['errors'])} warnings={len(lc['warnings'])} "
        f"no_metrics_warn={lc['no_metrics_warn']}",
    )

    lc_join = "\n".join(lc["lines"])
    decoder_lines = [
        msg
        for (_ts, _level, tag, msg) in lc["headers"]
        if tag == "VTSession" and "decoder=c2.mtk.avc.decoder" in msg
    ]
    stream_started = sum(
        1
        for (_ts, _level, tag, msg) in lc["headers"]
        if tag == "VTMain" and msg.strip().startswith("stream started:")
    )
    vtmain_msgs = [msg for (_ts, _lvl, tag, msg) in lc["headers"] if tag == "VTMain"]
    apply_ok = re.findall(
        r"applyRefreshRate: result=(already-current|requested)", "\n".join(vtmain_msgs)
    )
    apply_fail = re.findall(
        r"applyRefreshRate: result=(failed|no-display|no-matching-mode|no-current-mode)",
        "\n".join(vtmain_msgs),
    )
    setfr_ok = re.findall(
        r"setFrameRate: applied fps=(\d+)", "\n".join(vtmain_msgs)
    )
    setfr_fail = re.findall(
        r"setFrameRate: (failed|skipped)", "\n".join(vtmain_msgs)
    )
    color_meta_ok = (
        re.search(r"color-standard\s*=\s*1\b", lc_join) is not None
        and re.search(r"color-range\s*=\s*2\b", lc_join) is not None
        and re.search(r"color-transfer\s*=\s*3\b", lc_join) is not None
        and (
            "android._dataspace" not in lc_join
            or re.search(r"android\._dataspace\s*=\s*260\b", lc_join) is not None
        )
    )
    markers_ok = (
        len(decoder_lines) == 1
        and stream_started == 1
        and bool(apply_ok)
        and not apply_fail
        and bool(setfr_ok)
        and not setfr_fail
        and color_meta_ok
    )
    add(
        "PASS" if markers_ok else "FAIL",
        "logcat_lifecycle_refresh_color",
        f"decoder_lines={len(decoder_lines)} stream_started={stream_started} apply_ok={apply_ok[:3]} "
        f"apply_fail={apply_fail[:3]} setFrameRate_ok={setfr_ok[:3]} setfr_fail={setfr_fail[:3]} "
        f"color_meta_std1_range2_transfer3_dataspace260={color_meta_ok}",
    )
    metrics["logcat"] = {
        "lines": len(lc["lines"]),
        "bytes": len(read_text(rd / "logcat.txt")),
        "E_F_total": len(lc["errors"]),
        "BLAST_E": len(blast_e),
        "BLAST_F": len(blast_f),
        "non_BLAST_E_F": len(non_blast),
        "warnings": len(lc["warnings"]),
        "no_metrics_warn": lc["no_metrics_warn"],
        "decoder_lines": len(decoder_lines),
    }

    # ---- cleanup markers ------------------------------------------------
    cleanup_ok = (
        host["cleanup_complete"] == 1
        and host["output_removed"] == 1
        and host["tunnel_removed"] == 1
        and host["state_removed"] == 1
        and host["enc_started"] == host["enc_stopped"]
        and host["capture_started"] == host["capture_stopped"]
        and host["duration_limit"] == [str(expected)]
    )
    add(
        "PASS" if cleanup_ok else "FAIL",
        "host_cleanup_markers",
        f"cleanup_complete={host['cleanup_complete']} output_removed={host['output_removed']} "
        f"tunnel_removed={host['tunnel_removed']} state_removed={host['state_removed']} "
        f"encoder={host['enc_started']}/{host['enc_stopped']} capture={host['capture_started']}/{host['capture_stopped']} "
        f"duration_limit={host['duration_limit']}",
    )

    # ---- monitor / reverse / state snapshots ----------------------------
    before_mon = read_json(rd / "monitors-before.json")
    after_mon = read_json(rd / "monitors-after.json")

    def mon_key(m):
        return (
            m.get("width"),
            m.get("height"),
            round(float(m.get("refreshRate", 0)), 3),
            round(float(m.get("scale", 0)), 3),
            m.get("transform"),
            m.get("x"),
            m.get("y"),
            m.get("disabled"),
            m.get("currentFormat"),
        )

    if before_mon is not None and after_mon is not None:
        b = {m["name"]: mon_key(m) for m in before_mon if m.get("name")}
        a = {m["name"]: mon_key(m) for m in after_mon if m.get("name")}
        same_set = set(a) == set(b)
        same_keys = all(n in a and a[n] == b[n] for n in b)
        expected_names = {"DP-2", "DP-3", "DP-5"}
        dp_ok = expected_names.issubset(set(a)) and expected_names.issubset(set(b))
        mon_ok = same_set and same_keys and dp_ok
        add(
            "PASS" if mon_ok else "FAIL",
            "monitors_preserved",
            f"before={sorted(b)} after={sorted(a)} same_set={same_set} same_keys={same_keys} dp2_dp3_dp5_present={dp_ok}",
        )
        before_focus = [m["name"] for m in before_mon if m.get("focused")]
        after_focus = [m["name"] for m in after_mon if m.get("focused")]
        add(
            "PASS" if before_focus == after_focus else "FAIL",
            "focus_restored",
            f"focused_before={before_focus} focused_after={after_focus}",
        )
        metrics["monitors_before"] = sorted(b)
        metrics["monitors_after"] = sorted(a)
    else:
        add("FAIL", "monitors_preserved", "monitors-before/after missing")

    rb = read_text(rd / "reverse-before.txt").strip()
    ra = read_text(rd / "reverse-after.txt").strip()
    rb_lines = sorted(l.strip() for l in rb.splitlines() if l.strip())
    ra_lines = sorted(l.strip() for l in ra.splitlines() if l.strip())
    protected_before = [l for l in rb_lines if "tcp:27100" in l]
    protected_after = [l for l in ra_lines if "tcp:27100" in l]
    rev_ok = rb_lines == ra_lines and protected_before == protected_after
    add(
        "PASS" if rev_ok else "FAIL",
        "adb_reverse_preserved",
        f"before={rb_lines} after={ra_lines} protected_27100_before={protected_before} "
        f"protected_27100_after={protected_after} unchanged={rb_lines == ra_lines}",
    )
    metrics["reverse"] = {
        "before": rb_lines,
        "after": ra_lines,
        "protected_27100_before": protected_before,
        "protected_27100_after": protected_after,
    }

    state_after = read_text(rd / "state-after-exists.txt").strip()
    runtime_before = read_text(rd / "runtime-dir-before.txt")
    runtime_after = read_text(rd / "runtime-dir-after.txt")
    state_ok = state_after == "no"
    add(
        "PASS" if state_ok else "FAIL",
        "state_file_cleaned",
        f"state_after_exists={state_after or 'unknown'} runtime_before_files={sorted_runtime(runtime_before)} "
        f"runtime_after_files={sorted_runtime(runtime_after)}",
    )
    metrics["state_after_exists"] = state_after

    # ---- write outputs --------------------------------------------------
    # Deduplicate preflight/runtime + analyzer checks preserving order.
    out_checks = rd / "checks.tsv"
    with out_checks.open("w") as f:
        for level, name, detail in checks:
            f.write(f"{level}\t{name}\t{detail}\n")

    summary_lines = []
    counts = {"PASS": 0, "WARN": 0, "FAIL": 0}
    for level, name, detail in checks:
        counts[level] = counts.get(level, 0) + 1
        if level != "PASS":
            summary_lines.append(f"{level}\t{name}\t{detail}")
    summary_lines.append(f"COUNTS\tPASS={counts.get('PASS',0)} WARN={counts.get('WARN',0)} FAIL={counts.get('FAIL',0)}")
    (rd / "summary.txt").write_text("\n".join(summary_lines) + "\n")

    (rd / "metrics.json").write_text(json.dumps(metrics, indent=2, sort_keys=True) + "\n")

    # Print concise human summary.
    print(f"RUN_DIR={rd}")
    print(
        f"RESULT: {'FAIL' if counts.get('FAIL', 0) > 0 else 'PASS'} "
        f"(PASS={counts.get('PASS',0)} WARN={counts.get('WARN',0)} FAIL={counts.get('FAIL',0)})"
    )
    for level, name, detail in checks:
        if level != "PASS":
            print(f"{level}\t{name}\t{detail}")
    if "summary" in metrics:
        s = metrics["summary"]
        print(
            "HOST summary: "
            f"duration={s['duration_s']:.3f}s frames={s['frames_sent']} fps={s['send_fps']:.2f} "
            f"capture_to_send avg={s['capture_to_send_avg_ms']:.2f}ms max={s['capture_to_send_max_ms']:.2f}ms "
            f"capture={s['capture_ms_avg']:.2f}/{s['capture_ms_max']:.2f}ms "
            f"encode={s['encode_ms_avg']:.2f}/{s['encode_ms_max']:.2f}ms "
            f"send={s['send_ms_avg']:.2f}/{s['send_ms_max']:.2f}ms "
            f"capture_drops={s['capture_drops']}"
        )
    if "tablet" in metrics:
        t = metrics["tablet"]
        print(
            f"TABLET: shown_fps_avg={t['shown_fps_avg']:.2f} decode_avg={t['decode_avg_mean']:.2f}ms "
            f"startup_dropped={t['startup_dropped']} final_dropped={t['final_dropped']} "
            f"received={t['final_received']} rendered={t['final_rendered']}"
        )
    if "logcat" in metrics:
        l = metrics["logcat"]
        print(
            f"LOGCAT: lines={l['lines']} E/F={l['E_F_total']} BLAST_E={l['BLAST_E']} "
            f"non_BLAST_E_F={l['non_BLAST_E_F']} warnings={l['warnings']}"
        )
    return 0 if counts.get("FAIL", 0) == 0 else 1


def sorted_runtime(text):
    names = []
    for line in text.splitlines():
        parts = line.split()
        if not parts:
            continue
        if parts[-1] in (".", ".."):
            continue
        if line.startswith("total ") or line.startswith("d"):
            pass
        # ls -la style: last field is filename
        if len(parts) >= 9:
            names.append(parts[-1])
    return sorted(names)


if __name__ == "__main__":
    sys.exit(main())

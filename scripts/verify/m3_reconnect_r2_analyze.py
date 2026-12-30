#!/usr/bin/env python3
"""Analyzer for M3 r2 reconnect run evidence (Verification team, read-only)."""
import json
import re
import sys
from pathlib import Path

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


def mon_key(m):
    return (
        m.get("width"),
        m.get("height"),
        round(float(m.get("refreshRate", 0)), 3),
        round(float(m.get("scale", 0)), 3),
        m.get("transform"),
        m.get("x"),
        m.get("y"),
    )


def main():
    rd = Path(sys.argv[1])
    expected_sessions = int(sys.argv[2])
    host_text = read_text(rd / "host.log")
    lines = host_text.splitlines()

    # Error-like host lines (same policy as M3 analyzer)
    error_patterns = [
        r"(^|\s)error:",
        r"panicked",
        r"session ended with error",
        r"rejected client",
        r"failed to",
        r"^warning:",
    ]
    err_lines = [
        l for l in lines
        if not l.startswith("cleanup complete")
        and any(re.search(p, l, re.I) for p in error_patterns)
    ]
    emit(
        "PASS" if not err_lines else "FAIL",
        "host_log_no_errors",
        f"error_like_lines={len(err_lines)} sample={err_lines[:3]}",
    )

    verbose_nal = sum(1 for l in lines if l.startswith("nal: ") or l.startswith("frame: "))
    emit(
        "PASS" if verbose_nal > 0 else "FAIL",
        "host_verbose_media_trace",
        f"verbose_net_frame_lines={verbose_nal}",
    )

    # Split sessions at stream_start markers.
    starts = [i for i, l in enumerate(lines) if l.startswith("stream_start: session=")]
    session_ids = []
    blocks = []
    for idx, start_i in enumerate(starts):
        end_i = starts[idx + 1] if idx + 1 < len(starts) else len(lines)
        block = lines[start_i:end_i]
        m = re.match(r"^stream_start: session=([0-9a-f]+) (\d+)x(\d+)@(\d+)", lines[start_i])
        session_ids.append(m.group(1) if m else "")
        blocks.append(block)

    completed = 0
    per_session = []
    all_ok = len(starts) >= expected_sessions
    for n, (sid, block) in enumerate(zip(session_ids, blocks), 1):
        text = "\n".join(block)
        sps = sum(1 for l in block if l.startswith("nal: sending SPS "))
        pps = sum(1 for l in block if l.startswith("nal: sending PPS "))
        idr_line = sum(1 for l in block if l.startswith("started streaming to tablet (first frame: IDR)"))
        frame0 = [l for l in block if l.startswith("frame: index=0 ")]
        frame0_key = False
        if frame0 and "keyframe=true" in frame0[0]:
            nm = re.search(r"nals=\[([0-9, ]+)\]", frame0[0])
            if nm:
                nals = {int(x) for x in nm.group(1).split(",") if x.strip()}
                frame0_key = {5, 7, 8} <= nals
        summary = sum(1 for l in block if l.startswith("stream summary:"))
        enc_stopped = [l for l in block if l.startswith("encoder: stopped ")]
        enc_stopped_clean = sum(1 for l in enc_stopped if "status=exit status: 0" in l)
        enc_stopped_sig9 = sum(1 for l in enc_stopped if "status=signal: 9 (SIGKILL)" in l)
        cap_stopped = sum(1 for l in block if l.startswith("capture: stopped "))
        frames = 0
        fm = re.search(r"^stream summary: (\d+) frames,", text, re.M)
        if fm:
            frames = int(fm.group(1))
        # Wall-clock-limited sessions end by host stopping the encoder (SIGKILL
        # on the FFmpeg child); accept either clean exit or the logged SIGKILL.
        enc_teardown_ok = len(enc_stopped) == 1 and (enc_stopped_clean == 1 or enc_stopped_sig9 == 1)
        ok = (
            sps >= 1 and pps >= 1 and idr_line == 1 and frame0_key
            and summary == 1 and enc_teardown_ok and cap_stopped == 1
        )
        if summary == 1:
            completed += 1
        all_ok = all_ok and ok
        per_session.append(
            f"#{n} session={sid[:8]} sps={sps} pps={pps} idr={idr_line} "
            f"frame0_key={frame0_key} summary={summary} enc_stop_clean={enc_stopped_clean} "
            f"enc_stop_sig9={enc_stopped_sig9} frames={frames}"
        )

    emit(
        "PASS" if len(starts) >= expected_sessions and completed == expected_sessions else "FAIL",
        "reconnect_sessions_on_one_host",
        f"stream_starts={len(starts)} completed_summaries={completed} expected={expected_sessions} ids={session_ids}",
    )
    distinct_sids = len(set(s for s in session_ids if s))
    emit(
        "PASS" if distinct_sids == completed and completed == expected_sessions else "FAIL",
        "reconnect_distinct_sessions",
        f"distinct_session_ids={distinct_sids} completed={completed}",
    )
    emit(
        "PASS" if all_ok and completed == expected_sessions else "FAIL",
        "reconnect_per_session_sps_pps_idr",
        "; ".join(per_session),
    )
    enc_started = sum(1 for l in lines if l.startswith("encoder: started "))
    enc_stopped = sum(1 for l in lines if l.startswith("encoder: stopped "))
    cap_started = sum(1 for l in lines if l.startswith("capture: started "))
    cap_stopped_all = sum(1 for l in lines if l.startswith("capture: stopped "))
    emit(
        "PASS" if enc_started == enc_stopped == cap_started == cap_stopped_all == completed and completed >= 1 else "FAIL",
        "reconnect_encoder_capture_teardown",
        f"encoder={enc_started}/{enc_stopped} capture={cap_started}/{cap_stopped_all} completed_sessions={completed}",
    )

    # Logcat errors (BLASTBufferQueue explicitly separated)
    lc_text = read_text(rd / "logcat.txt")
    lc_lines = lc_text.splitlines()
    errors = []
    warnings = []
    tags = {}
    for line in lc_lines:
        m = LOGCAT_RE.match(line)
        if not m:
            continue
        level, tag, msg = m.group(1), m.group(2), m.group(3)
        tags[tag] = tags.get(tag, 0) + 1
        if level in ("E", "F"):
            errors.append((level, tag, msg))
        elif level == "W":
            warnings.append((tag, msg))
    blast = [e for e in errors if e[1] == "BLASTBufferQueue"]
    other = [e for e in errors if e[1] != "BLASTBufferQueue"]
    emit(
        "PASS" if not blast else "FAIL",
        "logcat_blastbufferqueue_zero_e",
        f"BLASTBufferQueue_E/F_lines={len(blast)} sample={blast[:3]}",
    )
    emit(
        "PASS" if not other else "FAIL",
        "logcat_other_e_f_zero",
        f"other_E/F_lines={len(other)} sample={other[:5]}",
    )
    emit(
        "PASS" if not errors else "FAIL",
        "logcat_no_e_f_errors",
        f"total_E/F={len(errors)} BLAST={len(blast)} other={len(other)} lines={len(lc_lines)} tags={tags} warnings={len(warnings)} harmless_no_metrics={sum(1 for _, m in warnings if 'no metrics handle' in m)}",
    )
    decoders = [l for l in lc_lines if "VTSession" in l and "decoder=c2.mtk.avc.decoder" in l]
    app_started = [l for l in lc_lines if "VTMain" in l and "stream started:" in l]
    emit(
        "PASS" if len(decoders) >= completed and len(app_started) >= completed else "FAIL",
        "reconnect_device_decoder_recreated",
        f"decoder_lines={len(decoders)} app_stream_started_lines={len(app_started)} completed={completed}",
    )

    # Output stability / no leak checks across all boundary snapshots
    before = read_json(rd / "monitors-before.json")
    after = read_json(rd / "monitors-after.json")
    snaps = sorted(rd.glob("monitors-session-*.json"))
    if before is not None and after is not None:
        b = {m["name"]: mon_key(m) for m in before if m.get("name")}
        a = {m["name"]: mon_key(m) for m in after if m.get("name")}
        preserved = all(n in a and a[n] == b[n] for n in b)
        extras = sorted(set(a) - set(b))
        missing = sorted(set(b) - set(a))
        emit(
            "PASS" if preserved and not extras and not missing else "FAIL",
            "reconnect_outputs_after_cleanup",
            f"before={sorted(b)} after={sorted(a)} preserved={preserved} missing={missing} extras={extras}",
        )
        protected_ok = all(
            n in a and a[n] == b[n] for n in ("DP-2", "DP-3", "DP-5") if n in b
        )
        emit(
            "PASS" if protected_ok and all(n in b for n in ("DP-2", "DP-3", "DP-5")) else "FAIL",
            "reconnect_protected_outputs_untouched",
            f"protected=DP-2,DP-3,DP-5 unchanged={protected_ok}",
        )
        # Boundary snapshots: exactly one vt-* output (the owned one), same geometry
        leak_bad = []
        for p in snaps:
            mons = read_json(p)
            if mons is None:
                leak_bad.append(f"{p.name}:invalid")
                continue
            vt = [m for m in mons if str(m.get("name", "")).startswith("vt-")]
            names = sorted(m.get("name") for m in mons if m.get("name"))
            vt_names = [m.get("name") for m in vt]
            base_ok = all(
                any(mm.get("name") == n and mon_key(mm) == b.get(n) for mm in mons)
                for n in ("DP-2", "DP-3", "DP-5")
            )
            if len(vt) != 1 or not base_ok or len(names) != len(b) + 1:
                leak_bad.append(f"{p.name}:vt={vt_names} all={names} base_ok={base_ok}")
        emit(
            "PASS" if snaps and not leak_bad else "FAIL",
            "reconnect_no_output_leak_boundaries",
            f"boundary_snapshots={[p.name for p in snaps]} unexpected={leak_bad}",
        )
    else:
        emit("FAIL", "reconnect_outputs_after_cleanup", "monitors-before/after missing or invalid")

    host_output_created = len(re.findall(r"^output created: ", host_text, re.M))
    host_output_recreated = len(re.findall(r"^output recreated: ", host_text, re.M))
    emit(
        "PASS" if host_output_created == 1 and host_output_recreated == 0 else "FAIL",
        "reconnect_one_output_no_recreate",
        f"output_created={host_output_created} output_recreated={host_output_recreated}",
    )

    cleanup_complete = len(re.findall(r"^cleanup complete$", host_text, re.M))
    out_removed = len(re.findall(r"^cleanup: removing output ", host_text, re.M))
    tun_removed = len(re.findall(r"^cleanup: removing tunnel tcp:", host_text, re.M))
    state_removed = len(re.findall(r"^cleanup: removing state ", host_text, re.M))
    sigint = len(re.findall(r"^signal: SIGINT received$", host_text, re.M))
    emit(
        "PASS" if cleanup_complete == 1 and out_removed == 1 and tun_removed == 1 and state_removed == 1 and sigint == 1 else "FAIL",
        "reconnect_sigint_cleanup_markers",
        f"sigint={sigint} cleanup_complete={cleanup_complete} output_removed={out_removed} tunnel_removed={tun_removed} state_removed={state_removed}",
    )
    exists_after = read_text(rd / "state-after-exists.txt").strip()
    status_txt = read_text(rd / "status-after.txt")
    status_rc = read_text(rd / "status-after.rc").strip()
    emit(
        "PASS" if exists_after == "no" and status_rc == "3" and "status: stopped" in status_txt else "FAIL",
        "reconnect_state_status_clean",
        f"state_exists_after={exists_after} status_rc={status_rc} status={status_txt.strip()[:160]}",
    )
    procs_after = [l for l in read_text(rd / "processes-after.txt").splitlines() if l.strip()]
    emit(
        "PASS" if not procs_after else "FAIL",
        "reconnect_no_lingering_processes",
        f"remaining={len(procs_after)} sample={procs_after[:4]}",
    )


if __name__ == "__main__":
    main()

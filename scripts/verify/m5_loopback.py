#!/usr/bin/env python3
"""Device-free M5 keyboard/gesture loopback scenarios for m5-acceptance.sh.

Reuses the M4 harness (host launch, fake adb/hyprctl shims, JSON media
framing, action-log helpers, stream metrics) from m4_loopback.py and adds the
M5 keyboard (`key`), two-finger scroll (`scroll`) and marker/counter checks.

Only the frozen vt-host is launched, always with:
  --source test-pattern --no-adb --input-sink fake --input-log <run>/<name>.actions.jsonl
No adb, no /dev/uinput or /dev/input access, no real cursor movement, and only
host processes spawned here are signalled. Prints TSV
(LEVEL<TAB>name<TAB>detail) lines consumed by m5-acceptance.sh.
"""

import argparse
import json
import math
import re
import stat
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import m4_loopback as m4  # noqa: E402


MSG_SPS = m4.MSG_SPS
MSG_PPS = m4.MSG_PPS
MSG_FRAME = m4.MSG_FRAME

FULL_REQUEST = {
    "version": 1,
    "touch": True,
    "pen": True,
    "keyboard": True,
    "max_contacts": 10,
}


def emit(level, name, detail):
    m4.emit(level, name, detail)


def key_obj(keycode, phase, modifiers=None, timestamp_us=None):
    obj = {"type": "key", "keycode": keycode, "phase": phase}
    if modifiers is not None:
        obj["modifiers"] = modifiers
    if timestamp_us is not None:
        obj["timestamp_us"] = timestamp_us
    return obj


def key_action(keycode, phase, modifiers):
    return {
        "action": "key",
        "keycode": keycode,
        "phase": phase,
        "modifiers": modifiers,
    }


def scroll_action(dx, dy):
    return {"action": "scroll", "dx": dx, "dy": dy}


def touch_down(contact, x, y, **extra):
    return m4.input_obj("touch", "down", contact, x, y, **extra)


def touch_move(contact, x, y, **extra):
    return m4.input_obj("touch", "move", contact, x, y, **extra)


def touch_up(contact, x=0.5, y=0.5, **extra):
    return m4.input_obj("touch", "up", contact, x, y, **extra)


def open_m5_session(
    host, input_req="full", ready=True, start_reader=True, raw_hello=None
):
    if input_req == "full":
        req = FULL_REQUEST
    elif input_req == "old":
        req = None
    else:
        req = input_req
    return m4.open_session(
        host,
        input_req=req,
        raw_hello=raw_hello,
        ready=ready,
        start_reader=start_reader,
    )


def check_grant_m5(
    name,
    grant,
    *,
    touch,
    pen,
    eraser,
    keyboard,
    max_contacts,
    expected_present=True,
):
    if not expected_present:
        if grant is None:
            emit("PASS", name, "stream_start.input omitted (no capability granted)")
        else:
            emit("FAIL", name, f"expected stream_start.input omitted, got {grant}")
        return
    if not isinstance(grant, dict):
        emit("FAIL", name, f"stream_start.input missing: {grant!r}")
        return
    expected = {
        "version": 1,
        "touch": touch,
        "pen": pen,
        "eraser": eraser,
        "keyboard": keyboard,
        "max_contacts": max_contacts,
        "coordinate_space": "video_content",
    }
    diffs = {k: (grant.get(k), v) for k, v in expected.items() if grant.get(k) != v}
    if diffs:
        emit("FAIL", name, f"grant mismatch actual={grant} expected={expected}")
    else:
        emit("PASS", name, f"grant={grant}")


SUMMARY_RE = re.compile(
    r"^input summary: session=([0-9a-f]+) events=(\d+) accepted=(\d+) "
    r"rejected=(\d+) dropped=(\d+) suppressed_touch=(\d+) keys=(\d+) "
    r"scroll_events=(\d+) input_latency_avg_ms=([0-9]+(?:\.[0-9]+)?) "
    r"input_latency_max_ms=([0-9]+(?:\.[0-9]+)?)$",
    re.M,
)
STATS_RE = re.compile(
    r"^input stats: session=([0-9a-f]+) events=(\d+) accepted=(\d+) "
    r"rejected=(\d+) dropped=(\d+) suppressed_touch=(\d+) keys=(\d+) "
    r"scroll_events=(\d+) input_latency_avg_ms=([0-9]+(?:\.[0-9]+)?) "
    r"input_latency_max_ms=([0-9]+(?:\.[0-9]+)?)$",
    re.M,
)


def _parse_counter_match(m):
    return {
        "session": m.group(1),
        "events": int(m.group(2)),
        "accepted": int(m.group(3)),
        "rejected": int(m.group(4)),
        "dropped": int(m.group(5)),
        "suppressed_touch": int(m.group(6)),
        "keys": int(m.group(7)),
        "scroll_events": int(m.group(8)),
        "latency_avg_ms": float(m.group(9)),
        "latency_max_ms": float(m.group(10)),
    }


def summary_for(log, session_id):
    pattern = re.compile(
        r"^input summary: session=" + re.escape(session_id) + r" .*$", re.M
    )
    m = pattern.search(log)
    if not m:
        return None
    parsed = SUMMARY_RE.match(m.group(0))
    return _parse_counter_match(parsed) if parsed else None


def stats_for(log, session_id):
    out = []
    for m in STATS_RE.finditer(log):
        if m.group(1) == session_id:
            out.append(_parse_counter_match(m))
    return out


def wait_for_stats_line(host, session_id, timeout=4.0):
    deadline = time.monotonic() + timeout
    pattern = re.compile(
        r"^input stats: session=" + re.escape(session_id) + r" .* keys=\d+ scroll_events=\d+ ",
        re.M,
    )
    while time.monotonic() < deadline:
        if pattern.search(host.read_log()):
            return True
        time.sleep(0.05)
    return bool(pattern.search(host.read_log()))


def check_summary_m5(
    name,
    log,
    session_id,
    *,
    events=None,
    rejected=None,
    accepted=None,
    suppressed=None,
    dropped=None,
    keys=None,
    scroll_events=None,
    detail="",
):
    summary = summary_for(log, session_id)
    if summary is None:
        emit("FAIL", name, f"input summary line missing/invalid for session={session_id} {detail}")
        return None
    errs = []
    if events is not None and summary["events"] != events:
        errs.append(f"events={summary['events']} expected={events}")
    if rejected is not None and summary["rejected"] != rejected:
        errs.append(f"rejected={summary['rejected']} expected={rejected}")
    if accepted is not None and summary["accepted"] != accepted:
        errs.append(f"accepted={summary['accepted']} expected={accepted}")
    if suppressed is not None and summary["suppressed_touch"] != suppressed:
        errs.append(
            f"suppressed_touch={summary['suppressed_touch']} expected={suppressed}"
        )
    if dropped is not None and summary["dropped"] != dropped:
        errs.append(f"dropped={summary['dropped']} expected={dropped}")
    if keys is not None and summary["keys"] != keys:
        errs.append(f"keys={summary['keys']} expected={keys}")
    if scroll_events is not None and summary["scroll_events"] != scroll_events:
        errs.append(
            f"scroll_events={summary['scroll_events']} expected={scroll_events}"
        )
    if (
        summary["accepted"] + summary["rejected"] + summary["dropped"]
        != summary["events"]
    ):
        errs.append(
            "accounting accepted+rejected+dropped="
            f"{summary['accepted'] + summary['rejected'] + summary['dropped']} "
            f"!= events={summary['events']}"
        )
    if not (
        0.0 <= summary["latency_avg_ms"] <= summary["latency_max_ms"]
        and summary["latency_max_ms"] >= 0.0
    ):
        errs.append(
            f"latency invalid avg={summary['latency_avg_ms']} max={summary['latency_max_ms']}"
        )
    base = (
        f"events={summary['events']} accepted={summary['accepted']} "
        f"rejected={summary['rejected']} dropped={summary['dropped']} "
        f"suppressed_touch={summary['suppressed_touch']} keys={summary['keys']} "
        f"scroll_events={summary['scroll_events']} "
        f"latency_avg_ms={summary['latency_avg_ms']:.3f} "
        f"latency_max_ms={summary['latency_max_ms']:.3f}"
    )
    if errs:
        emit("FAIL", name, f"{base} errors={errs} {detail}")
    else:
        emit("PASS", name, f"{base} {detail}")
    return summary


def actions_for_session(path, session_id):
    return [a for a in m4.read_actions(path) if a.get("session") == session_id]


def check_actions_seq(path, name, session_id=None):
    actions = m4.read_actions(path)
    if not actions:
        emit("FAIL", name, "action log empty")
        return actions
    seq_ok = all(
        m4.is_int(a.get("seq")) and a.get("seq") == i + 1
        for i, a in enumerate(actions)
    )
    sessions = sorted({a.get("session") for a in actions})
    session_ok = session_id is None or all(
        a.get("session") == session_id for a in actions
    )
    emit(
        "PASS" if seq_ok and session_ok else "FAIL",
        name,
        f"actions={len(actions)} seq=1..{len(actions)} sessions={sessions} "
        f"session_match={session_ok}",
    )
    return actions


# ---------------------------------------------------------------------------
# fake-sink mode
# ---------------------------------------------------------------------------
def scenario_fake_sink(ctx):
    fps = 10
    host = m4.HostRun(
        ctx,
        "fake-main",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=30,
        stats_file=True,
    )
    host.start()
    log0 = host.read_log()
    backend_line = next(
        (ln for ln in log0.splitlines() if ln.startswith("input: backend ")), ""
    )
    expected_backend = (
        "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "keyboard=on gesture=scroll max_contacts=10 status=ready reason=fake-sink"
    )
    emit(
        "PASS" if expected_backend in log0 else "FAIL",
        "m5_fake_sink_backend_marker",
        f"line={backend_line!r}",
    )

    s = open_m5_session(host, "full")
    check_grant_m5(
        "m5_fake_sink_grant",
        s.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    sid = s.session_id
    expected_session = (
        f"input: session session={sid} touch=on pen=on eraser=on "
        "max_contacts=10 keyboard=on gesture=scroll"
    )
    emit(
        "PASS" if host.wait_log(expected_session) else "FAIL",
        "m5_fake_sink_session_marker",
        expected_session,
    )
    emit(
        "PASS"
        if host.wait_log("input: pen mapping=output rect=0,0,320,240")
        else "FAIL",
        "m5_fake_sink_geometry_marker",
        "input: pen mapping=output rect=0,0,320,240",
    )
    snap0 = m4.ready_session(host, s)
    emit(
        "PASS" if snap0["frames"] >= 1 and snap0["counts"].get(MSG_SPS) == 1 else "FAIL",
        "m5_fake_sink_video_streaming",
        f"counts={snap0['counts']} frames={snap0['frames']}",
    )

    d = m4.Driver(host, s, ctx)
    expected_keys = 0
    expected_scrolls = 0

    # ---- keyboard down/repeat/up, canonical modifier order, invalid keycodes ----
    d.step(
        key_obj(30, "down", ["meta", "shift", "ctrl"], 1),
        [key_action(30, "down", ["shift", "ctrl", "meta"])],
        label="key A down canonical modifiers",
    )
    expected_keys += 1
    d.step(
        key_obj(30, "repeat", ["ctrl", "shift", "meta"], 2),
        [key_action(30, "repeat", ["shift", "ctrl", "meta"])],
        label="key A repeat canonical modifiers",
    )
    expected_keys += 1
    d.step(
        key_obj(30, "up", [], 3),
        [key_action(30, "up", [])],
        label="key A up",
    )
    expected_keys += 1
    d.step(
        key_obj(28, "down", ["alt"], 4),
        [key_action(28, "down", ["alt"])],
        label="key Enter down alt",
    )
    expected_keys += 1
    d.step(
        key_obj(28, "up", None, 5),
        [key_action(28, "up", [])],
        label="key Enter up default modifiers",
    )
    expected_keys += 1
    d.step(
        key_obj(31, "down", ["meta", "alt", "shift"], 6),
        [key_action(31, "down", ["shift", "alt", "meta"])],
        label="key S down canonical modifiers",
    )
    expected_keys += 1
    d.step(
        key_obj(31, "up", [], 7),
        [key_action(31, "up", [])],
        label="key S up",
    )
    expected_keys += 1
    d.reject(key_obj(0, "down"), label="keycode KEY_RESERVED rejected")
    d.reject(key_obj(768, "down"), label="keycode > 0x2ff rejected")
    d.reject(
        {"type": "key", "keycode": 30, "phase": "wiggle"}, label="unknown key phase rejected"
    )
    d.reject(
        {"type": "key", "keycode": "a", "phase": "down"}, label="wrong keycode type rejected"
    )
    d.group_check(
        "m5_fake_sink_keyboard_down_up",
        "key down/repeat/up -> JSONL key actions with keycode/phase/modifiers; "
        "modifiers sorted canonical (shift,ctrl,meta); default modifiers=[]; "
        "invalid keycode 0/768 and malformed phase/type rejected with no action",
    )

    # ---- modifier-delta order (touch modifiers press before button, release after) ----
    d.step(
        touch_down(0, 0.5, 0.5, modifiers=["ctrl", "shift"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["shift", "ctrl"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="modifier delta down order",
    )
    d.step(
        touch_up(0, 0.5, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["shift", "ctrl"], "pressed": False},
        ],
        label="modifier delta up order",
    )
    d.group_check(
        "m5_fake_sink_modifier_order",
        "touch modifiers press (shift,ctrl) emitted before pointer_button left down "
        "and released after button up; key actions carry sampled modifiers in canonical order",
    )

    # ---- two-finger scroll, signed deltas on both axes ----
    # Vertical negative: centroid 132 -> 108, dy=-24.
    d.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="scroll vneg down0",
    )
    d.step(touch_down(1, 0.5, 0.6), [], label="scroll vneg down1")
    d.step(touch_move(0, 0.5, 0.4), [], label="scroll vneg move0")
    d.step(
        touch_move(1, 0.5, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(0, -24),
        ],
        label="scroll vneg move1",
    )
    expected_scrolls += 1
    d.step(touch_up(0, 0.5, 0.5), [], label="scroll vneg up0")
    d.step(touch_up(1, 0.5, 0.5), [], label="scroll vneg up1")

    # Vertical positive: centroid 60 -> 84, dy=+24.
    d.step(
        touch_down(0, 0.25, 0.25),
        [
            {"action": "pointer_move", "x": 80, "y": 60},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="scroll vpos down0",
    )
    d.step(touch_down(1, 0.75, 0.25), [], label="scroll vpos down1")
    d.step(touch_move(0, 0.25, 0.35), [], label="scroll vpos move0")
    d.step(
        touch_move(1, 0.75, 0.35),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(0, 24),
        ],
        label="scroll vpos move1",
    )
    expected_scrolls += 1
    d.step(touch_up(0, 0.25, 0.35), [], label="scroll vpos up0")
    d.step(touch_up(1, 0.75, 0.35), [], label="scroll vpos up1")

    # Horizontal positive: centroid x 120 -> 152, dx=+32.
    d.step(
        touch_down(0, 0.25, 0.5),
        [
            {"action": "pointer_move", "x": 80, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="scroll hpos down0",
    )
    d.step(touch_down(1, 0.5, 0.5), [], label="scroll hpos down1")
    d.step(touch_move(0, 0.35, 0.5), [], label="scroll hpos move0")
    d.step(
        touch_move(1, 0.6, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(32, 0),
        ],
        label="scroll hpos move1",
    )
    expected_scrolls += 1
    d.step(touch_up(0, 0.35, 0.5), [], label="scroll hpos up0")
    d.step(touch_up(1, 0.6, 0.5), [], label="scroll hpos up1")

    # Horizontal negative: centroid x 200 -> 168, dx=-32.
    d.step(
        touch_down(0, 0.75, 0.5),
        [
            {"action": "pointer_move", "x": 240, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="scroll hneg down0",
    )
    d.step(touch_down(1, 0.5, 0.5), [], label="scroll hneg down1")
    d.step(touch_move(0, 0.65, 0.5), [], label="scroll hneg move0")
    d.step(
        touch_move(1, 0.4, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(-32, 0),
        ],
        label="scroll hneg move1",
    )
    expected_scrolls += 1
    d.step(touch_up(0, 0.65, 0.5), [], label="scroll hneg up0")
    d.step(touch_up(1, 0.4, 0.5), [], label="scroll hneg up1")
    d.group_check(
        "m5_fake_sink_two_finger_scroll",
        "two-finger multi-touch emits scroll JSONL with signed deltas: "
        "vertical -24/+24 and horizontal +32/-32; pointer button released on gesture, no click",
    )

    # ---- leave keys+button held, Bye -> release_all clears them ----
    d.step(
        key_obj(30, "down", ["shift"], 100),
        [key_action(30, "down", ["shift"])],
        label="release key A down",
    )
    expected_keys += 1
    d.step(
        key_obj(31, "down", [], 101),
        [key_action(31, "down", [])],
        label="release key S down",
    )
    expected_keys += 1
    d.step(
        touch_down(0, 0.5, 0.5, modifiers=["ctrl"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["ctrl"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="release touch down held",
    )
    d.group_check(
        "m5_fake_sink_steps",
        f"sent={d.sent} rejected={d.rejected} keys_expected={expected_keys} "
        f"scroll_events_expected={expected_scrolls}",
    )

    emit(
        "PASS" if wait_for_stats_line(host, sid, 4.0) else "FAIL",
        "m5_fake_sink_stats_interval_marker",
        f"input stats line for session={sid} includes keys=/scroll_events=",
    )

    rc = m4.finish_bye(host, s, expect_exit=True)
    log = host.read_log()
    emit(
        "PASS" if rc == 0 and "cleanup complete" in log else "FAIL",
        "m5_fake_sink_host_exit",
        f"exit_after_bye rc={rc} cleanup_complete={'cleanup complete' in log}",
    )
    emit(
        "PASS"
        if f"input: released session={sid} contacts=1 reason=bye" in log
        else "FAIL",
        "m5_fake_sink_release_bye",
        f"input: released session={sid} contacts=1 reason=bye (touch contact active; keys held)",
    )

    actions = check_actions_seq(host.actions_path, "m5_fake_sink_seq_session", sid)
    key_actions = [a for a in actions if a.get("action") == "key"]
    scroll_actions = [a for a in actions if a.get("action") == "scroll"]
    emit(
        "PASS"
        if len(key_actions) == expected_keys and len(scroll_actions) == expected_scrolls
        else "FAIL",
        "m5_fake_sink_action_counts",
        f"key_actions={len(key_actions)} expected={expected_keys} "
        f"scroll_actions={len(scroll_actions)} expected={expected_scrolls} "
        f"total_actions={len(actions)}",
    )
    last = actions[-1] if actions else None
    emit(
        "PASS"
        if last is not None
        and last.get("action") == "release_all"
        and last.get("reason") == "bye"
        else "FAIL",
        "m5_fake_sink_release_all_last",
        f"last_action={last}",
    )
    summary = check_summary_m5(
        "m5_fake_sink_counters",
        log,
        sid,
        events=d.sent,
        rejected=d.rejected,
        accepted=d.sent - d.rejected,
        suppressed=0,
        dropped=0,
        keys=expected_keys,
        scroll_events=expected_scrolls,
        detail="(keys+scroll+modifiers+invalid key lines; bye release)",
    )
    if summary is not None:
        emit(
            "PASS"
            if summary["latency_avg_ms"] <= 10.0 and summary["latency_max_ms"] <= 50.0
            else "WARN",
            "m5_fake_sink_latency_targets",
            f"actual avg={summary['latency_avg_ms']:.3f}ms max={summary['latency_max_ms']:.3f}ms "
            f"targets avg<=10ms max<=50ms",
        )
    stats_lines = stats_for(log, sid)
    emit(
        "PASS" if stats_lines else "FAIL",
        "m5_fake_sink_stats_markers",
        f"stats_intervals={len(stats_lines)} summary_present={summary is not None}",
    )
    ctx.write_metrics(
        "m5_fake_sink_main",
        {
            "session": sid,
            "actions": len(actions),
            "key_actions": len(key_actions),
            "scroll_actions": len(scroll_actions),
            "sent": d.sent,
            "summary": summary,
            "stats_intervals": len(stats_lines),
        },
    )

    # ---- fake-sink --stats-file no schema change/no secret ----
    if host.stats_path and host.stats_path.exists():
        stext = host.stats_path.read_text(errors="replace")
        smode = stat.S_IMODE(host.stats_path.stat().st_mode)
        leak = host.token in stext or bool(
            re.search(
                r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])",
                stext,
            )
        )
        has_input = bool(re.search(r'"input"', stext))
        emit(
            "PASS" if smode == 0o600 and not leak and not has_input else "FAIL",
            "m5_fake_sink_stats_file",
            f"mode={oct(smode)} token_or_secret_present={leak} input_field_present={has_input} "
            f"bytes={len(stext)}",
        )
    else:
        emit("FAIL", "m5_fake_sink_stats_file", "stats file missing")

    # ---- release_all on disconnect + reconnect fresh state (keys and scroll) ----
    rhost = m4.HostRun(
        ctx,
        "fake-release",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=30,
    )
    rhost.start()
    s1 = open_m5_session(rhost, "full")
    check_grant_m5(
        "m5_fake_release_grant",
        s1.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    sid1 = s1.session_id
    m4.ready_session(rhost, s1)
    d1 = m4.Driver(rhost, s1, ctx)
    d1.step(
        key_obj(30, "down", ["shift"]),
        [key_action(30, "down", ["shift"])],
        label="release disconnect key down",
    )
    d1.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="release disconnect touch down0",
    )
    d1.step(touch_down(1, 0.5, 0.6), [], label="release disconnect touch down1")
    d1.step(touch_move(0, 0.5, 0.4), [], label="release disconnect move0")
    d1.step(
        touch_move(1, 0.5, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(0, -24),
        ],
        label="release disconnect move1 scroll",
    )
    d1.group_check(
        "m5_fake_release_disconnect_setup",
        "session1: key down held, primary touch pressed, two-finger scroll emitted "
        "(keys=1 scroll_events=1) before abrupt disconnect",
    )
    if s1.reader is not None:
        s1.reader.close()
    else:
        try:
            s1.sock.close()
        except OSError:
            pass
    disconn_ok = rhost.wait_log(
        f"input: released session={sid1} contacts=2 reason=disconnect", timeout=4.0
    )
    rhost.wait_log(f"input summary: session={sid1}", timeout=2.0)
    log_d1 = rhost.read_log()
    actions_d1 = m4.read_actions(rhost.actions_path)
    last_d1 = actions_d1[-1] if actions_d1 else None
    emit(
        "PASS"
        if disconn_ok
        and last_d1 is not None
        and last_d1.get("action") == "release_all"
        and last_d1.get("reason") == "disconnect"
        else "FAIL",
        "m5_fake_release_disconnect",
        f"released contacts=2 reason=disconnect last_action={last_d1}",
    )
    sum1 = check_summary_m5(
        "m5_fake_release_disconnect_counters",
        log_d1,
        sid1,
        events=d1.sent,
        rejected=0,
        accepted=d1.sent,
        suppressed=0,
        dropped=0,
        keys=1,
        scroll_events=1,
        detail="(keys+scroll state active at disconnect; release_all clears)",
    )
    time.sleep(0.15)
    emit(
        "PASS"
        if len(m4.read_actions(rhost.actions_path)) == len(actions_d1)
        else "FAIL",
        "m5_fake_release_no_actions_after_disconnect",
        f"actions stable at {len(actions_d1)}",
    )

    # Reconnect fresh: key state and scroll accumulators reset; Bye releases active.
    s2 = open_m5_session(rhost, "full")
    sid2 = s2.session_id
    check_grant_m5(
        "m5_fake_release_reconnect_grant",
        s2.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    m4.ready_session(rhost, s2)
    d2 = m4.Driver(rhost, s2, ctx)
    d2.step(
        key_obj(30, "down", []),
        [key_action(30, "down", [])],
        label="reconnect key Q down",
    )
    d2.step(
        key_obj(31, "down", []),
        [key_action(31, "down", [])],
        label="reconnect key S down",
    )
    d2.step(
        touch_down(0, 0.25, 0.25),
        [
            {"action": "pointer_move", "x": 80, "y": 60},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="reconnect scroll down0",
    )
    d2.step(touch_down(1, 0.75, 0.25), [], label="reconnect scroll down1")
    d2.step(touch_move(0, 0.25, 0.35), [], label="reconnect scroll move0")
    d2.step(
        touch_move(1, 0.75, 0.35),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(0, 24),
        ],
        label="reconnect scroll move1 fresh positive delta",
    )
    d2.step(touch_up(0, 0.25, 0.35), [], label="reconnect scroll up0")
    d2.step(touch_up(1, 0.75, 0.35), [], label="reconnect scroll up1")
    d2.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="reconnect held touch down",
    )
    d2.group_check(
        "m5_fake_release_reconnect_steps",
        "session2 fresh: key down works, scroll accumulator reset (fresh +24 dy), "
        "new pointer press works; keys/buttons active before Bye",
    )
    m4.finish_bye(rhost, s2, expect_exit=False)
    rhost.wait_log(f"input summary: session={sid2}", timeout=2.0)
    log_after = rhost.read_log()
    actions_all = m4.read_actions(rhost.actions_path)
    last_all = actions_all[-1] if actions_all else None
    emit(
        "PASS"
        if f"input: released session={sid2} contacts=1 reason=bye" in log_after
        and last_all is not None
        and last_all.get("action") == "release_all"
        and last_all.get("reason") == "bye"
        else "FAIL",
        "m5_fake_release_bye",
        f"released contacts=1 reason=bye last_action={last_all}",
    )
    sum2 = check_summary_m5(
        "m5_fake_release_reconnect_counters",
        log_after,
        sid2,
        events=d2.sent,
        rejected=0,
        accepted=d2.sent,
        suppressed=0,
        dropped=0,
        keys=2,
        scroll_events=1,
        detail="(fresh session after disconnect; keys/buttons/scroll cleared then re-used)",
    )
    check_actions_seq(rhost.actions_path, "m5_fake_release_seq_monotonic")
    rc_r, elapsed_r = m4.stop_host_sigint(rhost, "m5_fake_release_stop_sigint")
    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "m5_fake_release_state_cleaned",
        f"state.json absent after SIGINT stop (rc={rc_r}, elapsed_s={elapsed_r:.2f})",
    )
    ctx.write_metrics(
        "m5_fake_release",
        {
            "session1": sid1,
            "session2": sid2,
            "summary1": sum1,
            "summary2": sum2,
            "actions": len(actions_all),
        },
    )


# ---------------------------------------------------------------------------
# capability mode
# ---------------------------------------------------------------------------
def scenario_capability(ctx):
    fps = 10
    host = m4.HostRun(
        ctx,
        "cap-matrix",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=30,
    )
    host.start()
    log0 = host.read_log()
    expected_backend = (
        "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "keyboard=on gesture=scroll max_contacts=10 status=ready reason=fake-sink"
    )
    emit(
        "PASS" if expected_backend in log0 else "FAIL",
        "m5_capability_backend_ready",
        "fake sink ready touch+pen+eraser+keyboard gesture=scroll",
    )

    # 1) full grant incl keyboard, valid key down/repeat/up + malformed key lines
    s1 = open_m5_session(host, "full")
    check_grant_m5(
        "m5_capability_full_grant",
        s1.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    sid1 = s1.session_id
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={sid1} touch=on pen=on eraser=on "
            "max_contacts=10 keyboard=on gesture=scroll"
        )
        else "FAIL",
        "m5_capability_full_session_marker",
        f"session={sid1} keyboard=on gesture=scroll",
    )
    snap1 = m4.ready_session(host, s1)
    m4.check_video_framing(
        "m5_capability_video_framing_unchanged", s1.stream_start, snap1, fps=fps
    )
    d1 = m4.Driver(host, s1, ctx)
    d1.step(
        key_obj(30, "down", ["shift", "ctrl"]),
        [key_action(30, "down", ["shift", "ctrl"])],
        label="cap full key down",
    )
    d1.step(
        key_obj(30, "repeat", ["shift", "ctrl"]),
        [key_action(30, "repeat", ["shift", "ctrl"])],
        label="cap full key repeat",
    )
    d1.step(
        key_obj(30, "up", []),
        [key_action(30, "up", [])],
        label="cap full key up",
    )
    frames_before_bad = s1.reader.snapshot()["frames"]
    d1.reject(key_obj(0, "down"), label="cap invalid keycode 0")
    d1.reject(key_obj(768, "down"), label="cap invalid keycode 768")
    d1.reject(
        {"type": "key", "keycode": "a", "phase": "down"},
        label="cap wrong keycode type",
    )
    d1.reject(
        {"type": "key", "keycode": 30, "phase": "wiggle"},
        label="cap unknown key phase",
    )
    frames_after_bad = m4.wait_more_frames(s1, frames_before_bad, 3.0)["frames"]
    d1.group_check(
        "m5_capability_full_key_actions",
        f"key down/repeat/up actions; 4 malformed/invalid key lines rejected; "
        f"frames {frames_before_bad}->{frames_after_bad} (video continues)",
    )
    m4.finish_bye(host, s1)
    log1 = host.read_log()
    sum1 = check_summary_m5(
        "m5_capability_full_counters",
        log1,
        sid1,
        events=d1.sent,
        rejected=4,
        accepted=3,
        suppressed=0,
        dropped=0,
        keys=3,
        scroll_events=0,
        detail="(3 valid keys + 4 rejected key lines)",
    )
    emit(
        "PASS"
        if f"input: released session={sid1} contacts=0 reason=bye" in log1
        else "FAIL",
        "m5_capability_full_release_bye",
        f"session={sid1} reason=bye",
    )

    # 2) M4-style client hello.input WITHOUT keyboard -> keyboard not granted
    s2 = open_m5_session(
        host,
        {"version": 1, "touch": True, "pen": True, "max_contacts": 10},
    )
    check_grant_m5(
        "m5_capability_keyboard_not_requested_grant",
        s2.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=False,
        max_contacts=10,
    )
    sid2 = s2.session_id
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={sid2} touch=on pen=on eraser=on "
            "max_contacts=10 keyboard=off gesture=scroll"
        )
        else "FAIL",
        "m5_capability_keyboard_not_requested_marker",
        f"session={sid2} keyboard=off gesture=scroll",
    )
    m4.ready_session(host, s2)
    d2 = m4.Driver(host, s2, ctx)
    d2.reject(key_obj(30, "down"), label="key rejected when keyboard=false")
    d2.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch still granted down",
    )
    d2.step(
        touch_up(0, 0.5, 0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="touch still granted up",
    )
    d2.group_check(
        "m5_capability_keyboard_granted_only_when_requested",
        "keyboard=false in grant when hello.input omits keyboard; key line rejected; "
        "touch remains granted and acts; gesture=scroll",
    )
    m4.finish_bye(host, s2)
    log2 = host.read_log()
    sum2 = check_summary_m5(
        "m5_capability_keyboard_not_requested_counters",
        log2,
        sid2,
        events=d2.sent,
        rejected=1,
        accepted=2,
        suppressed=0,
        dropped=0,
        keys=0,
        scroll_events=0,
        detail="(key without grant rejected; touch accepted)",
    )
    s2_actions = actions_for_session(host.actions_path, sid2)
    emit(
        "PASS"
        if not any(a.get("action") == "key" for a in s2_actions)
        and any(a.get("action") == "pointer_move" for a in s2_actions)
        else "FAIL",
        "m5_capability_keyboard_not_requested_no_key_actions",
        f"session={sid2} actions={len(s2_actions)} key_actions=0 pointer_moves>0",
    )

    # 3) keyboard-only request -> stream_start.input emitted with keyboard=true
    s3 = open_m5_session(
        host,
        {
            "version": 1,
            "touch": False,
            "pen": False,
            "keyboard": True,
            "max_contacts": 10,
        },
    )
    sid3 = s3.session_id
    start_input3 = s3.stream_start.get("input")
    check_grant_m5(
        "m5_capability_keyboard_only_grant",
        s3.grant,
        touch=False,
        pen=False,
        eraser=False,
        keyboard=True,
        max_contacts=10,
    )
    emit(
        "PASS"
        if isinstance(start_input3, dict) and start_input3.get("keyboard") is True
        else "FAIL",
        "m5_capability_keyboard_only_start_input_present",
        f"stream_start.input={start_input3}",
    )
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={sid3} touch=off pen=off eraser=off "
            "max_contacts=10 keyboard=on gesture=off"
        )
        else "FAIL",
        "m5_capability_keyboard_only_session_marker",
        f"session={sid3} touch=off pen=off eraser=off keyboard=on gesture=off",
    )
    snap3 = m4.ready_session(host, s3)
    emit(
        "PASS" if snap3["frames"] >= 1 else "FAIL",
        "m5_capability_keyboard_only_video",
        f"keyboard-only grant streams video frames={snap3['frames']}",
    )
    d3 = m4.Driver(host, s3, ctx)
    d3.step(
        key_obj(28, "down", ["ctrl"]),
        [key_action(28, "down", ["ctrl"])],
        label="keyboard-only key down",
    )
    d3.step(
        key_obj(28, "up", []),
        [key_action(28, "up", [])],
        label="keyboard-only key up",
    )
    d3.reject(touch_down(0, 0.5, 0.5), label="touch rejected in keyboard-only grant")
    d3.group_check(
        "m5_capability_keyboard_only_actions",
        "keyboard-only grant: key down/up actions work; ungranted touch rejected; "
        "video frames continue",
    )
    m4.finish_bye(host, s3)
    log3 = host.read_log()
    sum3 = check_summary_m5(
        "m5_capability_keyboard_only_counters",
        log3,
        sid3,
        events=d3.sent,
        rejected=1,
        accepted=2,
        suppressed=0,
        dropped=0,
        keys=2,
        scroll_events=0,
        detail="(keyboard-only grant; touch rejected)",
    )
    s3_actions = actions_for_session(host.actions_path, sid3)
    emit(
        "PASS"
        if any(a.get("action") == "key" for a in s3_actions)
        and not any(
            a.get("action") in ("pointer_move", "scroll", "tablet")
            for a in s3_actions
        )
        else "FAIL",
        "m5_capability_keyboard_only_no_pointer_actions",
        f"session={sid3} actions={len(s3_actions)} key_actions>0 pointer/scroll/tablet=0",
    )

    # 4) old client (no hello.input) -> no grant/no keyboard, video streams
    s4 = open_m5_session(host, "old")
    sid4 = s4.session_id
    check_grant_m5(
        "m5_capability_old_client_no_grant",
        s4.grant,
        touch=False,
        pen=False,
        eraser=False,
        keyboard=False,
        max_contacts=0,
        expected_present=False,
    )
    emit(
        "PASS"
        if "input" not in s4.stream_start
        else "FAIL",
        "m5_capability_old_client_stream_start_no_input",
        f"stream_start keys={sorted(s4.stream_start)} has_input={'input' in s4.stream_start}",
    )
    snap4 = m4.ready_session(host, s4)
    m4.send_line(s4, key_obj(30, "down"))
    snap4b = m4.wait_more_frames(s4, snap4["frames"], 3.0)
    emit(
        "PASS"
        if snap4b["frames"] > snap4["frames"]
        and summary_for(host.read_log(), sid4) is None
        and f"input: session session={sid4}" not in host.read_log()
        and "input: rejected reason=input not granted" in host.read_log()
        else "FAIL",
        "m5_capability_old_client_video_and_ungranted_key",
        f"frames {snap4['frames']}->{snap4b['frames']} no session/summary, "
        f"rate-limited input not granted logged; old client receives no keyboard grant",
    )
    m4.finish_bye(host, s4)
    emit(
        "PASS"
        if not any(
            a.get("action") == "key"
            for a in actions_for_session(host.actions_path, sid4)
        )
        else "FAIL",
        "m5_capability_old_client_no_key_actions",
        f"session={sid4} key_actions=0",
    )

    # 5) key before ready (after grant) -> rejected/counted, never acts
    s5 = open_m5_session(host, "full", ready=False, start_reader=False)
    sid5 = s5.session_id
    check_grant_m5(
        "m5_capability_before_ready_grant",
        s5.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    m4.send_line(s5, key_obj(30, "down"))
    m4.send_obj(s5, {"type": "ready"})
    s5.reader = m4.MediaReader(s5.sock)
    s5.reader.start()
    m4.ready_session(host, s5)
    time.sleep(0.15)
    m4.finish_bye(host, s5)
    log5 = host.read_log()
    sum5 = check_summary_m5(
        "m5_capability_key_before_ready_counters",
        log5,
        sid5,
        events=1,
        rejected=1,
        accepted=0,
        suppressed=0,
        dropped=0,
        keys=0,
        scroll_events=0,
        detail="(key down before ready rejected)",
    )
    s5_actions = [
        a
        for a in actions_for_session(host.actions_path, sid5)
        if a.get("action") != "release_all"
    ]
    emit(
        "PASS" if sum5 is not None and not s5_actions else "FAIL",
        "m5_capability_key_before_ready_no_actions",
        f"session={sid5} clean_actions={len(s5_actions)} (only release_all allowed)",
    )

    # stop matrix host
    m4.stop_host_sigint(host, "m5_capability_matrix_stop_sigint")
    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "m5_capability_matrix_state_cleaned",
        "state.json absent after SIGINT stop",
    )
    ctx.write_metrics(
        "m5_capability_matrix",
        {
            "sessions": [sid1, sid2, sid3, sid4, sid5],
            "full_summary": sum1,
            "no_keyboard_request_summary": sum2,
            "keyboard_only_summary": sum3,
            "before_ready_summary": sum5,
        },
    )

    # ---- --input off hard disable ----
    offhost = m4.HostRun(
        ctx,
        "cap-input-off",
        extra=["--input", "off"],
        fps=fps,
        once=True,
        seconds=10,
    )
    offhost.start()
    offlog0 = offhost.read_log()
    expected_off = (
        "input: backend touch=unavailable pen=unavailable eraser=no "
        "keyboard=off gesture=off max_contacts=10 status=disabled reason=--input off"
    )
    emit(
        "PASS" if expected_off in offlog0 else "FAIL",
        "m5_capability_input_off_backend",
        f"backend line={expected_off in offlog0}",
    )
    so = open_m5_session(offhost, "full")
    check_grant_m5(
        "m5_capability_input_off_no_grant",
        so.grant,
        touch=False,
        pen=False,
        eraser=False,
        keyboard=False,
        max_contacts=0,
        expected_present=False,
    )
    emit(
        "PASS" if "input" not in so.stream_start else "FAIL",
        "m5_capability_input_off_stream_start_no_input",
        f"has_input={'input' in so.stream_start}",
    )
    snapoff = m4.ready_session(offhost, so)
    m4.send_line(so, key_obj(30, "down"))
    snapoff2 = m4.wait_more_frames(so, snapoff["frames"], 3.0)
    m4.finish_bye(offhost, so, expect_exit=True)
    offlog = offhost.read_log()
    offactions = m4.read_actions(offhost.actions_path)
    emit(
        "PASS"
        if snapoff2["frames"] > snapoff["frames"]
        and not offactions
        and f"input: session session={so.session_id}" not in offlog
        and "input summary:" not in offlog
        and "input: pen mapping=" not in offlog
        and "input: rejected reason=input not granted" in offlog
        else "FAIL",
        "m5_capability_input_off_video_and_no_input",
        f"frames {snapoff['frames']}->{snapoff2['frames']} actions={len(offactions)} "
        f"no session/summary/pen mapping; ungranted key non-fatal; video streams",
    )
    emit(
        "PASS"
        if offhost.actions_path.exists()
        and stat.S_IMODE(offhost.actions_path.stat().st_mode) == 0o600
        and offhost.actions_path.stat().st_size == 0
        else "FAIL",
        "m5_capability_input_off_action_log_empty_0600",
        f"size={offhost.actions_path.stat().st_size if offhost.actions_path.exists() else 'missing'} "
        f"mode={oct(stat.S_IMODE(offhost.actions_path.stat().st_mode)) if offhost.actions_path.exists() else 'missing'}",
    )
    ctx.write_metrics("m5_capability_input_off", {"actions": len(offactions)})

    # ---- --force-no-input keyboard ----
    khost = m4.HostRun(
        ctx,
        "cap-force-keyboard",
        extra=["--force-no-input", "keyboard", "--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=10,
    )
    khost.start()
    klog0 = khost.read_log()
    expected_force_kbd = (
        "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "keyboard=unavailable gesture=scroll max_contacts=10 status=ready "
        "reason=fake-sink force-no-input=keyboard"
    )
    emit(
        "PASS" if expected_force_kbd in klog0 else "FAIL",
        "m5_capability_force_keyboard_backend",
        "forced keyboard unavailable, proactive ready, gesture=scroll",
    )
    sk = open_m5_session(khost, "full")
    check_grant_m5(
        "m5_capability_force_keyboard_grant",
        sk.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=False,
        max_contacts=10,
    )
    sksid = sk.session_id
    emit(
        "PASS"
        if khost.wait_log(
            f"input: session session={sksid} touch=on pen=on eraser=on "
            "max_contacts=10 keyboard=off gesture=scroll"
        )
        else "FAIL",
        "m5_capability_force_keyboard_session_marker",
        f"session={sksid} keyboard=off gesture=scroll",
    )
    snapsk = m4.ready_session(khost, sk)
    dk = m4.Driver(khost, sk, ctx)
    dk.reject(key_obj(30, "down"), label="forced keyboard unavailable key rejected")
    dk.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="forced keyboard touch still works down",
    )
    dk.step(
        touch_up(0, 0.5, 0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="forced keyboard touch still works up",
    )
    dk.group_check(
        "m5_capability_force_keyboard_omitted_video",
        f"grant keyboard=false while touch/pen/eraser remain; key line rejected; "
        f"touch actions work; video frames={snapsk['frames']}",
    )
    m4.finish_bye(khost, sk, expect_exit=True)
    klog = khost.read_log()
    kacts = m4.read_actions(khost.actions_path)
    sumk = check_summary_m5(
        "m5_capability_force_keyboard_counters",
        klog,
        sksid,
        events=dk.sent,
        rejected=1,
        accepted=2,
        suppressed=0,
        dropped=0,
        keys=0,
        scroll_events=0,
        detail="(forced keyboard unavailable; touch accepted)",
    )
    emit(
        "PASS"
        if not any(a.get("action") == "key" for a in kacts)
        and any(a.get("action") == "pointer_move" for a in kacts)
        else "FAIL",
        "m5_capability_force_keyboard_no_key_actions",
        f"key_actions=0 pointer_moves>0 total_actions={len(kacts)}",
    )
    ctx.write_metrics(
        "m5_capability_force_keyboard",
        {"summary": sumk, "actions": len(kacts)},
    )

    # ---- --force-no-input all ----
    ahost = m4.HostRun(
        ctx,
        "cap-force-all",
        extra=["--force-no-input", "all"],
        fps=fps,
        once=True,
        seconds=10,
    )
    ahost.start()
    alog0 = ahost.read_log()
    expected_force_all = (
        "input: backend touch=unavailable pen=unavailable eraser=no "
        "keyboard=unavailable gesture=off max_contacts=10 status=unavailable "
        "reason=fake-sink force-no-input=all"
    )
    emit(
        "PASS" if expected_force_all in alog0 else "FAIL",
        "m5_capability_force_all_backend",
        "forced all unavailable, gesture=off, status=unavailable",
    )
    sa = open_m5_session(ahost, "full")
    check_grant_m5(
        "m5_capability_force_all_no_grant",
        sa.grant,
        touch=False,
        pen=False,
        eraser=False,
        keyboard=False,
        max_contacts=0,
        expected_present=False,
    )
    emit(
        "PASS" if "input" not in sa.stream_start else "FAIL",
        "m5_capability_force_all_stream_start_no_input",
        f"stream_start.input omitted: {'input' not in sa.stream_start}",
    )
    snapa = m4.ready_session(ahost, sa)
    m4.send_line(sa, key_obj(30, "down"))
    m4.send_line(sa, touch_down(0, 0.5, 0.5))
    snapab = m4.wait_more_frames(sa, snapa["frames"], 3.0)
    m4.finish_bye(ahost, sa, expect_exit=True)
    alog = ahost.read_log()
    aacts = m4.read_actions(ahost.actions_path)
    emit(
        "PASS"
        if snapab["frames"] > snapa["frames"]
        and not aacts
        and f"input: session session={sa.session_id}" not in alog
        and "input summary:" not in alog
        and "input: rejected reason=input not granted" in alog
        else "FAIL",
        "m5_capability_force_all_video_no_actions",
        f"frames {snapa['frames']}->{snapab['frames']} actions={len(aacts)} "
        f"no session/summary; key+touch lines non-fatal; video still streams",
    )
    emit(
        "PASS"
        if ahost.actions_path.exists()
        and stat.S_IMODE(ahost.actions_path.stat().st_mode) == 0o600
        and ahost.actions_path.stat().st_size == 0
        else "FAIL",
        "m5_capability_force_all_action_log_empty_0600",
        f"size={ahost.actions_path.stat().st_size if ahost.actions_path.exists() else 'missing'} "
        f"mode={oct(stat.S_IMODE(ahost.actions_path.stat().st_mode)) if ahost.actions_path.exists() else 'missing'}",
    )

    # ---- keyboard-only grant when touch backend is actually unavailable ----
    bhost = m4.HostRun(
        ctx,
        "cap-kbd-only-touch-blocked",
        extra=["--force-no-input", "touch", "--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=10,
    )
    bhost.start()
    blog0 = bhost.read_log()
    expected_blocked_touch = (
        "input: backend touch=unavailable pen=uinput-tablet eraser=yes "
        "keyboard=on gesture=off max_contacts=10 status=ready "
        "reason=fake-sink force-no-input=touch"
    )
    emit(
        "PASS" if expected_blocked_touch in blog0 else "FAIL",
        "m5_capability_kbd_only_touch_unavailable_backend",
        "touch=unavailable, keyboard=on, gesture=off, status=ready",
    )
    sb = open_m5_session(
        bhost,
        {
            "version": 1,
            "touch": True,
            "pen": False,
            "keyboard": True,
            "max_contacts": 10,
        },
    )
    bsid = sb.session_id
    start_input_b = sb.stream_start.get("input")
    check_grant_m5(
        "m5_capability_kbd_only_touch_unavailable_grant",
        sb.grant,
        touch=False,
        pen=False,
        eraser=False,
        keyboard=True,
        max_contacts=10,
    )
    emit(
        "PASS"
        if isinstance(start_input_b, dict) and start_input_b.get("keyboard") is True
        else "FAIL",
        "m5_capability_kbd_only_start_input_present",
        f"touch requested but unavailable; stream_start.input={start_input_b}",
    )
    emit(
        "PASS"
        if bhost.wait_log(
            f"input: session session={bsid} touch=off pen=off eraser=off "
            "max_contacts=10 keyboard=on gesture=off"
        )
        else "FAIL",
        "m5_capability_kbd_only_touch_unavailable_session_marker",
        f"session={bsid} touch=off pen=off eraser=off keyboard=on gesture=off",
    )
    snapb = m4.ready_session(bhost, sb)
    db = m4.Driver(bhost, sb, ctx)
    db.step(
        key_obj(28, "down", []),
        [key_action(28, "down", [])],
        label="touch-blocked kbd-only key down",
    )
    db.step(
        key_obj(28, "up", []),
        [key_action(28, "up", [])],
        label="touch-blocked kbd-only key up",
    )
    db.reject(touch_down(0, 0.5, 0.5), label="touch unavailable rejected")
    db.group_check(
        "m5_capability_kbd_only_touch_unavailable_actions",
        f"keyboard-only grant emitted despite touch unavailable; key actions work; "
        f"touch rejected; video frames={snapb['frames']}",
    )
    m4.finish_bye(bhost, sb, expect_exit=True)
    blog = bhost.read_log()
    sument = check_summary_m5(
        "m5_capability_kbd_only_touch_unavailable_counters",
        blog,
        bsid,
        events=db.sent,
        rejected=1,
        accepted=2,
        suppressed=0,
        dropped=0,
        keys=2,
        scroll_events=0,
        detail="(touch unavailable not granted; keyboard-only grant works)",
    )
    ctx.write_metrics(
        "m5_capability_kbd_only_touch_unavailable",
        {"summary": sument, "stream_start_input": start_input_b},
    )

    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "m5_capability_state_cleaned",
        "state.json absent after all capability host runs",
    )


# ---------------------------------------------------------------------------
# gesture mode
# ---------------------------------------------------------------------------
def scenario_gesture(ctx):
    fps = 10
    host = m4.HostRun(
        ctx,
        "gesture-threshold",
        extra=[
            "--scroll-threshold-px",
            "10",
            "--palm-guard-ms",
            "0",
        ],
        fps=fps,
        once=True,
        seconds=20,
    )
    host.start()
    emit(
        "PASS"
        if "gesture=scroll" in host.read_log() and "status=ready" in host.read_log()
        else "FAIL",
        "m5_gesture_threshold_backend",
        "backend ready keyboard=on gesture=scroll; --scroll-threshold-px 10",
    )
    s = open_m5_session(host, "full")
    check_grant_m5(
        "m5_gesture_threshold_grant",
        s.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    sid = s.session_id
    m4.ready_session(host, s)
    d = m4.Driver(host, s, ctx)

    # One contact remains pointer (move + click), no scroll.
    d.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="one-contact down",
    )
    d.step(
        touch_move(0, 0.25, 0.75),
        [{"action": "pointer_move", "x": 80, "y": 180}],
        label="one-contact move",
    )
    d.step(
        touch_up(0, 0.25, 0.75),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="one-contact up",
    )
    actions_one = actions_for_session(host.actions_path, sid)
    emit(
        "PASS"
        if not any(a.get("action") == "scroll" for a in actions_one)
        else "FAIL",
        "m5_gesture_one_contact_stays_pointer",
        f"one-contact down/move/up -> pointer_move+button only; scroll_actions=0 "
        f"actions={len(actions_one)}",
    )

    # Two contacts below threshold: deadzone accumulates; no scroll until 12px.
    d.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="threshold two-finger down0",
    )
    d.step(touch_down(1, 0.5, 0.6), [], label="threshold two-finger down1")
    d.step(touch_move(0, 0.5, 122.0 / 240.0), [], label="threshold move0 +2px")
    d.step(
        touch_move(1, 0.5, 146.0 / 240.0),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="threshold move1 +2px (accum 2 < 10 deadzone)",
    )
    d.step(touch_move(0, 0.5, 125.0 / 240.0), [], label="threshold move0 +3px")
    d.step(
        touch_move(1, 0.5, 149.0 / 240.0),
        [],
        label="threshold move1 +3px (accum 5 < 10 deadzone)",
    )
    d.step(touch_move(0, 0.5, 132.0 / 240.0), [], label="threshold move0 +7px (accum 8.5)")
    d.step(
        touch_move(1, 0.5, 156.0 / 240.0),
        [scroll_action(0, 12)],
        label="threshold move1 +7px (accum 12 >= 10 -> scroll)",
    )
    d.step(touch_up(0, 0.5, 0.65), [], label="threshold up0")
    d.step(touch_up(1, 0.5, 0.65), [], label="threshold up1")
    d.group_check(
        "m5_gesture_two_contact_threshold_deadzone",
        "--scroll-threshold-px 10: centroid accumulation 2/5/8.5px below threshold emits no "
        "scroll; final 12px emits exactly scroll {dx:0,dy:12}; pointer button released at gesture",
    )
    emit(
        "PASS"
        if wait_for_stats_line(host, sid, 4.0)
        else "FAIL",
        "m5_gesture_threshold_stats_marker",
        f"input stats for session={sid} includes keys=/scroll_events=",
    )
    rc = m4.finish_bye(host, s, expect_exit=True)
    log = host.read_log()
    summary = check_summary_m5(
        "m5_gesture_threshold_counters",
        log,
        sid,
        events=d.sent,
        rejected=0,
        accepted=d.sent,
        suppressed=0,
        dropped=0,
        keys=0,
        scroll_events=1,
        detail="(one contact pointer; 2-finger deadzone then 1 scroll at threshold)",
    )
    actions = check_actions_seq(host.actions_path, "m5_gesture_threshold_seq_session", sid)
    scrolls = [a for a in actions if a.get("action") == "scroll"]
    emit(
        "PASS"
        if rc == 0
        and len(scrolls) == 1
        and scrolls[0].get("dx") == 0
        and scrolls[0].get("dy") == 12
        and "cleanup complete" in log
        else "FAIL",
        "m5_gesture_threshold_exit_and_scroll",
        f"rc={rc} scroll_actions={len(scrolls)} value={scrolls[0] if scrolls else None} "
        f"cleanup_complete={'cleanup complete' in log}",
    )
    ctx.write_metrics(
        "m5_gesture_threshold",
        {"session": sid, "summary": summary, "actions": len(actions), "scrolls": scrolls},
    )

    # ---- palm guard suppresses two-finger scroll while pen in range ----
    phost = m4.HostRun(
        ctx,
        "gesture-palm",
        extra=["--palm-guard-ms", "300"],
        fps=fps,
        once=True,
        seconds=20,
    )
    phost.start()
    ps = open_m5_session(phost, "full")
    check_grant_m5(
        "m5_gesture_palm_grant",
        ps.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    psid = ps.session_id
    m4.ready_session(phost, ps)
    pd = m4.Driver(phost, ps, ctx)
    pd.step(
        m4.input_obj("pen", "hover", 0, 0.5, 0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="palm pen hover",
    )
    pd.suppress(touch_down(0, 0.5, 0.5), label="palm scroll touch down0 during hover")
    pd.suppress(touch_down(1, 0.5, 0.6), label="palm scroll touch down1 during hover")
    pd.suppress(touch_move(0, 0.5, 0.4), label="palm scroll touch move0 during hover")
    pd.suppress(touch_move(1, 0.5, 0.5), label="palm scroll touch move1 during hover")
    pd.step(
        m4.input_obj("pen", "down", 0, 0.5, 0.5, pressure=0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "down",
                "x": 160,
                "y": 120,
                "pressure": 4096,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="palm pen down",
    )
    pd.suppress(touch_down(0, 0.5, 0.5), label="palm scroll touch down0 during pen down")
    pd.suppress(touch_move(0, 0.5, 0.4), label="palm scroll touch move0 during pen down")
    pd.step(
        m4.input_obj("pen", "up", 0, 0.5, 0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "up",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="palm pen up",
    )
    pd.suppress(
        touch_down(0, 0.5, 0.5),
        label="palm scroll touch down inside guard window",
    )
    pre_guard_actions = actions_for_session(phost.actions_path, psid)
    emit(
        "PASS"
        if not any(a.get("action") == "scroll" for a in pre_guard_actions)
        else "FAIL",
        "m5_gesture_palm_guard_suppresses_scroll",
        f"pen in range+guard: suppressed_touch={pd.suppressed} scroll_actions=0 "
        f"(only tablet actions present)",
    )
    time.sleep(0.45)
    pd.step(
        touch_down(0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="after guard touch down0",
    )
    pd.step(touch_down(1, 0.5, 0.6), [], label="after guard touch down1")
    pd.step(touch_move(0, 0.5, 0.4), [], label="after guard move0")
    pd.step(
        touch_move(1, 0.5, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            scroll_action(0, -24),
        ],
        label="after guard move1 scroll",
    )
    pd.step(touch_up(0, 0.5, 0.5), [], label="after guard up0")
    pd.step(touch_up(1, 0.5, 0.5), [], label="after guard up1")
    pd.group_check(
        "m5_gesture_palm_guard_then_scroll",
        "pen hover/down and 300ms guard suppress all two-finger scroll attempts "
        "(7 suppressed touch events, no scroll); after guard two-finger scroll emits dy=-24",
    )
    emit(
        "PASS"
        if wait_for_stats_line(phost, psid, 4.0)
        else "FAIL",
        "m5_gesture_palm_stats_marker",
        f"input stats for session={psid} includes keys=/scroll_events=",
    )
    prc = m4.finish_bye(phost, ps, expect_exit=True)
    plog = phost.read_log()
    psummary = check_summary_m5(
        "m5_gesture_palm_counters",
        plog,
        psid,
        events=pd.sent,
        rejected=0,
        accepted=pd.sent,
        suppressed=pd.suppressed,
        dropped=0,
        keys=0,
        scroll_events=1,
        detail=f"(suppressed expected={pd.suppressed}; scroll resumes after guard)",
    )
    pactions = check_actions_seq(
        phost.actions_path, "m5_gesture_palm_seq_session", psid
    )
    pscrolls = [a for a in pactions if a.get("action") == "scroll"]
    emit(
        "PASS"
        if prc == 0
        and len(pscrolls) == 1
        and pscrolls[0].get("dx") == 0
        and pscrolls[0].get("dy") == -24
        and "cleanup complete" in plog
        else "FAIL",
        "m5_gesture_palm_exit_and_scroll",
        f"rc={prc} scroll_actions={len(pscrolls)} value={pscrolls[0] if pscrolls else None} "
        f"cleanup_complete={'cleanup complete' in plog}",
    )
    ctx.write_metrics(
        "m5_gesture_palm",
        {
            "session": psid,
            "summary": psummary,
            "suppressed_expected": pd.suppressed,
            "actions": len(pactions),
            "scrolls": pscrolls,
        },
    )


# ---------------------------------------------------------------------------
# concurrency mode
# ---------------------------------------------------------------------------
def scenario_concurrency(ctx):
    duration = max(1, ctx.seconds)
    fps = 60
    base_extra = ["--palm-guard-ms", "0"]

    # ---- baseline: old-style client (no hello.input), no input flood ----
    bhost = m4.HostRun(
        ctx,
        "conc-baseline",
        extra=base_extra,
        fps=fps,
        once=True,
        seconds=duration + 12,
    )
    bhost.start()
    bs = open_m5_session(bhost, "old")
    bsid = bs.session_id
    emit(
        "PASS" if bs.grant is None else "FAIL",
        "m5_concurrency_baseline_no_input_grant",
        f"old-style hello (no hello.input) grant={bs.grant!r}",
    )
    m4.ready_session(bhost, bs)
    t0 = time.monotonic()
    while time.monotonic() - t0 < duration:
        time.sleep(0.1)
    bsnap1 = bs.reader.snapshot()
    m4.finish_bye(bhost, bs, expect_exit=True)
    blog = bhost.read_log()
    b_intervals, b_summary = m4.parse_stream_metrics(blog)
    b_mean = (
        sum(i["send_fps"] for i in b_intervals) / len(b_intervals)
        if b_intervals
        else (b_summary["send_fps"] if b_summary else 0.0)
    )
    emit(
        "PASS"
        if b_summary is not None
        and 58.0 <= b_summary["send_fps"] <= 62.0
        and 58.0 <= b_mean <= 62.0
        and b_summary["capture_drops"] == 0
        and all(i["capture_drops"] == 0 for i in b_intervals)
        and not m4.host_log_has_error(blog)
        else "FAIL",
        "m5_concurrency_baseline_video",
        f"frames={bsnap1['frames']} summary_send_fps="
        f"{b_summary['send_fps'] if b_summary else float('nan'):.2f} "
        f"interval_mean_send_fps={b_mean:.2f} intervals={len(b_intervals)} "
        f"capture_drops={b_summary['capture_drops'] if b_summary else None} "
        f"elapsed_s={b_summary['elapsed_s'] if b_summary else float('nan'):.2f}",
    )

    # ---- flood: keys + mixed touch/pen input + two-finger scroll ----
    fhost = m4.HostRun(
        ctx,
        "conc-flood",
        extra=base_extra,
        fps=fps,
        once=True,
        seconds=duration + 12,
    )
    fhost.start()
    fs = open_m5_session(fhost, "full")
    fsid = fs.session_id
    check_grant_m5(
        "m5_concurrency_flood_grant",
        fs.grant,
        touch=True,
        pen=True,
        eraser=True,
        keyboard=True,
        max_contacts=10,
    )
    m4.ready_session(fhost, fs)

    interval_ticks = 0.05
    total_ticks = int(round(duration / interval_ticks))
    burst_tick = total_ticks // 2
    invalid_ticks = {
        min(total_ticks - 2, max(1, int(total_ticks * f)))
        for f in (0.15, 0.32, 0.48, 0.66, 0.84)
    }
    invalid_payloads = [
        '{"type":"key","keycode":0,"phase":"down"}\n',
        '{"type":"key","keycode":768,"phase":"down"}\n',
        '{"type":"key","keycode":"a","phase":"down"}\n',
        '{"type":"key","keycode":30,"phase":"wiggle"}\n',
        '{"type":"input","tool":"touch","phase":"down"\n',
        '{"type":"input","tool":"finger","phase":"down","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"wiggle","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":11,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":0,"x":NaN,"y":0.5}\n',
    ]
    sent_final = 0
    rejected_expected = 0
    suppressed_expected = 0
    scroll_gesture_ticks = 0
    start = time.monotonic()
    next_tick = start

    for tick in range(total_ticks):
        now = time.monotonic()
        if now < next_tick:
            time.sleep(next_tick - now)
        next_tick += interval_ticks
        phase = (tick % 40) / 40.0
        x = 0.5 + 0.45 * math.sin(2 * math.pi * phase)
        y = 0.5 + 0.45 * math.cos(2 * math.pi * phase)
        lines = []
        # Every 5th tick: complete two-finger scroll gesture (contacts 0+1 idle).
        if tick % 5 == 0:
            scroll_gesture_ticks += 1
            for obj in (
                touch_down(0, 0.5, 0.5),
                touch_down(1, 0.5, 0.6),
                touch_move(0, 0.5, 0.4),
                touch_move(1, 0.5, 0.5),
                touch_up(0, 0.5, 0.5),
                touch_up(1, 0.5, 0.5),
            ):
                lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
        # Keyboard: down/repeat/up on one key + down/up on a second key.
        k1 = 30 + (tick % 26)
        k2 = 2 + (tick % 9)
        mods1 = ["shift"] if tick % 2 == 0 else []
        mods2 = ["ctrl", "alt"] if tick % 3 == 0 else []
        for obj in (
            key_obj(k1, "down", mods1),
            key_obj(k1, "repeat", mods1),
            key_obj(k1, "up", []),
            key_obj(k2, "down", mods2),
            key_obj(k2, "up", []),
        ):
            lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
        # Touch/pen flood (M4 pattern) plus occasional palm-priority bursts.
        if tick > 0 and tick % 40 == 0 and tick != burst_tick:
            lines.append(
                json.dumps(m4.input_obj("pen", "hover", 0, x, y), separators=(",", ":"))
                + "\n"
            )
            lines.append(
                json.dumps(touch_down(0, x, y), separators=(",", ":")) + "\n"
            )
            lines.append(
                json.dumps(
                    touch_move(0, x * 0.9, y * 0.9), separators=(",", ":")
                )
                + "\n"
            )
            lines.append(
                json.dumps(
                    m4.input_obj("pen", "down", 0, x, y, pressure=0.4),
                    separators=(",", ":"),
                )
                + "\n"
            )
            lines.append(
                json.dumps(
                    m4.input_obj("pen", "up", 0, x, y), separators=(",", ":")
                )
                + "\n"
            )
            suppressed_expected += 2
        else:
            touch = [
                touch_down(
                    0,
                    x,
                    y,
                    modifiers=["shift"] if tick % 5 == 0 else [],
                ),
                touch_move(0, x + 0.01, y + 0.01),
                touch_move(0, x - 0.01, y + 0.01),
                touch_move(0, x - 0.01, y - 0.01),
                touch_move(0, x + 0.01, y - 0.01),
                m4.input_obj(
                    "touch",
                    "cancel" if tick % 5 == 4 else "up",
                    0,
                    x,
                    y,
                ),
            ]
            for obj in touch:
                lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
            if tick % 5 == 4:
                tool = "eraser" if tick % 20 == 4 else "pen"
                pen = [m4.input_obj("pen", "hover", 0, x, y)]
                pen.append(
                    m4.input_obj(tool, "down", 0, x, y, pressure=0.25)
                )
                for j in range(9):
                    pen.append(
                        m4.input_obj(
                            tool,
                            "move",
                            0,
                            (x + 0.05 * j / 9) % 1.0,
                            (y - 0.03 * j / 9) % 1.0,
                            pressure=min(1.0, 0.25 + 0.05 * j),
                        )
                    )
                pen.append(m4.input_obj(tool, "cancel", 0, x, y))
            else:
                pen = [m4.input_obj("pen", "down", 0, x, y, pressure=0.5)]
                for j in range(10):
                    pen.append(
                        m4.input_obj(
                            "pen",
                            "move",
                            0,
                            (x + 0.04 * j / 10) % 1.0,
                            (y + 0.02 * j / 10) % 1.0,
                            pressure=min(1.0, 0.5 + 0.03 * j),
                        )
                    )
                pen.append(m4.input_obj("pen", "up", 0, x, y))
            for obj in pen:
                lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
        if tick in invalid_ticks:
            lines.append(invalid_payloads[tick % len(invalid_payloads)])
            rejected_expected += 1
        if tick == burst_tick:
            lines.append(
                '{"type":"input","tool":"touch","phase":"cancel","contact":9,"x":0.5,"y":0.5}\n'
                * 4500
            )
        payload = "".join(lines).encode("utf-8")
        sent_final += payload.count(b"\n")
        fs.sock.sendall(payload)

    time.sleep(0.7)
    m4.finish_bye(fhost, fs, expect_exit=True)
    flog = fhost.read_log()
    factions = m4.read_actions(fhost.actions_path)
    fsummary = summary_for(flog, fsid)
    fstats = stats_for(flog, fsid)
    f_intervals, f_summary = m4.parse_stream_metrics(flog)
    fs_actions = actions_for_session(fhost.actions_path, fsid)
    key_actions = [a for a in fs_actions if a.get("action") == "key"]
    scroll_actions = [a for a in fs_actions if a.get("action") == "scroll"]

    count_input_sessions = flog.count(f"input: session session={fsid}")
    last_action = factions[-1] if factions else None
    emit(
        "PASS"
        if count_input_sessions == 1
        and last_action is not None
        and last_action.get("action") == "release_all"
        and last_action.get("reason") == "bye"
        else "FAIL",
        "m5_concurrency_single_session_and_release",
        f"input_session_markers={count_input_sessions} actions={len(factions)} "
        f"last_action={last_action}",
    )

    if fsummary is not None:
        errs = []
        if fsummary["events"] != sent_final:
            errs.append(f"events={fsummary['events']} sent={sent_final}")
        if fsummary["rejected"] != rejected_expected:
            errs.append(
                f"rejected={fsummary['rejected']} expected={rejected_expected}"
            )
        if fsummary["suppressed_touch"] != suppressed_expected:
            errs.append(
                f"suppressed_touch={fsummary['suppressed_touch']} "
                f"expected={suppressed_expected}"
            )
        if fsummary["keys"] != len(key_actions):
            errs.append(
                f"keys={fsummary['keys']} key_actions={len(key_actions)}"
            )
        if fsummary["scroll_events"] != len(scroll_actions):
            errs.append(
                f"scroll_events={fsummary['scroll_events']} "
                f"scroll_actions={len(scroll_actions)}"
            )
        if fsummary["keys"] <= 0:
            errs.append("keys counter not exercised (expected >0)")
        if fsummary["scroll_events"] <= 0:
            errs.append("scroll_events counter not exercised (expected >0)")
        if (
            fsummary["accepted"] + fsummary["rejected"] + fsummary["dropped"]
            != fsummary["events"]
        ):
            errs.append(
                "accounting accepted+rejected+dropped="
                f"{fsummary['accepted'] + fsummary['rejected'] + fsummary['dropped']} "
                f"!= events={fsummary['events']}"
            )
        if fsummary["dropped"] <= 0:
            errs.append("expected rate/queue drops >0 from 4500-line burst")
        if fsummary["dropped"] > fsummary["events"]:
            errs.append(f"dropped={fsummary['dropped']} > events={fsummary['events']}")
        if not (
            0.0
            <= fsummary["latency_avg_ms"]
            <= fsummary["latency_max_ms"]
        ):
            errs.append(
                f"latency invalid avg={fsummary['latency_avg_ms']} "
                f"max={fsummary['latency_max_ms']}"
            )
        if f_summary is None or not (58.0 <= f_summary["send_fps"] <= 62.0):
            errs.append(
                f"flood_send_fps={f_summary['send_fps'] if f_summary else None}"
            )
        emit(
            "PASS" if not errs else "FAIL",
            "m5_concurrency_input_key_scroll_counters",
            f"sent_lines={sent_final} events={fsummary['events']} "
            f"accepted={fsummary['accepted']} rejected={fsummary['rejected']} "
            f"(expected {rejected_expected}) dropped={fsummary['dropped']} "
            f"suppressed_touch={fsummary['suppressed_touch']} "
            f"(expected {suppressed_expected}) keys={fsummary['keys']} "
            f"(key_actions={len(key_actions)}) scroll_events={fsummary['scroll_events']} "
            f"(scroll_actions={len(scroll_actions)}) latency_avg_ms="
            f"{fsummary['latency_avg_ms']:.3f} latency_max_ms="
            f"{fsummary['latency_max_ms']:.3f} stats_intervals={len(fstats)}"
            + (f" errors={errs}" if errs else ""),
        )
        emit(
            "PASS"
            if fsummary["latency_avg_ms"] <= 10.0
            and fsummary["latency_max_ms"] <= 50.0
            else "WARN",
            "m5_concurrency_latency_targets",
            f"actual avg={fsummary['latency_avg_ms']:.3f}ms "
            f"max={fsummary['latency_max_ms']:.3f}ms targets avg<=10ms max<=50ms",
        )
    else:
        emit(
            "FAIL",
            "m5_concurrency_input_key_scroll_counters",
            "input summary missing/format invalid for flood session",
        )

    f_mean = (
        sum(i["send_fps"] for i in f_intervals) / len(f_intervals)
        if f_intervals
        else (f_summary["send_fps"] if f_summary else 0.0)
    )
    video_errs = []
    if f_summary is None:
        video_errs.append("flood stream summary missing")
    else:
        if not (58.0 <= f_summary["send_fps"] <= 62.0):
            video_errs.append(f"flood summary send_fps={f_summary['send_fps']:.2f}")
        if not (58.0 <= f_mean <= 62.0):
            video_errs.append(f"flood interval mean send_fps={f_mean:.2f}")
        if f_summary["capture_drops"] != 0:
            video_errs.append(f"flood capture_drops={f_summary['capture_drops']}")
        if any(i["capture_drops"] != 0 for i in f_intervals):
            video_errs.append("flood nonzero interval capture_drops")
        if abs(
            f_summary["send_fps"] - (b_summary["send_fps"] if b_summary else 0.0)
        ) > 2.0:
            video_errs.append(
                f"send_fps delta flood={f_summary['send_fps']:.2f} "
                f"baseline={b_summary['send_fps'] if b_summary else None:.2f}"
            )
        if f_summary["capture_drops"] != (
            b_summary["capture_drops"] if b_summary else -1
        ):
            video_errs.append("capture_drops differs from baseline")
        if m4.host_log_has_error(flog):
            video_errs.append("host log error/panic")
    emit(
        "PASS" if not video_errs else "FAIL",
        "m5_concurrency_video_fps_drops_unaffected",
        f"baseline_send_fps={b_summary['send_fps'] if b_summary else None:.2f} "
        f"flood_send_fps={f_summary['send_fps'] if f_summary else None:.2f} "
        f"flood_interval_mean_send_fps={f_mean:.2f} "
        f"baseline_capture_drops={b_summary['capture_drops'] if b_summary else None} "
        f"flood_capture_drops={f_summary['capture_drops'] if f_summary else None} "
        f"flood_intervals={len(f_intervals)} baseline_intervals={len(b_intervals)} "
        f"host_error={m4.host_log_has_error(flog)}"
        + (f" errors={video_errs}" if video_errs else ""),
    )
    emit(
        "PASS"
        if f_summary is not None
        and b_summary is not None
        and fsummary is not None
        and all(
            i["send_fps"] == i["send_fps"]  # finite
            and i["capture_to_send_avg_ms"] == i["capture_to_send_avg_ms"]
            for i in f_intervals
        )
        else "FAIL",
        "m5_concurrency_stream_summary_valid",
        f"flood_summary={'present' if f_summary else 'missing'} "
        f"baseline_summary={'present' if b_summary else 'missing'} "
        f"input_summary={'present' if fsummary is not None else 'missing'}",
    )
    emit(
        "PASS"
        if not m4.host_log_has_error(flog)
        and not m4.host_log_has_error(blog)
        and "cleanup complete" in flog
        and "cleanup complete" in blog
        and not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "m5_concurrency_cleanup",
        f"flood_cleanup_complete={'cleanup complete' in flog} "
        f"baseline_cleanup_complete={'cleanup complete' in blog} "
        f"state_absent={not (ctx.runtime_dir / 'state.json').exists()} host_errors=0",
    )
    ctx.check_tools_untouched("m5_concurrency_no_real_tools_invoked")
    if factions:
        all_sid = all(a.get("session") == fsid for a in factions)
        seq_mono = all(
            m4.is_int(a.get("seq"))
            and (i == 0 or a["seq"] > factions[i - 1]["seq"])
            for i, a in enumerate(factions)
        )
    else:
        all_sid = False
        seq_mono = False
    emit(
        "PASS" if all_sid and seq_mono else "FAIL",
        "m5_concurrency_actions_session_seq",
        f"actions={len(factions)} all_session={all_sid} "
        f"seq_strictly_increasing={seq_mono}",
    )
    ctx.write_metrics(
        "m5_concurrency",
        {
            "duration_s": duration,
            "fps_target": fps,
            "flood_session": fsid,
            "sent_lines": sent_final,
            "expected_rejected": rejected_expected,
            "expected_suppressed_touch": suppressed_expected,
            "key_actions": len(key_actions),
            "scroll_actions": len(scroll_actions),
            "scroll_gesture_ticks": scroll_gesture_ticks,
            "flood_summary": fsummary,
            "flood_stream_summary": f_summary,
            "baseline_stream_summary": b_summary,
            "flood_interval_mean_send_fps": f_mean,
            "baseline_interval_mean_send_fps": b_mean,
            "flood_actions": len(factions),
            "host_log_has_error": m4.host_log_has_error(flog),
        },
    )


# ---------------------------------------------------------------------------
def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "mode",
        choices=["fake-sink", "capability", "gesture", "concurrency"],
    )
    parser.add_argument("--host-bin", required=True)
    parser.add_argument("--run-dir", required=True)
    parser.add_argument("--runtime-dir", required=True)
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()

    ctx = m4.RunContext(args.host_bin, args.run_dir, args.runtime_dir, args.seconds)
    try:
        if args.mode == "fake-sink":
            scenario_fake_sink(ctx)
        elif args.mode == "capability":
            scenario_capability(ctx)
        elif args.mode == "gesture":
            scenario_gesture(ctx)
        elif args.mode == "concurrency":
            scenario_concurrency(ctx)
    except Exception as exc:  # noqa: BLE001
        emit(
            "FAIL",
            f"{args.mode}_scenario_exception",
            m4.short(m4.redact(f"{type(exc).__name__}: {exc}")),
        )
    finally:
        for host in list(ctx.active_hosts):
            host.cleanup()
    return 0


if __name__ == "__main__":
    sys.exit(main())

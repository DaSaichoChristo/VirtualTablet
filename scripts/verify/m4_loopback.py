#!/usr/bin/env python3
"""Device-free M4 input loopback scenarios for scripts/verify/m4-acceptance.sh.

This helper is owned by the Verification team. It launches ONLY the frozen
vt-host binary in device-free modes:

  --source test-pattern --no-adb --input-sink fake --input-log <run>/<name>.actions.jsonl

It never invokes adb or real Hyprland tools (fake executable shims are passed
and asserted to remain untouched), never opens /dev/uinput or /dev/input, never
moves the real cursor, and signals only host processes it spawned itself.

It prints tab-separated check lines (LEVEL<TAB>name<TAB>detail) consumed by
m4-acceptance.sh's record_tsv, and stores host logs/action logs/stats in the run
directory. It never prints the auth token.
"""

import argparse
import json
import math
import os
import re
import shlex
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

MSG_SPS = 1
MSG_PPS = 2
MSG_FRAME = 3
MSG_JSON = 16
MEDIA_HEADER_SIZE = 16
MAX_MEDIA_PAYLOAD = 16 * 1024 * 1024

TOKEN_RE = re.compile(r"auth token: ([0-9a-f]{32})")
PORT_RE = re.compile(r"listening: 127\.0\.0\.1:(\d+)")

DEVICE = {
    "manufacturer": "Verification",
    "model": "Loopback",
    "android_release": "14",
    "sdk": 34,
    "display_width": 320,
    "display_height": 240,
    "refresh_hz": 60.0,
    "display_mode_width": 320,
    "display_mode_height": 240,
    "supported_refresh_rates": [60.0],
    "preferred_refresh_rate": 60.0,
}


def emit(level, name, detail):
    detail = str(detail).replace("\t", " ").replace("\r", " ").replace("\n", " ")
    print(f"{level}\t{name}\t{detail}", flush=True)


def is_int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def redact(text, token=None):
    token = token or ""
    if token:
        text = text.replace(token, "<redacted-token>")
    text = re.sub(r"auth token: [0-9a-f]{32}", "auth token: <redacted>", text)
    return text


def short(text, limit=240):
    text = " ".join(text.split())
    return text if len(text) <= limit else text[: limit - 3] + "..."


def sanitize_actions_payload(action):
    return {k: v for k, v in action.items() if k not in ("seq", "session")}


class RunContext:
    def __init__(self, host_bin, run_dir, runtime_dir, seconds):
        self.host_bin = str(Path(host_bin).resolve())
        self.run_dir = Path(run_dir)
        self.runtime_dir = Path(runtime_dir)
        self.seconds = int(seconds)
        self.run_dir.mkdir(parents=True, exist_ok=True)
        self.runtime_dir.mkdir(parents=True, exist_ok=True)
        self.commands_path = self.run_dir / "commands.log"
        self.fake_hyprctl = self.run_dir / "fake-hyprctl"
        self.fake_adb = self.run_dir / "fake-adb"
        self.tool_calls = self.run_dir / "forbidden-tools.log"
        self.tool_calls.write_text("")
        self._write_fake_tool(self.fake_hyprctl, "hyprctl")
        self._write_fake_tool(self.fake_adb, "adb")
        self.metrics = {}
        self.active_hosts = []

    def _write_fake_tool(self, path, name):
        body = (
            "#!/bin/sh\n"
            'DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)\n'
            f'printf \'%s %s\\n\' {name} "$*" >> "$DIR/forbidden-tools.log"\n'
            "exit 0\n"
        )
        path.write_text(body)
        path.chmod(0o755)

    def record_command(self, argv):
        line = shlex.join([str(a) for a in argv])
        with self.commands_path.open("a") as fh:
            fh.write(line + "\n")

    def tool_calls_text(self):
        try:
            return self.tool_calls.read_text()
        except OSError:
            return ""

    def check_tools_untouched(self, name):
        calls = self.tool_calls_text().strip()
        emit(
            "PASS" if not calls else "FAIL",
            name,
            "fake adb/hyprctl shims invoked 0 times (host-only --no-adb test-pattern)"
            if not calls
            else f"unexpected tool invocation: {short(calls)}",
        )

    def write_metrics(self, name, data):
        self.metrics[name] = data
        path = self.run_dir / "metrics.json"
        try:
            path.write_text(json.dumps(self.metrics, indent=2, sort_keys=True) + "\n")
        except OSError:
            pass


class HostRun:
    def __init__(
        self,
        ctx,
        name,
        *,
        extra=(),
        fps=10,
        seconds=None,
        once=False,
        stats_file=False,
    ):
        self.ctx = ctx
        self.name = name
        self.log_path = ctx.run_dir / f"{name}.host.log"
        self.actions_path = ctx.run_dir / f"{name}.actions.jsonl"
        self.stats_path = ctx.run_dir / f"{name}.stats.jsonl" if stats_file else None
        cmd = [
            ctx.host_bin,
            "--runtime-dir",
            str(ctx.runtime_dir),
            "--hyprctl",
            str(ctx.fake_hyprctl),
            "--adb",
            str(ctx.fake_adb),
            "start",
            "--source",
            "test-pattern",
            "--no-adb",
            "--port",
            "0",
            "--mode",
            "fixed",
            "--width",
            "320",
            "--height",
            "240",
            "--fps",
            str(fps),
            "--bitrate",
            "400000",
            "--encoder",
            "x264",
            "--stats-interval",
            "1",
            "--input-sink",
            "fake",
            "--input-log",
            str(self.actions_path),
        ]
        if stats_file:
            cmd += ["--stats-file", str(self.stats_path)]
        cmd += [str(a) for a in extra]
        if once:
            cmd.append("--once")
        if seconds is not None:
            cmd += ["--seconds", str(seconds)]
        self.cmd = cmd
        self.proc = None
        self.log_fh = None
        self.token = None
        self.port = None
        self.started_at = None

    def assert_safe_argv(self):
        assert "--input-sink" in self.cmd
        idx = self.cmd.index("--input-sink")
        assert self.cmd[idx + 1] == "fake", "automated helper must use fake sink"
        assert "--input-log" in self.cmd
        assert "--no-adb" in self.cmd
        assert "auto" not in self.cmd[idx : idx + 2]

    def start(self):
        self.assert_safe_argv()
        self.ctx.record_command(self.cmd)
        self.log_fh = open(self.log_path, "wb")
        self.started_at = time.monotonic()
        self.proc = subprocess.Popen(
            self.cmd,
            stdin=subprocess.DEVNULL,
            stdout=self.log_fh,
            stderr=subprocess.STDOUT,
        )
        self.ctx.active_hosts.append(self)
        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                text = self.read_log()
                raise RuntimeError(
                    f"host {self.name} exited rc={self.proc.returncode} before ready: "
                    + short(redact(text[-1200:]))
                )
            text = self.read_log()
            tok = TOKEN_RE.search(text)
            port = PORT_RE.search(text)
            if tok and port:
                self.token = tok.group(1)
                self.port = int(port.group(1))
                return self
            time.sleep(0.02)
        raise RuntimeError(f"host {self.name} did not print token/port within 8s")

    def read_log(self):
        try:
            return self.log_path.read_text(errors="replace")
        except OSError:
            return ""

    def wait_log(self, needle, timeout=4.0, proc=None):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if needle in self.read_log():
                return True
            if proc is not None and proc.poll() is not None:
                return needle in self.read_log()
            time.sleep(0.02)
        return needle in self.read_log()

    def wait_regex(self, regex, timeout=4.0):
        deadline = time.monotonic() + timeout
        pattern = re.compile(regex) if isinstance(regex, str) else regex
        while time.monotonic() < deadline:
            if pattern.search(self.read_log()):
                return True
            time.sleep(0.02)
        return bool(pattern.search(self.read_log()))

    def wait_exit(self, timeout=10.0):
        if self.proc is None:
            raise RuntimeError("host not started")
        try:
            rc = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.kill()
            raise RuntimeError(f"host {self.name} did not exit within {timeout}s")
        finally:
            if self in self.ctx.active_hosts:
                self.ctx.active_hosts.remove(self)
            if self.log_fh is not None:
                try:
                    self.log_fh.flush()
                    self.log_fh.close()
                except OSError:
                    pass
                self.log_fh = None
        return rc

    def send_signal(self, sig):
        if self.proc is not None and self.proc.poll() is None:
            os.kill(self.proc.pid, sig)

    def kill(self):
        if self.proc is not None and self.proc.poll() is None:
            try:
                self.proc.kill()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        if self.log_fh is not None:
            try:
                self.log_fh.close()
            except OSError:
                pass
            self.log_fh = None

    def cleanup(self):
        if self.proc is not None and self.proc.poll() is None:
            self.send_signal(signal.SIGINT)
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.kill()
        if self in self.ctx.active_hosts:
            self.ctx.active_hosts.remove(self)
        if self.log_fh is not None:
            try:
                self.log_fh.close()
            except OSError:
                pass
            self.log_fh = None


class MediaReader(threading.Thread):
    def __init__(self, sock):
        super().__init__(daemon=True)
        self.sock = sock
        self.stop_evt = threading.Event()
        self.lock = threading.Lock()
        self.counts = {}
        self.frames = 0
        self.bytes = 0
        self.order = []
        self.json_messages = []
        self.error = None
        self.header_error = None
        self._sock_closed = False

    def _recv_exact(self, n):
        data = b""
        while len(data) < n:
            if self.stop_evt.is_set():
                raise EOFError
            try:
                chunk = self.sock.recv(n - len(data))
            except socket.timeout:
                continue
            except OSError as exc:
                raise EOFError from exc
            if not chunk:
                raise EOFError
            data += chunk
        return data

    def run(self):
        try:
            while not self.stop_evt.is_set():
                raw = self._recv_exact(MEDIA_HEADER_SIZE)
                msg_type = raw[0]
                reserved = struct.unpack_from("<H", raw, 2)[0]
                length = struct.unpack_from("<I", raw, 4)[0]
                if msg_type == 0 or reserved != 0 or length > MAX_MEDIA_PAYLOAD:
                    self.header_error = (
                        f"bad media header type={msg_type} reserved={reserved} length={length}"
                    )
                    return
                payload = self._recv_exact(length) if length else b""
                with self.lock:
                    self.counts[msg_type] = self.counts.get(msg_type, 0) + 1
                    if len(self.order) < 128:
                        self.order.append(msg_type)
                    if msg_type == MSG_FRAME:
                        self.frames += 1
                    self.bytes += MEDIA_HEADER_SIZE + length
                    if msg_type == MSG_JSON:
                        try:
                            self.json_messages.append(json.loads(payload.decode("utf-8")))
                        except Exception as exc:  # noqa: BLE001
                            self.json_messages.append({"unparsed": str(exc)})
        except EOFError:
            pass
        except Exception as exc:  # noqa: BLE001
            self.error = str(exc)

    def snapshot(self):
        with self.lock:
            return {
                "counts": dict(self.counts),
                "frames": self.frames,
                "bytes": self.bytes,
                "order": list(self.order),
                "json_messages": list(self.json_messages),
                "error": self.error,
                "header_error": self.header_error,
            }

    def close(self):
        self.stop_evt.set()
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass
        self.join(timeout=1.5)


class SessionError(RuntimeError):
    pass


def recv_message_blocking(sock, timeout=5.0):
    sock.settimeout(timeout)
    raw = b""
    while len(raw) < MEDIA_HEADER_SIZE:
        chunk = sock.recv(MEDIA_HEADER_SIZE - len(raw))
        if not chunk:
            raise SessionError("connection closed before host message")
        raw += chunk
    msg_type = raw[0]
    reserved = struct.unpack_from("<H", raw, 2)[0]
    length = struct.unpack_from("<I", raw, 4)[0]
    if msg_type == 0 or reserved != 0 or length > MAX_MEDIA_PAYLOAD:
        raise SessionError(f"invalid media header type={msg_type} reserved={reserved}")
    payload = b""
    while len(payload) < length:
        chunk = sock.recv(length - len(payload))
        if not chunk:
            raise SessionError("connection closed inside host payload")
        payload += chunk
    return msg_type, payload


def hello_line(host, input_req="default"):
    hello = {
        "type": "hello",
        "protocol": 1,
        "token": host.token,
        "device": DEVICE,
        "codecs": ["h264"],
    }
    if input_req == "default":
        hello["input"] = {"version": 1, "touch": True, "pen": True, "max_contacts": 10}
    elif input_req is not None:
        hello["input"] = input_req
    return json.dumps(hello, separators=(",", ":")) + "\n"


class Session:
    def __init__(self, sock, session_id, grant, stream_start):
        self.sock = sock
        self.session_id = session_id
        self.grant = grant
        self.stream_start = stream_start
        self.reader = None


def open_session(host, input_req="default", raw_hello=None, ready=True, start_reader=True):
    sock = socket.create_connection(("127.0.0.1", host.port), timeout=5.0)
    try:
        line = raw_hello if raw_hello is not None else hello_line(host, input_req)
        sock.sendall(line.encode("utf-8"))
        msg_type, payload = recv_message_blocking(sock)
        if msg_type != MSG_JSON:
            raise SessionError(f"expected MSG_JSON stream_start, got type={msg_type}")
        obj = json.loads(payload.decode("utf-8"))
        if obj.get("type") != "stream_start":
            raise SessionError(f"expected stream_start, got {obj.get('type')!r}")
        session = Session(sock, obj["session_id"], obj.get("input"), obj)
        if ready:
            send_obj(session, {"type": "ready"})
            if start_reader:
                session.reader = MediaReader(sock)
                session.reader.start()
        return session
    except Exception:
        try:
            sock.close()
        except OSError:
            pass
        raise


def send_raw(session, line):
    session.sock.sendall(line.encode("utf-8"))


def send_line(session, obj):
    line = json.dumps(obj, separators=(",", ":")) + "\n"
    session.sock.sendall(line.encode("utf-8"))


def send_obj(session, obj):
    send_line(session, obj)


def ready_session(host, session, timeout=6.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        snap = session.reader.snapshot()
        if snap["frames"] >= 1:
            return snap
        time.sleep(0.02)
    raise SessionError(
        f"no video frame within {timeout}s; reader={session.reader.snapshot()}"
    )


def wait_more_frames(session, base_frames, timeout=3.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        snap = session.reader.snapshot()
        if snap["frames"] > base_frames:
            return snap
        time.sleep(0.02)
    return session.reader.snapshot()


def input_obj(tool, phase, contact, x=0.5, y=0.5, **extra):
    obj = {
        "type": "input",
        "tool": tool,
        "phase": phase,
        "contact": contact,
        "x": x,
        "y": y,
    }
    obj.update(extra)
    return obj


def read_actions(path, strict=True):
    try:
        text = Path(path).read_text(errors="replace")
    except OSError:
        return []
    out = []
    for line in text.splitlines():
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except Exception:
            if strict:
                raise
            continue
        if isinstance(obj, dict):
            out.append(obj)
    return out


def wait_action_count(path, target, timeout=3.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if len(read_actions(path)) >= target:
                return True
        except Exception:
            pass
        time.sleep(0.02)
    try:
        return len(read_actions(path)) >= target
    except Exception:
        return False


class Driver:
    def __init__(self, host, session, ctx):
        self.host = host
        self.session = session
        self.ctx = ctx
        self.actions_path = host.actions_path
        self.sent = 0
        self.rejected = 0
        self.suppressed = 0
        self.errors = []
        self.current_count = len(read_actions(self.actions_path))

    def action_count(self):
        return len(read_actions(self.actions_path))

    def _fail(self, label, expected, actual, total_delta):
        self.errors.append(
            f"{label}: expected={expected} actual={actual} delta={total_delta}"
        )

    def step(self, obj, expected=None, label="step"):
        expected = expected or []
        before = self.action_count()
        send_line(self.session, obj)
        self.sent += 1
        if expected:
            wait_action_count(self.actions_path, before + len(expected), timeout=2.5)
        else:
            time.sleep(0.06)
        actions = read_actions(self.actions_path)
        delta = len(actions) - before
        actual_payloads = [
            sanitize_actions_payload(a) for a in actions[before : before + len(expected)]
        ]
        if delta != len(expected) or actual_payloads != expected:
            self._fail(label, expected, actual_payloads, delta)
        self.current_count = len(actions)
        return actions[before:]

    def reject(self, obj, label="rejected"):
        before = self.action_count()
        send_line(self.session, obj)
        self.sent += 1
        self.rejected += 1
        time.sleep(0.08)
        actions = read_actions(self.actions_path)
        delta = len(actions) - before
        if delta != 0:
            self._fail(label, [], [sanitize_actions_payload(a) for a in actions[before:]], delta)

    def suppress(self, obj, label="suppressed"):
        before = self.action_count()
        send_line(self.session, obj)
        self.sent += 1
        self.suppressed += 1
        time.sleep(0.08)
        actions = read_actions(self.actions_path)
        delta = len(actions) - before
        if delta != 0:
            self._fail(label, [], [sanitize_actions_payload(a) for a in actions[before:]], delta)

    def group_check(self, name, ok_detail):
        if self.errors:
            detail = f"{ok_detail}; errors={len(self.errors)} sample={self.errors[:3]}"
            emit("FAIL", name, detail)
        else:
            emit("PASS", name, ok_detail)
        self.errors = []


def summary_for(log, session_id):
    pattern = re.compile(
        r"^input summary: session="
        + re.escape(session_id)
        + r" events=(\d+) accepted=(\d+) rejected=(\d+) dropped=(\d+) "
        r"suppressed_touch=(\d+) input_latency_avg_ms=([0-9.]+) "
        r"input_latency_max_ms=([0-9.]+)$",
        re.M,
    )
    m = pattern.search(log)
    if not m:
        return None
    return {
        "events": int(m.group(1)),
        "accepted": int(m.group(2)),
        "rejected": int(m.group(3)),
        "dropped": int(m.group(4)),
        "suppressed_touch": int(m.group(5)),
        "latency_avg_ms": float(m.group(6)),
        "latency_max_ms": float(m.group(7)),
    }


def stats_for(log, session_id):
    pattern = re.compile(
        r"^input stats: session="
        + re.escape(session_id)
        + r" events=(\d+) accepted=(\d+) rejected=(\d+) dropped=(\d+) "
        r"suppressed_touch=(\d+) input_latency_avg_ms=([0-9.]+) "
        r"input_latency_max_ms=([0-9.]+)$",
        re.M,
    )
    out = []
    for m in pattern.finditer(log):
        out.append(
            {
                "events": int(m.group(1)),
                "accepted": int(m.group(2)),
                "rejected": int(m.group(3)),
                "dropped": int(m.group(4)),
                "suppressed_touch": int(m.group(5)),
                "latency_avg_ms": float(m.group(6)),
                "latency_max_ms": float(m.group(7)),
            }
        )
    return out


def check_summary(
    name,
    log,
    session_id,
    *,
    events=None,
    rejected=None,
    accepted=None,
    suppressed=None,
    dropped=None,
    detail="",
):
    summary = summary_for(log, session_id)
    if summary is None:
        emit("FAIL", name, f"input summary line missing for session={session_id} {detail}")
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
    if summary["accepted"] + summary["rejected"] + summary["dropped"] != summary["events"]:
        errs.append(
            f"accounting accepted+rejected+dropped="
            f"{summary['accepted'] + summary['rejected'] + summary['dropped']} "
            f"!= events={summary['events']}"
        )
    if not (
        math.isfinite(summary["latency_avg_ms"])
        and math.isfinite(summary["latency_max_ms"])
        and 0.0 <= summary["latency_avg_ms"] <= summary["latency_max_ms"]
    ):
        errs.append(
            f"latency invalid avg={summary['latency_avg_ms']} max={summary['latency_max_ms']}"
        )
    base = (
        f"events={summary['events']} accepted={summary['accepted']} "
        f"rejected={summary['rejected']} dropped={summary['dropped']} "
        f"suppressed_touch={summary['suppressed_touch']} "
        f"latency_avg_ms={summary['latency_avg_ms']:.3f} "
        f"latency_max_ms={summary['latency_max_ms']:.3f}"
    )
    if errs:
        emit("FAIL", name, f"{base} errors={errs} {detail}")
    else:
        emit("PASS", name, f"{base} {detail}")
    return summary


def check_grant(name, grant, *, touch, pen, eraser, max_contacts, expected_present=True):
    if not expected_present:
        if grant is None:
            emit("PASS", name, "stream_start.input omitted (no grant)")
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
        "max_contacts": max_contacts,
        "coordinate_space": "video_content",
    }
    diffs = {k: (grant.get(k), v) for k, v in expected.items() if grant.get(k) != v}
    if diffs:
        emit("FAIL", name, f"grant mismatch actual={grant} expected={expected}")
    else:
        emit("PASS", name, f"grant={grant}")


def check_video_framing(name, stream_start, snap, *, fps=10):
    required = [
        "protocol",
        "session_id",
        "codec",
        "profile",
        "width",
        "height",
        "fps",
        "bitrate",
        "gop_frames",
        "color",
        "source",
    ]
    missing = [k for k in required if k not in stream_start]
    errs = []
    if missing:
        errs.append(f"missing={missing}")
    if stream_start.get("protocol") != 1:
        errs.append(f"protocol={stream_start.get('protocol')}")
    if stream_start.get("width") != 320 or stream_start.get("height") != 240:
        errs.append(
            f"geometry={stream_start.get('width')}x{stream_start.get('height')}"
        )
    if stream_start.get("fps") != fps:
        errs.append(f"fps={stream_start.get('fps')}")
    if stream_start.get("codec") != "h264":
        errs.append(f"codec={stream_start.get('codec')}")
    color = stream_start.get("color")
    if not isinstance(color, dict) or set(color) != {"primaries", "transfer", "matrix", "range"}:
        errs.append(f"color={color!r}")
    order = snap["order"]
    counts = snap["counts"]
    if counts.get(MSG_SPS, 0) < 1 or counts.get(MSG_PPS, 0) < 1 or snap["frames"] < 1:
        errs.append(f"counts={counts} frames={snap['frames']}")
    if len(order) >= 2 and order[:2] != [MSG_SPS, MSG_PPS]:
        errs.append(f"first media order={order[:4]}")
    if snap["header_error"] or snap["error"]:
        errs.append(f"reader_error={snap['header_error'] or snap['error']}")
    if errs:
        emit("FAIL", name, f"errors={errs} counts={counts}")
    else:
        emit(
            "PASS",
            name,
            f"protocol=1 {stream_start.get('width')}x{stream_start.get('height')}@"
            f"{stream_start.get('fps')} codec=h264 profile={stream_start.get('profile')} "
            f"color={color} source={stream_start.get('source')} "
            f"first_msgs=SPS,PPS,FRAME counts={counts}",
        )


def assert_no_secrets_file(path, name, token):
    try:
        text = Path(path).read_text(errors="replace")
        mode = stat.S_IMODE(Path(path).stat().st_mode)
    except OSError as exc:
        emit("FAIL", name, f"cannot read {path}: {exc}")
        return
    leak = token in text
    leak = leak or bool(re.search(r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])", text))
    emit(
        "PASS" if not leak and mode == 0o600 else "FAIL",
        name,
        f"mode={oct(mode)} token_or_secret_present={leak} bytes={len(text)} "
        f"file={Path(path).name}",
    )


def finish_bye(host, session, expect_exit=False):
    send_obj(session, {"type": "bye"})
    host.wait_log(f"input summary: session={session.session_id}", timeout=4.0)
    if session.reader is not None:
        session.reader.close()
    else:
        try:
            session.sock.close()
        except OSError:
            pass
    if expect_exit:
        rc = host.wait_exit(10.0)
        return rc
    return None


def stop_host_sigint(host, name, timeout=5.0):
    t0 = time.monotonic()
    host.send_signal(signal.SIGINT)
    rc = host.wait_exit(timeout)
    elapsed = time.monotonic() - t0
    log = host.read_log()
    emit(
        "PASS" if rc == 0 and "cleanup complete" in log else "FAIL",
        name,
        f"signal=SIGINT rc={rc} cleanup_elapsed_s={elapsed:.2f} cleanup_complete="
        f"{'cleanup complete' in log}",
    )
    return rc, elapsed


# ---------------------------------------------------------------------------
# fake-sink mode
# ---------------------------------------------------------------------------
def scenario_fake_sink(ctx):
    fps = 10

    # ---- main touch/pen/eraser/modifiers host ----
    host = HostRun(
        ctx,
        "fake-main",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=25,
        stats_file=True,
    )
    host.start()
    log0 = host.read_log()
    backend_line = next(
        (ln for ln in log0.splitlines() if ln.startswith("input: backend ")), ""
    )
    expected_backend = (
        "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "max_contacts=10 status=ready reason=fake-sink"
    )
    emit(
        "PASS" if expected_backend in log0 else "FAIL",
        "fake_sink_backend_marker",
        f"line={backend_line!r}",
    )

    s = open_session(host, input_req="default")
    check_grant(
        "fake_sink_grant",
        s.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    sid = s.session_id
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={sid} touch=on pen=on eraser=on max_contacts=10"
        )
        else "FAIL",
        "fake_sink_session_marker",
        f"session={sid} touch=on pen=on eraser=on max_contacts=10",
    )
    emit(
        "PASS"
        if host.wait_log("input: pen mapping=output rect=0,0,320,240")
        else "FAIL",
        "fake_sink_geometry_marker",
        "input: pen mapping=output rect=0,0,320,240 (pinned test-pattern geometry)",
    )
    snap0 = ready_session(host, s)
    emit(
        "PASS" if snap0["frames"] >= 1 and snap0["counts"].get(MSG_SPS) == 1 else "FAIL",
        "fake_sink_video_streaming",
        f"counts={snap0['counts']} frames={snap0['frames']}",
    )

    d = Driver(host, s, ctx)
    # Touch down/move/up with modifiers (move before press; modifiers before button).
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["ctrl", "shift"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["shift", "ctrl"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch down",
    )
    d.step(
        input_obj("touch", "move", 0, 0.25, 0.75),
        [{"action": "pointer_move", "x": 80, "y": 180}],
        label="touch move",
    )
    d.step(
        input_obj("touch", "up", 0, 0.25, 0.75),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["shift", "ctrl"], "pressed": False},
        ],
        label="touch up",
    )
    d.group_check(
        "fake_sink_touch_actions",
        "down->move(160,120)+modifiers shift,ctrl+left down; move(80,180); "
        "up->left up+modifiers up (move-before-press, exact 320x240 mapping)",
    )

    # Corner clamping and cancel-with-modifiers.
    d.step(
        input_obj("touch", "down", 0, 1.0, 1.0),
        [
            {"action": "pointer_move", "x": 319, "y": 239},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch down corner max",
    )
    d.step(
        input_obj("touch", "up", 0, 1.0, 1.0),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="touch up corner max",
    )
    d.step(
        input_obj("touch", "down", 0, 0.0, 0.0),
        [
            {"action": "pointer_move", "x": 0, "y": 0},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch down corner min",
    )
    d.step(
        input_obj("touch", "move", 0, 2.0, -1.0),
        [{"action": "pointer_move", "x": 319, "y": 0}],
        label="touch move clamped",
    )
    d.step(
        input_obj("touch", "up", 0, 2.0, -1.0),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="touch up clamped",
    )
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["alt", "shift"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["shift", "alt"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch down alt shift",
    )
    d.step(
        input_obj("touch", "cancel", 0, 0.5, 0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["shift", "alt"], "pressed": False},
        ],
        label="touch cancel modifiers",
    )
    d.group_check(
        "fake_sink_clamp_cancel_modifiers",
        "corners (0,0)->(0,0), (1,1)->(319,239); out-of-range clamped to (319,0); "
        "cancel releases left button then modifiers shift,alt",
    )

    # Multi-touch policy: only primary drives pointer; no ghost drag after primary lifts.
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="mt primary down",
    )
    d.step(input_obj("touch", "down", 1, 0.25, 0.75), [], label="mt secondary down")
    d.step(input_obj("touch", "move", 1, 0.75, 0.25), [], label="mt secondary move")
    d.step(input_obj("touch", "up", 1, 0.75, 0.25), [], label="mt secondary up")
    d.step(
        input_obj("touch", "move", 0, 0.75, 0.25),
        [{"action": "pointer_move", "x": 240, "y": 60}],
        label="mt primary move",
    )
    d.step(
        input_obj("touch", "up", 0, 0.75, 0.25),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="mt primary up",
    )
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="mt2 primary down",
    )
    d.step(input_obj("touch", "down", 1, 0.25, 0.25), [], label="mt2 secondary down")
    d.step(
        input_obj("touch", "up", 0, 0.5, 0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="mt2 primary up",
    )
    d.step(input_obj("touch", "move", 1, 0.75, 0.75), [], label="mt2 secondary move ghost")
    d.step(input_obj("touch", "up", 1, 0.75, 0.75), [], label="mt2 secondary up")
    d.group_check(
        "fake_sink_multitouch_policy",
        "secondary contact tracked without pointer actions; primary lift releases button; "
        "remaining contact produces no ghost move/click",
    )

    # Duplicate down, unknown contact move/up, touch hover.
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="dup down first",
    )
    d.step(
        input_obj("touch", "down", 0, 0.25, 0.25),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "pointer_move", "x": 80, "y": 60},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="dup down second",
    )
    d.step(
        input_obj("touch", "up", 0, 0.25, 0.25),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="dup up",
    )
    d.reject(input_obj("touch", "move", 5, 0.5, 0.5), label="unknown move")
    d.reject(input_obj("touch", "up", 5, 0.5, 0.5), label="unknown up")
    d.reject(input_obj("touch", "hover", 0, 0.5, 0.5), label="touch hover")
    d.group_check(
        "fake_sink_duplicate_orphan_hover",
        "duplicate down releases old then starts new; unknown move/up and touch hover rejected "
        "without pointer actions",
    )

    # Pen hover/down/move/up/cancel with pressure/tilt scaling and clamping.
    d.step(
        input_obj("pen", "hover", 0, 0.5, 0.5, pressure=0.2, tilt_x=12.5, tilt_y=-7.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 1250,
                "tilt_y": -750,
                "mapping": "output",
            }
        ],
        label="pen hover",
    )
    d.step(
        input_obj("pen", "down", 0, 0.25, 0.75, pressure=0.25, tilt_x=-45.0, tilt_y=8.0),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "down",
                "x": 80,
                "y": 180,
                "pressure": 2048,
                "tilt_x": -4500,
                "tilt_y": 800,
                "mapping": "output",
            }
        ],
        label="pen down",
    )
    d.step(
        input_obj("pen", "move", 0, 0.5, 0.5, pressure=0.5, tilt_x=90.0, tilt_y=-90.0),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "move",
                "x": 160,
                "y": 120,
                "pressure": 4096,
                "tilt_x": 9000,
                "tilt_y": -9000,
                "mapping": "output",
            }
        ],
        label="pen move 50%",
    )
    d.step(
        input_obj("pen", "move", 0, 0.5, 0.5, pressure=1.5, tilt_x=-120.0, tilt_y=120.0),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "move",
                "x": 160,
                "y": 120,
                "pressure": 8192,
                "tilt_x": -9000,
                "tilt_y": 9000,
                "mapping": "output",
            }
        ],
        label="pen move clamped 100%",
    )
    d.step(
        input_obj("pen", "up", 0, 0.5, 0.5, pressure=0.9, tilt_x=10.0, tilt_y=-10.0),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "up",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 1000,
                "tilt_y": -1000,
                "mapping": "output",
            }
        ],
        label="pen up",
    )
    d.step(
        input_obj("pen", "hover", 0, 0.5, 0.5),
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
        label="pen hover before cancel",
    )
    d.step(
        input_obj("pen", "cancel", 0, 0.5, 0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "cancel",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="pen cancel",
    )
    d.reject(
        input_obj("pen", "down", 1, 0.5, 0.5, pressure=0.5),
        label="pen contact!=0",
    )
    d.reject(input_obj("pen", "move", 0, 0.5, 0.5), label="pen move without down")
    d.reject(input_obj("pen", "up", 0, 0.5, 0.5), label="pen up without down")
    d.group_check(
        "fake_sink_pen_pressure_tilt",
        "pen hover/down/move/up/cancel: x/y=(160,120)/(80,180), pressure 0/2048/4096/8192 "
        "(clamped 1.5->8192), tilt -4500/800/9000/-9000 (clamped +/-120deg), mapping=output; "
        "up/cancel zero pressure; contact!=0 and move/up without down rejected",
    )

    # Eraser + tool switch (old tool cancelled/lifted before new tool starts).
    d.step(
        input_obj("eraser", "hover", 0, 0.25, 0.75),
        [
            {
                "action": "tablet",
                "tool": "eraser",
                "phase": "hover",
                "x": 80,
                "y": 180,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="eraser hover",
    )
    d.step(
        input_obj("eraser", "down", 0, 0.5, 0.5, pressure=0.5, tilt_x=45.0, tilt_y=-45.0),
        [
            {
                "action": "tablet",
                "tool": "eraser",
                "phase": "down",
                "x": 160,
                "y": 120,
                "pressure": 4096,
                "tilt_x": 4500,
                "tilt_y": -4500,
                "mapping": "output",
            }
        ],
        label="eraser down",
    )
    d.step(
        input_obj("pen", "hover", 0, 0.75, 0.25),
        [
            {
                "action": "tablet",
                "tool": "eraser",
                "phase": "cancel",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 4500,
                "tilt_y": -4500,
                "mapping": "output",
            },
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 240,
                "y": 60,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            },
        ],
        label="eraser->pen switch",
    )
    d.step(
        input_obj("pen", "down", 0, 0.25, 0.25, pressure=0.25),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "down",
                "x": 80,
                "y": 60,
                "pressure": 2048,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="pen down after switch",
    )
    d.step(
        input_obj("pen", "up", 0, 0.25, 0.25),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "up",
                "x": 80,
                "y": 60,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="pen up after switch",
    )
    d.group_check(
        "fake_sink_eraser_tool_switch",
        "eraser hover/down actions with pressure 4096 and tilt 4500,-4500; eraser->pen "
        "emits eraser cancel/lift before pen hover; pen down/up pressure scaling",
    )

    # Stats interval must appear while the session is active (even before final summary).
    emit(
        "PASS" if host.wait_log(f"input stats: session={sid}", timeout=3.0) else "FAIL",
        "fake_sink_stats_interval_marker",
        "input stats: interval line present while session active",
    )

    rc = finish_bye(host, s, expect_exit=True)
    log = host.read_log()
    emit(
        "PASS" if rc == 0 and "cleanup complete" in log else "FAIL",
        "fake_sink_host_exit",
        f"exit_after_bye rc={rc} cleanup_complete={'cleanup complete' in log}",
    )
    emit(
        "PASS"
        if f"input: released session={sid} contacts=0 reason=bye" in log
        else "FAIL",
        "fake_sink_release_bye",
        f"input: released session={sid} contacts=0 reason=bye",
    )

    actions = read_actions(host.actions_path)
    seq_ok = bool(actions) and all(
        a.get("seq") == i + 1 and a.get("session") == sid for i, a in enumerate(actions)
    )
    emit(
        "PASS" if seq_ok else "FAIL",
        "fake_sink_seq_session",
        f"actions={len(actions)} seq=1..{len(actions)} all_session={sid}"
        if seq_ok
        else f"seq/session mismatch count={len(actions)} first={actions[:2]} last={actions[-2:]}",
    )
    last_ok = bool(actions) and actions[-1].get("action") == "release_all" and actions[-1].get(
        "reason"
    ) == "bye"
    emit(
        "PASS" if last_ok else "FAIL",
        "fake_sink_release_all_last",
        f"last_action={actions[-1] if actions else None}",
    )
    d.group_check("fake_sink_main_all_steps", f"sent={d.sent} rejected={d.rejected}")
    summary = check_summary(
        "fake_sink_counters",
        log,
        sid,
        events=d.sent,
        rejected=d.rejected,
        accepted=d.sent - d.rejected,
        suppressed=0,
        dropped=0,
        detail="(main session: all touch/pen/eraser/modifier steps; no palm-active overlap)",
    )
    stats_lines = stats_for(log, sid)
    lat_ok = bool(stats_lines) or summary is not None
    if summary is not None:
        targets_ok = (
            summary["latency_avg_ms"] <= 10.0 and summary["latency_max_ms"] <= 50.0
        )
        emit(
            "PASS" if targets_ok else "WARN",
            "fake_sink_latency_targets",
            f"actual avg={summary['latency_avg_ms']:.3f}ms max={summary['latency_max_ms']:.3f}ms "
            f"targets avg<=10ms max<=50ms stats_intervals={len(stats_lines)}",
        )
        emit(
            "PASS" if lat_ok else "FAIL",
            "fake_sink_latency_markers",
            f"stats_intervals={len(stats_lines)} summary_latency_present=True",
        )
        ctx.write_metrics(
            "fake_sink_main",
            {
                "session": sid,
                "actions": len(actions),
                "sent": d.sent,
                "summary": summary,
                "stats_intervals": len(stats_lines),
                "latency_avg_ms": summary["latency_avg_ms"],
                "latency_max_ms": summary["latency_max_ms"],
            },
        )

    # ---- palm rejection with guard=100ms ----
    phost = HostRun(
        ctx,
        "fake-palm",
        extra=["--palm-guard-ms", "100"],
        fps=fps,
        once=True,
        seconds=15,
    )
    phost.start()
    ps = open_session(phost, input_req="default")
    check_grant(
        "fake_sink_palm_grant",
        ps.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    psid = ps.session_id
    ready_session(phost, ps)
    pd = Driver(phost, ps, ctx)
    pd.step(
        input_obj("pen", "hover", 0, 0.5, 0.5),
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
    pd.suppress(input_obj("touch", "down", 0, 0.5, 0.5), label="palm touch down during hover")
    pd.suppress(input_obj("touch", "move", 0, 0.25, 0.25), label="palm touch move during hover")
    pd.step(
        input_obj("pen", "cancel", 0, 0.5, 0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "cancel",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="palm pen cancel",
    )
    pd.suppress(
        input_obj("touch", "down", 0, 0.5, 0.5), label="palm touch down inside guard"
    )
    time.sleep(0.25)
    pd.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch after guard down",
    )
    pd.step(
        input_obj("touch", "up", 0, 0.5, 0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="touch after guard up",
    )
    pd.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch active before pen down",
    )
    pd.step(
        input_obj("pen", "down", 0, 0.5, 0.5, pressure=0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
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
            },
        ],
        label="pen down cancels touch",
    )
    pd.suppress(
        input_obj("touch", "move", 0, 0.5, 0.5), label="palm touch move during pen down"
    )
    pd.step(
        input_obj("pen", "up", 0, 0.5, 0.5),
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
        label="pen up ends guard",
    )
    time.sleep(0.25)
    pd.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="touch resumes after guard",
    )
    pd.step(
        input_obj("touch", "up", 0, 0.5, 0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="touch resume up",
    )
    pd.group_check(
        "fake_sink_palm_guard",
        "pen hover/down suppresses touch down/move (no pointer actions); pen down cancels active "
        "touch button before tablet down; touch suppressed inside 100ms guard and resumes after",
    )
    rc = finish_bye(phost, ps, expect_exit=True)
    plog = phost.read_log()
    psummary = check_summary(
        "fake_sink_palm_counters",
        plog,
        psid,
        events=pd.sent,
        rejected=0,
        accepted=pd.sent,
        suppressed=pd.suppressed,
        dropped=0,
        detail=f"(sent={pd.sent} suppressed_touch expected={pd.suppressed})",
    )
    pactions = read_actions(phost.actions_path)
    last_ok = bool(pactions) and pactions[-1].get("action") == "release_all" and pactions[
        -1
    ].get("reason") == "bye"
    emit(
        "PASS" if rc == 0 and last_ok else "FAIL",
        "fake_sink_palm_release",
        f"rc={rc} last_action={pactions[-1] if pactions else None}",
    )
    ctx.write_metrics(
        "fake_sink_palm",
        {
            "session": psid,
            "actions": len(pactions),
            "suppressed_expected": pd.suppressed,
            "summary": psummary,
        },
    )

    # ---- palm rejection off ----
    ohost = HostRun(
        ctx,
        "fake-palm-off",
        extra=["--palm-rejection", "off", "--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=10,
    )
    ohost.start()
    osess = open_session(ohost, input_req="default")
    check_grant(
        "fake_sink_palm_off_grant",
        osess.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    osid = osess.session_id
    ready_session(ohost, osess)
    od = Driver(ohost, osess, ctx)
    od.step(
        input_obj("pen", "hover", 0, 0.5, 0.5),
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
        label="off pen hover",
    )
    od.step(
        input_obj("touch", "down", 0, 0.25, 0.75),
        [
            {"action": "pointer_move", "x": 80, "y": 180},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="off touch down during pen hover",
    )
    od.step(
        input_obj("touch", "up", 0, 0.25, 0.75),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="off touch up",
    )
    od.step(
        input_obj("pen", "cancel", 0, 0.5, 0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "cancel",
                "x": 160,
                "y": 120,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="off pen cancel",
    )
    od.group_check(
        "fake_sink_palm_off",
        "--palm-rejection off: touch down/up during pen hover drives pointer; no suppression",
    )
    rc = finish_bye(ohost, osess, expect_exit=True)
    olog = ohost.read_log()
    osummary = check_summary(
        "fake_sink_palm_off_counters",
        olog,
        osid,
        events=od.sent,
        rejected=0,
        accepted=od.sent,
        suppressed=0,
        dropped=0,
        detail="(palm rejection off)",
    )
    ctx.write_metrics(
        "fake_sink_palm_off",
        {
            "session": osid,
            "summary": osummary,
            "rc": rc,
        },
    )

    # ---- stats file has no schema change / no token ----
    if host.stats_path and host.stats_path.exists():
        stext = host.stats_path.read_text(errors="replace")
        smode = stat.S_IMODE(host.stats_path.stat().st_mode)
        sleak = host.token in stext or bool(
            re.search(r"(?i)(token|secret|password)|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])", stext)
        )
        has_input_key = bool(re.search(r'"input"', stext))
        emit(
            "PASS" if smode == 0o600 and not sleak and not has_input_key else "FAIL",
            "fake_sink_stats_file",
            f"mode={oct(smode)} token_or_secret_present={sleak} input_field_present={has_input_key} "
            f"bytes={len(stext)}",
        )
    else:
        emit("FAIL", "fake_sink_stats_file", "stats file missing")

    oactions = read_actions(ohost.actions_path)
    ctx.write_metrics(
        "fake_sink_actions_total",
        {
            "main_actions": len(actions),
            "palm_actions": len(pactions),
            "palm_off_actions": len(oactions),
        },
    )


# ---------------------------------------------------------------------------
# capability mode
# ---------------------------------------------------------------------------
def scenario_capability(ctx):
    fps = 10

    # ---- negotiation matrix host ----
    host = HostRun(
        ctx,
        "cap-matrix",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=20,
    )
    host.start()
    emit(
        "PASS"
        if "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "max_contacts=10 status=ready reason=fake-sink" in host.read_log()
        else "FAIL",
        "capability_backend_ready",
        "fake sink ready (touch+pen+eraser max_contacts=10)",
    )

    # 1) both tools full grant, video framing unchanged
    s1 = open_session(host, input_req="default")
    check_grant(
        "capability_new_host_new_client_grant",
        s1.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    sid1 = s1.session_id
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={sid1} touch=on pen=on eraser=on max_contacts=10"
        )
        else "FAIL",
        "capability_session_marker",
        f"input: session session={sid1} touch=on pen=on eraser=on max_contacts=10",
    )
    emit(
        "PASS" if host.wait_log("input: pen mapping=output rect=0,0,320,240") else "FAIL",
        "capability_pen_mapping_marker",
        "input: pen mapping=output rect=0,0,320,240",
    )
    snap1 = ready_session(host, s1)
    check_video_framing(
        "capability_video_framing_unchanged", s1.stream_start, snap1, fps=fps
    )
    finish_bye(host, s1)
    emit(
        "PASS"
        if f"input: released session={sid1} contacts=0 reason=bye" in host.read_log()
        else "FAIL",
        "capability_bye_release",
        f"session={sid1} reason=bye",
    )

    # 2) touch-only request, max_contacts=3
    s2 = open_session(
        host, input_req={"version": 1, "touch": True, "pen": False, "max_contacts": 3}
    )
    check_grant(
        "capability_touch_only_grant",
        s2.grant,
        touch=True,
        pen=False,
        eraser=False,
        max_contacts=3,
    )
    ready_session(host, s2)
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={s2.session_id} touch=on pen=off eraser=off max_contacts=3"
        )
        else "FAIL",
        "capability_touch_only_session_marker",
        "touch=on pen=off eraser=off max_contacts=3",
    )
    finish_bye(host, s2)

    # 3) pen-only request, max_contacts=99 clamped to 10
    s3 = open_session(
        host, input_req={"version": 1, "touch": False, "pen": True, "max_contacts": 99}
    )
    check_grant(
        "capability_pen_only_clamp_grant",
        s3.grant,
        touch=False,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    ready_session(host, s3)
    emit(
        "PASS"
        if host.wait_log(
            f"input: session session={s3.session_id} touch=off pen=on eraser=on max_contacts=10"
        )
        else "FAIL",
        "capability_pen_only_session_marker",
        "touch=off pen=on eraser=on max_contacts=10 (requested 99 clamped to 10)",
    )
    finish_bye(host, s3)

    # 4) max_contacts=0 clamped to 1
    s4 = open_session(
        host, input_req={"version": 1, "touch": True, "pen": True, "max_contacts": 0}
    )
    check_grant(
        "capability_max_contacts_lower_clamp",
        s4.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=1,
    )
    ready_session(host, s4)
    finish_bye(host, s4)

    # 5) old client: no hello.input -> no grant, no input session, video streams
    s5 = open_session(host, input_req=None)
    sid5 = s5.session_id
    check_grant(
        "capability_old_client_no_grant",
        s5.grant,
        touch=False,
        pen=False,
        eraser=False,
        max_contacts=0,
        expected_present=False,
    )
    snap5 = ready_session(host, s5)
    emit(
        "PASS"
        if snap5["frames"] >= 1
        and not host.wait_log(f"input: session session={sid5}", timeout=0.3)
        and summary_for(host.read_log(), sid5) is None
        else "FAIL",
        "capability_old_client_video_and_no_session",
        f"frames={snap5['frames']} no input:session/summary for session={sid5}",
    )
    finish_bye(host, s5)

    # 6) wrong input version (raw hello) -> no grant, video streams
    raw_wrong_version = (
        json.dumps(
            {
                "type": "hello",
                "protocol": 1,
                "token": host.token,
                "device": DEVICE,
                "codecs": ["h264"],
                "input": {"version": 2, "touch": True, "pen": True, "max_contacts": 10},
            },
            separators=(",", ":"),
        )
        + "\n"
    )
    s6 = open_session(host, raw_hello=raw_wrong_version)
    check_grant(
        "capability_wrong_version_no_grant",
        s6.grant,
        touch=False,
        pen=False,
        eraser=False,
        max_contacts=0,
        expected_present=False,
    )
    snap6 = ready_session(host, s6)
    emit(
        "PASS" if snap6["frames"] >= 1 else "FAIL",
        "capability_wrong_version_video",
        f"frames={snap6['frames']} with input.version=2 -> no grant, video streams",
    )
    finish_bye(host, s6)

    # 7) missing input version (raw hello) -> no grant, video streams
    raw_missing_version = (
        json.dumps(
            {
                "type": "hello",
                "protocol": 1,
                "token": host.token,
                "device": DEVICE,
                "codecs": ["h264"],
                "input": {"touch": True, "pen": True, "max_contacts": 10},
            },
            separators=(",", ":"),
        )
        + "\n"
    )
    s7 = open_session(host, raw_hello=raw_missing_version)
    check_grant(
        "capability_missing_version_no_grant",
        s7.grant,
        touch=False,
        pen=False,
        eraser=False,
        max_contacts=0,
        expected_present=False,
    )
    snap7 = ready_session(host, s7)
    emit(
        "PASS" if snap7["frames"] >= 1 else "FAIL",
        "capability_missing_version_video",
        f"frames={snap7['frames']} with missing input.version -> no grant, video streams",
    )
    finish_bye(host, s7)

    # 8) malformed/unknown/out-of-range/grant-mismatched input during active stream
    s8 = open_session(
        host, input_req={"version": 1, "touch": True, "pen": True, "max_contacts": 4}
    )
    sid8 = s8.session_id
    check_grant(
        "capability_malformed_grant",
        s8.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=4,
    )
    ready_session(host, s8)
    d8 = Driver(host, s8, ctx)
    # unknown extra field is ignored (forward compatibility)
    d8.step(
        input_obj("touch", "down", 0, 0.5, 0.5, future_field=42),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="extra field down",
    )
    d8.step(
        input_obj("touch", "move", 0, 0.25, 0.75, future_field=42),
        [{"action": "pointer_move", "x": 80, "y": 180}],
        label="extra field move",
    )
    d8.step(
        input_obj("touch", "up", 0, 0.25, 0.75),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="extra field up",
    )
    frames_before_bad = s8.reader.snapshot()["frames"]
    malformed_lines = [
        '{"type":"input","tool":"touch","phase":"down"\n',
        '{"type":"input","tool":"touch","phase":"down","contact":0,"x":"bad","y":0.5}\n',
        '{"type":"input","tool":"finger","phase":"down","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"wiggle","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":4,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":0,"x":NaN,"y":0.5}\n',
    ]
    for raw in malformed_lines:
        send_raw(s8, raw)
        d8.sent += 1
        d8.rejected += 1
    time.sleep(0.3)
    wait_more_frames(s8, frames_before_bad, 3.0)
    # out-of-range values are clamped after validation
    d8.step(
        input_obj(
            "touch",
            "down",
            0,
            1.5,
            -0.5,
            pressure=2.0,
            tilt_x=120.0,
            tilt_y=-120.0,
        ),
        [
            {"action": "pointer_move", "x": 319, "y": 0},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="clamped out-of-range down",
    )
    d8.step(
        input_obj("touch", "up", 0, 1.5, -0.5),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="clamped out-of-range up",
    )
    frames_after_bad = s8.reader.snapshot()["frames"]
    d8.group_check(
        "capability_malformed_nonfatal",
        f"extra field accepted; 6 malformed/wrong-type/unknown/contact>=max/non-finite lines "
        f"rejected; out-of-range x/y/pressure/tilt clamped; frames {frames_before_bad}->"
        f"{frames_after_bad} (video continues, session alive)",
    )
    finish_bye(host, s8)
    log_after_s8 = host.read_log()
    summary8 = check_summary(
        "capability_malformed_counters",
        log_after_s8,
        sid8,
        events=d8.sent,
        rejected=d8.rejected,
        accepted=d8.sent - d8.rejected,
        suppressed=0,
        dropped=0,
        detail="(5 accepted incl. extra field + clamped; 6 rejected malformed)",
    )
    reject_log_lines = [
        ln
        for ln in log_after_s8.splitlines()
        if ln.startswith("input: rejected reason=")
    ]
    emit(
        "PASS" if len(reject_log_lines) <= 1 else "FAIL",
        "capability_malformed_rate_limited",
        f"input: rejected diagnostic lines={len(reject_log_lines)} (<=1 per 5s per session) "
        f"sample={short(reject_log_lines[0]) if reject_log_lines else 'none'}",
    )

    # 9) input line after auth+grant but before ready -> rejected/counted, no actions
    s9 = open_session(host, input_req="default", ready=False, start_reader=False)
    sid9 = s9.session_id
    send_line(s9, input_obj("touch", "down", 0, 0.5, 0.5))
    send_obj(s9, {"type": "ready"})
    s9.reader = MediaReader(s9.sock)
    s9.reader.start()
    ready_session(host, s9)
    time.sleep(0.15)
    finish_bye(host, s9)
    log9 = host.read_log()
    actions_all = read_actions(host.actions_path)
    s9_actions = [a for a in actions_all if a.get("session") == sid9]
    clean_s9 = [a for a in s9_actions if a.get("action") != "release_all"]
    summary9 = check_summary(
        "capability_input_before_ready_counters",
        log9,
        sid9,
        events=1,
        rejected=1,
        accepted=0,
        suppressed=0,
        dropped=0,
        detail="(one touch down sent before ready)",
    )
    emit(
        "PASS" if summary9 is not None and not clean_s9 else "FAIL",
        "capability_input_before_ready_no_actions",
        f"pre-ready session={sid9} actions={len(clean_s9)} (only release_all allowed)",
    )

    # 10) input line without a grant (old client) -> non-fatal, no actions, no session
    s10 = open_session(host, input_req=None)
    sid10 = s10.session_id
    snap10 = ready_session(host, s10)
    send_line(s10, input_obj("touch", "down", 0, 0.5, 0.5))
    snap10b = wait_more_frames(s10, snap10["frames"], 3.0)
    finish_bye(host, s10)
    log10 = host.read_log()
    actions10 = [
        a
        for a in read_actions(host.actions_path)
        if a.get("session") == sid10 and a.get("action") != "release_all"
    ]
    emit(
        "PASS"
        if snap10b["frames"] > snap10["frames"]
        and not actions10
        and summary_for(log10, sid10) is None
        and "input: rejected reason=input not granted" in log10
        else "FAIL",
        "capability_ungranted_input_nonfatal",
        f"no-grant session={sid10} frames {snap10['frames']}->{snap10b['frames']}, "
        f"pointer/tablet actions={len(actions10)}, session/summary absent, "
        f"rate-limited 'input not granted' logged",
    )

    # 11) pre-hello malformed first message: existing fatal protocol error, server stays up
    sock = socket.create_connection(("127.0.0.1", host.port), timeout=5.0)
    try:
        sock.sendall(b'{"type":"bogus"}\n')
        mtype, payload = recv_message_blocking(sock, timeout=5.0)
        obj = json.loads(payload.decode("utf-8")) if mtype == MSG_JSON else {}
    finally:
        try:
            sock.close()
        except OSError:
            pass
    emit(
        "PASS"
        if mtype == MSG_JSON
        and obj.get("type") == "error"
        and obj.get("code") == "protocol_error"
        and obj.get("fatal") is True
        else "FAIL",
        "capability_pre_hello_fatal_protocol_error",
        f"first message={obj}",
    )

    # stop matrix host
    stop_host_sigint(host, "capability_matrix_stop_sigint")
    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "capability_matrix_state_cleaned",
        "state.json absent after SIGINT stop",
    )
    ctx.write_metrics(
        "capability_matrix",
        {
            "malformed_summary": summary8,
            "pre_ready_summary": summary9,
            "matrix_sessions": [sid1, s2.session_id, s3.session_id, s4.session_id, sid5, s6.session_id, s7.session_id, sid8, sid9, sid10],
        },
    )

    # ---- --input off hard disable ----
    offhost = HostRun(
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
        "input: backend touch=unavailable pen=unavailable eraser=no max_contacts=10 "
        "status=disabled reason=--input off"
    )
    emit(
        "PASS" if expected_off in offlog0 else "FAIL",
        "capability_input_off_backend",
        f"backend disabled marker present={expected_off in offlog0}",
    )
    so = open_session(offhost, input_req="default")
    check_grant(
        "capability_input_off_no_grant",
        so.grant,
        touch=False,
        pen=False,
        eraser=False,
        max_contacts=0,
        expected_present=False,
    )
    snapoff = ready_session(offhost, so)
    send_line(so, input_obj("touch", "down", 0, 0.5, 0.5))
    snapoff2 = wait_more_frames(so, snapoff["frames"], 3.0)
    finish_bye(offhost, so, expect_exit=True)
    offlog = offhost.read_log()
    offactions = read_actions(offhost.actions_path)
    off_clean = [
        a for a in offactions if a.get("action") != "release_all"
    ]
    emit(
        "PASS"
        if snapoff2["frames"] > snapoff["frames"]
        and not off_clean
        and not offactions
        and f"input: session session={so.session_id}" not in offlog
        and "input summary:" not in offlog
        and "input: pen mapping=" not in offlog
        and "input: rejected reason=input not granted" in offlog
        else "FAIL",
        "capability_input_off_video_and_no_input",
        f"frames {snapoff['frames']}->{snapoff2['frames']}, actions={len(offactions)}, "
        f"no session/summary/pen mapping markers, ungranted line non-fatal+rate-limited, "
        f"video streams",
    )
    emit(
        "PASS"
        if offhost.actions_path.exists()
        and stat.S_IMODE(offhost.actions_path.stat().st_mode) == 0o600
        and offhost.actions_path.stat().st_size == 0
        else "FAIL",
        "capability_input_off_action_log_empty_0600",
        f"empty={offhost.actions_path.stat().st_size == 0 if offhost.actions_path.exists() else False} "
        f"mode={oct(stat.S_IMODE(offhost.actions_path.stat().st_mode)) if offhost.actions_path.exists() else 'missing'}",
    )
    ctx.write_metrics("capability_input_off", {"actions": len(offactions)})

    # ---- --force-no-input touch|pen|all ----
    force_results = {}
    for mode in ("all", "touch", "pen"):
        fhost = HostRun(
            ctx,
            f"cap-force-{mode}",
            extra=["--force-no-input", mode],
            fps=fps,
            once=True,
            seconds=10,
        )
        fhost.start()
        flog0 = fhost.read_log()
        backend_line = next(
            (ln for ln in flog0.splitlines() if ln.startswith("input: backend ")), ""
        )
        if mode == "all":
            expect_parts = [
                "touch=unavailable",
                "pen=unavailable",
                "eraser=no",
                "status=unavailable",
                "reason=fake-sink force-no-input=all",
            ]
        elif mode == "touch":
            expect_parts = [
                "touch=unavailable",
                "pen=uinput-tablet",
                "eraser=yes",
                "status=ready",
                "reason=fake-sink force-no-input=touch",
            ]
        else:
            expect_parts = [
                "touch=hyprland-pointer",
                "pen=unavailable",
                "eraser=no",
                "status=ready",
                "reason=fake-sink force-no-input=pen",
            ]
        emit(
            "PASS" if all(p in backend_line for p in expect_parts) else "FAIL",
            f"capability_force_no_input_{mode}_backend",
            f"line={backend_line!r}",
        )
        fs = open_session(fhost, input_req="default")
        if mode == "all":
            check_grant(
                "capability_force_no_input_all_no_grant",
                fs.grant,
                touch=False,
                pen=False,
                eraser=False,
                max_contacts=0,
                expected_present=False,
            )
            snap = ready_session(fhost, fs)
            send_line(fs, input_obj("touch", "down", 0, 0.5, 0.5))
            send_line(fs, input_obj("pen", "hover", 0, 0.5, 0.5))
            snap2 = wait_more_frames(fs, snap["frames"], 3.0)
            finish_bye(fhost, fs, expect_exit=True)
            flog = fhost.read_log()
            fa = read_actions(fhost.actions_path)
            emit(
                "PASS"
                if snap2["frames"] > snap["frames"]
                and not fa
                and f"input: session session={fs.session_id}" not in flog
                and "input summary:" not in flog
                else "FAIL",
                "capability_force_no_input_all_video_no_actions",
                f"frames {snap['frames']}->{snap2['frames']} actions={len(fa)} "
                f"no session/summary; video still streams",
            )
            force_results["all"] = {"actions": len(fa), "frames": snap2["frames"]}
        elif mode == "touch":
            check_grant(
                "capability_force_no_input_touch_narrowed_grant",
                fs.grant,
                touch=False,
                pen=True,
                eraser=True,
                max_contacts=10,
            )
            ready_session(fhost, fs)
            fd = Driver(fhost, fs, ctx)
            fd.reject(input_obj("touch", "down", 0, 0.5, 0.5), label="touch unavailable")
            fd.step(
                input_obj("pen", "hover", 0, 0.5, 0.5),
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
                label="pen granted",
            )
            fd.group_check(
                "capability_force_no_input_touch_grant_and_actions",
                "grant touch=off pen=on eraser=on; touch line rejected; pen hover action at (160,120) output",
            )
            snap = fs.reader.snapshot()
            finish_bye(fhost, fs, expect_exit=True)
            flog = fhost.read_log()
            fsum = check_summary(
                "capability_force_no_input_touch_counters",
                flog,
                fs.session_id,
                events=fd.sent,
                rejected=1,
                accepted=fd.sent - 1,
                suppressed=0,
                dropped=0,
                detail="(pen-only grant)",
            )
            fa = read_actions(fhost.actions_path)
            emit(
                "PASS"
                if not any(a.get("action") == "pointer_move" for a in fa)
                and any(a.get("action") == "tablet" and a.get("tool") == "pen" for a in fa)
                and snap["frames"] >= 1
                else "FAIL",
                "capability_force_no_input_touch_no_pointer_video",
                f"pointer_moves=0 pen_tablet_actions>0 frames={snap['frames']}",
            )
            emit(
                "PASS"
                if f"input: session session={fs.session_id} touch=off pen=on eraser=on max_contacts=10"
                in flog
                else "FAIL",
                "capability_force_no_input_touch_session_marker",
                "touch=off pen=on eraser=on max_contacts=10",
            )
            force_results["touch"] = {"summary": fsum, "actions": len(fa)}
        else:
            check_grant(
                "capability_force_no_input_pen_narrowed_grant",
                fs.grant,
                touch=True,
                pen=False,
                eraser=False,
                max_contacts=10,
            )
            ready_session(fhost, fs)
            fd = Driver(fhost, fs, ctx)
            fd.reject(input_obj("pen", "hover", 0, 0.5, 0.5), label="pen unavailable")
            fd.step(
                input_obj("touch", "down", 0, 0.5, 0.5),
                [
                    {"action": "pointer_move", "x": 160, "y": 120},
                    {"action": "pointer_button", "button": "left", "pressed": True},
                ],
                label="touch granted down",
            )
            fd.step(
                input_obj("touch", "up", 0, 0.5, 0.5),
                [{"action": "pointer_button", "button": "left", "pressed": False}],
                label="touch granted up",
            )
            fd.group_check(
                "capability_force_no_input_pen_grant_and_actions",
                "grant touch=on pen=off eraser=off; pen line rejected; touch down/up pointer actions at (160,120)",
            )
            snap = fs.reader.snapshot()
            finish_bye(fhost, fs, expect_exit=True)
            flog = fhost.read_log()
            fsum = check_summary(
                "capability_force_no_input_pen_counters",
                flog,
                fs.session_id,
                events=fd.sent,
                rejected=1,
                accepted=fd.sent - 1,
                suppressed=0,
                dropped=0,
                detail="(touch-only grant)",
            )
            fa = read_actions(fhost.actions_path)
            emit(
                "PASS"
                if not any(a.get("action") == "tablet" for a in fa)
                and any(a.get("action") == "pointer_move" for a in fa)
                and snap["frames"] >= 1
                else "FAIL",
                "capability_force_no_input_pen_no_tablet_video",
                f"tablet_actions=0 pointer_moves>0 frames={snap['frames']}",
            )
            emit(
                "PASS"
                if f"input: session session={fs.session_id} touch=on pen=off eraser=off max_contacts=10"
                in flog
                else "FAIL",
                "capability_force_no_input_pen_session_marker",
                "touch=on pen=off eraser=off max_contacts=10",
            )
            force_results["pen"] = {"summary": fsum, "actions": len(fa)}

    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "capability_state_cleaned",
        "state.json absent after all capability host runs",
    )
    ctx.write_metrics("capability_force_no_input", force_results)


# ---------------------------------------------------------------------------
# lifecycle mode
# ---------------------------------------------------------------------------
def scenario_lifecycle(ctx):
    fps = 10
    input_devices_before = snapshot_input_devices()

    # 1) disconnect after active touch+pen, then reconnect fresh state + bye cleanup
    host = HostRun(
        ctx,
        "life-disconnect",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=20,
    )
    host.start()
    s1 = open_session(host, input_req="default")
    check_grant(
        "lifecycle_disconnect_grant",
        s1.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    sid1 = s1.session_id
    ready_session(host, s1)
    d = Driver(host, s1, ctx)
    d.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["shift"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["shift"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="disconnect touch down",
    )
    d.step(
        input_obj("pen", "hover", 0, 0.25, 0.75),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["shift"], "pressed": False},
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 80,
                "y": 180,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            },
        ],
        label="disconnect pen hover cancels touch",
    )
    d.step(
        input_obj("pen", "down", 0, 0.25, 0.75, pressure=0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "down",
                "x": 80,
                "y": 180,
                "pressure": 4096,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="disconnect pen down",
    )
    # Abrupt disconnect without Bye. Touch was cancelled by pen proximity, so
    # only the active pen contact remains (contacts=1).
    if s1.reader is not None:
        s1.reader.close()
    else:
        try:
            s1.sock.close()
        except OSError:
            pass
    released_ok = host.wait_log(
        f"input: released session={sid1} contacts=1 reason=disconnect", timeout=4.0
    )
    host.wait_log(f"input summary: session={sid1}", timeout=2.0)
    log_after_disconnect = host.read_log()
    actions_after_disconnect = read_actions(host.actions_path)
    emit(
        "PASS" if released_ok else "FAIL",
        "lifecycle_disconnect_release",
        f"input: released session={sid1} contacts=1 reason=disconnect "
        f"(touch cancelled by pen; pen active)",
    )
    last_release = (
        actions_after_disconnect[-1]
        if actions_after_disconnect
        else None
    )
    emit(
        "PASS"
        if last_release is not None
        and last_release.get("action") == "release_all"
        and last_release.get("reason") == "disconnect"
        else "FAIL",
        "lifecycle_disconnect_release_all_last",
        f"last_action={last_release}",
    )
    time.sleep(0.2)
    emit(
        "PASS"
        if len(read_actions(host.actions_path)) == len(actions_after_disconnect)
        else "FAIL",
        "lifecycle_no_actions_after_release",
        f"actions stable at {len(actions_after_disconnect)} after release",
    )

    # Reconnect: fresh state, stale move rejected, touch works, Bye while active releases.
    s2 = open_session(host, input_req="default")
    sid2 = s2.session_id
    emit(
        "PASS" if s2.grant is not None and sid2 != sid1 else "FAIL",
        "lifecycle_reconnect_fresh_session",
        f"session1={sid1} session2={sid2} grant_present={s2.grant is not None}",
    )
    ready_session(host, s2)
    d2 = Driver(host, s2, ctx)
    d2.reject(input_obj("touch", "move", 0, 0.5, 0.5), label="stale contact move")
    d2.step(
        input_obj("touch", "down", 0, 0.25, 0.25),
        [
            {"action": "pointer_move", "x": 80, "y": 60},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="reconnect touch down",
    )
    d2.step(
        input_obj("touch", "up", 0, 0.25, 0.25),
        [{"action": "pointer_button", "button": "left", "pressed": False}],
        label="reconnect touch up",
    )
    d2.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["ctrl"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["ctrl"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="bye-active touch down",
    )
    d2.step(
        input_obj("pen", "down", 0, 0.5, 0.5, pressure=0.5),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["ctrl"], "pressed": False},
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
            },
        ],
        label="bye-active pen down cancels touch",
    )
    d2.group_check(
        "lifecycle_reconnect_touch_and_palm",
        "reconnect session fresh: stale move rejected, new down/up works, pen down cancels active "
        "touch button+modifiers before tablet down",
    )
    # Send Bye without lifting the pen (active contact=1).
    send_obj(s2, {"type": "bye"})
    bye_released = host.wait_log(
        f"input: released session={sid2} contacts=1 reason=bye", timeout=4.0
    )
    host.wait_log(f"input summary: session={sid2}", timeout=2.0)
    if s2.reader is not None:
        s2.reader.close()
    log_bye = host.read_log()
    actions_bye = read_actions(host.actions_path)
    last_bye = actions_bye[-1] if actions_bye else None
    emit(
        "PASS"
        if bye_released
        and last_bye is not None
        and last_bye.get("action") == "release_all"
        and last_bye.get("reason") == "bye"
        else "FAIL",
        "lifecycle_bye_release_active_input",
        f"input: released session={sid2} contacts=1 reason=bye last_action={last_bye}",
    )
    summary2 = check_summary(
        "lifecycle_reconnect_counters",
        log_bye,
        sid2,
        events=d2.sent,
        rejected=d2.rejected,
        accepted=d2.sent - d2.rejected,
        suppressed=0,
        dropped=0,
        detail="(stale move rejected; reconnect fresh state)",
    )
    # Sequence monotonic across sessions, all seq contiguous 1..N.
    actions_all = read_actions(host.actions_path)
    seq_ok = bool(actions_all) and all(
        a.get("seq") == i + 1 for i, a in enumerate(actions_all)
    )
    sessions_ok = {sid1, sid2}.issubset({a.get("session") for a in actions_all})
    emit(
        "PASS" if seq_ok and sessions_ok else "FAIL",
        "lifecycle_seq_monotonic_across_sessions",
        f"actions={len(actions_all)} seq=1..{len(actions_all)} sessions_include_both={sessions_ok}",
    )

    # SIGINT host after session ended
    rc, elapsed = stop_host_sigint(host, "lifecycle_stop_sigint_idle")
    emit(
        "PASS"
        if not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "lifecycle_state_cleaned_after_sigint",
        "state.json absent",
    )

    # 2) session_end via --seconds
    shost = HostRun(
        ctx,
        "life-session-end",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=True,
        seconds=2,
    )
    shost.start()
    ss = open_session(shost, input_req="default")
    ssid = ss.session_id
    check_grant(
        "lifecycle_session_end_grant",
        ss.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    ready_session(shost, ss)
    sd = Driver(shost, ss, ctx)
    sd.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["meta", "alt"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["alt", "meta"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="session_end touch down",
    )
    sd.step(
        input_obj("pen", "hover", 0, 0.25, 0.25),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["alt", "meta"], "pressed": False},
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 80,
                "y": 60,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            },
        ],
        label="session_end pen hover cancels touch",
    )
    sd.step(
        input_obj("pen", "down", 0, 0.25, 0.25, pressure=0.5),
        [
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "down",
                "x": 80,
                "y": 60,
                "pressure": 4096,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            }
        ],
        label="session_end pen down",
    )
    sd.group_check(
        "lifecycle_session_end_active_input",
        "touch down pressed button+alt,meta modifiers then pen hover cancelled them; pen held down at 2s limit",
    )
    rc = shost.wait_exit(10.0)
    slog = shost.read_log()
    sactions = read_actions(shost.actions_path)
    last_s = sactions[-1] if sactions else None
    emit(
        "PASS"
        if rc == 0
        and f"input: released session={ssid} contacts=1 reason=session_end" in slog
        and last_s is not None
        and last_s.get("action") == "release_all"
        and last_s.get("reason") == "session_end"
        and "cleanup complete" in slog
        else "FAIL",
        "lifecycle_session_end_release",
        f"rc={rc} released contacts=1 reason=session_end last_action={last_s} "
        f"cleanup_complete={'cleanup complete' in slog}",
    )
    summary_s = check_summary(
        "lifecycle_session_end_counters",
        slog,
        ssid,
        events=sd.sent,
        rejected=0,
        accepted=sd.sent,
        suppressed=0,
        dropped=0,
        detail="(duration limit)",
    )
    if ss.reader is not None:
        ss.reader.close()
    # No stuck pointer/pen: release_all is the last action and session summary exists.
    ctx.write_metrics(
        "lifecycle_session_end",
        {"session": ssid, "summary": summary_s, "actions": len(sactions)},
    )

    # 3) SIGINT/SIGTERM/SIGHUP on active fake-input sessions
    signal_results = {}
    for sig_name, sig in (
        ("sigint", signal.SIGINT),
        ("sigterm", signal.SIGTERM),
        ("sighup", signal.SIGHUP),
    ):
        h = HostRun(
            ctx,
            f"life-{sig_name}",
            extra=["--palm-guard-ms", "0"],
            fps=fps,
            once=False,
            seconds=20,
        )
        h.start()
        s = open_session(h, input_req="default")
        sid = s.session_id
        ready_session(h, s)
        dd = Driver(h, s, ctx)
        dd.step(
            input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["shift"]),
            [
                {"action": "pointer_move", "x": 160, "y": 120},
                {"action": "modifiers", "keys": ["shift"], "pressed": True},
                {"action": "pointer_button", "button": "left", "pressed": True},
            ],
            label=f"{sig_name} touch down",
        )
        dd.step(
            input_obj("pen", "hover", 0, 0.5, 0.5),
            [
                {"action": "pointer_button", "button": "left", "pressed": False},
                {"action": "modifiers", "keys": ["shift"], "pressed": False},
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
                },
            ],
            label=f"{sig_name} pen hover cancels touch",
        )
        dd.step(
            input_obj("pen", "down", 0, 0.5, 0.5, pressure=0.5),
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
            label=f"{sig_name} pen down",
        )
        dd.group_check(
            f"lifecycle_{sig_name}_active_input",
            "touch button+shift pressed, then pen hover cancelled touch and pen down held before signal",
        )
        t0 = time.monotonic()
        h.send_signal(sig)
        rc = h.wait_exit(5.0)
        elapsed = time.monotonic() - t0
        hlog = h.read_log()
        hactions = read_actions(h.actions_path)
        last_a = hactions[-1] if hactions else None
        if s.reader is not None:
            s.reader.close()
        ok = (
            rc == 0
            and elapsed <= 5.0
            and f"input: released session={sid} contacts=1 reason=stop" in hlog
            and last_a is not None
            and last_a.get("action") == "release_all"
            and last_a.get("reason") == "stop"
            and "cleanup complete" in hlog
            and not (ctx.runtime_dir / "state.json").exists()
        )
        emit(
            "PASS" if ok else "FAIL",
            f"lifecycle_{sig_name}_stop_release",
            f"rc={rc} elapsed_s={elapsed:.2f} released contacts=1 reason=stop "
            f"last_action={last_a} cleanup_complete={'cleanup complete' in hlog} state_absent="
            f"{not (ctx.runtime_dir / 'state.json').exists()}",
        )
        # Verify no actions appended after process exit/release.
        time.sleep(0.15)
        after_count = len(read_actions(h.actions_path))
        emit(
            "PASS" if after_count == len(hactions) else "FAIL",
            f"lifecycle_{sig_name}_no_actions_after_stop",
            f"actions stable at {len(hactions)}",
        )
        signal_results[sig_name] = {
            "rc": rc,
            "elapsed_s": elapsed,
            "actions": len(hactions),
            "released_contacts": 1,
        }

    # 4) vt-host stop command on active fake-input session
    chost = HostRun(
        ctx,
        "life-stop-command",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=20,
    )
    chost.start()
    cs = open_session(chost, input_req="default")
    csid = cs.session_id
    ready_session(chost, cs)
    cd = Driver(chost, cs, ctx)
    cd.step(
        input_obj("touch", "down", 0, 0.5, 0.5, modifiers=["shift"]),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "modifiers", "keys": ["shift"], "pressed": True},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="stop-cmd touch down",
    )
    cd.step(
        input_obj("pen", "down", 0, 0.5, 0.5, pressure=0.5),
        [
            # pen down cancels touch: button+modifiers released first
            {"action": "pointer_button", "button": "left", "pressed": False},
            {"action": "modifiers", "keys": ["shift"], "pressed": False},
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
            },
        ],
        label="stop-cmd pen down cancels touch",
    )
    cd.group_check("lifecycle_stop_command_active_input", "touch+pen active before vt-host stop")
    stop_cmd = [ctx.host_bin, "--runtime-dir", str(ctx.runtime_dir), "stop"]
    ctx.record_command(stop_cmd)
    t0 = time.monotonic()
    proc = subprocess.run(
        stop_cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10
    )
    rc = chost.wait_exit(5.0)
    elapsed = time.monotonic() - t0
    clog = chost.read_log()
    cactions = read_actions(chost.actions_path)
    last_c = cactions[-1] if cactions else None
    if cs.reader is not None:
        cs.reader.close()
    emit(
        "PASS" if proc.returncode == 0 else "FAIL",
        "lifecycle_stop_command_rc",
        f"vt-host stop rc={proc.returncode} stdout={short(proc.stdout)}",
    )
    ok = (
        rc == 0
        and elapsed <= 5.1
        and f"input: released session={csid} contacts=1 reason=stop" in clog
        and last_c is not None
        and last_c.get("action") == "release_all"
        and last_c.get("reason") == "stop"
        and "cleanup complete" in clog
        and not (ctx.runtime_dir / "state.json").exists()
    )
    emit(
        "PASS" if ok else "FAIL",
        "lifecycle_stop_command_release",
        f"host rc={rc} elapsed_s={elapsed:.2f} released contacts=1 reason=stop last_action={last_c} "
        f"cleanup_complete={'cleanup complete' in clog}",
    )
    signal_results["stop-command"] = {
        "rc": rc,
        "elapsed_s": elapsed,
        "actions": len(cactions),
    }

    # 5) SIGKILL active fake-input session, stale status, next start recovery, state schema
    khost = HostRun(
        ctx,
        "life-sigkill",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=20,
    )
    khost.start()
    ks = open_session(khost, input_req="default")
    ksid = ks.session_id
    ready_session(khost, ks)
    kd = Driver(khost, ks, ctx)
    kd.step(
        input_obj("touch", "down", 0, 0.5, 0.5),
        [
            {"action": "pointer_move", "x": 160, "y": 120},
            {"action": "pointer_button", "button": "left", "pressed": True},
        ],
        label="sigkill touch down",
    )
    kd.step(
        input_obj("pen", "hover", 0, 0.25, 0.75),
        [
            {"action": "pointer_button", "button": "left", "pressed": False},
            {
                "action": "tablet",
                "tool": "pen",
                "phase": "hover",
                "x": 80,
                "y": 180,
                "pressure": 0,
                "tilt_x": 0,
                "tilt_y": 0,
                "mapping": "output",
            },
        ],
        label="sigkill pen hover cancels touch",
    )
    kd.group_check(
        "lifecycle_sigkill_active_input",
        "touch pressed then cancelled by pen hover; pen hover active before SIGKILL",
    )
    state_path = ctx.runtime_dir / "state.json"
    state_before = json.loads(state_path.read_text()) if state_path.exists() else {}
    expected_state_keys = {
        "version",
        "pid",
        "pid_start_ticks",
        "boot_id",
        "output",
        "mode",
        "scale",
        "port",
        "serial",
        "started_at",
        "source",
        "output_created",
        "tunnel_added",
    }
    optional_state_keys = {"session"}
    emit(
        "PASS"
        if state_path.exists()
        and expected_state_keys.issubset(set(state_before))
        and set(state_before).issubset(expected_state_keys | optional_state_keys)
        and state_before.get("version") == 1
        and state_before.get("source") == "test-pattern"
        else "FAIL",
        "lifecycle_state_schema_before_sigkill",
        f"state_keys={sorted(state_before)} version={state_before.get('version')} "
        f"source={state_before.get('source')} output={state_before.get('output')}",
    )
    khost.send_signal(signal.SIGKILL)
    krc = khost.wait_exit(5.0)
    if ks.reader is not None:
        ks.reader.close()
    emit(
        "PASS" if krc == -signal.SIGKILL or krc != 0 else "FAIL",
        "lifecycle_sigkill_exit",
        f"host killed by SIGKILL rc={krc}",
    )
    emit(
        "PASS" if state_path.exists() else "FAIL",
        "lifecycle_sigkill_state_remains",
        "state.json remains after SIGKILL (stale) as expected",
    )
    status_cmd = [ctx.host_bin, "--runtime-dir", str(ctx.runtime_dir), "status"]
    ctx.record_command(status_cmd)
    status_proc = subprocess.run(
        status_cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10
    )
    status_ok = (
        status_proc.returncode == 3
        and "status: stale" in status_proc.stdout
        and "stale=yes" in status_proc.stdout
        and f"pid={state_before.get('pid')}" in status_proc.stdout
    )
    emit(
        "PASS" if status_ok else "FAIL",
        "lifecycle_sigkill_status_stale",
        f"status rc={status_proc.returncode} stdout={short(status_proc.stdout)}",
    )

    # Next start recovers stale state and brings up fresh input capabilities.
    rhost = HostRun(
        ctx,
        "life-sigkill-recover",
        extra=["--palm-guard-ms", "0"],
        fps=fps,
        once=False,
        seconds=20,
    )
    rhost.start()
    rlog0 = rhost.read_log()
    state_after = json.loads(state_path.read_text()) if state_path.exists() else {}
    emit(
        "PASS"
        if expected_state_keys.issubset(set(state_after))
        and set(state_after).issubset(expected_state_keys | optional_state_keys)
        and state_after.get("version") == 1
        and "stale state cleared" in rlog0
        and "input: backend touch=hyprland-pointer pen=uinput-tablet eraser=yes "
        "max_contacts=10 status=ready reason=fake-sink" in rlog0
        else "FAIL",
        "lifecycle_sigkill_recovery_fresh_capabilities",
        f"stale_cleared={'stale state cleared' in rlog0} state_keys={sorted(state_after)} "
        f"required_present={expected_state_keys.issubset(set(state_after))} "
        f"backend_ready={'status=ready reason=fake-sink' in rlog0}",
    )
    # Running status reports fresh pid and running state.
    status_running = subprocess.run(
        status_cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10
    )
    emit(
        "PASS"
        if status_running.returncode == 0
        and "status: running" in status_running.stdout
        and f"pid={state_after.get('pid')}" in status_running.stdout
        else "FAIL",
        "lifecycle_sigkill_recovery_status_running",
        f"status rc={status_running.returncode} stdout={short(status_running.stdout)}",
    )
    # Stop recovered host via SIGINT; verify cleanup + stopped status.
    rrc, relapsed = stop_host_sigint(rhost, "lifecycle_sigkill_recover_stop")
    after_proc = subprocess.run(
        status_cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=10
    )
    emit(
        "PASS"
        if rrc == 0
        and not state_path.exists()
        and after_proc.returncode == 3
        and "status: stopped" in after_proc.stdout
        else "FAIL",
        "lifecycle_sigkill_recovery_cleanup",
        f"host rc={rrc} state_absent={not state_path.exists()} status_rc={after_proc.returncode} "
        f"status_stdout={short(after_proc.stdout)}",
    )
    ctx.write_metrics(
        "lifecycle",
        {
            "disconnect_summary": summary2,
            "session_end_summary": summary_s,
            "signals": signal_results,
            "sigkill_state_version": state_before.get("version"),
            "sigkill_rc": krc,
        },
    )

    # 6) Global fake-sink lifecycle safety checks
    input_devices_after = snapshot_input_devices()
    emit(
        "PASS" if input_devices_before == input_devices_after else "FAIL",
        "lifecycle_no_uinput_leak",
        "input device snapshot identical before/after lifecycle mode "
        f"(/dev/uinput + /dev/input + /sys/class/input; sysfs_names_include_virtual_tablet="
        f"{'Virtual Tablet' in input_devices_after})",
    )
    ctx.check_tools_untouched("lifecycle_no_real_tools_invoked")
    # Fake-sink cannot exercise kernel uinput teardown on SIGKILL: defer honestly.
    emit(
        "PENDING",
        "lifecycle_real_sigkill_uinput",
        "DEFERRED: requires real /dev/uinput (not writable by desktop user; sudo udev/group "
        "change needed) and operator probe; fake-sink SIGKILL proves process/state cleanup only, "
        "not kernel/compositor uinput teardown",
    )
    # Deferred real Hyprland cursor warp is also recorded here for visibility.
    emit(
        "PENDING",
        "lifecycle_real_hyprland_cursor_warp",
        "DEFERRED: real Hyprland cursor/pointer backend (hl.dsp.cursor.move IPC) not exercised in "
        "device-free fake-sink mode; requires real input stack/cursor warp spike and operator "
        "scratch workspace; fake-sink verified cursor unchanged only",
    )


def snapshot_input_devices():
    out = []
    out.append("dev_uinput:")
    try:
        st = os.stat("/dev/uinput")
        out.append(f"present mode={oct(stat.S_IMODE(st.st_mode))} rdev={st.st_rdev}")
    except OSError:
        out.append("absent")
    out.append("dev_input:")
    try:
        entries = sorted(os.listdir("/dev/input"))
    except OSError:
        entries = []
    for name in entries:
        out.append(name)
    out.append("sys_class_input:")
    names = []
    try:
        for entry in sorted(os.listdir("/sys/class/input")):
            name_path = Path("/sys/class/input") / entry / "name"
            try:
                names.append(f"{entry} name={name_path.read_text().strip()}")
            except OSError:
                names.append(f"{entry} name=")
    except OSError:
        pass
    out.extend(names)
    return "\n".join(out)


# ---------------------------------------------------------------------------
# concurrency mode
# ---------------------------------------------------------------------------
STREAM_INTERVAL_RE = re.compile(
    r"^stream: .*send_fps=([0-9.]+) send_mbps=([0-9.]+) capture_fps=([0-9.]+) "
    r"capture_drops=(\d+) capture_drops_interval=(\d+) "
    r"capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+)",
    re.M,
)
STREAM_SUMMARY_RE = re.compile(
    r"^stream summary: (\d+) frames, ([0-9.]+) MB sent, ([0-9.]+) s, "
    r"([0-9.]+) fps average, send_fps=([0-9.]+) send_mbps=([0-9.]+) "
    r"capture_fps=([0-9.]+) capture_drops=(\d+) "
    r"capture_to_send_avg_ms=([0-9.]+) capture_to_send_max_ms=([0-9.]+)",
    re.M,
)


def parse_stream_metrics(log):
    intervals = [
        {
            "send_fps": float(m.group(1)),
            "send_mbps": float(m.group(2)),
            "capture_fps": float(m.group(3)),
            "capture_drops": int(m.group(4)),
            "capture_drops_interval": int(m.group(5)),
            "capture_to_send_avg_ms": float(m.group(6)),
            "capture_to_send_max_ms": float(m.group(7)),
        }
        for m in STREAM_INTERVAL_RE.finditer(log)
    ]
    sm = STREAM_SUMMARY_RE.search(log)
    summary = None
    if sm:
        summary = {
            "frames": int(sm.group(1)),
            "mb_sent": float(sm.group(2)),
            "elapsed_s": float(sm.group(3)),
            "fps_average": float(sm.group(4)),
            "send_fps": float(sm.group(5)),
            "send_mbps": float(sm.group(6)),
            "capture_fps": float(sm.group(7)),
            "capture_drops": int(sm.group(8)),
            "capture_to_send_avg_ms": float(sm.group(9)),
            "capture_to_send_max_ms": float(sm.group(10)),
        }
    return intervals, summary


def host_log_has_error(log):
    if re.search(r"panicked at|^ERROR\b", log, re.M):
        return True
    if "encoder: failed" in log or "stream ended unexpectedly" in log:
        return True
    return False


def scenario_concurrency(ctx):
    duration = max(1, ctx.seconds)
    fps = 60
    base_extra = ["--palm-guard-ms", "0"]

    # ---- baseline: M3-style old client (no hello.input), no input flood ----
    bhost = HostRun(
        ctx,
        "conc-baseline",
        extra=base_extra,
        fps=fps,
        once=True,
        seconds=duration + 12,
    )
    bhost.start()
    bs = open_session(bhost, input_req=None)
    bsid = bs.session_id
    emit(
        "PASS" if bs.grant is None else "FAIL",
        "concurrency_baseline_no_input_grant",
        f"old-style hello (no hello.input) grant={bs.grant!r}",
    )
    bsnap0 = ready_session(bhost, bs)
    t0 = time.monotonic()
    while time.monotonic() - t0 < duration:
        time.sleep(0.1)
    bsnap1 = bs.reader.snapshot()
    finish_bye(bhost, bs, expect_exit=True)
    blog = bhost.read_log()
    b_intervals, b_summary = parse_stream_metrics(blog)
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
        and not host_log_has_error(blog)
        else "FAIL",
        "concurrency_baseline_video",
        f"frames={bsnap1['frames']} summary_send_fps={b_summary['send_fps'] if b_summary else None:.2f} "
        f"interval_mean_send_fps={b_mean:.2f} intervals={len(b_intervals)} "
        f"capture_drops={b_summary['capture_drops'] if b_summary else None} "
        f"elapsed_s={b_summary['elapsed_s'] if b_summary else None:.2f}",
    )

    # ---- flood: 120 Hz touch + 240 Hz pen, palm/cancel/tool switches, invalid lines, burst ----
    fhost = HostRun(
        ctx,
        "conc-flood",
        extra=base_extra,
        fps=fps,
        once=True,
        seconds=duration + 12,
    )
    fhost.start()
    fs = open_session(fhost, input_req="default")
    fsid = fs.session_id
    check_grant(
        "concurrency_flood_grant",
        fs.grant,
        touch=True,
        pen=True,
        eraser=True,
        max_contacts=10,
    )
    fsnap0 = ready_session(fhost, fs)
    token = fhost.token

    sent_final = 0
    rejected_expected = 0
    suppressed_expected = 0
    interval_ticks = 0.05
    total_ticks = int(round(duration / interval_ticks))
    burst_tick = total_ticks // 2
    start = time.monotonic()
    next_tick = start
    frame_samples = []
    rnd_phase = 0

    invalid_payloads = [
        '{"type":"input","tool":"touch","phase":"down"\n',
        '{"type":"input","tool":"finger","phase":"down","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"wiggle","contact":0,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":11,"x":0.5,"y":0.5}\n',
        '{"type":"input","tool":"touch","phase":"down","contact":0,"x":NaN,"y":0.5}\n',
    ]
    invalid_ticks = {total_ticks // 6, total_ticks // 3, total_ticks // 2 - 10, (2 * total_ticks) // 3, (5 * total_ticks) // 6}

    for tick in range(total_ticks):
        now = time.monotonic()
        if now < next_tick:
            time.sleep(next_tick - now)
        next_tick += interval_ticks
        phase = (tick % 40) / 40.0
        x = 0.5 + 0.45 * math.sin(2 * math.pi * phase)
        y = 0.5 + 0.45 * math.cos(2 * math.pi * phase)
        lines = []
        if tick > 0 and tick % (20 * 2) == 0 and tick != burst_tick:
            # Palm-priority phase: pen hover activates palm rejection, then touch down+move are suppressed.
            lines.append(json.dumps(input_obj("pen", "hover", 0, x, y), separators=(",", ":")) + "\n")
            lines.append(json.dumps(input_obj("touch", "down", 0, x, y), separators=(",", ":")) + "\n")
            lines.append(json.dumps(input_obj("touch", "move", 0, x * 0.9, y * 0.9), separators=(",", ":")) + "\n")
            lines.append(json.dumps(input_obj("pen", "down", 0, x, y, pressure=0.4), separators=(",", ":")) + "\n")
            lines.append(json.dumps(input_obj("pen", "up", 0, x, y), separators=(",", ":")) + "\n")
            suppressed_expected += 2
        else:
            # Touch 6 events -> 120 Hz: down, 4 moves, up (cancel every 5th tick).
            touch = [
                input_obj("touch", "down", 0, x, y, modifiers=["shift"] if tick % 5 == 0 else []),
                input_obj("touch", "move", 0, x + 0.01, y + 0.01),
                input_obj("touch", "move", 0, x - 0.01, y + 0.01),
                input_obj("touch", "move", 0, x - 0.01, y - 0.01),
                input_obj("touch", "move", 0, x + 0.01, y - 0.01),
                input_obj("touch", "cancel" if tick % 5 == 4 else "up", 0, x, y),
            ]
            for obj in touch:
                lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
            # Pen 12 events -> 240 Hz: down, 10 moves, up (hover+cancel/tool switch every 5th tick).
            if tick % 5 == 4:
                pen = [input_obj("pen", "hover", 0, x, y)]
                pen.append(input_obj("eraser" if tick % 20 == 4 else "pen", "down", 0, x, y, pressure=0.25))
                for j in range(9):
                    pen.append(
                        input_obj(
                            "eraser" if tick % 20 == 4 else "pen",
                            "move",
                            0,
                            (x + 0.05 * j / 9) % 1.0,
                            (y - 0.03 * j / 9) % 1.0,
                            pressure=min(1.0, 0.25 + 0.05 * j),
                        )
                    )
                pen.append(input_obj("eraser" if tick % 20 == 4 else "pen", "cancel", 0, x, y))
            else:
                pen = [input_obj("pen", "down", 0, x, y, pressure=0.5)]
                for j in range(10):
                    pen.append(
                        input_obj(
                            "pen",
                            "move",
                            0,
                            (x + 0.04 * j / 10) % 1.0,
                            (y + 0.02 * j / 10) % 1.0,
                            pressure=min(1.0, 0.5 + 0.03 * j),
                        )
                    )
                pen.append(input_obj("pen", "up", 0, x, y))
            for obj in pen:
                lines.append(json.dumps(obj, separators=(",", ":")) + "\n")
        if tick in invalid_ticks:
            lines.append(invalid_payloads[(tick // 7) % len(invalid_payloads)])
            rejected_expected += 1
        if tick == burst_tick:
            # Rate-limit/queue burst: 4500 valid terminal touch cancels (contact 9 idle).
            burst = (
                '{"type":"input","tool":"touch","phase":"cancel","contact":9,"x":0.5,"y":0.5}\n'
                * 4500
            )
            lines.append(burst)
        payload = "".join(lines).encode("utf-8")
        sent_final += payload.count(b"\n")
        fs.sock.sendall(payload)
        if tick % 10 == 9:
            snap = fs.reader.snapshot()
            frame_samples.append(snap["frames"])

    # Allow queue/input thread to drain before Bye.
    time.sleep(0.6)
    fsnap1 = fs.reader.snapshot()
    finish_bye(fhost, fs, expect_exit=True)
    flog = fhost.read_log()
    factions = read_actions(fhost.actions_path)
    fsummary = summary_for(flog, fsid)
    fstats = stats_for(flog, fsid)
    f_intervals, f_summary = parse_stream_metrics(flog)

    count_input_sessions = flog.count(f"input: session session={fsid}")
    last_action = factions[-1] if factions else None
    emit(
        "PASS"
        if count_input_sessions == 1
        and last_action is not None
        and last_action.get("action") == "release_all"
        and last_action.get("reason") == "bye"
        else "FAIL",
        "concurrency_single_session_and_release",
        f"input_session_markers={count_input_sessions} actions={len(factions)} last_action={last_action}",
    )

    if fsummary is not None:
        errs = []
        if fsummary["events"] != sent_final:
            errs.append(f"events={fsummary['events']} sent={sent_final}")
        if fsummary["rejected"] != rejected_expected:
            errs.append(f"rejected={fsummary['rejected']} expected={rejected_expected}")
        if fsummary["suppressed_touch"] != suppressed_expected:
            errs.append(
                f"suppressed_touch={fsummary['suppressed_touch']} expected={suppressed_expected}"
            )
        if fsummary["accepted"] + fsummary["rejected"] + fsummary["dropped"] != fsummary["events"]:
            errs.append(
                f"accounting accepted+rejected+dropped="
                f"{fsummary['accepted'] + fsummary['rejected'] + fsummary['dropped']} "
                f"!= events={fsummary['events']}"
            )
        if fsummary["dropped"] <= 0:
            errs.append("expected rate/queue drops >0 from 4500-line burst")
        if fsummary["dropped"] > fsummary["events"]:
            errs.append(f"dropped={fsummary['dropped']} > events={fsummary['events']}")
        if not (
            math.isfinite(fsummary["latency_avg_ms"])
            and math.isfinite(fsummary["latency_max_ms"])
            and 0.0 <= fsummary["latency_avg_ms"] <= fsummary["latency_max_ms"]
        ):
            errs.append(
                f"latency invalid avg={fsummary['latency_avg_ms']} max={fsummary['latency_max_ms']}"
            )
        if not (
            58.0 <= f_summary["send_fps"] <= 62.0
            if f_summary
            else False
        ):
            errs.append(f"flood_send_fps={f_summary['send_fps'] if f_summary else None}")
        emit(
            "PASS" if not errs else "FAIL",
            "concurrency_input_counters_and_latency",
            f"sent_lines={sent_final} events={fsummary['events']} accepted={fsummary['accepted']} "
            f"rejected={fsummary['rejected']} (expected {rejected_expected}) "
            f"dropped={fsummary['dropped']} suppressed_touch={fsummary['suppressed_touch']} "
            f"(expected {suppressed_expected}) latency_avg_ms={fsummary['latency_avg_ms']:.3f} "
            f"latency_max_ms={fsummary['latency_max_ms']:.3f} stats_intervals={len(fstats)}"
            + (f" errors={errs}" if errs else ""),
        )
        latency_targets = (
            "PASS"
            if fsummary["latency_avg_ms"] <= 10.0 and fsummary["latency_max_ms"] <= 50.0
            else "WARN"
        )
        emit(
            latency_targets,
            "concurrency_latency_targets",
            f"actual avg={fsummary['latency_avg_ms']:.3f}ms max={fsummary['latency_max_ms']:.3f}ms "
            f"targets avg<=10ms max<=50ms",
        )

    # Video comparison baseline vs flood.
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
        if abs(f_summary["send_fps"] - (b_summary["send_fps"] if b_summary else 0.0)) > 2.0:
            video_errs.append(
                f"send_fps delta flood={f_summary['send_fps']:.2f} "
                f"baseline={b_summary['send_fps'] if b_summary else None:.2f}"
            )
        if f_summary["capture_drops"] != (b_summary["capture_drops"] if b_summary else -1):
            video_errs.append("capture_drops differs from baseline")
        if host_log_has_error(flog):
            video_errs.append("host log error/panic")
    emit(
        "PASS" if not video_errs else "FAIL",
        "concurrency_video_fps_drops_unaffected",
        f"baseline_send_fps={b_summary['send_fps'] if b_summary else None:.2f} "
        f"flood_send_fps={f_summary['send_fps'] if f_summary else None:.2f} "
        f"flood_interval_mean_send_fps={f_mean:.2f} "
        f"baseline_capture_drops={b_summary['capture_drops'] if b_summary else None} "
        f"flood_capture_drops={f_summary['capture_drops'] if f_summary else None} "
        f"flood_intervals={len(f_intervals)} baseline_intervals={len(b_intervals)} "
        f"host_error={host_log_has_error(flog)}"
        + (f" errors={video_errs}" if video_errs else ""),
    )
    # Stream summary validity markers.
    emit(
        "PASS"
        if f_summary is not None
        and b_summary is not None
        and fsummary is not None
        and all(
            math.isfinite(i["send_fps"]) and math.isfinite(i["capture_to_send_avg_ms"])
            for i in f_intervals
        )
        else "FAIL",
        "concurrency_stream_summary_valid",
        f"flood_summary={'present' if f_summary else 'missing'} baseline_summary="
        f"{'present' if b_summary else 'missing'} input_summary={'present' if fsummary else 'missing'}",
    )
    emit(
        "PASS"
        if not host_log_has_error(flog)
        and not host_log_has_error(blog)
        and "cleanup complete" in flog
        and "cleanup complete" in blog
        and not (ctx.runtime_dir / "state.json").exists()
        else "FAIL",
        "concurrency_cleanup",
        f"flood_cleanup_complete={'cleanup complete' in flog} baseline_cleanup_complete="
        f"{'cleanup complete' in blog} state_absent={not (ctx.runtime_dir / 'state.json').exists()} "
        f"host_errors=0",
    )
    ctx.check_tools_untouched("concurrency_no_real_tools_invoked")

    # Actions schema quick checks beyond bash validator: session match + seq monotonic.
    if factions:
        all_sid = all(a.get("session") == fsid for a in factions)
        seq_mono = all(
            is_int(a.get("seq")) and (i == 0 or a["seq"] > factions[i - 1]["seq"])
            for i, a in enumerate(factions)
        )
    else:
        all_sid = False
        seq_mono = False
    emit(
        "PASS" if all_sid and seq_mono else "FAIL",
        "concurrency_actions_session_seq",
        f"actions={len(factions)} all_session={all_sid} seq_strictly_increasing={seq_mono}",
    )
    ctx.write_metrics(
        "concurrency",
        {
            "duration_s": duration,
            "fps_target": fps,
            "flood_session": fsid,
            "sent_lines": sent_final,
            "expected_rejected": rejected_expected,
            "expected_suppressed_touch": suppressed_expected,
            "flood_summary": fsummary,
            "flood_stream_summary": f_summary,
            "baseline_stream_summary": b_summary,
            "flood_interval_mean_send_fps": f_mean,
            "baseline_interval_mean_send_fps": b_mean,
            "flood_actions": len(factions),
            "host_log_has_error": host_log_has_error(flog),
        },
    )


# ---------------------------------------------------------------------------
def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "mode",
        choices=["fake-sink", "capability", "lifecycle", "concurrency"],
    )
    parser.add_argument("--host-bin", required=True)
    parser.add_argument("--run-dir", required=True)
    parser.add_argument("--runtime-dir", required=True)
    parser.add_argument("--seconds", type=int, default=30)
    args = parser.parse_args()

    ctx = RunContext(
        args.host_bin, args.run_dir, args.runtime_dir, args.seconds
    )
    try:
        if args.mode == "fake-sink":
            scenario_fake_sink(ctx)
        elif args.mode == "capability":
            scenario_capability(ctx)
        elif args.mode == "lifecycle":
            scenario_lifecycle(ctx)
        elif args.mode == "concurrency":
            scenario_concurrency(ctx)
    except Exception as exc:  # noqa: BLE001
        emit(
            "FAIL",
            f"{args.mode}_scenario_exception",
            short(redact(f"{type(exc).__name__}: {exc}")),
        )
    finally:
        for host in list(ctx.active_hosts):
            host.cleanup()
    return 0


if __name__ == "__main__":
    sys.exit(main())

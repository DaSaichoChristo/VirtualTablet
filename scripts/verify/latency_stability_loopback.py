#!/usr/bin/env python3
"""Device-free long-run stability reproduction for the Virtual Tablet host.

Runs vt-host in --no-adb mode with a synthetic (or fake-capture) live stream
through the host's incremental MPEG-TS read path, and connects an Android-like
loopback client that:

  * parses SPS/PPS and frame messages;
  * validates every access unit's Annex B framing (AUD/IDR consistency,
    non-empty, bounded size) and records PTS monotonicity;
  * exercises the same 8-frame bounded queue + drop-to-keyframe semantics as
    android StreamSession.submitFrame();
  * models a decoder stall when a malformed/truncated AU arrives so corrupt
    demuxer output surfaces as queue overflow + keyframe requests;
  * optionally decodes a sample of received AUs with FFmpeg to detect
    truncated H.264 bitstreams that still look structurally plausible.

Exit status is non-zero unless startup drops are zero and the steady-state
drop-to-keyframe event count is zero (and all AUs validate).

Use --stress-large-pes (with e.g. --bitrate 100M) to force every frame into the
>64 KiB length-0 PES path which stresses large-keyframe boundaries. The fake
`ffmpeg` wrapper restores an unbounded VBV buffer for that stress only, so the
host's production VBV cap does not mask demuxer bugs.
"""

import argparse
import json
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from collections import deque

MSG_SPS = 1
MSG_PPS = 2
MSG_FRAME = 3
MSG_JSON = 16
FLAG_KEYFRAME = 1
FRAME_QUEUE_CAPACITY = 8  # must match android StreamSession.FRAME_QUEUE_CAPACITY

DEVICE = {
    "manufacturer": "Loopback",
    "model": "AndroidMimic",
    "android_release": "14",
    "sdk": 34,
    "display_width": 1920,
    "display_height": 1200,
    "refresh_hz": 60.0,
    "display_mode_width": 1920,
    "display_mode_height": 1200,
    "supported_refresh_rates": [60.0],
    "preferred_refresh_rate": 60.0,
}


def recv_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("connection closed")
        buf.extend(chunk)
    return bytes(buf)


def read_msg(sock):
    raw = recv_exact(sock, 16)
    msg_type, flags, reserved, length, pts = struct.unpack("<BBHIQ", raw)
    if msg_type == 0 or reserved != 0:
        raise ValueError(f"bad media header type={msg_type} reserved={reserved}")
    payload = recv_exact(sock, length) if length else b""
    return msg_type, flags, pts, payload


def annexb_nal_types(payload):
    """Return list of NAL types in an Annex B payload (host sends 4-byte starts)."""
    types = []
    i = 0
    n = len(payload)
    while i + 3 <= n:
        if payload[i : i + 4] == b"\x00\x00\x00\x01":
            if i + 4 < n:
                types.append(payload[i + 4] & 0x1F)
            i += 4
        elif payload[i : i + 3] == b"\x00\x00\x01":
            if i + 3 < n:
                types.append(payload[i + 3] & 0x1F)
            i += 3
        else:
            i += 1
    return types


def validate_frame(payload, keyframe):
    """Structural validation of a host frame (SPS/PPS are stripped by host)."""
    if not payload:
        return "empty payload"
    if len(payload) > 8 * 1024 * 1024:
        return f"oversized payload {len(payload)} bytes"
    if not payload.startswith(b"\x00\x00\x00\x01"):
        return "missing 4-byte Annex B start code"
    types = annexb_nal_types(payload)
    if not types:
        return "no NAL units"
    if types[0] != 9:
        return f"first NAL is type {types[0]}, expected AUD (9)"
    has_idr = 5 in types
    has_slice = any(t in (1, 5) for t in types)
    if not has_slice:
        return "no VCL slice NAL (type 1/5)"
    if keyframe and not has_idr:
        return "keyframe flag set but no IDR slice (type 5)"
    if not keyframe and has_idr:
        return "keyframe flag clear but IDR slice present"
    return None


class StabilityLoopback:
    def __init__(self, port, token, decoder_delay, duration, fps):
        self.port = port
        self.token = token
        self.decoder_delay = decoder_delay
        self.duration = duration
        self.fps = fps
        self.frame_period = 1.0 / max(1, fps)
        self.queue = deque()
        self.cv = threading.Condition()
        self.awaiting_keyframe = False
        self.received = 0
        self.rendered = 0
        self.dropped = 0
        self.startup_dropped = None
        self.first_idr_received_index = None
        self.first_idr_processed_index = None
        self.running = True
        self.drop_to_keyframe_events = 0
        self.queue_overflow_events = 0
        self.malformed_frames = 0
        self.malformed_examples = []
        self.delayed_bursts = []
        self.gaps = []
        self.pts_order_errors = 0
        self.last_pts = None
        self.last_arrival = None
        self.window_received = 0
        self.sps = None
        self.pps = None
        self.decode_frames = []
        self.decode_sample_limit = 60
        self.stall_until = 0.0
        self.validation_lock = threading.Lock()

    def note_malformed(self, reason, payload_len):
        with self.validation_lock:
            self.malformed_frames += 1
            if len(self.malformed_examples) < 5:
                self.malformed_examples.append(f"{reason} (len={payload_len})")
        # A corrupt AU makes MediaCodec flush/stall in production; queue fills
        # and the client requests a keyframe. Model a short stall so the normal
        # submitFrame drop-to-keyframe path fires deterministically.
        self.stall_until = max(self.stall_until, time.monotonic() + 0.35)

    def submit(self, keyframe):
        """Mirror StreamSession.submitFrame(); returns True for keyframe request."""
        with self.cv:
            if self.awaiting_keyframe:
                if not keyframe:
                    self.dropped += 1
                    return False
                self.awaiting_keyframe = False
            if len(self.queue) < FRAME_QUEUE_CAPACITY:
                self.queue.append(keyframe)
                self.cv.notify()
                return False
            self.queue_overflow_events += 1
            self.queue.clear()
            self.dropped += FRAME_QUEUE_CAPACITY
            if keyframe:
                self.queue.append(keyframe)
                self.cv.notify()
                return False
            self.dropped += 1
            self.awaiting_keyframe = True
            return True

    def read_validated_frame(self, sock):
        msg_type, flags, pts, payload = read_msg(sock)
        if msg_type != MSG_FRAME:
            return None
        self.received += 1
        keyframe = bool(flags & FLAG_KEYFRAME)
        now = time.monotonic()
        if self.last_arrival is not None:
            dt = now - self.last_arrival
            # A frame delayed by the demuxer until the next PES start shows up
            # as a close pair of AUs whose PTS spacing is still a full frame.
            if 0 < dt < self.frame_period * 0.25:
                if self.last_pts is not None and pts > self.last_pts:
                    self.delayed_bursts.append(
                        {
                            "frame": self.received,
                            "arrival_gap_ms": round(dt * 1000.0, 3),
                            "pts_gap_ms": round((pts - self.last_pts) / 1000.0, 3),
                        }
                    )
            if dt > max(0.25, self.frame_period * 15):
                self.gaps.append(
                    {"frame": self.received, "gap_ms": round(dt * 1000.0, 1)}
                )
        self.last_arrival = now
        if self.last_pts is not None and pts <= self.last_pts:
            self.pts_order_errors += 1
        self.last_pts = pts
        if keyframe and self.first_idr_received_index is None:
            self.first_idr_received_index = self.received
        error = validate_frame(payload, keyframe)
        if error:
            self.note_malformed(error, len(payload))
        elif len(self.decode_frames) < self.decode_sample_limit:
            self.decode_frames.append(payload)
        return keyframe

    def run(self):
        sock = socket.create_connection(("127.0.0.1", self.port), timeout=5.0)
        try:
            sock.sendall(
                (
                    json.dumps(
                        {
                            "type": "hello",
                            "protocol": 1,
                            "token": self.token,
                            "device": DEVICE,
                            "codecs": ["h264"],
                        }
                    )
                    + "\n"
                ).encode()
            )
            msg_type, flags, pts, payload = read_msg(sock)
            if msg_type != MSG_JSON:
                raise RuntimeError(f"expected stream_start JSON, got type {msg_type}")
            start = json.loads(payload)
            if start.get("type") != "stream_start":
                raise RuntimeError(f"unexpected host message: {start}")
            sock.sendall(b'{"type":"ready"}\n')
            got_sps = got_pps = False
            while not (got_sps and got_pps):
                msg_type, flags, pts, payload = read_msg(sock)
                if msg_type == MSG_SPS:
                    self.sps = payload
                    got_sps = True
                elif msg_type == MSG_PPS:
                    self.pps = payload
                    got_pps = True
                elif msg_type == MSG_JSON:
                    pass
                else:
                    raise RuntimeError(
                        f"unexpected message type {msg_type} before SPS/PPS"
                    )
            reader = threading.Thread(target=self.reader_loop, args=(sock,), daemon=True)
            decoder = threading.Thread(target=self.decoder_loop, daemon=True)
            reader.start()
            decoder.start()
            time.sleep(self.duration)
            self.running = False
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            with self.cv:
                self.cv.notify_all()
            reader.join(timeout=1.0)
            decoder.join(timeout=1.0)
        finally:
            try:
                sock.close()
            except OSError:
                pass
        if self.first_idr_processed_index is None:
            raise RuntimeError("loopback never processed a keyframe")

    def reader_loop(self, sock):
        try:
            while self.running:
                keyframe = self.read_validated_frame(sock)
                if keyframe is None:
                    continue
                need = self.submit(keyframe)
                if need:
                    self.drop_to_keyframe_events += 1
        except EOFError:
            pass
        except Exception as exc:  # noqa: BLE001
            self.gaps.append({"frame": self.received, "error": f"{type(exc).__name__}: {exc}"})
        finally:
            with self.cv:
                self.cv.notify_all()

    def decoder_loop(self):
        if self.decoder_delay > 0:
            time.sleep(self.decoder_delay)
        period = self.frame_period
        next_due = time.monotonic()
        while self.running:
            now = time.monotonic()
            if now < self.stall_until:
                time.sleep(min(0.01, self.stall_until - now))
                continue
            with self.cv:
                while self.running and not self.queue:
                    self.cv.wait(timeout=0.05)
                if not self.running:
                    return
                # Drop any frames that arrived while the decoder was stalled,
                # mirroring the bounded queue overflowing on a slow decoder.
                keyframe = self.queue.popleft()
            if keyframe and self.first_idr_processed_index is None:
                self.first_idr_processed_index = self.received
                self.startup_dropped = self.dropped
            self.rendered += 1
            next_due += period
            delay = next_due - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            else:
                next_due = time.monotonic()

    def decode_sample(self, ffmpeg_bin):
        if not self.decode_frames or self.sps is None or self.pps is None:
            return {"checked": 0, "errors": []}
        data = bytearray()
        data.extend(b"\x00\x00\x00\x01" + self.sps)
        data.extend(b"\x00\x00\x00\x01" + self.pps)
        for frame in self.decode_frames:
            data.extend(frame)
        try:
            proc = subprocess.run(
                [
                    ffmpeg_bin,
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-xerror",
                    "-err_detect",
                    "explode",
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-an",
                    "-f",
                    "null",
                    "-",
                ],
                input=bytes(data),
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                timeout=60,
            )
            err = proc.stderr.decode("utf-8", "replace").strip()
            return {
                "checked": len(self.decode_frames),
                "exit": proc.returncode,
                "errors": err.splitlines()[:5] if err else [],
            }
        except Exception as exc:  # noqa: BLE001
            return {
                "checked": len(self.decode_frames),
                "exit": -1,
                "errors": [f"{type(exc).__name__}: {exc}"],
            }


TOKEN_RE = re.compile(r"^auth token: ([0-9a-f]+)$", re.M)
PORT_RE = re.compile(r"^listening: 127\.0\.0\.1:(\d+)$", re.M)


def wait_for_markers(log_path, proc, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(
                f"host exited early rc={proc.returncode}:\n"
                + open(log_path, errors="replace").read()[-3000:]
            )
        text = open(log_path, errors="replace").read()
        token = TOKEN_RE.search(text)
        port = PORT_RE.search(text)
        if token and port:
            return token.group(1), int(port.group(1))
        time.sleep(0.02)
    raise RuntimeError(
        "host did not print auth token / listening port:\n"
        + open(log_path, errors="replace").read()[-3000:]
    )


def make_stress_ffmpeg_wrapper(bin_dir, real_ffmpeg):
    """Create a fake `ffmpeg` that removes the production VBV cap and adds CBR
    muxrate padding, exercising >64 KiB length-0 PES with mid-PES padding."""
    wrapper = os.path.join(bin_dir, "ffmpeg")
    script = """#!/usr/bin/env bash
real=__REAL__ 
orig=("$@")
out=()
bv=""
i=0
n=${#orig[@]}
while (( i < n )); do
  a="${orig[$i]}"
  if [[ "$a" == "-bufsize" ]]; then
    i=$((i + 2))
    continue
  fi
  if [[ "$a" == "-muxrate" ]]; then
    i=$((i + 2))
    continue
  fi
  if [[ "$a" == "-b:v" && $((i + 1)) -lt n ]]; then
    bv="${orig[$((i + 1))]}"
  fi
  out+=("$a")
  i=$((i + 1))
done
if (( ${#out[@]} > 0 )); then
  last="${out[${#out[@]}-1]}"
  unset 'out[${#out[@]}-1]'
  if [[ -n "$bv" ]]; then
    exec "$real" "${out[@]}" -bufsize "$bv" -muxrate "$bv" "$last"
  else
    exec "$real" "${out[@]}" "$last"
  fi
fi
exec "$real" "${orig[@]}"
""".replace("__REAL__", repr(real_ffmpeg))
    with open(wrapper, "w") as handle:
        handle.write(script)
    os.chmod(wrapper, 0o755)
    return wrapper


def main():
    ap = argparse.ArgumentParser()
    repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    ap.add_argument("--host-bin", default=os.path.join(repo, "target", "release", "vt-host"))
    ap.add_argument("--source", choices=["test-pattern", "hyprland"], default="test-pattern")
    ap.add_argument("--width", type=int, default=1920)
    ap.add_argument("--height", type=int, default=1200)
    ap.add_argument("--fps", type=int, default=60)
    ap.add_argument("--bitrate", default="12M")
    ap.add_argument("--encoder", choices=["x264", "vaapi", "auto"], default="auto")
    ap.add_argument("--gop-seconds", type=int, default=1)
    ap.add_argument("--decoder-delay", type=float, default=0.1)
    ap.add_argument("--duration", type=float, default=60.0)
    ap.add_argument("--max-startup-drops", type=int, default=0)
    ap.add_argument("--max-drop-to-keyframe", type=int, default=0)
    ap.add_argument(
        "--stress-large-pes",
        action="store_true",
        help="Wrap ffmpeg to remove VBV cap and add CBR muxrate padding (~64KiB+ PES)",
    )
    ap.add_argument("--no-decode-check", action="store_true")
    ap.add_argument("--keep-log", action="store_true")
    args = ap.parse_args()

    encoder = args.encoder
    if encoder == "auto":
        encoder = "vaapi" if os.path.exists("/dev/dri/renderD128") else "x264"

    work_dir = tempfile.mkdtemp(prefix="vt-stability-loop-")
    runtime_dir = os.path.join(work_dir, "runtime")
    os.makedirs(runtime_dir, exist_ok=True)
    log_path = os.path.join(work_dir, "host.log")
    env = os.environ.copy()
    real_ffmpeg = shutil.which("ffmpeg") or "/usr/bin/ffmpeg"
    if args.stress_large_pes:
        bin_dir = os.path.join(work_dir, "bin")
        os.makedirs(bin_dir, exist_ok=True)
        make_stress_ffmpeg_wrapper(bin_dir, real_ffmpeg)
        env["PATH"] = bin_dir + os.pathsep + env.get("PATH", "")
    cmd = [
        args.host_bin,
        "--runtime-dir",
        runtime_dir,
        "start",
        "--source",
        args.source,
        "--no-adb",
        "--once",
        "--mode",
        "fixed",
        "--width",
        str(args.width),
        "--height",
        str(args.height),
        "--fps",
        str(args.fps),
        "--bitrate",
        args.bitrate,
        "--encoder",
        encoder,
        "--gop-seconds",
        str(args.gop_seconds),
        "--seconds",
        str(int(args.duration) + 2),
        "--stats-interval",
        "1",
        "--input",
        "off",
    ]
    log_file = open(log_path, "wb")
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=log_file,
        stderr=subprocess.STDOUT,
        env=env,
    )
    result = {"ok": False}
    mimic = None
    try:
        token, port = wait_for_markers(log_path, proc, timeout=10.0)
        mimic = StabilityLoopback(
            port, token, args.decoder_delay, args.duration, args.fps
        )
        mimic.run()
        decode = (
            {"checked": 0, "errors": []}
            if args.no_decode_check
            else mimic.decode_sample(real_ffmpeg)
        )
        log_text = open(log_path, errors="replace").read()
        host_frames_sent = None
        m = re.search(r"stream summary: (\d+) frames", log_text)
        if m:
            host_frames_sent = int(m.group(1))
        host_keyframe_requests = None
        m = re.search(r"(\d+) keyframe request\(s\)", log_text)
        if m:
            host_keyframe_requests = int(m.group(1))
        decode_errors = len(decode.get("errors", [])) + (1 if decode.get("exit", 0) not in (0,) else 0)
        total_drop_events = mimic.drop_to_keyframe_events + decode_errors
        ok = (
            mimic.startup_dropped is not None
            and mimic.startup_dropped <= args.max_startup_drops
            and total_drop_events <= args.max_drop_to_keyframe
            and mimic.malformed_frames == 0
            and mimic.pts_order_errors == 0
        )
        result = {
            "ok": ok,
            "source": args.source,
            "width": args.width,
            "height": args.height,
            "fps": args.fps,
            "bitrate": args.bitrate,
            "encoder": encoder,
            "gop_seconds": args.gop_seconds,
            "duration_s": args.duration,
            "stress_large_pes": args.stress_large_pes,
            "decoder_delay_s": args.decoder_delay,
            "received": mimic.received,
            "rendered": mimic.rendered,
            "total_dropped": mimic.dropped,
            "startup_dropped": mimic.startup_dropped,
            "steady_dropped": mimic.dropped - (mimic.startup_dropped or 0),
            "drop_to_keyframe_events": total_drop_events,
            "queue_overflow_events": mimic.queue_overflow_events,
            "malformed_frames": mimic.malformed_frames,
            "malformed_examples": mimic.malformed_examples,
            "pts_order_errors": mimic.pts_order_errors,
            "delayed_burst_pairs": len(mimic.delayed_bursts),
            "delayed_burst_examples": mimic.delayed_bursts[:5],
            "long_gaps": mimic.gaps[:5],
            "decode_sample": decode,
            "host_frames_sent": host_frames_sent,
            "host_keyframe_requests": host_keyframe_requests,
            "first_idr_received_index": mimic.first_idr_received_index,
            "first_idr_processed_index": mimic.first_idr_processed_index,
            "max_startup_drops": args.max_startup_drops,
            "max_drop_to_keyframe": args.max_drop_to_keyframe,
        }
    except Exception as exc:  # noqa: BLE001
        result = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
        if mimic is not None:
            result.update(
                {
                    "received": mimic.received,
                    "rendered": mimic.rendered,
                    "dropped": mimic.dropped,
                    "startup_dropped": mimic.startup_dropped,
                    "drop_to_keyframe_events": mimic.drop_to_keyframe_events,
                    "malformed_frames": mimic.malformed_frames,
                    "malformed_examples": mimic.malformed_examples,
                }
            )
    finally:
        try:
            proc.send_signal(signal.SIGINT)
            proc.wait(timeout=4.0)
        except Exception:  # noqa: BLE001
            try:
                proc.kill()
                proc.wait(timeout=2.0)
            except Exception:  # noqa: BLE001
                pass
        log_file.close()
        if args.keep_log:
            print(f"host log: {log_path}", file=sys.stderr)
        else:
            try:
                shutil.rmtree(work_dir)
            except OSError:
                pass
    print(json.dumps(result, sort_keys=True))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Device-free startup-drop reproduction for the Virtual Tablet host.

Starts vt-host in --no-adb mode (synthetic test pattern by default, or live
Hyprland capture with --source hyprland) and connects a loopback client that
mimics the Android StreamSession reader:

  * parses the 16-byte media header, SPS/PPS and frame messages;
  * starts its reader after SPS/PPS while its decoder is still configuring for
    --decoder-delay seconds (the reader fills the queue before decode starts);
  * uses an 8-frame bounded queue (FRAME_QUEUE_CAPACITY = 8) and the same
    drop-to-keyframe semantics as StreamSession.submitFrame();
  * consumes queued frames at the negotiated fps once the decoder is ready.

It reports frames dropped before the first IDR/keyframe is actually processed
(startup drops), which is the regression seen after switching host framing to
low-latency MPEG-TS. Exit status is non-zero when startup drops exceed
--max-startup-drops (default 0).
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


class AndroidMimic:
    def __init__(self, port, token, decoder_delay, duration, fps):
        self.port = port
        self.token = token
        self.decoder_delay = decoder_delay
        self.duration = duration
        self.fps = fps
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

    def submit(self, keyframe):
        """Mirror StreamSession.submitFrame(). Returns True if host should be
        asked for a keyframe (ignored by this loopback except for parity)."""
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
            self.queue.clear()
            self.dropped += FRAME_QUEUE_CAPACITY
            if keyframe:
                self.queue.append(keyframe)
                self.cv.notify()
                return False
            self.dropped += 1
            self.awaiting_keyframe = True
            return True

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
                    got_sps = True
                elif msg_type == MSG_PPS:
                    got_pps = True
                elif msg_type == MSG_JSON:
                    pass
                else:
                    raise RuntimeError(
                        f"unexpected message type {msg_type} before SPS/PPS"
                    )

            # The reader fills the 8-frame queue while the decoder is still
            # becoming ready (MediaCodec configure/start); the decoder starts
            # consuming only after --decoder-delay.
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
                msg_type, flags, pts, payload = read_msg(sock)
                if msg_type != MSG_FRAME:
                    continue
                self.received += 1
                keyframe = bool(flags & FLAG_KEYFRAME)
                if keyframe and self.first_idr_received_index is None:
                    self.first_idr_received_index = self.received
                self.submit(keyframe)
        except Exception:
            pass
        finally:
            with self.cv:
                self.cv.notify_all()

    def decoder_loop(self):
        if self.decoder_delay > 0:
            time.sleep(self.decoder_delay)
        period = 1.0 / max(1, self.fps)
        next_due = time.monotonic()
        while self.running:
            with self.cv:
                while self.running and not self.queue:
                    self.cv.wait(timeout=0.05)
                if not self.running:
                    return
                keyframe = self.queue.popleft()
            if keyframe and self.first_idr_processed_index is None:
                self.first_idr_processed_index = self.received
                # Everything dropped up to and including this first processed
                # IDR is startup loss (the Android drop-to-keyframe tail).
                self.startup_dropped = self.dropped
            self.rendered += 1
            next_due += period
            delay = next_due - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            else:
                next_due = time.monotonic()


TOKEN_RE = re.compile(r"^auth token: ([0-9a-f]+)$", re.M)
PORT_RE = re.compile(r"^listening: 127\.0\.0\.1:(\d+)$", re.M)


def wait_for_markers(log_path, proc, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(
                f"host exited early rc={proc.returncode}:\n"
                + open(log_path, errors="replace").read()[-2000:]
            )
        text = open(log_path, errors="replace").read()
        token = TOKEN_RE.search(text)
        port = PORT_RE.search(text)
        if token and port:
            return token.group(1), int(port.group(1))
        time.sleep(0.02)
    raise RuntimeError(
        "host did not print auth token / listening port:\n"
        + open(log_path, errors="replace").read()[-2000:]
    )


def main():
    ap = argparse.ArgumentParser()
    repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    ap.add_argument(
        "--host-bin",
        default=os.path.join(repo, "target", "release", "vt-host"),
    )
    ap.add_argument(
        "--source", choices=["test-pattern", "hyprland"], default="test-pattern"
    )
    ap.add_argument("--width", type=int, default=640)
    ap.add_argument("--height", type=int, default=360)
    ap.add_argument("--fps", type=int, default=60)
    ap.add_argument("--bitrate", default="400000")
    ap.add_argument("--encoder", choices=["x264", "vaapi"], default="x264")
    ap.add_argument("--decoder-delay", type=float, default=0.1)
    ap.add_argument("--duration", type=float, default=2.0)
    ap.add_argument("--max-startup-drops", type=int, default=0)
    ap.add_argument("--keep-log", action="store_true")
    args = ap.parse_args()

    if args.source == "hyprland" and args.encoder == "x264":
        pass  # x264 works for live rawvideo too; VAAPI is the device encoder
    work_dir = tempfile.mkdtemp(prefix="vt-latency-loop-")
    runtime_dir = os.path.join(work_dir, "runtime")
    os.makedirs(runtime_dir, exist_ok=True)
    log_path = os.path.join(work_dir, "host.log")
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
        args.encoder,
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
    )
    result = {"ok": False}
    try:
        token, port = wait_for_markers(log_path, proc, timeout=8.0)
        mimic = AndroidMimic(
            port, token, args.decoder_delay, args.duration, args.fps
        )
        mimic.run()
        result = {
            "ok": mimic.startup_dropped is not None
            and mimic.startup_dropped <= args.max_startup_drops,
            "source": args.source,
            "width": args.width,
            "height": args.height,
            "fps": args.fps,
            "encoder": args.encoder,
            "decoder_delay_s": args.decoder_delay,
            "received": mimic.received,
            "rendered": mimic.rendered,
            "total_dropped": mimic.dropped,
            "startup_dropped": mimic.startup_dropped,
            "steady_dropped": mimic.dropped - (mimic.startup_dropped or 0),
            "first_idr_received_index": mimic.first_idr_received_index,
            "first_idr_processed_index": mimic.first_idr_processed_index,
            "max_startup_drops": args.max_startup_drops,
        }
    except Exception as exc:  # noqa: BLE001
        result = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}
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

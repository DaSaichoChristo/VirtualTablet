#!/usr/bin/env python3
"""Milestone 0 H.264 test stream server.

Generates a live H.264 test pattern with FFmpeg and serves it to the Android
spike app over a localhost TCP port (normally reached through `adb reverse`).

Wire format (little-endian):

    handshake:  b"VTM0" + u32 width + u32 height + u32 fps + u32 bitrate
    message:    u8 type + u8 flags + u16 reserved + u32 length + u64 pts_us
                + payload[length]

    type 1: SPS payload (no start code)
    type 2: PPS payload (no start code)
    type 3: one H.264 access unit in Annex B form, flags bit 0 = keyframe

This is a throwaway M0 harness; the real protocol will live in the Rust host.
"""

from __future__ import annotations

import argparse
import re
import signal
import socket
import struct
import subprocess
import sys
import time
from collections.abc import Iterator

START_RE = re.compile(rb"\x00\x00\x01")
HANDSHAKE = struct.Struct("<4sIIII")
MESSAGE = struct.Struct("<BBHIQ")

TYPE_SPS = 1
TYPE_PPS = 2
TYPE_FRAME = 3
FLAG_KEYFRAME = 1
START_CODE = b"\x00\x00\x00\x01"
MAX_MESSAGE = 16 * 1024 * 1024


def parse_bitrate(value: str) -> int:
    m = re.fullmatch(r"(\d+(?:\.\d+)?)([kKmM]?)", value.strip())
    if not m:
        raise argparse.ArgumentTypeError(f"invalid bitrate: {value}")
    number = float(m.group(1))
    suffix = m.group(2).lower()
    if suffix == "k":
        number *= 1_000
    elif suffix == "m":
        number *= 1_000_000
    return int(number)


def annexb_units(stream) -> Iterator[bytes]:
    """Yield NAL units (without start codes) from a byte stream."""
    buf = bytearray()
    while True:
        chunk = stream.read(1 << 16)
        if not chunk:
            break
        buf.extend(chunk)
        while True:
            first = START_RE.search(buf)
            if first is None:
                if len(buf) > 2:
                    del buf[:-2]
                break
            if first.start() > 0:
                del buf[: first.start()]
                first = START_RE.search(buf)
            second = START_RE.search(buf, 3)
            if second is None:
                break
            nal = bytes(buf[3 : second.start()]).rstrip(b"\x00")
            del buf[: second.start()]
            if nal:
                yield nal

    if not buf:
        return
    first = START_RE.search(buf)
    if first is not None:
        nal = bytes(buf[first.end() :]).rstrip(b"\x00")
        if nal:
            yield nal


def access_units(nals: Iterator[bytes]) -> Iterator[list[bytes]]:
    """Group NALs into access units, using the AUD NAL as the delimiter."""
    current: list[bytes] = []
    for nal in nals:
        nal_type = nal[0] & 0x1F
        if nal_type == 9 and current:
            yield current
            current = []
        current.append(nal)
    if current:
        yield current


def ffmpeg_command(args: argparse.Namespace, bitrate_bps: int) -> list[str]:
    fps = args.fps
    gop = max(1, fps * args.gop_seconds)
    cmd = [
        args.ffmpeg,
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-re",
        "-f",
        "lavfi",
        "-i",
        f"{args.pattern}=size={args.width}x{args.height}:rate={fps}",
    ]
    if args.encoder == "vaapi":
        cmd += [
            "-vaapi_device",
            args.vaapi_device,
            "-vf",
            "format=nv12,hwupload",
            "-c:v",
            "h264_vaapi",
            "-profile:v",
            args.profile,
            "-b:v",
            str(bitrate_bps),
            "-maxrate",
            str(bitrate_bps),
            "-bufsize",
            str(bitrate_bps),
            "-rc_mode",
            "CBR",
            "-g",
            str(gop),
            "-bf",
            "0",
            "-aud",
            "1",
        ]
    else:
        cmd += [
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-profile:v",
            args.profile,
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            str(bitrate_bps),
            "-maxrate",
            str(bitrate_bps),
            "-bufsize",
            str(bitrate_bps),
            "-g",
            str(gop),
            "-bf",
            "0",
            "-aud",
            "1",
        ]
    cmd += ["-f", "h264", "pipe:1"]
    if args.seconds:
        cmd += []  # -t belongs before the output; inserted below
        cmd[-3:-3] = ["-t", str(args.seconds)]
    return cmd


def make_message(msg_type: int, payload: bytes, flags: int = 0, pts_us: int = 0) -> bytes:
    if len(payload) > MAX_MESSAGE:
        raise ValueError(f"message too large: {len(payload)}")
    return MESSAGE.pack(msg_type, flags, 0, len(payload), pts_us) + payload


def serve_client(conn: socket.socket, args: argparse.Namespace, bitrate_bps: int) -> None:
    conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    cmd = ffmpeg_command(args, bitrate_bps)
    print("ffmpeg:", " ".join(cmd), file=sys.stderr, flush=True)
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        bufsize=0,
    )
    assert proc.stdout is not None and proc.stderr is not None
    try:
        conn.sendall(HANDSHAKE.pack(b"VTM0", args.width, args.height, args.fps, bitrate_bps))
        sent_sps: bytes | None = None
        sent_pps: bytes | None = None
        frames_sent = 0
        bytes_sent = 0
        started = time.monotonic()
        last_log = started
        last_log_frames = 0

        for au in access_units(annexb_units(proc.stdout)):
            sps = next((n for n in au if (n[0] & 0x1F) == 7), None)
            pps = next((n for n in au if (n[0] & 0x1F) == 8), None)
            if sps is not None and sps != sent_sps:
                conn.sendall(make_message(TYPE_SPS, sps))
                sent_sps = sps
            if pps is not None and pps != sent_pps:
                conn.sendall(make_message(TYPE_PPS, pps))
                sent_pps = pps

            nal_payloads = [n for n in au if (n[0] & 0x1F) not in (7, 8)]
            if not nal_payloads:
                continue
            if len(nal_payloads) != len(au) and (sps is not None or pps is not None):
                # The client was just configured; make sure an IDR follows the config.
                if not any((n[0] & 0x1F) == 5 for n in nal_payloads):
                    print("warning: parameter set changed without an IDR", file=sys.stderr)

            payload = b"".join(START_CODE + n for n in nal_payloads)
            keyframe = any((n[0] & 0x1F) == 5 for n in nal_payloads)
            pts_us = int(frames_sent * 1_000_000 / args.fps)
            message = make_message(
                TYPE_FRAME, payload, FLAG_KEYFRAME if keyframe else 0, pts_us
            )
            conn.sendall(message)
            frames_sent += 1
            bytes_sent += len(message)

            if args.log_seconds:
                now = time.monotonic()
                if now - last_log >= args.log_seconds:
                    interval = now - last_log
                    interval_frames = frames_sent - last_log_frames
                    total_elapsed = max(now - started, 1e-9)
                    print(
                        f"sent {interval_frames} frames in {interval:.1f}s "
                        f"({interval_frames / interval:.1f} fps, "
                        f"{bytes_sent * 8 / total_elapsed / 1e6:.2f} Mbps avg wire, "
                        f"total {frames_sent})",
                        file=sys.stderr,
                        flush=True,
                    )
                    last_log = now
                    last_log_frames = frames_sent

        if frames_sent == 0:
            err = proc.stderr.read().decode(errors="replace")
            if err.strip():
                print(f"ffmpeg produced no frames:\n{err}", file=sys.stderr, flush=True)
        else:
            print(f"stream ended after {frames_sent} frames", file=sys.stderr, flush=True)
    finally:
        try:
            proc.terminate()
        except ProcessLookupError:
            pass
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            proc.kill()
        err = proc.stderr.read().decode(errors="replace").strip()
        if err:
            print("ffmpeg stderr:\n" + err, file=sys.stderr, flush=True)


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--port", type=int, default=27100)
    p.add_argument("--width", type=int, default=1920)
    p.add_argument("--height", type=int, default=1200)
    p.add_argument("--fps", type=int, default=60)
    p.add_argument("--bitrate", type=parse_bitrate, default=parse_bitrate("15M"))
    p.add_argument("--encoder", choices=("vaapi", "x264"), default="vaapi")
    p.add_argument("--profile", choices=("baseline", "main"), default="main")
    p.add_argument("--pattern", default="testsrc2")
    p.add_argument("--gop-seconds", type=int, default=1)
    p.add_argument("--vaapi-device", default="/dev/dri/renderD128")
    p.add_argument("--ffmpeg", default="ffmpeg")
    p.add_argument("--once", action="store_true", help="exit after the first client disconnects")
    p.add_argument("--seconds", type=int, default=0, help="limit each ffmpeg run (0 = unlimited)")
    p.add_argument("--log-seconds", type=int, default=5, help="periodic send-rate log interval")
    args = p.parse_args()
    if args.bitrate <= 0:
        p.error("--bitrate must be positive")

    stop = False

    def on_signal(_signum, _frame):
        nonlocal stop
        stop = True

    signal.signal(signal.SIGINT, on_signal)
    signal.signal(signal.SIGTERM, on_signal)

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", args.port))
    srv.listen(1)
    srv.settimeout(0.5)
    print(
        f"VT M0 stream server on 127.0.0.1:{args.port} "
        f"({args.width}x{args.height}@{args.fps}, {args.encoder}, {args.pattern})",
        file=sys.stderr,
        flush=True,
    )
    try:
        while not stop:
            try:
                conn, addr = srv.accept()
            except socket.timeout:
                continue
            print(f"client connected from {addr[0]}:{addr[1]}", file=sys.stderr, flush=True)
            try:
                serve_client(conn, args, args.bitrate)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError) as exc:
                print(f"client disconnected: {exc}", file=sys.stderr, flush=True)
            except OSError as exc:
                print(f"stream error: {exc}", file=sys.stderr, flush=True)
            finally:
                try:
                    conn.close()
                except OSError:
                    pass
            print("client session closed", file=sys.stderr, flush=True)
            if args.once:
                break
    finally:
        srv.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

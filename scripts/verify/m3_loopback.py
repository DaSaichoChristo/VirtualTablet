#!/usr/bin/env python3
"""Minimal protocol-v1 loopback client for M3 negotiation acceptance tests.

Connects to a host started with --no-adb, sends a hello (with optional M3
device fields), reads the host's first JSON control message (stream_start or
error), optionally sends ready and drains a few media messages, then exits.
Prints one JSON line describing the result.
"""
import argparse
import json
import socket
import struct
import sys
import time

JSON_TYPE = 16


def read_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("connection closed")
        buf.extend(chunk)
    return bytes(buf)


def read_msg(sock):
    header = read_exact(sock, 16)
    msg_type, flags, reserved, length, pts = struct.unpack("<BBHIQ", header)
    payload = read_exact(sock, length) if length else b""
    return msg_type, flags, pts, payload


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--token", required=True)
    ap.add_argument("--device-json", default="{}")
    ap.add_argument("--protocol", type=int, default=1)
    ap.add_argument("--ready", action="store_true")
    ap.add_argument("--drain-frames", type=int, default=0)
    ap.add_argument("--timeout", type=float, default=8.0)
    args = ap.parse_args()

    device = json.loads(args.device_json)
    hello = {
        "type": "hello",
        "protocol": args.protocol,
        "token": args.token,
        "device": device,
        "codecs": ["h264"],
    }
    result = {"ok": False}
    sock = socket.create_connection(("127.0.0.1", args.port), timeout=args.timeout)
    sock.settimeout(args.timeout)
    try:
        sock.sendall((json.dumps(hello) + "\n").encode())
        msg_type, flags, pts, payload = read_msg(sock)
        if msg_type != JSON_TYPE:
            result = {"ok": False, "error": f"expected JSON msg, got type {msg_type}"}
        else:
            msg = json.loads(payload.decode())
            if msg.get("type") == "stream_start":
                result = {
                    "ok": True,
                    "type": "stream_start",
                    "session_id": msg.get("session_id"),
                    "width": msg.get("width"),
                    "height": msg.get("height"),
                    "fps": msg.get("fps"),
                    "codec": msg.get("codec"),
                    "profile": msg.get("profile"),
                    "color": msg.get("color"),
                }
                if args.ready:
                    sock.sendall(b'{"type":"ready"}\n')
                    frames = 0
                    keyframes = 0
                    audio = 0
                    got_sps = False
                    got_pps = False
                    deadline = time.time() + args.timeout
                    while frames < args.drain_frames and time.time() < deadline:
                        try:
                            mt, fl, _, _ = read_msg(sock)
                        except EOFError:
                            break
                        if mt == 1:
                            got_sps = True
                        elif mt == 2:
                            got_pps = True
                        elif mt == 3:
                            frames += 1
                            if fl & 1:
                                keyframes += 1
                    result.update(
                        {
                            "sps": got_sps,
                            "pps": got_pps,
                            "frames": frames,
                            "keyframes": keyframes,
                        }
                    )
            elif msg.get("type") == "error":
                result = {
                    "ok": False,
                    "type": "error",
                    "code": msg.get("code"),
                    "message": msg.get("message"),
                    "fatal": msg.get("fatal"),
                }
            else:
                result = {"ok": False, "unexpected": msg}
    except Exception as exc:  # noqa: BLE001
        result = {"ok": False, "exception": f"{type(exc).__name__}: {exc}"}
    finally:
        try:
            sock.close()
        except Exception:
            pass
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Raw websocket client for the rr-daemon `/api/events` stream.

Stdlib only — no `websockets` package needed — because the point is a smoke
test that runs anywhere the daemon runs: the handshake and a text-frame reader
are about sixty lines, and having them here means the live stream is checked
end to end rather than just the fan-out behind it.

    ./tools/ws-smoke/ws-smoke.py                      # 127.0.0.1:8080
    ./tools/ws-smoke/ws-smoke.py 127.0.0.1:18080 --password bench-pw

With no `--send` it only reads `hello` and prints the filter it got back. With
`--send TEXT` it parks a transmit through `POST /api/send` and waits for that
event on the socket, which is the proof that the fan-out reaches a subscriber.

The daemon has one credential: the admin password, as HTTP Basic. It travels as an
`Authorization` header on the REST call and as `?auth=<base64 admin:pw>` on the
handshake, which the daemon accepts only on an upgrade request — a handshake
cannot set a header. `--password` defaults to $RR_ADMIN_PASSWORD; with neither,
the run targets a daemon that arms no credential at all.
"""
import argparse
import base64
import hashlib
import json
import os
import socket
import struct
import sys
import urllib.parse
import urllib.request

# RFC 6455 §1.3. Note the `E914`: it is easy to mistype and every client then
# fails its own handshake check while the server is correct.
WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def connect(addr, path, password=None):
    host, port = addr.rsplit(":", 1)
    if password:
        # The handshake cannot set a header, so the Basic blob goes in the query.
        # Quote it: base64 carries `+`, `/` and `=`, and the daemon un-escapes the
        # query before comparing (it deliberately does not do form decoding, so a
        # raw `+` would survive as a `+` — quoting is what makes either work).
        blob = basic_token(password)
        path += ("&" if "?" in path else "?") + "auth=" + urllib.parse.quote(blob, safe="")
    key = base64.b64encode(os.urandom(16)).decode()
    request = (
        f"GET {path} HTTP/1.1\r\nHost: {addr}\r\n"
        "Upgrade: websocket\r\nConnection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
    sock = socket.create_connection((host, int(port)), timeout=15)
    sock.sendall(request.encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        buf += sock.recv(4096)
    head, rest = buf.split(b"\r\n\r\n", 1)
    status = head.split(b"\r\n", 1)[0].decode()
    if "101" not in status:
        raise SystemExit(f"handshake failed: {status}")
    want = base64.b64encode(
        hashlib.sha1((key + WS_GUID).encode()).digest()
    ).decode()
    got = dict(
        l.decode().split(": ", 1) for l in head.split(b"\r\n")[1:] if b": " in l
    )
    if got.get("sec-websocket-accept", got.get("Sec-WebSocket-Accept")) != want:
        raise SystemExit(f"bad Sec-WebSocket-Accept (wanted {want}, got {got})")
    return sock, rest


def read_frames(sock, buf, count):
    """Read `count` text frames, returning them plus whatever bytes are left."""

    def need(n):
        nonlocal buf
        while len(buf) < n:
            chunk = sock.recv(65536)
            if not chunk:
                raise EOFError("server closed the stream")
            buf += chunk

    out = []
    while len(out) < count:
        need(2)
        length = buf[1] & 0x7F
        header = 2
        if length == 126:
            need(4)
            length = struct.unpack("!H", buf[2:4])[0]
            header = 4
        elif length == 127:
            need(10)
            length = struct.unpack("!Q", buf[2:10])[0]
            header = 10
        need(header + length)
        out.append(json.loads(buf[header : header + length].decode()))
        buf = buf[header + length :]
    return out, buf


def basic_token(password):
    """The HTTP Basic blob for the one account this API has."""
    return base64.b64encode(f"admin:{password}".encode()).decode()


def post_send(addr, text, password=None):
    req = urllib.request.Request(
        f"http://{addr}/api/send",
        data=json.dumps({"text": text}).encode(),
        headers={"content-type": "application/json"}
        | ({"authorization": f"Basic {basic_token(password)}"} if password else {}),
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=15) as resp:  # noqa: S310 (local)
        return json.load(resp)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("addr", nargs="?", default="127.0.0.1:8080")
    ap.add_argument(
        "--password",
        default=os.environ.get("RR_ADMIN_PASSWORD"),
        help="admin password (default $RR_ADMIN_PASSWORD); omit for an open daemon",
    )
    ap.add_argument("--send", help="park this text through POST /api/send")
    ap.add_argument("--kind", help="kind filter, e.g. tx or rx-mt,rx-mc")
    args = ap.parse_args()

    path = "/api/events" + (f"?kind={args.kind}" if args.kind else "")
    sock, buf = connect(args.addr, path, args.password)
    frames, buf = read_frames(sock, buf, 1)
    hello = frames[0]
    print("hello  :", json.dumps(hello))
    if hello.get("kind") != "hello":
        raise SystemExit("first frame was not hello")

    if args.send:
        reply = post_send(args.addr, args.send, args.password)
        print("send   :", json.dumps(reply)[:120])
        if not reply.get("ok"):
            raise SystemExit("POST /api/send failed")
        frames, buf = read_frames(sock, buf, 1)
        event = frames[0]
        print("live   :", json.dumps(event)[:160])
        if event.get("kind") == "lag":
            print("         (lagged: resync from /api/packets?since=)")
        sock.close()

        # Catch-up by cursor: `since` one event back must replay it as backlog.
        sock, buf = connect(
            args.addr, f"/api/events?since={max(0, event['seq'] - 1)}", args.password
        )
        frames, buf = read_frames(sock, buf, 2)
        backlog = frames[1]
        print("backlog:", json.dumps(backlog)[:160])
        if backlog.get("kind") != "backlog":
            raise SystemExit("expected a backlog frame")
        if not any(e["seq"] >= event["seq"] for e in backlog["events"]):
            raise SystemExit("backlog did not contain the event we just saw")
    sock.close()
    print("OK")


if __name__ == "__main__":
    sys.exit(main())

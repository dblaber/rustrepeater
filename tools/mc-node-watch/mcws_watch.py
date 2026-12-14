#!/usr/bin/env python3
"""Read a MeshCore node's live receive stream — flood-path bytes included.

Read-only witness for MeshCore relaying: prints one line per frame that node's
radio receives, *before* the node's own `wasSeen()` dedup hides repeats, and
flags any flood path carrying the stamp given on the command line.

    ./mcws_watch.py 900 7d          # 15 min, flag our own relay stamp
    MC_HOST=192.0.2.12 MC_RAW=dump.bin ./mcws_watch.py 3600 b4 35

See README.md for why this is the only available witness for "did our forwarded
copy reach the air", and for the record layout below.
"""

import base64
import os
import select
import socket
import struct
import sys
import time

HOST = os.environ.get("MC_HOST", "<witness-host>")
PORT = int(os.environ.get("MC_PORT", "8765"))
RAW = os.environ.get("MC_RAW", "")

# MeshCore payload types — the nibble of the header byte, i.e. (header >> 2),
# mirroring rustmesh-meshcore::type_name so this tool and the daemon name a frame the
# same way.
TYPES = {
    0x00: "REQ",
    0x01: "RESP",
    0x02: "TXT",
    0x03: "ACK",
    0x04: "ADVERT",
    0x05: "GRP_TXT",
    0x06: "GRP_DATA",
    0x07: "ANON_REQ",
    0x08: "PATH",
    0x09: "TRACE",
    0x0A: "MULTIPART",
    0x0B: "CONTROL",
    0x0F: "RAW",
}


def ws_frame(payload, opcode=2):
    """One masked client frame, as a client must send it."""
    n = len(payload)
    if n < 126:
        hdr = struct.pack("!BB", 0x80 | opcode, 0x80 | n)
    else:
        hdr = struct.pack("!BBH", 0x80 | opcode, 0xFE, n)
    mask = os.urandom(4)
    return hdr + mask + bytes(c ^ mask[i % 4] for i, c in enumerate(payload))


def parse_frames(buf):
    """Strict WebSocket parse: whole messages plus the unconsumed tail.

    Keeping the tail matters. An early version re-parsed every `recv()` chunk on
    its own and lost alignment across chunks, which reads the middle of one
    record as the start of another — and a mis-aligned parse here turns a real
    flood-path byte into junk, or junk into a path.
    """
    out, i = [], 0
    while i + 2 <= len(buf):
        op = buf[i] & 0x0F
        masked = buf[i + 1] & 0x80
        n = buf[i + 1] & 0x7F
        j = i + 2
        if n == 126:
            if j + 2 > len(buf):
                break
            n = struct.unpack("!H", buf[j : j + 2])[0]
            j += 2
        elif n == 127:
            if j + 8 > len(buf):
                break
            n = struct.unpack("!Q", buf[j : j + 8])[0]
            j += 8
        key = b""
        if masked:
            if j + 4 > len(buf):
                break
            key, j = buf[j : j + 4], j + 4
        if j + n > len(buf):
            break
        p = buf[j : j + n]
        if masked:
            p = bytes(c ^ key[k % 4] for k, c in enumerate(p))
        out.append((op, p))
        i = j + n
    return out, i


def air_frame(p):
    """Decode the MeshCore packet the bridge captured, plus its length.

    Offset 3 is verified by arithmetic against frames of known length, not
    guessed: our own 53-byte group text, our 121-byte advert, and the captured
    134/135-byte advert-and-stamped-copy pair all satisfy `len(p) - 3` == the
    length the frame's own content implies.
    """
    hdr, plen = p[3], p[4]
    name = TYPES.get(hdr >> 2, f"t0x{hdr >> 2:02x}")
    # The header byte is (type << 2) | route, so the route lives in the low two
    # bits; an early version read the high bits instead, which only looked right
    # because the first captures had small type numbers where the two agree.
    route = hdr & 3
    count = plen & 0x3F  # flood-path entries; hash size is (plen >> 6) + 1 = 1
    path = p[5 : 5 + count]
    body = p[5 + count :]
    extra = ""
    if name in ("GRP_TXT", "GRP_DATA", "GRP_DAT") and body:
        extra = f" ch={body[0]:02x}"  # first payload byte = channel hash
    elif name == "ADVERT" and len(body) >= 3:
        # An advert carries its sender's identity as the public-key prefix (fact
        # 19), so the payload's first 3 bytes are that node's id.
        extra = f" node={body[:3].hex()}"
    return name, route, path, extra, len(p) - 3


def decode(p):
    """One pushed record -> (human line, flood-path hex or '')."""
    if len(p) < 4:
        return f"?? short {p.hex(' ')}", ""
    marker = p[0]
    if marker == 0x83:
        # MeshCore's companion push "MsgWaiting": the node has queued messages
        # for its companion and asks an app to drain them (SyncNextMessage,
        # request 10). This tool is read-only and never does — but every 0x83 is
        # itself evidence the node decoded something chat-shaped and wants to
        # hand it on.
        return "MSG-WAITING node queued messages for its companion (not drained)", ""
    if marker == 0x88:
        # [0x88][snr: int8, quarter-dB][rssi: int8 dBm][entire air frame] — the
        # layout MeshCore's companion codec calls LogRxData. An earlier version
        # read those two bytes as "record id + unidentified byte" and printed no
        # signal level; they are a real measurement. Spot checks: our own advert
        # arrives at SNR +12.0 dB with RSSI 0x00 (not measured — the same
        # convention the daemon had to adopt), the repeaters' copies of it at
        # SNR +12.75 / RSSI -25 dBm, a far client's text at SNR -6.75 / -28 dBm.
        # The air frame is at p[3:], verified by arithmetic against frames of
        # known length.
        snr = int.from_bytes(p[1:2], byteorder="little", signed=True)
        rssi = int.from_bytes(p[2:3], byteorder="little", signed=True)
        sig = f"snr={snr / 4:+.2f} rssi={rssi}"
        if rssi == 0:
            sig = f"snr={snr / 4:+.2f} rssi=?"
        name, route, path, extra, flen = air_frame(p)
        return (
            f"RX  {name:<8} path={path.hex() or '-':<8} {sig} route={route}"
            f"{extra} len={flen}",
            path.hex(),
        )
    if marker == 0x80:
        # The node stored an advert: the record opens with the advertised public
        # key, so this is "this identity is now known to that node".
        who = p[1:4].hex()
        return f"ADV stored node={who} len={len(p) - 1} {p[1:9].hex()}", ""
    if marker == 0x11 and len(p) > 12:
        # Decoded chat record: 4-byte timestamp then "<sender>: <text>". The
        # offsets come from the timestamp landing at [7:11] — the first version
        # read the text from [9:] and printed two junk bytes before the name.
        ts = struct.unpack("<I", p[7:11])[0]
        txt = "".join(chr(c) if 32 <= c < 127 else "." for c in p[11:])
        return f'    chat ts={ts} "{txt}"', ""
    return f"?? marker=0x{marker:02x} {p[:24].hex(' ')}", ""


def connect():
    """Attach to the node's companion bridge.

    Returns `(socket, leftover_bytes)` or `None`; never raises, because the
    caller loops on it.
    """
    key = base64.b64encode(os.urandom(16)).decode()
    req = (
        f"GET / HTTP/1.1\r\nHost: {HOST}:{PORT}\r\nUpgrade: websocket\r\n"
        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n\r\n"
    )
    try:
        s = socket.create_connection((HOST, PORT), timeout=5)
    except OSError as e:
        print(f"[{stamp()}] cannot reach {HOST}:{PORT}: {e}", flush=True)
        return None
    s.settimeout(0.3)
    s.sendall(req.encode())
    head = b""
    end = time.time() + 4
    while time.time() < end and b"\r\n\r\n" not in head:
        r, _, _ = select.select([s], [], [], 0.2)
        if r:
            head += s.recv(4096)
    if b"101" not in head:
        print(f"[{stamp()}] no WebSocket upgrade: {head[:80]!r}", flush=True)
        s.close()
        return None
    return s, head.split(b"\r\n\r\n", 1)[1]


def main():
    seconds = int(sys.argv[1]) if len(sys.argv) > 1 else 600
    stamps = sys.argv[2:]
    raw = open(RAW, "ab") if RAW else None
    deadline = time.time() + seconds
    tally, hits = {}, 0
    last_beat = 0.0
    s, buf = None, b""
    while time.time() < deadline:
        if s is None:
            got = connect()
            if got is None:
                # The node's bridge restarts when the node does. Keep trying: a
                # watcher that exits quietly turns "no path=7d" into a lie.
                time.sleep(2.0)
                continue
            s, buf = got
            print(
                f"[{stamp()}] attached {HOST}:{PORT}"
                + (f", watching path {'/'.join(stamps)}" if stamps else ""),
                flush=True,
            )
            last_beat = time.time()
        try:
            r, _, _ = select.select([s], [], [], 0.5)
        except (OSError, ValueError):
            print(f"[{stamp()}] socket gone — reconnecting", flush=True)
            s, buf = None, b""
            continue
        if not r:
            if time.time() - last_beat > 60:
                last_beat = time.time()
                print(f"[{stamp()}] alive", flush=True)
            continue
        try:
            chunk = s.recv(65536)
        except (socket.timeout, OSError):
            continue
        if not chunk:
            print(f"[{stamp()}] closed by node — reconnecting", flush=True)
            s.close()
            s, buf = None, b""
            time.sleep(1.0)
            continue
        buf += chunk
        msgs, used = parse_frames(buf)
        buf = buf[used:]
        for op, payload in msgs:
            if op == 9:  # ping: answer it or the node drops us
                try:
                    s.sendall(ws_frame(payload, opcode=10))
                except OSError:
                    pass
                continue
            if op != 2 or not payload:
                continue
            if raw:
                raw.write(struct.pack("!I", len(payload)) + payload)
                raw.flush()
            line, path = decode(payload)
            print(f"[{stamp()}] {line}", flush=True)
            tally[path or "-"] = tally.get(path or "-", 0) + 1
            for stamp_byte in stamps:
                if stamp_byte in path:
                    hits += 1
                    print(
                        f"[{stamp()}] >>> path carries {stamp_byte!r} (#{hits}) "
                        "— that repeater's copy reached this node",
                        flush=True,
                    )
    if s is not None:
        s.close()
    if raw:
        raw.close()
    print(f"done. path tally: {tally}  stamp hits: {hits}", flush=True)
    return 0


def stamp():
    return time.strftime("%H:%M:%S")


if __name__ == "__main__":
    sys.exit(main())

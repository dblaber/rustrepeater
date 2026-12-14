#!/usr/bin/env python3
"""Grade our MQTT payloads against the official Meshtastic protobuf bindings.

Each line of the input is `<topic> <hex payload>`, the shape
`mosquitto_sub -F '%t %x'` writes for a binary payload. For every line whose
topic is a firmware-shaped `…/2/e/<channel>/<node>` topic, this parses the bytes
as `meshtastic.ServiceEnvelope`, prints the fields an MQTT client would use, and
re-serialises the parsed message to compare with our bytes.

Re-encoding is the point. A parser that accepts our bytes proves the framing is
legal; one that writes them back identically proves every field number, wire
type and default-suppression rule matches firmware, because the bindings emit
what their .proto says and nothing else.

Usage: decode.py capture.txt [capture2.txt ...]
Exit status: 0 if every envelope parsed and re-encoded identically.
"""

import binascii
import sys

from meshtastic import mesh_pb2, mqtt_pb2

try:
    from meshtastic.portnums_pb2 import PortNum
except Exception:  # older/newer bindings move this
    PortNum = None


def wire_tags(raw: bytes):
    """Top-level (field_number, wire_type) pairs, read straight off the wire."""
    tags = []
    i = 0
    while i < len(raw):
        key = raw[i]
        i += 1
        fn, wt = key >> 3, key & 7
        if wt == 0:  # varint
            while raw[i] & 0x80:
                i += 1
            i += 1
        elif wt == 5:
            i += 4
        elif wt == 1:
            i += 8
        elif wt == 2:  # length-delimited
            ln = raw[i]
            i += 1 + ln
        else:
            raise ValueError("bad wire type %d at %d" % (wt, i - 1))
        tags.append((fn, wt))
    return tags


def main(paths):
    ok = True
    total = 0
    for path in paths:
        print("===== %s" % path)
        for line in open(path):
            line = line.strip()
            if "/2/e/" not in line:
                continue
            topic, hexstr = line.split(" ", 1)
            raw = binascii.unhexlify(hexstr)
            env = mqtt_pb2.ServiceEnvelope()
            env.ParseFromString(raw)
            total += 1
            pkt = env.packet
            frm = getattr(pkt, "from")
            to = getattr(pkt, "to")
            print("--- topic %s  (%d bytes)" % (topic, len(raw)))
            print("    channel_id = %r  gateway_id = %r" % (env.channel_id, env.gateway_id))
            print(
                "    from = !%s  to = !%s  id = 0x%08x  channel = %d"
                % (format(frm, "08x"), format(to, "08x"), pkt.id, pkt.channel)
            )
            print(
                "    hop_limit = %d  hop_start = %d  rx_snr = %s  rx_rssi = %s  rx_time = %d"
                % (pkt.hop_limit, pkt.hop_start, pkt.rx_snr, pkt.rx_rssi, pkt.rx_time)
            )
            encrypted = pkt.HasField("encrypted")
            decoded = pkt.HasField("decoded")
            print("    has encrypted = %s  has decoded = %s" % (encrypted, decoded))
            # Firmware's rule: encryption_enabled uploads the ciphertext as heard,
            # otherwise the decoded packet — and a frame it could not decrypt is
            # uploaded as neither ("nothing, pkt not decrypted"). So exactly one.
            if encrypted == decoded:
                ok = False
                print("      expected exactly one of packet.encrypted / packet.decoded")
            if pkt.HasField("decoded"):
                d = pkt.decoded
                name = str(d.portnum)
                if PortNum is not None:
                    try:
                        name = PortNum.Name(d.portnum)
                    except Exception:
                        pass
                print("    portnum = %s  payload = %r" % (name, bytes(d.payload)))
            if pkt.HasField("encrypted"):
                print("    ciphertext = %d bytes" % len(pkt.encrypted))
            again = env.SerializeToString()
            same = again == raw
            print("    re-encoded identical = %s" % same)
            if not same:
                ok = False
                print("      ours : %s" % binascii.hexlify(raw).decode())
                print("      pb2  : %s" % binascii.hexlify(again).decode())
            print("    env tags = %s" % wire_tags(raw))
            # Firmware builds the topic as root + "/2/e/" + channelId + "/" +
            # nodeDB->getNodeId(), so the last two levels are the envelope's own
            # channel_id and gateway_id — the gateway's id, not the sender's. A
            # client selects on those two levels, so they cannot drift.
            parts = topic.split("/")
            level, suffix = parts[-2], parts[-1]
            if level != env.channel_id:
                ok = False
                print("      topic channel level %r != channel_id %r" % (level, env.channel_id))
            if suffix != env.gateway_id:
                ok = False
                print("      topic node level %r != gateway_id %r" % (suffix, env.gateway_id))
    print("envelopes: %d" % total)
    if total == 0:
        print("nothing to grade — pass a capture that contains /2/e/ rows")
        return 1
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

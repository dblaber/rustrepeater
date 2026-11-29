#!/usr/bin/env bash
# Does the official Meshtastic protobuf library accept the ServiceEnvelope our
# MQTT publisher writes — and does it re-encode to the same bytes?
#
#   tools/mqtt-envelope-oracle/check.sh
#
# This is `tools/mc-advert-oracle` for the bus side: our encoder is ours, so a
# green Rust test suite only proves we agree with ourselves. The question the
# operator's MQTT client will actually ask is whether `mqtt_pb2.ServiceEnvelope`
# parses what we publish and reads the same fields back. `--reencode` grades the
# stronger claim, that the official bindings serialise our own message back to
# our own bytes: field numbers, wire types, nested-message framing, the sign
# extension on a negative rx_rssi and the four-byte float all have to be right
# for that to hold.
#
# What it runs:
#   1. `decode.py` over a live capture (see RECORDED below) or a file you pass;
#   2. nothing else — the frame is produced by the daemon, not by this script, so
#      a change to `envelope.rs` shows up as a re-encode mismatch.
#
# It needs a broker on 127.0.0.1:18841 to produce a fresh capture
# (`mosquitto -p 18841 -v`); with `OFFLINE=1` it grades the recorded capture
# committed next to it instead. The recorded vectors are frames this bench put on
# a test broker, not invented bytes.
set -uo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
venv="${ORACLE_VENV:-/tmp/opencode/pktvenv}"
capture="${1:-$here/recorded-capture.txt}"

fail=0
note() { printf '%s\n' "$*"; }
check() {
  if [ "$1" = "0" ]; then printf '  [PASS] %s\n' "$2"; else printf '  [FAIL] %s\n' "$2"; fail=$((fail + 1)); fi
}

if ! [ -x "$venv/bin/python3" ]; then
  note "no oracle venv at $venv — create one with:"
  note "  python3 -m venv $venv && $venv/bin/pip install meshtastic protobuf"
  note "skipping rather than grading the encoder against itself."
  exit 0
fi

if [ "${FRESH:-0}" = "1" ]; then
  note "== capturing a fresh run against 127.0.0.1:18841"
  tmp="$(mktemp -d)"
  mosquitto_sub -h 127.0.0.1 -p 18841 -i rr-oracle-sub -F '%t %x' \
    -t 'msh/rustrepeater/NY/#' -W 40 > "$tmp/raw" 2>/dev/null &
  sleep 1
  ( cd "$root" && target/debug/rustrepeater run /tmp/opencode/mqtt-fw-crypt.toml \
      --seconds 22 >"$tmp/daemon.log" 2>&1 ) &
  sleep 5
  ( cd "$root" && target/debug/rr-cli ctl --port 7795 send "envelope oracle" >/dev/null )
  wait
  capture="$tmp/raw"
fi

note "== grading $capture against meshtastic.mqtt_pb2"
out="$("$venv/bin/python3" "$here/decode.py" "$capture" 2>&1)"
rc=$?
printf '%s\n' "$out" | sed 's/^/  /'
check $rc "bindings parsed, matched the topic, re-encoded our bytes, one variant each"

# Which variant a capture should carry is the run's `encryption`, not a property of
# the encoder, so both recorded captures are graded for the variant they claim.
case "$capture" in
  *plaintext*) want="has encrypted = False  has decoded = True" ;;
  *) want="has encrypted = True" ;;
esac
printf '%s\n' "$out" | grep -q "$want"
check $? "this capture carries the variant its \`encryption\` setting promises"

rows=$(printf '%s\n' "$out" | grep -c '^--- topic')
[ "${rows:-0}" -gt 0 ]
check $? "the capture contained $rows envelope(s) to grade"
note "== $rows envelope(s) graded"

if [ "$fail" = "0" ]; then
  printf '\n3 checks / 0 failed — the bus speaks Meshtastic.\n'
else
  printf '\nfailed %d check(s).\n' "$fail"
fi
exit "$fail"

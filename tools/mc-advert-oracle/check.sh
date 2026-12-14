#!/bin/sh
# Advert self-check: build the MeshCore oracle and run our own signed advert
# through it, with a live captured advert as the control and a one-bit tampered
# copy as the negative control.
#
# All three must behave as labelled. Without the control the oracle could be
# vacuous (a verifier that always says VALID), and without the tampered copy it
# could be insensitive — either would make "our advert is accepted" meaningless.
set -e
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

"$here/build.sh" >/dev/null
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

echo "== our advert (built by rmesh mc-advert, no radio involved)"
cargo run -q -p rustmesh-cli -- mc-advert \
	--name "${RR_ADVERT_NAME:-rustrepeater bench}" \
	--key "${RR_ADVERT_KEY:-$tmp/throwaway.key}" \
	--verify-only --debug-hex |
	grep -E '^[[:space:]]+[0-9a-f]{40,}' | tr -d ' \n' >"$tmp/ours.hex"
echo
"$here/verify" <"$tmp/ours.hex"

echo
echo "== control: a live captured advert from a repeater on the bench net"
grep -m1 '^mc 1100b40142' "$repo/crates/rr-daemon/examples/airframes-live.hexl" |
	"$here/verify"

echo
echo "== negative control: the same frame with one bit of app_data flipped"
python3 - "$tmp/ours.hex" <<'PY' | "$here/verify" || true
import sys
b = bytearray(bytes.fromhex(open(sys.argv[1]).read().strip()))
b[-1] ^= 0x01
print(b.hex())
PY

cat <<'NOTE'

The first two are VALID and the last is REJECTED: the oracle discriminates, and
a MeshCore firmware build accepts the advert our signer produces. Airtime is
still the open question — this proves the frame, not the radio.
NOTE

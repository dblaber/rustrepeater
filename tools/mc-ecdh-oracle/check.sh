#!/bin/sh
# ECDH self-check: does OUR shared-secret derivation agree with the arithmetic
# a real MeshCore node runs?
#
# Builds `ecdh` against the pinned reference checkout's `lib/ed25519` and runs
# the vectors that `rustmesh-meshcore`'s `shared_secret_matches_the_firmware_
# vectors` test pins. The same four numbers must come out of both sides, or
# one of them is wrong — and until this runs, the Rust side is us checking
# ourselves.
#
# The pair-shape control is built in: V1 and V2 share a seed but name
# different peers and MUST get different secrets — an exchange that ignored
# the peer key would answer them alike and fail here, the way a verifier that
# always says VALID would fail the advert oracle's tampered copy.
set -e
here=$(cd "$(dirname "$0")" && pwd)

"$here/build.sh" >/dev/null

S2A="2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a"
S2B="2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b"
PUB_2A="197f6b23e16c8532c6abc838facd5ea789be0c76b2920334039bfa8b3d368d61"
PUB_2B="4508a07aa941707f3eb2db94c8897a80b2c1197476b6de213ac273df7d86c4ff"
# The firmware's own known-good test client key (`mc:src/Identity.cpp:85-90`).
PUB_TC="1ec77175b0918ed206f9ae04ec136d6d5d4315bb26305427f645b492e9350c10"
PUB_SIGNBIT="8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394"

fail=0

check() { # label seed peer_pub want_pub want_ss
	out=$("$here/ecdh" "$2" "$3")
	got_pub=${out% *}
	got_ss=${out#* }
	if [ "$got_pub" = "$4" ] && [ "$got_ss" = "$5" ]; then
		echo "ok: $1"
	else
		echo "FAIL: $1"
		echo "  want pub=$4 ss=$5"
		echo "  got  pub=$got_pub ss=$got_ss"
		fail=1
	fi
}

echo "== V1: seed 2a×32 with peer seed 2b×32 (the two-node case)"
check "two nodes" "$S2A" "$PUB_2B" "$PUB_2A" \
	"cc9861e580e49ad607f4a7476f520df8bfed0d4d5c8ea63cfc4a87e825f9eb33"

echo "== V2: the same seed with itself (a self-pair)"
check "self-pair" "$S2A" "$PUB_2A" "$PUB_2A" \
	"6ac6dfbb5d5b2f1845ab8c8a71887b86a7d832a9878ee83288bda1f2e1426759"

echo "== V3: the firmware's own test client public key as the peer"
check "firmware test client" "$S2A" "$PUB_TC" "$PUB_2A" \
	"0a4da7f605be601e3dc7f7b99624b02de1ad7b4b48074545aebbd6e4ac1f5a26"

echo "== V4: a peer public key whose sign bit (byte 31, bit 7) is set —"
echo "   firmware's fe_frombytes masks bit 255, so the sign must not enter"
echo "   the Montgomery conversion"
check "sign-bit peer" "$S2A" "$PUB_SIGNBIT" "$PUB_2A" \
	"b3a60de7df81218c26e17694960af396337e8e07996a877decf9d96d61256a1d"

echo "== symmetry: seed 2b×32 answering seed 2a's public key must recover V1's secret"
out=$("$here/ecdh" "$S2B" "$PUB_2A")
ss=${out#* }
if [ "$ss" = "cc9861e580e49ad607f4a7476f520df8bfed0d4d5c8ea63cfc4a87e825f9eb33" ]; then
	echo "ok: symmetric"
else
	echo "FAIL: symmetric (got $ss)"
	fail=1
fi

if [ "$fail" != 0 ]; then
	echo "THE ORACLE DISAGREES — do not trust Keys::shared_secret until it does." >&2
	exit 1
fi

cat <<'NOTE'

All vectors agree: `Keys::shared_secret` derives the secret a MeshCore node
derives — scalar clamp(SHA-512(seed)[..32]), peer Edwards→Montgomery with the
sign bit masked — and the exchange is symmetric, the way firmware's own
`validatePrivateKey` test requires. The reply side is still only proven on
air: this grades the secret, not the app's acceptance of the answer.
NOTE

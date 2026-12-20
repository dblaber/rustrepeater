#!/bin/sh
# Build the MeshCore ECDH oracle against the pinned reference checkout.
#
# Nothing is vendored: this compiles `references/meshcore/lib/ed25519`, which
# `scripts/get-references.sh` restores and git keeps out of the tree. The build
# output sits beside the source and is gitignored.
set -e
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
lib="$repo/references/meshcore/lib/ed25519"

if [ ! -d "$lib" ]; then
	echo "references/meshcore/lib/ed25519 is missing." >&2
	echo "Restore the reference checkouts first:  ./scripts/get-references.sh" >&2
	exit 1
fi

cc -O1 -w -I "$lib" -o "$here/ecdh" \
	"$here/ecdh.c" \
	"$lib/fe.c" "$lib/ge.c" "$lib/sc.c" "$lib/sha512.c" \
	"$lib/keypair.c" "$lib/key_exchange.c"
echo "built $here/ecdh (links $lib)"

#!/bin/sh
# Build the MeshCore advert oracle against the pinned reference checkout.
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

cc -O1 -w -I "$lib" -o "$here/verify" \
	"$here/verify.c" \
	"$lib/fe.c" "$lib/ge.c" "$lib/sc.c" "$lib/sha512.c" "$lib/sign.c" "$lib/verify.c"
echo "built $here/verify (links $lib)"

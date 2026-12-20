/* mc-ecdh-oracle — what shared secret does a MeshCore node derive?
 *
 * Scratch tool, our own code (MIT OR Apache-2.0). It vendors nothing: it is
 * compiled against `lib/ed25519` inside the pinned MeshCore checkout under
 * `references/` (restore it with `scripts/get-references.sh`; that tree is
 * gitignored). That library is the arithmetic a real node runs — the same
 * `ed25519_key_exchange` that `LocalIdentity::calcSharedSecret` calls
 * (`mc:src/Identity.cpp:155`), fed through `ed25519_create_keypair` exactly
 * the way a generated identity is.
 *
 * Why it exists. `Keys::shared_secret` in `rustmesh-meshcore` is an X25519
 * exchange whose scalar is `clamp(SHA-512(seed)[..32])` and whose peer point
 * is converted Edwards→Montgomery with the sign bit masked. Every Rust test
 * of that is us checking ourselves; this oracle closes the loop the other
 * way — the vectors `check.sh` pins, and the `shared_secret_matches_the_
 * firmware_vectors` test in the crate, are the bytes THIS code produces.
 *
 * Usage:   ecdh <seed-hex-64> <peer-pub-hex-64>
 * Prints:  <our-pub-hex-64> <shared-secret-hex-64>
 * Exit 0 on success, 2 on a bad argument.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "ed_25519.h"

static int hex_byte(char c) {
	if (c >= '0' && c <= '9') return c - '0';
	if (c >= 'a' && c <= 'f') return c - 'a' + 10;
	if (c >= 'A' && c <= 'F') return c - 'A' + 10;
	return -1;
}

/* Decode `len*2` hex chars into `out`; 1 on failure. */
static int unhex(unsigned char *out, size_t len, const char *hex) {
	if (strlen(hex) != len * 2) return 1;
	for (size_t i = 0; i < len; i++) {
		int hi = hex_byte(hex[2 * i]), lo = hex_byte(hex[2 * i + 1]);
		if (hi < 0 || lo < 0) return 1;
		out[i] = (unsigned char)((hi << 4) | lo);
	}
	return 0;
}

static void print_hex(const unsigned char *b, size_t len) {
	for (size_t i = 0; i < len; i++) printf("%02x", b[i]);
}

int main(int argc, char **argv) {
	if (argc != 3) {
		fprintf(stderr, "usage: ecdh <seed-hex-64> <peer-pub-hex-64>\n");
		return 2;
	}
	unsigned char seed[32], peer[32], pub[32], prv[64], ss[32];
	if (unhex(seed, 32, argv[1]) || unhex(peer, 32, argv[2])) {
		fprintf(stderr, "ecdh: arguments must be 64 hex characters each\n");
		return 2;
	}
	/* Exactly what firmware does with a generated identity: the seed expands
	 * to the 64-byte key the exchange ladder consumes (`keypair.c`:
	 * SHA-512(seed), first 32 bytes clamped). */
	ed25519_create_keypair(pub, prv, seed);
	ed25519_key_exchange(ss, peer, prv);
	print_hex(pub, 32);
	printf(" ");
	print_hex(ss, 32);
	printf("\n");
	return 0;
}

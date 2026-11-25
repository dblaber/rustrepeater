/* mc-advert-oracle — does a MeshCore build accept OUR advert signature?
 *
 * Scratch tool, our own code (MIT OR Apache-2.0). It links nothing of ours and
 * vendors nothing of theirs: it is compiled against `lib/ed25519` inside the
 * pinned MeshCore checkout under `references/` (restore it with
 * `scripts/get-references.sh`; that tree is gitignored). That library is Orson
 * Peters' ed25519-donna-derived code, zlib-licensed — but the point is not the
 * licence, it is that this is the arithmetic a real node runs.
 *
 * Why it exists. Until the radio is on the air, every Rust test of the advert
 * path is us checking ourselves: our signer, our verifier, our layout. This
 * oracle closes the loop the other way — the message bytes are assembled exactly
 * the way `Mesh::onRecvPacket` assembles them (pub_key || timestamp LE ||
 * app_data, capped at MAX_ADVERT_DATA_SIZE), and `ed25519_verify` is what
 * `Contact::verify` calls. A VALID here means a MeshCore firmware build will not
 * log "received advertisement with forged signature" and drop us before the
 * contact table and before the forward.
 *
 * Usage:   verify < frame.hex          (one hex line: the whole on-air frame)
 *          verify < frames.hexl        (several, each on its own line)
 * Exit 0 if the LAST frame verifies, 1 if it does not, 2 on a bad argument.
 * Feed it a live captured advert too: that is the control that the harness
 * itself is right, independent of our signer.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "ed_25519.h"

#define MAX_ADVERT_DATA_SIZE 32 /* Mesh.h */
#define PUB_KEY_SIZE 32
#define SIG_SIZE 64

static int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static int check_line(const unsigned char *raw, int n) {
    /* Packet::writeTo: one header byte, then a path_len byte coded as
     * ((hash_size-1)<<6)|count, then count entries of hash_size bytes. So the
     * payload starts after the path, and the path size comes from the same byte.
     * Zero-hop advert: `00`, payload at 2. Relayed once on a 1-byte mesh: `01 35`,
     * payload at 3 — which is the live captured copy in
     * crates/rr-daemon/examples/airframes-live.hexl. */
    if (n < 3) { fprintf(stderr, "frame too short (%d bytes)\n", n); return 2; }
    int hash_size = (raw[1] >> 6) + 1;
    int count = raw[1] & 0x3F;
    int off = 2 + count * hash_size;
    unsigned char *payload = raw + off;
    int plen = n - off;
    if (plen < PUB_KEY_SIZE + 4 + SIG_SIZE) {
        fprintf(stderr, "payload too short for an advert (%d)\n", plen);
        return 2;
    }

    const unsigned char *pub = payload;
    const unsigned char *ts = payload + PUB_KEY_SIZE;
    const unsigned char *sig = payload + PUB_KEY_SIZE + 4;
    const unsigned char *app = payload + PUB_KEY_SIZE + 4 + SIG_SIZE;
    int app_len = plen - (PUB_KEY_SIZE + 4 + SIG_SIZE);
    if (app_len > MAX_ADVERT_DATA_SIZE) app_len = MAX_ADVERT_DATA_SIZE;

    /* Exactly Mesh::onRecvPacket's `message`. */
    unsigned char msg[PUB_KEY_SIZE + 4 + MAX_ADVERT_DATA_SIZE];
    int ml = 0;
    memcpy(msg + ml, pub, PUB_KEY_SIZE); ml += PUB_KEY_SIZE;
    memcpy(msg + ml, ts, 4); ml += 4;
    memcpy(msg + ml, app, app_len); ml += app_len;

    int ok = ed25519_verify(sig, msg, ml, pub);
    unsigned tsval = (unsigned)ts[0] | ((unsigned)ts[1] << 8) | ((unsigned)ts[2] << 16) |
                     ((unsigned)ts[3] << 24);
    printf("node=%02x%02x%02x ts=%u flags=0x%02x type=%u app_data=%d  signature=%s\n",
           pub[0], pub[1], pub[2], tsval, app_len ? app[0] : 0, app_len ? app[0] & 0x0F : 0,
           app_len, ok == 1 ? "VALID — a MeshCore build accepts this advert"
                            : "REJECTED — a MeshCore build calls this a forgery");
    return ok == 1 ? 0 : 1;
}

int main(void) {
    char line[8192];
    int last = 2, lines = 0;
    while (fgets(line, sizeof line, stdin)) {
        unsigned char raw[2048];
        int n = 0;
        char *p = line;
        while (*p == ' ' || *p == '\t') p++;
        if (*p == '\n' || *p == '#' || *p == '\0') continue;
        if (strncmp(p, "mc ", 3) == 0) p += 3; /* accept a capture's `mc <hex>` line */
        for (; p[0] && p[0] != '\n'; p += 2) {
            int hi = hexval(p[0]), lo = hexval(p[1]);
            if (hi < 0 || lo < 0) break;
            if (n >= (int)sizeof raw) { fprintf(stderr, "line too long\n"); return 2; }
            raw[n++] = (unsigned char)((hi << 4) | lo);
        }
        if (!n) continue;
        lines++;
        last = check_line(raw, n);
    }
    if (!lines) { fprintf(stderr, "no hex frames on stdin\n"); return 2; }
    return last;
}

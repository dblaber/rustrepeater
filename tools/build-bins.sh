#!/bin/sh
# Build the two binaries this image runs: `rustrepeater` and `rmesh`.
#
# This exists because the same Dockerfile has to work in two trees. In the
# development workspace every crate is a member, so one cargo build produces
# both binaries. In the published application tree the library crates are a git
# dependency of one tag instead of sources, and a dependency's binary is not
# reachable by `cargo build -p` at all: `cargo install` is what puts one on disk.
#
# LIBS_URL and LIBS_TAG are passed as Docker build args and are the same two
# values the root Cargo.toml resolves the libraries from — which is why this
# script asks cargo which tree it is in rather than comparing a second
# hand-written URL that could disagree.
#
#   BIN_DIR=/artifacts/bin ./tools/build-bins.sh
set -eu

BIN=${BIN_DIR:-target/release}
mkdir -p "$BIN"

# --locked everywhere: a container image is a distribution, and the lockfile is
# what makes "this image is this source" checkable.
cargo build --release --locked -p rr-daemon
cp target/release/rustrepeater "$BIN/rustrepeater"

# Which tree this is, asked of the filesystem rather than of `cargo metadata`:
# the application generator *deletes* this directory, so its presence is the same
# fact as membership, and it cannot be misread. (An earlier draft here grepped
# `cargo metadata --no-deps` for `"name":"rustmesh-cli"` — that JSON lists each
# member's dependencies too, so the day the daemon takes a dev-dependency on the
# CLI the grep would take the build branch in the tree that cannot build it; and
# `cargo locate-project` has no `-p` to ask the same question exactly, which is
# how this draft failed: the unknown flag was swallowed, both trees answered
# "not a member", and the dev tree would have reached for a build arg it does
# not have.)
if [ -d crates/rustmesh-cli ]; then
    echo "building rmesh from this workspace"
    cargo build --release --locked -p rustmesh-cli
    cp target/release/rmesh "$BIN/rmesh"
else
    : "${LIBS_URL:?rustmesh-cli is not a member of this workspace: pass --build-arg \
LIBS_URL=https://… , the same URL the root Cargo.toml names}"
    : "${LIBS_TAG:?pass --build-arg LIBS_TAG=… , the same tag the root Cargo.toml names}"
    echo "installing rmesh from $LIBS_URL @ $LIBS_TAG"
    # The package name is required, not optional: `--git` walks the whole
    # repository for manifests and finds two packages with binaries
    # (`rustmesh-cli`, `rustmesh-spike`), so it refuses without one. `--bin rmesh`
    # then says which of that package's binaries to install.
    #
    # It installs to a staging root and the binary is moved, because `cargo
    # install --root X` puts its output in `X/bin/` — pointing --root straight at
    # BIN_DIR produced `$BIN_DIR/bin/rmesh` while the check below, the Dockerfile's
    # `COPY --from=builder /artifacts/bin/rmesh`, and the build branch above all
    # promised `$BIN_DIR/rmesh`. This script's contract is one layout for both
    # trees; that is why the last two lines run --help on the path they name
    # instead of trusting `test -x` (which passed on the rustrepeater copy and
    # died on rmesh, silently, in the published tree only).
    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT
    cargo install --git "$LIBS_URL" --tag "$LIBS_TAG" --locked --root "$stage" \
        --bin rmesh rustmesh-cli
    cp "$stage/bin/rmesh" "$BIN/rmesh"
fi

# Both binaries, or the build fails here rather than in someone's healthcheck:
# `docker compose` probes with `rmesh ctl`, so a missing rmesh makes a healthy
# daemon look unhealthy forever.
test -x "$BIN/rustrepeater"
test -x "$BIN/rmesh"
"$BIN/rustrepeater" --help >/dev/null || { echo "FAIL: $BIN/rustrepeater does not run" >&2; exit 1; }
"$BIN/rmesh" --help >/dev/null || { echo "FAIL: $BIN/rmesh does not run" >&2; exit 1; }
ls -l "$BIN"

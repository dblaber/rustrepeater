#!/bin/sh
# Build the two binaries this image runs: `rustrepeater` and `rmesh`.
#
# This exists because the same Dockerfile has to work in two trees. In the
# development workspace every crate is a member, so one cargo build produces
# both binaries. In the published application tree the library crates are a git
# dependency of one tag instead of sources, and a dependency's binary is not
# reachable by `cargo build -p` at all: `cargo install` is what puts one on disk.
#
# LIBS_URL, LIBS_TAG and LIBS_BRANCH are passed as Docker build args and are the
# same values the root Cargo.toml resolves the libraries from — which is why
# this script asks cargo which tree it is in rather than comparing a second
# hand-written URL that could disagree. Exactly one of LIBS_TAG/LIBS_BRANCH is
# set; the install below uses that selected pin.
#
# RR_TARGET cross-compiles for another architecture (the riscv64 image does:
# `RR_TARGET=riscv64gc-unknown-linux-musl RR_CROSS_LINKER=/path/to/wrapper
# ./tools/build-bins.sh`). Two things change when it is set:
#   - cargo gets `--target`, so the binaries land under target/<triple>/release;
#   - the closing check cannot *run* the binaries — the host executing this
#     script is not the host the image runs on — so it asserts the artifacts
#     are ELF instead, and prints what `file` says about each.
# RR_CROSS_LINKER, when set, is exported as cargo's per-target linker variable
# (CARGO_TARGET_<TRIPLE>_LINKER, the triple uppercased with - and . as _), so
# the Dockerfile only has to know the wrapper's path and not cargo's naming.
# The C side (libusb1-sys, via the cc crate) finds its compiler by the
# conventional tool name on PATH — Dockerfile.riscv64 installs the wrapper
# there — so no CC_ variable is needed here.
#
#   BIN_DIR=/artifacts/bin ./tools/build-bins.sh
set -eu

TARGET=${RR_TARGET:-}
BIN=${BIN_DIR:-target/release}
mkdir -p "$BIN"

if [ -n "$TARGET" ]; then
    # cargo's per-target linker var: CARGO_TARGET_<TRIPLE>_LINKER, the triple
    # uppercased with - and . as _. (Getting this name wrong once cost a whole
    # verification run: cc-rs then fell back to searching PATH for
    # riscv64-linux-musl-gcc and failed.)
    if [ -n "${RR_CROSS_LINKER:-}" ]; then
        export "CARGO_TARGET_$(printf '%s' "$TARGET" | tr '[:lower:]-' '[:upper:]_')_LINKER=$RR_CROSS_LINKER"
    fi
    # Deliberately unquoted: one word, or nothing.
    T="--target $TARGET"
    OUT="target/$TARGET/release"
else
    T=""
    OUT="target/release"
fi

# --locked everywhere: a container image is a distribution, and the lockfile is
# what makes "this image is this source" checkable. ($T is one word or nothing,
# so it goes unquoted on purpose.)
cargo build --release --locked $T -p rr-daemon
cp "$OUT/rustrepeater" "$BIN/rustrepeater"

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
    cargo build --release --locked $T -p rustmesh-cli
    cp "$OUT/rmesh" "$BIN/rmesh"
else
    : "${LIBS_URL:?rustmesh-cli is not a member of this workspace: pass --build-arg \
LIBS_URL=https://… , the same URL the root Cargo.toml names}"
    # The pin is a tag (a release tree) or a branch (`main` between releases);
    # exactly one of the two is set, and it is the pin the root Cargo.toml names.
    if [ -n "${LIBS_BRANCH:-}" ]; then
        PIN=--branch
        PIN_VALUE=$LIBS_BRANCH
        echo "installing rmesh from $LIBS_URL @ branch $LIBS_BRANCH"
    else
        : "${LIBS_TAG:?pass --build-arg LIBS_TAG=… , the same tag the root Cargo.toml names}"
        PIN=--tag
        PIN_VALUE=$LIBS_TAG
        echo "installing rmesh from $LIBS_URL @ $LIBS_TAG"
    fi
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
    cargo install --git "$LIBS_URL" "$PIN" "$PIN_VALUE" --locked $T --root "$stage" \
        --bin rmesh rustmesh-cli
    cp "$stage/bin/rmesh" "$BIN/rmesh"
fi

# Both binaries, or the build fails here rather than in someone's healthcheck:
# `docker compose` probes with `rmesh ctl`, so a missing rmesh makes a healthy
# daemon look unhealthy forever.
test -x "$BIN/rustrepeater"
test -x "$BIN/rmesh"
if [ -n "$TARGET" ]; then
    # Cross-built: this host is not the architecture the image runs on, so the
    # closing --help run cannot happen here. Assert the artifacts are ELF *and*
    # of the machine this target implies — printing what `file` says either way,
    # so the build log carries each binary's machine and the CI smoke run (under
    # qemu) is the proof they execute.
    command -v file >/dev/null 2>&1 || {
        echo "FAIL: RR_TARGET is set but \`file\` is not installed to check the artifacts" >&2
        exit 1
    }
    # The machine name `file` prints per target family. Asserting "ELF" alone
    # would pass a cross build that silently produced a *host* binary (a
    # misspelled RR_TARGET cargo ignored, a linker that fell back) — that is
    # ELF too. An empty `want` (an unrecognised target) degrades to the ELF-only
    # check rather than guessing.
    case "$TARGET" in
        riscv64*)          want="RISC-V" ;;   # file: "UCB RISC-V"
        aarch64-*|arm64*)  want="aarch64" ;;  # file: "ARM aarch64"
        x86_64-*|amd64*)   want="x86-64" ;;
        armv7-*|arm-*)     want="ARM" ;;
        *)                 want="" ;;
    esac
    file "$BIN/rustrepeater" "$BIN/rmesh"
    for b in "$BIN/rustrepeater" "$BIN/rmesh"; do
        file "$b" | grep -q "ELF" || { echo "FAIL: $b is not an ELF binary" >&2; exit 1; }
        if [ -n "$want" ]; then
            file "$b" | grep -q "$want" || {
                echo "FAIL: $b is ELF but not $want (target $TARGET) — the cross build produced the wrong architecture" >&2
                exit 1
            }
        fi
    done
else
    "$BIN/rustrepeater" --help >/dev/null || { echo "FAIL: $BIN/rustrepeater does not run" >&2; exit 1; }
    "$BIN/rmesh" --help >/dev/null || { echo "FAIL: $BIN/rmesh does not run" >&2; exit 1; }
fi
ls -l "$BIN"

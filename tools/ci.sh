#!/bin/sh
# The canonical CI step list, for all three trees this code lives in.
#
#   sh tools/ci.sh              # fmt · clippy · test · doc (+ the dashboard)
#   sh tools/ci.sh --fast       # skip the dashboard and the rustdoc pass
#
# It runs unchanged in the development checkout (every crate a member), in the
# published library workspace, and in the published application tree, where the
# `rustmesh-*` crates arrive as a git dependency. That is the point: the two CI
# definitions that ship in the published trees (`.github/workflows/ci.yml` on the
# GitHub mirror, `.gitlab-ci.yml` on the GitLab primary) are thin callers of this
# file, so a step added here appears on both hosts and cannot be true on one and
# stale on the other.
#
# Nothing here needs a radio, root, or a device node: the engine's tests run
# against `rustmesh-sim`'s modelled chip.
set -eu

FAST=0
[ "${1:-}" = "--fast" ] && FAST=1

say() { printf '\n===== %s =====\n' "$*"; }

# The dashboard is built first, on purpose. crates/rr-daemon/build.rs embeds
# `ui/dist` into the binary, and the tests that grade that bundle — the install
# document and every icon it names, the blocking pre-paint theme script — skip
# when the binary holds only build.rs's placeholder. A skipped test says nothing,
# so the bundle is built before `cargo test` and those tests mean what they say.
#
# A missing toolchain is a failure, not a skip: this script once reported a clean
# run while `cargo clippy` had failed, because the harness that called it piped
# the output through `grep`. Refuse loudly instead.
if [ -d ui ]; then
    if [ "$FAST" = 1 ]; then
        say "dashboard: skipped (--fast)"
    elif ! command -v npm >/dev/null 2>&1; then
        echo "FAIL: ui/ is here but npm is not, so the dashboard would not be built" >&2
        echo "      and the bundle tests would skip. Install node, do not skip this." >&2
        exit 1
    else
        say "dashboard: npm ci · check:tokens · check:build-line · build"
        (cd ui && npm ci && npm run check:tokens && npm run check:build-line && npm run build)
        # A daemon install is one binary with no node toolchain, so an empty
        # bundle would ship a placeholder page and still pass every Rust test.
        test -s ui/dist/index.html
        test -d ui/dist/assets
    fi
fi

# Which compiler this is, and whether it can do the two things the next steps
# need. Printed first because a CI failure that is not about this tree reads
# exactly like one that is: this script's first runner run stopped at
# `cargo fmt --all --check` with a one-line answer, and these four lines are what
# separate "the tree is unformatted" from "this image has no rustfmt".
say "toolchain"
for tool in rustc cargo rustfmt cargo-clippy; do
    command -v "$tool" >/dev/null 2>&1 && "$tool" --version || echo "$tool: absent"
done

say "cargo fmt --all --check"
cargo fmt --all --check

# The leak scan's self-test, and only that. The scans themselves are a gate on
# publication, run on a tree whose dependency URLs are the real ones: a tree
# generated for grading carries a local `file://` URL in its manifest, Dockerfile,
# README and lock file, so it fails those scans by construction, and this script runs
# in that tree to prove it builds. See the header of scan-clean.sh.
#
# What does belong here is the proof that the scan can fail. It depends on no tree
# content, and it is the half that would otherwise rot in silence: a scan whose file
# list comes out empty prints `ok:` forever.
if ! command -v sh >/dev/null 2>&1 || [ ! -f tools/scan-clean.sh ]; then
    echo "FAIL: tools/scan-clean.sh is missing, so this tree's CI would skip the" >&2
    echo "      check that its own published documentation tells a reader to run." >&2
    echo "      `tools/make-libs-tree.py` copies it; a hand-assembled tree that" >&2
    echo "      dropped it is a tree that stopped being checked." >&2
    exit 1
fi
say "sh tools/scan-clean.sh --self-test"
sh tools/scan-clean.sh --self-test

say "cargo clippy --workspace --all-targets -- -D warnings"
cargo clippy --workspace --all-targets -- -D warnings

say "cargo test --workspace"
cargo test --workspace

if [ "$FAST" = 1 ]; then
    say "cargo doc: skipped (--fast)"
else
    # A broken intra-doc link is an error here: the published documentation is a
    # surface of these crates, and `crate::server::Shared` in a doc comment that
    # resolves in the development workspace and to nothing in the published tree
    # is exactly the drift this catches.
    say "cargo doc --no-deps --workspace (RUSTDOCFLAGS=-D warnings)"
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace
fi

say "ok"

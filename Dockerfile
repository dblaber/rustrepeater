# rustrepeater — multi-stage container build.
#
# Deliberately portable Dockerfile syntax: no `# syntax=` directive, no
# heredocs, no `--mount=type=cache`, so it builds with any Docker builder
# (this repo's dev host has the docker CLI but no buildx plugin).
#
#   docker build -t rustrepeater:local .
#   docker run --rm --entrypoint /usr/local/bin/rmesh rustrepeater:local --help
#
# Three stages:
#   ui        npm ci + vite build  -> /ui/dist
#   builder   tools/build-bins.sh (cargo build --release), with /ui/dist staged
#             in FIRST so crates/rr-daemon/build.rs embeds the dashboard
#   runtime   debian slim + the two binaries + the runtime libs ldd needs
#
# The dashboard is compiled into the binary (rust-embed, `$OUT_DIR/dist`), so
# the runtime image has no static-asset directory and no node toolchain.

# ---------------------------------------------------------------------------
# stage 1 — the dashboard
# ---------------------------------------------------------------------------
# Node 26 matches what builds ui/dist on the dev host today (v26.13.1,
# verified with `node --version`); vite 8 + typescript 7 are both newer than
# the older LTS lines.
FROM node:26-bookworm-slim AS ui

WORKDIR /ui

# Manifests first: `npm ci` is the layer that survives a source-only change.
COPY ui/package.json ui/package-lock.json ./
RUN npm ci --no-audit --no-fund

# `.dockerignore` excludes ui/node_modules and ui/dist, so this cannot clobber
# the npm ci layer with a host-built bundle.
COPY ui/ ./
RUN npm run build && test -f dist/index.html && test -d dist/assets

# ---------------------------------------------------------------------------
# stage 2 — the daemon
# ---------------------------------------------------------------------------
# 1.99.1 is the toolchain the dev host builds this workspace with (verified
# with `rustc --version`), and bookworm matches the runtime stage's glibc.
FROM rust:1.99.1-slim-bookworm AS builder

# libusb-1.0-0-dev + pkg-config are what make the link deterministic: with the
# .pc file present, libusb1-sys (via rusb) links the *system* libusb
# dynamically; without it the crate compiles its vendored copy statically.
# Either works, but the dynamic path is what the dev host does (`ldd
# target/debug/rustrepeater` shows libusb-1.0.so.0 and libudev.so.1), so the
# runtime stage is written for it and asserted below with ldd.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libusb-1.0-0-dev \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# The library pin. These ARGs carry the same URL and pin the root Cargo.toml
# resolves the `rustmesh-*` crates from — a tag on a release (`LIBS_TAG`), the
# `main` branch between releases (`LIBS_BRANCH`) — and `rmesh` is installed
# from there: see tools/build-bins.sh for why `cargo build -p` cannot reach a
# dependency's binary. Passing them on the command line overrides.
ARG LIBS_URL=https://gitlab.com/corruptedstack/rustmesh
ARG LIBS_TAG=
ARG LIBS_BRANCH=feature/spectrum-analyzer
# Development branch pin; a release build must override both args to the same
# merged tag/ref as the root Cargo.toml.
ENV LIBS_URL=${LIBS_URL} LIBS_TAG=${LIBS_TAG} LIBS_BRANCH=${LIBS_BRANCH}

# Build identity stamped into the binary (crates/rr-daemon/build.rs): the
# short and full commit this tree is at, and the release tag when that commit
# is tagged. `.dockerignore` keeps `.git` out of the context — the repository's
# history is 76 MB of this build's 10 MB of source — so a build that wants the
# hashes on `/api/status` and the dashboard passes them here:
#
#   docker build \
#     --build-arg RR_BUILD_COMMIT=$(git rev-parse --short=7 HEAD) \
#     --build-arg RR_BUILD_COMMIT_FULL=$(git rev-parse HEAD) \
#     --build-arg RR_BUILD_TAG=$(git describe --tags --exact-match HEAD 2>/dev/null) \
#     -t rustrepeater:local .
#
# Left empty, build.rs falls back to git when the context happens to carry a
# `.git` (it does not, here) and otherwise records nothing — with a
# `cargo:warning` in this log while someone is still reading it. The tag arg
# failing on an untagged HEAD is the normal case, hence the `2>/dev/null`.
# `RR_BUILD_EPOCH` is optional: build.rs stamps its own run time when it is
# absent, and a reproducible build system can pin that second instead.
ARG RR_BUILD_COMMIT=
ARG RR_BUILD_COMMIT_FULL=
ARG RR_BUILD_TAG=
ARG RR_BUILD_EPOCH=
ENV RR_BUILD_COMMIT=${RR_BUILD_COMMIT} \
    RR_BUILD_COMMIT_FULL=${RR_BUILD_COMMIT_FULL} \
    RR_BUILD_TAG=${RR_BUILD_TAG} \
    RR_BUILD_EPOCH=${RR_BUILD_EPOCH}

# `git` is in the rust image already, which is what cargo needs to fetch a git
# dependency. A *private* library repository would additionally need a deploy
# key and CARGO_NET_GIT_FETCH_WITH_CLI=true, here and in the CI workflow.
COPY . .

# The dashboard has to be in place before cargo runs: build.rs copies
# <workspace>/ui/dist into OUT_DIR, and writes a "UI not built" placeholder
# when it is absent. That placeholder still compiles, so the absence of the
# dashboard is silent — hence the explicit test rather than a bare COPY.
COPY --from=ui /ui/dist ./ui/dist
# The binaries go to /artifacts/bin so this stage's COPY lines do not have to
# know which of the two trees built them.
RUN test -f ui/dist/index.html && BIN_DIR=/artifacts/bin ./tools/build-bins.sh

# ---------------------------------------------------------------------------
# stage 3 — runtime
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

# Only what the binaries actually load. `ldd` on the dev host's build of these
# two binaries needs libusb-1.0.so.0, libudev.so.1, libgcc_s.so.1, libc.so.6:
#   libusb-1.0-0  pulls libudev1 with it (apt dependency)
#   libgcc-s1     the Rust unwinder
#   ca-certificates  NOT needed by the daemon — nothing in the dependency
#     graph makes an outbound TLS connection. It is here so an operator
#     debugging inside the container can reach a TLS endpoint.
# No curl: the healthcheck uses the daemon's own companion-socket client
# (rmesh ctl), so the image carries no HTTP client and no healthcheck that
# would 401 against a token-gated /api/status.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libusb-1.0-0 \
        libgcc-s1 \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /artifacts/bin/rustrepeater /usr/local/bin/rustrepeater
COPY --from=builder /artifacts/bin/rmesh /usr/local/bin/rmesh

# Assert the package list above instead of claiming it: ldd prints the resolved
# library set (so it lands in the build log) and the second half fails the
# build if anything is still unresolved.
RUN ldd /usr/local/bin/rustrepeater \
    && ldd /usr/local/bin/rmesh \
    && ! ldd /usr/local/bin/rustrepeater /usr/local/bin/rmesh | grep 'not found'

# Two config seeds, neither of which holds a secret:
#   config.example.toml  the ch341 shape, for seeding a host config dir
#   config.sim.toml      backend = "sim": the dashboard with no radio, no RF
#
# They are plain files in the repo (`container/`), not heredocs or printf, because a
# committed example is one a test can load: `config::tests::every_example_config_loads`
# walks `container/` as well as `crates/rr-daemon/examples/` and parses *and*
# validates both seeds. That is not ceremony: the printf block these files
# replaced put Meshtastic's sync word `0x24B4` on a MeshCore slot — a value that
# parses perfectly (TOML does have hex integers, `0x24B4` == 9396) and hears
# nothing at all, not even a preamble, which is AGENTS.md fact 30. Only a loader
# finds that class of defect, and the sim profile is the one an operator runs
# first, with no hardware and no reason to suspect the image. An invented key is
# caught the same way — `Config` and its sub-tables are `deny_unknown_fields` —
# so a bad seed fails `cargo test` instead of someone's host.
#
# They live in /usr/share so a bind mount over /etc/rustrepeater cannot hide them.
# The real config — the one with PSKs in it — comes from the host at runtime.
#
# Two other files in `container/` are deliberately NOT copied in, because they are
# host-side artifacts and there is nothing in this image for them to act on:
# `99-rustrepeater-radio.rules` (a udev rule — udev runs on the host, and a rule
# inside a container that is not privileged cannot create a host node) and
# `radio-node.sh` (it resolves the host's device node, which is the thing compose
# needs *before* the container exists). Do not "helpfully" COPY them.
RUN mkdir -p /etc/rustrepeater /var/lib/rustrepeater
COPY container/config.example.toml container/config.sim.toml /usr/share/rustrepeater/
# The assertion is about the mode, not about writability: a docker build has no
# `USER` in these stages, so this RUN is uid 0, and root can write a 0644 file —
# a `test ! -w` here would fail on a file whose mode it had just set.
RUN chmod 0644 /usr/share/rustrepeater/*.toml \
    && test "$(stat -c '%a' /usr/share/rustrepeater/config.example.toml)" = 644

# The dashboard is the only port anything outside this container can reach:
# the companion socket is bound to 127.0.0.1 by the daemon itself. Both numbers
# are listed because the two profiles listen on different ones — 8080 in
# config.example.toml (the radio), 8081 in config.sim.toml (the lab) — and the
# host side of each mapping defaults to 127.0.0.1:8081 either way.
EXPOSE 8080
EXPOSE 8081

LABEL org.opencontainers.image.title="rustrepeater" \
      org.opencontainers.image.description="Linux LoRa repeater daemon (Meshtastic + MeshCore) for CH341/SX1262 radios" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"

# `rustrepeater [mode] [config]` — modes: run | monitor | tx-test | replay |
# gen-frames | devices, plus --seconds N and --usb <sel>. No mode word is
# given: the daemon starts in **monitor** (RX-only) until the operator confirms
# relaying from the dashboard, and remembers that choice in `[state]` —
# restarts and recreates resume it until it is flipped back. To pin a box to
# one mode regardless of the memory (a configured relay, say), put
# `command: ["run", "/etc/rustrepeater/config.toml"]` on the service, as
# docs/systemd/rustrepeater.service shows.
ENTRYPOINT ["/usr/local/bin/rustrepeater"]
CMD ["/etc/rustrepeater/config.toml"]

# Tests, hardware probes and the live graders

```sh
sh tools/ci.sh                  # the whole list CI runs, in one command
cargo test -p rr-daemon         # engine, scheduler, config, every API route
cargo test --workspace
```

CI (both published repositories, both hosts) runs `sh tools/ci.sh`, which is what
you run locally. In order: the dashboard build when `ui/` is present
(`npm ci && npm run check:tokens && npm run build`), `cargo fmt --all --check`,
`sh tools/scan-clean.sh --self-test`, `cargo clippy --workspace --all-targets --
-D warnings`, `cargo test --workspace`, and `cargo doc --no-deps --workspace`
under `RUSTDOCFLAGS=-D warnings`. `--fast` skips the dashboard and the doc pass.
One rule follows from there being one script: **a new pipeline step goes in it,
not in a YAML file**, so no pipeline drifts from any other.

Four CI details that read as mysteries when they happen:

* `cargo clippy … --all-targets -- -D warnings` takes `-D` **after** `--` —
  before it, cargo answers `error: unexpected argument '-D' found`, which pipes
  and tail-based wrappers report as a clean run.
* `RUSTDOCFLAGS=-D warnings` makes a broken intra-doc link an error, because the
  published documentation is a surface of these crates.
* The script **refuses to run** without `tools/scan-clean.sh` beside it rather
  than skipping that check. The scan itself is a publication gate and is not a CI
  step — a tree generated for grading names a local `file://` dependency URL by
  construction, and a check that is red on every generated tree gets commented
  out. What CI does run is its self-test, which plants leaks and needs no tree
  content: a scan handed an empty file list prints `ok:` forever.
* The container job is GitHub-only and belongs to the application tree: that is
  where the runner with Docker is configured, so `docker build .` is genuinely
  part of the suite on the mirror. It exists because a `Dockerfile` that fails at
  its dependency step is otherwise a broken release nobody notices until someone
  pulls it.

## On a machine with no radio, or no USB access

Every codec, scheduler, API and config test runs without hardware — and so does
the whole daemon, against `backend = "sim"` ([`fabric.md`](fabric.md)). The
hardware-touching tests skip with a printed reason rather than failing, because
CI has no radio and nobody skips a suite that is red for an unrelated reason.

On a *host with no USB access at all* (a container that was not granted
`/dev/bus/usb`, a sandbox), detection answers an error instead of panicking:
libusb's global context is initialised on first use and `rusb::devices()` panics
when that fails, which used to take `rmesh devices` down inside a container. The
skip predicate is that error class, so a libusb failure that is *not* "no USB
here" still fails the test — a permanently red runner is how a check gets
commented out.

## Hardware probes: `rspike`

`rspike` is the lab notebook: a bring-up probe you run when the radio misbehaves,
and where anything new about the chip gets established before it is written
anywhere. A driver change is not real until the full probe still prints 6×
`[PASS]`.

```sh
cargo run -p rustmesh-spike                        # full bring-up: expect 6x [PASS]
cargo run -p rustmesh-spike -- --usb 5:4           # pick one adapter when there are two
```

The other flags are single diagnostics, and the number each one prints is
recorded in [`low-level-radio.md`](low-level-radio.md) — read it before touching
`rustmesh-ch341`, `rustmesh-sx1262` or `rustmesh-radio`:

| Flag | Answers |
|---|---|
| `--modes` `--tcxo` `--regs` `--scan` `--hyb` `--airtime` | mode bits, the TCXO enable, register readback, the scan sequence, airtime |
| `--noise 30` | is `GetRssiInst` live, and is the floor plausible for this front end? |
| `--cad 10` `--cad-cost` `--cad-tcxo` | CAD feasibility, and the real per-visit cost |
| `--scan-probe` `--demod-skirt` | survey-grid feasibility on air, and how far off centre a frame still demodulates |
| `--replay <md-trace>` / `--rxdiff` | compare against a captured trace |

## The live graders

The offline suite proves the frames. These prove the things that need a
counterparty or a second process, and each prints `N checks / N failed`:

| Grader | Needs | Proves |
|---|---|---|
| [`tools/mc-advert-oracle/check.sh`](../tools/mc-advert-oracle/check.sh) | a C compiler; no radio | MeshCore's own ed25519 accepts our advert, and rejects a one-bit-tampered copy. A frame-level proof, not a radio one |
| [`tools/mqtt-smoke/run.sh`](../tools/mqtt-smoke/run.sh) | `BROKER=…` | the bus end to end: connect, retain, publish, the per-protocol rows, the clean-stop document, the API's view of the bus, the broker's view of a refused credential, and a config write that reloads the run |
| [`tools/mqtt-envelope-oracle/check.sh`](../tools/mqtt-envelope-oracle/check.sh) | Python (fetched into `$TMPDIR`) | our published bytes decode as firmware's `ServiceEnvelope`, and the topic matches firmware's shape |
| [`tools/ws-smoke/ws-smoke.py`](../tools/ws-smoke/ws-smoke.py) | a running daemon | the live stream end to end: the handshake, the filter it answers with, and a transmit parked through `POST /api/send` arriving back on the socket |
| [`tools/mc-node-watch/mcws_watch.py`](../tools/mc-node-watch/mcws_watch.py) | a second MeshCore node's companion socket | an independent witness that a stamped copy reached the air |
| `tools/ci.sh`'s leak scan (`tools/scan-clean.sh`) | nothing | a tree carries no secret, home path, local dependency URL or private address. It is a **publication** gate, so CI runs only its self-test |

The wake cadence, the retry queue and the MeshCore overhear stand-in have no live
grader yet: they are graded by the offline suite against `rustmesh-sim`, and what
they still need is a witness on air.

Everything else in `tools/`: the publication generators (`make-libs-tree.py`,
`make-app-tree.py`, `puburl.py`, `build-bins.sh`), the UI checks
(`ui-verify.sh`, `ui-copy-lint.mjs`), `usbreset` for a board that stopped
answering, and two lab harnesses that each carry their own README —
[`openhop-lab/`](../tools/openhop-lab/README.md) drives the same board through
openhop's own driver as byte-level ground truth, and
[`mc-node-watch/`](../tools/mc-node-watch/README.md) reads another node's live
receive stream.

## Commit gate

`cargo fmt --all` and `cargo clippy --workspace` warning-free, and
`sh tools/ci.sh` green. Do not gate a commit on `cargo test --workspace | tail`:
a pipeline reports the **last** command's status, so a compile error passes the
`&&` and lands on a remote. Use `cargo test --workspace 2>&1 | tail` only to
*read* output, and check `${pipestatus[1]}`, or run it unpiped first.

Before anything is pushed to a **public** remote — a different gate, on the
generated tree, with the order it forces —
[`publishing.md`](publishing.md).

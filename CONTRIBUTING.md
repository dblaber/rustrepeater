# Contributing

## What to read first

* [`README.md`](README.md) — what the daemon is and what it can prove on air.
* [`AGENTS.md`](AGENTS.md) and [`PLAN.md`](PLAN.md) — not contributor paperwork. They
  are the working record: numbered hardware findings (`§1.3-N`, "fact N"), the reason
  each protocol constant is what it is, and the order to diagnose a dead link in. If
  you touch a driver or a codec, the fact your change rests on is in there, and it is
  usually the thing that says *don't re-derive this*.
* [`docs/protocol-adherence.md`](docs/protocol-adherence.md) — the audit of both codecs
  against upstream, cited line by line, with a status per gap.
* [`docs/third-party-licenses.md`](docs/third-party-licenses.md) — licences per crate
  and what was read to write each part.

## Licensing your contribution

This tree is licensed per crate: **GPL-3.0-or-later** for `crates/rr-daemon` and `ui/`,
**MIT OR Apache-2.0** for the libraries. Unless you say otherwise in your pull request,
you license your contribution under the terms of the crate you are touching, and if your
change spans both, under both. Do not relicense a crate or move code from a GPL crate
into a permissive one — the split is a provenance boundary, not a style choice, and
`docs/third-party-licenses.md` explains which modules were moved *into* the GPL crate to
keep it one.

The project's author may release the whole or any part of it under other terms,
including proprietary ones, because every commit in the history is theirs. That is the
only such right anyone holds, and it narrows as contributions arrive.

## The bar a change has to clear

```sh
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd ui && npm ci && npm run check:tokens && npm run build
```

Never judge a test run through a pipe (`cargo test --workspace | tail` reports the
*pipe's* status, and a compile error walks through it).

If your change touches driver code, it is not real until `cargo run -p rustmesh-spike` prints
**6× `[PASS]`** on the hardware. Silence on the air is never evidence that a link is
dead — check your own slot's sync word and frequency first (fact 30), then a peer's.

Cite where a constant came from, in the comment where it lands. That is how fact 30 was
found and how a regression stays findable.

# Contributing

## The bar a change has to clear

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Do not judge a test run through a pipe: `cargo test --workspace | tail` reports the
*pipe's* status, so a compile error walks through it.

If your change touches driver code (`rustmesh-ch341`, `rustmesh-sx1262`, `rustmesh-spidev`,
`rustmesh-radio`), it is not real until `cargo run -p rustmesh-spike` prints **6× `[PASS]`** on
the hardware, and `docs` in each crate's module headers should gain the fact if the
probe taught you something. Silence on the air is not evidence that a link is dead:
check your own slot's frequency and sync word first — a MeshCore slot left on
Meshtastic's sync word hears *nothing*, not even a preamble, and looks exactly like a
quiet net.

## Cite where a constant came from

Every opcode, field number and cadence in this workspace names its source in the
comment where it lands: the Semtech datasheet, `mc:src/Mesh.cpp:404`,
`fw:src/mesh/MeshRadio.h:166-167`, RadioLib, openhop, or a measurement taken on this
bench. That is not decoration — it is how a wrong constant gets caught later, and how
this tree's two most damaging bugs were found (a sync-word default that could not
receive its own protocol, and a transmit issued from the wrong chip mode).

Keep the citation style. If you add a value, say where it came from; if you measured
it, say what you measured it against.

## What stays out of these crates

Two rules, both licensing rather than taste:

* **No GPL-derived material.** These crates are MIT OR Apache-2.0. Reading GPL
  firmware to learn a *wire interface* is what produced the port-number tables, and
  that is stated in the README; a GPL project's **chosen values** (its preset tables,
  its cadences) and its *relay policy* are not interface facts and belong in the GPL
  repeater repository. If you are unsure which side a change is on, ask in the pull
  request rather than finding out in review.
* **No dependency on `rr-daemon` or anything GPL.** The graph is
  daemon → protocols → radio → chip and never the reverse.

## Licensing your contribution

Unless you say otherwise in the pull request, you license your contribution under
both MIT and Apache-2.0 (the same terms as the crate), and you confirm you may do so.

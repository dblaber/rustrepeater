# More than one radio in one process

A `[[radios]]` table runs the proven single-radio scan loop once per member,
plus one bridge task that moves frames between them. Each member gets its own
device, `[state]` file and companion-socket port (the base port plus the radio
index), so `ctl --port <base+1>` talks to the second board. One process owns
every board, which is why a config write on a fabric **stages** a restart rather
than re-execing on one member's write and dropping the other radios' scan state.

```toml
[[radios]]
name = "up"
[radios.usb]
port = "3-1"

[[radios]]
name = "down"
[radios.usb]
port = "3-2"

[[slots]]
name = "meshtastic"
radio = "up"            # each slot names the board that owns it

[bridge]
mc_shift = false        # forwarding MeshCore traffic across boards
```

```sh
cargo run -p rr-daemon -- run config/my-fabric.toml
cargo run -p rr-daemon -- devices config/my-fabric.toml --probe
```

`--usb` and `--spi` are refused on a fabric config: retuning one radio of several
looks like it worked, which is worse than an error.

## The bridge policy

A received frame is offered to the bridge, which answers *shift to an egress
slot* or a named drop reason. Every guard is a config key, defaulting to the
conservative answer:

| Guard | Key | Default |
|---|---|---|
| do not shift a frame we originate | `loop_guard` | `true` |
| at least one egress slot, on another radio | — | always |
| a Meshtastic frame crosses only to a slot that can open it | `mt_require_channel` | `true` |
| MeshCore crossing at all | `mc_shift` | `false` |
| hop-limit floor | `min_hop_limit` | `1` |

`mt_require_channel = false` lets a Meshtastic frame cross onto an egress armed
with a **different** channel: a verbatim digipeat needs no key, which is how a
public channel whose PSK you do not hold is bridged. The default is `true`.

A shifted frame is a digipeat: `hop_limit − 1`, `relay_node` stamped with the
forwarding node's id, `hop_start` left alone (rewriting it is what ages a flood),
the payload verbatim. A `(packet, radio)` ledger stops the same frame being
shifted to the same board twice, and each radio's duty budget is enforced by its
own scan loop, not the bridge.

MeshCore crossing is off by default: MeshCore floods already carry
their own relay path, and moving those across two of our boards multiplies a
storm rather than extending coverage.

## Lab testing with two boards: `rustmesh-sim`

Simulated chips let a two-board deployment be exercised on one machine — or on a
machine with no hardware. A backend named in config, never auto-detected, always
loud, never a fallback, and it emits no RF: the simulated chips talk through an
in-process `medium`, and two members naming the same `medium` share one "air".

Each radio has its own `sim` table — `[radio.sim]` for the primary, `[radios.sim]`
for a `[[radios]]` member — and `node` says which board of that medium it is. Two
members left on the same `(medium, node)` are one board named twice, and `open`
refuses that.

```toml
[radio]
backend = "sim"
name = "up"

[radio.sim]
medium = "bench"            # boards sharing a medium name share air
node = 0                    # which board this one is
speed = 20                  # compresses wall clock only; airtime is still computed and gated

[[radios]]
name = "down"
backend = "sim"

[radios.sim]                # this member's own sim table
medium = "bench"
node = 1
speed = 20

[[slots]]
name = "meshtastic"
radio = "up"

[[slots]]
name = "meshcore"
radio = "down"
```

```sh
cargo run -p rr-daemon -- run crates/rr-daemon/examples/config.sim-fabric.toml   # no hardware
cargo run -p rustmesh-cli -- ctl --port 7792 send "hi from the socket"           # radio "up"
```

A granted shift logs the pair, the new hop limit and the first twelve bytes of
what is moving (`fabric.rs`):

```
  bridge shift up:0 -> down:0 hop=Some(2) ffffffff44332211ddccbbaa
```

`replay` runs the same table with no radio to shift onto — so the decision is the
product — and prints the same line as `bridge would shift …`, then a tally that
counts every refusal by its reason. A 592-frame capture of live air printed:

```
bridge replay: 402 frame(s) offered, 295 shift(s) granted seen=105
```

The simulated chip keeps the rules the fabric is tested against: a frame is
audible only to a node armed in RX on a matching freq/SF/BW/CR/LDRO/sync, and a
node is deaf while it transmits — so a fabric test inherits the half-duplex
truth rather than being handed a clean answer. CAD works too: an injected frame
or a peer mid-transmit is a detection, and the `CAD_RX` exit mode is modelled as
the dead end it is on the bench.

Because the same loop is deaf while it talks, a test must assert what is
**causal** (it transmitted, therefore it heard) plus the invariant (exactly one
transmit, dedup holds), and re-offer a frame when it needs a repeat, rather than
assuming one landing was heard.

## What this bench can prove

A single-radio deployment — the normal shape — is what is proven on air,
including both airframes end to end ([`../PLAN.md`](../PLAN.md) §1.3,
[`../README.md`](../README.md)). What two physical boards running the fabric
together would show has **not** been run here: policy and fabric are verified
offline and by live smoke test with the second adapter absent, and the second
adapter is not owned. A `[[radios]]` test on two `rustmesh-sim` boards is
therefore a strong offline proof, not an on-air one.

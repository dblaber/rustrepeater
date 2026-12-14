## License

Two licences, and this tree holds only one of them:

| | Licence |
| --- | --- |
| **This repository** — the repeater daemon in `crates/rr-daemon` and the dashboard in `ui/` | **GPL-3.0-or-later** ([`LICENSE`](LICENSE)) |
| **The libraries it builds on** — [{{LIBS_URL}}]({{LIBS_URL}}) at `{{LIBS_TAG}}`: the CH341/SX1262/spidev transports, the radio bring-up layer, the simulated chip, the LoRa airtime math, both protocol codecs, and the `rmesh` and `rspike` binaries | **MIT OR Apache-2.0** ([`LICENSE-MIT`](LICENSE-MIT), [`LICENSE-APACHE`](LICENSE-APACHE)) |

The line is drawn by provenance, not by tidiness. The relay and rebroadcast
policy in the daemon — a frame's eligibility to be repeated, the device-role
contention windows, the shipped modem-preset table, MeshCore's overhear link
model — was read out of GPL-licensed firmware, so it lives in the GPL crate. The
driver and codec layers were written against the SX1262 datasheet, MIT-licensed
MeshCore, MIT RadioLib and openhop, and one bench's own measurements, so they are
permissive and they live in their own repository. Take `rustmesh-radio` or
`rustmesh-meshtastic` out of it on its own under either permissive term —
Apache-2.0 carries the patent grant, which is the one worth having for
chip-control code.

[`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE) are carried
here because this program conveys them: the built binary links those crates, and a
recipient gets every licence text that applies to what they received, in whichever
repository they got it from. `LICENSE` covers everything in *this* tree.

This project was developed against Meshtastic firmware and YayRF (GPL), MeshCore
(MIT), `meshmonitor_reference` (BSD-3), Ramble (CC0) and openhop (MIT), reading
their source for behaviour rather than taking their code.
[`docs/third-party-licenses.md`](docs/third-party-licenses.md) states exactly
which numbers were read off a GPL project's generated headers and which crate
each rule ended up in, so you can judge it rather than trust it. The libraries
carry their own record in [`NOTICE.md`]({{LIBS_URL}}/-/blob/{{LIBS_TAG}}/NOTICE.md)
in that repository.

That file is also the notice: each reference's licence, what came out of it, the
licences of the crates and npm packages that end up in the binary, and **what
redistributing this program obliges you to do** — which, for a GPL program,
includes shipping its source. The daemon embeds the dashboard and links the
permissive crates, so **the built program goes out under GPL-3.0-or-later**, and
a published container image owes Corresponding Source like any other GPL
conveyance: name the commit it was built from and keep that source reachable.

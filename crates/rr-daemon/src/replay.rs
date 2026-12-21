//! Offline replay: inject air frames through the daemon's real decode +
//! relay-decision path **without a radio** (PLAN §4 "inject→expect").
//!
//! The point is regression coverage for everything that is not the SPI wire:
//! header codec, channel crypto/MAC, dedup, rebroadcast verdicts, duty
//! accounting, advert → neighbour table. Frames are hex lines; expectations
//! are asserted against the exact lines the engine would have printed.
//!
//! File format (blank lines and `#` comments ignored):
//!
//! ```text
//! slot = longfast            # ingress slot by name (default: primary [slot])
//! mode = relay               # monitor (default) | relay — run-mode decisions
//! mt  9b1a2b...              # inject one Meshtastic air frame (hex)
//! mc  1500...                # inject one MeshCore air frame (hex)
//! expect adv chat            # next inject must emit a line containing this
//! expect-not dup             # ... and must not contain this
//! ```
//!
//! With a `[[radios]]` (fabric) config the **bridge decides as well**: every
//! frame is offered to the same egress table and ledger the live fabric runs, and
//! each verdict is printed as `bridge would shift up:0 -> down:0 hop=Some(2) …`,
//! which an `expect` can match. Nothing is transmitted — a replay has no radio to
//! shift onto, so the decision is the product. That is how a two-radio policy gets
//! checked against a real capture with no hardware in the loop.

use std::path::Path;

use anyhow::{Context, Result};

use crate::config::Config;
use crate::engine;
use crate::fabric;
use crate::server::Shared;

/// Everything one replay session needs; mirrors the scan loop's setup minus
/// the radio.
pub struct Session {
    cfg: Config,
    keys: Vec<crate::config::MtKey>,
    mc_chans: Vec<engine::McChan>,
    run: engine::Run,
    sink: Shared,
    monitor: bool,
    /// The bridge, for a `[[radios]]` config: the same egress table and ledger
    /// the live fabric runs, deciding on replayed frames instead of radio ones.
    bridge: Option<fabric::Replay>,
    /// Things a caller should know about how this session was set up.
    notes: Vec<String>,
}

impl Session {
    pub fn new(cfg: Config) -> Result<Self> {
        // A fabric config's MeshCore forwarding is the *bridge's* decision
        // (`[bridge] mc_shift`). `[mc_relay]` is the single-radio forwarder, and
        // its slot indices mean something else once slots are spread over
        // radios, so replaying both would print decisions about the wrong air.
        let mut cfg = cfg;
        let mut notes = Vec::new();
        let bridged = cfg.is_fabric() && cfg.bridge.enabled;
        if bridged && (cfg.mc_relay.relay_enabled() || cfg.any_mc_slot_relaying()) {
            cfg.mc_relay.enabled = Some(false);
            // A slot that opted in with `relay = true` overrides the table, so
            // silencing the table alone would leave the single-radio forwarder
            // deciding the bridge's air; the opt-in leaves too.
            if cfg.slot.protocol == "meshcore" {
                cfg.slot.relay = None;
            }
            for s in &mut cfg.slots {
                if s.protocol == "meshcore" {
                    s.relay = None;
                }
            }
            notes.push(format!(
                "note: [[radios]] config — MeshCore crossing is decided by \
                 [bridge] mc_shift = {}; [mc_relay] (single-radio) was switched \
                 off for this replay",
                cfg.bridge.mc_shift
            ));
        }
        let bridge = bridged.then(|| fabric::Replay::new(&cfg));
        if let Some(br) = &bridge {
            notes.push(format!(
                "note: fabric bridge deciding, egress {} (channel gate {}: {})",
                br.describe(),
                if cfg.bridge.mt_require_channel {
                    "on"
                } else {
                    "off"
                },
                if cfg.bridge.mt_require_channel {
                    "an egress must be armed with the heard channel"
                } else {
                    "any Meshtastic egress may carry the copy"
                }
            ));
        }
        // The same RX keyring the scan loop builds, so a capture is graded the
        // way the air would be: `[channel]`, plus firmware's published default
        // key unless `[relay] default_channel = false`.
        let keys = cfg.mt_keyring()?;
        let mc_chans = engine::mc_channels(&cfg)?;
        let mut run = engine::Run::new(&cfg);
        // `[mc_relay] path_hash = "auto"` resolves to our identity's public-key
        // prefix. The live loop has the advertiser in hand; a replay has no
        // radio and must not *create* a key (a live-run side effect), so only an
        // existing identity file can supply the hash — no file leaves the
        // forwarder refusing exactly as it would on air.
        if cfg.any_mc_slot_relaying() && cfg.mc_relay.path_hash_is_auto() {
            if let Some(h) = identity_path_hash(&cfg) {
                run.set_own_path_hash(h);
            }
        }
        let sink = Shared::new("replay", Vec::new());
        // The harness prints the captured lines itself (to `out`).
        sink.set_quiet(true);
        Ok(Self {
            keys,
            mc_chans,
            sink,
            run,
            cfg,
            monitor: true,
            bridge,
            notes,
        })
    }

    fn slot_index(&self, name: &str) -> Result<usize> {
        self.cfg
            .scan_plan()
            .iter()
            .position(|s| s.name == name)
            .with_context(|| format!("no slot named {name:?} in this config"))
    }

    /// Feed one frame through the engine's RX path and return the lines it
    /// produced (the same lines the live loop prints). The slot decides the
    /// airframe, so a script that labels a frame wrongly is an error.
    pub fn inject(&mut self, slot: usize, protocol: &str, frame: &[u8]) -> Vec<String> {
        let want = match protocol {
            "mt" => "meshtastic",
            "mc" => "meshcore",
            other => panic!("inject: unknown airframe {other:?}"),
        };
        let slot_def = &self.cfg.scan_plan()[slot];
        assert_eq!(
            slot_def.protocol, want,
            "slot {:?} is {}, not {want}",
            slot_def.name, slot_def.protocol
        );
        let before = self.sink.event_count();
        engine::handle_rx(
            engine::RxEv {
                // Offline replay has no radio and schedules nothing: a nodeinfo
                // reply is a TX decision, so replay never has one to make.
                ni: None,
                cfg: &self.cfg,
                monitor: self.monitor,
                keys: &self.keys,
                mc_chans: &self.mc_chans,
                sink: Some(&self.sink),
                slot,
                frame,
                // No radio, so no measurement: replay grades frames from a
                // capture, and an invented -60 dBm would be a claim about air
                // that the capture cannot support.
                rssi: None,
                snr4: None,
            },
            &mut self.run,
        );
        // Same order as the live loop: decide about the frame locally, then ask
        // the bridge about the other radios. Dry always — a replay has no radio
        // to shift onto, so the decision is the whole product.
        if let Some(br) = self.bridge.as_mut() {
            let mut lines = Vec::new();
            br.heard(&self.cfg, slot, frame, &mut |l| lines.push(l.to_string()));
            for l in lines {
                self.sink.push_tx("bridge", &l);
            }
        }
        let n = (self.sink.event_count() - before) as usize;
        self.sink
            .log_tail(n)
            .iter()
            .map(|e| e.line.clone())
            .collect()
    }

    /// Set-up caveats worth printing (fabric configs, mostly).
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The bridge's tally, for a fabric replay.
    pub fn bridge_summary(&self) -> Option<String> {
        self.bridge.as_ref().map(|b| b.summary())
    }

    /// Relay items the engine queued (run/relay mode), oldest first.
    pub fn queued(&self) -> usize {
        self.run.queue.len()
    }

    /// The bytes of every queued TX item, oldest first — what would go out on
    /// air. Lets a fixture assert on the frame we *transmit*, not just the one
    /// we heard (a repeater's copy differs from what it heard).
    #[cfg(test)]
    pub fn queued_frames(&self) -> Vec<Vec<u8>> {
        self.run.queue.iter().map(|i| i.frame.clone()).collect()
    }

    pub fn neighbour_rows(&self) -> Vec<crate::neighbours::Neighbour> {
        self.run.neighbours.snapshot()
    }

    pub fn stats(&self) -> &engine::Stats {
        &self.run.stats
    }

    /// The snoop rows this session has produced, newest last. The decode path
    /// decides what a row says about a channel, and the printed line is not
    /// enough to assert it: `channel`, `decoded` and `tried_default` are the
    /// fields the WebUI renders, and a frame that decrypted with firmware's
    /// published key must be labelled as that rather than as the operator's own
    /// channel. Test-only: nothing outside this module reads the replay's ring.
    #[cfg(test)]
    pub fn snoop(&self, n: usize) -> Vec<crate::server::SnoopEntry> {
        let f = crate::server::SnoopFilter {
            since: None,
            n,
            ..Default::default()
        };
        let (rows, _, _) = self.sink.snoop_rows(&f);
        rows
    }
}

/// The hash `[mc_relay] path_hash = "auto"` should stamp, read from an
/// *existing* identity file and never created here: a replay is a read-only
/// exercise, and an identity is a private key.
fn identity_path_hash(cfg: &Config) -> Option<[u8; 3]> {
    let path = cfg.mc_advertise.key_path(cfg.state.path.as_deref());
    let text = std::fs::read_to_string(path).ok()?;
    let seed = rustmesh_meshcore::identity::parse_seed_text(&text)?;
    Some(rustmesh_meshcore::identity::Keys::from_seed(seed).path_hash())
}

/// Outcome of a replay run.
#[derive(Debug, Default)]
pub struct Report {
    pub passed: usize,
    pub failed: usize,
    pub injected: usize,
}

/// Run a hex-line replay script, writing `[PASS]`/`[FAIL]` per expectation
/// to `out` (the CLI passes stdout; tests pass a sink they can assert on).
pub fn run(
    path: &Path,
    cfg: Config,
    relay_mode: bool,
    out: &mut dyn std::io::Write,
) -> Result<Report> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut s = Session::new(cfg)?;
    s.monitor = !relay_mode;
    for n in s.notes() {
        writeln!(out, "{n}")?;
    }
    let mut slot = 0usize;
    let mut rep = Report::default();
    let mut want: Vec<(String, bool)> = Vec::new();

    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (verb, arg) = match line.find([' ', '\t', '=']) {
            Some(i) => (
                line[..i].trim(),
                line[i + 1..].trim().trim_start_matches('=').trim(),
            ),
            None => (line, ""),
        };
        match verb {
            "slot" => slot = s.slot_index(arg.trim_matches('"'))?,
            "mode" => {
                s.monitor = match arg.trim_matches('"') {
                    "monitor" => true,
                    "relay" => false,
                    other => {
                        anyhow::bail!("{}:{}: unknown mode {other:?}", path.display(), lineno + 1)
                    }
                }
            }
            "expect" => want.push((arg.to_string(), true)),
            "expect-not" => want.push((arg.to_string(), false)),
            p @ ("mt" | "mc") => {
                let frame = decode_hex(arg)
                    .with_context(|| format!("{}:{}: bad hex", path.display(), lineno + 1))?;
                rep.injected += 1;
                let lines = s.inject(slot, p, &frame);
                for l in &lines {
                    writeln!(out, "{l}")?;
                }
                for (needle, should) in std::mem::take(&mut want) {
                    let hit = lines.iter().any(|l| l.contains(&needle));
                    let ok = hit == should;
                    if ok {
                        rep.passed += 1;
                    } else {
                        rep.failed += 1;
                    }
                    writeln!(
                        out,
                        "[{}] {needle:?} {} frame {p} #{}",
                        if ok { "PASS" } else { "FAIL" },
                        if should { "expected in" } else { "absent from" },
                        rep.injected,
                    )?;
                }
            }
            other => anyhow::bail!(
                "{}:{}: unknown directive {other:?} (slot|mode|expect|expect-not|mt|mc)",
                path.display(),
                lineno + 1
            ),
        }
    }
    if !want.is_empty() {
        writeln!(out, "{} expectation(s) had no frame", want.len())?;
        rep.failed += want.len();
    }
    if let Some(sum) = s.bridge_summary() {
        writeln!(out, "{sum}")?;
    }
    writeln!(
        out,
        // `queued`, not `relayed`, is the relay verdict count here: a replay has
        // no radio to drain the queue with, so `relayed` is structurally 0 and
        // reading it as "the relay path is dead" is the obvious wrong turn.
        "injected={} relay_queued={} mc_fwd={} mc_fwd_drop={} nodes={}",
        rep.injected,
        s.queued(),
        s.stats().mc_fwd,
        s.stats().mc_fwd_drop,
        s.neighbour_rows().len(),
    )?;
    Ok(rep)
}

pub(crate) fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Write a replay script exercising both airframes against `cfg`'s channels
/// (`gen-frames`): frames are built with the real codecs, so the file is a
/// byte-exact regression fixture.
pub fn gen(cfg: &Config, out: &Path) -> Result<()> {
    use rustmesh_meshcore::channel::build_group_txt;
    use rustmesh_meshcore::{build_flood_frame, PT_ADVERT, PT_GRP_TXT};
    use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
    use rustmesh_meshtastic::RadioHeader;

    let mut text = String::from(
        "# rustrepeater air-frame regression script (generated by `gen-frames`).\n\
         # Frames are real codec output; expectations are engine output lines.\n\
         # Regenerate with: cargo run -q -p rr-daemon -- gen-frames <config> <out>\n\
         mode = relay\n",
    );

    // --- Meshtastic: relayable frame, then its own echo (dedup), then a
    // --- frame from ourselves (must not be relayed).
    let (name, psk) = match &cfg.channel {
        Some(c) => (c.name.clone(), c.psk()?),
        None => ("test".to_string(), vec![0x2Au8; 16]),
    };
    let hash = channel_hash(name.as_bytes(), &psk);
    let mt_frame = |from: u32, id: u32, hop: u8, msg: &str| -> Vec<u8> {
        let plain = data_packet(1, msg.as_bytes());
        let payload = encrypt_channel(&psk, from, id, &plain);
        let h = RadioHeader {
            to: rustmesh_meshtastic::BROADCAST,
            from,
            id,
            hop_limit: hop,
            hop_start: 3,
            channel_hash: hash,
            next_hop: 0,
            relay_node: from as u8,
            want_ack: false,
            via_mqtt: false,
        };
        let mut f = h.encode().to_vec();
        f.extend_from_slice(&payload);
        f
    };
    let relayable = mt_frame(0x1122_3344, 0xAABB_CCDD, 3, "replay me");
    text.push_str(&format!(
        "\n# MT: heard once -> decrypt + queue a relay\nexpect dec portnum=1\n\
         expect relay queued\nmt {}\n\
         # MT: same (from,id) again -> seen-cache says dup, nothing queued\n\
         expect dup\nexpect-not relay queued\nmt {}\n\
         # MT: hop_limit 0 -> not ours to forward\nexpect-not relay queued\nmt {}\n",
        hex(&relayable),
        hex(&relayable),
        hex(&mt_frame(0x1122_3344, 0x0A0B_0C0D, 0, "last hop")),
    ));

    // --- MeshCore: group text on the first configured channel, its echo,
    // --- then an advert (neighbour table) and a path we are part of.
    let secret = match cfg.mc_channels.first() {
        Some(c) => c.secret()?,
        None => vec![0x55u8; 16],
    };
    let grp = build_group_txt(&secret, "alice", "hello mc", 1_700_000_000);
    let grp_frame = build_flood_frame(PT_GRP_TXT, &grp);
    // A real advert: identity first (pubkey | timestamp | signature), the
    // flags/coords/name blob last. The pubkey prefix is the node id.
    let mut adv_pubkey = [0u8; 32];
    adv_pubkey[0] = 0xDD;
    adv_pubkey[1] = 0x51;
    adv_pubkey[2] = 0xED;
    let mut adv = vec![0x91u8]; // flags: type chat + latlon (0x10) + name (0x80)
    adv.extend_from_slice(&37_123_456i32.to_le_bytes());
    adv.extend_from_slice(&(-122_123_456i32).to_le_bytes());
    adv.extend_from_slice(b"replay-rep");
    let adv_frame = build_flood_frame(
        PT_ADVERT,
        &rustmesh_meshcore::relay::build_advert(adv_pubkey, 1_700_000_000, &adv),
    );

    // MC frames must arrive on a meshcore slot; the fixture config has one.
    let mc_names: Vec<String> = cfg
        .scan_plan()
        .iter()
        .filter(|s| s.protocol == "meshcore")
        .map(|s| s.name.clone())
        .collect();
    let mc_slot = mc_names
        .first()
        .cloned()
        .context("gen-frames: config needs a meshcore slot")?;
    // Same rule the scan loop applies (`Config::mc_egress_slots`): other MC
    // slots, plus the ingress one itself when `[mc_relay] same_slot` is on —
    // which is the only shape a one-radio MeshCore repeater has.
    let forwards = cfg.any_mc_slot_relaying()
        && (!mc_names.is_empty() && (mc_names.len() > 1 || cfg.mc_relay.same_slot));
    let fwd = if forwards {
        // hops=1 is the stamp: a repeater's copy carries our path hash, so the
        // count goes up by one (Mesh::routeRecvPacket).
        "expect mc fwd\nexpect hops=1\n"
    } else {
        ""
    };
    let adv_fwd = if forwards && !cfg.mc_relay.adverts {
        "expect fwd skip\n"
    } else {
        ""
    };
    text.push_str(&format!("\nslot = {mc_slot}\n"));
    text.push_str(&format!(
        "\n# MC: group text decrypts with the armed channel{maybe_fwd}\nexpect dec\n\
         expect mac=ok\n{fwd}mc {}\n\
         # MC: identical frame again -> packet-hash seen-ring suppresses it\n\
         expect dup\nmc {}\n\
         # MC: advert -> neighbour table (node id = public-key prefix; name and\n\
         # position come from the app_data tail, after the 64-byte signature)\n\
         expect adv chat\nexpect replay-rep\nexpect dd51ed\n{adv_fwd}mc {}\n",
        hex(&grp_frame),
        hex(&grp_frame),
        hex(&adv_frame),
        maybe_fwd = if forwards {
            if cfg.mc_relay.same_slot {
                " (and forwards back out the slot it came in on)"
            } else {
                " (and forwards to the other MC port)"
            }
        } else {
            ""
        },
    ));

    std::fs::write(out, text).with_context(|| format!("writing {}", out.display()))?;
    println!("gen: wrote {}", out.display());
    Ok(())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Summary line for the CLI.
pub fn summary(rep: &Report) -> String {
    format!(
        "{} injected, {} passed, {} failed",
        rep.injected, rep.passed, rep.failed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        cfg_with("client")
    }

    /// The same config with the device role pinned — the role-model tests
    /// need a role the replay can see. The delay must NOT be pinned either:
    /// it is what the role model derives.
    fn cfg_with(role: &str) -> Config {
        toml::from_str(&format!(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[[slots]]
name = "mc"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 11
cr = 5
[channel]
name = "ut"
psk_b64 = "KioqKioqKioqKioqKioqKg=="
[[mc_channels]]
name = "ut"
secret_b64 = "VVVVVVVVVVVVVVVVVVVVVQ=="
[relay]
role = "{role}"
seen_ttl_s = 600
"#
        ))
        .unwrap()
    }

    /// A two-radio config for the replay harness. `backend = "sim"` because a
    /// replay never opens a transport anyway — what matters is that the config
    /// *is* a fabric, so the bridge has an egress table to consult.
    fn fabric_cfg() -> Config {
        toml::from_str(
            r#"
[device]
node_id = "0x0B0B0B0B"
[radio]
backend = "sim"
name = "a"
[radio.sim]
medium = "replay"
node = 0

[[radios]]
name = "b"
backend = "sim"
[radios.sim]
medium = "replay"
node = 1

[slot]
name = "a-air"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
radio = "a"

[[slots]]
name = "b-air"
protocol = "meshtastic"
freq_hz = 908425000
bw_khz = 250
sf = 11
cr = 5
radio = "b"

[channel]
name = "ut"
psk_b64 = "KioqKioqKioqKioqKioqKg=="

[bridge]
enabled = true
mt_shift = true
"#,
        )
        .unwrap()
    }

    #[test]
    fn a_fabric_replay_asks_the_bridge_too() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let payload = encrypt_channel(&psk, 0x1122_3344, 7, &data_packet(1, b"hi"));
        let h = RadioHeader {
            to: BROADCAST,
            from: 0x1122_3344,
            id: 7,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: hash,
            next_hop: 0,
            relay_node: 0x44,
            want_ack: false,
            via_mqtt: false,
        };
        let mut frame = h.encode().to_vec();
        frame.extend_from_slice(&payload);

        let mut s = Session::new(fabric_cfg()).unwrap();
        s.monitor = false;
        // Flat slot 0 is radio "a"'s air; the only egress is radio "b"'s slot 0.
        let lines = s.inject(0, "mt", &frame);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("bridge would shift a:0 -> b:0 hop=Some(2)")),
            "the bridge never decided: {lines:#?}"
        );
        assert!(
            s.notes().iter().any(|n| n.contains("egress b:b-air")),
            "a fabric replay must say what it decides about: {:?}",
            s.notes()
        );

        // Second sighting of the same packet: the ledger already granted it, so
        // the bridge stays off the air — the same answer the live fabric gives.
        let again = s.inject(0, "mt", &frame);
        assert!(
            !again.iter().any(|l| l.contains("would shift")),
            "the ledger must not grant a packet twice: {again:#?}"
        );
        assert!(
            s.bridge_summary()
                .is_some_and(|t| t.contains("2 frame(s) offered, 1 shift(s) granted")),
            "{:?}",
            s.bridge_summary()
        );
    }

    /// The same fabric with two MeshCore slots on different frequencies and
    /// `mc_shift = true` — the shape from `fabric::tests`' `SIM_MC`, driven
    /// through the replay harness instead of the live engine. What it pins is
    /// the split of responsibility: `[mc_relay]` (single-radio) is silenced for
    /// a bridged replay, so the only MeshCore decision printed is the bridge's.
    fn mc_fabric_cfg(mc_shift: bool) -> Config {
        toml::from_str(&format!(
            r#"
[device]
node_id = "0x0B0B0B0B"
[radio]
backend = "sim"
name = "up"
[radio.sim]
medium = "replay-mc"
node = 0

[[radios]]
name = "down"
backend = "sim"
[radios.sim]
medium = "replay-mc"
node = 1

[slot]
name = "mc-up"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
radio = "up"

[[slots]]
name = "mc-down"
protocol = "meshcore"
freq_hz = 918000000
bw_khz = 62
sf = 7
cr = 5
radio = "down"

[[mc_channels]]
name = "ut"
secret_b64 = "VVVVVVVVVVVVVVVVVVVVVQ=="

[mc_relay]
enabled = true
path_hash = "0xa7"

[bridge]
enabled = true
mc_shift = {mc_shift}
"#
        ))
        .expect("parses")
    }

    #[test]
    fn a_fabric_replay_leaves_meshcore_forwarding_to_the_bridge() {
        use rustmesh_meshcore::{build_flood_frame, channel::build_group_txt, PT_GRP_TXT};
        let secret: Vec<u8> = vec![b'U'; 16];
        let frame = build_flood_frame(
            PT_GRP_TXT,
            &build_group_txt(&secret, "alice", "cross radio", 1_700_000_000),
        );

        let mut s = Session::new(mc_fabric_cfg(true)).unwrap();
        s.monitor = false;
        assert!(
            s.notes().iter().any(|n| n.contains("mc_shift = true")),
            "the config split must be said out loud: {:?}",
            s.notes()
        );
        let lines = s.inject(0, "mc", &frame);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("bridge would shift up:0 -> down:0 hop=None")),
            "the bridge never decided: {lines:#?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("mc fwd")),
            "[mc_relay] is the single-radio forwarder; a bridged replay must \
             not also report its (differently-indexed) decision: {lines:#?}"
        );

        // With the switch off, the same frame earns no crossing at all — and
        // the harness still shows it was heard.
        let mut off = Session::new(mc_fabric_cfg(false)).unwrap();
        off.monitor = false;
        let lines = off.inject(0, "mc", &frame);
        assert!(
            lines.iter().any(|l| l.contains("mc GRP_TXT")),
            "heard-but-not-forwarded still prints: {lines:#?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("shift")),
            "mc_shift = false must grant nothing: {lines:#?}"
        );
    }

    /// One Meshtastic slot, nothing armed but what the test adds — the shape
    /// these decode tests need, because every question here is about *which key*
    /// opened a frame, not about relaying. `extra` is appended after the
    /// `[relay]` table, so it may be more `[relay]` keys or a new table.
    fn cfg_mt(extra: &str) -> Config {
        toml::from_str(&format!(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
[relay]
seen_ttl_s = 600
{extra}
"#
        ))
        .expect("parses")
    }

    /// A broadcast frame as a peer sends it: header stamped with the hash of
    /// (`name`, `psk`), payload encrypted with `psk`.
    fn mt_frame(psk: &[u8], name: &[u8], msg: &str) -> Vec<u8> {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let payload = encrypt_channel(psk, 0xC7E9_E1AF, 0x51, &data_packet(1, msg.as_bytes()));
        let h = RadioHeader {
            to: BROADCAST,
            from: 0xC7E9_E1AF,
            id: 0x51,
            hop_limit: 3,
            hop_start: 3,
            channel_hash: channel_hash(name, psk),
            next_hop: 0,
            relay_node: 0x44,
            want_ack: false,
            via_mqtt: false,
        };
        let mut f = h.encode().to_vec();
        f.extend_from_slice(&payload);
        f
    }

    /// The feature the operator asked for: **the public channel decodes with no
    /// configuration**. `ch=08` is firmware's published PSK #1 under the name
    /// `LongFast`, and the name never travels on air, so the hash alone would
    /// otherwise be unreadable to us. Verified against live air (every frame this
    /// bench hears is `ch=08`, and all of them open with #1), then pinned here.
    #[test]
    fn the_published_default_key_reads_a_channel_we_could_not_predict() {
        use rustmesh_meshtastic::crypto::DEFAULTPSK;
        let mut s = Session::new(cfg_mt("")).unwrap();
        let frame = mt_frame(&DEFAULTPSK, b"LongFast", "public air");
        let lines = s.inject(0, "mt", &frame);
        assert!(
            lines.iter().any(|l| l.contains("dec portnum=1")),
            "{lines:#?}"
        );
        let rows = s.snoop(10);
        let row = rows.last().expect("the frame is in the snoop ring");
        assert!(row.decoded);
        // `0x08` is PSK #1 with the name `LongFast`, so the hash names the
        // channel even though the name never travelled. Labelling it with the
        // key row's `default #1` label would make the MQTT uplink answer a
        // channel no Meshtastic client subscribes to (`0x08`), which is how the
        // meshmonitor view ended up showing our gateway's hear as a different channel.
        assert_eq!(row.channel.as_deref(), Some("LongFast"));
        assert_eq!(
            row.channel_hash,
            Some(0x08),
            "the hash this bench actually hears"
        );
        assert!(
            !row.tried_default,
            "it opened, so there is nothing to say about it"
        );
    }

    /// The other half of the rule: an **unnamed** default channel hashes to
    /// `0x02`, which no preset channel claims, so the row keeps the key label
    /// and the uplink honestly falls back to `0x02`. This is graded beside the
    /// `LongFast` case so a future "name every hash" change cannot silently
    /// invent a channel for a frame whose name it cannot know.
    #[test]
    fn an_unnamed_default_channel_keeps_the_key_label() {
        use rustmesh_meshtastic::crypto::DEFAULTPSK;
        let mut s = Session::new(cfg_mt("")).unwrap();
        let frame = mt_frame(&DEFAULTPSK, b"", "unnamed default");
        let lines = s.inject(0, "mt", &frame);
        assert!(
            lines.iter().any(|l| l.contains("dec portnum=1")),
            "{lines:#?}"
        );
        let rows = s.snoop(10);
        let row = rows.last().expect("a snoop row");
        assert_eq!(row.channel.as_deref(), Some("default #1"));
        assert_eq!(row.channel_hash, Some(0x02));
    }

    /// The other half of that decision, and the one that keeps a secret a secret:
    /// a key the **operator typed** is never tried against a hash it does not
    /// produce. A channel name is not on air, so trying every key against every
    /// frame would turn the operator's PSK into an oracle for strangers' traffic
    /// — and cost CPU on every frame — for no information they can act on.
    #[test]
    fn an_operators_own_key_is_never_tried_against_a_strangers_hash() {
        let psk = [0x2Au8; 16];
        // The frame *is* encrypted with that key, on a hash the key does not
        // produce for its configured name — exactly what a fast-path-miss looks
        // like for a private key.
        let mut s = Session::new(cfg_mt(
            "[channel]\nname = \"dmb\"\npsk_b64 = \"KioqKioqKioqKioqKioqKg==\"\n",
        ))
        .unwrap();
        let frame = {
            use rustmesh_meshtastic::crypto::{data_packet, encrypt_channel};
            use rustmesh_meshtastic::{RadioHeader, BROADCAST};
            let payload = encrypt_channel(&psk, 0xC7E9_E1AF, 0x52, &data_packet(1, b"private"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0xC7E9_E1AF,
                id: 0x52,
                hop_limit: 3,
                hop_start: 3,
                // Not `channel_hash(b"dmb", psk)`: a different channel, same key.
                channel_hash: 0x99,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        let lines = s.inject(0, "mt", &frame);
        assert!(
            !lines.iter().any(|l| l.contains("dec ")),
            "a private key must not be spent guessing: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert!(!row.decoded);
        assert!(
            row.tried_default,
            "the published key WAS tried, and the row has to say so: {row:?}"
        );
    }

    /// `[relay] default_channel = false` is the whole opt-out: the same frame
    /// that decoded a moment ago is now opaque, and the row does **not** claim
    /// the default key was tried, because it was not. (`extra` lands inside the
    /// still-open `[relay]` table, which is why this reads as a bare key.)
    #[test]
    fn default_channel_off_stops_the_published_key_being_tried() {
        use rustmesh_meshtastic::crypto::DEFAULTPSK;
        let mut s = Session::new(cfg_mt("default_channel = false\n")).unwrap();
        let lines = s.inject(0, "mt", &mt_frame(&DEFAULTPSK, b"LongFast", "public air"));
        assert!(
            !lines.iter().any(|l| l.contains("dec ")),
            "the switch must actually close it: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert!(!row.decoded);
        assert!(!row.tried_default, "nothing was tried: {row:?}");
    }

    /// When the operator's `[channel]` *is* PSK #1, the frame is labelled with
    /// **their** name. The built-in row is suppressed rather than shadowing it,
    /// because `default #1` would be a vaguer answer about a frame we can name.
    #[test]
    fn a_configured_default_key_names_the_frames_it_opens() {
        use rustmesh_meshtastic::crypto::DEFAULTPSK;
        let mut s =
            Session::new(cfg_mt("[channel]\nname = \"public\"\npsk_b64 = \"AQ==\"\n")).unwrap();
        let lines = s.inject(
            0,
            "mt",
            &mt_frame(&DEFAULTPSK, b"public", "named by the file"),
        );
        assert!(
            lines.iter().any(|l| l.contains("dec portnum=1")),
            "{lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert_eq!(row.channel.as_deref(), Some("public"));
        assert!(row.decoded);
    }

    /// One MeshCore slot, nothing armed but what the test adds. The pair with
    /// [`cfg_mt`] exists because the two airframes answer "which key opened this"
    /// differently: a MeshCore group payload carries its channel hash as its own
    /// first byte, so a key answers exactly one byte.
    fn cfg_mc(extra: &str) -> Config {
        toml::from_str(&format!(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[relay]
seen_ttl_s = 600
{extra}
"#
        ))
        .expect("parses")
    }

    /// A group text as a peer puts it on air: payload prefixed with the hash the
    /// secret derives to, then the MAC, then the ciphertext — and the flood
    /// header on the front, because that is what the scan loop parses.
    fn mc_frame(secret: &[u8], sender: &str, text: &str) -> Vec<u8> {
        use rustmesh_meshcore::{build_flood_frame, channel::build_group_txt, PT_GRP_TXT};
        build_flood_frame(
            PT_GRP_TXT,
            &build_group_txt(secret, sender, text, 1_700_000_000),
        )
    }

    /// The MeshCore half of the feature: **the built-in group channel decodes
    /// with no configuration**. Its secret is printed by MeshCore's own docs, and
    /// unlike Meshtastic's default it needs no fallback in the decode path — the
    /// payload names its own hash byte and the armed-channel loop already selects
    /// on it, so this row is purely additive.
    #[test]
    fn the_meshcore_public_group_channel_decodes_with_no_config() {
        use rustmesh_meshcore::channel::{PUBLIC_CHANNEL_NAME, PUBLIC_SECRET};
        let mut s = Session::new(cfg_mc("")).unwrap();
        let lines = s.inject(0, "mc", &mc_frame(&PUBLIC_SECRET, "alice", "public mesh"));
        assert!(
            lines.iter().any(|l| l.contains("dec [Public]")),
            "the built-in channel did not open: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert!(row.decoded, "{row:?}");
        assert_eq!(row.channel.as_deref(), Some(PUBLIC_CHANNEL_NAME));
        assert!(
            row.tried_default,
            "the row that opened it is the built-in one: {row:?}"
        );
    }

    /// An operator who has written this key into `[[mc_channels]]` themselves has
    /// named it, and their name beats `Public` — the same suppression the
    /// Meshtastic half does, and the same reason: one key, one label.
    #[test]
    fn a_configured_meshcore_public_row_names_the_frames_it_opens() {
        use rustmesh_meshcore::channel::PUBLIC_SECRET;
        let mut s = Session::new(cfg_mc(
            "[[mc_channels]]\nname = \"public\"\nsecret_b64 = \"izOH6cXN6mrJ5e26oRXNcg==\"\n",
        ))
        .unwrap();
        let lines = s.inject(0, "mc", &mc_frame(&PUBLIC_SECRET, "bob", "mine"));
        assert!(
            lines.iter().any(|l| l.contains("dec [public]")),
            "the operator's row did not win: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert_eq!(row.channel.as_deref(), Some("public"));
        assert!(
            !row.tried_default,
            "a row from the file opened it, not the built-in one: {row:?}"
        );
    }

    /// A `#hashtag` row needs no key in the file, because MeshCore derives the
    /// key from the name and publishes the derivation. This is the case where
    /// `secret_b64` being optional earns its keep: the operator types a name.
    #[test]
    fn a_hashtag_channel_decodes_from_its_name_alone() {
        use rustmesh_meshcore::channel::hashtag_secret;
        let mut s = Session::new(cfg_mc("[[mc_channels]]\nname = \"#lab\"\n")).unwrap();
        let lines = s.inject(
            0,
            "mc",
            &mc_frame(&hashtag_secret("#lab"), "carol", "derived not secret"),
        );
        assert!(
            lines.iter().any(|l| l.contains("dec [#lab]")),
            "the derived key did not open: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert!(row.decoded);
        assert_eq!(row.channel.as_deref(), Some("#lab"));
        assert!(
            !row.tried_default,
            "a derived key is not the published default: {row:?}"
        );
    }

    /// One flag, both airframes: `default_channel = false` closes MeshCore's
    /// built-in group channel too, and the row stops claiming a key was tried.
    #[test]
    fn default_channel_off_stops_the_meshcore_public_key_too() {
        use rustmesh_meshcore::channel::PUBLIC_SECRET;
        let mut s = Session::new(cfg_mc("default_channel = false\n")).unwrap();
        let lines = s.inject(0, "mc", &mc_frame(&PUBLIC_SECRET, "dave", "opaque"));
        assert!(
            !lines.iter().any(|l| l.contains("dec ")),
            "the switch must close this airframe as well: {lines:#?}"
        );
        let row = s.snoop(10).last().cloned().expect("a snoop row");
        assert!(!row.decoded);
        assert!(!row.tried_default, "nothing was armed: {row:?}");
    }

    #[test]
    fn mt_relay_then_dup_then_hop_zero() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let frame = |id: u32, hop: u8| {
            let payload = encrypt_channel(&psk, 0x1122_3344, id, &data_packet(1, b"hi"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0x1122_3344,
                id,
                hop_limit: hop,
                hop_start: 3,
                channel_hash: hash,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        let mut s = Session::new(cfg()).unwrap();
        s.monitor = false;
        let lines = s.inject(0, "mt", &frame(1, 3));
        assert!(
            lines.iter().any(|l| l.contains("dec portnum=1")),
            "{lines:?}"
        );
        assert_eq!(s.queued(), 1, "relay queued");
        assert_eq!(s.run.counts[0].tx_ms, 0, "airtime charged at TX");
        // The same packet a second time, in the shape a dupe actually arrives
        // in on air: a **relayed** copy, so `hop_limit` is below `hop_start`.
        // (`hop_limit == hop_start` would be the originator's own retransmit,
        // which is a different firmware branch — see
        // `originator_retransmit_relaunches_a_lost_relay`.) Dedup hits, and the
        // default client role cancels the pending relay, because another node
        // already rebroadcast the packet and we must not put it on the air a
        // second time.
        let lines = s.inject(0, "mt", &frame(1, 2));
        assert!(lines.iter().any(|l| l.contains("dup")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("relay cancelled")),
            "the client role must cancel a pending relay on a dupe: {lines:?}"
        );
        assert_eq!(s.queued(), 0, "the cancel must have removed the relay");
        // hop_limit 0: nothing to forward — and the relay was already cancelled
        // by the dupe above, so the queue stays empty.
        s.inject(0, "mt", &frame(2, 0));
        assert_eq!(s.queued(), 0);
        assert_eq!(s.stats().skipped, 1);
        // Only the relayed frame reaches the seen-cache: the repeat is a dedup
        // hit on the same (from, id), and a Skip verdict is never recorded.
        assert_eq!(s.run.seen.len(), 1);
    }

    #[test]
    fn router_dupe_keeps_the_pending_relay() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let frame = |id: u32, hop: u8| {
            let payload = encrypt_channel(&psk, 0x1122_3344, id, &data_packet(1, b"hi"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0x1122_3344,
                id,
                hop_limit: hop,
                hop_start: 3,
                channel_hash: hash,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        let mut s = Session::new(cfg_with("router")).unwrap();
        s.monitor = false;
        let lines = s.inject(0, "mt", &frame(1, 3));
        assert!(
            lines.iter().any(|l| l.contains("relay queued")),
            "{lines:?}"
        );
        assert_eq!(s.queued(), 1);
        // A relayed dupe copy (`hop_limit` < `hop_start`): the router never
        // cancels — it always rebroadcasts.
        let lines = s.inject(0, "mt", &frame(1, 2));
        assert!(lines.iter().any(|l| l.contains("dup")), "{lines:?}");
        assert!(
            !lines.iter().any(|l| l.contains("relay cancelled")),
            "the router must never cancel a pending relay: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("moved to late window")),
            "the router must never retarget a pending relay: {lines:?}"
        );
        assert_eq!(s.queued(), 1, "the router keeps the pending relay");
    }

    #[test]
    fn router_late_dupe_moves_the_relay_to_the_late_window() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        use std::time::Duration;
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let frame = |id: u32, hop: u8| {
            let payload = encrypt_channel(&psk, 0x1122_3344, id, &data_packet(1, b"hi"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0x1122_3344,
                id,
                hop_limit: hop,
                hop_start: 3,
                channel_hash: hash,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        let mut s = Session::new(cfg_with("router_late")).unwrap();
        s.monitor = false;
        s.inject(0, "mt", &frame(1, 3));
        assert_eq!(s.queued(), 1);
        let before = std::time::Instant::now();
        // A relayed dupe copy, not an originator retransmit (see
        // `mt_relay_then_dup_then_hop_zero`).
        let lines = s.inject(0, "mt", &frame(1, 2));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("relay moved to late window")),
            "{lines:?}"
        );
        assert_eq!(s.queued(), 1, "the late-router keeps the relay");
        let item = s.run.queue.iter().next().unwrap();
        // No measured SNR at replay: the clamp lands at the same window the
        // unweighted path caps at ((2*CW_MAX) + 2^CW_MIN) * slot = 24 slots,
        // ~1.07 s at SF11/250. Assert well under that but far above the
        // pinned-style delay — the point is the relay left its early window.
        let moved = item.not_before - before;
        assert!(
            moved >= Duration::from_millis(500),
            "the relay must move out of its early window: {moved:?}"
        );
    }

    /// Gap 9 — an originator retransmit whose relay is **no longer in the TX
    /// queue** must be put on air again. Firmware reads the sender's retry as
    /// evidence that the air never got the packet, and relays it
    /// (`fw:src/mesh/FloodingRouter.cpp:44-58`); a repeater that treats the
    /// retransmit as a plain dupe is how a client-role node lets an originator
    /// burn every one of its `NUM_RELIABLE_RETX` attempts and report
    /// `MAX_RETRANSMIT` while a repeater sat silent two hops away.
    #[test]
    fn originator_retransmit_relaunches_a_lost_relay() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let frame = |hop_limit: u8, hop_start: u8| {
            let payload = encrypt_channel(&psk, 0x1122_3344, 7, &data_packet(1, b"hi"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0x1122_3344,
                id: 7,
                hop_limit,
                hop_start,
                channel_hash: hash,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        let mut s = Session::new(cfg()).unwrap();
        s.monitor = false;
        // The original: queued, and recorded in the seen cache.
        s.inject(0, "mt", &frame(3, 3));
        assert_eq!(s.queued(), 1, "the fresh packet queued a relay");
        // A relayed copy takes the pending relay away — the client role's dupe
        // answer. This is what puts us in the state the retransmit finds: seen,
        // and nothing in the TX queue.
        s.inject(0, "mt", &frame(2, 3));
        assert_eq!(s.queued(), 0, "the dupe cancelled the relay");
        // The sender retries: `hop_start == hop_limit > 0`, same (from, id). A
        // dedup hit that must still reach the air.
        let lines = s.inject(0, "mt", &frame(3, 3));
        assert!(
            lines.iter().any(|l| l.contains("retransmit")),
            "the retransmit must be named, not buried in a dup line: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("re-relay queued")),
            "a retransmit with nothing queued must be relayed again: {lines:?}"
        );
        assert_eq!(s.queued(), 1, "the re-relay is on the queue");
        // It is still one hop older than what we heard, and the payload is the
        // same bytes: a relay, not a re-origination.
        let aired = s.queued_frames();
        let out = RadioHeader::decode(&aired[0]).expect("our copy has a header");
        assert_eq!(out.hop_limit, 2, "the copy is one hop older");
        assert_eq!(out.hop_start, 3, "hop_start travels verbatim");
        assert_eq!(out.id, 7, "and so does the packet id");
    }

    /// The other half of gap 9: a retransmit that arrives while our copy is
    /// **still queued** changes nothing. Firmware returns without touching the
    /// queue for that case, and re-pushing would be a second transmit of one
    /// packet — the storm the seen cache exists to prevent.
    #[test]
    fn originator_retransmit_with_a_queued_relay_does_nothing() {
        use rustmesh_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rustmesh_meshtastic::{RadioHeader, BROADCAST};
        let psk = vec![0x2Au8; 16];
        let hash = channel_hash(b"ut", &psk);
        let frame = |hop_limit: u8| {
            let payload = encrypt_channel(&psk, 0x1122_3344, 9, &data_packet(1, b"hi"));
            let h = RadioHeader {
                to: BROADCAST,
                from: 0x1122_3344,
                id: 9,
                hop_limit,
                hop_start: 3,
                channel_hash: hash,
                next_hop: 0,
                relay_node: 0x44,
                want_ack: false,
                via_mqtt: false,
            };
            let mut f = h.encode().to_vec();
            f.extend_from_slice(&payload);
            f
        };
        // A router never cancels, so the relay is still queued when the retry
        // lands — the state firmware's `findInTxQueue` short-circuits on.
        let mut s = Session::new(cfg_with("router")).unwrap();
        s.monitor = false;
        s.inject(0, "mt", &frame(3));
        assert_eq!(s.queued(), 1);
        let lines = s.inject(0, "mt", &frame(3));
        assert!(
            lines.iter().any(|l| l.contains("relay already queued")),
            "the queue must be named as the reason nothing moved: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("re-relay queued")),
            "a retransmit must never put a second copy of one packet on the queue: {lines:?}"
        );
        assert_eq!(s.queued(), 1, "still exactly one transmit pending");
        assert_eq!(s.stats().dup, 1, "the retry counted as a dupe, once");
    }

    #[test]
    fn mc_forward_stamps_our_path_hash_on_the_copy() {
        use rustmesh_meshcore::{Frame, PT_GRP_TXT};
        let cfg: Config = toml::from_str(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = "mc-b"
protocol = "meshcore"
freq_hz = 915000000
bw_khz = 62
sf = 7
cr = 5
[[mc_channels]]
name = "ut"
secret_b64 = "VVVVVVVVVVVVVVVVVVVVVQ=="
[mc_relay]
enabled = true
max_hops = 3
path_hash = "0x001122"
same_slot = false
"#,
        )
        .unwrap();
        let mut s = Session::new(cfg).unwrap();
        s.monitor = false;
        let frame = rustmesh_meshcore::build_flood_frame(
            PT_GRP_TXT,
            &rustmesh_meshcore::channel::build_group_txt(
                &[0x55u8; 16],
                "alice",
                "stamp me",
                1_700_000_000,
            ),
        );
        let lines = s.inject(0, "mc", &frame);
        assert!(lines.iter().any(|l| l.contains("mc fwd")), "{lines:?}");
        let out = s.queued_frames();
        assert_eq!(out.len(), 1, "one copy, on the other MC slot");
        let f = Frame::parse(&out[0]).unwrap();
        // MeshCore's default mesh uses 1-byte path hashes, so our configured
        // hash contributes its leading byte — and the hop count goes 0 -> 1.
        assert_eq!(f.path, &[0x00], "the copy carries our hash");
        assert_eq!(f.path_hops(), 1);
        let heard = Frame::parse(&frame).unwrap();
        assert_eq!(f.payload, heard.payload, "payload is not rewritten");
        assert_eq!(s.queued(), 1);
    }

    /// The loop guard, armed against bytes we did not write.
    ///
    /// `examples/airframes-live.hexl` carries a real repeater's copy of node
    /// `b40142`'s advert: path `35`, one hop. So `0x35` is a hash that exists on
    /// this net, which makes it the one byte our own hash must never lead with.
    /// Arm `[mc_relay]` with a hash that *does* lead with it and upstream's
    /// one-sighting rule has to stop us; with our bench hash (`0xa7…`) the same
    /// frame is just another flood, stamped and one byte longer.
    ///
    /// This is [`flood_would_loop`] with live traffic behind it — the guard had
    /// never fired on air, because the packet-hash seen-ring usually gets there
    /// first (the copy of a frame we already heard is a `mc dup`). Its real job
    /// is the frame that arrives *after* the seen-ring has moved on.
    #[test]
    fn the_flood_loop_guard_fires_on_a_real_repeater_copy() {
        use rustmesh_meshcore::Frame;
        let copy = decode_hex(
            "110135b40142eeddfc48b5cc5f55407c10fa0602245ac8d49a2dc1098826f9e5a5\
             e3503ab0066baf6d73607d0f2cefb08133a6701ae921f5beb84199bb4094e4c450\
             1d4c807d6b40740084b73439f83f9ed90273cc717b7f14f9dc65a0baa2859ff0b1\
             ec62450a926a3e6e023e238ffbf09fa68a20436f72727570746564737461636b20526570",
        )
        .expect("real frame is valid hex");
        assert_eq!(copy.len(), 135, "the captured copy is 135 bytes");
        let cfg = |hash: &str| -> Config {
            toml::from_str(&format!(
                r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = "mc-b"
protocol = "meshcore"
freq_hz = 915000000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
max_hops = 3
adverts = true
path_hash = "{hash}"
same_slot = false
"#
            ))
            .unwrap()
        };

        // Hash collision with a repeater that is really out there: decline.
        let mut s = Session::new(cfg("0x35c3f1")).unwrap();
        s.monitor = false;
        let lines = s.inject(0, "mc", &copy);
        assert!(
            lines.iter().any(|l| l.contains("own path hash")),
            "the guard must fire on a path carrying 0x35: {lines:?}"
        );
        assert_eq!(s.queued(), 0, "nothing goes on air");
        assert_eq!(s.stats().mc_fwd, 0);
        assert_eq!(s.stats().mc_fwd_drop, 1);

        // Our real bench hash: same frame, forwarded as a repeater should.
        let mut s = Session::new(cfg("0xa7c3f1")).unwrap();
        s.monitor = false;
        let lines = s.inject(0, "mc", &copy);
        assert!(lines.iter().any(|l| l.contains("mc fwd")), "{lines:?}");
        let out = s.queued_frames();
        assert_eq!(out.len(), 1);
        let f = Frame::parse(&out[0]).unwrap();
        assert_eq!(f.path, &[0x35, 0xa7], "their hash, then ours");
        assert_eq!(f.path_hops(), 2);
        assert_eq!(out[0].len(), 136, "each relay adds one byte");
        assert_eq!(f.payload, Frame::parse(&copy).unwrap().payload);
    }

    #[test]
    fn mc_forward_without_a_path_hash_does_not_transmit() {
        use rustmesh_meshcore::{build_flood_frame, PT_GRP_TXT};
        let cfg: Config = toml::from_str(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[slots]]
name = "mc-b"
protocol = "meshcore"
freq_hz = 915000000
bw_khz = 62
sf = 7
cr = 5
[mc_relay]
enabled = true
"#,
        )
        .unwrap();
        let mut s = Session::new(cfg).unwrap();
        s.monitor = false;
        let lines = s.inject(0, "mc", &build_flood_frame(PT_GRP_TXT, b"unstampable"));
        // The refusal is silent: a run that reaches this arm with no stamp is a
        // dormant on-by-default run (or a file that bypassed `validate`, as this
        // raw `from_str` does), and the startup banner is the witness — a busy
        // air must not turn every heard flood into a skip line. What the test
        // pins is the invariant: nothing is transmitted.
        assert!(
            !lines.iter().any(|l| l.contains("mc fwd")),
            "an unstampable copy must not forward: {lines:?}"
        );
        assert_eq!(s.queued(), 0, "a verbatim copy would storm the net");
        assert_eq!(s.stats().mc_fwd, 0);
    }

    #[test]
    fn mc_decrypt_dedup_and_advert_neighbour() {
        use rustmesh_meshcore::channel::build_group_txt;
        use rustmesh_meshcore::{build_flood_frame, PT_ADVERT, PT_GRP_TXT};
        let secret = vec![0x55u8; 16];
        let grp = build_flood_frame(
            PT_GRP_TXT,
            &build_group_txt(&secret, "alice", "yo", 1_700_000_000),
        );
        let mut s = Session::new(cfg()).unwrap();
        let mc = s.slot_index("mc").unwrap();
        let lines = s.inject(mc, "mc", &grp);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("dec [ut]") && l.contains("mac=ok")),
            "{lines:?}"
        );
        let lines = s.inject(mc, "mc", &grp);
        assert!(lines.iter().any(|l| l.contains("dup")), "{lines:?}");
        assert_eq!(s.stats().mc_dup, 1);

        let mut adv = vec![0x91u8]; // type chat + latlon + name
        adv.extend_from_slice(&37_123_456i32.to_le_bytes());
        adv.extend_from_slice(&(-122_123_456i32).to_le_bytes());
        adv.extend_from_slice(b"rep-one");
        let mut pubkey = [0u8; 32];
        pubkey[0] = 0xDD;
        pubkey[1] = 0xEE;
        pubkey[2] = 0x01;
        let adv_payload = rustmesh_meshcore::relay::build_advert(pubkey, 1_700_000_000, &adv);
        let lines = s.inject(mc, "mc", &build_flood_frame(PT_ADVERT, &adv_payload));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("adv chat") && l.contains("rep-one")),
            "{lines:?}"
        );
        let nodes = s.neighbour_rows();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "mc:ddee01", "keyed on the advert's pub key");
        assert_eq!(nodes[0].name.as_deref(), Some("rep-one"));
        assert_eq!(nodes[0].lat, Some(37_123_456));
    }

    #[test]
    fn unknown_slot_is_an_error() {
        let s = Session::new(cfg()).unwrap();
        assert!(s.slot_index("nope").is_err());
        assert_eq!(s.slot_index("mc").unwrap(), 1);
    }

    /// The committed fixture (`examples/config.replay.toml` +
    /// `examples/airframes.hexl`, regenerate with `gen-frames`) must stay
    /// green: it is the no-hardware regression for both airframes.
    #[test]
    fn committed_fixture_is_green() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
        let cfg = crate::config::load(Path::new(&format!("{dir}/config.replay.toml"))).unwrap();
        let mut sink = Vec::new();
        let rep = run(
            Path::new(&format!("{dir}/airframes.hexl")),
            cfg,
            true,
            &mut sink,
        )
        .unwrap();
        let log = String::from_utf8_lossy(&sink);
        assert_eq!(rep.failed, 0, "fixture failed:\n{log}");
        assert!(rep.passed >= 10, "too few assertions: {rep:?}\n{log}");
        assert!(
            log.contains("mc fwd"),
            "relay forwarding not exercised:\n{log}"
        );
        assert!(log.contains("adv chat"), "advert not exercised:\n{log}");
    }

    /// `[mc_relay] path_hash = "auto"` in a **replay**: the live loop derives
    /// the stamp from the advertiser, which a replay does not build. Reading the
    /// identity file must be enough — and must not create one.
    #[test]
    fn a_replay_resolves_auto_path_hash_from_an_existing_identity() {
        use rustmesh_meshcore::identity::{format_seed_file, Keys};
        use rustmesh_meshcore::{build_flood_frame, channel::build_group_txt, Frame, PT_GRP_TXT};
        let seed = [7u8; 32];
        let expected = Keys::from_seed(seed).path_hash();
        let dir = std::env::temp_dir().join("rr-replay-auto-hash");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = dir.join("id.key");
        std::fs::write(&key, format_seed_file(&seed, "replay")).unwrap();
        let before = std::fs::read_to_string(&key).unwrap();

        let cfg: Config = toml::from_str(&format!(
            r#"
[device]
name = "test"
[radio]
backend = "ch341"
[slot]
name = "mc-a"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5
[[mc_channels]]
name = "ut"
secret_b64 = "VVVVVVVVVVVVVVVVVVVVVQ=="
[mc_relay]
enabled = true
same_slot = true
path_hash = "auto"
[mc_advertise]
enabled = true
name = "replay bench"
key = {key:?}
"#,
            key = key.to_string_lossy().into_owned(),
        ))
        .unwrap();

        let mut s = Session::new(cfg).unwrap();
        s.monitor = false;
        let frame = build_flood_frame(
            PT_GRP_TXT,
            &build_group_txt(&[0x55u8; 16], "alice", "identity stamped", 1_700_000_000),
        );
        let lines = s.inject(0, "mc", &frame);
        assert!(
            lines.iter().any(|l| l.contains("mc fwd")),
            "auto must resolve from the identity file: {lines:?}"
        );
        let out = s.queued_frames();
        assert_eq!(out.len(), 1);
        let f = Frame::parse(&out[0]).unwrap();
        assert_eq!(
            f.path,
            &[expected[0]],
            "the copy carries our public-key prefix"
        );
        assert_eq!(
            std::fs::read_to_string(&key).unwrap(),
            before,
            "a replay is read-only: the identity is not rewritten"
        );
    }

    /// The live-capture fixture (`examples/airframes-live.hexl`): frames a real
    /// net put on air, including a *third-party repeater's* path-stamped copy of
    /// one of them. Green here means two things nobody should have to re-derive:
    /// the advert layout (identity first, name at the tail) and the rule that a
    /// stamped copy is a duplicate of the original, so it never reaches the air.
    #[test]
    fn live_capture_fixture_is_green() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
        let cfg = crate::config::load(Path::new(&format!("{dir}/config.scan.toml"))).unwrap();
        let mut sink = Vec::new();
        let rep = run(
            Path::new(&format!("{dir}/airframes-live.hexl")),
            cfg,
            true,
            &mut sink,
        )
        .unwrap();
        let log = String::from_utf8_lossy(&sink);
        assert_eq!(rep.failed, 0, "live fixture failed:\n{log}");
        assert_eq!(
            rep.passed, 22,
            "expected twenty-two live assertions: {rep:?}"
        );
        assert!(
            log.contains("mc dup ADVERT flood len=135"),
            "the 1-byte-longer stamped copy must read as a duplicate:\n{log}"
        );
        // The group text and its two copies: one decode, then a duplicate per
        // repeater. Two distinct repeaters (`b4`, `35`), one dedup each, because
        // the packet hash is type+payload only and the copy changes neither.
        assert_eq!(
            log.matches("mc dup GRP_TXT flood len=54").count(),
            2,
            "both repeaters' copies of the same text must dedup:\n{log}"
        );
    }
}

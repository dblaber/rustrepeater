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

use std::path::Path;

use anyhow::{Context, Result};

use crate::config::Config;
use crate::engine;
use crate::server::Shared;

/// Everything one replay session needs; mirrors `relay_run`'s setup minus
/// the radio.
pub struct Session {
    cfg: Config,
    chan: Option<(String, u8, Vec<u8>)>,
    mc_chans: Vec<engine::McChan>,
    run: engine::Run,
    sink: Shared,
    monitor: bool,
}

impl Session {
    pub fn new(cfg: Config) -> Result<Self> {
        let chan = match &cfg.channel {
            Some(c) => {
                let psk = c.psk()?;
                let h = rr_meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk);
                Some((c.name.clone(), h, psk))
            }
            None => None,
        };
        let mc_chans = engine::mc_channels(&cfg)?;
        let run = engine::Run::new(&cfg);
        let sink = Shared::new("replay", Vec::new());
        // The harness prints the captured lines itself (to `out`).
        sink.set_quiet(true);
        Ok(Self {
            chan,
            mc_chans,
            sink,
            run,
            cfg,
            monitor: true,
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
                cfg: &self.cfg,
                monitor: self.monitor,
                chan: self.chan.as_ref(),
                mc_chans: &self.mc_chans,
                sink: Some(&self.sink),
                slot,
                frame,
                rssi: -60,
                snr4: 28,
            },
            &mut self.run,
        );
        let n = (self.sink.event_count() - before) as usize;
        self.sink
            .log_tail(n)
            .iter()
            .map(|e| e.line.clone())
            .collect()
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
    writeln!(
        out,
        "injected={} relayed={} mc_fwd={} mc_fwd_drop={} nodes={} queued={}",
        rep.injected,
        s.stats().relayed,
        s.stats().mc_fwd,
        s.stats().mc_fwd_drop,
        s.neighbour_rows().len(),
        s.queued(),
    )?;
    Ok(rep)
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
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
    use rr_meshcore::channel::build_group_txt;
    use rr_meshcore::{build_flood_frame, PT_ADVERT, PT_GRP_TXT};
    use rr_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
    use rr_meshtastic::RadioHeader;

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
            to: rr_meshtastic::BROADCAST,
            from,
            id,
            hop_limit: hop,
            hop_start: 3,
            channel_hash: hash,
            next_hop: 0,
            relay_node: from as u8,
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
        &rr_meshcore::relay::build_advert(adv_pubkey, 1_700_000_000, &adv),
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
    let forwards = cfg.mc_relay.enabled && mc_names.len() > 1;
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
            " (and forwards to the other MC port)"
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
        toml::from_str(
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
seen_ttl_s = 600
"#,
        )
        .unwrap()
    }

    #[test]
    fn mt_relay_then_dup_then_hop_zero() {
        use rr_meshtastic::crypto::{channel_hash, data_packet, encrypt_channel};
        use rr_meshtastic::{RadioHeader, BROADCAST};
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
        // Same (from, id) again: dedup, no second queue entry.
        let lines = s.inject(0, "mt", &frame(1, 3));
        assert!(lines.iter().any(|l| l.contains("dup")), "{lines:?}");
        assert_eq!(s.queued(), 1);
        // hop_limit 0: nothing to forward.
        s.inject(0, "mt", &frame(2, 0));
        assert_eq!(s.queued(), 1);
        assert_eq!(s.stats().skipped, 1);
        // Only the relayed frame reaches the seen-cache: the repeat is a dedup
        // hit on the same (from, id), and a Skip verdict is never recorded.
        assert_eq!(s.run.seen.len(), 1);
    }

    #[test]
    fn mc_forward_stamps_our_path_hash_on_the_copy() {
        use rr_meshcore::{Frame, PT_GRP_TXT};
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
"#,
        )
        .unwrap();
        let mut s = Session::new(cfg).unwrap();
        s.monitor = false;
        let frame = rr_meshcore::build_flood_frame(
            PT_GRP_TXT,
            &rr_meshcore::channel::build_group_txt(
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

    #[test]
    fn mc_forward_without_a_path_hash_does_not_transmit() {
        use rr_meshcore::{build_flood_frame, PT_GRP_TXT};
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
        assert!(
            lines.iter().any(|l| l.contains("path_hash unset")),
            "{lines:?}"
        );
        assert_eq!(s.queued(), 0, "a verbatim copy would storm the net");
        assert_eq!(s.stats().mc_fwd_drop, 1);
    }

    #[test]
    fn mc_decrypt_dedup_and_advert_neighbour() {
        use rr_meshcore::channel::build_group_txt;
        use rr_meshcore::{build_flood_frame, PT_ADVERT, PT_GRP_TXT};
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
        let adv_payload = rr_meshcore::relay::build_advert(pubkey, 1_700_000_000, &adv);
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
}

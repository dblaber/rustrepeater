//! rmesh mc-advert: originate a signed MeshCore repeater advert and exit.
//!
//! This is the one MeshCore frame that proves *who* sent it: the payload opens
//! with our public key and everything after it is Ed25519-signed, and a node
//! verifies that signature **before it stores the contact and before it
//! forwards the packet** (`Mesh::onRecvPacket`). Two consequences matter here:
//!
//! * It is the only MeshCore TX a peer can attribute. Group texts carry no
//!   identity, and a forwarded flood copy is dropped by the `wasSeen` table of
//!   every node that already heard the original (fact 20) — so neither can ever
//!   show up as "that repeater repeated it". An advert's packet hash has never
//!   been seen anywhere, so nothing dedups it.
//! * It is therefore the deterministic witness for relay TX on this bench: if a
//!   repeater forwards our advert, the copy we hear back carries *that
//!   repeater's* path hash, which is proof it verified our signature and put
//!   our frame on air.
//!
//! Publishing identity is a deliberate act, so this is a one-shot command that
//! has to be asked for; the daemon never advertises unless `[mc_advertise]`
//! says so.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rustmesh_meshcore::identity::{self, Keys};
use rustmesh_meshcore::relay::parse_advert;
use rustmesh_radio::{airtime_of, open_radio, slot_line, tx_frame};

use crate::args::{self, Proto, RADIO_FLAGS};
use crate::echo;

const VALUELESS: &[&str] = &["--debug-hex", "--no-echo", "--chat", "--verify-only"];
const WITH_VALUE: &[&str] = &[
    "--name",
    "--key",
    "--timestamp",
    "--echo-seconds",
    "--lat",
    "--lon",
];

const USAGE: &str = "\
usage: rmesh mc-advert [flags]
  --name <name>      node name to advertise       (default: rustrepeater)
  --lat <deg> --lon <deg>
                     the coordinates an advert may carry; MeshCore has no
                     altitude field, so there is none to pass
  --key <path>       seed file; created (0600) if missing, keep it private
  --chat             advertise as a chat node instead of a repeater
  --timestamp <unix> advert timestamp            (default: now; must strictly
                     increase per identity or peers drop it as a replay)
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default: 910525000/7/62/5,
                     the MeshCore US/Canada standard preset)
  --preamble <n> --sync-word <hex> --ldro <on|off|auto>
  --usb <sel>        which radio: 3:7 | port=3-2.4 | serial=ABC (see `devices`)
  --spi <node>       use an SBC SPI radio instead (/dev/spidev0.0)
  --debug-hex        print the on-air frame
  --verify-only      build and verify locally, transmit nothing
  --echo-seconds <n> listen this long after TX      (default: 20; 0 skips it)";

pub fn run() -> Result<()> {
    let mut with_value: Vec<&str> = WITH_VALUE.to_vec();
    with_value.extend(RADIO_FLAGS);
    let a = args::parse(VALUELESS, &with_value, USAGE)?;
    let name = a.flag("--name").unwrap_or_else(|| "rustrepeater".into());
    let repeater = !a.has("--chat");
    let key_path = a
        .flag("--key")
        .map(PathBuf::from)
        // Not `mc-identity.key` in the cwd: this file is a private key, and a
        // relative default lands it in whatever checkout the tool ran from.
        .or_else(identity::default_key_path)
        .unwrap_or_else(|| PathBuf::from("mc-identity.key"));

    let (keys, created) = load_or_create_keys(&key_path)?;
    let ts: u32 = match a.flag("--timestamp") {
        Some(s) => s.parse().context("--timestamp must be a unix time")?,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as u32,
    };

    // MeshCore's advert app_data can carry lat/lon (`AdvertDataHelpers.h:29-30`),
    // in degrees * 1e6. The pair is optional and only written when both arrive:
    // half a coordinate is not a place.
    let latlon = match (a.flag("--lat"), a.flag("--lon")) {
        (None, None) => None,
        (Some(lat), Some(lon)) => {
            let lat: f64 = lat.parse().context("--lat must be degrees")?;
            let lon: f64 = lon.parse().context("--lon must be degrees")?;
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                anyhow::bail!("--lat/--lon are outside -90..90 / -180..180 degrees");
            }
            Some(((lat * 1e6).round() as i32, (lon * 1e6).round() as i32))
        }
        _ => anyhow::bail!("--lat and --lon go together: give both, or neither"),
    };
    let data = identity::advert_data_at(&name, repeater, latlon)
        .with_context(|| format!("{name:?} has no usable name characters for an advert"))?;
    let blob = keys.advert(ts, &data);
    let frame = rustmesh_meshcore::build_flood_frame(rustmesh_meshcore::PT_ADVERT, &blob);

    // Self-check before spending airtime: a wrong message layout is not a
    // warning on our side, it is a silent "forged signature" drop on theirs.
    let sig_ok = identity::verify(
        &keys.pubkey(),
        ts,
        &blob[rustmesh_meshcore::relay::ADVERT_DATA_OFF..],
        &blob[36..rustmesh_meshcore::relay::ADVERT_DATA_OFF],
    );
    anyhow::ensure!(
        sig_ok,
        "our own signature did not verify — refusing to transmit"
    );

    let spec = args::radio_spec(&a, Proto::MeshCore)?;
    let airtime = airtime_of(&spec, frame.len());
    println!(
        "advert as node {} type {} name {name:?} ts={ts}",
        keys.node_id(),
        if repeater { "repeater" } else { "chat" },
    );
    println!("  pub_key  {}", hex(&keys.pubkey()));
    println!(
        "  key file {}{}",
        key_path.display(),
        if created {
            " (created — keep it private)"
        } else {
            ""
        }
    );
    println!("  len={} airtime={airtime:?} signature=ok", frame.len(),);
    if a.has("--debug-hex") {
        println!("  {hex}", hex = hex(&frame));
    }
    if a.has("--verify-only") {
        println!("[OK] built and verified locally; nothing transmitted (--verify-only)");
        return Ok(());
    }

    let mut radio = open_radio(&spec)?;
    let (irq_pin, rxen_pin) = (spec.pins.irq, spec.pins.rxen);
    println!("tx MC advert — slot {}", slot_line(&spec));
    tx_frame(&mut radio, irq_pin, rxen_pin, &frame, airtime).context("tx")?;
    println!(
        "[OK] advert on air — a peer that stores it lists node {}",
        keys.node_id()
    );

    // The witness this bench cannot get any other way: a copy of our own advert
    // coming back with someone else's path hash in it means a repeater verified
    // our signature and retransmitted us. MeshCore nodes ignore an advert whose
    // pubkey is their own, so a *peer* never sees its own echo — we do.
    let secs = echo::seconds(&a).map(|s| if s == 5 { 20 } else { s })?;
    if secs > 0 {
        println!("listening {secs}s for a repeater to forward it…");
        let mine = keys.node_id();
        let mut ours = 0u64;
        let mut forwarders: Vec<String> = Vec::new();
        let (seen, _) = echo::after_tx(&mut radio, rxen_pin, secs, |raw, rssi, snr| {
            let Some(f) = rustmesh_meshcore::Frame::parse(raw) else {
                println!("  rx {} B unparseable rssi={rssi} snr={snr:.2}", raw.len());
                return false;
            };
            if f.payload_type() != rustmesh_meshcore::PT_ADVERT {
                println!(
                    "  mc {} {} hops={} len={} rssi={rssi} snr={snr:.2}",
                    f.type_name(),
                    if f.is_flood() { "flood" } else { "direct" },
                    f.path_hops(),
                    raw.len(),
                );
                return false;
            }
            let Some(adv) = parse_advert(f.payload) else {
                println!("  adv unparseable len={} rssi={rssi}", raw.len());
                return false;
            };
            let stamp = if f.path_hops() == 0 {
                "original".to_string()
            } else {
                format!("forwarded by [{}]", hex(f.path))
            };
            let from_us = adv.node_id() == mine;
            if from_us {
                ours += 1;
                if f.path_hops() > 0 {
                    forwarders.push(hex(f.path));
                }
            }
            println!(
                "  adv {} node={} {:?} hops={} {stamp} rssi={rssi} snr={snr:.2}{}",
                rustmesh_meshcore::relay::adv_type_name(adv.adv_type),
                adv.node_id(),
                adv.name.as_deref().unwrap_or("?"),
                f.path_hops(),
                if from_us { " ← OURS" } else { "" },
            );
            false // never stop early: a forward arrives after our own echo
        })?;
        if !forwarders.is_empty() {
            println!(
                "[PASS] a repeater forwarded our advert (path {}) — it verified our signature \
                 and put our frame on air",
                forwarders.join(", ")
            );
        } else if ours > 0 {
            println!(
                "[OK] our advert heard {ours}×, nobody had stamped it yet — a peer that heard \
                 it directly dedups our own flood, so watch the peer's node list for node {mine}"
            );
        } else {
            println!(
                "[INFO] no copy of our advert in {secs}s ({seen} other frame(s)) — send a group \
                 text during the next window, or check the peer is on this frequency (fact 21)"
            );
        }
    }
    Ok(())
}

/// Load the 32-byte seed from `path`, or create a fresh identity there.
///
/// Losing this file means a new node id, so it says so loudly rather than
/// silently minting one on every run.
fn load_or_create_keys(path: &Path) -> Result<(Keys, bool)> {
    if let Ok(raw) = std::fs::read_to_string(path) {
        // Parsing lives in rustmesh-meshcore so the daemon's [mc_advertise] and this
        // command cannot disagree about what a key file is.
        let seed = identity::parse_seed_text(&raw)
            .with_context(|| format!("{} is not a base64 or hex 32-byte seed", path.display()))?;
        return Ok((Keys::from_seed(seed), false));
    }

    // The default is a per-user config directory that does not exist on a fresh
    // host, and `create_new` does not make parents: without this the first run
    // fails with "No such file or directory" on a path the operator never typed.
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let keys = Keys::generate();
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("cannot create {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(identity::format_seed_file(&keys.seed(), &keys.node_id()).as_bytes())?;
    Ok((keys, true))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Helper for the test: the repeater flag is what makes a peer list us as a
/// repeater rather than a chat node.
#[cfg(test)]
fn adv_type_of(data: &[u8]) -> u8 {
    data[0] & 0x0F
}

/// Re-exported so `--verify-only` can be tested without a radio.
#[cfg(test)]
mod tests {
    use super::*;
    use rustmesh_meshcore::relay::ADV_TYPE_REPEATER;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_generated_key_file_reloads_to_the_same_node() {
        let dir = std::env::temp_dir().join(format!("rr-advert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("id.key");
        let _ = std::fs::remove_file(&path);

        let (k1, created) = load_or_create_keys(&path).unwrap();
        assert!(created);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let (k2, created) = load_or_create_keys(&path).unwrap();
        assert!(!created);
        assert_eq!(k1.node_id(), k2.node_id(), "the file must pin the identity");
        assert_eq!(k1.seed(), k2.seed());

        // A repeater advert built from the reloaded key is byte-identical.
        let a = identity::advert_data("rustrepeater", true).unwrap();
        assert_eq!(k1.advert(1_795_600_000, &a), k2.advert(1_795_600_000, &a));
        assert_eq!(adv_type_of(&a), ADV_TYPE_REPEATER);
        let blob = k2.advert(1_795_600_000, &a);
        let adv = parse_advert(&blob).unwrap();
        assert_eq!(adv.adv_type, ADV_TYPE_REPEATER);
        assert_eq!(adv.node_id(), k2.node_id());
        std::fs::remove_dir_all(&dir).ok();
    }
}

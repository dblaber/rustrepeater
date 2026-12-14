//! rmesh send / mt-send: transmit one Meshtastic frame and exit.

use anyhow::Result;
use rustmesh_meshtastic::{crypto, RadioHeader, BROADCAST, HEADER_LEN};
use rustmesh_radio::{airtime_of, open_radio, slot_line, tx_frame};

use crate::args::{self, packet_id, parse_hex_u32, Proto, RADIO_FLAGS};
use crate::echo;

const VALUELESS: &[&str] = &["--debug-hex", "--no-echo"];
const WITH_VALUE: &[&str] = &[
    "--channel",
    "--psk",
    "--to",
    "--node",
    "--hop-limit",
    "--portnum",
    "--echo-seconds",
];

const USAGE: &str = "\
usage: rmesh send [flags] <text...>          (alias: rmesh mt-send)
  --channel <name>   channel name for the hash   (default: LongFast)
  --psk <base64>     16 or 32 byte PSK           (default: firmware default)
  --to <hex>         destination node            (default: broadcast)
  --node <hex>       sender node id              (default: 0xf00d1a2b)
  --hop-limit <n>    0..7                        (default: 3)
  --portnum <n>      Data proto portnum          (default: 1 = TEXT)
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default: 906875000/11/250/5)
  --preamble <n>     preamble symbols            (default: 16)
  --sync-word <hex>  sync register 0x0740 value  (default: 0x24B4 = MT byte 0x2B)
  --ldro <on|off|auto>                           (default: auto = off at SF11/250k)
  --usb <sel>        which radio: 3:7 | port=3-2.4 | serial=ABC (see `devices`)
  --spi <node>       use an SBC SPI radio instead (/dev/spidev0.0)
  --debug-hex        print the on-air frame
  --echo-seconds <n> listen this long after TX for our own frame and
                     live traffic (default: 5; 0 or --no-echo skips it)";

pub fn run() -> Result<()> {
    let valueless: Vec<&str> = VALUELESS.to_vec();
    let mut with_value: Vec<&str> = WITH_VALUE.to_vec();
    with_value.extend(RADIO_FLAGS);
    let a = args::parse(&valueless, &with_value, USAGE)?;
    let text = a.positional.join(" ");
    if text.is_empty() {
        anyhow::bail!("nothing to send — pass the message text\n{USAGE}");
    }

    let psk = args::psk_from(&a.flags)?;
    let channel = a.flag("--channel").unwrap_or_else(|| "LongFast".into());
    let to = a
        .flag("--to")
        .map(|s| parse_hex_u32(&s))
        .transpose()?
        .unwrap_or(BROADCAST);
    let node = a
        .flag("--node")
        .map(|s| parse_hex_u32(&s))
        .transpose()?
        .unwrap_or(0xF00D_1A2B);
    let hop: u8 = a
        .flag("--hop-limit")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(3);
    if hop > 7 {
        anyhow::bail!("--hop-limit must be 0..7");
    }
    let portnum: u16 = a
        .flag("--portnum")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(1);

    let spec = args::radio_spec(&a, Proto::Meshtastic)?;

    let id = packet_id();
    let plain = crypto::data_packet(portnum, text.as_bytes());
    let payload = crypto::encrypt_channel(&psk, node, id, &plain);
    let h = RadioHeader {
        to,
        from: node,
        id,
        hop_limit: hop,
        hop_start: hop,
        channel_hash: crypto::channel_hash(channel.as_bytes(), &psk),
        next_hop: 0,
        relay_node: node as u8,
        want_ack: false,
        via_mqtt: false,
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&payload);

    let airtime = airtime_of(&spec, frame.len());
    println!(
        "tx MT from={node:08X} to={to:08X} ch={channel:?} hash={:02X} id={id:08X} len={} airtime={airtime:?}",
        h.channel_hash,
        frame.len()
    );
    println!("   slot {}", slot_line(&spec));
    if a.has("--debug-hex") {
        println!(
            "frame: {}",
            frame.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }
    let mut radio = open_radio(&spec)?;
    tx_frame(&mut radio, spec.pins.irq, spec.pins.rxen, &frame, airtime)?;
    println!("[OK] frame transmitted — check a Meshtastic node on {channel:?}");

    // Same self-check as mc-send: our own frame coming back proves the slot
    // parameters, sync word and RX path agree without needing a peer.
    let secs = echo::seconds(&a)?;
    if secs > 0 {
        println!("listening {secs}s for our own frame (or a relay of it) and live traffic…");
        let (seen, matched) = echo::after_tx(&mut radio, spec.pins.rxen, secs, |f, rssi, snr| {
            let Some(hh) = RadioHeader::decode(f) else {
                println!("  rx {} B rssi={rssi} snr={snr:.2} (no header)", f.len());
                return false;
            };
            println!(
                "  rx from={:08X} to={:08X} id={:08X} hop={}/{} ch={:02X} len={} rssi={rssi} snr={snr:.2}",
                hh.from, hh.to, hh.id, hh.hop_limit, hh.hop_start, hh.channel_hash, f.len(),
            );
            if hh.channel_hash == h.channel_hash && f.len() > HEADER_LEN {
                let plain = crypto::encrypt_channel(&psk, hh.from, hh.id, &f[HEADER_LEN..]);
                if let Some((portnum, payload)) = crypto::data_decode(&plain) {
                    println!(
                        "    dec portnum={portnum} {:?}",
                        String::from_utf8_lossy(&payload).trim_end()
                    );
                }
            }
            hh.from == node && hh.id == id
        })?;
        if matched {
            // Hop 2 on a frame we sent with hop_limit 3 means a node
            // digipeated it, not a direct loopback — either way the slot,
            // the sync word and the RX path are all confirmed.
            println!("[PASS] our frame heard again — TX and RX agree on this slot");
        } else {
            println!(
                "[INFO] nothing heard in {secs}s ({seen} other frame(s)) — normal if the \
                 antenna radiates into free space; send from a node during this window \
                 to test RX"
            );
        }
    }
    Ok(())
}

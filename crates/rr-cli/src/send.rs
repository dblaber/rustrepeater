//! rr-cli send / mt-send: transmit one Meshtastic frame and exit.

use anyhow::Result;
use rr_meshtastic::{crypto, RadioHeader, BROADCAST};
use rr_radio::{airtime_of, open_radio, slot_line, tx_frame};

use crate::args::{self, packet_id, parse_hex_u32, Proto, RADIO_FLAGS};

const VALUELESS: &[&str] = &["--debug-hex"];
const WITH_VALUE: &[&str] = &[
    "--channel",
    "--psk",
    "--to",
    "--node",
    "--hop-limit",
    "--portnum",
];

const USAGE: &str = "\
usage: rr-cli send [flags] <text...>          (alias: rr-cli mt-send)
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
  --debug-hex        print the on-air frame";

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
    Ok(())
}

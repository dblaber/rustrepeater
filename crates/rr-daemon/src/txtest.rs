//! tx-test: send one frame, then listen for the echo (PA->RX self-hear or
//! a real mesh node re-transmitting it).

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rustmesh_meshtastic::{crypto, RadioHeader, BROADCAST};

use crate::config::Config;
use crate::hex;
use rustmesh_radio::{airtime_of, enter_rx, open_radio, tx_frame};
use rustmesh_sx1262::{IRQ_RX_DONE, IRQ_TIMEOUT};

pub fn tx_test(cfg: &Config) -> Result<()> {
    if cfg.is_fabric() {
        println!(
            "note: tx-test drives one radio — using {:?}, the primary \
             ([radio] name); other radios stay idle",
            cfg.radio.name
        );
    }
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let my = cfg.node_id().unwrap_or(0xF00D_1A2B);
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes();
    let (hash, payload) = match &cfg.channel {
        Some(ch) => {
            let psk = ch.psk()?;
            let text = std::env::var("RR_TEXT").unwrap_or_else(|_| "rustrepeater bench tx".into());
            let plain = crypto::data_packet(1, text.as_bytes());
            println!(
                "encrypted channel {:?} hash={:02X} (psk {}B)",
                ch.name,
                crypto::channel_hash(ch.name.as_bytes(), &psk),
                psk.len()
            );
            (
                crypto::channel_hash(ch.name.as_bytes(), &psk),
                crypto::encrypt_channel(&psk, my, id, &plain),
            )
        }
        None => (0x52, b"rustrepeater-loopback-test".to_vec()),
    };
    let h = RadioHeader {
        to: BROADCAST,
        from: my,
        id,
        hop_limit: 3,
        hop_start: 3,
        channel_hash: hash,
        next_hop: 0,
        relay_node: my as u8,
        want_ack: false,
        via_mqtt: false,
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&payload);
    let airtime = airtime_of(&spec, frame.len());
    println!(
        "tx from={my:08X} id={id:08X} len={} airtime={airtime:?}",
        frame.len()
    );
    if std::env::var("RR_DEBUG_HEX").is_ok() {
        println!("frame: {}", hex::encode(&frame));
    }
    tx_frame(&mut radio, irq_pin, rxen_pin, &frame, airtime).context("tx")?;
    let listen_s: u64 = std::env::var("RR_LISTEN_S")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    println!("TxDone — listening {listen_s} s for echo/replies...");
    // Post-TX the clone's controller is unresponsive on SPI for a beat;
    // meshtasticd GPIO-polls only, then resumes SPI (§1.3-16). Hammering
    // it immediately wedges reads.
    std::thread::sleep(Duration::from_millis(
        std::env::var("RR_POSTTX_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2500),
    ));
    // This clone's SetRx timeout ticks expire far too fast; always arm
    // continuous RX and police the window in software (§1.3-16).
    enter_rx(&mut radio, rxen_pin, u32::MAX).context("rx")?;
    let deadline = Instant::now() + Duration::from_secs(listen_s);
    let mut poll_n: u32 = 0;
    while Instant::now() < deadline {
        let irq = radio.irq_status().unwrap_or(0);
        if std::env::var("RR_DEBUG_IRQ").is_ok() && poll_n.is_multiple_of(25) {
            let st = radio.get_status().unwrap_or(0);
            println!(
                "  poll irq={irq:#06x} status={st:#04x} mode={:#04x}",
                st & 0x70
            );
        }
        poll_n += 1;
        if irq & IRQ_TIMEOUT != 0 {
            radio.clear_irq(IRQ_TIMEOUT).ok();
        }
        if irq & IRQ_RX_DONE != 0 {
            radio.standby_rc().ok();
            radio.clear_irq(rustmesh_sx1262::IRQ_ALL).ok();
            {
                let (len, offset) = radio.rx_buffer_status().unwrap_or((0, 0));
                let dbg = std::env::var("RR_DEBUG_IRQ").is_ok();
                if dbg {
                    let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
                    let mut fxr = |a: u16, n: usize| match radio.read_register(a, n) {
                        Ok(b) => format!("{a:#06x}={}", hex::encode(&b)),
                        Err(_) => format!("{a:#06x}=err"),
                    };
                    println!(
                        "  regs {} {} {} {} {} {}",
                        fxr(0x0904, 4),
                        fxr(0x076C, 4),
                        fxr(0x0749, 4),
                        fxr(0x0440, 10),
                        fxr(0x0430, 6),
                        fxr(0x0770, 4),
                    );
                    let dump = if len > 0 {
                        radio
                            .read_buffer(offset, len as usize)
                            .map(|v| hex::encode(&v))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    println!("  rxdone len={len} off={offset:#04x} rssi={rssi} snr={snr4} {dump}");
                }
                if len > 0 {
                    if let Ok(f) = radio.read_buffer(offset, len as usize) {
                        if let Some(rh) = RadioHeader::decode(&f) {
                            let echo = rh.from == my && rh.id == id;
                            println!(
                                "  {} from={:08X} id={:08X} hop={}",
                                if echo { "ECHO" } else { "rx  " },
                                rh.from,
                                rh.id,
                                rh.hop_limit
                            );
                            if echo {
                                println!("[PASS] loopback echo received");
                                return Ok(());
                            }
                        }
                    }
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("[INFO] no echo heard (normal if the antenna is radiating into free space)");
    Ok(())
}

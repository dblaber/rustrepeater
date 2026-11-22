//! rustrepeater Phase-1 repeater: one CH341/SX1262, one Meshtastic slot.
//!
//! Modes: `run` (relay), `monitor` (RX dump), `tx-test` (transmit one
//! frame, then listen for its echo).

mod config;

mod hex {
    pub fn encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rr_ch341::{Ch341, Pin};
use rr_core::airtime::{airtime_ms, AirtimeParams, DutyBudget};
use rr_core::dedup::SeenCache;
use rr_core::queue::{Priority, TxItem, TxQueue};
use rr_core::wire::meshtastic::{rebroadcast_verdict, RadioHeader, Verdict, BROADCAST, HEADER_LEN};
use rr_sx1262::{
    LoRaParams, LoraBus, Sx1262, IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT,
};

use config::Config;

// ---------------------------------------------------------------------------
// CH341 -> LoraBus adapter (mirrors the verified rr-spike bring-up exactly).
// ---------------------------------------------------------------------------

struct Ch341Bus {
    dev: Ch341,
}

impl LoraBus for Ch341Bus {
    fn delay_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn gpio_dir(&mut self, pin: Pin, output: bool) -> Result<(), rr_sx1262::BusError> {
        self.dev
            .gpio_set_dir(pin, output)
            .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))
    }
    fn gpio_write(&mut self, pin: Pin, value: bool) -> Result<(), rr_sx1262::BusError> {
        self.dev
            .gpio_set(pin, value)
            .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))
    }
    fn gpio_read(&mut self, pin: Pin) -> Result<bool, rr_sx1262::BusError> {
        self.dev
            .gpio_get(pin)
            .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))
    }

    fn frame(
        &mut self,
        _cs: Pin,
        out: &[u8],
        read_len: usize,
    ) -> Result<Vec<u8>, rr_sx1262::BusError> {
        // CS is owned by the transport: rr-ch341::spi_frame brackets every
        // frame with a GPIO0 low->high toggle (commands latch on the CS
        // rising edge, PLAN §1.3-15). The bit-bang detour for odd opcodes
        // is retired — the "LSB glitch" was really the missing toggle.
        self.dev
            .spi_frame(out, read_len)
            .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Radio setup
// ---------------------------------------------------------------------------

fn node_id(cfg: &Config) -> Option<u32> {
    cfg.device.node_id.as_deref().map(|s| {
        u32::from_str_radix(
            s.trim().trim_start_matches("0x").trim_start_matches("X"),
            16,
        )
        .unwrap_or(0)
    })
}

fn lora_params(cfg: &Config) -> LoRaParams {
    LoRaParams {
        freq_hz: cfg.slot.freq_hz,
        bw_khz: cfg.slot.bw_khz,
        sf: cfg.slot.sf,
        cr: cfg.slot.cr,
        preamble: cfg.slot.preamble,
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word: cfg.slot.sync_word,
    }
}

/// Bring-up mirroring the meshtasticd/RadioLib wire trace byte-for-byte
/// (PLAN §1.3-15). The odd `raw_cmd` entries are RadioLib/clone commands
/// with no datasheet mapping; they are kept verbatim because this exact
/// sequence is the only one proven to produce mesh-audible TX on this
/// bench. Unknown opcodes are no-ops on genuine Semtech silicon.
fn open_radio(cfg: &Config) -> Result<Sx1262<Ch341Bus>> {
    if cfg.radio.tx_power_dbm > 22 {
        anyhow::bail!("tx_power_dbm must be <= 22 for the HP PA");
    }
    let usb = &cfg.radio.usb;
    let dev = Ch341::open(
        usb.vid.unwrap_or(0x1A86),
        usb.pid.unwrap_or(0x5512),
        usb.bus,
        usb.address,
    )
    .context("opening CH341")?;
    let pins = cfg.radio.pins.clone();
    let mut bus = Ch341Bus { dev };
    // RXEN (FEM RX-enable): output, LOW through bring-up and TX; HIGH is
    // only asserted by enter_rx (§1.3-15).
    bus.gpio_dir(pins.rxen, true)
        .and_then(|()| bus.gpio_write(pins.rxen, false))
        .map_err(|e| anyhow::anyhow!("rxen: {e}"))?;
    let mut radio = Sx1262::new(bus, pins.cs, pins.reset, pins.busy)
        .map_err(|e| anyhow::anyhow!("radio init: {e}"))?;
    radio.sf_bias = std::env::var("RR_SF_BIAS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(cfg.radio.sf_bias);
    radio.reset().context("reset")?;
    radio.standby_rc().context("standby")?;
    radio.raw_cmd(0x00, &[]).ok(); // trace line 6: bare 0x00 byte, verbatim
    radio.standby_rc().context("standby2")?;
    let _ = radio.read_register(0x0320, 16); // GetDeviceVersions (info)
    let _ = radio.error_status();
    radio.raw_cmd(0x07, &[0x00, 0x00]).context("0x07")?;
    // SetDio3TcxoMode verbatim RadioLib bytes; TCXO is mandatory here (§1.3-4).
    radio
        .raw_cmd(0x97, &[0x02, 0x00, 0x01, 0x40])
        .context("tcxo")?;
    std::thread::sleep(Duration::from_millis(100)); // oscillator settle
    radio.set_buffer_base(0x00, 0x00).context("buf base")?;
    radio.set_lora().context("packet type")?;
    radio.raw_cmd(0x93, &[0x20]).ok(); // clone-only (trace line 42)
    radio.raw_cmd(0x88, &[0x03, 0x16, 0x0A, 0, 0, 0, 0]).ok(); // clone-only (45)
    radio.raw_cmd(0x02, &[0x43, 0xFF]).ok(); // ClearIRQ, RadioLib mask
    radio.set_irq(0).context("irq clear")?;
    radio.raw_cmd(0x89, &[0x7F]).ok(); // Calib — never gate bring-up on it (§1.3-5)
    radio.set_regulator_dc_dc().context("regulator")?;
    let filler = |r: &mut Sx1262<Ch341Bus>| r.raw_cmd(0x11, &[0x00, 0x00]);
    filler(&mut radio).ok(); // 0x11 spam — RadioLib emits it between ops
    radio.set_modulation_raw(9, 0x06, 1, 0).context("mod1")?;
    filler(&mut radio).ok();
    radio
        .write_register(0x0740, &[0x24, 0xB4])
        .context("reg740")?;
    filler(&mut radio).ok();
    radio_pkt_cycle(&mut radio)?;
    radio.write_register(0x08E7, &[0x18]).context("reg8E7")?;
    radio.set_dio2_rf_switch().context("dio2")?;
    radio_pkt_cycle(&mut radio)?;
    radio.set_modulation_raw(11, 0x06, 1, 0).ok();
    filler(&mut radio).ok();
    radio.set_modulation_raw(11, 0x05, 1, 0).context("mod2")?; // LongFast
    radio.raw_cmd(0x98, &[0xE1, 0xE9]).ok(); // CalibImage 902-928 MHz (never gate)
    radio
        .set_rf_frequency(cfg.slot.freq_hz)
        .context("frequency")?;
    let _ = radio.read_register(0x08D8, 2);
    radio.write_register(0x08D8, &[0xDE]).ok();
    let _ = radio.read_register(0x08E7, 2);
    radio.set_pa_hp22().context("pa")?;
    radio.write_register(0x08E7, &[0x18]).ok();
    radio.write_register(0x08E7, &[0x38]).ok();
    radio.set_dio2_rf_switch().ok();
    radio.set_rx_gain_boosted().context("rx gain")?;
    let _ = radio.read_register(0x08B5, 2);
    radio.write_register(0x08B5, &[0x05]).ok(); // RC64 errata (§1.3-8)
    let _ = radio.read_register(0x08B5, 2);
    filler(&mut radio).ok();
    radio_pkt_cycle(&mut radio)?;
    radio.standby_rc().ok();
    radio.standby_rc().ok();
    radio
        .set_lora_params(&lora_params(cfg))
        .context("modem params")?;
    Ok(radio)
}

/// The 0x0736 read/write + SetPacketParams(255) cycle RadioLib repeats
/// several times during bring-up (§1.3-15).
fn radio_pkt_cycle(r: &mut Sx1262<Ch341Bus>) -> Result<()> {
    r.raw_cmd(0x11, &[0x00, 0x00]).ok();
    let _ = r.read_register(0x0736, 2);
    r.write_register(0x0736, &[0x0D]).ok();
    r.raw_cmd(0x8C, &[0x00, 0x10, 0x00, 0xFF, 0x01, 0x00]).ok(); // preamble 16, explicit, len 255, CRC on, IQ normal
    Ok(())
}

/// Enter RX with the FEM switched to the RX port (RXEN high).
fn enter_rx(radio: &mut Sx1262<Ch341Bus>, rxen: Pin, timeout_ms: u32) -> Result<()> {
    radio
        .bus()
        .gpio_write(rxen, true)
        .map_err(|e| anyhow::anyhow!("rxen rx: {e}"))?;
    radio.set_rx(timeout_ms).map_err(|e| anyhow::anyhow!("{e}"))
}

// ---------------------------------------------------------------------------
// Repeater
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stats {
    rx: u64,
    relayed: u64,
    dup: u64,
    skipped: u64,
    budget_drops: u64,
    tx_err: u64,
    crc_err: u64,
}

fn airtime_of(cfg: &Config, frame_len: usize) -> Duration {
    let ms = airtime_ms(
        frame_len,
        &AirtimeParams {
            sf: cfg.slot.sf,
            bw_khz: cfg.slot.bw_khz,
            cr: cfg.slot.cr,
            preamble: cfg.slot.preamble,
            crc: true,
            ldro: (1_000_000u64 << cfg.slot.sf) / (cfg.slot.bw_khz as u64 * 1000) >= 16_000,
            explicit_header: true,
        },
    );
    Duration::from_secs_f64(ms / 1000.0)
}

fn tx_frame(
    radio: &mut Sx1262<Ch341Bus>,
    irq_pin: Pin,
    rxen_pin: Pin,
    frame: &[u8],
    airtime: Duration,
) -> Result<()> {
    // TX burst, byte-exact vs the meshtasticd wire trace (§1.3-15).
    radio
        .raw_cmd(0x08, &[0x02, 0x01, 0x00, 0x01, 0, 0, 0, 0]) // SetIRQ: TxDone|Timeout
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .set_buffer_base(0x00, 0x00)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .set_payload_len(frame.len() as u8)
        .map_err(|e| anyhow::anyhow!("pkt len: {e}"))?;
    radio
        .write_buffer(0x00, frame)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .raw_cmd(0x02, &[0x43, 0xFF]) // ClearIRQ, RadioLib mask
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let _ = radio.read_register(0x0889, 2); // PA ramp read (RadioLib)
    let _ = radio.get_status();
    radio.raw_cmd(0x11, &[0x00, 0x00]).ok();
    radio.write_register(0x0889, &[0x04]).ok(); // PA ramp write
                                                // RXEN (GPIO1) is the FEM RX-enable: RadioLib drives it LOW for the TX
                                                // burst, high again in RX idle (§1.3-15) — the FEM otherwise feeds the
                                                // PA into the RX port.
    radio
        .bus()
        .gpio_write(rxen_pin, false)
        .map_err(|e| anyhow::anyhow!("rxen tx: {e}"))?;
    let guard_ms = (airtime.as_millis() as u32) + 500;
    radio.set_tx_md().map_err(|e| anyhow::anyhow!("{e}"))?;
    // Poll DIO1 over USB while in TX mode (SPI reads are invalid there).
    let deadline = Instant::now() + Duration::from_millis(guard_ms as u64 + 200);
    while Instant::now() < deadline {
        if radio.bus().gpio_read(irq_pin).unwrap_or(false) {
            // DIO1 pulsed: burst finished early (short packet or clone
            // variant that does fire TxDone).
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    radio
        .bus()
        .gpio_write(rxen_pin, true)
        .map_err(|e| anyhow::anyhow!("rxen rx: {e}"))?;
    radio.standby_rc().map_err(|e| anyhow::anyhow!("{e}"))?;
    let irq = radio.irq_status().map_err(|e| anyhow::anyhow!("{e}"))?;
    radio.clear_irq(IRQ_ALL).ok();
    // Restore RX expectation (RadioLib re-arms max length for RX).
    radio.set_payload_len(0xFF).ok();
    // This clone does not latch TxDone after a full TX burst and reports
    // benign clock/rc error bits post-PA (0xA200 observed while the packet
    // was heard by three gateways, §1.3-16); meshtasticd likewise relies on
    // the deterministic airtime guard. Completion = guard elapsed (or DIO1
    // pulse), never the IRQ register.
    let _ = irq;
    Ok(())
}

fn relay_run(cfg: &Config, monitor: bool) -> Result<()> {
    let mut radio = open_radio(cfg)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let my_id = node_id(cfg);
    let mut seen = SeenCache::new(
        cfg.relay.seen_capacity,
        Duration::from_secs(cfg.relay.seen_ttl_s),
    );
    let (window, pct) = cfg.duty.budget();
    let mut budget = DutyBudget::new(window, pct);
    let mut queue = TxQueue::new(cfg.relay.queue_depth);
    let chan = match &cfg.channel {
        Some(c) => {
            let psk = c.psk()?;
            let h = rr_core::wire::meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk);
            println!("channel {:?} hash={h:02X} — RX decryption armed", c.name);
            Some((h, psk))
        }
        None => None,
    };
    let mut stats = Stats::default();
    let started = Instant::now();
    let mut last_report = started;

    println!(
        "[{}] {} MHz SF{}/{}k CR{} — relay backoff {} ms, budget {}%/{} s{}",
        cfg.slot.name,
        cfg.slot.freq_hz,
        cfg.slot.sf,
        cfg.slot.bw_khz,
        cfg.slot.cr,
        cfg.relay.backoff_ms,
        pct,
        cfg.duty.window_s,
        if monitor { " [monitor]" } else { "" }
    );

    enter_rx(&mut radio, rxen_pin, u32::MAX).context("enter RX")?;

    loop {
        let now = Instant::now();

        // TX first: queued relays whose backoff elapsed.
        if let Some(item) = queue.pop_ready(now) {
            match tx_frame(&mut radio, irq_pin, rxen_pin, &item.frame, item.airtime) {
                Ok(()) => stats.relayed += 1,
                Err(e) => {
                    stats.tx_err += 1;
                    eprintln!("TX failed: {e}");
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
        }

        // meshtasticd-style: RX stays armed continuously and GetIRQ is
        // polled over SPI while in RX — proven on this clone by the
        // meshtasticd wire trace (the old "SPI reads are garbage in RX"
        // note predates the CS fix, PLAN §1.3-15/16). IRQ bits are a
        // latch, not an edge, so a 20 ms poll cannot miss events.
        let irq = match radio.irq_status() {
            Ok(v) => v,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if irq & IRQ_TIMEOUT != 0 {
            // RX window expired / stray timeout bits (§1.3-12); clear and
            // stay in RX.
            radio.clear_irq(IRQ_TIMEOUT).ok();
        }
        if irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0 {
            if last_report.elapsed() >= Duration::from_secs(30) {
                last_report = Instant::now();
                println!(
                    "t={}s rx={} crc={} relayed={} dup={} skip={} budget_drops={} tx_err={} q={}",
                    started.elapsed().as_secs(),
                    stats.rx,
                    stats.crc_err,
                    stats.relayed,
                    stats.dup,
                    stats.skipped,
                    stats.budget_drops,
                    stats.tx_err,
                    queue.len()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }

        // RX event: leave RX for buffer access.
        radio.standby_rc().ok();
        radio.clear_irq(IRQ_ALL).ok();

        if irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
            stats.crc_err += 1;
            let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
            let (blen, bptr) = radio.rx_buffer_status().unwrap_or((0, 0));
            let dump = if blen > 0 {
                radio
                    .read_buffer(bptr, blen as usize)
                    .map(|v| hex::encode(&v))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            println!(
                "  phy-err irq={irq:#06X} rssi={rssi} snr={:.2} buf={blen}@{bptr:#04X} {dump}",
                f64::from(snr4) / 4.0
            );
        } else if irq & IRQ_RX_DONE != 0 {
            let (len, offset) = radio.rx_buffer_status().unwrap_or((0, 0));
            let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
            if std::env::var("RR_DEBUG_IRQ").is_ok() {
                let raw = radio.read_buffer(0, 64).unwrap_or_default();
                let pstat = radio.read_register(0x0440, 12).unwrap_or_default();
                let bank = radio.read_register(0x0760, 16).unwrap_or_default();
                for (tag, off) in [("o0", 0usize), ("o4", 4)] {
                    if let Some(h) = raw.get(off..).and_then(RadioHeader::decode) {
                        println!(
                            "    {tag}: from={:08X} to={:08X} id={:08X} hop={}",
                            h.from, h.to, h.id, h.hop_limit
                        );
                    }
                }
                println!(
                    "  RXDUMP len={len} off={offset:#04x} rssi={rssi} snr4={snr4}\n    buf={}\n    p440={}\n    bank760={}",
                    hex::encode(&raw),
                    hex::encode(&pstat),
                    hex::encode(&bank),
                );
            }
            if len > 0 {
                match radio.read_buffer(offset, len as usize) {
                    Ok(frame) => {
                        stats.rx += 1;
                        handle_rx(
                            cfg,
                            my_id,
                            chan.as_ref(),
                            &mut seen,
                            &mut budget,
                            &mut queue,
                            &mut stats,
                            &frame,
                            rssi,
                            snr4,
                            monitor,
                        );
                    }
                    Err(e) => eprintln!("read_buffer: {e}"),
                }
            }
        } else if irq & IRQ_TIMEOUT != 0 {
            // RX window expired; nothing to do but re-arm below.
        } else if irq == 0 {
            // spurious edge (glitch during standby) — ignore.
        }
        enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_rx(
    cfg: &Config,
    my_id: Option<u32>,
    chan: Option<&(u8, Vec<u8>)>,
    seen: &mut SeenCache,
    budget: &mut DutyBudget,
    queue: &mut TxQueue,
    stats: &mut Stats,
    frame: &[u8],
    rssi: i8,
    snr4: i8,
    monitor: bool,
) {
    let Some(h) = RadioHeader::decode(frame) else {
        println!("  rx {} B rssi={rssi} (no header)", frame.len());
        return;
    };
    println!(
        "  rx from={:08X} to={:08X} id={:08X} hop={}/{} ch={:02X} len={} rssi={} snr={:.2}",
        h.from,
        h.to,
        h.id,
        h.hop_limit,
        h.hop_start,
        h.channel_hash,
        frame.len(),
        rssi,
        f64::from(snr4) / 4.0,
    );
    if let Some((hash, psk)) = chan {
        if h.channel_hash == *hash && frame.len() > HEADER_LEN {
            use rr_core::wire::meshtastic::crypto::{data_decode, encrypt_channel};
            let plain = encrypt_channel(psk, h.from, h.id, &frame[HEADER_LEN..]);
            if let Some((portnum, payload)) = data_decode(&plain) {
                let text = String::from_utf8_lossy(&payload);
                println!("    dec portnum={portnum} {:?}", text.trim_end());
            }
        }
    }
    if monitor {
        return;
    }
    match rebroadcast_verdict(&h, my_id) {
        Verdict::Skip => stats.skipped += 1,
        Verdict::Relay => {
            let now = Instant::now();
            if !seen.check_and_record(h.from, h.id, now) {
                stats.dup += 1;
                return;
            }
            let mut out = frame.to_vec();
            let relay = RadioHeader {
                hop_limit: h.hop_limit - 1,
                relay_node: my_id.map_or(h.relay_node, |id| id as u8),
                next_hop: 0,
                ..h
            };
            out[..HEADER_LEN].copy_from_slice(&relay.encode());
            let airtime = airtime_of(cfg, out.len());
            if !budget.try_consume(airtime, now) {
                stats.budget_drops += 1;
                return;
            }
            queue.push(TxItem {
                priority: Priority::Relay,
                frame: out,
                airtime,
                not_before: now + Duration::from_millis(cfg.relay.backoff_ms),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// tx-test: send one frame, then listen for the echo (PA->RX self-hear or a
// real mesh node re-transmitting it).
// ---------------------------------------------------------------------------

fn tx_test(cfg: &Config) -> Result<()> {
    let mut radio = open_radio(cfg)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let my = node_id(cfg).unwrap_or(0xF00D_1A2B);
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes();
    let (hash, payload) = match &cfg.channel {
        Some(ch) => {
            let psk = ch.psk()?;
            let text = std::env::var("RR_TEXT").unwrap_or_else(|_| "rustrepeater bench tx".into());
            let plain = rr_core::wire::meshtastic::crypto::data_packet(1, text.as_bytes());
            println!(
                "encrypted channel {:?} hash={:02X} (psk {}B)",
                ch.name,
                rr_core::wire::meshtastic::crypto::channel_hash(ch.name.as_bytes(), &psk),
                psk.len()
            );
            (
                rr_core::wire::meshtastic::crypto::channel_hash(ch.name.as_bytes(), &psk),
                rr_core::wire::meshtastic::crypto::encrypt_channel(&psk, my, id, &plain),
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
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&payload);
    let airtime = airtime_of(cfg, frame.len());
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
            radio.clear_irq(IRQ_ALL).ok();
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

// ---------------------------------------------------------------------------

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = "run";
    let mut path = "rustrepeater.toml".to_string();
    for a in args.iter().skip(1) {
        match a.as_str() {
            "run" | "monitor" | "tx-test" => mode = a,
            "-h" | "--help" => {
                println!("usage: rustrepeater [run|monitor|tx-test] [config.toml]");
                return Ok(());
            }
            _ => path = a.clone(),
        }
    }
    let cfg = config::load(std::path::Path::new(&path))?;
    match mode {
        "monitor" => relay_run(&cfg, true),
        "tx-test" => tx_test(&cfg),
        _ => relay_run(&cfg, false),
    }
}

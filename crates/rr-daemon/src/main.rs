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
    LoRaParams, LoraBus, Sx1262, IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE,
    IRQ_TIMEOUT, IRQ_TX_DONE,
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
        cs: Pin,
        out: &[u8],
        read_len: usize,
    ) -> Result<Vec<u8>, rr_sx1262::BusError> {
        // CH341 0xA8 stream mode corrupts the first byte's LSB on hosts with
        // the glitch, so odd opcodes (and GetStatus, which answers one clock
        // early) go through UIO bit-bang; everything else streams. Reads via
        // bit-bang discard the first (stale) sample.
        const SCK: Pin = 3;
        const MOSI: Pin = 5;
        const MISO: Pin = 7;
        let bang = out.first().is_some_and(|b| b & 1 != 0 || *b == 0xC0);
        self.gpio_write(cs, false)?;
        let r = if !bang {
            self.dev
                .spi_frame(out, read_len)
                .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))
        } else {
            self.dev
                .bit_bang_bytes(SCK, MOSI, out)
                .map_err(|e| rr_sx1262::BusError::Io(e.to_string()))?;
            if read_len == 0 {
                Ok(Vec::new())
            } else {
                let mut raw = Vec::with_capacity(read_len + 1);
                for _ in 0..read_len + 1 {
                    let mut byte = 0u8;
                    for i in (0..8).rev() {
                        self.gpio_write(SCK, true)?;
                        if self.gpio_read(MISO)? {
                            byte |= 1 << i;
                        }
                        self.gpio_write(SCK, false)?;
                    }
                    raw.push(byte);
                }
                Ok(raw[1..].to_vec())
            }
        };
        self.gpio_write(cs, true)?;
        r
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
        payload_len: 0,
        crc: true,
        invert_iq: false,
        sync_word: cfg.slot.sync_word,
    }
}

/// Bring-up order verified on this board (see PLAN.md §1.3): no calibration,
/// TCXO 1.8 V + settle before any RF mode.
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
    bus.gpio_dir(pins.rxen, true)
        .and_then(|()| bus.gpio_write(pins.rxen, true))
        .map_err(|e| anyhow::anyhow!("rxen: {e}"))?;
    let mut radio = Sx1262::new(bus, pins.cs, pins.reset, pins.busy)
        .map_err(|e| anyhow::anyhow!("radio init: {e}"))?;
    radio.sf_bias = std::env::var("RR_SF_BIAS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(cfg.radio.sf_bias);
    radio.reset().context("reset")?;
    radio.standby_rc().context("standby")?;
    radio.set_lora().context("packet type")?;
    radio.set_dio3_tcxo_voltage(0x02).context("dio3 tcxo")?;
    std::thread::sleep(Duration::from_millis(100)); // oscillator settle
    radio.set_regulator_dc_dc().context("regulator")?;
    radio.set_dio2_rf_switch().context("dio2 rf switch")?;
    radio.fix_resistance_antenna().ok();
    radio.standby_xtal().context("standby xtal")?;
    radio
        .set_rf_frequency(cfg.slot.freq_hz)
        .context("frequency")?;
    radio.set_buffer_base(0x00, 0x80).context("buffer base")?;
    radio.set_pa_hp22().context("pa")?;
    radio.set_lora_params(&lora_params(cfg)).context("modem")?;
    radio.fix_rx_sensitivity().context("rx sensitivity fix")?;
    if let Ok(sw) = std::env::var("RR_SYNC") {
        let v = u16::from_str_radix(&sw, 16).unwrap_or(0);
        radio
            .write_register(0x0944, &[(v >> 8) as u8, v as u8])
            .context("sync word")?;
        println!("sync word set to {v:#06X}");
    }
    radio.clear_irq(IRQ_ALL).ok();
    radio
        .set_irq(IRQ_RX_DONE | IRQ_TX_DONE | IRQ_TIMEOUT | IRQ_CRC_ERROR | IRQ_HEADER_ERROR)
        .context("irq mask")?;
    Ok(radio)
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
            ldro: cfg.slot.sf >= 11, // LDRO when symbols >= 16 ms (LongFast)
            explicit_header: true,
        },
    );
    Duration::from_secs_f64(ms / 1000.0)
}

fn tx_frame(
    radio: &mut Sx1262<Ch341Bus>,
    irq_pin: Pin,
    frame: &[u8],
    airtime: Duration,
) -> Result<()> {
    radio
        .clear_irq(IRQ_ALL)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .write_buffer(0x00, frame)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let guard_ms = (airtime.as_millis() as u32) + 500;
    radio.set_tx(guard_ms).map_err(|e| anyhow::anyhow!("{e}"))?;
    // Poll DIO1 over USB while in TX mode (SPI reads are invalid there).
    let deadline = Instant::now() + Duration::from_millis(guard_ms as u64 + 200);
    while Instant::now() < deadline {
        if radio.bus().gpio_read(irq_pin).unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    radio.standby_rc().map_err(|e| anyhow::anyhow!("{e}"))?;
    let irq = radio.irq_status().map_err(|e| anyhow::anyhow!("{e}"))?;
    radio.clear_irq(IRQ_ALL).ok();
    if irq & IRQ_TX_DONE != 0 {
        Ok(())
    } else {
        Err(anyhow::anyhow!("TX incomplete, irq={irq:#06X}"))
    }
}

fn relay_run(cfg: &Config, monitor: bool) -> Result<()> {
    let mut radio = open_radio(cfg)?;
    let irq_pin = cfg.radio.pins.irq;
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

    radio
        .set_rx((cfg.relay.rx_timeout_s * 1000) as u32)
        .context("enter RX")?;

    loop {
        let now = Instant::now();

        // TX first: queued relays whose backoff elapsed.
        if let Some(item) = queue.pop_ready(now) {
            match tx_frame(&mut radio, irq_pin, &item.frame, item.airtime) {
                Ok(()) => stats.relayed += 1,
                Err(e) => {
                    stats.tx_err += 1;
                    eprintln!("TX failed: {e}");
                }
            }
            radio.set_rx((cfg.relay.rx_timeout_s * 1000) as u32).ok();
        }

        // DIO1 over USB; ~1 ms poll interval is well inside SF11 symbols.
        let irq_high = radio.bus().gpio_read(irq_pin).unwrap_or(false);
        if !irq_high {
            if monitor || !queue.is_empty() {
                // periodic stats every 30 s
            }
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
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }

        // IRQ edge: leave RX (SPI access forbidden during RX).
        radio.standby_rc().ok();
        let irq = radio.irq_status().unwrap_or(0);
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
        radio.set_rx((cfg.relay.rx_timeout_s * 1000) as u32).ok();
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
    let my = node_id(cfg).unwrap_or(0xF00D_1A2B);
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes();
    let (hash, payload) = match &cfg.channel {
        Some(ch) => {
            let psk = ch.psk()?;
            let plain = rr_core::wire::meshtastic::crypto::data_packet(1, b"rustrepeater bench tx");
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
    tx_frame(&mut radio, irq_pin, &frame, airtime).context("tx")?;
    println!("TxDone — listening 5 s for echo...");
    radio.set_rx(5000).context("rx")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if radio.bus().gpio_read(irq_pin).unwrap_or(false) {
            radio.standby_rc().ok();
            let irq = radio.irq_status().unwrap_or(0);
            radio.clear_irq(IRQ_ALL).ok();
            if irq & IRQ_RX_DONE != 0 {
                let (len, offset) = radio.rx_buffer_status().unwrap_or((0, 0));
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
            radio.set_rx(1000).ok();
        }
        std::thread::sleep(Duration::from_millis(1));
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

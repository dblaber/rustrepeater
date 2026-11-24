//! Relay engine: the run/monitor main loop and per-frame RX handling.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rr_core::airtime::DutyBudget;
use rr_core::dedup::SeenCache;
use rr_core::queue::{Priority, TxItem, TxQueue};
use rr_meshtastic::{crypto, rebroadcast_verdict, RadioHeader, Verdict, BROADCAST, HEADER_LEN};
use rr_sx1262::{IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

use crate::config::{Config, Slot};
use crate::hex;
use crate::server;
use rr_radio::Ch341Bus;
use rr_radio::{airtime_of, enter_rx, open_radio, tx_frame};
use rr_sx1262::LoRaParams;
use rr_sx1262::Sx1262;

#[derive(Default)]
pub struct Stats {
    pub rx: u64,
    pub relayed: u64,
    pub dup: u64,
    pub skipped: u64,
    pub budget_drops: u64,
    pub tx_err: u64,
    pub crc_err: u64,
    pub mc_raw: u64,
    pub mc_dup: u64,
    pub slot_switches: u64,
}

fn slot_params(s: &Slot) -> LoRaParams {
    LoRaParams {
        freq_hz: s.freq_hz,
        bw_khz: s.bw_khz,
        sf: s.sf,
        cr: s.cr,
        preamble: s.preamble,
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word: s.sync_word,
        ldro_override: s.ldro(),
    }
}

/// Re-apply one slot's air parameters and arm RX (time-sliced scan; CAD
/// is dead on this clone, §1.3-17). ~10-15 ms over USB incl. freq lock.
fn apply_slot(radio: &mut rr_sx1262::Sx1262<rr_radio::Ch341Bus>, rxen: u8, s: &Slot) -> Result<()> {
    radio.standby_rc().context("slot standby")?;
    radio.set_rf_frequency(s.freq_hz).context("slot freq")?;
    radio
        .set_lora_params(&slot_params(s))
        .context("slot params")?;
    enter_rx(radio, rxen, u32::MAX).context("slot rx")
}

pub fn relay_run(cfg: &Config, monitor: bool) -> Result<()> {
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let my_id = cfg.node_id();
    let mut seen = SeenCache::new(
        cfg.relay.seen_capacity,
        Duration::from_secs(cfg.relay.seen_ttl_s),
    );
    let mut mc_seen =
        rr_meshcore::relay::SeenRing::new(cfg.relay.seen_capacity, cfg.relay.seen_ttl_s);
    if let Some(path) = &cfg.state.path {
        let st = crate::state::load(path);
        let unix = crate::state::unix_now();
        seen.restore(&st.seen, Instant::now(), unix);
        println!(
            "state restored from {path}: {} seen entries, {} events",
            st.seen.len(),
            st.log.len()
        );
    }
    let (window, pct) = cfg.duty.budget();
    let mut budget = DutyBudget::new(window, pct);
    let mut queue = TxQueue::new(cfg.relay.queue_depth);
    let chan = match &cfg.channel {
        Some(c) => {
            let psk = c.psk()?;
            let h = rr_meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk);
            println!("channel {:?} hash={h:02X} — RX decryption armed", c.name);
            Some((h, psk))
        }
        None => None,
    };
    let mc_chans = load_mc_channels(cfg)?;
    if !mc_chans.is_empty() {
        let names: Vec<&str> = mc_chans.iter().map(|c| c.name.as_str()).collect();
        println!("mc channels armed for RX decrypt: {}", names.join(", "));
    }
    let plan = cfg.scan_plan();
    let shared = Arc::new(server::Shared::new(
        plan.iter().map(|s| slot_row(s)).collect(),
    ));
    if let Some(port) = cfg.server.port {
        server::start(port, shared.clone())
            .unwrap_or_else(|e| eprintln!("companion socket disabled: {e}"));
    }
    let shared: Option<&server::Shared> = Some(&shared);
    let mut stats = Stats::default();
    let started = Instant::now();
    let mut last_report = started;

    let multi = plan.len() > 1;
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
    if multi {
        let list: Vec<String> = plan
            .iter()
            .map(|s| {
                format!(
                    "{}@{} SF{}/{}k sw={:#05X} {}/{}ms",
                    s.name, s.freq_hz, s.sf, s.bw_khz, s.sync_word, s.protocol, s.dwell_ms
                )
            })
            .collect();
        println!("scan: {}", list.join(" | "));
    }

    let mut idx = 0usize;
    if multi {
        apply_slot(&mut radio, rxen_pin, plan[0]).context("enter slot 0")?;
    } else {
        enter_rx(&mut radio, rxen_pin, u32::MAX).context("enter RX")?;
    }
    let mut slot_deadline = Instant::now() + Duration::from_millis(plan[0].dwell_ms);

    loop {
        let now = Instant::now();

        // Companion-socket queued TX: one-shot frames between dwells
        // (the radio belongs to the engine; see server.rs).
        if let Some(req) = shared.as_ref().and_then(|s| s.take_tx()) {
            let line = tx_from_socket(cfg, &mut radio, rxen_pin, &req);
            match &line {
                Ok(l) => {
                    if let Some(s) = shared {
                        s.push_tx("tx", l);
                    }
                    println!("{l}");
                }
                Err(e) => {
                    stats.tx_err += 1;
                    let line = format!("  tx-err {}: {e}", req.protocol);
                    eprintln!("{line}");
                    if let Some(s) = shared {
                        s.push_tx("tx-err", &line);
                    }
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
            slot_deadline += Duration::from_millis(500);
            continue;
        }

        // TX first: queued relays whose backoff elapsed. Transmitting keeps
        // the current slot hot; the dwell is extended by the airtime cost.
        if let Some(item) = queue.pop_ready(now) {
            match tx_frame(&mut radio, irq_pin, rxen_pin, &item.frame, item.airtime) {
                Ok(()) => stats.relayed += 1,
                Err(e) => {
                    stats.tx_err += 1;
                    eprintln!("TX failed: {e}");
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
            slot_deadline += item.airtime + Duration::from_millis(cfg.relay.backoff_ms);
            continue;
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
                    "t={}s slot={} rx={} crc={} mc={} mc_dup={} relayed={} dup={} skip={} budget_drops={} tx_err={} q={} sw={}",
                    started.elapsed().as_secs(),
                    plan[idx].name,
                    stats.rx,
                    stats.crc_err,
                    stats.mc_raw,
                    stats.mc_dup,
                    stats.relayed,
                    stats.dup,
                    stats.skipped,
                    stats.budget_drops,
                    stats.tx_err,
                    queue.len(),
                    stats.slot_switches
                );
                if let Some(path) = &cfg.state.path {
                    let st = crate::state::StateFile {
                        seen: seen.snapshot(),
                        log: shared.map(|s| s.log_snapshot(100)).unwrap_or_default(),
                    };
                    if let Err(e) = crate::state::save(path, &st) {
                        eprintln!("state save failed: {e}");
                    }
                }
            }
            // Time-sliced scan: switch on dwell expiry while the slot is
            // idle (never mid-packet — we only get here with no IRQ event).
            if multi && Instant::now() >= slot_deadline {
                idx = (idx + 1) % plan.len();
                stats.slot_switches += 1;
                apply_slot(&mut radio, rxen_pin, plan[idx])?;
                slot_deadline = Instant::now() + Duration::from_millis(plan[idx].dwell_ms);
                if std::env::var("RR_DEBUG_IRQ").is_ok() {
                    println!("  slot-> {} ({})", plan[idx].name, plan[idx].protocol);
                }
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
            emit(
                shared,
                "phy",
                format!(
                    "  phy-err irq={irq:#06X} rssi={rssi} snr={:.2} buf={blen}@{bptr:#04X} {dump}",
                    f64::from(snr4) / 4.0
                ),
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
                            &spec,
                            cfg.relay.backoff_ms,
                            my_id,
                            chan.as_ref(),
                            &mc_chans,
                            &mut mc_seen,
                            shared,
                            &plan[idx].protocol,
                            &mut seen,
                            &mut budget,
                            &mut queue,
                            &mut stats,
                            &frame,
                            rssi,
                            snr4,
                            monitor,
                        );
                        if let Some(s) = shared {
                            s.set_stats(server::StatsView {
                                rx: stats.rx,
                                mc_raw: stats.mc_raw,
                                mc_dup: stats.mc_dup,
                                dup: stats.dup,
                                skip: stats.skipped,
                                relayed: stats.relayed,
                                tx_err: stats.tx_err,
                                crc_err: stats.crc_err,
                                slot_switches: stats.slot_switches,
                            });
                        }
                        // Caught a frame: extend this slot's dwell to catch
                        // the rest of a burst before scanning away.
                        if multi {
                            slot_deadline =
                                Instant::now() + Duration::from_millis(plan[idx].dwell_ms);
                        }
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

/// A [`McChannel`] resolved for RX: secret bytes plus the 1–2 plausible
/// on-air hash bytes (16-byte key hash, and for 32-byte secrets also the
/// full-secret hash).
struct McChan {
    name: String,
    secret: Vec<u8>,
    hashes: [u8; 2],
}

fn slot_row(s: &Slot) -> server::SlotRow {
    server::SlotRow {
        name: s.name.clone(),
        protocol: s.protocol.clone(),
        freq_hz: s.freq_hz,
        sf: s.sf,
        bw_khz: s.bw_khz,
        cr: s.cr,
        ldro: match s.ldro() {
            Some(true) => "on".into(),
            Some(false) => "off".into(),
            None => "auto".into(),
        },
        dwell_ms: s.dwell_ms,
    }
}

fn load_mc_channels(cfg: &Config) -> Result<Vec<McChan>> {
    cfg.mc_channels
        .iter()
        .map(|c| {
            let secret = c.secret()?;
            let (a, full) = rr_meshcore::channel::channel_hash_variants(&secret);
            let b = full.unwrap_or(a);
            Ok(McChan {
                name: c.name.clone(),
                secret,
                hashes: [a, b],
            })
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn handle_rx(
    spec: &rr_radio::RadioSpec,
    backoff_ms: u64,
    my_id: Option<u32>,
    chan: Option<&(u8, Vec<u8>)>,
    mc_chans: &[McChan],
    mc_seen: &mut rr_meshcore::relay::SeenRing,
    sink: Option<&server::Shared>,
    protocol: &str,
    seen: &mut SeenCache,
    budget: &mut DutyBudget,
    queue: &mut TxQueue,
    stats: &mut Stats,
    frame: &[u8],
    rssi: i8,
    snr4: i8,
    monitor: bool,
) {
    if protocol == "meshcore" {
        stats.mc_raw += 1;
        match rr_meshcore::Frame::parse(frame) {
            Some(f) => {
                let route = if f.is_flood() { "flood" } else { "direct" };
                // Packet-hash seen-ring = upstream `_tables->wasSeen(pkt)`:
                // suppress repeat hearings (flood propagation, re-heard
                // bursts) and count them instead of decoding again.
                let hash = rr_meshcore::packet_hash(f.payload_type(), f.payload);
                if !mc_seen.check_and_record(hash, crate::state::unix_now()) {
                    stats.mc_dup += 1;
                    emit(
                        sink,
                        "rx-mc",
                        format!("  mc dup {route} len={} rssi={rssi}", frame.len()),
                    );
                    return;
                }
                emit(
                    sink,
                    "rx-mc",
                    format!(
                        "  mc {} {route} hops={} ver={} len={} rssi={rssi} snr={:.2}",
                        f.type_name(),
                        f.path_hops(),
                        f.payload_ver(),
                        frame.len(),
                        f64::from(snr4) / 4.0
                    ),
                );
                if f.payload_type() == rr_meshcore::PT_GRP_TXT {
                    if let Some(&hb) = f.payload.first() {
                        for mc in mc_chans {
                            if mc.hashes.contains(&hb) {
                                if let Some(msg) =
                                    rr_meshcore::channel::decrypt_group_txt(&mc.secret, f.payload)
                                {
                                    emit(
                                        sink,
                                        "dec-mc",
                                        format!(
                                            "    dec [{}] {:?} (mac={}, ts={})",
                                            mc.name,
                                            msg.text.trim_end(),
                                            if msg.mac_ok { "ok" } else { "bad" },
                                            msg.timestamp
                                        ),
                                    );
                                }
                                break;
                            }
                        }
                    }
                } else if f.payload_type() == rr_meshcore::PT_ADVERT {
                    if let Some(a) = rr_meshcore::relay::parse_advert(f.payload) {
                        emit(
                            sink,
                            "dec-mc",
                            format!(
                                "    adv {} name={:?} lat={:?} lon={:?}",
                                rr_meshcore::relay::adv_type_name(a.adv_type),
                                a.name.as_deref(),
                                a.lat,
                                a.lon
                            ),
                        );
                    }
                }
            }
            None => {
                let head = hex::encode(&frame[..frame.len().min(24)]);
                emit(
                    sink,
                    "rx-mc",
                    format!("  mc {} B unparseable rssi={rssi} {head}", frame.len()),
                );
            }
        }
        return;
    }
    let Some(h) = RadioHeader::decode(frame) else {
        emit(
            sink,
            "rx-mt",
            format!("  rx {} B rssi={rssi} (no header)", frame.len()),
        );
        return;
    };
    emit(
        sink,
        "rx-mt",
        format!(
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
        ),
    );
    if let Some((hash, psk)) = chan {
        if h.channel_hash == *hash && frame.len() > HEADER_LEN {
            use rr_meshtastic::crypto::{data_decode, encrypt_channel};
            let plain = encrypt_channel(psk, h.from, h.id, &frame[HEADER_LEN..]);
            if let Some((portnum, payload)) = data_decode(&plain) {
                let text = String::from_utf8_lossy(&payload);
                emit(
                    sink,
                    "dec-mt",
                    format!("    dec portnum={portnum} {:?}", text.trim_end()),
                );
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
            let airtime = airtime_of(spec, out.len());
            if !budget.try_consume(airtime, now) {
                stats.budget_drops += 1;
                return;
            }
            queue.push(TxItem {
                priority: Priority::Relay,
                frame: out,
                airtime,
                not_before: now + Duration::from_millis(backoff_ms),
            });
        }
    }
}

/// Print a line and, when the companion socket is on, mirror it into the
/// shared event log.
fn emit(sink: Option<&server::Shared>, kind: &str, line: String) {
    println!("{line}");
    if let Some(s) = sink {
        s.push(kind, &line);
    }
}

/// Execute a companion-socket TX request: retune to the right slot, build
/// the frame (Meshtastic channel text or MeshCore group text), transmit.
fn tx_from_socket(
    cfg: &Config,
    radio: &mut Sx1262<Ch341Bus>,
    rxen: u8,
    req: &server::TxRequest,
) -> Result<String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    match req.protocol.as_str() {
        "meshcore" => {
            let mc = cfg
                .mc_channels
                .first()
                .context("no [[mc_channels]] configured for meshcore send")?;
            let secret = mc.secret()?;
            let slot = cfg
                .scan_plan()
                .into_iter()
                .find(|s| s.protocol == "meshcore")
                .context("no meshcore slot in the plan")?;
            let payload =
                rr_meshcore::channel::build_group_txt(&secret, "rustrepeater", &req.text, now);
            let frame = rr_meshcore::build_flood_frame(rr_meshcore::PT_GRP_TXT, &payload);
            let spec = cfg.slot_radio_spec(slot);
            let airtime = airtime_of(&spec, frame.len());
            radio.standby_rc().context("tx standby")?;
            radio.set_rf_frequency(slot.freq_hz).context("tx freq")?;
            radio
                .set_lora_params(&slot_params(slot))
                .context("tx params")?;
            tx_frame(radio, cfg.radio.pins.irq, rxen, &frame, airtime)?;
            Ok(format!(
                "  tx mc GRP_TXT [{}] {:?} len={} airtime={:?}",
                mc.name,
                req.text,
                frame.len(),
                airtime
            ))
        }
        "meshtastic" => {
            let ch = cfg
                .channel
                .as_ref()
                .context("no [channel] configured for meshtastic send")?;
            let psk = ch.psk()?;
            let spec = cfg.radio_spec();
            let slot = &cfg.slot;
            let my = cfg.node_id().unwrap_or(0xF00D_1A2B);
            let id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(42)
                .swap_bytes();
            let plain = crypto::data_packet(1, req.text.as_bytes());
            let payload = crypto::encrypt_channel(&psk, my, id, &plain);
            let h = RadioHeader {
                to: BROADCAST,
                from: my,
                id,
                hop_limit: 3,
                hop_start: 3,
                channel_hash: crypto::channel_hash(ch.name.as_bytes(), &psk),
                next_hop: 0,
                relay_node: my as u8,
            };
            let mut frame = h.encode().to_vec();
            frame.extend_from_slice(&payload);
            let airtime = airtime_of(&spec, frame.len());
            radio.standby_rc().context("tx standby")?;
            radio.set_rf_frequency(slot.freq_hz).context("tx freq")?;
            radio
                .set_lora_params(&slot_params(slot))
                .context("tx params")?;
            tx_frame(radio, cfg.radio.pins.irq, rxen, &frame, airtime)?;
            Ok(format!(
                "  tx mt ch={:?} hash={:02X} id={id:08X} {:?} len={} airtime={:?}",
                ch.name,
                h.channel_hash,
                req.text,
                frame.len(),
                airtime
            ))
        }
        other => anyhow::bail!("tx_from_socket: unknown protocol {other:?}"),
    }
}

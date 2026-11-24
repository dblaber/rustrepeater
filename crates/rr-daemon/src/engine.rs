//! Relay engine: the run/monitor main loop and per-frame RX handling.
//!
//! Phase 2 makes this loop multi-slot: one radio time-slices RX dwells over
//! the scan plan (§1.3-17), every TX carries the slot it belongs to, and TX
//! airtime is charged per slot *and* radio-wide.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rr_core::airtime::SlotBudgets;
use rr_core::dedup::SeenCache;
use rr_core::queue::{Priority, TxItem, TxQueue};
use rr_meshcore::relay::{flood_would_loop, SeenRing};
use rr_meshtastic::{crypto, rebroadcast_verdict, RadioHeader, Verdict, BROADCAST, HEADER_LEN};
use rr_sx1262::{IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

use crate::config::{Config, Slot};
use crate::hex;
use crate::neighbours::{self, Table as Neighbours};
use crate::server;
use crate::state::unix_now;
use rr_radio::Ch341Bus;
use rr_radio::{airtime_of, enter_rx, open_radio, tx_frame};
use rr_sx1262::LoRaParams;
use rr_sx1262::Sx1262;

/// Radio-wide counters (per-slot breakdown lives in [`SlotCount`]).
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
    pub mc_fwd: u64,
    pub mc_fwd_drop: u64,
    pub slot_switches: u64,
}

/// Per-slot traffic counters, reported through the companion socket.
#[derive(Default, Clone, Copy)]
pub struct SlotCount {
    pub rx: u64,
    pub tx: u64,
    pub tx_ms: u64,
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
/// `set_lora_params` re-writes sync-word register 0x0740, so each switch
/// re-asserts the protocol's sync word (MT 0x24B4 / MC 0x1424, §1.3-18).
fn apply_slot(radio: &mut rr_sx1262::Sx1262<rr_radio::Ch341Bus>, rxen: u8, s: &Slot) -> Result<()> {
    radio.standby_rc().context("slot standby")?;
    radio.set_rf_frequency(s.freq_hz).context("slot freq")?;
    radio
        .set_lora_params(&slot_params(s))
        .context("slot params")?;
    enter_rx(radio, rxen, u32::MAX).context("slot rx")
}

/// Mutable engine state, bundled so the RX handler stays readable. Also
/// built by [`crate::replay`], which runs the same decode/decision path with
/// no radio attached.
pub(crate) struct Run {
    pub(crate) my_id: Option<u32>,
    pub(crate) seen: SeenCache,
    pub(crate) mc_seen: SeenRing,
    pub(crate) budgets: SlotBudgets,
    pub(crate) queue: TxQueue,
    pub(crate) stats: Stats,
    pub(crate) counts: Vec<SlotCount>,
    pub(crate) neighbours: Neighbours,
    own_path_hash: Option<[u8; 3]>,
}

impl Run {
    pub(crate) fn new(cfg: &Config) -> Self {
        let (window, pct) = cfg.duty.budget();
        let pcts: Vec<u8> = cfg
            .scan_plan()
            .iter()
            .map(|s| cfg.duty_pct_for(s))
            .collect();
        Self {
            my_id: cfg.node_id(),
            seen: SeenCache::new(
                cfg.relay.seen_capacity,
                Duration::from_secs(cfg.relay.seen_ttl_s),
            ),
            mc_seen: SeenRing::new(cfg.relay.seen_capacity, cfg.relay.seen_ttl_s),
            budgets: SlotBudgets::new(window, pct, &pcts),
            queue: TxQueue::new(cfg.relay.queue_depth),
            stats: Stats::default(),
            counts: vec![SlotCount::default(); cfg.scan_plan().len()],
            neighbours: Neighbours::new(cfg.neighbours.capacity, cfg.neighbours.ttl_s),
            own_path_hash: cfg.mc_relay.parsed_path_hash(),
        }
    }
}

pub(crate) fn mc_channels(cfg: &Config) -> Result<Vec<McChan>> {
    load_mc_channels(cfg)
}

pub fn relay_run(cfg: &Config, monitor: bool) -> Result<()> {
    let spec = cfg.radio_spec();
    let mut radio = open_radio(&spec)?;
    let irq_pin = cfg.radio.pins.irq;
    let rxen_pin = cfg.radio.pins.rxen;
    let plan = cfg.scan_plan();

    let chan = match &cfg.channel {
        Some(c) => {
            let psk = c.psk()?;
            let h = rr_meshtastic::crypto::channel_hash(c.name.as_bytes(), &psk);
            println!("channel {:?} hash={h:02X} — RX decryption armed", c.name);
            Some((c.name.clone(), h, psk))
        }
        None => None,
    };
    let mc_chans = load_mc_channels(cfg)?;
    if !mc_chans.is_empty() {
        let names: Vec<&str> = mc_chans.iter().map(|c| c.name.as_str()).collect();
        println!("mc channels armed for RX decrypt: {}", names.join(", "));
    }

    let (_window, pct) = cfg.duty.budget();
    let pcts: Vec<u8> = plan.iter().map(|s| cfg.duty_pct_for(s)).collect();
    let mut run = Run::new(cfg);

    if let Some(path) = &cfg.state.path {
        let st = crate::state::load(path);
        let unix = unix_now();
        run.seen.restore(&st.seen, Instant::now(), unix);
        run.neighbours.load(st.neighbours, unix);
        println!(
            "state restored from {path}: {} seen entries, {} neighbours, {} events",
            st.seen.len(),
            run.neighbours.len(),
            st.log.len()
        );
    }

    let shared = Arc::new(server::Shared::new(
        plan.iter().map(|s| slot_row(s)).collect(),
    ));
    if let Some(port) = cfg.server.port {
        server::start(port, shared.clone())
            .unwrap_or_else(|e| eprintln!("companion socket disabled: {e}"));
    }
    let shared: Option<&server::Shared> = Some(&shared);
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
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "{}@{} SF{}/{}k sw={:#05X} {}/{}ms duty{}%",
                    s.name, s.freq_hz, s.sf, s.bw_khz, s.sync_word, s.protocol, s.dwell_ms, pcts[i]
                )
            })
            .collect();
        println!("scan: {}", list.join(" | "));
    }
    if cfg.mc_relay.enabled {
        let targets: usize = (0..plan.len()).map(|i| cfg.mc_egress_slots(i).len()).sum();
        println!(
            "mc relay ENABLED (max_hops={}, adverts={}, path_hash={}): {targets} cross-slot forward target(s){}",
            cfg.mc_relay.max_hops,
            cfg.mc_relay.adverts,
            run.own_path_hash
                .map(|h| format!("{h:02x?}"))
                .unwrap_or_else(|| "unset".into()),
            if targets == 0 {
                " — needs ≥2 meshcore slots to do anything"
            } else {
                ""
            }
        );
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
            let line = tx_from_socket(cfg, &mut radio, rxen_pin, &req, &mut run);
            match &line {
                Ok((l, slot)) => {
                    idx = *slot;
                    if let Some(s) = shared {
                        s.push_tx("tx", l);
                    }
                    println!("{l}");
                }
                Err(e) => {
                    run.stats.tx_err += 1;
                    let line = format!("  tx-err {}: {e}", req.protocol);
                    eprintln!("{line}");
                    if let Some(s) = shared {
                        s.push_tx("tx-err", &line);
                    }
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
            slot_deadline += Duration::from_millis(500);
            push_views(shared, &plan, &mut run, idx);
            continue;
        }

        // TX first: queued relays whose backoff elapsed. The item carries
        // its slot; after a dwell switch we must re-tune before TX or the
        // frame would go out on another protocol's air parameters.
        if let Some(item) = run.queue.pop_ready(now) {
            if item.slot != idx {
                apply_slot(&mut radio, rxen_pin, plan[item.slot])?;
                run.stats.slot_switches += 1;
                idx = item.slot;
            }
            match tx_frame(&mut radio, irq_pin, rxen_pin, &item.frame, item.airtime) {
                Ok(()) => {
                    run.stats.relayed += 1;
                    let c = &mut run.counts[idx];
                    c.tx += 1;
                    c.tx_ms += item.airtime.as_millis() as u64;
                }
                Err(e) => {
                    run.stats.tx_err += 1;
                    eprintln!("TX failed: {e}");
                }
            }
            enter_rx(&mut radio, rxen_pin, u32::MAX).ok();
            slot_deadline =
                Instant::now() + item.airtime + Duration::from_millis(cfg.relay.backoff_ms);
            push_views(shared, &plan, &mut run, idx);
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
                let st = &run.stats;
                println!(
                    "t={}s slot={} rx={} crc={} mc={} mc_dup={} mc_fwd={} relayed={} dup={} skip={} budget_drops={} tx_err={} q={} sw={} nodes={}",
                    started.elapsed().as_secs(),
                    plan[idx].name,
                    st.rx,
                    st.crc_err,
                    st.mc_raw,
                    st.mc_dup,
                    st.mc_fwd,
                    st.relayed,
                    st.dup,
                    st.skipped,
                    st.budget_drops,
                    st.tx_err,
                    run.queue.len(),
                    st.slot_switches,
                    run.neighbours.len(),
                );
                for (i, s) in plan.iter().enumerate() {
                    let c = run.counts[i];
                    println!(
                        "  slot {i} {:<14} rx={} tx={} tx_ms={:>6} duty={:>6}/{:<6} ms",
                        s.name,
                        c.rx,
                        c.tx,
                        c.tx_ms,
                        run.budgets.used_ms(i, now),
                        run.budgets.budget_ms(i),
                    );
                }
                push_views(shared, &plan, &mut run, idx);
                flush_state(cfg, &mut run, shared);
            }
            // Time-sliced scan: switch on dwell expiry while the slot is
            // idle (never mid-packet — we only get here with no IRQ event).
            if multi && Instant::now() >= slot_deadline {
                idx = (idx + 1) % plan.len();
                run.stats.slot_switches += 1;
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
            run.stats.crc_err += 1;
            run.counts[idx].rx += 1;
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
                        run.stats.rx += 1;
                        run.counts[idx].rx += 1;
                        handle_rx(
                            RxEv {
                                cfg,
                                monitor,
                                chan: chan.as_ref(),
                                mc_chans: &mc_chans,
                                sink: shared,
                                slot: idx,
                                frame: &frame,
                                rssi,
                                snr4,
                            },
                            &mut run,
                        );
                        push_views(shared, &plan, &mut run, idx);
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

/// Mirror per-slot counters, duty usage, totals and the neighbour table into
/// the companion-socket view (called after every event and on each report).
fn push_views(shared: Option<&server::Shared>, plan: &[&Slot], run: &mut Run, active: usize) {
    let Some(s) = shared else { return };
    let now = Instant::now();
    let rows = plan
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let mut row = slot_row(slot);
            let c = run.counts[i];
            row.rx = c.rx;
            row.tx = c.tx;
            row.tx_ms = c.tx_ms;
            row.active = i == active;
            row.duty_used_ms = run.budgets.used_ms(i, now);
            row.duty_budget_ms = run.budgets.budget_ms(i);
            row
        })
        .collect();
    s.set_slots(rows);
    s.set_duty_total(
        run.budgets.total_used_ms(now),
        run.budgets.total_budget_ms(),
    );
    let st = &run.stats;
    s.set_stats(server::StatsView {
        rx: st.rx,
        mc_raw: st.mc_raw,
        mc_dup: st.mc_dup,
        mc_fwd: st.mc_fwd,
        dup: st.dup,
        skip: st.skipped,
        relayed: st.relayed,
        tx_err: st.tx_err,
        crc_err: st.crc_err,
        budget_drops: st.budget_drops,
        slot_switches: st.slot_switches,
        neighbours: run.neighbours.len() as u64,
    });
    // Cloning the whole table on every RX event is pointless when nobody
    // has been heard yet.
    if !run.neighbours.is_empty() {
        s.set_neighbours(run.neighbours.snapshot());
    }
}

fn flush_state(cfg: &Config, run: &mut Run, shared: Option<&server::Shared>) {
    let Some(path) = &cfg.state.path else {
        return;
    };
    let st = crate::state::StateFile {
        seen: run.seen.snapshot(),
        log: shared.map(|s| s.log_snapshot(100)).unwrap_or_default(),
        neighbours: run.neighbours.snapshot(),
    };
    if let Err(e) = crate::state::save(path, &st) {
        eprintln!("state save failed: {e}");
    }
}

/// A [`McChannel`] resolved for RX: secret bytes plus the 1–2 plausible
/// on-air hash bytes (16-byte key hash, and for 32-byte secrets also the
/// full-secret hash).
pub(crate) struct McChan {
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
        rx: 0,
        tx: 0,
        tx_ms: 0,
        active: false,
        duty_used_ms: 0,
        duty_budget_ms: 0,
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

/// One received frame plus the context the decision path needs, bundled so
/// the handler signatures stay short. All fields are copies of live engine
/// state except `cfg`/`chan`/`mc_chans`/`sink`, which the handler only reads.
#[derive(Clone, Copy)]
pub(crate) struct RxEv<'a> {
    pub cfg: &'a Config,
    pub monitor: bool,
    pub chan: Option<&'a (String, u8, Vec<u8>)>,
    pub mc_chans: &'a [McChan],
    pub sink: Option<&'a server::Shared>,
    /// Plan index of the slot this frame was heard in (decides the airframe).
    pub slot: usize,
    pub frame: &'a [u8],
    pub rssi: i8,
    pub snr4: i8,
}

/// Decode one received frame for the slot it arrived on: print/emit it,
/// decrypt with any armed channel, update the neighbour table, and queue a
/// retransmission when relaying is enabled (Meshtastic always relays to its
/// own slot; MeshCore only with `[mc_relay] enabled`, and never back out of
/// the ingress slot).
pub(crate) fn handle_rx(ev: RxEv, run: &mut Run) {
    let RxEv {
        cfg,
        monitor,
        chan,
        mc_chans: _, // handle_mc reads it from `ev` directly
        sink,
        slot,
        frame,
        rssi,
        snr4,
    } = ev;
    let slot_def = &cfg.scan_plan()[slot];
    if slot_def.protocol == "meshcore" {
        handle_mc(ev, run);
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
    run.neighbours.note_mt(h.from, rssi, snr4, unix_now());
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
    if let Some((_, hash, psk)) = chan {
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
    match rebroadcast_verdict(&h, run.my_id) {
        Verdict::Skip => run.stats.skipped += 1,
        Verdict::Relay => {
            let now = Instant::now();
            if !run.seen.check_and_record(h.from, h.id, now) {
                run.stats.dup += 1;
                emit(
                    sink,
                    "rx-mt",
                    format!("    dup from={:08X} id={:08X} (seen)", h.from, h.id),
                );
                return;
            }
            let mut out = frame.to_vec();
            let relay = RadioHeader {
                hop_limit: h.hop_limit - 1,
                relay_node: run.my_id.map_or(h.relay_node, |id| id as u8),
                next_hop: 0,
                ..h
            };
            out[..HEADER_LEN].copy_from_slice(&relay.encode());
            let spec = cfg.slot_radio_spec(slot_def);
            let airtime = airtime_of(&spec, out.len());
            if !run.budgets.try_consume(slot, airtime, now) {
                run.stats.budget_drops += 1;
                return;
            }
            run.queue.push(TxItem {
                priority: Priority::Relay,
                frame: out,
                airtime,
                not_before: now + Duration::from_millis(cfg.relay.backoff_ms),
                slot,
            });
            emit(
                sink,
                "tx-mt",
                format!(
                    "    relay queued slot={} hop={}->{} airtime={airtime:?}",
                    slot_def.name,
                    h.hop_limit,
                    h.hop_limit - 1
                ),
            );
        }
    }
}

/// MeshCore RX: flood-path framing + packet-hash dedup, group-channel
/// decrypt, adverts → neighbour table, opt-in cross-slot forwarding.
fn handle_mc(ev: RxEv, run: &mut Run) {
    let RxEv {
        cfg,
        monitor,
        mc_chans,
        sink,
        slot,
        frame,
        rssi,
        snr4,
        ..
    } = ev;
    run.stats.mc_raw += 1;
    let Some(f) = rr_meshcore::Frame::parse(frame) else {
        let head = hex::encode(&frame[..frame.len().min(24)]);
        emit(
            sink,
            "rx-mc",
            format!("  mc {} B unparseable rssi={rssi} {head}", frame.len()),
        );
        return;
    };
    let route = if f.is_flood() { "flood" } else { "direct" };
    // Packet-hash seen-ring = upstream `_tables->wasSeen(pkt)`: suppress
    // repeat hearings (flood propagation, re-heard bursts).
    let hash = rr_meshcore::packet_hash(f.payload_type(), f.payload);
    let fresh = run.mc_seen.check_and_record(hash, unix_now());
    if !fresh {
        run.stats.mc_dup += 1;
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
            "  mc {} {route} hops={} ver={} len={} rssi={} snr={:.2}",
            f.type_name(),
            f.path_hops(),
            f.payload_ver(),
            frame.len(),
            rssi,
            f64::from(snr4) / 4.0
        ),
    );
    let pt = f.payload_type();
    if pt == rr_meshcore::PT_GRP_TXT {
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
    } else if pt == rr_meshcore::PT_ADVERT {
        if let Some(a) = rr_meshcore::relay::parse_advert(f.payload) {
            let key = neighbours::mc_sender_key(f.path, f.path_hash_size as usize, f.payload);
            let fresh_node = run
                .neighbours
                .note_mc_advert(&key, &a, rssi, snr4, unix_now());
            emit(
                sink,
                "dec-mc",
                format!(
                    "    adv {} node={key}{} name={:?} lat={:?} lon={:?}",
                    rr_meshcore::relay::adv_type_name(a.adv_type),
                    if fresh_node { " NEW" } else { "" },
                    a.name.as_deref(),
                    a.lat,
                    a.lon
                ),
            );
        }
    }
    if monitor || !cfg.mc_relay.enabled || !f.is_flood() {
        return;
    }
    // Opt-in flood forwarding. Never back out of the ingress slot (that is
    // what storms a live net), never past max_hops, and never a path that
    // already carries our own hash.
    let rl = &cfg.mc_relay;
    let skip = |why: &str, run: &mut Run| {
        run.stats.mc_fwd_drop += 1;
        emit(sink, "tx-mc", format!("    mc fwd skip: {why}"));
    };
    if f.path_hops() >= rl.max_hops {
        skip("max_hops", run);
        return;
    }
    if pt == rr_meshcore::PT_ADVERT && !rl.adverts {
        skip("advert (mc_relay.adverts=false)", run);
        return;
    }
    if let Some(own) = run.own_path_hash {
        if flood_would_loop(f.path, f.path_hash_size as usize, &own) {
            skip("own path hash", run);
            return;
        }
    }
    let now = Instant::now();
    for eg in cfg.mc_egress_slots(slot) {
        let spec = cfg.slot_radio_spec(cfg.scan_plan()[eg]);
        let airtime = airtime_of(&spec, frame.len());
        if !run.budgets.try_consume(eg, airtime, now) {
            run.stats.budget_drops += 1;
            continue;
        }
        run.queue.push(TxItem {
            priority: Priority::Relay,
            frame: frame.to_vec(),
            airtime,
            not_before: now + Duration::from_millis(cfg.relay.backoff_ms),
            slot: eg,
        });
        run.stats.mc_fwd += 1;
        emit(
            sink,
            "tx-mc",
            format!(
                "    mc fwd {} -> slot {eg} len={} airtime={:?}",
                f.type_name(),
                frame.len(),
                airtime
            ),
        );
    }
}

/// Print a line and, when the companion socket is on, mirror it into the
/// shared event log.
fn emit(sink: Option<&server::Shared>, kind: &str, line: String) {
    if !sink.is_some_and(|s| s.is_quiet()) {
        println!("{line}");
    }
    if let Some(s) = sink {
        s.push(kind, &line);
    }
}

/// Execute a companion-socket TX request: retune to the right slot, build
/// the frame (Meshtastic channel text or MeshCore group text), transmit.
/// Returns the log line plus the slot it went out on.
fn tx_from_socket(
    cfg: &Config,
    radio: &mut Sx1262<Ch341Bus>,
    rxen: u8,
    req: &server::TxRequest,
    run: &mut Run,
) -> Result<(String, usize)> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let (slot_idx, line, frame) = match req.protocol.as_str() {
        "meshcore" => {
            let mc = cfg
                .mc_channels
                .first()
                .context("no [[mc_channels]] configured for meshcore send")?;
            let secret = mc.secret()?;
            let slot = cfg
                .scan_plan()
                .iter()
                .position(|s| s.protocol == "meshcore")
                .context("no meshcore slot in the plan")?;
            let payload =
                rr_meshcore::channel::build_group_txt(&secret, "rustrepeater", &req.text, now);
            let frame = rr_meshcore::build_flood_frame(rr_meshcore::PT_GRP_TXT, &payload);
            let line = format!("  tx mc GRP_TXT [{}] {:?}", mc.name, req.text);
            (slot, line, frame)
        }
        "meshtastic" => {
            let ch = cfg
                .channel
                .as_ref()
                .context("no [channel] configured for meshtastic send")?;
            let psk = ch.psk()?;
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
            let line = format!(
                "  tx mt ch={:?} hash={:02X} id={id:08X} {:?}",
                ch.name, h.channel_hash, req.text
            );
            (0, line, frame)
        }
        other => anyhow::bail!("tx_from_socket: unknown protocol {other:?}"),
    };
    let slot = cfg.scan_plan()[slot_idx];
    let spec = cfg.slot_radio_spec(slot);
    let airtime = airtime_of(&spec, frame.len());
    let now_i = Instant::now();
    if !run.budgets.try_consume(slot_idx, airtime, now_i) {
        anyhow::bail!(
            "duty budget exhausted on slot {:?} ({:?}/{:?} ms used)",
            slot.name,
            run.budgets.used_ms(slot_idx, now_i),
            run.budgets.budget_ms(slot_idx),
        );
    }
    radio.standby_rc().context("tx standby")?;
    radio.set_rf_frequency(slot.freq_hz).context("tx freq")?;
    radio
        .set_lora_params(&slot_params(slot))
        .context("tx params")?;
    tx_frame(radio, cfg.radio.pins.irq, rxen, &frame, airtime)?;
    let c = &mut run.counts[slot_idx];
    c.tx += 1;
    c.tx_ms += airtime.as_millis() as u64;
    Ok((
        format!("{line} len={} airtime={:?}", frame.len(), airtime),
        slot_idx,
    ))
}

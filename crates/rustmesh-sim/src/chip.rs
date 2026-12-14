//! The simulated chip: register file, mode machine, IRQ latch, SRAM, and the
//! rules for what the shared air will and will not deliver.
//!
//! This is deliberately a *behavioural* model of the commands our own driver
//! sends (see `rustmesh_sx1262::ops`), not a copy of the datasheet: unknown opcodes
//! are accepted and ignored exactly as a real chip ignores what it does not
//! know, and the clone behaviours the bench proved are reproduced on purpose —
//! the sync word lives in register `0x0740` and is honoured (fact 14), and CAD
//! with exit mode `0x00` works while `CAD_RX` (`0x01`) enters RX without ever
//! delivering a frame (fact 35), so a scanner written against the working shape
//! can pass here, and one written against the broken shape cannot.
//!
//! One thing is modelled *stricter* than the real clone: the RX buffer status
//! reads `(0, base)` until something has actually been delivered, so a listener
//! that reads the buffer without gating on `IRQ_RX_DONE` sees nothing instead of
//! "decoding" the previous run's own transmissions (fact 18, the phantom-decode
//! trap). A harness must not be able to pass by reading stale SRAM.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use rustmesh_airtime::{airtime_ms, AirtimeParams};
use rustmesh_sx1262::ops::*;

/// Size of the SX1262 packet RAM.
const BUF_LEN: usize = 512;

/// The frame-byte ceiling of this air: firmware caps a whole LoRa frame at
/// `MAX_LORA_PAYLOAD_LEN` 255 (`fw:src/mesh/RadioInterface.h:21`, enforced at
/// `fw:src/mesh/Router.cpp:1305`), MeshCore's `MAX_TRANS_UNIT` is the same 255
/// (`mc:src/MeshCore.h:23`), and the chip's own length byte is a `u8` — so a
/// frame longer than this cannot exist on air. The harness's inject hook
/// refuses one instead of delivering it: a parked frame's length would wrap in
/// the `as u8` of `GetRxBufferStatus` and hand the reader a truncated lie.
pub(crate) const MAX_FRAME_LEN: usize = 255;

/// Deterministic, plausible signal metrics for a delivered frame: strong enough
/// for any SF we run (the bench hears this net at SNR 5..12 dB) and nowhere near
/// the impossible SNR that flags a stale-buffer phantom (fact 18).
const RX_RSSI_DBM: i8 = -30;
const RX_SNR_DB: f64 = 10.0;

/// The idle-air level a simulated board reports from `GetRssiInst` when nothing
/// is arriving. Chosen to sit where a real sub-GHz receiver's floor sits (well
/// above the thermal floor, well below anything a frame arrives at), so a
/// dashboard drawing the measured floor next to the thermal reference shows a
/// plausible margin instead of a suspicious one. A harness can move it with
/// [`crate::Medium::set_noise_floor`].
pub const NOISE_FLOOR_DBM: i8 = -95;

/// The wobble applied to each successive idle-air reading, so a simulated floor
/// is a *distribution* rather than one number repeated 400 times. A histogram
/// built from a constant is a straight line, and a chart that always looks
/// perfect teaches an operator to stop reading it.
const NOISE_WOBBLE_DB: [i8; 6] = [0, -1, 1, 0, 2, -2];

/// Chip operating mode, reported in `GetStatus` bits 6:4 (fact: the field is
/// `status & 0x70`, not `status >> 5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Sleep,
    StandbyRc,
    StandbyXosc,
    /// Frequency synthesis, e.g. during calibration; returns to standby.
    Fs,
    Rx,
    Tx,
    /// SetCAD entered and still running. Resolved by `Node::tick`: exit mode
    /// `0x00` returns to standby and latches CADDone/CadDetected; `CAD_RX`
    /// (`0x01`) enters RX but never delivers a frame (fact 35).
    Cad,
}

impl Mode {
    fn status_bits(self) -> u8 {
        match self {
            Mode::Sleep => 0x10,
            Mode::StandbyRc => 0x20,
            Mode::StandbyXosc => 0x30,
            Mode::Fs => 0x40,
            Mode::Rx => 0x50,
            Mode::Tx => 0x60,
            Mode::Cad => 0x70,
        }
    }
}

/// The modem settings that decide whether a frame on the air is *audible* to a
/// receiver. LoRa is not a medium you can overhear by accident: a differing SF,
/// BW, CR, LDRO, frequency, sync word or IQ invert and the frame is noise. These
/// are exactly the knobs every slot in this project exposes, which is the point:
/// a slot that mis-applies one of them is deaf in the sim too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Airframe {
    pub freq_hz: u32,
    pub sf: u8,
    pub bw_khz: u32,
    /// Coding-rate denominator N in 4/N.
    pub cr: u8,
    pub ldro: bool,
    /// The 2-byte value of register 0x0740.
    pub sync_word: u16,
    pub invert_iq: bool,
}

/// Can an arm whose modem settings are `arm` hear a frame riding `tag`?
///
/// CAD detection is the measured skirt — fact 44: 21 % hit rate at ±BW/2
/// off-center, silence on any foreign SF/BW/CR/sync — while demodulation
/// needs the measured narrow skirt: the probe's `--demod-skirt` phase
/// armed RX directly and counted completions at ±BW/8 (fully demodulates:
/// 29 frames, zero partials) and ±BW/4 (asymmetric — the +62.5 kHz side
/// only ever produced header errors). `demod` picks the skirt: detection
/// ±BW/2, a completed frame ±BW/8.
pub(crate) fn hearable(tag: &Airframe, arm: &Airframe, demod: bool) -> bool {
    if tag.sf != arm.sf
        || tag.bw_khz != arm.bw_khz
        || tag.cr != arm.cr
        || tag.ldro != arm.ldro
        || tag.sync_word != arm.sync_word
        || tag.invert_iq != arm.invert_iq
    {
        return false;
    }
    let df = (i64::from(tag.freq_hz) - i64::from(arm.freq_hz)).abs();
    let limit = if demod {
        i64::from(arm.bw_khz) * 125
    } else {
        i64::from(arm.bw_khz) * 500
    };
    df <= limit
}
/// A frame on the air, heading for one receiver. `airframe` is the *sender's*
/// modem settings, frozen when the harness parked the frame: a real SF7/250
/// arm cannot demodulate an SF11/250 frame, so a park must not deliver to one
/// — and a CAD probe on a foreign combination must not detect it (fact 44's
/// measured cross-combo blindness).
#[derive(Debug, Clone)]
struct InFlight {
    data: Vec<u8>,
    airframe: Airframe,
    arrive: Instant,
    rssi_dbm: i8,
    snr_db: f64,
}

/// A parked frame and the airframe it rides. A bare `Vec<u8>` let any arm —
/// including the energy map's SF7/250 level-sample arms and the baseline's
/// MeshCore-sync arms — consume an MT-shaped park, which is exactly what no
/// real radio can do.
#[derive(Debug, Clone)]
struct Parked {
    data: Vec<u8>,
    airframe: Airframe,
}

/// What `GetRxBufferStatus`/`GetPacketStatus` report after an RX-Done.
#[derive(Debug, Clone, Copy)]
struct RxInfo {
    len: usize,
    ptr: u8,
    rssi_dbm: i8,
    snr_db: f64,
}

/// One simulated SX1262.
#[derive(Debug)]
pub(crate) struct Node {
    /// Index within the medium, for logs and for the harness hooks.
    pub id: usize,

    // --- chip state ---
    mode: Mode,
    /// DIO3 TCXO supply on (`SetDio3TcxoMode` with a nonzero voltage). Without
    /// it `Standby(XTN)` stays on the RC oscillator — precisely what
    /// `rmesh probe` classifies on (§1.3-4).
    tcxo: bool,
    regs: HashMap<u16, u8>,
    buf: Vec<u8>,
    irq: u16,
    /// DIO1 output mask: the pin mirrors `irq & dio1_mask`.
    dio1_mask: u16,

    // --- modem state (what the airframe is built from) ---
    rf_freq_word: u32,
    packet_type: u8,
    sf: u8,
    bw_code: u8,
    cr: u8,
    ldro: bool,
    preamble: u16,
    payload_len: u8,
    crc: bool,
    invert_iq: bool,
    /// 0 = explicit header, which is all we run.
    header_type: u8,
    tx_base: u8,
    rx_base: u8,
    /// SetCadParams (0x88) as last written: RadioLib's encoded symbol count,
    /// detection peak/floor, exit mode (`0x00` CAD-only, `0x01` CAD_RX) and the
    /// CAD_RX timeout.
    cad_symbols: u8,
    cad_exit: u8,
    cad_timeout_ticks: u32,
    /// A CAD that has been started and resolves at the given instant with
    /// whether it detected activity.
    cad_until: Option<(Instant, bool)>,
    /// Set by `CAD_RX` (`0x01`): the chip is in RX but never delivers a frame
    /// until something re-arms it. This clone's CAD_RX is unusable (fact 35).
    cad_rx_broken: bool,
    /// Harness hook: a *foreign* carrier (too weak or too different to
    /// demodulate) is keeping the channel busy. CAD sees it, RX does not; it
    /// is the only way to test a listen-before-talk deferral deterministically.
    pub(crate) channel_busy: bool,
    /// Idle-air level this board's `GetRssiInst` answers with (see
    /// [`NOISE_FLOOR_DBM`]). Moved by [`crate::Medium::set_noise_floor`].
    pub(crate) noise_floor_dbm: i8,
    /// Harness hook: this clone does not implement `GetRssiInst` at all, so the
    /// read answers zero bytes whatever the mode. The bench has caught us
    /// assuming an opcode before (fact 7: GetVersion is absent), and the whole
    /// point of modelling the *absent* case is that the stack above it has a
    /// failing test for degrading to "no samples" instead of reporting a floor of
    /// 0 dBm. A harness lie, like [`Self::channel_busy`].
    pub(crate) rssi_inst_absent: bool,
    /// Counts idle-air reads, to pick the next [`NOISE_WOBBLE_DB`] entry.
    noise_step: u32,

    // --- time-based events, resolved on the next bus touch ---
    tx_done: Option<Instant>,
    /// `SetStopRxTimerOnPreambleDetect` (`0x9F`): the RX timeout stops while a
    /// frame is on the air. The survey's probe window is deliberately short
    /// (eight symbols), and this is the only reason a frame longer than the
    /// window can still complete — the same mechanism yayrf's CAD_RX leans on.
    stop_rx_timer_on_preamble: bool,
    rx_timeout: Option<Instant>,
    fs_until: Option<Instant>,
    /// Frames already on the air heading for us, in arrival order.
    inbound: VecDeque<InFlight>,
    /// Frames parked by [`crate::Medium::inject`]: delivered the next time this
    /// node arms an RX window *whose modem settings match the park's airframe*
    /// — the park rides the sender's settings, frozen at inject time, and a
    /// mismatched arm (the energy map's SF7/250 level samples, a baseline's
    /// foreign sync) neither receives nor detects it, exactly as a real radio
    /// cannot demodulate a foreign airframe.
    queued: VecDeque<Parked>,
    rx_info: Option<RxInfo>,

    // --- observables for the harness ---
    /// A driver has this board open. Two of them on one `(medium, node)` would
    /// be the same mistake as two tasks selecting one USB adapter.
    pub claimed: bool,
    /// Which claim generation this node holds: every [`crate::open`] bumps
    /// it, so a bus that was replaced can never release a claim that is not
    /// its own (the reconnect path drops the old board *after* the new one
    /// has claimed).
    pub claim_gen: u64,
    /// Harness hook: the board has been **pulled** — every bus call from it
    /// answers `BusError::Disconnected` until [`crate::Medium::replug`]. The
    /// model is the unplug itself: a real CH341 unplug drops the SX1262's
    /// power, so the chip's registers are lost (exactly the NRST-edge reset)
    /// and only the harness's say-so can bring the board back.
    pub pulled: bool,
    /// Frames this node put on the air, oldest first.
    pub aired: Vec<Vec<u8>>,
    /// Frames delivered to this node, oldest first.
    pub got: Vec<Vec<u8>>,
}

impl Node {
    pub fn new(id: usize) -> Self {
        let mut n = Self {
            id,
            mode: Mode::StandbyRc,
            tcxo: false,
            regs: HashMap::new(),
            buf: vec![0; BUF_LEN],
            irq: 0,
            dio1_mask: 0,
            rf_freq_word: 0,
            packet_type: 0,
            sf: 7,
            bw_code: 0x04,
            cr: 5,
            ldro: false,
            preamble: 8,
            payload_len: 0,
            crc: true,
            invert_iq: false,
            header_type: 0,
            tx_base: 0,
            rx_base: 0,
            cad_symbols: 0,
            cad_exit: 0,
            cad_timeout_ticks: 0,
            cad_until: None,
            cad_rx_broken: false,
            channel_busy: false,
            noise_floor_dbm: NOISE_FLOOR_DBM,
            rssi_inst_absent: false,
            noise_step: 0,
            tx_done: None,
            stop_rx_timer_on_preamble: false,
            rx_timeout: None,
            fs_until: None,
            inbound: VecDeque::new(),
            queued: VecDeque::new(),
            rx_info: None,
            claimed: false,
            claim_gen: 0,
            pulled: false,
            aired: Vec::new(),
            got: Vec::new(),
        };
        n.reset_chip();
        n
    }

    /// Power-on / NRST state. The observable counters survive a reset: they
    /// describe the harness's run, not the chip.
    ///
    /// So does [`Self::channel_busy`], and that one is load-bearing rather than
    /// cosmetic: it models a **foreign carrier on the air**, which a reset of
    /// *our* chip does not switch off. Clearing it here made every harness that
    /// sets it a race — `open()` registers the node, the harness's hook lands,
    /// and the daemon's own bring-up reset then wiped the carrier out from under
    /// it, so a CAD probe answered clear 44 487 times out of 44 487 on a fast
    /// runner and the same test passed on a slower machine. The hook is cleared
    /// by the harness that set it, and by nothing else.
    fn reset_chip(&mut self) {
        self.mode = Mode::StandbyRc;
        self.tcxo = false;
        self.regs.clear();
        // This clone resets with the private/MeshCore sync word in place
        // (fact 14); a Meshtastic slot has to write 0x24B4 to be heard.
        self.regs.insert(0x0740, 0x14);
        self.regs.insert(0x0741, 0x24);
        self.buf.iter_mut().for_each(|b| *b = 0);
        self.irq = 0;
        self.dio1_mask = 0;
        self.packet_type = 0;
        self.sf = 7;
        self.bw_code = 0x04;
        self.cr = 5;
        self.ldro = false;
        self.preamble = 8;
        self.payload_len = 0;
        self.crc = true;
        self.invert_iq = false;
        self.header_type = 0;
        self.tx_base = 0;
        self.rx_base = 0;
        self.cad_symbols = 0;
        self.cad_exit = 0;
        self.cad_timeout_ticks = 0;
        self.cad_until = None;
        self.cad_rx_broken = false;
        self.tx_done = None;
        self.rx_timeout = None;
        self.stop_rx_timer_on_preamble = false;
        self.fs_until = None;
        self.inbound.clear();
        self.rx_info = None;
    }

    pub fn apply_reset_edge(&mut self, rising: bool) {
        if rising {
            self.reset_chip();
        }
    }

    /// `GetStatus`: chip mode in bits 6:4, command status in 3:1. A healthy bench
    /// chip answers `0x2A` out of reset and `0x32` after the TCXO is powered and
    /// XTAL standby is requested, and `probe` classifies on exactly those two
    /// bytes — so the model has to produce them.
    fn status_byte(&self) -> u8 {
        self.mode.status_bits() | if self.tcxo { 0x02 } else { 0x0A }
    }

    fn bw_khz(&self) -> u32 {
        match self.bw_code {
            0x00 => 7,
            0x08 => 10,
            0x01 => 15,
            0x09 => 20,
            0x02 => 31,
            0x0A => 41,
            0x03 => 62,
            0x04 => 125,
            0x05 => 250,
            0x06 => 500,
            _ => 125,
        }
    }

    fn freq_hz(&self) -> u32 {
        // Inverse of the driver's `Freq * 2^25 / 32e6`, rounded because that
        // encode truncates: 906875000 -> 0x749BA8E8 -> 906875000.
        (((self.rf_freq_word as u64) * 32_000_000 + (1 << 24)) >> 25) as u32
    }

    pub fn airframe(&self) -> Airframe {
        let sync = (u16::from(self.regs[&0x0740]) << 8) | u16::from(self.regs[&0x0741]);
        Airframe {
            freq_hz: self.freq_hz(),
            sf: self.sf,
            bw_khz: self.bw_khz(),
            cr: self.cr,
            ldro: self.ldro,
            sync_word: sync,
            invert_iq: self.invert_iq,
        }
    }

    /// LoRa symbol time in microseconds for this node's SF/BW.
    fn symbol_us(&self) -> u64 {
        (1_000_000u64 << self.sf) / (self.bw_khz() as u64 * 1000)
    }

    fn airtime(&self, len: usize) -> Duration {
        let ms = airtime_ms(
            len,
            &AirtimeParams {
                sf: self.sf,
                bw_khz: self.bw_khz(),
                cr: self.cr,
                preamble: self.preamble,
                crc: self.crc,
                ldro: self.ldro,
                explicit_header: self.header_type == 0,
            },
        );
        Duration::from_secs_f64((ms / 1000.0).max(0.0))
    }

    /// DIO1 level — the driver's TX guard polls this pin to end a burst.
    pub fn dio1(&self) -> bool {
        self.irq & self.dio1_mask != 0
    }

    pub fn is_rx(&self) -> bool {
        self.mode == Mode::Rx
    }

    /// Put one frame in front of this node, from [`crate::Medium::inject`]: the
    /// harness's stand-in for a transmitter that just started sending.
    ///
    /// Arming is the only physical rule the hook has to respect, so it splits
    /// two ways: a node already sitting in RX hears it after the frame's own
    /// airtime (computed with the *receiver's* modem settings, because that is
    /// what it takes to demodulate it), and a node that is not hears it the next
    /// time it arms an RX window. Either way the park rides the `airframe` the
    /// harness froze at inject time, and an arm whose modem settings differ
    /// from it neither receives nor detects — a real SF7/250 arm cannot
    /// demodulate an SF11/250 frame.
    pub fn put_on_air(&mut self, frame: Vec<u8>, airframe: Airframe, now: Instant, speed: f64) {
        if self.mode != Mode::Rx {
            self.queued.push_back(Parked {
                data: frame,
                airframe,
            });
            return;
        }
        let airtime = self.airtime(frame.len());
        self.inbound.push_back(InFlight {
            data: frame,
            airframe,
            arrive: now + Duration::from_secs_f64(airtime.as_secs_f64() / speed),
            rssi_dbm: RX_RSSI_DBM,
            snr_db: RX_SNR_DB,
        });
    }

    /// Resolve time-based events. The sim has no thread of its own: a chip only
    /// ever reports what it knows when the bus asks, so this runs on entry to
    /// every bus operation (our driver polls `GetIrqStatus` continuously).
    pub fn tick(&mut self, now: Instant) {
        if let Some(t) = self.tx_done {
            if now >= t {
                self.tx_done = None;
                // A DIO2-as-RF-switch module returns to standby after a burst.
                self.mode = Mode::StandbyRc;
                self.irq |= IRQ_TX_DONE;
            }
        }
        if let Some(t) = self.fs_until {
            if now >= t {
                self.fs_until = None;
                if self.mode == Mode::Fs {
                    self.mode = Mode::StandbyRc;
                }
            }
        }
        if let Some((t, detected)) = self.cad_until {
            if now >= t {
                self.cad_until = None;
                self.irq |= IRQ_CAD_DONE;
                if detected {
                    self.irq |= IRQ_CAD_DETECTED;
                }
                if self.cad_exit == 0x01 {
                    // CAD_RX: the chip enters RX itself, bypassing the
                    // driver's RX re-arm. On the bench no RX_DONE ever follows
                    // (fact 35), and the same here: deliveries are suppressed
                    // until something re-arms.
                    self.mode = Mode::Rx;
                    self.cad_rx_broken = true;
                } else {
                    // Exit mode 0x00: CAD only, back to STBY_RC.
                    self.mode = Mode::StandbyRc;
                }
            }
        }
        while let Some(f) = self.inbound.front() {
            if now < f.arrive {
                break;
            }
            if self.cad_rx_broken {
                // Never delivered: a CAD_RX hand-off without the driver's own
                // SetRx is the dead end the bench measured (fact 35). Leave
                // the frame parked; a real re-arm clears the flag.
                break;
            }
            if !hearable(&f.airframe, &self.airframe(), true) {
                if hearable(&f.airframe, &self.airframe(), false) {
                    // Inside CAD's detection skirt but outside demodulation's:
                    // fact 44's measured signature — the preamble is heard, the
                    // frame never completes. The chip latches the preamble and
                    // a header error, puts nothing in the buffer, and the frame
                    // goes back to the park for an arm that can demodulate it —
                    // the harness hook, not a physical model.
                    let f = self.inbound.pop_front().expect("front checked above");
                    self.irq |= IRQ_SYNC_WORD_VALID | IRQ_HEADER_VALID | IRQ_HEADER_ERROR;
                    self.queued.push_back(Parked {
                        data: f.data,
                        airframe: f.airframe,
                    });
                    continue;
                }
                // The settings changed between push and arrival (a survey run
                // re-tunes mid-frame): the frame goes back to the park for an
                // arm that can demodulate it — the harness hook, not a
                // physical model, and the same rule the park itself obeys.
                let f = self.inbound.pop_front().expect("front checked above");
                self.queued.push_back(Parked {
                    data: f.data,
                    airframe: f.airframe,
                });
                continue;
            }
            let f = self.inbound.pop_front().expect("front checked above");
            let ptr = self.rx_base as usize;
            let end = (ptr + f.data.len()).min(BUF_LEN);
            let n = end.saturating_sub(ptr);
            self.buf[ptr..end].copy_from_slice(&f.data[..n]);
            self.rx_info = Some(RxInfo {
                len: n,
                ptr: self.rx_base,
                rssi_dbm: f.rssi_dbm,
                snr_db: f.snr_db,
            });
            self.got.push(f.data[..n].to_vec());
            // Sync-word + Header Valid + RxDone, as a clean explicit-header
            // LoRa frame. The sync bit is latched too: fact 35 proves
            // `HEADER_VALID` latches on this clone, and a scanner's glue gate
            // (fact 10) asks for both, so a listener written against the real
            // chip's word has to be able to pass here.
            self.irq |= IRQ_SYNC_WORD_VALID | IRQ_HEADER_VALID | IRQ_RX_DONE;
        }
        if self.mode == Mode::Rx {
            if let Some(t) = self.rx_timeout {
                if now >= t {
                    // The window is over. `0x9F` says it stops at preamble
                    // detection instead, so a frame that has already started is
                    // allowed to finish — that is what lets a scanner arm an
                    // eight-symbol probe window and still hear a 255-byte frame.
                    // The preamble is audible the moment the park exists, not
                    // only when the frame has arrived, so a queued park holds
                    // the window too. A false alarm (nothing in the air) still
                    // expires cheaply, which is the other half of why that is
                    // affordable.
                    self.rx_timeout = None;
                    let preamble_audible = !self.inbound.is_empty()
                        || self
                            .queued
                            .iter()
                            .any(|p| hearable(&p.airframe, &self.airframe(), false));
                    if !(self.stop_rx_timer_on_preamble && preamble_audible) {
                        self.mode = Mode::StandbyRc;
                        // The clone glues stray bits onto a timeout (fact 10); the
                        // sim stays clean, because a harness that tolerates a messy
                        // IRQ here proves nothing extra.
                        self.irq |= IRQ_TIMEOUT;
                    }
                }
            }
        }
    }

    /// `SetRx`: arm the RX window and take delivery of anything the harness
    /// parked for us. Frames already in flight survive a re-arm, which is what
    /// the engine's constant `enter_rx` cycling needs.
    fn set_rx(&mut self, timeout_ticks: u32, now: Instant, speed: f64) {
        self.mode = Mode::Rx;
        // A driver re-arm is the documented workaround for CAD_RX (fact 35):
        // it makes the next frame deliverable again.
        self.cad_rx_broken = false;
        // The driver asks for continuous RX with 0xFFFFFFFF; the register itself
        // is 24 bits, so treat anything at or above that as "no timeout".
        self.rx_timeout = if timeout_ticks >= 0x00FF_FFFF {
            None
        } else {
            // Timeout unit is 15.625 us.
            let s = u64::from(timeout_ticks) as f64 * 15.625e-6;
            Some(now + Duration::from_secs_f64(s / speed))
        };
        // Pull every park the arm can at least hear the preamble of (the
        // CAD skirt); a foreign park stays queued for an arm that can
        // actually demodulate it. The tick's delivery decides how much of
        // a skirt pull completes — the full frame inside demodulation's
        // skirt, fact 44's header-error artifact outside it.
        let mine = self.airframe();
        let mut pulled: Vec<Parked> = Vec::new();
        while let Some(p) = self.queued.front() {
            if hearable(&p.airframe, &mine, false) {
                pulled.push(self.queued.pop_front().expect("front checked"));
            } else {
                break;
            }
        }
        for Parked { data, airframe } in pulled {
            // A parked frame is heard from its first symbol, as if we had been
            // armed for its whole preamble — and it still takes its own airtime
            // to complete, computed with the *receiver's* modem settings. Handing
            // it over the instant RX was armed would let a listener pass the
            // "no packet completes before the shortest frame" gate (fact 10's
            // glue bound) on a frame that never had time to exist. The park
            // keeps its OWN airframe through the pull: the delivery rule
            // compares the frame's airframe against the arm's, which is the
            // whole point of tagging — stamping the receiver's airframe here
            // made every pull a full delivery and unmade fact 44's skirt.
            let airtime = self.airtime(data.len());
            self.inbound.push_back(InFlight {
                arrive: now + Duration::from_secs_f64(airtime.as_secs_f64() / speed),
                data,
                airframe,
                rssi_dbm: RX_RSSI_DBM,
                snr_db: RX_SNR_DB,
            });
        }
    }

    /// The payload `SetTx` will put on the air, per the current packet params.
    fn tx_payload(&self) -> Vec<u8> {
        let start = self.tx_base as usize;
        let end = (start + usize::from(self.payload_len)).min(BUF_LEN);
        self.buf[start..end].to_vec()
    }

    fn reg_read(&self, addr: u16, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| {
                self.regs
                    .get(&addr.wrapping_add(i as u16))
                    .copied()
                    .unwrap_or(0)
            })
            .collect()
    }
}

/// Wall-clock speed-up (`[radio.sim] speed`): with 20, a 20 ms airtime takes
/// 1 ms. Non-finite or non-positive means real time.
pub(crate) fn speed_of(speed: f64) -> f64 {
    if speed.is_finite() && speed > 0.0 {
        speed
    } else {
        1.0
    }
}

/// Handle one SPI frame against one node. Returns the MISO bytes the driver
/// reads back — exactly `read_len` data bytes; the `[stale, status]` prefix the
/// physical CH341 clocks out is that transport's business, not this one's.
pub(crate) fn command(
    nodes: &mut [Node],
    node: usize,
    out: &[u8],
    read_len: usize,
    now: Instant,
    speed: f64,
) -> Vec<u8> {
    let speed = speed_of(speed);
    if let Some(n) = nodes.get_mut(node) {
        n.tick(now);
    }
    let Some(&op) = out.first() else {
        return vec![0; read_len];
    };
    let arg = |i: usize| out.get(i).copied().unwrap_or(0);
    let be16 = |i: usize| u16::from_be_bytes([arg(i), arg(i + 1)]);
    let be24 =
        |i: usize| (u32::from(arg(i)) << 16) | (u32::from(arg(i + 1)) << 8) | u32::from(arg(i + 2));

    // Writes first; a few need the whole air, not just this node.
    match op {
        OP_SET_STANDBY => {
            return write(nodes, node, |n| {
                n.mode = if arg(1) == 1 && n.tcxo {
                    Mode::StandbyXosc
                } else {
                    Mode::StandbyRc
                };
                // Standby is the re-arm that ends any CAD and heals the
                // CAD_RX dead end (fact 32's mode rule: SetRx/SetTx are only
                // valid from standby, and SetCAD is cancelled by it).
                n.cad_until = None;
                n.cad_rx_broken = false;
                // Standby drops the RX window with the mode: a timeout armed
                // before it cannot fire against a later SetRx, which arms its
                // own.
                n.rx_timeout = None;
            });
        }
        OP_SET_DIO3_TCXO => {
            return write(nodes, node, |n| n.tcxo = arg(1) != 0);
        }
        OP_SET_CALIB | OP_SET_CALIB_IMAGE => {
            return write(nodes, node, |n| {
                n.mode = Mode::Fs;
                n.fs_until = Some(now + Duration::from_millis(1));
            });
        }
        OP_SET_RX => {
            let ticks = be24(1);
            return write(nodes, node, |n| n.set_rx(ticks, now, speed));
        }
        OP_SET_TIMER_ON_PREAMBLE => {
            // Accepted *and honoured*: see the RX-timeout branch of [`Node::tick`].
            let on = arg(1) != 0;
            return write(nodes, node, |n| n.stop_rx_timer_on_preamble = on);
        }
        OP_SET_TX => {
            // Datasheet: SetTx is valid only from STBY_RC/STBY_XOSC. From RX the real
            // chip does nothing at all — no preamble, no TxDone — and our driver
            // cannot notice, because `tx_frame` treats the airtime guard as completion
            // rather than TxDone (§1.3-16). Modelling the refusal is the only way a TX
            // path that forgot to leave RX fails a test instead of quietly logging
            // `on air` for a frame that never went out (fact 32).
            let armed = nodes
                .get(node)
                .is_some_and(|n| matches!(n.mode, Mode::StandbyRc | Mode::StandbyXosc));
            if armed {
                transmit(nodes, node, now, speed);
            }
            return Vec::new();
        }
        OP_SET_SLEEP => return write(nodes, node, |n| n.mode = Mode::Sleep),
        OP_SET_RF_FREQUENCY => {
            let word = be24(1) << 8 | u32::from(arg(4));
            return write(nodes, node, |n| n.rf_freq_word = word);
        }
        OP_SET_PACKET_TYPE => return write(nodes, node, |n| n.packet_type = arg(1)),
        OP_SET_MODULATION => {
            let (sf, bw, cr, ldro) = (arg(1), arg(2), arg(3), arg(4));
            return write(nodes, node, |n| {
                n.sf = sf;
                n.bw_code = bw;
                n.cr = (cr + 4).clamp(5, 8);
                n.ldro = ldro != 0;
            });
        }
        OP_SET_PACKET_PARAMS => {
            let (pre, hdr, len, crc, iq) = (be16(1), arg(3), arg(4), arg(5), arg(6));
            return write(nodes, node, |n| {
                n.preamble = pre;
                n.header_type = hdr;
                n.payload_len = len;
                n.crc = crc != 0;
                n.invert_iq = iq != 0;
            });
        }
        OP_SET_BUFFER_BASE_ADDR => {
            let (tx, rx) = (arg(1), arg(2));
            return write(nodes, node, |n| {
                n.tx_base = tx;
                n.rx_base = rx;
            });
        }
        OP_SET_DIO_IRQ_PARAMS => {
            let dio1 = be16(3);
            return write(nodes, node, |n| n.dio1_mask = dio1);
        }
        OP_CLEAR_IRQ_STATUS => {
            let mask = be16(1);
            return write(nodes, node, |n| n.irq &= !mask);
        }
        OP_WRITE_REGISTER => {
            let addr = be16(1);
            let data = out[3.min(out.len())..].to_vec();
            return write(nodes, node, |n| {
                for (i, v) in data.iter().enumerate() {
                    n.regs.insert(addr.wrapping_add(i as u16), *v);
                }
            });
        }
        OP_WRITE_BUFFER => {
            let off = arg(1) as usize;
            let data = out[2.min(out.len())..].to_vec();
            return write(nodes, node, |n| {
                for (i, v) in data.iter().enumerate() {
                    let at = off + i;
                    if at < BUF_LEN {
                        n.buf[at] = *v;
                    }
                }
            });
        }
        OP_SET_CAD_PARAMS => {
            let (symbols, exit) = (arg(1), arg(4));
            let ticks = be24(5);
            return write(nodes, node, |n| {
                n.cad_symbols = symbols;
                n.cad_exit = exit;
                n.cad_timeout_ticks = ticks;
            });
        }
        OP_SET_CAD => {
            // CAD is started from standby, exactly as the driver does it, and
            // resolves after the programmed symbol count. Detection is the
            // physical question the bench asked: is there activity on this
            // airframe? A frame the harness injected *for us* counts, and so
            // does a peer that is mid-transmit on a matching airframe. A park
            // on a foreign airframe does not: cross-combo CAD is blind on the
            // bench (fact 44), and the same holds here.
            let airframe = nodes.get(node).map(Node::airframe);
            let (symbols, exit, timeout_ticks) = nodes.get(node).map_or((0, 0, 0), |n| {
                (n.cad_symbols, n.cad_exit, n.cad_timeout_ticks)
            });
            let queued = match (nodes.get(node), airframe) {
                (Some(n), Some(a)) => n.queued.iter().any(|p| hearable(&p.airframe, &a, false)),
                _ => false,
            };
            let foreign = nodes.get(node).is_some_and(|n| n.channel_busy);
            let peer_tx = nodes.iter().enumerate().any(|(i, p)| {
                i != node
                    && p.mode == Mode::Tx
                    && p.tx_done.is_some_and(|t| t > now)
                    && Some(p.airframe()) == airframe
            });
            let detected = queued || foreign || peer_tx;
            let n_syms: u64 = match symbols {
                0 | 1 => 1,
                2 | 3 => 2,
                4..=7 => 4,
                8..=15 => 8,
                _ => 16,
            };
            let sym_us = nodes.get(node).map_or(1000, Node::symbol_us);
            let visit = if exit == 0x01 {
                // CAD_RX's own timeout, in 15.625 µs ticks. It is modelled
                // because it bounds a *hit* on this clone, not because the
                // path works — see `cad_rx_broken`.
                Duration::from_secs_f64(f64::from(timeout_ticks) * 15.625e-6 / speed)
            } else {
                Duration::from_secs_f64(n_syms as f64 * sym_us as f64 * 1e-6 / speed)
            };
            return write(nodes, node, |n| {
                n.mode = Mode::Cad;
                n.cad_until = Some((now + visit, detected));
            });
        }
        _ => {}
    }

    // Reads.
    match op {
        OP_GET_STATUS => vec![nodes.get(node).map_or(0, |n| n.status_byte())],
        OP_GET_IRQ_STATUS => {
            let irq = nodes.get(node).map_or(0, |n| n.irq);
            vec![(irq >> 8) as u8, irq as u8]
        }
        OP_GET_RX_BUFFER_STATUS => match nodes.get(node).and_then(|n| n.rx_info) {
            // Nothing has been received => nothing to read, whatever is sitting
            // in SRAM (the phantom-decode trap, fact 18).
            None => vec![0, nodes.get(node).map_or(0, |n| n.rx_base)],
            Some(i) => vec![i.len as u8, i.ptr],
        },
        OP_GET_PACKET_STATUS => match nodes.get(node).and_then(|n| n.rx_info) {
            None => vec![0; 3],
            Some(i) => {
                // RssiPkt is reported as -RSSI*2, the SNRs as dB/4 (fact 2).
                let snr4 = (i.snr_db * 4.0) as i8;
                vec![(i.rssi_dbm as i16 * -2) as u8, snr4 as u8, snr4 as u8]
            }
        },
        OP_GET_ERROR_STATUS => vec![0, 0, 0, 0],
        // `GetRssiInst`: the level at the front end *right now*. Three cases, and
        // the difference between them is the whole reason the caller has to
        // range-check this read:
        //   * not in RX — the register is meaningless. Answer 0, i.e. 0 dBm,
        //     which is not a level any receiver sees and which
        //     `rustmesh_sx1262::rssi_inst_plausible` rejects. A scanner that sampled
        //     between dwells therefore gets "no sample", not a floor of 0 dBm.
        //   * in RX with a frame in the air — that frame *is* what the front end
        //     is seeing, so it is what the read reports. This is why the scan
        //     loop must not sample on a poll that has a frame event pending
        //     (fact 37's rule, for the same reason).
        //   * in RX and idle — the floor, with a small wobble.
        OP_GET_RSSI_INST => nodes.get_mut(node).map_or(vec![0], |n| {
            if n.rssi_inst_absent {
                return vec![0];
            }
            if n.mode != Mode::Rx {
                return vec![0];
            }
            let dbm = match n.inbound.front().map(|f| f.rssi_dbm) {
                Some(r) => r,
                None => {
                    let w = NOISE_WOBBLE_DB[(n.noise_step as usize) % NOISE_WOBBLE_DB.len()];
                    n.noise_step = n.noise_step.wrapping_add(1);
                    n.noise_floor_dbm.saturating_add(w)
                }
            };
            // Same encoding as `RssiPkt`: the chip reports -dBm * 2.
            vec![(dbm as i16 * -2) as u8]
        }),
        // GetVersion is unimplemented on this clone (fact 7).
        OP_GET_VERSION => vec![0; 4],
        OP_READ_REGISTER => {
            let addr = be16(1);
            nodes
                .get(node)
                .map_or_else(|| vec![0; read_len], |n| n.reg_read(addr, read_len))
        }
        OP_READ_BUFFER => {
            let off = arg(1) as usize;
            nodes.get(node).map_or_else(
                || vec![0; read_len],
                |n| n.buf[off.min(BUF_LEN)..(off + read_len).min(BUF_LEN)].to_vec(),
            )
        }
        // Everything else — the clone-only 0x11/0x88/0x93/0x07 filler, CAD
        // params, PA/ramp/calibration writes — is accepted and ignored.
        _ => vec![0; read_len],
    }
}

/// Put one frame on the air, then let every *other* node armed in RX with a
/// matching airframe start receiving it. A node that is not in RX while the
/// preamble goes out does not hear it: that is the physical rule, not a fixture
/// choice, and it is why a time-sliced scan has to dwell to catch anything.
fn transmit(nodes: &mut [Node], node: usize, now: Instant, speed: f64) {
    let Some(src) = nodes.get(node) else { return };
    let payload = src.tx_payload();
    if payload.is_empty() {
        return;
    }
    let airtime = src.airtime(payload.len());
    let arrive = now + Duration::from_secs_f64(airtime.as_secs_f64() / speed);
    let frame = src.airframe();
    let src_packet_type = src.packet_type;

    if let Some(src) = nodes.get_mut(node) {
        src.aired.push(payload.clone());
        src.mode = Mode::Tx;
        src.tx_done = Some(arrive);
    }

    for (i, peer) in nodes.iter_mut().enumerate() {
        if i == node || !peer.is_rx() || peer.packet_type != 1 || src_packet_type != 1 {
            // GFSK and LoRa do not hear each other; a LoRa node not listening
            // on this airframe does not either.
            continue;
        }
        if peer.airframe() != frame {
            continue;
        }
        peer.inbound.push_back(InFlight {
            data: payload.clone(),
            airframe: frame,
            arrive,
            rssi_dbm: RX_RSSI_DBM,
            snr_db: RX_SNR_DB,
        });
    }
}

/// Apply a mutation to one node and return the empty MISO response.
fn write(nodes: &mut [Node], node: usize, f: impl FnOnce(&mut Node)) -> Vec<u8> {
    if let Some(n) = nodes.get_mut(node) {
        f(n);
    }
    Vec::new()
}

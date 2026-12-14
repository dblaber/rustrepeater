//! `rustmesh-sim` — a simulated SX1262 behind [`LoraBus`], plus a shared air medium so
//! N radios in **one process** can hear each other.
//!
//! # Why this exists
//!
//! The multi-radio fabric (PLAN §4 Phase 3) is policy-tested offline and
//! live-smoke-tested with the second adapter missing, but the thing that actually
//! needs two boards — *air goes into radio A, a shift comes out of radio B, and B's
//! copy must not come back to us as new traffic* — was untestable, because this
//! bench has one CH341. A transport-level simulator makes that path testable
//! without a board, in `cargo test`, in milliseconds.
//!
//! # What it is not
//!
//! It is a lab harness, never a fallback: nothing here is auto-detected and no
//! production path selects it. A config has to say `backend = "sim"` out loud, and
//! the daemon prints a banner saying SIMULATED. A simulated radio that quietly
//! stood in for a missing one would turn a dead board into a daemon that reports
//! success — the worst possible failure mode for a repeater.
//!
//! The model is behavioural (see the `chip` module): it implements the commands our driver
//! sends, keeps the physical rules that matter (LoRa is only audible to a matching
//! airframe; a radio not in RX during the preamble does not hear it; the sync word
//! is register `0x0740` and is honoured; CAD never fires; nothing is readable from
//! the RX buffer before an RX-Done), and compresses wall-clock time by
//! [`SimConfig::speed`] so an SF11 exchange costs milliseconds.
//!
//! ```text
//!  [radio] backend = "sim"          node 0 ──┐
//!  [[radios]] backend = "sim"        node 1 ──┼── Medium "bench" (one process)
//!  [radio.sim] medium = "bench"              │    shared air, per-node state
//! ```

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustmesh_sx1262::{BusError, LoraBus, Pin};

mod chip;

pub use chip::{Airframe, Mode, NOISE_FLOOR_DBM};

/// How one simulated board is wired into a medium.
#[derive(Debug, Clone)]
pub struct SimConfig {
    /// Medium name: boards sharing a name share air. Two names means two
    /// independent networks, which is how a test keeps its noise apart.
    pub medium: String,
    /// Which node this board is, so a harness can address it (`inject(0, …)`).
    /// Nodes are claimed, not guessed: a second board asking for the same
    /// `(medium, node)` is a config error, not a silent alias.
    pub node: usize,
    /// Wall-clock compression: 20.0 makes every airtime and `delay_ms` twenty
    /// times shorter. 1.0 is real time. Does not change *ordering* or what is
    /// audible, only how long the wall clock waits.
    pub speed: f64,
    /// Pin numbers as the board layer sees them (`[radio.pins]`), so a test can
    /// exercise an unusual wiring as faithfully as the MeshToad default.
    pub busy_pin: Pin,
    pub irq_pin: Pin,
    pub reset_pin: Pin,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            medium: "bench".into(),
            node: 0,
            speed: 1.0,
            busy_pin: 4,
            irq_pin: 6,
            reset_pin: 2,
        }
    }
}

impl SimConfig {
    pub fn new(medium: &str, node: usize) -> Self {
        Self {
            medium: medium.to_string(),
            node,
            ..Self::default()
        }
    }

    pub fn speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }
}

/// The shared air. Cheap to clone (`Arc`), and every board on it shares one
/// lock: a handful of radios issuing a few commands per millisecond is nowhere
/// near contention, and one lock means the sim cannot deadlock.
#[derive(Debug, Default)]
pub struct Medium {
    nodes: Mutex<Vec<chip::Node>>,
}

/// Every medium this process has opened, by name.
fn registry() -> &'static Mutex<HashMap<String, Arc<Medium>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<Medium>>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// Get (or create) a medium by name. A harness uses this to reach the same air
/// the daemon's simulated boards are sitting on.
pub fn medium(name: &str) -> Arc<Medium> {
    let mut reg = registry().lock().unwrap_or_else(|p| p.into_inner());
    reg.entry(name.to_string())
        .or_insert_with(|| Arc::new(Medium::default()))
        .clone()
}

/// Open one simulated board. Fails if `(medium, node)` is already claimed —
/// the same mistake as two tasks selecting one USB adapter, refused rather than
/// quietly shared.
pub fn open(cfg: SimConfig) -> Result<SimBus, BusError> {
    let air = medium(&cfg.medium);
    let gen;
    {
        let mut nodes = air.nodes.lock().unwrap_or_else(|p| p.into_inner());
        while nodes.len() <= cfg.node {
            let id = nodes.len();
            nodes.push(chip::Node::new(id));
        }
        let mine = &mut nodes[cfg.node];
        if mine.pulled {
            // The board is unplugged: there is no device to open, exactly
            // like a real CH341 that is not in the enumeration. The
            // daemon's reconnect fails here (and counts the attempt) until
            // the harness calls `replug`.
            return Err(BusError::Disconnected(
                "board is pulled (unplugged) — reopen refuses until replug".into(),
            ));
        }
        if mine.claimed {
            return Err(BusError::Io(format!(
                "sim medium {:?} node {} is already open — a second board needs its \
                 own node (sim board state is not shared)",
                cfg.medium, cfg.node
            )));
        }
        // A pull released the claim (the kernel does on unplug), so the
        // generation counts every claim and a replaced bus never releases a
        // claim that is not its own.
        mine.claimed = true;
        mine.claim_gen = mine.claim_gen.wrapping_add(1);
        gen = mine.claim_gen;
    }
    Ok(SimBus {
        air,
        node: cfg.node,
        cfg,
        levels: HashMap::new(),
        reset_low: false,
        claim_gen: gen,
    })
}

impl Drop for SimBus {
    fn drop(&mut self) {
        // Closing a board frees its node, so a harness can reopen one — but
        // only if the claim is still this board's. A reconnect drops the old
        // handle after a new one has claimed; releasing then would hand the
        // node to a second driver that never asked for it.
        if let Some(n) = self.air.lock().get_mut(self.node) {
            if n.claimed && n.claim_gen == self.claim_gen {
                n.claimed = false;
            }
        }
    }
}

impl Medium {
    /// How many boards are on this air.
    pub fn node_count(&self) -> usize {
        self.lock().len()
    }

    /// Put one frame in front of `node`, as if a transmitter had just started
    /// sending it: a board that is in RX hears it now, one that is not hears it
    /// the next time it arms an RX window. The park rides the node's *current*
    /// airframe, frozen at inject time — so an arm whose modem settings later
    /// differ (a survey run's energy map re-tuning to SF7/250, a baseline's
    /// foreign sync) neither receives nor detects it, exactly as a real radio
    /// cannot demodulate a foreign airframe.
    ///
    /// This is the harness hook, not a physical model — a real frame only exists
    /// because somebody transmitted it, and the simulator cannot conjure a real
    /// transmitter without also testing its own TX path. It exists because a test
    /// that races a scan loop's dwell timing fails for the wrong reason: parking
    /// the frame makes "did it reach the engine, the bridge and the far radio"
    /// the only question being asked.
    ///
    /// A frame over `chip::MAX_FRAME_LEN` 255 bytes is refused (`false`), the
    /// same ceiling every TX path enforces: the chip's length byte is a `u8`, so
    /// a longer frame cannot exist on this air — and delivering it anyway would
    /// wrap `GetRxBufferStatus`'s `as u8` and hand the reader a truncated lie.
    pub fn inject(&self, node: usize, frame: &[u8]) -> bool {
        self.inject_speed(node, frame, 0.0)
    }

    /// [`Medium::inject`] with the fixture's own airframe, for a board whose
    /// arms re-tune: a survey run's energy map arms SF7/250 and a cad-scan's
    /// other slot arms SF7/62, and a park that rode whatever the board was
    /// armed with at the inject moment would be undeliverable and
    /// undetectable by the slot the fixture is actually shaped for.
    pub fn inject_as(&self, node: usize, frame: &[u8], airframe: Airframe) -> bool {
        if frame.len() > chip::MAX_FRAME_LEN {
            return false;
        }
        let mut nodes = self.lock();
        match nodes.get_mut(node) {
            Some(n) => {
                let now = Instant::now();
                n.put_on_air(frame.to_vec(), airframe, now, chip::speed_of(0.0));
                true
            }
            None => false,
        }
    }

    /// [`Medium::inject`] with the caller's own wall-clock speed-up, for a
    /// harness that opened the board without one and still wants the fixture to
    /// land in the same millisecond as the rest of the run.
    pub fn inject_speed(&self, node: usize, frame: &[u8], speed: f64) -> bool {
        if frame.len() > chip::MAX_FRAME_LEN {
            return false;
        }
        let mut nodes = self.lock();
        match nodes.get_mut(node) {
            Some(n) => {
                // The park's airframe is frozen here, before any later arm
                // re-tunes the node — the survey run's energy map is the
                // case that proved the rule.
                let airframe = n.airframe();
                let now = Instant::now();
                n.put_on_air(frame.to_vec(), airframe, now, chip::speed_of(speed));
                true
            }
            None => false,
        }
    }

    /// Frames this board put on the air, oldest first.
    pub fn aired(&self, node: usize) -> Vec<Vec<u8>> {
        self.lock()
            .get(node)
            .map_or_else(Vec::new, |n| n.aired.clone())
    }

    /// Frames this board received, oldest first.
    pub fn received(&self, node: usize) -> Vec<Vec<u8>> {
        self.lock()
            .get(node)
            .map_or_else(Vec::new, |n| n.got.clone())
    }

    pub fn tx_count(&self, node: usize) -> usize {
        self.aired(node).len()
    }

    pub fn rx_count(&self, node: usize) -> usize {
        self.received(node).len()
    }

    /// The airframe a board is currently configured for — what the sim will and
    /// will not deliver to it.
    pub fn airframe(&self, node: usize) -> Option<Airframe> {
        self.lock().get(node).map(|n| n.airframe())
    }

    /// Whether a board is sitting in RX right now.
    pub fn is_rx(&self, node: usize) -> bool {
        self.lock().get(node).is_some_and(|n| n.is_rx())
    }

    /// Harness hook: pretend a foreign carrier is audible on this board's
    /// channel, so its next CAD reports *busy* although no frame is delivered
    /// (a weak signal, a non-LoRa interferer, or a collision — all of which CAD
    /// sees and RX does not). This is how a listen-before-talk deferral gets
    /// tested without racing a real transmitter; there is no physical model
    /// behind it, only the harness's say-so.
    pub fn set_channel_busy(&self, node: usize, busy: bool) -> bool {
        match self.lock().get_mut(node) {
            Some(n) => {
                n.channel_busy = busy;
                true
            }
            None => false,
        }
    }

    /// Harness hook: move one board's idle-air level, i.e. what its
    /// `GetRssiInst` answers while it sits in RX with nothing arriving. Default
    /// [`chip::NOISE_FLOOR_DBM`].
    pub fn set_noise_floor(&self, node: usize, dbm: i8) -> bool {
        match self.lock().get_mut(node) {
            Some(n) => {
                n.noise_floor_dbm = dbm;
                true
            }
            None => false,
        }
    }

    /// Harness hook: pretend this clone does not implement `GetRssiInst`, so the
    /// read answers zero bytes in every mode. Fact 7 (GetVersion is absent here)
    /// is the reason this hook exists: the honest failure of an assumed opcode is
    /// "the daemon has no floor to show", and that has to be tested, not hoped
    /// for. Another harness lie, like [`Self::set_channel_busy`].
    pub fn set_rssi_inst_absent(&self, node: usize, absent: bool) -> bool {
        match self.lock().get_mut(node) {
            Some(n) => {
                n.rssi_inst_absent = absent;
                true
            }
            None => false,
        }
    }

    /// Forget every counter (not the modem state): lets one medium be reused
    /// across assertions without leaking traffic between them.
    pub fn clear_counts(&self) {
        let mut nodes = self.lock();
        for n in nodes.iter_mut() {
            n.aired.clear();
            n.got.clear();
        }
    }

    /// Harness hook: **pull** one board — every bus call from it answers
    /// [`BusError::Disconnected`] until [`Medium::replug`]. This is the
    /// unplug: the daemon's scan loop must stop touching the chip, say so on
    /// every surface (event log, `/api/status`'s `radio_link`, the bus), and
    /// wait for the adapter to come back. The claim is **released**, because
    /// the kernel releases the interface on unplug: the old handle is dead
    /// weight, and a reconnect's `open` must succeed while that handle is
    /// still alive (its `Drop` then skips a claim that is not its own).
    pub fn pull(&self, node: usize) -> bool {
        match self.lock().get_mut(node) {
            Some(n) => {
                n.pulled = true;
                n.claimed = false;
                true
            }
            None => false,
        }
    }

    /// Harness hook: put a pulled board back. The chip itself is **not**
    /// reset — a real replug into the same port is the same board, and the
    /// daemon's reconnect runs the full bring-up (`open_radio`) anyway, which
    /// is what re-primes the chip.
    pub fn replug(&self, node: usize) -> bool {
        match self.lock().get_mut(node) {
            Some(n) => {
                n.pulled = false;
                true
            }
            None => false,
        }
    }

    /// Whether a board is currently pulled (the harness's own bookkeeping —
    /// a test asserts the pull landed before it waits on the daemon).
    pub fn is_pulled(&self, node: usize) -> bool {
        self.lock().get(node).is_some_and(|n| n.pulled)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<chip::Node>> {
        self.nodes.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// A simulated board speaking the SPI+GPIO contract of [`LoraBus`].
#[derive(Debug)]
pub struct SimBus {
    air: Arc<Medium>,
    node: usize,
    cfg: SimConfig,
    /// Output levels we were last told to drive, keyed by pin.
    levels: HashMap<Pin, bool>,
    /// NRST is active low: a low→high transition is the reset pulse.
    reset_low: bool,
    /// Which claim generation this handle holds (see [`open`]).
    claim_gen: u64,
}

impl SimBus {
    pub fn node(&self) -> usize {
        self.node
    }

    pub fn medium(&self) -> &Arc<Medium> {
        &self.air
    }

    /// A short, explicit line for the daemon's banner: never let a simulated
    /// board look like a hardware one in the log.
    pub fn describe(&self) -> String {
        format!(
            "sim medium {:?} node {} speed {} — SIMULATED, no radio hardware is in use",
            self.cfg.medium, self.node, self.cfg.speed
        )
    }

    /// Whether this board has been pulled (AGENTS fact 48): the harness's
    /// stand-in for "the USB adapter is gone". Every bus call answers
    /// [`BusError::Disconnected`] until [`Medium::replug`].
    fn pulled(&self) -> bool {
        self.air.is_pulled(self.node)
    }
}

impl LoraBus for SimBus {
    fn delay_ms(&mut self, ms: u64) {
        let s = f64::from(ms as u32) / 1000.0 / chip::speed_of(self.cfg.speed);
        if s > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(s));
        }
    }

    fn gpio_dir(&mut self, _pin: Pin, _output: bool) -> Result<(), BusError> {
        if self.pulled() {
            return Err(BusError::Disconnected("board pulled".into()));
        }
        Ok(())
    }

    fn gpio_write(&mut self, pin: Pin, value: bool) -> Result<(), BusError> {
        if self.pulled() {
            return Err(BusError::Disconnected("board pulled".into()));
        }
        if pin == self.cfg.reset_pin {
            // The driver pulses NRST low then high; only the rising edge resets.
            if !value {
                self.reset_low = true;
            } else if self.reset_low {
                self.reset_low = false;
                self.air.lock().iter_mut().for_each(|n| {
                    if n.id == self.node {
                        n.apply_reset_edge(true);
                    }
                });
            }
        }
        self.levels.insert(pin, value);
        Ok(())
    }

    fn gpio_read(&mut self, pin: Pin) -> Result<bool, BusError> {
        if self.pulled() {
            return Err(BusError::Disconnected("board pulled".into()));
        }
        if pin == self.cfg.busy_pin {
            // The sim never holds BUSY: every command it implements completes
            // immediately, and a fake BUSY stall would only test our patience.
            return Ok(false);
        }
        if pin == self.cfg.irq_pin {
            let mut nodes = self.air.lock();
            if let Some(n) = nodes.get_mut(self.node) {
                n.tick(Instant::now());
                return Ok(n.dio1());
            }
            return Ok(false);
        }
        Ok(self.levels.get(&pin).copied().unwrap_or(true))
    }

    fn frame(&mut self, _cs: Pin, out: &[u8], read_len: usize) -> Result<Vec<u8>, BusError> {
        if self.pulled() {
            return Err(BusError::Disconnected("board pulled".into()));
        }
        let mut nodes = self.air.lock();
        Ok(chip::command(
            nodes.as_mut(),
            self.node,
            out,
            read_len,
            Instant::now(),
            self.cfg.speed,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmesh_sx1262::{
        LoRaParams, Sx1262, IRQ_CAD_DETECTED, IRQ_CAD_DONE, IRQ_RX_DONE, IRQ_TIMEOUT, IRQ_TX_DONE,
    };

    /// A plain LoRa airframe for the chip-level tests: SF7/500 kHz is only a few
    /// milliseconds of airtime, so the suite stays fast at any speed.
    fn airframe(sync: u16) -> LoRaParams {
        LoRaParams {
            freq_hz: 906_875_000,
            bw_khz: 500,
            sf: 7,
            cr: 5,
            preamble: 8,
            payload_len: 0xFF,
            crc: true,
            invert_iq: false,
            sync_word: sync,
            ldro_override: Some(false),
        }
    }

    /// One simulated board with a driver on top, brought up to LoRa on `p`.
    fn radio(medium: &str, node: usize, speed: f64, p: &LoRaParams) -> Sx1262<SimBus> {
        let bus = open(SimConfig {
            medium: medium.into(),
            node,
            speed,
            ..Default::default()
        })
        .expect("open sim board");
        let mut r = Sx1262::new(bus, 0, 2, 4).expect("radio init");
        r.reset().expect("reset");
        r.standby_rc().expect("standby");
        r.set_dio3_tcxo().expect("tcxo");
        r.set_lora().expect("lora");
        r.set_buffer_base(0, 0).expect("buffer base");
        r.set_rf_frequency(p.freq_hz).expect("freq");
        r.set_lora_params(p).expect("params");
        r
    }

    /// TX one frame: exactly what `rustmesh_radio::tx_frame` does, minus the guard the
    /// real bridge needs because the clone never latches TxDone.
    fn tx(r: &mut Sx1262<SimBus>, frame: &[u8]) {
        r.set_irq(rustmesh_sx1262::IRQ_TX_DONE | rustmesh_sx1262::IRQ_TIMEOUT)
            .expect("irq params");
        r.set_payload_len(frame.len() as u8).expect("len");
        r.write_buffer(0, frame).expect("write buffer");
        r.clear_irq(rustmesh_sx1262::IRQ_ALL).expect("clear");
        r.set_tx_md().expect("set tx");
    }

    /// Poll for an RX-Done like the scan loop does (the sim resolves time on any
    /// bus access, so polling *is* the clock).
    fn wait_rx_done(r: &mut Sx1262<SimBus>, ms: u64) -> Option<u16> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            let irq = r.irq_status().expect("irq");
            if irq & rustmesh_sx1262::IRQ_RX_DONE != 0 {
                return Some(irq);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    fn rx(r: &mut Sx1262<SimBus>) {
        r.set_rx(u32::MAX).expect("set rx");
    }

    #[test]
    fn a_sim_board_reports_rc_then_xtal_standby() {
        // The exact byte pair `rmesh probe` calls healthy: TCXO power is what
        // moves it, so a sim that skipped the TCXO would look alive to a probe
        // and could not be trusted for anything else.
        let mut r = radio("probe", 0, 20.0, &airframe(0x24B4));
        assert_eq!(r.get_status().unwrap() & 0x70, 0x20);
        r.reset().unwrap();
        let after_reset = r.get_status().unwrap();
        assert_eq!(after_reset, 0x2A, "{after_reset:#04x} after reset");
        r.set_dio3_tcxo().unwrap();
        r.standby_xtal().unwrap();
        assert_eq!(r.get_status().unwrap(), 0x32);
    }

    #[test]
    fn the_sync_word_is_register_0740_and_writes_stick() {
        // Fact 14: reset value 0x1424 (the MeshCore/private byte) and honouring
        // writes — a slot that failed to re-assert its sync would be deaf here
        // exactly as it is on the bench.
        let mut r = radio("sync", 0, 20.0, &airframe(0x24B4));
        assert_eq!(r.read_register(0x0740, 2).unwrap(), vec![0x24, 0xB4]);
        r.set_sync_word(0x1424).unwrap();
        assert_eq!(r.read_register(0x0740, 2).unwrap(), vec![0x14, 0x24]);
        r.reset().unwrap();
        assert_eq!(r.read_register(0x0740, 2).unwrap(), vec![0x14, 0x24]);
    }

    /// Poll until one of `mask` latches, like the scan loop polls CADDone.
    fn wait_bits(r: &mut Sx1262<SimBus>, mask: u16, ms: u64) -> Option<u16> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            let irq = r.irq_status().ok()?;
            if irq & mask != 0 {
                return Some(irq);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    #[test]
    fn cad_on_an_empty_air_reports_done_and_no_detection() {
        // The "channel is idle" answer every scanner is built on.
        let mut r = radio("cad-idle", 0, 20.0, &airframe(0x24B4));
        r.enter_cad(0x01, 24, 10, 0x00, 0).expect("enter cad");
        let irq = wait_bits(&mut r, IRQ_CAD_DONE, 500).expect("CAD_DONE");
        assert_eq!(irq & IRQ_CAD_DETECTED, 0, "{irq:#06x}");
        assert_eq!(r.get_status().unwrap() & 0x70, 0x20, "exit 0 -> standby");
    }

    #[test]
    fn cad_exit_zero_detects_and_then_the_drivers_set_rx_delivers() {
        // The scanner's whole shape: CAD detects a preamble, exit mode `0x00`
        // returns to standby, and the driver re-arms RX itself. The queued
        // frame is delivered only by that re-arm, which is the hand-off the
        // bench proved on air (fact 35) and the reason `CAD_RX` is not used.
        let p = airframe(0x24B4);
        let mut r = radio("cad-hit", 0, 20.0, &p);
        let air = medium("cad-hit");
        let frame = vec![0x11, 0x22, 0x33, 0x44];
        assert!(air.inject(0, &frame), "node 0 is open");

        r.enter_cad(0x01, 24, 10, 0x00, 0).expect("enter cad");
        let irq = wait_bits(&mut r, IRQ_CAD_DONE, 500).expect("CAD_DONE");
        assert!(irq & IRQ_CAD_DETECTED != 0, "no detection: {irq:#06x}");
        assert_eq!(r.get_status().unwrap() & 0x70, 0x20, "CAD only, standby");

        // The hand-off: re-arm RX and the frame the CAD saw arrives.
        rx(&mut r);
        let seen = wait_rx_done(&mut r, 500).is_some();
        assert!(seen, "set_rx after CAD did not deliver the frame");
        assert_eq!(air.received(0).last().cloned(), Some(frame));
    }

    #[test]
    fn cad_reports_a_foreign_carrier_that_delivers_no_frame() {
        // The LBT case: a weak/interfering carrier keeps the channel busy, so
        // CAD detects, but there is no frame to receive. The harness hook is
        // the only way to ask that question without racing a real sender.
        let mut r = radio("cad-foreign", 0, 20.0, &airframe(0x24B4));
        let air = medium("cad-foreign");
        assert!(air.set_channel_busy(0, true));
        r.enter_cad(0x01, 24, 10, 0x00, 0).expect("enter cad");
        let irq = wait_bits(&mut r, IRQ_CAD_DONE, 500).expect("CAD_DONE");
        assert!(irq & IRQ_CAD_DETECTED != 0, "CAD must see the carrier");
        assert!(air.received(0).is_empty(), "a carrier is not a frame");
        assert!(air.set_channel_busy(0, false));
        rx(&mut r);
        assert!(
            wait_bits(&mut r, IRQ_RX_DONE, 40).is_none(),
            "the foreign carrier must not materialise as a frame"
        );
    }

    #[test]
    fn a_reset_does_not_switch_off_someone_elses_carrier() {
        // The air is not ours to reset. `channel_busy` models a foreign carrier,
        // so the bring-up reset must leave it standing: a harness that set the
        // hook just after `open` used to race that reset, which is how a fast
        // runner answered 44 487 clear CAD probes where a slower machine
        // answered detections. Fails the moment `reset_chip` clears it again.
        let mut r = radio("cad-reset-keeps-carrier", 0, 20.0, &airframe(0x24B4));
        let air = medium("cad-reset-keeps-carrier");
        assert!(air.set_channel_busy(0, true));
        r.reset().expect("bring-up reset");
        r.enter_cad(0x01, 24, 10, 0x00, 0).expect("enter cad");
        let irq = wait_bits(&mut r, IRQ_CAD_DONE, 500).expect("CAD_DONE");
        assert!(
            irq & IRQ_CAD_DETECTED != 0,
            "our reset switched off someone else's transmitter: {irq:#06x}"
        );
        assert!(air.received(0).is_empty(), "a carrier is not a frame");
        assert!(air.set_channel_busy(0, false));
    }

    #[test]
    fn cad_rx_is_the_dead_end_it_is_on_the_bench() {
        // Exit mode `0x01` (CAD_RX) enters RX itself and bypasses the driver's
        // re-arm: the mode is right, no frame ever follows (fact 35). The sim
        // keeps that failure so a scheduler cannot pass here on CAD_RX.
        let p = airframe(0x24B4);
        let mut r = radio("cad-rx", 0, 20.0, &p);
        let air = medium("cad-rx");
        assert!(air.inject(0, &[0x01, 0x02, 0x03, 0x04]));
        // 8 symbols of RX-on-detection, the yayrf setting.
        r.enter_cad(0x01, 24, 10, 0x01, 8 * 128 * 64 / 1000)
            .expect("enter cad rx");
        let irq = wait_bits(&mut r, IRQ_CAD_DONE, 500).expect("CAD_DONE");
        assert!(irq & IRQ_CAD_DETECTED != 0, "no detection: {irq:#06x}");
        assert_eq!(r.get_status().unwrap() & 0x70, 0x50, "CAD_RX is in RX");
        assert!(
            wait_bits(&mut r, IRQ_RX_DONE, 100).is_none(),
            "CAD_RX must never deliver a frame on this clone"
        );
    }

    #[test]
    fn a_matching_board_in_rx_hears_the_frame() {
        let p = airframe(0x24B4);
        let mut a = radio("exchange", 0, 20.0, &p);
        let mut b = radio("exchange", 1, 20.0, &p);
        rx(&mut b);
        let frame = vec![0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
        tx(&mut a, &frame);
        assert!(
            wait_rx_done(&mut b, 500).is_some(),
            "a matched airframe in RX must receive"
        );
        let (len, ptr) = b.rx_buffer_status().unwrap();
        assert_eq!(len as usize, frame.len());
        assert_eq!(b.read_buffer(ptr, len as usize).unwrap(), frame);
        let (rssi, snr4, _) = b.packet_status().unwrap();
        assert!(rssi < 0 && snr4 > 0, "metrics are plausible: {rssi}/{snr4}");
        let air = medium("exchange");
        assert_eq!(air.aired(0), vec![frame.clone()]);
        assert_eq!(air.received(1), vec![frame]);
    }

    #[test]
    fn a_board_that_is_not_listening_does_not_hear() {
        // The physical rule: a real frame needs a receiver armed for its
        // preamble. Standby is not listening.
        let p = airframe(0x1424);
        let mut a = radio("deaf", 0, 20.0, &p);
        let mut b = radio("deaf", 1, 20.0, &p);
        b.standby_rc().unwrap();
        tx(&mut a, &[0xAA; 8]);
        assert!(wait_rx_done(&mut b, 60).is_none());
        assert_eq!(medium("deaf").rx_count(1), 0);
    }

    #[test]
    fn a_differing_airframe_is_deaf() {
        // Every knob a slot exposes is also a filter on the air, so a slot that
        // mis-applies one is wrong here the way it would be wrong on air.
        for (name, tweak) in [
            ("sync", 1),
            ("sf", 2),
            ("bw", 3),
            ("freq", 4),
            ("cr", 5),
            ("ldro", 6),
            ("iq", 7),
        ] {
            let mut p = airframe(0x24B4);
            match tweak {
                1 => p.sync_word = 0x1424,
                2 => p.sf = 8,
                3 => p.bw_khz = 250,
                4 => p.freq_hz = 908_425_000,
                5 => p.cr = 8,
                6 => p.ldro_override = Some(true),
                _ => p.invert_iq = true,
            }
            let mine = format!("deaf-{name}");
            let mut a = radio(&mine, 0, 20.0, &airframe(0x24B4));
            let mut b = radio(&mine, 1, 20.0, &p);
            rx(&mut b);
            tx(&mut a, &[0x5A; 10]);
            let heard = wait_rx_done(&mut b, 60).is_some();
            assert!(!heard, "{name}: a mismatched airframe must not decode");
        }
    }

    #[test]
    fn the_rx_buffer_reads_empty_until_an_rx_done() {
        // Fact 18, encoded in the model: a listener that reads the buffer
        // without gating on RX-Done gets nothing, rather than a plausible
        // looking phantom of whatever was in SRAM.
        let p = airframe(0x24B4);
        let mut a = radio("stale", 0, 20.0, &p);
        tx(&mut a, &[0x01, 0x02, 0x03]);
        let mut b = radio("stale", 1, 20.0, &p);
        assert_eq!(b.rx_buffer_status().unwrap(), (0, 0));
        b.write_buffer(0, &[0xFF, 0xFE, 0xFD]).unwrap();
        assert_eq!(
            b.rx_buffer_status().unwrap(),
            (0, 0),
            "junk in SRAM is not a packet"
        );
    }

    #[test]
    fn injected_frames_arrive_on_the_next_rx_arm() {
        // The determinism hook the fabric test leans on.
        let p = airframe(0x24B4);
        let mut b = radio("inject", 0, 20.0, &p);
        let air = medium("inject");
        let frame = vec![0xDE, 0xAD, 0xBE, 0xEF];
        assert!(air.inject(0, &frame), "board not open");
        assert_eq!(air.rx_count(0), 0, "standby is not listening");
        rx(&mut b);
        assert!(
            wait_rx_done(&mut b, 200).is_some(),
            "a parked frame must arrive on the next arm"
        );
        assert_eq!(air.received(0), vec![frame]);
    }

    /// The survey's hand-off, priced: an eight-symbol probe window plus `0x9F`
    /// must be enough to hear a frame far longer than the window, and *without*
    /// the bit the same window must abandon it. Both halves matter — a short
    /// window is only affordable because a false alarm still expires on the
    /// timer, while a real preamble gets to finish (fact 35's hand-off rule,
    /// which this clone implements for a plain `SetRx`).
    #[test]
    fn stop_rx_timer_on_preamble_lets_a_long_frame_finish() {
        // SF11/125: 16.4 ms symbols, so eight of them are ~131 ms of window and
        // a 4-byte frame is ~610 ms of air. At `speed = 20` that is 6.5 ms of
        // window against 30 ms of frame — the frame outlasts the window either
        // way, and only the bit decides what the chip does about it.
        let p = LoRaParams {
            sf: 11,
            bw_khz: 125,
            preamble: 16,
            ..airframe(0x24B4)
        };
        let frame = vec![0x00, 0x11, 0x22, 0x33];

        let mut armed = radio("timer-on", 0, 20.0, &p);
        assert!(medium("timer-on").inject(0, &frame));
        armed
            .set_stop_rx_timer_on_preamble(true)
            .expect("SetStopRxTimerOnPreambleDetect");
        armed.set_rx(131).expect("short probe window");
        assert!(
            wait_rx_done(&mut armed, 500).is_some(),
            "0x9F must let a frame longer than the window complete"
        );
        assert_eq!(medium("timer-on").received(0), vec![frame.clone()]);
        assert!(
            medium("timer-on").is_rx(0),
            "a stopped window does not drop the chip out of RX"
        );

        let mut plain = radio("timer-off", 0, 20.0, &p);
        assert!(medium("timer-off").inject(0, &frame));
        plain.set_rx(131).expect("the same window, bit off");
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut expired = false;
        while Instant::now() < deadline {
            if plain.irq_status().expect("irq") & IRQ_TIMEOUT != 0 {
                expired = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(expired, "without 0x9F the window must expire on the timer");
        assert!(
            !medium("timer-off").is_rx(0),
            "an expired window leaves the chip in standby, which is what makes \
             a false alarm cheap"
        );
    }

    #[test]
    fn tx_done_pulses_dio1_after_the_airtime() {
        // `rustmesh_radio::tx_frame` ends a burst by polling DIO1, so the sim has to
        // raise it — and only after the frame's own airtime.
        let p = airframe(0x24B4);
        let mut a = radio("txdone", 0, 20.0, &p);
        a.set_irq(IRQ_TX_DONE).unwrap();
        tx(&mut a, &[0x77; 32]);
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut pulsed = false;
        while Instant::now() < deadline {
            if a.bus().gpio_read(6).unwrap() {
                pulsed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pulsed, "DIO1 must pulse on TxDone");
        assert!(a.irq_status().unwrap() & IRQ_TX_DONE != 0);
    }

    #[test]
    fn two_boards_cannot_claim_one_node() {
        let _a = open(SimConfig::new("dupe", 0)).expect("first claim");
        let e = open(SimConfig::new("dupe", 0)).unwrap_err().to_string();
        assert!(e.contains("already open"), "{e}");
        assert!(open(SimConfig::new("dupe", 1)).is_ok(), "node 1 is free");
    }

    #[test]
    fn mediums_are_separate_air() {
        let p = airframe(0x24B4);
        let mut a = radio("net-a", 0, 20.0, &p);
        let mut b = radio("net-b", 0, 20.0, &p);
        rx(&mut b);
        tx(&mut a, &[0x33; 12]);
        assert!(wait_rx_done(&mut b, 60).is_none());
        assert_eq!(medium("net-b").rx_count(0), 0);
    }

    /// The inject hook obeys the same 255-byte ceiling every TX path enforces
    /// (`chip::MAX_FRAME_LEN`): the chip's length byte is a `u8`, so a longer
    /// frame cannot exist on this air. Before the refusal, a >255 park was
    /// delivered and `GetRxBufferStatus`'s `as u8` silently truncated it into a
    /// plausible-looking lie.
    #[test]
    fn a_parked_frame_over_the_255_ceiling_is_refused() {
        let p = airframe(0x24B4);
        let mut b = radio("inject-ceiling", 0, 20.0, &p);
        let air = medium("inject-ceiling");
        rx(&mut b);

        let frame = vec![0xCDu8; 256];
        assert!(
            !air.inject(0, &frame),
            "a 256-byte frame must be refused, not delivered truncated"
        );
        assert_eq!(air.rx_count(0), 0, "the refusal parks nothing");
        assert!(wait_rx_done(&mut b, 60).is_none());

        let frame = vec![0xCDu8; 255];
        assert!(
            air.inject(0, &frame),
            "255 bytes is the ceiling, not over it"
        );
        assert!(
            wait_rx_done(&mut b, 2_000).is_some(),
            "the 255-byte frame must still arrive"
        );
        assert_eq!(air.received(0), vec![frame]);
    }
    /// AGENTS fact 26's distinction, made testable: **a pulled board is not a
    /// wedge.** Every bus call answers `Disconnected` while it is out, and the
    /// same handle works again after `replug` — a driver that cannot tell those
    /// apart hammers a handle libusb has already reported gone.
    #[test]
    fn a_pulled_board_answers_disconnected_until_it_is_replugged() {
        let spec = airframe(0x1424);
        let name = "pull-model";
        let mut r = radio(name, 0, 0.0, &spec);
        let air = medium(name);

        // A live board: its status register is readable.
        assert!(r.get_status().is_ok(), "a live board answers");

        assert!(air.pull(0), "the harness pulls node 0");
        assert!(air.is_pulled(0));
        // `GetStatus` goes through `gpio_get`/SPI, so it now fails as gone —
        // not as a timeout and not as a generic io error.
        let err = r.get_status().expect_err("a pulled board cannot answer");
        // `Error::Bus` wraps the transport's own class, so this asserts the
        // *class* survives the driver: a pulled board must not look like a
        // timeout, a busy bus or a wedge.
        assert!(
            matches!(
                err,
                rustmesh_sx1262::Error::Bus(rustmesh_sx1262::BusError::Disconnected(_))
            ),
            "an unplug is its own error class, got {err:?}"
        );

        // Replug: the same handle works again, with no re-open dance in between
        // (the driver's own reconnect runs `open_radio`, which this proves is
        // not required for a harness that never released the handle).
        assert!(air.replug(0), "the harness puts it back");
        assert!(!air.is_pulled(0));
        assert!(r.get_status().is_ok(), "a replugged board answers");
    }
}

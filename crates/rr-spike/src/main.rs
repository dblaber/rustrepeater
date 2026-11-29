//! Phase-0 bring-up probe for MeshToad (CH341 + SX1262).
//!
//! Runs a sequence of checks and prints PASS/FAIL per step:
//! 1. open CH341, init GPIO
//! 2. hardware reset
//! 3. GetVersion (expect SX1262 revision bytes)
//! 4. FIFO write/read round-trip
//! 5. calib + LoRa setup, TX one-shot, expect TxDone IRQ
//! 6. enter continuous RX, expect clean (no) IRQ, report errors register

use std::io::{self, Write};
use std::time::{Duration, Instant};

use rr_ch341::{Ch341, Pin, Selector};
use rr_sx1262::{LoRaParams, LoraBus, Sx1262};

/// Wires a Ch341 to the LoraBus trait with MeshToad's default pin map
/// (CS=GPIO0, RESET=GPIO1, BUSY=GPIO2).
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

fn print_pins(bus: &mut Ch341Bus) {
    let mut line = String::from("pin levels: ");
    for p in 0..8u8 {
        match bus.gpio_read(p) {
            Ok(v) => line.push_str(&format!("{p}={} ", v as u8)),
            Err(e) => line.push_str(&format!("{p}=ERR({e}) ")),
        }
    }
    println!("{line}");
}

fn spi_experiments(bus: &mut Ch341Bus) {
    use std::thread::sleep;
    let _ = &sleep; // keep import simple
                    // reset radio
    bus.gpio_dir(0, true).ok();
    bus.gpio_dir(1, true).ok();
    bus.gpio_dir(2, true).ok();
    bus.gpio_write(0, true).ok();
    bus.gpio_write(2, false).ok();
    std::thread::sleep(Duration::from_millis(2));
    bus.gpio_write(2, true).ok();
    std::thread::sleep(Duration::from_millis(5));
    // wait busy low
    for _ in 0..50 {
        if !bus.gpio_read(4).unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let csx = |b: &mut Ch341Bus, h: &[u8], r: usize| {
        b.gpio_write(0, false).ok();
        let res = b.dev.spi_frame(h, r);
        b.gpio_write(0, true).ok();
        res
    };
    // A: GetVersion, all clocked MISO (write-mode returns full stream)
    let r = csx(bus, &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0);
    println!(
        "A GetVersion full-stream      : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
    // B: GetStatus (0xC0), full stream
    let r = csx(bus, &[0xC0, 0xFF, 0xFF], 0);
    println!(
        "B GetStatus full-stream       : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
    // C: WriteBuffer 5 bytes then ReadBuffer (known-good pattern, control)
    let wb = vec![0x0E, 0x00, 0xDE, 0xAD, 0xBE, 0xEF, 0x11];
    let r = csx(bus, &wb, 0);
    println!("C WriteBuffer ack             : {:?}", r);
    let mut rb = vec![0x1E, 0x00];
    let r = csx(
        bus,
        &{
            rb.extend(vec![0xFF; 5]);
            rb
        },
        0,
    );
    println!(
        "C ReadBuffer full-stream      : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
    // D: GetVersion again right after traffic
    let r = csx(bus, &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0);
    println!(
        "D GetVersion after traffic    : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
    // E: WriteRegister test + ReadRegister back (3-byte headers)
    let r = csx(bus, &[0x0D, 0x08, 0xD7, 0x42], 0);
    println!("E WriteRegister               : {:?}", r);
    let r = csx(bus, &[0x1D, 0x08, 0xD7, 0xFF], 0);
    println!(
        "E ReadRegister full-stream    : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
    // F: GetVersion with header padded (opcode + 0x00 addr byte first)
    let r = csx(bus, &[0x01, 0x00, 0xFF, 0xFF, 0xFF, 0xFF], 0);
    println!(
        "F GetVersion w/ extra byte    : {:?}",
        r.map(|v| v.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>())
            .map(|v| v.join(" "))
    );
}

fn tcxo_sweep(bus: &mut Ch341Bus) {
    use std::time::Duration;
    bus.gpio_dir(1, true).ok();
    bus.gpio_write(1, true).ok();
    let mut radio = Sx1262::new(bus, 0, 2, 4).expect("radio");
    for v in [0u8, 0x02, 0x03, 0x04, 0x05, 0x06] {
        radio.reset().ok();
        radio.standby_rc().ok();
        radio.set_lora().ok();
        if v != 0 {
            radio.set_dio3_tcxo_voltage(v).ok();
        }
        std::thread::sleep(Duration::from_millis(500));
        radio.standby_xtal().ok();
        std::thread::sleep(Duration::from_millis(50));
        let st = radio.get_status().unwrap_or(0);
        let err = {
            let b = radio.bus();
            b.gpio_write(0, false).ok();
            let r = b.dev.spi_frame(&[0x17], 3);
            b.gpio_write(0, true).ok();
            r.unwrap_or_default()
        };
        println!(
            "voltage {v:#04X}: status {st:#04X} mode={} err_raw {err:?}",
            mode_of(st)
        );
    }
}

fn mode_of(st: u8) -> u8 {
    (st >> 4) & 7
}

fn mode_name(st: u8) -> &'static str {
    match st & 0x70 {
        0x20 => "STBY_RC",
        0x30 => "STBY_XOSC",
        0x40 => "FS",
        0x50 => "RX",
        0x60 => "TX",
        0x10 => "SLEEP",
        _ => "??",
    }
}

fn raw_read(radio: &mut Sx1262<&mut Ch341Bus>, op: u8, n: usize) -> Vec<u8> {
    let b = radio.bus();
    b.gpio_write(0, false).ok();
    let r = b.dev.spi_frame(&[op], n);
    b.gpio_write(0, true).ok();
    r.unwrap_or_default()
}

fn modes_probe(radio: &mut Sx1262<&mut Ch341Bus>) {
    use std::time::Duration;
    radio.standby_rc().ok();
    radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    println!("ERR after clear: {:?}", raw_read(radio, 0x17, 4));
    println!("IRQ after clear: {:?}", raw_read(radio, 0x12, 4));
    radio.standby_xtal().ok();
    let st = radio.get_status().unwrap_or(0);
    println!("standby_xtal: {st:#04X} {}", mode_name(st));
    println!("ERR in XOSC: {:?}", raw_read(radio, 0x17, 4));
    radio.set_rf_frequency(lab_freq()).ok();
    radio.set_lora().ok();
    radio.set_rx(0xFF_FFFF).ok();
    std::thread::sleep(Duration::from_millis(5));
    let st = radio.get_status().unwrap_or(0);
    println!("set_rx: {st:#04X} {}", mode_name(st));
    let r1 = radio.read_register(0x015C, 1);
    std::thread::sleep(Duration::from_millis(120));
    let r2 = radio.read_register(0x015C, 1);
    println!("RSSI reg samples: {r1:?} then {r2:?}");
    println!("IRQ in RX: {:?}", raw_read(radio, 0x12, 4));
    println!("ERR in RX: {:?}", raw_read(radio, 0x17, 4));
    radio.standby_rc().ok();
    radio.set_tx(100).ok();
    for t in (0..200).step_by(10) {
        std::thread::sleep(Duration::from_millis(10));
        let st = radio.get_status().unwrap_or(0);
        let irq = raw_read(radio, 0x12, 4);
        println!("t={t:>3}ms {st:#04X} {:<10} irqraw {irq:?}", mode_name(st));
    }
    println!("ERR post-TX: {:?}", raw_read(radio, 0x17, 4));
    radio.standby_rc().ok();
}

fn hybrid(bus: &mut Ch341Bus) {
    const CS: u8 = 0;
    const MISO: u8 = 7;
    const RST: u8 = 2;
    const BUSY: u8 = 4;
    const SCK: u8 = 3;
    const MOSI: u8 = 5;
    bus.gpio_dir(CS, true).ok();
    bus.gpio_dir(1, true).ok();
    bus.gpio_dir(RST, true).ok();
    bus.gpio_write(CS, true).ok();
    bus.gpio_write(1, true).ok();
    bus.gpio_write(RST, false).ok();
    std::thread::sleep(Duration::from_millis(2));
    bus.gpio_write(RST, true).ok();
    std::thread::sleep(Duration::from_millis(10));
    for _ in 0..50 {
        if !bus.gpio_read(BUSY).unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let hexs = |v: &Result<Vec<u8>, _>| match v {
        Ok(v) => v
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(e) => format!("ERR {e}"),
    };
    // header bit-banged, pads streamed
    let csx = |b: &mut Ch341Bus, hdr: &[u8], rd: usize| {
        b.gpio_write(CS, false).ok();
        let pre = b.dev.bit_bang_bytes(SCK, MOSI, hdr);
        let r = pre.and_then(|()| b.dev.spi_frame(&[], rd));
        b.gpio_write(CS, true).ok();
        r
    };
    // T0: full bit-bang incl. readback by UIO MISO sampling (no SPI engine at all)
    let t0 = |b: &mut Ch341Bus, hdr: &[u8], rd: usize| -> Vec<u8> {
        b.gpio_write(CS, false).ok();
        for &byte in hdr {
            for i in (0..8).rev() {
                b.gpio_write(SCK, false).ok();
                b.gpio_write(MOSI, (byte >> i) & 1 != 0).ok();
                b.gpio_write(SCK, true).ok();
            }
        }
        b.gpio_write(SCK, false).ok();
        let mut out = Vec::new();
        for _ in 0..rd {
            let mut byte = 0u8;
            for i in (0..8).rev() {
                b.gpio_write(SCK, true).ok();
                if b.gpio_read(MISO).unwrap_or(false) {
                    byte |= 1 << i;
                }
                b.gpio_write(SCK, false).ok();
            }
            out.push(byte);
        }
        b.gpio_write(CS, true).ok();
        out
    };
    let t3 = |b: &mut Ch341Bus, hdr: &[u8]| {
        b.gpio_write(CS, false).ok();
        for &byte in hdr {
            for i in (0..8).rev() {
                b.gpio_write(SCK, false).ok();
                b.gpio_write(MOSI, (byte >> i) & 1 != 0).ok();
                b.gpio_write(SCK, true).ok();
            }
        }
        b.gpio_write(SCK, false).ok();
        b.gpio_write(CS, true).ok();
    };
    let s0 = t0(bus, &[0xC0], 2);
    println!("T0 pure-UIO GetStatus:     {:02X?} (want ~2X)", s0);
    let v0 = t0(bus, &[0x01], 6);
    println!(
        "T1 pure-UIO GetVersion:    {:02X?} (want 00 00 3x/6x xx)",
        v0
    );
    // T2: ReadRegister of reset-value reg 0x08D7 (42 at reset), no writes yet
    for (hi, lo) in [(0x08u8, 0xD7u8), (0x08, 0xD8), (0x08, 0x89), (0x08, 0x88)] {
        let r = t0(bus, &[0x1D, hi, lo], 4);
        println!("T2 ReadReg {hi:02X}{lo:02X}:       {:02X?} (4 reads)", r);
    }
    // T3: write then read
    t3(bus, &[0x0D, 0x08, 0xD7, 0x27]);
    std::thread::sleep(Duration::from_millis(5));
    let r3 = t0(bus, &[0x1D, 0x08, 0xD7], 4);
    println!("T3 ReadReg 08D7:         {:02X?} (want 27)", r3);
    // T5: even control: standby_rc then GetStatus mode bits must change
    t3(bus, &[0x80, 0x00]);
    let m = t0(bus, &[0xC0], 1);
    println!(
        "T5 status after STBY_RC:   {:02X?} (mode bits=001 => 0x2X)",
        m
    );
    let v = csx(bus, &[0x01], 6);
    println!("H1 GetVersion stream-miso: {}", hexs(&v));
    let s = csx(bus, &[0xC0], 3);
    println!("H2 GetStatus:              {}", hexs(&s));
    csx(bus, &[0x0D, 0x08, 0xD7, 0x42], 0).ok();
    std::thread::sleep(Duration::from_millis(5));
    let r = csx(bus, &[0x1D, 0x08, 0xD7], 3);
    println!("H3 ReadRegister 08D7:      {} (want 42)", hexs(&r));
    // even-opcode pure-stream sanity
    bus.gpio_write(CS, false).ok();
    bus.dev
        .spi_write(&[0x0E, 0x00, 0xDE, 0xAD, 0xBE, 0xEF])
        .ok();
    bus.gpio_write(CS, true).ok();
    bus.gpio_write(CS, false).ok();
    let f = bus.dev.spi_read(&[0x1E, 0x00], 5);
    bus.gpio_write(CS, true).ok();
    println!("H4 FIFO round-trip:        {} (want DE AD BE EF)", hexs(&f));
}

fn opcode_scan(bus: &mut Ch341Bus) {
    bus.gpio_dir(0, true).ok();
    bus.gpio_dir(1, true).ok();
    bus.gpio_dir(2, true).ok();
    bus.gpio_write(0, true).ok();
    bus.gpio_write(1, true).ok();
    bus.gpio_write(2, false).ok();
    std::thread::sleep(Duration::from_millis(2));
    bus.gpio_write(2, true).ok();
    std::thread::sleep(Duration::from_millis(5));
    for _ in 0..50 {
        if !bus.gpio_read(4).unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let csx = |b: &mut Ch341Bus, h: &[u8]| {
        b.gpio_write(0, false).ok();
        let res = b.dev.spi_frame(h, 0);
        b.gpio_write(0, true).ok();
        res
    };
    let hexs = |r: &Result<Vec<u8>, _>| match r {
        Ok(v) => v
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        Err(e) => format!("ERR {e}"),
    };
    for op in 0x00u8..=0xFF {
        let hdr = [op, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        let r = csx(bus, &hdr);
        let h = hexs(&r);
        // quiet = all A8/AA = chip silent
        let quiet = h.split(' ').all(|b| b == "A8" || b == "AA");
        if !quiet {
            println!("op {op:02X}: {h}");
        }
        // keep chip from drifting: restore standby occasionally
        if op % 32 == 31 {
            let _ = csx(bus, &[0x80, 0x00]);
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    println!("scan done");
}

fn step(name: &str, ok: bool) {
    println!("[{}] {}", if ok { "PASS" } else { "FAIL" }, name);
    io::stdout().flush().ok();
}

fn diag_reset(bus: &mut Ch341Bus) {
    use std::thread::sleep;
    println!("-- diag: reset/pin trace --");
    for p in 0..6u8 {
        bus.gpio_dir(p, p == 0 || p == 1 || p == 2).ok();
    }
    bus.gpio_write(0, true).ok();
    bus.gpio_write(1, true).ok();
    bus.gpio_write(2, true).ok();
    println!("idle       : {}", pinline(bus));
    bus.gpio_write(2, false).ok();
    println!("reset low  : {}", pinline(bus));
    sleep(Duration::from_millis(2));
    println!("reset low+2: {}", pinline(bus));
    bus.gpio_write(2, true).ok();
    for d in [0u64, 1, 2, 4, 8, 16, 32, 64, 128] {
        sleep(Duration::from_millis(d));
        println!("post-reset @~{d}ms: {}", pinline(bus));
    }
    // raw GetVersion ignoring busy
    let mut hdr = vec![0x01u8];
    hdr.extend_from_slice(&[0xFF; 4]);
    let v = {
        bus.gpio_write(0, false).ok();
        let r = bus.dev.spi_frame(&hdr, 0);
        bus.gpio_write(0, true).ok();
        r
    };
    println!("raw GetVersion (busy ignored): {v:?}");
    // same via read-back of all clocked bytes
    let mut hdr2 = vec![0x01u8, 0, 0, 0, 0, 0];
    let r = {
        bus.gpio_write(0, false).ok();
        let r = bus.dev.spi_frame(&hdr2, 0);
        bus.gpio_write(0, true).ok();
        r
    };
    println!("raw version all-miso: {r:?}");
    hdr2.clear();
}

fn pinline(bus: &mut Ch341Bus) -> String {
    let mut line = String::new();
    for p in 0..8u8 {
        let v = match bus.gpio_read(p) {
            Ok(v) => (v as u8).to_string(),
            Err(_) => "x".into(),
        };
        line.push_str(&format!("{p}:{v} "));
    }
    line
}

/// Opens the adapter `--usb <selector>` names (see `rr-cli devices`), or the
/// only one present. Two radios on the bench means every tool has to be able
/// to say which one it drives.
fn open_adapter() -> Result<Ch341, rr_ch341::Error> {
    let argv: Vec<String> = std::env::args().collect();
    match argv.iter().position(|a| a == "--usb") {
        Some(i) => {
            let sel = argv.get(i + 1).cloned().unwrap_or_default();
            Ch341::open_selector(&Selector::parse(&sel)?)
        }
        None => Ch341::open_default(),
    }
}

/// Frequency for probes that put the radio on air. Default is the verified
/// LongFast bring-up frequency; `RR_FREQ` moves a run elsewhere so a dummy
/// TX probe does not spend primary-channel air (the frames are junk bytes,
/// not Meshtastic traffic, but the airtime is still real).
fn lab_freq() -> u32 {
    std::env::var("RR_FREQ")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(906_875_000)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let long = args.iter().any(|a| a == "--tx");
    let diag = args.iter().any(|a| a == "--diag");
    let spi = args.iter().any(|a| a == "--spi");
    let scan = args.iter().any(|a| a == "--scan");
    let hyb = args.iter().any(|a| a == "--hyb");
    let tsw = args.iter().any(|a| a == "--tcxo");
    let modes = args.iter().any(|a| a == "--modes");
    let regs = args.iter().any(|a| a == "--regs");
    let air = args.iter().any(|a| a == "--airtime");
    if std::env::args().any(|a| a == "--inlen") {
        probe_inlen();
        return;
    }
    let rx_secs = args
        .iter()
        .position(|a| a == "--rx")
        .and_then(|i| args.get(i + 1).and_then(|s| s.parse::<u64>().ok()))
        .unwrap_or(0);
    let cad_cost = args.iter().any(|a| a == "--cad-cost");
    let noise_n = args
        .iter()
        .position(|a| a == "--noise")
        .and_then(|i| {
            args.get(i + 1)
                .and_then(|s| s.parse::<u32>().ok())
                .or(Some(20))
        })
        .unwrap_or(0);
    let cad_secs = args
        .iter()
        .position(|a| a == "--cad")
        .and_then(|i| {
            args.get(i + 1)
                .and_then(|s| s.parse::<u64>().ok())
                .or(Some(20))
        })
        .unwrap_or(0);

    if let Some(i) = args.iter().position(|a| a == "--replay") {
        let p = args
            .get(i + 1)
            .cloned()
            .unwrap_or_else(|| "/home/dmb/shim/md_tx_trace.txt".into());
        probe_replay(&p);
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--rxdiff") {
        let p = args
            .get(i + 1)
            .cloned()
            .unwrap_or_else(|| "/home/dmb/shim/md_tx_trace.txt".into());
        probe_rxdiff(&p);
        return;
    }

    println!("== rustrepeater MeshToad bring-up probe ==");

    // 1. open adapter
    let dev = match open_adapter() {
        Ok(d) => d,
        Err(e) => {
            println!("[FAIL] open CH341: {e}");
            std::process::exit(1);
        }
    };
    println!("CH341 open: {}", dev.info());
    step("open + gpio init", true);

    let mut bus = Ch341Bus { dev };

    if diag {
        diag_reset(&mut bus);
        return;
    }
    if tsw {
        tcxo_sweep(&mut bus);
        return;
    }
    if hyb {
        hybrid(&mut bus);
        return;
    }
    if scan {
        opcode_scan(&mut bus);
        return;
    }
    if modes {
        bus.gpio_dir(1, true).ok();
        bus.gpio_write(1, true).ok();
        let mut r = Sx1262::new(&mut bus, 0, 2, 4).expect("radio");
        r.reset().ok();
        r.standby_rc().ok();
        r.set_lora().ok();
        r.set_dio3_tcxo_voltage(0x06).ok();
        std::thread::sleep(Duration::from_millis(1000));
        modes_probe(&mut r);
        return;
    }
    if spi {
        bus.gpio_dir(1, true).ok();
        bus.gpio_write(1, true).ok();
        spi_experiments(&mut bus);
        return;
    }
    if air {
        bus.gpio_dir(1, true).ok();
        bus.gpio_write(1, true).ok();
        let mut r = Sx1262::new(&mut bus, 0, 2, 4).expect("radio");
        r.sf_bias = std::env::var("RR_SF_BIAS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1);
        r.reset().ok();
        r.standby_xtal().ok();
        r.set_dio3_tcxo_voltage(0x06).ok();
        std::thread::sleep(Duration::from_millis(150));
        r.set_lora().ok();
        r.set_buffer_base(0x00, 0x80).ok();
        r.set_rf_frequency(lab_freq()).ok();
        let mut p = LoRaParams {
            freq_hz: lab_freq(),
            bw_khz: 250,
            sf: 11,
            cr: 5,
            preamble: 16,
            payload_len: 255,
            crc: true,
            invert_iq: false,
            ldro_override: None,
            sync_word: 0x24B4,
        };
        r.set_lora_params(&p).ok();
        r.set_pa_hp22().ok();
        r.set_irq(rr_sx1262::IRQ_TX_DONE | rr_sx1262::IRQ_TIMEOUT)
            .ok();
        r.clear_irq(rr_sx1262::IRQ_ALL).ok();
        let payload: Vec<u8> = (0..255u8).map(|i| i.wrapping_add(0x41)).collect();
        // scratch LSB sensitivity probes on the bang write path:
        r.write_register(0x0903, &[0x01]).ok();
        let a = r.read_register(0x0903, 1).unwrap_or_default();
        r.write_register(0x0903, &[0x0F, 0x01, 0x0F]).ok();
        let b = r.read_register(0x0903, 3).unwrap_or_default();
        println!("bangLSB probe: [01]->{a:02X?}  [0F 01 0F]->{b:02X?}");
        let sf_ov: Option<u8> = std::env::var("RR_SF").ok().and_then(|v| v.parse().ok());
        if let Some(sf) = sf_ov {
            p.sf = sf;
            println!("SF override: {sf}");
        }
        if let Some(v) = std::env::var("RR_SF_BYTE")
            .ok()
            .and_then(|v| v.parse::<u8>().ok())
        {
            let mut q = p;
            q.payload_len = 128;
            q.sf = v;
            r.set_lora_params(&q).ok();
            r.write_buffer(0, &payload[..128]).ok();
            r.clear_irq(rr_sx1262::IRQ_ALL).ok();
            let t0 = Instant::now();
            r.set_tx(10_000_000).expect("set_tx");
            while !r.bus().gpio_read(6).unwrap_or(false) && t0.elapsed().as_secs() < 40 {
                std::thread::sleep(Duration::from_millis(10));
            }
            println!(
                "sfbyte={v} bw0x05 128B measured {} ms",
                t0.elapsed().as_millis()
            );
            r.standby_rc().ok();
            return;
        }
        if let Some(v) = std::env::var("RR_BW_BYTE")
            .ok()
            .and_then(|v| u8::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        {
            let mut q = p;
            q.payload_len = 128;
            r.set_lora_params(&q).ok();
            r.set_modulation_raw(p.sf, v, p.cr - 4, p.ldro_auto() as u8)
                .ok();
            r.write_buffer(0, &payload[..128]).ok();
            r.clear_irq(rr_sx1262::IRQ_ALL).ok();
            let t0 = Instant::now();
            r.set_tx(10_000_000).expect("set_tx");
            while !r.bus().gpio_read(6).unwrap_or(false) && t0.elapsed().as_secs() < 30 {
                std::thread::sleep(Duration::from_millis(10));
            }
            println!(
                "bwbyte={v:#04X} SF{} 128B measured {} ms",
                p.sf,
                t0.elapsed().as_millis()
            );
            r.standby_rc().ok();
            return;
        }
        for pl in [255usize, 128usize] {
            let mut q = p;
            q.payload_len = pl as u8;
            r.set_lora_params(&q).ok();
            r.write_buffer(0, &payload[..pl]).ok();
            r.clear_irq(rr_sx1262::IRQ_ALL).ok();
            let ap = rr_core::airtime::AirtimeParams {
                sf: 11,
                bw_khz: 250,
                cr: 5,
                preamble: 16,
                crc: true,
                ldro: p.ldro_auto(),
                explicit_header: true,
            };
            println!(
                "pl={pl} expected(SF11/250/CR45)={:.0}ms",
                rr_core::airtime::airtime_ms(pl, &ap)
            );
            let t0 = Instant::now();
            r.set_tx(10_000_000).expect("set_tx");
            let mut done = false;
            while t0.elapsed().as_secs() < 30 {
                if r.bus().gpio_read(6).unwrap_or(false) {
                    done = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let ms = t0.elapsed().as_millis();
            r.standby_rc().ok();
            let irq = r.irq_status().unwrap_or(0);
            println!("pl={pl} measured: {ms} ms, done={done} irq={irq:#06X}");
        }
        return;
    }
    if regs {
        bus.gpio_dir(1, true).ok();
        bus.gpio_write(1, true).ok();
        let mut r = Sx1262::new(&mut bus, 0, 2, 4).expect("radio");
        r.reset().ok();
        r.standby_rc().ok();
        let d0 = r.read_register(0x088B, 3).unwrap_or_default();
        let d0m = r.read_register(0x0907, 4).unwrap_or_default();
        println!("POST-RESET: 0x088B={d0:02X?} 0x0907={d0m:02X?}");
        r.write_register(0x088B, &[0x01, 0xB0, 0x6E]).ok();
        let d1 = r.read_register(0x088B, 3).unwrap_or_default();
        println!("after WriteRegister(0x088B) manual: {d1:02X?}");
        r.standby_xtal().ok();
        r.set_dio3_tcxo_voltage(0x06).ok();
        std::thread::sleep(Duration::from_millis(150));
        r.set_lora().ok();
        r.set_rf_frequency(lab_freq()).ok();
        let d2 = r.read_register(0x088B, 3).unwrap_or_default();
        println!("after SetRfFrequency cmd: {d2:02X?}");
        let p = LoRaParams {
            freq_hz: lab_freq(),
            bw_khz: 250,
            sf: 11,
            cr: 5,
            preamble: 16,
            payload_len: 64,
            crc: true,
            invert_iq: false,
            ldro_override: None,
            sync_word: 0x24B4,
        };
        r.set_lora_params(&p).ok();
        r.standby_rc().ok();
        let frf = r.read_register(0x088B, 3).unwrap_or_default();
        let frf_val = if frf.len() == 3 {
            (frf[0] as u32) << 16 | (frf[1] as u32) << 8 | frf[2] as u32
        } else {
            0
        };
        let modp = r.read_register(0x0907, 4).unwrap_or_default();
        let pkt = r.read_register(0x0903, 4).unwrap_or_default();
        println!("FRF 0x088B: {frf:02X?} -> {} Hz", u64::from(frf_val) * 32);
        println!(
            "MOD 0x0907: {modp:02X?} (sf={:#04X} bw={:#04X} cr={:#04X} ldro={:#04X})",
            modp.first().copied().unwrap_or(0),
            modp.get(1).copied().unwrap_or(0),
            modp.get(2).copied().unwrap_or(0),
            modp.get(3).copied().unwrap_or(0)
        );
        println!(
            "PKT 0x0903: {pkt:02X?} (len={} hdr/crc/iq={:#04X} pre_hi={:#04X} pre_lo={:#04X})",
            pkt.first().copied().unwrap_or(0),
            pkt.get(1).copied().unwrap_or(0),
            pkt.get(2).copied().unwrap_or(0),
            pkt.get(3).copied().unwrap_or(0)
        );
        r.write_register(0x0903, &[0xAA, 0xBB, 0xCC, 0xDD]).ok();
        let rt = r.read_register(0x0903, 4).unwrap_or_default();
        println!("scratch 0x0903 write AABBCCDD read: {rt:02X?}");
        let rt1 = r.read_register(0x0903, 1).unwrap_or_default();
        println!("scratch single-byte read: {rt1:02X?}");
        return;
    }

    // 2. reset the radio. MeshToad pin map (V3 schematic):
    // GPIO0=SPI_CS, GPIO1=RXEN, GPIO2=NRST, GPIO4=BUSY, GPIO6=IRQ(DIO1).
    bus.gpio_dir(1, true).expect("rxen dir");
    bus.gpio_write(1, true).expect("rxen on");
    let mut radio = Sx1262::new(&mut bus, 0, 2, 4).expect("gpio setup");
    match radio.reset() {
        Ok(()) => step("hw reset + busy released", true),
        Err(e) => {
            println!("[FAIL] reset: {e}");
            print_pins(&mut bus);
            std::process::exit(1);
        }
    }

    // Reference-proven init order (openhop SX1262Radio.begin on this board):
    // standby -> SetPacketType -> TCXO -> regulator -> calib -> calib image
    // -> DIO2 -> clamp fix -> (FIFO) -> freq -> buffer base -> PA.
    if let Err(e) = radio.standby_rc() {
        println!("[FAIL] standby_rc: {e}");
        std::process::exit(1);
    }
    if let Err(e) = radio.set_lora() {
        println!("[FAIL] set_lora: {e}");
        std::process::exit(1);
    }
    radio.set_dio3_tcxo_voltage(0x02).ok();
    std::thread::sleep(Duration::from_millis(100));
    if let Err(e) = radio.set_regulator_dc_dc() {
        println!("[FAIL] regulator_dc_dc: {e}");
        std::process::exit(1);
    }
    // calib skipped (see note above).
    radio.set_dio2_rf_switch().ok();
    radio.fix_resistance_antenna().ok();
    match radio.standby_xtal().and_then(|()| radio.get_status()) {
        Ok(st) => {
            println!("status after standby_xtal: {st:#04X} {}", mode_name(st));
            step("oscillator up (mode != RC)", (st & 0x70) != 0x20);
        }
        Err(e) => step(&format!("GetStatus err {e}"), false),
    }

    // 4. FIFO round-trip
    let probe: Vec<u8> = (0..=41u8).collect();
    radio.set_buffer_base(0x00, 0x80).ok();
    if let Err(e) = radio.write_buffer(0, &probe) {
        println!("[FAIL] write_buffer: {e}");
        std::process::exit(1);
    }
    let back = radio.read_buffer(0, probe.len());
    match back {
        Ok(b) if b == probe => step("FIFO round-trip (42 bytes)", true),
        Ok(b) => {
            println!("[FAIL] FIFO round-trip: got {:02X?}", &b[..b.len().min(48)]);
            std::process::exit(1);
        }
        Err(e) => {
            println!("[FAIL] read_buffer: {e}");
            std::process::exit(1);
        }
    }

    // 5. LoRa config + TX one-shot (LongFast-ish, antenna may be absent)
    if let Err(e) = radio.set_rf_frequency(lab_freq()) {
        println!("[FAIL] set_rf_frequency: {e}");
        std::process::exit(1);
    }
    if let Err(e) = radio.set_pa_hp22() {
        println!("[FAIL] set_pa_hp22: {e}");
        std::process::exit(1);
    }
    let params = LoRaParams {
        freq_hz: lab_freq(),
        bw_khz: 250,
        sf: 11,
        cr: 5,
        preamble: 16,
        payload_len: probe.len() as u8,
        crc: true,
        invert_iq: false,
        sync_word: 0x24B4,
        ldro_override: None,
    };
    if let Err(e) = radio.set_rf_frequency(params.freq_hz) {
        println!("[FAIL] radio.set_rf_frequency(params.freq_hz): {e}");
        std::process::exit(1);
    }
    if let Err(e) = radio.set_lora_params(&params) {
        println!("[FAIL] set_lora_params: {e}");
        std::process::exit(1);
    }
    if rx_secs > 0 {
        radio.set_payload_len(0xFF).ok();
        let md_fmt = std::env::var("RR_MD_FMT").is_ok();
        println!("== RX probe: continuous RX, GetIRQ poll for {rx_secs} s ==");
        let t0 = Instant::now();
        let mut last_irq = 0xFFFFu16;
        let mut n = 0u32;
        let mut pcount: u32 = 0;
        if let Err(e) = radio.set_rx(u32::MAX) {
            println!("[FAIL] set_rx: {e}");
            return;
        }
        while t0.elapsed() < Duration::from_secs(rx_secs) {
            let irq = radio.irq_status().unwrap_or(0xFFFF);
            // meshtasticd-exact GetIRQ framing for comparison (§1.3-16):
            // CS-bracketed raw [a8 48 00 00 00], 5-byte IN.
            if md_fmt && pcount.is_multiple_of(25) {
                let b = radio.bus();
                b.gpio_write(0, false).ok();
                let r = b.dev.raw_xfer(&[0xa8, 0x48, 0x00, 0x00, 0x00]);
                b.gpio_write(0, true).ok();
                println!(
                    "  mdfmt irq raw: {}",
                    r.map(|v| v.iter().map(|x| format!("{x:02x}")).collect::<String>())
                        .unwrap_or_else(|e| format!("ERR {e}"))
                );
            }
            if irq != last_irq {
                println!("t={:5.1}s irq={irq:#06x}", t0.elapsed().as_secs_f32());
                last_irq = irq;
            }
            if irq
                & (rr_sx1262::IRQ_RX_DONE
                    | rr_sx1262::IRQ_CRC_ERROR
                    | rr_sx1262::IRQ_HEADER_ERROR
                    | rr_sx1262::IRQ_HEADER_VALID)
                != 0
            {
                radio.standby_rc().ok();
                std::thread::sleep(Duration::from_millis(50));
                // RXEN-low bracket experiment (md ab84/85 pattern, §1.3-16)
                radio.bus().gpio_write(1, false).ok();
                let raw_st_rxenlow = radio.raw_read(0xC0, 8).unwrap_or_default();
                radio.bus().gpio_write(1, true).ok();
                println!(
                    "  rxenlow st={}",
                    raw_st_rxenlow
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                );
                let irq2 = radio.irq_status().unwrap_or(0xFFFF);
                let raw_bs = radio.raw_read(0x13, 8).unwrap_or_default();
                let raw_bs2 = radio.raw_read(0x13, 8).unwrap_or_default();
                let raw_st = radio.raw_read(0xC0, 8).unwrap_or_default();
                println!(
                    "  lagtest bs1={} bs2={} st={}",
                    raw_bs
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    raw_bs2
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    raw_st
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                );
                let raw_ps = radio.raw_read(0x14, 8).unwrap_or_default();
                // Clone register map discovery (§1.3-16): IRQ 0x076B,
                // RxStatus 0x076D, candidate PacketStatus 0x0440/0x0430.
                let fx0 = |v: &Result<Vec<u8>, rr_sx1262::Error>| match v {
                    Ok(b) => b.iter().map(|x| format!("{x:02x}")).collect::<String>(),
                    Err(_) => "err".to_string(),
                };
                let r76b = radio.read_register(0x076B, 4);
                let r749 = radio.read_register(0x0749, 4);
                let r76d = radio.read_register(0x076D, 4);
                let r440 = radio.read_register(0x0440, 8);
                let r430 = radio.read_register(0x0430, 8);
                println!(
                    "  regs 76B={} 749={} 76D={} 440={} 430={}",
                    fx0(&r76b),
                    fx0(&r749),
                    fx0(&r76d),
                    fx0(&r440),
                    fx0(&r430),
                );
                let (len, off) = radio.rx_buffer_status().unwrap_or((0, 0));
                let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
                let fx = |v: &[u8]| v.iter().map(|b| format!("{b:02x}")).collect::<String>();
                let dump = if len > 0 {
                    radio
                        .read_buffer(off, len as usize)
                        .map(|v| fx(&v))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                println!(
                    "  ev {:5.1}s irq={irq:#06x}/{irq2:#06x} bufraw={} pstatraw={} len={len} off={off:#04x} rssi={rssi} snr4={snr4} {dump}",
                    t0.elapsed().as_secs_f32(),
                    fx(&raw_bs),
                    fx(&raw_ps)
                );
                n += 1;
                radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
                radio.set_rx(u32::MAX).ok();
                last_irq = 0xFFFF;
            } else if irq & rr_sx1262::IRQ_TIMEOUT != 0 {
                radio.clear_irq(rr_sx1262::IRQ_TIMEOUT).ok();
            }
            pcount += 1;
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("== RX probe done: {n} events ==");
        return;
    }
    if args.iter().any(|a| a == "--cad-tcxo") {
        probe_cad_tcxo(&mut radio);
        return;
    }
    if cad_cost {
        probe_cad_cost(&mut radio);
        return;
    }
    if cad_secs > 0 {
        probe_cad(&mut radio, cad_secs);
        return;
    }
    if noise_n > 0 {
        probe_noise(&mut radio, noise_n);
        return;
    }
    radio.write_buffer(0, &probe).ok();
    radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    radio
        .set_irq(rr_sx1262::IRQ_TX_DONE | rr_sx1262::IRQ_TIMEOUT)
        .ok();

    let t0 = Instant::now();
    radio
        .set_tx(if long { 60_000 } else { 1_000 })
        .expect("set_tx");
    let mut status = 0;
    let deadline = Instant::now() + Duration::from_millis(2_500);
    let mut last_mode = 0xFFu8;
    while Instant::now() < deadline {
        status = radio.irq_status().unwrap_or(0);
        if status & (rr_sx1262::IRQ_TX_DONE | rr_sx1262::IRQ_TIMEOUT) != 0 {
            break;
        }
        let st = radio.get_status().unwrap_or(0);
        if st != last_mode {
            println!(
                "  t={}ms status={st:#04X} mode={} irq={status:#06X}",
                t0.elapsed().as_millis(),
                mode_of(st)
            );
            last_mode = st;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    println!(
        "post-TX raw: irq {:?} err {:?} dio1_pin {:?}",
        raw_read(&mut radio, 0x12, 8),
        raw_read(&mut radio, 0x17, 8),
        radio.bus().dev.gpio_get(6),
    );
    radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    radio.standby_rc().ok();
    println!(
        "TX irq status 0x{status:04X} after {:?} (TxDone bit {})",
        t0.elapsed(),
        if status & rr_sx1262::IRQ_TX_DONE != 0 {
            1
        } else {
            0
        }
    );
    step("TX one-shot TxDone", status & rr_sx1262::IRQ_TX_DONE != 0);

    // 6. continuous RX sanity
    radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    radio.set_irq(rr_sx1262::IRQ_ALL).ok();
    if let Err(e) = radio.set_rx(u32::MAX) {
        println!("[FAIL] set_rx: {e}");
        std::process::exit(1);
    }
    std::thread::sleep(Duration::from_millis(150));
    let st = radio.get_status().unwrap_or(0);
    println!("RX mode: {st:#04X} {}", mode_name(st));
    radio.standby_rc().ok();
    std::thread::sleep(Duration::from_millis(10));
    let rx_irq = radio.irq_status().unwrap_or(0xFFFF);
    println!("after RX window: irq 0x{rx_irq:04X}");
    step("RX continuous entry", (st & 0x70) == 0x50);
    radio.standby_rc().ok();

    println!("done.");
}

// ---------------------------------------------------------------------------
// --replay: byte-exact replay of a captured meshtasticd USB trace
// (/home/dmb/shim/usbtrace.so format: "O ep02 len: <hex>"), with only our
// own WriteBuf payload swapped in. Probes whether the chip works when driven
// exactly like RadioLib (CS toggling via 0xAB UIO writes, clone-only
// commands, RXEN-off during TX, etc). RR_PSK_HEX required.
// ---------------------------------------------------------------------------
fn probe_replay(path: &str) {
    use rr_meshtastic::{crypto, RadioHeader, BROADCAST};

    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            println!("[FAIL] read trace {path}: {e}");
            return;
        }
    };
    let mut all: Vec<Vec<u8>> = Vec::new();
    for l in text.lines() {
        let Some(rest) = l
            .strip_prefix("O ep02")
            .and_then(|s| s.rsplit_once(':'))
            .map(|(_, v)| v)
        else {
            continue;
        };
        let b: Vec<u8> = rest
            .split_whitespace()
            .filter_map(|x| u8::from_str_radix(x, 16).ok())
            .collect();
        if !b.is_empty() && matches!(b[0], 0xa8 | 0xab | 0xa0) {
            all.push(b);
        }
    }
    if all.is_empty() {
        println!("[FAIL] no O ep02 packets in trace");
        return;
    }
    let stop = all
        .iter()
        .position(|w| w.starts_with(&[0xa8, 0x41, 0xff, 0xff, 0xff]))
        .unwrap_or(all.len());
    let tx0 = match all
        .iter()
        .position(|w| w.starts_with(&[0xa8, 0x10, 0x40, 0x80, 0x00, 0x80]))
    {
        Some(i) => i,
        None => {
            println!("[FAIL] TX SetIRQ not in trace (send a text while tracing)");
            return;
        }
    };
    let tx1 = match all[tx0..]
        .iter()
        .position(|w| w.starts_with(&[0xa8, 0xc1]))
        .map(|i| tx0 + i)
    {
        Some(i) => i,
        None => {
            println!("[FAIL] SetTx not in trace");
            return;
        }
    };

    // Our own dmb frame.
    let psk_hex = std::env::var("RR_PSK_HEX").expect("RR_PSK_HEX");
    let psk: Vec<u8> = (0..psk_hex.len() / 2)
        .map(|i| u8::from_str_radix(&psk_hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let from: u32 = 0xF00D_1A2B;
    let id: u32 = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes();
    let plain = crypto::data_packet(1, b"rr replay probe");
    let ct = crypto::encrypt_channel(&psk, from, id, &plain);
    let h = RadioHeader {
        to: BROADCAST,
        from,
        id,
        hop_limit: 3,
        hop_start: 3,
        channel_hash: crypto::channel_hash(b"dmb", &psk),
        next_hop: 0,
        relay_node: from as u8,
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&ct);
    println!("frame from={from:08X} id={id:08X} len={}", frame.len());

    // TX burst lines, with our WriteBuf payload swapped in and a
    // CS-wrapped SetPacketParams(len) inserted after the original WriteBuf.
    let mut tx: Vec<Vec<u8>> = all[tx0..=tx1 + 1].to_vec();
    let wb = tx
        .iter()
        .position(|w| w.starts_with(&[0xa8, 0x70, 0x00]))
        .expect("WriteBuf in TX window");
    let ours: Vec<u8> = std::iter::once(0xa8u8)
        .chain([0x70, 0x00])
        .chain(frame.iter().map(|b| b.reverse_bits()))
        .collect();
    tx[wb] = ours;
    let mut pp: Vec<u8> = vec![
        0xa8,
        0x31,
        0x00,
        0x08,
        0x00,
        (frame.len() as u8).reverse_bits(),
        0x80,
    ];
    pp.push(0x00);
    let wrap: Vec<Vec<u8>> = vec![
        vec![0xab, 0x87, 0x6f, 0x20],
        vec![0xa0],
        vec![0xa0],
        vec![0xab, 0x86, 0x6f, 0x20],
        pp,
    ];
    for (k, w) in wrap.into_iter().enumerate() {
        tx.insert(wb + 1 + k, w);
    }

    let bus = match open_adapter() {
        Ok(d) => d,
        Err(e) => {
            println!("[FAIL] open CH341: {e}");
            return;
        }
    };

    println!("replaying init window ({} packets)...", stop);
    for w in &all[..stop] {
        let drain = if w[0] == 0xa0 { 6 } else { w.len() };
        if let Err(e) = bus.raw_out(w, drain) {
            println!("[FAIL] init replay {:02x?}: {e}", w);
            return;
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));

    println!("replaying TX burst ({} packets)...", tx.len());
    let t0 = std::time::Instant::now();
    for w in &tx {
        let drain = if w[0] == 0xa0 { 6 } else { w.len() };
        if let Err(e) = bus.raw_out(w, drain) {
            println!("[FAIL] tx replay {:02x?}: {e}", w);
            return;
        }
    }

    // DIO1 (GPIO6) is an input; poll like the daemon does.
    let mut edge_ms = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2500);
    while std::time::Instant::now() < deadline {
        if bus.gpio_get(6).unwrap_or(false) {
            edge_ms = Some(t0.elapsed().as_millis());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    println!("DIO1 edge: {edge_ms:?} ms (LongFast 41B airtime ~895 ms)");

    // Standby + GetIRQ, CS-wrapped exactly like the trace.
    let seq: [Vec<u8>; 5] = [
        vec![0xab, 0x87, 0x6f, 0x20],
        vec![0xab, 0x86, 0x6f, 0x20],
        vec![0xa8, 0x01, 0x00],
        vec![0xab, 0x87, 0x6f, 0x20],
        vec![0xa8, 0x01, 0x00],
    ];
    for w in &seq {
        bus.raw_out(w, w.len()).ok();
    }
    let girq = all
        .iter()
        .find(|w| w.starts_with(&[0xa8, 0x48]))
        .cloned()
        .unwrap_or_else(|| vec![0xa8, 0x48, 0x80, 0x80, 0x80, 0x80]);
    bus.raw_out(&[0xab, 0x86, 0x6f, 0x20], 0).ok();
    let resp = bus.raw_xfer(&girq).unwrap_or_default();
    bus.raw_out(&[0xab, 0x87, 0x6f, 0x20], 0).ok();
    println!("GetIRQ xfer resp: {resp:02X?}");
    println!("done — ask the gateways if they heard id={id:08X}");
}

// ---------------------------------------------------------------------------
// --rxdiff: byte-exact replay of a meshtasticd trace INCLUDING its IN reads,
// to see what GetIRQ/GetStatus/UIO reads actually return while md sits in RX.
// ---------------------------------------------------------------------------
fn probe_rxdiff(path: &str) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            println!("[FAIL] read trace {path}: {e}");
            return;
        }
    };
    let dev = match open_adapter() {
        Ok(d) => d,
        Err(e) => {
            println!("[FAIL] open CH341: {e}");
            return;
        }
    };
    let bus = Ch341Bus { dev };
    // (OUT wire, paired IN len)
    let mut ops: Vec<(Vec<u8>, Option<usize>)> = Vec::new();
    for l in text.lines() {
        if let Some((_, hexv)) = l.strip_prefix("O ep02").and_then(|s| s.rsplit_once(':')) {
            let b: Vec<u8> = hexv
                .split_whitespace()
                .filter_map(|x| u8::from_str_radix(x, 16).ok())
                .collect();
            if !b.is_empty() && matches!(b[0], 0xa8 | 0xab | 0xa0) {
                ops.push((b, None));
            }
        } else if let Some(s) = l.strip_prefix("I ep82 len") {
            if let Ok(n) = s.trim().parse::<usize>() {
                if let Some(last) = ops.last_mut() {
                    if last.1.is_none() {
                        last.1 = Some(n);
                    }
                }
            }
        }
    }
    println!("replaying {} ops from {path}", ops.len());
    let mut shown_irq = 0u32;
    let mut shown_st = 0u32;
    // RXDIFF_STOP=N: stop replaying N ops after the FIRST SetRx, then take
    // over with our own reads (bisect which stack kills RX reads).
    let stop_after: Option<usize> = std::env::var("RXDIFF_STOP")
        .ok()
        .and_then(|v| v.parse().ok());
    let stop_idx = stop_after.map(|n| {
        ops.iter()
            .position(|o| o.0.starts_with(&[0xa8, 0x41, 0xff, 0xff, 0xff]))
            .map(|i| (i + n).min(ops.len()))
            .unwrap_or(ops.len())
    });
    let mut uio_seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for (oi, (wire, inlen)) in ops.iter().enumerate() {
        if let Some(si) = stop_idx {
            if oi >= si {
                break;
            }
        }
        let resp = match inlen {
            Some(n) => {
                bus.dev.raw_out(wire, 0).ok();
                bus.dev.raw_read_in(*n).unwrap_or_default()
            }
            None => {
                bus.dev.raw_out(wire, wire.len()).ok();
                Vec::new()
            }
        };
        if wire.starts_with(&[0xa8, 0x48]) && shown_irq < 40 {
            println!(
                "  GETIRQ resp: {}",
                resp.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            shown_irq += 1;
        }
        if wire.starts_with(&[0xa8, 0x03]) && shown_st < 10 {
            println!(
                "  GETSTAT resp: {}",
                resp.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            shown_st += 1;
        }
        if wire.starts_with(&[0xa0]) {
            let k = resp.iter().map(|b| format!("{b:02x}")).collect::<String>();
            *uio_seen.entry(k).or_default() += 1;
        }
    }
    if stop_idx.is_some() {
        println!("== takeover: raw md-style GetIRQ reads (ab86/87 bracket, RXEN high), 8 s ==");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(8) {
            bus.dev.raw_out(&[0xab, 0x86, 0x6f, 0x20], 4).ok();
            let r = bus.dev.raw_xfer(&[0xa8, 0x48, 0x00, 0x00, 0x00]);
            bus.dev.raw_out(&[0xab, 0x87, 0x6f, 0x20], 4).ok();
            println!(
                "  t={:4.1} irq raw: {}",
                t0.elapsed().as_secs_f32(),
                r.map(|v| v.iter().map(|b| format!("{b:02x}")).collect::<String>())
                    .unwrap_or_else(|e| format!("ERR {e}"))
            );
            std::thread::sleep(Duration::from_millis(1000));
        }
    }
    let mut uio: Vec<_> = uio_seen.into_iter().collect();
    uio.sort_by_key(|(_, c)| *c);
    for (k, c) in uio.iter().rev().take(8) {
        println!("  UIO read {k} x{c}");
    }
    println!("done.");
}

// --inlen: empirically measure how many IN bytes each command class yields.
fn probe_inlen() {
    let dev = match open_adapter() {
        Ok(d) => d,
        Err(e) => {
            println!("[FAIL] open: {e}");
            return;
        }
    };
    let bus = Ch341Bus { dev };
    for (name, wire) in [
        ("uio-ab", vec![0xabu8, 0x87, 0x6f, 0x20]),
        ("getirq", vec![0xa8, 0x48, 0x00, 0x00, 0x00]),
        ("getstatus", vec![0xa8, 0x03, 0x00, 0x00]),
        ("uio-a0", vec![0xa0]),
        ("gpio-w", vec![0xa8, 0x48, 0x00, 0x00, 0x00]),
    ] {
        bus.dev.drain_all_pub();
        let t0 = Instant::now();
        bus.dev.raw_out(&wire, 0).ok();
        let mut got: Vec<u8> = Vec::new();
        while t0.elapsed() < Duration::from_millis(120) {
            match bus.dev.raw_try_read_pub(64) {
                Ok(v) if !v.is_empty() => got.extend(v),
                _ => break,
            }
        }
        println!(
            "{name}: wrote {}, got {} IN: {got:02X?}",
            wire.len(),
            got.len()
        );
    }
}

/// 2026-11-27 CAD re-probe. The 2026-11-22 "CAD is stripped on this clone"
/// verdict sent **0xC1** as SetCAD — but 0xC1 is SetFS. That is why the chip
/// sat in FS (mode 0x40) with a zero IRQ and no CAD IRQ ever latched: it was
/// doing exactly what SetFS asks. Datasheet/RadioLib SetCAD is **0xC5** and
/// SetCadParams is **0x88**. This probe asks the two questions the old one
/// answered "no" to, with the right bytes:
///
///   A) does CAD_DONE/CAD_DETECTED latch, and what does one visit cost over
///      CH341 (yayrf measures ~1 ms/visit on real SPI and a 33 ms two-slot
///      cycle on a T114 — USB and this clone are the open question);
///   B) does exit-to-RX (CAD_RX) deliver decoded frames from live air, which
///      is the whole basis of a yayrf-style scan.
fn probe_cad<B: LoraBus>(radio: &mut Sx1262<B>, secs: u64) {
    use rr_sx1262::{
        IRQ_CAD_DETECTED, IRQ_CAD_DONE, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT,
    };

    // 11 = bring-up LongFast. Override for a peer on another preset (e.g.
    // the ACM1 Meshtastic node is SF10/250): the probe retunes in place.
    let sf: u8 = std::env::var("RR_CAD_SF")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(11);
    if sf != 11 {
        radio.standby_rc().ok();
        let p = LoRaParams {
            freq_hz: lab_freq(),
            bw_khz: 250,
            sf,
            cr: 5,
            preamble: 16,
            payload_len: 0xFF,
            crc: true,
            invert_iq: false,
            sync_word: 0x24B4,
            ldro_override: None,
        };
        radio.set_lora_params(&p).expect("retune probe slot");
        radio.set_rf_frequency(lab_freq()).ok();
    }
    radio.set_payload_len(0xFF).ok();
    let det_peak = sf + 13; // AN1200.48: 1-2 below RadioLib's table
                            // Encoded RadioLib count: 0=1, 1=2, 2=4, 3=8, 4=16 symbols. Env knob is
                            // for the CAD planner measurement (a lab probe, not a product path).
    let sym_code: u8 = std::env::var("RR_CAD_SYM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x03);
    let sym_us = (10_000u64 << sf) / 2500; // 250 kHz: 8192 us SF11, 4096 us SF10
    println!("== CAD re-probe: SetCAD 0xC5 / SetCadParams 0x88, SF{sf}/250k, {secs} s ==");

    // A) CAD completion liveness. One-shot CAD, exit to standby, re-armed by
    // hand each time; the loop is the scan visit in miniature.
    let t0 = Instant::now();
    let (mut visits, mut done, mut dets) = (0u32, 0u32, 0u32);
    let mut sum = Duration::ZERO;
    let mut enter_sum = Duration::ZERO;
    while t0.elapsed() < Duration::from_secs((secs / 2).max(1)) && done < 50 {
        let t = Instant::now();
        let te = Instant::now();
        if radio.enter_cad(sym_code, det_peak, 10, 0x00, 0).is_err() {
            println!("[FAIL] enter_cad errored");
            return;
        }
        enter_sum += te.elapsed();
        let mut irq = 0u16;
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            irq = radio.irq_status().unwrap_or(0);
            if irq & IRQ_CAD_DONE != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        if irq & IRQ_CAD_DONE != 0 {
            done += 1;
        }
        if irq & IRQ_CAD_DETECTED != 0 {
            dets += 1;
        }
        sum += t.elapsed();
        visits += 1;
        radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    }
    let st = radio.get_status().unwrap_or(0);
    println!(
        "one-shot CAD: visits={visits} cad_done={done} detected={dets} avg_visit={:.1} ms avg_enter={:.1} ms mode={:#04x}",
        if visits > 0 {
            sum.as_secs_f64() * 1000.0 / visits as f64
        } else {
            0.0
        },
        if visits > 0 {
            enter_sum.as_secs_f64() * 1000.0 / visits as f64
        } else {
            0.0
        },
        st & 0x70
    );
    step(
        "CAD_DONE latches (SetCAD 0xC5, SetCadParams 0x88)",
        done >= 5,
    );
    if done < 5 {
        return;
    }

    // B) CAD probe, then hand the detected slot to the known-good RX path.
    // Do NOT rely on CAD_RX on this clone: mode did become 0x50, but no
    // RX_DONE ever followed (2 detected visits, 0 headers). A CAD hit is a
    // preamble; a normal SetRx, which the scan loop already trusts, catches
    // the rest. This is yayrf's "CAD decides, RX receives" shape without the
    // chip-internal CAD_RX path.
    let (mut frames_seen, mut frames_decoded) = (0u32, 0u32);
    let t1 = Instant::now();
    while t1.elapsed() < Duration::from_secs((secs - secs / 2).max(1)) {
        if radio.enter_cad(sym_code, det_peak, 10, 0x00, 0).is_err() {
            println!("[FAIL] enter_cad errored");
            return;
        }
        let cad_by = Instant::now() + Duration::from_millis(sym_us * 8 / 1000 + 300);
        let mut irq = 0u16;
        while Instant::now() < cad_by {
            irq = radio.irq_status().unwrap_or(0);
            if irq & (IRQ_CAD_DONE | IRQ_CAD_DETECTED) != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
        if irq & IRQ_CAD_DETECTED == 0 {
            continue;
        }
        frames_seen += 1;
        if std::env::var("RR_CAD_DEBUG").is_ok() {
            let m = radio.get_status().unwrap_or(0) & 0x70;
            println!("  det irq={irq:#06X} mode={m:#04x} -> set_rx");
        }
        // CAD exit 0x00 leaves the chip in STBY_RC; arm the normal RX.
        if radio.set_rx(u32::MAX).is_err() {
            break;
        }
        let rx_by = Instant::now() + Duration::from_millis(sym_us * 300 / 1000 + 3000);
        loop {
            if Instant::now() > rx_by {
                break;
            }
            let st = radio.irq_status().unwrap_or(0);
            if st & IRQ_RX_DONE != 0 {
                let (len, off) = radio.rx_buffer_status().unwrap_or((0, 0));
                if let Ok(f) = radio.read_buffer(off, len.max(1) as usize) {
                    if rr_meshtastic::RadioHeader::decode(&f).is_some() {
                        frames_decoded += 1;
                        println!("  cad->set_rx frame {len} B header OK");
                    }
                }
                break;
            }
            if st & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR | IRQ_TIMEOUT) != 0 {
                if std::env::var("RR_CAD_DEBUG").is_ok() {
                    let m = radio.get_status().unwrap_or(0) & 0x70;
                    println!("  rx-end irq={st:#06X} mode={m:#04x}");
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        radio.standby_rc().ok();
        radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
    }
    println!("cad->rx: detections={frames_seen} headers_ok={frames_decoded}");
    step(
        "CAD detected a preamble (scan trigger works)",
        frames_seen > 0,
    );
    step("CAD->SetRx delivered a decodable frame", frames_decoded > 0);
}

/// Price one scan visit: retune, standby prelude, and the CAD detection
/// window, per preset and symbol count.
///
/// This is the input the scanner's `plan_cad` needs. yayrf's model
/// (`(n + 1.75) * T_sym + 1 ms` on an nRF52) will not transfer to a CH341
/// bridge, and the "~36 ms fixed cost" in fact 35 has to be attributed: is
/// it an RC→XOSC/TCXO restart per visit, or the chip's own CAD window?
/// `GetRssiInst` (`0x15`): does this clone answer it, and what does the idle air
/// actually read at the front end?
///
/// This is the probe that decides a question the daemon can only *report*, not
/// answer: `GET /api/noise` says either "here is a floor" or "every read was
/// implausible, this clone may not implement 0x15", and the second sentence is an
/// inference from a zero byte — the same byte an unimplemented opcode answers
/// (fact 7: `GetVersion` is absent on this chip) and the same byte a chip outside
/// RX answers. Only a probe with the mode read beside the level can tell those
/// apart, so that is exactly what this prints.
///
/// The differential it grades:
///
/// * **in RX, plausible** (`-125..=-20` dBm) — the opcode works and the floor is
///   real. The median is the number the daemon will publish.
/// * **in RX, all zero** — indistinguishable from an absent opcode. Confirmed by
///   the standby samples also being zero: a working register changes with the
///   mode, a missing one answers `0x00` everywhere.
/// * **in RX, implausible but nonzero** (e.g. `-128`, `+3`) — the opcode answers
///   *something* that is not a level. The gate still rejects it; the daemon shows
///   no floor, and this line says why instead of leaving it a mystery.
///
/// What "plausible" means here is arithmetic, not taste: thermal noise in this
/// bandwidth is `-174 dBm/Hz + 10·log10(bw)`, printed below, and a real front end
/// sits some decibels above it (its noise figure, which nothing here measures).
/// So a floor near `-120 dBm` at 250 kHz is expected; `-174` would mean the
/// register is echoing a formula, and `0` means it is not a level at all.
fn probe_noise<B: LoraBus>(radio: &mut Sx1262<B>, n: u32) {
    use rr_sx1262::rssi_inst_plausible;

    let bw_khz: u32 = std::env::var("RR_NOISE_BW")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(250);
    let thermal = -174.0 + 10.0 * (f64::from(bw_khz) * 1000.0).log10();
    println!("== GetRssiInst 0x15: {n} samples in RX, then standby ==");
    println!(
        "  slot {} Hz / {} kHz — thermal floor {thermal:.1} dBm/Hz·Hz \
         (a real front end sits above this by its noise figure, which is not measured here)",
        lab_freq(),
        bw_khz
    );

    radio.set_payload_len(0xFF).ok();
    if let Err(e) = radio.set_rx(u32::MAX) {
        println!("[FAIL] set_rx: {e}");
        return;
    }
    // Let the RX chain settle: the gain boost and the RC64 trim are written on
    // entry (§1.3-8) and the AGC needs a moment to stop chasing its own tail.
    std::thread::sleep(Duration::from_millis(120));

    let mut in_rx: Vec<i16> = Vec::new();
    let mut modes = Vec::new();
    for i in 0..n {
        // The mode first, and from the chip: a level read in a mode that is not
        // RX is not a floor, and fact 32's rule is that a mode is something you
        // read, not something you remember.
        let st = radio.get_status().unwrap_or(0);
        let raw = radio.get_rssi_inst_raw();
        match raw {
            Ok(b) => {
                let dbm = -(i16::from(b)) / 2;
                println!(
                    "  [{i:>3}] mode={st:#04x}{:<9} raw={b:#04x} rssi_inst={dbm:>4} dBm  {}",
                    mode_name(st),
                    if rssi_inst_plausible(dbm) {
                        "plausible"
                    } else {
                        "REJECTED"
                    }
                );
                in_rx.push(dbm);
                modes.push(st & 0x70);
            }
            Err(e) => println!("  [{i:>3}] GetRssiInst failed: {e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // The same read outside RX. A register that tracks the front end changes
    // when the front end is off; an unimplemented opcode keeps answering zero.
    radio.standby_rc().ok();
    std::thread::sleep(Duration::from_millis(20));
    let mut away: Vec<i16> = Vec::new();
    for i in 0..3 {
        let st = radio.get_status().unwrap_or(0);
        match radio.get_rssi_inst_raw() {
            Ok(b) => {
                let dbm = -(i16::from(b)) / 2;
                println!(
                    "  away[{i}] mode={st:#04x}{:<9} raw={b:#04x} rssi_inst={dbm:>4} dBm  {}",
                    mode_name(st),
                    if rssi_inst_plausible(dbm) {
                        "plausible"
                    } else {
                        "REJECTED"
                    }
                );
                away.push(dbm);
            }
            Err(e) => println!("  away[{i}] failed: {e}"),
        }
    }

    let good: Vec<i16> = in_rx
        .iter()
        .copied()
        .filter(|v| rssi_inst_plausible(*v))
        .collect();
    let all_zero =
        !in_rx.is_empty() && in_rx.iter().all(|v| *v == 0) && away.iter().all(|v| *v == 0);
    let ever_rx = modes.contains(&0x50);
    let mut sorted = good.clone();
    sorted.sort_unstable();
    let med = sorted.get(sorted.len() / 2).copied();

    println!(
        "in RX: {}/{} plausible (median {} dBm, min {}, max {}) · outside RX: {:?}",
        good.len(),
        in_rx.len(),
        med.map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
        sorted.first().copied().unwrap_or(0),
        sorted.last().copied().unwrap_or(0),
        away
    );
    if !ever_rx {
        println!(
            "[FAIL] the chip was never in RX (modes {:?}) — the probe is measuring \
             nothing; check TCXO and the RXEN line",
            modes
        );
    } else if !good.is_empty() {
        println!(
            "[PASS] GetRssiInst answers a plausible floor. The daemon will publish it as \
             `noise.source = \"rssi_inst\"`; margin over thermal is {} dB, which is this \
             receiver's noise figure plus the environment, and nothing here separates them",
            med.map(|v| format!("{:.1}", f64::from(v) - thermal))
                .unwrap_or_default()
        );
    } else if all_zero {
        println!(
            "[FAIL] every read answered 0x00 in RX **and** in standby. That is the \
             signature of an unimplemented opcode (fact 7's shape), not of a quiet band: \
             a real register moves with the mode. `GET /api/noise` will answer \
             `noise.source = \"unavailable\"` with the rejected-read count, and the floor \
             column falls back to the 10th percentile of heard-frame RSSI — which is an \
             upper bound on the floor, not the floor."
        );
    } else {
        println!(
            "[FAIL] the opcode answered, but never a level (in-RX values {:?}). The \
             plausibility gate rejects all of them, so the daemon shows no floor; this \
             line is the record of what it answered instead.",
            in_rx
        );
    }
    println!(
        "  note: 0 dBm is not \"no data\", and -128 is not a floor — both are gate \
              rejects, and the API publishes neither as a number."
    );
}

fn probe_cad_cost<B: LoraBus>(radio: &mut Sx1262<B>) {
    use rr_sx1262::{CadStart, IRQ_CAD_DONE};

    fn tune<B: LoraBus>(radio: &mut Sx1262<B>, p: &LoRaParams) {
        radio.standby_rc().ok();
        radio.set_rf_frequency(p.freq_hz).ok();
        radio.set_lora_params(p).ok();
        radio.set_payload_len(0xFF).ok();
    }

    fn med(mut v: Vec<f64>) -> f64 {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v[v.len() / 2]
    }

    let mk = |freq_hz, bw_khz, sf, preamble, sync_word| LoRaParams {
        freq_hz,
        bw_khz,
        sf,
        cr: 5,
        preamble,
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word,
        ldro_override: None,
    };
    let presets = [
        ("mt-sf11/250", mk(lab_freq(), 250, 11, 16, 0x24B4)),
        ("mt-sf10/250", mk(lab_freq(), 250, 10, 16, 0x24B4)),
        ("mc-sf7/62", mk(910_525_000, 62, 7, 32, 0x1424)),
        ("mt-sf7/250", mk(lab_freq(), 250, 7, 16, 0x24B4)),
    ];
    let starts = [
        ("rc", CadStart::StandbyRc),
        ("xosc", CadStart::StandbyXosc),
        ("none", CadStart::Current),
    ];

    // Re-assert the verified 5 ms TCXO start before pricing visits. It is
    // idempotent, `open_radio` writes the same bytes, and a scanner should
    // do it once after reset/reinit. `--cad-tcxo` shows why: visit time
    // tracks whatever delay is programmed, one-for-one.
    radio.standby_rc().ok();
    radio.raw_cmd(0x97, &[0x02, 0x00, 0x01, 0x40]).ok();
    println!("== CAD cost: retune + prelude + CAD window, median of 3 ==");
    println!("DIO3 TCXO config re-armed; visit = switch -> retune -> prelude/params -> CAD_DONE");
    for (i, (name, p)) in presets.iter().enumerate() {
        let other = presets[(i + 1) % presets.len()].1;
        let sym_ms = p.symbol_us() as f64 / 1000.0;
        println!("\n{name}: sym={sym_ms:.3} ms pre={} syms", p.preamble);
        for n in [1u8, 2, 4, 8] {
            let code = match n {
                1 => 0x00,
                2 => 0x01,
                4 => 0x02,
                _ => 0x03,
            };
            let det_peak = p.sf + 13;
            let mut parts: Vec<String> = Vec::new();
            for (sname, start) in starts.iter() {
                let (mut totals, mut cads) = (Vec::new(), Vec::new());
                for _ in 0..3 {
                    tune(radio, &other); // force a real slot switch
                    let t = Instant::now();
                    tune(radio, p);
                    let t_cad = Instant::now();
                    if radio
                        .enter_cad_from(*start, code, det_peak, 10, 0x00, 0)
                        .is_err()
                    {
                        println!("[FAIL] enter_cad_from");
                        return;
                    }
                    let deadline = Instant::now() + Duration::from_millis(800);
                    while Instant::now() < deadline {
                        if radio.irq_status().unwrap_or(0) & IRQ_CAD_DONE != 0 {
                            break;
                        }
                    }
                    cads.push(t_cad.elapsed().as_secs_f64() * 1000.0);
                    totals.push(t.elapsed().as_secs_f64() * 1000.0);
                    radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
                }
                parts.push(format!("{sname} {:.1} (cad {:.1})", med(totals), med(cads)));
            }
            println!("  n={n}: {}", parts.join("  "));
        }
    }

    // The fixed ~30 ms per visit does not move with the standby prelude, so
    // it is not something the caller can dodge at the start of a visit.
    // Decide where it lives: inside CAD, or in the TCXO power-down the chip
    // forces after CAD (exit mode 0x00 falls back to STBY_RC). Back-to-back
    // CADs with no standby prelude, under both fallbacks, separate the two.
    println!("\nback-to-back CAD, no standby prelude (SF7/62, n=1):");
    let p = presets[2].1;
    tune(radio, &p);
    for fb in [0x20u8, 0x30] {
        radio.raw_cmd(0x93, &[fb]).ok(); // SetRxTxFallbackMode
        tune(radio, &p);
        let mut line = format!("  fallback {fb:#04x}:");
        for _ in 0..6 {
            let t = Instant::now();
            if radio
                .enter_cad_from(CadStart::Current, 0x00, p.sf + 13, 10, 0x00, 0)
                .is_err()
            {
                break;
            }
            let deadline = Instant::now() + Duration::from_millis(800);
            while Instant::now() < deadline {
                if radio.irq_status().unwrap_or(0) & IRQ_CAD_DONE != 0 {
                    break;
                }
            }
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let mode = radio.get_status().unwrap_or(0) & 0x70;
            radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
            line.push_str(&format!(" {ms:.1}ms/{mode:#04x}"));
        }
        println!("{line}");
    }
    radio.raw_cmd(0x93, &[0x20]).ok();
}

/// Prove that a CAD visit's fixed cost is the *programmed* TCXO start.
///
/// Same SF7/62 one-symbol CAD, only the `SetDio3AsTcxoCtrl` delay differs.
/// 0x0560 is 21.5 ms (what the helper used to write while claiming 5 ms),
/// 0x0140 is the verified 5 ms, 0x0010 is 0.25 ms. If visit time tracks
/// the delay, the "~36 ms fixed cost" was never the CAD engine.
fn probe_cad_tcxo<B: LoraBus>(radio: &mut Sx1262<B>) {
    let p = LoRaParams {
        freq_hz: 910_525_000,
        bw_khz: 62,
        sf: 7,
        cr: 5,
        preamble: 32,
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word: 0x1424,
        ldro_override: None,
    };

    fn tune<B: LoraBus>(radio: &mut Sx1262<B>, p: &LoRaParams) {
        radio.standby_rc().ok();
        radio.set_rf_frequency(p.freq_hz).ok();
        radio.set_lora_params(p).ok();
        radio.set_payload_len(0xFF).ok();
    }

    fn visits<B: LoraBus>(radio: &mut Sx1262<B>, p: &LoRaParams, k: usize) -> String {
        use rr_sx1262::{CadStart, IRQ_CAD_DONE};
        let mut v: Vec<String> = Vec::new();
        for _ in 0..k {
            let t = Instant::now();
            if radio
                .enter_cad_from(CadStart::Current, 0x00, p.sf + 13, 10, 0x00, 0)
                .is_err()
            {
                v.push("ERR".into());
                break;
            }
            let deadline = Instant::now() + Duration::from_millis(1000);
            while Instant::now() < deadline {
                if radio.irq_status().unwrap_or(0) & IRQ_CAD_DONE != 0 {
                    break;
                }
            }
            v.push(format!("{:.1}", t.elapsed().as_secs_f64() * 1000.0));
            radio.clear_irq(rr_sx1262::IRQ_ALL).ok();
        }
        v.join(" / ")
    }

    println!("== CAD visit cost vs programmed TCXO delay (SF7/62, n=1, Current) ==");
    for d in [0x0560u32, 0x0140, 0x0060, 0x0010, 0x0140] {
        // SetDio3TcxoCtrl is a configuration command: issue it from STBY_RC.
        radio.standby_rc().ok();
        let b = d.to_be_bytes();
        if radio.raw_cmd(0x97, &[0x02, b[1], b[2], b[3]]).is_err() {
            println!("  delay {d:#08x}: SetDio3TcxoCtrl failed");
            continue;
        }
        tune(radio, &p);
        let ms = d as f64 * 15.625 / 1000.0;
        println!("  delay {d:#08x} ({ms:.2} ms): {}", visits(radio, &p, 4));
    }
    // Leave the verified value in place; later probes rely on it.
    radio.standby_rc().ok();
    radio.raw_cmd(0x97, &[0x02, 0x00, 0x01, 0x40]).ok();
}

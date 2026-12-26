//! rustrepeater: multi-slot LoRa repeater for CH341/SX1262 radios.
//
// `web/openapi.rs` writes the API contract as one `json!` literal per block, and
// `serde_json`'s macro recurses once per key, so the document's own depth is the
// crate's recursion depth. It grew past the default 128 when `/api/nodes` gained
// its merged row fields and `/api/noise` its condition tables; the fix is the
// limit, not a schema cut.
#![recursion_limit = "512"]
//!
//! Modes: `run` (relay), `monitor` (RX dump), `survey` (passive grid scan
//! over `[survey]`, never transmits), `tx-test` (transmit one frame, then
//! listen for its echo), `replay` (offline inject→expect harness, no radio),
//! `gen-frames` (write that harness's fixtures).

mod advertise;
mod auth;
mod bridge;
mod buildinfo;
mod cad;
mod config;
mod coverage;
mod dedup;
mod engine;
mod fabric;
mod mc_links;
mod mc_requests;
mod mc_routes;
mod mqtt;
mod mqtt_proto;
mod mt_presets;
mod neighbours;
mod nodeinfo;
mod overhear;
mod passwd;
mod phy;
mod position;
mod queue;
mod replay;
mod responder;
mod restart;
mod retry;
mod server;
mod signals;
mod spectrum;
mod state;
mod txtest;
mod viewer;
mod web;

pub mod hex {
    pub fn encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

use anyhow::Result;

const MODES: [&str; 9] = [
    "run",
    "monitor",
    "survey",
    "spectrum",
    "tx-test",
    "replay",
    "gen-frames",
    "devices",
    "passwd",
];

const USAGE: &str = "\
usage: rustrepeater [mode] [args]
  run [config.toml]                        relay traffic (transmits)
  monitor [config.toml]                    RX dump only, no TX (default until a relay is confirmed)
  survey [config.toml]                     walk the [survey] grid; RX only, never TX
  spectrum [config.toml]                   live RSSI/CAD analyzer; RX only, never TX
  tx-test [config.toml]                    transmit one frame, listen for echo
  replay <config.toml> <script.hexl>       offline inject→expect harness
  gen-frames <config.toml> <script.hexl>   write that harness's fixtures
  devices [config.toml]                    list radios and how to select them;
                                           with a config, its radios too —
                                           --probe also resets and reads them
  passwd [config.toml]                     hash an admin password; with a config,
                                           store it as [web] admin_password_hash
                                           (without one, prints the hash only)
  flags: --relay (replay with relay decisions armed), --help
         --password <pw>  for passwd: take the password here instead of the
                          terminal — visible in `ps`, so prefer the prompt or a
                          pipe on a shared machine (piped stdin is read as-is)
         --seconds <n> stop a run/monitor/survey/spectrum after n seconds, cooperatively
                       (the state flush still happens — prefer this to timeout(1))
         --resume <mode>  with survey/spectrum: when the run ends, become
                          <mode> again in the same process instead of exiting
                          (POST /api/scan/start injects this, so a scan started
                          from the dashboard cannot leave the repeater stopped)
         --method <method> with spectrum: override rssi/cad/both/spectral-scan
                          for this run only; the config file is not changed
         --usb <sel>   override [radio.usb]: 3:7 | port=3-2.4 | serial=ABC
         --spi <node>  use an SBC SPI radio (/dev/spidev0.0) — untested
         a config with [[radios]] runs one task per radio plus the bridge";

fn main() -> Result<()> {
    let mut relay_mode = false;
    let mut positional: Vec<String> = Vec::new();
    // Radio-selection overrides, applied to the config after it loads so the
    // bench can drive two adapters without editing two config files.
    let mut usb: Option<String> = None;
    let mut spi: Option<String> = None;
    // `devices` listing options (filters + presence probe).
    let mut query = rustmesh_radio::DeviceQuery::default();
    let mut do_probe = false;
    // `--seconds N`: stop a `run`/`monitor` after N seconds, cooperatively.
    let mut run_for: Option<u64> = None;
    // `passwd --password <pw>`: for scripts and first boots. A command-line
    // argument is shell history and `ps` output, so the interactive prompt is the
    // form to prefer; this exists because an operator once has to script it.
    let mut admin_password: Option<String> = None;
    // `survey`/`spectrum --resume <mode>`: the mode a passive run returns to
    // when its window closes. Only those modes take it (see the guard below);
    // the dashboard injects it through the restart target, which is why it is a
    // flag rather than a config key — it describes one run, not the operator's file.
    let mut resume: Option<String> = None;
    // A one-run analyzer method override. It is intentionally not a config key:
    // the UI can try the volatile experimental scan without editing the file.
    let mut spectrum_method: Option<String> = None;
    let mut argv = std::env::args().skip(1);
    while let Some(a) = argv.next() {
        match a.as_str() {
            "--relay" => relay_mode = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--seconds" => {
                let v = argv
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--seconds needs a value\n{USAGE}"))?;
                run_for =
                    Some(v.parse().map_err(|_| {
                        anyhow::anyhow!("--seconds wants seconds, got {v}\n{USAGE}")
                    })?);
            }
            "--vid" => query.vid = Some(parse_hex(&argv.next().unwrap_or_default(), "--vid")?),
            "--pid" => query.pid = Some(parse_hex(&argv.next().unwrap_or_default(), "--pid")?),
            "--all-usb" => query.all_usb = true,
            "--probe" => do_probe = true,
            "--password" => {
                admin_password = Some(
                    argv.next()
                        .ok_or_else(|| anyhow::anyhow!("--password needs a value\n{USAGE}"))?,
                );
            }
            "--usb" | "--spi" => {
                let v = argv
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{a} needs a value\n{USAGE}"))?;
                if a == "--usb" {
                    usb = Some(v);
                } else {
                    spi = Some(v);
                }
            }
            "--resume" => {
                let v = argv
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{a} needs a mode (run|monitor)\n{USAGE}"))?;
                if !matches!(v.as_str(), "run" | "monitor") {
                    anyhow::bail!("--resume takes run or monitor, not {v:?}\n{USAGE}");
                }
                resume = Some(v);
            }
            "--method" => {
                let v = argv
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--method needs a value\n{USAGE}"))?;
                if !matches!(v.as_str(), "rssi" | "cad" | "both" | "spectral-scan") {
                    anyhow::bail!(
                        "--method takes rssi, cad, both or spectral-scan, not {v:?}\n{USAGE}"
                    );
                }
                spectrum_method = Some(v);
            }
            other if other.starts_with('-') => anyhow::bail!("unknown flag {other}\n{USAGE}"),
            _ => positional.push(a),
        }
    }
    // A leading mode word is optional ("rustrepeater monitor cfg.toml"). With
    // no word the run's mode is the one the operator last confirmed — the
    // dashboard's mode switch remembers it in `[state]` (see `remember_mode`)
    // — and with nothing confirmed yet, **monitor**: this drives a transmitter,
    // and a fresh deploy should not key it on a frequency the operator has not
    // confirmed is legal where they are. Confirm relay once from the dashboard
    // and every restart after that resumes it, until flipped back. An explicit
    // word always wins and is never rewritten by the memory: a one-off
    // `monitor` capture cannot downgrade a relay box's confirmed choice.
    let explicit_mode = positional
        .first()
        .filter(|a| MODES.contains(&a.as_str()))
        .cloned();
    let mut mode = explicit_mode
        .clone()
        .unwrap_or_else(|| "monitor".to_string());
    let rest: Vec<String> = match &explicit_mode {
        Some(w) if positional.first().is_some_and(|a| a == w) => positional[1..].to_vec(),
        _ => positional,
    };

    if run_for.is_some() && !matches!(mode.as_str(), "run" | "monitor" | "survey" | "spectrum") {
        // Silently ignoring a flag that sounds like a deadline is how a bench
        // run ends up lasting seven hours instead of one.
        anyhow::bail!(
            "--seconds bounds a run/monitor/survey/spectrum session; {mode} does not take it\n{USAGE}"
        );
    }

    if resume.is_some() && !matches!(mode.as_str(), "survey" | "spectrum") {
        // A flag that promises to bring something back and is silently dropped
        // is the worst kind of flag: the operator would believe the repeater
        // returns on its own.
        anyhow::bail!(
            "--resume belongs to `survey` or `spectrum` (a passive mode with something \
             to return to); {mode} does not take it\n{USAGE}"
        );
    }

    if spectrum_method.is_some() && mode != "spectrum" {
        anyhow::bail!("--method belongs to `spectrum`; {mode} does not take it\n{USAGE}");
    }

    if mode == "devices" {
        // An optional config lets `devices my.toml` show what the file selects
        // (parse + validate only, no device opened); `--probe` additionally
        // resets each radio it names and reads its status.
        let cfg = match rest.first() {
            Some(path) => Some(apply_overrides(
                config::load(std::path::Path::new(path))?,
                &usb,
                &spi,
            )?),
            None => None,
        };
        return list_devices(&query, do_probe, cfg.as_ref());
    }
    if admin_password.is_some() && mode != "passwd" {
        // A flag that carries a password and is silently dropped is not a flag, it
        // is a leaked password.
        anyhow::bail!(
            "--password belongs to `passwd` (it stores an admin password); {mode} does not take \
             it\n{USAGE}"
        );
    }
    if mode == "passwd" {
        return run_passwd(&rest, admin_password.as_deref());
    }
    match mode.as_str() {
        "replay" | "gen-frames" => {
            if rest.len() < 2 {
                anyhow::bail!("{mode} needs <config.toml> <script.hexl>\n{USAGE}");
            }
            let cfg = config::load(std::path::Path::new(&rest[0]))?;
            let script = std::path::PathBuf::from(&rest[1]);
            if mode == "gen-frames" && cfg.is_fabric() {
                // The generator writes a single-radio fixture: every frame it
                // lands in the primary slot, and it has no way to say "and the
                // bridge shifted that". Replaying a *fabric* config is wired up
                // (see replay::run), so only the generator stays restricted.
                anyhow::bail!(
                    "gen-frames writes a single-radio fixture — point it at a \
                     config without [[radios]]"
                );
            }
            if mode == "gen-frames" {
                return replay::gen(&cfg, &script);
            }
            let rep = replay::run(&script, cfg, relay_mode, &mut std::io::stdout())?;
            println!("{}", replay::summary(&rep));
            if rep.failed > 0 || rep.injected == 0 {
                std::process::exit(1);
            }
            Ok(())
        }
        _ => {
            let path = rest
                .first()
                .cloned()
                .unwrap_or_else(|| "rustrepeater.toml".into());
            let cfg = match (|| -> Result<config::Config> {
                let mut cfg =
                    apply_overrides(config::load(std::path::Path::new(&path))?, &usb, &spi)?;
                if let Some(method) = spectrum_method.as_deref() {
                    cfg.spectrum.method = method.to_string();
                    // The override is a real configuration change for this run;
                    // validate it before the radio is opened.
                    cfg.validate()?;
                }
                // A passive run must not strand the previous mode when startup
                // fails before the engine gets a radio handle. The later
                // `--resume` path handles engine errors; this one covers config
                // parsing, overrides and the fabric guard too.
                survey_guard(&mode, cfg.is_fabric())?;
                Ok(cfg)
            })() {
                Ok(cfg) => cfg,
                Err(e) => {
                    if let Some(m) = resume.as_deref() {
                        if signals::stopped_by_signal() {
                            return Err(e);
                        }
                        eprintln!("{mode} startup failed: {e:#}");
                        println!("resuming `{m}` in the same process after the startup failure");
                        // `exec_mode` removes `--resume` and `--seconds`; if the
                        // resumed mode also cannot start, it exits rather than
                        // repeatedly execing the same passive mode.
                        restart::exec_mode(m);
                    }
                    return Err(e);
                }
            };
            if explicit_mode.is_none() {
                // No mode word: the operator's last confirmed mode is the
                // default. Only the two standing modes are ever recalled
                // ([`standing_mode`]), so a corrupt or hand-edited file cannot
                // boot a box into `survey` or `tx-test`.
                let recalled = cfg
                    .state
                    .path
                    .as_deref()
                    .map(state::load)
                    .and_then(|st| st.mode);
                mode = standing_mode(recalled);
                if mode == "run" {
                    // Say it out loud when the memory decided: an operator
                    // reading a restart log should see why this box came up
                    // relaying without guessing. A recalled `monitor` is
                    // indistinguishable from the fresh-box default, which the
                    // banner already says.
                    println!(
                        "mode: resuming `run` — the operator's last confirmed choice, \
                         remembered in [state] (the dashboard's mode switch changes it)"
                    );
                }
            }
            let stop = engine::Stop::default();
            let shutdown_stop = stop.clone();
            // A supervisor's stop is a signal, and this is the run's only chance to
            // turn it into the cooperative one that flushes state and says goodbye
            // on the bus (`docker stop`/`systemctl stop` send SIGTERM).
            signals::install(&stop);
            if let Some(secs) = run_for {
                println!(
                    "stop: after {secs}s (cooperative — the run flushes its state on the way out)"
                );
                stop.request_after(std::time::Duration::from_secs(secs));
                if resume.is_some() {
                    // Only a passive mode with a resume target has a window the
                    // dashboard should count down; a bounded `run`/`monitor`
                    // stops and stays stopped.
                    restart::note_scan_window(secs);
                }
            }
            if let Some(m) = resume.as_deref() {
                // So the passive mode's stop command can name and switch to
                // the mode it interrupts, rather than inferring it from the
                // flags the loop happens to have set.
                restart::note_resume_mode(m);
            }
            let out = match mode.as_str() {
                // Two or more radios: one task each plus the bridge. With one
                // radio this is exactly the Phase-1/2 single-radio loop.
                "monitor" if cfg.is_fabric() => fabric::start_stop(&cfg, true, stop),
                "tx-test" => txtest::tx_test(&cfg),
                // `survey_guard` refused a fabric config above, so this arm is only
                // ever reached with the one radio the grid is walked on.
                "survey" => engine::survey_run_stop(&cfg, stop),
                "spectrum" => engine::spectrum_run_stop(&cfg, stop),
                _ if cfg.is_fabric() => fabric::start_stop(&cfg, is_monitor(&mode), stop),
                _ => engine::relay_run_stop(&cfg, is_monitor(&mode), None, stop),
            };
            // An explicit request wins over the window's own end, because it
            // names its own target. Both leave through the cooperative exit
            // above (flush + MQTT goodbye — fact 40's ordering, now also the
            // restart's); the exec replaces the image only after that, in this
            // same PID, so a supervisor sees one continuous process.
            if shutdown_stop.shutdown_requested() {
                // An explicit shutdown is not the end of a survey/analyzer
                // window. Do not exec either a parked mode target or `--resume`.
                let _ = restart::take_pending();
            } else if let Some(target) = restart::take_pending() {
                // A restart that changes mode remembers it, so the container's
                // next restart — whose command names no mode — resumes the
                // operator's confirmed choice instead of the fresh-box default.
                // `Same` keeps the current argv, whose word (or lack of one)
                // already resolves to the mode the state holds, so it writes
                // nothing.
                match &target {
                    restart::Target::Survey { resume, .. } => remember_mode(&cfg, resume),
                    restart::Target::Spectrum { resume }
                    | restart::Target::SpectrumMethod { resume, .. }
                    | restart::Target::SpectrumExperimental { resume } => {
                        remember_mode(&cfg, resume)
                    }
                    restart::Target::Mode(m) => remember_mode(&cfg, m),
                    restart::Target::Same => {}
                }
                restart::apply(target);
            }
            if let Some(m) = resume.as_deref() {
                if shutdown_stop.shutdown_requested() {
                    eprintln!(
                        "  not resuming `{m}`: shutdown was requested, so the passive mode ends"
                    );
                } else if signals::stopped_by_signal() {
                    // `docker stop`/`systemctl stop` asked for **this process**
                    // to end. Re-execing into the repeater would keep the
                    // container running until the supervisor escalates to
                    // SIGKILL — fact 41's lesson, in a new place.
                    eprintln!(
                        "  not resuming `{m}`: this run was stopped by a signal, which asks \
                         for the process to end, not for the passive mode to pause"
                    );
                } else {
                    if let Err(e) = out {
                        // A scan that failed still hands the radio back: the
                        // repeater must not stay stopped because a grid did not
                        // parse.
                        eprintln!("passive mode ended with an error: {e:#}");
                        println!("resuming `{m}` in the same process");
                    } else {
                        println!("passive mode finished — resuming `{m}` in the same process");
                    }
                    // The resumed mode is the standing one the scan interrupts:
                    // remember it so a restart after the scan resumes it rather
                    // than falling back to the fresh-box default.
                    remember_mode(&cfg, m);
                    restart::exec_mode(m);
                }
            }
            out
        }
    }
}

/// `monitor` is the passive mode: RX, decode, log, never transmit — on the
/// single-radio path as well as the fabric one (it silently relayed on air
/// here until 2026-11-24, because only the fabric arm honoured it).
fn is_monitor(mode: &str) -> bool {
    mode == "monitor"
}

/// The modes a boot may resume from memory: the two standing operational
/// modes. `survey`, `tx-test` and the rest are one-shot or lab modes — a
/// restart must never resurrect them from a state file (a box that rebooted
/// into `survey` would walk the grid on every boot; `tx-test` transmits).
fn standing_mode(persisted: Option<String>) -> String {
    match persisted.as_deref() {
        Some(m @ ("run" | "monitor")) => m.to_string(),
        _ => "monitor".to_string(),
    }
}

/// Remember the mode a restart's fresh process will run, so the container's
/// next restart — whose command names no mode — resumes the operator's
/// confirmed choice instead of the fresh-box default. This is what makes the
/// dashboard's mode flip **stick**: confirmed once, it survives restarts
/// until flipped back. Best effort: a state write that fails costs the
/// memory, never the restart, and an explicit mode word outranks it anyway.
fn remember_mode(cfg: &config::Config, mode: &str) {
    let Some(path) = cfg.state.path.as_deref() else {
        return; // no `[state]` path: nowhere to remember
    };
    if mode != "run" && mode != "monitor" {
        return; // one-shot/lab modes are never the remembered default
    }
    let mut st = state::load(path);
    if st.mode.as_deref() == Some(mode) {
        return; // already remembered; no write
    }
    st.mode = Some(mode.to_string());
    if let Err(e) = state::save(path, &st) {
        eprintln!(
            "mode memory: cannot write {path} ({e:#}) — the next restart falls back to the default mode"
        );
    }
}

/// `survey` is a one-radio mode: it owns the antenna and walks a grid of
/// (frequency, SF, bandwidth) across it. A `[[radios]]` config runs one task per
/// radio plus the bridge, and N survey loops would each believe they own the
/// band — so the config is refused at routing, before a radio is opened. The
/// engine keeps its own fabric branch on the restart hook for the same reason:
/// a rule with two entry points has to say no at both.
fn survey_guard(mode: &str, is_fabric: bool) -> Result<()> {
    if matches!(mode, "survey" | "spectrum") && is_fabric {
        anyhow::bail!(
            "{mode} needs one radio; [[radios]] cannot pause one member. Use a single [radio], \
             or run the fabric."
        );
    }
    Ok(())
}

/// `passwd`: hash an admin password, and store it in a config file when one is
/// named.
///
/// The hash goes to stdout in both cases — it is the artifact, it is safe to print
/// (a salted Argon2id hash is not the password), and a container that reads its
/// credential from the environment needs to see it. What is never printed is the
/// password, in any form.
fn run_passwd(rest: &[String], flag: Option<&str>) -> Result<()> {
    let password = passwd::read_password(flag)?;
    let Some(path) = rest.first() else {
        let hash = auth::hash_password(&password)?;
        println!("{hash}");
        println!();
        println!("# paste this into the config file:");
        println!("[web]");
        println!("admin_password_hash = \"{hash}\"");
        println!();
        println!("# or let this command do it: rustrepeater passwd <config.toml>");
        return Ok(());
    };
    let r = passwd::write_to(std::path::Path::new(path), &password)?;
    println!("{}", r.hash);
    println!("changed: {}", if r.changed { "yes" } else { "no" });
    match &r.written {
        Some(w) => {
            println!(
                "\nwrote {w} (backup {}, mode {})",
                r.backup.as_deref().unwrap_or("?"),
                r.mode.as_deref().unwrap_or("?")
            );
            if !r.diff.is_empty() {
                println!("{}", r.diff.trim_end());
            }
        }
        None => println!("\nnothing written"),
    }
    for n in &r.notes {
        println!("note: {n}");
    }
    println!(
        "\nThe daemon asks for this password as Basic auth with user `admin`. Restart it to \
         apply; every dashboard already open has to sign in again."
    );
    Ok(())
}
/// `[radio.usb]`/`[radio] backend` overrides from the command line.
fn apply_overrides(
    mut cfg: config::Config,
    usb: &Option<String>,
    spi: &Option<String>,
) -> Result<config::Config> {
    if (usb.is_some() || spi.is_some()) && cfg.is_fabric() {
        // Retuning only `[radio]` would silently retarget one radio of several,
        // which is worse than refusing: the run looks like it worked.
        anyhow::bail!(
            "--usb/--spi select one radio and this config has [[radios]] — set              [radios.usb] per radio instead (`rmesh devices` prints each port)"
        );
    }
    if let Some(sel) = usb {
        let m = rustmesh_radio::parse_usb_selector(sel)?;
        cfg.radio.backend = "ch341".into();
        cfg.radio.usb.port = m.port;
        cfg.radio.usb.serial = m.serial;
        cfg.radio.usb.bus = m.bus;
        cfg.radio.usb.address = m.address;
        if m.vid.is_some() {
            cfg.radio.usb.vid = m.vid;
        }
        if m.pid.is_some() {
            cfg.radio.usb.pid = m.pid;
        }
    }
    if let Some(node) = spi {
        cfg.radio.backend = "spidev".into();
        cfg.radio.spi.device = node.clone();
    }
    if usb.is_some() || spi.is_some() {
        // The overrides can change the backend, so re-run the cross-field
        // checks (a --spi override still needs [radio.spi] pin lines).
        cfg.validate()?;
    }
    Ok(cfg)
}

/// What is plugged in, and the flag that selects each one.
fn list_devices(
    q: &rustmesh_radio::DeviceQuery,
    do_probe: bool,
    cfg: Option<&config::Config>,
) -> Result<()> {
    let want = (
        q.vid.unwrap_or(rustmesh_radio::DEFAULT_VID),
        q.pid.unwrap_or(rustmesh_radio::DEFAULT_PID),
    );
    match rustmesh_radio::discover(q) {
        Err(e) => println!("CH341 enumeration failed: {e}"),
        Ok(devs) if devs.is_empty() => {
            println!(
                "no USB devices matched {}{}",
                hex_pair(want),
                if q.all_usb {
                    ""
                } else {
                    " (try --all-usb: a CH341 in serial mode answers a different pid)"
                }
            );
            println!("  also check `lsusb`, and that this user may claim the device (udev)");
        }
        Ok(mut devs) => {
            // Recognised ids first; with --all-usb the rest are keyboards.
            devs.sort_by_key(|d| (d.family.is_none(), d.bus, d.address));
            let filter = if q.all_usb {
                "no id filter".to_string()
            } else {
                hex_pair(want)
            };
            println!("CH341 adapters ({}) [{filter}]:", devs.len());
            for (i, d) in devs.iter().enumerate() {
                println!("  {}. {d}", i + 1);
                if let Some(f) = d.family {
                    println!("     id:     {f}");
                }
                let drivable = if q.all_usb {
                    (d.vid, d.pid) == want
                } else {
                    true
                };
                if !drivable {
                    continue;
                }
                println!(
                    "     config: [radio.usb] bus = {}, address = {}   or   port = \"{}\"",
                    d.bus, d.address, d.port
                );
                println!(
                    "     flag:   --usb {}:{}   or   --usb port={}",
                    d.bus, d.address, d.port
                );
                if let Some(s) = &d.serial {
                    println!("     flag:   --usb serial={s}");
                }
                if do_probe {
                    print_probe("     probe", rustmesh_radio::probe_adapter(d));
                }
            }
            let radios = devs.iter().filter(|d| (d.vid, d.pid) == want).count();
            if devs.len() > radios {
                println!(
                    "  note: {} other device(s) here are not radios; only {} is driven by \
                     the ch341 backend",
                    devs.len() - radios,
                    hex_pair(want)
                );
            }
            if radios > 1 {
                println!("  note: bus/address move when a cable moves — prefer port");
            }
        }
    }

    let spi = rustmesh_spidev::list_spi_nodes();
    if spi.is_empty() {
        println!("\nno /dev/spidev* nodes (SPI backend unavailable on this host)");
    } else {
        println!("\nSPI nodes (backend compiles; never run on hardware here):");
        for n in &spi {
            let p = n.path.display();
            println!(
                "  {p}{}   (or [radio] backend = \"spidev\" device = \"{p}\")",
                n.hint
                    .as_deref()
                    .map(|h| format!("  {h}"))
                    .unwrap_or_default()
            );
            if let Some(e) = &n.error {
                println!("     cannot open: {e}");
            }
        }
    }
    let chips = rustmesh_spidev::list_gpio_chips();
    if !chips.is_empty() {
        println!("gpiochips ({}):", chips.len());
        for c in &chips {
            println!(
                "  {}  {}{}",
                c.path.display(),
                c.hint.as_deref().unwrap_or("?"),
                match &c.error {
                    Some(e) => format!("  — cannot open: {e}"),
                    None => String::new(),
                }
            );
        }
    }

    if let Some(cfg) = cfg {
        println!();
        for sub in cfg.per_radio() {
            let backend = sub.backend();
            // The selection summary is the file-check half of `devices`: what
            // the config names, and the flag that would override it. It never
            // opens a device — the probe below is the half that does, and it
            // is gated on --probe like the USB one above, because a probe
            // resets the chip and fails EBUSY against a running daemon.
            println!("radio {:?} ({})", sub.radio.name, backend.name());
            println!("{}", selection_line(&backend));
            if do_probe {
                let spec = sub.radio_spec();
                print_probe(
                    &format!("probing radio {:?} ({})", sub.radio.name, backend.name()),
                    rustmesh_radio::probe_with(&backend, &spec.pins),
                );
            }
        }
        if !do_probe {
            println!("(add --probe to reset each radio above and read its status)");
        }
    }
    Ok(())
}

/// One line saying how the config selects this radio, per backend — the
/// `devices` answer to "which one is this file pointing at?" without opening
/// anything.
fn selection_line(backend: &rustmesh_radio::Backend) -> String {
    match backend {
        rustmesh_radio::Backend::Ch341(m) => {
            let mut bits = Vec::new();
            if let Some(p) = &m.port {
                bits.push(format!("port = \"{p}\""));
            }
            if let (Some(b), Some(a)) = (m.bus, m.address) {
                bits.push(format!("bus = {b}, address = {a}"));
            }
            if let Some(s) = &m.serial {
                bits.push(format!("serial = \"{s}\""));
            }
            if bits.is_empty() {
                "auto-detect (fine while exactly one adapter is plugged in)".to_string()
            } else {
                format!("[radio.usb] {}", bits.join(", "))
            }
        }
        rustmesh_radio::Backend::Spi(cfg) => {
            let pins: Vec<String> = cfg
                .pins
                .iter()
                .filter_map(|(pin, line)| {
                    line.map(|l| {
                        format!(
                            "{}={l}",
                            match pin {
                                0 => "cs",
                                1 => "rxen",
                                2 => "reset",
                                4 => "busy",
                                6 => "irq",
                                _ => "?",
                            }
                        )
                    })
                })
                .collect();
            let mut s = format!(
                "[radio.spi] device = \"{}\" gpio_chip = \"{}\"{}",
                cfg.spidev.display(),
                cfg.gpio_chip.display(),
                if pins.is_empty() {
                    String::new()
                } else {
                    format!(" {}", pins.join(" "))
                }
            );
            if !cfg.en_pins.is_empty() {
                s.push_str(&format!(
                    " en_pins = [{}]",
                    cfg.en_pins
                        .iter()
                        .map(|l| l.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            s
        }
        rustmesh_radio::Backend::Sim(cfg) => {
            format!(
                "[radio.sim] medium = \"{}\" node = {}",
                cfg.medium, cfg.node
            )
        }
    }
}

/// One presence-probe line: `label: radio alive — status … → …`. The failure
/// case prints the whole anyhow chain, because "opening CH341" without the
/// reason underneath it is not an actionable message.
fn print_probe(label: &str, r: Result<rustmesh_radio::ProbeReport>) {
    match r {
        Ok(rep) => println!("{label}: {rep}"),
        Err(e) => println!("{label}: failed — {e:#}"),
    }
}

fn hex_pair((vid, pid): (u16, u16)) -> String {
    format!("{vid:#06x}:{pid:#06x}")
}

fn parse_hex(s: &str, what: &str) -> Result<u16> {
    let s = s.trim();
    let digits = s.strip_prefix("0x").unwrap_or(s);
    u16::from_str_radix(digits, 16).map_err(|e| anyhow::anyhow!("{what} {s:?}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{is_monitor, standing_mode, survey_guard, MODES};

    #[test]
    fn only_the_two_standing_modes_are_ever_recalled() {
        // The mode memory's whole job: a wordless boot resumes the operator's
        // confirmed choice — and nothing else a state file could claim.
        assert_eq!(standing_mode(None), "monitor");
        assert_eq!(standing_mode(Some("run".into())), "run");
        assert_eq!(standing_mode(Some("monitor".into())), "monitor");
        // A corrupt or hand-edited file cannot boot a box into a one-shot or
        // lab mode: the fresh-box default wins.
        assert_eq!(standing_mode(Some("survey".into())), "monitor");
        assert_eq!(standing_mode(Some("tx-test".into())), "monitor");
        assert_eq!(standing_mode(Some("replay".into())), "monitor");
        assert_eq!(standing_mode(Some("nonsense".into())), "monitor");
    }

    #[test]
    fn only_monitor_is_the_relay_shaped_passive_mode() {
        assert!(is_monitor("monitor"));
        assert!(!is_monitor("run"));
        assert!(!is_monitor("tx-test"));
        // `survey` is passive too, but not through this flag: it builds no
        // queue at all, and `Shared` carries its own mode bit so `send` can
        // answer `code = "survey"` rather than pretending it was a monitor.
        assert!(!is_monitor("survey"));
    }

    /// The mode list is what `main` routes on and what `--help` promises, so a
    /// mode that is in one and not the other is a mode nobody can start.
    #[test]
    fn survey_is_a_routable_mode() {
        assert!(MODES.contains(&"survey"));
    }

    /// A `[[radios]]` config runs one task per radio plus the bridge; N survey
    /// loops would each believe they own the band, so the guard says no before
    /// a radio is opened — and says nothing for every other mode, which the
    /// fabric path has to keep working.
    #[test]
    fn survey_refuses_a_fabric_config_and_nothing_else_does() {
        let e = survey_guard("survey", true).unwrap_err().to_string();
        assert!(e.contains("one radio"), "{e}");
        assert!(survey_guard("survey", false).is_ok());
        for mode in ["run", "monitor", "tx-test"] {
            assert!(survey_guard(mode, true).is_ok(), "{mode} is fabric");
        }
    }
}

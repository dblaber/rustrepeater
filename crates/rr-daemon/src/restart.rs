//! Cooperative restart, including a restart that changes **mode**.
//!
//! A parked restart (`dispatch("restart")` — the companion socket and
//! `POST /api/restart`, or `dispatch("scan")` for a mode switch) never touches
//! the process itself: the engine's loop-top hook sees it, leaves through the
//! normal exit path (state flush, MQTT goodbye — the same path `shutdown`
//! takes), and then this module re-execs the process in place.
//!
//! `execvp` replaces the image and keeps the PID, so a supervisor sees one
//! continuous process (`docker stop`/`systemctl` accounting stays intact),
//! nothing is orphaned, and the fresh image rebinds the companion socket
//! and web listener. The fresh process re-reads the config from disk,
//! which is the whole point: `apply` writes the file and never reloads a
//! live run, so a restart is how an applied config becomes the running
//! one.
//!
//! The mode switch is the same mechanism with a different argv, and that is
//! why it lives here rather than in the engine: `survey` is not a setting the
//! loop can adopt mid-dwell (it re-tunes the radio across the whole band and
//! turns the transmitter off — the scan loop owns the radio, and a request
//! that changed that from the HTTP thread would be the one thing this
//! daemon's design refuses). So `POST /api/scan/start` parks
//! [`Target::Survey`], the loop exits as if asked to stop, and the new image
//! is `rustrepeater survey <cfg> --seconds <n> --resume <mode>`. When that
//! window closes, `main` re-execs back into `--resume`'s mode — a scan
//! therefore cannot leave a repeater stopped unless someone asks for that.
//! `Target::Spectrum` uses the same handoff for the RX-only analyzer.
//!
//! The loop cannot exec directly — a test that drives the loop would exec
//! the test binary — so the loop only parks the [`Target`] and the caller in
//! `main` performs the exec after the loop returns.

use std::ffi::OsString;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// What the fresh image should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Same argv: the config on disk changed and the new image must read it.
    Same,
    /// Walk the `[survey]` grid for `secs`, then resume mode `resume`.
    Survey { secs: u64, resume: String },
    /// Run the dedicated RX-only spectrum analyzer, then resume `resume`.
    Spectrum { resume: String },
    /// Run the analyzer with a one-off method override (`rssi`, `cad`, or
    /// `both`). This lets the dashboard switch measurement modes without
    /// editing the saved configuration.
    SpectrumMethod { resume: String, method: String },
    /// Run the analyzer with a one-off experimental method override. This is
    /// deliberately separate from `Spectrum`: an already-running analyzer may
    /// switch to it, while an ordinary nested `Spectrum` request is refused.
    SpectrumExperimental { resume: String },
    /// Run as `mode`, with the survey's bounded window dropped — a scan
    /// stopped early must not leave the repeater on a deadline of its own.
    Mode(String),
}

/// The flags a passive-mode start injects. A resume-exec strips them: the mode
/// it returns to is unbounded, and `--resume` surviving would make a plain
/// `run` exit into an exec loop.
const SCAN_FLAGS: [&str; 3] = ["--seconds", "--resume", "--method"];

static PENDING: Mutex<Option<Target>> = Mutex::new(None);

/// The mode a passive run promises to return to (`--resume`), recorded by
/// `main` so its stop command can name it instead of guessing from the flags
/// the loop happens to have set.
static RESUME_MODE: Mutex<Option<String>> = Mutex::new(None);

/// The loop's exit-path marker: "a restart was parked, the cooperative exit
/// ran, the caller should re-exec".
pub fn mark_pending(target: Target) {
    *PENDING.lock().unwrap_or_else(|p| p.into_inner()) = Some(target);
}

/// The caller's read; `main` execs when this answers `Some`. Taking it resets
/// the slot, so a caller that never execs (a fabric member refused it at
/// loop-top) cannot leave a stale marker behind.
pub fn take_pending() -> Option<Target> {
    PENDING.lock().unwrap_or_else(|p| p.into_inner()).take()
}

/// Record what a scan-run should resume when its window closes.
pub fn note_resume_mode(mode: &str) {
    *RESUME_MODE.lock().unwrap_or_else(|p| p.into_inner()) = Some(mode.to_string());
}

/// The recorded resume mode — the answer `scan/stop` reports and switches to.
pub fn resume_mode() -> Option<String> {
    RESUME_MODE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// The Unix second a scan's bounded window closes, so the dashboard can count
/// down instead of guessing from a duration a reloaded page no longer knows.
static SCAN_UNTIL: AtomicU64 = AtomicU64::new(0);

/// Record the window a scan run was started with (`main`, beside the
/// [`crate::engine::Stop::request_after`] that enforces it).
pub fn note_scan_window(secs: u64) {
    let until = unix_now().saturating_add(secs);
    SCAN_UNTIL.store(until, Ordering::Relaxed);
}

/// The end of this run's scan window, if it was given one.
pub fn scan_until() -> Option<u64> {
    let until = SCAN_UNTIL.load(Ordering::Relaxed);
    (until > 0).then_some(until)
}

/// Unix seconds, for the scan window's deadline.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Rewrite the current argv to run as `mode`: replace (or insert) the mode
/// word, drop the scan's own `--seconds`/`--resume` pair, then append `extra`.
/// Everything else — the config path, `--usb`, `--spi` — is carried over
/// verbatim, because a scan that moved to a different adapter would be
/// scanning air nobody asked about.
fn rewrite(argv: &[OsString], mode: &str, extra: &[&str]) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::with_capacity(argv.len() + extra.len() + 4);
    if argv.is_empty() {
        return out;
    }
    out.push(argv[0].clone());
    // A leading mode word is optional ("rustrepeater monitor cfg.toml"), so
    // its absence means the mode has to be inserted, not substituted.
    let has_mode = argv
        .get(1)
        .is_some_and(|a| crate::MODES.contains(&a.to_string_lossy().as_ref()));
    out.push(OsString::from(mode));
    let mut i = if has_mode { 2 } else { 1 };
    while i < argv.len() {
        let word = argv[i].to_string_lossy().to_string();
        if SCAN_FLAGS.contains(&word.as_str()) {
            // These flags take values; skipping each pair is what keeps them
            // from being read as the config path.
            i += 2;
            continue;
        }
        out.push(argv[i].clone());
        i += 1;
    }
    out.extend(extra.iter().map(OsString::from));
    out
}

fn current_argv() -> Vec<OsString> {
    std::env::args_os().collect()
}

/// Re-exec this process with its original argv. Never returns on success.
pub fn reexec_self() -> ! {
    exec_argv(&current_argv())
}

/// Re-exec as a bounded survey run that resumes `resume` afterwards.
pub fn exec_scan(secs: u64, resume: &str) -> ! {
    exec_argv(&rewrite(
        &current_argv(),
        "survey",
        &["--seconds", &secs.to_string(), "--resume", resume],
    ))
}

/// Re-exec as the dedicated spectrum analyzer, preserving the mode to resume.
/// `method` is a one-run override; it is stripped again when another mode is
/// entered, so it cannot leak into relay or monitor operation.
pub fn exec_spectrum(resume: &str, method: Option<&str>) -> ! {
    let mut extra = vec!["--resume", resume];
    if let Some(method) = method {
        extra.extend(["--method", method]);
    }
    exec_argv(&rewrite(&current_argv(), "spectrum", &extra))
}

/// Re-exec as `mode`, dropping the scan's window.
pub fn exec_mode(mode: &str) -> ! {
    exec_argv(&rewrite(&current_argv(), mode, &[]))
}

/// Apply a parked [`Target`]. Every arm replaces the image; the failure path
/// inside [`exec_argv`] exits non-zero, because a restart that silently did
/// nothing is worse than a dead one.
pub fn apply(target: Target) -> ! {
    match target {
        Target::Same => reexec_self(),
        Target::Survey { secs, resume } => exec_scan(secs, &resume),
        Target::Spectrum { resume } => exec_spectrum(&resume, None),
        Target::SpectrumMethod { resume, method } => exec_spectrum(&resume, Some(&method)),
        Target::SpectrumExperimental { resume } => exec_spectrum(&resume, Some("spectral-scan")),
        Target::Mode(mode) => exec_mode(&mode),
    }
}

fn exec_argv(argv: &[OsString]) -> ! {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if argv.is_empty() {
        eprintln!("restart: empty argv — nothing to exec, exiting");
        std::process::exit(126);
    }
    let cargs: Vec<CString> = argv
        .iter()
        .map(|a| {
            // OS argv cannot contain interior NUL bytes, so this only fails
            // for an argv the kernel could not have produced.
            CString::new(a.as_os_str().as_bytes()).expect("argv without NUL")
        })
        .collect();
    eprintln!("restart: re-exec {argv:?}");
    let mut ptrs: Vec<*const libc::c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    unsafe {
        // Replaces the image; every other thread (web listener, MQTT
        // publisher) dies with it, which is what a restart wants — the new
        // image rebinds its own listeners.
        libc::execvp(cargs[0].as_ptr(), ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    eprintln!("restart: exec failed ({err}) — exiting");
    std::process::exit(126);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    fn strings(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().to_string()).collect()
    }

    #[test]
    fn pending_target_round_trips_and_resets() {
        assert!(take_pending().is_none());
        mark_pending(Target::Survey {
            secs: 900,
            resume: "run".into(),
        });
        assert_eq!(
            take_pending(),
            Some(Target::Survey {
                secs: 900,
                resume: "run".into()
            })
        );
        // The take consumed it: a caller that never execs leaves no marker.
        assert!(take_pending().is_none());
    }

    #[test]
    fn a_scan_start_keeps_the_adapter_and_the_config_and_adds_its_window() {
        // The device selector surviving is the point: a scan of a different
        // radio than the one the operator is running would be a silent lie.
        let got = rewrite(
            &argv(&["rustrepeater", "run", "cfg.toml", "--usb", "port=3-2"]),
            "survey",
            &["--seconds", "900", "--resume", "run"],
        );
        assert_eq!(
            strings(&got),
            [
                "rustrepeater",
                "survey",
                "cfg.toml",
                "--usb",
                "port=3-2",
                "--seconds",
                "900",
                "--resume",
                "run"
            ]
        );
    }

    #[test]
    fn a_mode_word_that_was_implicit_is_inserted_not_swallowed() {
        // "rustrepeater cfg.toml" runs as the remembered mode (monitor on a
        // fresh box); the survey exec must not mistake the config path for the
        // mode and replace it.
        let got = rewrite(&argv(&["rustrepeater", "cfg.toml"]), "survey", &[]);
        assert_eq!(strings(&got), ["rustrepeater", "survey", "cfg.toml"]);
    }

    #[test]
    fn resuming_drops_the_window_so_the_repeater_is_not_on_a_deadline() {
        // The trap this test exists for: `--seconds` surviving into the
        // resumed run would stop the repeater again, on a timer nobody set,
        // forever.
        let got = rewrite(
            &argv(&[
                "rustrepeater",
                "survey",
                "cfg.toml",
                "--seconds",
                "900",
                "--resume",
                "run",
            ]),
            "run",
            &[],
        );
        assert_eq!(strings(&got), ["rustrepeater", "run", "cfg.toml"]);
    }

    #[test]
    fn stopping_a_scan_early_returns_to_the_monitor_it_interrupted() {
        let got = rewrite(
            &argv(&[
                "rustrepeater",
                "survey",
                "cfg.toml",
                "--seconds",
                "60",
                "--resume",
                "monitor",
            ]),
            "monitor",
            &[],
        );
        assert_eq!(strings(&got), ["rustrepeater", "monitor", "cfg.toml"]);
    }

    #[test]
    fn experimental_method_is_one_run_and_is_stripped_on_resume() {
        let entered = rewrite(
            &argv(&["rustrepeater", "run", "cfg.toml"]),
            "spectrum",
            &["--resume", "run", "--method", "spectral-scan"],
        );
        assert_eq!(
            strings(&entered),
            [
                "rustrepeater",
                "spectrum",
                "cfg.toml",
                "--resume",
                "run",
                "--method",
                "spectral-scan"
            ]
        );
        let resumed = rewrite(
            &argv(&[
                "rustrepeater",
                "spectrum",
                "cfg.toml",
                "--method",
                "spectral-scan",
                "--resume",
                "run",
            ]),
            "monitor",
            &[],
        );
        assert_eq!(strings(&resumed), ["rustrepeater", "monitor", "cfg.toml"]);
    }

    #[test]
    fn spectrum_entry_and_exit_drop_the_other_modes_window() {
        let entered = rewrite(
            &argv(&["rustrepeater", "run", "cfg.toml"]),
            "spectrum",
            &["--resume", "run"],
        );
        assert_eq!(
            strings(&entered),
            ["rustrepeater", "spectrum", "cfg.toml", "--resume", "run"]
        );
        let resumed = rewrite(
            &argv(&[
                "rustrepeater",
                "spectrum",
                "cfg.toml",
                "--seconds",
                "30",
                "--resume",
                "run",
            ]),
            "monitor",
            &[],
        );
        assert_eq!(strings(&resumed), ["rustrepeater", "monitor", "cfg.toml"]);
    }
}

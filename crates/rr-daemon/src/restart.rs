//! Cooperative restart. A parked restart (`dispatch("restart")` — the
//! companion socket and `POST /api/restart`) never touches the process
//! itself: the engine's loop-top hook sees it, leaves through the normal
//! exit path (state flush, MQTT goodbye — the same path `shutdown` takes),
//! and then this module re-execs the process in place.
//!
//! `execvp` replaces the image and keeps the PID, so a supervisor sees one
//! continuous process (`docker stop`/`systemctl` accounting stays intact),
//! nothing is orphaned, and the fresh image rebinds the companion socket
//! and web listener. The fresh process re-reads the config from disk,
//! which is the whole point: `apply` writes the file and never reloads a
//! live run, so a restart is how an applied config becomes the running
//! one.
//!
//! The loop cannot exec directly — a test that drives the loop would exec
//! the test binary — so the loop only marks the pending flag and the
//! caller in `main` performs the exec after the loop returns.

use std::sync::atomic::{AtomicBool, Ordering};

static REEXEC_PENDING: AtomicBool = AtomicBool::new(false);

/// The loop's exit-path marker: "a restart was parked, the cooperative exit
/// ran, the caller should re-exec".
pub fn mark_pending() {
    REEXEC_PENDING.store(true, Ordering::Relaxed);
}

/// The caller's read; `main` execs when this answers true. The swap resets
/// the flag, so a caller that never execs (a fabric member refused it at
/// loop-top) cannot leave a stale marker behind.
pub fn take_pending() -> bool {
    REEXEC_PENDING.swap(false, Ordering::Relaxed)
}

/// Re-exec this process with its original argv. Never returns on success.
/// `execvp` returning at all means it failed; a restart that silently did
/// nothing is worse than a dead one, so the failure exits non-zero.
pub fn reexec_self() -> ! {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let cargs: Vec<CString> = argv
        .iter()
        .map(|a| {
            // OS argv cannot contain interior NUL bytes, so this only fails
            // for an argv the kernel could not have produced.
            CString::new(a.as_os_str().as_bytes()).expect("argv without NUL")
        })
        .collect();
    eprintln!("restart: re-exec {:?}", argv);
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

    #[test]
    fn pending_flag_round_trips_and_resets() {
        assert!(!take_pending());
        mark_pending();
        assert!(take_pending());
        // The swap consumed it: a caller that never execs leaves no marker.
        assert!(!take_pending());
    }
}

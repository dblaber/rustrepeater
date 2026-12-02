//! Stopping a run by signal, which is how a supervisor stops a service.
//!
//! The loop is not interrupt-driven — it owns the radio and must not be killed
//! mid-command — so a stop has to be *requested* and leave through the loop's
//! own exit path. [`crate::engine::Stop`] is that request, and until now only two
//! things could set it: `rr-cli ctl shutdown` and `--seconds`. That left the
//! common one out: `docker stop` and `systemctl stop` send **SIGTERM**, and with
//! no handler installed the default disposition ends the process in about a
//! hundred milliseconds — skipping the final `flush_state` (fact 38's stop note)
//! and skipping `Publisher::finish`, which is exactly the ordering fact 40 says
//! turns an honest shutdown into a `connection-lost` record. `docker stop` is the
//! normal way a container stops, so the container work was not honest until this
//! module existed.
//!
//! The handler itself does the only thing a signal handler may do: store one
//! flag (an atomic store to a `static` is async-signal-safe; printing, locking or
//! allocating is not). A thread polls that flag and makes the request. A second
//! signal is taken as "now, not politely": the default disposition is restored
//! and re-raised, so a wedged run can still be killed the way an operator
//! expects, and it exits with the conventional 128+signum.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::time::Duration;

use crate::engine::Stop;

/// Set by the handler, cleared by the watcher.
static ARRIVED: AtomicBool = AtomicBool::new(false);
/// The signal number, so a second one can be re-raised at the default handler.
static SIGNAL: AtomicI32 = AtomicI32::new(0);
/// How many have arrived; the second one forces.
static COUNT: AtomicU32 = AtomicU32::new(0);

extern "C" fn note(sig: libc::c_int) {
    COUNT.fetch_add(1, Ordering::SeqCst);
    SIGNAL.store(sig, Ordering::SeqCst);
    ARRIVED.store(true, Ordering::SeqCst);
}

/// Take the mark the handler left, if any. Separate from [`install`] so the
/// handler's whole job has a test.
fn take_signal() -> Option<i32> {
    if ARRIVED.swap(false, Ordering::SeqCst) {
        Some(SIGNAL.swap(0, Ordering::SeqCst))
    } else {
        None
    }
}

/// Watch SIGTERM and SIGINT for the life of the process, and park the same
/// cooperative stop `rr-cli ctl shutdown` parks: the loop leaves at the top of
/// its next iteration, does its final `flush_state`, and the MQTT publisher gets
/// its good-bye in before the session disconnects.
///
/// Call it once, with the [`Stop`] that is already shared by every radio in a
/// fabric. The two signals are handled the same way because a supervisor's
/// SIGTERM and an operator's Ctrl-C are the same intent here: stop this run and
/// say so honestly.
pub fn install(stop: &Stop) {
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: `note` is an `extern "C"` fn that touches only atomics, so it
        // is async-signal-safe; the disposition is process-wide, which is what
        // we want (one stop for one daemon).
        unsafe {
            // A handler address has to become a `sighandler_t`, which is an
            // integer here; the cast goes through a pointer, not straight from
            // the function item.
            libc::signal(sig, note as *const () as libc::sighandler_t);
        }
    }
    let stop = stop.clone();
    std::thread::Builder::new()
        .name("rr-signals".into())
        .spawn(move || loop {
            match take_signal() {
                Some(sig) if COUNT.load(Ordering::SeqCst) >= 2 => {
                    println!("signal {sig} again — leaving now, without the flush or the good-bye");
                    // SAFETY: restore the default and re-raise in this thread, so
                    // the exit status is the one a shell reports for that signal.
                    unsafe {
                        libc::signal(sig, libc::SIG_DFL);
                        libc::raise(sig);
                    }
                    return;
                }
                Some(sig) => {
                    println!(
                        "signal {sig} — stopping cooperatively: this iteration finishes, \
                         the state flushes, the bus gets its good-bye (Ctrl-C again to force)"
                    );
                    stop.request();
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        })
        .ok();
}

/// Has a signal stopped this run? `main` asks before resuming a scan into the
/// mode it interrupted: a supervisor's SIGTERM (or Ctrl-C) asks for **this
/// process** to end, not for the scan to pause, and a re-exec there would run
/// until the supervisor escalates to SIGKILL — fact 41's lesson again.
/// Deliberately sticky: the exit path runs after the watcher has consumed the
/// `ARRIVED` mark, so "was a signal ever involved" is the only question that
/// can still be answered at that point.
pub fn stopped_by_signal() -> bool {
    COUNT.load(Ordering::SeqCst) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handler_leaves_one_mark_and_the_watcher_consumes_it() {
        // The handler's whole contract: leave a mark a loop can see, once. A
        // second `take_signal` must not report a signal nobody sent.
        ARRIVED.store(false, Ordering::SeqCst);
        COUNT.store(0, Ordering::SeqCst);
        assert!(!stopped_by_signal());
        assert_eq!(take_signal(), None);
        note(libc::SIGTERM);
        assert!(stopped_by_signal());
        assert_eq!(take_signal(), Some(libc::SIGTERM));
        // The mark is consumed, but the count is not: `stopped_by_signal` has
        // to still answer at the exit path, after the watcher has taken it.
        assert_eq!(take_signal(), None);
        assert!(stopped_by_signal());
        COUNT.store(0, Ordering::SeqCst);
    }
}

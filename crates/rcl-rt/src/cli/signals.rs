//! The signal thread of a program (tool.md, "Cancellation";
//! design/runtime.md, section 13.8).
//!
//! `SIGINT` and `SIGTERM` cancel the run, and so does `SIGHUP` unless the
//! program was started with it ignored. A second signal aborts the
//! cleanup. The program blocks these signals before it starts any other
//! thread, so every thread inherits the mask, and one thread takes them
//! with sigwait(3). A process that the program starts gets an empty mask
//! back (see `host::local`).

use std::sync::Arc;

use crate::clock::Canceler;

/// Starts the signal thread. Call it while the program has one thread.
pub(super) fn watch(canceler: Arc<Canceler>) {
    // SAFETY: a zeroed sigset_t is a valid value for sigemptyset to fill.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: the set is a valid, writable sigset_t.
    unsafe { libc::sigemptyset(&raw mut set) };
    let mut signals = vec![libc::SIGINT, libc::SIGTERM];
    if !ignored(libc::SIGHUP) {
        signals.push(libc::SIGHUP);
    }
    for signal in signals {
        // SAFETY: the set is valid, and the signal is a valid number.
        unsafe { libc::sigaddset(&raw mut set, signal) };
    }
    // SAFETY: the set is valid; the old mask is not wanted.
    if unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) } != 0
    {
        // The signals keep their default action.
        return;
    }
    std::thread::spawn(move || {
        loop {
            let mut signal = 0;
            // SAFETY: the set and the output are valid.
            if unsafe { libc::sigwait(&raw const set, &raw mut signal) } == 0 {
                canceler.request();
            }
        }
    });
}

/// Whether the program was started with `signal` ignored.
fn ignored(signal: libc::c_int) -> bool {
    // SAFETY: a zeroed sigaction is a valid value for sigaction to fill.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only reads the current one into `old`.
    let read = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut old) };
    read == 0 && old.sa_sigaction == libc::SIG_IGN
}

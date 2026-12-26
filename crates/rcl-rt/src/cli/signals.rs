//! The signals of a program: the signal thread, and `SIGPIPE` (tool.md,
//! "Cancellation"; design/runtime.md, section 13.8).
//!
//! `SIGINT` and `SIGTERM` cancel the run, and so does `SIGHUP` unless the
//! program was started with it ignored. A second signal aborts the
//! cleanup. The program blocks these signals before it starts any other
//! thread, so every thread inherits the mask, and one thread takes them
//! with sigwait(3). A process that the program starts gets an empty mask
//! back (see `host::local`).
//!
//! A program asks for its secrets before that, and there a signal ends it
//! at once. [`Held`] keeps the signals back until the terminal shows again
//! what is typed.
//!
//! `SIGPIPE` is ignored. It is no signal that cancels a run: a run whose
//! output nobody reads any more goes on, with its hooks and its record.

use std::sync::Arc;

use crate::clock::Canceler;

/// Ignores `SIGPIPE` for the program, so that a write to a pipe without a
/// reader is an error that the writer can pass over. By default the signal
/// ends the program between two steps, without a hook. The start code of a
/// Rust program ignores it as well, but the `main` of a built program is not
/// one. A process that the program starts gets the default action back:
/// [`std::process::Command`] sets it.
pub(super) fn ignore_closed_pipes() {
    // SAFETY: SIG_IGN is the handler of the system, and the program has one
    // thread here. The call fails only for a signal that does not exist.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
}

/// Starts the signal thread. Call it while the program has one thread.
pub(super) fn watch(canceler: Arc<Canceler>) {
    let mut signals = vec![libc::SIGINT, libc::SIGTERM];
    if !ignored(libc::SIGHUP) {
        signals.push(libc::SIGHUP);
    }
    let set = set_of(&signals);
    // SAFETY: the set is valid; the old mask is not wanted.
    if unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()) } != 0
    {
        // The signals keep their default action.
        return;
    }
    // A shell without job control starts a program behind `&` with SIGINT
    // ignored. macOS drops such a signal, also for a thread that waits for it.
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: SIG_DFL is the action of the system, and the signal is
        // blocked, so it ends nothing.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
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

/// The signals that a person or the system ends or stops a program with.
const ENDING: [libc::c_int; 5] = [
    libc::SIGINT,
    libc::SIGQUIT,
    libc::SIGTERM,
    libc::SIGHUP,
    libc::SIGTSTP,
];

/// Those signals, kept back while the program has one thread. Dropping it
/// lets those act that came.
pub(super) struct Held {
    /// The mask from before, if the signals are blocked.
    before: Option<libc::sigset_t>,
}

impl Held {
    /// Blocks the signals.
    pub(super) fn new() -> Held {
        Held::of(&set_of(&ENDING))
    }

    /// Blocks every signal, for the start of a thread that takes none.
    pub(super) fn all() -> Held {
        let mut set = set_of(&[]);
        // SAFETY: the set is valid and written.
        unsafe { libc::sigfillset(&raw mut set) };
        Held::of(&set)
    }

    fn of(set: &libc::sigset_t) -> Held {
        let mut before = set_of(&[]);
        // SAFETY: both sets are valid, and the second is written.
        let done = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, set, &raw mut before) };
        Held {
            before: (done == 0).then_some(before),
        }
    }

    /// Whether a signal came that acts when this is dropped. One that the
    /// program was started to ignore, or with a block of its own, does not.
    pub(super) fn came(&self) -> bool {
        let Some(before) = &self.before else {
            return false;
        };
        let mut waiting = set_of(&[]);
        // SAFETY: the set is valid and written.
        unsafe { libc::sigpending(&raw mut waiting) };
        // SAFETY: the sets are valid, and the signals are valid numbers.
        let holds = |set: &libc::sigset_t, signal| unsafe { libc::sigismember(set, signal) == 1 };
        ENDING
            .iter()
            .any(|s| holds(&waiting, *s) && !holds(before, *s) && !ignored(*s))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(before) = &self.before {
            // SAFETY: the set is the mask that the thread had before.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, before, std::ptr::null_mut());
            }
        }
    }
}

/// The set of `signals`.
fn set_of(signals: &[libc::c_int]) -> libc::sigset_t {
    // SAFETY: a zeroed sigset_t is a valid value for sigemptyset to fill.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: the set is a valid, writable sigset_t.
    unsafe { libc::sigemptyset(&raw mut set) };
    for signal in signals {
        // SAFETY: the set is valid, and the signal is a valid number.
        unsafe { libc::sigaddset(&raw mut set, *signal) };
    }
    set
}

/// Whether the program was started with `signal` ignored.
fn ignored(signal: libc::c_int) -> bool {
    // SAFETY: a zeroed sigaction is a valid value for sigaction to fill.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only reads the current one into `old`.
    let read = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut old) };
    read == 0 && old.sa_sigaction == libc::SIG_IGN
}

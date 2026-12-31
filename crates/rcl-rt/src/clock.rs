//! Clocks. The engine and the sinks of events take a clock as a parameter,
//! so that a test can fix the time, and a scripted clock moves only when
//! the engine waits.
//!
//! A cancellation happens at a moment of the clock of the run: a scripted
//! clock can be told the moment (conformance/README.md, "Cancellation"),
//! and the clock of the system takes the requests of the signal thread. A
//! wait that would pass it stops there. The steps of the cleanup that the
//! cancellation started wait on [`InCleanup`], which only an abort stops
//! (execution.md, section 8).

use std::any::Any;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::diag::Code;

/// What a machine keeps until the end of the run ([`Clock::kept`]).
pub type Kept = Mutex<Option<Arc<dyn Any + Send + Sync>>>;

/// A moment on the wall clock: seconds and nanoseconds since 1970 in UTC.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Timestamp {
    /// Whole seconds since 1970-01-01T00:00:00Z.
    pub secs: i64,
    /// Nanoseconds within the second, below 1,000,000,000.
    pub nanos: u32,
}

/// The state of the cancellation of a run (execution.md, section 8;
/// design/runtime.md, section 13.8).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cancellation {
    /// The run was not canceled.
    Running,
    /// The run was canceled at this moment of [`Clock::elapsed`].
    Canceled(i64),
    /// A second request came after the one at this moment: every cleanup
    /// ends at once.
    Aborted(i64),
}

impl Cancellation {
    /// The moment of the first request, or `None` if the run was not
    /// canceled.
    pub fn moment(self) -> Option<i64> {
        match self {
            Cancellation::Running => None,
            Cancellation::Canceled(at) | Cancellation::Aborted(at) => Some(at),
        }
    }
}

/// A source of time.
pub trait Clock: Send + Sync {
    /// Nanoseconds since a fixed moment, such as the start of the program.
    /// The value never goes back. Durations are measured with it.
    fn elapsed(&self) -> i64;

    /// The time of day, for the field `time` of events.
    fn now(&self) -> Timestamp;

    /// Waits for `nanos` nanoseconds. A value of zero or less returns at
    /// once. Returns false if the run was canceled before the wait was
    /// over; the wait then ends at the moment of the cancellation. A wait
    /// that ends at that very moment keeps its result.
    fn sleep(&self, nanos: i64) -> bool;

    /// Whether the run was canceled.
    fn canceled(&self) -> bool {
        false
    }

    /// The state of the cancellation of the run. A clock that knows only
    /// [`Clock::canceled`] gives the current moment as the moment of the
    /// cancellation.
    fn cancellation(&self) -> Cancellation {
        if self.canceled() {
            Cancellation::Canceled(self.elapsed())
        } else {
            Cancellation::Running
        }
    }

    /// How many requests to cancel the run came. Those after the second
    /// change nothing in [`Clock::cancellation`].
    fn requests(&self) -> u64 {
        match self.cancellation() {
            Cancellation::Running => 0,
            Cancellation::Canceled(_) => 1,
            Cancellation::Aborted(_) => 2,
        }
    }

    /// Waits as [`Clock::sleep`] does, for a step of the cleanup that the
    /// cancellation started: only an abort ends the wait early, and the
    /// result is false then.
    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        self.sleep(nanos)
    }

    /// Keeps a thread that ends a process group after `SIGTERM`. The
    /// program waits for it before it exits, so that a process that
    /// ignores `SIGTERM` still gets `SIGKILL`. A clock without a program
    /// lets the thread run on its own.
    fn outlive(&self, ender: JoinHandle<()>) {
        drop(ender);
    }

    /// The place where the machine `local` keeps the threads that make its
    /// calls on files, as long as this clock lives. The clock does not know
    /// them, so that a program without such calls does not hold their code.
    /// Only the clock of a program has the place.
    fn kept(&self) -> Option<&Kept> {
        None
    }

    /// A worker thread of the run starts (`true`) or ends (`false`). A
    /// scripted clock moves only when no thread of the run can go on, so it
    /// counts the threads (design/runtime.md, section 13.7). The thread that
    /// starts a worker calls this before the worker runs, and the worker
    /// calls it when it ends.
    fn worker(&self, started: bool) {
        let _ = started;
    }

    /// A thread of the run waits for its workers (`true`) or goes on after
    /// them (`false`).
    fn waiting(&self, waiting: bool) {
        let _ = waiting;
    }

    /// A thread of the run waits for another one, at most until the moment
    /// `end`: a scripted clock does not move past it. The cancellation of the
    /// run ends the wait too, unless it is one of the `cleanup`. The thread
    /// that ends the wait calls [`Clock::resumes`] with the number.
    fn waits(&self, end: Option<i64>, cleanup: bool) -> u64 {
        let _ = (end, cleanup);
        self.waiting(true);
        0
    }

    /// The thread with this number of [`Clock::waits`] goes on.
    fn resumes(&self, wait: u64) {
        let _ = wait;
        self.waiting(false);
    }
}

/// The requests to cancel a run on the clock of the system: the first
/// cancels the run, the second aborts the cleanup. The signal thread makes
/// them, and every wait on the clock wakes up.
#[derive(Debug)]
pub struct Canceler {
    start: Instant,
    state: Mutex<Requests>,
    changed: Condvar,
    /// The threads that end process groups.
    enders: Mutex<Vec<JoinHandle<()>>>,
}

/// The moments of the first two requests to cancel, since the start of the
/// clock, and the number of all.
#[derive(Clone, Copy, Debug, Default)]
struct Requests {
    cancel: Option<i64>,
    abort: Option<i64>,
    count: u64,
}

impl Canceler {
    fn lock(&self) -> std::sync::MutexGuard<'_, Requests> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Requests the cancellation of the run, or the abort of its cleanup if
    /// the run was canceled already.
    pub fn request(&self) {
        let mut state = self.lock();
        let now = elapsed_since(self.start);
        state.count += 1;
        if state.cancel.is_none() {
            state.cancel = Some(now);
        } else if state.abort.is_none() {
            state.abort = Some(now);
        }
        self.changed.notify_all();
    }

    /// The state of the cancellation.
    pub fn state(&self) -> Cancellation {
        let state = *self.lock();
        match (state.cancel, state.abort) {
            (None, _) => Cancellation::Running,
            (Some(at), None) => Cancellation::Canceled(at),
            (Some(at), Some(_)) => Cancellation::Aborted(at),
        }
    }

    /// Waits for `nanos` nanoseconds, or until the request that `stop`
    /// picks. Returns false if that request came before the wait was over.
    /// A wait that was over first keeps its result, also when its thread
    /// wakes up after the request.
    fn wait(&self, nanos: i64, stop: fn(Requests) -> Option<i64>) -> bool {
        let begin = Instant::now();
        let nanos = u64::try_from(nanos).unwrap_or(0);
        let end = begin + Duration::from_nanos(nanos);
        let end_at = i64::try_from(end.duration_since(self.start).as_nanos()).unwrap_or(i64::MAX);
        let mut state = self.lock();
        loop {
            if let Some(at) = stop(*state) {
                return at >= end_at;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn elapsed_since(start: Instant) -> i64 {
    i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX)
}

/// The clock of the operating system.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
    canceler: Arc<Canceler>,
    kept: Kept,
}

impl SystemClock {
    /// A clock whose `elapsed` starts at zero now.
    pub fn new() -> SystemClock {
        let start = Instant::now();
        SystemClock {
            start,
            canceler: Arc::new(Canceler {
                start,
                state: Mutex::new(Requests::default()),
                changed: Condvar::new(),
                enders: Mutex::new(Vec::new()),
            }),
            kept: Kept::default(),
        }
    }

    /// What takes the requests to cancel the run.
    pub fn canceler(&self) -> Arc<Canceler> {
        Arc::clone(&self.canceler)
    }

    /// Waits for the threads that end process groups: until every group
    /// that got `SIGTERM` has ended or got `SIGKILL`.
    pub fn finish(&self) {
        let enders = std::mem::take(
            &mut *self
                .canceler
                .enders
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for ender in enders {
            let _ = ender.join();
        }
    }
}

impl Default for SystemClock {
    fn default() -> SystemClock {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn elapsed(&self) -> i64 {
        elapsed_since(self.start)
    }

    fn now(&self) -> Timestamp {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => Timestamp {
                secs: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                nanos: d.subsec_nanos(),
            },
            Err(_) => Timestamp::default(),
        }
    }

    fn sleep(&self, nanos: i64) -> bool {
        self.canceler.wait(nanos, |requests| requests.cancel)
    }

    fn canceled(&self) -> bool {
        self.canceler.state() != Cancellation::Running
    }

    fn cancellation(&self) -> Cancellation {
        self.canceler.state()
    }

    fn requests(&self) -> u64 {
        self.canceler.lock().count
    }

    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        self.canceler.wait(nanos, |requests| requests.abort)
    }

    fn outlive(&self, ender: JoinHandle<()>) {
        self.canceler
            .enders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ender);
    }

    fn kept(&self) -> Option<&Kept> {
        Some(&self.kept)
    }
}

/// A clock that moves only when it is told to, or when something sleeps on
/// it: [`Clock::sleep`] moves it forward at once. Tests use it.
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicI64,
    epoch: Timestamp,
    /// The moment of the cancellation, or `None`.
    cancel_at: Option<i64>,
}

impl ManualClock {
    /// A clock at zero whose wall time starts at `epoch`.
    pub fn new(epoch: Timestamp) -> ManualClock {
        ManualClock {
            nanos: AtomicI64::new(0),
            epoch,
            cancel_at: None,
        }
    }

    /// The same clock, on which the run is canceled when it reaches
    /// `nanos`: the field `cancelAt` of a run case.
    #[must_use]
    pub fn canceling_at(mut self, nanos: i64) -> ManualClock {
        self.cancel_at = Some(nanos);
        self
    }

    /// Moves the clock forward by `nanos` nanoseconds.
    pub fn advance(&self, nanos: i64) {
        self.nanos.fetch_add(nanos, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn elapsed(&self) -> i64 {
        self.nanos.load(Ordering::SeqCst)
    }

    fn now(&self) -> Timestamp {
        let total = i128::from(self.epoch.nanos) + i128::from(self.elapsed());
        let secs = self.epoch.secs + i64::try_from(total.div_euclid(1_000_000_000)).unwrap_or(0);
        let nanos = u32::try_from(total.rem_euclid(1_000_000_000)).unwrap_or(0);
        Timestamp { secs, nanos }
    }

    fn sleep(&self, nanos: i64) -> bool {
        let now = self.elapsed();
        let end = now.saturating_add(nanos.max(0));
        match self.cancel_at {
            Some(at) if at < end => {
                self.advance(at.saturating_sub(now).max(0));
                false
            }
            _ => {
                self.advance(end - now);
                true
            }
        }
    }

    fn canceled(&self) -> bool {
        self.cancel_at.is_some_and(|at| self.elapsed() >= at)
    }

    fn cancellation(&self) -> Cancellation {
        match self.cancel_at {
            Some(at) if self.elapsed() >= at => Cancellation::Canceled(at),
            _ => Cancellation::Running,
        }
    }

    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        self.advance(nanos.max(0));
        true
    }
}

/// The clock of the steps in the cleanup that a cancellation started. It
/// is the clock of the run, except that the cancellation no longer stops a
/// wait; an abort still does (execution.md, section 8).
#[derive(Clone, Copy)]
pub struct InCleanup<'a>(pub &'a dyn Clock);

impl Clock for InCleanup<'_> {
    fn elapsed(&self) -> i64 {
        self.0.elapsed()
    }

    fn now(&self) -> Timestamp {
        self.0.now()
    }

    fn sleep(&self, nanos: i64) -> bool {
        self.0.sleep_in_cleanup(nanos)
    }

    fn canceled(&self) -> bool {
        matches!(self.0.cancellation(), Cancellation::Aborted(_))
    }

    fn cancellation(&self) -> Cancellation {
        match self.0.cancellation() {
            Cancellation::Aborted(at) => Cancellation::Aborted(at),
            _ => Cancellation::Running,
        }
    }

    fn requests(&self) -> u64 {
        self.0.requests()
    }

    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        self.0.sleep_in_cleanup(nanos)
    }

    fn outlive(&self, ender: JoinHandle<()>) {
        self.0.outlive(ender);
    }

    fn kept(&self) -> Option<&Kept> {
        self.0.kept()
    }

    fn worker(&self, started: bool) {
        self.0.worker(started);
    }

    fn waiting(&self, waiting: bool) {
        self.0.waiting(waiting);
    }

    fn waits(&self, end: Option<i64>, _cleanup: bool) -> u64 {
        self.0.waits(end, true)
    }

    fn resumes(&self, wait: u64) {
        self.0.resumes(wait);
    }
}

/// What a blocking call watches: the clock of the run and the deadline of
/// the execution that makes the call (execution.md, section 3.5).
#[derive(Clone, Copy)]
pub struct Watch<'a> {
    /// The clock of the run.
    pub clock: &'a dyn Clock,
    /// The deadline, as a value of [`Clock::elapsed`], or `None` for an
    /// execution without one.
    pub deadline: Option<i64>,
}

impl Watch<'_> {
    /// The nanoseconds until the deadline, zero once it has passed, or
    /// `None` without a deadline.
    pub fn remaining(&self) -> Option<i64> {
        self.deadline
            .map(|d| d.saturating_sub(self.clock.elapsed()).max(0))
    }

    /// Whether the deadline has passed.
    pub fn passed(&self) -> bool {
        self.remaining() == Some(0)
    }

    /// Why a call that blocks must end now: `RCL5004` when the run was
    /// canceled, `RCL5003` when the deadline has passed. A cancellation at
    /// the moment of the deadline wins, as for [`Watch::wait`].
    pub fn stop(&self) -> Option<Code> {
        if self.clock.canceled() {
            Some(Code::CANCELED)
        } else if self.passed() {
            Some(Code::TIMEOUT)
        } else {
            None
        }
    }

    /// Waits for `nanos` nanoseconds, or until the deadline or the
    /// cancellation of the run if one comes first. A cancellation at the
    /// moment of the deadline wins (conformance/README.md,
    /// "Cancellation").
    pub fn wait(&self, nanos: i64) -> Waited {
        let (span, cut) = match self.remaining() {
            Some(left) if left < nanos => (left, true),
            _ => (nanos, false),
        };
        if !self.clock.sleep(span) || (cut && self.clock.canceled()) {
            Waited::Canceled
        } else if cut {
            Waited::Deadline
        } else {
            Waited::Done
        }
    }
}

/// How a wait of [`Watch::wait`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Waited {
    /// The whole time passed.
    Done,
    /// The deadline came first.
    Deadline,
    /// The run was canceled first.
    Canceled,
}

impl std::fmt::Debug for Watch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("elapsed", &self.clock.elapsed())
            .field("deadline", &self.deadline)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait whose time is over keeps its result when its thread gets the
    /// lock only after a request.
    #[test]
    fn a_wait_that_was_over_before_the_request_keeps_its_result() {
        let clock = SystemClock::new();
        let canceler = clock.canceler();
        let mut held = canceler.lock();
        let hour = 3_600_000_000_000;
        let waiter = {
            let canceler = Arc::clone(&canceler);
            std::thread::spawn(move || canceler.wait(1, |requests| requests.cancel))
        };
        // After the end of the wait, also if its thread starts late.
        held.cancel = Some(clock.elapsed() + hour);
        drop(held);
        assert!(waiter.join().unwrap());
        // A request before the end stops a wait.
        assert!(!canceler.wait(2 * hour, |requests| requests.cancel));
    }
}

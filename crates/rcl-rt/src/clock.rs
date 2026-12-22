//! Clocks. The engine and the sinks of events take a clock as a parameter,
//! so that a test can fix the time, and a scripted clock moves only when
//! the engine waits.
//!
//! A cancellation happens at a moment of the clock of the run: a scripted
//! clock can be told the moment (conformance/README.md, "Cancellation"). A
//! wait that would pass it stops there.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A moment on the wall clock: seconds and nanoseconds since 1970 in UTC.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Timestamp {
    /// Whole seconds since 1970-01-01T00:00:00Z.
    pub secs: i64,
    /// Nanoseconds within the second, below 1,000,000,000.
    pub nanos: u32,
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
}

/// The clock of the operating system.
#[derive(Debug)]
pub struct SystemClock {
    start: Instant,
}

impl SystemClock {
    /// A clock whose `elapsed` starts at zero now.
    pub fn new() -> SystemClock {
        SystemClock {
            start: Instant::now(),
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
        i64::try_from(self.start.elapsed().as_nanos()).unwrap_or(i64::MAX)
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
        if let Ok(nanos) = u64::try_from(nanos) {
            std::thread::sleep(Duration::from_nanos(nanos));
        }
        true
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

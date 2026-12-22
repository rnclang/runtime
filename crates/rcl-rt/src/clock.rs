//! Clocks. The engine and the sinks of events take a clock as a parameter,
//! so that a test can fix the time, and a scripted clock moves only when
//! the engine waits.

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
    /// once.
    fn sleep(&self, nanos: i64);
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

    fn sleep(&self, nanos: i64) {
        if let Ok(nanos) = u64::try_from(nanos) {
            std::thread::sleep(Duration::from_nanos(nanos));
        }
    }
}

/// A clock that moves only when it is told to, or when something sleeps on
/// it: [`Clock::sleep`] moves it forward at once. Tests use it.
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicI64,
    epoch: Timestamp,
}

impl ManualClock {
    /// A clock at zero whose wall time starts at `epoch`.
    pub fn new(epoch: Timestamp) -> ManualClock {
        ManualClock {
            nanos: AtomicI64::new(0),
            epoch,
        }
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

    fn sleep(&self, nanos: i64) {
        self.advance(nanos.max(0));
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

    /// Waits for `nanos` nanoseconds, or until the deadline if it comes
    /// first. Returns false if the deadline cut the wait short.
    pub fn wait(&self, nanos: i64) -> bool {
        match self.remaining() {
            Some(left) if left < nanos => {
                self.clock.sleep(left);
                false
            }
            _ => {
                self.clock.sleep(nanos);
                true
            }
        }
    }
}

impl std::fmt::Debug for Watch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watch")
            .field("elapsed", &self.clock.elapsed())
            .field("deadline", &self.deadline)
            .finish()
    }
}

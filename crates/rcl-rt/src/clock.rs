//! Clocks. The engine and the sinks of events take a clock as a parameter,
//! so that a test can fix the time.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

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
}

/// A clock that moves only when it is told to. Tests use it.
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
}

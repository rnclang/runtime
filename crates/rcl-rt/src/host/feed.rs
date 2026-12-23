//! The standard input of a process that comes from a source (network.md,
//! section 10.4).
//!
//! A process takes the end of its input for the end of the content: a
//! database that got the first half of a dump would commit it. So the
//! thread that copies the input never closes it after a failure of the
//! source. It waits until the call that ended the process says that the
//! process is gone.

use std::io::{self, Read};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::{Failure, Progress};
use crate::diag::Code;
use crate::say;

/// How often a thread that waits for the end of its call looks at it.
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Default)]
struct State {
    failure: Option<Failure>,
    /// When the process is gone at the latest.
    over: Option<Instant>,
}

/// What the call of a process and the thread that copies its input share.
#[derive(Clone, Debug, Default)]
pub(super) struct Feed(Arc<Mutex<State>>);

impl Feed {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The failure of the source, after the process got a part of its
    /// input. The call ends the process then.
    pub(super) fn failure(&self) -> Option<Failure> {
        self.state().failure.clone()
    }

    /// Says that the process is gone after `wait` at the latest, so that
    /// its input can be closed.
    pub(super) fn over(&self, wait: Duration) {
        self.state().over.get_or_insert(Instant::now() + wait);
    }

    fn is_over(&self) -> bool {
        self.state().over.is_some_and(|at| at <= Instant::now())
    }

    /// The input that reads `from`.
    pub(super) fn input(&self, from: Box<dyn Read + Send>) -> Input {
        Input {
            from,
            feed: self.clone(),
        }
    }
}

/// A source as the input of a process.
pub(super) struct Input {
    from: Box<dyn Read + Send>,
    feed: Feed,
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let error = loop {
            match self.from.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // Nobody is left to read the rest.
                    if self.feed.is_over() {
                        return Ok(0);
                    }
                }
                Err(e) => break e,
                read => return read,
            }
        };
        let failure = Failure::from_io(error).unwrap_or_else(|e| {
            Failure::new(
                Code::FILE_ERROR,
                Progress::Unknown,
                say!("the input cannot be read: {}", e),
            )
        });
        self.feed.state().failure = Some(Failure {
            progress: Progress::Unknown,
            ..failure
        });
        while !self.feed.is_over() {
            thread::sleep(POLL);
        }
        Ok(0)
    }
}

//! The places of `sharedLimit` (execution.md, section 5.4): how many
//! executions of one step run at the same time in the whole run.
//!
//! The step is the invocation in the program. A module that several steps
//! invoke is one in the program, so its steps are the same ones for all of
//! them. A session that runs one operation at a time has a line of its
//! own with one place, as does each operation with `once: session`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::Invocation;
use super::session::{POLL, lock};
use crate::clock::Clock;
use crate::diag::Code;

/// The lines of the steps with a limit, by the address of the invocation.
#[derive(Default)]
pub(super) struct Lines(Mutex<HashMap<usize, Arc<Line>>>);

/// A line for one step or session. A thread that waits gives the clock its
/// deadline. The thread that frees a place tells the clock that the next
/// one goes on before it wakes it.
#[derive(Default)]
pub(super) struct Line {
    row: Mutex<Row>,
    next: Condvar,
}

/// An execution of the step.
struct Entry {
    number: u64,
    /// Its value of `sharedLimit`, or one for a session.
    limit: usize,
    /// The number of its wait on the clock, once it waits.
    wait: Option<u64>,
}

#[derive(Default)]
struct Row {
    taken: u64,
    running: Vec<Entry>,
    waiting: VecDeque<Entry>,
}

impl Row {
    /// Gives places to those that wait longest, as long as their own limit
    /// and those of the running executions allow it. Gives the waits that
    /// are over.
    fn admit(&mut self) -> Vec<u64> {
        let mut over = Vec::new();
        while let Some(first) = self.waiting.front() {
            let limits = self.running.iter().chain([first]).map(|e| e.limit);
            if limits.min().is_none_or(|limit| self.running.len() >= limit) {
                break;
            }
            over.extend(first.wait);
            self.running.extend(self.waiting.pop_front());
        }
        over
    }

    fn runs(&self, number: u64) -> bool {
        self.running.iter().any(|e| e.number == number)
    }
}

/// A place that an execution holds until it is dropped.
pub(super) struct Held<'a> {
    line: Arc<Line>,
    number: u64,
    clock: &'a dyn Clock,
}

impl Lines {
    /// Waits for a place for an execution of `inv` with the value `limit`,
    /// while `stop` gives no code, and otherwise gives that code. `end` is the
    /// moment at which `stop` gives one at the latest. `queued` is called if
    /// the execution has to wait.
    pub fn hold<'a>(
        &self,
        inv: &Invocation,
        limit: usize,
        wait: (&'a dyn Clock, Option<i64>, bool),
        queued: impl Fn(),
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Held<'a>, Code> {
        let key = std::ptr::from_ref(inv) as usize;
        let line = Arc::clone(lock(&self.0).entry(key).or_default());
        line.hold(limit, wait, Some(&queued), stop)
    }
}

impl Line {
    /// Waits for the only place on a session's line. Only a step with
    /// `sharedLimit` reports a `queued` event.
    pub(super) fn turn<'a>(
        self: Arc<Self>,
        wait: (&'a dyn Clock, Option<i64>, bool),
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Held<'a>, Code> {
        self.hold(1, wait, None, stop)
    }

    fn hold<'a>(
        self: Arc<Self>,
        limit: usize,
        (clock, end, cleanup): (&'a dyn Clock, Option<i64>, bool),
        queued: Option<&dyn Fn()>,
        stop: &dyn Fn() -> Option<Code>,
    ) -> Result<Held<'a>, Code> {
        let mut row = lock(&self.row);
        let number = row.taken;
        row.taken += 1;
        row.waiting.push_back(Entry {
            number,
            limit,
            wait: None,
        });
        // Nobody before it can start now, because each did when it came.
        row.admit();
        let held = |line| Held {
            line,
            number,
            clock,
        };
        if row.runs(number) {
            drop(row);
            return Ok(held(self));
        }
        if let Some(queued) = queued {
            // The clock does not move before the event is reported.
            drop(row);
            queued();
            row = lock(&self.row);
        }
        loop {
            if row.runs(number) {
                drop(row);
                let held = held(self);
                // The limits can have passed in the meantime.
                return stop().map_or(Ok(held), Err);
            }
            if let Some(code) = stop() {
                let at = row.waiting.iter().position(|e| e.number == number);
                let entry = at.and_then(|at| row.waiting.remove(at));
                if let Some(wait) = entry.and_then(|e| e.wait) {
                    clock.resumes(wait);
                }
                // The one behind it can have a higher limit.
                self.start(&mut row, clock);
                return Err(code);
            }
            if let Some(entry) = row.waiting.iter_mut().find(|e| e.number == number)
                && entry.wait.is_none()
            {
                entry.wait = Some(clock.waits(end, cleanup));
                // The clock can have moved to the end of the wait.
                continue;
            }
            row = self
                .next
                .wait_timeout(row, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn start(&self, row: &mut Row, clock: &dyn Clock) {
        for wait in row.admit() {
            clock.resumes(wait);
        }
        self.next.notify_all();
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut row = lock(&self.line.row);
        row.running.retain(|e| e.number != self.number);
        self.line.start(&mut row, self.clock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number of executions that run after each of the limits joined.
    fn runs(limits: &[usize]) -> (Row, Vec<usize>) {
        let mut row = Row::default();
        let count = limits.iter().zip(0..).map(|(&limit, number)| {
            row.waiting.push_back(Entry {
                number,
                limit,
                wait: Some(number),
            });
            row.admit();
            row.running.len()
        });
        let count = count.collect();
        (row, count)
    }

    #[test]
    fn the_smallest_limit_of_the_running_executions_wins() {
        assert_eq!(runs(&[2, 2, 2]).1, [1, 2, 2]);
        // The second one waits for the first, and the third for the second.
        assert_eq!(runs(&[1, 3, 3]).1, [1, 1, 1]);
        assert_eq!(runs(&[3, 1, 3]).1, [1, 1, 1]);
    }

    #[test]
    fn the_execution_that_waits_longest_starts_first() {
        let (mut row, _) = runs(&[3, 1, 3, 3]);
        row.running.clear();
        assert_eq!(row.admit(), [1]);
        assert!(row.runs(1));
        row.running.clear();
        assert_eq!(row.admit(), [2, 3]);
        assert!(row.runs(2) && row.runs(3));
    }
}

//! The clock of a case, which only the harness moves
//! (conformance/README.md, "The clock" and "Cancellation").
//!
//! The rule: the program sends `sleep` when nothing in the run can go on
//! until the clock moves. The clock counts the threads of the run that can
//! go on. The thread of the run counts from the start; the engine tells the
//! clock when a worker starts and ends and when a thread waits for its
//! workers (design/runtime.md, section 13.7). A thread that sleeps does not
//! count. When the count reaches zero, the thread that saw it asks the
//! harness to move the clock to the earliest end of a sleep, wakes every
//! sleep that ends then, and counts those threads again before any of them
//! runs. So steps that run at the same time share one `sleep`.
//!
//! A thread waiting for a place under `sharedLimit`, an exclusive
//! session or an operation with `once: session` gives the clock its
//! deadline. The clock stops there even if the holder needs more time.
//! A wait without a deadline cannot move the clock on its own.
//!
//! The thread that moves the clock keeps its lock while it waits for the
//! answer. No thread of the run can go on then, and a thread that holds
//! the lock of the channel is one that can go on, so the two locks are
//! always taken in this order.
//!
//! An answer with `canceled` cancels the run at its moment. A sleep that
//! ends then keeps its result; every other one ends with false, except a
//! sleep of the cleanup, which goes on with the same clock. A broken
//! channel aborts the run: every sleep ends at once with false.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use super::channel::{self, Channel, Request};
use crate::clock::{Cancellation, Timestamp};
use crate::value::Value;
use crate::value::json::Json;

/// The clock of a case (implements [`crate::clock::Clock`]).
#[derive(Debug)]
pub struct Clock {
    channel: Arc<Channel>,
    /// The wall time at the start, for the field `time` of events.
    epoch: Timestamp,
    state: Mutex<State>,
    moved: Condvar,
}

#[derive(Debug)]
struct State {
    /// The time on the clock of the case.
    now: i64,
    /// The threads of the run that can go on.
    running: usize,
    /// The sleeps that have not left yet.
    sleepers: Vec<Sleeper>,
    /// The number of the next sleep.
    next: u64,
    /// The moment of the cancellation.
    cancel: Option<i64>,
    /// The channel broke while the clock was to move.
    broken: bool,
}

#[derive(Debug)]
struct Sleeper {
    id: u64,
    /// The end of the sleep, or the deadline of a wait for another thread.
    end: Option<i64>,
    /// A sleep of the cleanup, which the cancellation does not end.
    cleanup: bool,
    /// The result, once the sleep is over.
    done: Option<bool>,
}

impl Clock {
    pub(crate) fn new(channel: Arc<Channel>) -> Clock {
        let epoch = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => Timestamp {
                secs: i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                nanos: d.subsec_nanos(),
            },
            Err(_) => Timestamp::default(),
        };
        Clock {
            channel,
            epoch,
            state: Mutex::new(State {
                now: 0,
                running: 1,
                sleepers: Vec::new(),
                next: 0,
                cancel: None,
                broken: false,
            }),
            moved: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn broken(&self, state: &State) -> bool {
        state.broken || self.channel.broken()
    }

    /// Sleeps for `nanos` on the clock of the case. A sleep of the cleanup
    /// ignores the cancellation.
    fn wait(&self, nanos: i64, cleanup: bool) -> bool {
        if nanos <= 0 {
            return true;
        }
        let mut state = self.lock();
        if self.broken(&state) || (!cleanup && state.cancel.is_some()) {
            return false;
        }
        let id = state.next;
        state.next += 1;
        let end = state.now.saturating_add(nanos);
        state.sleepers.push(Sleeper {
            id,
            end: Some(end),
            cleanup,
            done: None,
        });
        state.running = state.running.saturating_sub(1);
        self.settle(&mut state);
        loop {
            let at = state
                .sleepers
                .iter()
                .position(|s| s.id == id)
                .expect("a sleep stays in the list until it leaves");
            if let Some(result) = state.sleepers[at].done {
                state.sleepers.remove(at);
                return result;
            }
            state = self
                .moved
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Moves the clock while no thread of the run can go on and a sleep is
    /// not over.
    fn settle(&self, state: &mut State) {
        while state.running == 0 {
            if self.broken(state) {
                self.abort(state);
                return;
            }
            let Some(end) = state
                .sleepers
                .iter()
                .filter(|s| s.done.is_none())
                // A wait without a deadline does not move the clock.
                .filter_map(|s| s.end)
                .min()
            else {
                return;
            };
            let before = state.now;
            let request = Request::new("sleep").value("duration", &Value::duration(end - before));
            let moved = self.channel.request(request).and_then(|answer| {
                let clock = channel::duration(answer.get("clock")?)?;
                let canceled = match answer.get("canceled") {
                    None => false,
                    Some(Json::Bool(b)) => *b,
                    Some(_) => return None,
                };
                // The clock never goes back, and only a cancellation stops
                // it before the end of the sleep.
                (clock > before || (canceled && clock == before)).then_some((clock, canceled))
            });
            let Some((clock, canceled)) = moved else {
                self.channel.break_off();
                self.abort(state);
                return;
            };
            state.now = clock;
            if canceled && state.cancel.is_none() {
                state.cancel = Some(clock);
            }
            let (now, cancel) = (state.now, state.cancel);
            let mut woken = 0;
            for s in state.sleepers.iter_mut().filter(|s| s.done.is_none()) {
                if s.end.is_some_and(|end| end <= now) {
                    s.done = Some(true);
                } else if cancel.is_some() && !s.cleanup {
                    s.done = Some(false);
                } else {
                    continue;
                }
                woken += 1;
            }
            state.running += woken;
            self.moved.notify_all();
        }
    }

    /// Ends every sleep at once with false: the clock cannot move.
    fn abort(&self, state: &mut State) {
        state.broken = true;
        let mut woken = 0;
        for s in state.sleepers.iter_mut().filter(|s| s.done.is_none()) {
            s.done = Some(false);
            woken += 1;
        }
        state.running += woken;
        self.moved.notify_all();
    }
}

impl crate::clock::Clock for Clock {
    fn elapsed(&self) -> i64 {
        self.lock().now
    }

    fn now(&self) -> Timestamp {
        let total = i128::from(self.epoch.nanos) + i128::from(self.elapsed());
        let secs = self.epoch.secs + i64::try_from(total.div_euclid(1_000_000_000)).unwrap_or(0);
        let nanos = u32::try_from(total.rem_euclid(1_000_000_000)).unwrap_or(0);
        Timestamp { secs, nanos }
    }

    fn sleep(&self, nanos: i64) -> bool {
        self.wait(nanos, false)
    }

    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        self.wait(nanos, true)
    }

    fn canceled(&self) -> bool {
        self.cancellation() != Cancellation::Running
    }

    /// The run is canceled at the moment of the answer with `canceled`, and
    /// aborted when the channel is broken.
    fn cancellation(&self) -> Cancellation {
        let state = self.lock();
        if self.broken(&state) {
            Cancellation::Aborted(state.cancel.unwrap_or(state.now))
        } else {
            match state.cancel {
                Some(at) => Cancellation::Canceled(at),
                None => Cancellation::Running,
            }
        }
    }

    fn worker(&self, started: bool) {
        let mut state = self.lock();
        if started {
            state.running += 1;
        } else {
            state.running = state.running.saturating_sub(1);
            self.settle(&mut state);
        }
    }

    fn waiting(&self, waiting: bool) {
        let mut state = self.lock();
        if waiting {
            state.running = state.running.saturating_sub(1);
            self.settle(&mut state);
        } else {
            state.running += 1;
        }
    }

    fn waits(&self, end: Option<i64>, cleanup: bool) -> u64 {
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        // A wait whose deadline has passed does not begin.
        let over = end.is_some_and(|end| end <= state.now);
        state.sleepers.push(Sleeper {
            id,
            end,
            cleanup,
            done: over.then_some(true),
        });
        if !over {
            state.running = state.running.saturating_sub(1);
            self.settle(&mut state);
        }
        id
    }

    fn resumes(&self, wait: u64) {
        let mut state = self.lock();
        let Some(at) = state.sleepers.iter().position(|s| s.id == wait) else {
            return;
        };
        // The clock counted a thread whose wait ended with a deadline or with
        // the cancellation.
        if state.sleepers.remove(at).done.is_none() {
            state.running += 1;
        }
    }
}

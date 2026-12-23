//! A line from one thread to another, for two threads that answer each
//! other within microseconds ([`helper`](super::helper)).
//!
//! To wake a thread takes longer than most calls on files do. So the end
//! that waits looks for something first, for a moment, and only then it
//! sleeps. It keeps the processor while it looks: on a busy machine, one
//! that gives it away waits for its next turn. A channel of the standard
//! library sleeps at once. It also brings the code of three kinds of
//! channels into the program for each type that it carries.

use std::collections::VecDeque;
use std::hint;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long an end looks before it sleeps: longer than a call on a file
/// that is in memory, and short next to one that waits for a disk.
const LOOK: Duration = Duration::from_micros(20);

/// Things on their way from one thread to another, in their order.
#[derive(Debug)]
pub(super) struct Line<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
    /// Whether [`Line::take`] would not wait. It is written under the lock,
    /// so it is late at most, and to read it needs no lock.
    ready: AtomicBool,
}

#[derive(Debug)]
struct State<T> {
    things: VecDeque<T>,
    /// Whether an end is gone.
    over: bool,
    sleepers: usize,
}

/// Why nothing was taken.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Missed {
    /// Nothing came in time.
    Late,
    /// Nothing comes any more.
    Over,
}

impl<T> Line<T> {
    pub(super) fn new() -> Line<T> {
        Line {
            state: Mutex::new(State {
                things: VecDeque::new(),
                over: false,
                sleepers: 0,
            }),
            changed: Condvar::new(),
            ready: AtomicBool::new(false),
        }
    }

    /// Puts something on the line, once less than `room` things are on it.
    /// Says whether the other end is still there.
    pub(super) fn put(&self, thing: T, room: usize) -> bool {
        let mut state = self.lock();
        while state.things.len() >= room && !state.over {
            state = self.sleep(state, None);
        }
        if state.over {
            return false;
        }
        state.things.push_back(thing);
        self.tell(&state);
        true
    }

    /// Takes the next thing, and waits for it, at most `limit`.
    pub(super) fn take(&self, limit: Option<Duration>) -> Result<T, Missed> {
        let since = Instant::now();
        let look = limit.map_or(LOOK, |limit| limit.min(LOOK));
        while !self.ready.load(Ordering::Acquire) && since.elapsed() < look {
            hint::spin_loop();
        }
        let mut state = self.lock();
        loop {
            if let Some(thing) = state.things.pop_front() {
                self.tell(&state);
                return Ok(thing);
            }
            if state.over {
                return Err(Missed::Over);
            }
            let left = limit.map(|limit| limit.saturating_sub(since.elapsed()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(Missed::Late);
            }
            state = self.sleep(state, left);
        }
    }

    /// Ends the line: nothing more is put on it. What is on it can still be
    /// taken.
    pub(super) fn end(&self) {
        let mut state = self.lock();
        state.over = true;
        self.tell(&state);
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sleep<'s>(
        &self,
        mut state: MutexGuard<'s, State<T>>,
        limit: Option<Duration>,
    ) -> MutexGuard<'s, State<T>> {
        state.sleepers += 1;
        let mut state = match limit {
            None => self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
            Some(limit) => {
                self.changed
                    .wait_timeout(state, limit)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
        state.sleepers -= 1;
        state
    }

    /// Lets the other end see `state`.
    fn tell(&self, state: &State<T>) {
        let ready = state.over || !state.things.is_empty();
        self.ready.store(ready, Ordering::Release);
        // A call that wakes nobody is a call of the system too.
        if state.sleepers > 0 {
            self.changed.notify_all();
        }
    }
}

/// The end that sends. The line is over when it goes away.
#[derive(Debug)]
pub(super) struct Sender<T>(Arc<Line<T>>);

/// The end that receives. The line is over when it goes away.
#[derive(Debug)]
pub(super) struct Receiver<T>(Arc<Line<T>>);

/// The two ends of a new line.
pub(super) fn line<T>() -> (Sender<T>, Receiver<T>) {
    let line = Arc::new(Line::new());
    (Sender(Arc::clone(&line)), Receiver(line))
}

impl<T> Sender<T> {
    /// Sends something. Says whether the other end is still there.
    pub(super) fn send(&self, thing: T) -> bool {
        self.0.put(thing, usize::MAX)
    }

    /// As [`Sender::send`], after the other end took what was sent before.
    pub(super) fn send_next(&self, thing: T) -> bool {
        self.0.put(thing, 1)
    }
}

impl<T> Receiver<T> {
    /// What the other end sent, or `None` if it is gone.
    pub(super) fn receive(&self) -> Option<T> {
        self.0.take(None).ok()
    }

    /// As [`Receiver::receive`], and waits at most `limit`.
    pub(super) fn receive_in(&self, limit: Duration) -> Result<T, Missed> {
        self.0.take(Some(limit))
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.0.end();
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        self.0.end();
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use super::*;

    #[test]
    fn a_line_keeps_the_order_and_ends_with_either_end() {
        let (sender, receiver) = line();
        assert!(sender.send(1) && sender.send(2));
        assert_eq!(receiver.receive(), Some(1));
        drop(sender);
        assert_eq!(receiver.receive(), Some(2), "sent before the end");
        assert_eq!(receiver.receive(), None);
        assert_eq!(receiver.receive_in(LOOK), Err(Missed::Over));

        let (sender, receiver) = line();
        assert_eq!(receiver.receive_in(Duration::ZERO), Err(Missed::Late));
        assert_eq!(
            receiver.receive_in(Duration::from_millis(1)),
            Err(Missed::Late)
        );
        drop(receiver);
        assert!(!sender.send(1));
        assert!(!sender.send_next(1));
    }

    /// Both ends sleep and wake each other: the pauses are longer than
    /// [`LOOK`] at one end or at the other.
    #[test]
    fn each_end_waits_for_the_other() {
        for (sends, receives) in [(0, 0), (1, 0), (0, 1)] {
            let (sender, receiver) = line();
            let pause = |ms| thread::sleep(Duration::from_millis(ms));
            thread::scope(|scope| {
                scope.spawn(move || {
                    for n in 0..100 {
                        pause(sends);
                        assert!(sender.send_next(n));
                    }
                });
                for n in 0..100 {
                    pause(receives);
                    assert!(receiver.0.lock().things.len() <= 1);
                    assert_eq!(receiver.receive(), Some(n), "{sends} {receives}");
                }
                assert_eq!(receiver.receive(), None);
            });
        }
    }

    /// The end of a line wakes who sleeps, also one that waits for room.
    #[test]
    fn an_end_that_goes_away_wakes_the_other() {
        let later = || thread::sleep(Duration::from_millis(20));
        let (sender, receiver) = line::<u8>();
        thread::scope(|scope| {
            scope.spawn(move || {
                later();
                drop(sender);
            });
            assert_eq!(receiver.receive(), None);
        });
        let (sender, receiver) = line();
        thread::scope(|scope| {
            scope.spawn(move || {
                later();
                drop(receiver);
            });
            assert!(sender.send_next(1));
            assert!(!sender.send_next(2));
        });
    }
}

//! The handlers that a failed try of a sequence leaves for the next one
//! (language.md, section 27.7).
//!
//! A group, a module invocation and an operation that is a module can have
//! several tries. A try that finds the work of the one before done notifies
//! nothing, so a handler that did not run, or that failed, counts as notified
//! when its scope starts again. The scope is found by its place: the steps
//! around it, with their iterations.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::Handler;
use super::control::Control;
use crate::diag::Pos;
use crate::event::{Around, Position};
use crate::value::Value;

/// The place of a scope: the heads of the steps around it, each with its
/// index and its key in a collection.
pub(super) type Place = Arc<[(Position, Option<usize>, Option<Key>)]>;

/// The key of an iteration over a map, as it is. It can be secret, so nothing
/// shows it.
#[derive(Clone, PartialEq)]
pub(super) struct Key(pub Value);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key")
    }
}

/// A handler that a try left.
#[derive(Debug)]
pub(super) struct Waiting {
    place: Place,
    handler: Pos,
    /// It ran in the last try, and failed.
    ran: bool,
    /// What the event `handler` says about it.
    pub at: Position,
    pub path: Arc<[Around]>,
    pub name: String,
    pub machine: String,
}

impl Waiting {
    /// The handler `handler` of the scope with the control `kept`.
    pub fn new(
        handler: &Handler,
        at: Position,
        kept: &Control,
        machine: String,
        ran: bool,
    ) -> Waiting {
        Waiting {
            place: kept.known_place(),
            handler: handler.pos,
            ran,
            at,
            path: kept.path().into(),
            name: handler.name.clone(),
            machine,
        }
    }

    fn same(&self, other: &Waiting) -> bool {
        self.handler == other.handler && self.place == other.place
    }
}

/// The tries of one execution of a sequence. Steps on several threads can
/// leave handlers, so the lists have a lock.
#[derive(Debug, Default)]
pub(super) struct Tries {
    /// The tries around these ones.
    outer: Option<Arc<Tries>>,
    lists: Mutex<Lists>,
}

#[derive(Debug, Default)]
struct Lists {
    /// Those of the tries before, whose scope did not start again yet.
    waiting: Vec<Waiting>,
    /// Those of the try that runs.
    now: Vec<Waiting>,
    /// Those that ran and succeeded because of the option `--run-handlers`,
    /// which counts once for all tries.
    done: Vec<(Place, Pos)>,
}

impl Tries {
    /// The tries of a step inside the tries `outer`.
    pub fn new(outer: Option<&Arc<Tries>>) -> Arc<Tries> {
        Arc::new(Tries {
            outer: outer.cloned(),
            lists: Mutex::default(),
        })
    }

    fn lists(&self) -> MutexGuard<'_, Lists> {
        self.lists.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps a handler of the try that runs.
    pub fn leave(&self, left: Waiting) {
        let mut lists = self.lists();
        if !lists.now.iter().any(|other| other.same(&left)) {
            lists.now.push(left);
        }
    }

    /// Notes that the handler of the scope at `place` ran, for these tries and
    /// those around.
    pub fn ran(&self, place: &Place, handler: Pos) {
        self.lists().done.push((Arc::clone(place), handler));
        if let Some(outer) = &self.outer {
            outer.ran(place, handler);
        }
    }

    /// Whether it did, in these tries or in those around.
    pub fn has_run(&self, place: &Place, handler: Pos) -> bool {
        let here = |(at, pos): &(Place, Pos)| *pos == handler && at == place;
        self.lists().done.iter().any(here)
            || self
                .outer
                .as_ref()
                .is_some_and(|o| o.has_run(place, handler))
    }

    /// Another try follows.
    pub fn next(&self) {
        let mut lists = self.lists();
        let now = std::mem::take(&mut lists.now);
        lists.waiting.extend(now);
    }

    /// The indexes of those of `handlers`, the handlers of the scope at
    /// `place`, which starts, that wait for it. They wait no longer.
    pub fn take(&self, place: &Place, handlers: &[Handler]) -> Vec<usize> {
        let mut found = match &self.outer {
            Some(outer) => outer.take(place, handlers),
            None => Vec::new(),
        };
        self.lists().waiting.retain(|left| {
            let of = |handler: &Handler| handler.pos == left.handler;
            match handlers.iter().position(of) {
                Some(index) if left.place == *place => {
                    found.push(index);
                    false
                }
                _ => true,
            }
        });
        found
    }

    /// No other try follows: the handlers that are left. One that ran in the
    /// last try and failed is no pending one, but the tries around need it.
    pub fn end(&self, around: bool) -> Vec<Waiting> {
        let mut lists = self.lists();
        let mut left = std::mem::take(&mut lists.waiting);
        for one in &mut left {
            one.ran = false;
        }
        left.append(&mut lists.now);
        left.retain(|one| around || !one.ran);
        left
    }
}

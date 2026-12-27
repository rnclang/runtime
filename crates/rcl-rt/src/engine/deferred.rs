//! Handlers that the scope around a module invocation or a group runs: the
//! property `deferHandlers` (language.md, section 27.8).
//!
//! The frame of a sequence lives as long as the call that runs the sequence.
//! So a sequence with the property keeps a copy of what its handlers need
//! when it ends: the values of its frames, its sessions, its target and
//! its path. The scope that runs a handler makes the frames and the scopes
//! again from that copy, inside its own ones.

use std::sync::{Arc, Mutex, PoisonError};

use super::control::Control;
use super::frame::Frame;
use super::run::{Engine, Scope, SeqEnd};
use super::session::{Session, Which};
use super::{Handler, Level, Sequence};
use crate::event::Position;

/// A sequence with the sessions of its rows.
#[derive(Clone)]
pub(super) struct Table {
    pub seq: Arc<Sequence>,
    pub sessions: Vec<Arc<Session>>,
}

/// The scope of a sequence that ended.
pub(super) struct Ended {
    pub table: Table,
    /// The number of cases of `match` steps between the sequence and the
    /// scope around.
    pub cases: usize,
    /// The frame of the sequence, and before it the frames between it and
    /// the one of the scope around: that of the step, and those of the cases.
    pub frames: Vec<Frame<'static>>,
    /// The sequence is that of a module, so no frame is around it.
    pub module: bool,
    /// Its handlers that were notified so far, or that may run.
    pub notified: Mutex<Vec<usize>>,
    pub possible: Mutex<Vec<usize>>,
    /// The control of its steps: their path and their target.
    pub control: Control,
    /// What the property `sensitive` made of its steps.
    pub around: Level,
}

impl Ended {
    /// The handlers of the sequence.
    pub fn handlers(&self) -> &[Handler] {
        &self.table.seq.handlers
    }
}

/// A handler of a scope that ended.
#[derive(Clone)]
pub(super) struct Deferred {
    /// The scope of the handler, and the ended scopes around it.
    pub scopes: Vec<Arc<Ended>>,
    /// The index of the handler in its sequence.
    pub index: usize,
    /// The invocations of the modules that the handler left.
    pub frames: Vec<Position>,
}

impl Deferred {
    pub fn handler(&self) -> &Handler {
        &self.scopes[0].handlers()[self.index]
    }

    pub fn control(&self) -> &Control {
        &self.scopes[0].control
    }

    /// Whether no frame is around the scopes: the outermost one is that of a
    /// module.
    pub fn rooted(&self) -> bool {
        self.scopes.last().is_some_and(|scope| scope.module)
    }

    /// Whether the scope that gives it now is the one that declares it.
    pub fn own(&self) -> bool {
        self.scopes.len() == 1 && self.frames.is_empty()
    }

    /// Whether both are the same handler of the same execution of its scope.
    pub fn same(&self, other: &Deferred) -> bool {
        self.index == other.index && Arc::ptr_eq(&self.scopes[0], &other.scopes[0])
    }
}

/// What a sequence with the property gives to the scope around it.
#[derive(Default)]
pub(super) struct Given {
    /// The handlers that were notified, in their order.
    pub notified: Vec<Deferred>,
    /// Those that may run in a dry run.
    pub possible: Vec<Deferred>,
    /// The scopes that the handlers passed. A handler can use their sessions,
    /// also one of a module that got a session from its caller, so the scope
    /// that runs the handlers closes them.
    pub held: Vec<Table>,
}

impl Given {
    pub fn is_empty(&self) -> bool {
        self.notified.is_empty() && self.possible.is_empty()
    }

    /// Adds what a later step gives.
    pub fn merge(&mut self, other: Given) {
        self.notified.extend(other.notified);
        self.possible.extend(other.possible);
        self.held.extend(other.held);
    }

    /// Adds the invocation at `position` of the module that they leave.
    pub fn leave(&mut self, position: &Position) {
        for handler in self.notified.iter_mut().chain(&mut self.possible) {
            handler.frames.push(position.clone());
        }
    }
}

impl Engine<'_, '_> {
    /// Runs a handler of a scope that ended, inside the scope `outer` with the
    /// frame `frame`. Gives the end of its steps, and the handlers that it
    /// notified in the scopes that ended.
    pub(super) fn deferred(
        &mut self,
        deferred: &Deferred,
        frame: &Frame<'_>,
        outer: &Scope<'_>,
        control: &Control,
    ) -> (SeqEnd, Given) {
        let around = std::mem::replace(&mut self.around, deferred.scopes[0].around);
        let mut given = Given::default();
        let place = (!deferred.rooted()).then_some((frame, outer));
        let end = self.again(deferred, &deferred.scopes, place, control, &mut given);
        self.around = around;
        (end, given)
    }

    /// Makes the scopes `ended` again inside `place`, the last one first, and
    /// runs the handler in the innermost one.
    fn again(
        &mut self,
        deferred: &Deferred,
        ended: &[Arc<Ended>],
        place: Option<(&Frame<'_>, &Scope<'_>)>,
        control: &Control,
        given: &mut Given,
    ) -> SeqEnd {
        let Some((last, inner)) = ended.split_last() else {
            let (frame, outer) = place.expect("a handler belongs to a scope");
            let seq = &deferred.handler().seq;
            let mut frame = Frame::child(frame, seq.slots);
            return self.sequence(seq, &mut frame, Some(outer), control);
        };
        let (frame, outer) = place.unzip();
        in_frames(&last.frames, frame, |frame| {
            in_cases(last.cases, outer, |outer| {
                let scope = Scope::again(last, outer, frame.depth());
                let end = self.again(deferred, inner, Some((frame, &scope)), control, given);
                // What the handler notified here joins the list of the scope
                // that runs it.
                let of = |index| Deferred {
                    scopes: deferred.scopes[inner.len()..].to_vec(),
                    index,
                    frames: deferred.frames.clone(),
                };
                given.notified.extend(scope.own(false).into_iter().map(of));
                given.possible.extend(scope.own(true).into_iter().map(of));
                end
            })
        })
    }

    /// Closes the sessions of the scopes that the handlers passed, the last
    /// scope first.
    pub(super) fn close_held(&self, held: &[Table]) {
        for table in held.iter().rev() {
            self.close_sessions(&table.seq.sessions, &table.sessions, Which::All);
        }
    }
}

/// Calls `run` with the last of `frames`, each inside the one before it, and
/// the first one inside `around`.
fn in_frames<R>(
    frames: &[Frame<'static>],
    around: Option<&Frame<'_>>,
    run: impl FnOnce(&Frame<'_>) -> R,
) -> R {
    let (first, rest) = frames.split_first().expect("a scope has a frame");
    let frame = first.inside(around);
    if rest.is_empty() {
        run(&frame)
    } else {
        in_frames(rest, Some(&frame), run)
    }
}

/// Calls `run` with the scope of the innermost of `count` cases inside
/// `outer`.
fn in_cases<R>(
    count: usize,
    outer: Option<&Scope<'_>>,
    run: impl FnOnce(Option<&Scope<'_>>) -> R,
) -> R {
    match outer.filter(|_| count > 0) {
        Some(scope) => in_cases(count - 1, Some(&scope.case()), run),
        None => run(outer),
    }
}

/// Adds `index` to `list`, unless it is there. Gives whether it was added.
pub(super) fn add_once(list: &Mutex<Vec<usize>>, index: usize) -> bool {
    let mut list = list.lock().unwrap_or_else(PoisonError::into_inner);
    let new = !list.contains(&index);
    if new {
        list.push(index);
    }
    new
}

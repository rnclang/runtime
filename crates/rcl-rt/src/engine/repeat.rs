//! Repetition and steps at the same time (execution.md, sections 5 and
//! 6.1; design/runtime.md, section 13.7).
//!
//! A repeated step evaluates its collection and its limits with a frame of
//! the step, then performs one execution for every element with a frame of
//! its own. With `concurrency` above 1, the iterations, or the steps of a
//! batch of a group, run on worker threads of a scope. A worker has an
//! engine and a context of its own, makes the frames of its own work and
//! writes to no frame that it did not make. The thread that started the
//! workers collects their results in the order of the source.

use std::sync::{Mutex, PoisonError};

use crate::clock::Clock;
use crate::diag::{Code, Pos};
use crate::engine::control::Control;
use crate::engine::exec::shape;
use crate::engine::op::{self, Progress};
use crate::engine::run::{Change, Engine, Fault, Refused, Scope, Tally};
use crate::engine::{
    ELEMENT_SLOT, Expr, FIRST_SLOT, Frame, Invocation, STEP_SLOTS, Step, repeated_result,
};
use crate::message::public;
use crate::say;
use crate::value::{Kind, Value};

/// The limits of a repetition or of the steps of a group: how many run at
/// the same time, and after how many failures no further one starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub concurrency: usize,
    pub max_failures: usize,
}

impl Limits {
    /// One at a time, and the first failure ends the work.
    pub const ONE: Limits = Limits {
        concurrency: 1,
        max_failures: 1,
    };
}

/// The place of an iteration in its collection, for its events: its index,
/// and its key if the collection is a map.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Place<'a> {
    pub index: Option<usize>,
    pub key: Option<&'a Value>,
    /// The same key as it is, for the tries around.
    pub own_key: Option<&'a Value>,
    /// The value of `sharedLimit`, which all iterations have.
    pub shared: Option<usize>,
}

/// An element of a collection: the values of the two names of `each`, and
/// the key of a map as the events show it.
struct Element {
    first: Value,
    value: Value,
    key: Option<Value>,
}

/// What one execution gave: its result, its end, and what it did for the
/// result of the sequence around it.
pub(super) struct Done {
    pub result: Value,
    pub end: Result<(), Fault>,
    pub tally: Tally,
    /// A failure that was tolerated and that counts for the limit, as in
    /// [`Tally::tolerated`].
    pub tolerated: Option<(Fault, bool)>,
}

impl Done {
    /// The failure that counts for the limit.
    fn failure(&self) -> Option<&Fault> {
        let tolerated = self.tolerated.as_ref().map(|(fault, _)| fault);
        self.end.as_ref().err().or(tolerated)
    }
}

/// Counts the end of a piece of work whose failure is `fault`. After a
/// request for a restart no further piece starts, whatever the limit is
/// (execution.md, section 8.1).
fn count_failure(failures: &mut usize, fault: &Fault) {
    *failures = match fault.asks_restart() {
        true => usize::MAX,
        false => failures.saturating_add(1),
    };
}

/// The failure that ends the work: the first of `faults` in their order,
/// then the stop. A request for a restart comes after every other failure.
fn ending<'a>(
    faults: impl Iterator<Item = &'a Fault>,
    stop: Option<&'a Fault>,
) -> Option<&'a Fault> {
    let mut restart = None;
    for fault in faults.chain(stop) {
        if !fault.asks_restart() {
            return Some(fault);
        }
        restart = restart.or(Some(fault));
    }
    restart
}

/// The state of the work that workers share: the next one to start, the
/// failures so far, and the stop that ended the work.
struct Queue {
    next: usize,
    failures: usize,
    stop: Option<Fault>,
}

impl Engine<'_, '_> {
    /// Evaluates `concurrency` and `maxFailures` of a step with the frame
    /// of the step. A value below 1 is `RCL4005` at the value. `None` if a
    /// limit is unknown in a dry run.
    pub(super) fn limits(
        &mut self,
        inv: &Invocation,
        step: &Frame<'_>,
    ) -> Result<Option<Limits>, Fault> {
        let mut limits = Limits::ONE;
        for (expr, name, place) in [
            (&inv.concurrency, "concurrency", &mut limits.concurrency),
            (&inv.max_failures, "maxFailures", &mut limits.max_failures),
        ] {
            let Some(expr) = expr else { continue };
            let Some(n) = self.positive(expr, name, step)? else {
                return Ok(None);
            };
            *place = n;
        }
        Ok(Some(limits))
    }

    pub(super) fn positive(
        &mut self,
        expr: &Expr,
        name: &str,
        step: &Frame<'_>,
    ) -> Result<Option<usize>, Fault> {
        let value = self
            .eval(expr, step)
            .map_err(|e| self.fault(e, Progress::NotStarted))?;
        if value.kind() == Kind::Unknown {
            return Ok(None);
        }
        let n = value.as_int().expect("a limit is an int");
        let n = usize::try_from(n).ok().filter(|&n| n >= 1).ok_or_else(|| {
            self.fault(
                Refused {
                    code: Code::INVALID_ARGUMENT,
                    pos: expr.pos,
                    message: say!("{} must be at least 1, not {}", public(name), n)
                        .shown(self.level(expr.level)),
                },
                Progress::NotStarted,
            )
        })?;
        Ok(Some(n))
    }

    /// The elements of the collection of `each`: a list in its order, a map
    /// in ascending order of its keys. The checker gives the collection one
    /// of these types (`RCL2301`). `None` for a collection that is unknown
    /// in a dry run.
    fn elements(&mut self, each: &Expr, step: &Frame<'_>) -> Result<Option<Vec<Element>>, Fault> {
        let value = self
            .eval(each, step)
            .map_err(|e| self.fault(e, Progress::NotStarted))?;
        Ok(Some(match value.kind() {
            Kind::Unknown => return Ok(None),
            Kind::List => value
                .as_list()
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(i, v)| Element {
                    first: Value::int(i64::try_from(i).unwrap_or(i64::MAX)),
                    value: v.clone(),
                    key: None,
                })
                .collect(),
            Kind::Map => value
                .as_map()
                .map(|m| m.entries())
                .unwrap_or_default()
                .iter()
                .map(|(k, v)| Element {
                    first: k.clone(),
                    value: v.clone(),
                    // The names of `each` have the level of the collection
                    // (secrets.md, section 2).
                    key: Some(if each.level.is_public() && !self.hidden() {
                        k.clone()
                    } else {
                        Value::NOT_KEPT
                    }),
                })
                .collect(),
            kind => panic!("the collection of each is a list or a map, not {kind:?}"),
        }))
    }

    /// A repeated step (execution.md, section 5): the collection and the
    /// limits, the iterations, and the result of the layout `repeated`.
    pub(super) fn repeat(
        &mut self,
        inv: &Invocation,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        let started = self.now();
        let each = inv.each.as_ref().expect("a repeated step has each");
        let step = Frame::child(frame, STEP_SLOTS);
        let prepared = self.within(inv, |engine| match engine.elements(each, &step)? {
            None => Ok(None),
            Some(elements) => {
                let Some(limits) = engine.limits(inv, &step)? else {
                    return Ok(None);
                };
                let shared = match &inv.shared_limit {
                    None => None,
                    Some(expr) => match engine.positive(expr, "sharedLimit", &step)? {
                        None => return Ok(None),
                        limit => limit,
                    },
                };
                Ok(Some((elements, limits, shared)))
            }
        });
        let has_output = has_output(inv);
        let (elements, limits, shared) = match prepared {
            Ok(Some(prepared)) => prepared,
            // A collection or a limit that is unknown makes the step unknown
            // (dry-run.md, section 3.3).
            Ok(None) => return self.unknown_step(inv, &shape(&inv.body), control, scope, tally),
            Err(fault) => {
                let r = self.repeated(&[], Some(&fault), started, has_output, false);
                tally.add(&r, None);
                // A failure of the binding allows no other try around.
                tally.fixed = true;
                return (r, Err(fault));
            }
        };
        let collects = tally.collects || limits.concurrency > 1;
        // A tolerated failure counts only if the step names a limit.
        let limited = inv.max_failures.is_some();
        let (mut done, stop) = self.work(
            elements.len(),
            limits,
            |_| inv.pos,
            control,
            |engine, i| {
                let e = &elements[i];
                let mut step = Frame::child(frame, STEP_SLOTS);
                step.set(FIRST_SLOT, e.first.clone());
                step.set(ELEMENT_SLOT, e.value.clone());
                let place = Place {
                    index: Some(i),
                    key: e.key.as_ref(),
                    own_key: e.key.as_ref().map(|_| &e.first),
                    shared,
                };
                let mut tally = Tally::collecting(collects);
                let (result, end) = engine.once(inv, step, place, scope, control, &mut tally);
                Done {
                    result,
                    end,
                    tolerated: tally.tolerated.take().filter(|_| limited),
                    tally,
                }
            },
        );
        // With as many failures as the limit says, none of them is tolerated.
        if done.iter().filter(|d| d.failure().is_some()).count() >= limits.max_failures {
            for d in &mut done {
                if let Some((fault, fixed)) = d.tolerated.take() {
                    d.tally.fail(&d.result);
                    d.tally.fixed |= fixed;
                    d.end = Err(fault);
                }
            }
        }
        for d in &mut done {
            let mut own = std::mem::replace(&mut d.tally, Tally::new());
            tally.give(std::mem::take(&mut own.given), scope);
            tally.merge(own);
        }
        // Iterations that the cancellation kept from starting.
        tally.canceled |= stop.as_ref().is_some_and(|f| self.canceled(f.code));
        let fault = ending(
            done.iter().filter_map(|d| d.end.as_ref().err()),
            stop.as_ref(),
        )
        .cloned();
        let r = self.repeated(
            &done,
            fault.as_ref(),
            started,
            has_output,
            !elements.is_empty(),
        );
        (r, fault.map_or(Ok(()), Err))
    }

    /// Performs `count` pieces of work in their order, at most
    /// `limits.concurrency` at a time, until `limits.max_failures` of them
    /// failed. A piece starts only under a control that is not stopped;
    /// otherwise the work ends with the stop at `pos` of that piece. Gives
    /// what the pieces that started gave, in their order, and the stop.
    pub(super) fn work<F>(
        &mut self,
        count: usize,
        limits: Limits,
        pos: impl Fn(usize) -> Pos + Sync,
        control: &Control,
        piece: F,
    ) -> (Vec<Done>, Option<Fault>)
    where
        F: Fn(&mut Engine<'_, '_>, usize) -> Done + Sync,
    {
        if limits.concurrency <= 1 || count <= 1 {
            let mut done = Vec::new();
            let mut failures = 0;
            for i in 0..count {
                if failures >= limits.max_failures {
                    break;
                }
                if let Err(stop) = self.start(pos(i), control) {
                    return (done, Some(stop));
                }
                let d = piece(self, i);
                if let Some(fault) = d.failure() {
                    count_failure(&mut failures, fault);
                }
                done.push(d);
            }
            return (done, None);
        }
        let queue = Mutex::new(Queue {
            next: 0,
            failures: 0,
            stop: None,
        });
        let slots: Vec<Mutex<Option<Done>>> = (0..count).map(|_| Mutex::new(None)).collect();
        let (env, around) = (self.env, self.around);
        let workers = limits.concurrency.min(count);
        // The thread waits for its workers until the scope has joined them,
        // also when one of them panicked.
        let waiting = std::thread::scope(|s| {
            // The workers move their notification in and share the rest.
            let (pos, piece, queue, slots) = (&pos, &piece, &queue, &slots);
            for _ in 0..workers {
                let worker = Notified::worker(env.clock);
                s.spawn(move || {
                    // The clock learns that the worker ended also when it
                    // unwinds, so a sleeping sibling can go on.
                    let _worker = worker;
                    let mut engine = Engine::worker(env, around);
                    loop {
                        let i = {
                            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
                            if q.next >= count
                                || q.failures >= limits.max_failures
                                || q.stop.is_some()
                            {
                                break;
                            }
                            if let Err(stop) = engine.start(pos(q.next), control) {
                                q.stop = Some(stop);
                                break;
                            }
                            q.next += 1;
                            q.next - 1
                        };
                        let d = piece(&mut engine, i);
                        if let Some(fault) = d.failure() {
                            let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
                            count_failure(&mut q.failures, fault);
                        }
                        *slots[i].lock().unwrap_or_else(PoisonError::into_inner) = Some(d);
                    }
                });
            }
            Notified::waiting(env.clock)
        });
        drop(waiting);
        let done = slots
            .into_iter()
            .map_while(|slot| slot.into_inner().unwrap_or_else(PoisonError::into_inner))
            .collect();
        let stop = queue
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .stop;
        (done, stop)
    }

    /// The steps of a batch of a group at the same time (execution.md,
    /// section 6.1). The results are written to their slots in the order of
    /// the source when the batch has ended. A batch in which a step failed
    /// is the last one: it gives the error of the first such step in the
    /// order of the source.
    pub(super) fn batch(
        &mut self,
        steps: &[Step],
        frame: &mut Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
        limits: Limits,
    ) -> Result<(), Fault> {
        let shared: &Frame<'_> = frame;
        let pos = |i: usize| match &steps[i] {
            Step::Invoke(inv) => inv.pos,
            Step::Match(m) => m.pos,
            Step::Value { .. } | Step::Session(_) => unreachable!("a batch holds no value rows"),
        };
        let (done, stop) = self.work(steps.len(), limits, pos, control, |engine, i| {
            let mut tally = Tally::collecting(true);
            let (result, end) = match &steps[i] {
                Step::Invoke(inv) => engine.execute(inv, shared, scope, control, &mut tally),
                Step::Match(m) => engine.select(m, shared, scope, control, &mut tally),
                Step::Value { .. } | Step::Session(_) => {
                    unreachable!("a batch holds no value rows")
                }
            };
            Done {
                result,
                end,
                tally,
                tolerated: None,
            }
        });
        let mut faults = Vec::new();
        for (step, mut d) in steps.iter().zip(done) {
            let slot = match step {
                Step::Invoke(inv) => inv.slot,
                Step::Match(m) => m.slot,
                Step::Value { .. } | Step::Session(_) => None,
            };
            if let Some(slot) = slot {
                frame.set(slot, d.result);
            }
            tally.give(std::mem::take(&mut d.tally.given), scope);
            tally.merge(d.tally);
            faults.extend(d.end.err());
        }
        // Steps that the cancellation kept from starting.
        tally.canceled |= stop.as_ref().is_some_and(|f| self.canceled(f.code));
        match ending(faults.iter(), stop.as_ref()) {
            Some(f) => Err(f.clone()),
            None => Ok(()),
        }
    }

    /// The result of a repeated step from the results of the iterations
    /// that were reached (execution.md, section 5.3). `fault` is the error
    /// of the step, if it failed.
    fn repeated(
        &self,
        done: &[Done],
        fault: Option<&Fault>,
        started: i64,
        has_output: bool,
        nonempty: bool,
    ) -> Value {
        let field = |d: &Done, name: &str| {
            d.result
                .as_record()
                .and_then(|r| r.field(name))
                .cloned()
                .unwrap_or(Value::MISSING)
        };
        let status_of = |d: &Done| field(d, "status").as_str().map(str::to_owned);
        let skipped = fault.is_none()
            && nonempty
            && done
                .iter()
                .all(|d| status_of(d).as_deref() == Some("skipped"));
        let status = match (fault, skipped) {
            (Some(_), _) => "failed",
            (None, true) => "skipped",
            (None, false) => "success",
        };
        let progress = match (fault, skipped) {
            (None, false) => Progress::Completed,
            (None, true) => Progress::NotStarted,
            (Some(_), _) => {
                let outcome = |d: &Done| field(d, "outcome").as_str().map(str::to_owned);
                if done.iter().any(|d| {
                    d.end.is_err() && outcome(d).as_deref() == Some(Progress::Unknown.as_str())
                }) {
                    Progress::Unknown
                } else if done
                    .iter()
                    .any(|d| outcome(d).as_deref() != Some(Progress::NotStarted.as_str()))
                {
                    Progress::Completed
                } else {
                    Progress::NotStarted
                }
            }
        };
        let mut changes = Tally::new();
        let mut attempts = 0;
        for d in done {
            changes.add(&d.result, None);
            attempts += field(d, "attempts").as_int().unwrap_or(0);
        }
        let items = if has_output {
            let items: Vec<Value> = done
                .iter()
                .filter(|d| status_of(d).as_deref() == Some("success"))
                .map(|d| field(d, "output"))
                .collect();
            // An output that is unknown makes `items` unknown.
            if items.iter().any(|v| v.kind() == Kind::Unknown) {
                Value::UNKNOWN
            } else {
                Value::list(items)
            }
        } else {
            Value::MISSING
        };
        // An iteration in the state unknown may be skipped or not: what
        // depends on that is unknown (dry-run.md, section 5.3).
        let unknown = |v: Value| {
            if done.iter().any(|d| d.result.kind() == Kind::Unknown) {
                Value::UNKNOWN
            } else {
                v
            }
        };
        let changed = if changes.changed == Change::Unknown {
            Value::UNKNOWN
        } else {
            changes.changed.value()
        };
        Value::record(
            repeated_result(),
            vec![
                unknown(Value::from_static(status)),
                unknown(Value::from_static(progress.as_str())),
                unknown(Value::bool(status == "success")),
                Value::bool(status == "failed"),
                unknown(Value::bool(status == "skipped")),
                changed,
                unknown(Value::int(attempts)),
                Value::duration(self.now() - started),
                fault.map_or(Value::NULL, |f| op::error_value(f.code, &f.message)),
                if has_output { unknown(items) } else { items },
                Value::list(done.iter().map(|d| d.result.clone()).collect()),
            ],
        )
    }
}

/// A notification of the clock that is taken back when it is dropped, also
/// by an unwinding thread: a worker that runs, or a thread that waits for
/// its workers.
struct Notified<'c> {
    clock: &'c dyn Clock,
    worker: bool,
}

impl<'c> Notified<'c> {
    fn worker(clock: &'c dyn Clock) -> Notified<'c> {
        clock.worker(true);
        Notified {
            clock,
            worker: true,
        }
    }

    fn waiting(clock: &'c dyn Clock) -> Notified<'c> {
        clock.waiting(true);
        Notified {
            clock,
            worker: false,
        }
    }
}

impl Drop for Notified<'_> {
    fn drop(&mut self) {
        if self.worker {
            self.clock.worker(false);
        } else {
            self.clock.waiting(false);
        }
    }
}

/// Whether an iteration of the step has an output: its own, or the output
/// of its group or module.
fn has_output(inv: &Invocation) -> bool {
    use crate::engine::Body;
    inv.output.is_some()
        || match &inv.body {
            Body::Op(_) => false,
            Body::Module(m) => m.seq.output.is_some(),
            Body::Group(seq) => seq.output.is_some(),
        }
}

//! One execution: an invocation of an operation, a module invocation or a
//! group (execution.md, section 2; design/runtime.md, section 13.6).
//!
//! The three share one function. They differ in their body, what a try
//! performs: an operation of the runtime, the sequence of a module in a
//! frame of its own, or the sequence of the steps of a group in a frame
//! inside the frame of the step. The guard, the title, the policies, the
//! output of the invocation, the hooks, `notify` and the publication are
//! the same code for all of them.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::clock::{Cancellation, Clock, InCleanup, Waited, Watch};
use crate::diag::Code;
use crate::engine::control::{Composed, Control};
use crate::engine::deferred::Given;
use crate::engine::mode::Action;
use crate::engine::op::SystemSession;
use crate::engine::op::{
    self, ArgError, Args, COMMON_FIELDS, Changed, DEFAULT_TIMEOUT, Diff, Failure, OpCx, OpInfo,
    Operation, Outcome, Progress,
};
use crate::engine::output::Pieces;
use crate::engine::repeat::{Limits, Place};
use crate::engine::restart::Target;
use crate::engine::run::{
    AtEnd, Change, Engine, Fault, Handlers, Inside, Refused, Scope, SeqEnd, Tally, aggregate,
};
use crate::engine::session::{Kept, Need, Ready, Session, Steps, Which};
use crate::engine::stream::TryStreams;
use crate::engine::tries::Tries;
use crate::engine::{
    Body, Frame, Invocation, Level, Param, Policy, RESULT_SLOT, STEP_SLOTS, SessionAddr, Step,
    sequence_result,
};
use crate::event::{
    Around, DryEnd, Event, FailedProcess, Managed, Position, RunError, Sink, StepInfo, StepState,
    Stream,
};
use crate::host::{Machine, OpScope};
use crate::message::{Shown, public};
use crate::ops;
use crate::say;
use crate::session::Settings;
use crate::value::{Kind, RecordType, Value};

/// How many further tries an execution gets because an `ssh` session lost its
/// connection (execution.md, section 3.2).
pub(super) const LOSSES: u32 = 3;

/// The common fields of a result (operations.md, section 1.1).
struct Common {
    status: &'static str,
    progress: Progress,
    changed: Change,
    attempts: i64,
    duration: i64,
    error: Value,
}

impl Common {
    fn skipped(duration: i64) -> Common {
        Common {
            status: "skipped",
            progress: Progress::NotStarted,
            changed: Change::False,
            attempts: 0,
            duration,
            error: Value::NULL,
        }
    }

    fn not_started(fault: &Fault, duration: i64) -> Common {
        Common {
            status: "failed",
            progress: Progress::NotStarted,
            changed: Change::False,
            attempts: 0,
            duration,
            error: op::error_value(fault.code, &fault.message),
        }
    }

    fn of(end: &TryEnd, attempts: i64, duration: i64) -> Common {
        match &end.failure {
            None => Common {
                status: "success",
                progress: Progress::Completed,
                changed: end.changed,
                attempts,
                duration,
                error: Value::NULL,
            },
            Some(f) => Common {
                status: "failed",
                progress: f.progress,
                changed: end.changed,
                attempts,
                duration,
                error: op::error_value(f.code, &f.message),
            },
        }
    }
}

/// Builds a result record of the layout `ty`: the common fields, `output`,
/// then the result fields of a contract. `output` is Missing for a step
/// without an output, and before the output is evaluated. `fields` holds
/// the result fields of the contract, or nothing if all are absent.
fn record(ty: &'static RecordType, common: Common, output: Value, fields: Vec<Value>) -> Value {
    let mut values = Vec::with_capacity(ty.len());
    values.push(Value::from_static(common.status));
    values.push(Value::from_static(common.progress.as_str()));
    values.push(Value::bool(common.status == "success"));
    values.push(Value::bool(common.status == "failed"));
    values.push(Value::bool(common.status == "skipped"));
    values.push(common.changed.value());
    values.push(Value::int(common.attempts));
    values.push(Value::duration(common.duration));
    values.push(common.error);
    values.push(output);
    let count = ty.len() - COMMON_FIELDS - 1;
    if fields.is_empty() {
        values.extend(std::iter::repeat_n(Value::MISSING, count));
    } else {
        assert_eq!(
            fields.len(),
            count,
            "an operation gave {} result fields, its contract has {count}",
            fields.len()
        );
        values.extend(fields);
    }
    Value::record(ty, values)
}

/// What the body of an execution is, for its events and its result.
#[derive(Clone, Copy)]
pub(super) struct Shape<'p> {
    /// The layout of its results.
    ty: &'static RecordType,
    /// The field `operation` of its events.
    operation: &'p str,
    /// The field `module` of its events.
    module: Option<&'p str>,
    /// Whether it is a group.
    group: bool,
    /// Whether it is an operation that is a module.
    composed: bool,
    /// Whether its events name a machine.
    host: bool,
    /// For an iteration: its index in the collection.
    index: Option<usize>,
    /// For an iteration of a map: its key.
    key: Option<&'p Value>,
    /// The same key as it is, for the tries around.
    own_key: Option<&'p Value>,
}

pub(super) fn shape(body: &Body) -> Shape<'_> {
    match body {
        Body::Op(op) => {
            let info = op.info();
            Shape {
                ty: info.result,
                operation: info.event_name(),
                module: None,
                group: false,
                composed: false,
                host: info.host,
                index: None,
                key: None,
                own_key: None,
            }
        }
        Body::Module(m) => Shape {
            ty: sequence_result(),
            operation: &m.name,
            module: (!m.operation).then_some(m.file.as_str()),
            group: false,
            composed: m.operation,
            host: false,
            index: None,
            key: None,
            own_key: None,
        },
        Body::Group(_) => Shape {
            ty: sequence_result(),
            operation: "group",
            module: None,
            group: true,
            composed: false,
            host: false,
            index: None,
            key: None,
            own_key: None,
        },
    }
}

/// The policies of one execution after step 3.
struct Bound {
    attempts: i64,
    delay: i64,
    allow_fail: bool,
    /// The deadline of the execution, as a value of
    /// [`Clock::elapsed`](crate::clock::Clock).
    deadline: Option<i64>,
}

/// What the binding of the arguments gives the tries.
enum Bind {
    /// The arguments of an operation, by the index of the contract, what
    /// the mode does with it, and whether its arguments and policies are
    /// known.
    Op {
        args: Args,
        action: Action,
        known: bool,
        /// What the mode does with the operation if every argument is
        /// known.
        wanted: Action,
    },
    /// The frame of a module with its parameters bound. Every try runs the
    /// sequence of the module in a copy of it, from the step `from`, with
    /// the sessions of the rows of `settings` bound.
    Module {
        frame: Frame<'static>,
        settings: Vec<(usize, Settings)>,
        from: usize,
    },
    /// A group has no arguments, and the limits of its steps.
    Group(Limits),
    /// A limit of a group is unknown in a dry run: the step is in the state
    /// unknown.
    Unknown,
}

/// What one try gave.
struct TryEnd {
    /// The failure, or `None` for a success. Its message can be shown: a
    /// failure of an operation or of a machine is judged when it becomes the
    /// end of a try.
    failure: Option<Failure<Shown>>,
    /// The result fields of the contract, as in [`Outcome::fields`].
    fields: Vec<Value>,
    /// What the body gave as its output: the output of the module or of
    /// the group, or Missing.
    output: Value,
    /// Where the failure of a sequence happened.
    inner: Option<Fault>,
    /// The field `changed`.
    changed: Change,
    /// The state of a dry run, if the try left work out.
    state: Option<StepState>,
    /// The difference of the content that a comparison found.
    diff: Option<Diff>,
    /// A failure that a dry run let pass after left-out work.
    passed: Option<Failure<Shown>>,
    /// What the steps inside an operation that is a module have for its
    /// event.
    inside: Inside,
    /// Whether the connection that the try lost is the one of a stream and
    /// not the one of its target.
    stream_lost: bool,
    /// If the try waited for a process that its machine kept (sessions.md,
    /// section 5.4): for how long the machine was away, in nanoseconds.
    waited: Option<i64>,
    /// The handlers that the sequence of the body gives to the scope of the
    /// step.
    given: Given,
    /// [`Tally::fixed`], [`Tally::running`] and [`Tally::canceled`] of the
    /// sequence.
    fixed: bool,
    running: bool,
    canceled: bool,
}

impl TryEnd {
    /// The end of a try of an operation, with the output of its contract.
    /// `level` is the highest level of what the message of its failure can
    /// quote ([`quotable`]).
    fn of(outcome: Outcome, level: Level, private: bool) -> TryEnd {
        TryEnd {
            output: outcome.output,
            fields: outcome.fields,
            ..TryEnd::new(
                outcome.failure.map(|f| f.for_step(level, private)),
                Change::of(outcome.changed),
            )
        }
    }

    /// The end of a try that failed without result fields.
    fn failed(failure: Failure<Shown>, changed: Change) -> TryEnd {
        TryEnd::new(Some(failure), changed)
    }

    /// The end of a try without output and result fields.
    fn new(failure: Option<Failure<Shown>>, changed: Change) -> TryEnd {
        TryEnd {
            failure,
            fields: Vec::new(),
            changed,
            output: Value::MISSING,
            inner: None,
            state: None,
            diff: None,
            passed: None,
            inside: Inside::default(),
            stream_lost: false,
            waited: None,
            given: Given::default(),
            fixed: false,
            running: false,
            canceled: false,
        }
    }

    /// The end of a run of a sequence as the end of a try: the aggregate of
    /// `changed` inside, and the outcome of language.md, section 13.14. A
    /// sequence with a step in the state planned or unknown is planned.
    fn ended(end: SeqEnd) -> TryEnd {
        let state = end.tally.left_out.then_some(StepState::Planned);
        let changed = end.tally.changed;
        let t = match end.result {
            Ok(output) => TryEnd {
                output,
                ..TryEnd::new(None, changed)
            },
            Err(fault) => {
                let progress = end.tally.outcome(&fault);
                TryEnd {
                    inner: Some(fault.clone()),
                    ..TryEnd::failed(stated(fault.code, progress, fault.message), changed)
                }
            }
        };
        TryEnd {
            state,
            fixed: end.tally.fixed,
            running: end.tally.running,
            canceled: end.tally.canceled,
            inside: end.tally.inside,
            given: end.given,
            ..t
        }
    }

    /// The result of an operation that a dry run left out (dry-run.md,
    /// section 5.1): a success whose fields only a run can give. `wanted`
    /// is what the mode does with the operation when its arguments are
    /// known.
    fn left_out(info: &OpInfo, wanted: Action) -> TryEnd {
        let changed = match (wanted, info.changed) {
            (Action::Perform, _) => Change::False,
            (_, Changed::Null) => Change::Null,
            _ => Change::Unknown,
        };
        TryEnd {
            output: Value::UNKNOWN,
            fields: vec![Value::UNKNOWN; info.result_fields()],
            state: Some(StepState::Planned),
            ..TryEnd::new(None, changed)
        }
    }

    /// The end of a try whose failure a dry run lets pass: the result of a
    /// left-out operation that carries the failure (dry-run.md, section 6).
    /// An operation with a form for a dry run has an unknown `changed`.
    fn passed(self, info: &OpInfo, action: Action) -> TryEnd {
        let failure = self.failure;
        let wanted = match action {
            Action::Compare => Action::Compare,
            _ => Action::Perform,
        };
        TryEnd {
            passed: failure,
            ..TryEnd::left_out(info, wanted)
        }
    }
}

/// Checks the arguments of `op` against the limits of its contract. In a
/// dry run the limits are tested on the arguments that are known
/// (dry-run.md, section 3.3): an error at an unknown argument is no error,
/// and the check goes on without that argument.
fn check_known(op: &dyn Operation, args: &Args) -> Result<(), ArgError> {
    let Err(bad) = op.check(args) else {
        return Ok(());
    };
    if args.values().iter().all(|v| v.kind() != Kind::Unknown) {
        return Err(bad);
    }
    let mut known = args.clone();
    let mut bad = bad;
    loop {
        if args.get(bad.index).kind() != Kind::Unknown {
            return Err(bad);
        }
        if known.get(bad.index).is_missing() {
            // The check needs the value, and only a run has it.
            return Ok(());
        }
        known.set(bad.index, Value::MISSING);
        match op.check(&known) {
            Ok(()) => return Ok(()),
            Err(next) => bad = next,
        }
    }
}

/// Whether a failure of the operation with `code` can be tried again
/// (execution.md, section 3.2).
fn retried(code: Code) -> bool {
    ![
        // Arguments that do not go together are a failure of the binding
        // (operations.md, section 1.3).
        Code::INVALID_ARGUMENT,
        Code::EXPLICIT_FAILURE,
        Code::TIMEOUT,
        Code::CANCELED,
        // Only the caller can restart the machine (section 8.1).
        Code::RESTART_NEEDED,
        Code::UNSUPPORTED_SYSTEM,
        // A wrong key or password does not get better by repeating
        // (sessions.md, section 6.1).
        Code::HOST_KEY_REJECTED,
        Code::AUTHENTICATION_FAILED,
        Code::ELEVATION_FAILED,
        // The machine keeps its system.
        Code::SYSTEM_MISMATCH,
        // The next try would find the same (network.md, section 9.2).
        Code::FORWARDING_REFUSED,
        Code::SERVER_NOT_TRUSTED,
        Code::DIGEST_MISMATCH,
    ]
    .contains(&code)
}

/// The sessions of one execution (design/runtime.md, section 13.17).
#[derive(Default)]
struct Places {
    /// The session of an operation that needs one, or the target of the
    /// sequence of a module.
    target: Option<Arc<Session>>,
    /// A module invocation: the sessions that `using` binds.
    using: Vec<Arc<Session>>,
    /// A group: the sessions of the rows of its steps, made when its guard
    /// was found true.
    group: Vec<Arc<Session>>,
    /// A group with `on`: the target of its steps, its handlers and its
    /// hooks.
    on: Option<Arc<Session>>,
}

/// The end of an execution whose deadline, or whose control, stopped it
/// when no try was running: the code of the stop with the fields of the
/// last try. A deadline keeps the outcome of the last try; a cancellation
/// has the outcome `unknown` (operations.md, section 7). Without a try,
/// nothing started: the stop came in the check of `creates` and `removes`,
/// for example (operations.md, section 3.6).
fn expired(last: Option<TryEnd>, code: Code) -> TryEnd {
    let message = match (code == Code::TIMEOUT, last.is_some()) {
        (true, true) => "the deadline passed before the next try",
        (true, false) => "the deadline passed before the first try",
        (false, true) => "the run was canceled before the next try",
        (false, false) => "the run was canceled before the first try",
    };
    let (progress, changed, fields) = match last {
        None => (Progress::NotStarted, Change::False, Vec::new()),
        Some(t) if code == Code::CANCELED => (Progress::Unknown, t.changed, t.fields),
        Some(t) => (
            t.failure
                .as_ref()
                .map_or(Progress::Completed, |f| f.progress),
            t.changed,
            t.fields,
        ),
    };
    TryEnd {
        fields,
        ..TryEnd::failed(stated(code, progress, message), changed)
    }
}

/// A failure that the engine itself reports, or that was judged before.
fn stated(code: Code, progress: Progress, message: impl Into<Shown>) -> Failure<Shown> {
    Failure::new(code, progress, message.into()).judged(Level::Public)
}

/// The highest level of what the message of a failure of an operation can
/// quote: an argument that is not public, and a result with a sensitive
/// field, such as the output of a process that got a secret (secrets.md,
/// sections 3 and 7).
fn quotable(inv: &Invocation, args: &Args) -> Level {
    if inv.sensitive.is_empty() {
        args.level()
    } else {
        Level::Sensitive
    }
}

/// The end of a try that a stop with the code `code` ended while it waited
/// for an operation that held the session `name`. Nothing of the try
/// started, as when a stop ends the wait for an opening (sessions.md,
/// section 6.4).
fn waited(code: Code, name: &str) -> TryEnd {
    let name = public(name);
    let message = if code == Code::TIMEOUT {
        say!(
            "the deadline passed while another operation held the session {}",
            name
        )
    } else {
        say!(
            "the run was canceled while another operation held the session {}",
            name
        )
    };
    let failure = Failure::new(code, Progress::NotStarted, message);
    TryEnd::failed(failure.judged(Level::Public), Change::False)
}

impl Engine<'_, '_> {
    /// Performs the step `inv` of the sequence whose frame is `frame`: one
    /// execution, or one for every element of `each`. Gives the result to
    /// publish, and whether the sequence goes on: an error for a failure
    /// that `allowFail` does not cover, or for a hook step that failed.
    /// Adds the results and what their hooks did to `tally`.
    pub(super) fn execute(
        &mut self,
        inv: &Invocation,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        if inv.each.is_some() {
            return self.repeat(inv, frame, scope, control, tally);
        }
        let step = Frame::child(frame, STEP_SLOTS);
        self.once(inv, step, Place::default(), scope, control, tally)
    }

    /// One execution of `inv` with `step`, the frame of the step, at
    /// `place` in a collection (execution.md, section 2).
    pub(super) fn once(
        &mut self,
        inv: &Invocation,
        step: Frame<'_>,
        place: Place<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        let outside = self.around;
        self.within(inv, |engine| {
            engine.execution(inv, step, place, scope, control, tally, outside)
        })
    }

    /// The execution of [`Engine::once`]. The hooks are steps of their own,
    /// with the level `outside`.
    #[allow(clippy::too_many_arguments)] // The place of the execution.
    fn execution(
        &mut self,
        inv: &Invocation,
        mut step: Frame<'_>,
        place: Place<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
        outside: Level,
    ) -> (Value, Result<(), Fault>) {
        let started = self.now();
        let mut shape = shape(&inv.body);
        shape.index = place.index;
        shape.key = place.key;
        shape.own_key = place.own_key;

        // 1. The guard. A false guard and a guard that cannot be evaluated
        // run no hook. Their events name the machine of the session of an
        // operation if it is ready.
        if let Some(guard) = &inv.guard {
            let ready = |engine: &Engine<'_, '_>| match &inv.body {
                Body::Op(op) if op.info().host => engine
                    .session_at(inv.target.unwrap_or(SessionAddr::Target), scope, control)
                    .machine_name(engine.env.target),
                _ => None,
            };
            match self.eval(guard, &step) {
                Ok(v) if v.kind() == Kind::Unknown => {
                    return self.unknown_step(inv, &shape, control, scope, tally);
                }
                Ok(v) if ops::truth(&v) => {}
                Ok(_) => {
                    let machine = ready(self);
                    return self.skip(
                        inv,
                        &shape,
                        control,
                        None,
                        machine.as_deref(),
                        started,
                        tally,
                    );
                }
                Err(e) => {
                    let fault = self.fault(e, Progress::NotStarted);
                    let r = record(
                        shape.ty,
                        Common::not_started(&fault, self.now() - started),
                        Value::MISSING,
                        Vec::new(),
                    );
                    let machine = ready(self);
                    self.finished(
                        inv,
                        &shape,
                        control,
                        None,
                        machine.as_deref(),
                        0,
                        &r,
                        Some(&fault),
                        DryEnd::default(),
                    );
                    tally.add(&r, None);
                    tally.fixed = true;
                    return (r, Err(fault));
                }
            }
        }
        // `sharedLimit`, in the scope around the step: for an iteration, the
        // repetition evaluated it. The execution waits for its place before
        // anything else, and holds it until the end.
        let limit = match (&inv.shared_limit, place.shared) {
            (Some(expr), None) => match self.positive(expr, "sharedLimit", &step) {
                Ok(None) => return self.unknown_step(inv, &shape, control, scope, tally),
                limit => limit,
            },
            (_, shared) => Ok(shared),
        };
        let mut held = None;
        if let Ok(Some(limit)) = limit {
            let env = self.env;
            let wait = (env.clock, control.limit(), control.after_cancel());
            let queued = || {
                if !control.quiet {
                    let at = self.position(inv.pos).clone();
                    env.event(&Event::Queued {
                        time: env.clock.now(),
                        step: step_info(&shape, &at, control, None, None),
                        limit,
                    });
                }
            };
            match env
                .lines
                .hold(inv, limit, wait, queued, &|| self.stop_of(control))
            {
                Ok(place) => held = Some(place),
                Err(code) => {
                    let message = match code == Code::TIMEOUT {
                        true => "the deadline passed before the step got its place",
                        false => "the run was canceled before the step got its place",
                    };
                    let fault = self.fault_at(code, inv.pos, message, Progress::NotStarted);
                    let r = record(
                        shape.ty,
                        Common::not_started(&fault, self.now() - started),
                        Value::MISSING,
                        Vec::new(),
                    );
                    self.finished(
                        inv,
                        &shape,
                        control,
                        None,
                        None,
                        0,
                        &r,
                        Some(&fault),
                        DryEnd::default(),
                    );
                    tally.add(&r, None);
                    tally.fixed = true;
                    tally.canceled |= self.canceled(code);
                    return (r, Err(fault));
                }
            }
        }
        let _held = held;
        let found = self.now();
        // The wait for the place is no part of the duration.
        let started = match limit {
            Ok(Some(_)) => found,
            _ => started,
        };

        // The sessions of the execution. Those of the steps of a group are
        // made now, before its title and its policies, so that its hooks
        // have their target whatever fails later (design/runtime.md,
        // section 13.18).
        let places = self.places(inv, scope, control);
        let hook_control = match &places.on {
            Some(on) => control.with_target(Arc::clone(on)),
            None => control.clone(),
        };
        let mut machine = places
            .target
            .as_ref()
            .and_then(|s| s.machine_name(self.env.target));

        // 2 to 4. The title, the policies and the arguments. A failure of
        // the binding runs the hooks, and `allowFail` does not cover it.
        let mut title = None;
        let bound = limit.and_then(|_| self.binding(inv, &step, found, control, &mut title));
        let (bound, mut bind, named) = match bound {
            Ok(bound) => bound,
            Err(fault) => {
                let r = record(
                    shape.ty,
                    Common::not_started(&fault, self.now() - started),
                    Value::MISSING,
                    Vec::new(),
                );
                // The execution failed and is not tolerated, so the run ends
                // with its error, whatever the hooks do (section 4), unless
                // the cancellation ended a hook step.
                let (hook, cleanup) = self.hooks(
                    inv,
                    &shape,
                    &mut step,
                    &r,
                    true,
                    None,
                    scope,
                    &hook_control,
                    tally,
                    outside,
                );
                self.close_group(inv, &places);
                let mut fault = self.canceled_hook(hook).unwrap_or(fault);
                fault.cleanup = cleanup;
                self.finished(
                    inv,
                    &shape,
                    control,
                    title.as_deref(),
                    machine.as_deref(),
                    0,
                    &r,
                    Some(&fault),
                    DryEnd::default(),
                );
                tally.add(&r, None);
                tally.fixed = true;
                return (r, Err(fault));
            }
        };
        if let Bind::Unknown = bind {
            self.close_group(inv, &places);
            return self.unknown_step(inv, &shape, control, scope, tally);
        }
        // A dry run does not open a session with an unknown setting, and
        // leaves out in full the operation that names it (dry-run.md,
        // section 3.3).
        if let (Some(session), Bind::Op { action, known, .. }) = (&places.target, &mut bind)
            && session.unknown()
        {
            *action = Action::LeaveOut;
            *known = false;
        }
        // An operation that is left out in full works on no machine. One
        // that checks a path first names it.
        if let (
            Body::Op(op),
            Bind::Op {
                action: Action::LeaveOut,
                args,
                known,
                ..
            },
        ) = (&inv.body, &bind)
        {
            shape.host &= *known && op.checks_machine(args);
        }
        let title = title.as_deref();
        // A dry run tries a sequence once: its steps change nothing that a
        // second try would find.
        let sequence = !matches!(inv.body, Body::Op(_));
        let attempts = match sequence && self.env.mode.dry_run() {
            true => 1,
            false => bound.attempts,
        };
        let several = (sequence && attempts > 1).then(|| Tries::new(control.tries()));
        let mut places = places;
        let mut hook_control = hook_control;
        // An operation in a try that can still run, and a failure of the last
        // try after which no other one follows.
        let mut running = false;
        let mut fixed = false;
        // What a try that another one can follow gives to the scope around.
        let mut given: Option<Given> = None;

        // 5. The tries. A try runs until the earliest of the deadline of
        // the execution and the moments of its control.
        let mut bound = bound;
        let earliest = |own: Option<i64>| own.into_iter().chain(control.limit()).min();
        let mut limit = earliest(bound.deadline);
        // The steps of the cleanup that the cancellation started wait on a
        // clock that the cancellation no longer stops.
        let cleanup_clock = InCleanup(self.env.clock);
        let clock: &dyn Clock = if control.after_cancel() {
            &cleanup_clock
        } else {
            self.env.clock
        };
        let mut watch = Watch {
            clock,
            deadline: limit,
        };
        // The losses of the connection that gave a further try, and how many
        // of them ended a try (execution.md, section 3.2).
        let mut losses: u32 = 0;
        let mut lost_tries: u32 = 0;
        let stop_code = |engine: &Engine<'_, '_>| engine.stop_of(control).unwrap_or(Code::TIMEOUT);
        let mut tries: u32 = 0;
        // `changed` over the tries before the last one.
        let mut before = Change::False;
        let mut last: Option<TryEnd> = None;
        // An error of evaluation after a try: it has its own position.
        let mut cause: Option<Refused> = None;
        loop {
            // A try starts only under a control that is not stopped, also
            // by the cancellation, which is no deadline of the watch.
            if watch.passed() || self.stop_of(control).is_some() {
                last = Some(expired(last, stop_code(self)));
                break;
            }
            // The next try starts. Until here, its execution could still end
            // with the hooks and the handlers of the try before.
            if let (Some(several), Some(given)) = (&several, given.take()) {
                // The handlers that the try would give away run after the
                // next one, and its sessions are not used again.
                let inside = control.with_tries(Arc::clone(several));
                for handler in &given.notified {
                    self.leave_handler(handler.handler(), handler.control(), &inside, false);
                }
                self.close_held(&given.held);
                several.next();
                if let Body::Group(_) = &inv.body {
                    self.close_group(inv, &places);
                    places = self.places(inv, scope, control);
                    if let Some(on) = &places.on {
                        hook_control = control.with_target(Arc::clone(on));
                    }
                }
            }
            // The session of an operation is made ready before each try,
            // after its arguments are bound (design/runtime.md, section
            // 13.18), unless a dry run leaves the operation out without a
            // look at the machine, or the operation refuses a session on
            // the machine of the program. A failure there is a try without
            // `started`, with the outcome notStarted.
            let opened = match (&inv.body, &places.target, &bind) {
                (
                    Body::Op(op),
                    Some(session),
                    Bind::Op {
                        args,
                        action,
                        known,
                        ..
                    },
                ) if op.needs_session()
                    && (*action != Action::LeaveOut || (*known && op.checks_machine(args)))
                    && !(op.refuses_program() && session.on_program()) =>
                {
                    let at = self.position(inv.pos).clone();
                    let step = step_info(&shape, &at, control, None, title);
                    let need = Need {
                        watch,
                        control,
                        step: control.operation().unwrap_or(step),
                        still: true,
                        since: Cell::new(None),
                        stood: Cell::new(0),
                    };
                    let ready = self.ready(session, &need);
                    let stood = need.stood.get();
                    if stood > 0 {
                        bound.deadline = bound.deadline.map(|d| d.saturating_add(stood));
                        limit = earliest(bound.deadline);
                        watch.deadline = limit;
                    }
                    Some(ready)
                }
                _ => None,
            };
            let mut end = match opened {
                Some(Err(failure)) => {
                    machine = None;
                    tries += 1;
                    let (Body::Op(op), Bind::Op { args, action, .. }) = (&inv.body, &bind) else {
                        unreachable!("only an operation opens its session")
                    };
                    let end = TryEnd::failed(
                        failure.for_step(self.level(quotable(inv, args)), self.hidden()),
                        Change::False,
                    );
                    self.let_pass(op.info(), *action, end, control)
                }
                opened => {
                    let ready = opened.map(|r| r.expect("a failure of the opening ended above"));
                    let target = ready
                        .as_ref()
                        .map_or(self.env.target, |r| r.machine(self.env.target));
                    if ready.is_some() {
                        machine = Some(target.name().to_owned());
                    }
                    // The paths of the contract are checked before each try
                    // (operations.md, section 3.6), also for an operation
                    // that a dry run leaves out. A check that fails starts no
                    // try, and its failure ends the execution. The deadline
                    // also covers the check.
                    if let (
                        Body::Op(op),
                        Bind::Op {
                            args,
                            known: true,
                            action,
                            ..
                        },
                    ) = (&inv.body, &bind)
                    {
                        match op.should_skip(target, args, &watch) {
                            // The check can take time: a stop during it starts
                            // no try either.
                            Ok(false) if watch.passed() || self.stop_of(control).is_some() => {
                                last = Some(expired(last, stop_code(self)));
                                break;
                            }
                            Err(f) if matches!(f.code, Code::TIMEOUT | Code::CANCELED) => {
                                let code = self.stop_of(control).unwrap_or(f.code);
                                last = Some(expired(last, code));
                                break;
                            }
                            Ok(false) => {}
                            Ok(true) if last.is_none() => {
                                return self.skip(
                                    inv,
                                    &shape,
                                    control,
                                    title,
                                    machine.as_deref(),
                                    started,
                                    tally,
                                );
                            }
                            Ok(true) => break,
                            Err(failure) => {
                                if let (Some(session), Some(ready), Code::CONNECTION_LOST) =
                                    (&places.target, &ready, failure.code)
                                {
                                    session.lose(ready);
                                    // The check is made again. It is no try.
                                    if losses < LOSSES && self.patience(session) > 0 {
                                        losses += 1;
                                        continue;
                                    }
                                }
                                if let Some(previous) = &last {
                                    before = aggregate(before, previous.changed);
                                }
                                // The process does not start, however far
                                // the check itself got.
                                let failure = failure.before_start();
                                let end = TryEnd::failed(
                                    failure
                                        .for_step(self.level(quotable(inv, args)), self.hidden()),
                                    Change::False,
                                );
                                last = Some(self.let_pass(op.info(), *action, end, control));
                                break;
                            }
                        }
                    }
                    tries += 1;
                    let mut end = self.perform(
                        inv,
                        &shape,
                        &bind,
                        &named,
                        title,
                        tries,
                        several.as_ref(),
                        &bound,
                        limit,
                        &step,
                        scope,
                        control,
                        &places,
                        target,
                        machine.as_deref(),
                        ready.as_ref(),
                    );
                    // A call that failed with RCL5304 lost the connection:
                    // the next operation that needs the session opens it
                    // again (design/runtime.md, section 13.18).
                    if let (Some(session), Some(ready)) = (&places.target, &ready)
                        && !end.stream_lost
                        && end.waited.is_none()
                        && end
                            .failure
                            .as_ref()
                            .is_some_and(|f| f.code == Code::CONNECTION_LOST)
                    {
                        session.lose(ready);
                    }
                    if let (Body::Op(op), Bind::Op { args, action, .. }) = (&inv.body, &bind) {
                        // A try with an unknown outcome may have changed
                        // the machine, unless the operation only reads
                        // (execution.md, section 3.2) or failed before its
                        // first call that can change something.
                        if end.changed == Change::False
                            && end
                                .failure
                                .as_ref()
                                .is_some_and(|f| f.progress == Progress::Unknown && !f.untouched)
                            && *action == Action::Perform
                            && op.info().changed != Changed::False
                            && !op.read_only(args)
                        {
                            end.changed = Change::Null;
                        }
                        end = self.let_pass(op.info(), *action, end, control);
                    }
                    end
                }
            };
            if let Some(previous) = &last {
                before = aggregate(before, previous.changed);
            }

            // `failedWhen` judges a try that did its work: a success, a
            // process whose exit code is not accepted, or a server whose
            // status is not (execution.md, section 3.3). `fail` with the
            // code of such a failure is neither. An operation that is a
            // module has the code of the step that failed inside it, and it
            // ended before its other steps. A dry run does not judge
            // what it left out, and an unknown condition leaves the
            // judgment as it is.
            let did_work = end.state.is_none()
                && end.failure.as_ref().is_none_or(|f| {
                    matches!(f.code, Code::UNACCEPTED_EXIT_CODE | Code::UNACCEPTED_STATUS)
                        && matches!(inv.body, Body::Op(_))
                        && !f.explicit
                });
            if did_work {
                let r = record(
                    shape.ty,
                    Common::of(&end, tries.into(), self.now() - started),
                    end.output.clone(),
                    end.fields.clone(),
                );
                match self.condition(inv, Policy::FailedWhen, &mut step, r) {
                    None => {}
                    Some(Ok(v)) if v.kind() == Kind::Unknown => {}
                    Some(Ok(v)) if ops::truth(&v) => {
                        end.failure = Some(stated(
                            Code::CONDITION_FAILED,
                            Progress::Completed,
                            "the condition failedWhen is true",
                        ));
                        end.inner = None;
                    }
                    Some(Ok(_)) => {
                        end.failure = None;
                        end.inner = None;
                    }
                    Some(Err(e)) => {
                        end.failure = Some(stated(e.code, Progress::Completed, ""));
                        cause = Some(e);
                    }
                }
            }

            // A setting of a session that failed inside the sequence is a
            // failure of the binding, which is never tried again.
            let binding = end.inner.as_ref().is_some_and(|f| f.binding);
            // The network failed, and not the operation. A process that the
            // machine kept can still run, so it gets a further try only if it
            // did not start.
            let lost = losses < LOSSES
                && !end.stream_lost
                && matches!(inv.body, Body::Op(_))
                && matches!(&end.failure, Some(f) if f.code == Code::CONNECTION_LOST
                    && !(end.waited.is_some() && f.progress == Progress::Unknown))
                && places
                    .target
                    .as_ref()
                    .is_some_and(|session| self.patience(session) > 0);
            running |= end.running;
            if let (Body::Op(_), Some(f)) = (&inv.body, &end.failure) {
                running |= f.progress == Progress::Unknown && !self.safe_to_repeat(inv, &bind);
            }
            fixed = end.fixed
                || cause.is_some()
                || binding
                || end
                    .failure
                    .as_ref()
                    .is_some_and(|f| !retried(f.code) || f.explicit);
            let again = match &end.failure {
                None => false,
                Some(_) if fixed => false,
                // Every operation in the try counts, and not only the one
                // that ended it.
                Some(_) if sequence => i64::from(tries) < attempts && !running,
                Some(f) => {
                    (lost || i64::from(tries - lost_tries) < attempts)
                        && (f.progress != Progress::Unknown || self.safe_to_repeat(inv, &bind))
                }
            };
            let away = end.waited.unwrap_or(0);
            given = again.then(|| std::mem::take(&mut end.given));
            last = Some(end);
            if !again {
                break;
            }
            if lost {
                losses += 1;
                lost_tries += 1;
                // The process did not start, so the wait for its machine
                // was the opening for the next try.
                bound.deadline = bound.deadline.map(|d| d.saturating_add(away));
                limit = earliest(bound.deadline);
                watch.deadline = limit;
            }
            // A try starts only under a control that is not stopped, also
            // by the cancellation, which is no deadline of the watch.
            if watch.passed() || self.stop_of(control).is_some() {
                last = Some(expired(last, stop_code(self)));
                break;
            }
            // The opening of the session waits for the machine.
            if bound.delay > 0 && !lost {
                if !control.quiet {
                    let at = self.position(inv.pos).clone();
                    let time = self.env.clock.now();
                    self.env.event(&Event::Waiting {
                        time,
                        step: step_info(&shape, &at, control, machine.as_deref(), title),
                        attempt: tries,
                        wait: bound.delay,
                        session: None,
                        remaining: None,
                    });
                }
                match watch.wait(bound.delay) {
                    Waited::Done => {}
                    Waited::Deadline => {
                        last = Some(expired(last, stop_code(self)));
                        break;
                    }
                    Waited::Canceled => {
                        last = Some(expired(last, Code::CANCELED));
                        break;
                    }
                }
            }
        }
        let mut last = last.expect("a try was made or the deadline passed");
        if let Some(given) = given {
            last.given = given;
        }
        if let Some(several) = &several {
            for left in several.end(control.tries().is_some()) {
                self.leave_to(control, left);
            }
        }

        // 6. `changedWhen` and the output, after a success. Both read the
        // result of the try, and the step publishes a new record with the
        // output.
        let mut output = last.output.clone();
        if last.failure.is_none() {
            let r = record(
                shape.ty,
                Common::of(&last, tries.into(), self.now() - started),
                last.output.clone(),
                last.fields.clone(),
            );
            match self.condition(inv, Policy::ChangedWhen, &mut step, r) {
                None => {}
                Some(Ok(v)) if v.kind() == Kind::Unknown => last.changed = Change::Unknown,
                Some(Ok(v)) => {
                    let changed = ops::truth(&v) && !self.read_only(inv, &bind);
                    last.changed = Change::of(Some(changed));
                }
                Some(Err(e)) => {
                    last.failure = Some(stated(e.code, Progress::Completed, ""));
                    cause = Some(e);
                }
            }
        }
        if last.failure.is_none()
            && let Some(expr) = &inv.output
        {
            let r = record(
                shape.ty,
                Common::of(&last, tries.into(), self.now() - started),
                last.output.clone(),
                last.fields.clone(),
            );
            step.set(RESULT_SLOT, r);
            match self.eval(expr, &step) {
                Ok(v) => output = v,
                Err(e) => {
                    last.failure = Some(stated(e.code, Progress::Completed, ""));
                    cause = Some(e);
                }
            }
        }
        if last.failure.is_some() {
            output = Value::MISSING;
        }

        // A setting of a session that failed inside the sequence of a group
        // or a module makes this execution fail as with a failure of its
        // binding: `allowFail` does not cover it (sessions.md, section 2.1).
        let binding = last.inner.as_ref().is_some_and(|f| f.binding);
        fixed |= cause.is_some()
            || last
                .failure
                .as_ref()
                .is_some_and(|f| !retried(f.code) || f.explicit);
        // The cancellation of the run ended this step, or one inside it.
        let canceled =
            last.canceled || last.failure.as_ref().is_some_and(|f| self.canceled(f.code));
        // The result as it will be published.
        let own = cause.is_none() && last.inner.is_none();
        let mut fault = match (cause, &last.failure) {
            (Some(e), _) => Some(self.fault(e, Progress::Completed)),
            (None, Some(f)) => Some(match last.inner.take() {
                Some(inner) => self.leave(inv, inner),
                None => self.fault_at(f.code, inv.pos, f.message.clone(), f.progress),
            }),
            (None, None) => None,
        };
        let mut common = Common::of(&last, tries.into(), self.now() - started);
        common.changed = aggregate(before, last.changed);
        if let Some(f) = &fault {
            common.error = op::error_value(f.code, &f.message);
        }
        let changed = common.changed;
        let state = last.state;
        // What a dry run found, here or in the steps inside an operation
        // that is a module. An operation with `sensitive: true` has no diff
        // (operations.md, section 4.5).
        let mut inside = std::mem::take(&mut last.inside);
        let mut diff = last.diff.take();
        if !inv.sensitive.is_empty() || self.hidden() {
            diff = None;
            inside.diffs.clear();
        }
        let passed = self.passed(inv, last.passed.take(), inside.failure.take());
        let r = record(shape.ty, common, output, last.fields);
        // A step inside an operation that is a module has no event, so the
        // failure takes along what its process did.
        if let Some(f) = &mut fault
            && own
            && control.quiet
        {
            f.process = self.failed_process(inv, machine.as_deref(), &named, &r);
        }
        // The stop of the control decides whether `allowFail` covers a
        // failure: it is judged when the failure happened, before the
        // hooks.
        let stopped = self.stop_of(control).is_some();

        // `notify`, after the output and before `always`. A handler that a
        // step with an unknown `changed` notifies may run (dry-run.md,
        // section 7).
        if fault.is_none() {
            for n in &inv.notify {
                match changed {
                    Change::True => scope.notify(*n),
                    Change::Unknown => scope.maybe(*n),
                    Change::False | Change::Null => {}
                }
            }
        }

        // The handlers of a module or a group with `deferHandlers`.
        let mut given = std::mem::take(&mut last.given);
        if fault.is_some() {
            self.keep_own(&mut given, control);
        }
        let mut held = Vec::new();
        let waits = !given.is_empty();
        if waits {
            if let Body::Module(_) = &inv.body {
                given.leave(self.position(inv.pos));
            }
            tally.give(given, scope);
        } else {
            held = given.held;
        }

        // 7 and 8. The hooks. A cleanup that ran inside the execution
        // bounds them, and the failure carries the end of their cleanup
        // outward. The steps of the hooks of a planned execution follow
        // left-out work.
        let carried = fault.as_ref().and_then(|f| f.cleanup);
        let hook_control = match state {
            Some(_) => hook_control.after_left_out(),
            None => hook_control,
        };
        let (hook, cleanup) = self.hooks(
            inv,
            &shape,
            &mut step,
            &r,
            // A request for a restart is no failure to react to
            // (execution.md, section 8.1).
            fault.as_ref().is_some_and(|f| !f.asks_restart()),
            carried,
            scope,
            &hook_control,
            tally,
            outside,
        );
        if let Some(f) = &mut fault {
            f.cleanup = cleanup;
            // The mark ends at this execution: for the sequence around, it
            // is the failure of a step.
            f.binding = false;
        }
        // The managed sessions of the steps of a group are closed after its
        // hooks (sessions.md, section 2.4), unless a handler of it waits.
        self.close_held(&held);
        if !waits {
            self.close_group(inv, &places);
        }

        // 9. The publication.
        let dry = DryEnd {
            // A step that failed is in no other state.
            state: state.filter(|_| fault.is_none()),
            failed_after: state.filter(|_| fault.is_some()),
            diff: diff.as_ref(),
            diffs: &inside.diffs,
            failure: passed.as_ref(),
            handler: None,
        };
        self.finished(
            inv,
            &shape,
            control,
            title,
            machine.as_deref(),
            tries,
            &r,
            fault.as_ref(),
            dry,
        );
        // A step inside an operation that is a module has no event. The
        // event of the operation reports what was found.
        if control.quiet {
            inside.diffs.extend(diff);
            inside.failure = passed;
            tally.inside.merge(inside);
        }
        tally.add(&r, state);
        // The failure that leaves carries the end of the cleanups that ran,
        // also when it is the failure of a hook step.
        let end = match fault {
            Some(f) if f.code != Code::CANCELED && self.canceled_hook(hook.clone()).is_some() => {
                Err(hook.expect("a hook step failed"))
            }
            Some(f) if f.asks_restart() => Err(hook.filter(|h| !h.asks_restart()).unwrap_or(f)),
            Some(f)
                if !bound.allow_fail
                    || binding
                    || canceled
                    || f.code == Code::CANCELED
                    || (f.code == Code::TIMEOUT && stopped) =>
            {
                Err(f)
            }
            fault => {
                tally.tolerated = fault.map(|fault| (fault, fixed));
                hook.map_or(Ok(()), Err)
            }
        }
        .map_err(|mut f| {
            f.cleanup = cleanup;
            f
        });
        tally.running |= running;
        tally.canceled |= canceled;
        if end.is_err() {
            tally.fail(&r);
            tally.fixed |= fixed;
        }
        (r, end)
    }

    /// The failure of a hook step that the cancellation of the run ended.
    /// It is the error of the run, also after another failure of the
    /// execution (execution.md, section 8): the position of `RCL5004` is
    /// the operation that the cancellation ended.
    fn canceled_hook(&self, hook: Option<Fault>) -> Option<Fault> {
        hook.filter(|f| {
            f.code == Code::CANCELED && self.env.clock.cancellation() != Cancellation::Running
        })
    }

    /// Publishes the result of a skipped execution: a false guard, or a
    /// path of the contract that says that the work is done.
    #[allow(clippy::too_many_arguments)] // The fields of the event and the tally.
    fn skip(
        &mut self,
        inv: &Invocation,
        shape: &Shape<'_>,
        control: &Control,
        title: Option<&str>,
        machine: Option<&str>,
        started: i64,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        let r = record(
            shape.ty,
            Common::skipped(self.now() - started),
            Value::MISSING,
            Vec::new(),
        );
        self.finished(
            inv,
            shape,
            control,
            title,
            machine,
            0,
            &r,
            None,
            DryEnd::default(),
        );
        tally.add(&r, None);
        (r, Ok(()))
    }

    /// Publishes a step in the state unknown (dry-run.md, section 4):
    /// nothing of it is evaluated or performed, its result is unknown as a
    /// whole, and the handlers that it notifies may run. Its event has no
    /// title and names no machine.
    pub(super) fn unknown_step(
        &mut self,
        inv: &Invocation,
        shape: &Shape<'_>,
        control: &Control,
        scope: &Scope<'_>,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        let shape = Shape {
            host: false,
            ..*shape
        };
        let dry = DryEnd {
            state: Some(StepState::Unknown),
            ..DryEnd::default()
        };
        self.finished(
            inv,
            &shape,
            control,
            None,
            None,
            0,
            &Value::UNKNOWN,
            None,
            dry,
        );
        for n in &inv.notify {
            scope.maybe(*n);
        }
        tally.add(&Value::UNKNOWN, Some(StepState::Unknown));
        (Value::UNKNOWN, Ok(()))
    }

    /// The execution of `inv` as an entry of the path of the steps inside it.
    /// `attempt` is the number of the try.
    fn around(&self, inv: &Invocation, shape: &Shape<'_>, attempt: u32) -> Around {
        Around {
            at: self.position(inv.pos).clone(),
            index: shape.index,
            key: shape.key.cloned(),
            attempt: Some(attempt).filter(|&n| n > 1),
        }
    }

    /// Reports a `match` step in the state unknown, the one step without
    /// events in a run.
    pub(super) fn unknown_event(
        &mut self,
        pos: crate::diag::Pos,
        operation: &str,
        control: &Control,
    ) {
        if control.quiet {
            return;
        }
        let time = self.env.clock.now();
        let at = self.position(pos).clone();
        self.env.event(&Event::Finished {
            time,
            step: StepInfo::new(&at, operation, control.path()),
            attempt: 0,
            result: &Value::UNKNOWN,
            error: None,
            dry: DryEnd {
                state: Some(StepState::Unknown),
                ..DryEnd::default()
            },
        });
    }

    /// Lets the failure of a try pass if the mode says so: the operation is
    /// then planned and carries the failure (dry-run.md, section 6).
    fn let_pass(&self, info: &OpInfo, action: Action, end: TryEnd, control: &Control) -> TryEnd {
        match &end.failure {
            Some(f)
                if self
                    .env
                    .mode
                    .lets_pass(info, f.code, control.after_left_out) =>
            {
                end.passed(info, action)
            }
            _ => end,
        }
    }

    /// The process of the step `inv` with the result `r`, for the event of
    /// the operation around it. `None` if the step runs no process, and for
    /// one that hides its values (secrets.md, section 7).
    fn failed_process(
        &self,
        inv: &Invocation,
        machine: Option<&str>,
        named: &[(&str, Value)],
        r: &Value,
    ) -> Option<Box<FailedProcess>> {
        let record = r.as_record()?;
        if self.hidden() || record.ty().index("exitCode").is_none() {
            return None;
        }
        let field = |name| match record.field(name) {
            Some(v) if !v.is_missing() && inv.hides(name) => Value::NOT_KEPT,
            Some(v) => v.clone(),
            None => Value::MISSING,
        };
        let cmd = named.iter().find(|(name, _)| *name == "cmd");
        Some(Box::new(FailedProcess {
            machine: machine.map(str::to_owned),
            cmd: cmd.map_or(Value::MISSING, |(_, v)| v.clone()),
            exit_code: field("exitCode"),
            stdout: field("stdout"),
            stderr: field("stderr"),
        }))
    }

    /// The failure that a dry run let pass, as the event of `inv` reports
    /// it: that of the operation, or the first one inside it. An operation
    /// that is a module reports it at the invocation, as it does with a
    /// failure that ends it.
    fn passed(
        &self,
        inv: &Invocation,
        own: Option<Failure<Shown>>,
        inside: Option<RunError>,
    ) -> Option<RunError> {
        let here = self.position(inv.pos);
        let mut error = match own {
            Some(f) => RunError {
                code: f.code,
                message: f.message,
                at: Some(here.clone()),
                frames: Vec::new(),
                inside: None,
                process: None,
            },
            None => inside?,
        };
        if matches!(&inv.body, Body::Module(m) if m.operation) {
            let at = error.at.replace(here.clone());
            error.inside = error.inside.or(at);
        }
        Some(error)
    }

    /// Steps 2 to 4 of execution.md, section 2: the title, the policies,
    /// and the arguments with the limits of the contract or the defaults
    /// of the module. The deadline counts from `found`, the moment when the
    /// guard was found true.
    #[allow(clippy::type_complexity)] // The three parts of a binding, once.
    fn binding<'p>(
        &mut self,
        inv: &'p Invocation,
        step: &Frame<'_>,
        found: i64,
        control: &Control,
        title: &mut Option<String>,
    ) -> Result<(Bound, Bind, Vec<(&'p str, Value)>), Fault> {
        let not_started = |engine: &Engine<'_, '_>, e| engine.fault(e, Progress::NotStarted);
        // An unknown title leaves the step without one (dry-run.md,
        // section 3.3).
        if let Some(expr) = &inv.title {
            let value = self.eval(expr, step).map_err(|e| not_started(self, e))?;
            *title = value.as_str().map(str::to_owned);
        }
        let (mut bound, timeout, policies_known) =
            self.policies(inv, step).map_err(|e| not_started(self, e))?;
        // Inside an operation that is a module, only a policy gives a
        // deadline (language.md, section 13.16).
        let timeout = match (&inv.body, timeout) {
            (_, Some(t)) => Some(t),
            (_, None) if control.quiet => None,
            (Body::Op(op), None) => op.info().timeout,
            (Body::Module(m), None) if m.operation => match &m.timeout {
                None => Some(DEFAULT_TIMEOUT),
                Some(expr) => {
                    let value = self.eval(expr, step).map_err(|e| not_started(self, e))?;
                    Some(value.as_duration().unwrap_or(DEFAULT_TIMEOUT))
                }
            },
            (_, None) => None,
        };
        bound.deadline = timeout.map(|t| found.saturating_add(t));

        let mut named: Vec<(&'p str, Value)> = Vec::with_capacity(inv.args.len());
        let bind = match &inv.body {
            Body::Op(op) => {
                let info = op.info();
                let mut args = Args::new(info.args.len()).private(self.hidden());
                let mut known = policies_known;
                for arg in &inv.args {
                    let value = self
                        .eval(&arg.expr, step)
                        .map_err(|e| not_started(self, e))?;
                    known &= value.kind() != Kind::Unknown;
                    let shown = if self.hidden() {
                        Value::NOT_KEPT
                    } else {
                        arg.shown(&value)
                    };
                    named.push((info.args[arg.index], shown));
                    args.bind(arg, value);
                }
                if let Err(bad) = check_known(*op, &args) {
                    let pos = inv
                        .args
                        .iter()
                        .find(|a| a.index == bad.index)
                        .map_or(inv.pos, |a| a.expr.pos);
                    return Err(self.fault_at(
                        Code::INVALID_ARGUMENT,
                        pos,
                        bad.message
                            .for_step(self.level(args.level()), self.hidden()),
                        Progress::NotStarted,
                    ));
                }
                // An operation with an unknown argument or policy is left
                // out (dry-run.md, section 3.3).
                let wanted = self.env.mode.action(info, op.read_only(&args));
                let action = if known { wanted } else { Action::LeaveOut };
                Bind::Op {
                    args,
                    action,
                    known,
                    wanted,
                }
            }
            Body::Module(m) => {
                // The arguments in the frame of the step, then the defaults
                // in the frame of the module. A Missing value leaves its
                // parameter unbound.
                let mut values = vec![None; m.params.len()];
                // The level of each value: that of its argument, or else that
                // of the default.
                let default = |p: &Param| p.default.as_ref().map_or(Level::Public, |d| d.level);
                let mut levels: Vec<Level> = m.params.iter().map(default).collect();
                for arg in &inv.args {
                    let value = self
                        .eval(&arg.expr, step)
                        .map_err(|e| not_started(self, e))?;
                    if !value.is_missing() {
                        values[arg.index] = Some(value);
                        levels[arg.index] = arg.expr.level;
                    }
                }
                let mut frame = Frame::root(m.seq.slots);
                self.bind(&m.params, &mut frame, values).map_err(|e| {
                    let fault = not_started(self, e);
                    self.leave(inv, fault)
                })?;
                // A secret of the module is never shown, whatever the caller
                // bound (secrets.md, section 6).
                let private = self.hidden();
                named.extend(m.params.iter().zip(levels).map(|(p, level)| {
                    let value = frame.get(0, p.slot);
                    let hidden = private || p.secret || !level.is_public();
                    let shown = if hidden && !value.is_missing() {
                        Value::NOT_KEPT
                    } else {
                        value.clone()
                    };
                    (p.name.as_str(), shown)
                }));
                // The rows of the kind `session` at the top of the sequence
                // belong to the binding of the invocation, with the `value`
                // rows between them: they run once, before `started`
                // (design/runtime.md, section 13.18).
                let top = m
                    .seq
                    .steps
                    .iter()
                    .take_while(|s| matches!(s, Step::Value { .. } | Step::Session(_)))
                    .count();
                let from = m.seq.steps[..top]
                    .iter()
                    .rposition(|s| matches!(s, Step::Session(_)))
                    .map_or(0, |last| last + 1);
                let mut settings = Vec::new();
                for s in &m.seq.steps[..from] {
                    let bound = match s {
                        Step::Value { slot, expr } => {
                            self.eval(expr, &frame).map(|value| frame.set(*slot, value))
                        }
                        Step::Session(binding) => match m.seq.sessions[binding.row].ty {
                            Some(ty) => self
                                .settings(ty, binding, &frame)
                                .map(|s| settings.push((binding.row, s))),
                            None => Ok(()),
                        },
                        Step::Invoke(_) | Step::Match(_) => unreachable!("the top holds rows"),
                    };
                    bound.map_err(|e| {
                        let fault = not_started(self, e);
                        self.leave(inv, fault)
                    })?;
                }
                Bind::Module {
                    frame,
                    settings,
                    from,
                }
            }
            // A group without `each` evaluates `concurrency` and
            // `maxFailures` for its steps, after its policies.
            Body::Group(_) if inv.each.is_none() => match self.limits(inv, step)? {
                Some(limits) => Bind::Group(limits),
                None => Bind::Unknown,
            },
            Body::Group(_) => Bind::Group(Limits::ONE),
        };
        Ok((bound, bind, named))
    }

    /// Step 3 of execution.md, section 2: the policies in the order of the
    /// source, except `changedWhen` and `failedWhen`. A value outside its
    /// limits is `RCL4005` at the value. Gives the policy `timeout` apart,
    /// and whether every policy is known. An unknown policy is left out
    /// (dry-run.md, section 3.3).
    fn policies(
        &mut self,
        inv: &Invocation,
        step: &Frame<'_>,
    ) -> Result<(Bound, Option<i64>, bool), Refused> {
        let mut known = true;
        let mut timeout = None;
        let mut bound = Bound {
            attempts: 1,
            delay: 0,
            allow_fail: false,
            deadline: None,
        };
        for (policy, expr) in &inv.policies {
            if matches!(policy, Policy::ChangedWhen | Policy::FailedWhen) {
                continue;
            }
            let value = self.eval(expr, step)?;
            if value.kind() == Kind::Unknown {
                known = false;
                continue;
            }
            let outside = |message: &'static str| Refused {
                code: Code::INVALID_ARGUMENT,
                pos: expr.pos,
                message: message.into(),
            };
            match policy {
                Policy::Timeout => {
                    let t = value.as_duration().expect("timeout is a duration");
                    if t <= 0 {
                        return Err(outside("the policy timeout must be above 0s"));
                    }
                    timeout = Some(t);
                }
                Policy::Attempts => {
                    let n = value.as_int().expect("attempts is an int");
                    if n < 1 {
                        return Err(outside("the policy attempts must be at least 1"));
                    }
                    bound.attempts = n;
                }
                Policy::Delay => {
                    let d = value.as_duration().expect("delay is a duration");
                    if d < 0 {
                        return Err(outside("the policy delay must not be negative"));
                    }
                    bound.delay = d;
                }
                Policy::AllowFail => {
                    bound.allow_fail = value.as_bool().expect("allowFail is a bool");
                }
                Policy::ChangedWhen | Policy::FailedWhen => {}
            }
        }
        Ok((bound, timeout, known))
    }

    /// The condition `policy` of the invocation, evaluated with the result
    /// `r` of the try in the slot `result` of the frame of the step. The
    /// value can be unknown in a dry run.
    fn condition(
        &mut self,
        inv: &Invocation,
        policy: Policy,
        step: &mut Frame<'_>,
        r: Value,
    ) -> Option<Result<Value, Refused>> {
        let (_, expr) = inv.policies.iter().find(|(p, _)| *p == policy)?;
        step.set(RESULT_SLOT, r);
        Some(self.eval(expr, step))
    }

    /// Whether another try is safe after a try whose outcome is unknown.
    fn safe_to_repeat(&self, inv: &Invocation, bind: &Bind) -> bool {
        match (&inv.body, bind) {
            (Body::Op(op), Bind::Op { args, .. }) => op.safe_to_repeat(args),
            _ => false,
        }
    }

    /// Whether the invocation only reads, so that its `changed` is always
    /// false.
    fn read_only(&self, inv: &Invocation, bind: &Bind) -> bool {
        match (&inv.body, bind) {
            (Body::Op(op), Bind::Op { args, .. }) => op.read_only(args),
            _ => false,
        }
    }

    /// Why a wait of a try under `control` ends now, whose earliest deadline
    /// is `limit`: `RCL5003` or `RCL5004`, or `None` to go on.
    fn wait_ended(&self, limit: Option<i64>, control: &Control) -> Option<Code> {
        let passed = limit.is_some_and(|limit| self.now() >= limit);
        self.stop_of(control)
            .or_else(|| passed.then_some(Code::TIMEOUT))
    }

    /// One try: the operation on `target`, the machine of its session, or
    /// a run of the sequence of the module or of the group.
    #[allow(clippy::too_many_arguments)] // What a try needs from its execution.
    fn perform(
        &mut self,
        inv: &Invocation,
        shape: &Shape<'_>,
        bind: &Bind,
        named: &[(&str, Value)],
        title: Option<&str>,
        attempt: u32,
        tries: Option<&Arc<Tries>>,
        bound: &Bound,
        limit: Option<i64>,
        step: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        places: &Places,
        target: &dyn Machine,
        machine: Option<&str>,
        ready: Option<&Ready>,
    ) -> TryEnd {
        let at = self.position(inv.pos).clone();
        let info = step_info(shape, &at, control, machine, title);
        if !control.quiet {
            let time = self.env.clock.now();
            let manages = managed(inv, named);
            self.env.event(&Event::Started {
                time,
                step: info,
                attempt,
                args: named,
                manages: &manages,
            });
        }
        match (&inv.body, bind) {
            (Body::Op(op), Bind::Op { action, wanted, .. }) if *action == Action::LeaveOut => {
                TryEnd::left_out(op.info(), *wanted)
            }
            (Body::Op(op), Bind::Op { args, action, .. }) => {
                let clock = self.env.clock;
                let mut sink = self.env.locked();
                let mut pieces = (!control.quiet && sink.wants_output())
                    .then(|| Pieces::new(&mut sink, clock, info, attempt));
                // No piece of a stream whose field is sensitive is reported
                // (secrets.md, section 7).
                let private = self.hidden();
                let hidden = |stream: Stream| {
                    let field = match stream {
                        Stream::Stdout => "stdout",
                        Stream::Stderr => "stderr",
                    };
                    private || inv.sensitive.iter().any(|f| f == field)
                };
                let (hide_stdout, hide_stderr) = (hidden(Stream::Stdout), hidden(Stream::Stderr));
                let mut output = |stream: Stream, bytes: &[u8]| {
                    let hide = match stream {
                        Stream::Stdout => hide_stdout,
                        Stream::Stderr => hide_stderr,
                    };
                    if let Some(p) = &mut pieces
                        && !hide
                    {
                        p.take(stream, bytes);
                    }
                };
                let cleanup_clock = InCleanup(clock);
                let try_clock: &dyn Clock = if control.after_cancel() {
                    &cleanup_clock
                } else {
                    clock
                };
                // A session whose type performs one operation at a time is
                // held for the try (sessions.md, section 2.3).
                let wait = (clock, limit, control.after_cancel());
                let _held = match places.target.as_ref().filter(|_| op.needs_session()) {
                    None => None,
                    Some(s) => match s.exclusive(wait, &|| self.wait_ended(limit, control)) {
                        Ok(held) => held,
                        Err(code) => return waited(code, &s.name),
                    },
                };
                // A machine that answers per operation, such as the scripted
                // host, gets the operation of the try.
                let contract = op.info();
                let watch = Watch {
                    clock: try_clock,
                    deadline: limit,
                };
                let scope = OpScope {
                    name: contract.event_name(),
                    names: contract.args,
                    values: args.values(),
                };
                let scoped = target.scoped(scope);
                let need = || Need {
                    watch,
                    control,
                    step: control.operation().unwrap_or(info),
                    still: false,
                    since: Cell::new(None),
                    stood: Cell::new(0),
                };
                let streams = TryStreams {
                    engine: &*self,
                    target: places.target.as_ref(),
                    need: need(),
                    lost: Arc::new(AtomicBool::new(false)),
                };
                let session = places
                    .target
                    .as_ref()
                    .filter(|s| !s.on_program())
                    .map(|session| Target::new(self, session, need(), scope, ready.cloned()));
                let mut cx = OpCx {
                    clock: try_clock,
                    machine: scoped.as_deref().unwrap_or(target),
                    deadline: limit,
                    output: &mut output,
                    dry_run: self.env.mode.dry_run(),
                    terminal: self.env.terminal,
                    streams: &streams,
                    sensitive: !inv.sensitive.is_empty() || self.hidden(),
                    session: session.as_ref().map(|s| s as &dyn SystemSession),
                    without: self.env.settings.without,
                };
                let (mut outcome, diff) = match action {
                    Action::Compare => op.compare(&mut cx, args),
                    _ => (op.perform(&mut cx, args), None),
                };
                if let Some(p) = pieces {
                    p.finish();
                }
                // A warning belongs to no step, so a quiet control reports
                // it too. Its text names the step (events.md, section 7).
                let level = self.level(quotable(inv, args));
                for warning in std::mem::take(&mut outcome.warnings) {
                    let message =
                        say!("{}: {}", public(&at), warning).for_step(level, self.hidden());
                    sink.event(&Event::Warning {
                        time: clock.now(),
                        message: &message,
                    });
                }
                // A try that the stop of its control ended fails with the
                // code of that stop.
                if let Some(f) = &mut outcome.failure
                    && f.code == Code::TIMEOUT
                    && let Some(code) = self.stop_of(control)
                {
                    f.code = code;
                }
                let mut end = TryEnd::of(outcome, level, self.hidden());
                end.stream_lost = streams.lost.load(Ordering::SeqCst);
                end.waited = session.as_ref().and_then(Target::waited);
                // A comparison that found a change, or cannot tell, leaves
                // the change out (dry-run.md, section 5.2).
                if *action == Action::Compare && end.failure.is_none() {
                    // Null: the calls cannot tell before the run.
                    if end.changed == Change::Null {
                        end.changed = Change::Unknown;
                    }
                    if end.changed != Change::False {
                        end.state = Some(StepState::Planned);
                    }
                    // An output that the comparison cannot give, such as
                    // that of `random.string` without a file, is unknown.
                    if end.output.is_missing() {
                        end.output = Value::UNKNOWN;
                    }
                    // A content that is not public has no diff (tool.md,
                    // section "Dry run").
                    let public = (0..args.values().len()).all(|i| args.public(i));
                    end.diff = diff.filter(|_| public);
                }
                end
            }
            (
                Body::Module(m),
                Bind::Module {
                    frame: template,
                    settings,
                    from,
                },
            ) => {
                // The module runs on the session of its `target` row, or on
                // the target of its control.
                let target = places
                    .target
                    .clone()
                    .unwrap_or_else(|| Arc::clone(control.target()));
                let around = self.around(inv, shape, attempt);
                let inside = tries.map(|tries| control.with_tries(Arc::clone(tries)));
                let outer = inside.as_ref().unwrap_or(control);
                let inner = if m.operation {
                    outer.quiet(
                        Composed {
                            step: around,
                            name: shape.operation.to_owned(),
                            title: title.map(str::to_owned),
                        },
                        shape.own_key,
                    )
                } else {
                    outer.deeper(around, shape.own_key)
                };
                let inner = inner
                    .with_deadline(bound.deadline)
                    .with_target(Arc::clone(&target));
                // An invocation of an operation with `once: session` gives
                // the result that the connection of its session keeps
                // (design/runtime.md, section 13.18). Two of them on one
                // session run one after the other.
                let key = Arc::as_ptr(&m.seq) as usize;
                let _once = if m.once {
                    let wait = (self.env.clock, limit, control.after_cancel());
                    match target.once(key, wait, &|| self.wait_ended(limit, control)) {
                        Ok(held) => Some(held),
                        Err(code) => return waited(code, &target.name),
                    }
                } else {
                    None
                };
                if m.once
                    && let Some(ready) = target.current()
                    && let Some(kept) = target
                        .kept(&ready)
                        .lock()
                        .ok()
                        .and_then(|k| k.get(&key).cloned())
                {
                    return TryEnd {
                        output: kept.output,
                        ..TryEnd::new(None, kept.changed)
                    };
                }
                let mut frame = template.clone();
                let sessions = self.make_sessions(
                    &m.seq.sessions,
                    None,
                    &target,
                    &Steps::Session(Arc::clone(&target)),
                    &places.using,
                );
                for (row, bound) in settings {
                    sessions[*row].bind(bound.clone());
                }
                let around = self.around;
                if m.operation && !inv.sensitive.is_empty() {
                    self.around = Level::Sensitive;
                }
                let end = self.sequence_from(
                    &m.seq,
                    *from,
                    &mut frame,
                    None,
                    &inner,
                    Limits::ONE,
                    sessions,
                    AtEnd {
                        close: Which::All,
                        handlers: Handlers::of(inv, &m.seq),
                    },
                );
                self.around = around;
                // A run that left work out in a dry run keeps nothing.
                if m.once
                    && !end.tally.left_out
                    && let Ok(output) = &end.result
                    && let Some(ready) = target.current()
                    && let Ok(mut kept) = target.kept(&ready).lock()
                {
                    kept.insert(
                        key,
                        Kept {
                            output: output.clone(),
                            changed: end.tally.changed,
                        },
                    );
                }
                // An operation that is a module keeps the result of a try
                // that ended, as every operation does.
                self.ended(end, bound.deadline.filter(|_| !m.operation))
            }
            (Body::Group(seq), Bind::Group(limits)) => {
                let mut frame = Frame::child(step, seq.slots);
                let inside = tries.map(|tries| control.with_tries(Arc::clone(tries)));
                let mut inner = inside
                    .as_ref()
                    .unwrap_or(control)
                    .deeper(self.around(inv, shape, attempt), shape.own_key)
                    .with_deadline(bound.deadline);
                if let Some(on) = &places.on {
                    inner = inner.with_target(Arc::clone(on));
                }
                // The undeclared sessions of the steps are closed when the
                // steps end, before the hooks of the group.
                let end = self.sequence_in(
                    seq,
                    &mut frame,
                    Some(scope),
                    &inner,
                    *limits,
                    places.group.clone(),
                    AtEnd {
                        close: Which::Undeclared,
                        handlers: Handlers::of(inv, seq),
                    },
                );
                self.ended(end, bound.deadline)
            }
            _ => unreachable!("the binding fits the body"),
        }
    }

    /// The sessions of one execution of `inv`, a step of the sequence whose
    /// run is `scope` (design/runtime.md, section 13.17).
    fn places(&self, inv: &Invocation, scope: &Scope<'_>, control: &Control) -> Places {
        let at = |addr: SessionAddr| self.session_at(addr, scope, control);
        match &inv.body {
            Body::Op(op) if op.info().host => Places {
                target: Some(at(inv.target.unwrap_or(SessionAddr::Target))),
                ..Places::default()
            },
            Body::Op(_) => Places::default(),
            Body::Module(_) => Places {
                target: inv.target.map(at),
                using: inv.using.iter().map(|a| at(*a)).collect(),
                ..Places::default()
            },
            Body::Group(seq) => {
                let steps = match inv.on {
                    Some(SessionAddr::Own(index)) => Steps::Own(index),
                    Some(addr) => Steps::Session(at(addr)),
                    None => Steps::Session(Arc::clone(control.target())),
                };
                let group =
                    self.make_sessions(&seq.sessions, Some(scope), control.target(), &steps, &[]);
                let on = match steps {
                    _ if inv.on.is_none() => None,
                    Steps::Own(index) => Some(Arc::clone(&group[index])),
                    Steps::Session(session) => Some(session),
                };
                Places {
                    group,
                    on,
                    ..Places::default()
                }
            }
        }
    }

    /// Closes the managed sessions of the steps of a group, after its
    /// hooks.
    fn close_group(&self, inv: &Invocation, places: &Places) {
        if let Body::Group(seq) = &inv.body {
            self.close_sessions(&seq.sessions, &places.group, Which::Managed);
        }
    }

    /// The end of a run of the sequence of a group or a module invocation
    /// as the end of its try. When the `deadline` of the owner has passed
    /// and no step of the sequence would start next, the owner fails with
    /// `RCL5003` at its head (rnclang/rnclang#221).
    fn ended(&self, end: SeqEnd, deadline: Option<i64>) -> TryEnd {
        if end.result.is_ok() && deadline.is_some_and(|d| d <= self.now()) {
            let progress = if end.tally.started {
                Progress::Completed
            } else {
                Progress::NotStarted
            };
            return TryEnd {
                given: end.given,
                fixed: end.tally.fixed,
                running: end.tally.running,
                canceled: end.tally.canceled,
                ..TryEnd::failed(
                    stated(Code::TIMEOUT, progress, "the deadline passed"),
                    end.tally.changed,
                )
            };
        }
        TryEnd::ended(end)
    }

    /// A failure that leaves the sequence of a module or of a group. An
    /// invocation of a module adds its position to the frames of the
    /// failure. An operation that is a module reports it at the invocation,
    /// and keeps the innermost position inside the module as a detail of the
    /// error. The message does not change: a scenario can read it
    /// (language.md, section 13.16).
    fn leave(&self, inv: &Invocation, mut fault: Fault) -> Fault {
        let here = self.position(inv.pos).clone();
        match &inv.body {
            Body::Module(m) if m.operation => {
                let at = fault.at.replace(here);
                fault.inside = fault.inside.or(at.map(Box::new));
                fault.frames.clear();
            }
            Body::Module(_) => fault.frames.push(here),
            Body::Op(_) | Body::Group(_) => {}
        }
        fault
    }

    /// Steps 7 and 8: `on failure` after a failure, then `always`, each in a
    /// frame inside the frame of the step, where `result` is the result as
    /// it will be published. A hook of an execution whose control is
    /// stopped runs under a cleanup control. Gives the failure of the first
    /// hook step that failed.
    #[allow(clippy::too_many_arguments)] // What a hook needs from its execution.
    ///
    /// `ran` is the end of a cleanup that ran inside the execution. Gives
    /// also the end of the cleanup that ran so far, for the failure to
    /// carry outward.
    fn hooks(
        &mut self,
        inv: &Invocation,
        shape: &Shape<'_>,
        step: &mut Frame<'_>,
        result: &Value,
        failed: bool,
        mut ran: Option<i64>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
        outside: Level,
    ) -> (Option<Fault>, Option<i64>) {
        let on_failure = inv.on_failure.as_ref().filter(|_| failed);
        if on_failure.is_none() && inv.always.is_none() {
            return (None, ran);
        }
        let own = std::mem::replace(&mut self.around, outside);
        step.set(RESULT_SLOT, result.clone());
        let earliest = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut first = None;
        for seq in [on_failure, inv.always.as_ref()].into_iter().flatten() {
            let now = self.now();
            let hook = match self.stop_of(control) {
                Some(_) => control.for_cleanup(
                    now,
                    self.env.settings.cleanup,
                    ran,
                    self.env.clock.cancellation(),
                ),
                None => control.clone(),
            }
            .deeper(self.around(inv, shape, 1), shape.own_key);
            ran = earliest(ran, hook.cleanup());
            let mut frame = Frame::child(step, seq.slots);
            let end = self.sequence(seq, &mut frame, Some(scope), &hook);
            tally.merge(end.tally);
            if let Err(fault) = end.result {
                ran = earliest(ran, fault.cleanup);
                // A hook step that the cancellation ended gives the error
                // of the run, also after an earlier failure of a hook.
                // Any failure comes before a request for a restart, and the
                // first of two requests stays.
                if first
                    .as_ref()
                    .is_none_or(|f: &Fault| f.asks_restart() && !fault.asks_restart())
                    || (self.canceled_hook(Some(fault.clone())).is_some()
                        && self.canceled_hook(first.clone()).is_none())
                {
                    first = Some(fault);
                }
            }
        }
        self.around = own;
        (first, ran)
    }

    /// Reports the end of an execution, unless its control is quiet.
    /// `machine` is the machine of the last try of an operation of `host`.
    #[allow(clippy::too_many_arguments)] // The fields of the event.
    fn finished(
        &mut self,
        inv: &Invocation,
        shape: &Shape<'_>,
        control: &Control,
        title: Option<&str>,
        machine: Option<&str>,
        attempt: u32,
        result: &Value,
        fault: Option<&Fault>,
        dry: DryEnd<'_>,
    ) {
        if control.quiet {
            return;
        }
        let time = self.env.clock.now();
        let at = self.position(inv.pos).clone();
        let private = self.hidden();
        let shown = redact_fields(result, |name| {
            inv.hides(name) || (private && !is_common(name))
        });
        let error = fault.map(|f| f.clone().into_run_error());
        self.env.event(&Event::Finished {
            time,
            step: step_info(shape, &at, control, machine, title),
            attempt,
            result: shown.as_ref().unwrap_or(result),
            error: error.as_ref(),
            dry,
        });
    }
}

/// Whether every result has the field `name`. Such a field is always public
/// (secrets.md, section 3).
fn is_common(name: &str) -> bool {
    sequence_result()
        .index(name)
        .is_some_and(|i| i < op::COMMON_FIELDS)
}

/// The result as the event `finished` shows it: each field that `hidden`
/// names and that holds a value is redacted (secrets.md, sections 3 and 7).
/// `None` if no field changes.
fn redact_fields(result: &Value, hidden: impl Fn(&str) -> bool) -> Option<Value> {
    let record = result.as_record()?;
    let ty = record.ty();
    if !ty.fields().iter().any(|name| hidden(name.as_str())) {
        return None;
    }
    let fields: Vec<Value> = ty
        .fields()
        .iter()
        .enumerate()
        .map(|(i, name)| match record.get(i) {
            Some(v) if !v.is_missing() && hidden(name.as_str()) => Value::NOT_KEPT,
            Some(v) => v.clone(),
            None => Value::MISSING,
        })
        .collect();
    Some(Value::record(ty, fields))
}

/// The fields of the events of an execution. `machine` is the machine of
/// the session of an operation of `host`, if it is ready.
fn step_info<'a>(
    shape: &Shape<'a>,
    at: &'a Position,
    control: &'a Control,
    machine: Option<&'a str>,
    title: Option<&'a str>,
) -> StepInfo<'a> {
    StepInfo {
        module: shape.module,
        group: shape.group,
        composed: shape.composed,
        title,
        machine: machine.filter(|_| shape.host),
        index: shape.index,
        key: shape.key,
        ..StepInfo::new(at, shape.operation, control.path())
    }
}

/// What the invocation manages, with the values that its event shows.
fn managed<'a>(inv: &'a Invocation, named: &[(&str, Value)]) -> Vec<Managed<'a>> {
    let value = |name: &str| named.iter().find(|(n, _)| *n == name);
    let shown = |name: &str| value(name).map(|(_, v)| v.clone());
    match &inv.body {
        Body::Op(op) => {
            let info = op.info();
            let manages = info.manages.as_ref();
            manages.map(|m| m.things(|i| shown(info.args[i])))
        }
        Body::Module(module) => {
            let manages = module.manages.as_ref();
            manages.map(|m| m.things(|i| shown(&module.params[i].name)))
        }
        _ => None,
    }
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_is_never_tried_again() {
        for code in [Code::TIMEOUT, Code::CANCELED, Code::EXPLICIT_FAILURE] {
            assert!(!retried(code), "{code}");
        }
        assert!(retried(Code::UNACCEPTED_EXIT_CODE));
    }

    #[test]
    fn a_failure_that_stays_the_same_is_not_tried_again() {
        for (code, again) in [
            (Code::FORWARDING_REFUSED, false),
            (Code::SERVER_NOT_TRUSTED, false),
            (Code::DIGEST_MISMATCH, false),
            (Code::SERVER_UNREACHABLE, true),
            (Code::UNACCEPTED_STATUS, true),
            (Code::TRANSFER_INTERRUPTED, true),
        ] {
            assert_eq!(retried(code), again, "{code}");
        }
    }

    #[test]
    fn a_sequence_has_one_layout() {
        let ty = sequence_result();
        assert_eq!(ty.len(), COMMON_FIELDS + 1);
        assert_eq!(ty.index("output"), Some(COMMON_FIELDS));
    }
}

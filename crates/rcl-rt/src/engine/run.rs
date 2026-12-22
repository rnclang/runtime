//! One run of a scenario: binding the parameters, the runs of sequences
//! with their handlers and outputs, and `match` steps.

use std::sync::{Mutex, PoisonError};

use crate::clock::{Clock, Timestamp};
use crate::diag::{Code, EvalError, Pos};
use crate::engine::control::Control;
use crate::engine::mode::Mode;
use crate::engine::op::{self, Progress};
use crate::engine::repeat::Limits;
use crate::engine::{
    Cx, Expr, Frame, Handler, Match, Notify, Param, Program, STEP_SLOTS, Sequence, Step, Stop,
    sequence_result,
};
use crate::event::{Event, Position, RunError, RunStatus, Sink};
use crate::host::Machine;
use crate::ops;
use crate::terminal::Terminal;
use crate::value::{RecordType, StrRef, Value, notation};

/// The time limit of a cleanup without a setting: 30 seconds (execution.md,
/// section 8).
pub const CLEANUP_LIMIT: i64 = 30 * 1_000_000_000;

/// The settings of the engine for a run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Settings {
    /// Every handler counts as notified when its scope starts: the option
    /// `--run-handlers` (language.md, section 27.7).
    pub run_handlers: bool,
    /// The time limit of a cleanup in nanoseconds: how long hooks may run
    /// after a deadline around them has passed.
    pub cleanup: i64,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            run_handlers: false,
            cleanup: CLEANUP_LIMIT,
        }
    }
}

/// What a run needs from its caller.
pub struct Env<'a> {
    /// The clock that measures durations and stamps events.
    pub clock: &'a dyn Clock,
    /// The receiver of the events.
    pub sink: &'a mut dyn Sink,
    /// The mode of the run.
    pub mode: &'a dyn Mode,
    /// The target of the entry scenario: the machine that an operation of
    /// `host` works on when it names no session.
    pub target: &'a dyn Machine,
    /// The settings of the engine.
    pub settings: Settings,
    /// The terminal that prompts ask on (operations.md, section 5.1).
    pub terminal: &'a dyn Terminal,
    /// When the run started, and its id: the record `run`.
    pub run: RunInfo,
}

/// The values of the predeclared record `run` (language.md, section 6.4):
/// when the run started, and the id of the run. The record of the run has
/// both (tool.md, "The record of a run").
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RunInfo {
    /// The moment at which the run started.
    pub started: Timestamp,
    /// The id: 1 to 64 lower-case ASCII letters, digits and hyphens, not
    /// starting with a hyphen.
    pub id: String,
}

/// The fields of the record `run`, in their order (docs/abi.md,
/// `rcl_run_record`).
static RUN_FIELDS: [StrRef; 2] = [StrRef::new("started"), StrRef::new("id")];

static RUN_TYPE: RecordType = RecordType::new("run", &RUN_FIELDS);

impl RunInfo {
    /// A run that starts now on `clock`, with a random UUID of version 4 in
    /// lower case as its id (tool.md, "The file").
    pub fn start(clock: &dyn Clock) -> std::io::Result<RunInfo> {
        let mut bytes = [0u8; 16];
        crate::secure::random(&mut bytes)?;
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let mut id = String::with_capacity(36);
        for (i, b) in bytes.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                id.push('-');
            }
            id.push_str(&format!("{b:02x}"));
        }
        Ok(RunInfo {
            started: clock.now(),
            id,
        })
    }

    /// The record `run` as a value.
    pub fn value(&self) -> Value {
        Value::record(
            &RUN_TYPE,
            vec![
                Value::datetime(self.started.secs, self.started.nanos).unwrap_or(Value::NULL),
                Value::str(&self.id),
            ],
        )
    }
}

/// The end of a run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunResult {
    /// Whether the run succeeded.
    pub status: RunStatus,
    /// The error of a failed run.
    pub error: Option<RunError>,
    /// The output of the scenario after a run that succeeded, if the
    /// scenario declares one.
    pub output: Option<Value>,
    /// The duration of the run, in nanoseconds.
    pub duration: i64,
}

/// Runs the entry scenario of `program`.
///
/// `args` holds one entry for each parameter of the scenario, in the order
/// of its table: the value that the caller gives, or `None` for the default.
/// The command line of the scenario has already checked them.
///
/// # Panics
///
/// If `args` does not have one entry for each parameter, or a parameter has
/// neither a value nor a default. The caller checks both before a run.
pub fn run(program: &Program, env: &mut Env<'_>, args: Vec<Option<Value>>) -> RunResult {
    let start = env.clock.elapsed();
    let shared = Shared {
        program,
        clock: env.clock,
        mode: env.mode,
        target: env.target,
        settings: env.settings,
        terminal: env.terminal,
        run: env.run.value(),
        sink: Mutex::new(&mut *env.sink),
        unknown_position: Position::new("", 0, 0),
    };
    let mut engine = Engine::new(&shared);
    let scenario = &program.scenario;
    assert_eq!(
        args.len(),
        scenario.params.len(),
        "a run needs one argument for each parameter"
    );
    let mut frame = Frame::root(scenario.seq.slots);
    let result = match engine.bind(&scenario.params, &mut frame, args) {
        Err(e) => Err(engine.fault(e, Progress::NotStarted).into_run_error()),
        Ok(()) => {
            let end = engine.sequence(&scenario.seq, &mut frame, None, &Control::default());
            end.result
                .map(|output| scenario.seq.output.as_ref().map(|_| output))
                .map_err(Fault::into_run_error)
        }
    };
    let duration = engine.env.clock.elapsed() - start;
    let (status, error, output) = match result {
        Ok(output) => (RunStatus::Success, None, output),
        Err(error) => (RunStatus::Failed, Some(error), None),
    };
    let time = engine.env.clock.now();
    engine.env.event(&Event::End {
        time,
        status,
        duration,
        error: error.as_ref(),
    });
    RunResult {
        status,
        error,
        output,
        duration,
    }
}

/// What the threads of a run share. Everything here is read only, except
/// the sink, which takes one event at a time.
pub(super) struct Shared<'r> {
    pub program: &'r Program,
    pub clock: &'r dyn Clock,
    pub mode: &'r dyn Mode,
    pub target: &'r dyn Machine,
    pub settings: Settings,
    pub terminal: &'r dyn Terminal,
    /// The record `run`, which expressions read.
    pub run: Value,
    sink: Mutex<&'r mut dyn Sink>,
    pub unknown_position: Position,
}

impl<'r> Shared<'r> {
    /// Passes an event to the sink. The lock keeps the events of each
    /// frame in their order (events.md).
    pub fn event(&self, event: &Event<'_>) {
        self.sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event(event);
    }

    /// The sink as a sink of its own, which takes the lock for each event.
    pub fn locked(&self) -> Locked<'_, 'r> {
        Locked(&self.sink)
    }
}

/// The sink of a run behind its lock.
pub(super) struct Locked<'s, 'r>(&'s Mutex<&'r mut dyn Sink>);

impl Sink for Locked<'_, '_> {
    fn event(&mut self, event: &Event<'_>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event(event);
    }

    fn wants_output(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wants_output()
    }
}

/// The engine on one thread: what the run shares, and a context of its
/// own for the errors of evaluation.
pub(super) struct Engine<'s, 'r> {
    pub(super) env: &'s Shared<'r>,
    pub(super) cx: Cx,
}

impl<'s, 'r> Engine<'s, 'r> {
    /// An engine for a thread of the run.
    pub fn new(env: &'s Shared<'r>) -> Engine<'s, 'r> {
        Engine {
            env,
            cx: Cx::new(env.mode.dry_run()).with_run(env.run.clone()),
        }
    }
}

/// A failure on its way outward: what the error of the run and the result
/// of every owner on the way need.
#[derive(Clone, Debug)]
pub(super) struct Fault {
    pub code: Code,
    pub message: String,
    /// Where the failure happened.
    pub at: Option<Position>,
    /// The module invocations that the failure left, from the innermost
    /// outward.
    pub frames: Vec<Position>,
    /// The outcome of the step that failed.
    pub progress: Progress,
    /// The end of the cleanup that ran on the way, if hooks ran under one.
    /// A hook that starts later on the same way never runs past it
    /// (execution.md, section 8).
    pub cleanup: Option<i64>,
}

impl Fault {
    pub fn into_run_error(self) -> RunError {
        RunError {
            code: self.code,
            message: self.message,
            at: self.at,
            frames: self.frames,
        }
    }
}

/// What the steps of a run of a sequence did, for the result of its owner
/// (language.md, section 13.14): the aggregate of `changed`, and whether a
/// step has another outcome than `notStarted`.
#[derive(Clone, Copy, Debug)]
pub(super) struct Tally {
    pub changed: Option<bool>,
    pub started: bool,
}

impl Tally {
    pub fn new() -> Tally {
        Tally {
            changed: Some(false),
            started: false,
        }
    }

    /// Adds the result of a step.
    pub fn add(&mut self, result: &Value) {
        let record = result.as_record();
        let field = |name| record.and_then(|r| r.field(name));
        // Null is unknown (language.md, section 16.3).
        let changed = field("changed").and_then(Value::as_bool);
        self.changed = aggregate(self.changed, changed);
        if field("outcome").and_then(Value::as_str) != Some(Progress::NotStarted.as_str()) {
            self.started = true;
        }
    }

    /// Adds what the steps of a nested sequence did.
    pub fn merge(&mut self, other: Tally) {
        self.changed = aggregate(self.changed, other.changed);
        self.started |= other.started;
    }

    /// The outcome of an owner whose sequence failed with `fault`.
    pub fn outcome(&self, fault: &Fault) -> Progress {
        match fault.progress {
            Progress::Unknown => Progress::Unknown,
            Progress::Completed => Progress::Completed,
            Progress::NotStarted if self.started => Progress::Completed,
            Progress::NotStarted => Progress::NotStarted,
        }
    }
}

/// The end of a run of a sequence: what its steps did, and its output or
/// its failure. The output is Missing for a sequence without one.
pub(super) struct SeqEnd {
    pub tally: Tally,
    pub result: Result<Value, Fault>,
}

/// The handlers of a run of a sequence that were notified, in the order of
/// their first notification. Steps on several threads can notify, so the
/// list has a lock.
pub(super) struct Scope<'p> {
    handlers: &'p [Handler],
    notified: Mutex<Vec<usize>>,
    parent: Option<&'p Scope<'p>>,
}

impl<'p> Scope<'p> {
    fn new(seq: &'p Sequence, parent: Option<&'p Scope<'p>>, run_handlers: bool) -> Scope<'p> {
        let notified = if run_handlers {
            (0..seq.handlers.len()).collect()
        } else {
            Vec::new()
        };
        Scope {
            handlers: &seq.handlers,
            notified: Mutex::new(notified),
            parent,
        }
    }

    /// Adds a handler to the list of its sequence, unless it is there.
    pub fn notify(&self, n: Notify) {
        let mut scope = self;
        for _ in 0..n.outward {
            scope = scope
                .parent
                .expect("a notification names a sequence around the step");
        }
        assert!(
            n.index < scope.handlers.len(),
            "a notification names a handler of its sequence"
        );
        let mut list = scope
            .notified
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !list.contains(&n.index) {
            list.push(n.index);
        }
    }

    fn get(&self, at: usize) -> Option<usize> {
        let list = self.notified.lock().unwrap_or_else(PoisonError::into_inner);
        list.get(at).copied()
    }

    fn rest(&self, from: usize) -> Vec<usize> {
        let list = self.notified.lock().unwrap_or_else(PoisonError::into_inner);
        list.get(from..).unwrap_or_default().to_vec()
    }
}

/// `changed` of several results (language.md, section 16.3): true if one
/// is true, otherwise null if one is null, otherwise false.
pub(super) fn aggregate(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, _) | (_, None) => None,
        _ => Some(false),
    }
}

impl Engine<'_, '_> {
    pub(super) fn now(&self) -> i64 {
        self.env.clock.elapsed()
    }

    /// The code of the stop of `control` now, if it is stopped.
    pub(super) fn stop_of(&self, control: &Control) -> Option<Code> {
        control.stopped(self.now(), self.env.clock.cancellation())
    }

    pub(super) fn position(&self, pos: Pos) -> &Position {
        self.env
            .program
            .position(pos)
            .unwrap_or(&self.env.unknown_position)
    }

    /// The failure of an evaluation, as it leaves the expression.
    pub(super) fn fault(&self, e: EvalError, progress: Progress) -> Fault {
        Fault {
            code: e.code,
            at: self.env.program.position(e.pos).cloned(),
            message: super::error_message(e, &self.env.program.positions),
            frames: Vec::new(),
            progress,
            cleanup: None,
        }
    }

    /// A failure with `code` at the position `pos`.
    pub(super) fn fault_at(
        &self,
        code: Code,
        pos: Pos,
        message: &str,
        progress: Progress,
    ) -> Fault {
        Fault {
            code,
            message: message.to_owned(),
            at: Some(self.position(pos).clone()),
            frames: Vec::new(),
            progress,
            cleanup: None,
        }
    }

    pub(super) fn eval(&mut self, expr: &Expr, frame: &Frame<'_>) -> Result<Value, EvalError> {
        match (expr.thunk)(&mut self.cx, frame) {
            Ok(v) => Ok(v),
            // An error of a value that is not public quotes nothing
            // (secrets.md, section 7). Its code and position stay.
            Err(Stop::Error(mut e)) if !expr.level.is_public() => {
                e.message = "the evaluation of a value that is not public failed".to_owned();
                Err(e)
            }
            Err(Stop::Error(e)) => Err(e),
            Err(Stop::Unknown) => panic!("an expression read an unknown value outside a dry run"),
        }
    }

    /// Binds the parameters of a scenario or a module in its frame: the
    /// given values, then the defaults of the others in the order of the
    /// table, each after the defaults of the parameters that it reads and
    /// that are not bound (language.md, section 13.14).
    pub(super) fn bind(
        &mut self,
        params: &[Param],
        frame: &mut Frame<'_>,
        args: Vec<Option<Value>>,
    ) -> Result<(), EvalError> {
        let mut done = vec![false; params.len()];
        for ((param, arg), done) in params.iter().zip(args).zip(&mut done) {
            if let Some(value) = arg {
                frame.set(param.slot, value);
                *done = true;
            }
        }
        for index in 0..params.len() {
            self.default_of(params, index, frame, &mut done)?;
        }
        Ok(())
    }

    fn default_of(
        &mut self,
        params: &[Param],
        index: usize,
        frame: &mut Frame<'_>,
        done: &mut [bool],
    ) -> Result<(), EvalError> {
        if done[index] {
            return Ok(());
        }
        // Marked first: the checker refuses a cycle, and a table with one
        // cannot loop.
        done[index] = true;
        let param = &params[index];
        for &read in &param.reads {
            self.default_of(params, read, frame, done)?;
        }
        let Some(default) = &param.default else {
            panic!("the parameter {} has no value and no default", param.name);
        };
        let value = self.eval(default, frame)?;
        frame.set_default(param.slot, value);
        Ok(())
    }

    /// Runs a sequence in `frame`: its steps in their order, the handlers
    /// that they notified, and its output (design/runtime.md, section
    /// 13.5). `parent` is the run of the sequence around it, where the
    /// handlers that its steps can notify are found.
    pub(super) fn sequence(
        &mut self,
        seq: &Sequence,
        frame: &mut Frame<'_>,
        parent: Option<&Scope<'_>>,
        control: &Control,
    ) -> SeqEnd {
        self.sequence_with(seq, frame, parent, control, Limits::ONE)
    }

    /// Runs a sequence whose steps run by `limits`: the sequence of a group
    /// with `concurrency`.
    pub(super) fn sequence_with(
        &mut self,
        seq: &Sequence,
        frame: &mut Frame<'_>,
        parent: Option<&Scope<'_>>,
        control: &Control,
        limits: Limits,
    ) -> SeqEnd {
        let scope = Scope::new(seq, parent, self.env.settings.run_handlers);
        let mut tally = Tally::new();
        let mut result = self.steps(&seq.steps, frame, &scope, control, &mut tally, limits);
        // The number of handlers of the list that ran or run.
        let mut next = 0;
        if result.is_ok() {
            while let Some(index) = scope.get(next) {
                let handler = &seq.handlers[index];
                // A handler that cannot start stays pending. It fails at its
                // first step, as the next step of a sequence does.
                let first = handler
                    .seq
                    .steps
                    .iter()
                    .find_map(|s| match s {
                        Step::Invoke(inv) => Some(inv.pos),
                        Step::Match(m) => Some(m.pos),
                        Step::Value { .. } => None,
                    })
                    .unwrap_or(handler.pos);
                if let Err(stop) = self.start(first, control) {
                    result = Err(stop);
                    break;
                }
                next += 1;
                let mut inner = Frame::child(frame, handler.seq.slots);
                let end = self.sequence(&handler.seq, &mut inner, Some(&scope), control);
                tally.merge(end.tally);
                if let Err(fault) = end.result {
                    result = Err(fault);
                    break;
                }
            }
        }
        if result.is_err() {
            for index in scope.rest(next) {
                self.pending(&seq.handlers[index]);
            }
        }
        let result = result.and_then(|()| match &seq.output {
            None => Ok(Value::MISSING),
            Some(expr) => self
                .eval(expr, frame)
                .map_err(|e| self.fault(e, Progress::Completed)),
        });
        SeqEnd { tally, result }
    }

    /// Reports a handler that was notified and did not run.
    fn pending(&mut self, handler: &Handler) {
        let time = self.env.clock.now();
        let at = self.position(handler.pos).clone();
        let machine = self.env.target.name().to_owned();
        self.env.event(&Event::Handler {
            time,
            at: &at,
            name: &handler.name,
            state: "pending",
            machine: &machine,
        });
    }

    /// The steps of a sequence in their order. With `concurrency` above 1,
    /// the steps between two `value` rows are a batch that runs at the same
    /// time (execution.md, section 6.1).
    fn steps(
        &mut self,
        steps: &[Step],
        frame: &mut Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
        limits: Limits,
    ) -> Result<(), Fault> {
        if limits.concurrency > 1 {
            let mut rest = steps;
            while let Some(step) = rest.first() {
                if let Step::Value { slot, expr } = step {
                    let value = self
                        .eval(expr, frame)
                        .map_err(|e| self.fault(e, Progress::NotStarted))?;
                    frame.set(*slot, value);
                    rest = &rest[1..];
                    continue;
                }
                let end = rest
                    .iter()
                    .position(|s| matches!(s, Step::Value { .. }))
                    .unwrap_or(rest.len());
                self.batch(&rest[..end], frame, scope, control, tally, limits)?;
                rest = &rest[end..];
            }
            return Ok(());
        }
        for step in steps {
            match step {
                Step::Value { slot, expr } => {
                    let value = self
                        .eval(expr, frame)
                        .map_err(|e| self.fault(e, Progress::NotStarted))?;
                    frame.set(*slot, value);
                }
                Step::Invoke(inv) => {
                    self.start(inv.pos, control)?;
                    let (result, end) = self.execute(inv, frame, scope, control, tally);
                    if let Some(slot) = inv.slot {
                        frame.set(slot, result);
                    }
                    end?;
                }
                Step::Match(m) => {
                    self.start(m.pos, control)?;
                    let (result, end) = self.select(m, frame, scope, control);
                    tally.add(&result);
                    if let Some(slot) = m.slot {
                        frame.set(slot, result);
                    }
                    end?;
                }
            }
        }
        Ok(())
    }

    /// A step starts only under a control that is not stopped. A sequence
    /// whose next step cannot start fails at that step (design/runtime.md,
    /// section 13.8).
    pub(super) fn start(&self, pos: Pos, control: &Control) -> Result<(), Fault> {
        match self.stop_of(control) {
            None => Ok(()),
            Some(code) => {
                let message = if code == Code::TIMEOUT {
                    "the deadline passed before the step started"
                } else {
                    "the run was canceled before the step started"
                };
                Err(self.fault_at(code, pos, message, Progress::NotStarted))
            }
        }
    }

    /// A `match` step (execution.md, section 7): the subject, the first
    /// case that fits, and its sequence in a frame inside the frame of the
    /// step. Gives the result of the layout `sequence`.
    pub(super) fn select(
        &mut self,
        m: &Match,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
    ) -> (Value, Result<(), Fault>) {
        let started = self.now();
        let step = Frame::child(frame, STEP_SLOTS);
        let seq = match self.choose(m, &step) {
            Ok(seq) => seq,
            Err(fault) => {
                let r = self.sequence_record(
                    Some(&fault),
                    Progress::NotStarted,
                    Some(false),
                    0,
                    started,
                    Value::MISSING,
                );
                return (r, Err(fault));
            }
        };
        let mut inner = Frame::child(&step, seq.slots);
        let end = self.sequence(seq, &mut inner, Some(scope), control);
        let (output, fault) = match end.result {
            Ok(output) => (output, None),
            Err(fault) => (Value::MISSING, Some(fault)),
        };
        let progress = fault
            .as_ref()
            .map_or(Progress::Completed, |f| end.tally.outcome(f));
        let r = self.sequence_record(
            fault.as_ref(),
            progress,
            end.tally.changed,
            1,
            started,
            output,
        );
        (r, fault.map_or(Ok(()), Err))
    }

    fn choose<'m>(&mut self, m: &'m Match, step: &Frame<'_>) -> Result<&'m Sequence, Fault> {
        let subject = self
            .eval(&m.subject, step)
            .map_err(|e| self.fault(e, Progress::NotStarted))?;
        for (pattern, seq) in &m.cases {
            let value = self
                .eval(pattern, step)
                .map_err(|e| self.fault(e, Progress::NotStarted))?;
            if ops::truth(&ops::eq(&subject, &value)) {
                return Ok(seq);
            }
        }
        match &m.otherwise {
            Some(seq) => Ok(seq),
            None => Err(self.fault_at(
                Code::NO_MATCHING_CASE,
                m.subject.pos,
                &format!("no case fits the subject {}", notation::write(&subject)),
                Progress::NotStarted,
            )),
        }
    }

    /// A result of the layout `sequence`: a failed one with the error of
    /// `fault`, or a successful one.
    pub(super) fn sequence_record(
        &self,
        fault: Option<&Fault>,
        progress: Progress,
        changed: Option<bool>,
        attempts: i64,
        started: i64,
        output: Value,
    ) -> Value {
        let status = if fault.is_some() { "failed" } else { "success" };
        let error = fault.map_or(Value::NULL, |f| op::error_value(f.code, &f.message));
        let duration = self.now() - started;
        Value::record(
            sequence_result(),
            vec![
                Value::from_static(status),
                Value::from_static(progress.as_str()),
                Value::bool(fault.is_none()),
                Value::bool(fault.is_some()),
                Value::FALSE,
                changed.map_or(Value::NULL, Value::bool),
                Value::int(attempts),
                Value::duration(duration),
                error,
                output,
            ],
        )
    }
}

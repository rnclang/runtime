//! One run of a scenario: binding the parameters, the runs of sequences
//! with their handlers and outputs, and `match` steps.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::clock::{Cancellation, Clock, Timestamp};
use crate::diag::{Code, EvalError, Pos};
use crate::engine::control::Control;
use crate::engine::deferred::{Deferred, Ended, Given, Table, add_once};
use crate::engine::mode::Mode;
use crate::engine::notified::Notified;
use crate::engine::op::{self, Diff, Progress};
use crate::engine::repeat::Limits;
use crate::engine::session::{Session, Steps, Which};
use crate::engine::shared::Lines;
use crate::engine::tries::Waiting;
use crate::engine::{
    Binding, Cx, Expr, Frame, Handler, Invocation, Level, Match, Notify, Param, Program,
    STEP_SLOTS, Sequence, Step, Stop, sequence_result,
};
use crate::event::{
    DryEnd, Event, FailedProcess, Left, Position, RunError, RunStatus, Sink, StepInfo, StepState,
};
use crate::host::Machine;
use crate::message::{Message, Shown};
use crate::ops;
use crate::say;
use crate::session::{Provider, SessionType, Settings as Bound};
use crate::terminal::Terminal;
use crate::value::{Kind, RecordType, StrRef, Value, notation};

/// The time limit of a cleanup without a setting: 30 seconds (execution.md,
/// section 8).
pub const CLEANUP_LIMIT: i64 = 30 * 1_000_000_000;

/// The settings of the engine for a run.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Settings {
    /// The handlers that count as notified when their scope starts: the
    /// option `--run-handlers` (language.md, section 27.7).
    pub run_handlers: Notified,
    /// How long an `ssh` session waits for its machine after a loss, in
    /// nanoseconds, in the place of its setting: the option
    /// `--reconnect-timeout` (sessions.md, section 6.3).
    pub reconnect: Option<i64>,
    /// The time limit of a cleanup in nanoseconds: how long hooks may run
    /// after a deadline around them has passed.
    pub cleanup: i64,
    /// The variables of the environment of the program that no process of the
    /// scenario gets. A program removes them from its environment, which a
    /// host of a library keeps.
    pub without: &'static [&'static str],
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            run_handlers: Notified::Nothing,
            reconnect: None,
            cleanup: CLEANUP_LIMIT,
            without: &[],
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
    /// The machine of the program: the machine of a session of the type
    /// `local`, which is the target of the entry scenario.
    pub target: &'a dyn Machine,
    /// Who opens the other sessions: [`Direct`](crate::session::Direct)
    /// for a program, or a scripted host (design/runtime.md, section
    /// 13.19).
    pub provider: &'a dyn Provider,
    /// The settings of the engine.
    pub settings: Settings,
    /// The terminal that prompts ask on (operations.md, section 5.1).
    pub terminal: &'a dyn Terminal,
    /// When the run started, and its id: the record `run`.
    pub run: RunInfo,
}

/// The start time and id of a run. The engine adds the mode of the
/// invocation to form the predeclared record `run` (language.md, section 6.4).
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
static RUN_FIELDS: [StrRef; 3] = [
    StrRef::new("started"),
    StrRef::new("id"),
    StrRef::new("dryRun"),
];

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
        Ok(RunInfo::with_id(clock, id))
    }

    /// A run that starts now on `clock`, with the id that its caller chose.
    pub fn with_id(clock: &dyn Clock, id: String) -> RunInfo {
        RunInfo {
            started: clock.now(),
            id,
        }
    }

    /// The record `run` for an ordinary run.
    pub fn value(&self) -> Value {
        self.value_for_mode(false)
    }

    fn value_for_mode(&self, dry_run: bool) -> Value {
        Value::record(
            &RUN_TYPE,
            vec![
                Value::datetime(self.started.secs, self.started.nanos).unwrap_or(Value::NULL),
                Value::str(&self.id),
                Value::bool(dry_run),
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
    /// What a dry run left (dry-run.md, section 4). `None` after a run.
    pub left: Option<Left>,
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
        provider: env.provider,
        settings: env.settings.clone(),
        terminal: env.terminal,
        run: env.run.value_for_mode(env.mode.dry_run()),
        sink: Mutex::new((&mut *env.sink, Left::default())),
        unknown_position: Position::new("", 0, 0),
        lines: Lines::default(),
    };
    let mut engine = Engine::new(&shared);
    let scenario = &program.scenario;
    assert_eq!(
        args.len(),
        scenario.params.len(),
        "a run needs one argument for each parameter"
    );
    let mut frame = Frame::root(scenario.seq.slots);
    // The target of the entry scenario is a session of the type `local`,
    // which no table names (design/runtime.md, section 13.17).
    let control = Control::default().with_target(Session::program("local"));
    let result = match engine.bind(&scenario.params, &mut frame, args) {
        Err(e) => Err(engine.fault(e, Progress::NotStarted).into_run_error()),
        Ok(()) => {
            let end = engine.sequence(&scenario.seq, &mut frame, None, &control);
            debug_assert!(
                end.result.is_err()
                    || end.tally.left_out == engine.env.left().is_some_and(|left| left.any()),
                "the events of a dry run count the work that its steps left"
            );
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
    let left = engine.env.left();
    let time = engine.env.clock.now();
    engine.env.event(&Event::End {
        time,
        status,
        duration,
        error: error.as_ref(),
        left,
    });
    RunResult {
        status,
        error,
        output,
        duration,
        left,
    }
}

/// What the threads of a run share. Everything here is read only, except
/// the sink, which takes one event at a time.
pub(super) struct Shared<'r> {
    pub program: &'r Program,
    pub clock: &'r dyn Clock,
    pub mode: &'r dyn Mode,
    pub target: &'r dyn Machine,
    pub provider: &'r dyn Provider,
    pub settings: Settings,
    pub terminal: &'r dyn Terminal,
    /// The record `run`, which expressions read.
    pub run: Value,
    /// The sink, and what a dry run left up to now.
    sink: Mutex<(&'r mut dyn Sink, Left)>,
    pub unknown_position: Position,
    /// The executions of the steps with `sharedLimit`.
    pub lines: Lines,
}

impl<'r> Shared<'r> {
    /// Passes an event to the sink. The lock keeps the events of each
    /// frame in their order (events.md).
    pub fn event(&self, event: &Event<'_>) {
        let mut sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        if let Event::Finished {
            step, result, dry, ..
        } = event
        {
            sink.1.add(step, result, dry);
        }
        sink.0.event(event);
    }

    /// What the dry run left up to now. `None` in a run.
    fn left(&self) -> Option<Left> {
        let sink = self.sink.lock().unwrap_or_else(PoisonError::into_inner);
        self.mode.dry_run().then_some(sink.1)
    }

    /// The sink as a sink of its own, which takes the lock for each event.
    pub fn locked(&self) -> Locked<'_, 'r> {
        Locked(&self.sink)
    }
}

/// The sink of a run behind its lock.
pub(super) struct Locked<'s, 'r>(&'s Mutex<(&'r mut dyn Sink, Left)>);

impl Sink for Locked<'_, '_> {
    fn event(&mut self, event: &Event<'_>) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .event(event);
    }

    fn wants_output(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .wants_output()
    }
}

/// The engine on one thread: what the run shares, and a context of its
/// own for the errors of evaluation.
pub(super) struct Engine<'s, 'r> {
    pub(super) env: &'s Shared<'r>,
    pub(super) cx: Cx,
    /// The level that a step gets from the property `sensitive`: that of the
    /// step itself, of a module around it, or of an operation that is a
    /// module, such as `file.line` (secrets.md, section 7). If it is not
    /// public, no message quotes anything and no event shows a value.
    pub(super) around: Level,
}

impl<'s, 'r> Engine<'s, 'r> {
    /// An engine for a thread of the run.
    pub fn new(env: &'s Shared<'r>) -> Engine<'s, 'r> {
        Engine {
            env,
            cx: Cx::new(env.mode.dry_run()).with_run(env.run.clone()),
            around: Level::Public,
        }
    }

    /// The same engine for another thread, inside the same operations.
    pub fn worker(env: &'s Shared<'r>, around: Level) -> Engine<'s, 'r> {
        Engine {
            around,
            ..Engine::new(env)
        }
    }

    /// The level of what a message can quote of a value of the level `own`.
    pub(super) fn level(&self, own: Level) -> Level {
        own.max(self.around)
    }

    /// Whether the events of a step hide its values, because of the property
    /// `sensitive` of the step or of a module around it.
    pub(super) fn hidden(&self) -> bool {
        !self.around.is_public()
    }

    /// Runs `work` for the invocation `inv`. No message of a step with
    /// `sensitive: true` quotes a value (secrets.md, section 7.1).
    pub(super) fn within<T>(&mut self, inv: &Invocation, work: impl FnOnce(&mut Self) -> T) -> T {
        let around = self.around;
        if inv.private {
            self.around = Level::Sensitive;
        }
        let done = work(self);
        self.around = around;
        done
    }
}

/// A failure on its way outward: what the error of the run and the result
/// of every owner on the way need.
#[derive(Clone, Debug)]
pub(super) struct Fault {
    pub code: Code,
    pub message: Shown,
    /// Where the failure happened.
    pub at: Option<Position>,
    /// The module invocations that the failure left, from the innermost
    /// outward.
    pub frames: Vec<Position>,
    /// Where the failure happened inside an operation that is a module,
    /// after it left the operation.
    pub inside: Option<Box<Position>>,
    /// The process that failed, if it is one of a step inside an operation
    /// that is a module.
    pub process: Option<Box<FailedProcess>>,
    /// The outcome of the step that failed.
    pub progress: Progress,
    /// The end of the cleanup that ran on the way, if hooks ran under one.
    /// A hook that starts later on the same way never runs past it
    /// (execution.md, section 8).
    pub cleanup: Option<i64>,
    /// A setting of a session failed: the group or the module invocation
    /// whose sequence it ends fails as with a failure of its binding
    /// (sessions.md, section 2.1). The owner clears the mark.
    pub binding: bool,
}

impl Fault {
    /// Whether this is no failure of the work, but the request of `reboot`
    /// to restart the machine of the program (execution.md, section 8.1).
    pub fn asks_restart(&self) -> bool {
        self.code == Code::RESTART_NEEDED
    }
}

/// An error of evaluation whose message can be shown. The engine makes one
/// where it knows the level of the expression.
#[derive(Clone, Debug)]
pub(super) struct Refused {
    pub code: Code,
    pub pos: Pos,
    pub message: Shown,
}

impl Fault {
    pub fn into_run_error(self) -> RunError {
        RunError {
            code: self.code,
            message: self.message,
            at: self.at,
            frames: self.frames,
            inside: self.inside.map(|at| *at),
            process: self.process,
        }
    }
}

/// The field `changed` of a result: a value of a run, or unknown in a dry
/// run (dry-run.md, section 5.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Change {
    False,
    True,
    /// Null: the operation cannot tell.
    Null,
    /// Unknown before the run.
    Unknown,
}

impl Change {
    /// `changed` as an operation gives it: `None` is null.
    pub fn of(changed: Option<bool>) -> Change {
        match changed {
            Some(true) => Change::True,
            Some(false) => Change::False,
            None => Change::Null,
        }
    }

    /// The field `changed` of a result.
    pub fn of_value(value: &Value) -> Change {
        match value.kind() {
            Kind::Unknown => Change::Unknown,
            _ => Change::of(value.as_bool()),
        }
    }

    /// The value of the field.
    pub fn value(self) -> Value {
        match self {
            Change::False => Value::FALSE,
            Change::True => Value::TRUE,
            Change::Null => Value::NULL,
            Change::Unknown => Value::UNKNOWN,
        }
    }
}

/// What the steps of a run of a sequence did, for the result of its owner
/// (language.md, section 13.14): the aggregate of `changed`, whether a
/// step has another outcome than `notStarted`, and whether a step is in
/// the state planned or unknown.
pub(super) struct Tally {
    pub changed: Change,
    pub started: bool,
    pub left_out: bool,
    /// Whether a step that ended the sequence has the outcome unknown. Of
    /// steps that ran at the same time, and of the iterations of a step,
    /// more than one can fail, and only the first failure is the error of
    /// the sequence.
    pub unknown: bool,
    /// Whether a failure that nothing tolerated allows no other try of the
    /// sequence (execution.md, section 3.2).
    pub fixed: bool,
    /// Whether an operation that is not safe to repeat ended with the outcome
    /// unknown, also if its failure was tolerated: its process may still run.
    pub running: bool,
    /// Whether the cancellation of the run ended a step. Another failure can
    /// be the error of the sequence, but nothing tolerates it then
    /// (execution.md, section 8).
    pub canceled: bool,
    /// What the steps inside an operation that is a module have for its
    /// event: they report none of their own.
    pub inside: Inside,
    /// The step runs at the same time as others. What it gives stays in
    /// `given`, so that the scope gets it in the order of the source or of
    /// the collection.
    pub collects: bool,
    pub given: Given,
    /// The failure of the last execution, if `allowFail` covered it, and
    /// whether it would allow no other try of the sequence.
    pub tolerated: Option<(Fault, bool)>,
}

/// What a dry run found in the steps inside an operation that is a module,
/// for the event of the operation (dry-run.md, section 9.1).
#[derive(Clone, Debug, Default)]
pub(super) struct Inside {
    /// The diffs of the operations `file`, in the order in which the
    /// operations ended.
    pub diffs: Vec<Diff>,
    /// The first failure that the dry run let pass.
    pub failure: Option<RunError>,
}

impl Inside {
    /// Adds what later steps have.
    pub fn merge(&mut self, other: Inside) {
        self.diffs.extend(other.diffs);
        if self.failure.is_none() {
            self.failure = other.failure;
        }
    }
}

impl Tally {
    pub fn new() -> Tally {
        Tally {
            changed: Change::False,
            started: false,
            left_out: false,
            unknown: false,
            fixed: false,
            running: false,
            canceled: false,
            inside: Inside::default(),
            collects: false,
            given: Given::default(),
            tolerated: None,
        }
    }

    /// A tally with these [`Tally::collects`].
    pub fn collecting(collects: bool) -> Tally {
        Tally {
            collects,
            ..Tally::new()
        }
    }

    /// Gives the handlers of a step to `scope`, or keeps them for the steps
    /// that run at the same time.
    pub fn give(&mut self, given: Given, scope: &Scope<'_>) {
        if self.collects {
            self.given.merge(given);
        } else {
            scope.give(given);
        }
    }

    /// Adds the result of a step in the state `state`. A result that is
    /// unknown as a whole is that of a step in the state unknown.
    pub fn add(&mut self, result: &Value, state: Option<StepState>) {
        if result.kind() == Kind::Unknown {
            self.changed = aggregate(self.changed, Change::Unknown);
            self.left_out = true;
            return;
        }
        let record = result.as_record();
        let field = |name| record.and_then(|r| r.field(name));
        let changed = field("changed").map_or(Change::Null, Change::of_value);
        self.changed = aggregate(self.changed, changed);
        if field("outcome").and_then(Value::as_str) != Some(Progress::NotStarted.as_str()) {
            self.started = true;
        }
        self.left_out |= state.is_some();
    }

    /// Adds the failure of the step with the result `result`, which nothing
    /// tolerated.
    pub fn fail(&mut self, result: &Value) {
        let outcome = result.as_record().and_then(|r| r.field("outcome"));
        self.unknown |= outcome.and_then(Value::as_str) == Some(Progress::Unknown.as_str());
    }

    /// Adds what the steps of a nested sequence did.
    pub fn merge(&mut self, other: Tally) {
        self.changed = aggregate(self.changed, other.changed);
        self.started |= other.started;
        self.left_out |= other.left_out;
        self.unknown |= other.unknown;
        self.fixed |= other.fixed;
        self.running |= other.running;
        self.canceled |= other.canceled;
        self.inside.merge(other.inside);
    }

    /// The outcome of an owner whose sequence failed with `fault`. It is
    /// unknown also if another failure than `fault` has this outcome: a
    /// process may still run, so the work is not safe to repeat
    /// (execution.md, section 3.2).
    pub fn outcome(&self, fault: &Fault) -> Progress {
        match fault.progress {
            _ if self.unknown => Progress::Unknown,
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
    /// The handlers that it gives to the scope around it.
    pub given: Given,
}

/// What a sequence does at its end.
#[derive(Clone, Copy)]
pub(super) struct AtEnd<'a> {
    /// The sessions that it closes.
    pub close: Which,
    /// What it is for the handlers.
    pub handlers: Handlers<'a>,
}

impl AtEnd<'_> {
    pub const PLAIN: AtEnd<'static> = AtEnd {
        close: Which::All,
        handlers: Handlers::Run,
    };
}

/// What a sequence is for the handlers of its list (language.md, section
/// 27.8).
#[derive(Clone, Copy)]
pub(super) enum Handlers<'a> {
    /// It runs them.
    Run,
    /// The scope around it, this one, runs them.
    Defer(&'a Arc<Sequence>),
    /// This is a case of a `match` step, and no scope for the handlers of the
    /// modules and groups inside. It has [`Tally::collects`] of the step.
    Case(bool),
}

impl<'a> Handlers<'a> {
    /// What the step `inv` with the sequence `seq` makes of it.
    pub fn of(inv: &Invocation, seq: &'a Arc<Sequence>) -> Handlers<'a> {
        if inv.defer {
            Handlers::Defer(seq)
        } else {
            Handlers::Run
        }
    }
}

/// An entry of the list of a scope.
#[derive(Clone)]
enum Entry {
    /// A handler of the scope, by its index.
    Own(usize),
    /// A handler of a scope that ended.
    Deferred(Deferred),
}

/// A place of a list.
struct Row {
    entry: Entry,
    /// It ran or runs.
    ran: bool,
}

impl Entry {
    fn same(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Own(a), Entry::Own(b)) => a == b,
            (Entry::Deferred(a), Entry::Deferred(b)) => a.same(b),
            _ => false,
        }
    }
}

/// Where `new`, which is not in the list, stands in it.
fn place(list: &[Row], new: &Entry) -> usize {
    let own = |after: usize| {
        let mut rows = list.iter();
        let at = rows.position(|row| matches!(row.entry, Entry::Own(i) if i >= after));
        at.unwrap_or(list.len())
    };
    let new = match new {
        Entry::Own(index) => return own(*index),
        Entry::Deferred(new) => new,
    };
    // A handler that ran can notify another one of its scope or of a scope
    // around it that ended too. It stands with those of that scope.
    let near = |row: &Row, before: bool| match &row.entry {
        Entry::Own(_) => false,
        Entry::Deferred(other) => other.beside(new, before),
    };
    if let Some(at) = list.iter().rposition(|row| near(row, true)) {
        return at + 1;
    }
    let after = list.iter().position(|row| near(row, false));
    after.unwrap_or_else(|| own(0))
}

/// What a scope that is made again for a handler knows of the run of it.
struct Again<'p> {
    /// The scope that ended, and the ended scopes around it.
    scopes: &'p [Arc<Ended>],
    /// [`Deferred::frames`] and [`Deferred::passed`] of the handler.
    frames: &'p [Position],
    passed: &'p [Arc<Ended>],
    /// The scope that runs the handler.
    runner: &'p Scope<'p>,
}

/// A run of a sequence: its sessions, one for each row of its table, and
/// the handlers that were notified, in the order of the text. Steps on
/// several threads can notify, so the list has a lock.
pub(super) struct Scope<'p> {
    handlers: &'p [Handler],
    notified: Mutex<Vec<Row>>,
    /// The handlers that may run in a dry run, in the same order (dry-run.md,
    /// section 7).
    possible: Mutex<Vec<Row>>,
    parent: Option<&'p Scope<'p>>,
    pub sessions: Vec<Arc<Session>>,
    /// The number of frames around the frame of the sequence.
    depth: usize,
    /// [`Handlers::Case`].
    case: bool,
    /// The scopes whose sessions are closed at the end of this one.
    held: Mutex<Vec<Table>>,
    /// It ended before, and is made again for a handler.
    again: Option<Again<'p>>,
}

impl<'p> Scope<'p> {
    fn new(
        seq: &'p Sequence,
        parent: Option<&'p Scope<'p>>,
        run_handlers: &Notified,
        sessions: Vec<Arc<Session>>,
        depth: usize,
        handlers: Handlers<'p>,
    ) -> Scope<'p> {
        let case = matches!(handlers, Handlers::Case(_));
        let handlers = seq.handlers.iter().enumerate();
        let notified = handlers
            .filter(|(_, handler)| run_handlers.has(handler))
            .map(|(index, _)| Row {
                entry: Entry::Own(index),
                ran: false,
            })
            .collect();
        Scope {
            handlers: &seq.handlers,
            notified: Mutex::new(notified),
            possible: Mutex::new(Vec::new()),
            parent,
            sessions,
            depth,
            case,
            held: Mutex::new(Vec::new()),
            again: None,
        }
    }

    /// The first of the scopes `scopes` that ended, made again inside `parent`
    /// for the handler `deferred`, which `runner` runs.
    pub fn again(
        deferred: &'p Deferred,
        scopes: &'p [Arc<Ended>],
        runner: &'p Scope<'p>,
        parent: Option<&'p Scope<'p>>,
        depth: usize,
    ) -> Scope<'p> {
        let Table { seq, sessions } = &scopes[0].table;
        let sessions = sessions.clone();
        let again = Again {
            scopes,
            frames: &deferred.frames,
            passed: &deferred.passed,
            runner,
        };
        Scope {
            again: Some(again),
            ..Scope::new(
                seq,
                parent,
                &Notified::Nothing,
                sessions,
                depth,
                Handlers::Run,
            )
        }
    }

    /// The scope of a case around it, whose handlers and sessions are none.
    pub fn case(&'p self) -> Scope<'p> {
        Scope {
            handlers: &[],
            notified: Mutex::new(Vec::new()),
            possible: Mutex::new(Vec::new()),
            parent: Some(self),
            sessions: Vec::new(),
            depth: self.depth,
            case: true,
            held: Mutex::new(Vec::new()),
            again: None,
        }
    }

    /// The session of the row `index` of the run `outward` runs around
    /// this one.
    pub fn session(&self, outward: usize, index: usize) -> Arc<Session> {
        let mut scope = self;
        for _ in 0..outward {
            scope = scope
                .parent
                .expect("an address names a sequence around the step");
        }
        Arc::clone(&scope.sessions[index])
    }

    /// Adds a handler to the list of its sequence, unless it is there.
    pub fn notify(&self, n: Notify) {
        self.target(n).add(n.index, false);
    }

    /// Adds a handler to the handlers that may run, unless it is there: a
    /// step whose `changed` is unknown notified it.
    pub fn maybe(&self, n: Notify) {
        self.target(n).add(n.index, true);
    }

    fn target(&self, n: Notify) -> &Scope<'p> {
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
        scope
    }

    fn list(&self, possible: bool) -> MutexGuard<'_, Vec<Row>> {
        let list = if possible {
            &self.possible
        } else {
            &self.notified
        };
        list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, index: usize, possible: bool) {
        let Some(again) = &self.again else {
            return self.push(Entry::Own(index), possible);
        };
        // The scope that runs the handler that notifies gets this one at
        // once, unless it got it before.
        let ended = &again.scopes[0];
        let known = if possible {
            &ended.possible
        } else {
            &ended.notified
        };
        if add_once(known, index) {
            let deferred = Deferred {
                scopes: again.scopes.to_vec(),
                index,
                frames: again.frames.to_vec(),
                passed: again.passed.to_vec(),
            };
            again.runner.push(Entry::Deferred(deferred), possible);
        }
    }

    /// Adds an entry to a list, unless it is there. The order of a list does
    /// not depend on what notified first (language.md, section 27.2): the
    /// handlers that the scope got stand in the order of the steps that gave
    /// them, and its own ones after them, in the order of their declarations.
    /// The same holds in each scope that ended.
    fn push(&self, entry: Entry, possible: bool) {
        let mut list = self.list(possible);
        if list.iter().any(|row| row.entry.same(&entry)) {
            return;
        }
        let at = place(&list, &entry);
        list.insert(at, Row { entry, ran: false });
    }

    /// The scope around a step of this one that runs what the step gives: a
    /// case of a `match` step is none.
    fn runner(&self) -> &Scope<'p> {
        let mut scope = self;
        while let Some(parent) = scope.parent.filter(|_| scope.case) {
            scope = parent;
        }
        scope
    }

    /// Adds the handlers that a step gives to the end of the lists.
    pub fn give(&self, given: Given) {
        if given.is_empty() {
            return;
        }
        let scope = self.runner();
        scope.hold(given.held);
        for (handlers, possible) in [(given.notified, false), (given.possible, true)] {
            for handler in handlers {
                scope.push(Entry::Deferred(handler), possible);
            }
        }
    }

    /// Closes the sessions of `tables` at the end of this scope.
    fn hold(&self, tables: Vec<Table>) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend(tables);
    }

    fn held(&self) -> Vec<Table> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *held)
    }

    /// The indexes of its own handlers that were notified, or may run.
    pub fn own(&self, possible: bool) -> Vec<usize> {
        let own = |row: &Row| match &row.entry {
            Entry::Own(index) => Some(*index),
            Entry::Deferred(_) => None,
        };
        self.list(possible).iter().filter_map(own).collect()
    }

    /// The handlers that may run and were not notified, in their order.
    fn only_possible(&self) -> Vec<Entry> {
        let notified = self.list(false);
        let there = |row: &&Row| notified.iter().any(|n| n.entry.same(&row.entry));
        let possible = self.list(true);
        let only = possible.iter().filter(|row| !there(row));
        only.map(|row| row.entry.clone()).collect()
    }

    /// Leaves out the handlers of a scope that starts for which `wanted` is
    /// false.
    fn keep_wanted(&self, wanted: impl Fn(&Handler) -> bool) {
        self.list(false).retain(|row| match &row.entry {
            Entry::Own(index) => wanted(&self.handlers[*index]),
            Entry::Deferred(_) => true,
        });
    }

    /// The first handler of the list that did not run.
    fn next(&self) -> Option<Entry> {
        let list = self.list(false);
        let row = list.iter().find(|row| !row.ran);
        row.map(|row| row.entry.clone())
    }

    /// Says that a handler runs.
    fn runs(&self, entry: &Entry) {
        let mut list = self.list(false);
        if let Some(row) = list.iter_mut().find(|row| row.entry.same(entry)) {
            row.ran = true;
        }
    }

    /// The handlers of the list that did not run.
    fn rest(&self) -> Vec<Entry> {
        let list = self.list(false);
        let rest = list.iter().filter(|row| !row.ran);
        rest.map(|row| row.entry.clone()).collect()
    }
}

/// `changed` of several results (language.md, section 16.3; dry-run.md,
/// section 5.3): true if one is true, otherwise unknown if one is unknown,
/// otherwise null if one is null, otherwise false.
pub(super) fn aggregate(a: Change, b: Change) -> Change {
    match (a, b) {
        (Change::True, _) | (_, Change::True) => Change::True,
        (Change::Unknown, _) | (_, Change::Unknown) => Change::Unknown,
        (Change::Null, _) | (_, Change::Null) => Change::Null,
        _ => Change::False,
    }
}

impl Engine<'_, '_> {
    pub(super) fn now(&self) -> i64 {
        self.env.clock.elapsed()
    }

    /// Whether `code`, that of a failure or of a stop now, comes from the
    /// cancellation of the run. The end of the time for a cleanup gives the
    /// same code.
    pub(super) fn canceled(&self, code: Code) -> bool {
        code == Code::CANCELED && self.env.clock.cancellation() != Cancellation::Running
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
    pub(super) fn fault(&self, e: Refused, progress: Progress) -> Fault {
        Fault {
            code: e.code,
            at: self.env.program.position(e.pos).cloned(),
            message: e.message,
            frames: Vec::new(),
            inside: None,
            process: None,
            progress,
            cleanup: None,
            binding: false,
        }
    }

    /// A failure with `code` at the position `pos`.
    pub(super) fn fault_at(
        &self,
        code: Code,
        pos: Pos,
        message: impl Into<Shown>,
        progress: Progress,
    ) -> Fault {
        Fault {
            code,
            message: message.into(),
            at: Some(self.position(pos).clone()),
            frames: Vec::new(),
            inside: None,
            process: None,
            progress,
            cleanup: None,
            binding: false,
        }
    }

    /// The error of an expression with the level `level`. One of a value
    /// that is not public quotes nothing (secrets.md, section 7). Its code
    /// and position stay.
    fn refused(&self, mut e: EvalError, level: Level) -> Refused {
        if !self.level(level).is_public() {
            e.message = "the evaluation of a value that is not public failed".to_owned();
        }
        let (code, pos) = (e.code, e.pos);
        let text = super::error_message(e, &self.env.program.positions);
        Refused {
            code,
            pos,
            message: Message::from(text).shown(Level::Public),
        }
    }

    pub(super) fn eval(&mut self, expr: &Expr, frame: &Frame<'_>) -> Result<Value, Refused> {
        match (expr.thunk)(&mut self.cx, frame) {
            Ok(v) => Ok(v),
            Err(Stop::Error(e)) => Err(self.refused(e, expr.level)),
            // The place of the expression decides what an unknown value
            // does (dry-run.md, section 3.3).
            Err(Stop::Unknown) => {
                assert!(
                    self.env.mode.unknown_values(),
                    "an expression read an unknown value outside a dry run"
                );
                Ok(Value::UNKNOWN)
            }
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
    ) -> Result<(), Refused> {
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
    ) -> Result<(), Refused> {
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
        self.sequence_as(seq, frame, parent, control, AtEnd::PLAIN)
    }

    /// The same, with `at_end` at its end.
    fn sequence_as(
        &mut self,
        seq: &Sequence,
        frame: &mut Frame<'_>,
        parent: Option<&Scope<'_>>,
        control: &Control,
        at_end: AtEnd<'_>,
    ) -> SeqEnd {
        let target = control.target();
        let sessions = self.make_sessions(
            &seq.sessions,
            parent,
            target,
            &Steps::Session(Arc::clone(target)),
            &[],
        );
        self.sequence_in(seq, frame, parent, control, Limits::ONE, sessions, at_end)
    }

    /// Runs a sequence whose steps run by `limits`, with the sessions of
    /// its rows, and does `at_end` at its end: the sequence of a group, whose
    /// managed sessions are closed after its hooks, and of a module, whose
    /// required rows are bound.
    #[allow(clippy::too_many_arguments)] // What a run of a sequence needs.
    pub(super) fn sequence_in(
        &mut self,
        seq: &Sequence,
        frame: &mut Frame<'_>,
        parent: Option<&Scope<'_>>,
        control: &Control,
        limits: Limits,
        sessions: Vec<Arc<Session>>,
        at_end: AtEnd<'_>,
    ) -> SeqEnd {
        self.sequence_from(seq, 0, frame, parent, control, limits, sessions, at_end)
    }

    /// Runs a sequence from its step `from`: the steps before it belong to
    /// the binding of a module invocation, which ran them.
    #[allow(clippy::too_many_arguments)] // What a run of a sequence needs.
    pub(super) fn sequence_from(
        &mut self,
        seq: &Sequence,
        from: usize,
        frame: &mut Frame<'_>,
        parent: Option<&Scope<'_>>,
        control: &Control,
        limits: Limits,
        sessions: Vec<Arc<Session>>,
        at_end: AtEnd<'_>,
    ) -> SeqEnd {
        let scope = Scope::new(
            seq,
            parent,
            &self.env.settings.run_handlers,
            sessions,
            frame.depth(),
            at_end.handlers,
        );
        // The handlers that a failed try around left for this scope. The
        // option `--run-handlers` counts once for all tries.
        if let Some(tries) = control.tries().filter(|_| !seq.handlers.is_empty()) {
            scope.keep_wanted(|h| !tries.has_run(control.place(), h.pos));
            for index in tries.take(control.place(), &seq.handlers) {
                scope.push(Entry::Own(index), false);
            }
        }
        let mut tally = Tally::collecting(matches!(at_end.handlers, Handlers::Case(true)));
        let steps = &seq.steps[from..];
        let mut result = self.steps(steps, frame, &scope, control, &mut tally, limits);
        let defers = matches!(at_end.handlers, Handlers::Defer(_));
        if result.is_ok() && !defers {
            // The handlers stand after the steps of their scope.
            let mut control = control.clone();
            while let Some(entry) = scope.next() {
                let handler = match &entry {
                    Entry::Own(index) => &seq.handlers[*index],
                    Entry::Deferred(deferred) => deferred.handler(),
                };
                // A handler that cannot start stays pending. It fails at its
                // first step, as the next step of a sequence does.
                let first = handler
                    .seq
                    .steps
                    .iter()
                    .find_map(|s| match s {
                        Step::Invoke(inv) => Some(inv.pos),
                        Step::Match(m) => Some(m.pos),
                        Step::Value { .. } | Step::Session(_) => None,
                    })
                    .unwrap_or(handler.pos);
                if let Err(stop) = self.start(first, &control) {
                    result = Err(stop);
                    break;
                }
                scope.runs(&entry);
                if tally.left_out {
                    control.after_left_out = true;
                }
                let end = match &entry {
                    Entry::Own(_) => {
                        let mut inner = Frame::child(frame, handler.seq.slots);
                        self.sequence(&handler.seq, &mut inner, Some(&scope), &control)
                    }
                    Entry::Deferred(deferred) => {
                        let control = control.for_kept(deferred.control());
                        let mut end = self.deferred(deferred, frame, &scope, &control);
                        if let Err(fault) = &mut end.result {
                            fault.frames.extend(deferred.frames.iter().cloned());
                        }
                        end
                    }
                };
                tally.merge(end.tally);
                if end.result.is_ok()
                    && let Some(tries) = control.tries()
                    && self.env.settings.run_handlers.has(handler)
                {
                    let kept = match &entry {
                        Entry::Own(_) => &control,
                        Entry::Deferred(deferred) => deferred.control(),
                    };
                    tries.ran(&kept.known_place(), handler.pos);
                }
                if let Err(fault) = end.result {
                    // The next try around has to run it again.
                    if control.tries().is_some() {
                        let kept = match &entry {
                            Entry::Own(_) => &control,
                            Entry::Deferred(deferred) => deferred.control(),
                        };
                        self.leave_handler(handler, kept, &control, true);
                    }
                    result = Err(fault);
                    break;
                }
            }
        }
        // A handler that may run in a dry run, and that no notification
        // made run, is a step in the state unknown (dry-run.md, section 7).
        if result.is_ok() && !defers {
            for entry in scope.only_possible() {
                match entry {
                    Entry::Own(index) => self.unknown_handler(&seq.handlers[index], control),
                    Entry::Deferred(d) => self.unknown_handler(d.handler(), d.control()),
                }
                tally.add(&Value::UNKNOWN, Some(StepState::Unknown));
            }
        }
        if result.is_err() && !defers {
            self.pending(seq, scope.rest(), control);
        }
        // Also a step that could not start any more.
        if let Err(fault) = &result {
            tally.canceled |= self.canceled(fault.code);
        }
        let result = result.and_then(|()| match &seq.output {
            None => Ok(Value::MISSING),
            Some(expr) => self.eval(expr, frame).map_err(|e| {
                // It stands after the try.
                tally.fixed = true;
                self.fault(e, Progress::Completed)
            }),
        });
        let mut given = Given::default();
        let open = match at_end.handlers {
            // A case has no sessions of its own.
            Handlers::Run | Handlers::Case(_) => false,
            Handlers::Defer(own) => {
                given = self.give(own, frame, &scope, control);
                !given.is_empty()
            }
        };
        if !open {
            self.close_held(&scope.held());
            self.close_sessions(&seq.sessions, &scope.sessions, at_end.close);
        }
        SeqEnd {
            tally,
            result,
            given,
        }
    }

    /// What the scope `scope` of `seq`, which ended, gives to the scope
    /// around it.
    fn give(
        &self,
        seq: &Arc<Sequence>,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
    ) -> Given {
        let notified = scope.rest();
        let possible = scope.only_possible();
        if notified.is_empty() && possible.is_empty() {
            return Given::default();
        }
        let own = Table {
            seq: Arc::clone(seq),
            sessions: scope.sessions.clone(),
        };
        // The frames and the scopes up to the scope that gets them.
        let around = scope.parent.map(|p| frame.depth() - p.runner().depth - 1);
        let mut cases = 0;
        let mut outer = scope.parent;
        while let Some(case) = outer.filter(|s| s.case) {
            cases += 1;
            outer = case.parent;
        }
        let ended = Arc::new(Ended {
            table: own.clone(),
            cases,
            frames: frame.layers(around.unwrap_or(0)),
            module: scope.parent.is_none(),
            notified: Mutex::new(scope.own(false)),
            possible: Mutex::new(scope.own(true)),
            control: control.clone(),
            around: self.around,
        });
        let of = |entry: Entry| match entry {
            Entry::Own(index) => Deferred {
                scopes: vec![Arc::clone(&ended)],
                index,
                frames: Vec::new(),
                passed: Vec::new(),
            },
            Entry::Deferred(mut deferred) => {
                // The handler of a module needs no frame around it.
                let list = match deferred.rooted() {
                    true => &mut deferred.passed,
                    false => &mut deferred.scopes,
                };
                list.push(Arc::clone(&ended));
                deferred
            }
        };
        let mut held = vec![own];
        held.extend(scope.held());
        Given {
            notified: notified.into_iter().map(of).collect(),
            possible: possible.into_iter().map(of).collect(),
            held,
        }
    }

    /// Reports the handlers of the list of `seq` that did not run.
    fn pending(&mut self, seq: &Sequence, entries: Vec<Entry>, control: &Control) {
        for entry in entries {
            match entry {
                Entry::Own(index) => {
                    self.leave_handler(&seq.handlers[index], control, control, false);
                }
                Entry::Deferred(d) => {
                    self.leave_handler(d.handler(), d.control(), control, false);
                }
            }
        }
    }

    /// Reports the handlers that the step which failed declares itself. They
    /// can read results that it does not have, so nobody runs them. It gives
    /// away those that it got from steps that succeeded. `control` is that of
    /// the step.
    pub(super) fn keep_own(&mut self, given: &mut Given, control: &Control) {
        given.possible.retain(|handler| !handler.own());
        given.notified.retain(|handler| {
            if handler.own() {
                self.leave_handler(handler.handler(), handler.control(), control, false);
            }
            !handler.own()
        });
    }

    /// Reports a handler that may run in a dry run: the end of a step in
    /// the state unknown, with the name of the handler in the place of an
    /// operation (events.md, section 3).
    fn unknown_handler(&mut self, handler: &Handler, control: &Control) {
        if control.quiet {
            return;
        }
        let time = self.env.clock.now();
        let at = self.position(handler.pos).clone();
        self.env.event(&Event::Finished {
            time,
            step: StepInfo::new(&at, "", control.path()),
            attempt: 0,
            result: &Value::UNKNOWN,
            error: None,
            dry: DryEnd {
                state: Some(StepState::Unknown),
                handler: Some(&handler.name),
                ..DryEnd::default()
            },
        });
    }

    /// Keeps a handler of the scope with the control `kept`, which was
    /// notified and did not run, or which `ran` and failed, for the next try
    /// around `control`. Without tries around, the handler is pending.
    pub(super) fn leave_handler(
        &mut self,
        handler: &Handler,
        kept: &Control,
        control: &Control,
        ran: bool,
    ) {
        let at = self.position(handler.pos).clone();
        // The machine of the target of the scope of the handler, if it is
        // ready; otherwise the name of that session.
        let target = kept.target();
        let machine = target
            .machine_name(self.env.target)
            .unwrap_or_else(|| target.name.clone());
        let left = Waiting::new(handler, at, kept, machine, ran);
        self.leave_to(control, left);
    }

    /// Gives a handler that is left to the tries around `control`, or reports
    /// it as pending if there are none.
    pub(super) fn leave_to(&mut self, control: &Control, left: Waiting) {
        if let Some(tries) = control.tries() {
            tries.leave(left);
            return;
        }
        self.env.event(&Event::Handler {
            time: self.env.clock.now(),
            at: &left.at,
            path: &left.path,
            name: &left.name,
            state: "pending",
            machine: &left.machine,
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
        // A step after a step in the state planned or unknown follows
        // left-out work. The steps of a batch do not follow each other.
        let mut control = control.clone();
        if limits.concurrency > 1 {
            let mut rest = steps;
            while let Some(step) = rest.first() {
                if tally.left_out {
                    control.after_left_out = true;
                }
                match step {
                    Step::Value { slot, expr } => {
                        let value = self
                            .eval(expr, frame)
                            .map_err(|e| self.fault(e, Progress::NotStarted))?;
                        frame.set(*slot, value);
                        rest = &rest[1..];
                        continue;
                    }
                    Step::Session(binding) => {
                        self.bind_session(binding, frame, scope)?;
                        rest = &rest[1..];
                        continue;
                    }
                    Step::Invoke(_) | Step::Match(_) => {}
                }
                let end = rest
                    .iter()
                    .position(|s| matches!(s, Step::Value { .. } | Step::Session(_)))
                    .unwrap_or(rest.len());
                self.batch(&rest[..end], frame, scope, &control, tally, limits)?;
                rest = &rest[end..];
            }
            return Ok(());
        }
        for step in steps {
            if tally.left_out {
                control.after_left_out = true;
            }
            match step {
                Step::Value { slot, expr } => {
                    let value = self
                        .eval(expr, frame)
                        .map_err(|e| self.fault(e, Progress::NotStarted))?;
                    frame.set(*slot, value);
                }
                Step::Invoke(inv) => {
                    self.start(inv.pos, &control)?;
                    let (result, end) = self.execute(inv, frame, scope, &control, tally);
                    if let Some(slot) = inv.slot {
                        frame.set(slot, result);
                    }
                    end?;
                }
                Step::Match(m) => {
                    self.start(m.pos, &control)?;
                    let (result, end) = self.select(m, frame, scope, &control, tally);
                    if let Some(slot) = m.slot {
                        frame.set(slot, result);
                    }
                    end?;
                }
                Step::Session(binding) => self.bind_session(binding, frame, scope)?,
            }
        }
        Ok(())
    }

    /// Binds the settings of a managed session: each value with the frame
    /// of the sequence, checked against the limits of the contract of its
    /// type, and the defaults of the contract for the others
    /// (design/runtime.md, section 13.18). A failure ends the run of the
    /// sequence, and its owner fails as with a failure of its binding.
    fn bind_session(
        &mut self,
        binding: &Binding,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
    ) -> Result<(), Fault> {
        let session = &scope.sessions[binding.row];
        let Some(ty) = session.ty() else {
            // A session of the type `local` has no settings.
            return Ok(());
        };
        let settings = self.settings(ty, binding, frame).map_err(|e| {
            let mut fault = self.fault(e, Progress::NotStarted);
            fault.binding = true;
            fault
        })?;
        session.bind(settings);
        Ok(())
    }

    /// The settings that a row of the kind `session` binds for a session
    /// of the type `ty`: the defaults of the contract, and the values of
    /// `args` with the frame of the sequence, each checked against the
    /// limits of the contract (`RCL4005` at the value).
    pub(super) fn settings(
        &mut self,
        ty: &'static dyn SessionType,
        binding: &Binding,
        frame: &Frame<'_>,
    ) -> Result<Bound, Refused> {
        let info = ty.info();
        let mut settings = Bound::defaults(info);
        for (index, expr) in &binding.args {
            let value = self.eval(expr, frame)?;
            if let Err(message) = info.settings[*index].check(&value) {
                return Err(Refused {
                    code: Code::INVALID_ARGUMENT,
                    pos: expr.pos,
                    message: message.shown(self.level(expr.level)),
                });
            }
            settings.set(*index, value, expr.level);
        }
        Ok(settings)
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
    /// step. Gives the result of the layout `sequence`, and adds it to
    /// `tally`. A subject or a pattern that is unknown makes the step
    /// unknown (dry-run.md, section 3.3).
    pub(super) fn select(
        &mut self,
        m: &Match,
        frame: &Frame<'_>,
        scope: &Scope<'_>,
        control: &Control,
        tally: &mut Tally,
    ) -> (Value, Result<(), Fault>) {
        let started = self.now();
        let step = Frame::child(frame, STEP_SLOTS);
        let seq = match self.choose(m, &step) {
            Ok(Some(seq)) => seq,
            Ok(None) => {
                self.unknown_event(m.pos, "match", control);
                tally.add(&Value::UNKNOWN, Some(StepState::Unknown));
                return (Value::UNKNOWN, Ok(()));
            }
            Err(fault) => {
                let r = self.sequence_record(
                    Some(&fault),
                    Progress::NotStarted,
                    Change::False,
                    0,
                    started,
                    Value::MISSING,
                );
                tally.add(&r, None);
                return (r, Err(fault));
            }
        };
        let mut inner = Frame::child(&step, seq.slots);
        let case = AtEnd {
            close: Which::All,
            handlers: Handlers::Case(tally.collects),
        };
        let end = self.sequence_as(seq, &mut inner, Some(scope), control, case);
        let state = end.tally.left_out.then_some(StepState::Planned);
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
        tally.add(&r, state);
        tally.running |= end.tally.running;
        tally.canceled |= end.tally.canceled;
        if fault.is_some() {
            tally.fail(&r);
            tally.fixed |= end.tally.fixed;
        }
        tally.inside.merge(end.tally.inside);
        tally.given.merge(end.tally.given);
        (r, fault.map_or(Ok(()), Err))
    }

    /// The sequence of the case that fits, or `None` if the subject or a
    /// pattern is unknown.
    fn choose<'m>(
        &mut self,
        m: &'m Match,
        step: &Frame<'_>,
    ) -> Result<Option<&'m Sequence>, Fault> {
        let subject = self
            .eval(&m.subject, step)
            .map_err(|e| self.fault(e, Progress::NotStarted))?;
        if subject.kind() == Kind::Unknown {
            return Ok(None);
        }
        for (pattern, seq) in &m.cases {
            let value = self
                .eval(pattern, step)
                .map_err(|e| self.fault(e, Progress::NotStarted))?;
            if value.kind() == Kind::Unknown {
                return Ok(None);
            }
            if ops::truth(&ops::eq(&subject, &value)) {
                return Ok(Some(seq));
            }
        }
        match &m.otherwise {
            Some(seq) => Ok(Some(seq)),
            None => Err(self.fault_at(
                Code::NO_MATCHING_CASE,
                m.subject.pos,
                say!("no case fits the subject {}", notation::write(&subject))
                    .shown(self.level(m.subject.level)),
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
        changed: Change,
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
                changed.value(),
                Value::int(attempts),
                Value::duration(duration),
                error,
                output,
            ],
        )
    }
}

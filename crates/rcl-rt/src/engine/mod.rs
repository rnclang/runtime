//! The engine: it performs the steps of a scenario.
//!
//! The engine reads step tables (design/runtime.md, section 3). A row of a
//! table has the operation, its position, and a function for each
//! expression of the step. A program that `runcil build` makes holds the
//! tables as constants, with generated functions; the interpreter of
//! `runcil run` builds them in memory, with closures. The engine does not
//! know the difference: both become [`Thunk`]s.
//!
//! The engine publishes results into frames and reports events to a sink. It
//! takes its clock, its sink and its mode as parameters and has no global.
//!
//! Every sequence of steps is a [`Sequence`]: the entry scenario, a module,
//! the steps of a group, a hook, a case of a `match` step and a handler
//! (design/runtime.md, section 13). One function runs every sequence: its
//! steps in their order, then the handlers that its steps notified, then
//! its output. An invocation of an operation, a module invocation and a
//! group are one execution by the steps of execution.md, section 2: the
//! guard, the title, the policies, the arguments, the tries, `changedWhen`
//! and the output, the hooks, and the publication. They differ in what a
//! try performs, the body of the execution.
//!
//! Frames alternate. A run of a sequence has a frame for the names that the
//! sequence binds. An execution of a step has a frame of three slots
//! ([`STEP_FRAME`]): the names of `each` and `result`. Every expression of a
//! step receives the frame of the step.

mod control;
mod deferred;
mod exec;
mod frame;
pub mod mode;
pub mod notified;
pub mod op;
mod output;
mod repeat;
mod restart;
mod run;
mod session;
mod shared;
mod stream;
pub mod tags;
mod tries;

use std::fmt;
use std::sync::Arc;

pub use frame::Frame;
pub use mode::Mode;
pub use op::{
    Args, Changed, DEFAULT_TIMEOUT, Diff, Failure, Manages, OpCx, OpInfo, Operation, Outcome,
    Planning, Progress, Sensitive, SystemSession,
};
pub use run::{CLEANUP_LIMIT, Env, RunInfo, RunResult, Settings, run};
pub use stream::Streams;

use crate::diag::{EvalError, Pos};
use crate::event::Position;
use crate::session::SessionType;
use crate::value::{RecordType, StrRef, Value};

/// Format a template call chain only when reporting the error. The
/// diagnostic keeps its original position inside the template.
pub(crate) fn error_message(error: EvalError, positions: &[Position]) -> String {
    use std::fmt::Write as _;
    let mut message = error.message;
    for site in error.render_calls {
        if let Some(position) = positions.get(site.0 as usize) {
            let _ = write!(message, "\n{position}: called render here");
        }
    }
    message
}

/// Why an evaluation stopped without a value.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Stop {
    /// An error of evaluation, with its code and position.
    Error(EvalError),
    /// The expression read a value that is not known in a dry run.
    Unknown,
}

impl From<EvalError> for Stop {
    fn from(e: EvalError) -> Stop {
        Stop::Error(e)
    }
}

/// What an expression function gets from the engine besides the frame.
///
/// A generated function receives it as `ptr ctx`. A runtime function that
/// fails stores its error here and returns the status 1; the engine then
/// takes the error (design/architecture.md, section 5.4).
#[derive(Debug)]
pub struct Cx {
    dry_run: bool,
    error: Option<EvalError>,
    run: Value,
}

impl Cx {
    pub(crate) fn new(dry_run: bool) -> Cx {
        Cx {
            dry_run,
            error: None,
            run: Value::MISSING,
        }
    }

    /// The context with the record `run` of the run.
    #[must_use]
    pub(crate) fn with_run(mut self, run: Value) -> Cx {
        self.run = run;
        self
    }

    /// The record `run` (language.md, section 6.4), or Missing outside a
    /// run.
    pub fn run(&self) -> &Value {
        &self.run
    }

    /// Whether the run is a dry run.
    pub fn dry_run(&self) -> bool {
        self.dry_run
    }

    /// Stores the error of a runtime function that failed.
    pub fn fail(&mut self, error: EvalError) {
        self.error = Some(error);
    }

    /// Takes the stored error.
    pub fn take_error(&mut self) -> Option<EvalError> {
        self.error.take()
    }
}

/// The function of one expression: a guard, a title, a policy, an
/// argument, an output, a default, or an entry of `values`. It reads variables from the
/// frame and gives a value, an error, or Unknown.
pub type Thunk = Arc<dyn Fn(&mut Cx, &Frame<'_>) -> Result<Value, Stop> + Send + Sync>;

/// The slots of the frame of a step by name, the key `step_frame` of
/// `abi.json` (design/runtime.md, section 13.3).
pub const STEP_FRAME: [(&str, usize); 3] = [
    ("first", FIRST_SLOT),
    ("element", ELEMENT_SLOT),
    ("result", RESULT_SLOT),
];

/// The slot of the frame of a step that holds the index or the key of an
/// iteration.
pub const FIRST_SLOT: usize = 0;

/// The slot of the frame of a step that holds the element of an iteration.
pub const ELEMENT_SLOT: usize = 1;

/// The slot of the frame of a step that holds `result`.
pub const RESULT_SLOT: usize = 2;

/// The number of slots of the frame of a step.
pub const STEP_SLOTS: usize = 3;

crate::result_type!(SEQUENCE_RESULT, "sequence", []);

static REPEATED_FIELDS: [StrRef; op::COMMON_FIELDS + 2] = [
    StrRef::new("status"),
    StrRef::new("outcome"),
    StrRef::new("succeeded"),
    StrRef::new("failed"),
    StrRef::new("skipped"),
    StrRef::new("changed"),
    StrRef::new("attempts"),
    StrRef::new("duration"),
    StrRef::new("error"),
    StrRef::new("items"),
    StrRef::new("iterations"),
];

static REPEATED_RESULT: RecordType = RecordType::new("repeated", &REPEATED_FIELDS);

/// The result of a repeated step: the common fields, `items` and
/// `iterations`, and no `output` (execution.md, section 5.3). It is
/// `results.repeated` of `abi.json`.
pub fn repeated_result() -> &'static RecordType {
    &REPEATED_RESULT
}

/// The layout of the result of a group, of a `match` step and of a module
/// invocation: the common fields and `output` (design/runtime.md, section
/// 13.2). It is `results.sequence` of `abi.json`.
pub fn sequence_result() -> &'static RecordType {
    &SEQUENCE_RESULT
}

/// A program: the positions of its source and its entry scenario.
pub struct Program {
    /// The table of positions. A [`Pos`] is an index into it.
    pub positions: Vec<Position>,
    /// The entry scenario.
    pub scenario: Scenario,
}

impl Program {
    /// The position of `pos`, or `None` for [`Pos::NONE`] or an index outside
    /// the table.
    pub fn position(&self, pos: Pos) -> Option<&Position> {
        self.positions.get(pos.0 as usize)
    }
}

/// The entry scenario: its parameters and its sequence.
pub struct Scenario {
    /// The parameters, in the order of their declarations.
    pub params: Vec<Param>,
    /// The steps, the handlers and the output.
    pub seq: Sequence,
}

/// A sequence of steps: the entry scenario, a module, the steps of a
/// group, a hook, a case of a `match` step, or a handler.
#[derive(Default)]
pub struct Sequence {
    /// The number of slots of the frame of a run of the sequence.
    pub slots: usize,
    /// The steps, in their order.
    pub steps: Vec<Step>,
    /// The handlers that the sequence declares, in the order of the
    /// declarations.
    pub handlers: Vec<Handler>,
    /// The output, evaluated with the frame of the sequence after its steps
    /// and its handlers.
    pub output: Option<Expr>,
    /// The sessions of the sequence, in the order of their rows
    /// (design/runtime.md, section 13.15). A run of the sequence has one
    /// session for each row.
    pub sessions: Vec<SessionRow>,
    /// The tags of its steps and what they read, for a program with tags.
    /// Only [`tags::select`] reads it.
    pub sel: Option<tags::Sel>,
}

impl Sequence {
    /// A sequence with `slots` slots and the steps, without handlers,
    /// output and sessions.
    pub fn new(slots: usize, steps: Vec<Step>) -> Sequence {
        Sequence {
            slots,
            steps,
            handlers: Vec::new(),
            output: None,
            sessions: Vec::new(),
            sel: None,
        }
    }

    /// Adds a session row, after the rows added before.
    #[must_use]
    pub fn session(mut self, row: SessionRow) -> Sequence {
        self.sessions.push(row);
        self
    }

    /// Sets the output.
    #[must_use]
    pub fn output(mut self, expr: Expr) -> Sequence {
        self.output = Some(expr);
        self
    }

    /// Adds a handler, after the handlers added before.
    #[must_use]
    pub fn handler(mut self, name: &str, pos: Pos, seq: Arc<Sequence>) -> Sequence {
        self.handlers.push(Handler {
            name: name.to_owned(),
            pos,
            seq,
        });
        self
    }
}

/// The kind of a session row (design/runtime.md, section 13.15).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionKind {
    /// An entry of a `sessions` block. A step of the kind `session` binds
    /// its settings.
    Managed,
    /// `session name: T` of a module. The invocation binds it with `using`.
    Required,
    /// The name of a session type that stands for a session, such as
    /// `sudo` in `sudo.exec`. It has the defaults of its type.
    Undeclared,
}

/// A session of a sequence: a row of its table of sessions.
#[derive(Clone)]
pub struct SessionRow {
    /// The kind.
    pub kind: SessionKind,
    /// The name of the declaration, or of the type for an undeclared
    /// session: the field `session` of events.
    pub name: String,
    /// The session type. A required row has none.
    pub ty: Option<&'static dyn SessionType>,
    /// The session that the setting `via` names. `None` when the setting
    /// is not given: a type that works through the target then works
    /// through it, and another type through nothing.
    pub via: Option<SessionAddr>,
    /// The name of the profile of the session, for the message of a
    /// machine of another system.
    pub profile: Option<String>,
    /// The key `kernel` of that profile: the name that the machine of the
    /// session must report.
    pub kernel: Option<String>,
}

impl SessionRow {
    /// A row of the kind `kind` with the name `name` and the type `ty`,
    /// without `via`, profile and kernel.
    pub fn new(kind: SessionKind, name: &str, ty: Option<&'static dyn SessionType>) -> SessionRow {
        SessionRow {
            kind,
            name: name.to_owned(),
            ty,
            via: None,
            profile: None,
            kernel: None,
        }
    }

    /// Sets the session that `via` names.
    #[must_use]
    pub fn via(mut self, addr: SessionAddr) -> SessionRow {
        self.via = Some(addr);
        self
    }

    /// Sets the profile and its kernel.
    #[must_use]
    pub fn profile(mut self, profile: &str, kernel: Option<&str>) -> SessionRow {
        self.profile = Some(profile.to_owned());
        self.kernel = kernel.map(str::to_owned);
        self
    }
}

impl fmt::Debug for SessionRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRow")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("ty", &self.ty.map(|t| t.info().name))
            .field("via", &self.via)
            .finish_non_exhaustive()
    }
}

/// A session that a step or a row names, resolved when the program is
/// loaded (design/runtime.md, section 13.15).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionAddr {
    /// A null address: the target of the scope that holds the step
    /// (design/runtime.md, section 13.17).
    Target,
    /// A row of the table of a sequence around the place: `outward` 0 is
    /// the sequence that holds the step, or the table of the row itself
    /// for `via`.
    Row {
        /// The number of sequences outward.
        outward: usize,
        /// The index of the row in that table.
        index: usize,
    },
    /// A row of the table of the steps of the group itself. Only `on` of a
    /// group names one.
    Own(usize),
}

/// A step of the kind `session`: it binds the settings of a managed row of
/// the table of its sequence.
pub struct Binding {
    /// The index of the row.
    pub row: usize,
    /// The position of the name of the session in its declaration.
    pub pos: Pos,
    /// The settings that the declaration gives: the index of the setting in
    /// the order of the contract, and its expression, which receives the
    /// frame of the sequence.
    pub args: Vec<(usize, Expr)>,
}

/// A handler of a sequence (language.md, section 27).
#[derive(Clone)]
pub struct Handler {
    /// The name, for the event `handler`.
    pub name: String,
    /// The position of the name in the declaration.
    pub pos: Pos,
    /// Its steps. Its frame stands in the frame of the sequence that
    /// declares it.
    pub seq: Arc<Sequence>,
}

/// A module, as the head of an invocation names it.
#[derive(Clone)]
pub struct Module {
    /// The head of the invocation, or the name of the operation that the
    /// module is: the field `operation` of events.
    pub name: String,
    /// The file of the module: the field `module` of events.
    pub file: String,
    /// The parameters, in the order of their declarations.
    pub params: Vec<Param>,
    /// The steps, the handlers and the output of its scenario.
    pub seq: Arc<Sequence>,
    /// Whether the module is an operation (language.md, section 13.16).
    pub operation: bool,
    /// The default deadline of such an operation: the key `timeout` of the
    /// manifest. It reads no variable.
    pub timeout: Option<Expr>,
    /// `once: session`: the result of an invocation is kept for the time of
    /// the connection of its session (language.md, section 13.16).
    pub once: bool,
    /// The thing that such an operation manages: the key `manages` of the
    /// manifest.
    pub manages: Option<Manages>,
}

impl Module {
    /// The index of the parameter `name`.
    pub fn param_index(&self, name: &str) -> Option<usize> {
        self.params.iter().position(|p| p.name == name)
    }
}

/// A parameter, as the engine binds it.
#[derive(Clone)]
pub struct Param {
    /// The name, for messages and events.
    pub name: String,
    /// Whether it is a secret (secrets.md, section 1). The value of a
    /// secret of a module is redacted in the event of the invocation.
    pub secret: bool,
    /// The slot of the frame of the scenario that holds its value.
    pub slot: usize,
    /// The default, evaluated when the caller gives no value.
    pub default: Option<Expr>,
    /// The parameters whose values the default reads, as indexes into the
    /// same table. The default is evaluated after those of them that are
    /// not bound.
    pub reads: Vec<usize>,
}

impl Param {
    /// A parameter without a default.
    pub fn new(name: &str, slot: usize) -> Param {
        Param {
            name: name.to_owned(),
            secret: false,
            slot,
            default: None,
            reads: Vec::new(),
        }
    }

    /// A secret: a parameter without a default whose value is never shown.
    pub fn secret(name: &str, slot: usize) -> Param {
        Param {
            secret: true,
            ..Param::new(name, slot)
        }
    }

    /// Sets the default and the parameters that it reads.
    #[must_use]
    pub fn default(mut self, expr: Expr, reads: Vec<usize>) -> Param {
        self.default = Some(expr);
        self.reads = reads;
        self
    }
}

/// An expression with its position.
#[derive(Clone)]
pub struct Expr {
    /// The position of the expression.
    pub pos: Pos,
    /// Whether its value can be shown (secrets.md, section 2).
    pub level: Level,
    /// Its function.
    pub thunk: Thunk,
}

/// Whether a value can be shown (secrets.md, section 2). The checker gives
/// every expression a level; the engine redacts a value that is not public
/// and keeps it out of the messages of errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// The value can be shown.
    #[default]
    Public,
    /// The value is sensitive, and the author allowed it in an exposing
    /// sink with `expose`.
    Marked,
    /// The value must not be shown.
    Sensitive,
}

impl Level {
    /// Whether the value can be shown.
    pub fn is_public(self) -> bool {
        self == Level::Public
    }
}

/// A part of an argument that is a list or a block written in place, and
/// whose value is not public (secrets.md, section 7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// The element of a list at this index.
    Index(usize),
    /// The value of a map or a block at this key.
    Key(String),
}

impl Expr {
    /// An expression.
    pub fn new(
        pos: Pos,
        thunk: impl Fn(&mut Cx, &Frame<'_>) -> Result<Value, Stop> + Send + Sync + 'static,
    ) -> Expr {
        Expr {
            pos,
            level: Level::Public,
            thunk: Arc::new(thunk),
        }
    }

    /// Sets the level of the value.
    #[must_use]
    pub fn level(mut self, level: Level) -> Expr {
        self.level = level;
        self
    }
}

impl fmt::Debug for Expr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Expr")
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

/// A step of a sequence.
// The steps are built once when a program loads and live in vectors of a
// few rows; a box around the invocation would only add an indirection.
#[allow(clippy::large_enum_variant)]
pub enum Step {
    /// One entry of a `values` block: the value of the expression goes into
    /// the slot of the frame of the sequence.
    Value {
        /// The slot of the frame of the sequence.
        slot: usize,
        /// The expression.
        expr: Expr,
    },
    /// An invocation of an operation or of a module, or a group.
    Invoke(Invocation),
    /// A `match` step.
    Match(Match),
    /// The settings of a managed session.
    Session(Binding),
}

/// What a try of an execution performs (design/runtime.md, section 13.6).
#[derive(Clone)]
pub enum Body {
    /// An operation of the runtime.
    Op(&'static dyn Operation),
    /// A module.
    Module(Arc<Module>),
    /// A group: the sequence of its `steps`.
    Group(Arc<Sequence>),
}

/// A handler that a step notifies, resolved when the program is loaded: the
/// sequence that declares it, as a number of sequences outward from the
/// sequence that holds the step, and its index there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Notify {
    /// 0 for the sequence that holds the step, 1 for the sequence around
    /// it.
    pub outward: usize,
    /// The index of the handler in that sequence.
    pub index: usize,
}

/// An invocation of an operation or of a module, or a group.
#[derive(Clone)]
pub struct Invocation {
    /// What a try performs.
    pub body: Body,
    /// The position of the head of the step: the first name of the
    /// operation, or the word `group`.
    pub pos: Pos,
    /// The guard, `when`.
    pub guard: Option<Expr>,
    /// The title.
    pub title: Option<Expr>,
    /// The arguments that the invocation gives, in the order of the source.
    pub args: Vec<Arg>,
    /// The output of the invocation.
    pub output: Option<Expr>,
    /// The policies, in the order of the source.
    pub policies: Vec<(Policy, Expr)>,
    /// The slot of the frame of the sequence that receives the result, for
    /// the name after `as`.
    pub slot: Option<usize>,
    /// The steps of `on failure`.
    pub on_failure: Option<Arc<Sequence>>,
    /// The steps of `always`.
    pub always: Option<Arc<Sequence>>,
    /// The handlers that the step notifies.
    pub notify: Vec<Notify>,
    /// `deferHandlers`: the sequence around a module invocation or a group
    /// runs its handlers (language.md, section 27.8).
    pub defer: bool,
    /// The collection of `each`: the step is repeated for every element.
    pub each: Option<Expr>,
    /// `concurrency`: how many iterations, or steps of a group without
    /// `each`, run at the same time.
    pub concurrency: Option<Expr>,
    /// `maxFailures`: after how many failures no further iteration or step
    /// starts.
    pub max_failures: Option<Expr>,
    /// `sharedLimit`: how many executions of the step run at the same time
    /// in the whole run (execution.md, section 5.4).
    pub shared_limit: Option<Expr>,
    /// The fields of the result that are sensitive (secrets.md, section
    /// 3): no piece of the output of a process is reported for such a
    /// field, and the event `finished` redacts it.
    pub sensitive: Vec<String>,
    /// `sensitive: true`: no event shows an argument or the key of an
    /// iteration, and the same holds for the steps inside a module
    /// (secrets.md, section 7.1).
    pub private: bool,
    /// The key `target`: the session before the head. An operation works on
    /// it, and a module has it as the target of its sequence.
    pub target: Option<SessionAddr>,
    /// The key `on` of a group: the target of its steps, its handlers and
    /// its hooks.
    pub on: Option<SessionAddr>,
    /// The key `using` of a module invocation: one session for each
    /// required row of the module, in the order of those rows.
    pub using: Vec<SessionAddr>,
}

/// A policy of an invocation (execution.md, section 3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    /// `timeout`: a `duration` above `0s`.
    Timeout,
    /// `attempts`: an `int` of at least 1.
    Attempts,
    /// `delay`: a `duration` that is not negative.
    Delay,
    /// `allowFail`: a `bool`.
    AllowFail,
    /// `changedWhen`: a `bool` that can read `result`.
    ChangedWhen,
    /// `failedWhen`: a `bool` that can read `result`.
    FailedWhen,
}

/// An argument of an invocation.
#[derive(Clone)]
pub struct Arg {
    /// The index of the argument in the order of the contract, or of the
    /// parameter in the table of the module.
    pub index: usize,
    /// The expression. Its position is the position of the value, where an
    /// argument outside its limits is reported.
    pub expr: Expr,
    /// The parts that are not public, for a list or a block written in
    /// place whose expression is not public. Empty: the whole value is
    /// redacted.
    pub parts: Vec<Part>,
}

impl Arg {
    /// The value as an event shows it: redacted as a whole, or part by
    /// part (secrets.md, section 7).
    pub fn shown(&self, value: &Value) -> Value {
        if self.expr.level.is_public() {
            return value.clone();
        }
        if self.parts.is_empty() {
            return Value::NOT_KEPT;
        }
        if let Some(items) = value.as_list() {
            let items = items
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    if self.parts.contains(&Part::Index(i)) {
                        Value::NOT_KEPT
                    } else {
                        v.clone()
                    }
                })
                .collect();
            return Value::list(items);
        }
        if let Some(map) = value.as_map() {
            let entries: Vec<(Value, Value)> = map
                .iter()
                .map(|(k, v)| {
                    let hidden = self
                        .parts
                        .iter()
                        .any(|p| matches!(p, Part::Key(key) if key == k));
                    let v = if hidden { Value::NOT_KEPT } else { v.clone() };
                    (Value::str(k), v)
                })
                .collect();
            if let Ok(map) = Value::map(entries) {
                return map;
            }
        }
        Value::NOT_KEPT
    }
}

/// An argument name that the contract of the operation, or the module,
/// does not have.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UnknownArg {
    /// The operation or the module.
    pub operation: String,
    /// The name.
    pub name: String,
}

impl fmt::Display for UnknownArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the operation {} has no argument {:?}",
            self.operation, self.name
        )
    }
}

impl std::error::Error for UnknownArg {}

impl Invocation {
    /// An invocation of `op` at `pos` without guard, title,
    /// arguments, output or slot.
    pub fn new(op: &'static dyn Operation, pos: Pos) -> Invocation {
        Invocation::of(Body::Op(op), pos)
    }

    /// An invocation of `module` at `pos`.
    pub fn module(module: Arc<Module>, pos: Pos) -> Invocation {
        Invocation::of(Body::Module(module), pos)
    }

    /// A group with the sequence of its `steps`, at the position of the
    /// word `group`.
    pub fn group(steps: Arc<Sequence>, pos: Pos) -> Invocation {
        Invocation::of(Body::Group(steps), pos)
    }

    fn of(body: Body, pos: Pos) -> Invocation {
        Invocation {
            body,
            pos,
            guard: None,
            title: None,
            args: Vec::new(),
            output: None,
            policies: Vec::new(),
            slot: None,
            on_failure: None,
            always: None,
            notify: Vec::new(),
            defer: false,
            each: None,
            concurrency: None,
            max_failures: None,
            shared_limit: None,
            sensitive: Vec::new(),
            private: false,
            target: None,
            on: None,
            using: Vec::new(),
        }
    }

    /// Adds the argument `name`, after the arguments added before.
    pub fn arg(mut self, name: &str, expr: Expr) -> Result<Invocation, UnknownArg> {
        let (operation, index) = match &self.body {
            Body::Op(op) => (op.info().name.to_owned(), op.info().arg_index(name)),
            Body::Module(module) => (module.name.clone(), module.param_index(name)),
            Body::Group(_) => ("group".to_owned(), None),
        };
        let index = index.ok_or_else(|| UnknownArg {
            operation,
            name: name.to_owned(),
        })?;
        self.args.push(Arg {
            index,
            expr,
            parts: Vec::new(),
        });
        Ok(self)
    }

    /// Sets the parts of the argument added last that are not public.
    #[must_use]
    pub fn parts(mut self, parts: Vec<Part>) -> Invocation {
        if let Some(arg) = self.args.last_mut() {
            arg.parts = parts;
        }
        self
    }

    /// Sets the fields of the result that are sensitive.
    #[must_use]
    pub fn sensitive(mut self, fields: Vec<String>) -> Invocation {
        self.sensitive = fields;
        self
    }

    /// Hides the arguments of the invocation and the steps inside it.
    #[must_use]
    pub fn private(mut self) -> Invocation {
        self.private = true;
        self
    }

    /// The level of the output of an execution: that of the expression that
    /// gives it. That is `output` of the step, or else the output of the
    /// module or of the group (secrets.md, section 3).
    fn output_level(&self) -> Level {
        let inside = match &self.body {
            Body::Op(_) => None,
            Body::Module(m) => m.seq.output.as_ref(),
            Body::Group(seq) => seq.output.as_ref(),
        };
        let expr = self.output.as_ref().or(inside);
        expr.map_or(Level::Public, |e| e.level)
    }

    /// Whether an event hides the field `name` of the result. The tables
    /// name the fields that the contract or the property `sensitive` covers,
    /// and a group has no such list, so the level of the output counts for
    /// every step.
    pub(crate) fn hides(&self, name: &str) -> bool {
        self.sensitive.iter().any(|f| f == name)
            || (name == "output" && !self.output_level().is_public())
    }

    /// Sets the guard.
    #[must_use]
    pub fn guard(mut self, expr: Expr) -> Invocation {
        self.guard = Some(expr);
        self
    }

    /// Sets the title.
    #[must_use]
    pub fn title(mut self, expr: Expr) -> Invocation {
        self.title = Some(expr);
        self
    }

    /// Sets the output.
    #[must_use]
    pub fn output(mut self, expr: Expr) -> Invocation {
        self.output = Some(expr);
        self
    }

    /// Adds a policy, after the policies added before.
    #[must_use]
    pub fn policy(mut self, policy: Policy, expr: Expr) -> Invocation {
        self.policies.push((policy, expr));
        self
    }

    /// Sets the slot that receives the result.
    #[must_use]
    pub fn slot(mut self, slot: usize) -> Invocation {
        self.slot = Some(slot);
        self
    }

    /// Sets the steps of `on failure`.
    #[must_use]
    pub fn on_failure(mut self, seq: Arc<Sequence>) -> Invocation {
        self.on_failure = Some(seq);
        self
    }

    /// Sets the steps of `always`.
    #[must_use]
    pub fn always(mut self, seq: Arc<Sequence>) -> Invocation {
        self.always = Some(seq);
        self
    }

    /// Adds a handler that the step notifies: the handler `index` of the
    /// sequence `outward` sequences around the one that holds the step.
    #[must_use]
    pub fn notify(mut self, outward: usize, index: usize) -> Invocation {
        self.notify.push(Notify { outward, index });
        self
    }

    /// Lets the sequence around the step run the handlers of the module or of
    /// the group: `deferHandlers: true` (language.md, section 27.8).
    #[must_use]
    pub fn defer_handlers(mut self) -> Invocation {
        self.defer = true;
        self
    }

    /// Repeats the step for every element of the collection.
    #[must_use]
    pub fn each(mut self, collection: Expr) -> Invocation {
        self.each = Some(collection);
        self
    }

    /// Sets `concurrency`: of the iterations, or of the steps of a group
    /// without `each`.
    #[must_use]
    pub fn concurrency(mut self, expr: Expr) -> Invocation {
        self.concurrency = Some(expr);
        self
    }

    /// Sets `maxFailures`.
    #[must_use]
    pub fn max_failures(mut self, expr: Expr) -> Invocation {
        self.max_failures = Some(expr);
        self
    }

    /// Sets `sharedLimit`.
    #[must_use]
    pub fn shared_limit(mut self, expr: Expr) -> Invocation {
        self.shared_limit = Some(expr);
        self
    }

    /// Sets the session before the head.
    #[must_use]
    pub fn target(mut self, addr: SessionAddr) -> Invocation {
        self.target = Some(addr);
        self
    }

    /// Sets `on` of a group.
    #[must_use]
    pub fn on(mut self, addr: SessionAddr) -> Invocation {
        self.on = Some(addr);
        self
    }

    /// Adds a binding of `using`, after the bindings added before.
    #[must_use]
    pub fn using(mut self, addr: SessionAddr) -> Invocation {
        self.using.push(addr);
        self
    }
}

/// A `match` step (execution.md, section 7).
#[derive(Clone)]
pub struct Match {
    /// The position of the word `match`.
    pub pos: Pos,
    /// The subject.
    pub subject: Expr,
    /// The cases: one row for each pattern, in the order of the source. The
    /// alternatives of one case share its sequence.
    pub cases: Vec<(Expr, Arc<Sequence>)>,
    /// The steps of `else`.
    pub otherwise: Option<Arc<Sequence>>,
    /// The slot of the frame of the sequence that receives the result.
    pub slot: Option<usize>,
}

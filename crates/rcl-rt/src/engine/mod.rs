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
//! This part of the engine runs a sequence of `values` entries and
//! invocations. An invocation is executed by the steps of execution.md,
//! section 2, without hooks and repetition: the guard, the description, the
//! policies, the arguments, the tries with their waits, deadline and
//! `failedWhen`, then `changedWhen` and the output, and the publication. The
//! first failure that `allowFail` does not tolerate ends the run.

mod frame;
pub mod mode;
pub mod op;
mod run;

use std::fmt;

pub use frame::Frame;
pub use mode::Mode;
pub use op::{Args, DEFAULT_TIMEOUT, Failure, OpCx, OpInfo, Operation, Outcome, Progress};
pub use run::{Env, RunResult, run};

use crate::diag::{EvalError, Pos};
use crate::event::Position;
use crate::value::Value;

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
}

impl Cx {
    pub(crate) fn new(dry_run: bool) -> Cx {
        Cx {
            dry_run,
            error: None,
        }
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

/// The function of one expression: a guard, a description, a policy, an
/// argument, an output, a default, or an entry of `values`. It reads variables from the
/// frame and gives a value, an error, or Unknown.
pub type Thunk = Box<dyn Fn(&mut Cx, &Frame<'_>) -> Result<Value, Stop> + Send + Sync>;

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

/// A scenario: its parameters, its steps and its output.
pub struct Scenario {
    /// The parameters, in the order in which their defaults are evaluated.
    pub params: Vec<Param>,
    /// The number of slots of the frame of the scenario.
    pub slots: usize,
    /// The steps.
    pub steps: Vec<Step>,
    /// The output, if the scenario declares one.
    pub output: Option<Expr>,
}

/// A parameter, as the engine binds it.
pub struct Param {
    /// The name, for messages.
    pub name: String,
    /// The slot of the frame of the scenario that holds its value.
    pub slot: usize,
    /// The default, evaluated when the caller gives no value.
    pub default: Option<Expr>,
}

/// An expression with its position.
pub struct Expr {
    /// The position of the expression.
    pub pos: Pos,
    /// Its function.
    pub thunk: Thunk,
}

impl Expr {
    /// An expression.
    pub fn new(
        pos: Pos,
        thunk: impl Fn(&mut Cx, &Frame<'_>) -> Result<Value, Stop> + Send + Sync + 'static,
    ) -> Expr {
        Expr {
            pos,
            thunk: Box::new(thunk),
        }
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
pub enum Step {
    /// One entry of a `values` block: the value of the expression goes into
    /// the slot.
    Value {
        /// The slot of the current frame.
        slot: usize,
        /// The expression.
        expr: Expr,
    },
    /// An invocation of an operation.
    Invoke(Invocation),
}

/// An invocation of an operation.
pub struct Invocation {
    /// The operation.
    pub op: &'static dyn Operation,
    /// The position of the head of the step: the first name of the
    /// operation.
    pub pos: Pos,
    /// The guard, `when`.
    pub guard: Option<Expr>,
    /// The description.
    pub description: Option<Expr>,
    /// The arguments that the invocation gives, in the order of the source.
    pub args: Vec<Arg>,
    /// The output of the invocation.
    pub output: Option<Expr>,
    /// The policies, in the order of the source.
    pub policies: Vec<(Policy, Expr)>,
    /// The slot of the current frame that receives the result. It is set
    /// when the step has a name after `as`, or an output or a condition
    /// that reads `result`: these see the result of the try in this slot.
    pub slot: Option<usize>,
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
pub struct Arg {
    /// The index of the argument in the order of the contract.
    pub index: usize,
    /// The expression. Its position is the position of the value, where an
    /// argument outside its limits is reported.
    pub expr: Expr,
}

/// An argument name that the contract of the operation does not have.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct UnknownArg {
    /// The operation.
    pub operation: &'static str,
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
    /// An invocation of `op` at `pos` without guard, description,
    /// arguments, output or slot.
    pub fn new(op: &'static dyn Operation, pos: Pos) -> Invocation {
        Invocation {
            op,
            pos,
            guard: None,
            description: None,
            args: Vec::new(),
            output: None,
            policies: Vec::new(),
            slot: None,
        }
    }

    /// Adds the argument `name`, after the arguments added before.
    pub fn arg(mut self, name: &str, expr: Expr) -> Result<Invocation, UnknownArg> {
        let info = self.op.info();
        let index = info.arg_index(name).ok_or_else(|| UnknownArg {
            operation: info.name,
            name: name.to_owned(),
        })?;
        self.args.push(Arg { index, expr });
        Ok(self)
    }

    /// Sets the guard.
    pub fn guard(mut self, expr: Expr) -> Invocation {
        self.guard = Some(expr);
        self
    }

    /// Sets the description.
    pub fn description(mut self, expr: Expr) -> Invocation {
        self.description = Some(expr);
        self
    }

    /// Sets the output.
    pub fn output(mut self, expr: Expr) -> Invocation {
        self.output = Some(expr);
        self
    }

    /// Adds a policy, after the policies added before.
    pub fn policy(mut self, policy: Policy, expr: Expr) -> Invocation {
        self.policies.push((policy, expr));
        self
    }

    /// Sets the slot that receives the result.
    pub fn slot(mut self, slot: usize) -> Invocation {
        self.slot = Some(slot);
        self
    }
}

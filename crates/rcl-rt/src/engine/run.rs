//! One run of a scenario: binding the parameters, the steps in their order,
//! and the output.

use crate::clock::Clock;
use crate::diag::{Code, EvalError};
use crate::engine::mode::{Action, Mode};
use crate::engine::op::{self, Args, OpCx, OpInfo, Outcome, Progress};
use crate::engine::{Cx, Expr, Frame, Invocation, Program, Step, Stop};
use crate::event::{Event, Position, RunError, RunStatus, Sink, StepInfo};
use crate::host::Machine;
use crate::ops;
use crate::value::Value;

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
    let mut engine = Engine {
        program,
        cx: Cx::new(env.mode.dry_run()),
        env,
        unknown_position: Position::new("", 0, 0),
    };
    let mut frame = Frame::root(program.scenario.slots);
    let result = engine
        .bind(&mut frame, args)
        .and_then(|()| engine.sequence(&program.scenario.steps, &mut frame))
        .and_then(|()| match &program.scenario.output {
            Some(expr) => engine
                .eval(expr, &frame)
                .map(Some)
                .map_err(|e| engine.run_error(e)),
            None => Ok(None),
        });
    let duration = engine.env.clock.elapsed() - start;
    let (status, error, output) = match result {
        Ok(output) => (RunStatus::Success, None, output),
        Err(error) => (RunStatus::Failed, Some(error), None),
    };
    let time = engine.env.clock.now();
    engine.env.sink.event(&Event::End {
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

struct Engine<'r, 'e> {
    program: &'r Program,
    env: &'r mut Env<'e>,
    cx: Cx,
    unknown_position: Position,
}

/// The common fields of a result (operations.md, section 1.1).
struct Common {
    status: &'static str,
    progress: Progress,
    changed: Option<bool>,
    attempts: i64,
    duration: i64,
    error: Value,
}

impl Common {
    fn skipped(duration: i64) -> Common {
        Common {
            status: "skipped",
            progress: Progress::NotStarted,
            changed: Some(false),
            attempts: 0,
            duration,
            error: Value::NULL,
        }
    }

    fn not_started(error: &EvalError, duration: i64) -> Common {
        Common {
            status: "failed",
            progress: Progress::NotStarted,
            changed: Some(false),
            attempts: 0,
            duration,
            error: op::error_value(error.code, &error.message),
        }
    }

    fn of(outcome: &Outcome, attempts: i64, duration: i64) -> Common {
        match &outcome.failure {
            None => Common {
                status: "success",
                progress: Progress::Completed,
                changed: outcome.changed,
                attempts,
                duration,
                error: Value::NULL,
            },
            Some(f) => Common {
                status: "failed",
                progress: f.progress,
                changed: outcome.changed,
                attempts,
                duration,
                error: op::error_value(f.code, &f.message),
            },
        }
    }
}

/// Builds the result record of an operation. `output` is Missing for a step
/// without an output, and before the output is evaluated. `fields` holds
/// the result fields of the contract, or nothing if all are absent.
fn result(info: &OpInfo, common: Common, output: Value, fields: Vec<Value>) -> Value {
    let ty = info.result;
    let mut values = Vec::with_capacity(ty.len());
    values.push(Value::from_static(common.status));
    values.push(Value::from_static(common.progress.as_str()));
    values.push(Value::bool(common.status == "success"));
    values.push(Value::bool(common.status == "failed"));
    values.push(Value::bool(common.status == "skipped"));
    values.push(common.changed.map_or(Value::NULL, Value::bool));
    values.push(Value::int(common.attempts));
    values.push(Value::duration(common.duration));
    values.push(common.error);
    values.push(output);
    let count = info.result_fields();
    if fields.is_empty() {
        values.extend(std::iter::repeat_n(Value::MISSING, count));
    } else {
        assert_eq!(
            fields.len(),
            count,
            "the operation {} gave {} result fields, its contract has {count}",
            info.name,
            fields.len()
        );
        values.extend(fields);
    }
    Value::record(ty, values)
}

impl Engine<'_, '_> {
    fn position(&self, pos: crate::diag::Pos) -> &Position {
        self.program.position(pos).unwrap_or(&self.unknown_position)
    }

    fn run_error(&self, e: EvalError) -> RunError {
        RunError {
            code: e.code,
            at: self.program.position(e.pos).cloned(),
            message: super::error_message(e, &self.program.positions),
        }
    }

    fn eval(&mut self, expr: &Expr, frame: &Frame<'_>) -> Result<Value, EvalError> {
        match (expr.thunk)(&mut self.cx, frame) {
            Ok(v) => Ok(v),
            Err(Stop::Error(e)) => Err(e),
            Err(Stop::Unknown) => panic!("an expression read an unknown value outside a dry run"),
        }
    }

    fn bind(&mut self, frame: &mut Frame<'_>, args: Vec<Option<Value>>) -> Result<(), RunError> {
        let params = &self.program.scenario.params;
        assert_eq!(
            args.len(),
            params.len(),
            "a run needs one argument for each parameter"
        );
        let mut omitted = Vec::new();
        for (param, arg) in params.iter().zip(args) {
            match arg {
                Some(value) => frame.set(param.slot, value),
                None => omitted.push(param),
            }
        }
        for param in omitted {
            let Some(default) = &param.default else {
                panic!("the parameter {} has no value and no default", param.name);
            };
            let value = self.eval(default, frame).map_err(|e| self.run_error(e))?;
            frame.set_default(param.slot, value);
        }
        Ok(())
    }

    fn sequence(&mut self, steps: &[Step], frame: &mut Frame<'_>) -> Result<(), RunError> {
        for step in steps {
            match step {
                Step::Value { slot, expr } => {
                    let value = self.eval(expr, frame).map_err(|e| self.run_error(e))?;
                    frame.set(*slot, value);
                }
                Step::Invoke(inv) => self.invoke(inv, frame)?,
            }
        }
        Ok(())
    }

    fn finished(
        &mut self,
        inv: &Invocation,
        depth: usize,
        description: Option<&str>,
        attempt: u32,
        result: &Value,
        error_at: Option<&Position>,
    ) {
        let info = inv.op.info();
        let time = self.env.clock.now();
        let at = self.position(inv.pos).clone();
        let machine = info.host.then(|| self.env.target.name().to_owned());
        self.env.sink.event(&Event::Finished {
            time,
            step: StepInfo {
                description,
                machine: machine.as_deref(),
                ..StepInfo::new(&at, info.name, depth)
            },
            attempt,
            result,
            error_at,
        });
    }

    /// A false guard and a satisfied path condition publish the same result.
    fn skip(
        &mut self,
        inv: &Invocation,
        frame: &mut Frame<'_>,
        description: Option<&str>,
        started: i64,
    ) {
        let duration = self.env.clock.elapsed() - started;
        let r = result(
            inv.op.info(),
            Common::skipped(duration),
            Value::MISSING,
            Vec::new(),
        );
        self.finished(inv, frame.depth(), description, 0, &r, None);
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
    }

    /// Ends an execution that failed before the operation started.
    fn not_started(
        &mut self,
        inv: &Invocation,
        frame: &mut Frame<'_>,
        description: Option<&str>,
        error: EvalError,
        started: i64,
    ) -> Result<(), RunError> {
        let duration = self.env.clock.elapsed() - started;
        let common = Common::not_started(&error, duration);
        let r = result(inv.op.info(), common, Value::MISSING, Vec::new());
        let error = self.run_error(error);
        self.finished(inv, frame.depth(), description, 0, &r, error.at.as_ref());
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
        Err(error)
    }

    fn invoke(&mut self, inv: &Invocation, frame: &mut Frame<'_>) -> Result<(), RunError> {
        let info = inv.op.info();
        let started = self.env.clock.elapsed();

        // 1. The guard.
        if let Some(guard) = &inv.guard {
            match self.eval(guard, frame) {
                Ok(v) if ops::truth(&v) => {}
                Ok(_) => {
                    self.skip(inv, frame, None, started);
                    return Ok(());
                }
                Err(e) => return self.not_started(inv, frame, None, e, started),
            }
        }

        // 2. The description.
        let description = match &inv.description {
            None => None,
            Some(expr) => match self.eval(expr, frame) {
                Ok(v) => Some(v.as_str().expect("a description is a string").to_owned()),
                Err(e) => return self.not_started(inv, frame, None, e, started),
            },
        };
        let description = description.as_deref();

        // 4. The arguments, in the order of the source, and the limits of
        // the contract.
        let mut args = Args::new(info.args.len());
        let mut named: Vec<(&str, Value)> = Vec::with_capacity(inv.args.len());
        for arg in &inv.args {
            match self.eval(&arg.expr, frame) {
                Ok(v) => {
                    args.set(arg.index, v.clone());
                    named.push((info.args[arg.index], v));
                }
                Err(e) => return self.not_started(inv, frame, description, e, started),
            }
        }
        if let Err(bad) = inv.op.check(&args) {
            let pos = inv
                .args
                .iter()
                .find(|a| a.index == bad.index)
                .map_or(inv.pos, |a| a.expr.pos);
            let e = EvalError::new(Code::INVALID_ARGUMENT, pos, bad.message);
            return self.not_started(inv, frame, description, e, started);
        }

        // 5. Check the target before the first try, even in a dry run.
        match inv.op.should_skip(self.env.target, &args) {
            Ok(false) => {}
            Ok(true) => {
                self.skip(inv, frame, description, started);
                return Ok(());
            }
            Err(failure) => {
                let e = EvalError::new(failure.code, inv.pos, failure.message);
                return self.not_started(inv, frame, description, e, started);
            }
        }

        match self.env.mode.action(info) {
            Action::Perform => {}
            other => panic!("the mode asked for {other:?}, which this engine does not do yet"),
        }
        let time = self.env.clock.now();
        let at = self.position(inv.pos).clone();
        let machine = info.host.then(|| self.env.target.name().to_owned());
        let step = StepInfo {
            description,
            machine: machine.as_deref(),
            ..StepInfo::new(&at, info.name, frame.depth())
        };
        self.env.sink.event(&Event::Started {
            time,
            step,
            attempt: 1,
            args: &named,
        });
        let mut cx = OpCx {
            clock: self.env.clock,
            machine: self.env.target,
        };
        let outcome = inv.op.perform(&mut cx, &args);
        let duration = self.env.clock.elapsed() - started;
        let mut failure = outcome.failure.as_ref().map(|f| RunError {
            code: f.code,
            message: f.message.clone(),
            at: Some(at.clone()),
        });
        let common = Common::of(&outcome, 1, duration);
        let mut r = result(info, common, Value::MISSING, outcome.fields.clone());

        // 6. The output, after a success. It reads the result without an
        // output, and the step publishes a new record with the output.
        if failure.is_none()
            && let Some(output) = &inv.output
        {
            if let Some(slot) = inv.slot {
                frame.set(slot, r.clone());
            }
            match self.eval(output, frame) {
                Ok(v) => {
                    let common = Common::of(&outcome, 1, duration);
                    r = result(info, common, v, outcome.fields.clone());
                }
                Err(e) => {
                    let common = Common {
                        error: op::error_value(e.code, &e.message),
                        status: "failed",
                        progress: Progress::Completed,
                        ..Common::of(&outcome, 1, duration)
                    };
                    r = result(info, common, Value::MISSING, outcome.fields.clone());
                    failure = Some(self.run_error(e));
                }
            }
        }

        // 9. The publication.
        self.finished(
            inv,
            frame.depth(),
            description,
            1,
            &r,
            failure.as_ref().and_then(|e| e.at.as_ref()),
        );
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
        failure.map_or(Ok(()), Err)
    }
}

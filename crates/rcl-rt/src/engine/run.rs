//! One run of a scenario: binding the parameters, the steps in their order,
//! and the output.

use crate::clock::{Clock, Waited, Watch};
use crate::diag::{Code, EvalError};
use crate::engine::mode::{Action, Mode};
use crate::engine::op::{self, Args, Failure, OpCx, OpInfo, Outcome, Progress};
use crate::engine::output::Pieces;
use crate::engine::{Cx, Expr, Frame, Invocation, Policy, Program, Step, Stop};
use crate::event::{Event, Position, RunError, RunStatus, Sink, StepInfo, Stream};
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
        title: Option<&str>,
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
                title,
                machine: machine.as_deref(),
                ..StepInfo::new(&at, info.event_name(), depth)
            },
            attempt,
            result,
            error_at,
        });
    }

    /// A false guard and a satisfied path condition publish the same result.
    fn skip(&mut self, inv: &Invocation, frame: &mut Frame<'_>, title: Option<&str>, started: i64) {
        let duration = self.env.clock.elapsed() - started;
        let r = result(
            inv.op.info(),
            Common::skipped(duration),
            Value::MISSING,
            Vec::new(),
        );
        self.finished(inv, frame.depth(), title, 0, &r, None);
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
    }

    /// Ends an execution that failed before the operation started.
    fn not_started(
        &mut self,
        inv: &Invocation,
        frame: &mut Frame<'_>,
        title: Option<&str>,
        error: EvalError,
        started: i64,
    ) -> Result<(), RunError> {
        let duration = self.env.clock.elapsed() - started;
        let common = Common::not_started(&error, duration);
        let r = result(inv.op.info(), common, Value::MISSING, Vec::new());
        let error = self.run_error(error);
        self.finished(inv, frame.depth(), title, 0, &r, error.at.as_ref());
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
        Err(error)
    }

    /// Step 3 of execution.md, section 2: the policies in the order of the
    /// source, except `changedWhen` and `failedWhen`. A value outside its
    /// limits is `RCL4005` at the value. The deadline counts from `found`,
    /// the moment when the guard was found true.
    fn policies(
        &mut self,
        inv: &Invocation,
        frame: &Frame<'_>,
        found: i64,
    ) -> Result<Bound, EvalError> {
        let mut timeout = inv.op.info().timeout;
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
            let value = self.eval(expr, frame)?;
            let outside = |message: &str| EvalError::new(Code::INVALID_ARGUMENT, expr.pos, message);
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
        bound.deadline = timeout.map(|t| found.saturating_add(t));
        Ok(bound)
    }

    /// The condition `policy` of the invocation, evaluated with the result
    /// `r` of the try in the slot of the result.
    fn condition(
        &mut self,
        inv: &Invocation,
        policy: Policy,
        frame: &mut Frame<'_>,
        r: Value,
    ) -> Option<Result<bool, EvalError>> {
        let (_, expr) = inv.policies.iter().find(|(p, _)| *p == policy)?;
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
        Some(self.eval(expr, frame).map(|v| ops::truth(&v)))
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
        let found = self.env.clock.elapsed();

        // 2. The title.
        let title = match &inv.title {
            None => None,
            Some(expr) => match self.eval(expr, frame) {
                Ok(v) => Some(v.as_str().expect("a title is a string").to_owned()),
                Err(e) => return self.not_started(inv, frame, None, e, started),
            },
        };
        let title = title.as_deref();

        // 3. The policies.
        let bound = match self.policies(inv, frame, found) {
            Ok(bound) => bound,
            Err(e) => return self.not_started(inv, frame, title, e, started),
        };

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
                Err(e) => return self.not_started(inv, frame, title, e, started),
            }
        }
        if let Err(bad) = inv.op.check(&args) {
            let pos = inv
                .args
                .iter()
                .find(|a| a.index == bad.index)
                .map_or(inv.pos, |a| a.expr.pos);
            let e = EvalError::new(Code::INVALID_ARGUMENT, pos, bad.message);
            return self.not_started(inv, frame, title, e, started);
        }
        match self.env.mode.action(info) {
            Action::Perform => {}
            other => panic!("the mode asked for {other:?}, which this engine does not do yet"),
        }

        // 5. The tries.
        let at = self.position(inv.pos).clone();
        let machine = info.host.then(|| self.env.target.name().to_owned());
        let step = StepInfo {
            title,
            machine: machine.as_deref(),
            ..StepInfo::new(&at, info.event_name(), frame.depth())
        };
        let watch = Watch {
            clock: self.env.clock,
            deadline: bound.deadline,
        };
        let mut tries: u32 = 0;
        // `changed` over the tries before the last one.
        let mut before = Some(false);
        let mut last: Option<Outcome> = None;
        // An error of evaluation after a try: it has its own position.
        let mut cause: Option<EvalError> = None;
        loop {
            if watch.passed() {
                last = Some(expired(last));
                break;
            }
            // The paths of the contract are checked before each try
            // (operations.md, section 3.6). A check that fails starts no
            // try, and its failure ends the execution. The deadline also
            // covers the check.
            let check = inv.op.should_skip(self.env.target, &args);
            if matches!(check, Ok(false)) && watch.passed() {
                last = Some(expired(last));
                break;
            }
            let outcome = match check {
                Ok(false) => {
                    tries += 1;
                    let time = self.env.clock.now();
                    self.env.sink.event(&Event::Started {
                        time,
                        step,
                        attempt: tries,
                        args: &named,
                    });
                    let clock = self.env.clock;
                    let mut pieces = self
                        .env
                        .sink
                        .wants_output()
                        .then(|| Pieces::new(&mut *self.env.sink, clock, step, tries));
                    let mut output = |stream: Stream, bytes: &[u8]| {
                        if let Some(p) = &mut pieces {
                            p.take(stream, bytes);
                        }
                    };
                    let mut cx = OpCx {
                        clock,
                        machine: self.env.target,
                        deadline: bound.deadline,
                        output: &mut output,
                        dry_run: self.env.mode.dry_run(),
                    };
                    let outcome = inv.op.perform(&mut cx, &args);
                    if let Some(p) = pieces {
                        p.finish();
                    }
                    outcome
                }
                Ok(true) if last.is_none() => {
                    self.skip(inv, frame, title, started);
                    return Ok(());
                }
                Ok(true) => break,
                Err(failure) => {
                    if let Some(previous) = &last {
                        before = aggregate(before, previous.changed);
                    }
                    last = Some(Outcome::failure(failure, Some(false)));
                    break;
                }
            };
            if let Some(previous) = &last {
                before = aggregate(before, previous.changed);
            }

            // `failedWhen` judges a try that did its work: a success, or a
            // process whose exit code is not accepted (execution.md,
            // section 3.3). `fail` with the code of that failure is not a
            // process.
            let did_work = outcome
                .failure
                .as_ref()
                .is_none_or(|f| f.code == Code::UNACCEPTED_EXIT_CODE && !f.explicit);
            let mut outcome = outcome;
            if did_work {
                let duration = self.env.clock.elapsed() - started;
                let r = result(
                    info,
                    Common::of(&outcome, tries.into(), duration),
                    Value::MISSING,
                    outcome.fields.clone(),
                );
                match self.condition(inv, Policy::FailedWhen, frame, r) {
                    None => {}
                    Some(Ok(true)) => {
                        outcome.failure = Some(Failure::new(
                            Code::CONDITION_FAILED,
                            Progress::Completed,
                            "the condition failedWhen is true",
                        ));
                    }
                    Some(Ok(false)) => outcome.failure = None,
                    Some(Err(e)) => {
                        outcome.failure = Some(Failure::new(e.code, Progress::Completed, ""));
                        cause = Some(e);
                    }
                }
            }

            let again = match &outcome.failure {
                None => false,
                Some(_) if cause.is_some() => false,
                Some(f) => {
                    i64::from(tries) < bound.attempts
                        && retried(f.code)
                        && !f.explicit
                        && (f.progress != Progress::Unknown || inv.op.safe_to_repeat(&args))
                }
            };
            last = Some(outcome);
            if !again {
                break;
            }
            if watch.passed() {
                last = Some(expired(last));
                break;
            }
            if bound.delay > 0 {
                let time = self.env.clock.now();
                self.env.sink.event(&Event::Waiting {
                    time,
                    step,
                    attempt: tries,
                    wait: bound.delay,
                    session: None,
                });
                match watch.wait(bound.delay) {
                    Waited::Done => {}
                    Waited::Deadline => {
                        last = Some(expired(last));
                        break;
                    }
                    Waited::Canceled => {
                        last = Some(canceled(last));
                        break;
                    }
                }
            }
        }
        let mut last = last.expect("a try was made or the deadline passed");

        // 6. `changedWhen` and the output, after a success. Both read the
        // result without an output, and the step publishes a new record
        // with the output.
        let mut output = Value::MISSING;
        if last.failure.is_none() {
            let duration = self.env.clock.elapsed() - started;
            let r = result(
                info,
                Common::of(&last, tries.into(), duration),
                Value::MISSING,
                last.fields.clone(),
            );
            match self.condition(inv, Policy::ChangedWhen, frame, r) {
                None => {}
                Some(Ok(changed)) => {
                    last.changed = Some(changed && !inv.op.read_only(&args));
                }
                Some(Err(e)) => {
                    last.failure = Some(Failure::new(e.code, Progress::Completed, ""));
                    cause = Some(e);
                }
            }
        }
        if last.failure.is_none()
            && let Some(expr) = &inv.output
        {
            if let Some(slot) = inv.slot {
                let duration = self.env.clock.elapsed() - started;
                let r = result(
                    info,
                    Common::of(&last, tries.into(), duration),
                    Value::MISSING,
                    last.fields.clone(),
                );
                frame.set(slot, r);
            }
            match self.eval(expr, frame) {
                Ok(v) => output = v,
                Err(e) => {
                    last.failure = Some(Failure::new(e.code, Progress::Completed, ""));
                    cause = Some(e);
                }
            }
        }

        // 9. The publication.
        let duration = self.env.clock.elapsed() - started;
        let failure = match (&cause, &last.failure) {
            (Some(e), _) => Some(self.run_error(e.clone())),
            (None, Some(f)) => Some(RunError {
                code: f.code,
                message: f.message.clone(),
                at: Some(at.clone()),
            }),
            (None, None) => None,
        };
        let mut common = Common::of(&last, tries.into(), duration);
        common.changed = aggregate(before, last.changed);
        if let Some(e) = &failure {
            common.error = op::error_value(e.code, &e.message);
        }
        let r = result(info, common, output, last.fields.clone());
        self.finished(
            inv,
            frame.depth(),
            title,
            tries,
            &r,
            failure.as_ref().and_then(|e| e.at.as_ref()),
        );
        if let Some(slot) = inv.slot {
            frame.set(slot, r);
        }
        // `allowFail` covers a failure of the operation, but not a
        // cancellation (execution.md, section 3.4).
        match failure {
            Some(e) if !bound.allow_fail || e.code == Code::CANCELED => Err(e),
            _ => Ok(()),
        }
    }
}

/// The policies of one execution after step 3.
struct Bound {
    attempts: i64,
    delay: i64,
    allow_fail: bool,
    /// The deadline, as a value of [`Clock::elapsed`](crate::clock::Clock).
    deadline: Option<i64>,
}

/// Whether a failure of the operation with `code` can be tried again
/// (execution.md, section 3.2).
fn retried(code: Code) -> bool {
    ![
        Code::EXPLICIT_FAILURE,
        Code::TIMEOUT,
        Code::CANCELED,
        Code::UNSUPPORTED_SYSTEM,
    ]
    .contains(&code)
}

/// The end of an execution whose deadline passed when no try was running:
/// `RCL5003` with the outcome and the fields of the last try.
fn expired(last: Option<Outcome>) -> Outcome {
    let (progress, changed, fields) = match last {
        Some(o) => (
            o.failure
                .as_ref()
                .map_or(Progress::Completed, |f| f.progress),
            o.changed,
            o.fields,
        ),
        None => (Progress::NotStarted, Some(false), Vec::new()),
    };
    Outcome {
        failure: Some(Failure::new(
            Code::TIMEOUT,
            progress,
            "the deadline passed before the next try",
        )),
        changed,
        fields,
    }
}

/// The end of an execution whose run was canceled while it waited for the
/// next try: `RCL5004` with the outcome `unknown` (operations.md, section
/// 7) and the fields of the last try.
fn canceled(last: Option<Outcome>) -> Outcome {
    let (changed, fields) = last.map_or((Some(false), Vec::new()), |o| (o.changed, o.fields));
    Outcome {
        failure: Some(Failure::new(
            Code::CANCELED,
            Progress::Unknown,
            "the run was canceled before the next try",
        )),
        changed,
        fields,
    }
}

/// `changed` of several results (language.md, section 16.3): true if one
/// is true, otherwise null if one is null, otherwise false.
fn aggregate(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, _) | (_, None) => None,
        _ => Some(false),
    }
}

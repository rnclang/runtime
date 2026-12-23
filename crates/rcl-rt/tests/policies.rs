//! The policies of an invocation against a scripted machine and a scripted
//! clock: tries and waits, `failedWhen` and `changedWhen`, `allowFail`, and
//! the deadline (execution.md, section 3). The rows follow the run cases of
//! conformance/run/policies.yaml that need no group and no `file`.

use std::sync::Mutex;

use rcl_rt::clock::{Clock, ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Failure, Invocation, Policy, Program, Progress, RESULT_SLOT, Scenario, Sequence,
    Settings, Step, run,
};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{
    ExecRequest, ExecResult, FileInfo, FileKind, Machine, Stream, WriteRequest, Written,
};
use rcl_rt::op::{EXEC, FILE, FS_READ, MESSAGE, SLEEP};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, EvalError, Pos};

const SECOND: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * SECOND;

/// Writes an event as one line: the second of the scripted clock, then
/// what happened.
#[derive(Default)]
struct Recorder {
    lines: Vec<String>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started {
                time,
                step,
                attempt,
                ..
            } => format!("{}s started {} try {attempt}", time.secs, step.operation),
            Event::Waiting {
                time,
                attempt,
                wait,
                ..
            } => format!(
                "{}s waiting {}s after try {attempt}",
                time.secs,
                wait / SECOND
            ),
            Event::Finished {
                time, step, result, ..
            } => format!(
                "{}s finished {} {}",
                time.secs,
                step.operation,
                summary(result)
            ),
            Event::End { time, status, .. } => format!("{}s end {}", time.secs, status.as_str()),
            _ => return,
        };
        self.lines.push(line);
    }
}

/// The fields of a result that the rows compare.
fn summary(result: &Value) -> String {
    let record = result.as_record().unwrap();
    ["status", "outcome", "changed", "attempts"]
        .iter()
        .map(|n| match record.field(n).unwrap().as_str() {
            Some(s) => s.to_owned(),
            None => format!("{n}={}", notation::write(record.field(n).unwrap())),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A machine that answers `exec` from a script and `stat` for one path,
/// which appears after `absent` checks.
struct World {
    script: Scripted,
    absent: Mutex<usize>,
    /// A check of the path takes this long on this clock.
    check: Option<(&'static ManualClock, i64)>,
}

impl World {
    fn new(script: Vec<ExecEntry>, absent: usize) -> World {
        World {
            script: Scripted::new("local", script),
            absent: Mutex::new(absent),
            check: None,
        }
    }
}

impl Machine for World {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.script.exec(request, watch, output)
    }

    fn stat(&self, path: &str, _: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        if let Some((clock, nanos)) = self.check {
            clock.advance(nanos);
        }
        let mut absent = self.absent.lock().unwrap();
        if *absent > 0 {
            *absent -= 1;
            return Ok(None);
        }
        Ok(Some(FileInfo {
            name: path.into(),
            path: path.into(),
            kind: FileKind::File,
            size: 0,
            modified: 0,
            mode: 0o644,
        }))
    }
}

fn lit(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

/// `result.text == want`, at `pos`: the result of the try is in the slot
/// `result` of the frame of the step.
fn text_is(pos: u32, want: &'static str) -> Expr {
    Expr::new(Pos(pos), move |_, f| {
        let text = f
            .get(0, RESULT_SLOT)
            .as_record()
            .unwrap()
            .field("text")
            .unwrap();
        Ok(Value::bool(text.as_str() == Some(want)))
    })
}

/// An expression that fails at `pos`, as `parse[int]("none")` does.
fn broken(pos: u32) -> Expr {
    Expr::new(Pos(pos), move |_, _| {
        Err(EvalError::new(Code::CONVERSION_FAILED, Pos(pos), "\"none\" is not an int").into())
    })
}

/// `exec cmd as slot 0` at line 1, its arguments at line 2, then
/// `message "after"` at line 9. The policies have the positions that the
/// rows give them.
fn program(cmd: &str, args: Vec<(&str, Value)>, policies: Vec<(Policy, Expr)>) -> Program {
    let mut inv = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", lit(1, Value::list(vec![Value::str(cmd)])))
        .unwrap()
        .slot(0);
    for (name, value) in args {
        inv = inv.arg(name, lit(1, value)).unwrap();
    }
    for (policy, expr) in policies {
        inv = inv.policy(policy, expr);
    }
    let after = Invocation::new(&MESSAGE, Pos(8))
        .arg("text", lit(8, Value::str("after")))
        .unwrap();
    Program {
        positions: (1..=9).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 1,
                steps: vec![Step::Invoke(inv), Step::Invoke(after)],
                handlers: Vec::new(),
                output: None,
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

fn not_started(cmd: &str, code: Code) -> ExecEntry {
    ExecEntry::failure(&[cmd], Failure::new(code, Progress::NotStarted, "no start"))
}

fn unknown(cmd: &str) -> ExecEntry {
    ExecEntry::failure(
        &[cmd],
        Failure::new(Code::OPERATION_FAILED, Progress::Unknown, "connection lost"),
    )
}

struct Row {
    name: &'static str,
    program: Program,
    script: Vec<ExecEntry>,
    /// The number of checks of a path that find nothing.
    absent: usize,
    /// The code and the line of the error of the run.
    error: Option<(Code, u32)>,
    events: &'static [&'static str],
}

#[test]
fn tries_waits_conditions_and_deadlines() {
    use Policy::{AllowFail, Attempts, ChangedWhen, Delay, FailedWhen, Timeout};
    let rows = [
        Row {
            name: "a try that did not start is made again after the delay",
            program: program(
                "app-start",
                vec![],
                vec![
                    (Attempts, lit(2, Value::int(2))),
                    (Delay, lit(3, Value::duration(5 * SECOND))),
                ],
            ),
            script: vec![
                not_started("app-start", Code::PROGRAM_NOT_FOUND),
                ExecEntry::exit(&["app-start"], 0, "", ""),
            ],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s waiting 5s after try 1",
                "5s started exec try 2",
                "5s finished exec success completed changed=null attempts=2",
                "5s started message try 1",
                "5s finished message success completed changed=false attempts=1",
                "5s end success",
            ],
        },
        Row {
            name: "a delay of 0s does not wait",
            program: program("app-start", vec![], vec![(Attempts, lit(2, Value::int(2)))]),
            script: vec![
                not_started("app-start", Code::PROGRAM_NOT_FOUND),
                ExecEntry::exit(&["app-start"], 0, "", ""),
            ],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec success completed changed=null attempts=2",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "an unknown outcome of exec is not tried again",
            program: program(
                "app-migrate",
                vec![],
                vec![(Attempts, lit(2, Value::int(3)))],
            ),
            script: vec![unknown("app-migrate")],
            absent: 0,
            error: Some((Code::OPERATION_FAILED, 1)),
            events: &[
                "0s started exec try 1",
                "0s finished exec failed unknown changed=null attempts=1",
                "0s end failed",
            ],
        },
        Row {
            name: "an unknown outcome of exec that only reads is tried again",
            program: program(
                "app-status",
                vec![("readOnly", Value::TRUE)],
                vec![(Attempts, lit(2, Value::int(3)))],
            ),
            script: vec![
                unknown("app-status"),
                ExecEntry::exit(&["app-status"], 0, "running\n", ""),
            ],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec success completed changed=false attempts=2",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "an unknown outcome of exec with creates is tried again",
            program: program(
                "tar",
                vec![("creates", Value::str("/opt/app/bin/app"))],
                vec![(Attempts, lit(2, Value::int(2)))],
            ),
            script: vec![unknown("tar"), ExecEntry::exit(&["tar"], 0, "", "")],
            absent: 2,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec success completed changed=null attempts=2",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "a path that prevents a retry keeps the failure",
            program: program(
                "restore",
                vec![("creates", Value::str("/srv/ready"))],
                vec![
                    (Attempts, lit(2, Value::int(3))),
                    (AllowFail, lit(3, Value::TRUE)),
                ],
            ),
            script: vec![ExecEntry::exit(&["restore"], 2, "", "partial")],
            absent: 1,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s finished exec failed completed changed=null attempts=1",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "failedWhen that cannot be evaluated is not tried again",
            program: program(
                "app-check",
                vec![],
                vec![(Attempts, lit(2, Value::int(3))), (FailedWhen, broken(3))],
            ),
            script: vec![ExecEntry::exit(&["app-check"], 0, "none\n", "")],
            absent: 0,
            error: Some((Code::CONVERSION_FAILED, 4)),
            events: &[
                "0s started exec try 1",
                "0s finished exec failed completed changed=null attempts=1",
                "0s end failed",
            ],
        },
        Row {
            name: "failedWhen that is true fails the try, and the next try is made",
            program: program(
                "app-check",
                vec![],
                vec![
                    (Attempts, lit(2, Value::int(2))),
                    (FailedWhen, text_is(3, "bad")),
                ],
            ),
            script: vec![
                ExecEntry::exit(&["app-check"], 0, "bad\n", ""),
                ExecEntry::exit(&["app-check"], 0, "good\n", ""),
            ],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec success completed changed=null attempts=2",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "failedWhen that is true after the last try fails with RCL5005",
            program: program(
                "app-check",
                vec![],
                vec![
                    (FailedWhen, text_is(3, "bad")),
                    (Attempts, lit(2, Value::int(2))),
                ],
            ),
            script: vec![
                ExecEntry::exit(&["app-check"], 0, "bad\n", ""),
                ExecEntry::exit(&["app-check"], 0, "bad\n", ""),
            ],
            absent: 0,
            error: Some((Code::CONDITION_FAILED, 1)),
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec failed completed changed=null attempts=2",
                "0s end failed",
            ],
        },
        Row {
            name: "failedWhen that is false accepts an exit code",
            program: program("app-check", vec![], vec![(FailedWhen, text_is(3, "bad"))]),
            script: vec![ExecEntry::exit(&["app-check"], 1, "fine\n", "")],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s finished exec success completed changed=null attempts=1",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "failedWhen does not turn a program that was not found into a success",
            program: program(
                "app-check",
                vec![],
                vec![(FailedWhen, lit(3, Value::FALSE))],
            ),
            script: vec![not_started("app-check", Code::PROGRAM_NOT_FOUND)],
            absent: 0,
            error: Some((Code::PROGRAM_NOT_FOUND, 1)),
            events: &[
                "0s started exec try 1",
                "0s finished exec failed notStarted changed=false attempts=1",
                "0s end failed",
            ],
        },
        Row {
            name: "changedWhen gives changed",
            program: program(
                "app-sync",
                vec![],
                vec![(ChangedWhen, text_is(3, "updated"))],
            ),
            script: vec![ExecEntry::exit(&["app-sync"], 0, "updated\n", "")],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s finished exec success completed changed=true attempts=1",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "readOnly makes changed false whatever changedWhen says",
            program: program(
                "app-sync",
                vec![("readOnly", Value::TRUE)],
                vec![(ChangedWhen, lit(3, Value::TRUE))],
            ),
            script: vec![ExecEntry::exit(&["app-sync"], 0, "", "")],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s finished exec success completed changed=false attempts=1",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "changed covers every try",
            program: program(
                "app-sync",
                vec![],
                vec![
                    (Attempts, lit(2, Value::int(2))),
                    (FailedWhen, text_is(3, "bad")),
                    (ChangedWhen, lit(4, Value::FALSE)),
                ],
            ),
            script: vec![
                ExecEntry::exit(&["app-sync"], 0, "bad\n", ""),
                ExecEntry::exit(&["app-sync"], 0, "good\n", ""),
            ],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s started exec try 2",
                "0s finished exec success completed changed=null attempts=2",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "allowFail lets the run go on after a failure of the operation",
            program: program("app-stop", vec![], vec![(AllowFail, lit(3, Value::TRUE))]),
            script: vec![ExecEntry::exit(&["app-stop"], 1, "", "")],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "0s finished exec failed completed changed=null attempts=1",
                "0s started message try 1",
                "0s finished message success completed changed=false attempts=1",
                "0s end success",
            ],
        },
        Row {
            name: "allowFail covers an expired deadline",
            program: program(
                "app-stop",
                vec![],
                vec![
                    (Timeout, lit(2, Value::duration(MINUTE))),
                    (AllowFail, lit(3, Value::TRUE)),
                ],
            ),
            script: vec![ExecEntry::exit(&["app-stop"], 0, "", "").taking(i64::MAX)],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "60s finished exec failed unknown changed=null attempts=1",
                "60s started message try 1",
                "60s finished message success completed changed=false attempts=1",
                "60s end success",
            ],
        },
        Row {
            name: "allowFail does not cover a policy outside its limits",
            program: program(
                "app-stop",
                vec![],
                vec![
                    (AllowFail, lit(3, Value::TRUE)),
                    (Attempts, lit(4, Value::int(0))),
                ],
            ),
            script: vec![],
            absent: 0,
            error: Some((Code::INVALID_ARGUMENT, 5)),
            events: &[
                "0s finished exec failed notStarted changed=false attempts=0",
                "0s end failed",
            ],
        },
        Row {
            name: "a timeout of 0s is outside its limits",
            program: program(
                "app-stop",
                vec![],
                vec![(Timeout, lit(2, Value::duration(0)))],
            ),
            script: vec![],
            absent: 0,
            error: Some((Code::INVALID_ARGUMENT, 3)),
            events: &[
                "0s finished exec failed notStarted changed=false attempts=0",
                "0s end failed",
            ],
        },
        Row {
            name: "a negative delay is outside its limits",
            program: program(
                "app-stop",
                vec![],
                vec![(Delay, lit(3, Value::duration(-SECOND)))],
            ),
            script: vec![],
            absent: 0,
            error: Some((Code::INVALID_ARGUMENT, 4)),
            events: &[
                "0s finished exec failed notStarted changed=false attempts=0",
                "0s end failed",
            ],
        },
        Row {
            name: "an operation without timeout ends at the default deadline",
            program: program("app-migrate", vec![], vec![]),
            script: vec![ExecEntry::exit(&["app-migrate"], 0, "", "").taking(15 * MINUTE)],
            absent: 0,
            error: Some((Code::TIMEOUT, 1)),
            events: &[
                "0s started exec try 1",
                "600s finished exec failed unknown changed=null attempts=1",
                "600s end failed",
            ],
        },
        Row {
            name: "an operation that never ends ends at the default deadline",
            program: program("app-serve", vec![], vec![]),
            script: vec![ExecEntry::exit(&["app-serve"], 0, "", "").taking(i64::MAX)],
            absent: 0,
            error: Some((Code::TIMEOUT, 1)),
            events: &[
                "0s started exec try 1",
                "600s finished exec failed unknown changed=null attempts=1",
                "600s end failed",
            ],
        },
        Row {
            name: "timeout replaces the default deadline",
            program: program(
                "app-migrate",
                vec![],
                vec![(Timeout, lit(2, Value::duration(20 * MINUTE)))],
            ),
            script: vec![ExecEntry::exit(&["app-migrate"], 0, "", "").taking(15 * MINUTE)],
            absent: 0,
            error: None,
            events: &[
                "0s started exec try 1",
                "900s finished exec success completed changed=null attempts=1",
                "900s started message try 1",
                "900s finished message success completed changed=false attempts=1",
                "900s end success",
            ],
        },
        Row {
            name: "the deadline cuts a wait short and keeps the outcome of the last try",
            program: program(
                "app-start",
                vec![],
                vec![
                    (Timeout, lit(2, Value::duration(MINUTE))),
                    (Attempts, lit(3, Value::int(3))),
                    (Delay, lit(4, Value::duration(2 * MINUTE))),
                ],
            ),
            script: vec![not_started("app-start", Code::PROGRAM_NOT_FOUND)],
            absent: 0,
            error: Some((Code::TIMEOUT, 1)),
            events: &[
                "0s started exec try 1",
                "0s waiting 120s after try 1",
                "60s finished exec failed notStarted changed=false attempts=1",
                "60s end failed",
            ],
        },
        Row {
            name: "the deadline covers every try and wait",
            program: program(
                "app-start",
                vec![],
                vec![
                    (Timeout, lit(2, Value::duration(MINUTE))),
                    (Attempts, lit(3, Value::int(3))),
                    (Delay, lit(4, Value::duration(10 * SECOND))),
                ],
            ),
            script: vec![
                not_started("app-start", Code::PROGRAM_NOT_FOUND).taking(20 * SECOND),
                not_started("app-start", Code::PROGRAM_NOT_FOUND).taking(20 * SECOND),
            ],
            absent: 0,
            error: Some((Code::TIMEOUT, 1)),
            events: &[
                "0s started exec try 1",
                "20s waiting 10s after try 1",
                "30s started exec try 2",
                "50s waiting 10s after try 2",
                "60s finished exec failed notStarted changed=false attempts=2",
                "60s end failed",
            ],
        },
        Row {
            name: "a try that fails at the deadline is not made again",
            program: program(
                "app-start",
                vec![],
                vec![
                    (Timeout, lit(2, Value::duration(MINUTE))),
                    (Attempts, lit(3, Value::int(2))),
                ],
            ),
            script: vec![not_started("app-start", Code::PROGRAM_NOT_FOUND).taking(MINUTE)],
            absent: 0,
            error: Some((Code::TIMEOUT, 1)),
            events: &[
                "0s started exec try 1",
                "60s finished exec failed notStarted changed=false attempts=1",
                "60s end failed",
            ],
        },
    ];
    for row in rows {
        let machine = World::new(row.script, row.absent);
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Recorder::default();
        let result = run(
            &row.program,
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: &machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![],
        );
        let error = result
            .error
            .map(|e| (e.code, e.at.expect("a position").line));
        assert_eq!(error, row.error, "{}", row.name);
        assert_eq!(sink.lines, row.events, "{}", row.name);
        assert!(machine.script.unused().is_empty(), "{}", row.name);
    }
}

#[test]
fn sleep_has_a_deadline_only_from_its_step() {
    let rows: [(&str, Option<i64>, Option<Code>, i64); 2] = [
        (
            "no timeout: it runs past 10 minutes",
            None,
            None,
            30 * MINUTE,
        ),
        (
            "a timeout on the step ends it",
            Some(MINUTE),
            Some(Code::TIMEOUT),
            MINUTE,
        ),
    ];
    for (name, timeout, code, elapsed) in rows {
        let mut inv = Invocation::new(&SLEEP, Pos(0))
            .arg("duration", lit(0, Value::duration(30 * MINUTE)))
            .unwrap();
        if let Some(t) = timeout {
            inv = inv.policy(Policy::Timeout, lit(0, Value::duration(t)));
        }
        let program = Program {
            positions: vec![Position::new("main.rcl", 1, 1)],
            scenario: Scenario {
                params: vec![],
                seq: Sequence {
                    slots: 0,
                    steps: vec![Step::Invoke(inv)],
                    handlers: Vec::new(),
                    output: None,
                    sessions: Vec::new(),
                    sel: None,
                },
            },
        };
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Recorder::default();
        let machine = Scripted::new("local", vec![]);
        let result = run(
            &program,
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: &machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![],
        );
        assert_eq!(result.error.map(|e| e.code), code, "{name}");
        assert_eq!(clock.elapsed(), elapsed, "{name}");
    }
}

/// A machine whose calls for files give these answers in order: whether a
/// write changed something, or how far a call that failed got.
struct Files(Mutex<Vec<Result<bool, Progress>>>);

impl Files {
    fn next(&self) -> Result<bool, Failure> {
        let answer = self.0.lock().unwrap().remove(0);
        answer.map_err(|progress| Failure::new(Code::OPERATION_FAILED, progress, "failed"))
    }
}

impl Machine for Files {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        _: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        unreachable!("the program has no process")
    }

    fn write(&self, _: &WriteRequest, _: &Watch<'_>) -> Result<Written, Failure> {
        Ok(Written {
            changed: self.next()?,
            warnings: Vec::new(),
        })
    }

    fn read<'w>(
        &self,
        _: &str,
        _: &Watch<'w>,
    ) -> Result<Box<dyn std::io::Read + Send + 'w>, Failure> {
        self.next()?;
        Ok(Box::new(std::io::empty()))
    }
}

/// `changed` is the aggregate over the tries, and a try with the outcome
/// `unknown` counts as unknown (execution.md, section 3.2). An operation
/// that only reads changes nothing, also then.
#[test]
fn an_unknown_try_may_have_changed_the_machine() {
    use Progress::{Completed, Unknown};
    let file = || {
        Invocation::new(&FILE, Pos(0))
            .arg("content", lit(1, Value::str("a")))
            .unwrap()
    };
    let read = || Invocation::new(&FS_READ, Pos(0));
    for (inv, answers, want) in [
        (
            file(),
            vec![Err(Unknown), Ok(false)],
            "success completed changed=null attempts=2",
        ),
        (
            file(),
            vec![Err(Unknown), Ok(true)],
            "success completed changed=true attempts=2",
        ),
        (
            file(),
            vec![Err(Completed), Ok(false)],
            "success completed changed=false attempts=2",
        ),
        (
            file(),
            vec![Err(Completed), Err(Unknown)],
            "failed unknown changed=null attempts=2",
        ),
        (
            read(),
            vec![Err(Unknown), Ok(false)],
            "success completed changed=false attempts=2",
        ),
    ] {
        let inv = inv
            .arg("path", lit(1, Value::str("/a")))
            .unwrap()
            .policy(Policy::Attempts, lit(2, Value::int(2)));
        let program = Program {
            positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
            scenario: Scenario {
                params: vec![],
                seq: Sequence {
                    slots: 0,
                    steps: vec![Step::Invoke(inv)],
                    handlers: Vec::new(),
                    output: None,
                    sessions: Vec::new(),
                    sel: None,
                },
            },
        };
        let clock = ManualClock::new(Timestamp::default());
        let machine = Files(Mutex::new(answers));
        let mut sink = Recorder::default();
        run(
            &program,
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: &machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![],
        );
        let finished = &sink.lines[sink.lines.len() - 2];
        assert!(finished.ends_with(want), "{finished}, expected {want}");
    }
}

#[test]
fn the_deadline_covers_the_check_of_a_path() {
    let clock: &'static ManualClock = Box::leak(Box::new(ManualClock::new(Timestamp::default())));
    let machine = World {
        check: Some((clock, 40 * SECOND)),
        ..World::new(vec![not_started("app-start", Code::PROGRAM_NOT_FOUND)], 2)
    };
    let program = program(
        "app-start",
        vec![("creates", Value::str("/srv/ready"))],
        vec![
            (Policy::Timeout, lit(2, Value::duration(MINUTE))),
            (Policy::Attempts, lit(3, Value::int(2))),
        ],
    );
    let mut sink = Recorder::default();
    let result = run(
        &program,
        &mut Env {
            clock,
            sink: &mut sink,
            mode: &Run,
            target: &machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: rcl_rt::engine::RunInfo::default(),
        },
        vec![],
    );
    assert_eq!(result.error.map(|e| e.code), Some(Code::TIMEOUT));
    assert_eq!(
        sink.lines,
        [
            "40s started exec try 1",
            "80s finished exec failed notStarted changed=false attempts=1",
            "80s end failed",
        ]
    );
    assert_eq!(machine.script.calls().len(), 1);
}

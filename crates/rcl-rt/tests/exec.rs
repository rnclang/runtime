//! The operations `exec` and `message` in the engine, against a scripted
//! machine and against `local`. The step tables are built by hand.

use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{Env, Expr, Invocation, Program, RunResult, Scenario, Step, run};
use rcl_rt::event::{Event, Position, RunStatus, Sink};
use rcl_rt::host::local::Local;
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{Failure, Machine, Progress};
use rcl_rt::op::{EXEC, MESSAGE};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos};

#[derive(Default)]
struct Recorder {
    lines: Vec<String>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started { step, args, .. } => {
                let args: Vec<String> = args
                    .iter()
                    .map(|(n, v)| format!("{n}={}", notation::write(v)))
                    .collect();
                format!(
                    "started {} on {} {}",
                    step.operation,
                    step.machine.unwrap_or("-"),
                    args.join(" ")
                )
            }
            Event::Finished { step, result, .. } => {
                let status = result.as_record().unwrap().field("status").unwrap().clone();
                format!("finished {} {}", step.operation, notation::write(&status))
            }
            Event::End { status, .. } => format!("end {}", status.as_str()),
            _ => return,
        };
        self.lines.push(line);
    }
}

fn lit(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

fn ints(items: &[i64]) -> Value {
    Value::list(items.iter().map(|i| Value::int(*i)).collect())
}

/// One `exec` with `cmd` and the other arguments, whose result is the
/// output of the scenario.
fn exec(cmd: Value, more: Vec<(&str, Value)>, guard: Option<bool>) -> Program {
    let mut inv = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", lit(1, cmd))
        .unwrap()
        .slot(0);
    for (name, value) in more {
        inv = inv.arg(name, lit(2, value)).unwrap();
    }
    if let Some(g) = guard {
        inv = inv.guard(lit(3, Value::bool(g)));
    }
    Program {
        positions: (1..=4).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            slots: 1,
            steps: vec![Step::Invoke(inv)],
            output: Some(Expr::new(Pos(0), |_, f| Ok(f.get(0, 0).clone()))),
        },
    }
}

fn execute(program: &Program, machine: &dyn Machine) -> (RunResult, Vec<String>) {
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: machine,
    };
    let result = run(program, &mut env, vec![]);
    (result, sink.lines)
}

fn field(result: &Value, name: &str) -> Value {
    result.as_record().unwrap().field(name).unwrap().clone()
}

/// The fields of a result that the tests compare, in typed notation.
fn summary(result: &Value) -> String {
    let names = [
        "status", "outcome", "changed", "attempts", "exitCode", "stdout", "stderr", "text",
    ];
    names
        .iter()
        .map(|n| format!("{n}={}", notation::write(&field(result, n))))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_step_table_against_a_scripted_machine() {
    struct Row {
        name: &'static str,
        program: Program,
        script: Vec<ExecEntry>,
        status: RunStatus,
        code: Option<Code>,
        events: &'static [&'static str],
    }
    let rows = [
        Row {
            name: "an accepted exit code",
            program: exec(
                strs(&["deploy", "--now"]),
                vec![("okCodes", ints(&[0, 3]))],
                None,
            ),
            script: vec![ExecEntry::exit(&["deploy", "--now"], 3, "done \n", "")],
            status: RunStatus::Success,
            code: None,
            events: &[
                "started exec on web cmd=[\"deploy\",\"--now\"] okCodes=[0,3]",
                "finished exec \"success\"",
                "end success",
            ],
        },
        Row {
            name: "an unaccepted exit code",
            program: exec(strs(&["deploy"]), vec![], None),
            script: vec![ExecEntry::exit(&["deploy"], 3, "", "no\n")],
            status: RunStatus::Failed,
            code: Some(Code::UNACCEPTED_EXIT_CODE),
            events: &[
                "started exec on web cmd=[\"deploy\"]",
                "finished exec \"failed\"",
                "end failed",
            ],
        },
        Row {
            name: "a program that is not found",
            program: exec(strs(&["deploy"]), vec![], None),
            script: vec![ExecEntry::failure(
                &["deploy"],
                Failure::new(Code::PROGRAM_NOT_FOUND, Progress::NotStarted, "no deploy"),
            )],
            status: RunStatus::Failed,
            code: Some(Code::PROGRAM_NOT_FOUND),
            events: &[
                "started exec on web cmd=[\"deploy\"]",
                "finished exec \"failed\"",
                "end failed",
            ],
        },
        Row {
            name: "a false guard",
            program: exec(strs(&["deploy"]), vec![], Some(false)),
            script: vec![],
            status: RunStatus::Success,
            code: None,
            events: &["finished exec \"skipped\"", "end success"],
        },
        Row {
            name: "a true guard",
            program: exec(
                strs(&["deploy"]),
                vec![("readOnly", Value::TRUE)],
                Some(true),
            ),
            script: vec![ExecEntry::exit(&["deploy"], 0, "", "")],
            status: RunStatus::Success,
            code: None,
            events: &[
                "started exec on web cmd=[\"deploy\"] readOnly=true",
                "finished exec \"success\"",
                "end success",
            ],
        },
    ];
    for row in rows {
        let machine = Scripted::new("web", row.script);
        let (result, events) = execute(&row.program, &machine);
        assert_eq!(result.status, row.status, "{}", row.name);
        assert_eq!(
            result.error.as_ref().map(|e| e.code),
            row.code,
            "{}",
            row.name
        );
        if let Some(e) = &result.error {
            assert_eq!(e.at, Some(Position::new("main.rcl", 1, 1)), "{}", row.name);
        }
        assert_eq!(events, row.events, "{}", row.name);
        assert!(machine.unused().is_empty(), "{}: unused entries", row.name);
    }
}

#[test]
fn the_results_of_exec() {
    let rows: Vec<(&str, Program, &str)> = vec![
        (
            "success",
            exec(strs(&["deploy"]), vec![], None),
            r#"status="success" outcome="completed" changed=null attempts=1 exitCode=0 stdout="done \n" stderr="" text="done""#,
        ),
        (
            "readOnly",
            exec(strs(&["deploy"]), vec![("readOnly", Value::TRUE)], None),
            r#"status="success" outcome="completed" changed=false attempts=1 exitCode=0 stdout="done \n" stderr="" text="done""#,
        ),
        (
            "a false guard",
            exec(strs(&["deploy"]), vec![], Some(false)),
            r#"status="skipped" outcome="notStarted" changed=false attempts=0 exitCode={"$missing":true} stdout={"$missing":true} stderr={"$missing":true} text={"$missing":true}"#,
        ),
    ];
    for (name, program, want) in rows {
        let machine = Scripted::new("web", vec![ExecEntry::exit(&["deploy"], 0, "done \n", "")]);
        assert_eq!(summary(&result_on(&program, &machine)), want, "{name}");
    }
}

#[test]
fn arguments_outside_their_limits() {
    let rows: Vec<(&str, Program, u32)> = vec![
        ("an empty cmd", exec(strs(&[]), vec![], None), 2),
        ("an empty program", exec(strs(&["", "x"]), vec![], None), 2),
        ("U+0000 in cmd", exec(strs(&["a\0b"]), vec![], None), 2),
        (
            "an empty workdir",
            exec(strs(&["true"]), vec![("workdir", Value::str(""))], None),
            3,
        ),
    ];
    for (name, program, line) in rows {
        let machine = Scripted::new("web", vec![]);
        let (result, events) = execute(&program, &machine);
        let error = result.error.unwrap();
        assert_eq!(error.code, Code::INVALID_ARGUMENT, "{name}");
        assert_eq!(error.at, Some(Position::new("main.rcl", line, 1)), "{name}");
        assert_eq!(events, ["finished exec \"failed\"", "end failed"], "{name}");
        assert!(machine.calls().is_empty(), "{name}");
    }
}

#[test]
fn exec_on_the_local_machine() {
    let rows: Vec<(&str, Program, &str)> = vec![
        (
            "exit codes",
            exec(
                strs(&["sh", "-c", "echo out; echo err >&2; exit 3"]),
                vec![("okCodes", ints(&[3]))],
                None,
            ),
            r#"status="success" outcome="completed" changed=null attempts=1 exitCode=3 stdout="out\n" stderr="err\n" text="out""#,
        ),
        (
            "an unaccepted exit code",
            exec(strs(&["false"]), vec![], None),
            r#"status="failed" outcome="completed" changed=null attempts=1 exitCode=1 stdout="" stderr="" text="""#,
        ),
        (
            "a signal",
            exec(strs(&["sh", "-c", "kill -KILL $$"]), vec![], None),
            r#"status="failed" outcome="completed" changed=null attempts=1 exitCode=null stdout="" stderr="" text="""#,
        ),
        (
            "output that is not UTF-8",
            exec(strs(&["printf", "a\\377b\\t\\n"]), vec![], None),
            "status=\"success\" outcome=\"completed\" changed=null attempts=1 exitCode=0 stdout=\"a\u{fffd}b\\t\\n\" stderr=\"\" text=\"a\u{fffd}b\"",
        ),
        (
            "a program that is not found",
            exec(strs(&["rcl-no-such-program"]), vec![], None),
            r#"status="failed" outcome="notStarted" changed=false attempts=1 exitCode={"$missing":true} stdout={"$missing":true} stderr={"$missing":true} text={"$missing":true}"#,
        ),
        (
            "a working directory that does not exist",
            exec(
                strs(&["true"]),
                vec![("workdir", Value::str("/no/such/dir"))],
                None,
            ),
            r#"status="failed" outcome="notStarted" changed=false attempts=1 exitCode={"$missing":true} stdout={"$missing":true} stderr={"$missing":true} text={"$missing":true}"#,
        ),
    ];
    for (name, program, want) in rows {
        assert_eq!(summary(&result_on(&program, &Local)), want, "{name}");
    }
}

/// Runs `program` and gives the result of its last step from the event
/// `Finished`, also after a failure, when the run has no output.
fn result_on(program: &Program, machine: &dyn Machine) -> Value {
    struct Keep(Option<Value>);
    impl Sink for Keep {
        fn event(&mut self, event: &Event<'_>) {
            if let Event::Finished { result, .. } = event {
                self.0 = Some((*result).clone());
            }
        }
    }
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Keep(None);
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: machine,
    };
    let _ = run(program, &mut env, vec![]);
    sink.0.unwrap()
}

#[test]
fn message_reports_its_text() {
    let inv = Invocation::new(&MESSAGE, Pos(0))
        .arg("text", lit(1, Value::str("Hello")))
        .unwrap();
    let program = Program {
        positions: vec![
            Position::new("main.rcl", 1, 1),
            Position::new("main.rcl", 1, 9),
        ],
        scenario: Scenario {
            params: vec![],
            slots: 0,
            steps: vec![Step::Invoke(inv)],
            output: None,
        },
    };
    let machine = Scripted::new("web", vec![]);
    let (result, events) = execute(&program, &machine);
    assert_eq!(result.status, RunStatus::Success);
    assert_eq!(
        events,
        [
            "started message on - text=\"Hello\"",
            "finished message \"success\"",
            "end success"
        ],
        "message is not an operation of a machine"
    );
}

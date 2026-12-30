//! The engine, driven by step tables that the tests build by hand. Closures
//! stand in the place of generated functions.

use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::op::ArgError;
use rcl_rt::engine::{
    Args, DEFAULT_TIMEOUT, Env, Expr, Failure, Invocation, OpCx, OpInfo, Operation, Outcome, Param,
    Program, Progress, RESULT_SLOT, Scenario, Sequence, Settings, Step, Stop, run,
};
use rcl_rt::engine::{Changed, Planning};
use rcl_rt::event::{Event, Position, RunStatus, Sink};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, EvalError, Pos, ops};

rcl_rt::result_type!(ECHO_RESULT, "echo", ["text", "n"]);

/// Gives its arguments back as result fields.
struct Echo;

static ECHO_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "echo",
    args: &["text", "n"],
    host: false,
    machine: None,
    result: &ECHO_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: None,
    manages: None,
};

impl Operation for Echo {
    fn info(&self) -> &'static OpInfo {
        &ECHO_INFO
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        match args.get(1).as_int() {
            Some(n) if n < 0 => Err(ArgError {
                index: 1,
                message: "n is negative".into(),
            }),
            _ => Ok(()),
        }
    }

    fn perform(&self, _: &mut OpCx<'_>, args: &Args) -> Outcome {
        Outcome::success(Some(false), vec![args.get(0).clone(), args.get(1).clone()])
    }
}

rcl_rt::result_type!(BREAK_RESULT, "break", []);

/// Always fails with RCL5101.
struct Break;

static BREAK_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "break",
    args: &[],
    host: false,
    machine: None,
    result: &BREAK_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: None,
    manages: None,
};

impl Operation for Break {
    fn info(&self) -> &'static OpInfo {
        &BREAK_INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        Outcome::failure(
            Failure::new(
                Code::UNACCEPTED_EXIT_CODE,
                Progress::Completed,
                "exit code 3",
            ),
            None,
        )
    }
}

static ECHO: Echo = Echo;
static BREAK: Break = Break;

#[derive(Default)]
struct Recorder {
    lines: Vec<String>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started {
                step,
                attempt,
                args,
                ..
            } => {
                let args: Vec<String> = args
                    .iter()
                    .map(|(n, v)| format!("{n}={}", notation::write(v)))
                    .collect();
                format!(
                    "started {} at {} attempt {attempt} [{}] {:?}",
                    step.operation,
                    step.at,
                    args.join(" "),
                    step.title
                )
            }
            Event::Finished {
                step,
                attempt,
                result,
                ..
            } => format!(
                "finished {} at {} attempt {attempt} {}",
                step.operation,
                step.at,
                notation::write(result)
            ),
            Event::End { status, error, .. } => match error {
                Some(e) => format!(
                    "end {} {} {}",
                    status.as_str(),
                    e.code,
                    e.at.as_ref().unwrap()
                ),
                None => format!("end {}", status.as_str()),
            },
            _ => return,
        };
        self.lines.push(line);
    }
}

fn lit(v: Value) -> Expr {
    Expr::new(Pos(0), move |_, _| Ok(v.clone()))
}

fn lit_at(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

/// A variable of the frame that the function receives: of the sequence,
/// for an entry of `values` and an output of a sequence.
fn var(slot: usize) -> Expr {
    Expr::new(Pos(0), move |_, f| Ok(f.get(0, slot).clone()))
}

/// A variable of the sequence, read by an expression of a step, which
/// receives the frame of the step.
fn outer(slot: usize) -> Expr {
    Expr::new(Pos(0), move |_, f| Ok(f.get(1, slot).clone()))
}

fn positions() -> Vec<Position> {
    (1..=20)
        .map(|line| Position::new("main.rcl", line, 1))
        .collect()
}

fn program(params: Vec<Param>, slots: usize, steps: Vec<Step>, output: Option<Expr>) -> Program {
    Program {
        positions: positions(),
        scenario: Scenario {
            params,
            seq: Sequence {
                slots,
                steps,
                handlers: Vec::new(),
                output,
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

fn execute(
    program: &Program,
    args: Vec<Option<Value>>,
) -> (rcl_rt::engine::RunResult, Vec<String>) {
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let target = Scripted::new("local", vec![]);
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &target,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(program, &mut env, args);
    (result, sink.lines)
}

#[test]
fn publishes_values_and_results() {
    // param name: string
    // values: greeting = "Hello, " + name
    // echo greeting as r: n: 2
    // output [greeting, r]
    let greeting = Expr::new(Pos(2), |_, f| {
        Ok(ops::str_concat(&Value::from_static("Hello, "), f.get(0, 0)))
    });
    let echo = Invocation::new(&ECHO, Pos(3))
        .arg("text", outer(1))
        .unwrap()
        .arg("n", lit(Value::int(2)))
        .unwrap()
        .title(lit(Value::from_static("Echo the greeting")))
        .slot(2);
    let output = Expr::new(Pos(4), |_, f| {
        Ok(Value::list(vec![f.get(0, 1).clone(), f.get(0, 2).clone()]))
    });
    let p = program(
        vec![Param::new("name", 0)],
        3,
        vec![
            Step::Value {
                slot: 1,
                expr: greeting,
            },
            Step::Invoke(echo),
        ],
        Some(output),
    );
    let (result, events) = execute(&p, vec![Some(Value::str("World"))]);
    assert_eq!(result.status, RunStatus::Success);
    assert_eq!(result.error, None);
    let want = r#"["Hello, World",{"status":"success","outcome":"completed","succeeded":true,"failed":false,"skipped":false,"changed":false,"attempts":1,"duration":{"$duration":"0s"},"error":null,"text":"Hello, World","n":2}]"#;
    assert_eq!(notation::write(result.output.as_ref().unwrap()), want);
    assert_eq!(
        events,
        [
            r#"started echo at main.rcl:4:1 attempt 1 [text="Hello, World" n=2] Some("Echo the greeting")"#,
            r#"finished echo at main.rcl:4:1 attempt 1 {"status":"success","outcome":"completed","succeeded":true,"failed":false,"skipped":false,"changed":false,"attempts":1,"duration":{"$duration":"0s"},"error":null,"text":"Hello, World","n":2}"#,
            "end success",
        ]
    );
}

#[test]
fn a_false_guard_publishes_the_skipped_result() {
    let echo = Invocation::new(&ECHO, Pos(1))
        .arg("text", lit(Value::str("x")))
        .unwrap()
        .guard(lit(Value::FALSE))
        .slot(0);
    let p = program(vec![], 1, vec![Step::Invoke(echo)], Some(var(0)));
    let (result, events) = execute(&p, vec![]);
    assert_eq!(result.status, RunStatus::Success);
    let skipped = r#"{"status":"skipped","outcome":"notStarted","succeeded":false,"failed":false,"skipped":true,"changed":false,"attempts":0,"duration":{"$duration":"0s"},"error":null}"#;
    assert_eq!(notation::write(result.output.as_ref().unwrap()), skipped);
    assert_eq!(
        events,
        [
            format!("finished echo at main.rcl:2:1 attempt 0 {skipped}"),
            "end success".into()
        ],
        "a skipped step has no started event"
    );
}

#[test]
fn a_skipped_step_with_an_output_has_no_output() {
    let echo = Invocation::new(&ECHO, Pos(1))
        .guard(lit(Value::FALSE))
        .output(lit(Value::int(1)))
        .slot(0);
    let p = program(vec![], 1, vec![Step::Invoke(echo)], Some(var(0)));
    let (result, _) = execute(&p, vec![]);
    let out = result.output.unwrap();
    let rec = out.as_record().unwrap();
    assert_eq!(rec.field("output"), Some(&Value::MISSING));
    assert_eq!(rec.field("skipped"), Some(&Value::TRUE));
}

#[test]
fn the_first_failure_ends_the_run() {
    let p = program(
        vec![],
        1,
        vec![
            Step::Invoke(Invocation::new(&BREAK, Pos(4)).slot(0)),
            Step::Invoke(Invocation::new(&ECHO, Pos(5))),
        ],
        Some(lit(Value::int(1))),
    );
    let (result, events) = execute(&p, vec![]);
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(result.output, None);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::UNACCEPTED_EXIT_CODE);
    assert_eq!(error.at, Some(Position::new("main.rcl", 5, 1)));
    assert_eq!(&*error.message, "exit code 3");
    assert_eq!(
        events,
        [
            "started break at main.rcl:5:1 attempt 1 [] None",
            r#"finished break at main.rcl:5:1 attempt 1 {"status":"failed","outcome":"completed","succeeded":false,"failed":true,"skipped":false,"changed":null,"attempts":1,"duration":{"$duration":"0s"},"error":{"code":"RCL5101","name":"UnacceptedExitCode","message":"exit code 3"}}"#,
            "end failed RCL5101 main.rcl:5:1",
        ]
    );
}

#[test]
fn errors_before_the_try_leave_the_operation_not_started() {
    let overflow = |pos: u32| {
        Expr::new(Pos(pos), move |_, _| {
            ops::int_add(Pos(pos), &Value::int(i64::MAX), &Value::int(1)).map_err(Stop::from)
        })
    };
    let rows: Vec<(&str, Invocation, Code, u32)> = vec![
        (
            "guard",
            Invocation::new(&ECHO, Pos(1)).guard(Expr::new(Pos(7), |_, _| {
                Err(Stop::Error(EvalError::new(
                    Code::INTEGER_OVERFLOW,
                    Pos(7),
                    "x",
                )))
            })),
            Code::INTEGER_OVERFLOW,
            8,
        ),
        (
            "title",
            Invocation::new(&ECHO, Pos(1)).title(overflow(9)),
            Code::INTEGER_OVERFLOW,
            10,
        ),
        (
            "argument",
            Invocation::new(&ECHO, Pos(1))
                .arg("n", overflow(11))
                .unwrap(),
            Code::INTEGER_OVERFLOW,
            12,
        ),
        (
            "argument outside its limits",
            Invocation::new(&ECHO, Pos(1))
                .arg("text", lit_at(13, Value::str("t")))
                .unwrap()
                .arg("n", lit_at(14, Value::int(-1)))
                .unwrap(),
            Code::INVALID_ARGUMENT,
            15,
        ),
    ];
    for (name, inv, code, line) in rows {
        let p = program(vec![], 1, vec![Step::Invoke(inv.slot(0))], None);
        let (result, events) = execute(&p, vec![]);
        assert_eq!(result.status, RunStatus::Failed, "{name}");
        let error = result.error.unwrap();
        assert_eq!(error.code, code, "{name}");
        assert_eq!(error.at, Some(Position::new("main.rcl", line, 1)), "{name}");
        assert_eq!(events.len(), 2, "{name}: no started event: {events:?}");
        assert!(
            events[0].contains(r#""outcome":"notStarted""#)
                && events[0].contains(r#""attempts":0"#),
            "{name}: {}",
            events[0]
        );
    }
}

#[test]
fn the_output_sees_the_result() {
    let echo = Invocation::new(&ECHO, Pos(1))
        .arg("text", lit(Value::str("out")))
        .unwrap()
        .output(Expr::new(Pos(2), |_, f| {
            // result.text, with the output field after error at index 9.
            Ok(ops::field(f.get(0, RESULT_SLOT), 10))
        }))
        .slot(0);
    let read = Expr::new(Pos(3), |_, f| Ok(ops::field(f.get(0, 0), 9)));
    let p = program(vec![], 1, vec![Step::Invoke(echo)], Some(read));
    let (result, _) = execute(&p, vec![]);
    assert_eq!(result.output, Some(Value::str("out")));
}

#[test]
fn an_output_that_fails_fails_the_operation() {
    let echo = Invocation::new(&ECHO, Pos(1))
        .arg("text", lit(Value::str("out")))
        .unwrap()
        .output(Expr::new(Pos(6), |_, _| {
            Err(Stop::Error(EvalError::new(
                Code::INTEGER_OVERFLOW,
                Pos(6),
                "too big",
            )))
        }))
        .slot(0);
    let p = program(vec![], 1, vec![Step::Invoke(echo)], None);
    let (result, events) = execute(&p, vec![]);
    let error = result.error.unwrap();
    assert_eq!(error.at, Some(Position::new("main.rcl", 7, 1)));
    assert!(
        events[1].contains(r#""status":"failed","outcome":"completed""#),
        "{}",
        events[1]
    );
    assert!(
        events[1].contains(r#""text":"out""#),
        "fields stay present: {}",
        events[1]
    );
    assert!(
        !events[1].contains(r#""output""#),
        "no output: {}",
        events[1]
    );
}

#[test]
fn defaults_are_evaluated_for_omitted_parameters() {
    // param root: string = "/opt"
    // param dir: string = root + "/app"
    let p = program(
        vec![
            Param::new("root", 0).default(lit(Value::str("/opt")), vec![]),
            Param::new("dir", 1).default(
                Expr::new(Pos(0), |_, f| {
                    Ok(ops::str_concat(f.get(0, 0), &Value::from_static("/app")))
                }),
                vec![0],
            ),
        ],
        2,
        vec![],
        Some(var(1)),
    );
    let (result, _) = execute(&p, vec![None, None]);
    assert_eq!(result.output, Some(Value::str("/opt/app")));
    let (result, _) = execute(&p, vec![Some(Value::str("/srv")), None]);
    assert_eq!(result.output, Some(Value::str("/srv/app")));
    let (result, _) = execute(&p, vec![None, Some(Value::str("/x"))]);
    assert_eq!(result.output, Some(Value::str("/x")));
}

#[test]
fn an_error_in_a_value_ends_the_run() {
    let bad = Expr::new(Pos(2), |_, _| {
        ops::int_add(Pos(2), &Value::int(i64::MAX), &Value::int(1)).map_err(Stop::from)
    });
    let p = program(
        vec![],
        1,
        vec![
            Step::Value { slot: 0, expr: bad },
            Step::Invoke(Invocation::new(&ECHO, Pos(5))),
        ],
        None,
    );
    let (result, events) = execute(&p, vec![]);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::INTEGER_OVERFLOW);
    assert_eq!(error.at, Some(Position::new("main.rcl", 3, 1)));
    assert_eq!(events, ["end failed RCL4001 main.rcl:3:1"]);
}

#[test]
fn an_unknown_argument_name_is_refused() {
    let err = Invocation::new(&ECHO, Pos(0))
        .arg("nope", lit(Value::NULL))
        .err()
        .unwrap();
    assert_eq!(
        err.to_string(),
        r#"the operation echo has no argument "nope""#
    );
}

/// Every expression reads the same record `run` (language.md, section
/// 6.4): the time and id the caller gave and the mode of execution.
#[test]
fn expressions_read_the_record_run() {
    let read = |cx: &mut rcl_rt::engine::Cx, _: &rcl_rt::engine::Frame<'_>| Ok(cx.run().clone());
    let echo = Invocation::new(&ECHO, Pos(1))
        .arg("text", Expr::new(Pos(1), read))
        .unwrap()
        .slot(0);
    let program = Program {
        positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(1, vec![Step::Invoke(echo)]).output(Expr::new(
                Pos(2),
                move |cx, f| {
                    let text = f.get(0, 0).as_record().unwrap().field("text").unwrap();
                    Ok(Value::list(vec![text.clone(), cx.run().clone()]))
                },
            )),
        },
    };
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let target = Scripted::new("local", vec![]);
    let started = Timestamp {
        secs: 1_766_394_843,
        nanos: 5_000_000,
    };
    let result = run(
        &program,
        &mut Env {
            clock: &clock,
            sink: &mut sink,
            mode: &Run,
            target: &target,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: rcl_rt::engine::RunInfo {
                started,
                id: "63602871-b334-45a5-8984-62b452e2f92a".to_owned(),
            },
        },
        vec![],
    );
    let record = r#"{"started":{"$datetime":"2025-12-22T09:14:03.005Z"},"id":"63602871-b334-45a5-8984-62b452e2f92a","dryRun":false}"#;
    assert_eq!(
        notation::write(&result.output.unwrap()),
        format!("[{record},{record}]")
    );
}

/// The engine supplies the mode even when two runs have identical metadata.
#[test]
fn the_run_mode_belongs_to_the_invocation() {
    use rcl_rt::engine::mode::{DryRun, Mode};

    let read = |cx: &mut rcl_rt::engine::Cx, _: &rcl_rt::engine::Frame<'_>| Ok(cx.run().clone());
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![]).output(Expr::new(Pos(1), read)),
        },
    };
    let clock = ManualClock::new(Timestamp::default());
    let target = Scripted::new("local", vec![]);
    let info = rcl_rt::engine::RunInfo::with_id(&clock, "example".into());
    for (mode, dry) in [(&DryRun as &dyn Mode, true), (&Run, false)] {
        let result = run(
            &program,
            &mut Env {
                clock: &clock,
                sink: &mut Recorder::default(),
                mode,
                target: &target,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: info.clone(),
            },
            vec![],
        );
        let value = result.output.unwrap();
        let record = value.as_record().unwrap();
        assert_eq!(record.field("dryRun"), Some(&Value::bool(dry)));
        assert_eq!(record.field("id"), Some(&Value::str("example")));
    }
}

/// A new run starts at the time of its clock, with a random UUID of version
/// 4 in lower case as its id (tool.md, "The file").
#[test]
fn a_run_gets_an_id_of_its_own() {
    let clock = ManualClock::new(Timestamp {
        secs: 1_766_394_843,
        nanos: 0,
    });
    let a = rcl_rt::engine::RunInfo::start(&clock).unwrap();
    let b = rcl_rt::engine::RunInfo::start(&clock).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(a.started.secs, 1_766_394_843);
    let parts: Vec<&str> = a.id.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12],
        "{}",
        a.id
    );
    assert!(
        a.id.chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "{}",
        a.id
    );
    assert!(parts[2].starts_with('4'), "{}", a.id);
    assert!(
        matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
        "{}",
        a.id
    );
}

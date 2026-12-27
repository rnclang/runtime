//! Sequences inside a step: hooks, groups, `match` steps, handlers and
//! modules (execution.md, sections 4, 6 and 7; language.md, sections 13
//! and 27), driven by step tables that the tests build by hand. Closures
//! stand in the place of generated functions.

use std::sync::Arc;

use rcl_rt::clock::{ManualClock, Timestamp, Waited};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::notified::{Notified, Wanted, find};
use rcl_rt::engine::{
    Args, DEFAULT_TIMEOUT, Env, Expr, Failure, Invocation, Match, Module, OpCx, OpInfo, Operation,
    Outcome, Param, Policy, Program, Progress, RESULT_SLOT, RunResult, Scenario, Sequence,
    Settings, Step, Stop, run,
};
use rcl_rt::engine::{Changed, Planning};
use rcl_rt::event::json::Json;
use rcl_rt::event::text::{Style, Text};
use rcl_rt::event::{Event, Position, RunStatus, Sink};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, EvalError, Pos};

const SECOND: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * SECOND;

rcl_rt::result_type!(NOTE_RESULT, "note", ["text"]);

/// Succeeds with its text as a result field, and `changed` from its
/// argument `changed`, false without it.
struct Note;

static NOTE_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "note",
    args: &["text", "changed"],
    host: false,
    machine: None,
    result: &NOTE_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: None,
    manages: None,
};

impl Operation for Note {
    fn info(&self) -> &'static OpInfo {
        &NOTE_INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, args: &Args) -> Outcome {
        let changed = args.get(1).as_bool().unwrap_or(false);
        Outcome::success(Some(changed), vec![args.get(0).clone()])
    }
}

rcl_rt::result_type!(BREAK_RESULT, "break", []);

/// Always fails with RCL5101, after it did its work.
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
            Some(false),
        )
    }
}

rcl_rt::result_type!(HOLD_RESULT, "hold", []);

/// Waits for the duration of its argument, as `sleep` does. Its contract
/// has no deadline of its own.
struct Hold;

static HOLD_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "hold",
    args: &["time"],
    host: false,
    machine: None,
    result: &HOLD_RESULT,
    timeout: None,
    reconciliation: true,
    form_of: None,
    manages: None,
};

impl Operation for Hold {
    fn info(&self) -> &'static OpInfo {
        &HOLD_INFO
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        if cx.watch().wait(args.get(0).as_duration().unwrap()) == Waited::Done {
            Outcome::success(Some(false), vec![])
        } else {
            Outcome::failure(
                Failure::new(Code::TIMEOUT, Progress::Unknown, "ended at the deadline"),
                Some(false),
            )
        }
    }
}

static NOTE: Note = Note;
static BREAK: Break = Break;
static HOLD: Hold = Hold;

/// Records the events as short lines.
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
                    "started {}{} {} d{} [{}]",
                    step.operation,
                    step.module.map(|m| format!("@{m}")).unwrap_or_default(),
                    step.at,
                    step.depth(),
                    args.join(" ")
                )
            }
            Event::Finished { step, result, .. } => {
                let r = result.as_record().unwrap();
                format!(
                    "finished {} {} d{} {} {}",
                    step.operation,
                    step.at,
                    step.depth(),
                    r.field("status").unwrap().as_str().unwrap(),
                    r.field("outcome").unwrap().as_str().unwrap(),
                )
            }
            Event::Handler {
                at,
                name,
                state,
                machine,
                ..
            } => format!("handler {name} {at} {state} {machine}"),
            Event::End { status, error, .. } => match error {
                Some(e) => {
                    let frames: Vec<String> = e.frames.iter().map(ToString::to_string).collect();
                    format!(
                        "end {} {} {} [{}]",
                        status.as_str(),
                        e.code,
                        e.at.as_ref().unwrap(),
                        frames.join(" ")
                    )
                }
                None => format!("end {}", status.as_str()),
            },
            _ => return,
        };
        self.lines.push(line);
    }
}

/// The position of a line of main.rcl.
fn at(line: u32) -> Pos {
    Pos(line - 1)
}

/// The position of a line of lib.rcl.
fn lib(line: u32) -> Pos {
    Pos(29 + line)
}

fn positions() -> Vec<Position> {
    let main = (1..=30).map(|l| Position::new("main.rcl", l, 1));
    let lib = (1..=10).map(|l| Position::new("lib.rcl", l, 1));
    main.chain(lib).collect()
}

fn lit(pos: Pos, v: Value) -> Expr {
    Expr::new(pos, move |_, _| Ok(v.clone()))
}

/// A variable at a depth and a slot.
fn var(pos: Pos, depth: usize, slot: usize) -> Expr {
    Expr::new(pos, move |_, f| Ok(f.get(depth, slot).clone()))
}

/// A field of the record at a depth and a slot.
fn field(pos: Pos, depth: usize, slot: usize, name: &'static str) -> Expr {
    Expr::new(pos, move |_, f| {
        Ok(f.get(depth, slot)
            .as_record()
            .and_then(|r| r.field(name).cloned())
            .unwrap_or(Value::MISSING))
    })
}

/// An expression that fails with RCL4005 at `pos`.
fn broken(pos: Pos) -> Expr {
    Expr::new(pos, move |_, _| {
        Err(Stop::Error(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            "broken",
        )))
    })
}

/// `note text` at `pos`.
fn note(pos: Pos, text: &str) -> Invocation {
    Invocation::new(&NOTE, pos)
        .arg("text", lit(pos, Value::str(text)))
        .unwrap()
}

/// `note text` that changed something.
fn changing(pos: Pos, text: &str) -> Invocation {
    note(pos, text)
        .arg("changed", lit(pos, Value::TRUE))
        .unwrap()
}

fn hold(pos: Pos, nanos: i64) -> Invocation {
    Invocation::new(&HOLD, pos)
        .arg("time", lit(pos, Value::duration(nanos)))
        .unwrap()
}

fn seq(slots: usize, steps: Vec<Invocation>) -> Sequence {
    Sequence::new(slots, steps.into_iter().map(Step::Invoke).collect())
}

fn program(params: Vec<Param>, seq: Sequence) -> Program {
    Program {
        positions: positions(),
        scenario: Scenario { params, seq },
    }
}

fn execute_with(p: &Program, settings: Settings) -> (RunResult, Vec<String>) {
    let target = Scripted::new("web", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &target,
        provider: &rcl_rt::session::Direct::default(),
        settings,
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let args = vec![None; p.scenario.params.len()];
    let result = run(p, &mut env, args);
    (result, sink.lines)
}

fn execute(p: &Program) -> (RunResult, Vec<String>) {
    execute_with(p, Settings::default())
}

fn status(v: &Value) -> &str {
    v.as_record()
        .unwrap()
        .field("status")
        .unwrap()
        .as_str()
        .unwrap()
}

#[test]
fn hooks_run_after_the_execution_and_read_its_result() {
    // break:
    //     on failure:
    //         note result.status
    //     always:
    //         note "done"
    // A hook step reads `result` of its step two frames outward: the frame
    // of the hook, then the frame of the step.
    let on_failure = Invocation::new(&NOTE, at(3))
        .arg("text", field(at(3), 2, RESULT_SLOT, "status"))
        .unwrap();
    let step = Invocation::new(&BREAK, at(1))
        .on_failure(Arc::new(seq(0, vec![on_failure])))
        .always(Arc::new(seq(0, vec![note(at(5), "done")])));
    let (result, events) = execute(&program(vec![], seq(0, vec![step])));
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(
        events,
        [
            "started break main.rcl:1:1 d0 []",
            r#"started note main.rcl:3:1 d1 [text="failed"]"#,
            "finished note main.rcl:3:1 d1 success completed",
            r#"started note main.rcl:5:1 d1 [text="done"]"#,
            "finished note main.rcl:5:1 d1 success completed",
            "finished break main.rcl:1:1 d0 failed completed",
            "end failed RCL5101 main.rcl:1:1 []",
        ]
    );
}

#[test]
fn a_hook_step_that_fails_ends_the_run_after_a_success() {
    // `always` still runs after a failed `on failure`, and the run ends
    // with the error of the execution when it was not tolerated, and with
    // the error of the hook step otherwise (execution.md, section 4).
    let rows: [(&str, Invocation, &str); 3] = [
        (
            "success",
            note(at(1), "x").always(Arc::new(seq(0, vec![Invocation::new(&BREAK, at(3))]))),
            "end failed RCL5101 main.rcl:3:1 []",
        ),
        (
            "tolerated",
            Invocation::new(&BREAK, at(1))
                .policy(Policy::AllowFail, lit(at(2), Value::TRUE))
                .on_failure(Arc::new(seq(0, vec![Invocation::new(&BREAK, at(4))])))
                .always(Arc::new(seq(0, vec![note(at(6), "always")]))),
            "end failed RCL5101 main.rcl:4:1 []",
        ),
        (
            "not tolerated",
            Invocation::new(&BREAK, at(1))
                .on_failure(Arc::new(seq(0, vec![Invocation::new(&BREAK, at(4))]))),
            "end failed RCL5101 main.rcl:1:1 []",
        ),
    ];
    for (name, step, end) in rows {
        let p = program(vec![], seq(0, vec![step, note(at(9), "after")]));
        let (_, events) = execute(&p);
        assert_eq!(events.last().unwrap(), end, "{name}: {events:#?}");
        assert!(
            !events.iter().any(|e| e.contains("main.rcl:9:1")),
            "{name}: the next step does not run"
        );
        if name == "tolerated" {
            assert!(
                events
                    .iter()
                    .any(|e| e.starts_with("started note main.rcl:6:1")),
                "{name}: always runs after a failed on failure"
            );
        }
    }
}

#[test]
fn a_group_runs_its_values_steps_and_output_as_one_step() {
    // group as g:
    //     values:
    //         dir = "/opt"
    //     steps:
    //         note dir:            changed
    //     output: dir
    // output g
    let body = Sequence::new(
        1,
        vec![
            Step::Value {
                slot: 0,
                expr: lit(at(3), Value::str("/opt")),
            },
            Step::Invoke(
                Invocation::new(&NOTE, at(5))
                    .arg("text", var(at(5), 1, 0))
                    .unwrap()
                    .arg("changed", lit(at(5), Value::TRUE))
                    .unwrap(),
            ),
        ],
    )
    .output(var(at(6), 0, 0));
    let group = Invocation::group(Arc::new(body), at(1)).slot(0);
    let p = program(vec![], seq(1, vec![group]).output(var(at(7), 0, 0)));
    let (result, events) = execute(&p);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notation::write(&result.output.unwrap()),
        r#"{"status":"success","outcome":"completed","succeeded":true,"failed":false,"skipped":false,"changed":true,"attempts":1,"duration":{"$duration":"0s"},"error":null,"output":"/opt"}"#
    );
    assert_eq!(
        events,
        [
            "started group main.rcl:1:1 d0 []",
            r#"started note main.rcl:5:1 d1 [text="/opt" changed=true]"#,
            "finished note main.rcl:5:1 d1 success completed",
            "finished group main.rcl:1:1 d0 success completed",
            "end success",
        ]
    );
}

#[test]
fn a_group_with_allow_fail_tolerates_its_failure_as_a_whole() {
    let body = seq(
        0,
        vec![Invocation::new(&BREAK, at(4)), note(at(5), "never")],
    );
    let group = Invocation::group(Arc::new(body), at(1))
        .policy(Policy::AllowFail, lit(at(2), Value::TRUE))
        .always(Arc::new(seq(0, vec![note(at(7), "hook")])))
        .slot(0);
    let p = program(
        vec![],
        seq(1, vec![group, note(at(9), "after")]).output(var(at(10), 0, 0)),
    );
    let (result, events) = execute(&p);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let out = result.output.unwrap();
    assert_eq!(status(&out), "failed");
    let error = out.as_record().unwrap().field("error").unwrap();
    assert_eq!(
        notation::write(error),
        r#"{"code":"RCL5101","name":"UnacceptedExitCode","message":"exit code 3"}"#
    );
    assert!(!events.iter().any(|e| e.contains("main.rcl:5:1")));
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("started note main.rcl:7:1 d1"))
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("started note main.rcl:9:1 d0"))
    );
}

/// A deadline that passes while nothing runs fails the step that would
/// have started next, or the head of the group if none would
/// (execution.md, section 3.5). A call that ends at the moment of the
/// deadline keeps its result (conformance/README.md, "The clock").
#[test]
fn the_deadline_of_a_group_stops_the_step_that_would_start_next() {
    struct Row {
        name: &'static str,
        steps: Vec<Invocation>,
        allow_fail: bool,
        events: Vec<&'static str>,
    }
    let rows = [
        Row {
            name: "between two steps",
            steps: vec![hold(at(5), MINUTE), note(at(6), "second")],
            allow_fail: false,
            events: vec![
                "started group main.rcl:1:1 d0 []",
                r#"started hold main.rcl:5:1 d1 [time={"$duration":"1m"}]"#,
                "finished hold main.rcl:5:1 d1 success completed",
                "finished group main.rcl:1:1 d0 failed completed",
                "end failed RCL5003 main.rcl:6:1 []",
            ],
        },
        Row {
            name: "after the last step",
            steps: vec![hold(at(5), MINUTE)],
            allow_fail: false,
            events: vec![
                "started group main.rcl:1:1 d0 []",
                r#"started hold main.rcl:5:1 d1 [time={"$duration":"1m"}]"#,
                "finished hold main.rcl:5:1 d1 success completed",
                "finished group main.rcl:1:1 d0 failed completed",
                "end failed RCL5003 main.rcl:1:1 []",
            ],
        },
        Row {
            name: "covered by allowFail of the group",
            steps: vec![hold(at(5), MINUTE), note(at(6), "second")],
            allow_fail: true,
            events: vec![
                "started group main.rcl:1:1 d0 []",
                r#"started hold main.rcl:5:1 d1 [time={"$duration":"1m"}]"#,
                "finished hold main.rcl:5:1 d1 success completed",
                "finished group main.rcl:1:1 d0 failed completed",
                r#"started note main.rcl:9:1 d0 [text="after"]"#,
                "finished note main.rcl:9:1 d0 success completed",
                "end success",
            ],
        },
    ];
    for row in rows {
        let mut group = Invocation::group(Arc::new(seq(0, row.steps)), at(1))
            .policy(Policy::Timeout, lit(at(2), Value::duration(MINUTE)));
        if row.allow_fail {
            group = group.policy(Policy::AllowFail, lit(at(3), Value::TRUE));
        }
        let p = program(vec![], seq(0, vec![group, note(at(9), "after")]));
        let (_, events) = execute(&p);
        assert_eq!(events, row.events, "{}", row.name);
    }
}

/// The deadline of an operation does not stop the step after it: a call
/// that ends at that moment keeps its result, and the run goes on.
#[test]
fn a_call_that_ends_at_its_own_deadline_keeps_its_result() {
    let step = hold(at(1), MINUTE).policy(Policy::Timeout, lit(at(2), Value::duration(MINUTE)));
    let p = program(vec![], seq(0, vec![step, note(at(3), "next")]));
    let (result, events) = execute(&p);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        events[1], "finished hold main.rcl:1:1 d0 success completed",
        "{events:#?}"
    );
}

#[test]
fn a_match_step_runs_the_steps_of_one_case() {
    // match subject as m:
    //     "a": note "first"           output "A"
    //     "b", "c": note "second"     output "BC"
    //     else: note "other"
    // output m
    let case = |text: &str, line: u32, out: Option<&str>| {
        let mut s = seq(0, vec![note(at(line), text)]);
        if let Some(out) = out {
            s = s.output(lit(at(line), Value::str(out)));
        }
        Arc::new(s)
    };
    let second = case("second", 4, Some("BC"));
    let m = |subject: &str, otherwise: bool| Match {
        pos: at(1),
        subject: lit(at(1), Value::str(subject)),
        cases: vec![
            (lit(at(2), Value::str("a")), case("first", 2, Some("A"))),
            (lit(at(3), Value::str("b")), Arc::clone(&second)),
            (lit(at(4), Value::str("c")), Arc::clone(&second)),
        ],
        otherwise: otherwise.then(|| case("other", 6, None)),
        slot: Some(0),
    };
    let rows: [(&str, bool, &str, Option<&str>); 4] = [
        ("a", true, "first", Some("A")),
        ("c", true, "second", Some("BC")),
        ("z", true, "other", None),
        ("z", false, "", None),
    ];
    for (subject, otherwise, ran, output) in rows {
        let p = program(
            vec![],
            Sequence::new(1, vec![Step::Match(m(subject, otherwise))]).output(var(at(9), 0, 0)),
        );
        let (result, events) = execute(&p);
        if ran.is_empty() {
            let error = result.error.unwrap();
            assert_eq!(error.code, Code::NO_MATCHING_CASE, "{subject}");
            assert_eq!(error.at, Some(Position::new("main.rcl", 1, 1)));
            assert_eq!(events, ["end failed RCL4010 main.rcl:1:1 []"]);
            continue;
        }
        assert_eq!(result.status, RunStatus::Success, "{subject}");
        assert!(
            events[0].starts_with("started note") && events[0].contains(ran),
            "{subject}: {events:?}"
        );
        assert!(
            events[0].contains(" d0 "),
            "a case has the depth of its step"
        );
        let out = result.output.unwrap();
        let rec = out.as_record().unwrap();
        assert_eq!(rec.field("status").unwrap().as_str(), Some("success"));
        assert_eq!(
            rec.field("output").unwrap(),
            &output.map_or(Value::MISSING, Value::str),
            "{subject}"
        );
    }
}

/// A sequence with the handlers `restart` (line 20) and `reload` (line
/// 22), each of which runs one note.
fn with_handlers(steps: Vec<Invocation>) -> Sequence {
    seq(0, steps)
        .handler(
            "restart",
            at(20),
            Arc::new(seq(0, vec![note(at(21), "restart")])),
        )
        .handler(
            "reload",
            at(22),
            Arc::new(seq(0, vec![note(at(23), "reload")])),
        )
}

/// The notes that ran, in their order.
fn notes(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.starts_with("started note"))
        .map(|e| e.split('"').nth(1).unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn handlers_run_once_after_the_steps_in_the_order_of_their_declarations() {
    // A group step notifies a handler of the file, one frame outward. The
    // handler runs at the end of the scenario, not of the group.
    let group = Invocation::group(
        Arc::new(seq(0, vec![changing(at(3), "inner").notify(1, 1)])),
        at(2),
    );
    let s = with_handlers(vec![
        group,
        changing(at(5), "first").notify(0, 1).notify(0, 0),
        changing(at(6), "again").notify(0, 1),
        note(at(7), "unchanged").notify(0, 0),
        note(at(8), "last"),
    ]);
    let (result, events) = execute(&program(vec![], s));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notes(&events),
        [
            "inner",
            "first",
            "again",
            "unchanged",
            "last",
            "restart",
            "reload"
        ]
    );
}

#[test]
fn a_handler_notifies_one_behind_it() {
    let s = seq(0, vec![changing(at(1), "step").notify(0, 0)])
        .handler(
            "first",
            at(20),
            Arc::new(seq(0, vec![changing(at(21), "first").notify(1, 1)])),
        )
        .handler(
            "second",
            at(22),
            Arc::new(seq(0, vec![note(at(23), "second")])),
        );
    let (_, events) = execute(&program(vec![], s));
    assert_eq!(notes(&events), ["step", "first", "second"]);
}

#[test]
fn a_failure_leaves_the_notified_handlers_pending() {
    let s = with_handlers(vec![
        changing(at(1), "a").notify(0, 1).notify(0, 0),
        Invocation::new(&BREAK, at(2)),
    ]);
    let (result, events) = execute(&program(vec![], s));
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(notes(&events), ["a"]);
    assert_eq!(
        &events[events.len() - 3..],
        [
            "handler restart main.rcl:20:1 pending web",
            "handler reload main.rcl:22:1 pending web",
            "end failed RCL5101 main.rcl:2:1 []",
        ]
    );
    // A run in which the handler ran reports nothing pending.
    let (_, events) = execute(&program(
        vec![],
        with_handlers(vec![changing(at(1), "a").notify(0, 0)]),
    ));
    assert!(!events.iter().any(|e| e.starts_with("handler ")));
}

#[test]
fn the_text_sink_lists_the_pending_handlers() {
    let s = with_handlers(vec![
        changing(at(1), "a").notify(0, 0),
        Invocation::new(&BREAK, at(2)),
    ]);
    let p = program(vec![], s);
    let target = Scripted::new("web", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Text::new(Vec::new(), Style::default());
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
    run(&p, &mut env, vec![]);
    let text = String::from_utf8(sink.into_inner()).unwrap();
    assert!(
        text.contains("pending handler restart at main.rcl:20:1 on web\n"),
        "{text}"
    );
}

#[test]
fn run_handlers_makes_every_handler_count_as_notified() {
    let settings = Settings {
        run_handlers: Notified::All,
        ..Settings::default()
    };
    let (result, events) = execute_with(
        &program(vec![], with_handlers(vec![note(at(1), "step")])),
        settings.clone(),
    );
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(notes(&events), ["step", "restart", "reload"]);
    // After a failure no handler runs, and every one is pending.
    let (_, events) = execute_with(
        &program(vec![], with_handlers(vec![Invocation::new(&BREAK, at(1))])),
        settings,
    );
    assert!(notes(&events).is_empty());
    assert_eq!(
        events.iter().filter(|e| e.starts_with("handler ")).count(),
        2
    );
}

#[test]
fn run_handlers_finds_handlers_by_name_and_by_position() {
    let restart = |line| Arc::new(seq(0, vec![note(at(line), "restart")]));
    let scope = |line| Arc::new(seq(0, vec![]).handler("restart", at(line), restart(line + 1)));
    let module = Arc::new(Module {
        name: "web".into(),
        params: vec![],
        seq: scope(30),
        ..Module::clone(&module(0, false))
    });
    // One handler in a group, one in a hook, one in a module that two steps
    // invoke, and those of the scenario.
    let p = program(
        vec![],
        with_handlers(vec![
            Invocation::group(scope(10), at(1)).always(scope(15)),
            Invocation::module(Arc::clone(&module), at(2)),
            Invocation::module(module, at(3)),
        ]),
    );
    let listed = |words: &[&str]| {
        let words = words.iter().map(ToString::to_string).collect();
        find(&p, &Wanted::Listed(words))
    };
    let position = |line| p.position(at(line)).unwrap().to_string();
    assert_eq!(
        listed(&["restart"]),
        Ok(Notified::These(vec![at(20), at(10), at(15), at(30)]))
    );
    assert_eq!(
        listed(&[&position(30), "reload"]),
        Ok(Notified::These(vec![at(30), at(22)]))
    );
    for (word, what) in [("stop", "the handler"), (&*position(31), "the position")] {
        assert_eq!(
            listed(&["restart", word]),
            Err(format!(
                "the option --run-handlers names {what} {word:?}, and the program has no such \
                 handler"
            ))
        );
    }
    assert_eq!(find(&p, &Wanted::Nothing), Ok(Notified::Nothing));
    assert_eq!(find(&p, &Wanted::All), Ok(Notified::All));
}

/// The module of lib.rcl: `param name: string`, `param greeting: string =
/// "Hello, " + who`, `param who: string = name`; its steps `note
/// greeting` and `breaks` times `break`; its output `greeting`. The
/// default of `greeting` reads a parameter declared after it.
fn module(breaks: usize, operation: bool) -> Arc<Module> {
    module_with(breaks, operation, var(lib(3), 0, 0))
}

fn module_with(breaks: usize, operation: bool, who: Expr) -> Arc<Module> {
    let mut steps = vec![
        Invocation::new(&NOTE, lib(4))
            .arg("text", var(lib(4), 1, 1))
            .unwrap()
            .arg("changed", lit(lib(4), Value::TRUE))
            .unwrap(),
    ];
    steps.extend((0..breaks).map(|_| Invocation::new(&BREAK, lib(5))));
    let greeting = Expr::new(lib(2), |_, f| {
        Ok(rcl_rt::ops::str_concat(
            &Value::from_static("Hello, "),
            f.get(0, 2),
        ))
    });
    Arc::new(Module {
        name: "greet".into(),
        file: "lib.rcl".into(),
        params: vec![
            Param::new("name", 0),
            Param::new("greeting", 1).default(greeting, vec![2]),
            Param::new("who", 2).default(who, vec![0]),
        ],
        seq: Arc::new(seq(3, steps).output(var(lib(6), 0, 1))),
        operation,
        timeout: None,
        once: false,
        manages: None,
    })
}

fn invoke(m: Arc<Module>, pos: Pos) -> Invocation {
    Invocation::module(m, pos)
        .arg("name", lit(pos, Value::str("Ann")))
        .unwrap()
}

#[test]
fn a_module_binds_its_parameters_and_gives_its_output() {
    let step = invoke(module(0, false), at(3)).slot(0);
    let p = program(vec![], seq(1, vec![step]).output(var(at(9), 0, 0)));
    let (result, events) = execute(&p);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        events,
        [
            r#"started greet@lib.rcl main.rcl:3:1 d0 [name="Ann" greeting="Hello, Ann" who="Ann"]"#,
            r#"started note lib.rcl:4:1 d1 [text="Hello, Ann" changed=true]"#,
            "finished note lib.rcl:4:1 d1 success completed",
            "finished greet main.rcl:3:1 d0 success completed",
            "end success",
        ]
    );
    let out = result.output.unwrap();
    let rec = out.as_record().unwrap();
    assert_eq!(rec.field("output"), Some(&Value::str("Hello, Ann")));
    assert_eq!(rec.field("changed"), Some(&Value::TRUE));
    assert_eq!(rec.field("attempts"), Some(&Value::int(1)));
}

#[test]
fn an_error_inside_a_module_lists_the_invocation() {
    let p = program(vec![], seq(0, vec![invoke(module(1, false), at(3))]));
    let (_, events) = execute(&p);
    assert_eq!(
        events.last().unwrap(),
        "end failed RCL5101 lib.rcl:5:1 [main.rcl:3:1]"
    );
    // A default that cannot be evaluated: no started event, and the error
    // at the default.
    let m = module_with(0, false, broken(lib(3)));
    let p = program(vec![], seq(0, vec![invoke(m, at(3))]));
    let (result, events) = execute(&p);
    assert_eq!(
        result.error.unwrap().frames,
        [Position::new("main.rcl", 3, 1)]
    );
    assert_eq!(
        events,
        [
            "finished greet main.rcl:3:1 d0 failed notStarted",
            "end failed RCL4005 lib.rcl:3:1 [main.rcl:3:1]",
        ]
    );
}

#[test]
fn an_operation_that_is_a_module_is_one_step() {
    let step = invoke(module(1, true), at(3))
        .policy(Policy::Attempts, lit(at(4), Value::int(2)))
        .slot(0);
    let p = program(vec![], seq(1, vec![step]));
    let (result, events) = execute(&p);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::UNACCEPTED_EXIT_CODE);
    assert_eq!(error.at, Some(Position::new("main.rcl", 3, 1)));
    assert!(error.frames.is_empty());
    // The message stays as the operation inside wrote it.
    assert_eq!(&*error.message, "exit code 3");
    assert_eq!(error.inside, Some(Position::new("lib.rcl", 5, 1)));
    assert_eq!(
        events,
        [
            r#"started greet main.rcl:3:1 d0 [name="Ann" greeting="Hello, Ann" who="Ann"]"#,
            r#"started greet main.rcl:3:1 d0 [name="Ann" greeting="Hello, Ann" who="Ann"]"#,
            "finished greet main.rcl:3:1 d0 failed completed",
            "end failed RCL5101 main.rcl:3:1 []",
        ],
        "the steps inside report no event, and the policies try it twice"
    );
}

/// The place inside an operation that is a module is in its own event and in
/// the end of the run, and not in the event of the group around it
/// (events.md, sections 3 and 6). The result that a scenario reads does not
/// have it.
#[test]
fn the_events_name_the_place_inside_an_operation() {
    let step = invoke(module(1, true), at(3)).slot(0);
    let hook = Invocation::new(&NOTE, at(5))
        .arg(
            "text",
            Expr::new(at(5), |_, f| {
                let result = f.get(2, RESULT_SLOT).as_record().unwrap();
                Ok(Value::string(notation::write(
                    result.field("error").unwrap(),
                )))
            }),
        )
        .unwrap();
    let step = step.on_failure(Arc::new(seq(0, vec![hook])));
    let group = Invocation::group(Arc::new(seq(1, vec![step])), at(2));
    let p = program(vec![], seq(0, vec![group]));
    let target = Scripted::new("web", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Json::new(Vec::new());
    run(
        &p,
        &mut Env {
            clock: &clock,
            sink: &mut sink,
            mode: &Run,
            target: &target,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: rcl_rt::engine::RunInfo::default(),
        },
        vec![],
    );
    let text = String::from_utf8(sink.into_inner()).unwrap();
    let with = |part: &str| -> Vec<&str> { text.lines().filter(|l| l.contains(part)).collect() };
    let [operation, end] = with(r#""inside":"lib.rcl:5:1""#)[..] else {
        panic!("{text}");
    };
    let error = r#""error":{"code":"RCL5101","name":"UnacceptedExitCode","message":"exit code 3","inside":"lib.rcl:5:1"}"#;
    assert!(operation.contains(error), "{operation}");
    assert!(operation.contains(r#""event":"finished""#), "{operation}");
    assert!(operation.contains(r#""at":"main.rcl:3:1""#), "{operation}");
    let error = r#""at":"main.rcl:3:1","inside":"lib.rcl:5:1"}"#;
    assert!(
        end.contains(r#""event":"end""#) && end.contains(error),
        "{end}"
    );
    let hook = with(r#""operation":"note""#);
    let read = r#""text":"{\"code\":\"RCL5101\",\"name\":\"UnacceptedExitCode\",\"message\":\"exit code 3\"}""#;
    assert!(hook[0].contains(read), "{}", hook[0]);
}

/// `failedWhen` judges an operation that is a module only after a success.
/// After a failure inside it the steps that follow did not run, whatever the
/// code of the failure is (execution.md, section 3.3).
#[test]
fn failed_when_does_not_judge_a_module_that_failed_inside() {
    let rows = [
        (0, false, None),
        (0, true, Some(Code::CONDITION_FAILED)),
        (1, false, Some(Code::UNACCEPTED_EXIT_CODE)),
        (1, true, Some(Code::UNACCEPTED_EXIT_CODE)),
    ];
    for (breaks, condition, want) in rows {
        let step = invoke(module(breaks, true), at(3))
            .policy(Policy::FailedWhen, lit(at(4), Value::bool(condition)));
        let (result, _) = execute(&program(vec![], seq(0, vec![step])));
        let code = result.error.as_ref().map(|e| e.code);
        assert_eq!(code, want, "{breaks} failures inside, {condition}");
    }
}

/// The hooks of an execution that a deadline ended run under the cleanup:
/// until the stop plus the limit of 30 seconds. A second stop, a deadline
/// of a group around, ends the hook step that runs, and a hook that starts
/// after it never gets more time than the cleanup that was running
/// (execution.md, section 8).
#[test]
fn hooks_after_a_deadline_run_until_the_cleanup_ends() {
    // group (timeout 70s):
    //     group (timeout 60s):
    //         hold 2m:
    //             on failure:
    //                 hold 20s            ended at 70s by the outer deadline
    //             always:
    //                 hold 15s            until 85s
    //                 note "in time"
    //                 hold 10s            ended at 90s, the end of the cleanup
    //                 note "never"
    let step = hold(at(5), 2 * MINUTE)
        .on_failure(Arc::new(seq(0, vec![hold(at(7), 20 * SECOND)])))
        .always(Arc::new(seq(
            0,
            vec![
                hold(at(9), 15 * SECOND),
                note(at(10), "in time"),
                hold(at(11), 10 * SECOND),
                note(at(12), "never"),
            ],
        )));
    // The hook of the inner group starts at 90s, after the stop at 70s
    // that came during the cleanup until 90s: it gets no time.
    let inner = Invocation::group(Arc::new(seq(0, vec![step])), at(3))
        .policy(Policy::Timeout, lit(at(4), Value::duration(MINUTE)))
        .always(Arc::new(seq(0, vec![note(at(14), "group hook")])));
    let outer = Invocation::group(Arc::new(seq(0, vec![inner])), at(1))
        .policy(Policy::Timeout, lit(at(2), Value::duration(70 * SECOND)));
    let (result, events) = execute(&program(vec![], seq(0, vec![outer])));
    assert_eq!(notes(&events), ["in time"]);
    assert!(
        events.contains(&"finished group main.rcl:3:1 d1 failed unknown".to_owned()),
        "{events:#?}"
    );
    let finished: Vec<&String> = events
        .iter()
        .filter(|e| e.starts_with("finished hold"))
        .collect();
    assert_eq!(
        finished,
        [
            "finished hold main.rcl:7:1 d3 failed unknown",
            "finished hold main.rcl:9:1 d3 success completed",
            "finished hold main.rcl:11:1 d3 failed unknown",
            "finished hold main.rcl:5:1 d2 failed unknown",
        ]
    );
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::TIMEOUT);
    assert_eq!(error.at, Some(Position::new("main.rcl", 5, 1)));
}

/// An error inside a module names its invocations. An error inside an
/// operation that is a module is at the invocation, and the place inside is
/// a line of its own, both in the block of the step and at the end of the
/// run.
#[test]
fn the_text_sink_names_the_places_of_an_error() {
    let failing = |allow| {
        let step = invoke(module(1, true), at(3));
        match allow {
            true => step.policy(Policy::AllowFail, lit(at(4), Value::TRUE)),
            false => step,
        }
    };
    for (step, want) in [
        (
            invoke(module(1, false), at(3)),
            "  in the module invoked at main.rcl:3:1\n",
        ),
        (
            failing(false),
            "RCL5101 UnacceptedExitCode at main.rcl:3:1\n  exit code 3\n  inside the operation at lib.rcl:5:1\n",
        ),
        (
            failing(true),
            "  exit code 3\n  inside the operation at lib.rcl:5:1\n",
        ),
    ] {
        let p = program(vec![], seq(0, vec![step]));
        let target = Scripted::new("web", vec![]);
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Text::new(Vec::new(), Style::default());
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
        run(&p, &mut env, vec![]);
        let text = String::from_utf8(sink.into_inner()).unwrap();
        assert_eq!(text.matches(want).count(), 1, "{want}: {text}");
    }
}

/// A handler of a group runs at the end of the group, and a handler reads
/// the names of the sequence that declares it: from the frame of its step,
/// two frames outward.
#[test]
fn a_handler_runs_at_the_end_of_its_scope_and_reads_its_names() {
    let reload = Invocation::new(&NOTE, at(21))
        .arg("text", field(at(21), 2, 0, "text"))
        .unwrap();
    let body = seq(1, vec![changing(at(3), "a").notify(0, 0).slot(0)]).handler(
        "reload",
        at(20),
        Arc::new(seq(0, vec![reload])),
    );
    let group = Invocation::group(Arc::new(body), at(2));
    let (result, events) = execute(&program(vec![], seq(0, vec![group, note(at(5), "after")])));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(notes(&events), ["a", "a", "after"]);
    assert!(
        events
            .iter()
            .any(|e| e.starts_with(r#"started note main.rcl:21:1 d1 [text="a"]"#)),
        "a handler has the depth of its scope: {events:#?}"
    );
}

/// A handler that cannot start because the deadline of its scope passed
/// stays pending, and the scope fails at its first step.
#[test]
fn a_handler_that_cannot_start_stays_pending() {
    let body = with_handlers(vec![changing(at(3), "a").notify(0, 1), hold(at(4), MINUTE)]);
    let group = Invocation::group(Arc::new(body), at(1))
        .policy(Policy::Timeout, lit(at(2), Value::duration(MINUTE)));
    let (_, events) = execute(&program(vec![], seq(0, vec![group])));
    assert_eq!(
        &events[events.len() - 3..],
        [
            "handler reload main.rcl:22:1 pending web",
            "finished group main.rcl:1:1 d0 failed completed",
            "end failed RCL5003 main.rcl:23:1 []",
        ]
    );
}

/// A module that writes and notifies a handler, which reads the result of the
/// step and the parameter of the module. `more` are its other steps.
fn writer(name: &str, more: Vec<Invocation>) -> Invocation {
    let shown = |pos, slot, get: Expr| {
        Invocation::new(&NOTE, pos)
            .arg("text", get)
            .map(|i| i.slot(slot))
    };
    let reload = Invocation::new(&NOTE, at(31))
        .arg("text", field(at(31), 2, 1, "text"))
        .unwrap();
    let write = shown(at(33), 1, var(at(33), 1, 0))
        .unwrap()
        .arg("changed", lit(at(33), Value::TRUE))
        .unwrap()
        .notify(0, 0);
    let steps = std::iter::once(write).chain(more).collect();
    let body = seq(2, steps).handler("reload", at(30), Arc::new(seq(0, vec![reload])));
    let module = Module {
        name: "writer".into(),
        file: "writer.rcl".into(),
        params: vec![Param::new("name", 0)],
        seq: Arc::new(body),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    };
    Invocation::module(Arc::new(module), at(1))
        .arg("name", lit(at(1), Value::str(name)))
        .unwrap()
}

/// The handlers of a module run where its caller ends, with the values that
/// the module had. Without the property they run at the end of the module.
#[test]
fn the_caller_runs_the_handlers_that_a_module_defers() {
    let steps = |defer: bool| {
        let of = |name| match defer {
            true => writer(name, vec![]).defer_handlers(),
            false => writer(name, vec![]),
        };
        vec![of("a"), of("b"), note(at(5), "after")]
    };
    let (result, events) = execute(&program(vec![], seq(0, steps(true))));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(notes(&events), ["a", "b", "after", "a", "b"]);
    let (_, events) = execute(&program(vec![], seq(0, steps(false))));
    assert_eq!(notes(&events), ["a", "a", "b", "b", "after"]);
}

/// The handlers of a module run before those of the caller, whatever was
/// notified first.
#[test]
fn deferred_handlers_stand_in_the_list_of_the_caller() {
    let s = with_handlers(vec![
        changing(at(1), "first").notify(0, 1),
        writer("module", vec![]).defer_handlers(),
        changing(at(3), "last").notify(0, 0).notify(0, 1),
    ]);
    let (_, events) = execute(&program(vec![], s));
    assert_eq!(
        notes(&events),
        ["first", "module", "last", "module", "restart", "reload"]
    );
}

/// A group gives on what it got and its own handlers, whose frame stands in
/// that of its step. A case of a `match` step gives everything on.
#[test]
fn groups_and_cases_give_the_handlers_on() {
    let own = Invocation::new(&NOTE, at(41))
        .arg("text", field(at(41), 2, 0, "text"))
        .unwrap();
    let group = |defer: bool| {
        let body = seq(
            1,
            vec![
                writer("module", vec![]).defer_handlers(),
                changing(at(43), "group").notify(0, 0).slot(0),
            ],
        )
        .handler("own", at(40), Arc::new(seq(0, vec![own.clone()])));
        let group = Invocation::group(Arc::new(body), at(2));
        if defer { group.defer_handlers() } else { group }
    };
    let (_, events) = execute(&program(
        vec![],
        seq(0, vec![group(false), note(at(5), "after")]),
    ));
    assert_eq!(
        notes(&events),
        ["module", "group", "module", "group", "after"]
    );
    let (_, events) = execute(&program(
        vec![],
        seq(0, vec![group(true), note(at(5), "after")]),
    ));
    assert_eq!(
        notes(&events),
        ["module", "group", "after", "module", "group"]
    );
    let case = Match {
        pos: at(3),
        subject: lit(at(4), Value::int(1)),
        cases: vec![(
            lit(at(4), Value::int(1)),
            Arc::new(seq(0, vec![group(true), note(at(5), "in the case")])),
        )],
        otherwise: None,
        slot: None,
    };
    let steps = Sequence::new(
        0,
        vec![Step::Match(case), Step::Invoke(note(at(6), "after"))],
    );
    let (result, events) = execute(&program(vec![], steps));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notes(&events),
        ["module", "group", "in the case", "after", "module", "group"]
    );
}

/// A deferred handler of a group notifies one of the file and another one of its
/// group. The one of the group runs first.
#[test]
fn the_handlers_of_a_group_run_before_those_of_the_file() {
    let first = seq(
        0,
        vec![
            changing(at(11), "first").notify(2, 0),
            changing(at(12), "first again").notify(1, 1),
        ],
    );
    let body = seq(0, vec![changing(at(10), "write").notify(0, 0)])
        .handler("first", at(13), Arc::new(first))
        .handler(
            "second",
            at(14),
            Arc::new(seq(0, vec![note(at(15), "second")])),
        );
    // The handler 0 of the file is restart, and the frame of the step stands
    // between the group and the file.
    let group = Invocation::group(Arc::new(body), at(1)).defer_handlers();
    let (result, events) = execute(&program(vec![], with_handlers(vec![group])));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notes(&events),
        ["write", "first", "first again", "second", "restart"]
    );
}

/// A group gives a handler of an inner group and then one of a module. The
/// first one notifies the handler of the group itself, which runs after both.
#[test]
fn the_own_handler_of_an_ended_group_runs_after_those_that_it_got() {
    let inner = seq(0, vec![changing(at(11), "inner").notify(0, 0)]).handler(
        "first",
        at(12),
        Arc::new(seq(0, vec![changing(at(13), "first").notify(2, 0)])),
    );
    let body = seq(
        0,
        vec![
            Invocation::group(Arc::new(inner), at(10)).defer_handlers(),
            writer("module", vec![]).defer_handlers(),
        ],
    )
    .handler("own", at(14), Arc::new(seq(0, vec![note(at(15), "own")])));
    let group = Invocation::group(Arc::new(body), at(2)).defer_handlers();
    let steps = seq(0, vec![group, note(at(5), "after")]);
    let (result, events) = execute(&program(vec![], steps));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notes(&events),
        ["inner", "module", "after", "first", "module", "own"]
    );
}

/// A handler of a module that failed is pending, also if the failure is
/// tolerated. One of a module that succeeded waits for its caller, and is
/// pending if the caller fails.
#[test]
fn deferred_handlers_are_pending_after_a_failure() {
    let fails = |i: Invocation| i.policy(Policy::AllowFail, lit(at(1), Value::TRUE));
    let broken = writer("broken", vec![Invocation::new(&BREAK, at(35))]).defer_handlers();
    let (result, events) = execute(&program(
        vec![],
        seq(0, vec![fails(broken), note(at(5), "after")]),
    ));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(notes(&events), ["broken", "after"]);
    let pending = |events: &[String]| {
        let handlers = events.iter().filter(|e| e.starts_with("handler "));
        handlers.cloned().collect::<Vec<_>>()
    };
    let want = ["handler reload main.rcl:30:1 pending web"];
    assert_eq!(pending(&events), want);
    let (result, events) = execute(&program(
        vec![],
        seq(
            0,
            vec![
                writer("module", vec![]).defer_handlers(),
                Invocation::new(&BREAK, at(2)),
            ],
        ),
    ));
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(notes(&events), ["module"]);
    assert_eq!(pending(&events), want);
}

/// A group that fails keeps its own handler, which could read a result that is
/// missing. It gives away the one of a module that succeeded inside it.
#[test]
fn a_failed_group_gives_the_handlers_of_its_modules() {
    let own = Arc::new(seq(0, vec![note(at(27), "own")]));
    let body = seq(
        0,
        vec![
            writer("module", vec![]).defer_handlers(),
            changing(at(3), "group").notify(0, 0),
            Invocation::new(&BREAK, at(4)),
        ],
    );
    let group = Invocation::group(Arc::new(body.handler("own", at(26), own)), at(1))
        .policy(Policy::AllowFail, lit(at(1), Value::TRUE))
        .defer_handlers();
    let (result, events) = execute(&program(vec![], seq(0, vec![group, note(at(5), "after")])));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(notes(&events), ["module", "group", "after", "module"]);
    let handlers: Vec<&String> = events
        .iter()
        .filter(|e| e.starts_with("handler "))
        .collect();
    assert_eq!(handlers, ["handler own main.rcl:26:1 pending web"]);
}

/// A handler that a deferred handler notifies runs with those of its scope,
/// before the handlers of the caller that wait.
#[test]
fn a_deferred_handler_can_notify_another_of_its_scope() {
    let handler = |line, text: &str| changing(at(line), text);
    let body = seq(0, vec![changing(at(53), "write").notify(0, 0)])
        .handler(
            "first",
            at(50),
            Arc::new(seq(0, vec![handler(51, "first").notify(1, 1)])),
        )
        .handler(
            "second",
            at(52),
            Arc::new(seq(0, vec![handler(54, "second")])),
        );
    let module = Module {
        name: "chain".into(),
        params: vec![],
        seq: Arc::new(body),
        ..Module::clone(&module(0, false))
    };
    let s = with_handlers(vec![
        Invocation::module(Arc::new(module), at(1)).defer_handlers(),
        changing(at(3), "last").notify(0, 1),
    ]);
    let (_, events) = execute(&program(vec![], s));
    assert_eq!(
        notes(&events),
        ["write", "last", "first", "second", "reload"]
    );
}

//! The title of an invocation (execution.md, section 2): when it is
//! evaluated, how often, what its failure does, and which events carry it.
//! The rows follow the run cases of conformance/run/titles.yaml that need
//! no group, no module and no `each`.

use std::sync::{Arc, Mutex};

use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Policy, Program, Scenario, Sequence, Settings, Step, run,
};
use rcl_rt::event::text::{Style, Text};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::op::EXEC;
use rcl_rt::value::Value;
use rcl_rt::{Code, EvalError, Pos};

/// The expressions that were evaluated, in their order.
type Log = Arc<Mutex<Vec<&'static str>>>;

/// An expression that writes its name to the log and gives `value`, or the
/// error `RCL4006` at its position.
fn logged(log: &Log, name: &'static str, pos: u32, value: Option<Value>) -> Expr {
    let log = Arc::clone(log);
    Expr::new(Pos(pos), move |_, _| {
        log.lock().unwrap().push(name);
        match &value {
            Some(v) => Ok(v.clone()),
            None => {
                Err(EvalError::new(Code::CONVERSION_FAILED, Pos(pos), "\"x\" is not an int").into())
            }
        }
    })
}

/// `exec "make"` at line 1 with a guard at line 2, a title at line 3, the
/// policies `attempts` and `delay` at line 4 and the argument `cmd` at line
/// 5. A title of `None` cannot be evaluated.
fn program(log: &Log, guard: bool, title: Option<&str>, attempts: i64, delay: i64) -> Program {
    let inv = Invocation::new(&EXEC, Pos(0))
        .guard(logged(log, "when", 1, Some(Value::bool(guard))))
        .title(logged(log, "title", 2, title.map(Value::str)))
        .policy(
            Policy::Attempts,
            logged(log, "policy.attempts", 3, Some(Value::int(attempts))),
        )
        .policy(
            Policy::Delay,
            logged(log, "policy.delay", 3, Some(Value::duration(delay))),
        )
        .arg(
            "cmd",
            logged(log, "cmd", 4, Some(Value::list(vec![Value::str("make")]))),
        )
        .unwrap();
    Program {
        positions: (1..=5).map(|l| Position::new("main.rcl", l, 5)).collect(),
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
    }
}

/// Writes each event with the title that it carries.
#[derive(Default)]
struct Recorder {
    lines: Vec<String>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started { step, attempt, .. } => {
                format!("started try {attempt} {:?}", step.title)
            }
            Event::Waiting { step, attempt, .. } => {
                format!("waiting after try {attempt} {:?}", step.title)
            }
            Event::Finished {
                step,
                attempt,
                result,
                ..
            } => {
                let record = result.as_record().unwrap();
                let status = record.field("status").unwrap();
                let attempts = record.field("attempts").unwrap();
                format!(
                    "finished {} try {attempt} attempts={} {:?}",
                    status.as_str().unwrap(),
                    attempts.as_int().unwrap(),
                    step.title
                )
            }
            Event::End { status, .. } => format!("end {}", status.as_str()),
            _ => return,
        };
        self.lines.push(line);
    }
}

struct Row {
    name: &'static str,
    guard: bool,
    title: Option<&'static str>,
    attempts: i64,
    /// The policy `delay`, in seconds.
    delay: i64,
    script: Vec<ExecEntry>,
    /// The expressions that are evaluated, in their order.
    evaluated: &'static [&'static str],
    /// The code and the line of the error of the run.
    error: Option<(Code, u32)>,
    events: &'static [&'static str],
}

#[test]
fn the_title_is_evaluated_once_after_the_guard_and_carried_by_every_event() {
    let rows = [
        Row {
            name: "a false guard skips the evaluation of the title",
            guard: false,
            title: Some("Building"),
            attempts: 1,
            delay: 0,
            script: vec![],
            evaluated: &["when"],
            error: None,
            events: &["finished skipped try 0 attempts=0 None", "end success"],
        },
        Row {
            name: "a step that succeeds reports its title when it starts and ends",
            guard: true,
            title: Some("Building"),
            attempts: 1,
            delay: 0,
            script: vec![ExecEntry::exit(&["make"], 0, "", "")],
            evaluated: &["when", "title", "policy.attempts", "policy.delay", "cmd"],
            error: None,
            events: &[
                r#"started try 1 Some("Building")"#,
                r#"finished success try 1 attempts=1 Some("Building")"#,
                "end success",
            ],
        },
        Row {
            name: "a step that fails keeps its title",
            guard: true,
            title: Some("Building"),
            attempts: 1,
            delay: 0,
            script: vec![ExecEntry::exit(&["make"], 2, "", "")],
            evaluated: &["when", "title", "policy.attempts", "policy.delay", "cmd"],
            error: Some((Code::UNACCEPTED_EXIT_CODE, 1)),
            events: &[
                r#"started try 1 Some("Building")"#,
                r#"finished failed try 1 attempts=1 Some("Building")"#,
                "end failed",
            ],
        },
        Row {
            name: "another try keeps the title and does not evaluate it again",
            guard: true,
            title: Some("Waiting for web"),
            attempts: 2,
            delay: 5,
            script: vec![
                ExecEntry::exit(&["make"], 1, "", ""),
                ExecEntry::exit(&["make"], 0, "", ""),
            ],
            evaluated: &["when", "title", "policy.attempts", "policy.delay", "cmd"],
            error: None,
            events: &[
                r#"started try 1 Some("Waiting for web")"#,
                r#"waiting after try 1 Some("Waiting for web")"#,
                r#"started try 2 Some("Waiting for web")"#,
                r#"finished success try 2 attempts=2 Some("Waiting for web")"#,
                "end success",
            ],
        },
        Row {
            name: "a title that cannot be evaluated fails the step before it starts",
            guard: true,
            title: None,
            attempts: 3,
            delay: 0,
            script: vec![],
            evaluated: &["when", "title"],
            error: Some((Code::CONVERSION_FAILED, 3)),
            events: &["finished failed try 0 attempts=0 None", "end failed"],
        },
    ];
    for row in rows {
        let log = Log::default();
        let program = program(
            &log,
            row.guard,
            row.title,
            row.attempts,
            row.delay * 1_000_000_000,
        );
        let machine = Scripted::new("local", row.script);
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Recorder::default();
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
        let error = result.error.map(|e| (e.code, e.at.unwrap().line));
        assert_eq!(error, row.error, "{}", row.name);
        assert_eq!(*log.lock().unwrap(), row.evaluated, "{}", row.name);
        assert_eq!(sink.lines, row.events, "{}", row.name);
        assert!(machine.unused().is_empty(), "{}", row.name);
    }
}

#[test]
fn a_title_that_fails_is_reported_once_at_its_position() {
    let log = Log::default();
    let program = program(&log, true, None, 3, 0);
    let machine = Scripted::new("local", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Text::new(Vec::new(), Style::default());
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
    assert_eq!(result.error.map(|e| e.code), Some(Code::CONVERSION_FAILED));
    assert!(machine.calls().is_empty());
    let text = String::from_utf8(sink.into_inner()).unwrap();
    assert_eq!(text.matches("RCL4006").count(), 1, "{text}");
    assert!(
        text.contains("RCL4006 ConversionFailed at main.rcl:3:5"),
        "{text}"
    );
}

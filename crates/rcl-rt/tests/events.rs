//! The event stream of `--events json` (events.md), compared with golden
//! files on a fixed clock, and the lines that the text sink adds: one for
//! each minute of a step that still runs, and the steps that a guard
//! skipped with `--verbose`.

use std::path::Path;
use std::sync::Arc;

use rcl_rt::clock::{Clock, ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Module, Policy, Program, Scenario, Sequence, Settings, Step, run,
};
use rcl_rt::event::json::Json;
use rcl_rt::event::text::{Style, Text};
use rcl_rt::event::{
    Around, DryEnd, Event, Managed, Position, RunError, RunStatus, Sink, StepInfo,
};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::op::{EXEC, MESSAGE};
use rcl_rt::value::Value;
use rcl_rt::{Code, Pos};

const SECOND: i64 = 1_000_000_000;

/// 2026-12-19T11:28:58.304532Z.
const EPOCH: Timestamp = Timestamp {
    secs: 1_797_679_738,
    nanos: 304_532_000,
};

fn golden(name: &str, got: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap();
    assert_eq!(got, want, "{}", path.display());
}

fn lit(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

const RESTART: [&str; 3] = ["systemctl", "restart", "app"];

/// A message, a step that its guard skips, a step with a title that a
/// second try after a wait makes succeed, and a step that fails.
fn scenario() -> Program {
    let steps = vec![
        Invocation::new(&MESSAGE, Pos(0))
            .arg("text", lit(0, Value::str("Deploying 1.2")))
            .unwrap(),
        Invocation::new(&EXEC, Pos(1))
            .arg("cmd", lit(1, strs(&["backup"])))
            .unwrap()
            .guard(lit(1, Value::FALSE)),
        Invocation::new(&EXEC, Pos(2))
            .arg("cmd", lit(2, strs(&RESTART)))
            .unwrap()
            .title(lit(2, Value::str("Restart the application")))
            .policy(Policy::Attempts, lit(2, Value::int(2)))
            .policy(Policy::Delay, lit(2, Value::duration(5 * SECOND))),
        Invocation::new(&EXEC, Pos(3))
            .arg("cmd", lit(3, strs(&["migrate", "--all"])))
            .unwrap(),
    ];
    Program {
        positions: (1..=4).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 0,
                steps: steps.into_iter().map(Step::Invoke).collect(),
                handlers: Vec::new(),
                output: None,
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

fn machine() -> Scripted {
    Scripted::new(
        "local",
        vec![
            ExecEntry::exit(&RESTART, 1, "", "Job failed\n").taking(2 * SECOND),
            ExecEntry::exit(&RESTART, 0, "restarted\n", "").taking(3 * SECOND),
            ExecEntry::exit(&["migrate", "--all"], 2, "", "no database\n"),
        ],
    )
}

/// The stream of a run with a skipped step, a wait, a retry, output and a
/// failure. The error of the run is the last event.
#[test]
fn the_stream_of_a_run() {
    let rows = [
        (false, "events-run.jsonl"),
        (true, "events-run-verbose.jsonl"),
    ];
    for (verbose, file) in rows {
        let clock = ManualClock::new(EPOCH);
        let machine = machine();
        let mut sink = Json::new(Vec::new()).verbose(verbose);
        let result = run(
            &scenario(),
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
        assert_eq!(result.status, RunStatus::Failed, "{file}");
        let got = String::from_utf8(sink.into_inner()).unwrap();
        assert!(got.lines().last().unwrap().contains(r#""event":"end""#));
        golden(file, &got);
    }
}

/// The steps inside an operation that is a module have no events. If a
/// process fails there, the event of the operation tells what it did, as far
/// as its values are public (events.md, section 3; secrets.md, section 7).
#[test]
fn the_event_of_an_operation_has_the_process_that_failed_inside() {
    type Change = fn(Invocation) -> Invocation;
    let same: Change = |i| i;
    let hidden: Change = |i| i.sensitive(vec!["stderr".into()]);
    let private: Change = Invocation::private;
    let json = |stderr: &str| {
        format!(
            r#""inside":"lib.rcl:3:1","process":{{"machine":"local","cmd":["sh","-c","set -eu\ntar -x"],"exitCode":2,"stdout":"","stderr":{stderr}}}}}"#
        )
    };
    let text = "  inside the operation at lib.rcl:3:1\n  machine: local\n  command: [\"sh\", \"-c\", \"set -eu\"...]\n  exit code: 2\n";
    let shown = r#""no such file\n""#;
    for (inner, outer, in_json, in_text) in [
        (
            same,
            same,
            Some(json(shown)),
            "  stderr:\n    no such file\n",
        ),
        (hidden, same, Some(json(r#"{"$redacted":true}"#)), "Failed:"),
        (private, same, None, ""),
        (same, private, None, ""),
    ] {
        let cmd = ["sh", "-c", "set -eu\ntar -x"];
        let exec = inner(Invocation::new(&EXEC, Pos(2)))
            .arg("cmd", lit(2, strs(&cmd)))
            .unwrap();
        let sequence = |step| Sequence {
            slots: 0,
            steps: vec![Step::Invoke(step)],
            handlers: Vec::new(),
            output: None,
            sessions: Vec::new(),
            sel: None,
        };
        let module = Module {
            name: "archive.extract".into(),
            file: "lib.rcl".into(),
            params: vec![],
            seq: Arc::new(sequence(Invocation::group(
                Arc::new(sequence(exec)),
                Pos(1),
            ))),
            operation: true,
            timeout: None,
            once: false,
            manages: None,
        };
        let program = Program {
            positions: vec![
                Position::new("main.rcl", 1, 1),
                Position::new("lib.rcl", 2, 1),
                Position::new("lib.rcl", 3, 1),
            ],
            scenario: Scenario {
                params: vec![],
                seq: sequence(outer(Invocation::module(Arc::new(module), Pos(0)))),
            },
        };
        let run_with = |sink: &mut dyn Sink| {
            let machine = Scripted::new(
                "local",
                vec![ExecEntry::exit(&cmd, 2, "", "no such file\n")],
            );
            let result = run(
                &program,
                &mut Env {
                    clock: &ManualClock::new(EPOCH),
                    sink,
                    mode: &Run,
                    target: &machine,
                    provider: &rcl_rt::session::Direct::default(),
                    settings: Settings::default(),
                    terminal: &rcl_rt::terminal::NoTerminal,
                    run: rcl_rt::engine::RunInfo::default(),
                },
                vec![],
            );
            assert_eq!(result.status, RunStatus::Failed);
        };
        let mut sink = Json::new(Vec::new());
        run_with(&mut sink);
        let got = String::from_utf8(sink.into_inner()).unwrap();
        let with: Vec<&str> = got.lines().filter(|l| l.contains("\"process\"")).collect();
        match in_json {
            Some(want) => {
                assert_eq!(with.len(), 1, "{got}");
                assert!(with[0].contains(r#""event":"finished""#), "{got}");
                assert!(with[0].contains(&want), "{got}");
            }
            None => assert!(with.is_empty(), "{got}"),
        }
        let mut sink = Text::new(Vec::new(), Style::default());
        run_with(&mut sink);
        let got = String::from_utf8(sink.into_inner()).unwrap();
        match in_text {
            "" => assert!(
                !got.contains("command:") && !got.contains("no such"),
                "{got}"
            ),
            next => assert!(got.contains(&format!("{text}{next}")), "{got}"),
        }
    }
}

/// The events of a group, an iteration of a repeated step, a module
/// invocation and a session, as the engine reports them, written by the
/// sink. A value that is not kept is redacted.
#[test]
fn the_fields_of_groups_iterations_modules_and_sessions() {
    let at = Position::new("site.rcl", 1, 1);
    let inner = Position::new("site.rcl", 3, 9);
    let error = RunError {
        code: Code::UNACCEPTED_EXIT_CODE,
        message: "make ended with the exit code 2".into(),
        at: Some(inner.clone()),
        frames: Vec::new(),
        inside: None,
        process: None,
    };
    let around = |at: &Position, index, key| Around {
        at: at.clone(),
        index,
        key,
        attempt: None,
    };
    // A group, an iteration over a map, and one over a map that is not
    // public.
    let path = [
        around(&at, None, None),
        around(&inner, Some(0), Some(Value::str("web"))),
        around(&inner, Some(2), Some(Value::NOT_KEPT)),
    ];
    let group = StepInfo {
        group: true,
        title: Some("Prepare the server"),
        ..StepInfo::new(&at, "group", &[])
    };
    let key = Value::str("web");
    let iteration = StepInfo {
        title: Some("Install"),
        index: Some(1),
        key: Some(&key),
        machine: Some("local"),
        ..StepInfo::new(&inner, "exec", &path[..1])
    };
    let module = StepInfo {
        module: Some("std/systemd/unit.rcl"),
        ..StepInfo::new(&inner, "systemd.unit", &path)
    };
    let args = [
        ("cmd", strs(&["make", "install"])),
        ("env", Value::NOT_KEPT),
    ];
    let module_args = [("name", Value::str("app"))];
    let manages = [
        Managed {
            kind: "service",
            key: vec![Value::str("app"), Value::NULL],
            part: false,
        },
        Managed {
            kind: "file",
            key: vec![Value::NOT_KEPT],
            part: true,
        },
    ];
    let skipped = Value::NULL;
    let events = [
        Event::Started {
            time: EPOCH,
            step: group,
            attempt: 1,
            args: &[],
            manages: &[],
        },
        Event::Started {
            time: EPOCH,
            step: iteration,
            attempt: 1,
            args: &args,
            manages: &[],
        },
        Event::Started {
            time: EPOCH,
            step: module,
            attempt: 1,
            args: &module_args,
            manages: &manages,
        },
        Event::Waiting {
            time: EPOCH,
            step: iteration,
            attempt: 1,
            wait: 1_500_000_000,
            session: Some("web"),
            remaining: Some(299_000_000_000),
        },
        Event::Opening {
            time: EPOCH,
            at: &inner,
            path: &path[..2],
            session: "web",
            machine: "web1",
        },
        Event::Closed {
            time: EPOCH,
            session: "web",
            machine: "web1",
            error: Some(&"the connection was lost".into()),
        },
        Event::Finished {
            time: EPOCH,
            step: StepInfo {
                title: None,
                ..iteration
            },
            attempt: 0,
            result: &skipped,
            error: None,
            dry: DryEnd::default(),
        },
        Event::Handler {
            time: EPOCH,
            at: &at,
            path: &path[..1],
            name: "restart",
            state: "pending",
            machine: "web1",
        },
        Event::Warning {
            time: EPOCH,
            message: &"the record of the run cannot be written".into(),
        },
        Event::End {
            time: EPOCH,
            status: RunStatus::Failed,
            duration: 7_000_000,
            error: Some(&error),
            left: None,
        },
    ];
    let got: String = events.iter().map(|e| line(e) + "\n").collect();
    golden("events-fields.jsonl", &got);
}

/// The line of an event, without its line feed.
fn line(event: &Event<'_>) -> String {
    let mut sink = Json::new(Vec::new());
    sink.event(event);
    let text = String::from_utf8(sink.into_inner()).unwrap();
    text.trim_end().to_owned()
}

/// The error of the event `end` names the module invocations that led to
/// the failure, from the innermost to the one in the entry file, and has no
/// `frames` for a failure in the entry file (events.md, section 6). The
/// field `failure` of a dry run never has them (section 3).
#[test]
fn only_the_end_of_a_run_has_the_frames_of_a_failure() {
    let at = Position::new("lib/b.rcl", 4, 1);
    let error = |frames: &[Position]| RunError {
        code: Code::EXPLICIT_FAILURE,
        message: "stop".into(),
        at: Some(at.clone()),
        frames: frames.to_vec(),
        inside: None,
        process: None,
    };
    let end = |error: &RunError| {
        line(&Event::End {
            time: EPOCH,
            status: RunStatus::Failed,
            duration: 0,
            error: Some(error),
            left: None,
        })
    };
    let fields = r#"{"code":"RCL5001","message":"stop","at":"lib/b.rcl:4:1""#;
    let inside = error(&[
        Position::new("lib/a.rcl", 7, 3),
        Position::new("main.rcl", 2, 1),
    ]);
    for (error, want) in [
        (&error(&[]), format!("{fields}}}")),
        (
            &inside,
            format!(r#"{fields},"frames":["lib/a.rcl:7:3","main.rcl:2:1"]}}"#),
        ),
    ] {
        let got = end(error);
        assert!(got.contains(&format!(r#""error":{want}"#)), "{got}");
    }

    let finished = line(&Event::Finished {
        time: EPOCH,
        step: StepInfo::new(&at, "file.line", &[]),
        attempt: 1,
        result: &Value::NULL,
        error: None,
        dry: DryEnd {
            failure: Some(&inside),
            ..DryEnd::default()
        },
    });
    assert!(
        finished.contains(&format!(r#""failure":{fields}}}"#)),
        "{finished}"
    );
}

/// A wait after the try of [`minutes`].
#[derive(Clone, Copy, PartialEq)]
enum Waits {
    No,
    /// Before the next try of the step.
    Try,
    /// For the machine of the session, whose event names no machine.
    Session,
    /// The same, and then the session is open again and the try goes on: the
    /// machine kept its process.
    Kept,
}

/// Feeds a text sink the start of a try and the beats of a scripted clock
/// for `seconds`, then a wait of two minutes, and one more minute after it.
fn minutes(style: Style, seconds: i64, wait: Waits) -> String {
    let clock = ManualClock::new(EPOCH);
    let at = Position::new("main.rcl", 1, 1);
    let step = StepInfo {
        title: Some("Migrate the database"),
        machine: Some("db1"),
        ..StepInfo::new(&at, "exec", &[])
    };
    let mut sink = Text::new(Vec::new(), style);
    sink.event(&Event::Started {
        time: clock.now(),
        step,
        attempt: 1,
        args: &[],
        manages: &[],
    });
    let beats = |sink: &mut Text<Vec<u8>>, n: i64| {
        for _ in 0..n {
            clock.sleep(SECOND);
            Sink::beat(sink, clock.now());
        }
    };
    beats(&mut sink, seconds);
    if wait != Waits::No {
        let lost = wait != Waits::Try;
        sink.event(&Event::Waiting {
            time: clock.now(),
            step: StepInfo {
                machine: step.machine.filter(|_| !lost),
                ..step
            },
            attempt: 1,
            wait: SECOND,
            session: lost.then_some("web"),
            remaining: lost.then_some(300 * SECOND),
        });
        beats(&mut sink, 120);
    }
    if wait == Waits::Kept {
        sink.event(&Event::Opening {
            time: clock.now(),
            at: &at,
            path: &[],
            session: "web",
            machine: "db1",
        });
        beats(&mut sink, 60);
    }
    String::from_utf8(sink.into_inner()).unwrap()
}

#[test]
fn a_step_that_runs_long_prints_a_line_each_minute() {
    let terminal = Style {
        terminal: true,
        color: false,
    };
    let rows = [
        (
            "a step of three minutes without a terminal prints three lines",
            Style::default(),
            180,
            Waits::No,
            "running  Migrate the database on db1 (1m00s)\n\
             running  Migrate the database on db1 (2m00s)\n\
             running  Migrate the database on db1 (3m00s)\n",
        ),
        (
            "a step of 59 seconds prints none",
            Style::default(),
            59,
            Waits::No,
            "",
        ),
        (
            "a wait between two tries ends the lines of the try",
            Style::default(),
            61,
            Waits::Try,
            "running  Migrate the database on db1 (1m00s)\n",
        ),
        (
            "a wait for the machine of the session ends them too",
            Style::default(),
            61,
            Waits::Session,
            "running  Migrate the database on db1 (1m00s)\n\
             waiting for the machine of the session web: the connection was lost (up to 5m00s)\n",
        ),
        (
            "they go on with a process that the machine kept",
            Style::default(),
            61,
            Waits::Kept,
            "running  Migrate the database on db1 (1m00s)\n\
             waiting for the machine of the session web: the connection was lost (up to 5m00s)\n\
             running  Migrate the database on db1 (4m00s)\n",
        ),
        (
            "on a terminal only the line of the running step is shown",
            terminal,
            180,
            Waits::No,
            "running  Migrate the database",
        ),
    ];
    for (name, style, seconds, wait, want) in rows {
        assert_eq!(minutes(style, seconds, wait), want, "{name}");
    }
}

#[test]
fn verbose_shows_a_step_that_its_guard_skipped() {
    let rows = [(false, ""), (true, "skipped  exec at main.rcl:2:1\n")];
    for (verbose, want) in rows {
        let program = Program {
            positions: (1..=2).map(|l| Position::new("main.rcl", l, 1)).collect(),
            scenario: Scenario {
                params: vec![],
                seq: Sequence {
                    slots: 0,
                    steps: vec![Step::Invoke(
                        Invocation::new(&EXEC, Pos(1))
                            .arg("cmd", lit(1, strs(&["backup"])))
                            .unwrap()
                            .guard(lit(1, Value::FALSE)),
                    )],
                    handlers: Vec::new(),
                    output: None,
                    sessions: Vec::new(),
                    sel: None,
                },
            },
        };
        let clock = ManualClock::new(EPOCH);
        let machine = Scripted::new("local", vec![]);
        let mut sink = Text::new(Vec::new(), Style::default()).verbose(verbose);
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
        let got = String::from_utf8(sink.into_inner()).unwrap();
        let steps: String = got
            .lines()
            .filter(|l| !l.starts_with("Success"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(steps, want, "{verbose}");
    }
}

/// A warning of the tool is a line of its own in the progress.
#[test]
fn a_warning_is_a_line_of_its_own() {
    let mut sink = Text::new(Vec::new(), Style::default());
    sink.event(&Event::Warning {
        time: EPOCH,
        message: &"the record of the run cannot be written".into(),
    });
    assert_eq!(
        String::from_utf8(sink.into_inner()).unwrap(),
        "warning: the record of the run cannot be written\n"
    );
}

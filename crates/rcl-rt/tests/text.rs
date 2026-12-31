//! The sink for a person, compared with golden files. A run has one step of
//! each status and a fixed clock. Set `UPDATE_GOLDEN=1` to write the files
//! again after a deliberate change.

use std::path::Path;
use std::sync::{Barrier, Mutex};

use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Args, DEFAULT_TIMEOUT, Env, Expr, Invocation, OpCx, OpInfo, Operation, Outcome, Program,
    Scenario, Sequence, Settings, Step, Stop, run,
};
use rcl_rt::engine::{Changed, Planning};
use rcl_rt::event::text::{Style, Text};
use rcl_rt::event::{Around, DryEnd, Event, Position, RunStatus, Sink, StepInfo};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::op::{EXEC, MESSAGE};
use rcl_rt::value::Value;
use rcl_rt::{Code, EvalError, Pos};

rcl_rt::result_type!(WORK_RESULT, "work", []);

static WORK_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "work",
    args: &["changed"],
    host: false,
    machine: None,
    result: &WORK_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: None,
    manages: None,
};

/// Takes a while, and changes something if its argument says so.
struct Work {
    clock: &'static ManualClock,
    nanos: i64,
}

impl Operation for Work {
    fn info(&self) -> &'static OpInfo {
        &WORK_INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, args: &Args) -> Outcome {
        self.clock.advance(self.nanos);
        Outcome::success(args.get(0).as_bool(), vec![])
    }
}

fn lit(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

fn text(v: &str) -> Expr {
    lit(0, Value::str(v))
}

fn positions() -> Vec<Position> {
    (1..=10)
        .map(|l| Position::new("deploy.rcl", l, 1))
        .collect()
}

/// A run with a message and one step of each status: the last one fails.
fn every_status(clock: &'static ManualClock) -> Program {
    let work = |nanos| -> &'static Work { Box::leak(Box::new(Work { clock, nanos })) };
    let steps = vec![
        Invocation::new(&MESSAGE, Pos(0))
            .arg("text", text("Deploying version 1.2\nto the web servers"))
            .unwrap(),
        Invocation::new(work(2_500_000_000), Pos(1))
            .arg("changed", lit(1, Value::TRUE))
            .unwrap()
            .title(text("Install the package")),
        Invocation::new(work(300_000_000), Pos(2))
            .arg("changed", lit(2, Value::FALSE))
            .unwrap()
            .title(text("Check the configuration")),
        Invocation::new(work(0), Pos(3))
            .arg("changed", lit(3, Value::FALSE))
            .unwrap(),
        // Nobody knows whether it changed something.
        Invocation::new(work(0), Pos(6)).title(text("Tell the other servers")),
        Invocation::new(work(0), Pos(4))
            .guard(lit(4, Value::FALSE))
            .title(text("Restart the service")),
        Invocation::new(&EXEC, Pos(5))
            .arg(
                "cmd",
                lit(
                    5,
                    Value::list(vec![Value::str("migrate"), Value::str("--all")]),
                ),
            )
            .unwrap()
            .title(text("Run the migrations")),
    ];
    Program {
        positions: positions(),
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

/// A process that fails, with an output that is sensitive.
fn sensitive_output() -> Program {
    let cmd = Value::list(vec![Value::str("migrate"), Value::str("--all")]);
    let step = Invocation::new(&EXEC, Pos(5))
        .arg("cmd", lit(5, cmd))
        .unwrap()
        .sensitive(vec!["stdout".into()]);
    Program {
        positions: positions(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(step)]),
        },
    }
}

/// A run that fails outside a step, in an entry of `values`.
fn failing_value() -> Program {
    let bad = Expr::new(Pos(6), |_, _| {
        Err(Stop::Error(EvalError::new(
            Code::INTEGER_OVERFLOW,
            Pos(6),
            "the sum is outside the range of int",
        )))
    });
    Program {
        positions: positions(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 1,
                steps: vec![
                    Step::Invoke(
                        Invocation::new(&MESSAGE, Pos(0))
                            .arg("text", text("Starting"))
                            .unwrap(),
                    ),
                    Step::Value { slot: 0, expr: bad },
                ],
                handlers: Vec::new(),
                output: None,
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

fn render(program: impl FnOnce(&'static ManualClock) -> Program, style: Style) -> String {
    let clock: &'static ManualClock = Box::leak(Box::new(ManualClock::new(Timestamp::default())));
    let program = program(clock);
    let stdout = "Applying 0041_accounts\nthe table accounts is locked";
    let stderr: String = (1..=12).map(|i| format!("error line {i}\n")).collect();
    let machine = Scripted::new(
        "local",
        vec![ExecEntry::exit(&["migrate", "--all"], 2, stdout, &stderr)],
    );
    let mut sink = Text::new(Vec::new(), style);
    let mut env = Env {
        clock,
        sink: &mut sink as &mut dyn Sink,
        mode: &Run,
        target: &machine,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    run(&program, &mut env, vec![]);
    String::from_utf8(sink.into_inner()).unwrap()
}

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

#[test]
fn every_status_without_a_terminal() {
    let got = render(every_status, Style::default());
    assert!(
        !got.contains('\x1b'),
        "an escape sequence without a terminal"
    );
    golden("every-status.txt", &got);
}

#[test]
fn every_status_on_a_terminal() {
    let style = Style {
        terminal: true,
        color: true,
    };
    golden("every-status-terminal.txt", &render(every_status, style));
}

#[test]
fn no_color_on_a_terminal() {
    let style = Style {
        terminal: true,
        color: false,
    };
    let got = render(every_status, style);
    let colors = got.replace("\r\x1b[2K", "");
    assert!(!colors.contains('\x1b'), "a color: {colors:?}");
    assert!(
        got.contains("running  Install the package\r\x1b[2Kchanged  Install the package (2.5s)\n"),
        "{got:?}"
    );
}

#[test]
fn a_sensitive_output_is_not_in_the_block_of_a_failure() {
    let got = render(|_| sensitive_output(), Style::default());
    assert!(got.contains("  stderr:\n    ... 2 lines before\n"), "{got}");
    assert!(!got.contains("stdout"), "{got}");
    assert!(!got.contains("accounts"), "{got}");
}

#[test]
fn an_error_outside_a_step() {
    let got = render(|_| failing_value(), Style::default());
    golden("error-outside-a-step.txt", &got);
}

#[test]
fn a_step_reports_an_expression_error_once_at_the_expression() {
    let bad = || {
        Expr::new(Pos(6), |_, _| {
            Err(Stop::Error(EvalError::new(
                Code::DUPLICATE_KEY,
                Pos(6),
                "duplicate key",
            )))
        })
    };
    for step in [
        Invocation::new(&MESSAGE, Pos(3))
            .arg("text", bad())
            .unwrap(),
        Invocation::new(&MESSAGE, Pos(3))
            .arg("text", text("Starting"))
            .unwrap()
            .output(bad())
            .slot(0),
    ] {
        let got = render(
            |_| Program {
                positions: positions(),
                scenario: Scenario {
                    params: vec![],
                    seq: Sequence {
                        slots: 1,
                        steps: vec![Step::Invoke(step)],
                        handlers: Vec::new(),
                        output: None,
                        sessions: Vec::new(),
                        sel: None,
                    },
                },
            },
            Style::default(),
        );
        assert_eq!(got.matches("RCL4007").count(), 1, "{got}");
        assert!(
            got.contains("RCL4007 DuplicateKey at deploy.rcl:7:1"),
            "{got}"
        );
        assert!(!got.contains("deploy.rcl:4:1"), "{got}");
        assert!(got.contains("1 failed"), "{got}");
    }
}

/// The path of a step in a group of the entry scenario.
fn around() -> [Around; 1] {
    [Around {
        at: Position::new("deploy.rcl", 1, 1),
        index: None,
        key: None,
        attempt: None,
    }]
}

#[test]
fn a_skipped_step_with_a_title() {
    // An operation can skip itself after its title was evaluated, as
    // exec does with `creates`.
    let mut fields = vec![
        Value::from_static("skipped"),
        Value::from_static("notStarted"),
        Value::FALSE,
        Value::FALSE,
        Value::TRUE,
        Value::FALSE,
        Value::int(0),
        Value::duration(0),
        Value::NULL,
    ];
    // `output` and the four result fields of exec are Missing.
    fields.extend([Value::MISSING; 5]);
    let result = Value::record(&rcl_rt::op::contract::EXEC_RESULT, fields);
    let at = Position::new("deploy.rcl", 3, 5);
    let around = around();
    let step = StepInfo {
        title: Some("Unpack the archive"),
        ..StepInfo::new(&at, "exec", &around)
    };
    let mut sink = Text::new(Vec::new(), Style::default());
    let time = Timestamp::default();
    sink.event(&Event::Finished {
        time,
        step,
        attempt: 0,
        result: &result,
        error: None,
        dry: DryEnd::default(),
    });
    sink.event(&Event::End {
        time,
        status: RunStatus::Success,
        duration: 1_000_000,
        error: None,
        left: None,
    });
    let got = String::from_utf8(sink.into_inner()).unwrap();
    assert_eq!(
        got,
        "  skipped  Unpack the archive\nSuccess: 0 ok, 0 changed, 1 skipped, 0 failed in 0.0s\n"
    );
}

/// The result of an `exec` that failed.
fn failed_exec() -> Value {
    let mut fields = vec![
        Value::from_static("failed"),
        Value::from_static("completed"),
        Value::FALSE,
        Value::TRUE,
        Value::FALSE,
        Value::NULL,
        Value::int(1),
        Value::duration(0),
        Value::NULL,
    ];
    fields.extend([Value::MISSING; 5]);
    Value::record(&rcl_rt::op::contract::EXEC_RESULT, fields)
}

/// An import can have the alias `message` (language.md, section 13.10). The
/// progress shows the module as any other one, and none of its arguments.
#[test]
fn a_module_with_the_alias_message_is_no_message() {
    let at = Position::new("site.rcl", 3, 1);
    let time = Timestamp::default();
    let shown = |name, module, arg, end: Option<&Value>| {
        let step = StepInfo {
            module,
            ..StepInfo::new(&at, name, &[])
        };
        let mut sink = Text::new(Vec::new(), Style::default());
        sink.event(&Event::Started {
            time,
            step,
            attempt: 1,
            args: &[(arg, Value::from_static("deploy done"))],
            manages: &[],
        });
        if let Some(result) = end {
            sink.event(&Event::Finished {
                time,
                step,
                attempt: 1,
                result,
                error: None,
                dry: DryEnd::default(),
            });
        }
        String::from_utf8(sink.into_inner()).unwrap()
    };
    assert_eq!(shown("message", None, "text", None), "deploy done\n");
    let module = Some("notify.rcl");
    let failed = failed_exec();
    for arg in ["text", "subject"] {
        assert_eq!(shown("message", module, arg, None), "", "{arg}");
        let other = shown("notify", module, arg, Some(&failed));
        assert!(other.contains("failed   notify"), "{arg}: {other}");
        assert_eq!(
            shown("message", module, arg, Some(&failed)),
            other.replace("notify", "message"),
            "{arg}"
        );
    }
}

/// Two iterations run the same step on machines of one name, each on a
/// thread of its own. The block of a failure has the command of that try.
#[test]
fn a_failure_has_the_command_of_its_own_try() {
    let at = Position::new("deploy.rcl", 3, 5);
    let step = StepInfo {
        machine: Some("10.0.0.1"),
        ..StepInfo::new(&at, "exec", &[])
    };
    let result = failed_exec();
    let sink = Mutex::new(Text::new(Vec::new(), Style::default()));
    let time = Timestamp::default();
    let started = |word: &str| {
        let cmd = Value::list(vec![Value::str(word)]);
        sink.lock().unwrap().event(&Event::Started {
            time,
            step,
            attempt: 1,
            args: &[("cmd", cmd)],
            manages: &[],
        });
    };
    let finished = || {
        sink.lock().unwrap().event(&Event::Finished {
            time,
            step,
            attempt: 1,
            result: &result,
            error: None,
            dry: DryEnd::default(),
        });
    };
    let turn = Barrier::new(2);
    std::thread::scope(|s| {
        s.spawn(|| {
            started("first");
            turn.wait();
            turn.wait();
            finished();
            turn.wait();
        });
        s.spawn(|| {
            turn.wait();
            started("second");
            turn.wait();
            turn.wait();
            finished();
        });
    });
    let got = String::from_utf8(sink.into_inner().unwrap().into_inner()).unwrap();
    let commands: Vec<&str> = got.lines().filter(|l| l.contains("command")).collect();
    let want = ["  command: [\"first\"]", "  command: [\"second\"]"];
    assert_eq!(commands, want, "{got}");
}

/// One line says that the run waits for a machine, at the first wait after a
/// loss. A first opening and a wait of the policy show nothing.
#[test]
fn a_wait_for_a_lost_machine_has_one_line() {
    let position = Position::new("a.rcl", 4, 1);
    let step = StepInfo::new(&position, "exec", &[]);
    let mut sink = Text::new(Vec::new(), Style::default());
    for (attempt, session, remaining) in [
        (1, None, None),
        (1, Some("web"), None),
        (1, Some("web"), Some(299_999_999_178)),
        (2, Some("web"), Some(299_000_000_000)),
        (3, Some("web"), Some(296_000_000_000)),
        (1, Some("db"), Some(15_000_000_000)),
    ] {
        sink.event(&Event::Waiting {
            time: Timestamp::default(),
            step,
            attempt,
            wait: 1_000_000_000,
            session,
            remaining,
        });
    }
    assert_eq!(
        String::from_utf8(sink.into_inner()).unwrap(),
        "waiting for the machine of the session web: the connection was lost (up to 5m00s)\n\
         waiting for the machine of the session db: the connection was lost (up to 15s)\n"
    );
}

/// What the text sink is told about a step.
#[derive(Clone, Copy)]
enum Told {
    Started(&'static str),
    Waits,
    Failed,
}

/// The block of a failure shows the command of the step that failed, and no
/// command for a step that is no process or that had no try.
#[test]
fn a_failure_has_no_command_of_another_step() {
    use Told::{Failed, Started, Waits};
    let lines: Vec<Position> = (1..=3).map(|l| Position::new("a.rcl", l, 1)).collect();
    let around = around();
    let exec = StepInfo::new(&lines[0], "exec", &around);
    let group = StepInfo {
        group: true,
        ..StepInfo::new(&lines[1], "group", &[])
    };
    let module = StepInfo {
        module: Some("site.rcl"),
        ..StepInfo::new(&lines[1], "site", &[])
    };
    let file = StepInfo::new(&lines[2], "file", &[]);
    let hook = StepInfo::new(&lines[2], "exec", &around);
    let rows = [
        (
            "a step without a try after a process",
            vec![(exec, Started("one")), (exec, Failed), (file, Failed)],
            vec!["one"],
        ),
        (
            "a group whose hook ran a process",
            vec![
                (group, Started("")),
                (exec, Started("one")),
                (exec, Failed),
                (hook, Started("hook")),
                (hook, Failed),
                (group, Failed),
            ],
            vec!["one", "hook"],
        ),
        (
            "a module with a parameter cmd",
            vec![(module, Started("its argument")), (module, Failed)],
            vec![],
        ),
        (
            "a process that fails while it waits for its next try",
            vec![(exec, Started("one")), (exec, Waits), (exec, Failed)],
            vec!["one"],
        ),
        (
            "a process that was tried twice",
            vec![
                (exec, Started("one")),
                (exec, Waits),
                (exec, Started("two")),
                (exec, Failed),
            ],
            vec!["two"],
        ),
    ];
    let result = failed_exec();
    let time = Timestamp::default();
    for (name, told, want) in rows {
        let mut sink = Text::new(Vec::new(), Style::default());
        for (step, what) in told {
            match what {
                Started(word) => {
                    let cmd = [("cmd", Value::list(vec![Value::str(word)]))];
                    sink.event(&Event::Started {
                        time,
                        step,
                        attempt: 1,
                        args: if word.is_empty() { &[] } else { &cmd },
                        manages: &[],
                    });
                }
                Waits => sink.event(&Event::Waiting {
                    time,
                    step,
                    attempt: 1,
                    wait: 1_000_000_000,
                    session: None,
                    remaining: None,
                }),
                Failed => sink.event(&Event::Finished {
                    time,
                    step,
                    attempt: 1,
                    result: &result,
                    error: None,
                    dry: DryEnd::default(),
                }),
            }
        }
        let got = String::from_utf8(sink.into_inner()).unwrap();
        let commands: Vec<&str> = got
            .lines()
            .filter_map(|l| l.trim().strip_prefix("command: "))
            .collect();
        let want: Vec<String> = want.iter().map(|w| format!("[\"{w}\"]")).collect();
        assert_eq!(commands, want, "{name}: {got}");
    }
}

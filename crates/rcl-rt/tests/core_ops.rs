//! The operations `sleep`, `fail` and `probe`, and `sh` as the `exec` that
//! the plan holds for it (operations.md, sections 3.7, 3.8 and 5). The rows
//! follow the run cases of conformance/run/processes.yaml, on a scripted
//! clock that can cancel the run.

use rcl_rt::clock::{Clock, ManualClock, Timestamp};
use rcl_rt::engine::mode::{Mode, Run};
use rcl_rt::engine::{
    Env, Expr, Failure, Invocation, Operation, Policy, Program, Scenario, Sequence, Settings, Step,
};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::local::Local;
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{Machine, Progress};
use rcl_rt::op::{EXEC, FAIL, PROBE, SLEEP};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos, func};

const SECOND: i64 = 1_000_000_000;
const MINUTE: i64 = 60 * SECOND;

/// A dry run that performs every operation, as `planning: true` asks.
struct Dry;

impl Mode for Dry {
    fn dry_run(&self) -> bool {
        true
    }
}

/// Keeps the operation of each event, and the result of the last
/// `finished`.
#[derive(Default)]
struct Recorder {
    events: Vec<String>,
    result: Option<Value>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Started { step, attempt, .. } => {
                self.events
                    .push(format!("started {} {attempt}", step.operation));
            }
            Event::Finished { step, result, .. } => {
                self.events.push(format!("finished {}", step.operation));
                self.result = Some((*result).clone());
            }
            _ => {}
        }
    }
}

fn lit(pos: u32, v: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(v.clone()))
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

/// The fields of a result that a row compares, in typed notation. A field
/// that is absent is left out.
fn summary(result: &Value, names: &[&str]) -> String {
    let record = result.as_record().unwrap();
    names
        .iter()
        .filter_map(|n| {
            let v = record.field(n).unwrap();
            (!v.is_missing()).then(|| format!("{n}={}", notation::write(v)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What one invocation did: the code and the line of the error of the run,
/// the events, the result, and the time on the clock.
struct Ran {
    error: Option<(Code, u32)>,
    message: Option<String>,
    events: Vec<String>,
    result: Value,
    elapsed: i64,
}

/// Runs `inv` as the one step of a scenario. Its arguments have the
/// positions 1 and up, so the line of an error names the argument.
fn perform(inv: Invocation, clock: &ManualClock, mode: &dyn Mode, machine: &dyn Machine) -> Ran {
    let program = Program {
        positions: (1..=6).map(|l| Position::new("main.rcl", l, 1)).collect(),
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
    let mut sink = Recorder::default();
    let result = rcl_rt::engine::run(
        &program,
        &mut Env {
            clock,
            sink: &mut sink,
            mode,
            target: machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: rcl_rt::engine::RunInfo::default(),
        },
        vec![],
    );
    Ran {
        error: result
            .error
            .as_ref()
            .map(|e| (e.code, e.at.as_ref().expect("a position").line)),
        message: result.error.map(|e| e.message.to_string()),
        events: sink.events,
        result: sink.result.expect("a finished event"),
        elapsed: clock.elapsed(),
    }
}

const COMMON: [&str; 4] = ["status", "outcome", "changed", "attempts"];

struct SleepRow {
    name: &'static str,
    duration: i64,
    policies: Vec<(Policy, Value)>,
    cancel_at: Option<i64>,
    dry_run: bool,
    error: Option<(Code, u32)>,
    result: &'static str,
    elapsed: i64,
    tries: usize,
}

impl Default for SleepRow {
    fn default() -> SleepRow {
        SleepRow {
            name: "",
            duration: 0,
            policies: vec![],
            cancel_at: None,
            dry_run: false,
            error: None,
            result: "",
            elapsed: 0,
            tries: 1,
        }
    }
}

#[test]
fn sleep_waits_on_the_clock_of_the_run() {
    let rows = [
        SleepRow {
            name: "a sleep beyond the default deadline of 10 minutes finishes",
            duration: 20 * MINUTE,
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            elapsed: 20 * MINUTE,
            ..SleepRow::default()
        },
        SleepRow {
            name: "0s returns at once",
            duration: 0,
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a shorter deadline of the step ends it with RCL5003",
            duration: 20 * MINUTE,
            policies: vec![
                (Policy::Timeout, Value::duration(2 * MINUTE)),
                (Policy::Attempts, Value::int(3)),
            ],
            error: Some((Code::TIMEOUT, 1)),
            result: r#"status="failed" outcome="unknown" changed=false attempts=1"#,
            elapsed: 2 * MINUTE,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a cancellation ends it with RCL5004 and is never tried again",
            duration: 20 * MINUTE,
            policies: vec![
                (Policy::Attempts, Value::int(3)),
                (Policy::AllowFail, Value::bool(true)),
            ],
            cancel_at: Some(SECOND),
            error: Some((Code::CANCELED, 1)),
            result: r#"status="failed" outcome="unknown" changed=false attempts=1"#,
            elapsed: SECOND,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a cancellation at the moment of the deadline wins",
            duration: 20 * MINUTE,
            policies: vec![(Policy::Timeout, Value::duration(MINUTE))],
            cancel_at: Some(MINUTE),
            error: Some((Code::CANCELED, 1)),
            result: r#"status="failed" outcome="unknown" changed=false attempts=1"#,
            elapsed: MINUTE,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a sleep that ends at the moment of the cancellation keeps its result",
            duration: SECOND,
            cancel_at: Some(SECOND),
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            elapsed: SECOND,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a dry run succeeds without waiting",
            duration: 20 * MINUTE,
            dry_run: true,
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..SleepRow::default()
        },
        SleepRow {
            name: "a negative duration is RCL4005 at the value",
            duration: -SECOND,
            error: Some((Code::INVALID_ARGUMENT, 2)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            tries: 0,
            ..SleepRow::default()
        },
    ];
    for row in rows {
        let mut inv = Invocation::new(&SLEEP, Pos(0))
            .arg("duration", lit(1, Value::duration(row.duration)))
            .unwrap();
        for (policy, value) in row.policies {
            inv = inv.policy(policy, lit(2, value));
        }
        let mut clock = ManualClock::new(Timestamp::default());
        if let Some(at) = row.cancel_at {
            clock = clock.canceling_at(at);
        }
        let mode: &dyn Mode = if row.dry_run { &Dry } else { &Run };
        let machine = Scripted::new("local", vec![]);
        let ran = perform(inv, &clock, mode, &machine);
        assert_eq!(ran.error, row.error, "{}", row.name);
        assert_eq!(summary(&ran.result, &COMMON), row.result, "{}", row.name);
        assert_eq!(ran.elapsed, row.elapsed, "{}", row.name);
        let tries = ran
            .events
            .iter()
            .filter(|e| e.starts_with("started"))
            .count();
        assert_eq!(tries, row.tries, "{}", row.name);
    }
}

struct FailRow {
    name: &'static str,
    code: Option<&'static str>,
    failed_when: Option<bool>,
    dry_run: bool,
    error: (Code, u32),
    message: &'static str,
    result: &'static str,
}

#[test]
fn fail_fails_with_its_text_and_is_never_tried_again() {
    let rows = [
        FailRow {
            name: "without code: RCL5001 with the text as the message",
            code: None,
            failed_when: None,
            dry_run: false,
            error: (Code::EXPLICIT_FAILURE, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL5001","name":"ExplicitFailure","message":"no host selected"}"#,
        },
        FailRow {
            name: "the code of a module of std/ gives that code and its name",
            code: Some("RCL5006"),
            failed_when: None,
            dry_run: false,
            error: (Code::OPERATION_FAILED, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL5006","name":"OperationFailed","message":"no host selected"}"#,
        },
        FailRow {
            name: "a code of evaluation is allowed too",
            code: Some("RCL4005"),
            failed_when: None,
            dry_run: false,
            error: (Code::INVALID_ARGUMENT, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL4005","name":"InvalidArgument","message":"no host selected"}"#,
        },
        FailRow {
            name: "failedWhen does not judge fail with the code of an exit code",
            code: Some("RCL5101"),
            failed_when: Some(false),
            dry_run: false,
            error: (Code::UNACCEPTED_EXIT_CODE, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL5101","name":"UnacceptedExitCode","message":"no host selected"}"#,
        },
        FailRow {
            name: "a failedWhen that is true does not let fail be tried again",
            code: Some("RCL5101"),
            failed_when: Some(true),
            dry_run: false,
            error: (Code::UNACCEPTED_EXIT_CODE, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL5101","name":"UnacceptedExitCode","message":"no host selected"}"#,
        },
        FailRow {
            name: "a dry run fails too",
            code: None,
            failed_when: None,
            dry_run: true,
            error: (Code::EXPLICIT_FAILURE, 1),
            message: "no host selected",
            result: r#"status="failed" outcome="completed" changed=false attempts=1 error={"code":"RCL5001","name":"ExplicitFailure","message":"no host selected"}"#,
        },
        FailRow {
            name: "a code outside RCL4xxx and RCL5xxx is RCL4005 at the value",
            code: Some("RCL6101"),
            failed_when: None,
            dry_run: false,
            error: (Code::INVALID_ARGUMENT, 4),
            message: "code must name a code RCL4xxx or RCL5xxx of the language",
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
        },
        FailRow {
            name: "a code that the language does not have is RCL4005 at the value",
            code: Some("RCL5999"),
            failed_when: None,
            dry_run: false,
            error: (Code::INVALID_ARGUMENT, 4),
            message: "code must name a code RCL4xxx or RCL5xxx of the language",
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
        },
    ];
    for row in rows {
        let mut inv = Invocation::new(&FAIL, Pos(0))
            .arg("text", lit(1, Value::str("no host selected")))
            .unwrap()
            .policy(Policy::Attempts, lit(2, Value::int(3)));
        if let Some(code) = row.code {
            inv = inv.arg("code", lit(3, Value::str(code))).unwrap();
        }
        if let Some(condition) = row.failed_when {
            inv = inv.policy(Policy::FailedWhen, lit(2, Value::bool(condition)));
        }
        let clock = ManualClock::new(Timestamp::default());
        let mode: &dyn Mode = if row.dry_run { &Dry } else { &Run };
        let machine = Scripted::new("local", vec![]);
        let ran = perform(inv, &clock, mode, &machine);
        assert_eq!(ran.error, Some(row.error), "{}", row.name);
        assert_eq!(ran.message.as_deref(), Some(row.message), "{}", row.name);
        let fields = ["status", "outcome", "changed", "attempts", "error"];
        let got = summary(&ran.result, &fields);
        if row.result.contains("error=") {
            assert_eq!(got, row.result, "{}", row.name);
        } else {
            assert!(got.starts_with(row.result), "{}: {got}", row.name);
        }
    }
}

const PROCESS: [&str; 9] = [
    "status", "outcome", "changed", "attempts", "exitCode", "stdout", "stderr", "text", "ok",
];

struct ProbeRow {
    name: &'static str,
    script: Vec<ExecEntry>,
    policies: Vec<(Policy, Value)>,
    error: Option<Code>,
    result: &'static str,
}

#[test]
fn probe_accepts_every_exit_code_and_adds_ok() {
    let lookup = ["lookup", "app"];
    let rows = [
        ProbeRow {
            name: "an exit code of 0 gives ok: true",
            script: vec![ExecEntry::exit(&["id", "-u", "app"], 0, "501\n", "")],
            policies: vec![],
            error: None,
            result: r#"status="success" outcome="completed" changed=false attempts=1 exitCode=0 stdout="501\n" stderr="" text="501" ok=true"#,
        },
        ProbeRow {
            name: "another exit code succeeds with ok: false",
            script: vec![ExecEntry::exit(&lookup, 127, "", "no account")],
            policies: vec![],
            error: None,
            result: r#"status="success" outcome="completed" changed=false attempts=1 exitCode=127 stdout="" stderr="no account" text="" ok=false"#,
        },
        ProbeRow {
            name: "changedWhen cannot make a probe change something",
            script: vec![ExecEntry::exit(&lookup, 0, "", "")],
            policies: vec![(Policy::ChangedWhen, Value::bool(true))],
            error: None,
            result: r#"status="success" outcome="completed" changed=false attempts=1 exitCode=0 stdout="" stderr="" text="" ok=true"#,
        },
        ProbeRow {
            name: "failedWhen fails the step and ok stays",
            script: vec![ExecEntry::exit(&lookup, 1, "", "")],
            policies: vec![(Policy::FailedWhen, Value::bool(true))],
            error: Some(Code::CONDITION_FAILED),
            result: r#"status="failed" outcome="completed" changed=false attempts=1 exitCode=1 stdout="" stderr="" text="" ok=false"#,
        },
        ProbeRow {
            name: "a missing program fails without ok",
            script: vec![ExecEntry::failure(
                &lookup,
                Failure::new(Code::PROGRAM_NOT_FOUND, Progress::NotStarted, "not found"),
            )],
            policies: vec![],
            error: Some(Code::PROGRAM_NOT_FOUND),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
        },
        ProbeRow {
            name: "a process ended by a signal has no exit code and no ok",
            script: vec![ExecEntry {
                answer: Ok(rcl_rt::host::ExecResult {
                    exit: rcl_rt::host::Exit::Signal(11),
                    stdout: vec![],
                    stderr: vec![],
                    stopped: None,
                    alone: false,
                    fate: rcl_rt::host::Fate::Ended,
                }),
                ..ExecEntry::exit(&lookup, 0, "", "")
            }],
            policies: vec![],
            error: Some(Code::ENDED_BY_SIGNAL),
            result: r#"status="failed" outcome="completed" changed=false attempts=1 exitCode=null stdout="" stderr="" text="""#,
        },
        ProbeRow {
            name: "a deadline ends the probe without ok",
            script: vec![ExecEntry::exit(&lookup, 0, "", "").taking(i64::MAX)],
            policies: vec![(Policy::Timeout, Value::duration(MINUTE))],
            error: Some(Code::TIMEOUT),
            result: r#"status="failed" outcome="unknown" changed=false attempts=1 exitCode=null stdout="" stderr="" text="""#,
        },
        ProbeRow {
            name: "a probe is safe to repeat after an unknown outcome",
            script: vec![
                ExecEntry::failure(
                    &lookup,
                    Failure::new(Code::OPERATION_FAILED, Progress::Unknown, "lost"),
                ),
                ExecEntry::exit(&lookup, 0, "", ""),
            ],
            policies: vec![(Policy::Attempts, Value::int(2))],
            error: None,
            result: r#"status="success" outcome="completed" changed=false attempts=2 exitCode=0 stdout="" stderr="" text="" ok=true"#,
        },
    ];
    for row in rows {
        let cmd = row.script[0].cmd.clone();
        let mut inv = Invocation::new(&PROBE, Pos(0))
            .arg(
                "cmd",
                lit(1, Value::list(cmd.iter().map(|s| Value::str(s)).collect())),
            )
            .unwrap();
        for (policy, value) in row.policies {
            inv = inv.policy(policy, lit(2, value));
        }
        let clock = ManualClock::new(Timestamp::default());
        let machine = Scripted::new("local", row.script);
        let ran = perform(inv, &clock, &Run, &machine);
        assert_eq!(ran.error.map(|e| e.0), row.error, "{}", row.name);
        assert_eq!(summary(&ran.result, &PROCESS), row.result, "{}", row.name);
        assert!(machine.unused().is_empty(), "{}", row.name);
        // A probe is an `exec` in its events, as in the calls of a case.
        assert!(
            ran.events
                .iter()
                .all(|e| e.ends_with(" exec") || e.contains(" exec ")),
            "{}: {:?}",
            row.name,
            ran.events
        );
    }
}

#[test]
fn a_probe_skipped_by_creates_has_the_result_of_a_false_guard() {
    let inv = Invocation::new(&PROBE, Pos(0))
        .arg("cmd", lit(1, strs(&["test", "-d", "/"])))
        .unwrap()
        .arg("creates", lit(2, Value::str("/")))
        .unwrap();
    let clock = ManualClock::new(Timestamp::default());
    let ran = perform(inv, &clock, &Run, &Local::new());
    assert_eq!(ran.error, None);
    assert_eq!(
        summary(&ran.result, &PROCESS),
        r#"status="skipped" outcome="notStarted" changed=false attempts=0"#
    );
    assert_eq!(ran.events, ["finished exec"]);
}

struct ShRow {
    name: &'static str,
    shell: &'static str,
    script: &'static str,
    env: Value,
    error: Option<(Code, u32)>,
    result: &'static str,
}

/// An invocation of `sh` is performed as the `exec` of operations.md,
/// section 3.7, on the machine of the session. The plan holds that `exec`:
/// `[shell, "-e", "-c", script]`, with the variables of the script after
/// the entries of `env`.
#[test]
fn sh_is_performed_as_its_exec() {
    let env = |entries: &[(&str, &str)]| {
        Value::map(
            entries
                .iter()
                .map(|(k, v)| (Value::str(k), Value::str(v)))
                .collect(),
        )
        .unwrap()
    };
    // `env: {GREETING: "entry"}` and a script that inserts a value named
    // GREETING: the variable replaces the entry.
    let merged = func::collections::merge(&[
        env(&[("GREETING", "entry"), ("OTHER", "kept")]),
        env(&[("GREETING", "variable")]),
    ]);
    let rows = [
        ShRow {
            name: "the variables of the script follow the entries of env",
            shell: "sh",
            script: r#"echo "$GREETING $OTHER""#,
            env: merged,
            error: None,
            result: r#"status="success" outcome="completed" exitCode=0 stdout="variable kept\n" stderr="" text="variable kept""#,
        },
        ShRow {
            name: "-e ends the script at the first command that fails",
            shell: "sh",
            script: "echo before; false; echo after",
            env: Value::MISSING,
            error: Some((Code::UNACCEPTED_EXIT_CODE, 1)),
            result: r#"status="failed" outcome="completed" exitCode=1 stdout="before\n" stderr="" text="before""#,
        },
        ShRow {
            name: "a command that is not found inside the script gives 127",
            shell: "sh",
            script: "no-such-command-of-runcil",
            env: Value::MISSING,
            error: Some((Code::UNACCEPTED_EXIT_CODE, 1)),
            result: r#"status="failed" outcome="completed" exitCode=127"#,
        },
        ShRow {
            name: "a shell that is not found is RCL5102",
            shell: "no-such-shell-of-runcil",
            script: "true",
            env: Value::MISSING,
            error: Some((Code::PROGRAM_NOT_FOUND, 1)),
            result: r#"status="failed" outcome="notStarted""#,
        },
        ShRow {
            name: "an empty shell is RCL4005 at the value",
            shell: "",
            script: "true",
            env: Value::MISSING,
            error: Some((Code::INVALID_ARGUMENT, 2)),
            result: r#"status="failed" outcome="notStarted""#,
        },
    ];
    let fields = ["status", "outcome", "exitCode", "stdout", "stderr", "text"];
    for row in rows {
        let mut inv = Invocation::new(&EXEC, Pos(0))
            .arg("cmd", lit(1, strs(&[row.shell, "-e", "-c", row.script])))
            .unwrap();
        if !row.env.is_missing() {
            inv = inv.arg("env", lit(3, row.env)).unwrap();
        }
        let clock = ManualClock::new(Timestamp::default());
        let ran = perform(inv, &clock, &Run, &Local::new());
        assert_eq!(ran.error, row.error, "{}", row.name);
        let got = summary(&ran.result, &fields);
        if row.error.is_some_and(|e| e.0 == Code::UNACCEPTED_EXIT_CODE)
            && row.script.contains("no-such")
        {
            // The message of the shell on standard error is not ours.
            assert!(got.starts_with(row.result), "{}: {got}", row.name);
        } else {
            assert_eq!(got, row.result, "{}", row.name);
        }
    }
}

/// Every operation of the runtime has the facts of its contract.
#[test]
fn the_facts_of_the_operations() {
    let rows: [(&dyn Operation, &str, Option<i64>, bool); 3] = [
        (&SLEEP, "sleep", None, true),
        (&FAIL, "fail", Some(10 * MINUTE), false),
        (&PROBE, "exec", Some(10 * MINUTE), true),
    ];
    for (op, event, timeout, reconciliation) in rows {
        let info = op.info();
        assert_eq!(info.event_name(), event, "{}", info.name);
        assert_eq!(info.timeout, timeout, "{}", info.name);
        assert_eq!(info.reconciliation, reconciliation, "{}", info.name);
    }
}

/// `fail` takes any code `RCL4xxx` or `RCL5xxx` of diagnostics.yaml, and
/// its error has the name of the code there.
#[test]
fn every_code_of_evaluation_and_execution_has_its_name() {
    let path = rcl_spec::dir().join("spec/diagnostics.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines = text.lines();
    let mut checked = 0;
    while let Some(line) = lines.next() {
        let Some(number) = line
            .strip_prefix("RCL")
            .and_then(|rest| rest.strip_suffix(':'))
            .and_then(|n| n.parse::<u16>().ok())
        else {
            continue;
        };
        if !matches!(number / 1000, 4 | 5) {
            continue;
        }
        let name = lines
            .next()
            .and_then(|l| l.trim().strip_prefix("name: "))
            .unwrap_or_else(|| panic!("RCL{number} has no name on its next line"));
        assert_eq!(Code(number).name(), name, "RCL{number}");
        checked += 1;
    }
    assert!(
        checked > 30,
        "diagnostics.yaml has only {checked} such codes"
    );
}

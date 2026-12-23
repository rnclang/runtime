//! The operations `exec` and `message` in the engine, against a scripted
//! machine and against `local`. The step tables are built by hand.

use rcl_rt::clock::{ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Program, RESULT_SLOT, RunResult, Scenario, Sequence, Settings, Step, run,
};
use rcl_rt::event::{Event, Position, RunStatus, Sink};
use rcl_rt::host::local::Local;
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{
    ExecRequest, ExecResult, Exit, Failure, FileInfo, FileKind, Machine, Progress, Stream,
};
use rcl_rt::op::{EXEC, MESSAGE};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos, ops};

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

fn env(entries: &[(&str, &str)]) -> Value {
    Value::map(
        entries
            .iter()
            .map(|(k, v)| (Value::str(k), Value::str(v)))
            .collect(),
    )
    .unwrap()
}

/// The index of `stdout` in every result of `exec`: after the nine common
/// fields and `output`.
const STDOUT: usize = 10;

/// The index of `output` in every result.
const OUTPUT: usize = 9;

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
            seq: Sequence {
                slots: 1,
                steps: vec![Step::Invoke(inv)],
                handlers: Vec::new(),
                output: Some(Expr::new(Pos(0), |_, f| Ok(f.get(0, 0).clone()))),
                sessions: Vec::new(),
            },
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
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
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
        (
            "a path cannot be empty",
            exec(strs(&["true"]), vec![("creates", Value::str(""))], None),
            3,
        ),
        (
            "a path cannot contain U+0000",
            exec(strs(&["true"]), vec![("removes", Value::str("a\0b"))], None),
            3,
        ),
        (
            "a path must be a string",
            exec(strs(&["true"]), vec![("creates", Value::int(42))], None),
            3,
        ),
        (
            "stdin is not bytes",
            exec(strs(&["true"]), vec![("stdin", Value::int(42))], None),
            3,
        ),
        ("an empty cmd", exec(strs(&[]), vec![], None), 2),
        ("an empty program", exec(strs(&["", "x"]), vec![], None), 2),
        ("U+0000 in cmd", exec(strs(&["a\0b"]), vec![], None), 2),
        (
            "an empty workdir",
            exec(strs(&["true"]), vec![("workdir", Value::str(""))], None),
            3,
        ),
        (
            "a name of env with =",
            exec(strs(&["true"]), vec![("env", env(&[("A=B", "c")]))], None),
            3,
        ),
        (
            "an empty name of env",
            exec(strs(&["true"]), vec![("env", env(&[("", "c")]))], None),
            3,
        ),
        (
            "U+0000 in a name of env",
            exec(strs(&["true"]), vec![("env", env(&[("A\0B", "c")]))], None),
            3,
        ),
        (
            "U+0000 in a value of env",
            exec(strs(&["true"]), vec![("env", env(&[("A", "b\0c")]))], None),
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
fn env_and_workdir_reach_the_machine() {
    let program = exec(
        strs(&["deploy"]),
        vec![
            ("env", env(&[("LOG_LEVEL", "info"), ("APP_ENV", "prod")])),
            ("workdir", Value::str("/srv/app")),
        ],
        None,
    );
    let entry = ExecEntry {
        env: Some(vec![
            ("APP_ENV".to_owned(), "prod".to_owned()),
            ("LOG_LEVEL".to_owned(), "info".to_owned()),
        ]),
        workdir: Some("/srv/app".to_owned()),
        ..ExecEntry::exit(&["deploy"], 0, "", "")
    };
    let machine = Scripted::new("web", vec![entry]);
    let (result, events) = execute(&program, &machine);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert!(machine.unused().is_empty(), "{:?}", machine.calls());
    assert_eq!(
        events[0],
        r#"started exec on web cmd=["deploy"] env={"$map":{"APP_ENV":"prod","LOG_LEVEL":"info"}} workdir="/srv/app""#
    );
}

/// Every result of `exec` has one layout, so `stdout` has the same index in
/// the result of a step with an output and of one without.
#[test]
fn stdout_has_one_index_with_and_without_an_output() {
    let plain = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", lit(1, strs(&["one"])))
        .unwrap()
        .slot(0);
    let with_output = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", lit(1, strs(&["two"])))
        .unwrap()
        .output(lit(2, Value::int(7)))
        .slot(1);
    let program = Program {
        positions: (1..=4).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 2,
                steps: vec![Step::Invoke(plain), Step::Invoke(with_output)],
                handlers: Vec::new(),
                output: Some(Expr::new(Pos(0), |_, f| {
                    Ok(Value::list(vec![
                        ops::field(f.get(0, 0), STDOUT),
                        ops::field(f.get(0, 1), STDOUT),
                        ops::field(f.get(0, 0), OUTPUT),
                        ops::field(f.get(0, 1), OUTPUT),
                    ]))
                })),
                sessions: Vec::new(),
            },
        },
    };
    let machine = Scripted::new(
        "web",
        vec![
            ExecEntry::exit(&["one"], 0, "1\n", ""),
            ExecEntry::exit(&["two"], 0, "2\n", ""),
        ],
    );
    let (result, _) = execute(&program, &machine);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notation::write(&result.output.unwrap()),
        r#"["1\n","2\n",{"$missing":true},7]"#
    );
}

/// With `output: result`, the output is the result without an output, and
/// a later step reads `stdout` of it.
#[test]
fn an_output_that_is_its_own_result() {
    // exec "deploy" as r:
    //     output: result
    // message r.output.stdout
    let deploy = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", lit(1, strs(&["deploy"])))
        .unwrap()
        .output(Expr::new(Pos(2), |_, f| Ok(f.get(0, RESULT_SLOT).clone())))
        .slot(0);
    let message = Invocation::new(&MESSAGE, Pos(3))
        .arg(
            "text",
            Expr::new(Pos(3), |_, f| {
                Ok(ops::field(&ops::field(f.get(1, 0), OUTPUT), STDOUT))
            }),
        )
        .unwrap();
    let program = Program {
        positions: (1..=4).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 1,
                steps: vec![Step::Invoke(deploy), Step::Invoke(message)],
                handlers: Vec::new(),
                output: Some(Expr::new(Pos(0), |_, f| {
                    Ok(ops::field(f.get(0, 0), OUTPUT))
                })),
                sessions: Vec::new(),
            },
        },
    };
    let machine = Scripted::new("web", vec![ExecEntry::exit(&["deploy"], 0, "done", "")]);
    let (result, events) = execute(&program, &machine);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(events[2], r#"started message on - text="done""#);
    let output = result.output.unwrap();
    let record = output.as_record().unwrap();
    assert_eq!(record.field("output"), Some(&Value::MISSING));
    assert_eq!(record.field("stdout"), Some(&Value::str("done")));
}

#[derive(Default)]
struct Paths(std::sync::Mutex<Vec<String>>);

impl Machine for Paths {
    fn name(&self) -> &str {
        "paths"
    }

    fn stat(&self, path: &str) -> Result<Option<FileInfo>, Failure> {
        self.0.lock().unwrap().push(path.to_owned());
        match path {
            "missing" => Ok(None),
            "present" => Ok(Some(FileInfo {
                name: path.into(),
                path: path.into(),
                kind: FileKind::Link,
                size: 0,
                modified: 0,
                mode: 0o777,
            })),
            _ => Err(Failure::new(
                Code::PERMISSION_DENIED,
                Progress::Completed,
                "cannot examine the path",
            )),
        }
    }

    fn exec(
        &self,
        _: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.0.lock().unwrap().push("exec".into());
        Ok(ExecResult {
            exit: Exit::Code(0),
            stdout: vec![],
            stderr: vec![],
            stopped: None,
            alone: false,
        })
    }
}

#[test]
fn path_checks_precede_the_first_try_and_short_circuit_in_contract_order() {
    for (creates, removes, guard, calls) in [
        ("present", "error", true, vec!["present"]),
        ("missing", "missing", true, vec!["missing", "missing"]),
        (
            "missing",
            "present",
            true,
            vec!["missing", "present", "exec"],
        ),
        ("error", "error", false, vec![]),
    ] {
        let machine = Paths::default();
        let mut p = exec(
            strs(&["deploy"]),
            vec![
                ("removes", Value::str(removes)),
                ("creates", Value::str(creates)),
            ],
            Some(guard),
        );
        let Step::Invoke(inv) = &mut p.scenario.seq.steps[0] else {
            panic!()
        };
        inv.output = Some(lit(2, Value::str("published")));
        let (run, events) = execute(&p, &machine);
        assert_eq!(machine.0.into_inner().unwrap(), calls);
        let r = run.output.unwrap();
        if calls.contains(&"exec") {
            assert_eq!(field(&r, "output"), Value::str("published"));
            assert_eq!(field(&r, "attempts"), Value::int(1));
            assert_eq!(events.len(), 3);
        } else {
            assert_eq!(events, ["finished exec \"skipped\"", "end success"]);
            assert_eq!(
                summary(&r),
                r#"status="skipped" outcome="notStarted" changed=false attempts=0 exitCode={"$missing":true} stdout={"$missing":true} stderr={"$missing":true} text={"$missing":true}"#
            );
            assert!(field(&r, "output").is_missing());
        }
    }
}

#[test]
fn a_failed_path_check_has_no_try_or_start_event() {
    let machine = Paths::default();
    let p = exec(
        strs(&["deploy"]),
        vec![("removes", Value::str("error"))],
        None,
    );
    let (run, events) = execute(&p, &machine);
    let error = run.error.unwrap();
    assert_eq!(error.code, Code::PERMISSION_DENIED);
    assert_eq!(&*error.message, "cannot examine the path");
    assert_eq!(events, ["finished exec \"failed\"", "end failed"]);
    assert_eq!(machine.0.into_inner().unwrap(), ["error"]);
    let r = result_on(&p, &Paths::default());
    assert_eq!(field(&r, "outcome"), Value::str("notStarted"));
    assert_eq!(field(&r, "attempts"), Value::int(0));
    assert_eq!(field(&r, "changed"), Value::FALSE);
}

#[test]
fn local_path_checks_count_a_dangling_link_and_leave_the_workdir_alone() {
    let link = std::env::temp_dir().join(format!("rcl-dangling-{}", std::process::id()));
    let path = link.to_str().unwrap();
    let skip = exec(
        strs(&["not-a-program"]),
        vec![("creates", Value::str(path))],
        None,
    );
    let run = exec(strs(&["true"]), vec![("removes", Value::str(path))], None);
    std::os::unix::fs::symlink(link.with_extension("missing"), &link).unwrap();
    let info = Local.stat(path);
    let with_slash = Local.stat(&format!("{path}/"));
    let skipped = result_on(&skip, &Local);
    let executed = result_on(&run, &Local);
    std::fs::remove_file(&link).unwrap();
    assert_eq!(info.unwrap().unwrap().kind, FileKind::Link);
    assert_eq!(with_slash.unwrap().unwrap().kind, FileKind::Link);
    assert_eq!(field(&skipped, "status"), Value::str("skipped"));
    assert_eq!(field(&executed, "status"), Value::str("success"));
    assert_eq!(
        field(&result_on(&run, &Local), "status"),
        Value::str("skipped")
    );

    let p = exec(
        strs(&["not-a-program"]),
        vec![
            ("workdir", Value::str("/")),
            ("creates", Value::str("Cargo.toml")),
        ],
        None,
    );
    assert_eq!(
        field(&result_on(&p, &Local), "status"),
        Value::str("skipped")
    );
}

#[test]
fn stdin_reaches_the_machine_byte_for_byte() {
    for data in [b"".as_slice(), "café".as_bytes(), &[0, 0xff, 10]] {
        let input = Value::bytes(data.to_vec());
        let program = exec(strs(&["count"]), vec![("stdin", input)], None);
        let machine = Scripted::new("web", vec![ExecEntry::exit(&["count"], 0, "", "")]);
        let result = result_on(&program, &machine);
        assert_eq!(field(&result, "status"), Value::str("success"));
        assert_eq!(machine.calls()[0].stdin, data);
    }
}

#[test]
fn stdin_closes_after_the_bytes_even_when_the_child_does_not_read() {
    let empty = result_on(&exec(strs(&["cat"]), vec![], None), &Local);
    assert_eq!(field(&empty, "stdout"), Value::str(""));
    let program = |cmd, data| exec(strs(&[cmd]), vec![("stdin", Value::bytes(data))], None);
    let text = "café\0end".repeat(32_768);
    let echo = result_on(&program("cat", text.as_bytes().to_vec()), &Local);
    assert_eq!(field(&echo, "stdout").as_str(), Some(text.as_str()));
    let ignored = result_on(&program("true", vec![0xff; 1 << 20]), &Local);
    assert_eq!(field(&ignored, "status"), Value::str("success"));
    assert_eq!(field(&ignored, "stdout"), Value::str(""));
}

#[test]
fn closing_stdin_does_not_terminate_a_native_program() {
    // The Rust test harness ignores SIGPIPE at startup. A native program
    // calls the ABI directly. Reproduce its disposition in a child so it
    // cannot affect any other test in this process.
    const CHILD: &str = "RCL_TEST_NATIVE_STDIN";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "closing_stdin_does_not_terminate_a_native_program",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        return;
    }
    // SAFETY: SIG_DFL is the system handler. This isolated child runs
    // only this test and exits without restoring the previous handler.
    unsafe {
        assert_ne!(libc::signal(libc::SIGPIPE, libc::SIG_DFL), libc::SIG_ERR);
    }
    let p = exec(
        strs(&["true"]),
        vec![("stdin", Value::bytes(vec![0; 1 << 20]))],
        None,
    );
    assert_eq!(
        field(&result_on(&p, &Local), "status"),
        Value::str("success")
    );
    // SAFETY: setting SIG_DFL again returns the disposition after exec.
    let disposition = unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    assert_eq!(disposition, libc::SIG_DFL);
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
            "env and workdir",
            exec(
                strs(&["sh", "-c", "printf '%s in %s' \"$RCL_TEST_VAR\" \"$PWD\""]),
                vec![
                    ("env", env(&[("RCL_TEST_VAR", "a value")])),
                    ("workdir", Value::str("/")),
                ],
                None,
            ),
            r#"status="success" outcome="completed" changed=null attempts=1 exitCode=0 stdout="a value in /" stderr="" text="a value in /""#,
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
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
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
            seq: Sequence {
                slots: 0,
                steps: vec![Step::Invoke(inv)],
                handlers: Vec::new(),
                output: None,
                sessions: Vec::new(),
            },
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

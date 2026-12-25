//! The record of a run (tool.md, "The record of a run"): its lines, its
//! file, the removal of old records, and what happens if it cannot be
//! written. Set `UPDATE_GOLDEN=1` to write the golden file again after a
//! deliberate change.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::{at, lit, strs};
use rcl_rt::Code;
use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::tags::TagOptions;
use rcl_rt::engine::{
    Env, Expr, Invocation, Level, Module, Param, Policy, Program, RunInfo, Scenario, Sequence,
    Settings, Step,
};
use rcl_rt::event::json::Json;
use rcl_rt::event::record::{Recorded, Sources, Start};
use rcl_rt::event::{DryEnd, Event, Outcome, Position, RunError, RunStatus, Sink, StepInfo};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::message::Message;
use rcl_rt::op::{EXEC, MESSAGE};
use rcl_rt::value::{RecordType, StrRef, Value, parse_datetime};

/// A new directory for a test, which is removed at its end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("rcl-record-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Dir(path)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn moment(text: &str) -> Timestamp {
    let (secs, nanos) = parse_datetime(text).unwrap();
    Timestamp { secs, nanos }
}

fn info() -> RunInfo {
    RunInfo {
        started: moment("2026-12-22T09:14:03.218044Z"),
        id: "63602871-b334-45a5-8984-62b452e2f92a".to_owned(),
    }
}

const FILE: &str = "20261222T091403Z-63602871-b334-45a5-8984-62b452e2f92a.jsonl";

/// A digest in hexadecimal as bytes.
fn digest(hex: &str) -> [u8; 32] {
    std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}

fn sources() -> Sources {
    Sources {
        entry: "app.rcl".to_owned(),
        tool: "runcil 0.3.1".to_owned(),
        files: vec![(
            "app.rcl".to_owned(),
            digest("1ff419a7c424917975fa7661c652fe31f4310492aca877684a1719adeca5309b"),
        )],
    }
}

/// Starts a record in `dir`, passes it `events`, and gives what the sink
/// behind it received as JSON lines.
fn recorded(dir: &Path, days: u64, events: &dyn Fn(&mut dyn Sink)) -> String {
    let run = info();
    let release = Value::str("2.4.1");
    let mut json = Json::new(Vec::new());
    let mut warnings = Vec::new();
    let mut sink = Recorded::start(
        &mut json,
        dir,
        days,
        &Start {
            run: &run,
            sources: &sources(),
            args: &[("release", &release)],
            tags: &TagOptions::default(),
            labels: &Default::default(),
            user: "deploy",
            machine: "build01",
        },
        &mut warnings,
    );
    for message in &warnings {
        let time = run.started;
        sink.event(&Event::Warning { time, message });
    }
    events(&mut sink);
    String::from_utf8(json.into_inner()).unwrap()
}

/// The line of an operation that is a module has the place inside it where it
/// failed. The line of the group around it does not repeat it.
#[test]
fn a_failure_inside_an_operation_has_its_place() {
    let at = Position::new("site.rcl", 3, 1);
    let error = RunError {
        code: Code(5101),
        message: "exit code 1".into(),
        at: Some(at.clone()),
        frames: Vec::new(),
        inside: Some(Position::new("std/prelude/file-line.rcl", 24, 1)),
        process: None,
    };
    let value = Value::record(
        &ERROR,
        vec![Value::str("RCL5101"), Value::str("exit code 1")],
    );
    let result = Value::record(&RESULT, vec![Value::str("failed"), Value::NULL, value]);
    let time = moment("2026-12-22T10:02:41Z");
    let dir = Dir::new("inside");
    recorded(&dir.0, 90, &|sink| {
        for (composed, operation) in [(true, "file.line"), (false, "group")] {
            sink.event(&Event::Finished {
                time,
                step: StepInfo {
                    composed,
                    ..StepInfo::new(&at, operation, &[])
                },
                attempt: 1,
                result: &result,
                error: Some(&error),
                dry: DryEnd::default(),
            });
        }
        sink.event(&Event::End {
            time,
            status: RunStatus::Failed,
            duration: 0,
            error: Some(&error),
            left: None,
        });
    });
    let record = fs::read_to_string(dir.0.join(FILE)).unwrap();
    let errors: Vec<&str> = record
        .lines()
        .skip(1)
        .map(|l| &l[l.find(r#""error":"#).unwrap()..])
        .collect();
    let want = [
        r#""error":{"code":"RCL5101","message":"exit code 1","inside":"std/prelude/file-line.rcl:24:1"}}"#,
        r#""error":{"code":"RCL5101","message":"exit code 1"}}"#,
        r#""error":{"code":"RCL5101","message":"exit code 1","at":"site.rcl:3:1","inside":"std/prelude/file-line.rcl:24:1"},"steps":{"ok":0,"changed":0,"failed":2,"skipped":0}}"#,
    ];
    assert_eq!(errors, want);
}

fn end(sink: &mut dyn Sink) {
    sink.event(&Event::End {
        time: moment("2026-12-22T09:14:05.912390Z"),
        status: RunStatus::Success,
        duration: 0,
        error: None,
        left: None,
    });
}

static RESULT_FIELDS: [StrRef; 3] = [
    StrRef::new("status"),
    StrRef::new("changed"),
    StrRef::new("error"),
];
static RESULT: RecordType = RecordType::new("result", &RESULT_FIELDS);
static ERROR_FIELDS: [StrRef; 2] = [StrRef::new("code"), StrRef::new("message")];
static ERROR: RecordType = RecordType::new("error", &ERROR_FIELDS);

/// The example of tool.md, from the events of its run.
#[test]
fn the_record_of_the_example_of_the_specification() {
    let text = fs::read_to_string(rcl_spec::dir().join("spec/tool.md")).unwrap();
    let start = text.find(r#"{"record":"start""#).unwrap();
    let want = &text[start..start + text[start..].find("```").unwrap()];

    let file = Position::new("app.rcl", 6, 1);
    let exec = Position::new("app.rcl", 11, 1);
    let handler = Position::new("app.rcl", 3, 9);
    let step = |at, operation, title| StepInfo {
        title: Some(title),
        machine: Some("local"),
        ..StepInfo::new(at, operation, &[])
    };
    let finished = |sink: &mut dyn Sink, time, step, result: Value| {
        sink.event(&Event::Finished {
            time: moment(time),
            step,
            attempt: 1,
            result: &result,
            error: None,
            dry: DryEnd::default(),
        });
    };
    let dir = Dir::new("example");
    recorded(&dir.0, 90, &|sink| {
        finished(
            sink,
            "2026-12-22T09:14:03.402117Z",
            step(&file, "file", "Writing the configuration"),
            Value::record(
                &RESULT,
                vec![Value::str("success"), Value::TRUE, Value::MISSING],
            ),
        );
        let message = "app migrate ended with the exit code 1";
        let error = vec![Value::str("RCL5101"), Value::str(message)];
        finished(
            sink,
            "2026-12-22T09:14:05.911630Z",
            step(&exec, "exec", "Migrating the database"),
            Value::record(
                &RESULT,
                vec![
                    Value::str("failed"),
                    Value::NULL,
                    Value::record(&ERROR, error),
                ],
            ),
        );
        sink.event(&Event::Handler {
            time: moment("2026-12-22T09:14:05.911702Z"),
            at: &handler,
            path: &[],
            name: "restart",
            state: "pending",
            machine: "local",
        });
        sink.event(&Event::End {
            time: moment("2026-12-22T09:14:05.912390Z"),
            status: RunStatus::Failed,
            duration: 0,
            error: Some(&RunError {
                code: Code(5101),
                message: Message::from(message.to_owned()).shown(Level::Public),
                at: Some(exec.clone()),
                frames: Vec::new(),
                inside: None,
                process: None,
            }),
            left: None,
        });
    });
    assert_eq!(fs::read_to_string(dir.0.join(FILE)).unwrap(), want);
}

/// The lines of the second example of tool.md: a run over an inventory.
#[test]
fn the_outcome_of_a_host_has_a_line() {
    let text = fs::read_to_string(rcl_spec::dir().join("spec/tool.md")).unwrap();
    let start = text.find(r#"{"record":"host""#).unwrap();
    let want = &text[start..start + text[start..].find("```").unwrap()];

    let at = Position::new("<inventory>", 1, 1);
    let error = RunError {
        code: Code(5301),
        message: "db01 does not answer".into(),
        at: Some(Position::new("hosts.yaml", 2, 3)),
        frames: Vec::new(),
        inside: None,
        process: None,
    };
    let dir = Dir::new("hosts");
    recorded(&dir.0, 90, &|sink| {
        // A step of the wrapper has no line and is not counted.
        sink.event(&Event::Finished {
            time: moment("2026-12-22T10:02:41Z"),
            step: StepInfo {
                wrapper: true,
                ..StepInfo::new(&at, "group", &[])
            },
            attempt: 1,
            result: &Value::record(
                &RESULT,
                vec![Value::str("failed"), Value::NULL, Value::MISSING],
            ),
            error: Some(&error),
            dry: DryEnd::default(),
        });
        let mut host = |time, name, outcome, error| {
            sink.event(&Event::Host {
                time: moment(time),
                name,
                outcome,
                error,
            });
        };
        let time = "2026-12-22T10:02:41.530117Z";
        host(time, "db01", Outcome::NotReached, Some(&error));
        let time = "2026-12-22T10:02:57.004311Z";
        host(time, "web01", Outcome::Changed, None);
    });
    let record = fs::read_to_string(dir.0.join(FILE)).unwrap();
    let (_, hosts) = record.split_once('\n').expect("the line of the start");
    assert_eq!(hosts, want);
}

/// The record holds the exit status of the program, which is 1 if its
/// output cannot be written, although the run succeeded.
#[test]
fn an_output_that_is_lost_is_in_the_exit_status() {
    for (lost, exit) in [(false, 0), (true, 1)] {
        let dir = Dir::new(if lost { "lost" } else { "kept" });
        recorded(&dir.0, 90, &|sink| {
            let time = moment("2026-12-22T10:02:41Z");
            if lost {
                let message = &"the output cannot be written".into();
                sink.event(&Event::Unwritten { time, message });
            }
            sink.event(&Event::End {
                time,
                status: RunStatus::Success,
                duration: 0,
                error: None,
                left: None,
            });
        });
        let record = fs::read_to_string(dir.0.join(FILE)).unwrap();
        let end = record.lines().last().unwrap();
        let want = format!(r#""status":"success","exitStatus":{exit},"#);
        assert!(end.contains(&want), "{end}");
    }
}

/// A run that asks for a restart of the machine of the program has an exit
/// status of its own (tool.md, section "Exit status").
#[test]
fn a_request_for_a_restart_is_in_the_exit_status() {
    for (code, exit) in [(Code::RESTART_NEEDED, 6), (Code::OPERATION_FAILED, 1)] {
        let dir = Dir::new(&format!("exit-{exit}"));
        recorded(&dir.0, 90, &|sink| {
            let error = RunError {
                code,
                message: "a message".into(),
                at: Some(Position::new("main.rcl", 1, 1)),
                frames: Vec::new(),
                inside: None,
                process: None,
            };
            sink.event(&Event::End {
                time: moment("2026-12-22T10:02:41Z"),
                status: RunStatus::Failed,
                duration: 0,
                error: Some(&error),
                left: None,
            });
        });
        let record = fs::read_to_string(dir.0.join(FILE)).unwrap();
        let end = record.lines().last().unwrap();
        let want = format!(r#""status":"failed","exitStatus":{exit},"#);
        assert!(end.contains(&want), "{end}");
    }
}

fn golden(name: &str, got: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, got).unwrap();
        return;
    }
    let want = fs::read_to_string(&path).unwrap();
    assert_eq!(got, want, "{}", path.display());
}

fn exec(line: u32, cmd: &[&str]) -> Invocation {
    Invocation::new(&EXEC, at(line))
        .arg("cmd", lit(at(line), strs(cmd)))
        .unwrap()
}

/// Steps that change something, one that changes nothing, a skipped one,
/// the iterations of a repeated step, a failure that the run lets pass, a
/// secret, and a module whose last step fails after a notified handler.
fn deploy() -> (Program, Scripted) {
    let ok = |line| lit(at(line), Value::FALSE);
    let restart = Arc::new(Sequence::new(0, vec![Step::Invoke(exec(2, &["restart"]))]));
    let secret = exec(9, &["login"])
        .arg(
            "env",
            lit(
                at(9),
                Value::map(vec![(Value::str("TOKEN"), Value::str("s3cr3t"))]).unwrap(),
            )
            .level(Level::Sensitive),
        )
        .unwrap();
    let every = Invocation::new(&EXEC, at(7))
        .arg(
            "cmd",
            Expr::new(at(7), |_, f| {
                let name = f.get(0, 1).as_str().unwrap_or_default().to_owned();
                Ok(strs(&["add", &name]))
            }),
        )
        .unwrap()
        .each(lit(at(7), strs(&["a", "b"])));
    let module = Arc::new(Module {
        name: "migrate".to_owned(),
        file: "lib/migrate.rcl".to_owned(),
        params: vec![Param::new("name", 0)],
        seq: Arc::new(Sequence::new(
            1,
            vec![Step::Invoke(exec(20, &["migrate", "app"]))],
        )),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    });
    let steps = vec![
        Invocation::new(&MESSAGE, at(3))
            .arg("text", lit(at(3), Value::str("Hello")))
            .unwrap(),
        exec(4, &["install"])
            .title(lit(at(4), Value::str("Install the app")))
            .policy(Policy::ChangedWhen, lit(at(4), Value::TRUE))
            .notify(0, 0),
        exec(5, &["look"]).policy(Policy::ChangedWhen, ok(5)),
        exec(6, &["never"]).guard(ok(6)),
        every,
        exec(8, &["broken"]).policy(Policy::AllowFail, lit(at(8), Value::TRUE)),
        secret,
        Invocation::module(module, at(10))
            .arg("name", lit(at(10), Value::str("app")))
            .unwrap(),
    ];
    let program = Program {
        positions: (1..=20)
            .map(|l| {
                let file = if l == 20 {
                    "lib/migrate.rcl"
                } else {
                    "app.rcl"
                };
                Position::new(file, l, 1)
            })
            .collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, steps.into_iter().map(Step::Invoke).collect()).handler(
                "restart",
                at(1),
                restart,
            ),
        },
    };
    let done = |cmd: &[&str]| ExecEntry::exit(cmd, 0, "s3cr3t\n", "").taking(250_000_000);
    let machine = Scripted::new(
        "local",
        vec![
            done(&["install"]),
            done(&["look"]),
            done(&["add", "a"]),
            done(&["add", "b"]),
            ExecEntry::exit(&["broken"], 3, "", "it broke\n"),
            done(&["login"]),
            ExecEntry::exit(&["migrate", "app"], 1, "", "no database\n"),
        ],
    );
    (program, machine)
}

#[test]
fn a_run_writes_its_record() {
    let (program, machine) = deploy();
    let dir = Dir::new("golden");
    let nested = dir.0.join("state/history");
    let events = recorded(&nested, 90, &|sink| {
        let clock = ManualClock::new(info().started);
        let mut env = Env {
            clock: &clock,
            sink,
            mode: &Run,
            target: &machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: info(),
        };
        rcl_rt::engine::run(&program, &mut env, vec![]);
    });
    assert!(
        machine.unused().is_empty(),
        "a scripted process did not run"
    );
    assert!(!events.contains("warning"), "{events}");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let file = nested.join(FILE);
    let modes = [&dir.0, &dir.0.join("state"), &nested, &file].map(|p| mode(p));
    assert_eq!(modes, [0o700, 0o700, 0o700, 0o600]);
    let text = fs::read_to_string(&file).unwrap();
    assert!(!text.contains("s3cr3t"), "{text}");
    golden("record.jsonl", &text);
}

/// The messages of the warnings in the events, and whether `end` is last.
fn warnings(events: &str) -> (Vec<&str>, bool) {
    let messages = events
        .lines()
        .filter(|l| l.contains(r#""event":"warning""#))
        .collect();
    let last = events
        .lines()
        .last()
        .is_some_and(|l| l.contains(r#""event":"end""#));
    (messages, last)
}

#[test]
fn a_directory_that_cannot_be_written_is_one_warning() {
    let dir = Dir::new("unwritable");
    fs::create_dir_all(&dir.0).unwrap();
    let file = dir.0.join("file");
    fs::write(&file, "").unwrap();
    let below = file.join("history");
    for (name, path) in [("a file", &file), ("below a file", &below)] {
        let events = recorded(path, 90, &end);
        let (warnings, last) = warnings(&events);
        assert_eq!(warnings.len(), 1, "{name}: {events}");
        assert!(
            warnings[0].contains(file.to_str().unwrap()),
            "{name}: {events}"
        );
        assert!(last, "{name}: {events}");
    }
}

/// The names of the records of other runs, and of files that are none.
const OLD: &str = "20260923T091404Z-old.jsonl";
const KEPT: [&str; 4] = [
    "20260923T091406Z-young.jsonl",
    "20260923T091404Z-UPPER.jsonl",
    "20260923T091404Z.jsonl",
    "notes.txt",
];

#[test]
fn old_records_are_removed_at_the_end() {
    // The run ends at 09:14:05 on 2026-12-22, 90 days after OLD plus one
    // second.
    let rows = [
        ("90 days", 90, false),
        ("all", 0, true),
        ("91 days", 91, true),
    ];
    for (name, days, stays) in rows {
        let dir = Dir::new("old");
        fs::create_dir_all(dir.0.join("20250101T000000Z-directory.jsonl")).unwrap();
        for file in KEPT.iter().chain([&OLD]) {
            fs::write(dir.0.join(file), "").unwrap();
        }
        let events = recorded(&dir.0, days, &end);
        assert_eq!(warnings(&events), (vec![], true), "{name}");
        let mut want: Vec<&str> = KEPT.to_vec();
        want.extend(["20250101T000000Z-directory.jsonl", FILE]);
        if stays {
            want.push(OLD);
        }
        want.sort_unstable();
        assert_eq!(dir.names(), want, "{name}");
    }
}

#[test]
fn an_old_record_that_cannot_be_removed_is_one_warning_before_the_end() {
    // SAFETY: geteuid has no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        // Root removes a file from every directory.
        return;
    }
    let dir = Dir::new("locked");
    fs::create_dir_all(&dir.0).unwrap();
    for file in [OLD, "20260923T091403Z-older.jsonl"] {
        fs::write(dir.0.join(file), "").unwrap();
    }
    let events = recorded(&dir.0, 90, &|sink| {
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o500)).unwrap();
        end(sink);
    });
    let (warnings, last) = warnings(&events);
    assert_eq!(warnings.len(), 1, "{events}");
    assert!(warnings[0].contains("(and 1 more)"), "{events}");
    assert!(last, "{events}");
    let text = fs::read_to_string(dir.0.join(FILE)).unwrap();
    assert!(text.contains(r#"{"record":"end""#), "{text}");
}

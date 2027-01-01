//! The scripted host of the conformance protocol (the module `world`),
//! against a harness on a thread at the other end of two pipes. Each test
//! builds a program as the engine tests do, gives the harness the script of
//! a case (conformance/README.md, "Built programs"), and compares the
//! requests that the program wrote.

#![cfg(feature = "world")]

mod common;

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::thread::JoinHandle;

use common::{Recorder, SECOND, at, lit, program, seq, strs, var};
use rcl_rt::Code;
use rcl_rt::cli::{Parameter, secrets};
use rcl_rt::clock::{Cancellation, Clock, Watch};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{
    Binding, Module, Operation, Sensitive, Sequence, SessionAddr, SessionKind, SessionRow,
    Settings, Step,
};
use rcl_rt::engine::{
    ELEMENT_SLOT, Env, Expr, Invocation, Level, Policy, Program, RunInfo, RunResult,
};
use rcl_rt::event::json::Json as JsonSink;
use rcl_rt::event::{Event, RunStatus, Sink};
use rcl_rt::host::Progress;
use rcl_rt::op::{
    EXEC, FILE, FS_BYTES, FS_READ, FS_STREAM, HTTP_CHECK, HTTP_GET, HTTP_POST, HTTP_PUT,
    NET_DOWNLOAD, NET_UPLOAD, PROMPT_SECRET, RANDOM_STRING, REBOOT,
};
use rcl_rt::session::ssh::SSH;
use rcl_rt::session::sudo::SUDO;
use rcl_rt::session::{
    Below, Means, Opened, Profile, SessionInfo, SessionType, Setting, SettingType,
    Settings as Bound,
};
use rcl_rt::value::json::{self, Json};
use rcl_rt::value::{Type, Value, notation};
use rcl_rt::world::World;

/// An entry of `world`: the machine and the operation of a call, the
/// arguments that it must have as a JSON object, and the answer of the
/// harness.
struct Entry {
    machine: &'static str,
    operation: &'static str,
    args: &'static str,
    answer: &'static str,
}

/// An entry for `local`.
fn entry(operation: &'static str, args: &'static str, answer: &'static str) -> Entry {
    Entry {
        machine: "local",
        operation,
        args,
        answer,
    }
}

impl Entry {
    /// The entry for another machine.
    fn on(mut self, machine: &'static str) -> Entry {
        self.machine = machine;
        self
    }
}

/// The script of a case.
#[derive(Default)]
struct Case {
    world: Vec<Entry>,
    /// `cancelAt`, in nanoseconds.
    cancel_at: Option<i64>,
    /// `secrets`: the name and the value in the notation.
    secrets: Vec<(&'static str, &'static str)>,
    /// `terminal`.
    terminal: Option<Vec<&'static str>>,
    /// The answers to the requests `open`, in their order.
    opens: Vec<&'static str>,
    /// The answers to the reads of a boot id, in their order.
    boots: Vec<&'static str>,
    /// The number of the request that the harness answers with a line that
    /// is not JSON, and then stops.
    garbage_at: Option<usize>,
}

/// What the harness saw.
#[derive(Debug, Default)]
struct Transcript {
    requests: Vec<String>,
    /// The entries of `world` that no call used.
    unused: usize,
    /// Why the harness stopped early.
    error: Option<String>,
}

/// Starts the harness of `case` on a thread and gives the world of the
/// program, which owns the other ends of the pipes.
fn start(case: Case) -> (World, JoinHandle<Transcript>) {
    let (requests_r, requests_w) = std::io::pipe().unwrap();
    let (answers_r, answers_w) = std::io::pipe().unwrap();
    let world = World::new(
        File::from(OwnedFd::from(answers_r)),
        File::from(OwnedFd::from(requests_w)),
    );
    let harness = std::thread::spawn(move || serve(case, BufReader::new(requests_r), answers_w));
    (world, harness)
}

fn member<'j>(members: &'j [(String, Json)], key: &str) -> Option<&'j Json> {
    members.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn text<'j>(members: &'j [(String, Json)], key: &str) -> &'j str {
    match member(members, key) {
        Some(Json::String(s)) => s,
        _ => "",
    }
}

/// Whether the arguments of a call have every argument of an entry.
fn fits(entry: &Entry, request: &[(String, Json)]) -> bool {
    let Ok(Json::Object(want)) = json::parse(entry.args) else {
        panic!("the arguments of an entry are no object: {}", entry.args);
    };
    let Some(Json::Object(got)) = member(request, "args") else {
        return false;
    };
    text(request, "machine") == entry.machine
        && text(request, "operation") == entry.operation
        && want.iter().all(|(k, v)| member(got, k) == Some(v))
}

/// Answers the requests of the program until it closes its end.
fn serve(case: Case, mut requests: impl BufRead, mut answers: impl Write) -> Transcript {
    let mut t = Transcript::default();
    let mut used = vec![false; case.world.len()];
    let mut clock = 0;
    let mut canceled = false;
    let mut lines = case.terminal.map(Vec::into_iter);
    let mut opens = case.opens.into_iter();
    let mut boots = case.boots.into_iter();
    loop {
        let mut line = String::new();
        if requests.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let line = line.trim_end().to_owned();
        t.requests.push(line.clone());
        if case.garbage_at == Some(t.requests.len() - 1) {
            let _ = writeln!(answers, "not an answer");
            break;
        }
        let Ok(Json::Object(request)) = json::parse(&line) else {
            t.error = Some(format!("not a JSON object: {line}"));
            break;
        };
        let answer = match text(&request, "request") {
            "call" if text(&request, "operation") == "bootId" => {
                match (boots.next(), member(&request, "args")) {
                    (Some(answer), None) => answer.to_owned(),
                    _ => {
                        t.error = Some(format!("not a read of the boot id of the case: {line}"));
                        break;
                    }
                }
            }
            "call" => {
                let found =
                    (0..case.world.len()).find(|&i| !used[i] && fits(&case.world[i], &request));
                let Some(i) = found else {
                    t.error = Some(format!("no entry of world answers {line}"));
                    break;
                };
                used[i] = true;
                case.world[i].answer.to_owned()
            }
            "sleep" => {
                let duration = member(&request, "duration")
                    .and_then(|d| notation::from_json(d, &Type::Duration).ok())
                    .and_then(|d| d.as_duration())
                    .filter(|d| *d > 0);
                let Some(duration) = duration else {
                    t.error = Some(format!("a sleep without a duration above 0s: {line}"));
                    break;
                };
                clock += duration;
                let mut tail = "";
                if let Some(cancel) = case.cancel_at
                    && !canceled
                    && clock >= cancel
                {
                    clock = cancel;
                    canceled = true;
                    tail = ",\"canceled\":true";
                }
                format!(
                    "{{\"clock\":{}{tail}}}",
                    notation::write(&Value::duration(clock))
                )
            }
            "secret" => {
                let name = text(&request, "name");
                match case.secrets.iter().find(|(n, _)| *n == name) {
                    Some((_, value)) => format!("{{\"value\":{value}}}"),
                    None => "{\"value\":{\"$missing\":true}}".to_owned(),
                }
            }
            "terminal" => match &mut lines {
                None => "{\"none\":true}".to_owned(),
                Some(lines) => match lines.next() {
                    Some(l) => format!("{{\"line\":{}}}", notation::write(&Value::str(l))),
                    None => {
                        t.error = Some("a terminal request after the last line".to_owned());
                        break;
                    }
                },
            },
            "open" => match opens.next() {
                Some(answer) => answer.to_owned(),
                None => {
                    t.error = Some(format!("no machine fits {line}"));
                    break;
                }
            },
            "close" => "{}".to_owned(),
            _ => {
                t.error = Some(format!("an unknown request: {line}"));
                break;
            }
        };
        writeln!(answers, "{answer}").unwrap();
        answers.flush().unwrap();
    }
    t.unused = used.iter().filter(|u| !**u).count();
    t
}

/// Runs `p` on the machine `local` of the world, with its clock and its
/// terminal.
fn run_on(p: &Program, world: &World) -> RunResult {
    run_as(p, world, &Run)
}

/// Runs `p` as [`run_on`] in the mode `mode`.
fn run_as(p: &Program, world: &World, mode: &dyn Mode) -> RunResult {
    run_into(p, world, mode, &mut Recorder::default())
}

/// Runs `p` as [`run_as`] and gives its events to `sink`.
fn run_into(p: &Program, world: &World, mode: &dyn Mode, sink: &mut dyn Sink) -> RunResult {
    let local = world.machine("local");
    let terminal = world.terminal();
    let mut env = Env {
        clock: world.clock(),
        sink,
        mode,
        target: &local,
        provider: world,
        settings: Settings::default(),
        terminal: &terminal,
        run: RunInfo::default(),
    };
    rcl_rt::engine::run(p, &mut env, vec![None; p.scenario.params.len()])
}

/// Runs `p` against the harness of `case`. Gives the result of the run,
/// the time on the clock of the case at its end, and what the harness saw.
fn run(p: &Program, case: Case) -> (RunResult, i64, Transcript) {
    let (world, harness) = start(case);
    let result = run_on(p, &world);
    let elapsed = world.clock().elapsed();
    drop(world);
    (result, elapsed, harness.join().unwrap())
}

/// The code of the error of a failed run.
fn error_code(result: &RunResult) -> Option<Code> {
    result.error.as_ref().map(|e| e.code)
}

fn exec(line: u32, cmd: &[&str]) -> Invocation {
    Invocation::new(&EXEC, at(line))
        .arg("cmd", lit(at(line), strs(cmd)))
        .unwrap()
}

fn call(operation: &str, args: &str) -> String {
    format!(
        "{{\"request\":\"call\",\"machine\":\"local\",\"operation\":\"{operation}\",\"args\":{args}}}"
    )
}

fn sleep(secs: i64) -> String {
    format!("{{\"request\":\"sleep\",\"duration\":{{\"$duration\":\"{secs}s\"}}}}")
}

/// The calls of the machine go to the operations of the protocol:
/// `fs.read` and `fs.bytes` by their operation, the checks of `creates`
/// as `fs.stat`, `random.string` with `path`, and a process that a signal
/// ended, with what it printed.
#[test]
fn calls_map_to_the_operations_of_the_protocol() {
    // 1 fs.read "/etc/app.conf" as conf
    // 2 fs.bytes "/etc/key.bin" as key, limit: 4
    // 3 exec "touch /var/done" as touched, creates: "/var/done"
    // 4 exec "true" as kept, creates: "/etc/app.conf"
    // 5 random.string 8 as pw, path: "/etc/pw"
    // 6 exec "kill-me" as killed, allowFail: true
    // output [conf.output, key.output, touched.exitCode, kept.skipped,
    //         pw.output, pw.changed, killed.error.code, killed.stdout]
    let steps = vec![
        Invocation::new(&FS_READ, at(1))
            .arg("path", lit(at(1), Value::str("/etc/app.conf")))
            .unwrap()
            .slot(0),
        Invocation::new(&FS_BYTES, at(2))
            .arg("path", lit(at(2), Value::str("/etc/key.bin")))
            .unwrap()
            .arg("limit", lit(at(2), Value::int(4)))
            .unwrap()
            .slot(1),
        exec(3, &["touch", "/var/done"])
            .arg("creates", lit(at(3), Value::str("/var/done")))
            .unwrap()
            .slot(2),
        exec(4, &["true"])
            .arg("creates", lit(at(4), Value::str("/etc/app.conf")))
            .unwrap()
            .slot(3),
        Invocation::new(&RANDOM_STRING, at(5))
            .arg("length", lit(at(5), Value::int(8)))
            .unwrap()
            .arg("path", lit(at(5), Value::str("/etc/pw")))
            .unwrap()
            .slot(4),
        exec(6, &["kill-me"])
            .policy(Policy::AllowFail, lit(at(6), Value::TRUE))
            .slot(5),
    ];
    let get = |slot: usize, name: &'static str| {
        move |f: &rcl_rt::engine::Frame<'_>| {
            f.get(0, slot)
                .as_record()
                .and_then(|r| r.field(name).cloned())
                .unwrap_or(Value::MISSING)
        }
    };
    let fields = [
        get(0, "output"),
        get(1, "output"),
        get(2, "exitCode"),
        get(3, "skipped"),
        get(4, "output"),
        get(4, "changed"),
        get(5, "error"),
        get(5, "stdout"),
    ];
    let output = Expr::new(at(7), move |_, f| {
        let mut items: Vec<Value> = fields.iter().map(|g| g(f)).collect();
        items[6] = items[6]
            .as_record()
            .and_then(|r| r.field("code").cloned())
            .unwrap_or(Value::MISSING);
        Ok(Value::list(items))
    });
    let p = program(seq(6, steps).output(output));
    let case = Case {
        world: vec![
            entry(
                "fs.read",
                r#"{"path":"/etc/app.conf"}"#,
                r#"{"result":{"output":"port = 80\n"}}"#,
            ),
            entry(
                "fs.bytes",
                r#"{"path":"/etc/key.bin","limit":4}"#,
                r#"{"result":{"output":{"$bytes":"AP8Q"}}}"#,
            ),
            entry(
                "fs.stat",
                r#"{"path":"/var/done"}"#,
                r#"{"result":{"output":null}}"#,
            ),
            entry(
                "exec",
                r#"{"cmd":["touch","/var/done"]}"#,
                r#"{"result":{"exitCode":0,"stdout":"","stderr":""}}"#,
            ),
            entry(
                "fs.stat",
                r#"{"path":"/etc/app.conf"}"#,
                r#"{"result":{"output":{"name":"app.conf","path":"/etc/app.conf","kind":"file","size":10,"modified":{"$datetime":"2026-01-01T00:00:00Z"},"permissions":420}}}"#,
            ),
            entry(
                "random.string",
                r#"{"length":8,"path":"/etc/pw"}"#,
                r#"{"result":{"output":"new-value","changed":true}}"#,
            ),
            entry(
                "exec",
                r#"{"cmd":["kill-me"]}"#,
                r#"{"result":{"exitCode":null,"stdout":"partial","stderr":""},"failure":{"code":"RCL5104"}}"#,
            ),
        ],
        ..Case::default()
    };
    let (result, _, t) = run(&p, case);
    assert_eq!(t.error, None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notation::write(result.output.as_ref().unwrap()),
        r#"["port = 80\n",{"$bytes":"AP8Q"},0,true,"new-value",true,"RCL5104","partial"]"#
    );
    assert_eq!(
        t.requests,
        [
            call("fs.read", r#"{"path":"/etc/app.conf"}"#),
            call("fs.bytes", r#"{"path":"/etc/key.bin","limit":4}"#),
            call("fs.stat", r#"{"path":"/var/done"}"#),
            call(
                "exec",
                r#"{"cmd":["touch","/var/done"],"creates":"/var/done"}"#
            ),
            call("fs.stat", r#"{"path":"/etc/app.conf"}"#),
            call("random.string", r#"{"length":8,"path":"/etc/pw"}"#),
            call("exec", r#"{"cmd":["kill-me"]}"#),
        ]
    );
    assert_eq!(t.unused, 0);
}

/// A network operation is one call with its own name: the script stands for
/// the machine and the server, and the operation judges what it answers
/// (conformance/README.md). The rows follow conformance/run/network.yaml.
#[test]
fn network_operations_are_calls_with_their_own_names() {
    /// What a row runs: the operation, its arguments, whether the run is a
    /// dry run, the answers of the harness, the arguments that each call
    /// has, the fields of the result, and their values.
    struct Row {
        op: &'static dyn Operation,
        args: &'static [(&'static str, &'static str)],
        dry_run: bool,
        answers: &'static [&'static str],
        sent: &'static str,
        fields: &'static [&'static str],
        want: &'static str,
    }
    let row = |op, args, answers, sent, fields, want| Row {
        op,
        args,
        dry_run: false,
        answers,
        sent,
        fields,
        want,
    };
    const URL: (&str, &str) = ("url", "\"https://h/x\"");
    const DIGEST: &str = "\"E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855\"";
    const ANSWER: &str =
        r#"{"result":{"statusCode":200,"headers":{"$map":{"kind":"k"}},"body":"text"}}"#;
    let rows = [
        // The defaults of the arguments reach the machine.
        row(
            &HTTP_GET,
            &[URL],
            &[ANSWER],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"redirects":10,"maxBody":1048576}"#,
            &["statusCode", "headers", "body", "changed"],
            r#"[200,{"$map":{"kind":"k"}},"text",false]"#,
        ),
        // The harness gives a login as it is; only the events hide it.
        row(
            &HTTP_POST,
            &[
                URL,
                ("headers", r#"{"$map":{"A":"b"}}"#),
                ("body", r#"{"$bytes":"AP8Q"}"#),
                ("user", "\"me\""),
                ("password", "\"pass\""),
                ("ca", "\"pem\""),
                ("connectTimeout", r#"{"$duration":"5s"}"#),
                ("maxBody", "4"),
            ],
            &[ANSWER],
            r#"{"url":"https://h/x","headers":{"$map":{"A":"b"}},"user":"me","password":"pass","ca":"pem","connectTimeout":{"$duration":"5s"},"redirects":0,"body":{"$bytes":"AP8Q"},"maxBody":4}"#,
            &["outcome", "changed", "body"],
            r#"["completed",null,"text"]"#,
        ),
        // The operation judges the status and the size of the body.
        row(
            &HTTP_GET,
            &[URL, ("maxBody", "3")],
            &[ANSWER; 3],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"redirects":10,"maxBody":3}"#,
            &["outcome", "error", "attempts", "statusCode", "body"],
            r#"["completed","RCL5008",3,200,{"$missing":true}]"#,
        ),
        row(
            &HTTP_CHECK,
            &[URL, ("expect", "204")],
            &[r#"{"result":{"statusCode":200}}"#; 3],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"redirects":0}"#,
            &["outcome", "error", "attempts", "statusCode"],
            r#"["completed","RCL5503",3,200]"#,
        ),
        // The code of a failure decides about another try.
        row(
            &HTTP_POST,
            &[URL],
            &[
                r#"{"failure":{"code":"RCL5501"}}"#,
                r#"{"failure":{"code":"RCL5505"}}"#,
            ],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"redirects":0,"maxBody":1048576}"#,
            &["outcome", "error", "attempts", "changed"],
            r#"["unknown","RCL5505",2,null]"#,
        ),
        row(
            &HTTP_PUT,
            &[URL],
            &[r#"{"failure":{"code":"RCL5502"}}"#],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"redirects":0,"maxBody":1048576}"#,
            &["outcome", "error", "attempts", "changed"],
            r#"["notStarted","RCL5502",1,false]"#,
        ),
        // A download that broke off left the old file.
        row(
            &NET_DOWNLOAD,
            &[URL, ("to", "\"/f\"")],
            &[r#"{"failure":{"code":"RCL5505"}}"#; 3],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"to":"/f","sha256":"","mode":null,"redirects":10}"#,
            &["outcome", "error", "attempts", "changed"],
            r#"["completed","RCL5505",3,false]"#,
        ),
        row(
            &NET_DOWNLOAD,
            &[
                URL,
                ("to", "\"/f\""),
                ("sha256", DIGEST),
                ("mode", "416"),
                ("redirects", "1"),
            ],
            &[r#"{"result":{"changed":true}}"#],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"to":"/f","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","mode":416,"redirects":1}"#,
            &["outcome", "changed"],
            r#"["completed",true]"#,
        ),
        row(
            &NET_DOWNLOAD,
            &[URL, ("to", "\"/f\""), ("sha256", DIGEST)],
            &[r#"{"failure":{"code":"RCL5506"}}"#],
            r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"to":"/f","sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","mode":null,"redirects":10}"#,
            &["outcome", "error", "attempts", "changed"],
            r#"["completed","RCL5506",1,false]"#,
        ),
        row(
            &NET_UPLOAD,
            &[
                ("path", "\"/f\""),
                ("to", "\"https://h/in/\""),
                ("method", "\"POST\""),
            ],
            &[r#"{"result":{"statusCode":201}}"#],
            r#"{"to":"https://h/in/","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"path":"/f","method":"POST"}"#,
            &["outcome", "changed", "statusCode"],
            r#"["completed",null,201]"#,
        ),
        // The file could not be sent, so no request started.
        row(
            &NET_UPLOAD,
            &[("path", "\"/f\""), ("to", "\"https://h/in\"")],
            &[r#"{"failure":{"code":"RCL5201"}}"#; 3],
            r#"{"to":"https://h/in","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"path":"/f","method":"PUT"}"#,
            &["outcome", "error", "attempts", "changed"],
            r#"["notStarted","RCL5201",3,false]"#,
        ),
        // A dry run compares a download, and the script can leave the
        // change open. It sends no request that can change something.
        Row {
            dry_run: true,
            ..row(
                &NET_DOWNLOAD,
                &[URL, ("to", "\"/f\"")],
                &[r#"{"result":{"changed":null}}"#],
                r#"{"url":"https://h/x","headers":{"$map":{}},"user":"","password":null,"ca":"","connectTimeout":{"$duration":"30s"},"to":"/f","sha256":"","mode":null,"redirects":10,"dryRun":true}"#,
                &["changed"],
                r#"[{"$unknown":true}]"#,
            )
        },
        Row {
            dry_run: true,
            ..row(&HTTP_PUT, &[URL], &[], "", &["changed"], "[null]")
        },
    ];
    for row in rows {
        let name = row.op.info().name;
        let mut inv = Invocation::new(row.op, at(1))
            .policy(Policy::AllowFail, lit(at(1), Value::TRUE))
            .policy(Policy::Attempts, lit(at(1), Value::int(3)))
            .slot(0);
        for (arg, value) in row.args {
            let value = notation::read(value, &Type::Any).unwrap();
            inv = inv.arg(arg, lit(at(1), value)).unwrap();
        }
        let fields = row.fields;
        let output = Expr::new(at(2), move |_, f| {
            let field = |record: &Value, name: &str| {
                record
                    .as_record()
                    .and_then(|r| r.field(name).cloned())
                    .unwrap_or(Value::MISSING)
            };
            let result = f.get(0, 0);
            Ok(Value::list(
                fields
                    .iter()
                    .map(|name| match *name {
                        "error" => field(&field(result, "error"), "code"),
                        name => field(result, name),
                    })
                    .collect(),
            ))
        });
        let p = program(seq(1, vec![inv]).output(output));
        let answers = row.answers.iter().map(|answer| entry(name, "{}", answer));
        let (world, harness) = start(Case {
            world: answers.collect(),
            ..Case::default()
        });
        let result = run_as(&p, &world, if row.dry_run { &DryRun } else { &Run });
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!(t.error, None, "{name}");
        assert_eq!(result.error.as_ref().map(|e| e.code), None, "{name}");
        assert_eq!(
            notation::write(result.output.as_ref().unwrap()),
            row.want,
            "{name}"
        );
        assert_eq!(
            t.requests,
            vec![call(name, row.sent); row.answers.len()],
            "{name}"
        );
        assert_eq!(t.unused, 0, "{name}");
    }
}

/// A dry run of `random.string` with `path` is one call with `dryRun:
/// true` (conformance/run/secrets.yaml, "a dry run of random.string reads a
/// file that exists" and "a dry run of random.string writes no file that
/// does not exist"). The kept value reaches the process and no event.
#[test]
fn a_dry_run_of_random_string_is_one_call() {
    // 1 random.string 32 as password, path: "/etc/app/db.password"
    // 2 exec ["app-check"], readOnly: true,
    //        env: {DB_PASSWORD: password.output}
    // output password.changed
    let password = |depth: usize, name: &'static str| {
        move |f: &rcl_rt::engine::Frame<'_>| {
            let record = f.get(depth, 0).as_record().expect("the result");
            record.field(name).cloned().expect("the field")
        }
    };
    let program_of = |check: bool| {
        let mut steps = vec![
            Invocation::new(&RANDOM_STRING, at(1))
                .arg("length", lit(at(1), Value::int(32)))
                .unwrap()
                .arg("path", lit(at(1), Value::str("/etc/app/db.password")))
                .unwrap()
                .sensitive(vec!["output".into()])
                .slot(0),
        ];
        if check {
            let env = Expr::new(at(2), move |_, f| {
                let entry = (Value::str("DB_PASSWORD"), password(1, "output")(f));
                Ok(Value::map(vec![entry]).expect("one key"))
            })
            .level(Level::Sensitive);
            steps.push(
                exec(2, &["app-check"])
                    .arg("readOnly", lit(at(2), Value::TRUE))
                    .unwrap()
                    .arg("env", env)
                    .unwrap(),
            );
        }
        program(seq(1, steps).output(Expr::new(at(3), move |_, f| Ok(password(0, "changed")(f)))))
    };
    let args = r#"{"length":32,"path":"/etc/app/db.password","dryRun":true}"#;
    let kept = r#"{"cmd":["app-check"],"env":{"$map":{"DB_PASSWORD":"kept-value"}}}"#;
    let rows = [
        (
            true,
            vec![
                entry(
                    "random.string",
                    args,
                    r#"{"result":{"output":"kept-value","changed":false}}"#,
                ),
                entry(
                    "exec",
                    kept,
                    r#"{"result":{"exitCode":0,"stdout":"","stderr":""}}"#,
                ),
            ],
            Value::FALSE,
        ),
        (
            false,
            vec![entry(
                "random.string",
                args,
                r#"{"result":{"changed":true}}"#,
            )],
            Value::TRUE,
        ),
    ];
    for (exists, script, output) in rows {
        let calls = script.len();
        let (world, harness) = start(Case {
            world: script,
            ..Case::default()
        });
        let mut events = Vec::new();
        let result = run_into(
            &program_of(exists),
            &world,
            &DryRun,
            &mut JsonSink::new(&mut events).verbose(true),
        );
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!(t.error, None);
        assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
        assert_eq!(result.output, Some(output), "exists: {exists}");
        assert_eq!(t.requests.len(), calls, "{:?}", t.requests);
        assert_eq!(t.requests[0], call("random.string", args));
        assert_eq!(t.unused, 0);
        let events = String::from_utf8(events).unwrap();
        assert!(!events.contains("kept-value"), "{events}");
        let finished = events
            .lines()
            .find(|l| l.contains(r#""event":"finished""#))
            .expect("the end of random.string");
        assert_eq!(
            finished.contains(r#""state":"planned""#),
            !exists,
            "{finished}"
        );
        assert!(!finished.contains(r#""diff""#), "{finished}");
    }
}

/// Steps that run at the same time share the clock: the program sends
/// `sleep` only when every worker waits, for the time to the earliest end,
/// so the calls overlap in time.
#[test]
fn workers_share_one_clock() {
    // 1 exec [element] as done:
    // 2     each: ["a", "b", "c"]
    // 3     concurrency: 2
    let cmd = Expr::new(at(1), |_, f| {
        Ok(Value::list(vec![f.get(0, ELEMENT_SLOT).clone()]))
    });
    let step = Invocation::new(&EXEC, at(1))
        .arg("cmd", cmd)
        .unwrap()
        .each(lit(at(2), strs(&["a", "b", "c"])))
        .concurrency(lit(at(3), Value::int(2)));
    let p = program(seq(0, vec![step]));
    let answer = |secs: i64| -> &'static str {
        Box::leak(
            format!(
                r#"{{"result":{{"exitCode":0,"stdout":"","stderr":""}},"duration":{{"$duration":"{secs}s"}}}}"#
            )
            .into_boxed_str(),
        )
    };
    let case = Case {
        world: vec![
            entry("exec", r#"{"cmd":["a"]}"#, answer(2)),
            entry("exec", r#"{"cmd":["b"]}"#, answer(3)),
            entry("exec", r#"{"cmd":["c"]}"#, answer(1)),
        ],
        ..Case::default()
    };
    let (result, elapsed, t) = run(&p, case);
    assert_eq!(t.error, None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    // a and b start at 0s; a ends at 2s, and c starts then; b and c end at
    // 3s.
    let mut first = t.requests[..2].to_vec();
    first.sort();
    assert_eq!(
        first,
        [
            call("exec", r#"{"cmd":["a"]}"#),
            call("exec", r#"{"cmd":["b"]}"#)
        ]
    );
    assert_eq!(
        t.requests[2..],
        [sleep(2), call("exec", r#"{"cmd":["c"]}"#), sleep(1)]
    );
    assert_eq!(elapsed, 3 * SECOND);
    assert_eq!(result.duration, 3 * SECOND);
}

/// One operation occupies the session for five seconds. At one second a
/// second worker asks for the same turn, with two seconds left. The clock
/// must let it report the timeout and run the next step at three seconds.
/// That step takes three seconds, so the run ends at six seconds.
fn check_turn_deadline(once: bool) {
    let facts = Arc::new(Module {
        name: "facts".into(),
        file: "facts.rcl".into(),
        params: vec![],
        seq: Arc::new(seq(0, vec![exec(1, &["hold"])])),
        operation: true,
        timeout: None,
        once: true,
        manages: None,
    });
    let take = |line, outward| {
        if once {
            Invocation::module(Arc::clone(&facts), at(line))
        } else {
            exec(line, &["hold"]).target(SessionAddr::Row { outward, index: 0 })
        }
    };
    let second = take(6, 2)
        .policy(Policy::Timeout, lit(at(6), Value::duration(2 * SECOND)))
        .policy(Policy::AllowFail, lit(at(6), Value::TRUE));
    let later = seq(0, vec![exec(5, &["delay"]), second, exec(7, &["after"])]);
    let work = seq(
        0,
        vec![take(3, 1), Invocation::group(Arc::new(later), at(4))],
    );
    let work = Invocation::group(Arc::new(work), at(2)).concurrency(lit(at(2), Value::int(2)));
    let (p, machine) = if once {
        (program(seq(0, vec![work])), "local")
    } else {
        let session = SessionRow::new(SessionKind::Managed, "build", Some(&SERIAL));
        let settings = bind(0, 1, &SERIAL, &[("host", Value::str("build01"))]);
        (
            with_sessions(vec![session], vec![settings, Step::Invoke(work)]),
            "build01",
        )
    };

    let hold = r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"5s"}}"#;
    let delay =
        r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"1s"}}"#;
    let after =
        r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"3s"}}"#;
    let case = Case {
        world: vec![
            entry("exec", r#"{"cmd":["hold"]}"#, hold).on(machine),
            entry("exec", r#"{"cmd":["delay"]}"#, delay),
            entry("exec", r#"{"cmd":["after"]}"#, after),
        ],
        opens: vec![r#"{"machine":"build01"}"#],
        ..Case::default()
    };
    let (world, harness) = start(case);
    let mut events = Vec::new();
    let result = run_into(&p, &world, &Run, &mut JsonSink::new(&mut events));
    let elapsed = world.clock().elapsed();
    drop(world);
    let t = harness.join().unwrap();
    assert_eq!(t.error, None, "{:?}", t.requests);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(t.unused, 0);
    assert_eq!(elapsed, 6 * SECOND, "{:?}", t.requests);
    let events = String::from_utf8(events).unwrap();
    assert!(events.contains(r#""code":"RCL5003""#), "{events}");
    // Only a wait for sharedLimit reports a queued event.
    assert!(!events.contains(r#""event":"queued""#), "{events}");
}

#[test]
fn the_clock_observes_a_deadline_waiting_for_once() {
    check_turn_deadline(true);
}

#[test]
fn the_clock_observes_a_deadline_waiting_for_an_exclusive_session() {
    check_turn_deadline(false);
}

/// A call that ends at the moment of the deadline keeps its result; a call
/// that would end later is ended at the deadline with RCL5003.
#[test]
fn a_call_that_ends_at_the_deadline_keeps_its_result() {
    let timed = |line: u32, cmd: &str| {
        exec(line, &[cmd]).policy(Policy::Timeout, lit(at(line), Value::duration(3 * SECOND)))
    };
    let p = program(seq(0, vec![timed(1, "fast"), timed(2, "slow")]));
    let case = Case {
        world: vec![
            entry(
                "exec",
                r#"{"cmd":["fast"]}"#,
                r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"3s"}}"#,
            ),
            entry(
                "exec",
                r#"{"cmd":["slow"]}"#,
                r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"4s"}}"#,
            ),
        ],
        ..Case::default()
    };
    let (result, elapsed, t) = run(&p, case);
    assert_eq!(t.error, None);
    assert_eq!(error_code(&result), Some(Code::TIMEOUT));
    assert_eq!(result.error.unwrap().at.unwrap().line, 2);
    assert_eq!(
        t.requests,
        [
            call("exec", r#"{"cmd":["fast"]}"#),
            sleep(3),
            call("exec", r#"{"cmd":["slow"]}"#),
            sleep(3),
        ]
    );
    assert_eq!(elapsed, 6 * SECOND);
}

/// `cancelAt` during a call ends it with RCL5004 at that moment. A call
/// that ends at the moment of the cancellation keeps its result, and no
/// step starts after it.
#[test]
fn cancel_at_ends_the_call_that_runs() {
    let answer =
        r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"10s"}}"#;
    let p = program(seq(0, vec![exec(1, &["long"])]));
    let (world, harness) = start(Case {
        world: vec![entry("exec", r#"{"cmd":["long"]}"#, answer)],
        cancel_at: Some(4 * SECOND),
        ..Case::default()
    });
    let result = run_on(&p, &world);
    assert_eq!(
        world.clock().cancellation(),
        Cancellation::Canceled(4 * SECOND)
    );
    drop(world);
    let t = harness.join().unwrap();
    assert_eq!(t.error, None);
    assert_eq!(error_code(&result), Some(Code::CANCELED));
    assert_eq!(result.duration, 4 * SECOND);
    assert_eq!(t.requests, [call("exec", r#"{"cmd":["long"]}"#), sleep(10)]);

    let answer =
        r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"4s"}}"#;
    let p = program(seq(0, vec![exec(1, &["first"]), exec(2, &["second"])]));
    let (result, elapsed, t) = run(
        &p,
        Case {
            world: vec![entry("exec", r#"{"cmd":["first"]}"#, answer)],
            cancel_at: Some(4 * SECOND),
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    let error = result.error.unwrap();
    assert_eq!((error.code, error.at.unwrap().line), (Code::CANCELED, 2));
    assert_eq!(t.requests, [call("exec", r#"{"cmd":["first"]}"#), sleep(4)]);
    assert_eq!(elapsed, 4 * SECOND);
}

/// A failure that the harness answers gets the outcome of its code, and
/// one that did not start is tried again.
#[test]
fn a_failure_of_the_harness_has_the_outcome_of_its_code() {
    let rows = [
        (Code::PROGRAM_NOT_FOUND, Progress::NotStarted),
        (Code::START_FAILED, Progress::NotStarted),
        (Code::NO_TERMINAL, Progress::NotStarted),
        (Code::SYSTEM_MISMATCH, Progress::NotStarted),
        (Code::HOST_UNREACHABLE, Progress::NotStarted),
        (Code::UNACCEPTED_EXIT_CODE, Progress::Completed),
        (Code::ENDED_BY_SIGNAL, Progress::Completed),
        (Code::FILE_NOT_FOUND, Progress::Completed),
        (Code::VALIDATION_FAILED, Progress::Completed),
        (Code::EXPLICIT_FAILURE, Progress::Completed),
        (Code::TIMEOUT, Progress::Unknown),
        (Code::CANCELED, Progress::Unknown),
        (Code::OPERATION_FAILED, Progress::Unknown),
        (Code::CONNECTION_LOST, Progress::Unknown),
        (Code(5999), Progress::Unknown),
    ];
    for (code, progress) in rows {
        assert_eq!(rcl_rt::world::progress(code), progress, "{code}");
    }

    let p = program(seq(
        0,
        vec![
            exec(1, &["zsh"])
                .policy(Policy::Attempts, lit(at(1), Value::int(2)))
                .policy(Policy::Delay, lit(at(1), Value::duration(5 * SECOND))),
        ],
    ));
    let failure = r#"{"failure":{"code":"RCL5102","message":"no zsh"}}"#;
    let (result, elapsed, t) = run(
        &p,
        Case {
            world: vec![
                entry("exec", r#"{"cmd":["zsh"]}"#, failure),
                entry("exec", r#"{"cmd":["zsh"]}"#, failure),
            ],
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, &*error.message),
        (Code::PROGRAM_NOT_FOUND, "no zsh")
    );
    assert_eq!(
        t.requests,
        [
            call("exec", r#"{"cmd":["zsh"]}"#),
            sleep(5),
            call("exec", r#"{"cmd":["zsh"]}"#)
        ]
    );
    assert_eq!(elapsed, 5 * SECOND);
}

/// A check of `creates` that the harness ends keeps the code of its answer,
/// also when the clock of the case knows of no stop, and starts nothing.
#[test]
fn a_check_that_the_harness_ends_keeps_its_code() {
    for (code, answer) in [
        (Code::TIMEOUT, r#"{"failure":{"code":"RCL5003"}}"#),
        (Code::CANCELED, r#"{"failure":{"code":"RCL5004"}}"#),
    ] {
        let step = exec(1, &["true"])
            .arg("creates", lit(at(1), Value::str("/done")))
            .unwrap();
        let (result, _, t) = run(
            &program(seq(0, vec![step])),
            Case {
                world: vec![entry("fs.stat", r#"{"path":"/done"}"#, answer)],
                ..Case::default()
            },
        );
        assert_eq!(t.error, None);
        assert_eq!(error_code(&result), Some(code));
        assert_eq!(t.requests, [call("fs.stat", r#"{"path":"/done"}"#)]);
    }
}

/// The value of every secret comes from the harness, read against the type
/// of the secret; a secret that the case does not give has no source.
#[test]
fn secrets_come_from_the_harness() {
    let (world, harness) = start(Case {
        secrets: vec![("token", r#""s3cr3t""#), ("key", r#"{"$bytes":"AP8Q"}"#)],
        ..Case::default()
    });
    let params = [
        Parameter::secret("token", Type::String),
        Parameter::secret("key", Type::Bytes),
    ];
    let values = secrets::obtain(&params, &[], None, &world.secrets()).unwrap();
    let values: Vec<String> = values.iter().map(|(_, v)| notation::write(v)).collect();
    assert_eq!(values, [r#""s3cr3t""#, r#"{"$bytes":"AP8Q"}"#]);
    let errors = secrets::obtain(
        &[Parameter::secret("gone", Type::String)],
        &[],
        None,
        &world.secrets(),
    )
    .unwrap_err();
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0]
            .message
            .starts_with("the secret gone: no source gives it"),
        "{}",
        errors[0].message
    );
    drop(world);
    let t = harness.join().unwrap();
    assert_eq!(
        t.requests,
        [
            r#"{"request":"secret","name":"token"}"#,
            r#"{"request":"secret","name":"key"}"#,
            r#"{"request":"secret","name":"gone"}"#,
        ]
    );
}

/// `prompt.secret` with `confirm` reads its lines from the harness, and a
/// case without a terminal gives the program none.
#[test]
fn a_prompt_reads_the_lines_of_the_harness() {
    let prompt = |confirm: bool| {
        let step = Invocation::new(&PROMPT_SECRET, at(1))
            .arg("text", lit(at(1), Value::str("Password")))
            .unwrap()
            .arg("confirm", lit(at(1), Value::bool(confirm)))
            .unwrap()
            .slot(0);
        program(Sequence::new(1, vec![Step::Invoke(step)]).output(var(at(2), 0, 0)))
    };
    let typed = r#"{"request":"terminal","secret":true}"#;
    let (result, _, t) = run(
        &prompt(true),
        Case {
            terminal: Some(vec!["first", "second", "s3cr3t", "s3cr3t"]),
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let output = result.output.unwrap();
    let output = output.as_record().unwrap();
    assert_eq!(
        output.field("output").and_then(Value::as_str),
        Some("s3cr3t")
    );
    assert_eq!(t.requests, [typed; 4]);

    let (result, _, t) = run(&prompt(false), Case::default());
    assert_eq!(error_code(&result), Some(Code::NO_TERMINAL));
    assert_eq!(t.requests, [typed]);
}

/// A type that reaches its machine by the setting `host`.
#[derive(Debug)]
struct Remote(&'static SessionInfo);

static REMOTE: Remote = Remote(&REMOTE_INFO);
static SERIAL: Remote = Remote(&SessionInfo {
    name: "serial",
    concurrent: false,
    ..REMOTE_INFO
});

static REMOTE_INFO: SessionInfo = SessionInfo {
    contract: "test",
    name: "remote",
    settings: &[Setting {
        name: "host",
        ty: SettingType::String,
        sensitive: Sensitive::Reject,
        default: None,
        minimum: None,
        maximum: None,
        choices: &[],
    }],
    via: None,
    profile: Profile::Argument(0),
    reconnect: true,
    concurrent: true,
};

impl SessionType for Remote {
    fn info(&self) -> &'static SessionInfo {
        self.0
    }

    fn open(&self, _: &Bound, _: Below<'_>, _: &Watch<'_>, _: &Means) -> Opened {
        unreachable!("the harness opens every session")
    }
}

/// The events of steps and sessions as the `calls` of a case.
#[derive(Default)]
struct Calls(Vec<String>);

impl Sink for Calls {
    fn event(&mut self, event: &Event<'_>) {
        self.0.push(match event {
            Event::Started { step, args, .. } => {
                let args: Vec<String> = args
                    .iter()
                    .map(|(name, value)| format!("{name}={}", notation::write(value)))
                    .collect();
                format!(
                    "{} {} {}",
                    step.machine.unwrap_or("-"),
                    step.operation,
                    args.join(" ")
                )
            }
            Event::Opening { session, .. } => format!("open {session}"),
            Event::Closed { session, .. } => format!("close {session}"),
            _ => return,
        });
    }
}

/// `build.fs.stream "/src" as artifact` in the slot 0, and then a step that
/// reads the stream, on the machine of the program, as `as` in the slot 1.
fn reads(step: Invocation) -> Program {
    let mut s = Sequence::new(
        2,
        vec![
            Step::Session(Binding {
                row: 0,
                pos: at(1),
                args: vec![(0, lit(at(1), Value::str("build01")))],
            }),
            Step::Invoke(
                Invocation::new(&FS_STREAM, at(2))
                    .arg("path", lit(at(2), Value::str("/src")))
                    .unwrap()
                    .target(SessionAddr::Row {
                        outward: 0,
                        index: 0,
                    })
                    .slot(0),
            ),
            Step::Invoke(step.slot(1)),
        ],
    );
    s.sessions = vec![SessionRow::new(
        SessionKind::Managed,
        "build",
        Some(&REMOTE),
    )];
    program(s.output(Expr::new(at(9), |_, f| {
        let result = f.get(0, 1).as_record().unwrap();
        let field = |name| result.field(name).cloned().unwrap_or(Value::MISSING);
        Ok(Value::list(vec![
            field("status"),
            field("outcome"),
            field("changed"),
        ]))
    })))
}

/// The output of the step in the slot 0, for an argument: the frame of the
/// step that reads it lies inside the one of the sequence.
fn artifact(line: u32) -> Expr {
    Expr::new(at(line), |_, f| {
        Ok(f.get(1, 0)
            .as_record()
            .and_then(|r| r.field("output").cloned())
            .unwrap())
    })
}

/// The cases of conformance/run/streams.yaml in which the stream comes
/// from another machine: the reader gets the bytes, a source that fails
/// decides the outcome by what the reader did with a part, a lost source is
/// opened again, and a dry run reads nothing.
#[test]
fn a_stream_of_another_machine_is_read_with_fs_open() {
    let copy = || {
        Invocation::new(&FILE, at(3))
            .arg("path", lit(at(3), Value::str("/dst")))
            .unwrap()
            .arg("content", artifact(3))
            .unwrap()
    };
    let input = || exec(3, &["psql"]).arg("stdin", artifact(3)).unwrap();
    let post = || {
        Invocation::new(&HTTP_POST, at(3))
            .arg("url", lit(at(3), Value::str("http://a/")))
            .unwrap()
            .arg("body", artifact(3))
            .unwrap()
    };
    let tolerant = |i: Invocation| i.policy(Policy::AllowFail, lit(at(3), Value::TRUE));
    let open = |answer| entry("fs.open", r#"{"path":"/src"}"#, answer).on("build01");
    let whole = r#"{"result":{"content":{"$bytes":"AP8="}}}"#;
    let written = |args, answer| entry("file", args, answer);
    let bytes = r#"{"path":"/dst","content":{"$bytes":"AP8="}}"#;
    let stream = r#"{"$stream":{"file":"/src","session":"build"}}"#;
    let named = "- fs.stream path=\"/src\"".to_owned();
    let starts = |step: &str| {
        let more = match step {
            "file" => format!("local file path=\"/dst\" content={stream}"),
            "exec" => format!("local exec cmd=[\"psql\"] stdin={stream}"),
            _ => format!("local http.post url=\"http://a/\" body={stream}"),
        };
        vec![named.clone(), more]
    };
    let then = |mut calls: Vec<String>, more: &[&str]| {
        calls.extend(more.iter().map(|s| (*s).to_owned()));
        calls
    };
    let opened = r#"{"machine":"build01"}"#;
    let row = |name, step, world, opens, want, calls| (name, step, world, opens, want, calls);
    let rows = [
        row(
            "a file",
            copy(),
            vec![
                open(whole),
                written(bytes, r#"{"result":{"changed":true}}"#),
            ],
            vec![opened],
            Ok(r#"["success","completed",true]"#),
            then(starts("file"), &["open build", "close build"]),
        ),
        row(
            "a file whose source is lost",
            tolerant(copy()),
            vec![open(
                r#"{"result":{"content":"the first part"},"failure":{"code":"RCL5304"}}"#,
            )],
            vec![opened],
            Ok(r#"["failed","completed",false]"#),
            then(starts("file"), &["open build"]),
        ),
        row(
            "an input",
            input(),
            vec![
                open(whole),
                entry(
                    "exec",
                    r#"{"stdin":{"$bytes":"AP8="}}"#,
                    r#"{"result":{"exitCode":0,"stdout":"","stderr":""}}"#,
                ),
            ],
            vec![opened],
            Ok(r#"["success","completed",null]"#),
            then(starts("exec"), &["open build", "close build"]),
        ),
        row(
            "an input whose source fails",
            input(),
            vec![open(
                r#"{"result":{"content":"SELECT"},"failure":{"code":"RCL5204","message":"read error"}}"#,
            )],
            vec![opened],
            Err(Code::FILE_ERROR),
            then(starts("exec"), &["open build", "close build"]),
        ),
        row(
            "the outcome of an input whose source is lost",
            tolerant(input()),
            vec![open(
                r#"{"result":{"content":"SELECT"},"failure":{"code":"RCL5304"}}"#,
            )],
            vec![opened],
            Ok(r#"["failed","unknown",null]"#),
            then(starts("exec"), &["open build"]),
        ),
        row(
            "a source that does not exist",
            tolerant(input()),
            vec![open(r#"{"failure":{"code":"RCL5201"}}"#)],
            vec![opened],
            Ok(r#"["failed","notStarted",false]"#),
            then(starts("exec"), &["open build", "close build"]),
        ),
        row(
            "a session that cannot be opened",
            copy(),
            vec![],
            vec![r#"{"machine":"build01","failure":{"code":"RCL5303"}}"#],
            Err(Code::AUTHENTICATION_FAILED),
            then(starts("file"), &["open build"]),
        ),
        row(
            "a retry reads again",
            copy().policy(Policy::Attempts, lit(at(3), Value::int(2))),
            vec![
                open(r#"{"result":{"content":"the first"},"failure":{"code":"RCL5204"}}"#),
                open(whole),
                written(bytes, r#"{"result":{"changed":true}}"#),
            ],
            vec![opened],
            Ok(r#"["success","completed",true]"#),
            then(
                starts("file"),
                &["open build", &starts("file")[1], "close build"],
            ),
        ),
        row(
            "a retry opens a lost session again",
            copy().policy(Policy::Attempts, lit(at(3), Value::int(2))),
            vec![
                open(r#"{"result":{"content":"the first"},"failure":{"code":"RCL5304"}}"#),
                open(whole),
                written(bytes, r#"{"result":{"changed":false}}"#),
            ],
            vec![opened, opened],
            Ok(r#"["success","completed",false]"#),
            then(
                starts("file"),
                &[
                    "open build",
                    &starts("file")[1],
                    "open build",
                    "close build",
                ],
            ),
        ),
        row(
            "a body",
            post(),
            vec![
                open(whole),
                entry(
                    "http.post",
                    r#"{"body":{"$bytes":"AP8="}}"#,
                    r#"{"result":{"statusCode":200,"headers":{"$map":{}},"body":""}}"#,
                ),
            ],
            vec![opened],
            Ok(r#"["success","completed",null]"#),
            then(starts("http.post"), &["open build", "close build"]),
        ),
        row(
            "a body whose source fails",
            tolerant(post()),
            vec![open(
                r#"{"result":{"content":"a"},"failure":{"code":"RCL5204"}}"#,
            )],
            vec![opened],
            Ok(r#"["failed","unknown",null]"#),
            then(starts("http.post"), &["open build", "close build"]),
        ),
    ];
    for (name, step, world, opens, want, calls) in rows {
        let entries = world.len();
        let (world, harness) = start(Case {
            world,
            opens,
            ..Case::default()
        });
        let mut sink = Calls::default();
        let result = run_into(&reads(step), &world, &Run, &mut sink);
        match want {
            Ok(output) => {
                assert_eq!(result.status, RunStatus::Success, "{name}: {result:?}");
                let got = result.output.as_ref().map(notation::write);
                assert_eq!(got.as_deref(), Some(output), "{name}");
            }
            Err(code) => assert_eq!(error_code(&result), Some(code), "{name}"),
        }
        assert_eq!(sink.0, calls, "{name}");
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!((t.error, t.unused), (None, 0), "{name}: of {entries}");
    }
}

/// A stream of a file on the machine of the reader reaches that machine as
/// its path, and nothing opens it. The value names the session `local`; the
/// call names none, since its machine is known. A choice between a stream
/// and a string gives a value of either kind.
#[test]
fn a_stream_of_the_same_machine_stays_there() {
    let stream = |line| {
        Invocation::new(&FS_STREAM, at(line))
            .arg("path", lit(at(line), Value::str("/src")))
            .unwrap()
            .slot(0)
    };
    let file = |line, content: Expr| {
        Invocation::new(&FILE, at(line))
            .arg("path", lit(at(line), Value::str("/dst")))
            .unwrap()
            .arg("content", content)
            .unwrap()
    };
    let p = program(seq(
        1,
        vec![
            stream(1),
            file(2, artifact(2)),
            exec(3, &["cat"]).arg("stdin", artifact(3)).unwrap(),
            Invocation::new(&HTTP_PUT, at(4))
                .arg("url", lit(at(4), Value::str("http://a/")))
                .unwrap()
                .arg("body", artifact(4))
                .unwrap(),
            file(5, lit(at(5), Value::str("text"))),
            exec(6, &["cat"])
                .arg("stdin", lit(at(6), Value::str("text")))
                .unwrap(),
        ],
    ));
    let done = r#"{"result":{"exitCode":0,"stdout":"","stderr":""}}"#;
    let (world, harness) = start(Case {
        world: vec![
            entry(
                "file",
                r#"{"content":{"$stream":{"file":"/src"}}}"#,
                r#"{"result":{"changed":true}}"#,
            ),
            entry("exec", r#"{"stdin":{"$stream":{"file":"/src"}}}"#, done),
            entry(
                "http.put",
                r#"{"body":{"$stream":{"file":"/src"}}}"#,
                r#"{"result":{"statusCode":200,"headers":{"$map":{}},"body":""}}"#,
            ),
            entry(
                "file",
                r#"{"content":"text"}"#,
                r#"{"result":{"changed":false}}"#,
            ),
            entry("exec", r#"{"stdin":"text"}"#, done),
        ],
        ..Case::default()
    });
    let mut sink = Calls::default();
    let result = run_into(&p, &world, &Run, &mut sink);
    assert_eq!(result.status, RunStatus::Success, "{result:?}");
    drop(world);
    let t = harness.join().unwrap();
    assert_eq!((t.error, t.unused), (None, 0));
    let named = r#"{"$stream":{"file":"/src","session":"local"}}"#;
    assert_eq!(
        sink.0[..3],
        [
            r#"local fs.stream path="/src""#.to_owned(),
            format!(r#"local file path="/dst" content={named}"#),
            format!(r#"local exec cmd=["cat"] stdin={named}"#),
        ]
    );
}

/// A cancellation during the read of a source ends the reader with
/// `RCL5004`, and the session of the source is closed. A dry run reads no
/// stream: `changed` is unknown, and nothing is opened.
#[test]
fn a_stream_is_canceled_with_its_reader_and_left_alone_in_a_dry_run() {
    let copy = || {
        Invocation::new(&FILE, at(3))
            .arg("path", lit(at(3), Value::str("/dst")))
            .unwrap()
            .arg("content", artifact(3))
            .unwrap()
    };
    let late = r#"{"result":{"content":"late"},"duration":{"$duration":"10s"}}"#;
    let rows: [(&dyn Mode, Case, &[&str]); 2] = [
        (
            &Run,
            Case {
                world: vec![entry("fs.open", r#"{"path":"/src"}"#, late).on("build01")],
                opens: vec![r#"{"machine":"build01"}"#],
                cancel_at: Some(3 * SECOND),
                ..Case::default()
            },
            &["open build", "close build"],
        ),
        (&DryRun, Case::default(), &[]),
    ];
    for (i, (mode, case, sessions)) in rows.into_iter().enumerate() {
        let (world, harness) = start(case);
        let mut sink = Calls::default();
        let result = run_into(&reads(copy()), &world, mode, &mut sink);
        if i == 0 {
            assert_eq!(error_code(&result), Some(Code::CANCELED));
        } else {
            let output = result.output.as_ref().map(notation::write);
            assert_eq!(
                output.as_deref(),
                Some(r#"["success","completed",{"$unknown":true}]"#)
            );
        }
        assert_eq!(sink.0[2..], *sessions, "{:?}", sink.0);
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!((t.error, t.unused), (None, 0));
    }
}

/// The events of sessions, and the machine of each operation that started.
#[derive(Default)]
struct Machines(Vec<String>);

impl Sink for Machines {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Opening {
                session, machine, ..
            } => format!("opening {session} {machine}"),
            Event::Closed {
                session, machine, ..
            } => format!("closed {session} {machine}"),
            Event::Started { step, .. } => {
                format!("started on {}", step.machine.unwrap_or("-"))
            }
            _ => return,
        };
        self.0.push(line);
    }
}

/// Runs `p` against the harness of `case`, and gives the result of the run,
/// its events of sessions and machines, and what the harness saw.
fn run_sessions(p: &Program, case: Case) -> (RunResult, Vec<String>, Transcript) {
    let (world, harness) = start(case);
    let mut sink = Machines::default();
    let result = run_into(p, &world, &Run, &mut sink);
    drop(world);
    (result, sink.0, harness.join().unwrap())
}

/// A program with the rows `rows` whose steps are `steps`.
fn with_sessions(rows: Vec<SessionRow>, steps: Vec<Step>) -> Program {
    let mut seq = Sequence::new(0, steps);
    seq.sessions = rows;
    program(seq)
}

fn row(index: usize) -> SessionAddr {
    SessionAddr::Row { outward: 0, index }
}

/// The step that binds the settings of the row `row`, by their names.
fn bind(row: usize, line: u32, ty: &dyn SessionType, settings: &[(&str, Value)]) -> Step {
    Step::Session(Binding {
        row,
        pos: at(line),
        args: settings
            .iter()
            .map(|(name, value)| {
                let index = ty.info().setting_index(name).unwrap();
                (index, lit(at(line), value.clone()))
            })
            .collect(),
    })
}

/// The row and the settings of `web: ssh: host: "web01", user: "deploy"`.
fn web() -> SessionRow {
    SessionRow::new(SessionKind::Managed, "web", Some(&SSH)).profile("linux", Some("Linux"))
}

fn deploy() -> [(&'static str, Value); 3] {
    [
        ("host", Value::str("web01")),
        ("user", Value::str("deploy")),
        ("identity", Value::str("PRIVATE KEY")),
    ]
}

/// `exec` of `cmd` on the row `index`.
fn on(index: usize, line: u32, cmd: &str) -> Invocation {
    exec(line, &[cmd]).target(row(index))
}

/// The request `open` for [`web`]: the settings that the declaration gives
/// and the defaults, and no `via`.
const OPEN_WEB: &str = r#"{"request":"open","type":"ssh","settings":{"host":"web01","port":22,"user":"deploy","os":"linux","identity":"PRIVATE KEY","agent":false,"verify":"known","connectTimeout":{"$duration":"30s"},"reconnectTimeout":{"$duration":"5m"},"keepAlive":{"$duration":"30s"}}}"#;

const LINUX: &str = r#"{"machine":"web01","kernel":"Linux"}"#;
const DONE: &str = r#"{"result":{"exitCode":0,"stdout":"","stderr":""}}"#;

fn call_on(machine: &str, cmd: &str) -> String {
    format!(
        r#"{{"request":"call","machine":"{machine}","operation":"exec","args":{{"cmd":["{cmd}"]}}}}"#
    )
}

/// A session is opened at its first use and closed at the end, before the
/// session that it works through. The harness names the machines, a secret
/// has its real value, and `via` is the machine below: a `sudo` on the
/// machine of the program works through `local`, and an `ssh` without `via`
/// has none.
#[test]
fn sessions_open_and_close_through_the_harness() {
    let p = with_sessions(
        vec![
            web(),
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
            SessionRow::new(SessionKind::Undeclared, "sudo", Some(&SUDO)),
        ],
        vec![
            bind(0, 1, &SSH, &deploy()),
            bind(1, 2, &SUDO, &[]),
            Step::Invoke(on(1, 3, "id")),
            Step::Invoke(on(0, 4, "uname")),
            Step::Invoke(on(2, 5, "whoami")),
        ],
    );
    let case = Case {
        world: vec![
            entry("exec", r#"{"cmd":["id"]}"#, DONE).on("web01-root"),
            entry("exec", r#"{"cmd":["uname"]}"#, DONE).on("web01"),
            entry("exec", r#"{"cmd":["whoami"]}"#, DONE).on("local-root"),
        ],
        opens: vec![
            LINUX,
            r#"{"machine":"web01-root"}"#,
            r#"{"machine":"local-root"}"#,
        ],
        ..Case::default()
    };
    let (result, events, t) = run_sessions(&p, case);
    assert_eq!(t.error, None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let open_sudo = |via: &str| {
        format!(
            r#"{{"request":"open","type":"sudo","settings":{{"user":"root","connectTimeout":{{"$duration":"30s"}}}},"via":"{via}"}}"#
        )
    };
    let close = |machine: &str| format!(r#"{{"request":"close","machine":"{machine}"}}"#);
    assert_eq!(
        t.requests,
        [
            OPEN_WEB.to_owned(),
            open_sudo("web01"),
            call_on("web01-root", "id"),
            call_on("web01", "uname"),
            open_sudo("local"),
            call_on("local-root", "whoami"),
            close("local-root"),
            close("web01-root"),
            close("web01"),
        ]
    );
    assert_eq!(
        events,
        [
            "opening web web01",
            "opening root web01-root",
            "started on web01-root",
            "started on web01",
            "opening sudo local-root",
            "started on local-root",
            "closed sudo local-root",
            "closed root web01-root",
            "closed web web01",
        ]
    );
}

/// A failure of the harness is the failure of the try, on the machine that
/// it names. After `RCL5301`, the waits before the next tries are requests
/// `sleep`.
#[test]
fn a_try_that_the_harness_fails_is_made_again() {
    let p = with_sessions(
        vec![web()],
        vec![bind(0, 1, &SSH, &deploy()), Step::Invoke(on(0, 2, "uname"))],
    );
    let down = r#"{"machine":"web01","failure":{"code":"RCL5301"}}"#;
    let (result, events, t) = run_sessions(
        &p,
        Case {
            opens: vec![down; 3],
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.at.unwrap().line),
        (Code::HOST_UNREACHABLE, 2)
    );
    assert_eq!(
        t.requests,
        [
            OPEN_WEB.to_owned(),
            sleep(1),
            OPEN_WEB.to_owned(),
            sleep(3),
            OPEN_WEB.to_owned(),
        ]
    );
    assert_eq!(events, ["opening web web01"; 3]);
}

/// A step that is safe to repeat gets a further try after its connection was
/// lost, also without a policy: at most three, without the delay of the
/// policy, and `attempts` does not count them. A step that is not safe to
/// repeat gets none (execution.md, section 3.2).
#[test]
fn a_loss_gives_a_step_a_further_try() {
    let failed = r#"{"result":{"exitCode":1,"stdout":"","stderr":""}}"#;
    let lost = Some(Code::CONNECTION_LOST);
    let rows = [
        (
            "one loss",
            (true, 1),
            vec![LOST, DONE],
            None,
            "open call open call",
        ),
        (
            "a loss at each try",
            (true, 1),
            vec![LOST; 4],
            lost,
            "open call open call open call open call",
        ),
        (
            "a loss, and then a failure of the step",
            (true, 2),
            vec![LOST, failed, DONE],
            None,
            "open call open call sleep call",
        ),
        (
            "a step that can have changed something",
            (false, 3),
            vec![LOST],
            lost,
            "open call open call",
        ),
    ];
    for (name, (read_only, attempts), answers, code, want) in rows {
        let step = on(0, 2, "status")
            .arg("readOnly", lit(at(2), Value::bool(read_only)))
            .unwrap()
            .policy(Policy::Attempts, lit(at(2), Value::int(attempts)))
            .policy(Policy::Delay, lit(at(2), Value::duration(7 * SECOND)));
        let p = with_sessions(
            vec![web()],
            vec![bind(0, 1, &SSH, &deploy()), Step::Invoke(step)],
        );
        let args = match read_only {
            true => r#"{"cmd":["status"],"readOnly":true}"#,
            false => r#"{"cmd":["status"]}"#,
        };
        let mut world: Vec<_> = answers
            .into_iter()
            .map(|a| entry("exec", args, a).on("web01"))
            .collect();
        if !read_only {
            // The machine kept the process, but it is gone.
            world.push(entry("exec.resume", args, r#"{"state":"gone"}"#).on("web01"));
        }
        let (result, _, t) = run_sessions(
            &p,
            Case {
                world,
                opens: vec![LINUX; 4],
                ..Case::default()
            },
        );
        assert_eq!(t.error, None, "{name}");
        assert_eq!(error_code(&result), code, "{name}");
        let kind = |r: &String| {
            let kinds = ["open", "call", "sleep"];
            let is = |k: &&str| r.starts_with(&format!(r#"{{"request":"{k}""#));
            kinds.into_iter().find(is)
        };
        let requests: Vec<&str> = t.requests.iter().filter_map(kind).collect();
        assert_eq!(requests.join(" "), want, "{name}");
    }
}

/// A process that its machine keeps is picked up with `exec.resume` after a
/// loss, as a part of the same try, and only a process that did not start
/// gets a further one (sessions.md, section 5.4). The cases of
/// conformance/run/kept.yaml compare the results.
#[test]
fn a_kept_process_is_picked_up_through_the_harness() {
    const ABSENT: &str = r#"{"state":"absent"}"#;
    const GONE: &str = r#"{"state":"gone"}"#;
    const SHORT: &str = r#"{"state":"short"}"#;
    let failed = Some(Code::CONNECTION_LOST);
    let rows = [
        ("it ends", vec![LOST, DONE], None, "exec resume"),
        (
            "more losses than the further tries of a step",
            vec![LOST, LOST, LOST, LOST, LOST, DONE],
            None,
            "exec resume resume resume resume resume",
        ),
        (
            "it did not start",
            vec![LOST, ABSENT, DONE],
            None,
            "exec resume exec",
        ),
        ("it is gone", vec![LOST, GONE], failed, "exec resume"),
        (
            "its output is not complete",
            vec![LOST, SHORT],
            failed,
            "exec resume",
        ),
    ];
    for (name, answers, code, want) in rows {
        let p = with_sessions(
            vec![web()],
            vec![
                bind(0, 1, &SSH, &deploy()),
                Step::Invoke(on(0, 2, "migrate")),
            ],
        );
        let operations = want.split(' ').map(|kind| match kind {
            "exec" => "exec",
            _ => "exec.resume",
        });
        let world: Vec<Entry> = operations
            .zip(answers)
            .map(|(op, a)| entry(op, r#"{"cmd":["migrate"]}"#, a).on("web01"))
            .collect();
        let opens = world.iter().filter(|e| e.answer == LOST).count() + 1;
        let (result, _, t) = run_sessions(
            &p,
            Case {
                world,
                opens: vec![LINUX; opens],
                ..Case::default()
            },
        );
        assert_eq!(t.error, None, "{name}");
        assert_eq!(t.unused, 0, "{name}");
        assert_eq!(error_code(&result), code, "{name}");
    }
}

/// A failure `RCL5304` of an opening closes the connection of the machine
/// below, so the next try of the operation opens that session again first.
/// Every other failure leaves it open (sessions.md, sections 6.3 and 9). The
/// rows are the cases of conformance/run/session-lifetime.yaml about `sudo`
/// and about a jump host.
#[test]
fn an_opening_says_whether_the_session_below_is_lost() {
    const INNER: &str = r#"{"machine":"inner"}"#;
    const DOWN: &str = r#"{"machine":"inner","failure":{"code":"RCL5301"}}"#;
    let lost = r#"{"machine":"inner","failure":{"code":"RCL5304"}}"#;
    let refused = r#"{"machine":"inner","failure":{"code":"RCL5305"}}"#;
    let behind = [
        ("host", Value::str("app01")),
        ("user", Value::str("deploy")),
        ("identity", Value::str("PRIVATE KEY")),
    ];
    type Row<'a> = (
        &'a str,
        &'static dyn SessionType,
        &'a [(&'a str, Value)],
        Vec<&'static str>,
        Option<Code>,
        &'a [&'a str],
    );
    let rows: [Row<'_>; 4] = [
        (
            "the machine below did not start the test of sudo",
            &SUDO,
            &[],
            vec![LINUX, lost, LINUX, INNER],
            None,
            &[
                "open ssh",
                "open sudo via web01",
                "open ssh",
                "open sudo via web01",
                "inner exec",
                "close inner",
                "close web01",
            ],
        ),
        (
            "sudo refused",
            &SUDO,
            &[],
            vec![LINUX, refused],
            Some(Code::ELEVATION_FAILED),
            &["open ssh", "open sudo via web01", "close web01"],
        ),
        (
            "the jump host is lost",
            &SSH,
            &behind,
            vec![LINUX, lost, LINUX, INNER],
            None,
            &[
                "open ssh",
                "open ssh via web01",
                "open ssh",
                "open ssh via web01",
                "inner exec",
                "close inner",
                "close web01",
            ],
        ),
        (
            "the machine behind the jump host does not answer",
            &SSH,
            &behind,
            vec![LINUX, DOWN, DOWN, INNER],
            None,
            &[
                "open ssh",
                "open ssh via web01",
                "sleep 1",
                "open ssh via web01",
                "sleep 3",
                "open ssh via web01",
                "inner exec",
                "close inner",
                "close web01",
            ],
        ),
    ];
    for (name, ty, settings, opens, error, requests) in rows {
        let p = with_sessions(
            vec![
                web(),
                SessionRow::new(SessionKind::Managed, "inner", Some(ty)).via(row(0)),
            ],
            vec![
                bind(0, 1, &SSH, &deploy()),
                bind(1, 2, ty, settings),
                Step::Invoke(
                    on(1, 3, "migrate").policy(Policy::Attempts, lit(at(3), Value::int(2))),
                ),
            ],
        );
        let world = match error {
            None => vec![entry("exec", r#"{"cmd":["migrate"]}"#, DONE).on("inner")],
            Some(_) => Vec::new(),
        };
        let (result, _, t) = run_sessions(
            &p,
            Case {
                world,
                opens,
                ..Case::default()
            },
        );
        assert_eq!(t.error, None, "{name}");
        assert_eq!(error_code(&result), error, "{name}: {:?}", result.error);
        assert_eq!(short(&t.requests), requests, "{name}");
    }
}

/// The engine compares the kernel of the answer with the kernel of the row.
/// After a difference the session was never open, so no request `close`
/// follows (conformance/README.md, "The world protocol").
#[test]
fn another_kernel_fails_the_opening_without_a_close() {
    let p = with_sessions(
        vec![web()],
        vec![bind(0, 1, &SSH, &deploy()), Step::Invoke(on(0, 2, "uname"))],
    );
    let (result, events, t) = run_sessions(
        &p,
        Case {
            opens: vec![r#"{"machine":"web01","kernel":"Darwin"}"#],
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    assert_eq!(error_code(&result), Some(Code::SYSTEM_MISMATCH));
    assert_eq!(t.requests, [OPEN_WEB]);
    assert_eq!(events, ["opening web web01"]);
}

/// A call that fails with `RCL5304` closes the connection of its machine:
/// the next operation opens the session again, and only the session that is
/// open at the end is closed (sessions.md, section 9).
#[test]
fn a_lost_connection_is_opened_again_through_the_harness() {
    let p = with_sessions(
        vec![web()],
        vec![
            bind(0, 1, &SSH, &deploy()),
            Step::Invoke(
                on(0, 2, "apply")
                    .arg("stdin", lit(at(2), Value::str("x")))
                    .unwrap()
                    .policy(Policy::AllowFail, lit(at(2), Value::TRUE)),
            ),
            Step::Invoke(on(0, 3, "check")),
        ],
    );
    let web01 = |cmd: &'static str, answer: &'static str| entry("exec", cmd, answer).on("web01");
    let (result, _, t) = run_sessions(
        &p,
        Case {
            world: vec![
                web01(
                    r#"{"cmd":["apply"],"stdin":"x"}"#,
                    r#"{"failure":{"code":"RCL5304"},"result":{"stdout":"","stderr":""}}"#,
                ),
                web01(r#"{"cmd":["check"]}"#, DONE),
            ],
            opens: vec![LINUX, LINUX],
            ..Case::default()
        },
    );
    assert_eq!(t.error, None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        t.requests,
        [
            OPEN_WEB.to_owned(),
            call_on("web01", "apply").replace(r#"["apply"]"#, r#"["apply"],"stdin":"x""#),
            OPEN_WEB.to_owned(),
            call_on("web01", "check"),
            r#"{"request":"close","machine":"web01"}"#.to_owned(),
        ]
    );
}

/// An answer to `open` that names no machine, or whose failure has no
/// code, breaks the protocol: the operation fails with `RCL5006`.
#[test]
fn an_answer_to_open_that_breaks_the_protocol_fails_the_operation() {
    let p = with_sessions(
        vec![web()],
        vec![bind(0, 1, &SSH, &deploy()), Step::Invoke(on(0, 2, "uname"))],
    );
    for (answer, part) in [
        ("{}", "without a machine"),
        (r#"{"machine":"web01","failure":{}}"#, "no code"),
    ] {
        let (result, _, t) = run_sessions(
            &p,
            Case {
                opens: vec![answer],
                ..Case::default()
            },
        );
        assert_eq!(t.error, None);
        let error = result.error.unwrap();
        assert_eq!(error.code, Code::OPERATION_FAILED, "{answer}");
        assert!(error.message.contains(part), "{answer}: {}", error.message);
        assert_eq!(t.requests, [OPEN_WEB], "{answer}");
    }
}

/// A channel that breaks does not end the program: the call fails with
/// RCL5006 and the outcome `unknown`, the clock aborts the run, a prompt
/// has no terminal and a secret has no value.
#[test]
fn a_broken_channel_ends_the_run() {
    let p = program(seq(0, vec![exec(1, &["a"]), exec(2, &["b"])]));
    let (world, harness) = start(Case {
        garbage_at: Some(0),
        ..Case::default()
    });
    let result = run_on(&p, &world);
    let error = result.error.unwrap();
    assert_eq!(
        (error.code, error.at.unwrap().line),
        (Code::OPERATION_FAILED, 1)
    );
    assert!(matches!(
        world.clock().cancellation(),
        Cancellation::Aborted(_)
    ));
    assert!(!world.clock().sleep(SECOND));
    let errors = secrets::obtain(
        &[Parameter::secret("token", Type::String)],
        &[],
        None,
        &world.secrets(),
    )
    .unwrap_err();
    assert!(errors[0].message.contains("no source gives it"));
    drop(world);
    let t = harness.join().unwrap();
    assert_eq!(t.requests, [call("exec", r#"{"cmd":["a"]}"#)]);

    // The harness ends while the clock waits for it: the call is ended as
    // at a cancellation.
    let answer =
        r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"5s"}}"#;
    let p = program(seq(0, vec![exec(1, &["slow"])]));
    let (result, elapsed, t) = run(
        &p,
        Case {
            world: vec![entry("exec", r#"{"cmd":["slow"]}"#, answer)],
            garbage_at: Some(1),
            ..Case::default()
        },
    );
    assert_eq!(error_code(&result), Some(Code::CANCELED));
    assert_eq!(elapsed, 0);
    assert_eq!(t.requests, [call("exec", r#"{"cmd":["slow"]}"#), sleep(5)]);
}

/// The requests of a run as short lines: the type of an opening with its
/// `via`, and the machine and the operation of a call.
fn short(requests: &[String]) -> Vec<String> {
    let line = |request: &String| {
        let Ok(Json::Object(r)) = json::parse(request) else {
            panic!("not a JSON object: {request}");
        };
        match text(&r, "request") {
            "open" => match text(&r, "via") {
                "" => format!("open {}", text(&r, "type")),
                via => format!("open {} via {via}", text(&r, "type")),
            },
            "call" => format!("{} {}", text(&r, "machine"), text(&r, "operation")),
            "close" => format!("close {}", text(&r, "machine")),
            "sleep" => {
                let duration = member(&r, "duration").expect("a duration");
                let duration = notation::from_json(duration, &Type::Duration).unwrap();
                format!("sleep {}", duration.as_duration().unwrap() / SECOND)
            }
            _ => request.clone(),
        }
    };
    requests.iter().map(line).collect()
}

/// Keeps the outcome and `changed` of the operation `reboot`.
#[derive(Default)]
struct Rebooted(Vec<String>);

impl Sink for Rebooted {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Started { step, .. } if step.operation == "reboot" => {
                self.0
                    .push(format!("started on {}", step.machine.unwrap_or("-")));
            }
            Event::Finished { step, result, .. } if step.operation == "reboot" => {
                let result = result.as_record().expect("a result");
                let field = |name| result.field(name).map(notation::write).unwrap_or_default();
                self.0.push(format!(
                    "{} {} changed {}",
                    field("status"),
                    field("outcome"),
                    field("changed")
                ));
            }
            _ => {}
        }
    }
}

const ID_1: &str = r#"{"result":{"output":"boot-1"}}"#;
const ID_2: &str = r#"{"result":{"output":"boot-2"}}"#;
const LOST: &str = r#"{"failure":{"code":"RCL5304"}}"#;
const ROOT: &str = r#"{"machine":"web01-root"}"#;
const DOWN: &str = r#"{"machine":"web01","failure":{"code":"RCL5301"}}"#;

/// A row of [`a_reboot_waits_for_another_boot_id`].
struct Restart {
    name: &'static str,
    /// The row of the session that `reboot` works on: 0 is `web`, and 1 is
    /// the `sudo` through it.
    target: usize,
    /// Whether an operation runs on the `sudo` before the reboot.
    before: bool,
    timeout: Option<i64>,
    cancel_at: Option<i64>,
    /// The answer to the call `reboot`.
    answer: &'static str,
    opens: &'static [&'static str],
    boots: &'static [&'static str],
    requests: &'static [&'static str],
    /// The status, the outcome and `changed` of the operation.
    result: &'static str,
    error: Option<Code>,
}

/// `reboot` starts the reboot and then makes one try every five seconds: it
/// opens the session, or reads the boot id if the session is open
/// (operations.md, section 5.3). Every row has `attempts: 2`: no failure
/// after the start of the reboot restarts the system once more.
#[test]
fn a_reboot_waits_for_another_boot_id() {
    const UNKNOWN: &str = "\"failed\" \"unknown\" changed null";
    let web = Restart {
        name: "a new boot id",
        target: 0,
        before: false,
        timeout: None,
        cancel_at: None,
        answer: r#"{}"#,
        opens: &[LINUX, LINUX],
        boots: &[ID_1, ID_2],
        requests: &[
            "open ssh",
            "web01 bootId",
            "web01 reboot",
            "sleep 5",
            "open ssh",
            "sleep 5",
            "web01 bootId",
            "close web01",
        ],
        result: "\"success\" \"completed\" changed true",
        error: None,
    };
    let rows = [
        Restart {
            name: "losses, the old boot id and a machine that is down",
            answer: LOST,
            opens: &[LINUX, LINUX, DOWN, LINUX],
            boots: &[ID_1, ID_1, LOST, ID_2],
            requests: &[
                "open ssh",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "web01 bootId",
                "sleep 5",
                "web01 bootId",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "web01 bootId",
                "close web01",
            ],
            ..web
        },
        Restart {
            name: "through sudo",
            target: 1,
            opens: &[LINUX, ROOT, LINUX, ROOT],
            requests: &[
                "open ssh",
                "open sudo via web01",
                "web01-root bootId",
                "web01-root reboot",
                "sleep 5",
                "open ssh",
                "open sudo via web01",
                "sleep 5",
                "web01-root bootId",
                "close web01-root",
                "close web01",
            ],
            ..web
        },
        Restart {
            name: "a session through the target is opened again",
            before: true,
            opens: &[LINUX, ROOT, LINUX, ROOT],
            requests: &[
                "open ssh",
                "open sudo via web01",
                "web01-root exec",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "web01 bootId",
                "open sudo via web01",
                "close web01-root",
                "close web01",
            ],
            ..web
        },
        Restart {
            name: "a session through the target that cannot be opened again",
            before: true,
            opens: &[
                LINUX,
                ROOT,
                LINUX,
                r#"{"machine":"web01-root","failure":{"code":"RCL5305"}}"#,
            ],
            requests: &[
                "open ssh",
                "open sudo via web01",
                "web01-root exec",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "web01 bootId",
                "open sudo via web01",
                "close web01",
            ],
            result: "\"failed\" \"unknown\" changed true",
            error: Some(Code::ELEVATION_FAILED),
            ..web
        },
        Restart {
            name: "the old boot id until the deadline",
            timeout: Some(12 * SECOND),
            boots: &[ID_1, ID_1],
            requests: &[
                "open ssh",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "web01 bootId",
                "sleep 2",
                "close web01",
            ],
            result: UNKNOWN,
            error: Some(Code::TIMEOUT),
            ..web
        },
        Restart {
            name: "a cancellation",
            cancel_at: Some(7 * SECOND),
            boots: &[ID_1],
            requests: &[
                "open ssh",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
                "sleep 5",
                "close web01",
            ],
            result: UNKNOWN,
            error: Some(Code::CANCELED),
            ..web
        },
        Restart {
            name: "a machine with another key",
            opens: &[LINUX, r#"{"machine":"web01","failure":{"code":"RCL5302"}}"#],
            boots: &[ID_1],
            requests: &[
                "open ssh",
                "web01 bootId",
                "web01 reboot",
                "sleep 5",
                "open ssh",
            ],
            result: UNKNOWN,
            error: Some(Code::HOST_KEY_REJECTED),
            ..web
        },
        Restart {
            name: "a connection lost before the reboot starts",
            opens: &[LINUX],
            boots: &[LOST],
            requests: &["open ssh", "web01 bootId"],
            result: "\"failed\" \"unknown\" changed false",
            error: Some(Code::CONNECTION_LOST),
            ..web
        },
        Restart {
            name: "a reboot that the machine refuses",
            answer: r#"{"failure":{"code":"RCL5006"}}"#,
            opens: &[LINUX],
            boots: &[ID_1],
            requests: &["open ssh", "web01 bootId", "web01 reboot", "close web01"],
            result: UNKNOWN,
            error: Some(Code::OPERATION_FAILED),
            ..web
        },
        web,
    ];
    for r in rows {
        let mut steps = vec![bind(0, 1, &SSH, &deploy()), bind(1, 2, &SUDO, &[])];
        if r.before {
            steps.push(Step::Invoke(on(1, 3, "true")));
        }
        let mut reboot = Invocation::new(&REBOOT, at(4))
            .target(row(r.target))
            .policy(Policy::Attempts, lit(at(4), Value::int(2)));
        if let Some(timeout) = r.timeout {
            reboot = reboot.policy(Policy::Timeout, lit(at(4), Value::duration(timeout)));
        }
        steps.push(Step::Invoke(reboot));
        let p = with_sessions(
            vec![
                self::web(),
                SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
            ],
            steps,
        );
        let mut world = vec![entry("reboot", "{}", r.answer).on(if r.target == 0 {
            "web01"
        } else {
            "web01-root"
        })];
        if r.before {
            world.push(entry("exec", r#"{"cmd":["true"]}"#, DONE).on("web01-root"));
        }
        let (world, harness) = start(Case {
            world,
            cancel_at: r.cancel_at,
            opens: r.opens.to_vec(),
            boots: r.boots.to_vec(),
            ..Case::default()
        });
        let mut sink = Rebooted::default();
        let result = run_into(&p, &world, &Run, &mut sink);
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!(t.error, None, "{}", r.name);
        assert_eq!(error_code(&result), r.error, "{}", r.name);
        assert_eq!(short(&t.requests), r.requests, "{}", r.name);
        let machine = if r.target == 0 { "web01" } else { "web01-root" };
        assert_eq!(
            sink.0,
            [format!("started on {machine}"), r.result.to_owned()],
            "{}",
            r.name
        );
    }
}

/// `reboot` asks for a restart of the machine of the program, also through a
/// `sudo`, and opens no session. A dry run leaves it out: it reads no boot id and
/// opens no session (operations.md, section 5.3).
#[test]
fn a_reboot_of_the_machine_of_the_program_is_a_request() {
    let sudo = || SessionRow::new(SessionKind::Undeclared, "sudo", Some(&SUDO));
    let rows: [(Vec<SessionRow>, &str); 2] = [(vec![], "local"), (vec![sudo()], "-")];
    for (sessions, machine) in rows {
        let through = !sessions.is_empty();
        let mut reboot = Invocation::new(&REBOOT, at(1));
        if through {
            reboot = reboot.target(row(0));
        }
        let p = with_sessions(sessions, vec![Step::Invoke(reboot)]);
        let (world, harness) = start(Case::default());
        let mut sink = Rebooted::default();
        let result = run_into(&p, &world, &Run, &mut sink);
        drop(world);
        let t = harness.join().unwrap();
        assert_eq!(error_code(&result), Some(Code::RESTART_NEEDED), "{machine}");
        assert_eq!(t.requests, [""; 0], "{machine}");
        assert_eq!(
            sink.0,
            [
                format!("started on {machine}"),
                "\"failed\" \"notStarted\" changed false".to_owned()
            ]
        );
    }
    let p = with_sessions(
        vec![web()],
        vec![
            bind(0, 1, &SSH, &deploy()),
            Step::Invoke(Invocation::new(&REBOOT, at(2)).target(row(0))),
        ],
    );
    let (world, harness) = start(Case::default());
    let result = run_as(&p, &world, &DryRun);
    drop(world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(harness.join().unwrap().requests, [""; 0]);
}

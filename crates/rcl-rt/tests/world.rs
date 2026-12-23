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
use std::thread::JoinHandle;

use common::{Recorder, SECOND, at, lit, program, seq, strs, var};
use rcl_rt::Code;
use rcl_rt::cli::{Parameter, secrets};
use rcl_rt::clock::{Cancellation, Clock};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{ELEMENT_SLOT, Env, Expr, Invocation, Policy, Program, RunInfo, RunResult};
use rcl_rt::engine::{Operation, Sequence, Settings, Step};
use rcl_rt::event::RunStatus;
use rcl_rt::host::Progress;
use rcl_rt::op::{
    EXEC, FS_BYTES, FS_READ, HTTP_CHECK, HTTP_GET, HTTP_POST, HTTP_PUT, NET_DOWNLOAD, NET_UPLOAD,
    PROMPT_SECRET, RANDOM_STRING,
};
use rcl_rt::value::json::{self, Json};
use rcl_rt::value::{Type, Value, notation};
use rcl_rt::world::World;

/// An entry of `world`: the operation of a call on `local`, the arguments
/// that it must have as a JSON object, and the answer of the harness.
struct Entry {
    operation: &'static str,
    args: &'static str,
    answer: &'static str,
}

fn entry(operation: &'static str, args: &'static str, answer: &'static str) -> Entry {
    Entry {
        operation,
        args,
        answer,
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
    text(request, "machine") == "local"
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
    let local = world.machine("local");
    let terminal = world.terminal();
    let mut sink = Recorder::default();
    let mut env = Env {
        clock: world.clock(),
        sink: &mut sink,
        mode,
        target: &local,
        provider: &rcl_rt::session::Direct::default(),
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
        (error.code, error.message.as_str()),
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
    let values = secrets::obtain(&params, &[], &world.secrets()).unwrap();
    let values: Vec<String> = values.iter().map(|(_, v)| notation::write(v)).collect();
    assert_eq!(values, [r#""s3cr3t""#, r#"{"$bytes":"AP8Q"}"#]);
    let errors = secrets::obtain(
        &[Parameter::secret("gone", Type::String)],
        &[],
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

/// An opening whose machine reports another kernel than the profile fails
/// with RCL5307 and sends no `close`; an opening that succeeds names its
/// machine, and a failure of the harness is the failure of the try.
#[test]
fn open_compares_the_kernel() {
    let (world, harness) = start(Case {
        opens: vec![
            r#"{"machine":"web01","kernel":"Darwin"}"#,
            r#"{"machine":"web01","kernel":"Linux"}"#,
            r#"{"failure":{"code":"RCL5301"}}"#,
        ],
        ..Case::default()
    });
    let settings = [("host", Value::str("web01")), ("port", Value::MISSING)];
    let open = |kernel| world.open("ssh", &settings, "local", kernel);
    let failure = open(Some("Linux")).unwrap_err();
    assert_eq!(
        (failure.code, failure.progress),
        (Code::SYSTEM_MISMATCH, Progress::NotStarted)
    );
    for part in ["web01", "Darwin", "Linux"] {
        assert!(failure.message.contains(part), "{}", failure.message);
    }
    let machine = open(Some("Linux")).unwrap();
    assert_eq!(rcl_rt::host::Machine::name(&machine), "web01");
    world.close("web01").unwrap();
    let failure = open(None).unwrap_err();
    assert_eq!(
        (failure.code, failure.progress),
        (Code::HOST_UNREACHABLE, Progress::NotStarted)
    );
    drop(machine);
    drop(world);
    let t = harness.join().unwrap();
    let opening = r#"{"request":"open","type":"ssh","settings":{"host":"web01"},"via":"local"}"#;
    assert_eq!(
        t.requests,
        [
            opening,
            opening,
            r#"{"request":"close","machine":"web01"}"#,
            opening
        ]
    );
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

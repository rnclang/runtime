//! Dry runs (dry-run.md): which operations are performed, compared or left
//! out, unknown values, the states of a step, failures after left-out work,
//! and the handlers that would run or may run.
//!
//! The scenarios follow the cases of conformance/run/dry-run.yaml that need
//! only the operations of this runtime. A machine answers the calls that a
//! dry run makes and fails every other one, so an engine that changes
//! something fails the test. An expression that reads an unknown value
//! returns Unknown, as a generated function returns the status 2.

use std::io::Read;
use std::sync::{Arc, Mutex};

use rcl_rt::clock::{ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{
    Env, Expr, Frame, Invocation, Policy, Program, RESULT_SLOT, RunResult, Scenario, Sequence,
    Settings, Step, Stop,
};
use rcl_rt::event::{Event, Position, RunStatus, Sink, StepState};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{
    ExecRequest, ExecResult, Failure, FileInfo, FileKind, Machine, Progress, Stream,
};
use rcl_rt::op::{EXEC, FILE, FS_READ, MESSAGE};
use rcl_rt::value::{Kind, Value, notation};
use rcl_rt::{Code, Pos};

/// A file of the world: its mode and its content, or the failure of every
/// call on it.
type File = Result<(u32, &'static str), Code>;

/// A machine whose processes come from a script and whose files answer
/// `stat` and `read`. Every other call fails the test.
struct World {
    exec: Scripted,
    files: Vec<(&'static str, File)>,
    calls: Mutex<Vec<String>>,
}

impl World {
    fn new(exec: Vec<ExecEntry>) -> World {
        World {
            exec: Scripted::new("local", exec),
            files: Vec::new(),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// A file with a mode and a content, or a failure of every call on it.
    fn file(mut self, path: &'static str, file: File) -> World {
        self.files.push((path, file));
        self
    }

    fn find(&self, call: &str, path: &str) -> Option<Result<(u32, &'static str), Failure>> {
        self.calls.lock().unwrap().push(format!("{call} {path}"));
        let (_, file) = self.files.iter().find(|(p, _)| *p == path)?;
        Some(file.map_err(|code| Failure::new(code, Progress::NotStarted, "scripted")))
    }
}

impl Machine for World {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("exec {}", request.cmd.join(" ")));
        self.exec.exec(request, watch, output)
    }

    fn stat(&self, path: &str) -> Result<Option<FileInfo>, Failure> {
        match self.find("stat", path) {
            None => Ok(None),
            Some(file) => {
                let (mode, content) = file?;
                Ok(Some(FileInfo {
                    name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                    path: path.to_owned(),
                    kind: FileKind::File,
                    size: content.len() as u64,
                    modified: 1_767_225_600,
                    mode,
                }))
            }
        }
    }

    fn read(&self, path: &str) -> Result<Box<dyn Read + Send>, Failure> {
        match self.find("read", path) {
            None => Err(Failure::new(
                Code::FILE_NOT_FOUND,
                Progress::NotStarted,
                "no such file",
            )),
            Some(file) => Ok(Box::new(file?.1.as_bytes())),
        }
    }
}

/// The end of a step as a conformance case compares it: the operation or
/// the handler, the position, the machine, the arguments of its start, its
/// state, `changed`, the diff and the failure that a dry run let pass.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Call {
    operation: String,
    at: String,
    machine: Option<String>,
    args: String,
    state: Option<StepState>,
    status: String,
    changed: String,
    title: Option<String>,
    diff: Option<(Option<String>, String)>,
    failure: Option<String>,
}

#[derive(Default)]
struct Recorder {
    /// The arguments of the last start at each position.
    started: Vec<(String, String)>,
    calls: Vec<Call>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Started { step, args, .. } => {
                let args: Vec<String> = args
                    .iter()
                    .filter(|(_, v)| !v.is_missing())
                    .map(|(n, v)| format!("{n}={}", notation::write(v)))
                    .collect();
                self.started.push((step.at.to_string(), args.join(" ")));
            }
            Event::Finished {
                step, result, dry, ..
            } => {
                let at = step.at.to_string();
                let args = self
                    .started
                    .iter()
                    .rev()
                    .find(|(a, _)| *a == at)
                    .map(|(_, args)| args.clone())
                    .unwrap_or_default();
                let field = |name: &str| {
                    result
                        .as_record()
                        .and_then(|r| r.field(name))
                        .map_or_else(|| notation::write(result), notation::write)
                };
                self.calls.push(Call {
                    operation: step.operation.to_owned(),
                    at: at
                        .rsplit_once(':')
                        .map_or(at.clone(), |(a, _)| a.to_owned()),
                    machine: step.machine.map(str::to_owned),
                    args,
                    state: dry.state,
                    status: field("status"),
                    changed: field("changed"),
                    title: step.title.map(str::to_owned),
                    diff: dry.diff.map(|d| (d.before.clone(), d.after.clone())),
                    failure: dry.failure.map(|e| {
                        notation::write(e.as_record().and_then(|r| r.field("code")).unwrap())
                    }),
                });
            }
            Event::Handler { name, state, .. } => self.calls.push(Call {
                operation: format!("handler {name}"),
                at: String::new(),
                machine: None,
                args: String::new(),
                state: (*state == "unknown").then_some(StepState::Unknown),
                status: (*state).to_owned(),
                changed: String::new(),
                title: None,
                diff: None,
                failure: None,
            }),
            _ => {}
        }
    }
}

/// The position of a line of main.rcl.
fn at(line: u32) -> Pos {
    Pos(line - 1)
}

fn lit(line: u32, v: Value) -> Expr {
    Expr::new(at(line), move |_, _| Ok(v.clone()))
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

/// Reads a value as a generated function does: an unknown value ends the
/// expression with Unknown.
fn known(v: &Value) -> Result<Value, Stop> {
    if v.kind() == Kind::Unknown {
        Err(Stop::Unknown)
    } else {
        Ok(v.clone())
    }
}

/// The field `name` of the result in `slot` of the frame `depth` out.
fn field_of(frame: &Frame<'_>, depth: usize, slot: usize, name: &str) -> Result<Value, Stop> {
    let result = known(frame.get(depth, slot))?;
    known(result.as_record().and_then(|r| r.field(name)).unwrap())
}

fn exec(line: u32, cmd: &[&str]) -> Invocation {
    Invocation::new(&EXEC, at(line))
        .arg("cmd", lit(line, strs(cmd)))
        .unwrap()
}

fn message(line: u32, text: Expr) -> Invocation {
    Invocation::new(&MESSAGE, at(line))
        .arg("text", text)
        .unwrap()
}

fn file(line: u32, path: &str, content: &str) -> Invocation {
    Invocation::new(&FILE, at(line))
        .arg("path", lit(line, Value::str(path)))
        .unwrap()
        .arg("content", lit(line, Value::str(content)))
        .unwrap()
}

fn program(seq: Sequence) -> Program {
    Program {
        positions: (1..=30).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq,
        },
    }
}

fn run_in(p: &Program, world: &World, mode: &dyn Mode) -> (RunResult, Vec<Call>) {
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode,
        target: world,
        provider: &rcl_rt::session::Direct,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = rcl_rt::engine::run(p, &mut env, vec![]);
    (result, sink.calls)
}

/// Makes a dry run, and checks that the machine answered every call that
/// it expects and no other.
fn dry(p: &Program, world: &World) -> (RunResult, Vec<Call>) {
    let (result, calls) = run_in(p, world, &DryRun);
    assert!(
        world.exec.unused().is_empty(),
        "a scripted process did not run"
    );
    (result, calls)
}

/// A call that a test expects, with the fields that it compares.
struct Want {
    operation: &'static str,
    at: &'static str,
    machine: bool,
    state: Option<StepState>,
    changed: Option<&'static str>,
}

const PERFORMED: Option<StepState> = None;
const PLANNED: Option<StepState> = Some(StepState::Planned);
const UNKNOWN: Option<StepState> = Some(StepState::Unknown);

fn want(
    operation: &'static str,
    at: &'static str,
    machine: bool,
    state: Option<StepState>,
) -> Want {
    Want {
        operation,
        at,
        machine,
        state,
        changed: None,
    }
}

impl Want {
    fn changed(mut self, changed: &'static str) -> Want {
        self.changed = Some(changed);
        self
    }
}

fn check(calls: &[Call], wants: &[Want]) {
    let got: Vec<String> = calls
        .iter()
        .map(|c| {
            format!(
                "{} {} {:?} {:?}",
                c.operation,
                c.at,
                c.machine.is_some(),
                c.state
            )
        })
        .collect();
    let expected: Vec<String> = wants
        .iter()
        .map(|w| format!("{} {} {:?} {:?}", w.operation, w.at, w.machine, w.state))
        .collect();
    assert_eq!(got, expected, "{calls:#?}");
    for (c, w) in calls.iter().zip(wants) {
        if let Some(changed) = w.changed {
            assert_eq!(c.changed, changed, "changed of {} at {}", c.operation, c.at);
        }
    }
}

const UNKNOWN_VALUE: &str = r#"{"$unknown":true}"#;

#[test]
fn a_process_is_left_out_and_a_guard_that_reads_its_result_is_unknown() {
    // exec ["cat", "/etc/hostname"] as name:     # slot 0
    //     readOnly: true
    // exec ["make", "install"] as build          # slot 1
    // exec ["notify", "done"]:
    //     when: build.stdout != ""
    // message "built on $(trim(name.stdout))"
    // output: build.exitCode
    let p = program(
        Sequence::new(
            2,
            vec![
                Step::Invoke(
                    exec(1, &["cat", "/etc/hostname"])
                        .arg("readOnly", lit(2, Value::TRUE))
                        .unwrap()
                        .slot(0),
                ),
                Step::Invoke(exec(4, &["make", "install"]).slot(1)),
                Step::Invoke(exec(6, &["notify", "done"]).guard(Expr::new(at(7), |_, f| {
                    let out = field_of(f, 1, 1, "stdout")?;
                    Ok(Value::bool(out.as_str() != Some("")))
                }))),
                Step::Invoke(message(
                    9,
                    Expr::new(at(9), |_, f| {
                        let out = field_of(f, 1, 0, "stdout")?;
                        let host = out.as_str().unwrap_or_default().trim().to_owned();
                        Ok(Value::str(&format!("built on {host}")))
                    }),
                )),
            ],
        )
        .output(Expr::new(at(11), |_, f| field_of(f, 0, 1, "exitCode"))),
    );
    let world = World::new(vec![ExecEntry::exit(
        &["cat", "/etc/hostname"],
        0,
        "web1\n",
        "",
    )]);
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(result.output, Some(Value::UNKNOWN));
    check(
        &calls,
        &[
            want("exec", "main.rcl:1", true, PERFORMED),
            want("exec", "main.rcl:4", false, PLANNED).changed("null"),
            want("exec", "main.rcl:6", false, UNKNOWN),
            want("message", "main.rcl:9", false, PERFORMED),
        ],
    );
    assert_eq!(calls[1].args, r#"cmd=["make","install"]"#);
    assert_eq!(calls[3].args, r#"text="built on web1""#);
    assert_eq!(world.calls.lock().unwrap().len(), 1);
}

#[test]
fn a_step_that_was_left_out_counts_as_a_success() {
    // exec ["install.sh"] as install:            # slot 0
    //     policy:
    //         changedWhen: true
    // exec ["cleanup.sh"]:
    //     when: install.changed ?? false
    // exec ["rollback.sh"]:
    //     when: install.failed
    let p = program(Sequence::new(
        1,
        vec![
            Step::Invoke(
                exec(1, &["install.sh"])
                    .policy(Policy::ChangedWhen, lit(3, Value::TRUE))
                    .slot(0),
            ),
            Step::Invoke(exec(5, &["cleanup.sh"]).guard(Expr::new(at(6), |_, f| {
                let changed = field_of(f, 1, 0, "changed")?;
                Ok(if changed.is_null() {
                    Value::FALSE
                } else {
                    changed
                })
            }))),
            Step::Invoke(
                exec(8, &["rollback.sh"])
                    .guard(Expr::new(at(9), |_, f| field_of(f, 1, 0, "failed"))),
            ),
        ],
    ));
    let (result, calls) = dry(&p, &World::new(vec![]));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[
            want("exec", "main.rcl:1", false, PLANNED).changed("true"),
            want("exec", "main.rcl:5", false, PLANNED).changed("null"),
            want("exec", "main.rcl:8", true, PERFORMED),
        ],
    );
    assert_eq!(calls[0].status, r#""success""#);
    assert_eq!(calls[2].status, r#""skipped""#);
}

#[test]
fn file_compares_and_reports_the_two_texts() {
    // file "/etc/app/new.conf" as new: content: "a\n"
    // file "/etc/app/same.conf" as same: content: "b\n", mode: 0o644
    // file "/etc/app/old.conf" as old: content: "c\n"
    // output: [new.changed, same.changed, old.changed]
    let p = program(
        Sequence::new(
            3,
            vec![
                Step::Invoke(file(1, "/etc/app/new.conf", "a\n").slot(0)),
                Step::Invoke(
                    file(4, "/etc/app/same.conf", "b\n")
                        .arg("mode", lit(6, Value::int(0o644)))
                        .unwrap()
                        .slot(1),
                ),
                Step::Invoke(file(8, "/etc/app/old.conf", "c\n").slot(2)),
            ],
        )
        .output(Expr::new(at(11), |_, f| {
            let changed: Result<Vec<Value>, Stop> =
                (0..3).map(|slot| field_of(f, 0, slot, "changed")).collect();
            Ok(Value::list(changed?))
        })),
    );
    let world = World::new(vec![])
        .file("/etc/app/same.conf", Ok((0o644, "b\n")))
        .file("/etc/app/old.conf", Ok((0o600, "x\n")));
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        result.output.as_ref().map(notation::write).as_deref(),
        Some("[true,false,true]")
    );
    check(
        &calls,
        &[
            want("file", "main.rcl:1", true, PLANNED).changed("true"),
            want("file", "main.rcl:4", true, PERFORMED).changed("false"),
            want("file", "main.rcl:8", true, PLANNED).changed("true"),
        ],
    );
    assert_eq!(calls[0].diff, Some((None, "a\n".to_owned())));
    assert_eq!(calls[1].diff, None);
    assert_eq!(
        calls[2].diff,
        Some((Some("x\n".to_owned()), "c\n".to_owned()))
    );
    // Only reads reached the machine.
    assert_eq!(
        *world.calls.lock().unwrap(),
        [
            "stat /etc/app/new.conf",
            "stat /etc/app/same.conf",
            "read /etc/app/same.conf",
            "stat /etc/app/old.conf",
            "read /etc/app/old.conf",
        ]
    );
}

#[test]
fn sensitive_content_has_no_diff() {
    // secret token: string
    // file "/etc/app/token": content: token
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::new(&FILE, at(3))
                .arg("path", lit(3, Value::str("/etc/app/token")))
                .unwrap()
                .arg(
                    "content",
                    lit(4, Value::str("s3cr3t")).level(rcl_rt::engine::Level::Sensitive),
                )
                .unwrap(),
        )],
    ));
    let world = World::new(vec![]).file("/etc/app/token", Ok((0o600, "old\n")));
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[want("file", "main.rcl:3", true, PLANNED).changed("true")],
    );
    assert_eq!(calls[0].diff, None);
    assert!(!calls[0].args.contains("s3cr3t"), "{}", calls[0].args);
}

#[test]
fn a_handler_that_would_run_and_a_handler_that_may_run() {
    // handler reload: exec ["nginx", "-s", "reload"]
    // handler restart: exec ["systemctl", "restart", "app"]
    // file "/etc/nginx/nginx.conf": content: ..., notify: reload
    // exec ["migrate"]: notify: restart, changedWhen: result.stdout != ""
    let reload = Arc::new(Sequence::new(
        0,
        vec![Step::Invoke(exec(2, &["nginx", "-s", "reload"]))],
    ));
    let restart = Arc::new(Sequence::new(
        0,
        vec![Step::Invoke(exec(5, &["systemctl", "restart", "app"]))],
    ));
    let p = program(
        Sequence::new(
            0,
            vec![
                Step::Invoke(
                    file(7, "/etc/nginx/nginx.conf", "worker_processes 2;\n").notify(0, 0),
                ),
                Step::Invoke(exec(11, &["migrate"]).notify(0, 1).policy(
                    Policy::ChangedWhen,
                    Expr::new(at(15), |_, f| {
                        let out = field_of(f, 0, RESULT_SLOT, "stdout")?;
                        Ok(Value::bool(out.as_str() != Some("")))
                    }),
                )),
            ],
        )
        .handler("reload", at(1), reload)
        .handler("restart", at(4), restart),
    );
    let world = World::new(vec![]).file(
        "/etc/nginx/nginx.conf",
        Ok((0o644, "worker_processes 1;\n")),
    );
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[
            want("file", "main.rcl:7", true, PLANNED).changed("true"),
            want("exec", "main.rcl:11", false, PLANNED).changed(UNKNOWN_VALUE),
            want("exec", "main.rcl:2", false, PLANNED).changed("null"),
            want("handler restart", "", false, UNKNOWN),
        ],
    );
    assert_eq!(
        calls[0].diff,
        Some((
            Some("worker_processes 1;\n".to_owned()),
            "worker_processes 2;\n".to_owned()
        ))
    );
}

#[test]
fn a_read_that_fails_after_left_out_work_does_not_fail_the_dry_run() {
    // exec ["tar", "-xzf", "app.tgz", "-C", "/opt/app"]
    // fs.read "/opt/app/VERSION" as version      # slot 0
    // message "version $(trim(version.output))"
    let p = program(Sequence::new(
        1,
        vec![
            Step::Invoke(exec(1, &["tar", "-xzf", "app.tgz", "-C", "/opt/app"])),
            Step::Invoke(
                Invocation::new(&FS_READ, at(3))
                    .arg("path", lit(3, Value::str("/opt/app/VERSION")))
                    .unwrap()
                    .slot(0),
            ),
            Step::Invoke(message(
                5,
                Expr::new(at(5), |_, f| {
                    let v = field_of(f, 1, 0, "output")?;
                    Ok(Value::str(&format!(
                        "version {}",
                        v.as_str().unwrap_or_default().trim()
                    )))
                }),
            )),
        ],
    ));
    let world = World::new(vec![]).file("/opt/app/VERSION", Err(Code::FILE_NOT_FOUND));
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[
            want("exec", "main.rcl:1", false, PLANNED).changed("null"),
            want("fs.read", "main.rcl:3", true, PLANNED).changed("false"),
            want("message", "main.rcl:5", false, PLANNED),
        ],
    );
    assert_eq!(calls[1].failure.as_deref(), Some(r#""RCL5201""#));
    assert_eq!(calls[1].status, r#""success""#);
    assert_eq!(calls[2].args, format!("text={UNKNOWN_VALUE}"));
    // The read was tried once.
    assert_eq!(*world.calls.lock().unwrap(), ["read /opt/app/VERSION"]);
}

#[test]
fn a_read_that_fails_before_any_left_out_work_fails_the_dry_run() {
    // fs.read "/etc/app.conf" as conf            # slot 0
    // exec ["restart", conf.output]
    let p = program(Sequence::new(
        1,
        vec![
            Step::Invoke(
                Invocation::new(&FS_READ, at(1))
                    .arg("path", lit(1, Value::str("/etc/app.conf")))
                    .unwrap()
                    .policy(Policy::Attempts, lit(2, Value::int(3)))
                    .slot(0),
            ),
            Step::Invoke(
                Invocation::new(&EXEC, at(3))
                    .arg(
                        "cmd",
                        Expr::new(at(3), |_, f| {
                            Ok(Value::list(vec![
                                Value::str("restart"),
                                field_of(f, 1, 0, "output")?,
                            ]))
                        }),
                    )
                    .unwrap(),
            ),
        ],
    ));
    let world = World::new(vec![]).file("/etc/app.conf", Err(Code::FILE_NOT_FOUND));
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Failed);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::FILE_NOT_FOUND);
    assert_eq!(error.at.unwrap().to_string(), "main.rcl:1:1");
    check(&calls, &[want("fs.read", "main.rcl:1", true, PERFORMED)]);
    // Its policy tried it three times, as in a run.
    assert_eq!(world.calls.lock().unwrap().len(), 3);
}

#[test]
fn an_unknown_value_at_each_place() {
    // exec ["build"] as b                         # slot 0, left out
    // group: title: b.stdout, steps: [message "inside"]
    // exec ["deploy"]: timeout: b.stdout         # unknown policy
    // ping each b.stdout                          # unknown collection
    // exec ["probe"]: readOnly: true, env: b.stdout, workdir: ""
    let deeper = |line: u32| Expr::new(at(line), |_, f| field_of(f, 1, 0, "stdout"));
    let group = Arc::new(Sequence::new(
        0,
        vec![Step::Invoke(message(4, lit(4, Value::str("inside"))))],
    ));
    let p = program(Sequence::new(
        1,
        vec![
            Step::Invoke(exec(1, &["build"]).slot(0)),
            Step::Invoke(Invocation::group(group, at(3)).title(deeper(3))),
            Step::Invoke(exec(6, &["deploy"]).policy(Policy::Timeout, deeper(7))),
            Step::Invoke(message(9, lit(9, Value::str("each"))).each(deeper(9))),
            Step::Invoke(
                exec(11, &["probe"])
                    .arg("readOnly", lit(11, Value::TRUE))
                    .unwrap()
                    .arg("env", deeper(12))
                    .unwrap()
                    .arg("workdir", lit(13, Value::str("")))
                    .unwrap(),
            ),
        ],
    ));
    let (result, calls) = dry(&p, &World::new(vec![]));
    // The known limit is tested, also next to an unknown argument.
    assert_eq!(result.status, RunStatus::Failed);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::INVALID_ARGUMENT, "{}", error.message);
    assert_eq!(error.at.unwrap().to_string(), "main.rcl:13:1");
    check(
        &calls,
        &[
            want("exec", "main.rcl:1", false, PLANNED),
            want("message", "main.rcl:4", false, PERFORMED),
            want("group", "main.rcl:3", false, PERFORMED),
            want("exec", "main.rcl:6", false, PLANNED),
            want("message", "main.rcl:9", false, UNKNOWN),
            want("exec", "main.rcl:11", true, PERFORMED),
        ],
    );
    // An unknown title leaves the group without one.
    assert_eq!(calls[2].title, None);
    assert_eq!(calls[4].changed, UNKNOWN_VALUE);
}

#[test]
fn a_group_with_planned_work_is_planned_and_its_hooks_follow_it() {
    // group:
    //     exec ["install"]
    //     on failure: message "failed"
    //     always: fs.read "/etc/state"
    let steps = Arc::new(Sequence::new(0, vec![Step::Invoke(exec(2, &["install"]))]));
    let failed = Arc::new(Sequence::new(
        0,
        vec![Step::Invoke(message(4, lit(4, Value::str("failed"))))],
    ));
    let always = Arc::new(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::new(&FS_READ, at(6))
                .arg("path", lit(6, Value::str("/etc/state")))
                .unwrap(),
        )],
    ));
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::group(steps, at(1))
                .title(lit(1, Value::str("Install")))
                .on_failure(failed)
                .always(always),
        )],
    ));
    let world = World::new(vec![]).file("/etc/state", Err(Code::FILE_NOT_FOUND));
    let (result, calls) = dry(&p, &world);
    // The read in `always` follows the planned group, so its failure
    // passes.
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[
            want("exec", "main.rcl:2", false, PLANNED),
            want("fs.read", "main.rcl:6", true, PLANNED),
            want("group", "main.rcl:1", false, PLANNED).changed("null"),
        ],
    );
    assert_eq!(calls[1].failure.as_deref(), Some(r#""RCL5201""#));
}

#[test]
fn a_run_performs_what_a_dry_run_leaves_out() {
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(exec(1, &["make", "install"]))],
    ));
    let world = World::new(vec![ExecEntry::exit(&["make", "install"], 0, "", "")]);
    let (result, calls) = run_in(&p, &world, &Run);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[want("exec", "main.rcl:1", true, PERFORMED).changed("null")],
    );
}

#[test]
fn an_iteration_in_the_state_unknown_makes_the_repeated_step_unknown() {
    // exec ["build"] as b                         # slot 0, left out
    // message element as m:                       # slot 1
    //     each: ["a", "b"]
    //     when: element == "a" or b.stdout != ""
    // output: m
    let p = program(
        Sequence::new(
            2,
            vec![
                Step::Invoke(exec(1, &["build"]).slot(0)),
                Step::Invoke(
                    message(3, Expr::new(at(3), |_, f| Ok(f.get(0, 1).clone())))
                        .each(lit(4, strs(&["a", "b"])))
                        .guard(Expr::new(at(5), |_, f| {
                            if f.get(0, 1).as_str() == Some("a") {
                                return Ok(Value::TRUE);
                            }
                            let out = field_of(f, 1, 0, "stdout")?;
                            Ok(Value::bool(out.as_str() != Some("")))
                        }))
                        .slot(1),
                ),
            ],
        )
        .output(Expr::new(at(7), |_, f| Ok(f.get(0, 1).clone()))),
    );
    let (result, calls) = dry(&p, &World::new(vec![]));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[
            want("exec", "main.rcl:1", false, PLANNED),
            want("message", "main.rcl:3", false, PERFORMED),
            want("message", "main.rcl:3", false, UNKNOWN),
        ],
    );
    let output = result.output.unwrap();
    let r = output.as_record().unwrap();
    for name in [
        "status",
        "outcome",
        "succeeded",
        "skipped",
        "attempts",
        "changed",
    ] {
        assert_eq!(r.field(name), Some(&Value::UNKNOWN), "{name}");
    }
    assert_eq!(r.field("failed"), Some(&Value::FALSE));
    let iterations = r.field("iterations").and_then(Value::as_list).unwrap();
    assert_eq!(iterations[1], Value::UNKNOWN);
}

#[test]
fn the_command_line_makes_a_dry_run_that_writes_no_output() {
    use rcl_rt::cli::{self, secrets};
    use rcl_rt::event::text::Style;

    // exec ["make", "install"] as build; output: "done"
    let p = program(
        Sequence::new(1, vec![Step::Invoke(exec(1, &["make", "install"]).slot(0))])
            .output(lit(2, Value::str("done"))),
    );
    for (argv, status, stdout) in [
        (&["--dry-run"][..], 0, ""),
        (&[][..], 0, "\"done\"\n"),
        (&["--dry-run=yes"][..], 2, ""),
    ] {
        let world = World::new(vec![ExecEntry::exit(&["make", "install"], 0, "", "")]);
        let argv: Vec<std::ffi::OsString> = argv.iter().map(Into::into).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let got = cli::run_with(
            "deploy",
            &p,
            &[],
            &argv,
            &world,
            &secrets::System,
            &mut out,
            &mut err,
            Style::default(),
        );
        let err = String::from_utf8_lossy(&err);
        assert_eq!(got, status, "{argv:?}: {err}");
        assert_eq!(String::from_utf8_lossy(&out), stdout, "{argv:?}");
        // A dry run leaves the process out.
        let ran = world.exec.unused().is_empty();
        assert_eq!(ran, argv.is_empty(), "{argv:?}");
    }
}

#[test]
fn a_dry_run_makes_the_path_check_of_a_process() {
    // exec ["tar", "-xzf", "app.tgz", "-C", "/opt/app"]:
    //     creates: "/opt/app/bin/app"
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            exec(1, &["tar", "-xzf", "app.tgz", "-C", "/opt/app"])
                .arg("creates", lit(2, Value::str("/opt/app/bin/app")))
                .unwrap(),
        )],
    ));
    // The path exists: the process is skipped.
    let world = World::new(vec![]).file("/opt/app/bin/app", Ok((0o755, "app")));
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(&calls, &[want("exec", "main.rcl:1", true, PERFORMED)]);
    assert_eq!(calls[0].status, r#""skipped""#);
    // Nothing is there: the process is planned, on the machine that the
    // check read.
    let world = World::new(vec![]);
    let (result, calls) = dry(&p, &world);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    check(
        &calls,
        &[want("exec", "main.rcl:1", true, PLANNED).changed("null")],
    );
    assert_eq!(*world.calls.lock().unwrap(), ["stat /opt/app/bin/app"]);
}

#[test]
fn a_case_of_a_dry_run_writes_its_unknown_output() {
    use rcl_rt::cli::{case, secrets};
    use rcl_rt::event::text::Style;

    // exec ["make", "install"] as build; output: build.exitCode
    let load = |_: usize| {
        let p = program(
            Sequence::new(1, vec![Step::Invoke(exec(1, &["make", "install"]).slot(0))])
                .output(Expr::new(at(2), |_, f| field_of(f, 0, 0, "exitCode"))),
        );
        (p, Vec::new())
    };
    let world = World::new(vec![]);
    let argv: Vec<std::ffi::OsString> = vec!["--dry-run".into()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = case::run_with(
        "cases",
        1,
        &load,
        &argv,
        &mut r#"{"case": 0, "args": {}}"#.as_bytes(),
        &world,
        &secrets::System,
        &mut out,
        &mut err,
        Style::default(),
    );
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&err));
    assert_eq!(String::from_utf8_lossy(&out), format!("{UNKNOWN_VALUE}\n"));
    assert!(world.calls.lock().unwrap().is_empty());
}

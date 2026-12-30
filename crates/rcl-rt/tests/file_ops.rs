//! The operations on files: `fs.read`, `fs.bytes`, `fs.stat`, `fs.list`,
//! `file`, `directory` and `link` (operations.md, chapter 4).
//!
//! A scripted machine answers each call on files. The rows follow the run
//! cases of conformance/run/files.yaml and recovery.yaml: what reaches the
//! machine, and what the operation makes of its answer. The dry-run rows
//! call the compare function of an operation, as the cases with `dryRun`
//! of files.yaml, dry-run.yaml, dry-run-operations.yaml and recovery.yaml
//! show it.

use std::io::Read;
use std::sync::Mutex;

use rcl_rt::clock::{ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Args, Diff, Env, Expr, Invocation, OpCx, Operation, Policy, Program, Scenario, Sequence,
    Settings, Step, Streams,
};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::{
    DirectoryRequest, ExecRequest, ExecResult, Failure, FileInfo, FileKind, Machine, Progress,
    Removal, Source, Stream, WriteRequest, Written,
};
use rcl_rt::op::{DIRECTORY, FILE, FS_BYTES, FS_LIST, FS_READ, FS_STAT, LINK, RANDOM_STRING};
use rcl_rt::value::{Type, Value, notation};
use rcl_rt::{Code, Pos};

/// What the scripted machine answers.
#[derive(Clone, Debug)]
enum Answer {
    Stat(Option<FileInfo>),
    Read(&'static [u8]),
    List(Vec<FileInfo>),
    Changed(bool),
    Written(Vec<&'static str>),
    Fail(Code),
    /// A failure after the call made a change.
    FailAfterChange(Code),
}

/// A machine that answers the calls on files from a script. Each entry is
/// a call, written as [`Disk`] records it, and its answer. A call is
/// answered by the first entry that was not used and has its text; a call
/// without one fails the test.
struct Disk {
    script: Mutex<Vec<(String, Answer, bool)>>,
    calls: Mutex<Vec<String>>,
}

impl Disk {
    fn new(script: &[(&str, Answer)]) -> Disk {
        Disk {
            script: Mutex::new(
                script
                    .iter()
                    .map(|(c, a)| ((*c).to_owned(), a.clone(), false))
                    .collect(),
            ),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn answer(&self, call: String) -> Answer {
        self.calls.lock().unwrap().push(call.clone());
        let mut script = self.script.lock().unwrap();
        let entry = script
            .iter_mut()
            .find(|(c, _, used)| !used && *c == call)
            .unwrap_or_else(|| panic!("no entry of the script answers {call:?}"));
        entry.2 = true;
        entry.1.clone()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn unused(&self) -> Vec<String> {
        let script = self.script.lock().unwrap();
        script
            .iter()
            .filter(|(_, _, used)| !used)
            .map(|(c, _, _)| c.clone())
            .collect()
    }

    /// The answer to a call that says what it did.
    fn done(&self, call: &str, line: String) -> Result<Written, Failure> {
        match self.answer(line) {
            Answer::Changed(changed) => Ok(changed.into()),
            Answer::Written(warnings) => Ok(Written {
                changed: true,
                warnings: warnings.iter().map(|w| (*w).to_owned().into()).collect(),
            }),
            Answer::Fail(code) => Err(failure(code)),
            Answer::FailAfterChange(code) => Err(failure(code).after_change(true)),
            other => unexpected(call, &other),
        }
    }
}

fn failure(code: Code) -> Failure {
    Failure::new(
        code,
        Progress::Completed,
        format!("the machine says {code}"),
    )
}

fn unexpected(call: &str, answer: &Answer) -> ! {
    panic!("the script answers {call} with {answer:?}")
}

impl Machine for Disk {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        panic!(
            "the operations on files start no process: {:?}",
            request.cmd
        )
    }

    fn stat(&self, path: &str, _: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        match self.answer(format!("stat {path}")) {
            Answer::Stat(found) => Ok(found),
            Answer::Fail(code) => Err(failure(code)),
            Answer::FailAfterChange(code) => Err(failure(code).after_change(true)),
            other => unexpected("stat", &other),
        }
    }

    fn list(&self, path: &str, _: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        match self.answer(format!("list {path}")) {
            Answer::List(entries) => Ok(entries),
            Answer::Fail(code) => Err(failure(code)),
            Answer::FailAfterChange(code) => Err(failure(code).after_change(true)),
            other => unexpected("list", &other),
        }
    }

    fn read<'w>(&self, path: &str, _: &Watch<'w>) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        match self.answer(format!("read {path}")) {
            Answer::Read(bytes) => Ok(Box::new(bytes)),
            Answer::Fail(code) => Err(failure(code)),
            Answer::FailAfterChange(code) => Err(failure(code).after_change(true)),
            other => unexpected("read", &other),
        }
    }

    fn write(&self, request: &WriteRequest, _: &Watch<'_>) -> Result<Written, Failure> {
        let mut call = format!("write {}", request.path);
        if let Some(content) = &request.content {
            call += &format!(" content={}", String::from_utf8_lossy(content));
        }
        for (name, value) in [
            ("owner", &request.owner),
            ("group", &request.group),
            ("backup", &request.backup),
        ] {
            if let Some(v) = value {
                call += &format!(" {name}={v}");
            }
        }
        if let Some(mode) = request.mode {
            call += &format!(" mode={mode:o}");
        }
        if let Some(cmd) = &request.validate {
            call += &format!(" validate={}", cmd.join(" "));
        }
        self.done("write", call)
    }

    fn directory(&self, request: &DirectoryRequest, _: &Watch<'_>) -> Result<Written, Failure> {
        let mut call = format!("directory {}", request.path);
        for (name, value) in [("owner", &request.owner), ("group", &request.group)] {
            if let Some(v) = value {
                call += &format!(" {name}={v}");
            }
        }
        if let Some(mode) = request.mode {
            call += &format!(" mode={mode:o}");
        }
        self.done("directory", call)
    }

    fn remove(&self, path: &str, removal: Removal, _: &Watch<'_>) -> Result<bool, Failure> {
        let kind = match removal {
            Removal::File => "file",
            Removal::Directory => "directory",
        };
        match self.answer(format!("remove {kind} {path}")) {
            Answer::Changed(changed) => Ok(changed),
            Answer::Fail(code) => Err(failure(code)),
            Answer::FailAfterChange(code) => Err(failure(code).after_change(true)),
            other => unexpected("remove", &other),
        }
    }

    fn link(&self, path: &str, target: &str, _: &Watch<'_>) -> Result<Written, Failure> {
        self.done("link", format!("link {path} -> {target}"))
    }
}

/// A `FileInfo` of a kind, with the mode `mode`.
fn entry(path: &str, kind: FileKind, mode: u32) -> FileInfo {
    FileInfo {
        name: path.rsplit('/').next().unwrap().to_owned(),
        path: path.to_owned(),
        kind,
        size: 10,
        modified: 1_767_225_600,
        mode,
    }
}

fn file(path: &str, mode: u32) -> Answer {
    Answer::Stat(Some(entry(path, FileKind::File, mode)))
}

fn found(path: &str, kind: FileKind) -> Answer {
    Answer::Stat(Some(entry(path, kind, 0o777)))
}

/// Keeps the steps that started, the result of the last step, and the
/// warnings.
#[derive(Default)]
struct Recorder {
    started: Vec<String>,
    result: Option<Value>,
    warnings: Vec<String>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Started { step, attempt, .. } => {
                self.started.push(format!("{} {attempt}", step.operation));
            }
            Event::Finished { result, .. } => self.result = Some((*result).clone()),
            Event::Warning { message, .. } => self.warnings.push(message.to_string()),
            _ => {}
        }
    }
}

/// A value of an argument in the notation of values.md, section 16.
fn parse(text: &str) -> Value {
    notation::read(text, &Type::Any).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

/// The arguments of a row: names with values in notation. The value of the
/// argument at index `i` has the position `i + 2`, so the line of an error
/// at a value names the argument; the operation is on line 1.
fn invocation(op: &'static dyn Operation, args: &[(&str, &str)]) -> Invocation {
    let mut inv = Invocation::new(op, Pos(0));
    for (i, (name, value)) in args.iter().enumerate() {
        let value = parse(value);
        let pos = Pos(u32::try_from(i).unwrap() + 1);
        inv = inv
            .arg(name, Expr::new(pos, move |_, _| Ok(value.clone())))
            .unwrap();
    }
    inv
}

/// What one step did.
struct Ran {
    /// The code and the line of the error of the run.
    error: Option<(Code, u32)>,
    started: Vec<String>,
    result: Value,
    warnings: Vec<String>,
}

fn run(inv: Invocation, machine: &dyn Machine) -> Ran {
    let program = Program {
        positions: (1..=12).map(|l| Position::new("main.rcl", l, 1)).collect(),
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
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Recorder::default();
    let result = rcl_rt::engine::run(
        &program,
        &mut Env {
            clock: &clock,
            sink: &mut sink,
            mode: &Run,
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
            .map(|e| (e.code, e.at.expect("a position").line)),
        started: sink.started,
        result: sink.result.expect("a finished event"),
        warnings: sink.warnings,
    }
}

/// The fields of a result that a row compares, in notation. A field that
/// is absent is left out.
fn summary(result: &Value) -> String {
    let record = result.as_record().unwrap();
    ["status", "outcome", "changed", "attempts", "output"]
        .iter()
        .filter_map(|n| {
            let v = record.field(n).unwrap();
            (!v.is_missing()).then(|| format!("{n}={}", notation::write(v)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

struct Row {
    name: &'static str,
    op: &'static dyn Operation,
    args: &'static [(&'static str, &'static str)],
    /// Policies of the step, as policy and value in notation.
    policies: &'static [(Policy, &'static str)],
    script: Vec<(&'static str, Answer)>,
    /// The calls that reach the machine, in their order.
    calls: &'static [&'static str],
    error: Option<(Code, u32)>,
    result: &'static str,
    warnings: &'static [&'static str],
}

impl Default for Row {
    fn default() -> Row {
        Row {
            name: "",
            op: &FS_READ,
            args: &[],
            policies: &[],
            script: Vec::new(),
            calls: &[],
            error: None,
            result: "",
            warnings: &[],
        }
    }
}

fn check(rows: Vec<Row>) {
    for row in rows {
        let disk = Disk::new(&row.script);
        let mut inv = invocation(row.op, row.args);
        for (policy, value) in row.policies {
            let value = parse(value);
            inv = inv.policy(*policy, Expr::new(Pos(11), move |_, _| Ok(value.clone())));
        }
        let ran = run(inv, &disk);
        assert_eq!(ran.error, row.error, "{}: error", row.name);
        assert_eq!(summary(&ran.result), row.result, "{}: result", row.name);
        assert_eq!(disk.calls(), row.calls, "{}: calls", row.name);
        assert!(
            disk.unused().is_empty(),
            "{}: unused {:?}",
            row.name,
            disk.unused()
        );
        assert_eq!(ran.warnings, row.warnings, "{}: warnings", row.name);
        // Every try starts with an event, also one that the operation
        // refuses at once (files.yaml lists the call).
        let tries = ran.result.as_record().unwrap().field("attempts").unwrap();
        let started: Vec<String> = (1..=tries.as_int().unwrap())
            .map(|n| format!("{} {n}", row.op.info().name))
            .collect();
        assert_eq!(ran.started, started, "{}: started", row.name);
    }
}

const FILE_INFO: &str = r#"{"name":"app","path":"/opt/app","kind":"directory","size":10,"modified":{"$datetime":"2026-01-01T00:00:00Z"},"permissions":493}"#;

#[test]
fn the_operations_that_read() {
    check(vec![
        Row {
            name: "fs.read returns the text of a file",
            args: &[("path", r#""/etc/app.conf""#)],
            script: vec![("read /etc/app.conf", Answer::Read(b"port=8080\n"))],
            calls: &["read /etc/app.conf"],
            result: r#"status="success" outcome="completed" changed=false attempts=1 output="port=8080\n""#,
            ..Row::default()
        },
        Row {
            name: "fs.read of a path that nothing has",
            args: &[("path", r#""/nope""#)],
            script: vec![("read /nope", Answer::Fail(Code::FILE_NOT_FOUND))],
            calls: &["read /nope"],
            error: Some((Code::FILE_NOT_FOUND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "fs.read of a directory",
            args: &[("path", r#""/etc""#)],
            script: vec![("read /etc", Answer::Fail(Code::WRONG_FILE_KIND))],
            calls: &["read /etc"],
            error: Some((Code::WRONG_FILE_KIND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "fs.read of a file that is not text",
            args: &[("path", r#""/bin/ls""#)],
            script: vec![("read /bin/ls", Answer::Read(b"\x7fELF\xff"))],
            calls: &["read /bin/ls"],
            error: Some((Code::NOT_TEXT, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "fs.read of an empty path fails before it starts",
            args: &[("path", r#""""#)],
            error: Some((Code::INVALID_ARGUMENT, 2)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "fs.bytes returns the bytes of a file below the default limit",
            op: &FS_BYTES,
            args: &[("path", r#""/etc/app/key.bin""#)],
            script: vec![("read /etc/app/key.bin", Answer::Read(b"\x00\xff\x10"))],
            calls: &["read /etc/app/key.bin"],
            result: r#"status="success" outcome="completed" changed=false attempts=1 output={"$bytes":"AP8Q"}"#,
            ..Row::default()
        },
        Row {
            name: "fs.bytes of a file above its limit",
            op: &FS_BYTES,
            args: &[("path", r#""/var/log/app.log""#), ("limit", "4")],
            script: vec![("read /var/log/app.log", Answer::Read(b"12345"))],
            calls: &["read /var/log/app.log"],
            error: Some((Code::DATA_TOO_LARGE, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "fs.bytes of a file of exactly its limit",
            op: &FS_BYTES,
            args: &[("path", r#""/var/log/app.log""#), ("limit", "4")],
            script: vec![("read /var/log/app.log", Answer::Read(b"1234"))],
            calls: &["read /var/log/app.log"],
            result: r#"status="success" outcome="completed" changed=false attempts=1 output={"$bytes":"MTIzNA=="}"#,
            ..Row::default()
        },
        Row {
            name: "fs.bytes with a negative limit fails before it starts",
            op: &FS_BYTES,
            args: &[("path", r#""/var/log/app.log""#), ("limit", "-1")],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "fs.stat describes what a path names",
            op: &FS_STAT,
            args: &[("path", r#""/opt/app""#)],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o755))),
            )],
            calls: &["stat /opt/app"],
            result: Box::leak(
                format!(
                    r#"status="success" outcome="completed" changed=false attempts=1 output={FILE_INFO}"#
                )
                .into_boxed_str(),
            ),
            ..Row::default()
        },
        Row {
            name: "fs.stat of a path that nothing has",
            op: &FS_STAT,
            args: &[("path", r#""/etc/app.conf""#)],
            script: vec![("stat /etc/app.conf", Answer::Stat(None))],
            calls: &["stat /etc/app.conf"],
            result: r#"status="success" outcome="completed" changed=false attempts=1 output=null"#,
            ..Row::default()
        },
        Row {
            name: "fs.list keeps the entries of a kind",
            op: &FS_LIST,
            args: &[("path", r#""/var/log""#), ("kind", r#""file""#)],
            script: vec![(
                "list /var/log",
                Answer::List(vec![
                    entry("/var/log/a.log", FileKind::File, 0o644),
                    entry("/var/log/journal", FileKind::Directory, 0o755),
                    entry("/var/log/b.log", FileKind::File, 0o644),
                ]),
            )],
            calls: &["list /var/log"],
            result: r#"status="success" outcome="completed" changed=false attempts=1 output=[{"name":"a.log","path":"/var/log/a.log","kind":"file","size":10,"modified":{"$datetime":"2026-01-01T00:00:00Z"},"permissions":420},{"name":"b.log","path":"/var/log/b.log","kind":"file","size":10,"modified":{"$datetime":"2026-01-01T00:00:00Z"},"permissions":420}]"#,
            ..Row::default()
        },
        Row {
            name: "fs.list of a file",
            op: &FS_LIST,
            args: &[("path", r#""/etc/hosts""#)],
            script: vec![("list /etc/hosts", Answer::Fail(Code::WRONG_FILE_KIND))],
            calls: &["list /etc/hosts"],
            error: Some((Code::WRONG_FILE_KIND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "fs.list with a kind that does not exist fails before it starts",
            op: &FS_LIST,
            args: &[("path", r#""/var/log""#), ("kind", r#""socket""#)],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
    ]);
}

#[test]
fn file_writes_removes_and_checks_its_arguments() {
    check(vec![
        Row {
            name: "a path that the system does not allow is a failure without a change",
            op: &FILE,
            args: &[("path", r#""/etc/shadow""#), ("content", r#""x""#)],
            script: vec![(
                "write /etc/shadow content=x",
                Answer::Fail(Code::PERMISSION_DENIED),
            )],
            calls: &["write /etc/shadow content=x"],
            error: Some((Code::PERMISSION_DENIED, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file with the same content changes nothing",
            op: &FILE,
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("content", r#""port=8080\n""#),
            ],
            script: vec![(
                "write /etc/app.conf content=port=8080\n",
                Answer::Changed(false),
            )],
            calls: &["write /etc/app.conf content=port=8080\n"],
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file writes bytes as they are",
            op: &FILE,
            args: &[
                ("path", r#""/opt/app/key.bin""#),
                ("content", r#"{"$bytes":"YWI="}"#),
                ("mode", "384"),
            ],
            script: vec![(
                "write /opt/app/key.bin content=ab mode=600",
                Answer::Changed(true),
            )],
            calls: &["write /opt/app/key.bin content=ab mode=600"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file sets the owner, the group and the mode of a file without content",
            op: &FILE,
            args: &[
                ("path", r#""/etc/app.key""#),
                ("owner", r#""app""#),
                ("group", r#""0""#),
                ("mode", "416"),
                ("state", r#""present""#),
            ],
            script: vec![(
                "write /etc/app.key owner=app group=0 mode=640",
                Answer::Changed(true),
            )],
            calls: &["write /etc/app.key owner=app group=0 mode=640"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "the command of validate reaches the write",
            op: &FILE,
            args: &[
                ("path", r#""/etc/sudoers.d/app""#),
                ("content", r#""app ALL=(root\n""#),
                ("validate", r#"["visudo", "-cf"]"#),
            ],
            policies: &[(Policy::AllowFail, "true")],
            script: vec![(
                "write /etc/sudoers.d/app content=app ALL=(root\n validate=visudo -cf",
                Answer::Fail(Code::VALIDATION_FAILED),
            )],
            calls: &["write /etc/sudoers.d/app content=app ALL=(root\n validate=visudo -cf"],
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file removes a file",
            op: &FILE,
            args: &[("path", r#""/tmp/app.lock""#), ("state", r#""absent""#)],
            script: vec![("remove file /tmp/app.lock", Answer::Changed(true))],
            calls: &["remove file /tmp/app.lock"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file that is absent already",
            op: &FILE,
            args: &[("path", r#""/tmp/app.lock""#), ("state", r#""absent""#)],
            script: vec![("remove file /tmp/app.lock", Answer::Changed(false))],
            calls: &["remove file /tmp/app.lock"],
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file absent on a directory",
            op: &FILE,
            args: &[("path", r#""/tmp/cache""#), ("state", r#""absent""#)],
            script: vec![(
                "remove file /tmp/cache",
                Answer::Fail(Code::WRONG_FILE_KIND),
            )],
            calls: &["remove file /tmp/cache"],
            error: Some((Code::WRONG_FILE_KIND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "file absent with content fails before it starts, at the operation, once",
            op: &FILE,
            args: &[
                ("path", r#""/tmp/app.lock""#),
                ("state", r#""absent""#),
                ("content", r#""x""#),
            ],
            policies: &[(Policy::Attempts, "3")],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "validate without content fails before it starts",
            op: &FILE,
            args: &[
                ("path", r#""/etc/sudoers.d/app""#),
                ("mode", "288"),
                ("validate", r#"["visudo", "-cf"]"#),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a mode above 0o7777 fails before it starts, at the value",
            op: &FILE,
            args: &[("path", r#""/etc/app""#), ("mode", "4096")],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "a state that does not exist fails before it starts, at the value",
            op: &FILE,
            args: &[("path", r#""/etc/app""#), ("state", r#""gone""#)],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "a path with U+0000 fails before it starts, at the value",
            op: &FILE,
            args: &[("path", r#""/etc/a\u0000b""#), ("content", r#""x""#)],
            error: Some((Code::INVALID_ARGUMENT, 2)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "the warnings of the write do not change the result and name the step",
            op: &FILE,
            args: &[("path", r#""/etc/app.conf""#), ("content", r#""x""#)],
            script: vec![(
                "write /etc/app.conf content=x",
                Answer::Written(vec![
                    "the directory /etc of /etc/app.conf was not flushed: EIO",
                ]),
            )],
            calls: &["write /etc/app.conf content=x"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            warnings: &["main.rcl:1:1: the directory /etc of /etc/app.conf was not flushed: EIO"],
            ..Row::default()
        },
    ]);
}

/// Arguments that do not go together fail when the try starts, before any
/// call of the machine (operations.md, section 1.3): `RCL4005` at the
/// operation, `notStarted`, one try with its `started` event, and no
/// further try whatever `attempts` says. One row for each pair that the
/// sections of `file`, `directory` and `random.string` name.
#[test]
fn arguments_that_do_not_go_together() {
    let pair = |name: &'static str,
                op: &'static dyn Operation,
                args: &'static [(&'static str, &'static str)]| Row {
        name,
        op,
        args,
        policies: &[(Policy::Attempts, "3")],
        error: Some((Code::INVALID_ARGUMENT, 1)),
        result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
        ..Row::default()
    };
    const LOCK: (&str, &str) = ("path", r#""/tmp/app.lock""#);
    const ABSENT: (&str, &str) = ("state", r#""absent""#);
    check(vec![
        pair(
            "file absent with content",
            &FILE,
            &[LOCK, ABSENT, ("content", r#""x""#)],
        ),
        pair(
            "file absent with owner",
            &FILE,
            &[LOCK, ABSENT, ("owner", r#""app""#)],
        ),
        pair(
            "file absent with group",
            &FILE,
            &[LOCK, ABSENT, ("group", r#""app""#)],
        ),
        pair(
            "file absent with mode",
            &FILE,
            &[LOCK, ABSENT, ("mode", "420")],
        ),
        pair(
            "file absent with validate",
            &FILE,
            &[LOCK, ABSENT, ("validate", r#"["visudo", "-cf"]"#)],
        ),
        pair(
            "file absent with backup",
            &FILE,
            &[LOCK, ABSENT, ("backup", r#""/tmp/app.lock.old""#)],
        ),
        pair(
            "file validate without content",
            &FILE,
            &[LOCK, ("validate", r#"["visudo", "-cf"]"#)],
        ),
        pair(
            "file backup without content",
            &FILE,
            &[LOCK, ("backup", r#""/tmp/app.lock.old""#)],
        ),
        pair(
            "file backup equal to path",
            &FILE,
            &[
                LOCK,
                ("content", r#""x""#),
                ("backup", r#""/tmp/app.lock""#),
            ],
        ),
        pair(
            "directory absent with owner",
            &DIRECTORY,
            &[("path", r#""/opt/old""#), ABSENT, ("owner", r#""app""#)],
        ),
        pair(
            "directory absent with group",
            &DIRECTORY,
            &[("path", r#""/opt/old""#), ABSENT, ("group", r#""app""#)],
        ),
        pair(
            "directory absent with mode",
            &DIRECTORY,
            &[("path", r#""/opt/old""#), ABSENT, ("mode", "493")],
        ),
        pair(
            "random.string owner without path",
            &RANDOM_STRING,
            &[("length", "16"), ("owner", r#""app""#)],
        ),
        pair(
            "random.string group without path",
            &RANDOM_STRING,
            &[("length", "16"), ("group", r#""app""#)],
        ),
        pair(
            "random.string mode without path",
            &RANDOM_STRING,
            &[("length", "16"), ("mode", "384")],
        ),
    ]);
}

#[test]
fn file_checks_path_and_backup_before_the_write() {
    const ARGS: &[(&str, &str)] = &[
        ("path", r#""/etc/app.conf""#),
        ("content", r#""port=9090\n""#),
        ("backup", r#""/etc/app.conf.bak""#),
    ];
    const WRITE: &str = "write /etc/app.conf content=port=9090\n backup=/etc/app.conf.bak";
    check(vec![
        Row {
            name: "backup of a file whose content changes",
            op: &FILE,
            args: ARGS,
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o640)),
                ("stat /etc/app.conf.bak", Answer::Stat(None)),
                (WRITE, Answer::Changed(true)),
            ],
            calls: &["stat /etc/app.conf", "stat /etc/app.conf.bak", WRITE],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "backup over a regular file that is there",
            op: &FILE,
            args: ARGS,
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o640)),
                ("stat /etc/app.conf.bak", file("/etc/app.conf.bak", 0o640)),
                (WRITE, Answer::Changed(false)),
            ],
            calls: &["stat /etc/app.conf", "stat /etc/app.conf.bak", WRITE],
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "no backup of a new file",
            op: &FILE,
            args: ARGS,
            script: vec![
                ("stat /etc/app.conf", Answer::Stat(None)),
                (
                    "write /etc/app.conf content=port=9090\n",
                    Answer::Changed(true),
                ),
            ],
            calls: &[
                "stat /etc/app.conf",
                "write /etc/app.conf content=port=9090\n",
            ],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "backup of a file behind a link",
            op: &FILE,
            args: ARGS,
            script: vec![
                ("stat /etc/app.conf", found("/etc/app.conf", FileKind::Link)),
                ("stat /etc/app.conf.bak", Answer::Stat(None)),
                (WRITE, Answer::Changed(true)),
            ],
            calls: &["stat /etc/app.conf", "stat /etc/app.conf.bak", WRITE],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a directory at the path gets no backup, and the write decides",
            op: &FILE,
            args: ARGS,
            script: vec![
                (
                    "stat /etc/app.conf",
                    found("/etc/app.conf", FileKind::Directory),
                ),
                (
                    "write /etc/app.conf content=port=9090\n",
                    Answer::Fail(Code::WRONG_FILE_KIND),
                ),
            ],
            calls: &[
                "stat /etc/app.conf",
                "write /etc/app.conf content=port=9090\n",
            ],
            error: Some((Code::WRONG_FILE_KIND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "backup with the path of the file",
            op: &FILE,
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("content", r#""b""#),
                ("backup", r#""/etc/app.conf""#),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "backup with another spelling of the path of the file",
            op: &FILE,
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("content", r#""b""#),
                ("backup", r#""/etc/./app.conf""#),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "failed backup leaves the file alone",
            op: &FILE,
            args: ARGS,
            policies: &[(Policy::AllowFail, "true")],
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o644)),
                ("stat /etc/app.conf.bak", Answer::Stat(None)),
                (WRITE, Answer::Fail(Code::FILE_NOT_FOUND)),
            ],
            calls: &["stat /etc/app.conf", "stat /etc/app.conf.bak", WRITE],
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "backup is never written through a link",
            op: &FILE,
            args: ARGS,
            policies: &[(Policy::AllowFail, "true")],
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o644)),
                (
                    "stat /etc/app.conf.bak",
                    found("/etc/app.conf.bak", FileKind::Link),
                ),
            ],
            calls: &["stat /etc/app.conf", "stat /etc/app.conf.bak"],
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a failure of the first fs.stat is the failure of the operation",
            op: &FILE,
            args: ARGS,
            policies: &[(Policy::AllowFail, "true")],
            script: vec![("stat /etc/app.conf", Answer::Fail(Code::PERMISSION_DENIED))],
            calls: &["stat /etc/app.conf"],
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
    ]);
}

#[test]
fn directory_and_link() {
    check(vec![
        Row {
            name: "directory creates a directory",
            op: &DIRECTORY,
            args: &[
                ("path", r#""/var/lib/app""#),
                ("owner", r#""app""#),
                ("mode", "488"),
                ("state", r#""present""#),
            ],
            script: vec![(
                "directory /var/lib/app owner=app mode=750",
                Answer::Changed(true),
            )],
            calls: &["directory /var/lib/app owner=app mode=750"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a label that a new directory did not get is a warning",
            op: &DIRECTORY,
            args: &[("path", r#""/srv/www""#)],
            script: vec![(
                "directory /srv/www",
                Answer::Written(vec!["/srv/www did not get the SELinux label of its path"]),
            )],
            calls: &["directory /srv/www"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            warnings: &["main.rcl:1:1: /srv/www did not get the SELinux label of its path"],
            ..Row::default()
        },
        Row {
            name: "directory where a link is",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app/current""#)],
            script: vec![(
                "directory /opt/app/current",
                Answer::Fail(Code::WRONG_FILE_KIND),
            )],
            calls: &["directory /opt/app/current"],
            error: Some((Code::WRONG_FILE_KIND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "directory removes an empty directory",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/old""#), ("state", r#""absent""#)],
            script: vec![("remove directory /opt/old", Answer::Changed(true))],
            calls: &["remove directory /opt/old"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "directory that is not empty is not removed",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/old""#), ("state", r#""absent""#)],
            script: vec![("remove directory /opt/old", Answer::Fail(Code::FILE_ERROR))],
            calls: &["remove directory /opt/old"],
            error: Some((Code::FILE_ERROR, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "directory absent with a mode fails before it starts",
            op: &DIRECTORY,
            args: &[
                ("path", r#""/opt/old""#),
                ("state", r#""absent""#),
                ("mode", "493"),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a mode of a directory above 0o777 fails at the value",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("mode", "1023")],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "mode and fullMode cannot both be given",
            op: &DIRECTORY,
            args: &[
                ("path", r#""/opt/app""#),
                ("mode", "493"),
                ("fullMode", "493"),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "an absent directory takes no fullMode",
            op: &DIRECTORY,
            args: &[
                ("path", r#""/opt/app""#),
                ("state", r#""absent""#),
                ("fullMode", "493"),
            ],
            error: Some((Code::INVALID_ARGUMENT, 1)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a machine that drops set-group-ID does not report success",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1528")],
            script: vec![
                ("directory /opt/app mode=2770", Answer::Changed(true)),
                (
                    "stat /opt/app",
                    Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o770))),
                ),
            ],
            calls: &["directory /opt/app mode=2770", "stat /opt/app"],
            error: Some((Code::PERMISSION_DENIED, 1)),
            result: r#"status="failed" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a failed mode check keeps the earlier change",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1528")],
            script: vec![
                ("directory /opt/app mode=2770", Answer::Changed(true)),
                ("stat /opt/app", Answer::Fail(Code::FILE_ERROR)),
            ],
            calls: &["directory /opt/app mode=2770", "stat /opt/app"],
            error: Some((Code::FILE_ERROR, 1)),
            result: r#"status="failed" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a full mode with no change needs no second check",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1528")],
            script: vec![("directory /opt/app mode=2770", Answer::Changed(false))],
            calls: &["directory /opt/app mode=2770"],
            result: r#"status="success" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "the directory operation forwards all twelve bits",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "4095")],
            script: vec![
                ("directory /opt/app mode=7777", Answer::Changed(true)),
                (
                    "stat /opt/app",
                    Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o7777))),
                ),
            ],
            calls: &["directory /opt/app mode=7777", "stat /opt/app"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a mode of a directory above 0o7777 fails at the value",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "4096")],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
        Row {
            name: "a failure after a change keeps the change",
            op: &DIRECTORY,
            args: &[("path", r#""/srv/a/b""#), ("owner", r#""nobody-here""#)],
            policies: &[(Policy::AllowFail, "true")],
            script: vec![(
                "directory /srv/a/b owner=nobody-here",
                Answer::FailAfterChange(Code::FILE_ERROR),
            )],
            calls: &["directory /srv/a/b owner=nobody-here"],
            result: r#"status="failed" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "link makes a symbolic link",
            op: &LINK,
            args: &[
                ("path", r#""/usr/local/bin/app""#),
                ("to", r#""/opt/app/bin/app""#),
            ],
            script: vec![(
                "link /usr/local/bin/app -> /opt/app/bin/app",
                Answer::Changed(true),
            )],
            calls: &["link /usr/local/bin/app -> /opt/app/bin/app"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a label that a new link did not get is a warning",
            op: &LINK,
            args: &[("path", r#""/srv/www""#), ("to", r#""/opt/www""#)],
            script: vec![(
                "link /srv/www -> /opt/www",
                Answer::Written(vec!["/srv/www did not get the SELinux label of its path"]),
            )],
            calls: &["link /srv/www -> /opt/www"],
            result: r#"status="success" outcome="completed" changed=true attempts=1"#,
            warnings: &["main.rcl:1:1: /srv/www did not get the SELinux label of its path"],
            ..Row::default()
        },
        Row {
            name: "link in a directory that does not exist",
            op: &LINK,
            args: &[("path", r#""/opt/none/current""#), ("to", r#""/opt/app""#)],
            script: vec![(
                "link /opt/none/current -> /opt/app",
                Answer::Fail(Code::FILE_NOT_FOUND),
            )],
            calls: &["link /opt/none/current -> /opt/app"],
            error: Some((Code::FILE_NOT_FOUND, 1)),
            result: r#"status="failed" outcome="completed" changed=false attempts=1"#,
            ..Row::default()
        },
        Row {
            name: "a link to nothing fails before it starts, at the value",
            op: &LINK,
            args: &[("path", r#""/usr/local/bin/app""#), ("to", r#""""#)],
            error: Some((Code::INVALID_ARGUMENT, 3)),
            result: r#"status="failed" outcome="notStarted" changed=false attempts=0"#,
            ..Row::default()
        },
    ]);
}

struct CompareRow {
    name: &'static str,
    op: &'static dyn Operation,
    args: &'static [(&'static str, &'static str)],
    script: Vec<(&'static str, Answer)>,
    /// The code of the failure, or `None` for a success.
    failure: Option<Code>,
    /// `changed` of a success: `None` for unknown.
    changed: Option<bool>,
    diff: Option<(Option<&'static str>, &'static str)>,
}

impl Default for CompareRow {
    fn default() -> CompareRow {
        CompareRow {
            name: "",
            op: &FILE,
            args: &[],
            script: Vec::new(),
            failure: None,
            changed: Some(false),
            diff: None,
        }
    }
}

/// The comparisons of this file have no stream among their arguments.
struct NoStreams;

impl Streams for NoStreams {
    fn stream(&self, path: &str) -> Value {
        panic!("a comparison made a stream of {path}")
    }

    fn open(&self, stream: &rcl_rt::value::Stream) -> Result<Source<'static>, Failure> {
        panic!("a comparison opened {stream:?}")
    }
}

fn compare(rows: Vec<CompareRow>) {
    for row in rows {
        let disk = Disk::new(&row.script);
        let info = row.op.info();
        let mut args = Args::new(info.args.len());
        for (name, value) in row.args {
            args.set(info.arg_index(name).unwrap(), parse(value));
        }
        let clock = ManualClock::new(Timestamp::default());
        let mut output = |_: Stream, _: &[u8]| {};
        let mut cx = OpCx {
            clock: &clock,
            machine: &disk,
            deadline: None,
            output: &mut output,
            dry_run: true,
            terminal: &rcl_rt::terminal::NoTerminal,
            streams: &NoStreams,
            sensitive: false,
            session: None,
            without: &[],
        };
        let (outcome, diff) = row.op.compare(&mut cx, &args);
        let calls: Vec<String> = row.script.iter().map(|(c, _)| (*c).to_owned()).collect();
        assert_eq!(disk.calls(), calls, "{}: calls", row.name);
        assert_eq!(outcome.failure.map(|f| f.code), row.failure, "{}", row.name);
        if row.failure.is_none() {
            assert_eq!(outcome.changed, row.changed, "{}: changed", row.name);
        }
        // Contents that are not both text have no diff in an event.
        let texts = diff.as_ref().and_then(Diff::texts);
        assert_eq!(texts, row.diff, "{}: diff", row.name);
        if let Some(diff) = &diff {
            assert_eq!(args.get(0).as_str(), Some(diff.path.as_str()));
        }
    }
}

#[test]
fn file_compares_in_a_dry_run() {
    compare(vec![
        CompareRow {
            name: "a new file: changed, with no text before",
            args: &[("path", r#""/etc/app/new.conf""#), ("content", r#""a\n""#)],
            script: vec![("stat /etc/app/new.conf", Answer::Stat(None))],
            changed: Some(true),
            diff: Some((None, "a\n")),
            ..CompareRow::default()
        },
        CompareRow {
            name: "the same content and mode: no change",
            args: &[
                ("path", r#""/etc/app/same.conf""#),
                ("content", r#""b\n""#),
                ("mode", "420"),
            ],
            script: vec![
                ("stat /etc/app/same.conf", file("/etc/app/same.conf", 0o644)),
                ("read /etc/app/same.conf", Answer::Read(b"b\n")),
            ],
            ..CompareRow::default()
        },
        CompareRow {
            name: "other content: changed, with both texts",
            args: &[("path", r#""/etc/app/old.conf""#), ("content", r#""c\n""#)],
            script: vec![
                ("stat /etc/app/old.conf", file("/etc/app/old.conf", 0o600)),
                ("read /etc/app/old.conf", Answer::Read(b"x\n")),
            ],
            changed: Some(true),
            diff: Some((Some("x\n"), "c\n")),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a change of the mode alone has no diff",
            args: &[
                ("path", r#""/etc/app/app.conf""#),
                ("content", r#""a\n""#),
                ("mode", "384"),
            ],
            script: vec![
                ("stat /etc/app/app.conf", file("/etc/app/app.conf", 0o644)),
                ("read /etc/app/app.conf", Answer::Read(b"a\n")),
            ],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "old content that is not text: changed, no diff",
            args: &[("path", r#""/etc/app/bin""#), ("content", r#""a\n""#)],
            script: vec![
                ("stat /etc/app/bin", file("/etc/app/bin", 0o644)),
                ("read /etc/app/bin", Answer::Read(b"\xff\xfe")),
            ],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a read that fails as not text: changed, no diff",
            args: &[("path", r#""/etc/app/bin""#), ("content", r#""a\n""#)],
            script: vec![
                ("stat /etc/app/bin", file("/etc/app/bin", 0o644)),
                ("read /etc/app/bin", Answer::Fail(Code::NOT_TEXT)),
            ],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a link to nothing with content: a run creates the file",
            args: &[("path", r#""/etc/app.conf""#), ("content", r#""a\n""#)],
            script: vec![
                ("stat /etc/app.conf", found("/etc/app.conf", FileKind::Link)),
                ("read /etc/app.conf", Answer::Fail(Code::FILE_NOT_FOUND)),
            ],
            changed: Some(true),
            diff: Some((None, "a\n")),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a read that fails otherwise is that failure",
            args: &[("path", r#""/etc/app.conf""#), ("content", r#""a\n""#)],
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o600)),
                ("read /etc/app.conf", Answer::Fail(Code::PERMISSION_DENIED)),
            ],
            failure: Some(Code::PERMISSION_DENIED),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a failure of fs.stat is that failure",
            args: &[("path", r#""/etc/app.conf""#), ("content", r#""a\n""#)],
            script: vec![("stat /etc/app.conf", Answer::Fail(Code(5304)))],
            failure: Some(Code(5304)),
            ..CompareRow::default()
        },
        CompareRow {
            name: "nothing at the path and no content: RCL5201, as in a run",
            args: &[("path", r#""/etc/app.key""#), ("mode", "384")],
            script: vec![("stat /etc/app.key", Answer::Stat(None))],
            failure: Some(Code::FILE_NOT_FOUND),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a directory: RCL5203, as in a run",
            args: &[("path", r#""/etc""#), ("content", r#""x""#)],
            script: vec![("stat /etc", found("/etc", FileKind::Directory))],
            failure: Some(Code::WRONG_FILE_KIND),
            ..CompareRow::default()
        },
        CompareRow {
            name: "the same content behind a link with a mode: unknown",
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("content", r#""a""#),
                ("mode", "420"),
            ],
            script: vec![
                ("stat /etc/app.conf", found("/etc/app.conf", FileKind::Link)),
                ("read /etc/app.conf", Answer::Read(b"a")),
            ],
            changed: None,
            ..CompareRow::default()
        },
        CompareRow {
            name: "an owner: unknown, fs.stat does not describe it",
            args: &[("path", r#""/etc/app.conf""#), ("owner", r#""app""#)],
            script: vec![("stat /etc/app.conf", file("/etc/app.conf", 0o644))],
            changed: None,
            ..CompareRow::default()
        },
        CompareRow {
            name: "another mode wins over an owner",
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("owner", r#""app""#),
                ("mode", "384"),
            ],
            script: vec![("stat /etc/app.conf", file("/etc/app.conf", 0o644))],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "backup adds no call",
            args: &[
                ("path", r#""/etc/app.conf""#),
                ("content", r#""port=9090\n""#),
                ("backup", r#""/etc/app.conf.bak""#),
            ],
            script: vec![
                ("stat /etc/app.conf", file("/etc/app.conf", 0o640)),
                ("read /etc/app.conf", Answer::Read(b"port=8080\n")),
            ],
            changed: Some(true),
            diff: Some((Some("port=8080\n"), "port=9090\n")),
            ..CompareRow::default()
        },
        CompareRow {
            name: "validate runs no command",
            args: &[
                ("path", r#""/etc/sudoers.d/app""#),
                ("content", r#""app ALL=(root) NOPASSWD: ALL\n""#),
                ("validate", r#"["visudo", "-cf"]"#),
            ],
            script: vec![
                ("stat /etc/sudoers.d/app", file("/etc/sudoers.d/app", 0o440)),
                (
                    "read /etc/sudoers.d/app",
                    Answer::Read(b"app ALL=(root) ALL\n"),
                ),
            ],
            changed: Some(true),
            diff: Some((
                Some("app ALL=(root) ALL\n"),
                "app ALL=(root) NOPASSWD: ALL\n",
            )),
            ..CompareRow::default()
        },
        CompareRow {
            name: "absent: a file is removed",
            args: &[("path", r#""/tmp/app.lock""#), ("state", r#""absent""#)],
            script: vec![("stat /tmp/app.lock", file("/tmp/app.lock", 0o644))],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "absent: nothing",
            args: &[("path", r#""/tmp/app.lock""#), ("state", r#""absent""#)],
            script: vec![("stat /tmp/app.lock", Answer::Stat(None))],
            ..CompareRow::default()
        },
        CompareRow {
            name: "absent: a directory",
            args: &[("path", r#""/tmp/cache""#), ("state", r#""absent""#)],
            script: vec![("stat /tmp/cache", found("/tmp/cache", FileKind::Directory))],
            failure: Some(Code::WRONG_FILE_KIND),
            ..CompareRow::default()
        },
        CompareRow {
            name: "a combination that fails before the operation starts makes no call",
            args: &[
                ("path", r#""/tmp/app.lock""#),
                ("state", r#""absent""#),
                ("mode", "420"),
            ],
            failure: Some(Code::INVALID_ARGUMENT),
            ..CompareRow::default()
        },
    ]);
}

#[test]
fn directory_and_link_compare_with_one_stat() {
    compare(vec![
        CompareRow {
            name: "directory with its mode: no change",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("mode", "493")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o2755))),
            )],
            ..CompareRow::default()
        },
        CompareRow {
            name: "plan set-group-ID with matching low bits",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1528")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o770))),
            )],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "keep an exact special mode",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1528")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o2770))),
            )],
            changed: Some(false),
            ..CompareRow::default()
        },
        CompareRow {
            name: "replacing set-group-ID with sticky changes the mode",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("fullMode", "1016")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o2770))),
            )],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "keep sticky when only the low bits count",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("mode", "504")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o1770))),
            )],
            changed: Some(false),
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory with another mode",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("mode", "448")],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o755))),
            )],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory with an owner: unknown",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#), ("owner", r#""app""#)],
            script: vec![(
                "stat /opt/app",
                Answer::Stat(Some(entry("/opt/app", FileKind::Directory, 0o755))),
            )],
            changed: None,
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory where nothing is",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app""#)],
            script: vec![("stat /opt/app", Answer::Stat(None))],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory absent where nothing is",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/old""#), ("state", r#""absent""#)],
            script: vec![("stat /opt/old", Answer::Stat(None))],
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory absent on a directory",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/old""#), ("state", r#""absent""#)],
            script: vec![("stat /opt/old", found("/opt/old", FileKind::Directory))],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "directory where a link is",
            op: &DIRECTORY,
            args: &[("path", r#""/opt/app/current""#)],
            script: vec![(
                "stat /opt/app/current",
                found("/opt/app/current", FileKind::Link),
            )],
            failure: Some(Code::WRONG_FILE_KIND),
            ..CompareRow::default()
        },
        CompareRow {
            name: "link where nothing is",
            op: &LINK,
            args: &[
                ("path", r#""/opt/app/current""#),
                ("to", r#""/opt/app/releases/2""#),
            ],
            script: vec![("stat /opt/app/current", Answer::Stat(None))],
            changed: Some(true),
            ..CompareRow::default()
        },
        CompareRow {
            name: "link where a link is: unknown",
            op: &LINK,
            args: &[
                ("path", r#""/opt/app/current""#),
                ("to", r#""/opt/app/releases/2""#),
            ],
            script: vec![(
                "stat /opt/app/current",
                found("/opt/app/current", FileKind::Link),
            )],
            changed: None,
            ..CompareRow::default()
        },
        CompareRow {
            name: "link where a file is",
            op: &LINK,
            args: &[
                ("path", r#""/usr/local/bin/app""#),
                ("to", r#""/opt/app/bin/app""#),
            ],
            script: vec![("stat /usr/local/bin/app", file("/usr/local/bin/app", 0o755))],
            failure: Some(Code::WRONG_FILE_KIND),
            ..CompareRow::default()
        },
    ]);
}

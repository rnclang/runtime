//! The machine `posix` through a local transport, with each of the shells
//! that design/runtime.md, section 4.3, names: dash, bash and the shell of
//! BusyBox. These tests need a transport of their own or a prepared `PATH`.
//! The rules that hold for every machine are in `tests/matrix`.
//!
//! With `RCL_TEST_SHELLS=all`, as in CI on Linux, a missing shell or a
//! missing `setsid` fails the tests instead of skipping them.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Operation, Policy, Program, RunInfo, Scenario, Sequence, Settings, Step,
};
use rcl_rt::event::{Event as RunEvent, Position, Sink};
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{COMMAND, Channel, Event, Input, Posix, SCRIPTS, Stop, Transport};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{
    CERTIFICATE_STORES, DirectoryRequest, ExecRequest, ExecResult, Exit, Failure, Machine, Network,
    Progress, Removal, STORE_MAX, Source, WriteRequest,
};
use rcl_rt::op::{DIRECTORY, EXEC, FILE, FS_LIST, FS_READ, FS_STAT, LINK, PROBE, RANDOM_STRING};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos};

const SECOND: i64 = 1_000_000_000;

/// Longer than any call of these tests takes on a slow machine, and shorter
/// than what they wait for without an end: only a hang reaches it.
const HANG: Duration = Duration::from_secs(60);

/// A shell under test: a directory whose `sh` is that shell.
struct Shell {
    name: &'static str,
    dir: PathBuf,
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn required() -> bool {
    std::env::var("RCL_TEST_SHELLS").is_ok_and(|v| v == "all")
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// A directory of its own for a test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-posix-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

/// The shells of this machine.
fn shells(test: &str) -> Vec<Shell> {
    assert!(
        !required() || which("setsid").is_some(),
        "setsid is missing"
    );
    let mut found = Vec::new();
    for (name, program) in [("dash", "dash"), ("bash", "bash"), ("busybox", "busybox")] {
        let Some(path) = which(program) else {
            assert!(!required(), "the shell {name} is missing");
            eprintln!("skipped: no {name}");
            continue;
        };
        let dir = scratch(&format!("{test}-{name}"));
        symlink(&path, dir.join("sh")).unwrap();
        found.push(Shell { name, dir });
    }
    found
}

impl Shell {
    /// `PATH` with this shell as `sh`, before the directories of the
    /// program.
    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    fn machine(&self, leader: bool) -> Posix {
        let transport = Spawn::new().leader(leader).env("PATH", &self.path());
        Posix::new(self.name, Arc::new(transport))
    }
}

fn watch(clock: &SystemClock, nanos: Option<i64>) -> Watch<'_> {
    Watch {
        clock,
        deadline: nanos.map(|n| clock.elapsed() + n),
    }
}

/// A clock that only the test moves.
fn still() -> ManualClock {
    ManualClock::new(SystemClock::new().now())
}

fn exec(machine: &dyn Machine, request: &ExecRequest) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    machine.exec(request, &watch(&clock, None), &mut |_, _| {})
}

fn request(cmd: &[&str]) -> ExecRequest {
    ExecRequest {
        cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
        ..ExecRequest::default()
    }
}

/// A transport that records the commands that it starts.
struct Recording {
    inner: Spawn,
    commands: Mutex<Vec<Vec<String>>>,
}

impl Transport for Recording {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        self.commands.lock().unwrap().push(command.to_vec());
        self.inner.start(command, input, stop)
    }
}

#[test]
fn the_command_line_of_every_call_is_one_fixed_text() {
    let dir = scratch("command");
    let transport = Arc::new(Recording {
        inner: Spawn::new(),
        commands: Mutex::new(Vec::new()),
    });
    let machine = Posix::new("recorded", Arc::clone(&transport) as Arc<dyn Transport>);
    let file = dir.join("secret").to_str().unwrap().to_owned();
    let clock = SystemClock::new();
    let mut req = request(&["cat"]);
    req.env = vec![("TOKEN".into(), "s3cr3t-env".into())];
    req.stdin = b"s3cr3t-input".to_vec();
    exec(&machine, &req).unwrap();
    let write = WriteRequest {
        path: file.clone(),
        content: Some(b"s3cr3t-content".to_vec()),
        ..WriteRequest::default()
    };
    let endless = watch(&clock, None);
    machine.write(&write, &endless).unwrap();
    machine.stat(&file, &endless).unwrap();
    machine.list(dir.to_str().unwrap(), &endless).unwrap();
    let mut content = String::new();
    machine
        .read(&file, &endless)
        .unwrap()
        .read_to_string(&mut content)
        .unwrap();
    let sub = dir.join("sub").to_str().unwrap().to_owned();
    machine
        .directory(
            &DirectoryRequest {
                path: sub.clone(),
                ..DirectoryRequest::default()
            },
            &endless,
        )
        .unwrap();
    machine
        .link(&format!("{file}.link"), "secret", &endless)
        .unwrap();
    machine.remove(&sub, Removal::Directory, &endless).unwrap();
    let clock = still();
    let limits = Watch {
        clock: &clock,
        deadline: Some(1),
    };
    let r = machine
        .exec(
            &request(&["sh", "-c", "echo; sleep 300"]),
            &limits,
            // The process runs.
            &mut |_, _| clock.advance(1),
        )
        .unwrap();
    assert_eq!(r.stopped, Some(Code::TIMEOUT));
    let commands = transport.commands.lock().unwrap();
    assert!(commands.len() >= 10, "{}", commands.len());
    for command in commands.iter() {
        assert_eq!(command, &COMMAND, "every command is the fixed text");
    }
    let _ = fs::remove_dir_all(dir);
}

/// Whether the process `pid` exists and has not ended. A process that
/// ended stays as a zombie until its parent waits for it, and in a
/// container the first process may never do that.
fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with the signal 0 sends nothing and touches no memory.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let state = stat.rsplit(')').next().unwrap_or_default().trim_start();
    !state.starts_with('Z')
}

/// Waits until neither process is left. The last signal comes five seconds
/// after the first one.
fn gone(pids: &[i32], what: &str) {
    let until = Instant::now() + HANG;
    while pids.iter().any(|p| alive(*p)) {
        assert!(
            Instant::now() < until,
            "{what}: a process is left: {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits for the ids that the script of [`runaway`] writes: the shell, then
/// its child. `None` if they do not come.
fn pids(file: &Path) -> Option<Vec<i32>> {
    let until = Instant::now() + HANG;
    while Instant::now() < until {
        let text = fs::read_to_string(file).unwrap_or_default();
        let pids: Vec<i32> = text
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        if pids.len() == 2 {
            return Some(pids);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// A script that starts a child, writes both ids and never ends.
fn runaway(file: &Path) -> ExecRequest {
    let script = format!(
        "sleep 300 & echo $$ $! > '{}'; wait; sleep 300",
        file.display()
    );
    request(&["sh", "-c", &script])
}

/// Runs the script of [`runaway`], whose deadline passes when both of its
/// processes run. Calls `passed` right after that.
fn end_at_deadline(
    name: &str,
    machine: &dyn Machine,
    file: &Path,
    passed: impl FnOnce() + Send,
) -> (ExecResult, Vec<i32>) {
    let clock = still();
    let limits = Watch {
        clock: &clock,
        deadline: Some(SECOND),
    };
    let (r, pids, took) = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let pids = pids(file);
            // Also without the ids, or the call would not end.
            clock.advance(SECOND);
            let at = Instant::now();
            passed();
            (pids, at)
        });
        let r = machine.exec(&runaway(file), &limits, &mut |_, _| {});
        let ended = Instant::now();
        let (pids, at) = waiter.join().unwrap();
        (r, pids, ended.saturating_duration_since(at))
    });
    let r = r.unwrap_or_else(|e| panic!("{name}: {e}"));
    let pids = pids.unwrap_or_else(|| panic!("{name}: no ids in {}", file.display()));
    assert!(took < HANG, "{name}: the call hung");
    assert_eq!(r.stopped, Some(Code::TIMEOUT), "{name}");
    (r, pids)
}

/// The matrix starts the shells without a group where the machine has
/// `setsid`. Here the shell already leads one, as on a server of SSH.
#[test]
fn a_leader_of_a_group_ends_with_its_child_at_the_deadline() {
    let mut threads = Vec::new();
    for shell in shells("deadline") {
        let name = format!("{} as the leader of a group", shell.name);
        let file = shell.dir.join("pids");
        let machine = shell.machine(true);
        threads.push(std::thread::spawn(move || {
            let _shell = shell;
            let (r, pids) = end_at_deadline(&name, &machine, &file, || {});
            assert!(!r.alone, "{name}: the signals go to the group");
            gone(&pids, &name);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn without_a_group_and_setsid_only_the_process_ends() {
    let Some(dash) = which("dash") else {
        assert!(!required(), "dash is missing");
        return;
    };
    // A PATH with the tools of the test and no setsid.
    let dir = scratch("alone");
    for tool in ["sleep", "cat"] {
        symlink(which(tool).unwrap(), dir.join(tool)).unwrap();
    }
    symlink(dash, dir.join("sh")).unwrap();
    let transport = Spawn::new()
        .leader(false)
        .env("PATH", dir.to_str().unwrap());
    let machine = Posix::new("alone", Arc::new(transport));
    let file = dir.join("pids");
    let (r, pids) = end_at_deadline("dash alone", &machine, &file, || {});
    assert!(r.alone, "the signals reach only the process");
    gone(&pids[..1], "the process");
    assert!(alive(pids[1]), "its child is left");
    // SAFETY: kill(2) takes plain integers; the child is a process of
    // this test.
    unsafe { libc::kill(pids[1], libc::SIGKILL) };
    let _ = fs::remove_dir_all(dir);
}

/// What a slow connection does with the outputs of its commands.
#[derive(Default)]
struct Line {
    /// The outputs arrive.
    open: AtomicBool,
    /// How often a call looked for an output and got nothing, because the
    /// line was not open.
    looks: AtomicUsize,
}

/// A transport over a slow connection.
struct Slowly {
    inner: Spawn,
    line: Arc<Line>,
}

struct SlowChannel {
    inner: Box<dyn Channel>,
    line: Arc<Line>,
}

impl Transport for Slowly {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        Ok(Box::new(SlowChannel {
            inner: self.inner.start(command, input, stop)?,
            line: Arc::clone(&self.line),
        }))
    }
}

impl Channel for SlowChannel {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        let start = Instant::now();
        while !self.line.open.load(Ordering::SeqCst) {
            if wait.is_some_and(|wait| start.elapsed() >= wait) {
                self.line.looks.fetch_add(1, Ordering::SeqCst);
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.inner.next(wait)
    }

    fn detach(self: Box<Self>) {
        self.inner.detach();
    }
}

/// The deadline passes when the process runs, but before the runtime knows
/// its id: the connection holds the id back until the runtime has looked for
/// it twice after the deadline, so it has seen the deadline between them.
#[test]
fn a_process_of_a_slow_machine_ends_with_its_child_at_the_deadline() {
    for shell in shells("slowly") {
        let line = Arc::new(Line::default());
        let transport = Slowly {
            inner: Spawn::new().env("PATH", &shell.path()),
            line: Arc::clone(&line),
        };
        let machine = Posix::new(shell.name, Arc::new(transport));
        let file = shell.dir.join("pids");
        let (_, pids) = end_at_deadline(shell.name, &machine, &file, || {
            let before = line.looks.load(Ordering::SeqCst);
            let until = Instant::now() + HANG;
            while line.looks.load(Ordering::SeqCst) < before + 2 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
            line.open.store(true, Ordering::SeqCst);
        });
        gone(&pids, shell.name);
    }
}

/// A transport that waits for its machine before it starts a command, and
/// asks `stop` while it waits: `quiet` machines never answer, and others
/// answer at the first question.
struct Waiting {
    inner: Spawn,
    quiet: bool,
}

impl Transport for Waiting {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let until = Instant::now() + HANG;
        loop {
            if let Some(code) = stop() {
                return Err(Failure::new(code, Progress::NotStarted, "stopped"));
            }
            if !self.quiet {
                return self.inner.start(command, input, stop);
            }
            if Instant::now() >= until {
                let why = "the start was not stopped";
                return Err(Failure::new(
                    Code::CONNECTION_LOST,
                    Progress::NotStarted,
                    why,
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn a_start_ends_at_the_deadline_and_at_the_cancellation() {
    type Call = fn(&dyn Machine, &Watch<'_>) -> Result<(), Failure>;
    let calls: [(&str, Call); 2] = [
        ("exec", |machine, watch| {
            machine
                .exec(&request(&["true"]), watch, &mut |_, _| {})
                .map(drop)
        }),
        ("write", |machine, watch| {
            let request = WriteRequest {
                path: "/nonexistent/file".into(),
                content: Some(Vec::new()),
                ..WriteRequest::default()
            };
            machine.write(&request, watch).map(drop)
        }),
    ];
    let waiting = || Waiting {
        inner: Spawn::new(),
        quiet: true,
    };
    let sudo = Sudo::new(
        Arc::new(waiting()),
        "root",
        Some(b"password"),
        Duration::from_secs(10),
    )
    .unwrap();
    for (name, transport) in [
        ("plain", Arc::new(waiting()) as Arc<dyn Transport>),
        ("sudo", Arc::new(sudo)),
    ] {
        let machine = Posix::new(name, transport);
        for (call, run) in calls {
            for (cancel, code) in [(false, Code::TIMEOUT), (true, Code::CANCELED)] {
                let clock = SystemClock::new();
                let canceler = clock.canceler();
                let deadline = (!cancel).then_some(SECOND / 5);
                let failure = std::thread::scope(|scope| {
                    if cancel {
                        scope.spawn(move || {
                            std::thread::sleep(Duration::from_millis(200));
                            canceler.request();
                        });
                    }
                    run(&machine, &watch(&clock, deadline)).unwrap_err()
                });
                // A start that is not stopped fails with another code.
                assert_eq!(failure.code, code, "{name} {call}: {failure}");
                assert_eq!(failure.progress, Progress::NotStarted, "{name} {call}");
            }
        }
    }
}

/// The start of the script that ends a process comes after the stop of the
/// call, so that stop must not end it.
#[test]
fn the_signals_are_sent_through_a_transport_that_asks_for_the_stop() {
    let dir = scratch("asks");
    let file = dir.join("pids");
    let transport = Waiting {
        inner: Spawn::new(),
        quiet: false,
    };
    let machine = Posix::new("asks", Arc::new(transport));
    let (r, pids) = end_at_deadline("asks", &machine, &file, || {});
    let left = if r.alone { &pids[..1] } else { &pids[..] };
    gone(left, "asks");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_read_that_fails_in_the_middle_says_why() {
    for shell in shells("middle") {
        let cat = shell.dir.join("cat");
        let script = "#!/bin/sh\nprintf part\necho 'cat: the disk failed' >&2\nexit 1\n";
        fs::write(&cat, script).unwrap();
        fs::set_permissions(&cat, fs::Permissions::from_mode(0o755)).unwrap();
        let file = shell.dir.join("file");
        fs::write(&file, b"content").unwrap();
        for leader in [true, false] {
            let name = format!("{} leader={leader}", shell.name);
            let machine = shell.machine(leader);
            let mut content = Vec::new();
            let clock = SystemClock::new();
            let error = machine
                .read(file.to_str().unwrap(), &watch(&clock, None))
                .unwrap()
                .read_to_end(&mut content)
                .unwrap_err();
            let failure = Failure::from_io(error).unwrap();
            assert_eq!(content, b"part", "{name}");
            assert_eq!(
                (failure.code, failure.progress),
                (Code::FILE_ERROR, Progress::Completed),
                "{name}: {failure}"
            );
            for part in ["could not be read to its end", "the disk failed"] {
                assert!(failure.message.contains(part), "{name}: {failure}");
            }
        }
    }
}

/// Puts a program `tool` before the one of the machine. It writes its
/// process id and never ends, as a tool on a file system that stopped
/// answering.
fn hang(shell: &Shell, tool: &str) {
    let path = shell.dir.join(tool);
    fs::write(&path, "#!/bin/sh\necho $$ >\"$0.pid\"\nexec sleep 300\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Waits until the program of [`hang`] runs, and gives its process id.
fn hung(shell: &Shell, tool: &str) -> Option<i32> {
    let file = shell.dir.join(format!("{tool}.pid"));
    let until = Instant::now() + HANG;
    while Instant::now() < until {
        let text = fs::read_to_string(&file).unwrap_or_default();
        if let Some(pid) = text.strip_suffix('\n') {
            return pid.parse().ok();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// The result of the last step that ended.
#[derive(Default)]
struct Last(Option<Value>);

impl Sink for Last {
    fn event(&mut self, event: &RunEvent<'_>) {
        if let RunEvent::Finished { result, .. } = event {
            self.0 = Some((*result).clone());
        }
    }
}

/// A step, and the tool of the machine that hangs while it runs.
struct Row {
    tool: &'static str,
    op: &'static dyn Operation,
    args: Vec<(&'static str, Value)>,
}

/// The steps of the test below, with the entries of `dir`: the regular file
/// `file` and the link `link` to it.
fn rows(dir: &Path) -> Vec<Row> {
    let s = Value::str;
    let at = |name| s(dir.join(name).to_str().unwrap());
    let row = |tool, op, args| Row { tool, op, args };
    let cmd = || Value::list(vec![s("true")]);
    let new = |more| {
        let mut args = vec![("path", at("file")), ("content", s("new"))];
        args.extend(more);
        args
    };
    vec![
        row("stat", &FS_STAT, vec![("path", at("file"))]),
        row("stat", &FS_READ, vec![("path", at("file"))]),
        row("cat", &FS_READ, vec![("path", at("file"))]),
        row("stat", &FS_LIST, vec![("path", at(""))]),
        row(
            "rm",
            &FILE,
            vec![("path", at("file")), ("state", s("absent"))],
        ),
        row("stat", &FILE, new(None)),
        row("chmod", &FILE, new(Some(("backup", at("saved"))))),
        row("stat", &DIRECTORY, vec![("path", at(""))]),
        row(
            "chmod",
            &DIRECTORY,
            vec![("path", at("")), ("mode", Value::int(0o700))],
        ),
        row("mkdir", &DIRECTORY, vec![("path", at("new"))]),
        row(
            "readlink",
            &LINK,
            vec![("path", at("link")), ("to", s("new"))],
        ),
        row("mv", &LINK, vec![("path", at("link")), ("to", s("new"))]),
        row(
            "cat",
            &RANDOM_STRING,
            vec![("length", Value::int(12)), ("path", at("file"))],
        ),
        row("stat", &EXEC, vec![("cmd", cmd()), ("creates", at("file"))]),
        row("stat", &EXEC, vec![("cmd", cmd()), ("removes", at("file"))]),
        row(
            "stat",
            &PROBE,
            vec![("cmd", cmd()), ("creates", at("file"))],
        ),
    ]
}

/// The code and the outcome of a step whose tool hangs when its deadline
/// passes, or when the run is canceled. Then its tool has to end too, and
/// no new entry may be left.
fn stop(shell: &Shell, row: &Row, timeout: bool) -> String {
    let lit = |v: &Value| {
        let v = v.clone();
        Expr::new(Pos(0), move |_, _| Ok(v.clone()))
    };
    let mut step = Invocation::new(row.op, Pos(0));
    for (name, value) in &row.args {
        step = step.arg(name, lit(value)).unwrap();
    }
    let mut clock = ManualClock::new(SystemClock::new().now());
    if timeout {
        step = step.policy(Policy::Timeout, lit(&Value::duration(SECOND)));
    } else {
        clock = clock.canceling_at(SECOND);
    }
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(step)]),
        },
    };
    hang(shell, row.tool);
    let mut last = Last::default();
    let (pid, took) = std::thread::scope(|scope| {
        let hung = scope.spawn(|| {
            let pid = hung(shell, row.tool);
            clock.advance(SECOND);
            (pid, Instant::now())
        });
        let mut env = Env {
            clock: &clock,
            sink: &mut last,
            mode: &Run,
            target: &shell.machine(true),
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: RunInfo::default(),
        };
        let _ = rcl_rt::engine::run(&program, &mut env, vec![]);
        let ended = Instant::now();
        let (pid, stopped) = hung.join().unwrap();
        (pid, ended.saturating_duration_since(stopped))
    });
    let result = last.0.expect("the step ended");
    let result = result.as_record().unwrap();
    let error = result.field("error").and_then(Value::as_record);
    let show = |v: Option<&Value>| v.map_or("-".to_owned(), notation::write);
    let shown = format!(
        "{} outcome={}",
        show(error.and_then(|e| e.field("code"))),
        show(result.field("outcome"))
    );
    let pid = pid.unwrap_or_else(|| panic!("nothing ran {}: {shown}", row.tool));
    gone(&[pid], row.tool);
    assert!(took < HANG, "{took:?}: {shown}");
    // The script removes its new entry after its tool ended.
    let until = Instant::now() + HANG;
    while !leftovers(&shell.dir).is_empty() {
        assert!(Instant::now() < until, "{:?}", leftovers(&shell.dir));
        std::thread::sleep(Duration::from_millis(20));
    }
    shown
}

/// Every call ends at the deadline of its step and at the cancellation of
/// the run (execution.md, sections 3.5 and 8), also if a tool of the
/// machine hangs (rnclang/runtime#233). A check of `creates` or `removes`
/// that is ended starts nothing (operations.md, section 3.6).
#[test]
fn every_call_ends_at_the_deadline_and_at_the_cancellation() {
    let mut calls = Vec::new();
    for i in 0..rows(Path::new("/")).len() {
        for (timeout, code) in [(true, Code::TIMEOUT), (false, Code::CANCELED)] {
            for shell in shells(&format!("limits-{i}-{timeout}")) {
                calls.push((i, timeout, code, shell));
            }
        }
    }
    let check = |(i, timeout, code, shell): (usize, bool, Code, Shell)| {
        fs::write(shell.dir.join("file"), "old").unwrap();
        symlink("file", shell.dir.join("link")).unwrap();
        let row = rows(&shell.dir).swap_remove(i);
        let name = format!("{} {} {}", shell.name, row.op.info().name, row.tool);
        let started = if matches!(row.op.info().name, "exec" | "probe") {
            "notStarted"
        } else {
            "unknown"
        };
        assert_eq!(
            stop(&shell, &row, timeout),
            format!("\"{code}\" outcome=\"{started}\""),
            "{name}"
        );
    };
    // Most of the time the calls wait. All of them at once would be a load
    // that makes a slow machine miss the limits of the runtime itself.
    let calls = Mutex::new(calls);
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                loop {
                    let Some(call) = calls.lock().unwrap().pop() else {
                        break;
                    };
                    check(call);
                }
            });
        }
    });
}

/// The new file of a stream goes away when a stop comes after its content.
#[test]
fn a_write_that_is_stopped_after_its_content_leaves_no_new_file() {
    for shell in shells("stopped") {
        let file = shell.dir.join("file");
        fs::write(&file, "old").unwrap();
        hang(&shell, "cmp");
        let clock = ManualClock::new(SystemClock::new().now());
        let failure = std::thread::scope(|scope| {
            scope.spawn(|| {
                let pid = hung(&shell, "cmp");
                clock.advance(SECOND);
                assert!(pid.is_some(), "{}: nothing ran cmp", shell.name);
            });
            let request = WriteRequest {
                path: file.to_str().unwrap().to_owned(),
                ..WriteRequest::default()
            };
            let limits = Watch {
                clock: &clock,
                deadline: Some(SECOND),
            };
            let source = Source::Reader(Box::new(&b"new"[..]));
            shell.machine(true).write_from(&request, source, &limits)
        })
        .unwrap_err();
        assert_eq!(failure.code, Code::TIMEOUT, "{}: {failure}", shell.name);
        assert_eq!(fs::read(&file).unwrap(), b"old", "{}", shell.name);
        assert_eq!(leftovers(&shell.dir), [""; 0], "{}", shell.name);
    }
}

/// Entries that a write left behind.
fn leftovers(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.') && n.contains(".rcl"))
        .collect();
    names.sort();
    names
}

/// A group of the user of the test that a new file in `dir` does not get.
fn second_group(dir: &Path) -> u32 {
    let new = dir.join("group");
    fs::write(&new, "").unwrap();
    let given = fs::metadata(&new).unwrap().gid();
    fs::remove_file(&new).unwrap();
    let mut groups = vec![0 as libc::gid_t; 256];
    // SAFETY: `groups` has room for 256 entries.
    let n = unsafe { libc::getgroups(256, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(n).unwrap());
    groups
        .into_iter()
        .find(|g| *g != given)
        .expect("the user of the test belongs to a second group")
}

/// The copy for `backup` has the owner, the group and the lowest nine bits
/// of the mode of the old file, or it is for the user of the session alone.
#[test]
fn a_backup_is_as_private_as_the_old_file() {
    // SAFETY: geteuid has no arguments and cannot fail.
    let me = unsafe { libc::geteuid() };
    for shell in shells("backup") {
        let dir = scratch(&format!("backup-{}", shell.name));
        let group = second_group(&dir);
        let p = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        // Shows the entry that gets a mode, as it is before. Calls that take
        // an ACL away come first, so the last one gives the final mode.
        let log = p("chmod.log");
        let real = which("chmod").unwrap();
        stub(
            &shell.dir,
            "chmod",
            &format!("ls -ln \"$2\" >>'{log}'\nexec '{}' \"$@\"", real.display()),
        );
        let machine = shell.machine(false);
        let clock = SystemClock::new();
        // Only root can give a file to another user, as the owner of a
        // program with the set-user-ID bit is.
        let (user, bits) = if me == 0 {
            (1000, 0o6750)
        } else {
            (me, 0o2640)
        };
        for (there, refused) in [(false, false), (true, false), (false, true), (true, true)] {
            let row = format!("{}: there={there} refused={refused}", shell.name);
            let (file, copy) = (p("tool"), p("tool.bak"));
            for path in [&file, &copy, &log] {
                let _ = fs::remove_file(path);
            }
            fs::write(&file, "old").unwrap();
            std::os::unix::fs::chown(&file, Some(user), Some(group)).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(bits)).unwrap();
            if there {
                fs::write(&copy, "older").unwrap();
                fs::set_permissions(&copy, fs::Permissions::from_mode(0o666)).unwrap();
            }
            if refused {
                // The first call is for the file, and the second for the copy.
                let real = which("chown").unwrap();
                stub(
                    &shell.dir,
                    "chown",
                    &format!(
                        "[ ! -e '{0}' ] || exit 1\n: >'{0}'\nexec '{1}' \"$@\"",
                        p("called"),
                        real.display()
                    ),
                );
            }
            let written = machine.write(
                &WriteRequest {
                    path: file.clone(),
                    content: Some(b"new".to_vec()),
                    backup: Some(copy.clone()),
                    ..WriteRequest::default()
                },
                &watch(&clock, None),
            );
            let _ = fs::remove_file(shell.dir.join("chown"));
            let _ = fs::remove_file(p("called"));
            assert!(written.unwrap().changed, "{row}");
            assert_eq!(fs::read_to_string(&copy).unwrap(), "old", "{row}");
            let made = fs::metadata(&copy).unwrap();
            let got = (made.uid(), made.gid(), made.mode() & 0o7777);
            let want = if refused {
                (me, made.gid(), 0o600)
            } else {
                (user, group, bits & 0o777)
            };
            assert_eq!(got, want, "{row}");
            // The file itself keeps what it had.
            let now = fs::metadata(&file).unwrap();
            assert_eq!(
                (now.uid(), now.gid(), now.mode() & 0o7777),
                (user, group, bits),
                "{row}"
            );
            // Both new files are private until they have their owner and
            // their group.
            let log = fs::read_to_string(&log).unwrap();
            let lines: Vec<Vec<&str>> = log
                .lines()
                .map(|l| l.split_whitespace().collect())
                .collect();
            assert!(lines.len() >= 2, "{row}: {log}");
            let private = |l: &Vec<&str>| l[0].starts_with("-rw-------");
            assert!(lines.iter().all(private), "{row}: {log}");
            let last = lines.last().expect("a line");
            assert!(last[8].contains("/.tool.bak."), "{row}: {log}");
            if !refused {
                assert_eq!(last[2..4], [user.to_string(), group.to_string()], "{row}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Bytes without a short period, so that a piece that is lost, doubled or
/// moved shows.
fn content(len: usize) -> Vec<u8> {
    let mut x = 1_u32;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            x.to_be_bytes()[0]
        })
        .collect()
}

/// A reader that gives odd pieces and has to wait between them.
struct Slow {
    bytes: io::Cursor<Vec<u8>>,
    waits: bool,
}

impl Slow {
    fn new(bytes: Vec<u8>) -> Slow {
        Slow {
            bytes: io::Cursor::new(bytes),
            waits: false,
        }
    }
}

impl Read for Slow {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.waits = !self.waits;
        if self.waits {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let max = buf.len().min(9_973);
        self.bytes.read(&mut buf[..max])
    }
}

fn reader(slow: Slow) -> Source<'static> {
    Source::Reader(Box::new(slow))
}

fn write_from(machine: &dyn Machine, path: &Path, source: Source<'_>) -> Result<bool, Failure> {
    let clock = SystemClock::new();
    let request = WriteRequest {
        path: path.to_str().unwrap().to_owned(),
        ..WriteRequest::default()
    };
    machine
        .write_from(&request, source, &watch(&clock, None))
        .map(|written| written.changed)
}

/// A machine need not have `cmp`: the runtime compares the files then.
#[test]
fn a_machine_without_cmp_compares_all_the_same() {
    for shell in shells("no-cmp") {
        for tool in [
            "cat", "chmod", "chown", "ln", "ls", "mkdir", "mv", "readlink", "rm", "rmdir", "sleep",
            "stat", "sync",
        ] {
            symlink(which(tool).unwrap(), shell.dir.join(tool)).unwrap();
        }
        let transport = Spawn::new().env("PATH", shell.dir.to_str().unwrap());
        let machine = Posix::new(shell.name, Arc::new(transport));
        let found = exec(&machine, &request(&["sh", "-c", "command -v cmp"])).unwrap();
        assert_ne!(found.exit, Exit::Code(0), "{}: cmp is there", shell.name);
        let dir = scratch("no-cmp-dir");
        let to = dir.join("to");
        let bytes = content(300_000);
        let mut other = bytes.clone();
        other[299_999] ^= 1;
        for (row, bytes, changed) in [
            ("a new file", &bytes, true),
            ("the same content", &bytes, false),
            ("one other byte", &other, true),
        ] {
            let source = reader(Slow::new(bytes.clone()));
            let written = write_from(&machine, &to, source).unwrap();
            assert_eq!(written, changed, "{}: {row}", shell.name);
            assert!(fs::read(&to).unwrap() == *bytes, "{}: {row}", shell.name);
        }
        assert_eq!(leftovers(&dir), Vec::<String>::new(), "{}", shell.name);
        let _ = fs::remove_dir_all(&dir);
    }
}

/// `ls` says that the old file has an ACL, and nothing can give it to the new
/// one: the old file stays.
#[cfg(target_os = "linux")]
#[test]
fn an_acl_that_no_program_can_copy_is_not_lost() {
    // The user 1 may read: a version, and entries of a tag, rights and an id.
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, rights, id) in [
        (0x01u16, 6u16, u32::MAX),
        (0x02, 4, 1),
        (0x04, 0, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(rights.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    // The ls of BusyBox shows no ACL.
    for shell in shells("no-acl").iter().filter(|s| s.name != "busybox") {
        for tool in [
            "cat", "chmod", "chown", "cp", "ls", "mv", "readlink", "rm", "stat", "sync",
        ] {
            symlink(which(tool).unwrap(), shell.dir.join(tool)).unwrap();
        }
        let transport = Spawn::new().env("PATH", shell.dir.to_str().unwrap());
        let machine = Posix::new(shell.name, Arc::new(transport));
        let dir = scratch("no-acl-dir");
        let to = dir.join("to");
        fs::write(&to, "old").unwrap();
        let path = std::ffi::CString::new(to.to_str().unwrap()).unwrap();
        // SAFETY: the names are C strings, and the value has its length.
        let rc = unsafe {
            libc::setxattr(
                path.as_ptr(),
                c"system.posix_acl_access".as_ptr(),
                acl.as_ptr().cast(),
                acl.len(),
                0,
            )
        };
        assert_eq!(rc, 0, "{}", io::Error::last_os_error());
        let clock = SystemClock::new();
        let request = WriteRequest {
            path: to.to_str().unwrap().to_owned(),
            content: Some(b"new".to_vec()),
            ..WriteRequest::default()
        };
        let failure = machine.write(&request, &watch(&clock, None)).unwrap_err();
        assert_eq!(failure.code, Code::PERMISSION_DENIED, "{failure}");
        assert_eq!(fs::read_to_string(&to).unwrap(), "old", "{}", shell.name);
        assert_eq!(leftovers(&dir), Vec::<String>::new(), "{}", shell.name);
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A link that leads to itself is removed before the new one takes its
/// place, if `mv` refuses it. It comes back if `mv` fails again.
#[test]
fn a_link_that_cannot_be_replaced_stays() {
    for shell in shells("no-mv") {
        let mv = shell.dir.join("mv");
        fs::write(&mv, "#!/bin/sh\necho no room >&2\nexit 1\n").unwrap();
        fs::set_permissions(&mv, fs::Permissions::from_mode(0o755)).unwrap();
        let machine = shell.machine(true);
        let dir = scratch("no-mv-dir");
        for to in ["loop", "nothing", "."] {
            let link = dir.join("loop");
            symlink(to, &link).unwrap();
            let clock = SystemClock::new();
            let failure = machine
                .link(link.to_str().unwrap(), "new", &watch(&clock, None))
                .unwrap_err();
            assert_eq!(failure.code, Code::FILE_ERROR, "{}: {to}", shell.name);
            assert!(failure.message.contains("no room"), "{failure}");
            assert_eq!(fs::read_link(&link).unwrap(), Path::new(to));
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "{to}");
            fs::remove_file(&link).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A stop that comes while a link that leads to itself is gone does not end
/// the script before the new one is there.
#[test]
fn a_link_that_is_being_replaced_does_not_get_lost() {
    for shell in shells("slow-mv") {
        let mv = shell.dir.join("mv");
        // The first call refuses, as the mv of BusyBox. The second is slow.
        let text = "#!/bin/sh\nif [ ! -e \"$0.first\" ]; then : >\"$0.first\"; exit 1; fi\n\
                    echo $$ >\"$0.pid\"; sleep 1; exec /bin/mv \"$@\"\n";
        fs::write(&mv, text).unwrap();
        fs::set_permissions(&mv, fs::Permissions::from_mode(0o755)).unwrap();
        let link = shell.dir.join("loop");
        symlink("loop", &link).unwrap();
        let clock = ManualClock::new(SystemClock::new().now());
        let (failure, pid) = std::thread::scope(|scope| {
            let stopped = scope.spawn(|| {
                let pid = hung(&shell, "mv");
                clock.advance(SECOND);
                pid
            });
            let limits = Watch {
                clock: &clock,
                deadline: Some(SECOND),
            };
            let result = shell
                .machine(true)
                .link(link.to_str().unwrap(), "new", &limits);
            (result.unwrap_err(), stopped.join().unwrap())
        });
        assert_eq!(failure.code, Code::TIMEOUT, "{}: {failure}", shell.name);
        gone(&[pid.unwrap()], "mv");
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("new"),
            "{}",
            shell.name
        );
        assert_eq!(leftovers(&shell.dir), [""; 0], "{}", shell.name);
    }
}

/// The report of a program that cannot start becomes the failure. It is not
/// shown as output. The exit code 127 of a program that started is its own.
#[test]
fn a_program_that_cannot_start_is_told_from_one_that_ends_with_127() {
    for shell in shells("lost") {
        let program = shell.dir.join("lost");
        fs::write(&program, "#!/no/such\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let clock = SystemClock::new();
        let mut shown = Vec::new();
        let failure = shell
            .machine(true)
            .exec(
                &request(&[program.to_str().unwrap()]),
                &watch(&clock, None),
                &mut |_, bytes| shown.extend_from_slice(bytes),
            )
            .unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (Code::START_FAILED, Progress::NotStarted),
            "{failure}"
        );
        assert!(
            failure.message.contains("interpreter /no/such"),
            "{failure}"
        );
        let shown = String::from_utf8(shown).unwrap();
        for text in [&shown, &failure.message.to_string()] {
            assert!(!text.contains("rclmark"), "{}: {text}", shell.name);
        }

        fs::write(&program, "#!/bin/sh\necho out\necho err >&2\nexit 127\n").unwrap();
        let result = exec(&shell.machine(true), &request(&[program.to_str().unwrap()])).unwrap();
        assert_eq!(
            (result.exit, &result.stdout[..], &result.stderr[..]),
            (Exit::Code(127), &b"out\n"[..], &b"err\n"[..]),
            "{}",
            shell.name
        );
    }
}

/// A transport whose connection takes only the first bytes of an input and
/// then ends it, as a server of SSH does when the connection breaks.
struct Cut {
    under: Spawn,
    after: u64,
}

impl Transport for Cut {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        self.under
            .start(command, Box::new(input.take(self.after)), stop)
    }
}

/// The end of the input is not the end of the content: a part of it never
/// takes the place of the target.
#[test]
fn a_part_of_the_content_never_replaces_the_target() {
    for shell in shells("cut") {
        let dir = scratch("cut-dir");
        let to = dir.join("to");
        fs::write(&to, "old").unwrap();
        let machine = Posix::new(
            shell.name,
            Arc::new(Cut {
                under: Spawn::new().env("PATH", &shell.path()),
                after: 200_000,
            }),
        );
        let source = reader(Slow::new(content(5_000_000)));
        let failure = write_from(&machine, &to, source).unwrap_err();
        assert_eq!(
            (failure.code, failure.changed),
            (Code::FILE_ERROR, false),
            "{}: {failure}",
            shell.name
        );
        assert_eq!(fs::read_to_string(&to).unwrap(), "old", "{}", shell.name);
        assert_eq!(leftovers(&dir), Vec::<String>::new(), "{}", shell.name);
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The words of a script that stand where a command stands.
fn commands(script: &str) -> Vec<String> {
    const STARTS: [&str; 8] = ["then", "do", "else", "elif", "if", "while", "!", "{"];
    let mut found = Vec::new();
    for line in script.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        // Drop quoted text, then split at the separators of commands.
        let mut plain = String::new();
        let mut quote = None;
        for c in line.chars() {
            match (quote, c) {
                (None, '\'' | '"') => quote = Some(c),
                (Some(q), c) if c == q => quote = None,
                (None, c) => plain.push(c),
                (Some(_), _) => {}
            }
        }
        let plain = plain
            .replace(">&", ">")
            .replace("$(", ";")
            .replace(['(', ')', '|', '&'], ";");
        for part in plain.split(';') {
            let mut words = part.split_whitespace().peekable();
            while let Some(w) = words.peek() {
                if STARTS.contains(w) || w.contains('=') && !w.starts_with('-') {
                    words.next();
                } else {
                    break;
                }
            }
            if let Some(w) = words.next() {
                found.push(w.to_owned());
            }
        }
    }
    found
}

/// The kernel is the name that `uname -s` prints. A machine without
/// `uname`, a `uname` that fails and one that prints nothing do not name
/// their system: `RCL5307`. A `uname` that does not end in time is
/// `RCL5301` (sessions.md, section 4.2).
#[test]
fn the_kernel_is_the_name_that_uname_prints() {
    let local = std::process::Command::new("uname")
        .arg("-s")
        .output()
        .unwrap();
    let local = String::from_utf8(local.stdout).unwrap();
    let clock = SystemClock::new();
    for shell in shells("kernel") {
        let machine = shell.machine(true);
        let name = machine.read_kernel(&watch(&clock, Some(180 * SECOND)));
        assert_eq!(name.unwrap(), local.trim(), "{}", shell.name);
        let rows: [(&str, Option<&str>, &str); 3] = [
            ("none", None, "it has no uname"),
            ("fails", Some("exit 1"), "uname -s failed"),
            ("empty", Some("exit 0"), "uname -s printed nothing"),
        ];
        for (case, body, why) in rows {
            let dir = scratch(&format!("kernel-{}-{case}", shell.name));
            if let Some(body) = body {
                let uname = dir.join("uname");
                fs::write(&uname, format!("#!/bin/sh\n{body}\n")).unwrap();
                fs::set_permissions(&uname, fs::Permissions::from_mode(0o755)).unwrap();
            }
            // Only the shell and the uname of the case.
            let path = format!("{}:{}", shell.dir.display(), dir.display());
            let bare = Posix::new(
                "bare",
                Arc::new(Spawn::new().leader(true).env("PATH", &path)),
            );
            let failure = bare
                .read_kernel(&watch(&clock, Some(180 * SECOND)))
                .unwrap_err();
            assert_eq!(
                (failure.code, failure.progress),
                (Code::SYSTEM_MISMATCH, Progress::NotStarted),
                "{} {case}: {failure}",
                shell.name
            );
            assert!(
                failure.message.contains("bare") && failure.message.contains(why),
                "{} {case}: {failure}",
                shell.name
            );
            let _ = fs::remove_dir_all(&dir);
        }
        let dir = scratch(&format!("kernel-{}-slow", shell.name));
        let uname = dir.join("uname");
        fs::write(&uname, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&uname, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", dir.display(), shell.path());
        let slow = Posix::new(
            "slow",
            Arc::new(Spawn::new().leader(true).env("PATH", &path)),
        );
        let failure = slow.read_kernel(&watch(&clock, Some(SECOND))).unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (Code::HOST_UNREACHABLE, Progress::NotStarted),
            "{} slow: {failure}",
            shell.name
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Writes the program `name` with the lines `body` into `dir`.
fn stub(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// The boot id is the one of the kernel on Linux, and the second of
/// `kern.boottime` on macOS (operations.md, section 5.3).
#[test]
fn the_boot_id_is_the_one_of_the_system() {
    let clock = SystemClock::new();
    for shell in shells("boot") {
        let machine = shell.machine(true);
        let id = machine
            .boot_id(&watch(&clock, Some(180 * SECOND)))
            .unwrap_or_else(|f| panic!("{}: {f}", shell.name));
        if cfg!(target_os = "linux") {
            let file = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
            assert_eq!(id, file.trim_end(), "{}", shell.name);
            continue;
        }
        assert!(id.parse::<u64>().is_ok(), "{}: {id:?}", shell.name);
        let rows = [
            (
                "echo '{ sec = 1700000000, usec = 123456 } Tue Nov 14 22:13:20 2023'",
                Ok("1700000000"),
            ),
            ("exit 1", Err("sysctl does not know kern.boottime")),
            ("exit 0", Err("is empty")),
        ];
        for (body, want) in rows {
            let dir = scratch(&format!("boot-programs-{}", shell.name));
            stub(&dir, "sysctl", body);
            let path = format!("{}:{}", dir.display(), shell.path());
            let machine = Posix::new("m", Arc::new(Spawn::new().leader(true).env("PATH", &path)));
            match (machine.boot_id(&watch(&clock, Some(180 * SECOND))), want) {
                (Ok(id), Ok(want)) => assert_eq!(id, want, "{}", shell.name),
                (Err(f), Err(want)) => {
                    assert_eq!(f.code, Code::OPERATION_FAILED, "{}: {f}", shell.name);
                    assert!(f.message.contains(want), "{}: {f}", shell.name);
                }
                (got, _) => panic!("{} {body}: {got:?}", shell.name),
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

/// `reboot` starts `systemctl reboot`, or `shutdown -r now` without
/// `systemctl` (sessions.md, section 5.3). The programs here only write down
/// how they were started: a row whose program is not one of the test does
/// not run.
#[test]
fn a_reboot_starts_the_program_of_the_system() {
    // The script searches these directories after those of PATH.
    let real = ["/usr/sbin/systemctl", "/sbin/systemctl"]
        .iter()
        .any(|p| Path::new(p).exists());
    const NOTE: &str = "echo \"${0##*/} $*\" >>\"${0%/*}/log\"";
    // What the program does after its note, the programs of the machine, the
    // note, and the failure.
    type Row = (
        &'static str,
        &'static [&'static str],
        &'static str,
        Option<(Code, Progress)>,
    );
    let rows: [Row; 4] = [
        ("", &["systemctl", "shutdown"], "systemctl reboot\n", None),
        ("", &["shutdown"], "shutdown -r now\n", None),
        (
            "echo 'Access denied' >&2; exit 1",
            &["systemctl", "shutdown"],
            "systemctl reboot\n",
            Some((Code::OPERATION_FAILED, Progress::Unknown)),
        ),
        // The shutdown ends the shell of the call too. The program ignores
        // its own signal: on macOS 27.2 a process that ends by a signal to
        // its own group ends before the older members get it.
        (
            "trap '' TERM; kill -TERM 0",
            &["systemctl", "shutdown"],
            "systemctl reboot\n",
            Some((Code::CONNECTION_LOST, Progress::Unknown)),
        ),
    ];
    let clock = SystemClock::new();
    for shell in shells("reboot") {
        for (then, programs, log, want) in &rows {
            if real && !programs.contains(&"systemctl") {
                eprintln!("skipped: this machine has systemctl in /usr/sbin or /sbin");
                continue;
            }
            let dir = scratch(&format!("reboot-programs-{}", shell.name));
            for program in *programs {
                stub(&dir, program, &format!("{NOTE}\n{then}"));
            }
            // Only the shell and the programs of the test. The shell of the
            // call leads a group of its own, so the signal of the last row
            // stays in it.
            let path = format!("{}:{}", shell.dir.display(), dir.display());
            let machine = Posix::new("m", Arc::new(Spawn::new().leader(true).env("PATH", &path)));
            let failure = machine.reboot(&watch(&clock, Some(180 * SECOND))).err();
            assert_eq!(
                fs::read_to_string(dir.join("log")).unwrap_or_default(),
                *log,
                "{} {then:?}: {failure:?}",
                shell.name
            );
            assert_eq!(
                failure.as_ref().map(|f| (f.code, f.progress)),
                *want,
                "{} {then:?}: {failure:?}",
                shell.name
            );
            if then.starts_with("echo") {
                let message = failure.unwrap().message;
                assert!(message.contains("Access denied"), "{message}");
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[test]
fn the_network_settings_of_a_machine() {
    let system = CERTIFICATE_STORES
        .iter()
        .find(|path| Path::new(path).is_file())
        .map(|path| fs::read(path).unwrap())
        .unwrap_or_default();
    let clock = SystemClock::new();
    for shell in shells("network") {
        let name = shell.name;
        let file = shell.dir.join("it's a store");
        let large = shell.dir.join("large");
        fs::write(&file, b"a certificate\0\xff").unwrap();
        let most = usize::try_from(STORE_MAX).unwrap();
        fs::write(&large, vec![b'x'; most + 5]).unwrap();
        let missing = shell.dir.join("missing");
        let rows = [
            (&file, b"a certificate\0\xff".to_vec()),
            (&large, vec![b'x'; most]),
            // A file that is not there, and a directory, are passed over.
            (&missing, system.clone()),
            (&shell.dir, system.clone()),
        ];
        for (named, want) in rows {
            let set = [
                ("https_proxy", "http://me:it's $HOME `id`@proxy:1"),
                ("HTTPS_PROXY", ""),
                ("http_proxy", "http://b\nhttps_proxy=c"),
                ("all_proxy", ""),
                ("ALL_PROXY", " spaces "),
                ("no_proxy", "\n*"),
                ("NO_PROXY", "*"),
                ("SSL_CERT_FILE", named.to_str().unwrap()),
            ];
            let transport = set
                .iter()
                .fold(Spawn::new().env("PATH", &shell.path()), |t, (n, v)| {
                    t.env(n, v)
                });
            let machine = Posix::new(name, Arc::new(transport));
            let got = machine.settings(&watch(&clock, None)).unwrap();
            let pair = |n: &str, v: &str| (n.to_owned(), v.to_owned());
            assert_eq!(
                got.variables,
                [
                    pair("https_proxy", "http://me:it's $HOME `id`@proxy:1"),
                    pair("http_proxy", "http://b"),
                    pair("ALL_PROXY", " spaces "),
                    pair("NO_PROXY", "*"),
                ],
                "{name}"
            );
            assert!(got.store == want, "{name} {named:?}: {}", got.store.len());
        }

        // The machine is asked once.
        let transport = Spawn::new()
            .env("PATH", &shell.path())
            .env("SSL_CERT_FILE", file.to_str().unwrap());
        let machine = Posix::new(name, Arc::new(transport));
        let first = machine.settings(&watch(&clock, None)).unwrap();
        fs::write(&file, b"another one").unwrap();
        assert_eq!(machine.settings(&watch(&clock, None)).unwrap(), first);

        let failure = shell
            .machine(true)
            .settings(&watch(&clock, Some(0)))
            .unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (Code::TIMEOUT, Progress::NotStarted),
            "{name}"
        );

        // The deadline also ends a store that comes without a pause.
        let cat = shell.dir.join("cat");
        fs::write(&cat, "#!/bin/sh\nwhile :; do echo x; done\n").unwrap();
        fs::set_permissions(&cat, fs::Permissions::from_mode(0o755)).unwrap();
        let transport = Spawn::new()
            .env("PATH", &shell.path())
            .env("SSL_CERT_FILE", file.to_str().unwrap());
        let failure = Posix::new(name, Arc::new(transport))
            .settings(&watch(&clock, Some(SECOND / 5)))
            .unwrap_err();
        assert_eq!(failure.code, Code::TIMEOUT, "{name}: {failure}");
    }
}

#[test]
fn the_scripts_use_only_the_programs_of_sessions_md() {
    let sessions = fs::read_to_string(rcl_spec::dir().join("spec/sessions.md")).unwrap();
    let row = sessions
        .lines()
        .find(|l| l.starts_with("| `ssh` | An SSH server"))
        .expect("the row of ssh in section 5.3");
    let mut allowed: Vec<String> = row
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    // The tool that a machine can lack, which section 5.3 names below the
    // table.
    allowed.push("setsid".into());
    // Used only where it is there: same.sh looks for it first, and the
    // runtime compares the files itself on a machine without it.
    allowed.push("cmp".into());
    // The same: rcl_known tells an unknown owner from a missing right with
    // it, and without it the failure of chown counts.
    allowed.push("find".into());
    // Not a program: it is built into bash, and exec.sh uses it only there.
    allowed.push("shopt".into());
    // The programs of `reboot`, in a paragraph of their own.
    let reboot = sessions
        .lines()
        .find(|l| l.starts_with("`reboot` ([operations.md]"))
        .expect("the paragraph of reboot in section 5.3");
    allowed.extend(reboot.split('`').skip(1).step_by(2).map(str::to_owned));
    // Built into every POSIX shell, and the words of its grammar.
    let builtins = [
        "[", "break", "case", "cd", "command", "continue", "esac", "eval", "exec", "exit",
        "export", "false", "fi", "for", "in", "kill", "printf", "read", "return", "set", "shift",
        "test", "trap", "true", "ulimit", "umask", "unset", "until", "wait", "done", "}", ":",
        "esac;", ";;",
    ];
    let mut scripts: Vec<(&str, &str)> = SCRIPTS.to_vec();
    scripts.push(("bootstrap", COMMAND[4]));
    for (file, script) in scripts {
        for word in commands(script) {
            let word = word.trim_end_matches(';');
            // Only a word that can name a program is one.
            let name = word.starts_with(|c: char| c.is_ascii_alphabetic())
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
            let ok = !name
                || word.starts_with("rcl_")
                || builtins.contains(&word)
                || allowed.iter().any(|a| a == word);
            assert!(
                ok,
                "{file} runs {word:?}, which sessions.md, section 5.3, does not list"
            );
        }
    }
}

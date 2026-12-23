//! The machine `posix` through a local transport, with each of the shells
//! that design/runtime.md, section 4.3, names: dash, bash and the shell of
//! BusyBox. Each test runs once for each shell that the machine has, and in
//! two arrangements: the transport starts the shell as the leader of a
//! process group, as a server of SSH does, or it does not, as `sudo` does.
//!
//! With `RCL_TEST_SHELLS=all`, as in CI on Linux, a missing shell or a
//! missing `setsid` fails the tests instead of skipping them.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{COMMAND, Channel, Input, Posix, SCRIPTS, Stop, Transport};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{
    CERTIFICATE_STORES, CreateRequest, Created, DirectoryRequest, ExecRequest, ExecResult, Exit,
    Failure, FileKind, Machine, Network, Progress, Removal, STORE_MAX, Source, WriteRequest,
};

const SECOND: i64 = 1_000_000_000;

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

/// Runs `check` on every shell in both arrangements.
fn each(test: &str, check: impl Fn(&str, &dyn Machine)) {
    for shell in shells(test) {
        for leader in [true, false] {
            let machine = shell.machine(leader);
            check(&format!("{} leader={leader}", shell.name), &machine);
        }
    }
}

#[test]
fn exit_codes_signals_and_outputs() {
    type Row = (&'static [&'static str], Exit, &'static [u8], &'static [u8]);
    let rows: [Row; 7] = [
        (&["true"], Exit::Code(0), b"", b""),
        (&["false"], Exit::Code(1), b"", b""),
        (&["sh", "-c", "exit 42"], Exit::Code(42), b"", b""),
        (&["sh", "-c", "exit 143"], Exit::Code(143), b"", b""),
        (
            &["sh", "-c", "printf 'out\\n'; printf 'err' >&2; exit 3"],
            Exit::Code(3),
            b"out\n",
            b"err",
        ),
        (&["sh", "-c", "kill -TERM $$"], Exit::Signal(15), b"", b""),
        (&["printf", "a\\377b'c"], Exit::Code(0), b"a\xffb'c", b""),
    ];
    each("exit", |name, machine| {
        for (cmd, exit, stdout, stderr) in rows {
            let r = exec(machine, &request(cmd)).unwrap();
            assert_eq!(r.exit, exit, "{name} {cmd:?}");
            assert_eq!(r.stdout, stdout, "{name} {cmd:?}");
            assert_eq!(r.stderr, stderr, "{name} {cmd:?}");
            assert_eq!(r.stopped, None, "{name} {cmd:?}");
        }
    });
}

#[test]
fn arguments_environment_directory_and_input_arrive_unchanged() {
    each("values", |name, machine| {
        let odd = "it's a \"test\" $HOME `id` \\ * \n end";
        let r = exec(machine, &request(&["printf", "%s|%s", odd, ""])).unwrap();
        assert_eq!(r.stdout, format!("{odd}|").as_bytes(), "{name}");

        let mut req = request(&["sh", "-c", "printf '%s' \"$RCL_A\""]);
        req.env = vec![("RCL_A".into(), odd.into())];
        assert_eq!(
            exec(machine, &req).unwrap().stdout,
            odd.as_bytes(),
            "{name}"
        );

        let mut req = request(&["pwd"]);
        req.workdir = Some("/".into());
        assert_eq!(exec(machine, &req).unwrap().stdout, b"/\n", "{name}");

        let mut req = request(&["cat"]);
        req.stdin = b"some input\nwith rclmark-0 lines\n\0bytes".to_vec();
        let out = exec(machine, &req).unwrap().stdout;
        assert_eq!(out, req.stdin, "{name}");
        assert_eq!(exec(machine, &request(&["cat"])).unwrap().stdout, b"");

        let script = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2";
        let r = exec(machine, &request(&["sh", "-c", script])).unwrap();
        assert_eq!(
            (r.stdout.len(), r.stderr.len()),
            (300_000, 300_000),
            "{name}"
        );
    });
}

#[test]
fn programs_that_cannot_start() {
    each("start", |name, machine| {
        let mut no_workdir = request(&["true"]);
        no_workdir.workdir = Some("/no/such/directory".into());
        let mut file_workdir = request(&["true"]);
        file_workdir.workdir = Some("/bin/sh".into());
        let mut empty_path = request(&["true"]);
        empty_path.env = vec![("PATH".into(), "/no/such/directory".into())];
        let mut reserved = request(&["true"]);
        reserved.env = vec![("UID".into(), "0".into())];
        let rows = [
            (request(&["rcl-no-such-program"]), Code::PROGRAM_NOT_FOUND),
            (request(&["/no/such/program"]), Code::PROGRAM_NOT_FOUND),
            (empty_path, Code::PROGRAM_NOT_FOUND),
            (no_workdir, Code::START_FAILED),
            (file_workdir, Code::START_FAILED),
            (request(&["/"]), Code::START_FAILED),
            (reserved, Code::OPERATION_FAILED),
        ];
        for (req, code) in rows {
            let failure = exec(machine, &req).unwrap_err();
            assert_eq!(failure.code, code, "{name} {req:?}: {failure}");
            assert_eq!(failure.progress, Progress::NotStarted, "{name} {req:?}");
        }
    });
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
    machine.write(&write, &watch(&clock, None)).unwrap();
    machine.stat(&file).unwrap();
    machine.list(dir.to_str().unwrap()).unwrap();
    let mut content = String::new();
    machine
        .read(&file)
        .unwrap()
        .read_to_string(&mut content)
        .unwrap();
    let sub = dir.join("sub").to_str().unwrap().to_owned();
    machine
        .directory(&DirectoryRequest {
            path: sub.clone(),
            ..DirectoryRequest::default()
        })
        .unwrap();
    machine.link(&format!("{file}.link"), "secret").unwrap();
    machine.remove(&sub, Removal::Directory).unwrap();
    let r = machine
        .exec(
            &request(&["sleep", "30"]),
            &watch(&clock, Some(SECOND / 2)),
            &mut |_, _| {},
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

/// Waits until neither process is left, or fails after `limit`.
fn gone(pids: &[i32], limit: Duration, what: &str) {
    let until = Instant::now() + limit;
    while pids.iter().any(|p| alive(*p)) {
        assert!(
            Instant::now() < until,
            "{what}: a process is left: {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The ids that the script of [`runaway`] wrote: the shell, then its child.
fn pids(file: &Path) -> Vec<i32> {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let text = fs::read_to_string(file).unwrap_or_default();
        let pids: Vec<i32> = text
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        if pids.len() == 2 {
            return pids;
        }
        assert!(Instant::now() < until, "no ids in {}", file.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A script that starts a child, writes both ids and never ends.
fn runaway(file: &Path) -> ExecRequest {
    let script = format!(
        "sleep 300 & echo $$ $! > '{}'; wait; sleep 300",
        file.display()
    );
    request(&["sh", "-c", &script])
}

fn end_at_deadline(name: &str, machine: &dyn Machine, file: &Path) -> (ExecResult, Vec<i32>) {
    let clock = SystemClock::new();
    let start = Instant::now();
    let r = machine
        .exec(&runaway(file), &watch(&clock, Some(SECOND)), &mut |_, _| {})
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "{name} took too long"
    );
    assert_eq!(r.stopped, Some(Code::TIMEOUT), "{name}");
    (r, pids(file))
}

#[test]
fn a_process_and_its_child_end_at_the_deadline() {
    let mut threads = Vec::new();
    for shell in shells("deadline") {
        let name = format!("{} as the leader of a group", shell.name);
        let file = shell.dir.join("pids");
        let machine = shell.machine(true);
        threads.push(std::thread::spawn(move || {
            let _shell = shell;
            let (r, pids) = end_at_deadline(&name, &machine, &file);
            assert!(!r.alone, "{name}: the signals go to the group");
            gone(&pids, Duration::from_secs(8), &name);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
}

#[test]
fn a_process_and_its_child_end_at_the_deadline_without_a_group_through_setsid() {
    if which("setsid").is_none() {
        assert!(!required(), "setsid is missing");
        eprintln!("skipped: no setsid");
        return;
    }
    let mut threads = Vec::new();
    for shell in shells("setsid") {
        let name = format!("{} through setsid", shell.name);
        let file = shell.dir.join("pids");
        let machine = shell.machine(false);
        threads.push(std::thread::spawn(move || {
            let _shell = shell;
            let (r, pids) = end_at_deadline(&name, &machine, &file);
            assert!(!r.alone, "{name}: the signals go to the group");
            gone(&pids, Duration::from_secs(8), &name);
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
    let (r, pids) = end_at_deadline("dash alone", &machine, &file);
    assert!(r.alone, "the signals reach only the process");
    gone(&pids[..1], Duration::from_secs(8), "the process");
    assert!(alive(pids[1]), "its child is left");
    // SAFETY: kill(2) takes plain integers; the child is a process of
    // this test.
    unsafe { libc::kill(pids[1], libc::SIGKILL) };
    let _ = fs::remove_dir_all(dir);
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
        let until = Instant::now() + Duration::from_secs(10);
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
                let start = Instant::now();
                let failure = std::thread::scope(|scope| {
                    if cancel {
                        scope.spawn(move || {
                            std::thread::sleep(Duration::from_millis(200));
                            canceler.request();
                        });
                    }
                    run(&machine, &watch(&clock, deadline)).unwrap_err()
                });
                assert_eq!(failure.code, code, "{name} {call}: {failure}");
                assert_eq!(failure.progress, Progress::NotStarted, "{name} {call}");
                assert!(
                    start.elapsed() < Duration::from_secs(4),
                    "{name} {call} took too long"
                );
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
    let (r, pids) = end_at_deadline("asks", &machine, &file);
    let left = if r.alone { &pids[..1] } else { &pids[..] };
    gone(left, Duration::from_secs(8), "asks");
    let _ = fs::remove_dir_all(dir);
}

/// The deadline passes when the output has come, however long the machine
/// needs for the start of the shell.
#[test]
fn a_deadline_before_the_process_ends_keeps_what_it_wrote() {
    each("partial", |name, machine| {
        let clock = ManualClock::new(SystemClock::new().now());
        let watch = Watch {
            clock: &clock,
            deadline: Some(SECOND),
        };
        let mut seen = Vec::new();
        let r = machine
            .exec(
                &request(&["sh", "-c", "printf early; sleep 30"]),
                &watch,
                &mut |_, bytes| {
                    seen.extend_from_slice(bytes);
                    if seen == b"early" {
                        clock.advance(SECOND);
                    }
                },
            )
            .unwrap();
        assert_eq!(r.stopped, Some(Code::TIMEOUT), "{name}");
        assert_eq!(r.stdout, b"early", "{name}");
        assert_eq!(seen, b"early", "{name}");
    });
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
            let error = machine
                .read(file.to_str().unwrap())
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

/// The calls on files, on any machine, in the directory `dir`. The same
/// checks run against `local`, so the two cannot drift for them.
fn files(name: &str, machine: &dyn Machine, dir: &Path) {
    let clock = SystemClock::new();
    let w = watch(&clock, Some(30 * SECOND));
    let p = |n: &str| dir.join(n).to_str().unwrap().to_owned();
    let write = |path: &str, content: Option<&[u8]>| {
        machine.write(
            &WriteRequest {
                path: path.to_owned(),
                content: content.map(<[u8]>::to_vec),
                ..WriteRequest::default()
            },
            &w,
        )
    };

    // stat and a new file.
    assert_eq!(machine.stat(&p("a")).unwrap(), None, "{name}");
    assert!(write(&p("a"), Some(b"one\n")).unwrap().changed, "{name}");
    let info = machine.stat(&p("a")).unwrap().unwrap();
    assert_eq!(
        (info.kind, info.size, info.mode),
        (FileKind::File, 4, 0o644),
        "{name}"
    );
    assert_eq!(info.name, "a", "{name}");
    assert_eq!(
        machine
            .stat(&format!("{}/", dir.display()))
            .unwrap()
            .unwrap()
            .kind,
        FileKind::Directory,
        "{name}"
    );
    assert_eq!(
        machine.stat(&format!("{}/x", p("a"))).unwrap(),
        None,
        "{name}"
    );

    // The same content again changes nothing; other content does.
    assert!(!write(&p("a"), Some(b"one\n")).unwrap().changed, "{name}");
    let inode = fs::metadata(p("a")).unwrap().ino();
    assert!(write(&p("a"), Some(b"two\n")).unwrap().changed, "{name}");
    assert_ne!(
        fs::metadata(p("a")).unwrap().ino(),
        inode,
        "{name}: a new file"
    );
    assert_eq!(fs::read(p("a")).unwrap(), b"two\n", "{name}");
    assert!(leftovers(dir).is_empty(), "{name}: {:?}", leftovers(dir));

    // Only the mode, then only compare.
    let mode = |m: u32, compare: bool| {
        machine.write(
            &WriteRequest {
                path: p("a"),
                mode: Some(m),
                compare,
                ..WriteRequest::default()
            },
            &w,
        )
    };
    assert!(mode(0o600, true).unwrap().changed, "{name}");
    assert_eq!(
        fs::metadata(p("a")).unwrap().mode() & 0o7777,
        0o644,
        "{name}"
    );
    assert!(mode(0o600, false).unwrap().changed, "{name}");
    assert!(!mode(0o600, false).unwrap().changed, "{name}");
    assert_eq!(
        fs::metadata(p("a")).unwrap().mode() & 0o7777,
        0o600,
        "{name}"
    );

    // A link is followed and kept; a sensitive new file is private.
    symlink("a", dir.join("to-a")).unwrap();
    assert!(
        write(&p("to-a"), Some(b"three\n")).unwrap().changed,
        "{name}"
    );
    assert!(
        fs::symlink_metadata(p("to-a"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(p("a")).unwrap(), b"three\n", "{name}");
    let secret = machine
        .write(
            &WriteRequest {
                path: p("secret"),
                content: Some(b"s".to_vec()),
                sensitive: true,
                ..WriteRequest::default()
            },
            &w,
        )
        .unwrap();
    assert!(secret.changed);
    assert_eq!(
        fs::metadata(p("secret")).unwrap().mode() & 0o7777,
        0o600,
        "{name}"
    );

    // Failures before anything changes.
    fn code<T>(r: Result<T, Failure>) -> Code {
        match r {
            Ok(_) => panic!("expected a failure"),
            Err(f) => f.code,
        }
    }
    assert_eq!(
        code(write(&p("no/b"), Some(b"x"))),
        Code::FILE_NOT_FOUND,
        "{name}"
    );
    assert_eq!(
        code(write(&p("none"), None)),
        Code::FILE_NOT_FOUND,
        "{name}"
    );
    fs::create_dir(p("d")).unwrap();
    assert_eq!(
        code(write(&p("d"), Some(b"x"))),
        Code::WRONG_FILE_KIND,
        "{name}"
    );

    // validate gets the new file; a refusal leaves the target.
    let validate = |cmd: &[&str]| {
        machine.write(
            &WriteRequest {
                path: p("a"),
                content: Some(b"four\n".to_vec()),
                validate: Some(cmd.iter().map(|s| (*s).to_owned()).collect()),
                ..WriteRequest::default()
            },
            &w,
        )
    };
    let refused = validate(&["sh", "-c", "echo no >&2; exit 3", "x"]).unwrap_err();
    assert_eq!(refused.code, Code::VALIDATION_FAILED, "{name}");
    assert!(
        refused.message.contains('3') && refused.message.contains("no"),
        "{name}: {refused}"
    );
    assert_eq!(fs::read(p("a")).unwrap(), b"three\n", "{name}");
    assert!(leftovers(dir).is_empty(), "{name}: {:?}", leftovers(dir));
    assert!(validate(&["test", "-s"]).unwrap().changed, "{name}");
    assert_eq!(fs::read(p("a")).unwrap(), b"four\n", "{name}");

    // backup copies the old content when it changes.
    let backup = machine
        .write(
            &WriteRequest {
                path: p("a"),
                content: Some(b"five\n".to_vec()),
                backup: Some(p("a.bak")),
                ..WriteRequest::default()
            },
            &w,
        )
        .unwrap();
    assert!(backup.changed, "{name}");
    assert_eq!(fs::read(p("a.bak")).unwrap(), b"four\n", "{name}");
    assert_eq!(fs::read(p("a")).unwrap(), b"five\n", "{name}");

    // read and list.
    let mut text = String::new();
    machine
        .read(&p("a"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "five\n", "{name}");
    assert_eq!(code(machine.read(&p("none"))), Code::FILE_NOT_FOUND);
    assert_eq!(code(machine.read(&p("d"))), Code::WRONG_FILE_KIND);
    fs::write(p(".hidden"), "h").unwrap();
    let names: Vec<String> = machine
        .list(dir.to_str().unwrap())
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(
        names,
        [".hidden", "a", "a.bak", "d", "secret", "to-a"],
        "{name}"
    );
    let entries = machine.list(dir.to_str().unwrap()).unwrap();
    let link = entries.iter().find(|i| i.name == "to-a").unwrap();
    assert_eq!(link.kind, FileKind::Link, "{name}");
    assert_eq!(link.path, p("to-a"), "{name}");
    assert_eq!(code(machine.list(&p("a"))), Code::WRONG_FILE_KIND, "{name}");
    assert_eq!(
        code(machine.list(&p("none"))),
        Code::FILE_NOT_FOUND,
        "{name}"
    );

    // directory, with the directories on the way.
    let deep = p("x/y/z");
    let made = machine
        .directory(&DirectoryRequest {
            path: deep.clone(),
            mode: Some(0o750),
            ..DirectoryRequest::default()
        })
        .unwrap();
    assert!(made, "{name}");
    assert_eq!(fs::metadata(&deep).unwrap().mode() & 0o777, 0o750, "{name}");
    let again = DirectoryRequest {
        path: deep.clone(),
        mode: Some(0o750),
        ..DirectoryRequest::default()
    };
    assert!(!machine.directory(&again).unwrap(), "{name}");
    let on_file = DirectoryRequest {
        path: format!("{}/sub", p("a")),
        ..DirectoryRequest::default()
    };
    assert_eq!(
        code(machine.directory(&on_file)),
        Code::WRONG_FILE_KIND,
        "{name}"
    );

    // link.
    assert!(machine.link(&p("l"), "a").unwrap(), "{name}");
    assert!(!machine.link(&p("l"), "a").unwrap(), "{name}");
    assert!(machine.link(&p("l"), "d").unwrap(), "{name}");
    assert_eq!(fs::read_link(p("l")).unwrap(), Path::new("d"), "{name}");
    assert!(
        machine.link(&p("l"), "a").unwrap(),
        "{name}: the link to a directory"
    );
    assert_eq!(fs::read_link(p("l")).unwrap(), Path::new("a"), "{name}");
    assert_eq!(
        code(machine.link(&p("a"), "x")),
        Code::WRONG_FILE_KIND,
        "{name}"
    );
    assert_eq!(
        code(machine.link(&p("no/l"), "x")),
        Code::FILE_NOT_FOUND,
        "{name}"
    );

    // remove by kind.
    assert_eq!(
        code(machine.remove(&p("d"), Removal::File)),
        Code::WRONG_FILE_KIND
    );
    assert_eq!(
        code(machine.remove(&p("a"), Removal::Directory)),
        Code::WRONG_FILE_KIND
    );
    assert_eq!(
        code(machine.remove(&p("x"), Removal::Directory)),
        Code::FILE_ERROR
    );
    assert!(machine.remove(&p("l"), Removal::File).unwrap(), "{name}");
    assert!(fs::symlink_metadata(p("l")).is_err(), "{name}");
    assert!(
        machine.remove(&p("d"), Removal::Directory).unwrap(),
        "{name}"
    );
    assert!(
        !machine.remove(&p("d"), Removal::Directory).unwrap(),
        "{name}"
    );
    assert!(
        !machine.remove(&p("none"), Removal::File).unwrap(),
        "{name}"
    );
    assert!(leftovers(dir).is_empty(), "{name}: {:?}", leftovers(dir));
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

#[test]
fn the_calls_on_files_give_what_local_gives() {
    let dir = scratch("files-local");
    files("local", &Local, &dir);
    let _ = fs::remove_dir_all(&dir);
    for shell in shells("files") {
        let dir = scratch(&format!("files-{}", shell.name));
        // A shell with a mask that would make a new file readable to all.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        files(shell.name, &shell.machine(true), &dir);
        let _ = fs::remove_dir_all(&dir);
    }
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
        // Shows the entry that gets a mode, as it is before.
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
            assert_eq!(lines.len(), 2, "{row}: {log}");
            assert!(lines[1][0].starts_with("-rw-------"), "{row}: {log}");
            if !refused {
                assert_eq!(
                    lines[1][2..4],
                    [user.to_string(), group.to_string()],
                    "{row}"
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// `create` makes a file once and then gives its content, on `local` and
/// on every shell (operations.md, section 5.2).
#[test]
fn create_makes_a_file_once() {
    let check = |name: &str, machine: &dyn Machine, dir: &Path| {
        let p = |s: &str| dir.join(s).to_str().unwrap().to_owned();
        let request = |path: &str| CreateRequest {
            path: path.to_owned(),
            content: b"value\n".to_vec(),
            owner: None,
            group: None,
            mode: 0o640,
        };
        let made = machine.create(&request(&p("new"))).unwrap();
        assert!(
            matches!(&made, Created::New { content, .. } if content == b"value\n"),
            "{name}: {made:?}"
        );
        assert_eq!(fs::read(p("new")).unwrap(), b"value\n", "{name}");
        let mode = fs::metadata(p("new")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o640, "{name}");
        let mut again = request(&p("new"));
        again.content = b"other\n".to_vec();
        assert_eq!(
            machine.create(&again).unwrap(),
            Created::Exists(b"value\n".to_vec()),
            "{name}"
        );
        fs::create_dir(p("dir")).unwrap();
        let code = |r: Result<Created, Failure>| r.unwrap_err().code;
        assert_eq!(
            code(machine.create(&request(&p("dir")))),
            Code::WRONG_FILE_KIND,
            "{name}"
        );
        assert_eq!(
            code(machine.create(&request(&p("none/new")))),
            Code::FILE_NOT_FOUND,
            "{name}"
        );
        assert!(leftovers(dir).is_empty(), "{name}: {:?}", leftovers(dir));
    };
    let dir = scratch("create-local");
    check("local", &Local, &dir);
    let _ = fs::remove_dir_all(&dir);
    for shell in shells("create") {
        let dir = scratch(&format!("create-{}", shell.name));
        check(shell.name, &shell.machine(false), &dir);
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

/// A reader that gives odd pieces and has to wait between them. After its
/// bytes it fails with `failure`, or waits for ever with `stalls`.
struct Slow {
    bytes: io::Cursor<Vec<u8>>,
    failure: Option<Failure>,
    stalls: bool,
    waits: bool,
}

impl Slow {
    fn new(bytes: Vec<u8>) -> Slow {
        Slow {
            bytes: io::Cursor::new(bytes),
            failure: None,
            stalls: false,
            waits: false,
        }
    }

    fn failing(bytes: &[u8], code: Code) -> Slow {
        Slow {
            failure: Some(Failure::new(code, Progress::Completed, "the source broke")),
            ..Slow::new(bytes.to_vec())
        }
    }

    fn stalling(bytes: &[u8]) -> Slow {
        Slow {
            stalls: true,
            ..Slow::new(bytes.to_vec())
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
        let n = self.bytes.read(&mut buf[..max])?;
        if n == 0 {
            if let Some(failure) = &self.failure {
                return Err(failure.clone().into());
            }
            if self.stalls {
                std::thread::sleep(Duration::from_millis(1));
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        Ok(n)
    }
}

fn reader(slow: Slow) -> Source<'static> {
    Source::Reader(Box::new(slow))
}

fn write_from(
    machine: &dyn Machine,
    path: &Path,
    source: Source<'_>,
    seconds: Option<i64>,
) -> Result<bool, Failure> {
    let clock = SystemClock::new();
    let request = WriteRequest {
        path: path.to_str().unwrap().to_owned(),
        ..WriteRequest::default()
    };
    machine
        .write_from(
            &request,
            source,
            &watch(&clock, seconds.map(|s| s * SECOND)),
        )
        .map(|written| written.changed)
}

/// Reads a reader of `open` to its end, asking again while it has to wait.
fn drain(mut from: Box<dyn Read + Send>) -> io::Result<Vec<u8>> {
    let mut all = Vec::new();
    let mut buf = [0; 40_000];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return Ok(all),
            Ok(n) => all.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
}

/// The content of a file from a source: it arrives whole, the same content
/// keeps the file, a content of the same size does not, and nothing else
/// stays in the directory.
fn copies(name: &str, machine: &dyn Machine, dir: &Path) {
    let (to, from) = (dir.join("to"), dir.join("a source"));
    let bytes = content(300_000);
    let mut other = bytes.clone();
    other[299_999] ^= 1;
    fs::write(&from, &bytes).unwrap();
    let file = || Source::File(from.to_str().unwrap().to_owned());

    assert!(write_from(machine, &to, reader(Slow::new(bytes.clone())), None).unwrap());
    assert!(fs::read(&to).unwrap() == bytes, "{name}: the copy differs");
    fs::set_permissions(&to, fs::Permissions::from_mode(0o640)).unwrap();
    let inode = fs::metadata(&to).unwrap().ino();
    for source in [reader(Slow::new(bytes.clone())), file()] {
        assert!(
            !write_from(machine, &to, source, None).unwrap(),
            "{name}: the same content"
        );
        assert_eq!(fs::metadata(&to).unwrap().ino(), inode, "{name}");
    }
    assert!(write_from(machine, &to, reader(Slow::new(other.clone())), None).unwrap());
    assert!(fs::read(&to).unwrap() == other, "{name}: one other byte");
    assert_eq!(fs::metadata(&to).unwrap().mode() & 0o7777, 0o640, "{name}");
    assert!(write_from(machine, &to, file(), None).unwrap());
    assert!(fs::read(&to).unwrap() == bytes, "{name}: from a file");
    assert!(write_from(machine, &to, reader(Slow::new(Vec::new())), None).unwrap());
    assert_eq!(fs::read(&to).unwrap(), b"", "{name}: an empty source");

    let (size, opened) = machine.open(from.to_str().unwrap()).unwrap();
    assert_eq!(size, 300_000, "{name}");
    assert!(drain(opened).unwrap() == bytes, "{name}: open");
    let failure = machine.open(dir.join("none").to_str().unwrap()).err();
    assert_eq!(failure.unwrap().code, Code::FILE_NOT_FOUND, "{name}");
    assert_eq!(leftovers(dir), Vec::<String>::new(), "{name}");
}

/// A source that fails or stops, and one that cannot be read, leave the
/// target and no new file.
fn broken_copies(name: &str, machine: &dyn Machine, dir: &Path) {
    let to = dir.join("to");
    fs::write(&to, "old").unwrap();
    let half = content(100_000);
    let missing = dir.join("none").to_str().unwrap().to_owned();
    let rows = [
        (
            reader(Slow::failing(&half, Code::FILE_ERROR)),
            None,
            Code::FILE_ERROR,
        ),
        (
            reader(Slow::failing(b"", Code::CONNECTION_LOST)),
            None,
            Code::CONNECTION_LOST,
        ),
        (reader(Slow::stalling(&half)), Some(1), Code::TIMEOUT),
        (Source::File(missing), None, Code::FILE_NOT_FOUND),
        (
            Source::File(dir.to_str().unwrap().to_owned()),
            None,
            Code::WRONG_FILE_KIND,
        ),
    ];
    for (source, seconds, code) in rows {
        let failure = write_from(machine, &to, source, seconds).unwrap_err();
        assert_eq!(
            (failure.code, failure.progress, failure.changed),
            (code, Progress::Completed, false),
            "{name}: {failure}"
        );
        assert_eq!(fs::read_to_string(&to).unwrap(), "old", "{name}: {code}");
        assert_eq!(leftovers(dir), Vec::<String>::new(), "{name}: {code}");
    }
}

#[test]
fn a_file_gets_its_content_from_a_source() {
    each("sources", |name, machine| {
        for check in [copies, broken_copies] {
            let dir = scratch("sources-dir");
            check(name, machine, &dir);
            let _ = fs::remove_dir_all(&dir);
        }
    });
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
        copies(shell.name, &machine, &dir);
        let _ = fs::remove_dir_all(&dir);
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
        let failure = write_from(&machine, &to, source, None).unwrap_err();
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

fn exec_from(
    machine: &dyn Machine,
    script: &str,
    source: Source<'static>,
    seconds: Option<i64>,
) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    machine.exec_from(
        &request(&["sh", "-c", script]),
        source,
        &watch(&clock, seconds.map(|s| s * SECOND)),
        &mut |_, _| {},
    )
}

#[test]
fn a_program_gets_its_input_from_a_source() {
    let dir = scratch("inputs-dir");
    let from = dir.join("a source");
    let bytes = content(300_000);
    fs::write(&from, &bytes).unwrap();
    let path = |p: &Path| Source::File(p.to_str().unwrap().to_owned());
    each("inputs", |name, machine| {
        for source in [reader(Slow::new(bytes.clone())), path(&from)] {
            let r = exec_from(machine, "cat", source, None).unwrap();
            assert_eq!(r.exit, Exit::Code(0), "{name}");
            assert!(r.stdout == bytes, "{name}: the input differs");
        }
        // A program that ends early does not wait for the rest.
        let r = exec_from(machine, "exit 3", reader(Slow::stalling(b"a")), None).unwrap();
        assert_eq!(r.exit, Exit::Code(3), "{name}");
        // Without a source that can be read, no program starts.
        let ran = dir.join("ran");
        let script = format!(": > '{}'", ran.display());
        for (source, code) in [
            (path(&dir.join("none")), Code::FILE_NOT_FOUND),
            (path(&dir), Code::WRONG_FILE_KIND),
        ] {
            let failure = exec_from(machine, &script, source, None).unwrap_err();
            assert_eq!(
                (failure.code, failure.progress),
                (code, Progress::NotStarted),
                "{name}: {failure}"
            );
            assert!(!ran.exists(), "{name}: the program ran");
        }
    });
    let _ = fs::remove_dir_all(&dir);
}

/// A program whose source fails or stops is ended before its input is
/// closed, also if it ignores `TERM`: it never takes a part for the whole.
#[test]
fn a_program_never_sees_the_end_of_a_part() {
    let dir = scratch("part-dir");
    let check = |name: &str, machine: &dyn Machine, trap: &str| {
        let whole = dir.join("whole");
        let script = format!("{trap}cat > /dev/null; : > '{}'", whole.display());
        let source = reader(Slow::failing(&content(100_000), Code::FILE_ERROR));
        let failure = exec_from(machine, &script, source, None).unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (Code::FILE_ERROR, Progress::Unknown),
            "{name}: {failure}"
        );
        let r = exec_from(machine, &script, reader(Slow::stalling(b"half")), Some(1)).unwrap();
        assert_eq!(r.stopped, Some(Code::TIMEOUT), "{name}");
        std::thread::sleep(Duration::from_millis(500));
        assert!(!whole.exists(), "{name}: the program saw an end");
    };
    for shell in shells("part") {
        check(shell.name, &shell.machine(true), "");
    }
    // The signal KILL comes after five seconds, so one shell is enough.
    if let Some(shell) = shells("part-stubborn").first() {
        check("stubborn", &shell.machine(true), "trap '' TERM; ");
    }
    let _ = fs::remove_dir_all(&dir);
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
        let name = machine.read_kernel(&watch(&clock, Some(10 * SECOND)));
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
                .read_kernel(&watch(&clock, Some(10 * SECOND)))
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
            .boot_id(&watch(&clock, Some(10 * SECOND)))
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
            match (machine.boot_id(&watch(&clock, Some(10 * SECOND))), want) {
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
        // The shutdown ends the shell of the call too.
        (
            "kill -KILL 0",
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
            let failure = machine.reboot(&watch(&clock, Some(10 * SECOND))).err();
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
        "test", "trap", "true", "umask", "unset", "wait", "done", "}", ":", "esac;", ";;",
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

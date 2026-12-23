//! The machine `posix` through a local transport, with each of the shells
//! that design/runtime.md, section 4.3, names: dash, bash and the shell of
//! BusyBox. Each test runs once for each shell that the machine has, and in
//! two arrangements: the transport starts the shell as the leader of a
//! process group, as a server of SSH does, or it does not, as `sudo` does.
//!
//! With `RCL_TEST_SHELLS=all`, as in CI on Linux, a missing shell or a
//! missing `setsid` fails the tests instead of skipping them.

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{COMMAND, Channel, Input, Posix, SCRIPTS, Stop, Transport};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{
    CreateRequest, Created, DirectoryRequest, ExecRequest, ExecResult, Exit, Failure, FileKind,
    Machine, Progress, Removal, WriteRequest,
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

#[test]
fn a_deadline_before_the_process_ends_keeps_what_it_wrote() {
    each("partial", |name, machine| {
        let clock = SystemClock::new();
        let mut seen = Vec::new();
        let r = machine
            .exec(
                &request(&["sh", "-c", "printf early; sleep 30"]),
                &watch(&clock, Some(SECOND / 2)),
                &mut |_, bytes| seen.extend_from_slice(bytes),
            )
            .unwrap();
        assert_eq!(r.stopped, Some(Code::TIMEOUT), "{name}");
        assert_eq!(r.stdout, b"early", "{name}");
        assert_eq!(seen, b"early", "{name}");
    });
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

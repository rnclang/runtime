//! The machine `sudo` (sessions.md, section 4.3; design/runtime.md,
//! section 4.5).
//!
//! The first tests run on every host, with a stand-in for `sudo`: a shell
//! script that takes `-n`, `-S`, `-p` and `-u` as `sudo` does, asks for the
//! password three times, and records each line that it reads as a password.
//!
//! The tests named `real_` need a real `sudo` and the users that
//! `tests/sudo/setup.sh` makes. They run when `RCL_TEST_SUDO_PASSWORD` holds
//! the password of the user that runs them, as in the containers of CI. One
//! of them runs sessions of the type `sudo` through the engine.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Binding, Env, Expr, Invocation, Policy, Program, Scenario, Sequence, SessionAddr, SessionKind,
    SessionRow, Settings, Step, run,
};
use rcl_rt::event::{Event, Position, RunStatus, Sink};
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{self, Channel, Input, Posix, Stop, Transport};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{ExecRequest, Exit, Failure, Machine, Progress, WriteRequest};
use rcl_rt::op::EXEC;
use rcl_rt::session::Direct;
use rcl_rt::session::sudo::SUDO;
use rcl_rt::value::Value;
use rcl_rt::{Code, Pos};

const SECOND: i64 = 1_000_000_000;

/// Longer than any call of these tests takes on a slow machine, and shorter
/// than what they wait for without an end: only a hang reaches it.
const HANG: Duration = Duration::from_secs(60);

/// A deadline that passes only after [`HANG`].
const LONG: i64 = 180 * SECOND;

const FAKE: &str = r#"#!/bin/sh
# A stand-in for sudo -k -n and sudo -k -S -p '' -u USER -- COMMAND.
log=$RCL_FAKE_LOG
ask=0
while [ $# -gt 0 ]; do
    case $1 in
    -k | -n) shift ;;
    -S) ask=1; shift ;;
    -p) shift 2 ;;
    -u) printf 'user %s\n' "$2" >>"$log"; shift 2 ;;
    --) shift; break ;;
    *) echo "sudo: unknown option $1" >&2; exit 1 ;;
    esac
done
if [ -z "$RCL_FAKE_PASSWORD" ]; then
    : # No password is needed, as with NOPASSWD.
elif [ "$ask" = 1 ]; then
    tries=0
    while :; do
        if ! IFS= read -r line; then
            echo "sudo: no password was provided" >&2
            exit 1
        fi
        printf 'try %s\n' "$line" >>"$log"
        [ "$line" = "$RCL_FAKE_PASSWORD" ] && break
        tries=$((tries + 1))
        if [ "$tries" -ge 3 ]; then
            echo "sudo: 3 incorrect password attempts" >&2
            exit 1
        fi
        echo "Sorry, try again." >&2
    done
else
    echo "sudo: a password is required" >&2
    exit 1
fi
exec "$@"
"#;

/// A directory with the stand-in as `sudo`, and the log of what it read.
struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(test: &str) -> Fake {
        let dir = std::env::temp_dir().join(format!("rcl-sudo-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Another program writes the file that the test runs. A process that
        // another test forks at the same time inherits the files that this
        // program has open, and Linux does not run a file while a process
        // has it open for writing (ETXTBSY).
        let text = dir.join("sudo.sh");
        fs::write(&text, FAKE).unwrap();
        let made = Command::new("install")
            .args(["-m", "755"])
            .args([&text, &dir.join("sudo")])
            .status()
            .unwrap();
        assert!(made.success(), "install: {made}");
        Fake { dir }
    }

    /// A local transport whose `sudo` is the stand-in, which wants
    /// `password`.
    fn transport(&self, password: &str) -> Spawn {
        let path = format!(
            "{}:{}",
            self.dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Spawn::new()
            .env("PATH", &path)
            .env("RCL_FAKE_LOG", self.log_path().to_str().unwrap())
            .env("RCL_FAKE_PASSWORD", password)
    }

    fn log_path(&self) -> PathBuf {
        self.dir.join("log")
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.log_path())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn watch(clock: &SystemClock, nanos: i64) -> Watch<'_> {
    Watch {
        clock,
        deadline: Some(clock.elapsed() + nanos),
    }
}

fn exec(machine: &dyn Machine, cmd: &[&str], env: &[(&str, &str)], stdin: &[u8]) -> Vec<u8> {
    let clock = SystemClock::new();
    let request = ExecRequest {
        cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
        env: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        stdin: stdin.to_vec(),
        ..ExecRequest::default()
    };
    let r = machine
        .exec(&request, &watch(&clock, LONG), &mut |_, _| {})
        .unwrap();
    assert_eq!(
        r.exit,
        Exit::Code(0),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&r.stderr)
    );
    r.stdout
}

/// The limit is longer than [`HANG`], so a test sees a wait that only the
/// limit ends.
fn sudo(via: impl Transport + 'static, user: &str, password: Option<&str>) -> Sudo {
    limited(via, user, password, 3 * HANG)
}

fn limited(
    via: impl Transport + 'static,
    user: &str,
    password: Option<&str>,
    limit: Duration,
) -> Sudo {
    Sudo::new(Arc::new(via), user, password.map(str::as_bytes), limit).unwrap()
}

fn tested(transport: &Sudo) -> Result<(), Failure> {
    let clock = SystemClock::new();
    transport.test(&watch(&clock, LONG))
}

#[test]
fn the_test_accepts_and_refuses() {
    type Row = (&'static str, Option<&'static str>, Option<&'static str>);
    let rows: [Row; 5] = [
        ("no password needed", None, None),
        ("the password", Some("pw 1"), Some("pw 1")),
        ("a password that is not needed", None, Some("unused")),
        ("a wrong password", Some("pw 1"), Some("wrong")),
        ("no password", Some("pw 1"), None),
    ];
    for (name, wanted, given) in rows {
        let fake = Fake::new("test");
        let transport = sudo(fake.transport(wanted.unwrap_or("")), "root", given);
        let start = Instant::now();
        let result = tested(&transport);
        assert!(start.elapsed() < HANG, "{name}: the test hung");
        if wanted.is_some() && wanted != given {
            let failure = result.unwrap_err();
            assert_eq!(failure.code, Code::ELEVATION_FAILED, "{name}: {failure}");
            assert_eq!(failure.progress, Progress::NotStarted, "{name}");
            assert!(failure.message.contains("sudo: "), "{name}: {failure}");
        } else {
            result.unwrap();
        }
        assert!(fake.log().contains(&"user root".to_owned()), "{name}");
    }
}

/// A transport whose machine does not answer: a start waits until `stop`
/// gives a code, or until it is clear that it does not. With `starts`, the
/// command starts and says nothing.
struct Quiet {
    starts: bool,
}

/// The channel of a command that says nothing.
struct Mute;

impl Channel for Mute {
    fn next(&mut self, wait: Option<Duration>) -> Option<posix::Event> {
        std::thread::sleep(wait.unwrap_or(HANG));
        None
    }
}

impl Transport for Quiet {
    fn start(&self, _: &[String], _: Input, stop: &Stop<'_>) -> Result<Box<dyn Channel>, Failure> {
        if self.starts {
            return Ok(Box::new(Mute));
        }
        let until = Instant::now() + HANG;
        while Instant::now() < until {
            if let Some(code) = stop() {
                return Err(Failure::new(code, Progress::NotStarted, "stopped"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(Failure::new(
            Code::OPERATION_FAILED,
            Progress::NotStarted,
            "the start was not stopped",
        ))
    }
}

/// Only a `sudo` that ran can have failed. The connection below is lost if
/// the machine did not start it (sessions.md, section 6.3).
#[test]
fn the_test_of_a_machine_that_does_not_answer_ends() {
    let (short, long) = (Duration::from_millis(200), 3 * HANG);
    // Whether the command starts, the limit of the test, the deadline, and
    // whether the run is canceled. A start that is not stopped fails with
    // another code. The engine gives a deadline its own code.
    let rows = [
        (false, short, None, false, Code::CONNECTION_LOST),
        (true, short, None, false, Code::ELEVATION_FAILED),
        (false, long, Some(SECOND / 5), false, Code::ELEVATION_FAILED),
        (false, long, None, true, Code::CANCELED),
        (true, long, None, true, Code::CANCELED),
    ];
    for (starts, limit, deadline, cancel, code) in rows {
        let transport = Sudo::new(Arc::new(Quiet { starts }), "root", None, limit).unwrap();
        let clock = SystemClock::new();
        if cancel {
            clock.canceler().request();
        }
        let failure = transport
            .test(&Watch {
                clock: &clock,
                deadline: deadline.map(|n| clock.elapsed() + n),
            })
            .unwrap_err();
        assert_eq!(failure.code, code, "{failure}");
        assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
    }
}

#[test]
fn calls_run_through_sudo_with_and_without_a_password() {
    for password in [None, Some("pw 2")] {
        let fake = Fake::new("calls");
        let transport = sudo(fake.transport(password.unwrap_or("")), "app", password);
        tested(&transport).unwrap();
        let machine = Posix::new("sudo", Arc::new(transport));
        let out = exec(
            &machine,
            &["sh", "-c", "printf '%s|' \"$A\"; cat"],
            &[("A", "secret value")],
            b"line one\nline two\n",
        );
        assert_eq!(out, b"secret value|line one\nline two\n", "{password:?}");
        let file = fake.dir.join("file");
        let clock = SystemClock::new();
        let written = machine
            .write(
                &WriteRequest {
                    path: file.to_str().unwrap().to_owned(),
                    content: Some(b"content\n".to_vec()),
                    ..WriteRequest::default()
                },
                &watch(&clock, LONG),
            )
            .unwrap();
        assert!(written.changed);
        assert_eq!(fs::read(&file).unwrap(), b"content\n");
        let mut text = String::new();
        machine
            .read(file.to_str().unwrap(), &watch(&clock, LONG))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "content\n");
        // Each call gave the password once, and it was the only try.
        for line in fake.log() {
            if let Some(tried) = line.strip_prefix("try ") {
                assert_eq!(Some(tried), password, "{line}");
            }
        }
    }
}

/// A transport whose login prints a line on each output before the command
/// runs, as a `.bashrc` can.
struct Greeting(Spawn);

impl Transport for Greeting {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let login = "echo Welcome; echo mind the disk >&2; exec \"$@\"";
        let mut line: Vec<String> = ["sh", "-c", login, "sh"].map(str::to_owned).to_vec();
        line.extend_from_slice(command);
        self.0.start(&line, input, stop)
    }
}

#[test]
fn a_refused_password_never_reads_the_script() {
    for greets in [false, true] {
        // The password changed after the test: every call is refused.
        let fake = Fake::new("refused");
        let spawn = fake.transport("new");
        let limit = Duration::from_secs(2);
        let transport = if greets {
            limited(Greeting(spawn), "root", Some("old"), limit)
        } else {
            limited(spawn, "root", Some("old"), limit)
        };
        let machine = Posix::new("sudo", Arc::new(transport));
        let clock = SystemClock::new();
        let start = Instant::now();
        let request = ExecRequest {
            cmd: vec!["true".into()],
            env: vec![("TOKEN".into(), "s3cr3t".into())],
            stdin: b"s3cr3t input".to_vec(),
            ..ExecRequest::default()
        };
        let failure = machine
            .exec(&request, &watch(&clock, LONG), &mut |_, _| {})
            .unwrap_err();
        assert!(start.elapsed() < HANG, "the wait has its limit");
        assert_eq!(failure.code, Code::ELEVATION_FAILED, "{failure}");
        let tries: Vec<String> = fake
            .log()
            .into_iter()
            .filter_map(|l| l.strip_prefix("try ").map(str::to_owned))
            .collect();
        assert_eq!(tries.len(), 2, "{greets}: {tries:?}");
        assert_eq!(tries[0], "old");
        assert!(tries[1].starts_with("rclmark-"), "only the mark: {tries:?}");
    }
}

/// The greeting does not get into the output of a call that `sudo` accepts.
#[test]
fn a_greeting_of_the_login_is_not_the_report_of_the_shell() {
    let fake = Fake::new("greeting");
    let transport = sudo(Greeting(fake.transport("pw")), "root", Some("pw"));
    tested(&transport).unwrap();
    let machine = Posix::new("sudo", Arc::new(transport));
    let out = exec(&machine, &["cat"], &[], b"line one\nline two\n");
    assert_eq!(out, b"line one\nline two\n");
}

#[test]
fn sudo_over_sudo_gives_each_password_to_its_own_sudo() {
    // Both stand-ins want the same password, which the variable of the
    // stand-in holds; each reads its own line.
    let fake = Fake::new("nested");
    let below = sudo(fake.transport("outer"), "first", Some("outer"));
    let above = Sudo::new(Arc::new(below), "second", Some(b"outer"), 3 * HANG).unwrap();
    tested(&above).unwrap();
    let machine = Posix::new("sudo", Arc::new(above));
    let out = exec(&machine, &["cat"], &[], b"data");
    assert_eq!(out, b"data");
    let log = fake.log();
    assert!(log.contains(&"user first".to_owned()), "{log:?}");
    assert!(log.contains(&"user second".to_owned()), "{log:?}");
    assert!(
        log.iter()
            .all(|l| !l.starts_with("try ") || l == "try outer"),
        "{log:?}"
    );
}

/// A transport that records the command lines that it starts.
struct Recording {
    inner: Spawn,
    lines: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Transport for Recording {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        self.lines.lock().unwrap().push(command.to_vec());
        self.inner.start(command, input, stop)
    }
}

#[test]
fn the_password_is_never_on_a_command_line() {
    let fake = Fake::new("line");
    let lines = Arc::new(Mutex::new(Vec::new()));
    let recording = Recording {
        inner: fake.transport("p4ssw0rd"),
        lines: Arc::clone(&lines),
    };
    let transport = sudo(recording, "app", Some("p4ssw0rd"));
    tested(&transport).unwrap();
    let machine = Posix::new("sudo", Arc::new(transport));
    exec(&machine, &["true"], &[], b"");
    let lines = lines.lock().unwrap();
    assert!(lines.len() >= 2);
    for line in lines.iter() {
        assert_eq!(&line[..7], ["sudo", "-k", "-S", "-p", "", "-u", "app"]);
        assert!(line.iter().all(|w| !w.contains("p4ssw0rd")), "{line:?}");
    }
}

#[test]
fn a_password_that_cannot_be_a_line_is_refused() {
    for password in [&b"a\nb"[..], b"a\rb", b"rclmark-x"] {
        let fake = Fake::new("line-break");
        let failure = Sudo::new(
            Arc::new(fake.transport("")),
            "root",
            Some(password),
            Duration::from_secs(2),
        )
        .map(drop)
        .unwrap_err();
        assert_eq!(failure.code, Code::ELEVATION_FAILED);
    }
}

#[test]
fn a_missing_sudo_fails_the_test() {
    let transport = sudo(Spawn::new().env("PATH", "/no/such/directory"), "root", None);
    let failure = tested(&transport).unwrap_err();
    assert_eq!(failure.code, Code::ELEVATION_FAILED, "{failure}");
}

#[test]
fn a_call_through_sudo_ends_at_its_deadline() {
    let fake = Fake::new("deadline");
    let transport = sudo(fake.transport("pw"), "root", Some("pw"));
    let machine = Posix::new("sudo", Arc::new(transport));
    let clock = ManualClock::new(SystemClock::new().now());
    let limits = Watch {
        clock: &clock,
        deadline: Some(1),
    };
    let request = ExecRequest {
        cmd: ["sh", "-c", "sleep 300 & echo $$ $!; wait"]
            .map(str::to_owned)
            .to_vec(),
        ..ExecRequest::default()
    };
    // The deadline passes when both processes run.
    let r = machine
        .exec(&request, &limits, &mut |_, _| clock.advance(1))
        .unwrap();
    assert_eq!(r.stopped, Some(Code::TIMEOUT));
    let pids = String::from_utf8(r.stdout).unwrap();
    let pids: Vec<i32> = pids
        .split_whitespace()
        .map(|w| w.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2, "{pids:?}");
    gone(&pids, r.alone);
}

/// Waits until the processes ended: both, or the first alone without a
/// process group.
fn gone(pids: &[i32], alone: bool) {
    let pids = if alone { &pids[..1] } else { pids };
    let until = Instant::now() + HANG;
    while pids.iter().any(|p| alive(*p)) {
        assert!(Instant::now() < until, "a process is left: {pids:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with the signal 0 sends nothing and touches no memory.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    !stat
        .rsplit(')')
        .next()
        .unwrap_or_default()
        .trim_start()
        .starts_with('Z')
}

/// The password of the user that runs the tests with a real `sudo`.
fn real() -> Option<String> {
    std::env::var("RCL_TEST_SUDO_PASSWORD").ok()
}

fn real_sudo(user: &str, password: Option<&str>) -> Sudo {
    sudo(Spawn::new(), user, password)
}

#[test]
fn real_without_and_with_a_password() {
    let Some(password) = real() else {
        eprintln!("skipped: RCL_TEST_SUDO_PASSWORD is not set");
        return;
    };
    for (user, given) in [("rcl-free", None), ("rcl-asks", Some(password.as_str()))] {
        let transport = real_sudo(user, given);
        tested(&transport).unwrap();
        let machine = Posix::new("sudo", Arc::new(transport));
        let out = exec(&machine, &["id", "-un"], &[], b"");
        assert_eq!(String::from_utf8_lossy(&out).trim(), user);
        let out = exec(&machine, &["cat"], &[], b"input\n");
        assert_eq!(out, b"input\n", "{user}");
        let dir = format!("/tmp/rcl-sudo-{user}-{}", std::process::id());
        let clock = SystemClock::new();
        machine
            .write(
                &WriteRequest {
                    path: dir.clone(),
                    content: Some(b"x".to_vec()),
                    ..WriteRequest::default()
                },
                &watch(&clock, LONG),
            )
            .unwrap();
        let owner = exec(&machine, &["stat", "-c", "%U", &dir], &[], b"");
        assert_eq!(String::from_utf8_lossy(&owner).trim(), user);
        exec(&machine, &["rm", "-f", &dir], &[], b"");
    }
}

#[test]
fn real_refusals() {
    let Some(password) = real() else {
        eprintln!("skipped: RCL_TEST_SUDO_PASSWORD is not set");
        return;
    };
    let wrong = format!("{password}-wrong");
    let rows = [
        ("a wrong password", real_sudo("rcl-asks", Some(&wrong))),
        (
            "no password where one is needed",
            real_sudo("rcl-asks", None),
        ),
        (
            "a user that may not be used",
            real_sudo("rcl-none", Some(&password)),
        ),
        // rcl-free may not use sudo at all.
        (
            "a user that may not use sudo",
            sudo(real_sudo("rcl-free", None), "root", None),
        ),
    ];
    for (name, transport) in rows {
        let start = Instant::now();
        let failure = tested(&transport).unwrap_err();
        assert_eq!(failure.code, Code::ELEVATION_FAILED, "{name}: {failure}");
        assert!(start.elapsed() < HANG, "{name}: the test hung");
    }
}

#[test]
fn real_sudo_over_sudo() {
    let Some(password) = real() else {
        eprintln!("skipped: RCL_TEST_SUDO_PASSWORD is not set");
        return;
    };
    // rcl-asks may run commands as rcl-free without a password.
    let below = real_sudo("rcl-asks", Some(&password));
    let above = sudo(below, "rcl-free", None);
    tested(&above).unwrap();
    let machine = Posix::new("sudo", Arc::new(above));
    let out = exec(&machine, &["id", "-un"], &[], b"");
    assert_eq!(String::from_utf8_lossy(&out).trim(), "rcl-free");
}

/// The finished steps of a run: the machine and the standard output or the
/// error code of each.
#[derive(Default)]
struct Finished(Vec<String>);

impl Sink for Finished {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Finished { step, result, .. } => {
                let field = |name| result.as_record().and_then(|r| r.field(name));
                let error = field("error")
                    .and_then(|e| e.as_record())
                    .and_then(|e| e.field("code"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let stdout = field("stdout")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                format!(
                    "{} {}",
                    step.machine.unwrap_or("-"),
                    error.unwrap_or(stdout)
                )
            }
            Event::Opening {
                session, machine, ..
            } => format!("opening {session} {machine}"),
            Event::Closed {
                session, machine, ..
            } => format!("closed {session} {machine}"),
            _ => return,
        };
        self.0.push(line);
    }
}

/// Sessions of the type `sudo` in the engine, with the provider of a
/// program: one without a password through the machine of the program, one
/// with a password, one through another, and one that may not be used,
/// which is never tried again (design/runtime.md, section 13.18).
#[test]
fn real_sessions_in_the_engine() {
    let Some(password) = real() else {
        eprintln!("skipped: RCL_TEST_SUDO_PASSWORD is not set");
        return;
    };
    let at = |line: u32| Pos(line - 1);
    let text = |line: u32, s: &str| {
        let v = Value::str(s);
        Expr::new(at(line), move |_, _| Ok(v.clone()))
    };
    let settings = |row: usize, line: u32, user: &str, password: Option<&str>| {
        let mut args = vec![(1, text(line, user))];
        if let Some(p) = password {
            args.push((2, text(line, p)));
        }
        Step::Session(Binding {
            row,
            pos: at(line),
            args,
        })
    };
    let who = |line: u32, row: usize| {
        let cmd = Value::list(vec![Value::str("id"), Value::str("-un")]);
        Step::Invoke(
            Invocation::new(&EXEC, at(line))
                .arg("cmd", Expr::new(at(line), move |_, _| Ok(cmd.clone())))
                .unwrap()
                .target(SessionAddr::Row {
                    outward: 0,
                    index: row,
                })
                .policy(
                    Policy::Attempts,
                    Expr::new(at(line), |_, _| Ok(Value::int(3))),
                )
                .policy(
                    Policy::AllowFail,
                    Expr::new(at(line), |_, _| Ok(Value::TRUE)),
                ),
        )
    };
    let row = |name: &str| SessionRow::new(SessionKind::Managed, name, Some(&SUDO));
    let mut seq = Sequence::new(
        0,
        vec![
            settings(0, 1, "rcl-free", None),
            settings(1, 2, "rcl-asks", Some(&password)),
            settings(2, 3, "rcl-free", None),
            settings(3, 4, "rcl-none", Some(&password)),
            who(5, 0),
            who(6, 1),
            who(7, 2),
            who(8, 3),
        ],
    );
    seq.sessions = vec![
        row("free"),
        row("asks"),
        row("hop").via(SessionAddr::Row {
            outward: 0,
            index: 1,
        }),
        row("none"),
    ];
    let program = Program {
        positions: (1..=10).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq,
        },
    };
    let clock = SystemClock::new();
    let mut sink = Finished::default();
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &Local::new(),
        provider: &Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(&program, &mut env, vec![]);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        sink.0,
        [
            "opening free rcl-free@local",
            "rcl-free@local rcl-free",
            "opening asks rcl-asks@local",
            "rcl-asks@local rcl-asks",
            "opening hop rcl-free@rcl-asks@local",
            "rcl-free@rcl-asks@local rcl-free",
            "opening none rcl-none@local",
            "- RCL5305",
            "closed hop rcl-free@rcl-asks@local",
            "closed asks rcl-asks@local",
            "closed free rcl-free@local",
        ]
    );
}

//! The session type `ssh` (sessions.md, sections 4.2 and 6;
//! design/runtime.md, section 4.4).
//!
//! The first tests need no server: a name that does not resolve, a port
//! that refuses, a machine that does not answer, and settings that cannot
//! work. The tests named `real_` need the two OpenSSH servers that
//! `tests/ssh/start.sh` starts, with the keys of `tests/ssh/keys.sh`. They
//! run when `RCL_TEST_SSH_PORT` is set, with `RCL_TEST_SSH_KEYS` and
//! `RCL_TEST_SSH_PASSWORD`, as in the job `ssh` of CI.
//!
//! A test that cuts a connection or holds it back goes through a TCP
//! forwarder of its own, so it needs nothing from Docker.
//!
//! The engine makes the tries of an opening (design/runtime.md, section
//! 13.18). The tests of the tries and the tests of sessions over ssh run a
//! program with a session row of the type `ssh`.

mod common;
#[cfg_attr(target_os = "linux", path = "ports/linux.rs")]
mod ports;

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{at, lit, program, strs};
use ports::closed_port;
use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Binding, Env, Invocation, Policy, Program, RunResult, Sequence, SessionAddr, SessionKind,
    SessionRow, Settings as RunSettings, Step,
};
use rcl_rt::event::{Event, RunStatus, Sink};
use rcl_rt::host::posix::{Posix, Transport};
use rcl_rt::host::ssh::{Connection, Driver, Settings, Verify, known};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{
    ExecRequest, ExecResult, Exit, Failure, Fate, Keep, Machine, Network, Progress, Removal, Route,
    Source,
};
use rcl_rt::op::contract::{session_ssh, session_sudo};
use rcl_rt::op::{EXEC, REBOOT};
use rcl_rt::session::Direct;
use rcl_rt::session::ssh::SSH;
use rcl_rt::session::sudo::SUDO;
use rcl_rt::value::Value;
use zeroize::Zeroizing;

const SECOND: i64 = 1_000_000_000;

/// Longer than any call of these tests takes on a slow machine, and shorter
/// than what they wait for without an end: only a hang reaches it.
const HANG: Duration = Duration::from_secs(60);

/// The passphrase of `id_ed25519_pass`, as `tests/ssh/keys.sh` writes it.
const PASSPHRASE: &str = "rcl test passphrase";

/// The servers of `tests/ssh/start.sh`.
struct Server {
    host: String,
    port: u16,
    keys: PathBuf,
    password: String,
}

fn server() -> Option<Server> {
    let text = std::env::var("RCL_TEST_SSH_PORT").ok()?;
    let port = text
        .parse()
        .unwrap_or_else(|_| panic!("RCL_TEST_SSH_PORT is {text:?}, not a port"));
    Some(Server {
        host: std::env::var("RCL_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned()),
        port,
        keys: PathBuf::from(std::env::var("RCL_TEST_SSH_KEYS").expect("RCL_TEST_SSH_KEYS")),
        password: std::env::var("RCL_TEST_SSH_PASSWORD").expect("RCL_TEST_SSH_PASSWORD"),
    })
}

/// The server, or a note that the test is skipped.
macro_rules! server_or_skip {
    () => {
        match server() {
            Some(server) => server,
            None => {
                eprintln!("skipped: RCL_TEST_SSH_PORT is not set");
                return;
            }
        }
    };
}

impl Server {
    fn key(&self, name: &str) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(fs::read(self.keys.join(name)).unwrap())
    }

    /// Settings for the user `rcl` on port `port` of the host, with the key
    /// `id_ed25519` and `verify: "new"`.
    fn settings(&self, port: u16, known: &Path) -> Settings {
        let mut settings = Settings::new(&self.host, "rcl", known.to_owned());
        settings.port = port;
        settings.identity = Some(self.key("id_ed25519"));
        settings.verify = Verify::New;
        settings.connect_timeout = Duration::from_secs(10);
        settings
    }
}

/// A directory of the test, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("rcl-ssh-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_with(
    driver: &Driver,
    settings: &Settings,
    via: Option<&Connection>,
) -> Result<Connection, Failure> {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 120 * SECOND),
    };
    driver.open_once(settings, via, &watch)
}

fn open(settings: &Settings) -> Result<Connection, Failure> {
    open_with(&Driver::new(), settings, None)
}

fn run(machine: &dyn Machine, cmd: &[&str], seconds: i64) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + seconds * SECOND),
    };
    let request = ExecRequest {
        cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
        ..ExecRequest::default()
    };
    machine.exec(&request, &watch, &mut |_, _| {})
}

/// The standard output of a command that must succeed.
fn output(machine: &dyn Machine, cmd: &[&str]) -> String {
    let result = run(machine, cmd, 30).unwrap();
    assert_eq!(
        result.exit,
        Exit::Code(0),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn machine(connection: &Connection) -> Posix {
    Posix::new("ssh", Arc::new(connection.clone()))
}

fn assert_failure(result: Result<Connection, Failure>, code: Code, part: &str) -> Failure {
    let failure = result.expect_err("the connection opened");
    assert_eq!(failure.code, code, "{failure}");
    assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
    assert!(
        failure.message.contains(part),
        "{failure} does not say {part:?}"
    );
    failure
}

/// Settings that need no server.
fn offline(host: &str, port: u16) -> Settings {
    let mut settings = Settings::new(host, "rcl", PathBuf::from("/nonexistent/known_hosts"));
    settings.port = port;
    settings.password = Some(Zeroizing::new(b"secret".to_vec()));
    settings.connect_timeout = HANG;
    settings
}

/// The settings of a session row of the type `ssh`, by the name of the
/// setting in the contract.
type Row = Vec<(usize, Value)>;

/// The settings of a row that needs no server, with `limit` as its
/// `connectTimeout`.
fn offline_row(host: &str, port: u16, limit: i64) -> Row {
    vec![
        (session_ssh::HOST, Value::str(host)),
        (session_ssh::PORT, Value::int(port.into())),
        (session_ssh::USER, Value::str("rcl")),
        (session_ssh::PASSWORD, Value::str("secret")),
        (
            session_ssh::KNOWN_HOSTS,
            Value::str("/nonexistent/known_hosts"),
        ),
        (session_ssh::CONNECT_TIMEOUT, Value::duration(limit)),
    ]
}

/// The step at `line` that binds the row `row` with `settings`.
fn bind(row: usize, line: u32, settings: Row) -> Step {
    Step::Session(Binding {
        row,
        pos: at(line),
        args: settings
            .into_iter()
            .map(|(index, value)| (index, lit(at(line), value)))
            .collect(),
    })
}

/// `exec` of `cmd` at `line` on the row `row`, tried up to `attempts` times.
fn exec_on(row: usize, line: u32, cmd: &[&str]) -> Step {
    Step::Invoke(
        Invocation::new(&EXEC, at(line))
            .arg("cmd", lit(at(line), strs(cmd)))
            .unwrap()
            .target(SessionAddr::Row {
                outward: 0,
                index: row,
            }),
    )
}

/// The events of sessions, the machines of the steps and their outputs, as
/// short lines with the seconds since the first event on the clock of the
/// run.
struct Lines {
    first: Option<i64>,
    lines: Vec<String>,
    /// Called at each `waiting` event of a session.
    on_wait: Box<dyn FnMut() + Send>,
    /// Called at the end of the first `exec`.
    on_first: Option<Box<dyn FnOnce() + Send>>,
}

impl Lines {
    fn new() -> Lines {
        Lines {
            first: None,
            lines: Vec::new(),
            on_wait: Box::new(|| {}),
            on_first: None,
        }
    }
}

impl Sink for Lines {
    fn event(&mut self, event: &Event<'_>) {
        let mut since = |time: &Timestamp| time.secs - *self.first.get_or_insert(time.secs);
        let line = match event {
            Event::Opening {
                time,
                session,
                machine,
                ..
            } => format!("{}s opening {session} {machine}", since(time)),
            Event::Waiting {
                time,
                session: Some(session),
                wait,
                ..
            } => {
                let line = format!("{}s waiting {session} {}s", since(time), wait / SECOND);
                (self.on_wait)();
                line
            }
            Event::Closed {
                session, machine, ..
            } => format!("closed {session} {machine}"),
            Event::Finished { step, result, .. } if step.operation == "exec" => {
                if let Some(first) = self.on_first.take() {
                    first();
                }
                let stdout = result
                    .as_record()
                    .and_then(|r| r.field("stdout"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim_end()
                    .to_owned();
                format!(
                    "finished {} {} {stdout}",
                    step.at,
                    step.machine.unwrap_or("-")
                )
            }
            _ => return,
        };
        self.lines.push(line);
    }
}

/// Runs a program with the session rows `rows` and the steps `steps`.
fn run_program(rows: Vec<SessionRow>, steps: Vec<Step>, sink: &mut Lines) -> RunResult {
    let mut seq = Sequence::new(0, steps);
    seq.sessions = rows;
    run_on(&program(seq), sink, &SystemClock::new())
}

/// Runs a program as [`run_program`] does, on a clock that moves only when
/// the engine waits.
fn run_still(rows: Vec<SessionRow>, steps: Vec<Step>, sink: &mut Lines) -> RunResult {
    let mut seq = Sequence::new(0, steps);
    seq.sessions = rows;
    run_on(&program(seq), sink, &ManualClock::new(Timestamp::default()))
}

/// The lines without the seconds of the events of sessions.
fn timeless(lines: &[String]) -> Vec<&str> {
    lines
        .iter()
        .map(|l| match l.split_once("s ") {
            Some((secs, rest)) if secs.parse::<i64>().is_ok() => rest,
            _ => l,
        })
        .collect()
}

fn run_on(p: &Program, sink: &mut Lines, clock: &dyn Clock) -> RunResult {
    let local = rcl_rt::host::local::Local;
    let mut env = Env {
        clock,
        sink,
        mode: &Run,
        target: &local,
        provider: &Direct::default(),
        settings: RunSettings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    rcl_rt::engine::run(p, &mut env, Vec::new())
}

fn ssh_row(name: &str) -> SessionRow {
    SessionRow::new(SessionKind::Managed, name, Some(&SSH))
}

/// The engine opens a session of a machine that cannot be reached with
/// three tries, one and three seconds apart (design/runtime.md, section
/// 13.18).
#[test]
fn a_port_that_refuses_is_tried_three_times() {
    let closed = closed_port();
    let mut sink = Lines::new();
    let result = run_still(
        vec![ssh_row("web")],
        vec![
            bind(0, 1, offline_row("127.0.0.1", closed.port, 20 * SECOND)),
            exec_on(0, 2, &["true"]),
        ],
        &mut sink,
    );
    let error = result.error.expect("nothing listens");
    assert_eq!(error.code, Code::HOST_UNREACHABLE, "{error:?}");
    assert!(error.message.contains("refuses"), "{error:?}");
    assert_eq!(
        sink.lines,
        [
            "0s opening web 127.0.0.1",
            "0s waiting web 1s",
            "1s opening web 127.0.0.1",
            "1s waiting web 3s",
            "4s opening web 127.0.0.1",
            "finished main.rcl:2:1 - ",
        ]
    );
}

/// A deadline of the operation ends the tries and the waits between them
/// with the outcome notStarted.
#[test]
fn a_name_that_does_not_resolve_and_a_deadline() {
    // A resolver answers for .invalid at once (RFC 6761).
    let row = offline_row("rcl-test.invalid", 22, 2 * SECOND);
    let Step::Invoke(exec) = exec_on(0, 2, &["true"]) else {
        unreachable!()
    };
    let exec = exec.policy(Policy::Timeout, lit(at(2), Value::duration(5 * SECOND / 2)));
    let mut sink = Lines::new();
    let result = run_still(
        vec![ssh_row("web")],
        vec![bind(0, 1, row), Step::Invoke(exec)],
        &mut sink,
    );
    let error = result.error.expect("the name does not resolve");
    // A wait before a later try passes the deadline.
    assert_eq!(error.code, Code::TIMEOUT, "{error:?}");
    assert!(
        sink.lines.iter().any(|l| l.contains("waiting web")),
        "{:?}",
        sink.lines
    );
}

/// A machine that takes the connection and says nothing does not answer
/// within `connectTimeout`, and a cancellation ends the tries.
#[test]
fn a_silent_machine_does_not_answer_and_a_cancellation_ends_the_tries() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = Arc::new(Mutex::new(Vec::new()));
    {
        let held = Arc::clone(&held);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                held.lock().unwrap().push(stream);
            }
        });
    }
    let clock = SystemClock::new();
    let canceler = clock.canceler();
    let mut sink = Lines::new();
    sink.on_wait = Box::new(move || canceler.request());
    let mut seq = Sequence::new(
        0,
        vec![
            bind(0, 1, offline_row("127.0.0.1", port, SECOND / 5)),
            exec_on(0, 2, &["true"]),
        ],
    );
    seq.sessions = vec![ssh_row("web")];
    let result = run_on(&program(seq), &mut sink, &clock);
    let error = result.error.expect("the run was canceled");
    assert_eq!(error.code, Code::CANCELED, "{error:?}");
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(
        timeless(&sink.lines[..2]),
        ["opening web 127.0.0.1", "waiting web 1s"]
    );
}

#[test]
fn settings_that_cannot_work_fail_before_any_try() {
    let closed = closed_port();
    let port = closed.port;
    let mut none = offline("127.0.0.1", port);
    none.password = None;
    assert_failure(open(&none), Code::AUTHENTICATION_FAILED, "neither identity");

    let mut garbage = offline("127.0.0.1", port);
    garbage.identity = Some(Zeroizing::new(b"not a key".to_vec()));
    assert_failure(
        open(&garbage),
        Code::AUTHENTICATION_FAILED,
        "not a private key",
    );

    let mut host_key = offline("127.0.0.1", port);
    host_key.host_key = Some("ssh-ed25519 !!!".to_owned());
    assert_failure(open(&host_key), Code::HOST_KEY_REJECTED, "hostKey");
}

#[test]
fn real_each_way_to_log_in() {
    let server = server_or_skip!();
    let dir = Dir::new("login");
    let known = dir.join("known_hosts");
    let base = || {
        let mut s = server.settings(server.port, &known);
        s.identity = None;
        s
    };

    let mut plain = base();
    plain.identity = Some(server.key("id_ed25519"));
    let connection = open(&plain).unwrap();
    assert_eq!(connection.kernel(), "Linux");
    assert_eq!(output(&machine(&connection), &["id", "-un"]), "rcl\n");

    let mut encrypted = base();
    encrypted.identity = Some(server.key("id_ed25519_pass"));
    encrypted.passphrase = Some(Zeroizing::new(PASSPHRASE.as_bytes().to_vec()));
    open(&encrypted).unwrap();
    encrypted.passphrase = None;
    assert_failure(open(&encrypted), Code::AUTHENTICATION_FAILED, "encrypted");
    encrypted.passphrase = Some(Zeroizing::new(b"wrong".to_vec()));
    assert_failure(open(&encrypted), Code::AUTHENTICATION_FAILED, "passphrase");

    // One try alone, as an engine that makes the tries calls it.
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 30 * SECOND),
    };
    let once = Driver::new().open_once(&plain, None, &watch).unwrap();
    assert_eq!(once.kernel(), "Linux");

    let mut rsa = base();
    rsa.identity = Some(server.key("id_rsa"));
    open(&rsa).unwrap();

    let mut password = base();
    password.password = Some(Zeroizing::new(server.password.as_bytes().to_vec()));
    open(&password).unwrap();
    password.password = Some(Zeroizing::new(b"wrong".to_vec()));
    assert_failure(open(&password), Code::AUTHENTICATION_FAILED, "the password");

    // A key that the machine refuses leads to the password.
    let mut fallback = base();
    fallback.identity = Some(server.key("unauthorized"));
    assert_failure(
        open(&fallback),
        Code::AUTHENTICATION_FAILED,
        "the key of identity",
    );
    fallback.password = Some(Zeroizing::new(server.password.as_bytes().to_vec()));
    open(&fallback).unwrap();
}

/// An `ssh-agent` of the test with one key, ended at the end of the test.
struct Agent {
    child: Child,
    socket: PathBuf,
}

impl Agent {
    fn start(dir: &Dir, key: &Path) -> Agent {
        let socket = dir.join("agent.sock");
        let child = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&socket)
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("ssh-agent");
        let until = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            assert!(Instant::now() < until, "ssh-agent made no socket");
            thread::sleep(Duration::from_millis(20));
        }
        let added = Command::new("ssh-add")
            .arg(key)
            .env("SSH_AUTH_SOCK", &socket)
            .output()
            .expect("ssh-add");
        assert!(added.status.success(), "{added:?}");
        Agent { child, socket }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn real_the_agent() {
    let server = server_or_skip!();
    let dir = Dir::new("agent");
    let known = dir.join("known_hosts");
    let agent = Agent::start(&dir, &server.keys.join("id_agent"));
    let mut settings = server.settings(server.port, &known);
    settings.identity = None;
    settings.agent = true;
    settings.agent_socket = Some(agent.socket.clone());
    let connection = open(&settings).unwrap();
    assert_eq!(output(&machine(&connection), &["id", "-un"]), "rcl\n");

    settings.agent_socket = Some(dir.join("none.sock"));
    assert_failure(
        open(&settings),
        Code::AUTHENTICATION_FAILED,
        "cannot be reached",
    );
    settings.agent_socket = None;
    assert_failure(
        open(&settings),
        Code::AUTHENTICATION_FAILED,
        "SSH_AUTH_SOCK",
    );
}

/// The key that the machine showed, from a file that `verify: "new"` wrote.
fn shown_key(known: &Path) -> known::Key {
    let text = fs::read_to_string(known).unwrap();
    let line = text.lines().next().expect("a line");
    let (_, key) = line.split_once(' ').unwrap();
    known::Key::parse(key).unwrap()
}

#[test]
fn real_unknown_changed_revoked_and_given_keys() {
    let server = server_or_skip!();
    let dir = Dir::new("keys");
    let known = dir.join("known_hosts");
    let name = known::name(&server.host, server.port);
    let mut settings = server.settings(server.port, &known);

    settings.verify = Verify::Known;
    assert_failure(open(&settings), Code::HOST_KEY_REJECTED, "is not known");
    assert!(!known.exists() || fs::read_to_string(&known).unwrap().is_empty());

    settings.verify = Verify::New;
    open(&settings).unwrap();
    let key = shown_key(&known);
    assert_eq!(
        fs::read_to_string(&known).unwrap(),
        format!("{name} {}\n", key.text())
    );
    settings.verify = Verify::Known;
    open(&settings).unwrap();

    // A hashed name, as ssh-keygen -H writes it.
    let text = hashed(&dir, &fs::read_to_string(&known).unwrap());
    fs::write(&known, text).unwrap();
    open(&settings).unwrap();

    // Another key for the same name.
    let other = known::Key::parse(&fs::read_to_string(server.keys.join("id_ed25519.pub")).unwrap())
        .unwrap();
    fs::write(&known, format!("# first line\n{name} {}\n", other.text())).unwrap();
    for verify in [Verify::Known, Verify::New] {
        settings.verify = verify;
        let failure = assert_failure(open(&settings), Code::HOST_KEY_REJECTED, "differs");
        let place = format!("{}:2", known.display());
        for part in [place, other.fingerprint(), key.fingerprint()] {
            assert!(
                failure.message.contains(&part),
                "{failure} does not say {part}"
            );
        }
    }

    fs::write(
        &known,
        format!("@revoked * {k}\n{name} {k}\n", k = key.text()),
    )
    .unwrap();
    assert_failure(open(&settings), Code::HOST_KEY_REJECTED, "revoked");

    // With hostKey, the file is neither read nor written.
    let unused = dir.join("unused");
    settings.known_hosts = unused.clone();
    settings.host_key = Some(key.text());
    open(&settings).unwrap();
    settings.host_key = Some(other.text());
    let failure = assert_failure(open(&settings), Code::HOST_KEY_REJECTED, "hostKey");
    assert!(failure.message.contains(&key.fingerprint()), "{failure}");
    assert!(!unused.exists());
}

/// `text`, a file of known hosts, with hashed names, as `ssh-keygen -H`
/// writes it.
fn hashed(dir: &Dir, text: &str) -> String {
    let path = dir.join("to_hash");
    fs::write(&path, text).unwrap();
    let done = Command::new("ssh-keygen")
        .arg("-H")
        .arg("-f")
        .arg(&path)
        .output()
        .expect("ssh-keygen");
    assert!(done.status.success(), "{done:?}");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("|1|"), "{text}");
    text
}

/// The servers have a key of the type `ssh-ed25519`, which a client prefers,
/// and one of the type `ssh-rsa`. A machine that the file knows by one of
/// them shows that key.
#[test]
fn real_the_types_that_the_file_has_for_a_machine() {
    let server = server_or_skip!();
    let dir = Dir::new("types");
    let known = dir.join("known_hosts");
    let driver = Driver::new();
    let jump = open_with(
        &driver,
        &server.settings(server.port, &dir.join("jump")),
        None,
    )
    .unwrap();
    let direct = server.settings(server.port, &known);
    let mut through = server.settings(22, &known);
    through.host = "target".to_owned();
    let public = |file: &str| {
        known::Key::parse(&fs::read_to_string(server.keys.join(file)).unwrap()).unwrap()
    };

    for (mut settings, via) in [(direct, None), (through, Some(&jump))] {
        let name = known::name(&settings.host, settings.port);
        let first = open_with(&driver, &settings, via).unwrap();
        for file in ["ssh_host_ed25519_key.pub", "ssh_host_rsa_key.pub"] {
            let text = output(&machine(&first), &["cat", &format!("/etc/ssh/{file}")]);
            let key = known::Key::parse(&text).unwrap();
            let line = format!("{name} {}\n", key.text());
            for text in [hashed(&dir, &line), line] {
                fs::write(&known, &text).unwrap();
                for verify in [Verify::Known, Verify::New] {
                    settings.verify = verify;
                    open_with(&driver, &settings, via).unwrap();
                    assert_eq!(fs::read_to_string(&known).unwrap(), text);
                }
            }
            settings.host_key = Some(key.text());
            open_with(&driver, &settings, via).unwrap();
            settings.host_key = None;

            // Another key of this type: the machine shows its own, although
            // it has a key of the other type too.
            let other = public(if key.kind == "ssh-rsa" {
                "id_rsa.pub"
            } else {
                "id_ed25519.pub"
            });
            assert_eq!(other.kind, key.kind);
            fs::write(&known, format!("{name} {}\n", other.text())).unwrap();
            for verify in [Verify::Known, Verify::New] {
                settings.verify = verify;
                let result = open_with(&driver, &settings, via);
                let failure = assert_failure(result, Code::HOST_KEY_REJECTED, "differs");
                for part in [other.fingerprint(), key.fingerprint()] {
                    assert!(
                        failure.message.contains(&part),
                        "{failure} does not say {part}"
                    );
                }
            }
        }

        // A type that the machine does not have.
        let lost = public("id_agent.pub");
        assert_eq!(lost.kind, "ecdsa-sha2-nistp256");
        let text = format!("{name} {}\n", lost.text());
        fs::write(&known, &text).unwrap();
        let place = format!(
            "{} has ecdsa-sha2-nistp256 for {name}, the machine offers ",
            known.display()
        );
        for (verify, host_key, says) in [
            (Verify::Known, None, place.as_str()),
            (Verify::New, None, place.as_str()),
            (
                Verify::Known,
                Some(lost.text()),
                "hostKey is ecdsa-sha2-nistp256, the machine offers ",
            ),
        ] {
            settings.verify = verify;
            settings.host_key = host_key;
            let result = open_with(&driver, &settings, via);
            let failure = assert_failure(result, Code::HOST_KEY_REJECTED, says);
            let message = failure.message.to_string();
            let (_, offered) = message.split_once(says).unwrap();
            let mut offered: Vec<&str> = offered.split(", ").collect();
            offered.sort_unstable();
            assert_eq!(offered, ["ssh-ed25519", "ssh-rsa"], "{failure}");
            assert_eq!(fs::read_to_string(&known).unwrap(), text);
        }
    }
}

#[test]
fn real_through_a_jump_host() {
    let server = server_or_skip!();
    let dir = Dir::new("jump");
    let known = dir.join("known_hosts");
    let driver = Driver::new();
    let jump = open_with(&driver, &server.settings(server.port, &known), None).unwrap();
    let mut settings = server.settings(22, &known);
    settings.host = "target".to_owned();
    let target = open_with(&driver, &settings, Some(&jump)).unwrap();
    assert_eq!(target.kernel(), "Linux");
    let here = output(&machine(&jump), &["cat", "/etc/hostname"]);
    let there = output(&machine(&target), &["cat", "/etc/hostname"]);
    assert_ne!(here, there);
    let text = fs::read_to_string(&known).unwrap();
    assert!(text.lines().any(|l| l.starts_with("target ")), "{text}");
}

/// A TCP forwarder to the server. It can cut its connections, or stop
/// passing data and keep them open.
struct Forward {
    port: u16,
    /// Two for each connection.
    streams: Arc<Mutex<Vec<TcpStream>>>,
    /// How many of the streams are frozen, from the first.
    frozen: Arc<AtomicUsize>,
    /// How many of the next connections it closes at once.
    refused: Arc<AtomicUsize>,
}

impl Forward {
    fn start(server: &Server) -> Forward {
        Forward::on(TcpListener::bind("127.0.0.1:0").unwrap(), server)
    }

    fn on(listener: TcpListener, server: &Server) -> Forward {
        let port = listener.local_addr().unwrap().port();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let frozen = Arc::new(AtomicUsize::new(0));
        let refused = Arc::new(AtomicUsize::new(0));
        let to = (server.host.clone(), server.port);
        {
            let streams = Arc::clone(&streams);
            let frozen = Arc::clone(&frozen);
            let refused = Arc::clone(&refused);
            thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    let left = refused.load(Ordering::SeqCst);
                    if left > 0 {
                        refused.store(left - 1, Ordering::SeqCst);
                        continue;
                    }
                    let Ok(upstream) = TcpStream::connect((to.0.as_str(), to.1)) else {
                        continue;
                    };
                    let mut all = streams.lock().unwrap();
                    let index = all.len();
                    all.push(client.try_clone().unwrap());
                    all.push(upstream.try_clone().unwrap());
                    for (from, into) in [
                        (client.try_clone().unwrap(), upstream.try_clone().unwrap()),
                        (upstream, client),
                    ] {
                        let frozen = Arc::clone(&frozen);
                        thread::spawn(move || {
                            pump(from, into, &|| index < frozen.load(Ordering::SeqCst));
                        });
                    }
                }
            });
        }
        Forward {
            port,
            streams,
            frozen,
            refused,
        }
    }

    /// Closes every connection, and the next `tries` that come.
    fn leave(&self, tries: usize) {
        self.refused.store(tries, Ordering::SeqCst);
        self.cut();
    }

    /// Closes every connection in both directions.
    fn cut(&self) {
        for stream in self.streams.lock().unwrap().iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// Holds back what comes from now on through the connections that are
    /// open, in both directions. A new connection works.
    fn freeze(&self) {
        let open = self.streams.lock().unwrap().len();
        self.frozen.store(open, Ordering::SeqCst);
    }

    /// Passes on what was held back, and what comes from now on.
    fn thaw(&self) {
        self.frozen.store(0, Ordering::SeqCst);
    }
}

fn pump(mut from: TcpStream, mut into: TcpStream, frozen: &dyn Fn() -> bool) {
    let mut buf = [0; 16 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        while frozen() {
            thread::sleep(Duration::from_millis(10));
        }
        if into.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = into.shutdown(Shutdown::Write);
}

/// Runs a command that does not end within its deadline of three minutes, and
/// calls `then` when it runs. Gives the time from then on too.
fn started(machine: &dyn Machine, then: impl Fn()) -> (ExecResult, Duration) {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 180 * SECOND),
    };
    let request = ExecRequest {
        cmd: ["sh", "-c", "echo; sleep 300"].map(str::to_owned).to_vec(),
        ..ExecRequest::default()
    };
    let mut start = None;
    let result = machine
        .exec(&request, &watch, &mut |_, _| {
            start.get_or_insert_with(|| {
                then();
                Instant::now()
            });
        })
        .unwrap();
    (result, start.expect("the command ran").elapsed())
}

#[test]
fn real_a_connection_that_is_cut_during_a_command() {
    let server = server_or_skip!();
    let dir = Dir::new("cut");
    let forward = Forward::start(&server);
    let connection = open(&server.settings(forward.port, &dir.join("known_hosts"))).unwrap();
    let posix = machine(&connection);
    assert_eq!(output(&posix, &["echo", "up"]), "up\n");
    let (result, took) = started(&posix, || forward.cut());
    assert_eq!(result.stopped, Some(Code::CONNECTION_LOST));
    assert_eq!(result.exit, Exit::Unknown);
    assert!(took < HANG, "{took:?}");
    let until = Instant::now() + HANG;
    while !connection.is_closed() {
        assert!(Instant::now() < until, "the connection stays open");
        thread::sleep(Duration::from_millis(20));
    }
    let failure = run(&posix, &["true"], 10).expect_err("the connection is lost");
    assert_eq!(failure.code, Code::CONNECTION_LOST, "{failure}");
    assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
}

/// A process goes on after its connection is cut or goes quiet, on Debian
/// and with the tools of BusyBox, also below `sudo`, and a new connection
/// picks it up with everything that it printed (sessions.md, section 5.4).
/// `tests/kept.rs` has the other cases.
#[test]
fn real_a_process_outlives_its_connection() {
    let server = server_or_skip!();
    let dir = Dir::new("kept");
    let alpine = std::env::var("RCL_TEST_SSH_ALPINE_PORT").ok();
    let ports = [Some(server.port), alpine.map(|p| p.parse().unwrap())];
    // It takes a second, and prints more than the connection holds back.
    let script = "echo run >>\"$1\"; i=0; while [ $i -lt 5000 ]; do i=$((i+1)); \
                  echo \"$i 0123456789012345678901234567890123456789\"; \
                  [ $((i % 500)) != 0 ] || { echo \"err $i\" >&2; sleep 0.1; }; done; exit 7";
    for (index, port) in ports.into_iter().flatten().enumerate() {
        for (row, sudo, quiet, away) in [
            ("a cut", false, false, 0),
            ("a quiet connection", false, true, 0),
            ("a program that has ended meanwhile", false, false, 3),
            ("sudo and a cut", true, false, 0),
            ("sudo and a quiet connection", true, true, 0),
            ("sudo and a program that has ended", true, false, 3),
        ] {
            let row = format!("machine {index}, {row}");
            let to = Server {
                host: server.host.clone(),
                port,
                keys: server.keys.clone(),
                password: server.password.clone(),
            };
            let forward = Forward::start(&to);
            let known = dir.join(&format!("known-{index}"));
            let mut settings = server.settings(forward.port, &known);
            settings.keep_alive = Duration::from_secs(1);
            let posix = || {
                let connection = open(&settings).unwrap();
                if !sudo {
                    return machine(&connection);
                }
                let password = Some(server.password.as_bytes());
                let over = Sudo::new(Arc::new(connection), "root", password, HANG).unwrap();
                Posix::new("sudo", Arc::new(over))
            };
            let clock = SystemClock::new();
            let watch = Watch {
                clock: &clock,
                deadline: Some(clock.elapsed() + 60 * SECOND),
            };
            let runs = format!(
                "/tmp/rcl-test-{}-{index}-{sudo}-{quiet}-{away}",
                std::process::id()
            );
            let request = ExecRequest {
                cmd: ["sh", "-c", script, "sh", &runs]
                    .map(str::to_owned)
                    .to_vec(),
                keep: Some(Keep {
                    hold: HANG,
                    private: false,
                }),
                ..ExecRequest::default()
            };
            let first = posix();
            let mut lost = false;
            let result = first
                .exec(&request, &watch, &mut |_, _| {
                    if !lost {
                        lost = true;
                        if quiet {
                            forward.freeze()
                        } else {
                            forward.cut()
                        }
                    }
                })
                .unwrap();
            assert_eq!(result.stopped, Some(Code::CONNECTION_LOST), "{row}");
            let Fate::Kept(kept) = result.fate else {
                panic!("{row}: the machine did not keep it: {:?}", result.fate);
            };
            let text = format!("{kept:?}");
            let place = text
                .split('"')
                .find(|p| p.starts_with("/tmp/rcl-"))
                .unwrap();
            thread::sleep(Duration::from_secs(away));
            let second = posix();
            let result = second
                .resume(*kept, &watch, &watch, &mut |_, _| {})
                .unwrap();
            assert_eq!(result.exit, Exit::Code(7), "{row}: {:?}", result.fate);
            let out = String::from_utf8(result.stdout).unwrap();
            let numbers: Vec<u32> = out
                .lines()
                .map(|l| l.split(' ').next().unwrap().parse().unwrap())
                .collect();
            assert_eq!(numbers, (1..=5000).collect::<Vec<_>>(), "{row}");
            let err = String::from_utf8(result.stderr).unwrap();
            assert_eq!(err.matches("err ").count(), 10, "{row}: {err}");
            assert_eq!(output(&second, &["cat", &runs]), "run\n", "{row}");
            let gone = "i=0; while [ -e \"$1\" ] && [ $i -lt 50 ]; do i=$((i+1)); sleep 0.2; done; [ ! -e \"$1\" ]";
            output(&second, &["sh", "-c", gone, "sh", place]);
            output(&second, &["rm", &runs]);
        }
    }
}

/// A program that ends right after a command does not take the connection
/// from the shell that removes the directory of the command
/// (rnclang/runtime#370).
#[test]
fn real_the_directory_of_the_last_command_does_not_stay() {
    let server = server_or_skip!();
    let dir = Dir::new("last");
    let settings = server.settings(server.port, &dir.join("known_hosts"));
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 60 * SECOND),
    };
    let word = format!("last-{}", std::process::id());
    let request = ExecRequest {
        cmd: vec!["echo".to_owned(), word.clone()],
        keep: Some(Keep {
            hold: HANG,
            private: false,
        }),
        ..ExecRequest::default()
    };
    for round in 0..10 {
        let connection = open(&settings).unwrap();
        let first = machine(&connection);
        let result = first.exec(&request, &watch, &mut |_, _| {}).unwrap();
        assert_eq!(result.exit, Exit::Code(0), "{result:?}");
        drop(first);
        drop(connection);
        let second = machine(&open(&settings).unwrap());
        // The files of the outputs have the word, and no other test has it.
        let script = "grep -l \"$1\" /tmp/rcl-*/1 2>/dev/null; true";
        let left = output(&second, &["sh", "-c", script, "sh", &word]);
        assert_eq!(left, "", "round {round}");
    }
}

/// The network holds the call back, and the machine gets it after another
/// connection has asked for the process. The program does not start then.
#[test]
fn real_a_late_call_starts_nothing() {
    let server = server_or_skip!();
    let dir = Dir::new("late");
    let forward = Forward::start(&server);
    let mut settings = server.settings(forward.port, &dir.join("known_hosts"));
    settings.keep_alive = Duration::from_secs(1);
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 60 * SECOND),
    };
    let runs = format!("/tmp/rcl-test-{}-late", std::process::id());
    let request = |script: &str| ExecRequest {
        cmd: ["sh", "-c", script, "sh", &runs]
            .map(str::to_owned)
            .to_vec(),
        keep: Some(Keep {
            hold: Duration::from_secs(5),
            private: false,
        }),
        ..ExecRequest::default()
    };
    let first = machine(&open(&settings).unwrap());
    // The connection knows its machine after this one.
    first.exec(&request(":"), &watch, &mut |_, _| {}).unwrap();
    forward.freeze();
    let lost = first.exec(&request("echo run >>\"$1\""), &watch, &mut |_, _| {});
    let second = machine(&open(&settings).unwrap());
    let failure = match lost {
        // Not even the channel of the call was open.
        Err(failure) => failure,
        Ok(result) => {
            let Fate::Kept(kept) = result.fate else {
                panic!("the call is not lost: {result:?}");
            };
            second
                .resume(*kept, &watch, &watch, &mut |_, _| {})
                .expect_err("the program started")
        }
    };
    assert_eq!(failure.code, Code::CONNECTION_LOST, "{failure}");
    assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
    forward.thaw();
    thread::sleep(Duration::from_secs(2));
    let there = ["sh", "-c", "[ ! -e \"$1\" ]", "sh", &runs];
    output(&second, &there);
}

/// The same in a run: the step waits for its machine and has the result of
/// the process, as one try.
#[test]
fn real_a_run_goes_on_with_a_process_after_a_loss() {
    let server = server_or_skip!();
    let dir = Dir::new("goes-on");
    let forward = Arc::new(Forward::start(&server));
    let row = server.row("127.0.0.1", forward.port, &dir.join("known_hosts"));
    let mut sink = Lines::new();
    let network = Arc::clone(&forward);
    sink.on_first = Some(Box::new(move || {
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(2));
            network.leave(3);
        });
    }));
    let result = run_still(
        vec![ssh_row("web")],
        vec![
            bind(0, 1, row),
            exec_on(0, 2, &["echo", "one"]),
            exec_on(0, 3, &["sh", "-c", "echo two; sleep 4; echo three"]),
            exec_on(0, 4, &["echo", "four"]),
        ],
        &mut sink,
    );
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        sink.lines,
        [
            "0s opening web 127.0.0.1",
            "finished main.rcl:2:1 127.0.0.1 one",
            "0s opening web 127.0.0.1",
            "0s waiting web 1s",
            "1s opening web 127.0.0.1",
            "1s waiting web 3s",
            "4s opening web 127.0.0.1",
            "4s waiting web 10s",
            "14s opening web 127.0.0.1",
            "finished main.rcl:3:1 127.0.0.1 two\nthree",
            "finished main.rcl:4:1 127.0.0.1 four",
            "closed web 127.0.0.1",
        ]
    );
}

#[test]
fn real_a_connection_that_goes_quiet() {
    let server = server_or_skip!();
    let dir = Dir::new("quiet");
    let forward = Forward::start(&server);
    let mut settings = server.settings(forward.port, &dir.join("known_hosts"));
    settings.keep_alive = Duration::from_secs(1);
    let connection = open(&settings).unwrap();
    let posix = machine(&connection);
    let (result, took) = started(&posix, || forward.freeze());
    assert_eq!(result.stopped, Some(Code::CONNECTION_LOST));
    // One second, then three checks one second apart without an answer.
    assert!(took < HANG, "{took:?}");
}

/// A connection that stops answering does not hold a call past its deadline
/// or a cancellation, though `connectTimeout` is longer. The machine answers
/// the requests of more calls than it allows channels (`MaxSessions`, 10 by
/// default) once the connection goes on, and each of these channels closes.
#[test]
fn real_a_quiet_connection_and_the_deadline_of_a_call() {
    let server = server_or_skip!();
    let dir = Dir::new("stop");
    let forward = Forward::start(&server);
    let mut settings = server.settings(forward.port, &dir.join("known_hosts"));
    settings.connect_timeout = 3 * HANG;
    let connection = open(&settings).unwrap();
    let posix = machine(&connection);
    assert_eq!(output(&posix, &["echo", "up"]), "up\n");
    forward.freeze();
    let start = Instant::now();
    let request = ExecRequest {
        cmd: vec!["true".to_owned()],
        ..ExecRequest::default()
    };
    for call in 0..12 {
        let clock = SystemClock::new();
        let canceled = call < 2;
        let watch = Watch {
            clock: &clock,
            deadline: (!canceled).then(|| clock.elapsed() + SECOND / 10),
        };
        let want = if canceled {
            clock.canceler().request();
            Code::CANCELED
        } else {
            Code::TIMEOUT
        };
        // A call on a file has the same limits as a process
        // (rnclang/runtime#233).
        let failure = if call % 2 == 0 {
            posix
                .exec(&request, &watch, &mut |_, _| {})
                .expect_err("the call ended")
        } else {
            posix
                .stat("/etc/passwd", &watch)
                .expect_err("the call ended")
        };
        assert_eq!(failure.code, want, "{failure}");
        assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
    }
    forward.thaw();
    assert_eq!(output(&posix, &["echo", "back"]), "back\n");
    assert!(start.elapsed() < HANG, "{:?}", start.elapsed());
}

impl Server {
    /// The settings of a session row for the user `rcl` on `host` and
    /// `port`, with the key `id_ed25519` and `verify: "new"`.
    fn row(&self, host: &str, port: u16, known: &Path) -> Row {
        let key = String::from_utf8(self.key("id_ed25519").to_vec()).unwrap();
        vec![
            (session_ssh::HOST, Value::str(host)),
            (session_ssh::PORT, Value::int(port.into())),
            (session_ssh::USER, Value::str("rcl")),
            (session_ssh::IDENTITY, Value::str(&key)),
            (session_ssh::VERIFY, Value::str("new")),
            (
                session_ssh::KNOWN_HOSTS,
                Value::str(known.to_str().unwrap()),
            ),
            (session_ssh::CONNECT_TIMEOUT, Value::duration(10 * SECOND)),
        ]
    }
}

/// The machine starts to listen after the second try. That try, one second
/// after the first, is refused; the third, three seconds after the second,
/// gets in.
#[test]
fn real_a_server_that_starts_late_is_reached_by_the_third_try() {
    let server = server_or_skip!();
    let dir = Dir::new("late");
    let closed = closed_port();
    let (host, server_port) = (server.host.clone(), server.port);
    let row = server.row("127.0.0.1", closed.port, &dir.join("known_hosts"));
    let mut sink = Lines::new();
    let mut closed = Some(closed);
    let mut waits = 0;
    sink.on_wait = Box::new(move || {
        waits += 1;
        if waits == 2 {
            let listener = closed.take().unwrap().listen();
            let server = Server {
                host: host.clone(),
                port: server_port,
                keys: PathBuf::new(),
                password: String::new(),
            };
            Forward::on(listener, &server);
        }
    });
    let result = run_still(
        vec![ssh_row("web")],
        vec![bind(0, 1, row), exec_on(0, 2, &["uname", "-s"])],
        &mut sink,
    );
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        sink.lines,
        [
            "0s opening web 127.0.0.1",
            "0s waiting web 1s",
            "1s opening web 127.0.0.1",
            "1s waiting web 3s",
            "4s opening web 127.0.0.1",
            "finished main.rcl:2:1 127.0.0.1 Linux",
            "closed web 127.0.0.1",
        ]
    );
}

/// The network is away for longer than three tries take. The step that needs
/// the machine waits for it, and a command that only reads and that the loss
/// ended runs again (sessions.md, section 6.3; execution.md, section 3.2).
#[test]
fn real_a_run_waits_for_a_machine_that_was_away() {
    let server = server_or_skip!();
    let dir = Dir::new("away");
    let forward = Arc::new(Forward::start(&server));
    let row = server.row("127.0.0.1", forward.port, &dir.join("known_hosts"));
    let mut sink = Lines::new();
    let network = Arc::clone(&forward);
    sink.on_first = Some(Box::new(move || network.leave(5)));
    let read = |line, cmd: &[&str]| {
        let exec = Invocation::new(&EXEC, at(line))
            .arg("cmd", lit(at(line), strs(cmd)))
            .unwrap()
            .arg("readOnly", lit(at(line), Value::TRUE))
            .unwrap();
        Step::Invoke(exec.target(SessionAddr::Row {
            outward: 0,
            index: 0,
        }))
    };
    let result = run_still(
        vec![ssh_row("web")],
        vec![
            bind(0, 1, row),
            read(2, &["echo", "one"]),
            read(3, &["echo", "two"]),
        ],
        &mut sink,
    );
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        sink.lines,
        [
            "0s opening web 127.0.0.1",
            "finished main.rcl:2:1 127.0.0.1 one",
            "0s opening web 127.0.0.1",
            "0s waiting web 1s",
            "1s opening web 127.0.0.1",
            "1s waiting web 3s",
            "4s opening web 127.0.0.1",
            "4s waiting web 10s",
            "14s opening web 127.0.0.1",
            "14s waiting web 10s",
            "24s opening web 127.0.0.1",
            "24s waiting web 10s",
            "34s opening web 127.0.0.1",
            "finished main.rcl:3:1 127.0.0.1 two",
            "closed web 127.0.0.1",
        ]
    );
}

/// Sessions of `ssh` and `sudo` in a program: `sudo` through `ssh`, and an
/// `ssh` session through another one. Each opens at its first need, the
/// machine of `ssh` is its host and that of `sudo` is the user and the
/// machine below, and they close in the reverse order of their rows
/// (sessions.md, sections 2 and 4; design/runtime.md, section 13.18).
#[test]
fn real_sessions_in_the_engine() {
    let server = server_or_skip!();
    let dir = Dir::new("engine");
    let known = dir.join("known_hosts");
    let rows = vec![
        ssh_row("jump"),
        SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(SessionAddr::Row {
            outward: 0,
            index: 0,
        }),
        ssh_row("inner").via(SessionAddr::Row {
            outward: 0,
            index: 0,
        }),
    ];
    let steps = vec![
        bind(0, 1, server.row(&server.host, server.port, &known)),
        bind(
            1,
            2,
            vec![(session_sudo::PASSWORD, Value::str(&server.password))],
        ),
        bind(2, 3, server.row("target", 22, &known)),
        exec_on(0, 4, &["id", "-un"]),
        exec_on(1, 5, &["id", "-un"]),
        exec_on(2, 6, &["id", "-un"]),
        exec_on(1, 7, &["id", "-u"]),
    ];
    let mut sink = Lines::new();
    let result = run_program(rows, steps, &mut sink);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let host = &server.host;
    assert_eq!(
        timeless(&sink.lines),
        [
            format!("opening jump {host}"),
            format!("finished main.rcl:4:1 {host} rcl"),
            format!("opening root root@{host}"),
            format!("finished main.rcl:5:1 root@{host} root"),
            "opening inner target".to_owned(),
            "finished main.rcl:6:1 target rcl".to_owned(),
            format!("finished main.rcl:7:1 root@{host} 0"),
            "closed inner target".to_owned(),
            format!("closed root root@{host}"),
            format!("closed jump {host}"),
        ]
    );
}

/// The connection stops answering after the first step, and a new one works.
/// The step on `root` loses the connection below `sudo` and opens both
/// sessions again (sessions.md, section 6.3; rnclang/runtime#224), also if
/// the test of `sudo` finds the loss, whichever of the two limits ends
/// first: that of the test or that of the connection.
#[test]
fn real_sudo_recovers_from_a_connection_that_goes_quiet() {
    let server = server_or_skip!();
    let dir = Dir::new("below");
    for (first, keep_alive, limit) in [(1, 0, 9), (1, 30, 9), (0, 0, 9), (0, 0, 1)] {
        let forward = Forward::start(&server);
        let mut web = server.row("127.0.0.1", forward.port, &dir.join("known_hosts"));
        web.retain(|(name, _)| *name != session_ssh::CONNECT_TIMEOUT);
        web.push((session_ssh::CONNECT_TIMEOUT, Value::duration(3 * SECOND)));
        web.push((
            session_ssh::KEEP_ALIVE,
            Value::duration(keep_alive * SECOND),
        ));
        let root = vec![
            (session_sudo::PASSWORD, Value::str(&server.password)),
            (
                session_sudo::CONNECT_TIMEOUT,
                Value::duration(limit * SECOND),
            ),
        ];
        let Step::Invoke(id) = exec_on(1, 4, &["id", "-un"]) else {
            unreachable!()
        };
        let id = id
            .arg("readOnly", lit(at(4), Value::TRUE))
            .unwrap()
            .policy(Policy::Attempts, lit(at(4), Value::int(4)));
        let mut sink = Lines::new();
        sink.on_first = Some(Box::new(move || forward.freeze()));
        let result = run_program(
            vec![
                ssh_row("web"),
                SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(SessionAddr::Row {
                    outward: 0,
                    index: 0,
                }),
            ],
            vec![
                bind(0, 1, web),
                bind(1, 2, root),
                exec_on(first, 3, &["true"]),
                Step::Invoke(id),
            ],
            &mut sink,
        );
        let row = format!("first step on {first}, keepAlive {keep_alive}s, test {limit}s");
        assert_eq!(
            result.status,
            RunStatus::Success,
            "{row}: {:?} {:#?}",
            result.error,
            sink.lines
        );
        let last = sink.lines.iter().rfind(|l| l.starts_with("finished"));
        assert_eq!(last.unwrap(), "finished main.rcl:4:1 root@127.0.0.1 root");
        let opened = sink.lines.iter().filter(|l| l.contains("opening web"));
        assert_eq!(opened.count(), 2, "{row}: {:#?}", sink.lines);
    }
}

/// The connection of the jump host stops answering, and a new one works. The
/// step on `inner` finds that this connection is lost, not the machine
/// behind it, and opens both sessions again (sessions.md, section 6.3;
/// rnclang/runtime#238), also if `inner` was not open before.
#[test]
fn real_a_session_behind_a_jump_host_that_goes_quiet_recovers() {
    let server = server_or_skip!();
    let dir = Dir::new("behind");
    let known = dir.join("known_hosts");
    for (first, keep_alive) in [(1, 0), (1, 30), (0, 0)] {
        let forward = Forward::start(&server);
        let limit = Value::duration(3 * SECOND);
        let short = |mut row: Row| {
            row.retain(|(name, _)| *name != session_ssh::CONNECT_TIMEOUT);
            row.push((session_ssh::CONNECT_TIMEOUT, limit.clone()));
            row.push((
                session_ssh::KEEP_ALIVE,
                Value::duration(keep_alive * SECOND),
            ));
            row
        };
        let Step::Invoke(id) = exec_on(1, 4, &["id", "-un"]) else {
            unreachable!()
        };
        let id = id
            .arg("readOnly", lit(at(4), Value::TRUE))
            .unwrap()
            .policy(Policy::Attempts, lit(at(4), Value::int(4)));
        let mut sink = Lines::new();
        let port = forward.port;
        sink.on_first = Some(Box::new(move || forward.freeze()));
        let result = run_program(
            vec![
                ssh_row("jump"),
                ssh_row("inner").via(SessionAddr::Row {
                    outward: 0,
                    index: 0,
                }),
            ],
            vec![
                bind(0, 1, short(server.row("127.0.0.1", port, &known))),
                bind(1, 2, short(server.row("target", 22, &known))),
                exec_on(first, 3, &["true"]),
                Step::Invoke(id),
            ],
            &mut sink,
        );
        let row = format!("first step on {first}, keepAlive {keep_alive}s");
        assert_eq!(
            result.status,
            RunStatus::Success,
            "{row}: {:?} {:#?}",
            result.error,
            sink.lines
        );
        let lines = timeless(&sink.lines);
        let jumps = lines.iter().filter(|l| l.starts_with("opening jump"));
        assert_eq!(jumps.count(), 2, "{row}: {lines:#?}");
        // The loss is certain, so no further try goes through it.
        assert!(
            !lines.iter().any(|l| l.starts_with("waiting")),
            "{row}: {lines:#?}"
        );
    }
}

/// A machine behind the jump host that does not answer is `RCL5301`, and the
/// connection of the jump host stays.
#[test]
fn real_a_silent_machine_behind_a_jump_host_leaves_the_jump_host() {
    let server = server_or_skip!();
    let dir = Dir::new("silent");
    let known = dir.join("known_hosts");
    // An address for documentation (RFC 5737), which nothing has.
    let mut inner = server.row("192.0.2.1", 22, &known);
    inner.retain(|(name, _)| *name != session_ssh::CONNECT_TIMEOUT);
    inner.push((session_ssh::CONNECT_TIMEOUT, Value::duration(SECOND)));
    let Step::Invoke(id) = exec_on(1, 4, &["true"]) else {
        unreachable!()
    };
    let mut sink = Lines::new();
    let result = run_program(
        vec![
            ssh_row("jump"),
            ssh_row("inner").via(SessionAddr::Row {
                outward: 0,
                index: 0,
            }),
        ],
        vec![
            bind(0, 1, server.row(&server.host, server.port, &known)),
            bind(1, 2, inner),
            Step::Invoke(id.policy(Policy::AllowFail, lit(at(4), Value::TRUE))),
            exec_on(0, 5, &["id", "-un"]),
        ],
        &mut sink,
    );
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let host = &server.host;
    assert_eq!(
        timeless(&sink.lines),
        [
            format!("opening jump {host}"),
            "opening inner 192.0.2.1".to_owned(),
            "waiting inner 1s".to_owned(),
            "opening inner 192.0.2.1".to_owned(),
            "waiting inner 3s".to_owned(),
            "opening inner 192.0.2.1".to_owned(),
            "finished main.rcl:4:1 - ".to_owned(),
            format!("finished main.rcl:5:1 {host} rcl"),
            format!("closed jump {host}"),
        ]
    );
}

/// A session with `os: "darwin"` to the Linux machine of the server fails
/// with `RCL5307` when it opens, before any process of the scenario runs
/// there, and is not tried again (sessions.md, section 4.2).
#[test]
fn real_a_machine_of_another_system_is_found_before_any_process() {
    let server = server_or_skip!();
    let dir = Dir::new("system");
    let known = dir.join("known_hosts");
    let marker = format!("/tmp/rcl-ssh-system-{}", std::process::id());
    let mut row = server.row(&server.host, server.port, &known);
    row.push((session_ssh::OS, Value::str("darwin")));
    let mut sink = Lines::new();
    let result = run_program(
        vec![ssh_row("mac").profile("darwin", Some("Darwin"))],
        vec![bind(0, 1, row), exec_on(0, 2, &["touch", &marker])],
        &mut sink,
    );
    let error = result.error.expect("the machine of the server runs Linux");
    assert_eq!(error.code, Code::SYSTEM_MISMATCH, "{error:?}");
    for part in [
        server.host.as_str(),
        "Linux",
        "darwin",
        "Darwin",
        "setting os",
    ] {
        assert!(error.message.contains(part), "{part}: {}", error.message);
    }
    let host = &server.host;
    assert_eq!(
        sink.lines,
        [
            format!("0s opening mac {host}"),
            "finished main.rcl:2:1 - ".to_owned()
        ]
    );
    let connection = open(&server.settings(server.port, &known)).unwrap();
    let test = format!("if [ -e {marker} ]; then echo ran; else echo none; fi");
    assert_eq!(
        output(&machine(&connection), &["sh", "-c", &test]),
        "none\n"
    );
}

/// `reboot` restarts a real system: the step ends when the machine has
/// another boot id, and the sessions go on (operations.md, section 5.3).
/// A container has the boot id of its host, so this test needs the virtual
/// machine of `tests/ssh/vm.sh` and runs only with `RCL_TEST_SSH_REBOOT`.
#[test]
fn real_a_reboot_starts_the_system_again() {
    if std::env::var_os("RCL_TEST_SSH_REBOOT").is_none() {
        eprintln!("skipped: RCL_TEST_SSH_REBOOT is not set");
        return;
    }
    let server = server_or_skip!();
    let dir = Dir::new("reboot");
    let rows = vec![
        ssh_row("target"),
        SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(SessionAddr::Row {
            outward: 0,
            index: 0,
        }),
    ];
    let known = dir.join("known_hosts");
    let password = Value::str(&server.password);
    // /run is empty after a start of the system.
    let look = "cat /proc/sys/kernel/random/boot_id; ls /run/rcl-reboot 2>/dev/null || echo gone";
    let steps = vec![
        bind(0, 1, server.row(&server.host, server.port, &known)),
        bind(1, 2, vec![(session_sudo::PASSWORD, password)]),
        exec_on(1, 3, &["touch", "/run/rcl-reboot"]),
        exec_on(0, 4, &["sh", "-c", look]),
        Step::Invoke(
            Invocation::new(&REBOOT, at(5))
                .policy(Policy::Timeout, lit(at(5), Value::duration(300 * SECOND)))
                .target(SessionAddr::Row {
                    outward: 0,
                    index: 1,
                }),
        ),
        exec_on(0, 6, &["sh", "-c", look]),
        exec_on(1, 7, &["id", "-un"]),
    ];
    let mut sink = Lines::new();
    let start = Instant::now();
    let result = run_program(rows, steps, &mut sink);
    eprintln!("{:?}: {:#?}", start.elapsed(), sink.lines);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let output = |line: u32| -> Vec<String> {
        let prefix = format!("finished main.rcl:{line}:1 ");
        let line = sink.lines.iter().find_map(|l| l.strip_prefix(&prefix));
        let (_, output) = line.unwrap().split_once(' ').unwrap();
        output.lines().map(str::to_owned).collect()
    };
    let (before, after) = (output(4), output(6));
    assert_ne!(before[0], after[0], "the boot id");
    assert_eq!((&*before[1], &*after[1]), ("/run/rcl-reboot", "gone"));
    assert_eq!(output(7), ["root"]);
}

/// Twenty programs meet twenty new machines at the same moment: each has a
/// driver of its own and adds its line under the lock of the file.
#[test]
fn real_twenty_first_contacts_leave_twenty_whole_lines() {
    let server = server_or_skip!();
    let dir = Dir::new("twenty");
    let known = dir.join("known_hosts");
    let forwards: Vec<Forward> = (0..20).map(|_| Forward::start(&server)).collect();
    let barrier = Arc::new(Barrier::new(forwards.len()));
    let threads: Vec<_> = forwards
        .iter()
        .map(|forward| {
            let settings = server.settings(forward.port, &known);
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                open(&settings).map(|c| c.kernel().to_owned())
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap().unwrap(), "Linux");
    }
    let text = fs::read_to_string(&known).unwrap();
    let mut names: Vec<String> = Vec::new();
    for line in text.lines() {
        let (name, key) = line.split_once(' ').unwrap();
        assert!(known::Key::parse(key).is_some(), "{line}");
        names.push(name.to_owned());
    }
    names.sort();
    let mut want: Vec<String> = forwards
        .iter()
        .map(|f| known::name(&server.host, f.port))
        .collect();
    want.sort();
    assert_eq!(names, want);
}

/// A command whose output nobody reads does not hold up the other channels
/// of its connection.
#[test]
fn real_an_unread_channel_does_not_hold_up_the_connection() {
    let server = server_or_skip!();
    let dir = Dir::new("unread");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let command: Vec<String> = ["sh", "-c", "head -c 8000000 /dev/zero; sleep 300"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let unread = connection
        .start(&command, Box::new(std::io::empty()), &|| None)
        .unwrap();
    thread::sleep(Duration::from_secs(2));
    let start = Instant::now();
    assert_eq!(output(&machine(&connection), &["echo", "ok"]), "ok\n");
    assert!(start.elapsed() < HANG, "{:?}", start.elapsed());
    drop(unread);
}

/// The same for a command that takes much input before its output. russh
/// waits when the queue of a channel is full, and each new window for the
/// input takes a place in it. Without the queue in `host::ssh`, this test
/// stops the connection (rnclang/runtime#158).
#[test]
fn real_an_unread_channel_with_much_input_does_not_hold_up_the_connection() {
    let server = server_or_skip!();
    let dir = Dir::new("input");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let script = format!("head -c {LARGE} > /dev/null; echo done; sleep 300");
    let command = ["sh", "-c", &script].map(str::to_owned);
    let input = std::io::repeat(b'x').take(LARGE as u64);
    let unread = connection
        .start(&command, Box::new(input), &|| None)
        .unwrap();
    thread::sleep(Duration::from_secs(5));
    let start = Instant::now();
    assert_eq!(output(&machine(&connection), &["echo", "ok"]), "ok\n");
    assert!(start.elapsed() < HANG, "{:?}", start.elapsed());
    drop(unread);
}

/// Reads until the end, or until nothing comes for a moment. Gives the text
/// and whether the connection ended.
fn read_some(connection: &mut dyn rcl_rt::host::Connection) -> (String, bool) {
    let mut got = Vec::new();
    let mut buf = [0; 64];
    let end = Instant::now() + HANG;
    while Instant::now() < end {
        let start = Instant::now();
        match connection.read(&mut buf) {
            Ok(0) => return (String::from_utf8_lossy(&got).into_owned(), true),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "{e}");
                assert!(start.elapsed() < HANG, "a read waits for a moment only");
                if !got.is_empty() {
                    break;
                }
            }
        }
    }
    (String::from_utf8_lossy(&got).into_owned(), false)
}

/// Connections from the machine: to the ssh server on the machine itself, to
/// a port that refuses, and to a name that does not resolve.
#[test]
fn real_connections_from_the_machine_of_a_session() {
    let server = server_or_skip!();
    let dir = Dir::new("connect");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let sudo = Sudo::new(
        Arc::new(connection.clone()),
        "root",
        Some(server.password.as_bytes()),
        Duration::from_secs(10),
    )
    .unwrap();
    let limit = Duration::from_secs(20);
    for machine in [machine(&connection), Posix::new("sudo", Arc::new(sudo))] {
        let clock = SystemClock::new();
        let watch = Watch {
            clock: &clock,
            deadline: None,
        };
        // An operation asks the machine for its network.
        let Ok(Route::Session(machine)) = machine.network() else {
            panic!("the machine has no network of its own");
        };
        let mut stream = machine.connect("localhost", 22, limit, &watch).unwrap();
        // The server waits for the client now, so the read has to wait too.
        let (banner, ended) = read_some(&mut *stream);
        assert!(banner.starts_with("SSH-2.0-OpenSSH"), "{banner}");
        assert!(!ended);
        // It answers a line that is not of the protocol, and hangs up.
        stream.write_all(b"not ssh\r\n").unwrap();
        stream.flush().unwrap();
        assert!(read_some(&mut *stream).1 || read_some(&mut *stream).1);

        for (host, port) in [("localhost", 1), ("no-such-name.invalid", 22)] {
            let failure = machine.connect(host, port, limit, &watch).err().unwrap();
            assert_eq!(
                (failure.code, failure.progress),
                (Code::SERVER_UNREACHABLE, Progress::NotStarted),
                "{failure}"
            );
            assert!(!failure.message.contains(host), "{failure}");
        }

        clock.canceler().request();
        let failure = machine
            .connect("localhost", 22, limit, &watch)
            .err()
            .unwrap();
        assert_eq!(
            (failure.code, failure.progress),
            (Code::CANCELED, Progress::NotStarted)
        );
    }
}

/// The request reaches the machine after its time is over. The machine
/// connects all the same, and the connection then ends at once.
#[test]
fn real_a_connection_that_comes_too_late_is_closed() {
    let server = server_or_skip!();
    let gateway = std::env::var("RCL_TEST_SSH_GATEWAY").unwrap();
    let dir = Dir::new("late");
    let forward = Forward::start(&server);
    let connection = open(&server.settings(forward.port, &dir.join("known_hosts"))).unwrap();
    let machine = machine(&connection);
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    forward.freeze();
    let failure = machine
        .connect(&gateway, port, Duration::from_millis(200), &watch)
        .err()
        .unwrap();
    assert_eq!(failure.code, Code::SERVER_UNREACHABLE, "{failure}");
    forward.thaw();

    let until = Instant::now() + Duration::from_secs(20);
    let mut accepted = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) => assert!(Instant::now() < until, "no connection came: {e}"),
        }
        thread::sleep(Duration::from_millis(20));
    };
    accepted.set_nonblocking(false).unwrap();
    accepted
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    assert_eq!(accepted.read(&mut [0; 8]).unwrap(), 0);
}

/// The port 23 of the target has `AllowTcpForwarding no`.
#[test]
fn real_a_machine_that_forbids_forwarded_connections() {
    let server = server_or_skip!();
    let dir = Dir::new("forbids");
    let known = dir.join("known_hosts");
    let driver = Driver::new();
    let jump = open_with(&driver, &server.settings(server.port, &known), None).unwrap();
    let mut settings = server.settings(23, &known);
    settings.host = "target".to_owned();
    let machine = machine(&open_with(&driver, &settings, Some(&jump)).unwrap());
    assert_eq!(output(&machine, &["echo", "ok"]), "ok\n");
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let failure = machine
        .connect("localhost", 22, Duration::from_secs(20), &watch)
        .err()
        .unwrap();
    assert_eq!(
        (failure.code, failure.progress),
        (Code::FORWARDING_REFUSED, Progress::NotStarted),
        "{failure}"
    );
}

/// The certificate store of the machine belongs to root alone, and its ssh
/// server sets a proxy, which `sudo` takes away.
#[test]
fn real_the_network_settings_of_a_user_and_of_root() {
    let server = server_or_skip!();
    let dir = Dir::new("network");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let user = machine(&connection);
    let sudo = Sudo::new(
        Arc::new(connection.clone()),
        "root",
        Some(server.password.as_bytes()),
        Duration::from_secs(10),
    )
    .unwrap();
    let root = Posix::new("sudo", Arc::new(sudo));
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let proxy = ("https_proxy".to_owned(), "http://proxy.test:1".to_owned());
    let got = user.settings(&watch).unwrap();
    assert_eq!((got.variables, got.store), (vec![proxy], Vec::new()));
    let got = root.settings(&watch).unwrap();
    assert_eq!(got.variables, []);
    assert_eq!(got.store, b"the certificates of the test\n");
}

/// More calls at the same time than OpenSSH allows channels by default.
/// `tests/matrix` has the rules of the machines over ssh.
#[test]
fn real_twelve_calls_at_the_same_time() {
    let server = server_or_skip!();
    let dir = Dir::new("calls");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let posix = Arc::new(machine(&connection));
    let calls: Vec<_> = (0..12)
        .map(|i| {
            let posix = Arc::clone(&posix);
            thread::spawn(move || output(&*posix, &["sh", "-c", &format!("sleep 1; echo {i}")]))
        })
        .collect();
    for (i, call) in calls.into_iter().enumerate() {
        assert_eq!(call.join().unwrap(), format!("{i}\n"));
    }
}

// The copies to slow programs guard against a stall that russh 0.66 had
// (rnclang/runtime#181). It gave a channel new window as data came, and
// stopped reading the connection when nobody took the data of one channel.
// The target of a copy could then wait for ever for a message that came
// through the same connection. Since version 0.67 russh gives new window
// when the data is read, so a slow reader holds up only its own channel. If
// one of these tests stops at its deadline after an update of russh, the
// update brought the stall back.

/// The size of the file of a copy to a slow program: more than a channel
/// holds for its reader, and more than all the windows on the way.
const LARGE: usize = 64 << 20;

/// A file of [`LARGE`] bytes on `machine`, whose content is not one byte
/// again and again. Gives its path and its checksum.
fn large_file(machine: &dyn Machine, name: &str) -> (String, String) {
    let path = format!("/tmp/rcl-ssh-{name}-{}", std::process::id());
    let script = format!("yes {name} | head -c {LARGE} > '{path}' && cksum < '{path}'");
    let sum = output(machine, &["sh", "-c", &script]);
    (path, sum)
}

/// Copies the file at `path` of `from` into a program on `to` that reads
/// nothing for `wait` seconds, and checks what it got. The wait must be long
/// enough for everything on the way to fill up.
fn copy_to_a_slow_program(from: &dyn Machine, path: &str, sum: &str, to: &dyn Machine, wait: u32) {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 40 * SECOND),
    };
    let request = ExecRequest {
        cmd: vec![
            "sh".to_owned(),
            "-c".to_owned(),
            format!("sleep {wait}; cksum"),
        ],
        ..ExecRequest::default()
    };
    // A full disk would make the file shorter, and the test would then show
    // nothing.
    let (size, content) = from.open(path, &watch).unwrap();
    assert_eq!(size, LARGE as u64);
    let result = to
        .exec_from(&request, Source::Reader(content), &watch, &mut |_, _| {})
        .unwrap();
    assert_eq!((result.stopped, result.exit), (None, Exit::Code(0)));
    assert_eq!(String::from_utf8(result.stdout).unwrap(), sum);
}

fn remove(machine: &dyn Machine, path: &str) {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 40 * SECOND),
    };
    machine.remove(path, Removal::File, &watch).unwrap();
}

/// A copy between a user and root of one machine goes through one
/// connection, in both directions (rnclang/runtime#181).
#[test]
fn real_a_copy_to_a_slow_program_of_the_same_connection() {
    let server = server_or_skip!();
    let dir = Dir::new("same");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let user = machine(&connection);
    let sudo = Sudo::new(
        Arc::new(connection.clone()),
        "root",
        Some(server.password.as_bytes()),
        Duration::from_secs(10),
    )
    .unwrap();
    let root = Posix::new("sudo", Arc::new(sudo));
    let (path, sum) = large_file(&user, "same");
    copy_to_a_slow_program(&user, &path, &sum, &root, 3);
    copy_to_a_slow_program(&root, &path, &sum, &user, 3);
    remove(&user, &path);
}

/// Two machines behind one jump host share its connection. This copy did not
/// stop with russh 0.66 either: what could still come from a machine whose
/// connection waited was the window of its channel, and that fitted into the
/// queue of the jump host.
#[test]
fn real_a_copy_to_a_slow_program_behind_the_same_jump_host() {
    let server = server_or_skip!();
    let dir = Dir::new("behind");
    let known = dir.join("known_hosts");
    let driver = Driver::new();
    let jump = open_with(&driver, &server.settings(server.port, &known), None).unwrap();
    let mut settings = server.settings(22, &known);
    settings.host = "target".to_owned();
    let one = machine(&open_with(&driver, &settings, Some(&jump)).unwrap());
    let other = machine(&open_with(&driver, &settings, Some(&jump)).unwrap());
    let (path, sum) = large_file(&one, "behind");
    copy_to_a_slow_program(&one, &path, &sum, &other, 3);
    remove(&one, &path);
}

/// Two copies in opposite directions at the same time: the target of each
/// one needs the connection of the source of the other one.
#[test]
fn real_two_copies_to_slow_programs_in_opposite_directions() {
    let server = server_or_skip!();
    let dir = Dir::new("opposite");
    let settings = server.settings(server.port, &dir.join("known_hosts"));
    let one = machine(&open(&settings).unwrap());
    let other = machine(&open(&settings).unwrap());
    let (path, sum) = large_file(&one, "opposite");
    let both = Barrier::new(2);
    thread::scope(|scope| {
        for (from, to) in [(&one, &other), (&other, &one)] {
            let (path, sum, both) = (&path, &sum, &both);
            scope.spawn(move || {
                both.wait();
                copy_to_a_slow_program(from, path, sum, to, 3);
            });
        }
    });
    remove(&one, &path);
}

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

use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::posix::{Posix, Transport};
use rcl_rt::host::ssh::{Connection, Driver, Settings, Verify, known};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine, Progress, WriteRequest};
use zeroize::Zeroizing;

const SECOND: i64 = 1_000_000_000;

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
    driver.open(settings, via, &watch, &mut |_, _| {})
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

/// A port of 127.0.0.1 that nothing listens on.
fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Settings that need no server.
fn offline(host: &str, port: u16) -> Settings {
    let mut settings = Settings::new(host, "rcl", PathBuf::from("/nonexistent/known_hosts"));
    settings.port = port;
    settings.password = Some(Zeroizing::new(b"secret".to_vec()));
    settings.connect_timeout = Duration::from_millis(300);
    settings
}

#[test]
fn a_port_that_refuses_is_tried_three_times() {
    let settings = offline("127.0.0.1", closed_port());
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let mut waits = Vec::new();
    let start = Instant::now();
    let failure = Driver::new()
        .open(&settings, None, &watch, &mut |failure, wait| {
            waits.push((failure.code, wait));
        })
        .expect_err("nothing listens");
    let elapsed = start.elapsed();
    assert_eq!(failure.code, Code::HOST_UNREACHABLE, "{failure}");
    assert!(failure.message.contains("refuses"), "{failure}");
    assert_eq!(
        waits,
        [
            (Code::HOST_UNREACHABLE, Duration::from_secs(1)),
            (Code::HOST_UNREACHABLE, Duration::from_secs(3)),
        ]
    );
    assert!(elapsed >= Duration::from_secs(4), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
}

#[test]
fn a_name_that_does_not_resolve_and_a_deadline() {
    let mut settings = offline("rcl-test.invalid", 22);
    // A resolver answers for .invalid at once (RFC 6761); the time is for
    // a slow one.
    settings.connect_timeout = Duration::from_secs(2);
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 5 * SECOND / 2),
    };
    let mut first = None;
    let failure = Driver::new()
        .open(&settings, None, &watch, &mut |failure, _| {
            first.get_or_insert_with(|| failure.clone());
        })
        .expect_err("the name does not resolve");
    let first = first.expect("one try failed");
    assert_eq!(first.code, Code::HOST_UNREACHABLE, "{first}");
    assert!(first.message.contains("does not resolve"), "{first}");
    // A wait before a later try passes the deadline.
    assert_eq!(failure.code, Code::TIMEOUT, "{failure}");
    assert_eq!(failure.progress, Progress::NotStarted);
}

/// A machine that takes the connection and says nothing.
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
    let settings = offline("127.0.0.1", port);
    let clock = SystemClock::new();
    let canceler = clock.canceler();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let mut first = None;
    let failure = Driver::new()
        .open(&settings, None, &watch, &mut |failure, _| {
            first.get_or_insert_with(|| failure.clone());
            canceler.request();
        })
        .expect_err("the run was canceled");
    let first = first.expect("one try failed");
    assert_eq!(first.code, Code::HOST_UNREACHABLE, "{first}");
    assert!(first.message.contains("does not answer"), "{first}");
    assert_eq!(failure.code, Code::CANCELED, "{failure}");
}

#[test]
fn settings_that_cannot_work_fail_before_any_try() {
    let port = closed_port();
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
            let (_, offered) = failure.message.split_once(says).unwrap();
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
    streams: Arc<Mutex<Vec<TcpStream>>>,
    frozen: Arc<AtomicBool>,
}

impl Forward {
    fn start(server: &Server) -> Forward {
        Forward::on(TcpListener::bind("127.0.0.1:0").unwrap(), server)
    }

    fn on(listener: TcpListener, server: &Server) -> Forward {
        let port = listener.local_addr().unwrap().port();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let frozen = Arc::new(AtomicBool::new(false));
        let to = (server.host.clone(), server.port);
        {
            let streams = Arc::clone(&streams);
            let frozen = Arc::clone(&frozen);
            thread::spawn(move || {
                for client in listener.incoming().flatten() {
                    let Ok(upstream) = TcpStream::connect((to.0.as_str(), to.1)) else {
                        continue;
                    };
                    let mut all = streams.lock().unwrap();
                    all.push(client.try_clone().unwrap());
                    all.push(upstream.try_clone().unwrap());
                    for (from, into) in [
                        (client.try_clone().unwrap(), upstream.try_clone().unwrap()),
                        (upstream, client),
                    ] {
                        let frozen = Arc::clone(&frozen);
                        thread::spawn(move || pump(from, into, &frozen));
                    }
                }
            });
        }
        Forward {
            port,
            streams,
            frozen,
        }
    }

    /// Closes every connection in both directions.
    fn cut(&self) {
        for stream in self.streams.lock().unwrap().iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// Holds back what comes from now on, in both directions.
    fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// Passes on what was held back, and what comes from now on.
    fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
    }
}

fn pump(mut from: TcpStream, mut into: TcpStream, frozen: &AtomicBool) {
    let mut buf = [0; 16 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        while frozen.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        if into.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = into.shutdown(Shutdown::Write);
}

#[test]
fn real_a_connection_that_is_cut_during_a_command() {
    let server = server_or_skip!();
    let dir = Dir::new("cut");
    let forward = Forward::start(&server);
    let connection = open(&server.settings(forward.port, &dir.join("known_hosts"))).unwrap();
    let posix = machine(&connection);
    assert_eq!(output(&posix, &["echo", "up"]), "up\n");
    let start = Instant::now();
    let cutter = thread::spawn(move || {
        thread::sleep(Duration::from_secs(2));
        forward.cut();
        forward
    });
    let result = run(&posix, &["sleep", "30"], 60).unwrap();
    let _forward = cutter.join().unwrap();
    assert_eq!(result.stopped, Some(Code::CONNECTION_LOST));
    assert_eq!(result.exit, Exit::Unknown);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    let until = Instant::now() + Duration::from_secs(5);
    while !connection.is_closed() {
        assert!(Instant::now() < until, "the connection stays open");
        thread::sleep(Duration::from_millis(20));
    }
    let failure = run(&posix, &["true"], 10).expect_err("the connection is lost");
    assert_eq!(failure.code, Code::CONNECTION_LOST, "{failure}");
    assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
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
    let start = Instant::now();
    let freezer = thread::spawn(move || {
        thread::sleep(Duration::from_secs(1));
        forward.freeze();
        forward
    });
    let result = run(&posix, &["sleep", "30"], 60).unwrap();
    let _forward = freezer.join().unwrap();
    assert_eq!(result.stopped, Some(Code::CONNECTION_LOST));
    // One second, then three checks one second apart without an answer.
    assert!(
        start.elapsed() < Duration::from_secs(12),
        "{:?}",
        start.elapsed()
    );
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
    settings.connect_timeout = Duration::from_secs(30);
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
        let watch = Watch {
            clock: &clock,
            deadline: (call > 0).then(|| clock.elapsed() + SECOND / 10),
        };
        let want = if call > 0 {
            Code::TIMEOUT
        } else {
            clock.canceler().request();
            Code::CANCELED
        };
        let failure = posix
            .exec(&request, &watch, &mut |_, _| {})
            .expect_err("the call ended");
        assert_eq!(failure.code, want, "{failure}");
        assert_eq!(failure.progress, Progress::NotStarted, "{failure}");
    }
    forward.thaw();
    assert_eq!(output(&posix, &["echo", "back"]), "back\n");
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
}

/// The machine starts to listen two seconds after the first try. The second
/// try, one second after the first, is refused; the third, three seconds
/// after the second, gets in.
#[test]
fn real_a_server_that_starts_late_is_reached_by_the_third_try() {
    let server = server_or_skip!();
    let dir = Dir::new("late");
    let port = closed_port();
    let start = Instant::now();
    let (host, server_port) = (server.host.clone(), server.port);
    let late = thread::spawn(move || {
        thread::sleep(Duration::from_secs(2));
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        Forward::on(
            listener,
            &Server {
                host,
                port: server_port,
                keys: PathBuf::new(),
                password: String::new(),
            },
        )
    });
    let mut settings = server.settings(port, &dir.join("known_hosts"));
    settings.connect_timeout = Duration::from_secs(5);
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let mut tries = Vec::new();
    let connection = Driver::new()
        .open(&settings, None, &watch, &mut |failure, wait| {
            tries.push((start.elapsed(), failure.clone(), wait));
        })
        .unwrap();
    let opened = start.elapsed();
    let _forward = late.join().unwrap();
    assert_eq!(connection.kernel(), "Linux");
    assert_eq!(tries.len(), 2, "{tries:?}");
    for (_, failure, _) in &tries {
        assert_eq!(failure.code, Code::HOST_UNREACHABLE, "{failure}");
        assert!(failure.message.contains("refuses"), "{failure}");
    }
    assert!(tries[0].0 < Duration::from_millis(500), "{tries:?}");
    assert_eq!(tries[0].2, Duration::from_secs(1));
    assert!(tries[1].0 >= Duration::from_secs(1), "{tries:?}");
    assert!(tries[1].0 < Duration::from_millis(1500), "{tries:?}");
    assert_eq!(tries[1].2, Duration::from_secs(3));
    assert!(opened >= Duration::from_secs(4), "{opened:?}");
    assert!(opened < Duration::from_secs(6), "{opened:?}");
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

/// A command whose output nobody reads does not hold up the other
/// channels of its connection: russh waits for the queue of each channel.
#[test]
fn real_an_unread_channel_does_not_hold_up_the_connection() {
    let server = server_or_skip!();
    let dir = Dir::new("unread");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let command: Vec<String> = ["sh", "-c", "head -c 8000000 /dev/zero; sleep 60"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let unread = connection
        .start(&command, Box::new(std::io::empty()), &|| None)
        .unwrap();
    thread::sleep(Duration::from_secs(2));
    let start = Instant::now();
    assert_eq!(output(&machine(&connection), &["echo", "ok"]), "ok\n");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
    drop(unread);
}

#[test]
fn real_posix_and_sudo_over_ssh() {
    let server = server_or_skip!();
    let dir = Dir::new("posix");
    let connection = open(&server.settings(server.port, &dir.join("known_hosts"))).unwrap();
    let posix = machine(&connection);
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + 30 * SECOND),
    };
    let path = format!("/tmp/rcl-ssh-{}", std::process::id());
    let content = b"line one\nline two\n".to_vec();
    let written = posix
        .write(
            &WriteRequest {
                path: path.clone(),
                content: Some(content.clone()),
                ..WriteRequest::default()
            },
            &watch,
        )
        .unwrap();
    assert!(written.changed);
    let mut read = Vec::new();
    posix.read(&path).unwrap().read_to_end(&mut read).unwrap();
    assert_eq!(read, content);
    assert_eq!(posix.stat(&path).unwrap().unwrap().size, 18);

    // More calls at the same time than OpenSSH allows channels by default.
    let posix = Arc::new(posix);
    let calls: Vec<_> = (0..12)
        .map(|i| {
            let posix = Arc::clone(&posix);
            thread::spawn(move || output(&*posix, &["sh", "-c", &format!("sleep 1; echo {i}")]))
        })
        .collect();
    for (i, call) in calls.into_iter().enumerate() {
        assert_eq!(call.join().unwrap(), format!("{i}\n"));
    }

    let sudo = Sudo::new(
        Arc::new(connection.clone()),
        "root",
        Some(server.password.as_bytes()),
        Duration::from_secs(10),
    )
    .unwrap();
    sudo.test(&watch).unwrap();
    let root = Posix::new("sudo", Arc::new(sudo));
    assert_eq!(output(&root, &["id", "-u"]), "0\n");
    assert!(posix.remove(&path, rcl_rt::host::Removal::File).unwrap());
}

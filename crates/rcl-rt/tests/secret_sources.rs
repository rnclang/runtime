//! A built program gets a secret through `--secret-fd` or `--secret-env`,
//! removes the variables that give secrets from the environment of its
//! processes, and turns off its core dumps (secrets.md, section 8;
//! design/runtime.md, section 8). A signal that ends it at the question for
//! a secret leaves the terminal as it was. The processes of a scenario have
//! no terminal at all.
//!
//! The test runs itself as the program: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step
//! writes what its process sees into a directory. The file has no test
//! harness, because the program changes its own environment while it has
//! one thread.

use std::ffi::OsString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use rcl_rt::Pos;
use rcl_rt::cli::Parameter;
use rcl_rt::engine::{Expr, Invocation, Level, Param, Part, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::host::local::Local;
use rcl_rt::op::{EXEC, PROMPT_SECRET};
use rcl_rt::value::{Type, Value};

const SCRIPT: &str =
    "printf %s \"$TOKEN\" > \"$1/token\"; env > \"$1/env\"; ulimit -c > \"$1/core\"";

/// The argument that makes the program one without a secret parameter.
const WITHOUT: &str = "--without-secret";

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    match args.get(1).and_then(|a| a.to_str()) {
        Some("--program") => std::process::exit(program(&args[2], &args[3..])),
        Some("--blocked") => {
            // SAFETY: a zeroed sigset_t is a valid value for sigemptyset to
            // fill, and the set lives for the calls.
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&raw mut set);
                libc::sigaddset(&raw mut set, libc::SIGTSTP);
                libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
            }
            std::process::exit(program(&args[2], &args[3..]))
        }
        Some("--prompt") => std::process::exit(prompt()),
        Some("--asks") => std::process::exit(asks(&args[2])),
        _ => {}
    }
    // A program that waits for ever at its question fails the test.
    // SAFETY: alarm(2) takes a number and touches no memory.
    unsafe { libc::alarm(120) };
    a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does();
    println!("test a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does ... ok");
    a_variable_that_gave_a_secret_reaches_no_process();
    println!("test a_variable_that_gave_a_secret_reaches_no_process ... ok");
    every_program_turns_off_its_core_dumps();
    println!("test every_program_turns_off_its_core_dumps ... ok");
    a_signal_at_the_question_leaves_the_terminal_as_it_was();
    println!("test a_signal_at_the_question_leaves_the_terminal_as_it_was ... ok");
    a_process_that_asks_on_the_terminal_does_not_wait();
    println!("test a_process_that_asks_on_the_terminal_does_not_wait ... ok");
}

/// Whether the system writes no core dump of this process.
fn has_no_core_dumps() -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl(2) with PR_GET_DUMPABLE takes no argument.
        (unsafe { libc::prctl(libc::PR_GET_DUMPABLE) }) == 0
    }
    #[cfg(not(target_os = "linux"))]
    {
        core_limit().rlim_cur == 0
    }
}

fn core_limit() -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit(2) writes the structure, which lives for the call.
    let status = unsafe { libc::getrlimit(libc::RLIMIT_CORE, &raw mut limit) };
    assert_eq!(status, 0);
    limit
}

/// A directory for what the process of the program writes.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-secret-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    dir
}

/// This binary as the program that writes into `dir`.
fn command(dir: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env("RUNCIL_HISTORY", "off")
        .arg("--program")
        .arg(dir);
    command
}

/// `exec ["sh", "-c", SCRIPT, "sh", dir]` with the secret `token` in `env`,
/// or without a secret after [`WITHOUT`]. Then it writes whether it has core
/// dumps itself.
fn program(dir: &OsString, argv: &[OsString]) -> i32 {
    let (secret, argv) = match argv.split_first() {
        Some((first, rest)) if first == WITHOUT => (false, rest),
        _ => (true, argv),
    };
    let dumps = Path::new(dir).join("dumps");
    let dir = dir.to_str().unwrap().to_owned();
    let cmd = Value::list(
        ["sh", "-c", SCRIPT, "sh", &dir]
            .into_iter()
            .map(Value::str)
            .collect(),
    );
    let env = Expr::new(Pos(2), |_, frame| {
        Ok(Value::map(vec![(Value::str("TOKEN"), frame.get(1, 0).clone())]).unwrap())
    })
    .level(Level::Sensitive);
    let mut exec = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(1), move |_, _| Ok(cmd.clone())))
        .unwrap();
    let mut scenario_params = vec![];
    let mut params = vec![];
    if secret {
        exec = exec
            .arg("env", env)
            .unwrap()
            .parts(vec![Part::Key("TOKEN".to_owned())]);
        scenario_params.push(Param::secret("token", 0));
        params.push(Parameter::secret("token", Type::String));
    }
    let program = Program {
        positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: scenario_params,
            seq: Sequence::new(1, vec![Step::Invoke(exec)]),
        },
    };
    let status = rcl_rt::cli::main(
        "secrets",
        &program,
        &Sources::default(),
        &params,
        argv,
        &Local,
    );
    std::fs::write(dumps, if has_no_core_dumps() { "off" } else { "on" }).unwrap();
    status
}

/// `exec` of a program that asks a question on the terminal, as `ssh` and
/// `sudo` do. It writes into `dir` whether there is one.
fn asks(dir: &OsString) -> i32 {
    const ASK: &str = "if (read -r x </dev/tty) 2>/dev/null; then echo asked; \
                       else echo no terminal; fi >\"$1/asked\"";
    let dir = dir.to_str().unwrap();
    let cmd = Value::list(["sh", "-c", ASK, "sh", dir].map(Value::str).into());
    let exec = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(0), move |_, _| Ok(cmd.clone())))
        .unwrap();
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(exec)]),
        },
    };
    rcl_rt::cli::main("asks", &program, &Sources::default(), &[], &[], &Local)
}

/// `prompt.secret text: "Secret token"`.
fn prompt() -> i32 {
    let ask = Invocation::new(&PROMPT_SECRET, Pos(0))
        .arg(
            "text",
            Expr::new(Pos(0), |_, _| Ok(Value::str("Secret token"))),
        )
        .unwrap();
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(ask)]),
        },
    };
    rcl_rt::cli::main("prompt", &program, &Sources::default(), &[], &[], &Local)
}

fn a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does() {
    let dir = scratch("fd");
    let mut fds = [0; 2];
    // SAFETY: pipe(2) fills the array of two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: both descriptors are open and owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    std::fs::File::from(write).write_all_and_close(b"from-the-descriptor\n");

    let read_fd = read.as_raw_fd();
    let mut command = command(&dir);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RUNCIL_HISTORY", "off")
        .env("VAULT_TOKEN", "test-token")
        .env("VAULT_SECRET_ID", "test-id")
        .env("VAULT_NAMESPACE", "test-space")
        .args(["--secret-fd", "token=3"])
        .env("RUNCIL_SECRET_token", "the-variable-loses")
        .env("RUNCIL_SECRET_other", "never-passed-on");
    // SAFETY: dup2(2) is async-signal-safe; it puts the read end of the
    // pipe at descriptor 3 of the child, without close-on-exec.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_fd, 3) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output().unwrap();
    drop(read);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("from-the-descriptor"), "{stderr}");

    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("token"), "from-the-descriptor");
    let env = read("env");
    assert!(env.contains("TOKEN=from-the-descriptor"), "{env}");
    assert!(!env.contains("RUNCIL_SECRET_"), "{env}");
    assert!(!env.contains("VAULT_TOKEN="));
    assert!(!env.contains("VAULT_SECRET_ID="));
    assert!(env.contains("VAULT_NAMESPACE=test-space"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The variable that `--secret-env` names is not passed on. A process gets
/// the value where the scenario writes it into `env`.
fn a_variable_that_gave_a_secret_reaches_no_process() {
    let dir = scratch("env");
    let output = command(&dir)
        .args(["--secret-env", "token=RCL_TEST_TOKEN"])
        .env("RCL_TEST_TOKEN", "from-the-variable")
        .env("RCL_TEST_OTHER", "passed-on")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("token"), "from-the-variable");
    let env = read("env");
    assert!(!env.contains("RCL_TEST_TOKEN"), "{env}");
    assert!(env.contains("RCL_TEST_OTHER=passed-on"), "{env}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program without a secret parameter can hold a secret too, such as the
/// output of `random.string`.
fn every_program_turns_off_its_core_dumps() {
    for with_secret in [true, false] {
        let dir = scratch("core");
        let mut command = command(&dir);
        if with_secret {
            command
                .args(["--secret-env", "token=RCL_TEST_TOKEN"])
                .env("RCL_TEST_TOKEN", "x");
        } else {
            command.arg(WITHOUT);
        }
        let hard = core_limit().rlim_max;
        // SAFETY: setrlimit(2) is async-signal-safe and reads a structure
        // of the closure.
        unsafe {
            command.pre_exec(move || {
                let limit = libc::rlimit {
                    rlim_cur: hard,
                    rlim_max: hard,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &raw const limit) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("dumps"), "off", "with a secret: {with_secret}");
        // The processes of the scenario keep their core dumps on Linux.
        if cfg!(target_os = "linux") && hard == libc::RLIM_INFINITY {
            assert_eq!(read("core").trim(), "unlimited");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A shell runs the program on a new terminal, a person presses a key at the
/// question, and the shell writes how the program ended and the settings of
/// the terminal. A key that does not end the program gives a second question.
/// Inside a run, the key cancels the run.
fn a_signal_at_the_question_leaves_the_terminal_as_it_was() {
    let rows = [
        ("Ctrl-C", "--program", &["\x03"][..], "ended 130"),
        ("Ctrl-\\", "--program", &["\x1c"], "ended 131"),
        // The shell of the test has no job control, so nothing stops.
        (
            "Ctrl-Z and an answer",
            "--program",
            &["\x1a", "typed\n"],
            "ended 0",
        ),
        // The program was started with the signal blocked, so it does not
        // act, and the question is not asked again.
        (
            "a blocked Ctrl-Z and an answer",
            "--blocked",
            &["\x1atyped\n"],
            "ended 0",
        ),
        ("Ctrl-C in a run", "--prompt", &["\x03"], "ended 1"),
    ];
    for (row, program, keys, want) in rows {
        let dir = scratch("tty");
        let (mut master, mut child) = shell(row, program, &dir);

        let mut shown = String::new();
        for (asked, key) in keys.iter().enumerate() {
            while shown.matches("Secret token: ").count() <= asked {
                assert!(show(&mut master, &mut shown), "{row}: {shown}");
            }
            std::io::Write::write_all(&mut master, key.as_bytes()).unwrap();
        }
        while show(&mut master, &mut shown) {}
        child.wait().unwrap();

        assert!(shown.contains(want), "{row}: {shown}");
        assert!(!shown.contains("typed"), "{row}: {shown}");
        let words: Vec<&str> = shown.split([' ', ';', '\r', '\n']).collect();
        assert!(words.contains(&"echo"), "{row}: {shown}");
        assert!(words.contains(&"-echonl"), "{row}: {shown}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A process of `exec` cannot open the terminal of the program. In a group
/// of its own and in the same session, the system would stop it at the read.
fn a_process_that_asks_on_the_terminal_does_not_wait() {
    let dir = scratch("asks");
    let (mut master, mut child) = shell("asks", "--asks", &dir);
    let mut shown = String::new();
    while show(&mut master, &mut shown) {}
    child.wait().unwrap();
    assert!(shown.contains("ended 0"), "{shown}");
    let asked = std::fs::read_to_string(dir.join("asked")).unwrap();
    assert_eq!(asked, "no terminal\n", "{shown}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Starts a shell that runs this binary with the option `program` on a new
/// terminal. Gives the end of the person, and the shell.
///
/// The shell leads a new session, which gets the terminal. A kernel refuses
/// that with EPERM if the terminal belongs to another session, so if another
/// process took it first. Then the shell gets another terminal.
fn shell(row: &str, program: &str, dir: &Path) -> (std::fs::File, Child) {
    for _ in 0..10 {
        let (master, slave) = terminal();
        let (mut failed, report) = std::io::pipe().unwrap();
        let mut shell = Command::new("sh");
        shell
            // The shell itself goes on after the signals of the terminal.
            .args([
                "-c",
                "trap : INT QUIT; \"$@\"; echo \"ended $?\"; stty -a",
                "sh",
            ])
            .arg(std::env::current_exe().unwrap())
            .arg(program)
            .arg(dir)
            .env("RUNCIL_HISTORY", "off")
            .env_remove("RUNCIL_SECRET_token")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // SAFETY: setsid(2), ioctl(2) and write(2) are async-signal-safe.
        // The new session gets the terminal of its standard input.
        unsafe {
            shell.pre_exec(move || {
                let call = if libc::setsid() == -1 {
                    "setsid"
                } else if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    "TIOCSCTTY"
                } else {
                    return Ok(());
                };
                let error = std::io::Error::last_os_error();
                libc::write(report.as_raw_fd(), call.as_ptr().cast(), call.len());
                Err(error)
            });
        }
        let started = shell.spawn();
        // The ends of the terminal and of the pipe that the command holds.
        drop(shell);
        let error = match started {
            Ok(child) => return (master, child),
            Err(error) => error,
        };
        let mut call = String::new();
        std::io::Read::read_to_string(&mut failed, &mut call).unwrap();
        // SAFETY: tcgetsid(3) only asks for the session of the terminal.
        let owner = unsafe { libc::tcgetsid(slave.as_raw_fd()) };
        let what = format!("{row}: {call}: {error}; the session of the terminal is {owner}");
        assert!(
            call == "TIOCSCTTY" && error.raw_os_error() == Some(libc::EPERM),
            "{what}"
        );
        println!("{what}");
    }
    panic!("{row}: every new terminal belongs to another session");
}

/// A new terminal: the end of the person, and the end of the program.
fn terminal() -> (std::fs::File, std::fs::File) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty(3) writes two descriptors; the name, the settings and
    // the size are null, so it reads and writes nothing else.
    let status = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: openpty gave both descriptors, and nothing else owns them.
    unsafe {
        (
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        )
    }
}

/// Adds to `shown` what the terminal shows next. False when no program has
/// the terminal any more: Linux says so with an error.
fn show(master: &mut std::fs::File, shown: &mut String) -> bool {
    let mut buf = [0; 1024];
    match std::io::Read::read(master, &mut buf) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            shown.push_str(&String::from_utf8_lossy(&buf[..n]));
            true
        }
    }
}

trait WriteAll {
    fn write_all_and_close(self, bytes: &[u8]);
}

impl WriteAll for std::fs::File {
    fn write_all_and_close(mut self, bytes: &[u8]) {
        std::io::Write::write_all(&mut self, bytes).unwrap();
    }
}

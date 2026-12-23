//! A built program gets a secret through `--secret-fd` or `--secret-env`,
//! removes the variables that give secrets from the environment of its
//! processes, and turns off its core dumps (secrets.md, section 8;
//! design/runtime.md, section 8).
//!
//! The test runs itself as the program: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step
//! writes what its process sees into a directory. The file has no test
//! harness, because the program changes its own environment while it has
//! one thread.

use std::ffi::OsString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rcl_rt::Pos;
use rcl_rt::cli::Parameter;
use rcl_rt::engine::{Expr, Invocation, Level, Param, Part, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::host::local::Local;
use rcl_rt::op::EXEC;
use rcl_rt::value::{Type, Value};

const SCRIPT: &str =
    "printf %s \"$TOKEN\" > \"$1/token\"; env > \"$1/env\"; ulimit -c > \"$1/core\"";

/// The argument that makes the program one without a secret parameter.
const WITHOUT: &str = "--without-secret";

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        std::process::exit(program(&args[2], &args[3..]));
    }
    a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does();
    println!("test a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does ... ok");
    a_variable_that_gave_a_secret_reaches_no_process();
    println!("test a_variable_that_gave_a_secret_reaches_no_process ... ok");
    every_program_turns_off_its_core_dumps();
    println!("test every_program_turns_off_its_core_dumps ... ok");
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

fn a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does() {
    let dir = scratch("fd");
    let mut fds = [0; 2];
    // SAFETY: pipe(2) fills the array of two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: both descriptors are open and owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    std::fs::File::from(write).write_all_and_close(b"from-the-descriptor\n");

    let read_fd = std::os::fd::AsRawFd::as_raw_fd(&read);
    let mut command = command(&dir);
    command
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

trait WriteAll {
    fn write_all_and_close(self, bytes: &[u8]);
}

impl WriteAll for std::fs::File {
    fn write_all_and_close(mut self, bytes: &[u8]) {
        std::io::Write::write_all(&mut self, bytes).unwrap();
    }
}

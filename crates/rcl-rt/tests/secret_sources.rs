//! A built program gets a secret through `--secret-fd`, removes the
//! variables `RUNCIL_SECRET_…` from the environment of its processes, and
//! turns off core dumps (secrets.md, section 8; design/runtime.md, section
//! 8).
//!
//! The test runs itself as the program: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step
//! writes what its process sees into a directory. The file has no test
//! harness, because the program changes its own environment while it has
//! one thread.

use std::ffi::OsString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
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

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        std::process::exit(program(&args[2], &args[3..]));
    }
    a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does();
    println!("test a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does ... ok");
}

/// `exec ["sh", "-c", SCRIPT, "sh", dir]` with the secret `token` in `env`.
fn program(dir: &OsString, argv: &[OsString]) -> i32 {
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
    let exec = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(1), move |_, _| Ok(cmd.clone())))
        .unwrap()
        .arg("env", env)
        .unwrap()
        .parts(vec![Part::Key("TOKEN".to_owned())]);
    let program = Program {
        positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![Param::secret("token", 0)],
            seq: Sequence::new(1, vec![Step::Invoke(exec)]),
        },
    };
    let params = [Parameter::secret("token", Type::String)];
    rcl_rt::cli::main(
        "secrets",
        &program,
        &Sources::default(),
        &params,
        argv,
        &Local,
    )
}

fn a_secret_from_a_descriptor_reaches_the_process_and_no_variable_does() {
    let dir = std::env::temp_dir().join(format!("rcl-secret-fd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();

    let mut fds = [0; 2];
    // SAFETY: pipe(2) fills the array of two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: both descriptors are open and owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    std::fs::File::from(write).write_all_and_close(b"from-the-descriptor\n");

    let read_fd = std::os::fd::AsRawFd::as_raw_fd(&read);
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env("RUNCIL_HISTORY", "off")
        .arg("--program")
        .arg(&dir)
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

    let read = |name: &str| std::fs::read_to_string(Path::new(&dir).join(name)).unwrap();
    assert_eq!(read("token"), "from-the-descriptor");
    let env = read("env");
    assert!(env.contains("TOKEN=from-the-descriptor"), "{env}");
    assert!(!env.contains("RUNCIL_SECRET_"), "{env}");
    assert_eq!(read("core").trim(), "0");
    std::fs::remove_dir_all(&dir).unwrap();
}

trait WriteAll {
    fn write_all_and_close(self, bytes: &[u8]);
}

impl WriteAll for std::fs::File {
    fn write_all_and_close(mut self, bytes: &[u8]) {
        std::io::Write::write_all(&mut self, bytes).unwrap();
    }
}

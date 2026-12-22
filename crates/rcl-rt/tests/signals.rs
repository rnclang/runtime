//! A signal to a program cancels its run, and the program ends the
//! processes that it started (tool.md, "Cancellation"; execution.md,
//! section 8).
//!
//! The test runs itself as the program, because the signal thread must
//! start while the program has one thread: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step runs
//! `sleep 60` in a child. The file has no test harness for that reason.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rcl_rt::Pos;
use rcl_rt::engine::{Expr, Invocation, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::op::EXEC;
use rcl_rt::value::Value;

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        std::process::exit(program(Path::new(&args[2])));
    }
    a_signal_cancels_the_run_and_ends_its_processes();
    println!("test a_signal_cancels_the_run_and_ends_its_processes ... ok");
}

/// Runs `sh -c 'echo $$ > pidfile; exec sleep 60'` as the one step of a
/// scenario.
fn program(pidfile: &Path) -> i32 {
    let line = format!("echo $$ > '{}'; exec sleep 60", pidfile.display());
    let cmd = Value::list(vec![Value::str("sh"), Value::str("-c"), Value::str(&line)]);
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
    rcl_rt::cli::main("signals", &program, &[], &[])
}

fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: the signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn a_signal_cancels_the_run_and_ends_its_processes() {
    let pidfile = std::env::temp_dir().join(format!("rcl-signals-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--program")
        .arg(&pidfile)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let sleep = loop {
        if let Ok(text) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = text.trim().parse::<libc::pid_t>()
        {
            break pid;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no process id");
        std::thread::sleep(Duration::from_millis(10));
    };
    let program = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: kill(2) takes plain integers.
    assert_eq!(unsafe { libc::kill(program, libc::SIGINT) }, 0);
    let signaled = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if signaled.elapsed() > Duration::from_secs(1) {
            let _ = child.kill();
            panic!("the program still runs one second after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut progress = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut progress).unwrap();
    assert_eq!(status.code(), Some(1), "{progress}");
    assert!(progress.contains("RCL5004"), "{progress}");
    assert!(!alive(sleep), "sleep {sleep} is still there");
    let _ = std::fs::remove_file(&pidfile);
}

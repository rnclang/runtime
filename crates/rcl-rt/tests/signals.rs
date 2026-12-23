//! A signal to a program cancels its run, and the program ends the
//! processes that it started (tool.md, "Cancellation"; execution.md,
//! section 8).
//!
//! The test runs itself as the program, because the signal thread must
//! start while the program has one thread: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step runs
//! `sleep 300` in a child, and with `--arguments` it runs it with a file of
//! arguments that nobody writes. With `--pipes` it is a program whose
//! outputs nobody reads. The file has no test harness for that reason.

use std::ffi::OsString;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rcl_rt::Pos;
use rcl_rt::engine::{Expr, Invocation, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::host::local::Local;
use rcl_rt::op::EXEC;
use rcl_rt::value::Value;

/// Longer than any call of these tests takes on a slow machine, and shorter
/// than what they wait for without an end: only a hang reaches it.
const HANG: Duration = Duration::from_secs(60);

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        std::process::exit(program(Path::new(&args[2]), &[]));
    }
    if args.get(1).is_some_and(|a| a == "--arguments") {
        let argv = [OsString::from("--args-file"), args[2].clone()];
        std::process::exit(program(Path::new("/nonexistent"), &argv));
    }
    if args.get(1).is_some_and(|a| a == "--pipes") {
        std::process::exit(piped(&args[2], &args[3..]));
    }
    a_run_goes_on_when_nobody_reads_its_outputs();
    println!("test a_run_goes_on_when_nobody_reads_its_outputs ... ok");
    a_signal_cancels_the_run_and_ends_its_processes();
    println!("test a_signal_cancels_the_run_and_ends_its_processes ... ok");
    a_signal_ends_a_program_that_waits_for_its_arguments();
    println!("test a_signal_ends_a_program_that_waits_for_its_arguments ... ok");
}

/// Runs `sh -c 'echo $$ > pidfile; exec sleep 300'` as the one step of a
/// scenario.
fn program(pidfile: &Path, argv: &[OsString]) -> i32 {
    let line = format!("echo $$ > '{}'; exec sleep 300", pidfile.display());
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
    rcl_rt::cli::main("signals", &program, &Sources::default(), &[], argv, &Local)
}

/// Runs a scenario with an output whose hook `always` writes to the file
/// `mark` how `SIGPIPE` ended a process.
fn piped(mark: &OsString, argv: &[OsString]) -> i32 {
    // SAFETY: SIG_DFL is the handler of the system, and the program has one
    // thread. The start code of Rust ignores the signal; the `main` of a
    // built program is not one of Rust, so it has the default action.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let exec = |line: &str| {
        let cmd = Value::list(vec![Value::str("sh"), Value::str("-c"), Value::str(line)]);
        let exec = Invocation::new(&EXEC, Pos(0))
            .arg("cmd", Expr::new(Pos(0), move |_, _| Ok(cmd.clone())))
            .unwrap();
        Arc::new(Sequence::new(0, vec![Step::Invoke(exec)]))
    };
    let killed = format!("sh -c 'kill -PIPE $$'; echo $? > '{}'", mark.display());
    let group = Invocation::group(exec("exit 0"), Pos(0)).always(exec(&killed));
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(group)])
                .output(Expr::new(Pos(0), |_, _| Ok(Value::str("done")))),
        },
    };
    rcl_rt::cli::main("signals", &program, &Sources::default(), &[], argv, &Local)
}

/// A pipe without a reader is no signal to cancel, so the run goes on
/// without the output, and its hooks run (execution.md, section 4). The
/// processes of the run have the default action for `SIGPIPE`.
fn a_run_goes_on_when_nobody_reads_its_outputs() {
    let mark = std::env::temp_dir().join(format!("rcl-signals-pipe-{}", std::process::id()));
    let closed = || Stdio::from(std::io::pipe().unwrap().1);
    let rows: [(&[&str], bool); 4] = [
        (&[], true),
        (&["--events", "json"], true),
        (&["--dry-run"], false),
        (&["--help"], false),
    ];
    for (argv, runs) in rows {
        let _ = std::fs::remove_file(&mark);
        let status = Command::new(std::env::current_exe().unwrap())
            .env("RUNCIL_HISTORY", "off")
            .arg("--pipes")
            .arg(&mark)
            .args(argv)
            .stdout(closed())
            .stderr(closed())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(0), "{argv:?}: {status:?}");
        let ended = std::fs::read_to_string(&mark).ok();
        let sigpipe = format!("{}\n", 128 + libc::SIGPIPE);
        assert_eq!(ended, runs.then_some(sigpipe), "{argv:?}: the hook");
    }
    let _ = std::fs::remove_file(&mark);
}

fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: the signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn a_signal_cancels_the_run_and_ends_its_processes() {
    let pidfile = std::env::temp_dir().join(format!("rcl-signals-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env("RUNCIL_HISTORY", "off")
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
        assert!(start.elapsed() < HANG, "no process id");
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
        if signaled.elapsed() > HANG {
            let _ = child.kill();
            panic!("the program still runs after SIGINT");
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

/// The signals keep their default action until the arguments are bound,
/// so a program that waits for a file of arguments still ends on SIGINT.
fn a_signal_ends_a_program_that_waits_for_its_arguments() {
    let fifo = std::env::temp_dir().join(format!("rcl-signals-fifo-{}", std::process::id()));
    let _ = std::fs::remove_file(&fifo);
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the path is a valid C string.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env("RUNCIL_HISTORY", "off")
        .arg("--arguments")
        .arg(&fifo)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The pipe opens for writing, without a wait for a reader, only when the
    // program has it open. The program then waits for its content.
    let start = Instant::now();
    let _writer = loop {
        let pipe = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo);
        match pipe {
            Ok(pipe) => break pipe,
            Err(e) => assert!(start.elapsed() < HANG, "nobody reads the pipe: {e}"),
        }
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
        if signaled.elapsed() > HANG {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&fifo);
            panic!("the program still waits for its arguments after SIGINT");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let _ = std::fs::remove_file(&fifo);
    assert!(
        std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGINT),
        "{status:?}"
    );
}

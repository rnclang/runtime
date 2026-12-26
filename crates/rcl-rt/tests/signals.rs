//! A signal to a program cancels its run, and the program ends the
//! processes that it started (tool.md, "Cancellation"; execution.md,
//! section 8).
//!
//! The test runs itself as the program, because the signal thread must
//! start while the program has one thread: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main` whose step runs
//! `sleep 300` in a child, and with `--arguments` it runs it with a file of
//! arguments that nobody writes. With `--pipes` it is a program whose
//! outputs nobody reads, and with `--hang` one that writes to a file system
//! that never answers. The file has no test harness for that reason.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rcl_rt::Pos;
use rcl_rt::engine::{Expr, Invocation, Policy, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::host::local::{Local, Step as WriteStep, System, Traced};
use rcl_rt::op::{EXEC, FILE};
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
    if args.get(1).is_some_and(|a| a == "--hang") {
        std::process::exit(hanging(&args[2], &args[3]));
    }
    a_run_goes_on_when_nobody_reads_its_outputs();
    println!("test a_run_goes_on_when_nobody_reads_its_outputs ... ok");
    a_signal_cancels_the_run_and_ends_its_processes();
    println!("test a_signal_cancels_the_run_and_ends_its_processes ... ok");
    a_signal_ends_a_program_that_waits_for_its_arguments();
    println!("test a_signal_ends_a_program_that_waits_for_its_arguments ... ok");
    a_program_ends_although_a_call_on_a_file_never_returns();
    println!("test a_program_ends_although_a_call_on_a_file_never_returns ... ok");
    the_record_does_not_wait_for_the_collector();
    println!("test the_record_does_not_wait_for_the_collector ... ok");
}

/// Lets the program of `command` start as a shell without job control starts
/// one behind `&`: with `SIGINT` and `SIGQUIT` ignored.
fn behind(command: &mut Command) -> &mut Command {
    // SAFETY: the function runs in the child between fork and exec, and calls
    // only signal(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            libc::signal(libc::SIGQUIT, libc::SIG_IGN);
            Ok(())
        })
    }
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
/// `mark` how `SIGPIPE`, `SIGINT` and `SIGQUIT` ended a process.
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
    let killed = format!(
        "for s in PIPE INT QUIT; do sh -c \"kill -$s \\$\\$; echo lives\"; echo $?; done > '{}'",
        mark.display()
    );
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

/// A file system that never answers when a file is flushed.
struct Hanging;

impl System for Hanging {
    fn before(&self, step: WriteStep, _: &Path) -> io::Result<()> {
        if step != WriteStep::FlushFile {
            return Ok(());
        }
        loop {
            std::thread::park();
        }
    }

    fn selinux(&self) -> bool {
        false
    }

    fn label(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn set_label(&self, _: &File, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn restorecon(&self, _: &Path) -> io::Result<()> {
        Ok(())
    }
}

/// Runs a scenario that writes `file` on a file system that never answers,
/// with a timeout, and then `mark` in its hook `always`.
fn hanging(file: &OsString, mark: &OsString) -> i32 {
    let text = |s: &str| {
        let value = Value::str(s);
        Expr::new(Pos(0), move |_, _| Ok(value.clone()))
    };
    let write = Invocation::new(&FILE, Pos(0))
        .arg("path", text(file.to_str().unwrap()))
        .unwrap()
        .arg("content", text("new"))
        .unwrap()
        .policy(
            Policy::Timeout,
            Expr::new(Pos(0), |_, _| Ok(Value::duration(200_000_000))),
        );
    let line = format!("echo hook > '{}'", mark.display());
    let cmd = Value::list(vec![Value::str("sh"), Value::str("-c"), Value::str(&line)]);
    let hook = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(0), move |_, _| Ok(cmd.clone())))
        .unwrap();
    let seq = |step| Arc::new(Sequence::new(0, vec![Step::Invoke(step)]));
    let group = Invocation::group(seq(write), Pos(0)).always(seq(hook));
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(group)]),
        },
    };
    let machine = Traced(Arc::new(Hanging));
    rcl_rt::cli::main("signals", &program, &Sources::default(), &[], &[], &machine)
}

/// The step fails at its deadline, the hook runs, and the program ends with
/// the thread of the call still in it (design/runtime.md, section 4.2).
fn a_program_ends_although_a_call_on_a_file_never_returns() {
    let dir = std::env::temp_dir().join(format!("rcl-signals-hang-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let (file, mark) = (dir.join("file"), dir.join("mark"));
    let start = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env("RUNCIL_HISTORY", "off")
        .arg("--hang")
        .args([&file, &mark])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            panic!("the program waits for a call that never returns");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut progress = String::new();
    io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut progress).unwrap();
    assert_eq!(status.code(), Some(1), "{progress}");
    for part in ["RCL5003", file.to_str().unwrap(), "still in the kernel"] {
        assert!(progress.contains(part), "{part}: {progress}");
    }
    assert_eq!(std::fs::read_to_string(&mark).unwrap(), "hook\n");
    assert!(!file.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A pipe without a reader is no signal to cancel, so the run goes on
/// without the output, and its hooks run (execution.md, section 4). The
/// processes of the run have the default action for `SIGPIPE`, and for the
/// signals that the program was started to ignore.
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
        let status = behind(&mut Command::new(std::env::current_exe().unwrap()))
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
        let signals = [libc::SIGPIPE, libc::SIGINT, libc::SIGQUIT];
        let codes = signals.map(|signal| format!("{}\n", 128 + signal)).concat();
        assert_eq!(ended, runs.then_some(codes), "{argv:?}: the hook");
    }
    let _ = std::fs::remove_file(&mark);
}

fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: the signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The record has the end of the run while the program still waits for a
/// collector that does not answer (rnclang/runtime#374). A signal ends that
/// wait.
fn the_record_does_not_wait_for_the_collector() {
    let dir = std::env::temp_dir().join(format!("rcl-signals-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mark = std::env::temp_dir().join(format!("rcl-signals-mark-{}", std::process::id()));
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let mut history = OsString::from("--history=");
    history.push(&dir);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{port}"),
        )
        .env("OTEL_EXPORTER_OTLP_TIMEOUT", "300000")
        .arg("--pipes")
        .arg(&mark)
        .arg("--otlp")
        .arg(history)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let ended = || {
        let files = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        let texts = files.filter_map(|file| std::fs::read_to_string(file.path()).ok());
        texts
            .into_iter()
            .any(|text| text.contains(r#""record":"end""#))
    };
    let start = Instant::now();
    while !ended() {
        assert!(start.elapsed() < HANG, "the record has no end");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.try_wait().unwrap().is_none(), "nothing waited");
    let program = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: kill(2) takes plain integers.
    assert_eq!(unsafe { libc::kill(program, libc::SIGTERM) }, 0);
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > HANG {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the signal did not end the wait");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    let progress = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{progress}");
    assert!(progress.contains("did not get"), "{progress}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&mark);
}

fn a_signal_cancels_the_run_and_ends_its_processes() {
    let pidfile = std::env::temp_dir().join(format!("rcl-signals-{}", std::process::id()));
    let _ = std::fs::remove_file(&pidfile);
    let mut child = behind(&mut Command::new(std::env::current_exe().unwrap()))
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

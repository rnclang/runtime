//! The machine `local` with real processes.

use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine, Source};

/// Runs the request on the machine `local` without a deadline.
fn run(request: &ExecRequest) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    Local.exec(
        request,
        &Watch {
            clock: &clock,
            deadline: None,
        },
        &mut |_, _| {},
    )
}

fn request(cmd: &[&str]) -> ExecRequest {
    ExecRequest {
        cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
        ..ExecRequest::default()
    }
}

#[test]
fn the_process_leads_a_new_group() {
    let script = "ps -o pgid= -p $$; echo $$";
    let r = run(&request(&["sh", "-c", script])).unwrap();
    let text = String::from_utf8(r.stdout).unwrap();
    let mut lines = text.lines().map(str::trim);
    assert_eq!(lines.next(), lines.next(), "the group id is the process id");
}

#[test]
fn the_deadline_ends_the_group_and_keeps_what_was_read() {
    const SECOND: i64 = 1_000_000_000;
    /// A script, its deadline, and what the call gives: the failure, the
    /// exit, the standard output.
    type Row = (&'static str, i64, Option<Code>, Exit, &'static [u8]);
    let rows: [Row; 4] = [
        // The group gets SIGTERM first (design/runtime.md, section 5).
        (
            "printf early; sleep 30 & wait",
            SECOND / 3,
            Some(Code::TIMEOUT),
            Exit::Signal(15),
            b"early",
        ),
        // The shell ended, and its child holds the pipe.
        (
            "printf early; sleep 30 &",
            SECOND / 3,
            Some(Code::TIMEOUT),
            Exit::Code(0),
            b"early",
        ),
        // A child that left the group holds the pipe: the call waits a
        // limited time after the signal and keeps what it read.
        (
            "printf early; perl -e 'use POSIX; setsid(); sleep 5' &",
            SECOND / 3,
            Some(Code::TIMEOUT),
            Exit::Code(0),
            b"early",
        ),
        ("printf done", 30 * SECOND, None, Exit::Code(0), b"done"),
    ];
    for (script, nanos, stopped, exit, stdout) in rows {
        let clock = SystemClock::new();
        let watch = Watch {
            clock: &clock,
            deadline: Some(clock.elapsed() + nanos),
        };
        let r = Local
            .exec(&request(&["sh", "-c", script]), &watch, &mut |_, _| {})
            .unwrap();
        assert_eq!(r.stopped, stopped, "{script}");
        assert_eq!(r.exit, exit, "{script}");
        assert_eq!(r.stdout, stdout, "{script}");
        assert!(clock.elapsed() < 3 * SECOND, "{script} took too long");
    }
}

/// A process that writes without a pause, to a sink that is slower than
/// the process, still ends at its deadline: the call checks the deadline
/// before it takes each piece.
#[test]
fn the_deadline_ends_a_process_that_writes_without_a_pause() {
    const SECOND: i64 = 1_000_000_000;
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + SECOND / 3),
    };
    let r = Local
        .exec(
            &request(&["head", "-c", "100000000", "/dev/zero"]),
            &watch,
            &mut |_, _| std::thread::sleep(std::time::Duration::from_millis(5)),
        )
        .unwrap();
    assert_eq!(r.stopped, Some(Code::TIMEOUT));
    assert!(clock.elapsed() < 3 * SECOND, "the call took too long");
    clock.finish();
}

/// A process that ignores SIGTERM has not ended when the call returns, so
/// the call does not say how it ended. The program waits for its SIGKILL.
#[test]
fn a_process_that_ignores_sigterm_has_no_known_exit() {
    const SECOND: i64 = 1_000_000_000;
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed() + SECOND / 3),
    };
    let r = Local
        .exec(
            &request(&["sh", "-c", "trap '' TERM; while :; do sleep 1; done"]),
            &watch,
            &mut |_, _| {},
        )
        .unwrap();
    assert_eq!(r.stopped, Some(Code::TIMEOUT));
    assert_eq!(r.exit, Exit::Unknown);
    assert!(clock.elapsed() < 3 * SECOND, "the call waited for SIGKILL");
    clock.finish();
    assert!(
        clock.elapsed() >= 5 * SECOND,
        "SIGKILL came before the grace"
    );
}

/// A source that gives a part and then never goes on.
struct Part(bool);

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if std::mem::take(&mut self.0) {
            buf[..4].copy_from_slice(b"half");
            return Ok(4);
        }
        thread::sleep(Duration::from_millis(5));
        Err(io::ErrorKind::WouldBlock.into())
    }
}

/// Runs programs that ignore `SIGTERM` and wait for the rest of their
/// input, ends them, says so, and waits until they are gone. Each one makes
/// a file in `dir` if it sees an end. The shell reads the input itself, so
/// that it is fast enough before `SIGKILL`.
fn end_programs(dir: &Path) {
    let calls: Vec<_> = (0..2)
        .map(|i| {
            let whole = dir.join(format!("{}-{i}", std::process::id()));
            thread::spawn(move || {
                let script = "trap '' TERM; echo $$; read -r line; : >\"$1\"";
                let clock = ManualClock::new(SystemClock::new().now());
                let watch = Watch {
                    clock: &clock,
                    deadline: Some(1),
                };
                let r = Local
                    .exec_from(
                        &request(&["sh", "-c", script, "sh", whole.to_str().unwrap()]),
                        Source::Reader(Box::new(Part(true))),
                        &watch,
                        // The deadline passes when the program runs.
                        &mut |_, _| clock.advance(1),
                    )
                    .unwrap();
                assert_eq!(r.stopped, Some(Code::TIMEOUT));
                let pid = String::from_utf8(r.stdout).unwrap();
                pid.trim().parse::<i32>().unwrap()
            })
        })
        .collect();
    let pids: Vec<i32> = calls.into_iter().map(|c| c.join().unwrap()).collect();
    println!("ended");
    let until = Instant::now() + Duration::from_secs(30);
    // SAFETY: kill(2) with the signal 0 only asks for the process.
    while pids.iter().any(|p| unsafe { libc::kill(*p, 0) } == 0) {
        assert!(Instant::now() < until, "a program is left: {pids:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A program never takes a part of its input for the whole
/// (rnclang/runtime#270), also if the engine stands still after `SIGTERM`
/// until each of its limits has passed: it closes the input after `SIGKILL`.
/// The test runs itself as the engines that stand still. The order in which
/// their threads go on after that is open, so an engine that closes the
/// input by a time fails this test in about every second run only.
#[test]
fn an_input_is_closed_only_after_the_program_is_gone() {
    const DIR: &str = "RCL_TEST_ENDED_PROGRAMS";
    if let Some(dir) = std::env::var_os(DIR) {
        end_programs(Path::new(&dir));
        return;
    }
    let dir = std::env::temp_dir().join(format!("rcl-ended-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let name = "an_input_is_closed_only_after_the_program_is_gone";
    let engine = || {
        let mut engine = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(DIR, &dir)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(engine.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().ends_with("ended")));
        let pid = i32::try_from(engine.id()).unwrap();
        // SAFETY: kill(2) takes plain integers; the process is a child of
        // this test that was not waited for.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        thread::sleep(Duration::from_secs(8));
        // SAFETY: as above.
        unsafe { libc::kill(pid, libc::SIGCONT) };
        lines.for_each(drop);
        assert!(engine.wait().unwrap().success());
    };
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(engine);
        }
    });
    let saw: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
    assert_eq!(saw.len(), 0, "programs that saw an end: {saw:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

//! The machine `local` with real processes.

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine};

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

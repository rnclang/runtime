//! The machine `local` with real processes.

use std::io::{self, Read};
use std::time::Duration;

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine, Progress, Source};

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

/// A command and what the process does: its exit, its standard output and
/// its standard error.
type Row = (&'static [&'static str], Exit, &'static [u8], &'static [u8]);

#[test]
fn exit_codes_and_outputs() {
    let rows: [Row; 5] = [
        (&["true"], Exit::Code(0), b"", b""),
        (&["false"], Exit::Code(1), b"", b""),
        (&["sh", "-c", "exit 42"], Exit::Code(42), b"", b""),
        (
            &["sh", "-c", "printf 'out\\n'; printf 'err' >&2; exit 3"],
            Exit::Code(3),
            b"out\n",
            b"err",
        ),
        (&["sh", "-c", "kill -TERM $$"], Exit::Signal(15), b"", b""),
    ];
    for (cmd, exit, stdout, stderr) in rows {
        let r = run(&request(cmd)).unwrap();
        assert_eq!(r.exit, exit, "{cmd:?}");
        assert_eq!(r.stdout, stdout, "{cmd:?}");
        assert_eq!(r.stderr, stderr, "{cmd:?}");
    }
}

#[test]
fn programs_that_cannot_start() {
    let mut no_workdir = request(&["true"]);
    no_workdir.workdir = Some("/no/such/directory".into());
    let mut file_workdir = request(&["true"]);
    file_workdir.workdir = Some("/bin/sh".into());
    let mut empty_path = request(&["true"]);
    empty_path.env = vec![("PATH".into(), "/no/such/directory".into())];
    let rows = [
        (
            "a name not in PATH",
            request(&["rcl-no-such-program"]),
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a path that does not exist",
            request(&["/no/such/program"]),
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "the PATH of the process",
            empty_path,
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a working directory that does not exist",
            no_workdir,
            Code::START_FAILED,
        ),
        (
            "a working directory that is a file",
            file_workdir,
            Code::START_FAILED,
        ),
        (
            "a path that is a directory",
            request(&["/"]),
            Code::START_FAILED,
        ),
    ];
    for (name, req, code) in rows {
        let failure = run(&req).unwrap_err();
        assert_eq!(failure.code, code, "{name}: {failure}");
        assert_eq!(failure.progress, Progress::NotStarted, "{name}");
    }
}

#[test]
fn the_working_directory_and_the_input() {
    let mut req = request(&["pwd"]);
    req.workdir = Some("/".into());
    assert_eq!(run(&req).unwrap().stdout, b"/\n");

    let mut req = request(&["cat"]);
    req.stdin = b"some input".to_vec();
    assert_eq!(run(&req).unwrap().stdout, b"some input");

    // Without input, the process reads the end of the input at once.
    assert_eq!(run(&request(&["cat"])).unwrap().stdout, b"");
}

/// Runs the request with an input from `source` and a deadline.
fn run_from(
    request: &ExecRequest,
    source: Source<'static>,
    deadline: Option<Duration>,
) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    Local.exec_from(
        request,
        source,
        &Watch {
            clock: &clock,
            deadline: deadline.map(|d| i64::try_from(d.as_nanos()).unwrap()),
        },
        &mut |_, _| {},
    )
}

/// Gives its text and then an error, forever `WouldBlock` without one.
struct Part(&'static [u8], Option<Failure>);

impl Read for Part {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.0.is_empty() {
            return self.0.read(buf);
        }
        std::thread::sleep(Duration::from_millis(1));
        Err(self
            .1
            .take()
            .map_or(io::ErrorKind::WouldBlock.into(), io::Error::from))
    }
}

fn part(text: &'static [u8], failure: Option<Failure>) -> Source<'static> {
    Source::Reader(Box::new(Part(text, failure)))
}

/// The input of a process can come from a file or from a reader of any
/// size. The process gets its end after the last byte. A process that ends
/// before that does not wait for the rest.
#[test]
fn an_input_comes_from_a_source() {
    let dir = scratch("source");
    let file = dir.join("input");
    std::fs::write(&file, "abc").unwrap();
    let path = file.to_str().unwrap().to_owned();
    let big = io::repeat(b'x').take(20_000_000);
    let rows = [
        (
            "a file",
            Source::File(path),
            vec!["wc", "-c"],
            Exit::Code(0),
            "3",
        ),
        (
            "a large reader",
            Source::Reader(Box::new(big)),
            vec!["wc", "-c"],
            Exit::Code(0),
            "20000000",
        ),
        (
            "a process that reads a part",
            Source::Reader(Box::new(io::repeat(b'x'))),
            vec!["head", "-c", "2"],
            Exit::Code(0),
            "xx",
        ),
        (
            "a process that ends while its input has to wait",
            part(b"a\n", None),
            vec!["sh", "-c", "read line; echo $line"],
            Exit::Code(0),
            "a",
        ),
    ];
    for (name, source, cmd, exit, stdout) in rows {
        let r = run_from(&request(&cmd), source, None).unwrap();
        assert_eq!(r.exit, exit, "{name}");
        assert_eq!(String::from_utf8_lossy(&r.stdout).trim(), stdout, "{name}");
    }

    let none = dir.join("none").to_str().unwrap().to_owned();
    let failure = run_from(
        &request(&["touch", dir.join("ran").to_str().unwrap()]),
        Source::File(none),
        None,
    )
    .unwrap_err();
    assert_eq!(
        (failure.code, failure.progress),
        (Code::FILE_NOT_FOUND, Progress::NotStarted)
    );
    assert!(!dir.join("ran").exists(), "the process started");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A process whose input stops in the middle is ended. It never sees an
/// end of its input, not even while it ignores `SIGTERM`: it would take
/// the part for the whole.
#[test]
fn a_process_never_takes_a_part_of_its_input_for_the_whole() {
    let dir = scratch("part");
    let lost = || {
        Some(Failure::new(
            Code::CONNECTION_LOST,
            Progress::Completed,
            "the connection was lost",
        ))
    };
    let limit = Some(Duration::from_millis(300));
    let rows = [
        (
            "a source that fails",
            lost(),
            None,
            "",
            Code::CONNECTION_LOST,
        ),
        (
            "a source that fails, and a process that ignores the signal",
            lost(),
            None,
            "trap '' TERM; ",
            Code::CONNECTION_LOST,
        ),
        ("a deadline", None, limit, "trap '' TERM; ", Code::TIMEOUT),
    ];
    for (i, (name, failure, deadline, trap, code)) in rows.into_iter().enumerate() {
        let whole = dir.join(format!("whole{i}"));
        let script = format!("{trap}cat > /dev/null; touch {}", whole.display());
        let got = run_from(
            &request(&["sh", "-c", &script]),
            part(b"half", failure),
            deadline,
        );
        match got {
            Ok(result) => assert_eq!(result.stopped, Some(code), "{name}"),
            Err(failure) => assert_eq!(
                (failure.code, failure.progress),
                (code, Progress::Unknown),
                "{name}"
            ),
        }
        // The group gets SIGKILL after five seconds at the latest.
        std::thread::sleep(Duration::from_secs(if trap.is_empty() { 1 } else { 7 }));
        assert!(!whole.exists(), "{name}: the process saw an end");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An empty directory for a test.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-local-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn output_that_is_not_utf8_is_kept_as_bytes() {
    let r = run(&request(&["printf", "a\\377b"])).unwrap();
    assert_eq!(r.stdout, b"a\xffb");
}

#[test]
fn large_outputs_on_both_streams_do_not_block() {
    // More than a pipe holds, on both streams at once.
    let script = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2";
    let r = run(&request(&["sh", "-c", script])).unwrap();
    assert_eq!(r.exit, Exit::Code(0));
    assert_eq!(r.stdout.len(), 300_000);
    assert_eq!(r.stderr.len(), 300_000);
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

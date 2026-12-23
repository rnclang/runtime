//! The rules of network.md, section 10.4, about a content or an input that
//! comes from a file of the machine or from a reader, such as a file of
//! another machine. The engine makes the source from a stream
//! (`tests/streams.rs`), so these rules call the machine.

use std::io::{self, Read};
use std::time::Duration;

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Progress, Source, WriteRequest};

use crate::on::{On, SECOND};

/// Bytes without a short period, so that a piece that is lost, doubled or
/// moved shows.
fn bytes(len: usize) -> Vec<u8> {
    let mut x = 1_u32;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            x.to_be_bytes()[0]
        })
        .collect()
}

/// What a [`Slow`] does after its bytes.
#[derive(Clone, Copy)]
enum Then<'a> {
    End,
    Fail(Code, Progress),
    Stall,
    /// Each read calls the function and gives its error.
    Call(&'a (dyn Fn() -> io::Error + Sync)),
}

/// A reader that gives odd pieces and has to wait between them.
struct Slow<'a> {
    bytes: io::Cursor<Vec<u8>>,
    then: Then<'a>,
    waits: bool,
}

impl Read for Slow<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.waits = !self.waits;
        if self.waits {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let max = buf.len().min(9_973);
        let n = self.bytes.read(&mut buf[..max])?;
        match self.then {
            Then::Fail(code, progress) if n == 0 => {
                Err(Failure::new(code, progress, "the source broke").into())
            }
            Then::Stall if n == 0 => {
                std::thread::sleep(Duration::from_millis(1));
                Err(io::ErrorKind::WouldBlock.into())
            }
            Then::Call(error) if n == 0 => Err(error()),
            _ => Ok(n),
        }
    }
}

fn reader<'a>(bytes: &[u8], then: Then<'a>) -> Source<'a> {
    Source::Reader(Box::new(Slow {
        bytes: io::Cursor::new(bytes.to_vec()),
        then,
        waits: false,
    }))
}

/// A clock that only the test moves.
fn clock() -> ManualClock {
    ManualClock::new(SystemClock::new().now())
}

/// A deadline of one second.
fn watch(clock: &ManualClock) -> Watch<'_> {
    Watch {
        clock,
        deadline: Some(SECOND),
    }
}

/// Writes the file `name` from a source. Says whether it changed.
fn write(on: &On, name: &str, from: Source<'_>, clock: &ManualClock) -> Result<bool, Failure> {
    let request = WriteRequest {
        path: on.path(name),
        ..WriteRequest::default()
    };
    on.machine
        .write_from(&request, from, &watch(clock))
        .map(|written| written.changed)
}

/// The content arrives whole, the same content keeps the file, and a
/// content of the same size does not.
pub fn n10_4_a_file_gets_its_content_from_a_source(on: &On) {
    let content = bytes(300_000);
    let mut other = content.clone();
    other[299_999] ^= 1;
    on.put("a source", &content, 0o600);
    on.sh("ln -s 'a source' link", &[]);
    let file = || Source::File(on.path("link"));

    assert!(write(on, "to", reader(&content, Then::End), &clock()).unwrap());
    let made = on.get("to");
    assert!(made.content == content, "the copy differs");
    assert_eq!(made.mode, 0o644);
    on.sh("chmod 640 to", &[]);
    for source in [reader(&content, Then::End), file()] {
        assert!(
            !write(on, "to", source, &clock()).unwrap(),
            "the same content"
        );
        let found = on.get("to");
        assert_eq!((found.inode, found.mode), (made.inode, 0o640));
    }
    let rows = [
        ("one other byte", reader(&other, Then::End), &other[..]),
        ("a file of the machine", file(), &content),
        (
            "a shorter one",
            reader(&content[1..], Then::End),
            &content[1..],
        ),
        ("an empty source", reader(b"", Then::End), b""),
    ];
    for (row, source, want) in rows {
        assert!(write(on, "to", source, &clock()).unwrap(), "{row}");
        let found = on.get("to");
        assert!(found.content == want, "{row}");
        assert_eq!(found.mode, 0o640, "{row}");
    }

    let clock = clock();
    let open = |name| on.machine.open(&on.path(name), &watch(&clock));
    let (size, mut opened) = open("link").unwrap();
    let mut all = Vec::new();
    while let Err(e) = opened.read_to_end(&mut all) {
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "{e}");
    }
    assert!(size == 300_000 && all == content, "fs.stream: {size}");
    let missing = open("none").err().unwrap();
    assert_eq!(missing.code, Code::FILE_NOT_FOUND);
    assert_eq!(on.names("."), ["a source", "link", "to"]);
}

pub fn n10_4_a_source_that_fails_leaves_the_target(on: &On) {
    on.put("to", "old", 0o644);
    on.sh("mkdir dir", &[]);
    let before = on.get("to");
    let half = bytes(100_000);
    let fails = |code, progress| Then::Fail(code, progress);
    let done = Progress::Completed;
    let rows = [
        (
            "after a part",
            reader(&half, fails(Code::TRANSFER_INTERRUPTED, Progress::Unknown)),
            Code::TRANSFER_INTERRUPTED,
            done,
        ),
        (
            "before the first byte",
            reader(b"", fails(Code::SERVER_UNREACHABLE, Progress::NotStarted)),
            Code::SERVER_UNREACHABLE,
            Progress::NotStarted,
        ),
        (
            "a lost connection",
            reader(b"half", fails(Code::CONNECTION_LOST, Progress::Unknown)),
            Code::CONNECTION_LOST,
            Progress::Unknown,
        ),
        (
            "nothing",
            Source::File(on.path("none")),
            Code::FILE_NOT_FOUND,
            done,
        ),
        (
            "a directory",
            Source::File(on.path("dir")),
            Code::WRONG_FILE_KIND,
            done,
        ),
        (
            "an error of the system",
            Source::Reader(Box::new(Broken)),
            Code::FILE_ERROR,
            done,
        ),
    ];
    for (row, source, code, progress) in rows {
        let failure = write(on, "to", source, &clock()).expect_err(row);
        assert_eq!(
            (failure.code, failure.progress, failure.changed),
            (code, progress, false),
            "{row}: {failure}"
        );
        assert_eq!(on.get("to"), before, "{row}");
        assert_eq!(on.names("."), ["dir", "to"], "{row}");
    }
}

/// The outcome of a deadline is unknown, also when it passes while the
/// content arrives. The machine says that nothing changed only if the new
/// file next to the target is gone.
pub fn n10_4_a_stop_of_a_source_says_whether_nothing_changed(on: &On) {
    for reported in [false, true] {
        for stuck in [false, true] {
            if stuck && on.is_root() {
                eprintln!("skipped: root can always remove the new file");
                continue;
            }
            let row = format!("the source reports it: {reported}, no removal: {stuck}");
            on.sh("rm -rf dir && mkdir dir", &[]);
            on.put("dir/to", "old", 0o644);
            let before = on.get("dir/to");
            let clock = clock();
            let stop = || {
                // The new file is there before the stop, however slow the
                // machine is. The call goes on while the source waits.
                if on.names("dir").len() < 2 {
                    return io::ErrorKind::WouldBlock.into();
                }
                if stuck {
                    on.sh("chmod 500 dir", &[]);
                }
                if reported {
                    return Failure::new(Code::TIMEOUT, Progress::Unknown, "it stopped").into();
                }
                clock.advance(SECOND);
                io::ErrorKind::WouldBlock.into()
            };
            let source = reader(&bytes(100_000), Then::Call(&stop));
            let failure = write(on, "dir/to", source, &clock).expect_err(&row);
            assert_eq!(
                (failure.code, failure.progress, failure.changed),
                (Code::TIMEOUT, Progress::Unknown, false),
                "{row}: {failure}"
            );
            assert_eq!(failure.untouched, !stuck, "{row}");
            assert_eq!(on.names("dir").len(), 1 + usize::from(stuck), "{row}");
            on.sh("chmod 700 dir", &[]);
            assert_eq!(on.get("dir/to"), before, "{row}");
        }
    }
}

/// With `compare`, a write only says whether it would change the file, and
/// does not read a source.
pub fn n10_4_a_comparison_writes_nothing(on: &On) {
    on.put("file", "old", 0o644);
    let before = on.get("file");
    let compare = |name: &str, content: Option<&str>| WriteRequest {
        path: on.path(name),
        content: content.map(|c| c.as_bytes().to_vec()),
        compare: true,
        ..WriteRequest::default()
    };
    let clock = clock();
    for (name, content, changed) in [
        ("file", "old", false),
        ("file", "new", true),
        ("none", "new", true),
    ] {
        let request = compare(name, Some(content));
        let written = on.machine.write(&request, &watch(&clock)).unwrap();
        assert_eq!(written.changed, changed, "{name}: {content}");
    }
    let unread = Source::Reader(Box::new(Broken));
    let written = on
        .machine
        .write_from(&compare("file", None), unread, &watch(&clock));
    assert!(written.unwrap().changed);
    assert_eq!(on.get("file"), before);
    assert_eq!(on.names("."), ["file"]);
}

/// A reader whose error holds no failure of a machine.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("a disk error"))
    }
}

/// Runs a script whose deadline passes when its first output comes.
fn exec(on: &On, script: &str, from: Source<'static>) -> Result<ExecResult, Failure> {
    let clock = clock();
    let request = ExecRequest {
        cmd: ["sh", "-c", script].map(str::to_owned).to_vec(),
        workdir: Some(on.dir.clone()),
        ..ExecRequest::default()
    };
    let mut pass = |_, _: &[u8]| clock.advance(SECOND);
    on.machine
        .exec_from(&request, from, &watch(&clock), &mut pass)
}

pub fn n10_4_a_program_gets_its_input_from_a_source(on: &On) {
    let content = bytes(300_000);
    on.put("a source", &content, 0o600);
    let file = |name: &str| Source::File(on.path(name));
    for source in [reader(&content, Then::End), file("a source")] {
        let r = exec(on, "cat >copy", source).unwrap();
        assert_eq!((r.exit, r.stopped), (Exit::Code(0), None));
        assert!(on.get("copy").content == content, "the input differs");
    }
    // A program that ends early does not wait for the rest.
    let r = exec(on, "exit 3", reader(b"a", Then::Stall)).unwrap();
    assert_eq!(r.exit, Exit::Code(3));
    // Without a source that can be read, no program starts.
    for (source, code) in [
        (file("none"), Code::FILE_NOT_FOUND),
        (file("."), Code::WRONG_FILE_KIND),
    ] {
        let failure = exec(on, ": >ran", source).unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (code, Progress::NotStarted),
            "{failure}"
        );
        assert_eq!(on.found("ran"), None, "the program ran");
    }
}

/// A program whose source fails or stops is ended before its input is
/// closed, also if it ignores `TERM`: it never takes a part for the whole.
pub fn n10_4_a_program_never_sees_the_end_of_a_part(on: &On) {
    let broken = Then::Fail(Code::FILE_ERROR, Progress::Completed);
    let broken = reader(&bytes(100_000), broken);
    let failure = exec(on, "cat >/dev/null; : >whole", broken).unwrap_err();
    assert_eq!(failure.code, Code::FILE_ERROR, "{failure}");
    // The source can break before the machine has started the program.
    assert_ne!(failure.progress, Progress::Completed, "{failure}");

    let script = "trap '' TERM; echo ready; cat >/dev/null; : >whole";
    let r = exec(on, script, reader(b"half", Then::Stall)).unwrap();
    assert_eq!(r.stopped, Some(Code::TIMEOUT));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(on.found("whole"), None, "a program saw an end");
}

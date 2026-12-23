//! Streams with real bytes: a file on one machine is the content of a file
//! or the input of a program on another one (network.md, section 10). Both
//! machines are this one. The first is reached through a session, so the
//! engine opens the file there and reads it with a reader.

mod common;

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use common::{Recorder, at, lit, program};
use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Binding, Env, Expr, Invocation, Policy, Program, RunInfo, RunResult, Sequence, SessionAddr,
    SessionKind, SessionRow, Settings, Step,
};
use rcl_rt::event::{Event, RunStatus, Sink};
use rcl_rt::host::local::Local;
use rcl_rt::host::{ExecRequest, ExecResult, Failure, Machine, Progress, Stream};
use rcl_rt::op::{EXEC, FILE, FS_STREAM};
use rcl_rt::session::{
    Below, Connection, Means, Opened, Profile, Provider, SessionInfo, SessionType,
    Settings as Bound,
};
use rcl_rt::value::{Value, notation};

/// A type of a session with the machine `far`.
#[derive(Debug)]
struct ToFar;

static TO_FAR: ToFar = ToFar;

static TO_FAR_INFO: SessionInfo = SessionInfo {
    contract: "test",
    name: "far",
    settings: &[],
    via: None,
    profile: Profile::Argument(0),
    reconnect: true,
    concurrent: true,
};

impl SessionType for ToFar {
    fn info(&self) -> &'static SessionInfo {
        &TO_FAR_INFO
    }

    fn open(&self, _: &Bound, _: Below<'_>, _: &Watch<'_>, _: &Means) -> Opened {
        unreachable!("the provider of the test opens every session")
    }
}

/// What happened on the machine `far`.
#[derive(Default)]
struct Seen {
    sessions: AtomicUsize,
    files: AtomicUsize,
}

/// This machine under another name. The connection breaks after `cut`
/// bytes of a file in each of the first `broken` files that are opened.
#[derive(Clone)]
struct Far {
    seen: Arc<Seen>,
    broken: usize,
    cut: u64,
    stall: Option<Stall>,
}

/// When the machine stops answering: its clock then moves by a nanosecond
/// for each question.
#[derive(Clone)]
enum Stall {
    /// When a file is opened.
    Open(Arc<ManualClock>),
    /// After the bytes of the file.
    End(Arc<ManualClock>),
}

/// A source that waits for bytes that never come.
struct Silent(Arc<ManualClock>);

impl Read for Silent {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        self.0.advance(1);
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl Machine for Far {
    fn name(&self) -> &str {
        "far"
    }

    fn exec(
        &self,
        _: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        panic!("a stream runs nothing on its own machine")
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        if let Some(Stall::Open(clock)) = &self.stall {
            clock.advance(1);
            let code = watch.stop().expect("a stop after a nanosecond");
            return Err(Failure::new(code, Progress::Unknown, "it does not answer"));
        }
        let (size, file) = Local.open(path, watch)?;
        if let Some(Stall::End(clock)) = &self.stall {
            return Ok((size, Box::new(file.chain(Silent(Arc::clone(clock))))));
        }
        if self.seen.files.fetch_add(1, Ordering::SeqCst) < self.broken {
            return Ok((size, Box::new(file.take(self.cut).chain(Lost))));
        }
        Ok((size, file))
    }
}

/// The end of a connection, as a machine reports it to a reader.
struct Lost;

impl Read for Lost {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(Failure::new(
            Code::CONNECTION_LOST,
            Progress::Unknown,
            "the connection to the machine far is lost",
        )
        .into())
    }
}

impl Connection for Far {
    fn machine(&self) -> &dyn Machine {
        self
    }

    fn close(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Provider for Far {
    fn open(&self, _: &'static dyn SessionType, _: &Bound, _: Below<'_>, _: &Watch<'_>) -> Opened {
        self.seen.sessions.fetch_add(1, Ordering::SeqCst);
        Opened {
            machine: "far".to_owned(),
            connection: Ok(Arc::new(self.clone())),
        }
    }
}

/// A path as a value.
fn text(path: &Path) -> Value {
    Value::str(path.to_str().unwrap())
}

/// `far.fs.stream source` in the slot 0, and then `reader` on this machine.
fn copies(source: &Path, reader: Invocation) -> Program {
    let mut s = Sequence::new(
        2,
        vec![
            Step::Session(Binding {
                row: 0,
                pos: at(1),
                args: Vec::new(),
            }),
            Step::Invoke(
                Invocation::new(&FS_STREAM, at(2))
                    .arg("path", lit(at(2), text(source)))
                    .unwrap()
                    .target(SessionAddr::Row {
                        outward: 0,
                        index: 0,
                    })
                    .slot(0),
            ),
            Step::Invoke(reader.slot(1)),
        ],
    );
    s.sessions = vec![SessionRow::new(SessionKind::Managed, "far", Some(&TO_FAR))];
    program(s)
}

/// The output of the step in the slot 0, for an argument: the frame of the
/// step that reads it lies inside the one of the sequence.
fn artifact() -> Expr {
    Expr::new(at(3), |_, f| {
        Ok(f.get(1, 0)
            .as_record()
            .and_then(|r| r.field("output").cloned())
            .unwrap())
    })
}

fn file(path: &Path) -> Invocation {
    Invocation::new(&FILE, at(3))
        .arg("path", lit(at(3), text(path)))
        .unwrap()
        .arg("content", artifact())
        .unwrap()
}

/// `sh -c script` with the stream as its input.
fn shell(script: &str) -> Invocation {
    Invocation::new(&EXEC, at(3))
        .arg("cmd", lit(at(3), common::strs(&["sh", "-c", script])))
        .unwrap()
        .arg("stdin", artifact())
        .unwrap()
}

fn run(p: &Program, far: &Far) -> RunResult {
    run_at(p, far, &SystemClock::new(), &mut Recorder::default())
}

fn run_at(p: &Program, far: &Far, clock: &dyn Clock, sink: &mut dyn Sink) -> RunResult {
    let mut env = Env {
        clock,
        sink,
        mode: &Run,
        target: &Local,
        provider: far,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: RunInfo::default(),
    };
    rcl_rt::engine::run(p, &mut env, vec![None; p.scenario.params.len()])
}

/// An empty directory that is removed at the end of a test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rcl-streams-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// The names in the directory, in their order.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Three million bytes without a period that a piece of a copy could have,
/// so that a piece that is lost, doubled or moved shows.
fn content() -> &'static [u8] {
    static CONTENT: OnceLock<Vec<u8>> = OnceLock::new();
    CONTENT.get_or_init(|| {
        let mut x = 1_u32;
        (0..3_000_000)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                x.to_be_bytes()[0]
            })
            .collect()
    })
}

fn far(broken: usize, cut: u64) -> Far {
    Far {
        seen: Arc::default(),
        broken,
        cut,
        stall: None,
    }
}

/// The sessions and the files that were opened on the machine `far`.
fn opened(far: &Far) -> (usize, usize) {
    (
        far.seen.sessions.load(Ordering::SeqCst),
        far.seen.files.load(Ordering::SeqCst),
    )
}

/// The bytes arrive whole and in their order, in a file and in the input of
/// a program. A second copy finds the same content and keeps the file.
#[test]
fn a_file_of_another_machine_is_a_content_and_an_input() {
    let s = Scratch::new("copy");
    let (from, to, piped) = (s.0.join("from"), s.0.join("to"), s.0.join("piped"));
    fs::write(&from, content()).unwrap();

    let first = far(0, 0);
    let result = run(&copies(&from, file(&to)), &first);
    assert_eq!(result.status, RunStatus::Success, "{result:?}");
    assert!(fs::read(&to).unwrap() == content(), "the copy differs");
    assert_eq!(opened(&first), (1, 1));

    let inode = fs::metadata(&to).unwrap().ino();
    let result = run(&copies(&from, file(&to)), &far(0, 0));
    assert_eq!(result.status, RunStatus::Success, "{result:?}");
    assert_eq!(fs::metadata(&to).unwrap().ino(), inode);

    let script = format!("cat > '{}'", piped.display());
    let result = run(&copies(&from, shell(&script)), &far(0, 0));
    assert_eq!(result.status, RunStatus::Success, "{result:?}");
    assert!(fs::read(&piped).unwrap() == content(), "the input differs");
    assert_eq!(s.names(), ["from", "piped", "to"]);
}

/// A connection that is lost in the middle of the file leaves the target
/// and no new file. Another try opens the session again and reads the file
/// from its start.
#[test]
fn a_lost_source_leaves_the_target_and_the_next_try_starts_again() {
    let s = Scratch::new("lost");
    let (from, to) = (s.0.join("from"), s.0.join("to"));
    fs::write(&from, content()).unwrap();
    fs::write(&to, "old").unwrap();

    let once = far(1, 1_000_000);
    let result = run(&copies(&from, file(&to)), &once);
    assert_eq!(
        result.error.as_ref().map(|e| e.code),
        Some(Code::CONNECTION_LOST)
    );
    assert_eq!(fs::read_to_string(&to).unwrap(), "old");
    assert_eq!(s.names(), ["from", "to"]);
    assert_eq!(opened(&once), (1, 1));

    let twice = far(1, 1_000_000);
    let copy = file(&to).policy(Policy::Attempts, lit(at(3), Value::int(2)));
    let result = run(&copies(&from, copy), &twice);
    assert_eq!(result.status, RunStatus::Success, "{result:?}");
    assert!(fs::read(&to).unwrap() == content(), "the copy differs");
    assert_eq!(opened(&twice), (2, 2));
}

/// The outcome, `changed` and the code of the last step that ended.
#[derive(Default)]
struct Last(String);

impl Sink for Last {
    fn event(&mut self, event: &Event<'_>) {
        if let Event::Finished { result, error, .. } = event {
            let field = |name| result.as_record().and_then(|r| r.field(name));
            self.0 = ["outcome", "changed"]
                .map(|name| field(name).map_or("-".to_owned(), notation::write))
                .join(" ");
            self.0 += &error.map_or(String::new(), |e| format!(" {}", e.code));
        }
    }
}

/// A deadline and a cancellation leave the outcome unknown at every moment
/// of the step (operations.md, chapter 7). Nothing was changed for certain
/// while the content still arrives, so `changed` is false.
#[test]
fn a_stop_while_the_content_arrives_has_the_outcome_unknown() {
    let s = Scratch::new("stop");
    let (from, to) = (s.0.join("from"), s.0.join("to"));
    fs::write(&from, content()).unwrap();
    fs::write(&to, "old").unwrap();
    for stall in [Stall::Open, Stall::End] {
        for (canceled, code) in [(false, Code::TIMEOUT), (true, Code::CANCELED)] {
            let mut clock = ManualClock::new(Timestamp::default());
            let mut copy = file(&to);
            if canceled {
                clock = clock.canceling_at(1);
            } else {
                copy = copy.policy(Policy::Timeout, lit(at(3), Value::duration(1)));
            }
            let clock = Arc::new(clock);
            let far = Far {
                stall: Some(stall(Arc::clone(&clock))),
                ..far(0, 0)
            };
            let mut last = Last::default();
            run_at(&copies(&from, copy), &far, &*clock, &mut last);
            assert_eq!(last.0, format!("\"unknown\" false {code}"));
            assert_eq!(fs::read_to_string(&to).unwrap(), "old");
            assert_eq!(s.names(), ["from", "to"]);
        }
    }
}

/// A program whose input is lost never sees an end of it: what it would do
/// with the whole does not happen.
#[test]
fn a_lost_source_does_not_end_the_input_of_a_program() {
    let s = Scratch::new("input");
    let (from, whole) = (s.0.join("from"), s.0.join("whole"));
    fs::write(&from, content()).unwrap();
    let script = format!("cat > /dev/null; : > '{}'", whole.display());
    let result = run(&copies(&from, shell(&script)), &far(1, 1_000_000));
    assert_eq!(
        result.error.as_ref().map(|e| e.code),
        Some(Code::CONNECTION_LOST)
    );
    assert_eq!(s.names(), ["from"]);
}

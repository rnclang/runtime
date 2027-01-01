//! A process that outlives the connection to its machine (sessions.md,
//! section 5.4), with each of the shells of design/runtime.md, section 4.3.
//! The transport starts the calls on this machine and loses them at a moment
//! that the test names. Real connections are in `tests/ssh.rs`.
//!
//! With `RCL_TEST_SHELLS=all`, as in CI on Linux, a missing shell fails the
//! tests instead of skipping them.

mod common;

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{SECOND, at, lit, program, strs};
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Binding, Env, Invocation, Policy, RunResult, Sequence, SessionAddr, SessionKind, SessionRow,
    Settings, Step,
};
use rcl_rt::event::{Event as Told, Sink};
use rcl_rt::host::Stream;
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{Channel, Event, Input, Posix, Stop, Transport};
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Fate, Keep, Kept, Machine, Progress};
use rcl_rt::op::EXEC;
use rcl_rt::session::{
    Below, Connection, Means, Opened, Profile, Provider, SessionInfo, SessionType,
    Settings as Bound,
};
use rcl_rt::value::Value;
use rcl_rt::{Code, engine};

/// Longer than anything here takes on a slow machine: only a hang reaches
/// it.
const HANG: Duration = Duration::from_secs(60);

/// What becomes of a call.
#[derive(Clone, Debug)]
enum Plan {
    /// It goes through.
    Pass,
    /// Its connection is lost after the piece of its standard output that
    /// brings the text; for an empty text, before anything arrives.
    Cut(String),
    /// The same, but the machine does not notice: nobody reads what the call
    /// prints, and its pipes stay open.
    Stall(String),
    /// The connection is lost before the machine gets the call.
    Never,
    /// The connection is lost, and the machine gets the call later, when
    /// [`Line::deliver`] says so.
    Late,
    /// Nothing arrives for the time after the piece of the standard output
    /// that brings the text. Then everything does.
    Slow(String, Duration),
}

/// A transport that loses calls.
struct Line {
    inner: Spawn,
    /// For each call in turn; a call without a plan passes.
    plans: Mutex<VecDeque<Plan>>,
    late: Mutex<Vec<(Vec<String>, Input)>>,
    calls: AtomicUsize,
}

impl Line {
    fn new(inner: Spawn, plans: &[Plan]) -> Arc<Line> {
        Arc::new(Line {
            inner,
            plans: Mutex::new(plans.iter().cloned().collect()),
            late: Mutex::default(),
            calls: AtomicUsize::new(0),
        })
    }

    /// Gives the machine the calls that were late, and waits for them.
    fn deliver(&self) {
        for (command, input) in std::mem::take(&mut *self.late.lock().unwrap()) {
            let mut channel = self.inner.start(&command, input, &|| None).unwrap();
            while let Some(event) = channel.next(Some(HANG)) {
                if matches!(event, Event::Exit(_)) {
                    break;
                }
            }
        }
    }
}

impl Transport for Line {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let plan = self.plans.lock().unwrap().pop_front();
        let (text, stall) = match plan.unwrap_or(Plan::Pass) {
            Plan::Pass => return self.inner.start(command, input, stop),
            Plan::Slow(text, time) => {
                return Ok(Box::new(Slow {
                    inner: self.inner.start(command, input, stop)?,
                    text,
                    time: Some(time),
                    said: String::new(),
                }));
            }
            Plan::Cut(text) => (text, false),
            Plan::Stall(text) => (text, true),
            Plan::Never => return Ok(Box::new(Dead)),
            Plan::Late => {
                self.late.lock().unwrap().push((command.to_vec(), input));
                return Ok(Box::new(Dead));
            }
        };
        Ok(Box::new(Cutting {
            inner: Some(self.inner.start(command, input, stop)?),
            text: text.into_bytes(),
            said: Vec::new(),
            stall,
        }))
    }
}

/// A call whose connection is gone.
struct Dead;

impl Channel for Dead {
    fn next(&mut self, _: Option<Duration>) -> Option<Event> {
        Some(Event::Lost("the test cut it".into()))
    }
}

/// A call whose connection will be gone.
struct Cutting {
    inner: Option<Box<dyn Channel>>,
    text: Vec<u8>,
    said: Vec<u8>,
    stall: bool,
}

impl Channel for Cutting {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        let there = self.text.is_empty()
            || self
                .said
                .windows(self.text.len())
                .any(|w| w == &self.text[..]);
        if !there {
            let event = self.inner.as_mut()?.next(wait)?;
            if let Event::Output(Stream::Stdout, bytes) = &event {
                self.said.extend_from_slice(bytes);
            }
            return Some(event);
        }
        let inner = self.inner.take()?;
        if self.stall {
            STALLED.lock().unwrap().push(inner);
        } else {
            // Without a reader, whoever writes to it gets an error.
            inner.detach();
        }
        Some(Event::Lost("the test cut it".into()))
    }
}

/// A call whose connection stands still once.
struct Slow {
    inner: Box<dyn Channel>,
    text: String,
    time: Option<Duration>,
    said: String,
}

impl Channel for Slow {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        if self.said.contains(&self.text)
            && let Some(time) = self.time.take()
        {
            std::thread::sleep(time);
        }
        let event = self.inner.next(wait)?;
        if let Event::Output(Stream::Stdout, bytes) = &event {
            self.said.push_str(&String::from_utf8_lossy(bytes));
        }
        Some(event)
    }
}

/// The calls that nobody reads, to the end of the tests.
static STALLED: Mutex<Vec<Box<dyn Channel>>> = Mutex::new(Vec::new());

/// A shell under test: a directory whose `sh` is that shell.
struct Shell {
    name: &'static str,
    dir: PathBuf,
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn required() -> bool {
    std::env::var("RCL_TEST_SHELLS").is_ok_and(|v| v == "all")
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn shells(test: &str) -> Vec<Shell> {
    let mut found = Vec::new();
    for (name, program) in [("dash", "dash"), ("bash", "bash"), ("busybox", "busybox")] {
        let Some(path) = which(program) else {
            assert!(!required(), "the shell {name} is missing");
            eprintln!("skipped: no {name}");
            continue;
        };
        let dir =
            std::env::temp_dir().join(format!("rcl-kept-{test}-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        symlink(&path, dir.join("sh")).unwrap();
        found.push(Shell { name, dir });
    }
    found
}

impl Shell {
    fn machine(&self, plans: &[Plan]) -> (Posix, Arc<Line>) {
        let path = std::env::var("PATH").unwrap_or_default();
        let path = format!("{}:{path}", self.dir.display());
        let line = Line::new(Spawn::new().env("PATH", &path), plans);
        let transport = Arc::clone(&line) as Arc<dyn Transport>;
        (Posix::new(self.name, transport), line)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

/// How long the machine keeps what nobody fetches.
const HOLD: Duration = Duration::from_secs(120);

fn request(script: &str) -> ExecRequest {
    ExecRequest {
        cmd: ["sh", "-c", script].map(str::to_owned).to_vec(),
        keep: Some(Keep {
            hold: HOLD,
            private: false,
        }),
        ..ExecRequest::default()
    }
}

/// The limits of a call: `seconds` from now, or none.
fn within(clock: &SystemClock, seconds: Option<i64>) -> Watch<'_> {
    Watch {
        clock,
        deadline: seconds.map(|s| clock.elapsed() + s * 1_000_000_000),
    }
}

fn exec(machine: &Posix, request: &ExecRequest) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    machine.exec(request, &within(&clock, None), &mut |_, _| {})
}

/// Calls `attempt` with a deadline of so many seconds. A busy machine can
/// need all of it to start a shell, so after an answer of false there is more
/// time.
fn with_deadline(seconds: i64, attempt: impl FnMut(i64) -> bool) {
    let done = [seconds, seconds * 4, seconds * 16]
        .into_iter()
        .any(attempt);
    assert!(done, "the program did not get to its work in time");
}

/// The result of a call, or nothing if its deadline passed before the program
/// had started.
fn started(result: Result<ExecResult, Failure>) -> Option<ExecResult> {
    match result {
        Err(failure) if failure.code == Code::TIMEOUT => None,
        result => Some(result.unwrap()),
    }
}

/// How long to wait until a deadline is over.
fn after(seconds: i64) -> Duration {
    Duration::from_millis(seconds as u64 * 1000 + 100)
}

/// The process that `result` lost.
fn kept(result: ExecResult) -> Kept {
    assert_eq!(result.stopped, Some(Code::CONNECTION_LOST), "{result:?}");
    match result.fate {
        Fate::Kept(kept) => *kept,
        other => panic!("not kept: {other:?}"),
    }
}

fn resume(machine: &Posix, kept: Kept) -> Result<ExecResult, Failure> {
    let clock = SystemClock::new();
    let none = within(&clock, None);
    machine.resume(kept, &none, &none, &mut |_, _| {})
}

/// The directory of a kept process.
fn dir(kept: &Kept) -> PathBuf {
    let text = format!("{kept:?}");
    let at = text.find("/tmp/rcl-").expect("a directory");
    PathBuf::from(text[at..].split('"').next().unwrap())
}

fn until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < HANG, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: kill(2) with the signal 0 sends nothing and touches no memory.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let state = stat.rsplit(')').next().unwrap_or_default().trim_start();
    !state.starts_with('Z')
}

/// A program that notes that it runs in `file`, and prints on both outputs
/// for about a second.
fn talker(file: &Path) -> String {
    format!(
        "echo run >>'{}'; i=0; while [ $i -lt 20 ]; do i=$((i+1)); echo \"out $i\"; \
         echo \"err $i\" >&2; sleep 0.05; done; printf last; exit 5",
        file.display()
    )
}

fn lines(word: &str, last: &str) -> String {
    (1..=20)
        .map(|i| format!("{word} {i}\n"))
        .collect::<String>()
        + last
}

/// The result is the one of the process, wherever the connection is lost,
/// and also if that happens several times. The program runs once.
#[test]
fn the_result_has_no_gap_wherever_the_connection_is_lost() {
    let cut = |text: &str| Plan::Cut(text.to_owned());
    let stall = |text: &str| Plan::Stall(text.to_owned());
    let rows: Vec<(&str, Vec<Plan>)> = vec![
        ("no loss", vec![]),
        ("before the first line", vec![cut(" go\n")]),
        ("in the middle", vec![cut("out 7\n")]),
        ("before the end is told", vec![cut("last")]),
        ("the machine does not notice", vec![stall("out 7\n")]),
        (
            "three times",
            vec![cut("out 3\n"), stall("out 9\n"), cut("out 15\n")],
        ),
        (
            "while it is picked up",
            vec![cut("out 3\n"), cut(" state "), cut(""), Plan::Never],
        ),
    ];
    for shell in shells("gap") {
        for (index, (name, cuts)) in rows.iter().enumerate() {
            let name = format!("{}, {name}", shell.name);
            // The first call asks for the start of the system.
            let plans: Vec<Plan> = [Plan::Pass].into_iter().chain(cuts.clone()).collect();
            let (machine, _) = shell.machine(&plans);
            let runs = shell.file(&format!("runs-{index}"));
            let mut seen = Vec::new();
            let clock = SystemClock::new();
            let none = within(&clock, None);
            let mut sink = |stream: Stream, bytes: &[u8]| {
                if stream == Stream::Stdout {
                    seen.extend_from_slice(bytes);
                }
            };
            let mut result = machine
                .exec(&request(&talker(&runs)), &none, &mut sink)
                .unwrap();
            let mut losses = 0;
            let mut place = None;
            while matches!(result.fate, Fate::Kept(_)) {
                losses += 1;
                let kept = kept(result);
                place = Some(dir(&kept));
                result = machine.resume(kept, &none, &none, &mut sink).unwrap();
            }
            // On a busy machine one piece can bring the texts of two plans.
            let least = if name.ends_with("three times") {
                1
            } else {
                cuts.len()
            };
            assert!((least..=cuts.len()).contains(&losses), "{name}: {losses}");
            assert_eq!(result.exit, Exit::Code(5), "{name}: {result:?}");
            assert_eq!(result.stopped, None, "{name}");
            let out = String::from_utf8(result.stdout).unwrap();
            let err = String::from_utf8(result.stderr).unwrap();
            assert_eq!(out, lines("out", "last"), "{name}");
            assert_eq!(err, lines("err", ""), "{name}");
            assert_eq!(String::from_utf8(seen).unwrap(), out, "{name}: the events");
            assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n", "{name}");
            // The piece with the text of the last cut can also bring the end of
            // both outputs. Then the result is complete, and the cut takes
            // only the word that lets the machine remove the directory.
            if let Some(place) = place.filter(|_| losses == cuts.len()) {
                let stays = format!("{name}: the directory stays");
                until(&stays, || !place.exists());
            }
        }
    }
}

/// More output than the pipes take, while the machine does not notice that
/// nobody reads it: the program goes on as soon as it is picked up.
#[test]
fn a_program_that_waits_for_the_lost_connection_goes_on() {
    let script = "i=0; while [ $i -lt 30000 ]; do i=$((i+1)); \
                  echo \"$i 0123456789012345678901234567890123456789012345678901234567890123\"; done";
    for shell in shells("stall") {
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Stall("\n10 ".into())]);
        let lost = kept(exec(&machine, &request(script)).unwrap());
        std::thread::sleep(Duration::from_millis(500));
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.exit, Exit::Code(0), "{}", shell.name);
        let out = String::from_utf8(result.stdout).unwrap();
        let numbers: Vec<u32> = out
            .lines()
            .map(|l| l.split(' ').next().unwrap().parse().unwrap())
            .collect();
        assert_eq!(numbers, (1..=30000).collect::<Vec<_>>(), "{}", shell.name);
    }
}

/// The `tee` of uutils loses output when it opens two pipes and the second
/// one is too small. So it gets no room for a pipe.
#[cfg(target_os = "linux")]
#[test]
fn the_copies_cannot_open_a_pipe() {
    for shell in shells("tee") {
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("on".into())]);
        // Dropping the shell also releases the command if the wait fails.
        let pause = shell.file("pause");
        fs::write(&pause, "").unwrap();
        let script = format!(
            "echo ready >&2; echo on; while [ -e '{}' ]; do sleep 0.1; done; echo off",
            pause.display()
        );
        let lost = kept(exec(&machine, &request(&script)).unwrap());
        let place = dir(&lost);
        // The cut tells us that the copy of stdout has started. The files
        // already exist before either tee starts, so wait for data in both.
        let files = [place.join("1"), place.join("2")];
        until("both copies have written", || {
            files
                .iter()
                .all(|f| f.metadata().is_ok_and(|m| m.len() > 0))
        });
        let room = files.each_ref().map(|file| room_of_tee(file));
        fs::remove_file(pause).unwrap();
        let result = resume(&machine, lost).unwrap();
        assert_eq!(room, [Some(1), Some(1)], "{}", shell.name);
        assert_eq!(result.stdout, b"on\noff\n", "{}", shell.name);
        assert_eq!(result.stderr, b"ready\n", "{}", shell.name);
    }
}

/// How many descriptors the process can still open that copies to `file`. It
/// can have others above its limit, from the program that started the tests.
#[cfg(target_os = "linux")]
fn room_of_tee(file: &Path) -> Option<usize> {
    let file = file.to_str()?;
    let process = fs::read_dir("/proc").unwrap().flatten().find(|entry| {
        let words = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let words = String::from_utf8_lossy(&words).into_owned();
        let words: Vec<_> = words.split_terminator('\0').collect();
        words.contains(&"tee") && words.last() == Some(&file)
    })?;
    let limits = fs::read_to_string(process.path().join("limits")).ok()?;
    let line = limits.lines().find(|l| l.starts_with("Max open files"))?;
    let limit: usize = line.split_whitespace().nth(3)?.parse().ok()?;
    let open: Vec<usize> = fs::read_dir(process.path().join("fd"))
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    Some((0..limit).filter(|n| !open.contains(n)).count())
}

/// A call that never reached the machine did not start, and it does not
/// start later either.
#[test]
fn a_program_that_did_not_start_cannot_start_any_more() {
    for shell in shells("late") {
        for plan in [Plan::Never, Plan::Late] {
            let name = format!("{} {plan:?}", shell.name);
            let (machine, line) = shell.machine(&[Plan::Pass, plan]);
            let runs = shell.file("runs");
            let lost = kept(exec(&machine, &request(&talker(&runs))).unwrap());
            let place = dir(&lost);
            let failure = resume(&machine, lost).unwrap_err();
            assert_eq!(failure.code, Code::CONNECTION_LOST, "{name}: {failure}");
            assert_eq!(failure.progress, Progress::NotStarted, "{name}");
            line.deliver();
            assert!(!runs.exists(), "{name}: the program started");
            fs::remove_dir_all(&place).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }
}

/// The `mkdir` of some systems succeeds for two calls that make a directory
/// at the same moment. Only one of them has it all the same.
#[test]
fn only_one_call_has_the_directory() {
    for shell in shells("both") {
        let stub = shell.file("mkdir");
        let real = which("mkdir").unwrap();
        let text = format!(
            "#!/bin/sh\n'{}' \"$@\" 2>/dev/null\nexit 0\n",
            real.display()
        );
        fs::write(&stub, text).unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        // The later call is first.
        let (machine, line) = shell.machine(&[Plan::Pass, Plan::Late]);
        let runs = shell.file("runs");
        let lost = kept(exec(&machine, &request(&talker(&runs))).unwrap());
        let place = dir(&lost);
        let failure = resume(&machine, lost).unwrap_err();
        assert_eq!(failure.progress, Progress::NotStarted, "{}", shell.name);
        line.deliver();
        assert!(!runs.exists(), "{}: the program started", shell.name);
        fs::remove_dir_all(&place).unwrap();
        // The program is first.
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("out 3\n".into())]);
        let lost = kept(exec(&machine, &request(&talker(&runs))).unwrap());
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.exit, Exit::Code(5), "{}: {result:?}", shell.name);
        assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
    }
}

/// A call that was held up arrives while a later one reads. It takes nothing
/// from the later one.
#[test]
fn an_older_call_takes_nothing_from_a_later_one() {
    for shell in shells("older") {
        let plans = [Plan::Pass, Plan::Cut("ready\n".into()), Plan::Late];
        let (machine, line) = shell.machine(&plans);
        let script = "echo ready; sleep 1.5; echo done; exit 3";
        let lost = kept(exec(&machine, &request(script)).unwrap());
        let lost = kept(resume(&machine, lost).unwrap());
        let place = dir(&lost);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                until("the later call is not there", || {
                    fs::read_to_string(place.join("held2")).is_ok_and(|t| t.lines().count() == 2)
                });
                line.deliver();
            });
            resume(&machine, lost).unwrap()
        });
        assert_eq!(result.exit, Exit::Code(3), "{}: {result:?}", shell.name);
        assert_eq!(result.stdout, b"ready\ndone\n", "{}", shell.name);
        until("the directory stays", || !place.exists());
    }
}

/// The rest of a large output starts at the right byte, wherever the loss
/// was.
#[test]
fn a_large_output_goes_on_at_the_right_byte() {
    let whole: String = (1..=30000).map(|n| format!("{n}\n")).collect();
    for shell in shells("large") {
        for cut in ["\n9\n", "\n13000\n", "\n29999\n"] {
            let name = format!("{} {cut:?}", shell.name);
            let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut(cut.to_owned())]);
            let script = "i=0; while [ $i -lt 30000 ]; do i=$((i+1)); echo $i; done; sleep 0.3";
            let lost = kept(exec(&machine, &request(script)).unwrap());
            let result = resume(&machine, lost).unwrap();
            assert_eq!(result.exit, Exit::Code(0), "{name}");
            assert!(
                result.stdout == whole.as_bytes(),
                "{name}: the output differs"
            );
        }
    }
}

/// The answer that the program did not start can be lost too. The next call
/// gives it again.
#[test]
fn the_answer_that_nothing_started_can_be_lost_too() {
    for shell in shells("again") {
        let plans = [Plan::Pass, Plan::Never, Plan::Cut(String::new())];
        let (machine, _) = shell.machine(&plans);
        let lost = kept(exec(&machine, &request("echo done")).unwrap());
        let place = dir(&lost);
        let lost = kept(resume(&machine, lost).unwrap());
        until("the lost call does nothing", || place.join("none").exists());
        let failure = resume(&machine, lost).unwrap_err();
        assert_eq!(failure.progress, Progress::NotStarted, "{}", shell.name);
        fs::remove_dir_all(&place).unwrap();
    }
}

/// The program ran, nobody heard of its start, and the machine has removed
/// its directory by the time that the engine asks, as after a laptop slept.
/// The engine must not take that for a program that did not start.
#[test]
fn a_directory_that_is_too_old_proves_nothing() {
    for shell in shells("old") {
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut(String::new())]);
        let runs = shell.file("runs");
        let mut request = request(&format!("echo run >>'{}'", runs.display()));
        request.keep = Some(Keep {
            hold: Duration::from_secs(1),
            private: false,
        });
        let lost = kept(exec(&machine, &request).unwrap());
        let place = dir(&lost);
        // The loss can be faster than the shell. Then nothing starts, and the
        // directory never comes. A shell that is only slow makes it later.
        let given_up = Instant::now() + Duration::from_secs(5);
        while !runs.exists() && Instant::now() < given_up {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1100));
        until("the directory stays", || !place.exists());
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.fate, Fate::Gone, "{}: {result:?}", shell.name);
        fs::remove_dir_all(&place).unwrap();
    }
}

/// A loss right at the start leaves two cases, and the answer is exact in
/// both: the program did not start, or it has its result.
#[test]
fn a_loss_at_the_start_leaves_no_doubt() {
    for shell in shells("early") {
        for (index, cut) in ["", "", "rclmark-", "rclmark-"].iter().enumerate() {
            let name = format!("{} {index} {cut:?}", shell.name);
            let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut((*cut).to_owned())]);
            let runs = shell.file(&format!("runs-{index}"));
            let script = format!("echo run >>'{}'; echo done", runs.display());
            let lost = kept(exec(&machine, &request(&script)).unwrap());
            if index % 2 == 1 {
                std::thread::sleep(Duration::from_millis(300));
            }
            match resume(&machine, lost) {
                Ok(result) => {
                    assert_eq!(result.exit, Exit::Code(0), "{name}: {result:?}");
                    assert_eq!(result.stdout, b"done\n", "{name}");
                    assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n", "{name}");
                }
                Err(failure) => {
                    assert_eq!(failure.progress, Progress::NotStarted, "{name}: {failure}");
                    std::thread::sleep(Duration::from_millis(300));
                    assert!(!runs.exists(), "{name}: the program started");
                }
            }
        }
    }
}

/// The directory of a program that started is not there any longer, as
/// after a restart of the machine. That says nothing about its end.
#[test]
fn a_program_that_is_gone_has_no_result() {
    for shell in shells("gone") {
        let name = shell.name;
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into())]);
        let script = "echo ready; sleep 1; exit 0";
        let lost = kept(exec(&machine, &request(script)).unwrap());
        // The shell can still write into it.
        let place = dir(&lost);
        let moved = shell.file("moved");
        fs::rename(&place, &moved).unwrap_or_else(|_| fs::remove_dir_all(&place).unwrap());
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.fate, Fate::Gone, "{name}: {result:?}");
        assert_eq!(result.stdout, b"ready\n", "{name}");

        // Something ended the program and its shell.
        let pids = shell.file("pids");
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into())]);
        let script = format!("echo $$ $PPID >'{}'; echo ready; sleep 60", pids.display());
        let lost = kept(exec(&machine, &request(&script)).unwrap());
        let text = fs::read_to_string(&pids).unwrap();
        let place = dir(&lost);
        let who = fs::read_to_string(place.join("who")).unwrap();
        let group: i32 = who.lines().nth(1).unwrap().parse().unwrap();
        // SAFETY: kill(2) touches no memory; the group is the one of the call.
        assert_eq!(unsafe { libc::kill(-group, libc::SIGKILL) }, 0, "{text}");
        until("the group stays", || !alive(group));
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.fate, Fate::Gone, "{name}: {result:?}");
        until("the directory stays", || !place.exists());
    }
}

/// A signal that ends the program is told from an exit code, with and
/// without a loss.
#[test]
fn a_signal_is_no_exit_code() {
    let rows = [
        ("kill -KILL $$", Exit::Signal(9)),
        ("kill -SEGV $$", Exit::Signal(11)),
        ("exit 137", Exit::Code(137)),
        ("exit 255", Exit::Code(255)),
    ];
    for shell in shells("signal") {
        for (script, want) in rows {
            for cuts in [vec![], vec![Plan::Pass, Plan::Cut("ready\n".into())]] {
                let name = format!("{} {script} {cuts:?}", shell.name);
                let (machine, _) = shell.machine(&cuts);
                let script = format!("echo ready; sleep 0.2; {script}");
                let mut result = exec(&machine, &request(&script)).unwrap();
                if !cuts.is_empty() {
                    result = resume(&machine, kept(result)).unwrap();
                }
                assert_eq!(result.exit, want, "{name}: {result:?}");
                assert_eq!(result.stderr, b"", "{name}: the shell said something");
            }
        }
    }
}

/// A program that cannot start fails as every other one.
#[test]
fn a_program_that_cannot_start_fails_as_every_other() {
    for shell in shells("start") {
        let script = shell.file("script");
        fs::write(&script, "#!/does/not/exist\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        for (program, code) in [
            ("rcl-does-not-exist", Code::PROGRAM_NOT_FOUND),
            (script.to_str().unwrap(), Code::START_FAILED),
        ] {
            let name = format!("{} {program}", shell.name);
            let (machine, _) = shell.machine(&[]);
            let mut request = request("");
            request.cmd = vec![program.to_owned()];
            let failure = exec(&machine, &request).unwrap_err();
            request.keep = None;
            let plain = exec(&machine, &request).unwrap_err();
            assert_eq!(failure.code, code, "{name}: {failure}");
            assert_eq!(failure.progress, Progress::NotStarted, "{name}");
            // bash says something of its own only without the keeping.
            let end = |f: &Failure| f.message.to_string();
            let (kept, plain) = (end(&failure), end(&plain));
            assert!(
                plain.starts_with(kept.split(": interpreter").next().unwrap()),
                "{name}: {kept} | {plain}"
            );
        }
    }
}

/// The deadline ends the program with what it started: during the call, and
/// after a loss if it passed meanwhile. A program that ended meanwhile
/// counts with its result.
#[test]
fn the_deadline_ends_a_program_that_still_runs() {
    for shell in shells("deadline") {
        for lost in [false, true] {
            with_deadline(1, |seconds| {
                let name = format!("{} lost: {lost}", shell.name);
                let cut = [Plan::Pass, Plan::Cut("ready\n".into())];
                let (machine, _) = shell.machine(if lost { &cut } else { &[] });
                let pids = shell.file(&format!("pids-{seconds}"));
                let gone = |text: String| {
                    for pid in text.split_whitespace() {
                        let pid = pid.parse().unwrap();
                        until(&format!("{name}: {pid} is left"), || !alive(pid));
                    }
                };
                let script = format!(
                    "sleep 300 & echo $$ $! >'{}'; echo ready; wait",
                    pids.display()
                );
                let clock = SystemClock::new();
                let watch = within(&clock, Some(seconds));
                let result = machine.exec(&request(&script), &watch, &mut |_, _| {});
                let Some(mut result) = started(result) else {
                    return false;
                };
                if result.stopped == Some(Code::TIMEOUT) && result.stdout.is_empty() {
                    gone(fs::read_to_string(&pids).unwrap_or_default());
                    return false;
                }
                if lost {
                    let kept = kept(result);
                    std::thread::sleep(after(seconds));
                    let late = within(&clock, None);
                    result = machine.resume(kept, &watch, &late, &mut |_, _| {}).unwrap();
                }
                assert_eq!(result.stopped, Some(Code::TIMEOUT), "{name}: {result:?}");
                assert_eq!(result.fate, Fate::Ended, "{name}");
                assert_eq!(result.stdout, b"ready\n", "{name}");
                gone(fs::read_to_string(&pids).unwrap());
                true
            });
        }

        with_deadline(1, |seconds| {
            let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into())]);
            let clock = SystemClock::new();
            let watch = within(&clock, Some(seconds));
            let script = "echo ready; sleep 0.2; echo done; exit 3";
            let result = machine.exec(&request(script), &watch, &mut |_, _| {});
            let Some(lost) = started(result) else {
                return false;
            };
            if lost.stopped == Some(Code::TIMEOUT) {
                return false;
            }
            std::thread::sleep(after(seconds));
            let late = within(&clock, None);
            let result = machine
                .resume(kept(lost), &watch, &late, &mut |_, _| {})
                .unwrap();
            if result.stopped == Some(Code::TIMEOUT) {
                return false;
            }
            assert_eq!(result.exit, Exit::Code(3), "{}: {result:?}", shell.name);
            assert_eq!(result.stdout, b"ready\ndone\n", "{}", shell.name);
            true
        });
    }
}

/// The program ended in time, and the machine told that only after the
/// deadline: its result counts.
#[test]
fn an_end_that_arrives_after_the_deadline_counts() {
    for shell in shells("slow") {
        with_deadline(2, |seconds| {
            let slow = Plan::Slow(" go\n".into(), after(seconds));
            let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into()), slow]);
            let clock = SystemClock::new();
            let watch = within(&clock, Some(seconds));
            let script = "echo ready; sleep 1; echo done; exit 3";
            let result = machine.exec(&request(script), &watch, &mut |_, _| {});
            let Some(lost) = started(result) else {
                return false;
            };
            if lost.stopped == Some(Code::TIMEOUT) {
                return false;
            }
            let late = within(&clock, None);
            let result = machine
                .resume(kept(lost), &watch, &late, &mut |_, _| {})
                .unwrap();
            if result.stopped == Some(Code::TIMEOUT) {
                return false;
            }
            assert_eq!(result.exit, Exit::Code(3), "{}: {result:?}", shell.name);
            assert_eq!(result.stopped, None, "{}", shell.name);
            assert_eq!(result.stdout, b"ready\ndone\n", "{}", shell.name);
            true
        });
    }
}

/// A machine that cannot keep a process runs it as every other one, and is
/// not asked again.
#[test]
fn a_machine_that_cannot_keep_a_process_runs_it_directly() {
    for shell in shells("unkept") {
        // Everything but `tee`.
        let tools = shell.file("tools");
        fs::create_dir(&tools).unwrap();
        symlink(shell.file("sh"), tools.join("sh")).unwrap();
        for tool in [
            "cat", "mkdir", "mv", "rm", "sleep", "ps", "sysctl", "dd", "wc", "stat",
        ] {
            if let Some(path) = which(tool) {
                symlink(path, tools.join(tool)).unwrap();
            }
        }
        let line = Line::new(Spawn::new().env("PATH", tools.to_str().unwrap()), &[]);
        let machine = Posix::new("bare", Arc::clone(&line) as Arc<dyn Transport>);
        // The system, the call that cannot keep it, and the call itself.
        for calls in [3, 4] {
            let result = exec(&machine, &request("echo out; exit 4")).unwrap();
            assert_eq!(result.exit, Exit::Code(4), "{}: {result:?}", shell.name);
            assert_eq!(result.stdout, b"out\n", "{}", shell.name);
            assert_eq!(line.calls.load(Ordering::SeqCst), calls, "{}", shell.name);
        }
    }
}

/// A `tee` that cannot write everything, as with a full disk: nobody sees
/// it while the connection lasts, and after a loss the result says that a
/// part is missing.
#[test]
fn a_full_disk_costs_the_result_only_after_a_loss() {
    for shell in shells("full") {
        let real = which("tee").unwrap();
        let stub = shell.file("tee");
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\n'{}' /dev/null\nprintf short >\"$1\"\nexit 1\n",
                real.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let script = "echo ready; sleep 0.3; echo more; exit 0";
        let (machine, _) = shell.machine(&[]);
        let result = exec(&machine, &request(script)).unwrap();
        assert_eq!(result.exit, Exit::Code(0), "{}: {result:?}", shell.name);
        assert_eq!(result.stdout, b"ready\nmore\n", "{}", shell.name);

        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into())]);
        let lost = kept(exec(&machine, &request(script)).unwrap());
        let result = resume(&machine, lost).unwrap();
        assert_eq!(result.fate, Fate::Short, "{}: {result:?}", shell.name);
    }
}

/// Nobody comes back: the machine removes the directory by itself.
#[test]
fn what_nobody_fetches_does_not_stay() {
    for shell in shells("hold") {
        let (machine, _) = shell.machine(&[Plan::Pass, Plan::Cut("ready\n".into())]);
        let mut request = request("echo ready; sleep 0.5");
        request.keep = Some(Keep {
            hold: Duration::from_secs(1),
            private: false,
        });
        let place = dir(&kept(exec(&machine, &request).unwrap()));
        assert!(place.exists(), "{}", shell.name);
        until("the directory stays", || !place.exists());
    }
}

/// An output that is not public is kept in the memory of the machine, and a
/// machine without a directory for that does not keep the process.
#[test]
fn an_output_that_is_not_public_stays_in_memory() {
    for shell in shells("private") {
        let memory = Path::new("/dev/shm").is_dir();
        let cut = [Plan::Pass, Plan::Cut("ready\n".into())];
        let (machine, _) = shell.machine(if memory { &cut } else { &[] });
        let mut request = request("echo ready; sleep 0.2; echo done");
        request.keep = Some(Keep {
            hold: HOLD,
            private: true,
        });
        let mut result = exec(&machine, &request).unwrap();
        if memory {
            let kept = kept(result);
            assert!(format!("{kept:?}").contains("/dev/shm/rcl-"), "{kept:?}");
            result = resume(&machine, kept).unwrap();
        }
        assert_eq!(result.exit, Exit::Code(0), "{}: {result:?}", shell.name);
        assert_eq!(result.stdout, b"ready\ndone\n", "{}", shell.name);
    }
}

/// The program sees nothing of its keeping: its input is empty, it has no
/// other open files than the three, and its `PATH` and directory are those
/// of the request.
#[test]
fn the_program_sees_nothing_of_it() {
    for shell in shells("plain") {
        let (machine, _) = shell.machine(&[]);
        let script = "cat; for i in 3 4 5 6 7 8 9; do (: >&$i) 2>/dev/null && echo \"open $i\"; done; \
                      umask; pwd; echo \"$PATH\"; echo \"$ONE\"; trap; true";
        let mut request = request(script);
        let path = std::env::var("PATH").unwrap_or_default();
        request.env = vec![
            ("PATH".into(), format!("/one:{path}")),
            ("ONE".into(), "it's 1".into()),
        ];
        request.workdir = Some(shell.dir.to_str().unwrap().to_owned());
        let result = exec(&machine, &request).unwrap();
        request.keep = None;
        let plain = exec(&machine, &request).unwrap();
        assert_eq!(result, plain, "{}", shell.name);
        assert_eq!(result.exit, Exit::Code(0), "{}: {result:?}", shell.name);
    }
}

/// A signal of the program to its own group, as `kill 0` in a script, does
/// not reach the shell that has to tell how the program ended.
#[test]
fn a_signal_to_the_own_group_is_an_end_as_every_other() {
    for shell in shells("group") {
        // Some shells tell the end by TERM only with an exit code
        // (sessions.md, section 5.4).
        let rows = [
            ("TERM", vec![Exit::Signal(15), Exit::Code(143)]),
            ("HUP", vec![Exit::Signal(1)]),
        ];
        for (signal, ends) in rows {
            for cuts in [vec![], vec![Plan::Pass, Plan::Cut("ready\n".into())]] {
                let name = format!("{} {signal} {cuts:?}", shell.name);
                let (machine, _) = shell.machine(&cuts);
                let script = format!("echo ready; sleep 0.2; kill -{signal} 0; sleep 60");
                let mut result = exec(&machine, &request(&script)).unwrap();
                if !cuts.is_empty() {
                    result = resume(&machine, kept(result)).unwrap();
                }
                assert!(ends.contains(&result.exit), "{name}: {result:?}");
                assert_eq!(result.stopped, None, "{name}");
                assert_eq!(result.stdout, b"ready\n", "{name}");
            }
        }
    }
}

/// An output that ends with what can be the start of the line of the shell
/// is complete, also if the line never comes.
#[test]
fn no_byte_is_held_back_at_the_end() {
    for shell in shells("held") {
        let name = shell.name;
        let ready = shell.file("ready");
        let script = format!(
            "printf 'waiting for the server'; : >'{}'; sleep 60",
            ready.display()
        );
        with_deadline(2, |seconds| {
            let _ = fs::remove_file(&ready);
            let (machine, _) = shell.machine(&[]);
            let clock = SystemClock::new();
            let mut seen = Vec::new();
            let result = machine.exec(
                &request(&script),
                &within(&clock, Some(seconds)),
                &mut |_, bytes| seen.extend_from_slice(bytes),
            );
            let Some(result) = started(result).filter(|_| ready.exists()) else {
                return false;
            };
            assert_eq!(result.stopped, Some(Code::TIMEOUT), "{name}: {result:?}");
            // What passes the output on can be slower than the program.
            if result.stdout.is_empty() {
                return false;
            }
            assert_eq!(result.stdout, b"waiting for the server", "{name}");
            assert_eq!(seen, result.stdout, "{name}: the events");
            true
        });

        // The shell ends with the program, and so does what passes the
        // output on. The pause gives it the time to do that.
        with_deadline(1, |seconds| {
            let (machine, _) = shell.machine(&[]);
            let script = format!("printf 'waiting for the server'; sleep {seconds}; kill -KILL 0");
            let result = exec(&machine, &request(&script)).unwrap();
            assert_eq!(result.fate, Fate::Gone, "{name}: {result:?}");
            if result.stdout.is_empty() {
                return false;
            }
            assert_eq!(result.stdout, b"waiting for the server", "{name}");
            true
        });
    }
}

/// The type of the sessions below: a machine that waits as long as its second
/// part says.
struct Road(&'static SessionInfo, i64);

static ROAD_INFO: SessionInfo = SessionInfo {
    contract: "test",
    name: "road",
    settings: &[],
    via: None,
    profile: Profile::Argument(0),
    reconnect: true,
    concurrent: true,
};
static ROAD: Road = Road(&ROAD_INFO, 60 * SECOND);
static SHORT_ROAD: Road = Road(&ROAD_INFO, 5 * SECOND);

impl SessionType for Road {
    fn info(&self) -> &'static SessionInfo {
        self.0
    }

    fn open(&self, _: &Bound, _: Below<'_>, _: &Watch<'_>, _: &Means) -> Opened {
        unreachable!("the provider of the test opens every session")
    }

    fn reconnect_timeout(&self, _: &Bound) -> Option<i64> {
        Some(self.1)
    }
}

/// Opens every session to the machine of one line.
struct Roads {
    path: String,
    line: Arc<Line>,
    /// The failures of the next openings.
    failures: Mutex<VecDeque<Option<Code>>>,
}

struct Way(Posix);

impl Connection for Way {
    fn machine(&self) -> &dyn Machine {
        &self.0
    }

    fn close(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Provider for Roads {
    fn open(&self, _: &'static dyn SessionType, _: &Bound, _: Below<'_>, _: &Watch<'_>) -> Opened {
        let failure = self.failures.lock().unwrap().pop_front().flatten();
        let transport = Arc::clone(&self.line) as Arc<dyn Transport>;
        let connection = match failure {
            Some(code) => Err(Failure::new(
                code,
                Progress::NotStarted,
                "the test fails it",
            )),
            None => Ok(Arc::new(Way(Posix::new(&self.path, transport))) as Arc<dyn Connection>),
        };
        Opened {
            machine: self.path.clone(),
            connection,
        }
    }
}

/// The openings and the waits of a run.
#[derive(Default)]
struct Lines(Vec<String>);

impl Sink for Lines {
    fn event(&mut self, event: &Told<'_>) {
        match event {
            Told::Opening { .. } => self.0.push("opening".to_owned()),
            Told::Waiting { wait, .. } => self.0.push(format!("waiting {}s", wait / SECOND)),
            _ => {}
        }
    }
}

impl Shell {
    /// Runs `script` with one try over a session of the type `ty`.
    fn run(
        &self,
        ty: &'static Road,
        script: &str,
        plans: &[Plan],
        failures: &[Option<Code>],
    ) -> (RunResult, Vec<String>) {
        let (_, line) = self.machine(plans);
        let roads = Roads {
            path: self.name.to_owned(),
            line,
            failures: Mutex::new(failures.iter().copied().collect()),
        };
        let step = Invocation::new(&EXEC, at(2))
            .arg("cmd", lit(at(2), strs(&["sh", "-c", script])))
            .unwrap()
            .policy(Policy::Attempts, lit(at(2), Value::int(1)))
            .target(SessionAddr::Row {
                outward: 0,
                index: 0,
            });
        let bind = Binding {
            row: 0,
            pos: at(1),
            args: Vec::new(),
        };
        let mut seq = Sequence::new(0, vec![Step::Session(bind), Step::Invoke(step)]);
        seq.sessions = vec![SessionRow::new(SessionKind::Managed, "web", Some(ty))];
        let clock = SystemClock::new();
        let mut sink = Lines::default();
        let mut env = Env {
            clock: &clock,
            sink: &mut sink,
            mode: &Run,
            target: &Local,
            provider: &roads,
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: engine::RunInfo::default(),
        };
        let result = engine::run(&program(seq), &mut env, Vec::new());
        (result, sink.0)
    }
}

fn failed(result: &RunResult) -> (Code, String) {
    let error = result.error.as_ref().expect("the run failed");
    (error.code, error.message.to_string())
}

/// Nobody knows how far a program came whose shell was ended with it, so
/// nothing starts it again.
#[test]
fn a_program_that_is_gone_does_not_start_again() {
    for shell in shells("again") {
        let runs = shell.file("runs");
        let script = format!("echo run >>'{}'; sleep 0.3; kill -KILL 0", runs.display());
        let (result, lines) = shell.run(&ROAD, &script, &[], &[]);
        let (code, message) = failed(&result);
        assert_eq!(code, Code::CONNECTION_LOST, "{}: {message}", shell.name);
        assert!(message.contains("is not there any longer"), "{message}");
        assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n", "{lines:?}");
    }
}

/// A machine that accepts each login and then says nothing about the program
/// has the time of the session, once.
#[test]
fn a_machine_that_only_accepts_the_login_ends_the_wait() {
    for shell in shells("silent") {
        let runs = shell.file("runs");
        let script = format!("echo run >>'{}'; echo ready; sleep 2", runs.display());
        let mut plans = vec![Plan::Pass, Plan::Cut("ready\n".into())];
        plans.extend(vec![Plan::Never; 1000]);
        let start = Instant::now();
        let (result, lines) = shell.run(&SHORT_ROAD, &script, &plans, &[]);
        assert!(start.elapsed() < HANG, "{:?}", start.elapsed());
        let (code, message) = failed(&result);
        assert_eq!(code, Code::CONNECTION_LOST, "{}: {message}", shell.name);
        let why = "it accepts the login, but did not answer within 5s";
        assert!(message.contains(why), "{message}");
        // After the third question the next pause would be too long.
        let want = [
            "opening",
            "opening",
            "waiting 1s",
            "opening",
            "waiting 3s",
            "opening",
        ];
        assert_eq!(lines, want, "{}", shell.name);
        assert_eq!(fs::read_to_string(&runs).unwrap(), "run\n");
    }
}

/// The session below the one of the program was lost too, which only the
/// opening shows. That is no reason to give the program up.
#[test]
fn a_loss_while_the_session_opens_again_is_one_more_try() {
    for shell in shells("below") {
        let script = "echo ready; sleep 0.5; echo done; exit 3";
        let plans = [Plan::Pass, Plan::Cut("ready\n".into())];
        let lost = Some(Code::CONNECTION_LOST);
        let (result, _) = shell.run(&ROAD, script, &plans, &[None, lost, None]);
        let (code, message) = failed(&result);
        assert_eq!(
            code,
            Code::UNACCEPTED_EXIT_CODE,
            "{}: {message}",
            shell.name
        );

        // It ends when the sessions do not come back.
        let (result, lines) = shell.run(&ROAD, script, &plans, &[&[None][..], &[lost; 9]].concat());
        let (code, message) = failed(&result);
        assert_eq!(code, Code::CONNECTION_LOST, "{}: {message}", shell.name);
        assert_eq!(lines.len(), 5, "{lines:?}");
    }
}

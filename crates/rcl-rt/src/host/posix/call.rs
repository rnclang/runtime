//! One call of a [`Posix`](super::Posix) machine: the framing of its two
//! outputs, how it ended, and the end of its process at a deadline or a
//! cancellation.
//!
//! The standard output starts with the report of the bootstrap, the mark
//! followed by the process id and whether the shell leads a group; the
//! standard error starts with the mark alone. What comes before is not the
//! call's. A script whose output is a program's, `exec` and `read`, prints
//! the mark and `go` on both outputs when the program starts. A failure is
//! one line on the standard error with the mark and `fail`. After `go` it
//! says that the program could not start.

use std::hash::{BuildHasher, RandomState};
use std::io::{Cursor, Read};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::keep::{Keeping, State, Told, Word, never_started};
use super::{COMMAND, Channel, Event, Input, KILL, POLL, Script, Transport, empty, how, with_said};
use crate::clock::{SystemClock, Watch};
use crate::diag::Code;
use crate::host::feed::Feed;
use crate::host::{ExecResult, Exit, Failure, Fate, Kept, Progress, Stream, why};
use crate::message::{Message, public};
use crate::say;

/// How long the machine waits for the start of the script that ends a
/// process. The deadline of the call has passed by then, or the run is
/// canceled, so neither can limit this wait.
const KILLER_START: Duration = Duration::from_secs(10);

/// How long a call whose input is held open waits for the end of its
/// process after the signals: the five seconds of `kill.sh`, and time for a
/// slow connection.
pub(super) const GONE: Duration = Duration::from_secs(10);

/// How long a call that picks up a process whose deadline has passed waits
/// for the state of the process.
const ASKED: Duration = Duration::from_secs(60);

/// How long a call that picks up a process whose deadline has passed reads
/// what the process printed before, and how long a pause in it can be.
const LATE: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(300);

/// The exit code of the script of `receive` that could not remove its new
/// file.
const LEFT: i32 = 144;

/// The limits of work that a call still does when its own limits have
/// passed: to end its process and to remove what it left. Nothing cancels
/// it, and it has a deadline of its own.
pub(super) struct Grace {
    clock: SystemClock,
    limit: Duration,
}

impl Grace {
    /// `limit` from now.
    pub(super) fn new(limit: Duration) -> Grace {
        Grace {
            clock: SystemClock::new(),
            limit,
        }
    }

    pub(super) fn watch(&self) -> Watch<'_> {
        Watch {
            clock: &self.clock,
            deadline: Some(i64::try_from(self.limit.as_nanos()).unwrap_or(i64::MAX)),
        }
    }
}

/// How much text before the report of the bootstrap a call keeps, for the
/// message of a transport that refused.
const HEAD: usize = 64 * 1024;

/// What the output of a script is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// The result of the call, read at its end.
    Plain,
    /// After `go`, the output of a program, kept for the result.
    Program,
    /// After `go`, the content of a file, handed on and not kept.
    Content,
}

/// What a script that ended well printed.
pub(super) struct Done {
    /// Its standard output, without the lines of warnings.
    pub(super) stdout: Vec<u8>,
    /// The warnings: their kind and their reason.
    pub(super) warnings: Vec<(String, String)>,
}

/// One output of a call.
#[derive(Default)]
struct Side {
    /// What came before the head, while the head is not found.
    head: Option<Vec<u8>>,
    /// What came after the head, up to `go`.
    body: Vec<u8>,
    /// Whether `go` came.
    go: bool,
    /// What came after `go`, if it is kept.
    program: Vec<u8>,
}

/// How a call ended.
enum End {
    Exit(Exit),
    Lost(Message),
    /// The shell said how its kept program ended.
    Told(Told),
}

/// A call that runs.
pub(super) struct Call {
    channel: Option<Box<dyn Channel>>,
    mark: String,
    kind: Kind,
    out: Side,
    err: Side,
    /// The process id of the shell and whether it leads a group.
    report: Option<(u32, bool)>,
    end: Option<End>,
    /// For a program that outlives the connection.
    keeping: Option<Keeping>,
}

/// The start that all marks have.
pub(super) const MARK: &str = "rclmark-";

/// A mark that is new for each call.
pub(in crate::host) fn mark() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // Each `RandomState` has keys of its own, which the system seeds.
    let a = RandomState::new().hash_one(nanos);
    let b = RandomState::new().hash_one((nanos, a));
    format!("{MARK}{a:016x}{b:016x}")
}

/// The position of the first `needle` in `haystack`.
pub(in crate::host) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The text of the output of a program, without the space at its ends.
fn said(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

impl Call {
    /// Starts `script` with `payload` after it on the standard input. The
    /// limits of `watch` end the wait for the start.
    pub(super) fn start(
        transport: &dyn Transport,
        script: &str,
        payload: Input,
        kind: Kind,
        watch: &Watch<'_>,
    ) -> Result<Call, Failure> {
        let mark = mark();
        let lines = script.matches('\n').count();
        let header = format!("{mark}\n{lines}\n{script}").into_bytes();
        let input: Input = Box::new(Cursor::new(header).chain(payload));
        let command: Vec<String> = COMMAND.iter().map(|s| (*s).to_owned()).collect();
        let channel = transport.start(&command, input, &|| watch.stop())?;
        Ok(Call {
            channel: Some(channel),
            mark,
            kind,
            out: Side {
                head: Some(Vec::new()),
                ..Side::default()
            },
            err: Side {
                head: Some(Vec::new()),
                ..Side::default()
            },
            report: None,
            end: None,
            keeping: None,
        })
    }

    /// Starts `script` as [`start`](Call::start) does, for the program that
    /// `kept` describes: the first call for it if nothing named its mark
    /// yet, and otherwise a call that picks it up.
    pub(super) fn start_kept(
        transport: &dyn Transport,
        script: &str,
        mut kept: Kept,
        watch: &Watch<'_>,
    ) -> Result<Call, Box<(Failure, Kept)>> {
        let word = Word::default();
        let input: Input = Box::new(word.input());
        let mut call = match Call::start(transport, script, input, Kind::Program, watch) {
            Ok(call) => call,
            Err(failure) => return Err(Box::new((failure, kept))),
        };
        if kept.mark.is_empty() {
            kept.mark.clone_from(&call.mark);
        }
        call.out.program = std::mem::take(&mut kept.stdout);
        call.err.program = std::mem::take(&mut kept.stderr);
        call.keeping = Some(Keeping::new(kept, &call.mark, word));
        Ok(call)
    }

    /// Takes the next event of the channel, waiting at most `wait`. Gives
    /// the output of a program to `sink`. Gives false if nothing came.
    fn step(&mut self, wait: Option<Duration>, sink: &mut dyn FnMut(Stream, &[u8])) -> bool {
        let Some(channel) = &mut self.channel else {
            return false;
        };
        match channel.next(wait) {
            None => false,
            Some(Event::Output(stream, bytes)) => {
                self.feed(stream, &bytes, sink);
                if let Some(told) = self.keeping.as_ref().and_then(Keeping::told) {
                    self.end = Some(End::Told(told));
                }
                true
            }
            Some(Event::Exit(exit)) => {
                self.end = Some(End::Exit(exit));
                true
            }
            Some(Event::Lost(message)) => {
                self.end = Some(End::Lost(message));
                true
            }
        }
    }

    fn feed(&mut self, stream: Stream, bytes: &[u8], sink: &mut dyn FnMut(Stream, &[u8])) {
        let side = match stream {
            Stream::Stdout => &mut self.out,
            Stream::Stderr => &mut self.err,
        };
        let Some(head) = &mut side.head else {
            self.body(stream, bytes, sink);
            return;
        };
        head.extend_from_slice(bytes);
        let mark = self.mark.as_bytes();
        let Some(at) = find(head, mark) else {
            if head.len() > HEAD {
                head.drain(..head.len() - HEAD);
            }
            return;
        };
        let after = &head[at + mark.len()..];
        let rest = match stream {
            Stream::Stdout => {
                let Some(nl) = after.iter().position(|b| *b == b'\n') else {
                    return;
                };
                let line = String::from_utf8_lossy(&after[..nl]).into_owned();
                let mut words = line.split_whitespace();
                let pid = words.next().and_then(|w| w.parse().ok());
                let group = words.next() == Some("1");
                self.report = pid.map(|pid| (pid, group));
                after[nl + 1..].to_vec()
            }
            Stream::Stderr => after.strip_prefix(b"\n").unwrap_or(after).to_vec(),
        };
        side.head = None;
        self.body(stream, &rest, sink);
    }

    /// Takes bytes after the head of an output.
    fn body(&mut self, stream: Stream, bytes: &[u8], sink: &mut dyn FnMut(Stream, &[u8])) {
        let kind = self.kind;
        let go = format!("{} go\n", self.mark).into_bytes();
        let side = match stream {
            Stream::Stdout => &mut self.out,
            Stream::Stderr => &mut self.err,
        };
        // The content of a file is the output of a program. What comes on the
        // standard error meanwhile is the script's, such as its failure.
        let own = kind == Kind::Content && stream == Stream::Stderr;
        if kind == Kind::Plain || (own && side.go) {
            side.body.extend_from_slice(bytes);
            return;
        }
        if side.go {
            self.program(stream, bytes, sink);
            return;
        }
        side.body.extend_from_slice(bytes);
        let Some(at) = find(&side.body, &go) else {
            return;
        };
        let program = side.body.split_off(at)[go.len()..].to_vec();
        side.go = true;
        if own {
            side.body.extend_from_slice(&program);
        } else {
            self.program(stream, &program, sink);
        }
    }

    /// Takes what came after `go`: the output of the program, or what the
    /// shell said if it could not start the program, with its report, which
    /// the sink does not get.
    fn program(&mut self, stream: Stream, bytes: &[u8], sink: &mut dyn FnMut(Stream, &[u8])) {
        let printed;
        let bytes = match &mut self.keeping {
            None => bytes,
            Some(keeping) => {
                printed = keeping.take(stream, bytes);
                &printed[..]
            }
        };
        let side = match stream {
            Stream::Stdout => &mut self.out,
            Stream::Stderr => &mut self.err,
        };
        if self.kind == Kind::Program {
            side.program.extend_from_slice(bytes);
        }
        let end = match stream {
            Stream::Stderr => {
                let before = self.err.program.len().saturating_sub(bytes.len());
                self.report_of_shell(before)
                    .map(|at| at.saturating_sub(before))
            }
            Stream::Stdout => None,
        };
        let bytes = &bytes[..end.unwrap_or(bytes.len())];
        if !bytes.is_empty() {
            sink(stream, bytes);
        }
    }

    /// Where in the output of the program the shell reports that it could not
    /// start it. Only a report that ends after `from` counts. No program
    /// knows the mark. A shell says little before that, so a longer output is
    /// not searched.
    fn report_of_shell(&self, from: usize) -> Option<usize> {
        let said = &self.err.program;
        if self.kind != Kind::Program || said.len() > HEAD {
            return None;
        }
        // The shell that started the program says it, also if a later call
        // brings its output.
        let mark = match &self.keeping {
            Some(keeping) => &keeping.kept.mark,
            None => &self.mark,
        };
        let report = format!("{mark} fail ").into_bytes();
        let from = from.saturating_sub(report.len());
        find(&said[from..], &report).map(|at| from + at)
    }

    /// The failure that a script reported, if it did. The script of `exec`
    /// can do that after `go`, if the program did not start.
    fn record(&self) -> Option<Failure> {
        let prefix = format!("{} fail ", self.mark).into_bytes();
        let (said_by, at) = match self.report_of_shell(0) {
            Some(at) => (&self.err.program, at),
            None => (&self.err.body, find(&self.err.body, &prefix)?),
        };
        let line = &said_by[at + prefix.len()..];
        let line = line.split(|b| *b == b'\n').next().unwrap_or_default();
        let line = String::from_utf8_lossy(line).into_owned();
        let mut fields = line.splitn(3, ' ');
        let code = fields.next()?.parse().ok()?;
        let changed = fields.next() == Some("1");
        let text = fields.next().unwrap_or_default();
        let progress = match self.kind {
            Kind::Program => Progress::NotStarted,
            Kind::Plain | Kind::Content if code == Code::INVALID_ARGUMENT.0 => Progress::NotStarted,
            Kind::Plain | Kind::Content => Progress::Completed,
        };
        // The text is the script's: it names paths and settings, but no
        // content. What its tools printed is a quote.
        let message = with_said(say!("{}", public(text)), &said(&said_by[..at]));
        Some(Failure::new(Code(code), progress, message).after_change(changed))
    }

    /// The failure of a call that ended without `go` or without success:
    /// a transport that refused, a failure that the script reported, a lost
    /// connection, or a script that ended otherwise.
    fn failure(&self, transport: &dyn Transport) -> Failure {
        let exit = match &self.end {
            Some(End::Exit(exit)) => Some(*exit),
            _ => None,
        };
        if let Some(End::Lost(message)) = &self.end
            && (self.out.head.is_some() || self.record().is_none())
        {
            return lost(message.clone());
        }
        if self.out.head.is_some() {
            let head = self.err.head.as_deref().unwrap_or(&self.err.body);
            return transport.refused(exit, &said(head));
        }
        if let Some(failure) = self.record() {
            return failure;
        }
        let (code, progress) = match self.kind {
            Kind::Program => (Code::START_FAILED, Progress::NotStarted),
            Kind::Plain | Kind::Content => (Code::FILE_ERROR, Progress::Unknown),
        };
        Failure::new(
            code,
            progress,
            with_said(
                say!(
                    "the shell of the machine {} in the middle of its script",
                    how(exit)
                ),
                &said(&self.err.body),
            ),
        )
    }

    fn succeeded(&self) -> bool {
        matches!(self.end, Some(End::Exit(Exit::Code(0)))) && self.record().is_none()
    }

    /// Whether the process ended or the connection was lost.
    pub(super) fn ended(&self) -> bool {
        self.end.is_some()
    }

    /// Whether the script of `receive` left nothing behind. It removes its
    /// new file at its end and after `TERM`, and it handles the signal before
    /// it makes the file: so a shell that `TERM` ended had made none. Nobody
    /// knows it after `KILL`, or when the end did not come.
    pub(super) fn cleaned(&self) -> bool {
        match self.end {
            Some(End::Exit(Exit::Code(code))) => code != LEFT,
            Some(End::Exit(Exit::Signal(signal))) => signal == libc::SIGTERM,
            _ => false,
        }
    }

    /// What a script of the kind `Plain` printed so far.
    pub(super) fn printed(&self) -> &[u8] {
        &self.out.body
    }

    /// Takes what a script of the kind `Plain` printed, waiting at most
    /// `wait`.
    pub(super) fn poll(&mut self, wait: Duration) {
        self.step(Some(wait), &mut |_, _| {});
    }

    /// Runs a script of the kind `Plain` to its end, or ends it at the
    /// limits of `watch`.
    pub(super) fn finish(
        mut self,
        transport: &dyn Transport,
        watch: &Watch<'_>,
    ) -> Result<Done, Failure> {
        while self.end.is_none() {
            if let Some(code) = watch.stop() {
                let (alone, _) = self.kill(transport, &mut |_, _| {});
                let mut failure = Failure::ended(code);
                if alone {
                    failure.message.push("; what its process started can go on");
                }
                return Err(failure);
            }
            self.step(Some(poll(watch)), &mut |_, _| {});
        }
        if !self.succeeded() {
            return Err(self.failure(transport));
        }
        let mark = format!("{} warn ", self.mark);
        let text = String::from_utf8_lossy(&self.out.body).into_owned();
        let mut warnings = Vec::new();
        let mut stdout = Vec::new();
        for line in text.split_inclusive('\n') {
            if let Some(rest) = line.strip_prefix(&mark) {
                let rest = rest.trim_end_matches('\n');
                let (kind, reason) = rest.split_once(' ').unwrap_or((rest, ""));
                warnings.push((kind.to_owned(), reason.to_owned()));
            } else {
                stdout.extend_from_slice(line.as_bytes());
            }
        }
        if warnings.is_empty() {
            stdout = std::mem::take(&mut self.out.body);
        }
        Ok(Done { stdout, warnings })
    }

    /// Runs the script of `exec` to its end, or ends its process at the
    /// deadline of `watch`, at the cancellation or when the source of its
    /// input, `feed`, fails.
    pub(super) fn exec(
        mut self,
        transport: &dyn Transport,
        name: &Message,
        feed: Option<&Feed>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        while self.end.is_none() {
            if let Some(mut failure) = feed.and_then(Feed::failure) {
                let alone = self.end(transport, (), output);
                if !(self.out.go || self.err.go) && matches!(self.end, Some(End::Exit(_))) {
                    failure.progress = Progress::NotStarted;
                } else if alone {
                    failure.message.push("; what the process started can go on");
                }
                return Err(failure);
            }
            if let Some(code) = watch.stop() {
                let alone = match feed {
                    Some(_) => self.end(transport, (), output),
                    None => self.kill(transport, output).0,
                };
                let alone = alone && (self.out.go || self.err.go);
                return Ok(ExecResult {
                    exit: Exit::Unknown,
                    stdout: std::mem::take(&mut self.out.program),
                    stderr: std::mem::take(&mut self.err.program),
                    stopped: Some(code),
                    alone,
                    fate: Fate::Ended,
                });
            }
            self.step(Some(poll(watch)), output);
        }
        let started = self.out.go || self.err.go;
        match &self.end {
            Some(End::Exit(exit)) if started && self.record().is_none() => Ok(ExecResult {
                exit: *exit,
                stdout: std::mem::take(&mut self.out.program),
                stderr: std::mem::take(&mut self.err.program),
                stopped: None,
                alone: false,
                fate: Fate::Ended,
            }),
            Some(End::Lost(_)) if started => Ok(ExecResult {
                exit: Exit::Unknown,
                stdout: std::mem::take(&mut self.out.program),
                stderr: std::mem::take(&mut self.err.program),
                stopped: Some(Code::CONNECTION_LOST),
                alone: false,
                fate: Fate::Ended,
            }),
            _ => Err(self.named_failure(transport, name)),
        }
    }

    /// The [`failure`](Call::failure) of a call of the program `name`.
    fn named_failure(&self, transport: &dyn Transport, name: &Message) -> Failure {
        let mut failure = self.failure(transport);
        if self.record().is_some() {
            failure.message = say!("{} {}", name, failure.message);
        }
        failure
    }

    /// Runs the script of `exec` with a kept program, or the one that picks
    /// it up, to the end of the program. `None` if the machine cannot keep
    /// it; then nothing started.
    ///
    /// The deadline of `watch` ends the program. The limits of `late` hold
    /// also while the call does not know yet whether the program has ended,
    /// and while it reads the rest of the output of one that has.
    pub(super) fn exec_kept(
        mut self,
        transport: &dyn Transport,
        watch: &Watch<'_>,
        late: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<Option<ExecResult>, Failure> {
        let kept = |call: &Call| call.keeping.as_ref().map(|k| k.kept.clone());
        let resumed = kept(&self).is_some_and(|k| k.mark != self.mark);
        let begun = Instant::now();
        let answer = Watch {
            clock: late.clock,
            deadline: self.keeping.as_ref().and_then(|k| k.kept.until),
        };
        let mut state = None;
        while self.end.is_none() {
            if resumed && state.is_none() {
                state = State::parse(&self.out.body, &self.mark);
            }
            // What ends the wait: the deadline of the program only while the
            // program runs.
            let limit = match &state {
                Some(State::Runs(_)) => watch,
                None if !resumed => watch,
                _ => late,
            };
            let stop = match &state {
                Some(State::Runs(_)) => watch.stop(),
                Some(_) => late.stop(),
                None if !resumed => watch.stop(),
                None => late.stop().or_else(|| {
                    let over = begun.elapsed() > ASKED && watch.passed();
                    (over || answer.passed()).then_some(Code::TIMEOUT)
                }),
            };
            if state.is_some() {
                self.answered();
            }
            if let Some(code) = stop {
                if let Some(State::Runs(pid)) = state {
                    self.report = Some((pid, true));
                    // What the program printed meanwhile is on its way.
                    let until = Instant::now() + LATE;
                    while self.end.is_none()
                        && Instant::now() < until
                        && self.step(Some(QUIET), output)
                    {}
                    if self.end.is_some() {
                        // It had ended before.
                        break;
                    }
                }
                let ended = matches!(state, Some(State::Ended));
                let reached = (!resumed || state.is_some()) && self.kill(transport, output).1;
                return Ok(Some(match (reached, code) {
                    (true, _) => self.lost(code, Fate::Ended, output),
                    // Nobody answers, although no one said that the
                    // connection is gone.
                    (false, Code::TIMEOUT) if !resumed || !ended => self.lost_connection(),
                    (false, _) => self.lost(code, Fate::Away(why(code).into()), output),
                }));
            }
            self.step(Some(poll(limit)), output);
        }
        if resumed && state.is_none() {
            state = State::parse(&self.out.body, &self.mark);
        }
        if state.is_some() {
            self.answered();
        }
        if self.record().is_some() {
            let name = kept(&self).map(|k| k.name).unwrap_or_default();
            let failure = self.named_failure(transport, &name);
            self.release();
            return Err(failure);
        }
        match (&self.end, state) {
            (Some(End::Told(told)), _) => {
                let told = *told;
                self.release();
                let Told::Exit(exit) = told else {
                    return Ok(Some(self.lost(Code::CONNECTION_LOST, told.fate(), output)));
                };
                Ok(Some(ExecResult {
                    exit,
                    stdout: std::mem::take(&mut self.out.program),
                    stderr: std::mem::take(&mut self.err.program),
                    stopped: None,
                    alone: false,
                    fate: Fate::Ended,
                }))
            }
            (_, Some(State::Absent(system))) => {
                self.let_go();
                let kept = kept(&self).unwrap_or_default();
                if never_started(&kept, &system) {
                    return Err(kept.not_started());
                }
                Ok(Some(self.lost(Code::CONNECTION_LOST, Fate::Gone, output)))
            }
            (Some(End::Lost(_)), _) => Ok(Some(self.lost_connection())),
            (_, Some(State::Lost)) => {
                self.let_go();
                Ok(Some(self.lost(Code::CONNECTION_LOST, Fate::Gone, output)))
            }
            // The shell of the call itself was ended.
            _ if self.out.go => Ok(Some(self.lost(Code::CONNECTION_LOST, Fate::Gone, output))),
            _ if find(&self.out.body, format!("{} unkept\n", self.mark).as_bytes()).is_some() => {
                Ok(None)
            }
            _ => {
                let name = kept(&self).map(|k| k.name).unwrap_or_default();
                Err(self.named_failure(transport, &name))
            }
        }
    }

    /// The machine said what it has of the kept program.
    fn answered(&mut self) {
        if let Some(keeping) = &mut self.keeping {
            keeping.kept.until = None;
        }
    }

    /// The result of a kept program that the engine does not see any
    /// longer. No more output comes, so the bytes that could have been the
    /// start of a line of the shell are from the program.
    fn lost(
        &mut self,
        code: Code,
        fate: Fate,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> ExecResult {
        for stream in [Stream::Stdout, Stream::Stderr] {
            let rest = self.keeping.as_mut().map(|k| k.rest(stream));
            let Some(rest) = rest.filter(|rest| !rest.is_empty()) else {
                continue;
            };
            let side = match stream {
                Stream::Stdout => &mut self.out,
                Stream::Stderr => &mut self.err,
            };
            side.program.extend_from_slice(&rest);
            output(stream, &rest);
        }
        ExecResult {
            exit: Exit::Unknown,
            stdout: std::mem::take(&mut self.out.program),
            stderr: std::mem::take(&mut self.err.program),
            stopped: Some(code),
            alone: false,
            fate,
        }
    }

    /// The result of a kept program whose connection was lost: the machine
    /// still has it.
    fn lost_connection(&mut self) -> ExecResult {
        let mut kept = self
            .keeping
            .as_ref()
            .map(|k| k.kept.clone())
            .unwrap_or_default();
        kept.started |= self.out.go || self.err.go;
        kept.stdout = std::mem::take(&mut self.out.program);
        kept.stderr = std::mem::take(&mut self.err.program);
        ExecResult::lost(
            Kept::default(),
            Code::CONNECTION_LOST,
            Fate::Kept(Box::new(kept)),
        )
    }

    /// Lets the shell of a kept program remove its directory, without a
    /// wait.
    fn release(&mut self) {
        if let Some(keeping) = &self.keeping {
            keeping.release();
        }
        if let Some(channel) = self.channel.take() {
            channel.leave();
        }
    }

    /// Leaves the shell of the call alone.
    fn let_go(&mut self) {
        if let Some(channel) = self.channel.take() {
            channel.detach();
        }
    }

    /// Waits until the script gives content, and gives what it printed
    /// before that and a reader of the content. The limits of `watch` end
    /// the wait. Whoever reads the content says with [`Reader::within`] that
    /// they hold for it too, or looks at the limits.
    pub(super) fn reader(
        mut self,
        transport: Arc<dyn Transport>,
        watch: &Watch<'_>,
    ) -> Result<(Vec<u8>, Reader<'static>), Failure> {
        let mut first = Vec::new();
        while !self.out.go && self.end.is_none() {
            if let Some(code) = watch.stop() {
                self.kill(&*transport, &mut |_, _| {});
                return Err(Failure::ended(code));
            }
            self.step(Some(poll(watch)), &mut |stream, bytes| {
                if stream == Stream::Stdout {
                    first.extend_from_slice(bytes);
                }
            });
        }
        if !self.out.go {
            return Err(self.failure(&*transport));
        }
        Ok((
            std::mem::take(&mut self.out.body),
            Reader {
                call: self,
                transport,
                watch: None,
                buf: first,
                pos: 0,
            },
        ))
    }

    /// Ends the process of the call as [`signal`](Call::signal) does, and
    /// lets it go. It first waits for the report of the shell: the process
    /// can run already when the deadline passes, and nothing names it before
    /// that. Without a signal, it can only close the channel. Gives whether
    /// the signals go to the process alone and not to a group, and whether
    /// they were sent.
    fn kill(
        &mut self,
        transport: &dyn Transport,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> (bool, bool) {
        self.wait_for_report(output);
        let started = self.signal(transport);
        match self.channel.take() {
            Some(channel) if started => channel.detach(),
            _ => {}
        }
        (self.alone(), started)
    }

    /// Ends the process of the call and waits until it is gone, [`GONE`] at
    /// most. `input` keeps the input of the call open and is dropped right
    /// after the signal. The script `receive.sh` needs that: a shell without
    /// a group gets the signal alone, and it cleans up only when the `cat`
    /// that it waits for sees the end. A program must not see the end of a
    /// part, so its input is not given here and stays open. Gives what
    /// [`kill`](Call::kill) gives.
    pub(super) fn end<T>(
        &mut self,
        transport: &dyn Transport,
        input: T,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> bool {
        self.wait_for_report(output);
        let signaled = self.signal(transport);
        drop(input);
        if signaled {
            let until = Instant::now() + GONE;
            while self.end.is_none() && Instant::now() < until {
                self.step(Some(POLL), output);
            }
        }
        self.channel = None;
        self.alone()
    }

    /// Waits until the shell of the call has reported, [`GONE`] at most:
    /// before that, there is no process to name. A call that ends early needs
    /// this: its process would go on, and a script would take the end of its
    /// input for the end of the content.
    fn wait_for_report(&mut self, output: &mut dyn FnMut(Stream, &[u8])) {
        let until = Instant::now() + GONE;
        while self.report.is_none() && self.end.is_none() && Instant::now() < until {
            self.step(Some(POLL), output);
        }
    }

    /// Whether the shell of the call leads no group, so that a signal
    /// reaches its process alone.
    fn alone(&self) -> bool {
        self.report.is_some_and(|(_, group)| !group)
    }

    /// Starts the script that sends `TERM` and `KILL` to the process of the
    /// call, and waits until it has started. Gives whether it did; without
    /// the report of the shell there is no process to name.
    fn signal(&mut self, transport: &dyn Transport) -> bool {
        let Some((pid, group)) = self.report else {
            return false;
        };
        let target = if group {
            format!("-{pid}")
        } else {
            pid.to_string()
        };
        let mut script = Script::new();
        script.var("rcl_k", &target);
        if let Some(keeping) = &self.keeping {
            script.var("rcl_keep", &keeping.kept.dir);
        }
        let grace = Grace::new(KILLER_START);
        let watch = grace.watch();
        let script = script.finish(KILL);
        match Call::start(transport, &script, empty(), Kind::Plain, &watch) {
            Ok(mut killer) => {
                while killer.report.is_none() && killer.end.is_none() && !watch.passed() {
                    killer.step(Some(poll(&watch)), &mut |_, _| {});
                }
                let started = killer.report.is_some();
                if let Some(channel) = killer.channel.take().filter(|_| started) {
                    channel.detach();
                }
                started
            }
            Err(_) => false,
        }
    }
}

/// The failure of a lost connection.
fn lost(message: Message) -> Failure {
    Failure::new(
        Code::CONNECTION_LOST,
        Progress::Unknown,
        say!("the connection to the machine was lost: {}", message),
    )
}

/// The failure of a start that ended because its [`Stop`](super::Stop) gave
/// `code`.
pub(in crate::host) fn not_started(code: Code) -> Failure {
    Failure::new(
        code,
        Progress::NotStarted,
        say!(
            "the call was ended before the machine started it: {}",
            public(why(code))
        ),
    )
}

/// How long a call waits for the next event before it looks at its
/// deadline and the cancellation again.
fn poll(watch: &Watch<'_>) -> Duration {
    let left = watch.remaining().map_or(POLL, |n| {
        Duration::from_nanos(u64::try_from(n).unwrap_or(0))
    });
    left.min(POLL)
}

/// The content that a script gives, such as that of `cat` in a `read`. A
/// read that has to wait fails with `WouldBlock` after a moment, unless the
/// reader has limits of its own.
pub(super) struct Reader<'w> {
    call: Call,
    transport: Arc<dyn Transport>,
    watch: Option<Watch<'w>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Reader<'_> {
    /// The same reader within the limits of `watch`: a read waits until they
    /// end it, and then ends the process of the call.
    pub(super) fn within<'w>(self, watch: &Watch<'w>) -> Reader<'w> {
        Reader {
            watch: Some(*watch),
            ..self
        }
    }
}

impl Read for Reader<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            self.buf.clear();
            self.pos = 0;
            if self.call.end.is_some() {
                if self.call.succeeded() {
                    return Ok(0);
                }
                return Err(self.call.failure(&*self.transport).into());
            }
            if let Some(code) = self.watch.as_ref().and_then(Watch::stop) {
                self.call.kill(&*self.transport, &mut |_, _| {});
                return Err(Failure::ended(code).into());
            }
            let wait = self.watch.as_ref().map_or(POLL, poll);
            let buf = &mut self.buf;
            let came = self.call.step(Some(wait), &mut |stream, bytes| {
                if stream == Stream::Stdout {
                    buf.extend_from_slice(bytes);
                }
            });
            if !came && self.watch.is_none() {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
        }
    }
}

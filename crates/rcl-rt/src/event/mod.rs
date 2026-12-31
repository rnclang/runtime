//! Events of a run (events.md) and the sinks that receive them.
//!
//! The engine reports what happens to a sink. A sink for a person writes
//! progress ([`text`]); a sink of JSON lines writes the event stream
//! ([`json`]); the report of a dry run collects what a run would do
//! ([`report`]); the record of a run keeps what a run changed ([`record`]);
//! a test records the events. The engine knows none of them.

pub mod json;
pub mod record;
pub mod report;
pub mod text;
mod unified;

use std::fmt;
use std::sync::Arc;

use crate::clock::Timestamp;
use crate::diag::Code;
use crate::engine::Diff;
pub use crate::host::Stream;
use crate::message::Shown;
use crate::value::Value;

/// A position in a source file, as `file:line:column`.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Position {
    /// The name of the file: its path from the root of the project.
    pub file: Arc<str>,
    /// The line, from 1.
    pub line: u32,
    /// The column in code points, from 1.
    pub column: u32,
}

impl Position {
    /// A position.
    pub fn new(file: impl Into<Arc<str>>, line: u32, column: u32) -> Position {
        Position {
            file: file.into(),
            line,
            column,
        }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

/// A group, a module invocation or a hook around a step: an entry of the
/// field `path` of an event (events.md, section 2).
#[derive(Clone, Debug)]
pub struct Around {
    /// The position of the head of the step: of the group, of the
    /// invocation, or of the step that has the hook.
    pub at: Position,
    /// For an iteration: its place in the collection, from 0.
    pub index: Option<usize>,
    /// For an iteration over a map: its key, as in [`StepInfo::key`].
    pub key: Option<Value>,
    /// For a try after the first of a group or a module: its number.
    pub attempt: Option<u32>,
}

/// What the events of one step have in common (events.md, section 3).
///
/// A step is an operation, a module invocation, a group, or an iteration of
/// a repeated step.
#[derive(Clone, Copy, Debug)]
pub struct StepInfo<'a> {
    /// The position of the head of the step.
    pub at: &'a Position,
    /// The name of the operation, the head of a module invocation, or
    /// `"group"`. Empty for a handler ([`DryEnd::handler`]).
    pub operation: &'a str,
    /// The file that a module invocation runs.
    pub module: Option<&'a str>,
    /// Whether the step is a group.
    pub group: bool,
    /// Whether the step is an operation that is a module (language.md,
    /// section 13.16), such as `package`. No event has a field for it.
    pub composed: bool,
    /// The groups, module invocations and hooks around the step, from the
    /// outermost to the innermost.
    pub path: &'a [Around],
    /// The title of the step, if it has one.
    pub title: Option<&'a str>,
    /// For an iteration: its place in the collection, from 0.
    pub index: Option<usize>,
    /// For an iteration over a map: its key as an event shows it, which is
    /// [`Value::NOT_KEPT`] if the collection is not public.
    pub key: Option<&'a Value>,
    /// The machine of an operation of `host`.
    pub machine: Option<&'a str>,
    /// For the iteration over the hosts of an inventory in the wrapper: the
    /// name of the host. No event has a field for it.
    pub host: Option<&'a str>,
    /// Whether the step belongs to the wrapper of a run over an inventory
    /// (inventory.md, section 5). Only the event stream has such a step.
    pub wrapper: bool,
    /// How many entries at the start of `path` are steps of the wrapper
    /// around the entry scenario. The depth does not count them.
    pub outer: usize,
}

impl<'a> StepInfo<'a> {
    /// The step of the operation `operation` at `at`, inside `path`, without
    /// title and machine.
    pub fn new(at: &'a Position, operation: &'a str, path: &'a [Around]) -> StepInfo<'a> {
        StepInfo {
            at,
            operation,
            module: None,
            group: false,
            composed: false,
            path,
            title: None,
            index: None,
            key: None,
            machine: None,
            host: None,
            wrapper: false,
            outer: 0,
        }
    }

    /// The number of groups, module invocations and hooks around the step in
    /// the entry scenario.
    pub fn depth(&self) -> usize {
        self.path.len().saturating_sub(self.outer)
    }
}

/// The state of a step of a dry run that no step of a run has
/// (dry-run.md, section 4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StepState {
    /// A run performs the step. The dry run left out all of it, or a part.
    Planned,
    /// The dry run cannot say whether a run performs the step.
    Unknown,
}

impl StepState {
    /// The field `state` of the event.
    pub fn as_str(self) -> &'static str {
        match self {
            StepState::Planned => "planned",
            StepState::Unknown => "unknown",
        }
    }
}

/// What the end of a step of a dry run adds to the event `finished`
/// (dry-run.md, section 9.1). Every field is empty in a run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DryEnd<'a> {
    /// `planned` or `unknown`; `None` for a step in another state.
    pub state: Option<StepState>,
    /// The state that a failed step had before its output failed: its work
    /// is left all the same. No event has a field for it.
    pub failed_after: Option<StepState>,
    /// For `file`: the old and the new content. An event has the field
    /// `diff` only if both are text ([`Diff::texts`]).
    pub diff: Option<&'a Diff>,
    /// For an operation that is a module: the diffs of the operations
    /// `file` inside it, in their order.
    pub diffs: &'a [Diff],
    /// For an operation that failed after left-out work: the failure.
    pub failure: Option<&'a RunError>,
    /// The name of a handler that may run. The event then belongs to no
    /// operation; its position is that of the name in the declaration.
    pub handler: Option<&'a str>,
}

/// The status of a finished run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunStatus {
    /// The run succeeded.
    Success,
    /// The run failed.
    Failed,
}

impl RunStatus {
    /// `"success"` or `"failed"`.
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Success => "success",
            RunStatus::Failed => "failed",
        }
    }
}

/// What a run over an inventory did on a host (inventory.md, section 7.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// The scenario succeeded and changed something.
    Changed,
    /// The scenario succeeded and changed nothing.
    Unchanged,
    /// The scenario failed, or a value of the host does not fit.
    Failed,
    /// No session of the host could be opened.
    NotReached,
    /// The scenario did not start.
    NotStarted,
}

impl Outcome {
    /// Every outcome, in the order of a list of hosts.
    pub const ALL: [Outcome; 5] = [
        Outcome::Changed,
        Outcome::Unchanged,
        Outcome::Failed,
        Outcome::NotReached,
        Outcome::NotStarted,
    ];

    /// The field `outcome` of the record of a run.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Changed => "changed",
            Outcome::Unchanged => "unchanged",
            Outcome::Failed => "failed",
            Outcome::NotReached => "notReached",
            Outcome::NotStarted => "notStarted",
        }
    }
}

/// The error of a failed run: a code, a message and the position that
/// failed (operations.md, section 6).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunError {
    /// The code.
    pub code: Code,
    /// A text for people. Normative only for `fail`.
    pub message: Shown,
    /// The position. `None` only for an error that has no place in a source.
    pub at: Option<Position>,
    /// For a failure inside a module: the module invocations that led to
    /// it, from the innermost to the one in the entry file (events.md,
    /// section 6).
    pub frames: Vec<Position>,
    /// For a failure inside an operation that is a module: where it
    /// happened in the module (language.md, section 13.16). `at` is then the
    /// invocation. The message stays as its author wrote it, and a scenario
    /// does not see this position. The steps around the operation fail with
    /// the same error, so a sink reports the position only for the operation
    /// and for the run.
    pub inside: Option<Position>,
    /// For the same failure, if it is one of a process: what the process
    /// did. The steps inside an operation have no events, so the event of
    /// the operation tells it.
    pub process: Option<Box<FailedProcess>>,
}

/// The process that made an operation that is a module fail (events.md,
/// section 3). A value that is not public is redacted.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FailedProcess {
    /// The machine that it ran on.
    pub machine: Option<String>,
    /// The words of the command.
    pub cmd: Value,
    /// The result fields `exitCode`, `stdout` and `stderr`, or Missing.
    pub exit_code: Value,
    /// See `exit_code`.
    pub stdout: Value,
    /// See `exit_code`.
    pub stderr: Value,
}

/// The place inside the operation `step` where it failed with `error`, if
/// the operation is a module (events.md, section 3).
fn inside<'e>(step: &StepInfo<'_>, error: Option<&'e RunError>) -> Option<&'e Position> {
    error.filter(|_| step.composed)?.inside.as_ref()
}

/// The process that failed inside the operation `step`, under the same
/// condition as [`inside`].
fn process<'e>(step: &StepInfo<'_>, error: Option<&'e RunError>) -> Option<&'e FailedProcess> {
    error.filter(|_| step.composed)?.process.as_deref()
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.at {
            Some(at) => write!(f, "{} at {at}: {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

/// A thing on a machine that a step manages: an object of the field `manages`
/// of the event `started` (events.md, section 3).
#[derive(Clone, PartialEq, Debug)]
pub struct Managed<'a> {
    /// The kind of the thing, such as `file` or `std/cron/job`.
    pub kind: &'a str,
    /// The values that name the thing, as the event shows them.
    pub key: Vec<Value>,
    /// Whether other steps can manage the rest of the thing.
    pub part: bool,
}

/// An event of a run.
///
/// Later versions add events, so a sink outside this crate handles the
/// events it does not know.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum Event<'a> {
    /// A try of an operation starts.
    Started {
        /// When it happened.
        time: Timestamp,
        /// The step.
        step: StepInfo<'a>,
        /// The number of the try, from 1.
        attempt: u32,
        /// The arguments that the step gives, by name, in the order of the
        /// source. For `message`, the argument `text` is the text to show.
        args: &'a [(&'a str, Value)],
        /// What the operation manages on the machine of the step.
        manages: &'a [Managed<'a>],
    },
    /// A piece of an output of a process, while it runs. Only a sink that
    /// asks for them gets these events ([`Sink::wants_output`]).
    Output {
        /// When it happened.
        time: Timestamp,
        /// The step.
        step: StepInfo<'a>,
        /// The number of the try.
        attempt: u32,
        /// The stream that the piece comes from.
        stream: Stream,
        /// The piece, decoded as UTF-8 without splitting a character. The
        /// pieces of one stream of one try join to its result field.
        text: &'a str,
    },
    /// The engine waits before the next try of an operation, or before it
    /// opens a session again.
    Waiting {
        /// When it happened.
        time: Timestamp,
        /// The step.
        step: StepInfo<'a>,
        /// The number of the try that failed.
        attempt: u32,
        /// The time it waits, in nanoseconds.
        wait: i64,
        /// The session that failed to open, if it was a session.
        session: Option<&'a str>,
        /// How long the engine still waits for the machine of a session that
        /// lost its connection, in nanoseconds.
        remaining: Option<i64>,
    },
    /// A step has to wait for its place under `sharedLimit`.
    Queued {
        /// When it happened.
        time: Timestamp,
        /// The step. Its title is not known yet.
        step: StepInfo<'a>,
        /// The value of `sharedLimit`.
        limit: usize,
    },
    /// A step ended, or was skipped. A skipped step has no `Started`.
    Finished {
        /// When it happened.
        time: Timestamp,
        /// The step.
        step: StepInfo<'a>,
        /// The number of the last try; 0 if the operation did not start.
        attempt: u32,
        /// The result record of the operation.
        result: &'a Value,
        /// The failure of a step that failed. An argument or output can
        /// fail at a different position from the head of the step.
        error: Option<&'a RunError>,
        /// What a dry run adds to the end of a step. Empty in a run.
        dry: DryEnd<'a>,
    },
    /// A handler that was notified did not run, because a step of its
    /// scope failed or the run was canceled (language.md, section 27.7).
    /// It is reported when its scope ends.
    Handler {
        /// When it happened.
        time: Timestamp,
        /// The position of the name of the handler in its declaration.
        at: &'a Position,
        /// The path of the steps of its scope ([`StepInfo::path`]).
        path: &'a [Around],
        /// The name of the handler.
        name: &'a str,
        /// The state: `"pending"`.
        state: &'a str,
        /// The machine of the target of the scope of the handler.
        machine: &'a str,
    },
    /// A try to open a session ended. It is reported for every try.
    Opening {
        /// When it happened.
        time: Timestamp,
        /// The position of the step that needs the session.
        at: &'a Position,
        /// The path of that step ([`StepInfo::path`]).
        path: &'a [Around],
        /// The name of the session.
        session: &'a str,
        /// The machine that the try reached or tried to reach.
        machine: &'a str,
    },
    /// A session was closed.
    Closed {
        /// When it happened.
        time: Timestamp,
        /// The name of the session.
        session: &'a str,
        /// Its machine.
        machine: &'a str,
        /// The message, if the session could not be closed.
        error: Option<&'a Shown>,
    },
    /// A warning of the tool during the run, such as a record of the run
    /// that cannot be written. It belongs to no step and never changes the
    /// status of the run (rnclang/rnclang#206).
    Warning {
        /// When it happened.
        time: Timestamp,
        /// A text for people.
        message: &'a Shown,
    },
    /// The program cannot write its output, or the report of a dry run, to
    /// standard output, as on a full disk. It then ends with the status 1,
    /// although the run succeeded. This comes before [`Event::End`].
    Unwritten {
        /// When it happened.
        time: Timestamp,
        /// A text for people.
        message: &'a Shown,
    },
    /// A line that only a run with `--verbose` reports to a person.
    Detail {
        /// When it happened.
        time: Timestamp,
        /// The line.
        text: &'a Shown,
    },
    /// The outcome of a host of an inventory is known (inventory.md,
    /// section 7.1). Every selected host has one before the end of the run.
    Host {
        /// When it was known.
        time: Timestamp,
        /// The name of the host.
        name: &'a str,
        /// What happened on it.
        outcome: Outcome,
        /// The failure of a host that failed or was not reached.
        error: Option<&'a RunError>,
    },
    /// Every selected host of an inventory has an outcome. It comes once,
    /// before the end of the run.
    Hosts {
        /// The hosts by outcome, each outcome in ascending order of the
        /// names, with the code of a failure.
        hosts: &'a [(&'a str, Outcome, Option<Code>)],
        /// The value of `--limit` that selects the hosts where the scenario
        /// did not succeed.
        limit: Option<&'a str>,
    },
    /// The run ended. This is the last event.
    End {
        /// When it happened.
        time: Timestamp,
        /// The status of the run.
        status: RunStatus,
        /// The duration of the run in nanoseconds.
        duration: i64,
        /// The error of a failed run.
        error: Option<&'a RunError>,
        /// What a dry run left. `None` for a run.
        left: Option<Left>,
    },
}

/// A receiver of events.
pub trait Sink: Send {
    /// Takes one event. Events arrive in the order in which they happened.
    fn event(&mut self, event: &Event<'_>);

    /// Whether the sink wants the output of processes as [`Event::Output`].
    /// A tool asks for it with `--verbose` (events.md, section 3).
    fn wants_output(&self) -> bool {
        false
    }

    /// Takes the time while the run goes on, about once a second, so that
    /// a sink can report a step that still runs. The text sink writes a
    /// line for each minute of such a step when it writes to no terminal
    /// (design/runtime.md, section 9).
    fn beat(&mut self, now: Timestamp) {
        let _ = now;
    }

    /// The run is over. A sink that does something before it passes
    /// [`Event::End`] on calls this first.
    fn over(&mut self) {}
}

/// Two sinks that both receive every event, the first one first. The output
/// of processes and the time go to the first one only.
pub struct Both<'a>(pub &'a mut dyn Sink, pub &'a mut dyn Sink);

impl Sink for Both<'_> {
    fn event(&mut self, event: &Event<'_>) {
        self.0.event(event);
        self.1.event(event);
    }

    fn wants_output(&self) -> bool {
        self.0.wants_output()
    }

    fn beat(&mut self, now: Timestamp) {
        self.0.beat(now);
    }
}

/// The work that a dry run left (events.md, section 6).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Left {
    /// The operations in the state planned.
    pub planned: u64,
    /// Those of them whose result has `changed: true`.
    pub changed: u64,
    /// The steps and the handlers in the state unknown.
    pub unknown: u64,
}

impl Left {
    /// Adds the end of a step. A group and a module invocation are planned
    /// by the steps inside them, which have events of their own.
    pub fn add(&mut self, step: &StepInfo<'_>, result: &Value, dry: &DryEnd<'_>) {
        match dry.state.or(dry.failed_after) {
            None => {}
            Some(StepState::Planned) if step.group || step.module.is_some() => {}
            Some(StepState::Planned) => {
                self.planned += 1;
                let changed = result.as_record().and_then(|r| r.field("changed"));
                self.changed += u64::from(changed == Some(&Value::TRUE));
            }
            Some(StepState::Unknown) => self.unknown += 1,
        }
    }

    /// Whether work is left (dry-run.md, section 4).
    pub fn any(&self) -> bool {
        self.planned + self.unknown > 0
    }
}

/// The fields of an [`Event::End`] that waits.
struct HeldEnd {
    time: Timestamp,
    status: RunStatus,
    duration: i64,
    error: Option<RunError>,
    left: Option<Left>,
}

/// A sink that passes every event on and holds back the end of the run, so
/// that the program can write its output before it.
pub(crate) struct Held<'a> {
    sink: &'a mut dyn Sink,
    end: Option<HeldEnd>,
}

impl<'a> Held<'a> {
    /// A sink before `sink`.
    pub(crate) fn new(sink: &'a mut dyn Sink) -> Held<'a> {
        Held { sink, end: None }
    }

    /// The code of the error of the run, after a run that failed.
    pub(crate) fn code(&self) -> Option<Code> {
        Some(self.end.as_ref()?.error.as_ref()?.code)
    }

    /// Passes the end of the run on, after the failure `unwritten` to write
    /// the output.
    pub(crate) fn release(self, unwritten: Option<&Shown>) {
        let Some(end) = self.end else {
            return;
        };
        let time = end.time;
        if let Some(message) = unwritten {
            self.sink.event(&Event::Unwritten { time, message });
        }
        self.sink.event(&Event::End {
            time,
            status: end.status,
            duration: end.duration,
            error: end.error.as_ref(),
            left: end.left,
        });
    }
}

impl Sink for Held<'_> {
    fn event(&mut self, event: &Event<'_>) {
        match *event {
            Event::End {
                time,
                status,
                duration,
                error,
                left,
            } => {
                self.end = Some(HeldEnd {
                    time,
                    status,
                    duration,
                    error: error.cloned(),
                    left,
                });
            }
            _ => self.sink.event(event),
        }
    }

    fn wants_output(&self) -> bool {
        self.sink.wants_output()
    }

    fn beat(&mut self, now: Timestamp) {
        self.sink.beat(now);
    }
}

/// A sink that drops every event.
#[derive(Debug, Default)]
pub struct Discard;

impl Sink for Discard {
    fn event(&mut self, _: &Event<'_>) {}
}

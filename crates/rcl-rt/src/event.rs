//! Events of a run (events.md) and the sinks that receive them.
//!
//! The engine reports what happens to a sink. A sink for a person writes
//! progress; a sink of JSON lines writes the event stream; a test records the
//! events. The engine knows none of them.

use std::fmt;
use std::sync::Arc;

use crate::clock::Timestamp;
use crate::diag::Code;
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

/// What the events of one step have in common (events.md, section 3).
#[derive(Clone, Copy, Debug)]
pub struct StepInfo<'a> {
    /// The position of the head of the step.
    pub at: &'a Position,
    /// The name of the operation, by its contract.
    pub operation: &'a str,
    /// The number of groups, module invocations and hooks around the step.
    pub depth: usize,
    /// The description of the step, if it has one.
    pub description: Option<&'a str>,
    /// The machine of an operation of `host`.
    pub machine: Option<&'a str>,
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

/// The error of a failed run: a code, a message and the position that
/// failed (operations.md, section 6).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RunError {
    /// The code.
    pub code: Code,
    /// A text for people. Normative only for `fail`.
    pub message: String,
    /// The position. `None` only for an error that has no place in a source.
    pub at: Option<Position>,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.at {
            Some(at) => write!(f, "{} at {at}: {}", self.code, self.message),
            None => write!(f, "{}: {}", self.code, self.message),
        }
    }
}

/// An event of a run.
#[derive(Clone, Copy, Debug)]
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
    },
}

/// A receiver of events.
pub trait Sink: Send {
    /// Takes one event. Events arrive in the order in which they happened.
    fn event(&mut self, event: &Event<'_>);
}

/// A sink that drops every event.
#[derive(Debug, Default)]
pub struct Discard;

impl Sink for Discard {
    fn event(&mut self, _: &Event<'_>) {}
}

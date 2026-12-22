//! The interface of a machine (design/runtime.md, section 4.1).
//!
//! A machine runs processes and holds files. Every session type implements
//! [`Machine`], and nothing more. The operations are written against this
//! interface once, and operations.md defines their results for every
//! machine.
//!
//! | Call | Does |
//! |---|---|
//! | `exec` | Starts a program with arguments, environment, working directory and input. Gives the exit code or the signal, and the two outputs. Ends the process when its deadline passes |
//! | `stat`, `list` | Describe a path or the entries of a directory |
//! | `read` | Opens a file and gives a reader |
//! | `write` | Makes a file have a content, owner, group and mode, replacing it in one step. Says whether it changed anything. Can only compare |
//! | `remove`, `link` | Remove a path; make a symbolic link |
//! | `name` | The name of the machine for events |
//!
//! This part implements `exec` and `name`. The calls on files have their
//! types here and a default that fails with `RCL5006`; rnclang/runtime#24
//! implements them for `local`.

pub mod local;
pub mod scripted;

use std::fmt;
use std::io::Read;

use crate::clock::Watch;
use crate::diag::Code;

/// How far an operation got: the field `outcome` of its result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress {
    /// The operation did not start.
    NotStarted,
    /// The operation did its work.
    Completed,
    /// Nobody can say how far it got.
    Unknown,
}

impl Progress {
    /// `"notStarted"`, `"completed"` or `"unknown"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Progress::NotStarted => "notStarted",
            Progress::Completed => "completed",
            Progress::Unknown => "unknown",
        }
    }
}

/// A failure of a machine or of an operation: a code of operations.md,
/// section 7, a message, and how far the work got.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Failure {
    /// The code.
    pub code: Code,
    /// A text for people.
    pub message: String,
    /// The value of `outcome`.
    pub progress: Progress,
    /// Whether this is the failure of the operation `fail`, which is never
    /// tried again, whatever its code (execution.md, section 3.2).
    pub explicit: bool,
}

impl Failure {
    /// A failure.
    pub fn new(code: Code, progress: Progress, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            progress,
            explicit: false,
        }
    }

    /// The same failure as the failure of `fail`.
    #[must_use]
    pub fn explicit(mut self) -> Failure {
        self.explicit = true;
        self
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Failure {}

/// A program to start.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ExecRequest {
    /// The arguments of the process, the first one included. The first one
    /// names the program: a path if it contains `/`, otherwise a name to
    /// search in `PATH`.
    pub cmd: Vec<String>,
    /// Variables added to the environment of the machine. An entry replaces
    /// a variable of the same name.
    pub env: Vec<(String, String)>,
    /// The working directory, or `None` for the working directory of the
    /// machine.
    pub workdir: Option<String>,
    /// The bytes of the standard input. The input ends after them.
    pub stdin: Vec<u8>,
}

/// How a process ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    /// With an exit code.
    Code(i32),
    /// By a signal, with its number.
    Signal(i32),
}

/// What a process did.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ExecResult {
    /// How it ended.
    pub exit: Exit,
    /// Its standard output: complete, or what was read until the machine
    /// ended the process.
    pub stdout: Vec<u8>,
    /// Its standard error, in the same way.
    pub stderr: Vec<u8>,
    /// The code of the failure if the machine ended the process before it
    /// ended by itself: `RCL5003` when the deadline passed.
    pub stopped: Option<Code>,
}

/// A standard output of a process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stream {
    /// The standard output.
    Stdout,
    /// The standard error.
    Stderr,
}

impl Stream {
    /// The name of the stream in events: `stdout` or `stderr`.
    pub fn as_str(self) -> &'static str {
        match self {
            Stream::Stdout => "stdout",
            Stream::Stderr => "stderr",
        }
    }
}

/// The kind of an entry of a file system.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Link,
    /// Anything else.
    Other,
}

/// The description of an entry of a file system (the type `FileInfo`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FileInfo {
    /// The last part of the path.
    pub name: String,
    /// The path.
    pub path: String,
    /// The kind.
    pub kind: FileKind,
    /// The size in bytes.
    pub size: u64,
    /// The time of the last change, in seconds since 1970.
    pub modified: i64,
    /// The permissions, such as `0o644`.
    pub mode: u32,
}

/// What `write` makes a file hold.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct WriteRequest {
    /// The path of the file.
    pub path: String,
    /// The content.
    pub content: Vec<u8>,
    /// The owner, a name or a number, if it is set.
    pub owner: Option<String>,
    /// The group, a name or a number, if it is set.
    pub group: Option<String>,
    /// The permissions, if they are set.
    pub mode: Option<u32>,
    /// Only compare: say whether a write would change the file, and change
    /// nothing.
    pub compare: bool,
}

fn unsupported(machine: &str, call: &str) -> Failure {
    Failure::new(
        Code::OPERATION_FAILED,
        Progress::NotStarted,
        format!("the machine {machine} does not support {call} yet"),
    )
}

/// A machine: something that runs processes and holds files.
pub trait Machine: Send + Sync {
    /// The name of the machine, for events.
    fn name(&self) -> &str;

    /// Starts a program and waits for it, or ends it when the deadline of
    /// `watch` passes (operations.md, section 3.5). Each piece of an output
    /// goes to `output` as it is read, in its order; the result still holds
    /// both outputs complete.
    ///
    /// A program that is not found is `RCL5102`; a program or a working
    /// directory that cannot be used is `RCL5103`. Both have the progress
    /// `NotStarted`.
    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure>;

    /// Describes a path, or gives `None` if nothing is there.
    fn stat(&self, path: &str) -> Result<Option<FileInfo>, Failure> {
        let _ = path;
        Err(unsupported(self.name(), "stat"))
    }

    /// Describes the entries of a directory.
    fn list(&self, path: &str) -> Result<Vec<FileInfo>, Failure> {
        let _ = path;
        Err(unsupported(self.name(), "list"))
    }

    /// Opens a file for reading.
    fn read(&self, path: &str) -> Result<Box<dyn Read + Send>, Failure> {
        let _ = path;
        Err(unsupported(self.name(), "read"))
    }

    /// Makes a file hold a content, owner, group and mode, replacing it in
    /// one step. Says whether it changed anything.
    fn write(&self, request: &WriteRequest) -> Result<bool, Failure> {
        let _ = request;
        Err(unsupported(self.name(), "write"))
    }

    /// Removes a path. Says whether it was there.
    fn remove(&self, path: &str) -> Result<bool, Failure> {
        let _ = path;
        Err(unsupported(self.name(), "remove"))
    }

    /// Makes `path` a symbolic link to `target`. Says whether it changed
    /// anything.
    fn link(&self, path: &str, target: &str) -> Result<bool, Failure> {
        let _ = (path, target);
        Err(unsupported(self.name(), "link"))
    }
}

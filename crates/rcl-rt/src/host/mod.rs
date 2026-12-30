//! The interface of a machine (design/runtime.md, section 4.1).
//!
//! A machine runs processes and holds files. Every session type implements
//! [`Machine`], and nothing more. The operations are written against this
//! interface once, and operations.md defines their results for every
//! machine.
//!
//! | Call | Does |
//! |---|---|
//! | `exec`, `exec_from` | Start a program with arguments, environment, working directory and input. Give the exit code or the signal, and the two outputs. End the process when its deadline passes. The input of `exec_from` comes from a [`Source`] |
//! | `stat`, `list` | Describe a path or the entries of a directory |
//! | `read`, `open` | Open a file and give a reader; `open` also says how many bytes the file has |
//! | `write`, `write_from` | Make a file have a content, owner, group and mode, replacing it in one step. Say whether they changed anything, and return warnings. `write` can only compare. The content of `write_from` comes from a [`Source`] |
//! | `directory` | Makes a directory exist with an owner, group and mode |
//! | `remove`, `link` | Remove a path; make a symbolic link |
//! | `create` | Creates a file that nothing had the path of, through a new file and a hard link, or gives the content of the file that has the path |
//! | `existing` | What `create` would find, for a dry run |
//! | `network` | Says where the machine opens its connections. The calls `connect` and `settings` are in [`Network`] |
//! | `name` | The name of the machine for events |
//!
//! `local` implements the calls against the operating system. `posix`
//! implements them with scripts for a shell behind a transport, which
//! `ssh` and `sudo` provide; `sudo` wraps the transport of another machine.
//!
//! The calls on files follow operations.md, chapter 4: each one checks the
//! kind of the entry at its path and fails with the codes of that chapter,
//! so an operation adds only its arguments and its result. `directory` is
//! a call of its own because the other calls cannot create a directory
//! with its owner and mode in the order of operations.md, section 4.7. A
//! machine that does not have a call fails with `RCL5006`.
//!
//! Every call that reaches the machine takes a [`Watch`]: the deadline of
//! its try and the cancellation of the run. It fails with [`Watch::stop`]
//! as its code when one of them comes first (execution.md, sections 3.5
//! and 8), so nothing waits forever for a machine.

mod feed;
pub mod local;
pub mod posix;
pub mod scripted;
pub mod ssh;
pub mod sudo;

use std::fmt;
use std::io::{Read, Write};
use std::time::Duration;

use crate::clock::Watch;
use crate::diag::Code;
use crate::engine::Level;
use crate::message::{Message, Shown, public, subject};
use crate::say;
use crate::value::Value;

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
///
/// Its [`Message`] can quote what the call got. The engine makes the failure
/// of a step from it with [`Failure::judged`], whose message can be shown.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Failure<M = Message> {
    /// The code.
    pub code: Code,
    /// A text for people.
    pub message: M,
    /// The value of `outcome`.
    pub progress: Progress,
    /// Whether this is the failure of the operation `fail`, which is never
    /// tried again, whatever its code (execution.md, section 3.2).
    pub explicit: bool,
    /// Whether a change was made before the failure (operations.md,
    /// chapter 4): the field `changed` of the result.
    pub changed: bool,
    /// Whether nothing changed for certain, also if the outcome is unknown:
    /// no call that can change the machine was sent before the failure, or
    /// what the call made next to its target is gone.
    pub untouched: bool,
}

impl Failure {
    /// A failure. A message that is a `String` can quote anything, so it is
    /// redacted in a step with a value that is not public; [`say!`] makes
    /// one that says what it quotes.
    ///
    /// [`say!`]: crate::say
    pub fn new(code: Code, progress: Progress, message: impl Into<Message>) -> Failure {
        Failure {
            code,
            message: message.into(),
            progress,
            explicit: false,
            changed: false,
            untouched: false,
        }
    }

    /// The same failure as the failure of `fail`.
    #[must_use]
    pub fn explicit(mut self) -> Failure {
        self.explicit = true;
        self
    }

    /// The failure, after a change was made.
    #[must_use]
    pub fn after_change(mut self, changed: bool) -> Failure {
        self.changed |= changed;
        self
    }

    /// The failure of a call that only reads, before the first call that can
    /// change the machine.
    #[must_use]
    pub fn before_change(mut self) -> Failure {
        self.untouched = true;
        self
    }
}

impl Failure {
    /// The failure for a step. `level` is the highest level of what the step
    /// gave.
    pub fn judged(self, level: Level) -> Failure<Shown> {
        self.for_step(level, false)
    }

    /// Applies both the value level and the privacy of the enclosing step.
    pub(crate) fn for_step(self, level: Level, private: bool) -> Failure<Shown> {
        Failure {
            message: self.message.for_step(level, private),
            code: self.code,
            progress: self.progress,
            explicit: self.explicit,
            changed: self.changed,
            untouched: self.untouched,
        }
    }

    /// The same failure, of something that has to succeed before the
    /// operation starts.
    #[must_use]
    pub fn before_start(self) -> Failure {
        Failure {
            progress: Progress::NotStarted,
            ..self
        }
    }

    /// Whether the deadline or the cancellation of the run ended the work.
    /// The outcome is then unknown, also where the work itself is known
    /// (operations.md, chapter 7).
    pub(crate) fn is_stop(&self) -> bool {
        matches!(self.code, Code::TIMEOUT | Code::CANCELED)
    }

    /// The failure of a write whose content could not be read further. The
    /// target is as it was, however far the source got.
    pub(crate) fn of_content(error: std::io::Error) -> Failure {
        match Failure::from_io(error) {
            Ok(f)
                if f.progress == Progress::Unknown
                    && f.code != Code::CONNECTION_LOST
                    && !f.is_stop() =>
            {
                Failure {
                    progress: Progress::Completed,
                    ..f
                }
            }
            Ok(f) => f,
            Err(e) => Failure::new(
                Code::FILE_ERROR,
                Progress::Completed,
                say!("the content cannot be read: {}", e),
            ),
        }
    }

    /// The failure of a read of the file `path` that [`Machine::read`]
    /// opened.
    pub(crate) fn of_read(error: std::io::Error, path: &str) -> Failure {
        match Failure::from_io(error) {
            Ok(f) if f.code == Code::FILE_ERROR => Failure {
                message: say!("{} {}", subject(path), f.message),
                ..f
            },
            Ok(f) => f,
            Err(e) => Failure::new(
                Code::FILE_ERROR,
                Progress::Completed,
                say!("cannot read {}: {}", subject(path), e),
            ),
        }
    }

    /// The failure of a call that the limits of its try ended with `code`,
    /// the code of [`Watch::stop`].
    pub(crate) fn ended(code: Code) -> Failure {
        Failure::new(
            code,
            Progress::Unknown,
            say!("the call was ended: {}", Shown::from(why(code))),
        )
    }

    /// The failure inside an error that was made from one, or the error
    /// itself.
    pub fn from_io(error: std::io::Error) -> Result<Failure, std::io::Error> {
        error.downcast::<Failure>()
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Failure {}

/// A reader that gives the content of a request or of a file can fail with
/// a [`Failure`] of its own. It travels through [`std::io`] inside the
/// error, and [`Failure::from_io`] takes it out.
impl From<Failure> for std::io::Error {
    fn from(failure: Failure) -> std::io::Error {
        std::io::Error::other(failure)
    }
}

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
    /// What messages call the program, if its word is not public or the
    /// caller has another name for it.
    pub name: Option<Shown>,
    /// Whether the process outlives the connection to its machine
    /// (sessions.md, section 5.4). A machine without a connection, and one
    /// that cannot do it, runs the process as every other one. The process
    /// has no input then.
    pub keep: Option<Keep>,
    /// The variables of the environment of the program that the process does
    /// not get on the machine of the program.
    pub without: &'static [&'static str],
}

/// How a process outlives the connection to its machine.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Keep {
    /// How long the machine keeps what nobody fetches.
    pub hold: Duration,
    /// Whether an output of the process is not public: it may be in the
    /// memory of the machine only.
    pub private: bool,
}

/// A process whose connection was lost and that goes on: what
/// [`Machine::resume`] needs to pick it up.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Kept {
    /// The directory of the call on its machine.
    pub(crate) dir: String,
    /// A word that only the call and its directory have.
    pub(crate) token: String,
    /// The mark of the call that started the process.
    pub(crate) mark: String,
    /// What the machine said about the start of its system before the call.
    pub(crate) system: String,
    /// Whether the machine said that the process starts.
    pub(crate) started: bool,
    /// How many calls have asked for the directory.
    pub(crate) calls: u32,
    /// How long the machine keeps the directory.
    pub(crate) hold: Duration,
    /// When the call was sent, on a clock that goes on while the computer
    /// sleeps.
    pub(crate) sent: Option<Duration>,
    /// What messages call the program.
    pub(crate) name: Message,
    /// The standard output that arrived.
    pub(crate) stdout: Vec<u8>,
    /// The standard error that arrived.
    pub(crate) stderr: Vec<u8>,
    /// Until when the machine has to answer for the process, as a value of
    /// [`Clock::elapsed`](crate::clock::Clock::elapsed). `None` once it has.
    pub(crate) until: Option<i64>,
}

impl Kept {
    /// The failure of a process that did not start before its connection
    /// was lost, and that cannot start any more.
    pub(crate) fn not_started(&self) -> Failure {
        Failure::new(
            Code::CONNECTION_LOST,
            Progress::NotStarted,
            say!(
                "{} did not start: the connection to its machine was lost before",
                self.name
            ),
        )
    }
}

impl std::fmt::Debug for Kept {
    /// Without the outputs, which can be secret.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kept")
            .field("dir", &self.dir)
            .field("stdout", &self.stdout.len())
            .field("stderr", &self.stderr.len())
            .finish_non_exhaustive()
    }
}

/// What is known about a process that a machine did not see to its end.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub enum Fate {
    /// The machine ended it, or nobody can ask for it.
    #[default]
    Ended,
    /// Its connection was lost. The machine keeps its result.
    Kept(Box<Kept>),
    /// Its machine did not come back, for this reason. It can go on.
    Away(Message),
    /// It is not on its machine any longer, and left no exit code.
    Gone,
    /// It ended, but its machine could not keep all of its output.
    Short,
}

impl ExecRequest {
    /// The program in a message. Without [`name`](ExecRequest::name) it is
    /// a quote of the first word, which a step with a value that is not
    /// public redacts.
    pub fn program(&self) -> Message {
        match &self.name {
            Some(name) => name.clone().into(),
            None => self.cmd.first().cloned().unwrap_or_default().into(),
        }
    }
}

/// Where a call reads bytes that are no value of the scenario: the content
/// of a file or the input of a process.
pub enum Source<'a> {
    /// The regular file at this path of the same machine. A machine behind
    /// a session reads it there, so its bytes do not pass through the
    /// program (network.md, section 10.4).
    File(String),
    /// A reader. An error that was made from a [`Failure`] is the failure
    /// of the call. A reader that has to wait can fail with
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock) after a few
    /// milliseconds, as a [`Connection`] does; the call then looks at its
    /// limits and reads again.
    Reader(Box<dyn Read + Send + 'a>),
}

impl fmt::Debug for Source<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::File(path) => f.debug_tuple("File").field(path).finish(),
            Source::Reader(_) => f.write_str("Reader"),
        }
    }
}

/// How a process ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    /// With an exit code.
    Code(i32),
    /// By a signal, with its number.
    Signal(i32),
    /// The call returned before the process ended: a stop ended the call,
    /// and the process was still being ended. Only a result with `stopped`
    /// has it.
    Unknown,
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
    /// ended by itself: `RCL5003` when the deadline passed, `RCL5004` at a
    /// cancellation, and `RCL5304` when the connection was lost.
    pub stopped: Option<Code>,
    /// Whether the machine ended the process alone and not its process
    /// group, so that what the process started can go on.
    pub alone: bool,
    /// What is known about a process that did not end by itself.
    pub fate: Fate,
}

impl ExecResult {
    /// The result of a process that `kept` describes, which stopped with
    /// `code` for the engine, and whose fate is `fate`.
    pub(crate) fn lost(kept: Kept, code: Code, fate: Fate) -> ExecResult {
        ExecResult {
            exit: Exit::Unknown,
            stdout: kept.stdout,
            stderr: kept.stderr,
            stopped: Some(code),
            alone: false,
            fate,
        }
    }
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

/// What `write` makes a file have (operations.md, section 4.2).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct WriteRequest {
    /// The path of the file. A symbolic link is followed, and the file
    /// that it points to is written.
    pub path: String,
    /// The content, or `None` to keep the content and set only the owner,
    /// the group and the mode of a file that exists.
    pub content: Option<Vec<u8>>,
    /// The owner, a name or an ID in decimal digits. Without it, a file
    /// that is replaced keeps its owner, and a new file belongs to the user
    /// of the session.
    pub owner: Option<String>,
    /// The group, in the same way.
    pub group: Option<String>,
    /// The permission bits. Without them, a file that is replaced keeps its
    /// mode, and a new file gets `0o644`, or `0o600` if `sensitive`.
    pub mode: Option<u32>,
    /// The content is sensitive (language.md, section 24.4).
    pub sensitive: bool,
    /// A command that checks the new file, with its path as the last
    /// argument, before it takes the place of the target.
    pub validate: Option<Vec<String>>,
    /// What messages call the program of `validate`, as
    /// [`ExecRequest::name`].
    pub validator: Option<Shown>,
    /// A path for a copy of the old content, made only when the content
    /// changes.
    pub backup: Option<String>,
    /// Only compare: say whether a write would change the file, and change
    /// nothing.
    pub compare: bool,
    /// The variables that the command of `validate` does not get, as
    /// [`ExecRequest::without`].
    pub without: &'static [&'static str],
}

impl WriteRequest {
    /// The program of `validate` in a message.
    pub fn validating(&self) -> Message {
        match (&self.validator, &self.validate) {
            (Some(name), _) => name.clone().into(),
            (None, Some(cmd)) => cmd.first().cloned().unwrap_or_default().into(),
            (None, None) => "the command of validate".into(),
        }
    }
}

/// What `write`, `directory` and `link` did.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Written {
    /// Whether the call changed anything.
    pub changed: bool,
    /// Problems that do not fail the call, because it did its work: a new
    /// entry without the label of its path, or a directory that was not
    /// flushed. A tool prints each one as a warning.
    pub warnings: Vec<Message>,
}

/// A call without a problem that changed something, or did not.
impl From<bool> for Written {
    fn from(changed: bool) -> Written {
        Written {
            changed,
            warnings: Vec::new(),
        }
    }
}

/// What `directory` makes a directory have (operations.md, section 4.7).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct DirectoryRequest {
    /// The path of the directory. A symbolic link is not followed.
    pub path: String,
    /// The owner, a name or an ID in decimal digits, if it is set.
    pub owner: Option<String>,
    /// The group, in the same way.
    pub group: Option<String>,
    /// The requested permission bits. A new directory defaults to `0o755`.
    pub mode: Option<u32>,
    /// Compare and set all twelve bits, including special bits, for `fullMode`.
    /// An ordinary `mode` manages only the lowest nine bits.
    pub full_mode: bool,
}

impl DirectoryRequest {
    /// The permission bits managed by this request.
    pub(crate) fn mode_bits(&self) -> u32 {
        if self.full_mode { 0o7777 } else { 0o777 }
    }
}

/// What `create` makes (operations.md, section 5.2): a file that nothing
/// had the path of.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct CreateRequest {
    /// The path of the file.
    pub path: String,
    /// The content.
    pub content: Vec<u8>,
    /// The owner, a name or an ID in decimal digits. Without it, the file
    /// belongs to the user of the session.
    pub owner: Option<String>,
    /// The group, in the same way. Without it, the file has the group that
    /// a new file gets.
    pub group: Option<String>,
    /// The permission bits.
    pub mode: u32,
}

/// What `create` found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Created {
    /// Nothing had the path, and the call made the file.
    New {
        /// The content that the file holds now. A machine that wrote the
        /// content of the request gives it back; the scripted host gives
        /// the value that the harness reports.
        content: Vec<u8>,
        /// The warnings of `write` after its point of success.
        warnings: Vec<Message>,
    },
    /// A regular file has the path, maybe through a symbolic link, or
    /// another run made it first. This is its content. The call changed
    /// nothing.
    Exists(Vec<u8>),
}

/// What `remove` may remove.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Removal {
    /// A regular file or a symbolic link, which is removed itself.
    File,
    /// An empty directory.
    Directory,
}

/// A TCP connection that a machine opened (design/runtime.md, section 6).
///
/// A read or a write that cannot go on fails with
/// [`WouldBlock`](std::io::ErrorKind::WouldBlock) after a few milliseconds,
/// so that its caller can look at the deadline and at the cancellation of
/// the run and call again. A write is called again with the same bytes: a
/// part of them can be on its way. A read of 0 bytes is the end of the
/// connection.
/// To drop the connection closes it.
pub trait Connection: Read + Write + Send {}

impl<T: Read + Write + Send> Connection for T {}

/// Where a machine opens its connections.
#[derive(Clone, Copy)]
pub enum Route<'a> {
    /// The machine is the one of the program: the client opens them with
    /// [`local::Local`].
    Program,
    /// Through the session of the machine.
    Session(&'a dyn Network),
    /// Nowhere: a script answers for the machine and the servers.
    #[cfg(feature = "world")]
    Answered(&'a dyn Answers),
}

/// A machine whose script answers a network operation as a whole
/// (conformance/README.md): the scripted host.
#[cfg(feature = "world")]
pub trait Answers: Send + Sync {
    /// Performs the operation of the scope with `args`, the arguments that
    /// reach a machine, and gives the result fields `fields`, each of the
    /// type that stands next to its name. A field that the script leaves
    /// out is Missing. An operation that takes time ends at the limits of
    /// `watch`.
    fn answer(
        &self,
        args: &[(&str, Value)],
        fields: &[(&str, crate::value::Type)],
        watch: &Watch<'_>,
    ) -> Result<Vec<Value>, Failure>;
}

/// The network of a machine (design/runtime.md, sections 4.1 and 6).
pub trait Network: Send + Sync {
    /// Opens a TCP connection from the machine to `host`, a name or an
    /// address, within `limit`. The name is resolved on the machine.
    ///
    /// A connection that the machine cannot make is `RCL5501`, one that it
    /// does not allow is `RCL5306`, and both have the progress
    /// `NotStarted`. The message says why and names neither the host nor
    /// the port: only the caller knows whether they are public. When the
    /// deadline of `watch` passes or the run is canceled, the call ends
    /// with [`Watch::stop`] as its code.
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure>;

    /// Says which proxy the environment of the machine names and which
    /// certificates it trusts. A session type that has to ask its machine
    /// asks once for each session. A failure has the progress `NotStarted`.
    /// When the deadline of `watch` passes or the run is canceled, the call
    /// ends with [`Watch::stop`] as its code.
    fn settings(&self, watch: &Watch<'_>) -> Result<NetSettings, Failure>;
}

/// What a machine says about its network (network.md, sections 3.1 and
/// 3.2).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct NetSettings {
    /// The variables of [`PROXY_VARIABLES`] that are set and not empty in
    /// the environment of the machine, with their values.
    pub variables: Vec<(String, String)>,
    /// The content of the certificate store of the machine, as PEM text:
    /// the file that `SSL_CERT_FILE` names there, or the first of
    /// [`CERTIFICATE_STORES`], whichever exists first, up to [`STORE_MAX`]
    /// bytes. Empty if the machine has none.
    pub store: Vec<u8>,
}

/// The variables of a machine that name its proxies.
pub const PROXY_VARIABLES: [&str; 7] = [
    "https_proxy",
    "HTTPS_PROXY",
    "http_proxy",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

/// The files that can hold the certificate store of a machine, after the
/// one that `SSL_CERT_FILE` names.
pub const CERTIFICATE_STORES: [&str; 5] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

/// The most bytes of a certificate store that are read: 4 MiB.
pub const STORE_MAX: u64 = 4 * 1024 * 1024;

/// Why the limits of a try ended a call with `code`.
fn why(code: Code) -> &'static str {
    if code == Code::CANCELED {
        "the run was canceled"
    } else {
        "it did not end before its deadline"
    }
}

/// The reader of a file within the limits of `watch`.
struct Limited<'w> {
    from: Box<dyn Read + Send>,
    watch: Watch<'w>,
}

impl Read for Limited<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if let Some(code) = self.watch.stop() {
                return Err(Failure::ended(code).into());
            }
            match self.from.read(buf) {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                read => return read,
            }
        }
    }
}

fn unsupported(machine: &str, call: &str) -> Failure {
    Failure::new(
        Code::OPERATION_FAILED,
        Progress::NotStarted,
        say!(
            "the machine {} does not support {} yet",
            public(machine),
            public(call)
        ),
    )
}

impl std::fmt::Debug for dyn Machine + '_ {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Machine").field(&self.name()).finish()
    }
}

/// The machine of a program whose operations use no machine. It has the
/// name of the machine of the program, and supports no call.
#[derive(Clone, Copy, Debug)]
pub struct Unused;

impl Machine for Unused {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        _: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        Err(unsupported(self.name(), "exec"))
    }
}

/// The operation that makes the calls of a machine during one try: its
/// name as events give it, and its bound arguments by the names of its
/// contract. A Missing value is an argument that the invocation does not
/// give.
#[derive(Clone, Copy, Debug)]
pub struct OpScope<'a> {
    /// The name of the operation in events, such as `fs.read`; `exec` for
    /// a `probe`.
    pub name: &'a str,
    /// The names of the arguments, in the order of the contract.
    pub names: &'a [&'static str],
    /// The values of the arguments, in the same order.
    pub values: &'a [Value],
}

/// A machine: something that runs processes and holds files.
pub trait Machine: Send + Sync {
    /// The name of the machine, for events.
    fn name(&self) -> &str;

    /// The name of the kernel of the machine, as `uname -s` prints it, if
    /// its session type read it when the session opened. The engine
    /// compares it with the kernel of the profile of the session
    /// (sessions.md, section 4.2). A machine of the program, and one that
    /// has the system of the session below it, give none.
    fn kernel(&self) -> Option<&str> {
        None
    }

    /// The machine for the calls of one try of the operation `op`, or
    /// `None` if this machine works the same for every operation. The
    /// scripted host of the conformance protocol answers per operation,
    /// so it needs the name and the arguments; every other machine keeps
    /// the default.
    fn scoped<'a>(&'a self, op: OpScope<'a>) -> Option<Box<dyn Machine + 'a>> {
        let _ = op;
        None
    }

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

    /// Picks up a process of [`exec`](Machine::exec) whose connection was
    /// lost, through a new connection to its machine (sessions.md, section
    /// 5.4), and waits for it as `exec` does. `output` gets what the lost
    /// connection did not bring, and the result holds everything.
    ///
    /// The process went on, so one that ended counts with its result, also
    /// after the deadline of `watch`. Only a process that still runs then is
    /// ended. `late` are the limits around the operation, which end the
    /// call in any case.
    ///
    /// A process that never started, and cannot start any more, is
    /// `RCL5304` with the progress `NotStarted`.
    fn resume(
        &self,
        kept: Kept,
        watch: &Watch<'_>,
        late: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let _ = (kept, watch, late, output);
        Err(unsupported(self.name(), "exec.resume"))
    }

    /// Starts a program like `exec`, with the bytes of `input` as its
    /// standard input. The `stdin` of the request is not used.
    ///
    /// The input is read piece by piece while the process runs. When it
    /// fails, the process is ended like at a deadline, and its input stays
    /// open until it ended, so that it never takes a part for the whole.
    /// The call then fails with the failure of the input and the progress
    /// `Unknown`, or `NotStarted` if nothing started (network.md, section
    /// 10.4).
    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let _ = (request, input, watch, output);
        Err(unsupported(self.name(), "an input from a stream"))
    }

    /// Describes a path without following a link at its end, or gives
    /// `None` if nothing is there or the path passes through something that
    /// is not a directory.
    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        let _ = (path, watch);
        Err(unsupported(self.name(), "stat"))
    }

    /// Describes the entries of a directory, which a link can name, in
    /// the order of their names. A link among them is not followed.
    fn list(&self, path: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        let _ = (path, watch);
        Err(unsupported(self.name(), "list"))
    }

    /// Opens a regular file for reading. A link is followed. The limits of
    /// `watch` hold for the reader too: a read that they end fails with the
    /// [`Failure`] of the stop.
    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        let (_, from) = self.open(path, watch)?;
        Ok(Box::new(Limited {
            from,
            watch: *watch,
        }))
    }

    /// Opens a regular file like `read`, and says how many bytes it has. The
    /// file can change while it is read. The reader outlives the call, so it
    /// does not know the limits: a read that has to wait can fail with
    /// [`WouldBlock`](std::io::ErrorKind::WouldBlock), as that of a
    /// [`Source`] can, and its caller looks at them.
    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        let _ = (path, watch);
        Err(unsupported(self.name(), "open"))
    }

    /// Makes a file have a content, owner, group and mode, replacing it in
    /// one step (operations.md, section 4.2). The command of `validate`
    /// runs within the deadline of `watch`.
    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        let _ = (request, watch);
        Err(unsupported(self.name(), "write"))
    }

    /// Makes a file have the content of a source, like `write` in
    /// everything else. The `content` of the request is not used. With
    /// `compare` nothing is read or written, and the content counts as
    /// another one.
    ///
    /// The source is read once, to its end, after the checks of the target.
    /// The content goes into the new file, which is then compared with the
    /// target. When the source fails, the target is as it was, and the
    /// failure is the one of the source ([`Failure::from_io`]), with the
    /// progress `Completed` unless nothing started or the connection to the
    /// machine was lost (network.md, sections 7 and 10.4). The deadline and
    /// the cancellation of `watch` end the call between two pieces.
    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        let _ = (request, content, watch);
        Err(unsupported(self.name(), "a write from a stream"))
    }

    /// Makes a directory exist with an owner, group and mode, creating the
    /// directories on the way. Every directory that it makes gets the
    /// SELinux label that the policy has for its path.
    fn directory(&self, request: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        let _ = (request, watch);
        Err(unsupported(self.name(), "directory"))
    }

    /// Removes the entry at a path if it is of the kind that `removal`
    /// allows. Says whether something was there.
    fn remove(&self, path: &str, removal: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        let _ = (path, removal, watch);
        Err(unsupported(self.name(), "remove"))
    }

    /// Makes `path` a symbolic link to `target`, replacing a link that
    /// points elsewhere in one step. A link that it makes gets the SELinux
    /// label that the policy has for its path.
    fn link(&self, path: &str, target: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        let _ = (path, target, watch);
        Err(unsupported(self.name(), "link"))
    }

    /// Creates a file that nothing had the path of, in one step: a new file
    /// in the directory of the path, which only the user of the session can
    /// read, with the content, the owner, the group and the mode, flushed
    /// to permanent storage, and then linked to the path as a hard link.
    /// The system makes the link only if nothing has the path. If a regular
    /// file has the path, before or because another run made it first, the
    /// call reads it instead. It never replaces or changes a file.
    ///
    /// A directory that does not exist is `RCL5201`, and an entry of
    /// another kind at the path is `RCL5203`. Every failure comes before
    /// the link and leaves no new file.
    fn create(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        let _ = (request, watch);
        Err(unsupported(self.name(), "create"))
    }

    /// Says what `create` would find at `path`, and changes nothing: the
    /// content of the file that has the path, or `None` if nothing has it. A
    /// dry run of `random.string` asks this.
    fn existing(&self, path: &str, watch: &Watch<'_>) -> Result<Option<Vec<u8>>, Failure> {
        if self.stat(path, watch)?.is_none() {
            return Ok(None);
        }
        let mut content = Vec::new();
        self.read(path, watch)?
            .read_to_end(&mut content)
            .map_err(|e| Failure::of_read(e, path))?;
        Ok(Some(content))
    }

    /// Reads the boot id: a value that the system makes new at every start
    /// (operations.md, section 5.3). A machine that a session of another
    /// type than `local` reaches has one.
    fn boot_id(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        let _ = watch;
        Err(unsupported(self.name(), "boot ids"))
    }

    /// Starts the restart of the system, without waiting for it
    /// (operations.md, section 5.3). A connection that is lost during the
    /// call is `RCL5304`, with the outcome `unknown` if the machine may have
    /// got the command.
    fn reboot(&self, watch: &Watch<'_>) -> Result<(), Failure> {
        let _ = watch;
        Err(unsupported(self.name(), "reboot"))
    }

    /// Says where the machine opens its connections.
    ///
    /// `connect` and `settings` are not calls of this trait, because every
    /// program holds the calls of its machines, and a program without a
    /// network operation must not grow by a client that it never uses.
    fn network(&self) -> Result<Route<'_>, Failure> {
        Err(unsupported(self.name(), "network operations"))
    }
}

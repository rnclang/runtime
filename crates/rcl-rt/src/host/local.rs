//! The machine of the program (design/runtime.md, sections 4.2, 5 and 6).
//!
//! A process is started without a shell and without a terminal. The runtime
//! searches `PATH` itself, in the environment that the process gets, as
//! operations.md, section 3.1, requires. The process leads a new process
//! group. Two threads read its standard output and standard error to their
//! ends, a third waits for the process, and a fourth writes its input, if
//! there is one, and closes the pipe. The calling thread collects what they
//! report and hands each piece of an output on as it arrives. When the
//! run is canceled or the deadline of the execution passes before the
//! process ended and both outputs reached their ends, the process group
//! gets `SIGTERM`, and the call gives what was read until then. A thread
//! that the clock keeps sends `SIGKILL` to the group if it is still there
//! five seconds later (design/runtime.md, section 5).
//!
//! The calls on files are in the module `files`, the lookup of owners and
//! groups by name in `ids`, and the connections in `connect`. A file system
//! can hang, so a helper thread makes the calls on files and starts the
//! processes, and the calling thread gives up the wait at the limits
//! (`aside`).

use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::io::{Cursor, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;
use std::time::Duration;

use super::{
    Connection, CreateRequest, Created, DirectoryRequest, ExecRequest, ExecResult, Exit, Failure,
    Fate, FileInfo, Machine, NetSettings, Network, Progress, Removal, Route, Source, Stream,
    WriteRequest, Written,
};

use super::feed::Feed;

mod aside;
mod connect;
mod files;
mod helper;
mod ids;
mod kept;
mod line;
pub(crate) use ids::user_name;
pub mod spawn;

use aside::{Ask, Caller, Within, call, call_with};
use files::Content;
pub use files::{Os, Step, System};

/// How long the outputs may stay open after the process group got
/// `SIGTERM`. A process that ignores the signal or left the group can hold
/// them longer; the call then gives what was read.
const DRAIN: Duration = Duration::from_secs(1);
/// How often the collection of a process looks at the cancellation of the
/// run.
const POLL: Duration = Duration::from_millis(20);
/// How long a process group has after `SIGTERM` before it gets `SIGKILL`.
const GRACE: Duration = Duration::from_secs(5);
use crate::clock::{Clock, Watch};
use crate::diag::Code;
use crate::message::{Message, public};
use crate::say;

/// The machine that runs the program.
///
/// Its calls on files are system calls, and nothing can end one that waits
/// for a file system that stopped answering. The machine then gives up the
/// wait, and the call can still finish later (design/runtime.md, section
/// 4.2).
#[derive(Clone, Copy, Debug, Default)]
pub struct Local;

/// The machine that runs the program, with another [`System`] for its
/// writes: a test watches the steps, makes one fail or hang, or stands in
/// for SELinux.
#[derive(Clone)]
pub struct Traced(pub Arc<dyn System>);

impl Machine for Traced {
    fn name(&self) -> &str {
        Local.name()
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        Local.exec(request, watch, output)
    }

    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        Local.exec_from(request, input, watch, output)
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        Local.stat(path, watch)
    }

    fn list(&self, path: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        Local.list(path, watch)
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        Local.open(path, watch)
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        write(&self.0, request, None, watch)
    }

    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        write(&self.0, request, Some(content), watch)
    }

    fn directory(&self, request: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        directory(&self.0, request, watch)
    }

    fn remove(&self, path: &str, removal: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        Local.remove(path, removal, watch)
    }

    fn link(&self, path: &str, target: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        link(&self.0, path, target, watch)
    }

    fn create(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        create(&self.0, request, watch)
    }

    fn network(&self) -> Result<Route<'_>, Failure> {
        Ok(Route::Program)
    }
}

impl Local {
    /// The local machine.
    pub fn new() -> Local {
        Local
    }
}

fn not_found(message: Message) -> Failure {
    Failure::new(Code::PROGRAM_NOT_FOUND, Progress::NotStarted, message)
}

fn start_failed(message: Message) -> Failure {
    Failure::new(Code::START_FAILED, Progress::NotStarted, message)
}

/// Whether the engine may execute the regular file at `path`.
fn executable(path: &Path) -> bool {
    if !path.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid C string that lives for the call, and access(2)
    // only reads it.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Finds the program of `name`: a path if it contains `/`, relative to the
/// working directory of the process; otherwise the first directory of
/// `path` that holds a regular file with this name that may be executed.
/// An entry of `path` that is empty or not absolute is skipped.
fn find_program(name: &str, path: Option<&OsStr>, workdir: &Path) -> Option<PathBuf> {
    if name.contains('/') {
        let program = workdir.join(name);
        return program.symlink_metadata().is_ok().then_some(program);
    }
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// What the threads of a process tell the thread that waits for it.
enum Report {
    /// A piece of an output, in its order.
    Piece(Stream, Vec<u8>),
    /// An output reached its end, or could not be read further.
    End(Stream, std::io::Result<()>),
    /// The process ended.
    Exited(std::io::Result<ExitStatus>),
}

/// The size of one read from a pipe.
const PIECE: usize = 64 * 1024;

/// Reads an output to its end on a thread of its own, piece by piece, so
/// that what was read is kept when the process is ended. With `room`, each
/// piece takes a place there first, which the reader of the pieces gives
/// back: a process that writes faster than its output is used then waits.
fn read_pieces(
    stream: Stream,
    mut source: impl Read + Send + 'static,
    to: Sender<Report>,
    room: Option<SyncSender<()>>,
) {
    thread::spawn(move || {
        let mut buf = vec![0; PIECE];
        loop {
            let report = match source.read(&mut buf) {
                Ok(0) => Report::End(stream, Ok(())),
                Ok(n) => Report::Piece(stream, buf[..n].to_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => Report::End(stream, Err(e)),
            };
            let last = matches!(report, Report::End(..));
            if let Some(room) = room.as_ref().filter(|_| !last)
                && room.send(()).is_err()
            {
                return;
            }
            if to.send(report).is_err() || last {
                return;
            }
        }
    });
}

/// A native caller can leave SIGPIPE at its default disposition. On Darwin
/// the signal can reach a different thread. Suppress it on this pipe.
#[cfg(target_vendor = "apple")]
fn suppress_sigpipe(pipe: &ChildStdin) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the pipe stays open for the call and the flag takes an int.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Linux directs SIGPIPE to the writing thread. Block it on the dedicated
/// input thread alone. Any pending signal is discarded when the thread exits.
#[cfg(not(target_vendor = "apple"))]
fn suppress_sigpipe(_pipe: &ChildStdin) -> std::io::Result<()> {
    let mut blocked = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the set before either call reads it.
    // pthread_sigmask accepts a null pointer for the previous mask.
    unsafe {
        if libc::sigemptyset(blocked.as_mut_ptr()) != 0
            || libc::sigaddset(blocked.as_mut_ptr(), libc::SIGPIPE) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let rc = libc::pthread_sigmask(libc::SIG_BLOCK, blocked.as_ptr(), std::ptr::null_mut());
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc));
        }
    }
    Ok(())
}

/// Copies `input` to the standard input of a process, piece by piece, and
/// closes it. A process that reads only a part of its input is no error.
fn write_input(mut pipe: ChildStdin, mut input: impl Read) -> std::io::Result<()> {
    suppress_sigpipe(&pipe)?;
    let mut buf = vec![0; PIECE];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match pipe.write_all(&buf[..n]) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
            result => result?,
        }
    }
}

/// `write`, or `write_from` with the content of `from`.
fn write(
    sys: &Arc<dyn System>,
    request: &WriteRequest,
    from: Option<Source<'_>>,
    watch: &Watch<'_>,
) -> Result<Written, Failure> {
    let (mut source, file) = match from {
        None => (None, None),
        Some(Source::Reader(reader)) => (Some(reader), None),
        Some(Source::File(path)) => (None, Some(path)),
    };
    let given = source.is_some();
    let mut answer = |ask| match ask {
        Ask::Piece(mut buf, to) => {
            let read = source
                .as_mut()
                .map_or(Ok(0), |from| next_piece(&mut **from, &mut buf, watch));
            // A source is read once, to its end.
            if !read.as_ref().is_ok_and(|n| *n > 0) {
                source = None;
            }
            to.send((buf, read));
        }
        Ask::Validate(path, to) => {
            to.send(files::validate(request, &path, watch));
        }
    };
    let (sys, owned) = (Arc::clone(sys), request.clone());
    let path = &request.path;
    call_with(&|| aside::on(path), watch, &mut answer, move |caller| {
        let from = match file {
            Some(path) => Some(Content::File(files::open(&path)?.1)),
            None => given.then_some(Content::Caller),
        };
        files::write(&*sys, owned, from, caller)
    })
}

/// Reads a piece of the content of a file from its source, or fails at the
/// limits of `watch`.
fn next_piece(from: &mut dyn Read, buf: &mut [u8], watch: &Watch<'_>) -> std::io::Result<usize> {
    loop {
        if let Some(code) = watch.stop() {
            let why = if code == Code::CANCELED {
                "the run was canceled"
            } else {
                "the deadline passed"
            };
            return Err(Failure::new(
                code,
                Progress::Unknown,
                say!(
                    "{} before the whole content arrived; the target is unchanged",
                    public(why)
                ),
            )
            .before_change()
            .into());
        }
        match from.read(buf) {
            // A source that has to wait: look at the limits and ask again.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) => {}
            read => return read,
        }
    }
}

fn create(
    sys: &Arc<dyn System>,
    request: &CreateRequest,
    watch: &Watch<'_>,
) -> Result<Created, Failure> {
    let (sys, owned) = (Arc::clone(sys), request.clone());
    call(&request.path, watch, move |_, caller| {
        files::create(&*sys, owned, caller)
    })
}

fn directory(
    sys: &Arc<dyn System>,
    request: &DirectoryRequest,
    watch: &Watch<'_>,
) -> Result<Written, Failure> {
    let (sys, owned) = (Arc::clone(sys), request.clone());
    call(&request.path, watch, move |_, caller| {
        files::directory(&*sys, &owned, caller)
    })
}

fn link(
    sys: &Arc<dyn System>,
    path: &str,
    target: &str,
    watch: &Watch<'_>,
) -> Result<Written, Failure> {
    let (sys, target) = (Arc::clone(sys), target.to_owned());
    call(path, watch, move |path, caller| {
        files::link(&*sys, path, &target, caller)
    })
}

/// Both outputs and the status of a process.
struct Collected {
    stdout: std::io::Result<Vec<u8>>,
    stderr: std::io::Result<Vec<u8>>,
    /// Which outputs reached their ends.
    ended: [bool; 2],
    status: Option<std::io::Result<ExitStatus>>,
    stopped: Option<Code>,
    /// The failure of the source of the input, which ended the process.
    unfed: Option<Failure>,
}

impl Collected {
    fn done(&self) -> bool {
        self.ended == [true, true] && self.status.is_some()
    }

    fn output(&mut self, stream: Stream) -> (&mut std::io::Result<Vec<u8>>, &mut bool) {
        match stream {
            Stream::Stdout => (&mut self.stdout, &mut self.ended[0]),
            Stream::Stderr => (&mut self.stderr, &mut self.ended[1]),
        }
    }
}

/// The process group that a started process leads.
#[derive(Clone)]
struct Group {
    id: libc::pid_t,
    /// Whether the leader ended and was waited for.
    waited: Arc<AtomicBool>,
}

impl Group {
    fn new(id: u32) -> Group {
        Group {
            id: libc::pid_t::try_from(id).unwrap_or(libc::pid_t::MAX),
            waited: Arc::default(),
        }
    }

    /// Sends `signal` to every process of the group, and says whether one
    /// of them can get it. The signal 0 only asks.
    fn signal(&self, signal: libc::c_int) -> std::io::Result<()> {
        // SAFETY: kill(2) takes plain integers and touches no memory of this
        // process. The group keeps its id while a process of it lives, so
        // the signal reaches the group of the child or no process.
        if unsafe { libc::kill(-self.id, signal) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    /// Whether the group has no process left to wait for.
    ///
    /// `EPERM` alone does not say so. macOS gives it while the group has
    /// only processes that ended and were not waited for, and every system
    /// gives it for the processes of another user. The leader decides then:
    /// a process of another user that is left after it cannot be ended.
    fn gone(&self) -> bool {
        let waited = self.waited.load(Ordering::Acquire);
        self.signal(0)
            .is_err_and(|e| waited || e.raw_os_error() != Some(libc::EPERM))
    }
}

/// Sends `SIGTERM` to a process group, and `SIGKILL` after `grace` if a
/// process of it is still there. The clock keeps the thread that waits.
/// Only then `feed` closes the input: a program that goes on after
/// `SIGTERM` must not see an end. A time alone would not do, because both
/// threads can stand still until every time has passed.
fn end_group(group: &Group, clock: &dyn Clock, feed: &Feed, grace: Duration) {
    let _ = group.signal(libc::SIGTERM);
    let group = group.clone();
    let feed = feed.clone();
    let ender = thread::spawn(move || {
        let start = std::time::Instant::now();
        while !group.gone() {
            if start.elapsed() >= grace {
                // macOS gives a signal to the members of a group one after
                // the other. A shell whose child is dead could run its next
                // command before its own signal comes. A stopped one cannot.
                if cfg!(target_os = "macos") {
                    let _ = group.signal(libc::SIGSTOP);
                }
                let _ = group.signal(libc::SIGKILL);
                // The group is gone when its processes have been waited
                // for: the leader by the thread that waits for it.
                let killed = std::time::Instant::now();
                while !group.gone() && killed.elapsed() < DRAIN {
                    thread::sleep(POLL);
                }
                break;
            }
            thread::sleep(POLL);
        }
        feed.over();
    });
    clock.outlive(ender);
}

/// Takes the reports of a process until it ended and both outputs reached
/// their ends, and gives each piece to `output` as it arrives. If the run
/// is canceled, the deadline of `watch` passes or the source of the input
/// fails first, ends the process group and waits [`DRAIN`] at most for the
/// rest.
fn collect(
    group: &Group,
    reports: &Receiver<Report>,
    feed: &Feed,
    watch: &Watch<'_>,
    output: &mut dyn FnMut(Stream, &[u8]),
) -> Collected {
    let mut got = Collected {
        stdout: Ok(Vec::new()),
        stderr: Ok(Vec::new()),
        ended: [false, false],
        status: None,
        stopped: None,
        unfed: None,
    };
    let mut killed = None;
    while !got.done() {
        // The clock of the watch decides, not the timer of the channel, and
        // a cancellation wins over a deadline at the same moment. The stop
        // is checked before every receive: a process that writes without a
        // pause keeps the channel full.
        if killed.is_none() {
            got.stopped = watch.stop();
            if got.stopped.is_none() {
                got.unfed = feed.failure();
            }
            if got.stopped.is_some() || got.unfed.is_some() {
                end_group(group, watch.clock, feed, GRACE);
                killed = Some(std::time::Instant::now());
            }
        }
        let report = match (killed, watch.remaining()) {
            (Some(at), _) => {
                let left = DRAIN.saturating_sub(std::time::Instant::elapsed(&at));
                if left.is_zero() {
                    break;
                }
                reports.recv_timeout(left)
            }
            // The cancellation has no channel: look at it now and then.
            (None, None) => reports.recv_timeout(POLL),
            (None, Some(left)) => reports
                .recv_timeout(Duration::from_nanos(u64::try_from(left).unwrap_or(0)).min(POLL)),
        };
        match report {
            Ok(Report::Piece(stream, bytes)) => {
                output(stream, &bytes);
                if let (Ok(buffer), _) = got.output(stream) {
                    buffer.extend_from_slice(&bytes);
                }
            }
            Ok(Report::End(stream, end)) => {
                let (buffer, ended) = got.output(stream);
                *ended = true;
                if let Err(e) = end {
                    *buffer = Err(e);
                }
            }
            Ok(Report::Exited(status)) => got.status = Some(status),
            // Every thread ended without its report.
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    got
}

impl Machine for Local {
    fn name(&self) -> &str {
        "local"
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        call(path, watch, |path, _| files::stat(path)).map_err(Failure::before_change)
    }

    fn list(&self, path: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        call(path, watch, files::list).map_err(Failure::before_change)
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        let (_, from) = aside::open(path, watch)?;
        Ok(Box::new(Within {
            from,
            path: path.to_owned(),
            watch: *watch,
        }))
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        let (size, file) = aside::open(path, watch)?;
        Ok((size, Box::new(file)))
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        write(&os(), request, None, watch)
    }

    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        write(&os(), request, Some(content), watch)
    }

    fn directory(&self, request: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        directory(&os(), request, watch)
    }

    fn remove(&self, path: &str, removal: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        call(path, watch, move |path, caller| {
            files::remove(path, removal, caller)
        })
    }

    fn link(&self, path: &str, target: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        link(&os(), path, target, watch)
    }

    fn create(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        create(&os(), request, watch)
    }

    fn network(&self) -> Result<Route<'_>, Failure> {
        Ok(Route::Program)
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let input = (!request.stdin.is_empty())
            .then(|| -> Box<dyn Read + Send> { Box::new(Cursor::new(request.stdin.clone())) });
        Local::run(request, input, watch, output)
    }

    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let input = match input {
            Source::Reader(reader) => reader,
            Source::File(path) => self.open(&path, watch).map_err(Failure::before_start)?.1,
        };
        Local::run(request, Some(input), watch, output)
    }
}

/// The operating system, for the calls that ask it.
fn os() -> Arc<dyn System> {
    Arc::new(Os)
}

/// A process that was started. One that nobody takes, because its start
/// took longer than the limits of the call, is ended at once.
struct Started(Option<Child>);

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = Group::new(child.id()).signal(libc::SIGKILL);
            thread::spawn(move || child.wait());
        }
    }
}

impl Local {
    /// Runs a process with `input` as its standard input. Ends it when the
    /// deadline passes, the run is canceled, or `input` fails.
    fn run(
        request: &ExecRequest,
        input: Option<Box<dyn Read + Send>>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let called = request.program();
        let owned = ExecRequest {
            cmd: request.cmd.clone(),
            env: request.env.clone(),
            workdir: request.workdir.clone(),
            stdin: Vec::new(),
            name: request.name.clone(),
            keep: None,
            without: request.without,
        };
        let what = || match &request.workdir {
            Some(dir) => say!("the start of {} in {}", called, public(dir)),
            None => say!("the start of {}", called),
        };
        let mut started = call_with(&what, watch, &mut |_| {}, move |caller| {
            Local::start(&owned, caller)
        })?;
        let mut child = started.0.take().expect("a process that was started");

        let feed = Feed::default();
        let input = child.stdin.take().zip(input).map(|(pipe, input)| {
            let input = feed.input(input);
            thread::spawn(move || write_input(pipe, input))
        });
        let (to, reports) = mpsc::channel();
        if let Some(pipe) = child.stdout.take() {
            read_pieces(Stream::Stdout, pipe, to.clone(), None);
        }
        if let Some(pipe) = child.stderr.take() {
            read_pieces(Stream::Stderr, pipe, to.clone(), None);
        }
        let group = Group::new(child.id());
        let waited = Arc::clone(&group.waited);
        thread::spawn(move || {
            let status = child.wait();
            waited.store(true, Ordering::Release);
            let _ = to.send(Report::Exited(status));
        });
        let got = collect(&group, &reports, &feed, watch, output);
        // The process is gone. After a stop, `end_group` says when it is.
        if got.stopped.is_none() && got.unfed.is_none() {
            feed.over();
        }
        if let Some(failure) = got.unfed {
            return Err(failure);
        }
        let stopped = got.stopped;
        let (stdout, stderr) = (got.stdout, got.stderr);
        let status = match (got.status, stopped) {
            (Some(status), _) => Some(status),
            // The group got SIGTERM and did not end in time. The thread
            // that the clock keeps ends it, and the call cannot say how.
            (None, Some(_)) => None,
            (None, None) => Some(Err(std::io::Error::other("the waiting thread failed"))),
        };
        // After SIGKILL the input thread is left to end by itself: a process
        // outside the group could keep the pipe open.
        if let Some(h) = input.filter(|_| stopped.is_none()) {
            h.join()
                .unwrap_or_else(|_| Err(std::io::Error::other("the input thread failed")))
                .map_err(|e| {
                    Failure::new(
                        Code::OPERATION_FAILED,
                        Progress::Unknown,
                        say!("the input of {} could not be written: {}", called, e),
                    )
                })?;
        }
        let lost = |e: std::io::Error| {
            Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                say!("the output of {} could not be read: {}", called, e),
            )
        };
        let status = status.transpose().map_err(lost)?;
        let stdout = stdout.map_err(lost)?;
        let stderr = stderr.map_err(lost)?;
        let exit = match status.map(|s| (s.code(), s.signal())) {
            None => Exit::Unknown,
            Some((Some(code), _)) => Exit::Code(code),
            Some((None, Some(signal))) => Exit::Signal(signal),
            Some((None, None)) => {
                return Err(Failure::new(
                    Code::OPERATION_FAILED,
                    Progress::Unknown,
                    say!("{} ended without an exit code or a signal", called),
                ));
            }
        };
        Ok(ExecResult {
            exit,
            stdout,
            stderr,
            stopped,
            alone: false,
            fate: Fate::Ended,
        })
    }

    /// Starts the process of `request`. What is on the way to it can hang:
    /// its working directory, the directories of `PATH`, and its file.
    fn start(request: &ExecRequest, caller: &Caller) -> Result<Started, Failure> {
        let Some(name) = request.cmd.first() else {
            return Err(not_found("the command is empty".into()));
        };
        let called = request.program();
        let workdir = match &request.workdir {
            Some(dir) => PathBuf::from(dir),
            None => std::env::current_dir()
                .map_err(|e| start_failed(say!("the working directory is not usable: {}", e)))?,
        };
        if !workdir.metadata().is_ok_and(|m| m.is_dir()) {
            return Err(start_failed(say!(
                "the working directory {} does not exist or is not a directory",
                public(workdir.display())
            )));
        }
        let path: Option<OsString> = match request.env.iter().rev().find(|(k, _)| k == "PATH") {
            Some((_, v)) => Some(v.into()),
            None => std::env::var_os("PATH"),
        };
        let program = find_program(name, path.as_deref(), &workdir).ok_or_else(|| {
            not_found(if name.contains('/') {
                say!("{} does not exist", called)
            } else {
                say!("{} is not in PATH", called)
            })
        })?;
        let no_format = || {
            start_failed(say!(
                "{} cannot be started: it has no line #! and is no binary of the system. \
                 Name its interpreter, as in [\"sh\", \"script\"]",
                called
            ))
        };
        let mut command = Command::new(&program);
        own_environment(&mut command, request.without);
        command
            .args(&request.cmd[1..])
            .envs(request.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        own_session(&mut command);
        own_signals(&mut command);
        without_shell(&mut command, name)
            .map_err(|e| start_failed(say!("{} cannot be started: {}", called, e)))?;
        caller.check()?;
        let child = command.spawn().map_err(|e| match e.kind() {
            // The program is there, so what is missing is the interpreter
            // that its first line names.
            std::io::ErrorKind::NotFound if program.exists() => start_failed(say!(
                "{} cannot be started: its interpreter does not exist",
                called
            )),
            _ if e.raw_os_error() == Some(libc::ENOEXEC) => no_format(),
            _ => start_failed(say!("{} cannot be started: {}", called, e)),
        })?;
        Ok(Started(Some(child)))
    }
}

impl Network for Local {
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        connect::connect(host, port, limit, watch)
    }

    fn settings(&self, watch: &Watch<'_>) -> Result<NetSettings, Failure> {
        let what = || "the read of the certificates of the machine".into();
        call_with(&what, watch, &mut |_| {}, |_| {
            Ok(connect::settings(&|name| std::env::var_os(name)))
        })
        .map_err(Failure::before_start)
    }
}

/// Leaves the variables `RUNCIL_SECRET_…` and those of `without` out of the
/// environment that a process inherits (operations.md, section 3.2). A built
/// program removes them from its own environment as well; this keeps them
/// from a process of a host that embeds a program.
pub(crate) fn own_environment(command: &mut Command, without: &[&str]) {
    for (key, _) in std::env::vars_os() {
        if key
            .as_encoded_bytes()
            .starts_with(crate::cli::secrets::ENV_PREFIX.as_bytes())
        {
            command.env_remove(key);
        }
    }
    for key in without {
        command.env_remove(key);
    }
}

/// Gives the process of `command` an empty signal mask, and the default
/// action of the signals that a person ends a program with. The signal thread
/// of a program blocks the signals that cancel a run, and a child inherits
/// the mask, so without this SIGTERM would not end it. A shell without job
/// control starts a program behind `&` with SIGINT and SIGQUIT ignored, and a
/// child inherits that too. SIGHUP stays as it is, for nohup.
pub(crate) fn own_signals(command: &mut Command) {
    // SAFETY: the function runs in the child between fork and exec, and
    // calls only signal(2), sigemptyset(3) and sigprocmask(2), which are
    // async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
                if libc::signal(signal, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut empty);
            if libc::sigprocmask(libc::SIG_SETMASK, &raw const empty, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Gives the process of `command` a session of its own, and with it a
/// process group. In the session of the program it could open `/dev/tty`,
/// and the first read there would stop it for ever, because its group is not
/// the one in the foreground (rnclang/runtime#337). Now it has no terminal,
/// as on a machine behind SSH, and a program that wants to ask fails.
fn own_session(command: &mut Command) {
    // SAFETY: the function runs in the child between fork and exec, and
    // calls only setsid(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Lets the child of `command` start its program itself, with the first
/// argument `name`, as the last thing before the exec of [`Command`]. That
/// one is execvp(3), and those of glibc and of macOS give a file that the
/// system refuses to `sh`, which runs its lines (rnclang/runtime#307).
fn without_shell(command: &mut Command, name: &str) -> std::io::Result<()> {
    let image = Image::new(command, name)?;
    // SAFETY: the function runs in the child between fork and exec, and
    // calls only execve(2), which is async-signal-safe.
    unsafe {
        command.pre_exec(move || Err(image.start()));
    }
    Ok(())
}

/// What execve(2) gets. It is made before the fork, because the child must
/// not allocate memory.
struct Image {
    program: CString,
    /// What the pointers of `args` and `env` point to.
    _strings: Vec<CString>,
    args: Vec<*const libc::c_char>,
    env: Vec<*const libc::c_char>,
}

// SAFETY: the pointers point into the heap memory of `_strings`, which stays
// where it is when the value moves, and which nobody changes.
unsafe impl Send for Image {}
// SAFETY: as above, and a shared reference only reads.
unsafe impl Sync for Image {}

impl Image {
    fn new(command: &Command, name: &str) -> std::io::Result<Image> {
        let mut vars: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        for (key, value) in command.get_envs() {
            match value {
                Some(value) => vars.insert(key.into(), value.into()),
                None => vars.remove(key),
            };
        }
        let mut strings = vec![CString::new(name)?];
        for arg in command.get_args() {
            strings.push(CString::new(arg.as_bytes())?);
        }
        let args = strings.len();
        for (key, value) in vars {
            strings.push(CString::new(
                [key.as_bytes(), b"=", value.as_bytes()].concat(),
            )?);
        }
        let list = |strings: &[CString]| {
            let end = std::iter::once(std::ptr::null());
            strings.iter().map(|s| s.as_ptr()).chain(end).collect()
        };
        Ok(Image {
            program: CString::new(command.get_program().as_bytes())?,
            args: list(&strings[..args]),
            env: list(&strings[args..]),
            _strings: strings,
        })
    }

    /// Replaces the process by the program. Returns only when the system
    /// refuses that.
    fn start(&self) -> std::io::Error {
        // SAFETY: the path is a C string, and both lists hold pointers to C
        // strings that live as long as `self`, with a null pointer at the
        // end.
        unsafe { libc::execve(self.program.as_ptr(), self.args.as_ptr(), self.env.as_ptr()) };
        std::io::Error::last_os_error()
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::time::Instant;

    use super::*;
    use crate::host::FileKind;

    /// The start of a process can return after its call was given up. Nobody
    /// takes the process then.
    #[test]
    fn a_process_that_nobody_takes_is_ended() {
        let child = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        drop(Started(Some(child)));
        let start = Instant::now();
        // SAFETY: the signal 0 only asks whether the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "{pid} goes on");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stat_describes_the_entry_and_preserves_the_path() {
        let clock = crate::clock::SystemClock::new();
        let watch = Watch {
            clock: &clock,
            deadline: None,
        };
        let stat = |path| Local.stat(path, &watch);
        let path = "./Cargo.toml";
        let info = stat(path).unwrap().unwrap();
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(info.path, path);
        assert_eq!(info.name, "Cargo.toml");
        assert_eq!(info.kind, FileKind::File);
        assert_eq!(info.size, meta.len());
        assert_eq!(info.mode, meta.mode() & 0o7777);
        assert_eq!(info.modified, meta.mtime());
        assert_eq!(stat("Cargo.toml/child").unwrap(), None);
        let dir = stat("src/").unwrap().unwrap();
        assert_eq!(dir.name, "src");
        assert_eq!(dir.path, "src/");
        assert_eq!(dir.kind, FileKind::Directory);
        assert_eq!(dir.size, 0);
        assert_eq!(stat("/").unwrap().unwrap().kind, FileKind::Directory);
    }

    /// A leader that ended stays in its group until someone waits for it.
    /// `kill` gives `EPERM` for such a group on macOS, and success on Linux.
    #[test]
    fn a_group_is_gone_when_its_leader_was_waited_for() {
        let mut child = Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let group = Group::new(child.id());
        assert!(!group.gone(), "the leader runs");

        group.signal(libc::SIGKILL).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
        // SAFETY: waitid(2) writes to `info`, which lives for the call. With
        // WNOWAIT the child stays as it is: ended and not waited for.
        let ended = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(ended, 0, "{}", std::io::Error::last_os_error());
        assert!(!group.gone(), "the leader ended and was not waited for");

        child.wait().unwrap();
        group.waited.store(true, Ordering::Release);
        assert!(group.gone(), "the leader was waited for");
    }

    /// Runs `script`, ends its group when it has printed a line, and gives its
    /// status. The program that waits for the end of the group goes on then.
    fn ended(script: &str, grace: Duration) -> ExitStatus {
        let mut child = Command::new("sh")
            .args(["-c", script])
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = [0];
        let stdout = child.stdout.as_mut().unwrap();
        stdout.read_exact(&mut line).unwrap();
        let clock = crate::clock::SystemClock::new();
        let group = Group::new(child.id());
        end_group(&group, &clock, &Feed::default(), grace);
        let status = child.wait().unwrap();
        group.waited.store(true, Ordering::Release);
        let (done, wait) = mpsc::channel();
        thread::spawn(move || {
            clock.finish();
            done.send(())
        });
        wait.recv_timeout(Duration::from_secs(60))
            .expect("the program waits for a group that is gone");
        status
    }

    /// The limit gives a process time to clean up, and it holds nobody up who
    /// does not need it. The limits here are far from every time that a slow
    /// machine takes.
    #[test]
    fn a_group_gets_sigkill_only_after_the_limit() {
        let hour = Duration::from_secs(3600);
        // A shell runs its trap when the command in front of it ends.
        let cleans_up = "trap 'sleep 0.3; exit 7' TERM; echo; while :; do sleep 0.1; done";
        assert_eq!(ended(cleans_up, hour).code(), Some(7));
        // `sleep` ignores the signal as well.
        let ignores = "trap '' TERM; echo; sleep 60";
        let status = ended(ignores, Duration::ZERO);
        assert_eq!(status.signal(), Some(libc::SIGKILL));
    }

    #[test]
    fn the_search_skips_relative_and_empty_entries() {
        let path = OsString::from(":relative/bin:/bin:/usr/bin");
        let found = find_program("sh", Some(&path), Path::new("/")).unwrap();
        assert!(found.is_absolute(), "{}", found.display());
        assert!(find_program("sh", Some(OsStr::new("::bin")), Path::new("/")).is_none());
        assert!(find_program("sh", None, Path::new("/")).is_none());
    }

    #[test]
    fn a_path_is_relative_to_the_working_directory() {
        let found = find_program("./sh", None, Path::new("/bin")).unwrap();
        assert_eq!(found, Path::new("/bin/./sh"));
        assert!(find_program("./no-such-program", None, Path::new("/bin")).is_none());
    }
}

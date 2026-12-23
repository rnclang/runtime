//! A transport of `posix` that starts processes on the machine of the
//! program: the channel of `sudo` over `local`, and of the tests of the
//! scripts (design/runtime.md, sections 4.3 and 4.5).
//!
//! A command is started without a shell and without a terminal, with its
//! standard input and both outputs as pipes. Two threads read the outputs,
//! a third copies the input and closes the pipe, and a fourth waits for the
//! process. By default the process leads a new process group, as a server
//! of SSH starts a command; a transport can also leave it in the group of
//! the program, as `sudo` does.

use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use super::{PIECE, Report, read_pieces, suppress_sigpipe};
use crate::diag::Code;
use crate::host::posix::{Channel, Event, Input, Stop, Transport};
use crate::host::{Exit, Failure, Progress, Stream};

/// Starts commands as processes of the machine of the program.
#[derive(Clone, Debug)]
pub struct Spawn {
    leader: bool,
    env: Vec<(String, String)>,
}

impl Default for Spawn {
    fn default() -> Spawn {
        Spawn::new()
    }
}

impl Spawn {
    /// A transport whose processes lead new process groups, with the
    /// environment of the program.
    pub fn new() -> Spawn {
        Spawn {
            leader: true,
            env: Vec::new(),
        }
    }

    /// The same transport; its processes lead new groups if `leader` is
    /// true, and stay in the group of the program otherwise.
    #[must_use]
    pub fn leader(mut self, leader: bool) -> Spawn {
        self.leader = leader;
        self
    }

    /// The same transport; its processes get the variable `name` with
    /// `value` in their environment.
    #[must_use]
    pub fn env(mut self, name: &str, value: &str) -> Spawn {
        self.env.push((name.to_owned(), value.to_owned()));
        self
    }
}

fn copy_input(mut pipe: ChildStdin, mut input: Input) -> io::Result<()> {
    suppress_sigpipe(&pipe)?;
    let mut buf = vec![0; PIECE];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        match pipe.write_all(&buf[..n]) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            result => result?,
        }
    }
}

impl Transport for Spawn {
    /// The start of a process waits for nothing, so `stop` is not asked.
    fn start(
        &self,
        command: &[String],
        input: Input,
        _stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let Some(program) = command.first() else {
            return Err(Failure::new(
                Code::START_FAILED,
                Progress::NotStarted,
                "the command is empty",
            ));
        };
        let mut cmd = Command::new(program);
        super::without_secrets(&mut cmd);
        cmd.args(&command[1..])
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.leader {
            cmd.process_group(0);
        }
        super::empty_signal_mask(&mut cmd);
        // A machine without the program of the transport, such as `sh` or
        // `sudo`, lacks a tool that it must have (sessions.md, section 5.3).
        let mut child = cmd.spawn().map_err(|e| {
            Failure::new(
                Code::START_FAILED,
                Progress::NotStarted,
                format!("{program} cannot be started: {e}"),
            )
        })?;
        let (to, reports) = mpsc::channel();
        if let Some(pipe) = child.stdin.take() {
            thread::spawn(move || copy_input(pipe, input));
        }
        if let Some(pipe) = child.stdout.take() {
            read_pieces(Stream::Stdout, pipe, to.clone());
        }
        if let Some(pipe) = child.stderr.take() {
            read_pieces(Stream::Stderr, pipe, to.clone());
        }
        let pid = libc::pid_t::try_from(child.id()).unwrap_or(libc::pid_t::MAX);
        thread::spawn(move || {
            let _ = to.send(Report::Exited(child.wait()));
        });
        Ok(Box::new(Process {
            pid,
            reports,
            ended: [false, false],
            exit: None,
            done: false,
        }))
    }
}

/// A process that a [`Spawn`] started.
struct Process {
    pid: libc::pid_t,
    reports: Receiver<Report>,
    /// Which outputs reached their ends.
    ended: [bool; 2],
    /// How the process ended, once the waiting thread knows.
    exit: Option<Result<Exit, String>>,
    /// Whether the last event was given, or the process was detached.
    done: bool,
}

impl Channel for Process {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        let until = wait.map(|w| std::time::Instant::now() + w);
        loop {
            if self.done {
                return None;
            }
            if self.ended == [true, true]
                && let Some(exit) = self.exit.take()
            {
                self.done = true;
                return Some(match exit {
                    Ok(exit) => Event::Exit(exit),
                    Err(message) => Event::Lost(message),
                });
            }
            let report = match until {
                None => self
                    .reports
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
                Some(until) => self
                    .reports
                    .recv_timeout(until.saturating_duration_since(std::time::Instant::now())),
            };
            match report {
                Ok(Report::Piece(stream, bytes)) => return Some(Event::Output(stream, bytes)),
                Ok(Report::End(stream, _)) => {
                    self.ended[usize::from(stream == Stream::Stderr)] = true;
                }
                Ok(Report::Exited(status)) => {
                    use std::os::unix::process::ExitStatusExt;
                    self.exit = Some(match status {
                        Ok(s) => match (s.code(), s.signal()) {
                            (Some(code), _) => Ok(Exit::Code(code)),
                            (None, Some(signal)) => Ok(Exit::Signal(signal)),
                            (None, None) => Err("the process ended without a status".to_owned()),
                        },
                        Err(e) => Err(format!("the process cannot be waited for: {e}")),
                    });
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Some(Event::Lost(
                        "the threads of the process ended without its status".to_owned(),
                    ));
                }
            }
        }
    }

    fn detach(mut self: Box<Self>) {
        self.done = true;
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        while let Ok(report) = self.reports.try_recv() {
            if matches!(report, Report::Exited(_)) {
                return;
            }
        }
        if self.exit.is_none() {
            // SAFETY: kill(2) takes plain integers and touches no memory of
            // this process. The waiting thread has not reported the end of
            // the process, so the id still names it, but for the moment
            // between its wait and its report.
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
    }
}

//! The machine `sudo`: the machine of another session, used as another user
//! (design/runtime.md, section 4.5; sessions.md, section 4.3).
//!
//! [`Sudo`] is a [`Transport`] that wraps the transport of the machine below:
//! it starts `sudo` there, and `sudo` starts the command of the call. The
//! machine itself is [`Posix`](super::posix::Posix) over that transport. `sudo` over `ssh` and
//! `sudo` over `local` are the same code; so is `sudo` over `sudo`.
//!
//! Without a password the command is `sudo -n`, which never asks. With one
//! it is `sudo -S` with an empty prompt, and the password is the first line
//! of the input. Both have `-k`: `sudo` ignores the credentials that it
//! cached, so a wrong password and a missing one fail on every call, not
//! only when the cache has expired. The rest of the input waits until the shell of the call
//! has reported on its standard output, with the mark of the call: `sudo`
//! then accepted the password or did not need it. Text that a login prints
//! before that is no report. Only the next line, the mark of the call, goes
//! ahead, because the shell reads it before it reports. So a `sudo` that refuses
//! the password and asks again reads the mark and then the end of the
//! input, and never a line of the script, whose values can be secret. The
//! wait has the limit `connectTimeout`.
//!
//! [`Sudo::test`] tests `sudo` once when the session opens, with the
//! password line as the whole input, so a refused password fails at once.

use std::io::{self, Read};
use std::sync::atomic::{Ordering, compiler_fence};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::posix::{COMMAND, Channel, Event, Input, POLL, Stop, Transport, find};
use super::{Connection, Exit, Failure, Progress, Stream};
use crate::Code;
use crate::clock::Watch;
use crate::message::{Message, public};
use crate::say;

/// A transport that runs each command through `sudo` on the machine of
/// another transport.
pub struct Sudo {
    via: Arc<dyn Transport>,
    user: String,
    password: Option<Wiped>,
    limit: Duration,
}

impl Sudo {
    /// `sudo` on the machine of `via`, as the user `user`. `password` is
    /// what `sudo` asks for, if it asks. `limit` is `connectTimeout`: the
    /// limit of the test when the session opens, and of the wait of a call
    /// until `sudo` has accepted the password.
    ///
    /// A password that holds a line break, or that starts with the text
    /// `rclmark-` of the marks of calls, cannot be sent as the first line of
    /// the input; it fails with `RCL5305` before anything starts.
    pub fn new(
        via: Arc<dyn Transport>,
        user: &str,
        password: Option<&[u8]>,
        limit: Duration,
    ) -> Result<Sudo, Failure> {
        if let Some(password) = password
            && (password.contains(&b'\n')
                || password.contains(&b'\r')
                || password.starts_with(b"rclmark-"))
        {
            return Err(Failure::new(
                Code::ELEVATION_FAILED,
                Progress::NotStarted,
                say!(
                    "the password for sudo as the user {} cannot be sent: it holds a line break or starts with rclmark-",
                    public(user)
                ),
            ));
        }
        Ok(Sudo {
            via,
            user: user.to_owned(),
            password: password.map(|p| Wiped(p.to_vec())),
            limit,
        })
    }

    /// The command line that runs `command` through `sudo`.
    fn command(&self, command: &[String]) -> Vec<String> {
        // -k: sudo ignores the credentials that it cached for the user, so
        // whether a call needs the password does not depend on an earlier
        // sudo on the machine, and the cache stays as it was.
        let mut line: Vec<String> = match self.password {
            None => vec!["sudo".into(), "-k".into(), "-n".into()],
            Some(_) => vec![
                "sudo".into(),
                "-k".into(),
                "-S".into(),
                "-p".into(),
                String::new(),
            ],
        };
        line.extend(["-u".into(), self.user.clone(), "--".into()]);
        line.extend(command.iter().cloned());
        line
    }
}

/// The most of the standard error of the test that the message keeps.
const SAID: usize = 4096;

impl Sudo {
    /// Tests `sudo` once, when the session opens (sessions.md, section 6.3).
    ///
    /// The test starts the shell of a call through `sudo`, with the password
    /// line as the whole input. If `sudo` accepts, the shell reads the end
    /// of the input where it waits for its mark, and ends with the exit code
    /// 125 of its bootstrap. If `sudo` refuses the password, it reads the
    /// end of the input when it asks again, and fails at once. Anything but
    /// the exit code 125 within `connectTimeout` fails with `RCL5305`. If
    /// the machine below did not start the command by then, or its
    /// connection was lost, `sudo` said nothing: that is `RCL5304`.
    pub fn test(&self, watch: &Watch<'_>) -> Result<(), Failure> {
        let command: Vec<String> = COMMAND.iter().map(|s| (*s).to_owned()).collect();
        let input: Input = match &self.password {
            None => Box::new(io::empty()),
            Some(password) => {
                let mut line = Wiped(Vec::with_capacity(password.0.len() + 1));
                line.0.extend_from_slice(&password.0);
                line.0.push(b'\n');
                Box::new(Once { line, sent: 0 })
            }
        };
        let until = Instant::now() + self.limit;
        let late = || (Instant::now() >= until).then_some(Code::TIMEOUT);
        let stop = || watch.stop().or_else(late);
        let mut channel = self
            .via
            .start(&self.command(&command), input, &stop)
            .map_err(|f| match f.code {
                Code::CONNECTION_LOST => f,
                Code::TIMEOUT if watch.stop().is_none() => self.unreached(),
                Code::CANCELED | Code::TIMEOUT => self.unanswered(f.code),
                _ => self.failed(f.message),
            })?;
        let mut said = Vec::new();
        loop {
            if let Some(code) = stop() {
                return Err(self.unanswered(code));
            }
            match channel.next(Some(POLL)) {
                Some(Event::Output(Stream::Stderr, bytes)) => {
                    let room = SAID.saturating_sub(said.len());
                    said.extend_from_slice(&bytes[..bytes.len().min(room)]);
                }
                Some(Event::Output(Stream::Stdout, _)) | None => {}
                Some(Event::Exit(Exit::Code(125))) => return Ok(()),
                Some(Event::Exit(exit)) => {
                    return Err(self.refused(Some(exit), &String::from_utf8_lossy(&said)));
                }
                Some(Event::Lost(message)) => {
                    return Err(Failure::new(
                        Code::CONNECTION_LOST,
                        Progress::NotStarted,
                        say!(
                            "the connection was lost while sudo as the user {} was tested: {}",
                            public(&self.user),
                            message
                        ),
                    ));
                }
            }
        }
    }

    /// The failure of a test whose command the machine below did not start
    /// within the limit.
    fn unreached(&self) -> Failure {
        Failure::new(
            Code::CONNECTION_LOST,
            Progress::NotStarted,
            say!(
                "the connection is lost: the machine did not start sudo as the user {} within {}s",
                public(&self.user),
                public(self.limit.as_secs_f64())
            ),
        )
    }

    /// The failure of a test that was ended with `code` before `sudo`
    /// answered.
    fn unanswered(&self, code: Code) -> Failure {
        if code == Code::CANCELED {
            return Failure::new(
                Code::CANCELED,
                Progress::NotStarted,
                say!(
                    "the run was canceled while sudo as the user {} was tested",
                    public(&self.user)
                ),
            );
        }
        self.failed(say!(
            "it did not answer within {}s",
            public(self.limit.as_secs_f64())
        ))
    }

    fn failed(&self, why: Message) -> Failure {
        Failure::new(
            Code::ELEVATION_FAILED,
            Progress::NotStarted,
            say!(
                "sudo as the user {} failed its test: {}",
                public(&self.user),
                why
            ),
        )
    }
}

/// A password line, then the end of the input.
struct Once {
    line: Wiped,
    sent: usize,
}

impl Read for Once {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = &self.line.0[self.sent..];
        let n = left.len().min(buf.len());
        buf[..n].copy_from_slice(&left[..n]);
        self.sent += n;
        Ok(n)
    }
}

impl Transport for Sudo {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let line = self.command(command);
        let Some(password) = &self.password else {
            return self.via.start(&line, input, stop);
        };
        let gate = Arc::new(Gate::default());
        let mut first = Wiped(Vec::with_capacity(password.0.len() + 1));
        first.0.extend_from_slice(&password.0);
        first.0.push(b'\n');
        let reader = Gated {
            first,
            sent: 0,
            inner: input,
            phase: Phase::First,
            line: Vec::with_capacity(MARK.len()),
            gate: Arc::clone(&gate),
            until: Instant::now() + self.limit,
        };
        let channel = self.via.start(&line, Box::new(reader), stop)?;
        Ok(Box::new(Watched {
            inner: Some(channel),
            gate,
            tail: Some(Vec::new()),
        }))
    }

    /// A connection belongs to the machine and not to its user, so it is
    /// that of the transport below.
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        self.via.connect(host, port, limit, watch)
    }

    fn refused(&self, exit: Option<Exit>, said: &str) -> Failure {
        let how = match exit {
            Some(Exit::Code(n)) => say!(", exit code {}", n),
            Some(Exit::Signal(n)) => say!(", signal {}", n),
            Some(Exit::Unknown) | None => Message::default(),
        };
        let said = said.trim();
        let said = if said.is_empty() {
            Message::default()
        } else {
            say!(": {}", said)
        };
        Failure::new(
            Code::ELEVATION_FAILED,
            Progress::NotStarted,
            say!(
                "sudo refused to run the shell as the user {}{}{}",
                public(&self.user),
                how,
                said
            ),
        )
    }
}

/// Bytes that are overwritten with zeros when they are dropped
/// (design/runtime.md, section 8).
struct Wiped(Vec<u8>);

impl Drop for Wiped {
    fn drop(&mut self) {
        for b in &mut self.0 {
            // SAFETY: `b` is a valid, aligned reference to a byte of the
            // vector, which this value owns.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// Whether the input after the mark can go to `sudo`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum State {
    /// The shell has not reported yet.
    #[default]
    Waiting,
    /// The shell reported: `sudo` runs it.
    Open,
    /// The command ended, or its channel was dropped, before the report.
    Closed,
}

/// The start of the line with the mark of a call.
const MARK: &[u8] = b"rclmark-";

#[derive(Default)]
struct Gate {
    state: Mutex<State>,
    changed: Condvar,
    /// The mark of the call, once it went to `sudo`.
    mark: Mutex<Option<Vec<u8>>>,
}

impl Gate {
    fn set(&self, to: State) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == State::Waiting {
            *state = to;
            self.changed.notify_all();
        }
    }

    /// Waits until the gate opens. False if it closed, or `until` passed.
    fn wait(&self, until: Instant) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            match *state {
                State::Open => return true,
                State::Closed => return false,
                State::Waiting => {}
            }
            let now = Instant::now();
            if now >= until {
                *state = State::Closed;
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, until - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The password line.
    First,
    /// The input of the call up to the end of its mark line. A `sudo` below
    /// this one adds its password line before the mark.
    Mark,
    /// The wait for the gate.
    Wait,
    /// The rest, once the gate opened.
    Rest,
    /// The end of the input.
    End,
}

/// The input of a command through `sudo` with a password.
struct Gated {
    first: Wiped,
    sent: usize,
    inner: Input,
    phase: Phase,
    /// The current line of the input while it can be that of the mark:
    /// nothing after [`MARK`] of a line that starts otherwise, which can be
    /// a password.
    line: Vec<u8>,
    gate: Arc<Gate>,
    until: Instant,
}

impl Read for Gated {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self.phase {
                Phase::First => {
                    let left = &self.first.0[self.sent..];
                    let n = left.len().min(buf.len());
                    buf[..n].copy_from_slice(&left[..n]);
                    self.sent += n;
                    if self.sent == self.first.0.len() {
                        self.phase = Phase::Mark;
                        self.first.0.fill(0);
                    }
                    return Ok(n);
                }
                Phase::Mark => {
                    // One byte at a time, to stop at the end of the line
                    // that starts with the mark. A line before it is the
                    // password of a sudo below this one.
                    let mut n = 0;
                    let mut byte = [0u8];
                    while n < buf.len() {
                        if self.inner.read(&mut byte)? == 0 {
                            self.phase = Phase::End;
                            break;
                        }
                        buf[n] = byte[0];
                        n += 1;
                        if byte[0] == b'\n' {
                            if self.line.starts_with(MARK) {
                                *self
                                    .gate
                                    .mark
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) =
                                    Some(std::mem::take(&mut self.line));
                                self.phase = Phase::Wait;
                                break;
                            }
                            self.line.fill(0);
                            self.line.clear();
                        } else if self.line.len() < MARK.len() || self.line.starts_with(MARK) {
                            self.line.push(byte[0]);
                        }
                    }
                    if n > 0 {
                        return Ok(n);
                    }
                }
                Phase::Wait => {
                    self.phase = if self.gate.wait(self.until) {
                        Phase::Rest
                    } else {
                        Phase::End
                    };
                }
                Phase::Rest => return self.inner.read(buf),
                Phase::End => return Ok(0),
            }
        }
    }
}

/// The channel of a command through `sudo` with a password: opens the gate
/// of its input when the shell reports with the mark of the call.
struct Watched {
    inner: Option<Box<dyn Channel>>,
    gate: Arc<Gate>,
    /// The end of the standard output so far, in which the mark can have
    /// started, until the shell reported.
    tail: Option<Vec<u8>>,
}

impl Watched {
    /// Looks for the report in the next bytes of the standard output.
    fn look(&mut self, bytes: &[u8]) {
        let mark = self
            .gate
            .mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (Some(tail), Some(mark)) = (&mut self.tail, &*mark) else {
            return;
        };
        tail.extend_from_slice(bytes);
        if find(tail, mark).is_some() {
            self.gate.set(State::Open);
            self.tail = None;
        } else {
            tail.drain(..tail.len().saturating_sub(mark.len()));
        }
    }
}

impl Channel for Watched {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        let event = self.inner.as_mut()?.next(wait);
        match &event {
            Some(Event::Output(Stream::Stdout, bytes)) => self.look(bytes),
            Some(Event::Exit(_) | Event::Lost(_)) => self.gate.set(State::Closed),
            _ => {}
        }
        event
    }

    fn detach(mut self: Box<Self>) {
        if let Some(inner) = self.inner.take() {
            inner.detach();
        }
    }

    fn leave(mut self: Box<Self>) {
        if let Some(inner) = self.inner.take() {
            inner.leave();
        }
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.gate.set(State::Closed);
    }
}

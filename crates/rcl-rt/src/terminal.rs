//! The terminal of the program, on which `prompt` and `prompt.secret` ask a
//! person (operations.md, section 5.1).
//!
//! A run gets its terminal as a parameter, as it gets its clock and its
//! machines, so that a test and the scripted host can stand for the person.
//! [`Tty`] is a real terminal: the controlling terminal of the program in a
//! run, and a pseudo terminal in a test. [`NoTerminal`] is a program without
//! one, such as a run from CI.
//!
//! The questions of steps that run at the same time do not mix: a prompt
//! takes the terminal for all of its questions ([`Terminal::take`]), and
//! another prompt waits until it is done ([`Turns`]). The wait for a person,
//! and the wait for the terminal, end at the deadline of the step with
//! `RCL5003` and at a cancellation of the run with `RCL5004`.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Failure, Progress};
use crate::say;
use crate::secure::{self, Wiped};

/// How often a wait looks at what can end it.
pub(crate) const SLICE: Duration = Duration::from_millis(50);

/// A terminal that prompts ask on.
pub trait Terminal: Send + Sync {
    /// Takes the terminal for the questions of one prompt. Another prompt
    /// waits until the dialog is dropped. The wait ends at the deadline of
    /// `watch` and at a cancellation of the run.
    fn take<'t>(&'t self, watch: &Watch<'_>) -> Result<Box<dyn Dialog + 't>, Failure>;
}

/// The questions of one prompt, on a terminal that it has alone.
pub trait Dialog {
    /// Writes `question` and reads one line, which it gives without its line
    /// end. With `hidden`, what is typed is not shown. `None` if the program
    /// has no terminal, or the person ended the input without a line.
    fn ask(
        &mut self,
        question: &str,
        hidden: bool,
        watch: &Watch<'_>,
    ) -> Result<Option<Wiped>, Failure>;

    /// Writes a line for the person, such as the note that two answers
    /// differ.
    fn say(&mut self, text: &str) -> Result<(), Failure>;
}

/// The terminal of a program that has none.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoTerminal;

impl Terminal for NoTerminal {
    fn take<'t>(&'t self, _: &Watch<'_>) -> Result<Box<dyn Dialog + 't>, Failure> {
        Ok(Box::new(Nobody))
    }
}

/// The dialog of a program without a terminal.
struct Nobody;

impl Dialog for Nobody {
    fn ask(&mut self, _: &str, _: bool, _: &Watch<'_>) -> Result<Option<Wiped>, Failure> {
        Ok(None)
    }

    fn say(&mut self, _: &str) -> Result<(), Failure> {
        Ok(())
    }
}

/// The order of the prompts: one dialog has the terminal at a time.
#[derive(Debug, Default)]
pub struct Turns {
    busy: Mutex<bool>,
    free: Condvar,
}

impl Turns {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until no other dialog has the terminal, and takes it. The
    /// wait ends at the deadline of `watch` and at a cancellation.
    pub fn take(&self, watch: &Watch<'_>) -> Result<Turn<'_>, Failure> {
        let mut busy = self.lock();
        while *busy {
            stopped(watch)?;
            busy = self
                .free
                .wait_timeout(busy, SLICE)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *busy = true;
        Ok(Turn(self))
    }
}

/// The terminal of one dialog. Dropping it gives the terminal to the next.
#[derive(Debug)]
pub struct Turn<'a>(&'a Turns);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.lock() = false;
        self.0.free.notify_one();
    }
}

/// The failure of a wait that the deadline or the cancellation ended.
fn stopped(watch: &Watch<'_>) -> Result<(), Failure> {
    if watch.clock.canceled() {
        return Err(Failure::new(
            Code::CANCELED,
            Progress::Unknown,
            "the run was canceled while the prompt waited for an answer",
        ));
    }
    if watch.passed() {
        return Err(Failure::new(
            Code::TIMEOUT,
            Progress::Unknown,
            "the deadline passed while the prompt waited for an answer",
        ));
    }
    Ok(())
}

/// A real terminal, opened by its path for each dialog: `/dev/tty` for the
/// controlling terminal of the program, or the device of a pseudo terminal.
#[derive(Debug)]
pub struct Tty {
    path: PathBuf,
    turns: Turns,
}

impl Tty {
    /// The controlling terminal of the program, from which `sudo` and `ssh`
    /// read a password. A program without one has no terminal.
    pub fn controlling() -> Tty {
        Tty::at("/dev/tty")
    }

    /// The terminal at `path`.
    pub fn at(path: impl Into<PathBuf>) -> Tty {
        Tty {
            path: path.into(),
            turns: Turns::default(),
        }
    }

    /// Opens the terminal, or gives `None` if it cannot be opened.
    fn open(&self) -> Option<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(&self.path)
            .ok()
    }
}

impl Terminal for Tty {
    fn take<'t>(&'t self, watch: &Watch<'_>) -> Result<Box<dyn Dialog + 't>, Failure> {
        let turn = self.turns.take(watch)?;
        Ok(Box::new(Open {
            file: self.open(),
            _turn: turn,
        }))
    }
}

/// A dialog on a real terminal.
struct Open<'t> {
    file: Option<File>,
    _turn: Turn<'t>,
}

impl Dialog for Open<'_> {
    fn ask(
        &mut self,
        question: &str,
        hidden: bool,
        watch: &Watch<'_>,
    ) -> Result<Option<Wiped>, Failure> {
        match &self.file {
            Some(file) => ask(file, question, hidden, &|| {
                stopped(watch)?;
                Ok(watch.remaining().map_or(SLICE, |left| {
                    SLICE.min(Duration::from_nanos(left.try_into().unwrap_or(0)))
                }))
            }),
            None => Ok(None),
        }
    }

    fn say(&mut self, text: &str) -> Result<(), Failure> {
        match &mut self.file {
            Some(file) => writeln!(file, "{text}").map_err(|e| broken(&e)),
            None => Ok(()),
        }
    }
}

/// A terminal that cannot be written or read.
fn broken(e: &io::Error) -> Failure {
    Failure::new(
        Code::OPERATION_FAILED,
        Progress::Unknown,
        say!("the terminal cannot be used: {}", e),
    )
}

/// Writes `question` and `": "` on the terminal `tty` and reads one line.
/// With `hidden`, the echo is off while the line is read: it is turned off
/// before the question is written and turned on again after the line, also
/// after a failure. `None` if the input ends without a line.
///
/// `more` is asked again and again while the read waits. It gives the time
/// until it wants to be asked again, or the failure that ends the wait.
pub(crate) fn ask(
    tty: &File,
    question: &str,
    hidden: bool,
    more: &dyn Fn() -> Result<Duration, Failure>,
) -> Result<Option<Wiped>, Failure> {
    let fd = tty.as_raw_fd();
    let mut saved = None;
    if hidden {
        // SAFETY: a termios is plain data, for which all zeros is a value.
        let mut old: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: tcgetattr(3) fills the structure, which lives for the
        // call.
        if unsafe { libc::tcgetattr(fd, &raw mut old) } != 0 {
            return Err(broken(&io::Error::last_os_error()));
        }
        let mut quiet = old;
        quiet.c_lflag &= !libc::ECHO;
        quiet.c_lflag |= libc::ECHONL;
        // SAFETY: tcsetattr(3) reads the structure, which lives for the
        // call.
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw const quiet) } != 0 {
            return Err(broken(&io::Error::last_os_error()));
        }
        saved = Some(old);
    }
    let mut out = tty;
    let line = write!(out, "{question}: ")
        .and_then(|()| out.flush())
        .map_err(|e| broken(&e))
        .and_then(|()| read_line(tty, more));
    if let Some(old) = saved {
        // SAFETY: as above. Input that was typed after the line stays for
        // the next question.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const old) };
    }
    if line.is_err() {
        // The person sees the end of the question that was not answered.
        let _ = writeln!(out);
    }
    line
}

/// Reads one line, byte by byte so that nothing after it is taken, and
/// gives it without its line end: a line feed, or a carriage return and a
/// line feed. `None` if the input ends before the first byte.
fn read_line(
    tty: &File,
    more: &dyn Fn() -> Result<Duration, Failure>,
) -> Result<Option<Wiped>, Failure> {
    let mut line = Wiped::default();
    let mut byte = [0u8];
    let mut input = tty;
    loop {
        if !readable(tty, more()?)? {
            continue;
        }
        match input.read(&mut byte) {
            Ok(0) if line.0.is_empty() => return Ok(None),
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => line.0.push(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.raw_os_error() == Some(libc::EIO) && line.0.is_empty() => {
                // The terminal hung up.
                return Ok(None);
            }
            Err(e) => return Err(broken(&e)),
        }
    }
    if line.0.last() == Some(&b'\r') {
        line.0.pop();
    }
    secure::wipe(&mut byte);
    Ok(Some(line))
}

/// Waits up to `time` for input on the terminal. True if a read would not
/// wait.
fn readable(tty: &File, time: Duration) -> Result<bool, Failure> {
    let millis = i32::try_from(time.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
    match wait(tty.as_raw_fd(), millis) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        ready => ready.map_err(|e| broken(&e)),
    }
}

/// Waits up to `millis` milliseconds for input on `fd`. False if the time
/// passed.
#[cfg(not(target_os = "macos"))]
fn wait(fd: RawFd, millis: i32) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll(2) reads and writes one structure, which lives for the
    // call.
    let ready = unsafe { libc::poll(&raw mut poll, 1, millis) };
    result(ready)
}

/// As above, with select(2): the poll(2) of macOS does not know `/dev/tty`
/// and gives `POLLNVAL` at once.
#[cfg(target_os = "macos")]
fn wait(fd: RawFd, millis: i32) -> io::Result<bool> {
    if usize::try_from(fd).is_ok_and(|fd| fd >= libc::FD_SETSIZE) {
        // The set has no place for the descriptor.
        return Err(io::Error::from_raw_os_error(libc::EMFILE));
    }
    let mut time = libc::timeval {
        tv_sec: (millis / 1000).into(),
        tv_usec: millis % 1000 * 1000,
    };
    // SAFETY: a zeroed fd_set is a valid value for FD_ZERO to fill, and the
    // descriptor is below FD_SETSIZE. select(2) reads and writes the set and
    // the time, which live for the call.
    let ready = unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&raw mut set);
        libc::FD_SET(fd, &raw mut set);
        libc::select(
            fd + 1,
            &raw mut set,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut time,
        )
    };
    result(ready)
}

/// The result of `wait` from that of its system call.
fn result(got: libc::c_int) -> io::Result<bool> {
    if got == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(got > 0)
}

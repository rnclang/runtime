//! Where a program gets the values of its secrets (secrets.md, section 8).
//!
//! For every secret of the entry scenario the first source that applies
//! gives the value:
//!
//! 1. `--secret-env name=VARIABLE`, `--secret-file name=path` or
//!    `--secret-fd name=N`.
//! 2. The environment variable `RUNCIL_SECRET_` followed by the name.
//! 3. A prompt on the terminal, without echo.
//!
//! A built program has no project, so the manifest of secrets.md is not a
//! source here: `runcil run` turns its entries into options. All secrets
//! are obtained before the first step, in the order of their declarations,
//! and all that cannot be obtained are reported together.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;

use super::{ArgError, Parameter, base};
use crate::secure::{self, Wiped};
use crate::value::{Type, Value};

/// The prefix of the environment variables that give secrets. A process of
/// the scenario does not get them (operations.md, section 3.2).
pub const ENV_PREFIX: &str = "RUNCIL_SECRET_";

/// A source that an option of the command line gives a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// `--secret-env`: the environment variable of this name.
    Env(String),
    /// `--secret-file`: the file at this path, relative to the working
    /// directory.
    File(String),
    /// `--secret-fd`: the open file descriptor of this number, read to its
    /// end.
    Fd(i32),
}

impl Source {
    /// The source of an option, from its name without `--` and the text
    /// after `name=`.
    pub(super) fn of(option: &str, text: &str) -> Result<Source, String> {
        match option {
            "secret-env" if text.is_empty() => Err("the variable has no name".to_owned()),
            "secret-env" => Ok(Source::Env(text.to_owned())),
            "secret-file" if text.is_empty() => Err("the path is empty".to_owned()),
            "secret-file" => Ok(Source::File(text.to_owned())),
            _ => match text.parse::<i32>() {
                Ok(fd) if fd >= 0 => Ok(Source::Fd(fd)),
                _ => Err(format!("{text:?} is not the number of a file descriptor")),
            },
        }
    }
}

/// What a program reads secrets from. [`System`] is the real one; tests
/// give their own.
pub trait Outside {
    /// The value of an environment variable.
    fn var(&self, name: &str) -> Option<OsString>;
    /// The content of a file.
    fn file(&self, path: &str) -> io::Result<Wiped>;
    /// The bytes of an open file descriptor, read to its end.
    fn fd(&self, fd: i32) -> io::Result<Wiped>;
    /// Asks on the terminal without echo and gives the line that was
    /// typed, without its end. `None` if the program has no terminal.
    fn prompt(&self, question: &str) -> Option<io::Result<Wiped>>;
}

/// The environment, the files and the terminal of the program.
pub struct System;

impl Outside for System {
    fn var(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name)
    }

    fn file(&self, path: &str) -> io::Result<Wiped> {
        let mut out = Wiped::default();
        std::fs::File::open(path)?.read_to_end(&mut out.0)?;
        Ok(out)
    }

    fn fd(&self, fd: i32) -> io::Result<Wiped> {
        // SAFETY: fcntl(2) with F_GETFD only asks whether the descriptor
        // is open.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is open, and the program has no other
        // owner for it: it was handed over for this secret. The file
        // closes it when it is dropped.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut out = Wiped::default();
        file.read_to_end(&mut out.0)?;
        Ok(out)
    }

    fn prompt(&self, question: &str) -> Option<io::Result<Wiped>> {
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        Some(ask_hidden(&tty, question))
    }
}

/// Writes the question on the terminal, reads a line with the echo turned
/// off, and turns it on again.
pub(crate) fn ask_hidden(tty: &std::fs::File, question: &str) -> io::Result<Wiped> {
    use std::os::fd::AsRawFd;
    let fd = tty.as_raw_fd();
    // SAFETY: a termios is plain data, for which all zeros is a value.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr(3) fills the structure, which lives for the call.
    if unsafe { libc::tcgetattr(fd, &raw mut saved) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut quiet = saved;
    quiet.c_lflag &= !libc::ECHO;
    quiet.c_lflag |= libc::ECHONL;
    let mut out = tty;
    write!(out, "{question}: ")?;
    out.flush()?;
    // SAFETY: tcsetattr(3) reads the structure, which lives for the call.
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw const quiet) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let line = read_line(tty);
    // SAFETY: as above; the saved state is restored also after an error.
    unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &raw const saved) };
    line
}

/// Reads one line, byte by byte so that nothing after it is taken, and
/// gives it without its end.
fn read_line(mut input: &std::fs::File) -> io::Result<Wiped> {
    let mut line = Wiped::default();
    let mut byte = [0u8];
    loop {
        match input.read(&mut byte)? {
            0 if line.0.is_empty() => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the terminal was closed",
                ));
            }
            0 => break,
            _ if byte[0] == b'\n' => break,
            _ => line.0.push(byte[0]),
        }
    }
    if line.0.last() == Some(&b'\r') {
        line.0.pop();
    }
    secure::wipe(&mut byte);
    Ok(line)
}

/// How a value came, for its rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A variable or a prompt: text.
    Text,
    /// A file or a file descriptor: bytes, with one line end removed for a
    /// string.
    Bytes,
}

/// The value of a secret of the type `ty` from what its source gave.
fn value(ty: &Type, kind: Kind, mut raw: Wiped) -> Result<Value, String> {
    if matches!(base(ty), Type::Bytes) {
        return Ok(Value::bytes(std::mem::take(&mut raw.0)));
    }
    if kind == Kind::Bytes && raw.0.last() == Some(&b'\n') {
        raw.0.pop();
        if raw.0.last() == Some(&b'\r') {
            raw.0.pop();
        }
    }
    match std::str::from_utf8(&raw.0) {
        Ok(text) => Ok(Value::str(text)),
        Err(_) => Err("the value is not valid UTF-8".to_owned()),
    }
}

/// Obtains the secrets of `params` in their order. `given` holds the
/// sources of the options by the index of the parameter. Gives the values
/// by that index, or all errors.
///
/// Core dumps are turned off before the first source is read.
pub fn obtain(
    params: &[Parameter],
    given: &[(usize, Source)],
    outside: &dyn Outside,
) -> Result<Vec<(usize, Value)>, Vec<ArgError>> {
    if !params.iter().any(|p| p.secret) {
        return Ok(Vec::new());
    }
    let mut errors = Vec::new();
    if let Err(e) = secure::no_core_dumps() {
        errors.push(ArgError::new(format!(
            "core dumps cannot be turned off: {e}"
        )));
    }
    let mut values = Vec::new();
    for (index, p) in params.iter().enumerate().filter(|(_, p)| p.secret) {
        let name = &p.name;
        let got = match given.iter().find(|(i, _)| *i == index).map(|(_, s)| s) {
            Some(Source::Env(var)) => match outside.var(var) {
                None => Err(format!("the variable {var} is not set")),
                Some(v) => text_of(v).and_then(|raw| value(&p.ty, Kind::Text, raw)),
            },
            Some(Source::File(path)) => outside
                .file(path)
                .map_err(|e| format!("the file {path} cannot be read: {e}"))
                .and_then(|raw| value(&p.ty, Kind::Bytes, raw)),
            Some(Source::Fd(fd)) => outside
                .fd(*fd)
                .map_err(|e| format!("the file descriptor {fd} cannot be read: {e}"))
                .and_then(|raw| value(&p.ty, Kind::Bytes, raw)),
            None => {
                let var = format!("{ENV_PREFIX}{name}");
                match outside.var(&var) {
                    Some(v) => text_of(v)
                        .and_then(|raw| value(&p.ty, Kind::Text, raw))
                        .map_err(|e| format!("{var}: {e}")),
                    None => match outside.prompt(&format!("Secret {name}")) {
                        Some(Ok(raw)) => value(&p.ty, Kind::Text, raw),
                        Some(Err(e)) => Err(format!("the prompt failed: {e}")),
                        None => Err(format!(
                            "no source gives it: use --secret-env, --secret-file or \
                             --secret-fd, set {var}, or run the program on a terminal"
                        )),
                    },
                }
            }
        };
        match got {
            Ok(v) => values.push((index, v)),
            Err(e) => errors.push(ArgError::new(format!("the secret {name}: {e}"))),
        }
    }
    if errors.is_empty() {
        Ok(values)
    } else {
        Err(errors)
    }
}

/// The bytes of the text of a variable.
fn text_of(value: OsString) -> Result<Wiped, String> {
    match value.into_string() {
        Ok(text) => Ok(Wiped(text.into_bytes())),
        Err(_) => Err("the value is not valid UTF-8".to_owned()),
    }
}

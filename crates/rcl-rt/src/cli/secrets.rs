//! Where a program gets the values of its secrets (secrets.md, section 8).
//!
//! For every secret of the entry scenario the first source that applies
//! gives the value:
//!
//! 1. `--secret-env name=VARIABLE`, `--secret-file name=path` or
//!    `--secret-fd name=N`; then the entry for the name in the JSON object
//!    that `--secrets-fd N` gives.
//! 2. The environment variable `RUNCIL_SECRET_` followed by the name.
//! 3. A prompt on the terminal, without echo.
//!
//! The scripted host of the conformance protocol replaces all three: its
//! [`Outside::secret`] asks the harness, and nothing else is read.
//!
//! A built program has no project, so the manifest of secrets.md is not a
//! source here: `runcil run` turns its entries into options. All secrets
//! are obtained before the first step, in the order of their declarations,
//! and all that cannot be obtained are reported together.

use std::cell::Cell;
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};

use super::descriptors::{self, Closed};
use super::signals::Held;
use super::{ArgError, Origin, Parameter, base};
use crate::diag::Code;
use crate::host::{Failure, Progress};
use crate::secure::{self, Wiped};
use crate::terminal;
use crate::value::json::{self, Json};
use crate::value::{Type, Value, notation};

/// The prefix of the environment variables that give secrets. A process of
/// the scenario does not get them, and neither does it get a variable that
/// `--secret-env` names (operations.md, section 3.2).
pub const ENV_PREFIX: &str = "RUNCIL_SECRET_";

/// Variables a local command never inherits, even in a run without secrets.
pub(crate) fn private_variable(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(ENV_PREFIX.as_bytes())
        || name == "VAULT_TOKEN"
        || name == "VAULT_SECRET_ID"
}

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
            _ => match descriptor(text) {
                Some(fd) => Ok(Source::Fd(fd)),
                None => Err(format!("{text:?} is not the number of a file descriptor")),
            },
        }
    }
}

/// The number of a file descriptor.
pub(super) fn descriptor(text: &str) -> Option<i32> {
    text.parse().ok().filter(|fd| *fd >= 0)
}

/// The values that `--secrets-fd` gives, by the index of the secret in
/// `params`. No error shows anything of the text but the names in it.
fn several(
    params: &[Parameter],
    fd: i32,
    outside: &dyn Outside,
    errors: &mut Vec<ArgError>,
) -> Vec<(usize, Result<Value, String>)> {
    let mut fail = |what: &str| {
        errors.push(ArgError::new(format!("the option --secrets-fd: {what}")));
    };
    let raw = match outside.fd(fd) {
        Ok(raw) => raw,
        Err(e) => {
            fail(&format!("the file descriptor {fd} cannot be read: {e}"));
            return Vec::new();
        }
    };
    let node = std::str::from_utf8(&raw.0)
        .ok()
        .and_then(|text| json::parse(text).ok());
    let Some(Json::Object(members)) = node else {
        fail("the text is not one complete JSON object");
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, node) in members.iter() {
        // One that is asked for has no option of its own, but the program that
        // starts this one can have asked already.
        let index = params.iter().position(|p| {
            p.secret && (p.named() || matches!(p.origin, Origin::Prompt)) && p.name == **name
        });
        let Some(index) = index else {
            fail(&format!("the scenario has no secret {name:?}"));
            continue;
        };
        let ty = base(&params[index].ty);
        let value = notation::from_json(node, ty).map_err(|_| match ty {
            Type::Bytes => {
                "--secrets-fd gives no {\"$bytes\": \"…\"} with a text in base64".to_owned()
            }
            _ => "--secrets-fd gives no string".to_owned(),
        });
        out.push((index, value));
    }
    out
}

/// What a program reads secrets from. [`System`] is the real one; tests
/// give their own.
pub trait Outside {
    /// Keeps the memory of the program out of core dumps, before the first
    /// source is read. A library leaves the process of its host as it is.
    fn protect(&self) -> io::Result<()> {
        secure::no_core_dumps()
    }
    /// The value of an environment variable.
    fn var(&self, name: &str) -> Option<OsString>;
    /// The content of a file.
    fn file(&self, path: &str) -> io::Result<Wiped>;
    /// The bytes of an open file descriptor, read to its end.
    fn fd(&self, fd: i32) -> io::Result<Wiped>;
    /// Asks on the terminal without echo and gives the line that was
    /// typed, without its end. `None` if the program has no terminal. The
    /// terminal is as before when a signal ends the program at the question.
    fn prompt(&self, question: &str) -> Option<io::Result<Wiped>>;

    /// The value of the secret `name` of the type `ty` from a source that
    /// replaces all others, or `None` to use the sources of secrets.md,
    /// section 8. An error is a text for people.
    fn secret(&self, name: &str, ty: &Type) -> Option<Result<Value, String>> {
        let _ = (name, ty);
        None
    }
}

/// The environment, the files and the terminal of the program, with the
/// standard descriptors that no secret comes from.
///
/// It is for a program with one thread: after a secret from a standard
/// descriptor it opens `/dev/null` under the same number, and another thread
/// could take the number in between. A program obtains its secrets before it
/// starts its first thread.
#[derive(Debug, Default)]
pub struct System(Cell<Closed>);

impl System {
    /// The surroundings of a program that started with `closed` closed.
    pub(super) fn new(closed: Closed) -> System {
        System(Cell::new(closed))
    }
}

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
        if self.0.get().has(fd) {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let mut file = descriptors::take(fd)?;
        let mut out = Wiped::default();
        let read = file.read_to_end(&mut out.0);
        drop(file);
        // The secret can be the standard input. The next file must not get
        // its number.
        self.0.set(self.0.get().and(descriptors::fill()));
        read.map(|_| out)
    }

    fn prompt(&self, question: &str) -> Option<io::Result<Wiped>> {
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        loop {
            let held = Held::new();
            let line = terminal::ask(&tty, question, true, &|| match held.came() {
                false => Ok(terminal::SLICE),
                true => Err(Failure::new(
                    Code::CANCELED,
                    Progress::NotStarted,
                    "a signal ended the question",
                )),
            });
            let again = line.is_err() && held.came();
            // The terminal is as it was before the question. Here a signal
            // ends the program.
            drop(held);
            if again {
                // It only stopped the program, which goes on now.
                continue;
            }
            return Some(match line {
                Ok(Some(line)) => Ok(line),
                Ok(None) => Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the terminal was closed",
                )),
                Err(f) => Err(io::Error::other(f.message)),
            });
        }
    }
}

/// How a value came, for its rules.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// A variable or a prompt: text.
    Text,
    /// A file or a file descriptor: bytes, with one line end removed for a
    /// string.
    Bytes,
}

/// The value of a secret of the type `ty` from what its source gave.
pub(super) fn value(ty: &Type, kind: Kind, mut raw: Wiped) -> Result<Value, String> {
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
/// sources of the options by the index of the parameter, and `more` is the
/// file descriptor of `--secrets-fd`. Gives the values by that index, or all
/// errors.
///
/// Core dumps are turned off before the first source is read, also for a
/// program without a parameter of the kind `secret`: its steps can make a
/// secret or ask for one.
pub fn obtain(
    params: &[Parameter],
    given: &[(usize, Source)],
    more: Option<i32>,
    outside: &dyn Outside,
) -> Result<Vec<(usize, Value)>, Vec<ArgError>> {
    let mut errors = Vec::new();
    if let Err(e) = outside.protect() {
        errors.push(ArgError::new(format!(
            "core dumps cannot be turned off: {e}"
        )));
    }
    let mut more_values =
        more.map_or_else(Vec::new, |fd| several(params, fd, outside, &mut errors));
    let mut values = Vec::new();
    for (index, p) in params.iter().enumerate().filter(|(_, p)| p.secret) {
        let name = &p.name;
        if let Some(got) = outside.secret(name, &p.ty) {
            match got {
                Ok(v) => values.push((index, v)),
                Err(e) => errors.push(ArgError::new(format!("the secret {name}: {e}"))),
            }
            continue;
        }
        // A secret of the wrapper has a question, and --secrets-fd is its only
        // other source.
        let question = p.doc.as_deref().unwrap_or(name);
        let asked = matches!(p.origin, Origin::Prompt);
        let more = more_values.iter().position(|(i, _)| *i == index);
        let more = more.map(|at| more_values.swap_remove(at).1);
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
            None if more.is_some() => more.expect("it is there"),
            None => {
                let var = format!("{ENV_PREFIX}{name}");
                match outside.var(&var).filter(|_| !asked) {
                    Some(v) => text_of(v)
                        .and_then(|raw| value(&p.ty, Kind::Text, raw))
                        .map_err(|e| format!("{var}: {e}")),
                    None => match outside.prompt(&match asked {
                        true => question.to_owned(),
                        false => format!("Secret {name}"),
                    }) {
                        Some(Ok(raw)) => value(&p.ty, Kind::Text, raw),
                        Some(Err(e)) => Err(format!("the prompt failed: {e}")),
                        None if asked => Err("the program has no terminal to ask on".to_owned()),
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
            Err(e) if asked => errors.push(ArgError::new(format!("{question}: {e}"))),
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

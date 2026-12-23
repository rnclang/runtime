//! The scripted host of the conformance protocol (conformance/README.md,
//! "Built programs"; design/runtime.md, sections 13.7 and 13.19).
//!
//! A harness of the conformance suite starts a program with the variable
//! `RUNCIL_WORLD=fd:R,W`. The program then works on no real machine: it
//! writes requests to the file descriptor `W` and reads the answers from
//! `R`, one JSON object a line, one request at a time.
//!
//! | Request | Comes from |
//! |---|---|
//! | `call` | A call of a machine inside an operation ([`Machine`]) |
//! | `open`, `close` | A session other than `local` ([`World::open`], [`World::close`]) |
//! | `sleep` | The clock of the case, when nothing in the run can go on ([`Clock`]) |
//! | `secret` | The value of a secret of the entry scenario ([`Secrets`]) |
//! | `terminal` | A line that a prompt reads ([`Terminal`]) |
//!
//! The module is only in the test variant of a pack, behind the cargo
//! feature `world`; a pack without it has no code of this module.
//!
//! A `failure` that the harness answers gets the outcome of its code, as
//! operations.md, section 7, sessions.md, section 6.1, and network.md,
//! section 9.1, give it ([`progress`]). For `exec`, a failure can stand next
//! to a result: `RCL5104` is a process that a signal ended, with its
//! outputs; `RCL5003`, `RCL5004` and `RCL5304` are a process that the
//! machine ended, with what arrived; any other code is the failure of the
//! call.
//!
//! A channel that breaks, because the harness ended or wrote something that
//! is not an answer, does not end the program here. The clock aborts the
//! run, a call fails with `RCL5006` and the outcome `unknown`, a prompt has
//! no terminal, and a secret has no value, so the run ends at once with
//! the status 1.
//!
//! The engine has no sessions yet (rnclang/runtime#33). [`World::open`]
//! and [`World::close`] are the requests that the provider of sessions will
//! make.

mod channel;
mod clock;
mod machine;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::FromRawFd;
use std::sync::Arc;

pub use clock::Clock;
pub use machine::Machine;

use self::channel::{Channel, Request};
use crate::cli::{self, secrets};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Failure, Progress};
use crate::secure::Wiped;
use crate::terminal::{self, Dialog, Turn, Turns};
use crate::value::json::Json;
use crate::value::{Type, Value, notation};

/// The variable that names the two file descriptors of the protocol.
pub const ENV: &str = "RUNCIL_WORLD";

/// The outcome of a failure that the harness reports, by its code: the
/// tables of operations.md, section 7, of sessions.md, section 6.1, and of
/// network.md, section 9.1. A code that none of them lists has the outcome of
/// `RCL5006`, `unknown`.
pub fn progress(code: Code) -> Progress {
    match code.0 {
        5009 | 5102 | 5103 | 5301..=5303 | 5305..=5307 | 5501 | 5502 => Progress::NotStarted,
        5001 | 5005 | 5007 | 5008 | 5101 | 5104 | 5201..=5206 | 5503 | 5506 => Progress::Completed,
        _ => Progress::Unknown,
    }
}

/// The harness of a case, behind the two file descriptors.
#[derive(Debug)]
pub struct World {
    channel: Arc<Channel>,
    clock: Clock,
}

impl World {
    /// A world that reads the answers of the harness from `answers` and
    /// writes the requests to `requests`.
    pub fn new(answers: File, requests: File) -> World {
        let channel = Arc::new(Channel::new(answers, requests));
        World {
            clock: Clock::new(Arc::clone(&channel)),
            channel,
        }
    }

    /// The world of the value of `RUNCIL_WORLD`, `fd:R,W`, with two file
    /// descriptors that are open in the program.
    pub fn from_env(value: &OsStr) -> Result<World, String> {
        let (r, w) = descriptors(value)?;
        for fd in [r, w] {
            // SAFETY: fcntl(2) with F_GETFD only asks whether the
            // descriptor is open.
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
                return Err(format!(
                    "the file descriptor {fd} is not open: {}",
                    io::Error::last_os_error()
                ));
            }
        }
        // SAFETY: both descriptors are open and differ, and the harness
        // handed them to the program for this protocol alone, so nothing
        // else owns them. Each file closes its descriptor when it is
        // dropped.
        let (answers, requests) = unsafe { (File::from_raw_fd(r), File::from_raw_fd(w)) };
        Ok(World::new(answers, requests))
    }

    /// The clock of the case.
    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// The machine `name` of the case. `local` is the machine of the
    /// program, which needs no `open`.
    pub fn machine(&self, name: &str) -> Machine<'_> {
        Machine::new(self, name)
    }

    /// The terminal whose lines the harness gives.
    pub fn terminal(&self) -> Terminal<'_> {
        Terminal {
            world: self,
            turns: Turns::default(),
        }
    }

    /// The source of the secrets of the entry scenario.
    pub fn secrets(&self) -> Secrets<'_> {
        Secrets { world: self }
    }

    /// One try to open a session of the type `ty` with its `settings`,
    /// through the machine `via`: the request `open`. Gives the machine that
    /// the answer names, or the failure of the answer.
    ///
    /// `kernel` is the name of the kernel that the profile of the session
    /// expects. If the answer names another one, the try fails with
    /// `RCL5307` and no request `close` follows, because the session was
    /// never open (design/runtime.md, section 13.18).
    pub fn open(
        &self,
        ty: &str,
        settings: &[(&str, Value)],
        via: &str,
        kernel: Option<&str>,
    ) -> Result<Machine<'_>, Failure> {
        let request = Request::new("open")
            .text("type", ty)
            .object("settings", settings.iter().map(|(k, v)| (*k, v)))
            .text("via", via);
        let Some(answer) = self.channel.request(request) else {
            return Err(Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                format!("the harness did not answer the opening of a session {ty}"),
            ));
        };
        if let Some(doc) = answer.get("failure") {
            let (code, message) = channel::failure(doc).unwrap_or((
                Code::OPERATION_FAILED,
                "the failure of the opening has no code RCLnnnn".to_owned(),
            ));
            let message = if message.is_empty() {
                format!(
                    "the session {ty} through {via} did not open: {}",
                    code.name()
                )
            } else {
                message
            };
            return Err(Failure::new(code, progress(code), message));
        }
        let Some(Json::String(name)) = answer.get("machine") else {
            return Err(Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                format!("the harness opened a session {ty} without naming its machine"),
            ));
        };
        if let (Some(Json::String(reported)), Some(expected)) = (answer.get("kernel"), kernel)
            && reported != expected
        {
            return Err(Failure::new(
                Code::SYSTEM_MISMATCH,
                Progress::NotStarted,
                format!(
                    "the machine {name} reports the kernel {reported}, and the profile of the session expects {expected}"
                ),
            ));
        }
        Ok(self.machine(name))
    }

    /// Closes the session of the machine `name`: the request `close`.
    pub fn close(&self, name: &str) -> Result<(), Failure> {
        match self
            .channel
            .request(Request::new("close").text("machine", name))
        {
            Some(_) => Ok(()),
            None => Err(Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                format!("the harness did not answer the closing of {name}"),
            )),
        }
    }
}

/// The two file descriptors of `fd:R,W`.
fn descriptors(value: &OsStr) -> Result<(i32, i32), String> {
    let bad = || format!("{value:?} is not fd:R,W with two file descriptors");
    let text = value.to_str().ok_or_else(bad)?;
    let (r, w) = text
        .strip_prefix("fd:")
        .and_then(|rest| rest.split_once(','))
        .ok_or_else(bad)?;
    let number = |s: &str| {
        s.parse::<i32>()
            .ok()
            .filter(|n| *n >= 0 && s.bytes().all(|b| b.is_ascii_digit()))
    };
    match (number(r), number(w)) {
        (Some(r), Some(w)) if r != w => Ok((r, w)),
        _ => Err(bad()),
    }
}

/// The terminal of a case: each line that a prompt reads is a request
/// `terminal`. Nothing is shown, so `say` does nothing.
#[derive(Debug)]
pub struct Terminal<'w> {
    world: &'w World,
    turns: Turns,
}

impl terminal::Terminal for Terminal<'_> {
    fn take<'t>(&'t self, watch: &Watch<'_>) -> Result<Box<dyn Dialog + 't>, Failure> {
        let turn = self.turns.take(watch)?;
        Ok(Box::new(Lines {
            channel: &self.world.channel,
            _turn: turn,
        }))
    }
}

/// The dialog of one prompt with the harness.
struct Lines<'t> {
    channel: &'t Channel,
    _turn: Turn<'t>,
}

impl Dialog for Lines<'_> {
    /// The next line of `terminal` of the case, or `None` if the case has
    /// no terminal or the channel is broken.
    fn ask(&mut self, _: &str, hidden: bool, _: &Watch<'_>) -> Result<Option<Wiped>, Failure> {
        let request = Request::new("terminal").value("secret", &Value::bool(hidden));
        Ok(match self.channel.request(request) {
            Some(answer) => match answer.get("line") {
                Some(Json::String(line)) => Some(Wiped(line.clone().into_bytes())),
                _ => None,
            },
            None => None,
        })
    }

    fn say(&mut self, _: &str) -> Result<(), Failure> {
        Ok(())
    }
}

/// The secrets of a case: the value of each one is a request `secret`, and
/// no other source is read.
#[derive(Debug)]
pub struct Secrets<'w> {
    world: &'w World,
}

impl secrets::Outside for Secrets<'_> {
    fn var(&self, _: &str) -> Option<OsString> {
        None
    }

    fn file(&self, path: &str) -> io::Result<Wiped> {
        Err(io::Error::other(format!(
            "the scripted host reads no file such as {path}"
        )))
    }

    fn fd(&self, fd: i32) -> io::Result<Wiped> {
        Err(io::Error::other(format!(
            "the scripted host reads no file descriptor such as {fd}"
        )))
    }

    fn prompt(&self, _: &str) -> Option<io::Result<Wiped>> {
        None
    }

    fn secret(&self, name: &str, ty: &Type) -> Option<Result<Value, String>> {
        let missing = || Err("no source gives it: the case has no value for it".to_owned());
        let request = Request::new("secret").text("name", name);
        let Some(answer) = self.world.channel.request(request) else {
            return Some(missing());
        };
        Some(match answer.get("value") {
            None => missing(),
            Some(doc) => match notation::from_json(doc, ty) {
                Ok(value) if value.is_missing() => missing(),
                Ok(value) => Ok(value),
                Err(e) => Err(format!("the value from the harness: {e}")),
            },
        })
    }
}

/// Runs `run` on the world that `value` of `RUNCIL_WORLD` names, and gives
/// its exit status, or the status 2 if the value does not name one. Both
/// entries of a program call it: `rcl_run` and `rcl_run_case`. No signal
/// cancels such a run, because the case cancels it on its clock, and no
/// variable of a secret is removed, because none is read.
pub fn with(program_name: &str, value: &OsStr, run: impl FnOnce(&World) -> i32) -> i32 {
    match World::from_env(value) {
        Ok(world) => run(&world),
        Err(e) => {
            let _ = writeln!(io::stderr(), "{program_name}: {ENV}: {e}");
            cli::exit::USAGE
        }
    }
}

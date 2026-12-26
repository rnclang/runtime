//! A run of a scenario in a library, in the process of another program, the
//! host (library.md).
//!
//! A program takes its arguments from a command line, reports on its
//! standard streams, and changes its own process: it ignores `SIGPIPE`, waits
//! for signals, removes variables with secrets and forbids core dumps. The
//! process of a host is none of the runtime's business, so nothing of that is
//! here. `abi::library` has the C interface.

use std::ffi::OsString;
use std::io::{self, Write};
use std::panic::resume_unwind;

use super::secrets::{self, Kind, Outside};
use super::{
    About, ArgError, Bound, Chosen, Events, Input, Options, Origin, Output, Parameter, Written,
    bind_over, choose, describe, exit, over_hosts, private, run_bound, signals, tag_names,
    with_secrets,
};
use crate::clock::SystemClock;
use crate::engine::{Program, RunInfo};
use crate::event::json::Object;
use crate::event::record::Sources;
use crate::event::text::Style;
use crate::host::Machine;
use crate::secure::Wiped;
use crate::session::Direct;
use crate::terminal::NoTerminal;
use crate::value::{Type, Value};

/// The options that a library takes (library.md, section 4), without `--`,
/// and whether each has a value.
const OPTIONS: [(&str, bool); 13] = [
    ("dry-run", false),
    ("exit-code", false),
    ("forks", true),
    ("inventory", true),
    ("limit", true),
    ("max-failures", true),
    ("otlp", false),
    ("reconnect-timeout", true),
    ("run-handlers", true),
    ("run-label", true),
    ("skip-tags", true),
    ("tags", true),
    ("verbose", false),
];

/// The stack of the thread of a run: what the main thread of a program has on
/// the systems of a pack.
const STACK: usize = 8 << 20;

/// What a host asks for.
#[derive(Default)]
pub struct Request {
    /// The argument file, in JSON.
    pub arguments: Vec<u8>,
    /// The secrets by their names.
    pub secrets: Vec<(String, Wiped)>,
    /// The options, each with its value in one text.
    pub options: Vec<Vec<u8>>,
}

/// What `perform` gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The exit status that a program would have.
    pub status: i32,
    /// The object of library.md, section 6.
    pub result: String,
}

impl Outcome {
    /// A run that did not start.
    fn refused(status: i32, errors: &[ArgError]) -> Outcome {
        let messages: Vec<String> = errors.iter().map(ArgError::to_string).collect();
        let mut o = Object::new();
        o.raw("status", &status.to_string());
        o.strs("messages", &messages);
        Outcome {
            status,
            result: o.end(),
        }
    }
}

/// Runs `work` on a thread that blocks every signal. The threads that it
/// starts inherit that, so each signal of the process goes to a thread of the
/// host, and a write to a closed pipe is an error and no `SIGPIPE`.
pub fn apart(work: impl FnOnce() -> Outcome + Send) -> Outcome {
    std::thread::scope(|scope| {
        let started = {
            // The new thread inherits the mask of this one.
            let _held = signals::Held::all();
            let thread = std::thread::Builder::new().stack_size(STACK);
            thread.spawn_scoped(scope, work)
        };
        match started.map(|thread| thread.join()) {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(panic)) => resume_unwind(panic),
            Err(e) => {
                let e = ArgError::new(format!("cannot start a thread: {e}"));
                Outcome::refused(exit::FAILED, &[e])
            }
        }
    })
}

/// The object of `--describe`, with the options of a library.
pub fn description(program: &Program, sources: &Sources, params: &[Parameter]) -> String {
    let shown = over_hosts(params).and_then(|over| over.shown(params));
    let text = describe(
        &About {
            program: "",
            params: shown.as_deref().unwrap_or(params),
            tags: tag_names(program),
            sources,
        },
        &|option| OPTIONS.iter().any(|(name, _)| *name == option),
    );
    text.trim_end().to_owned()
}

/// Runs the entry scenario for a host, and gives `event` each event, one
/// after the other.
pub fn perform(
    program: &Program,
    sources: &Sources,
    params: &[Parameter],
    request: Request,
    clock: &SystemClock,
    machine: &dyn Machine,
    event: &mut (dyn FnMut(&str) + Send),
) -> Outcome {
    let Ready {
        args,
        mut options,
        chosen,
    } = match prepare(program, params, request) {
        Ok(ready) => ready,
        Err(errors) => return Outcome::refused(exit::USAGE, &errors),
    };
    // The one thing that can fail before the first event.
    match RunInfo::start(clock) {
        Ok(run) => options.run = Some(run.id),
        Err(e) => {
            let e = ArgError::new(format!("cannot make the id of the run: {e}"));
            return Outcome::refused(exit::FAILED, &[e]);
        }
    }
    options.events = Events::Json;
    let mut output = Vec::new();
    let mut events = Lines {
        event,
        line: Vec::new(),
        last: String::new(),
    };
    let status = run_bound(
        clock,
        (program, chosen.selected.as_ref(), chosen.notified),
        params,
        args,
        options,
        None,
        Output {
            program_name: "",
            target: machine,
            provider: &Direct::without(private(chosen.otlp.is_some())),
            terminal: &NoTerminal,
            stdout: &mut output,
            stderr: &mut events,
            style: Style::default(),
            written: Written::Alone,
            entry: sources.entry.clone(),
            otlp: chosen.otlp,
        },
    );
    clock.finish();
    let mut o = Object::new();
    o.raw("status", &status.to_string());
    let output = String::from_utf8_lossy(&output);
    if !output.is_empty() {
        o.raw("output", output.trim_end());
    }
    o.raw("end", &events.last);
    Outcome {
        status,
        result: o.end(),
    }
}

/// What a run needs before its first step.
struct Ready {
    args: Vec<Option<Value>>,
    options: Options,
    chosen: Chosen,
}

/// Checks the request (library.md, section 4). Its secrets are erased when
/// this returns.
fn prepare(
    program: &Program,
    params: &[Parameter],
    request: Request,
) -> Result<Ready, Vec<ArgError>> {
    let shown = over_hosts(params).and_then(|over| over.shown(params));
    let shown = shown.as_deref().unwrap_or(params);
    let mut errors = Vec::new();
    let arguments = std::str::from_utf8(&request.arguments).unwrap_or_else(|_| {
        errors.push(ArgError::new("the arguments are not valid UTF-8"));
        ""
    });
    let mut argv = Vec::new();
    for (at, option) in request.options.iter().enumerate() {
        match checked(at + 1, option) {
            Ok(option) => argv.push(OsString::from(option)),
            Err(e) => errors.push(e),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let given = Given {
        secrets: request.secrets,
    };
    errors.extend(given.errors(shown));
    let read = |input: Input<'_>| match input {
        Input::File(path) => std::fs::read_to_string(path),
        _ => Err(io::ErrorKind::Unsupported.into()),
    };
    let values = vec![None; shown.len()];
    let (args, options) = match bind_over(shown, values, Some(arguments), &argv, &read) {
        Ok(Bound::Run(args, options)) => (args, *options),
        // No option of a library asks for anything else.
        Ok(_) => return Err(vec![ArgError::new("the options ask for no run")]),
        Err(e) => {
            errors.extend(e);
            return Err(errors);
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let chosen = choose(program, &options)?;
    let args = with_secrets(params, shown, args, &options, &given)?;
    Ok(Ready {
        args,
        options,
        chosen,
    })
}

/// The text of an option that a library takes, the one with the number
/// `place`.
fn checked(place: usize, option: &[u8]) -> Result<&str, ArgError> {
    let Ok(text) = std::str::from_utf8(option) else {
        return Err(ArgError::new(format!("option {place} is not valid UTF-8")));
    };
    let (name, value) = match text.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (text, None),
    };
    let known = OPTIONS
        .iter()
        .find(|(known, _)| name.strip_prefix("--") == Some(known));
    // A value can be a secret, so no message has it, also if it is a text of
    // its own.
    if !name.starts_with("--") {
        let what = format!("option {place} does not start with --");
        return Err(ArgError::new(what));
    }
    let wrong = |what: &str| Err(ArgError::new(format!("the option {name} {what}")));
    match (known, value) {
        (None, _) => wrong("is none of a library"),
        (Some((_, true)), None) => wrong("needs its value in the same text, after ="),
        (Some((_, false)), Some(_)) => wrong("takes no value"),
        (Some(("inventory", _)), Some("-")) => wrong("needs a file: a library has no input"),
        _ => Ok(text),
    }
}

/// Whether `p` is a secret that a host gives. One with a question, which a
/// program asks on its terminal, is among them.
fn given_by_host(p: &Parameter) -> bool {
    p.secret && (p.named() || matches!(p.origin, Origin::Prompt))
}

/// The secrets of the host, which are the only source.
struct Given {
    secrets: Vec<(String, Wiped)>,
}

impl Given {
    fn find(&self, name: &str) -> Option<&Wiped> {
        let mut found = self.secrets.iter().filter(|(given, _)| given == name);
        found.next().map(|(_, value)| value)
    }

    /// What is wrong with the names, whatever the values are.
    fn errors(&self, params: &[Parameter]) -> Vec<ArgError> {
        let mut errors = Vec::new();
        let declared = |name: &str| params.iter().any(|p| given_by_host(p) && p.name == name);
        for (at, (name, _)) in self.secrets.iter().enumerate() {
            if !declared(name) {
                errors.push(ArgError::new(format!(
                    "the scenario has no secret {name:?}"
                )));
            } else if self.secrets[..at].iter().any(|(other, _)| other == name) {
                errors.push(ArgError::new(format!("the secret {name} is given twice")));
            }
        }
        for p in params.iter().filter(|p| given_by_host(p)) {
            if self.find(&p.name).is_none() {
                errors.push(ArgError::new(format!("the secret {} is required", p.name)));
            }
        }
        errors
    }
}

impl Outside for Given {
    fn protect(&self) -> io::Result<()> {
        Ok(())
    }

    fn var(&self, _: &str) -> Option<OsString> {
        None
    }

    fn file(&self, _: &str) -> io::Result<Wiped> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn fd(&self, _: i32) -> io::Result<Wiped> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn prompt(&self, _: &str) -> Option<io::Result<Wiped>> {
        None
    }

    fn secret(&self, name: &str, ty: &Type) -> Option<Result<Value, String>> {
        let raw = Wiped(self.find(name)?.0.clone());
        Some(secrets::value(ty, Kind::Text, raw))
    }
}

/// Gives each line of the event stream to the host, and keeps the last one,
/// which is the event `end`.
struct Lines<'a> {
    event: &'a mut (dyn FnMut(&str) + Send),
    line: Vec<u8>,
    last: String,
}

impl Write for Lines<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut rest = buf;
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            self.line.extend_from_slice(&rest[..end]);
            rest = &rest[end + 1..];
            self.last = String::from_utf8_lossy(&self.line).into_owned();
            self.line.clear();
            (self.event)(&self.last);
        }
        self.line.extend_from_slice(rest);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

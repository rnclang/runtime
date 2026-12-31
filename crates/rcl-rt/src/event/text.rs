//! The sink for a person (design/runtime.md, section 9).
//!
//! It writes, on standard error by default:
//!
//! - one line for each step that has a title, when it ends: its status
//!   (`ok`, `changed`, `changed?` if nobody knows whether it changed
//!   something, `skipped`, `failed`, and in a dry run also `planned` or
//!   `unknown`, dry-run.md, section 4), the title, and the duration if it
//!   is above one second. A step whose guard is false has no title,
//!   because the title is evaluated after the guard (execution.md, section
//!   2); it is only counted;
//! - the text of `message`, as it is;
//! - for a failed step, a block with the code, the position, the message,
//!   the machine, and for a process the command as a list, the exit code
//!   and the end of both its outputs;
//! - for an error inside a module, the module invocations that led to it;
//! - without a terminal, one line each minute for a step that still runs:
//!   the step, its machine and the time so far;
//! - at the end of a run, each handler that was notified and did not run,
//!   with its name, its position and its machine;
//! - in a run over an inventory, a block for each host that failed, with its
//!   name and its error, and at the end the hosts by outcome, with the value
//!   of `--limit` that selects those where the scenario did not succeed;
//! - a warning of the tool, on a line of its own;
//! - a last line that counts the steps by status and gives the duration. As
//!   in the record of the run, a step that may have changed something counts
//!   as changed;
//! - with `--verbose`, the output of processes while they run, as it is, a
//!   line for each step that its guard skipped: `skipped`, the name of the
//!   operation and the position, and in a run over an inventory a line for
//!   each host that passed the check: where the value of each parameter
//!   comes from.
//!
//! Steps are indented by their depth. On a terminal the step that is running
//! is shown, and its line is rewritten when it ends. Without a terminal only
//! finished lines are written, and the text has no escape sequence. Color is
//! used on a terminal only, and never when `NO_COLOR` is set to a value that
//! is not empty (no-color.org).
//!
//! An error of the output is ignored: progress for a person never ends a
//! run.

use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
use std::thread::{self, ThreadId};

use super::{
    Event, FailedProcess, Outcome, Position, RunError, RunStatus, Sink, StepInfo, StepState,
    process,
};
use crate::clock::Timestamp;
use crate::diag::Code;
use crate::value::{Kind, Value, json};

/// How many lines of each output of a process a failure block shows.
const OUTPUT_LINES: usize = 10;

/// The characters of a word of the command of a process inside an operation.
const WORD: usize = 80;

/// The width of the status column: the longest status, `changed?`, and a
/// space.
const STATUS_WIDTH: usize = 9;

/// The width of the column of the outcome of a host.
const HOST_WIDTH: usize = 13;

/// How the text is written.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Style {
    /// The output is a terminal: the running step is shown and rewritten.
    pub terminal: bool,
    /// Statuses and codes are colored.
    pub color: bool,
}

impl Style {
    /// The style for an output that is a terminal or not, with the value of
    /// `NO_COLOR`.
    pub fn detect(terminal: bool, no_color: Option<&OsStr>) -> Style {
        Style {
            terminal,
            color: terminal && no_color.is_none_or(OsStr::is_empty),
        }
    }

    /// The style for standard error of this process.
    pub fn for_stderr() -> Style {
        Style::detect(
            io::stderr().is_terminal(),
            std::env::var_os("NO_COLOR").as_deref(),
        )
    }
}

#[derive(Clone, Copy)]
enum Status {
    Ok,
    Changed,
    /// It succeeded, and nobody knows whether it changed something.
    Maybe,
    Skipped,
    Failed,
    Planned,
    Unknown,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Changed => "changed",
            // As `runcil history` writes it.
            Status::Maybe => "changed?",
            Status::Skipped => "skipped",
            Status::Failed => "failed",
            Status::Planned => StepState::Planned.as_str(),
            Status::Unknown => StepState::Unknown.as_str(),
        }
    }

    fn color(self) -> &'static str {
        match self {
            Status::Ok => "32",
            Status::Changed | Status::Maybe => "33",
            Status::Skipped => "36",
            Status::Failed => "1;31",
            Status::Planned => "33",
            Status::Unknown => "35",
        }
    }

    /// The status of a step with the result `result`, in the state `state`
    /// of a dry run.
    fn of(result: &Value, state: Option<StepState>) -> Status {
        match state {
            Some(StepState::Planned) => return Status::Planned,
            Some(StepState::Unknown) => return Status::Unknown,
            None => {}
        }
        let field = |name| result.as_record().and_then(|r| r.field(name).cloned());
        match field("status").as_ref().and_then(Value::as_str) {
            Some("skipped") => Status::Skipped,
            Some("failed") => Status::Failed,
            _ if field("changed") == Some(Value::FALSE) => Status::Ok,
            _ if field("changed") == Some(Value::TRUE) => Status::Changed,
            _ => Status::Maybe,
        }
    }
}

/// Formats a duration for a person: `0.4s`, `12.0s`, `3m05s`, `1h02m`.
fn elapsed(nanos: i64) -> String {
    let nanos = nanos.max(0);
    let secs = nanos / 1_000_000_000;
    if secs < 60 {
        let tenths = (nanos + 50_000_000) / 100_000_000;
        format!("{}.{}s", tenths / 10, tenths % 10)
    } else if secs < 3600 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h{:02}m", secs / 3600, secs % 3600 / 60)
    }
}

/// The outcome of a host for a person.
fn label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Changed => "changed",
        Outcome::Unchanged => "unchanged",
        Outcome::Failed => "failed",
        Outcome::NotReached => "not reached",
        Outcome::NotStarted => "not started",
    }
}

/// The sink for a person.
pub struct Text<W: Write + Send> {
    out: W,
    style: Style,
    /// A running step is shown on the last line, without a line end.
    pending: bool,
    counts: [u64; 7],
    /// The failure that a block already showed: its code and position.
    shown: Option<(String, Position)>,
    /// The output of processes is shown.
    verbose: bool,
    /// The output of a process ended without a line end.
    open_line: bool,
    /// The handlers that did not run: name, position and machine.
    handlers: Vec<(String, Position, String)>,
    /// The steps with `sharedLimit` for which a line said that executions
    /// wait.
    queued: Vec<Position>,
    /// The tries that run: what a line of each minute shows.
    running: Vec<Running>,
    /// A block showed the failure of a host of an inventory.
    host_failed: bool,
}

/// A try that runs, as the lines of each minute show it.
struct Running {
    /// The thread and the step: several run at the same time with
    /// `concurrency`, and the thread of a try reports its start and its end.
    thread: ThreadId,
    at: Position,
    index: Option<usize>,
    key: Option<Value>,
    /// The command of a process, for the block of its failure.
    command: Option<Value>,
    /// The try ended, and the step waits for the next one.
    waits: bool,
    indent: String,
    label: String,
    machine: Option<String>,
    since: Timestamp,
    /// The minutes that a line already showed.
    minutes: i64,
}

impl Running {
    fn is(&self, step: &StepInfo<'_>) -> bool {
        self.is_step(step) && self.machine.as_deref() == step.machine
    }

    /// Whether this is a try of `step`, on whatever machine: a wait for a
    /// session names no machine.
    fn is_step(&self, step: &StepInfo<'_>) -> bool {
        self.thread == thread::current().id()
            && self.at == *step.at
            && self.index == step.index
            && self.key.as_ref() == step.key
    }
}

/// A minute in nanoseconds.
const MINUTE: i64 = 60_000_000_000;

/// The nanoseconds from `a` to `b`.
fn between(a: Timestamp, b: Timestamp) -> i64 {
    (b.secs - a.secs)
        .saturating_mul(1_000_000_000)
        .saturating_add(i64::from(b.nanos) - i64::from(a.nanos))
}

/// A command as a list of words, with `<redacted>` for a word that is not
/// kept (secrets.md, section 7). With `short`, a word that is long or has
/// several lines ends after its start with `...`.
fn command(cmd: &Value, short: bool) -> String {
    let words: Vec<String> = cmd
        .as_list()
        .unwrap_or_default()
        .iter()
        .map(|w| match (w.kind(), w.as_str()) {
            (Kind::String, Some(s)) => {
                let line = s.lines().next().unwrap_or_default();
                let end = line.char_indices().nth(WORD).map_or(line.len(), |(i, _)| i);
                let start = &s[..if short { end } else { s.len() }];
                let mut out = String::new();
                json::write_str(&mut out, start);
                if start.len() < s.len() {
                    out.push_str("...");
                }
                out
            }
            _ => "<redacted>".to_owned(),
        })
        .collect();
    format!("[{}]", words.join(", "))
}

impl Text<io::Stderr> {
    /// The sink on standard error, with the style of standard error.
    pub fn stderr() -> Text<io::Stderr> {
        Text::new(io::stderr(), Style::for_stderr())
    }
}

impl<W: Write + Send> Text<W> {
    /// A sink that writes to `out`.
    pub fn new(out: W, style: Style) -> Text<W> {
        Text {
            out,
            style,
            pending: false,
            counts: [0; 7],
            shown: None,
            verbose: false,
            open_line: false,
            handlers: Vec::new(),
            queued: Vec::new(),
            running: Vec::new(),
            host_failed: false,
        }
    }

    /// The same sink, showing the output of processes or not: the option
    /// `--verbose`.
    #[must_use]
    pub fn verbose(mut self, on: bool) -> Text<W> {
        self.verbose = on;
        self
    }

    /// The output.
    pub fn into_inner(self) -> W {
        self.out
    }

    fn paint(&self, color: &str, text: &str) -> String {
        if self.style.color {
            format!("\x1b[{color}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn status(&self, word: &str, color: &str) -> String {
        let pad = STATUS_WIDTH.saturating_sub(word.len());
        format!("{}{}", self.paint(color, word), " ".repeat(pad))
    }

    /// Removes the line of a running step, or ends a line of output.
    fn clear(&mut self) -> io::Result<()> {
        if self.pending {
            self.pending = false;
            self.out.write_all(b"\r\x1b[2K")?;
        }
        if self.open_line {
            self.open_line = false;
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    /// A piece of the output of a process.
    fn output(&mut self, text: &str) -> io::Result<()> {
        if self.pending {
            self.pending = false;
            self.out.write_all(b"\r\x1b[2K")?;
        }
        self.out.write_all(text.as_bytes())?;
        self.open_line = !text.ends_with('\n');
        self.out.flush()
    }

    fn started(
        &mut self,
        time: Timestamp,
        step: &StepInfo<'_>,
        attempt: u32,
        args: &[(&str, Value)],
    ) -> io::Result<()> {
        self.clear()?;
        let indent = "  ".repeat(step.depth());
        // An import can have the alias `message` (language.md, section 13.10).
        let message = step.operation == "message" && step.module.is_none();
        if !message {
            // A parameter of a module can have the name `cmd` too.
            let command = args
                .iter()
                .find(|(name, _)| *name == "cmd" && step.module.is_none());
            self.stopped(step);
            self.running.push(Running {
                thread: thread::current().id(),
                at: step.at.clone(),
                index: step.index,
                key: step.key.cloned(),
                command: command.map(|(_, v)| v.clone()),
                waits: false,
                indent: indent.clone(),
                label: step.title.unwrap_or(step.operation).to_owned(),
                machine: step.machine.map(str::to_owned),
                since: time,
                minutes: 0,
            });
        }
        if message {
            let text = args
                .iter()
                .find(|(name, _)| *name == "text")
                .and_then(|(_, v)| v.as_str())
                .unwrap_or_default();
            for line in text.lines() {
                writeln!(self.out, "{indent}{line}")?;
            }
            if text.is_empty() {
                writeln!(self.out)?;
            }
            return Ok(());
        }
        if self.style.terminal
            && let Some(title) = step.title
        {
            let word = self.status("running", "2");
            let tries = if attempt > 1 {
                format!(" (try {attempt})")
            } else {
                String::new()
            };
            write!(self.out, "{indent}{word}{title}{tries}")?;
            self.pending = true;
        }
        self.out.flush()
    }

    /// Takes the last try of a step that ended.
    fn stopped(&mut self, step: &StepInfo<'_>) -> Option<Running> {
        let at = self.running.iter().position(|r| r.is(step))?;
        Some(self.running.remove(at))
    }

    fn finished(
        &mut self,
        step: &StepInfo<'_>,
        result: &Value,
        error: Option<&RunError>,
        state: Option<StepState>,
    ) -> io::Result<()> {
        self.clear()?;
        let tried = self.stopped(step);
        let status = Status::of(result, state);
        self.counts[status as usize] += 1;
        let indent = "  ".repeat(step.depth());
        let field = |name| result.as_record().and_then(|r| r.field(name).cloned());
        let duration = field("duration")
            .as_ref()
            .and_then(Value::as_duration)
            .unwrap_or(0);
        let failed = matches!(status, Status::Failed);
        let label = match step.title {
            Some(d) => d,
            None if failed => step.operation,
            None if self.verbose && matches!(status, Status::Skipped) => {
                let word = self.status(status.word(), status.color());
                writeln!(self.out, "{indent}{word}{} at {}", step.operation, step.at)?;
                return self.out.flush();
            }
            None => return self.out.flush(),
        };
        let word = self.status(status.word(), status.color());
        let time = if duration > 1_000_000_000 {
            format!(" ({})", elapsed(duration))
        } else {
            String::new()
        };
        writeln!(self.out, "{indent}{word}{label}{time}")?;
        if failed {
            let failure = field("error");
            let failure = failure.as_ref().and_then(Value::as_record);
            let text = |name| {
                failure
                    .and_then(|e| e.field(name).and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default()
            };
            let (code, name, message) = (text("code"), text("name"), text("message"));
            let at = error.and_then(|e| e.at.as_ref()).unwrap_or(step.at);
            self.block(&indent, &code, &name, Some(at), &message)?;
            let inner = format!("{indent}  ");
            if let Some(inside) = error.and_then(|e| e.inside.as_ref()) {
                writeln!(self.out, "{inner}inside the operation at {inside}")?;
            }
            if let Some(process) = process(step, error) {
                self.process(&inner, process)?;
            }
            if let Some(machine) = step.machine {
                writeln!(self.out, "{inner}machine: {machine}")?;
            }
            if let Some(cmd) = tried.and_then(|t| t.command) {
                writeln!(self.out, "{inner}command: {}", command(&cmd, false))?;
            }
            if let Some(code) = field("exitCode").as_ref().and_then(Value::as_int) {
                writeln!(self.out, "{inner}exit code: {code}")?;
            }
            for name in ["stdout", "stderr"] {
                self.tail(&inner, name, field(name).as_ref())?;
            }
            self.shown = Some((code, at.clone()));
        }
        self.out.flush()
    }

    /// The block of a failure, under its line.
    fn block(
        &mut self,
        indent: &str,
        code: &str,
        name: &str,
        at: Option<&Position>,
        message: &str,
    ) -> io::Result<()> {
        let inner = format!("{indent}  ");
        let code = self.paint("1;31", code);
        match at {
            Some(at) => writeln!(self.out, "{inner}{code} {name} at {at}")?,
            None => writeln!(self.out, "{inner}{code} {name}")?,
        }
        for line in message.lines() {
            writeln!(self.out, "{inner}{line}")?;
        }
        Ok(())
    }

    /// The process that failed inside an operation, in the form of a step
    /// that ran it. A module can have a script of many lines, so of a long
    /// word only the start is shown.
    fn process(&mut self, inner: &str, process: &FailedProcess) -> io::Result<()> {
        if let Some(machine) = &process.machine {
            writeln!(self.out, "{inner}machine: {machine}")?;
        }
        if process.cmd.as_list().is_some() {
            writeln!(self.out, "{inner}command: {}", command(&process.cmd, true))?;
        }
        if let Some(code) = process.exit_code.as_int() {
            writeln!(self.out, "{inner}exit code: {code}")?;
        }
        self.tail(inner, "stdout", Some(&process.stdout))?;
        self.tail(inner, "stderr", Some(&process.stderr))
    }

    /// The end of the output `name` of a process, in a block. A sensitive
    /// output is no text, so it is not shown.
    fn tail(&mut self, inner: &str, name: &str, output: Option<&Value>) -> io::Result<()> {
        let output = output.and_then(Value::as_str).unwrap_or_default();
        let lines: Vec<&str> = output.lines().collect();
        if !lines.is_empty() {
            writeln!(self.out, "{inner}{name}:")?;
            let skip = lines.len().saturating_sub(OUTPUT_LINES);
            if skip > 0 {
                writeln!(self.out, "{inner}  ... {skip} lines before")?;
            }
            for line in &lines[skip..] {
                writeln!(self.out, "{inner}  {line}")?;
            }
        }
        Ok(())
    }

    /// The outcome of a host. A failure gets a block with the name of the
    /// host, also after the block of the step: the step names its machine,
    /// and two hosts can have one address.
    fn host(&mut self, name: &str, outcome: Outcome, error: Option<&RunError>) -> io::Result<()> {
        let Some(e) = error else { return Ok(()) };
        self.clear()?;
        self.host_failed = true;
        let word = self.paint(Status::Failed.color(), label(outcome));
        writeln!(self.out, "{word} {name}")?;
        let code = e.code.to_string();
        self.block("", &code, e.code.name(), e.at.as_ref(), &e.message)?;
        self.out.flush()
    }

    /// The hosts by outcome, and the value of `--limit` that selects those
    /// where the scenario did not succeed.
    fn hosts(
        &mut self,
        hosts: &[(&str, Outcome, Option<Code>)],
        limit: Option<&str>,
    ) -> io::Result<()> {
        self.clear()?;
        writeln!(self.out, "Hosts:")?;
        for (name, outcome, code) in hosts {
            let color = match outcome {
                Outcome::Changed => Status::Changed,
                Outcome::Unchanged => Status::Ok,
                Outcome::Failed | Outcome::NotReached => Status::Failed,
                Outcome::NotStarted => Status::Skipped,
            };
            let pad = " ".repeat(HOST_WIDTH - label(*outcome).len());
            let word = self.paint(color.color(), label(*outcome));
            write!(self.out, "  {word}{pad}{name}")?;
            match code {
                Some(code) => writeln!(self.out, " ({code})")?,
                None => writeln!(self.out)?,
            }
        }
        match limit {
            Some(limit) => writeln!(self.out, "Run again on the rest: --limit={limit}"),
            None => Ok(()),
        }
    }

    fn end(
        &mut self,
        status: RunStatus,
        duration: i64,
        error: Option<&RunError>,
    ) -> io::Result<()> {
        self.clear()?;
        if let Some(e) = error {
            let code = e.code.to_string();
            let same = match (&self.shown, &e.at) {
                (Some((c, p)), Some(at)) => *c == code && p == at,
                _ => false,
            };
            // The failure of each host was shown when it happened.
            if !same && !self.host_failed {
                let word = self.paint(Status::Failed.color(), "error");
                writeln!(self.out, "{word}")?;
                self.block("", &code, e.code.name(), e.at.as_ref(), &e.message)?;
                if let Some(inside) = &e.inside {
                    writeln!(self.out, "  inside the operation at {inside}")?;
                }
            }
            for frame in &e.frames {
                writeln!(self.out, "  in the module invoked at {frame}")?;
            }
        }
        for (name, at, machine) in std::mem::take(&mut self.handlers) {
            let word = self.paint(Status::Changed.color(), "pending");
            writeln!(self.out, "{word} handler {name} at {at} on {machine}")?;
        }
        let [ok, changed, maybe, skipped, failed, planned, unknown] = self.counts;
        let changed = changed + maybe;
        let left = if planned + unknown > 0 {
            format!(", {planned} planned, {unknown} unknown")
        } else {
            String::new()
        };
        let word = match status {
            RunStatus::Success => self.paint("1;32", "Success:"),
            RunStatus::Failed => self.paint("1;31", "Failed:"),
        };
        writeln!(
            self.out,
            "{word} {ok} ok, {changed} changed, {skipped} skipped, {failed} failed{left} in {}",
            elapsed(duration)
        )?;
        self.out.flush()
    }

    fn write(&mut self, event: &Event<'_>) -> io::Result<()> {
        match event {
            Event::Started { step, .. } | Event::Finished { step, .. } if step.wrapper => Ok(()),
            Event::Started {
                time,
                step,
                attempt,
                args,
                ..
            } => self.started(*time, step, *attempt, args),
            Event::Finished {
                step,
                result,
                error,
                dry,
                ..
            } => self.finished(step, result, *error, dry.state),
            Event::End {
                status,
                duration,
                error,
                ..
            } => self.end(*status, *duration, *error),
            Event::Output { text, .. } => self.output(text),
            Event::Handler {
                at, name, machine, ..
            } => {
                self.handlers
                    .push(((*name).to_owned(), (*at).clone(), (*machine).to_owned()));
                Ok(())
            }
            // The step can fail while it waits, with the command of its
            // last try.
            Event::Waiting {
                step,
                attempt,
                session,
                remaining,
                ..
            } => {
                let waits = |r: &&mut Running| r.is(step) || (session.is_some() && r.is_step(step));
                if let Some(running) = self.running.iter_mut().find(waits) {
                    running.waits = true;
                }
                match (session, remaining) {
                    // One line for a wait that can be long.
                    (Some(session), Some(remaining)) if *attempt == 1 => {
                        self.clear()?;
                        let indent = "  ".repeat(step.depth());
                        let word = self.paint("33", "waiting");
                        // Whole seconds: 4m59.999s are five minutes.
                        let secs = remaining.saturating_add(999_999_999) / 1_000_000_000;
                        let time = match secs {
                            0..60 => format!("{secs}s"),
                            _ => elapsed(secs * 1_000_000_000),
                        };
                        writeln!(
                            self.out,
                            "{indent}{word} for the machine of the session {session}: the connection was lost (up to {time})"
                        )?;
                        self.out.flush()
                    }
                    _ => Ok(()),
                }
            }
            Event::Unwritten { message, .. } => {
                self.clear()?;
                let word = self.paint(Status::Failed.color(), "error");
                writeln!(self.out, "{word}: {message}")?;
                self.out.flush()
            }
            Event::Warning { message, .. } => {
                self.clear()?;
                let word = self.paint("33", "warning:");
                writeln!(self.out, "{word} {message}")?;
                self.out.flush()
            }
            Event::Host {
                name,
                outcome,
                error,
                ..
            } => self.host(name, *outcome, *error),
            Event::Detail { text, .. } => {
                self.clear()?;
                writeln!(self.out, "{text}")
            }
            Event::Hosts { hosts, limit } => self.hosts(hosts, *limit),
            // After this, a try whose process its machine kept goes on
            // without another event (sessions.md, section 5.4). If the
            // opening failed, a wait or the end of the step follows at once.
            Event::Opening { time, at, .. } => {
                let thread = thread::current().id();
                let waits = |r: &&mut Running| r.waits && r.thread == thread && r.at == **at;
                for running in self.running.iter_mut().filter(waits) {
                    running.waits = false;
                    running.minutes = between(running.since, *time) / MINUTE;
                }
                Ok(())
            }
            // One line for a step, however many of its executions wait.
            Event::Queued { step, limit, .. } if !self.queued.contains(step.at) => {
                self.queued.push(step.at.clone());
                self.clear()?;
                let indent = "  ".repeat(step.depth());
                let word = self.paint("33", "waiting");
                writeln!(
                    self.out,
                    "{indent}{word} for a place: {} at {} runs at most {limit} at the same time",
                    step.operation, step.at
                )?;
                self.out.flush()
            }
            Event::Closed { .. } | Event::Queued { .. } => Ok(()),
        }
    }

    /// A line for each whole minute of the try that runs, without a
    /// terminal. On a terminal the line of the running step shows it.
    fn beat(&mut self, now: Timestamp) -> io::Result<()> {
        if self.style.terminal {
            return Ok(());
        }
        let mut lines = Vec::new();
        for running in self.running.iter_mut().filter(|r| !r.waits) {
            let minutes = between(running.since, now) / MINUTE;
            while running.minutes < minutes {
                running.minutes += 1;
                let on = running
                    .machine
                    .as_deref()
                    .map(|m| format!(" on {m}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "{}{}{}{on} ({})",
                    running.indent,
                    format_args!("{:<STATUS_WIDTH$}", "running"),
                    running.label,
                    elapsed(running.minutes * MINUTE)
                ));
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        self.clear()?;
        for line in lines {
            writeln!(self.out, "{line}")?;
        }
        self.out.flush()
    }
}

impl<W: Write + Send> Sink for Text<W> {
    fn event(&mut self, event: &Event<'_>) {
        let _ = self.write(event);
    }

    fn wants_output(&self) -> bool {
        self.verbose
    }

    fn beat(&mut self, now: Timestamp) {
        let _ = Text::beat(self, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_for_people() {
        let rows = [
            (0, "0.0s"),
            (449_999_999, "0.4s"),
            (1_250_000_000, "1.3s"),
            (59_940_000_000, "59.9s"),
            (185_000_000_000, "3m05s"),
            (3_720_000_000_000, "1h02m"),
        ];
        for (nanos, want) in rows {
            assert_eq!(elapsed(nanos), want, "{nanos}");
        }
    }

    #[test]
    fn color_needs_a_terminal_and_no_no_color() {
        let rows = [
            (false, None, false),
            (true, None, true),
            (true, Some(""), true),
            (true, Some("1"), false),
            (false, Some("1"), false),
        ];
        for (terminal, no_color, color) in rows {
            let style = Style::detect(terminal, no_color.map(OsStr::new));
            assert_eq!(style.color, color, "{terminal} {no_color:?}");
            assert_eq!(style.terminal, terminal);
        }
    }
}

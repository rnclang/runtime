//! The sink for a person (design/runtime.md, section 9).
//!
//! It writes, on standard error by default:
//!
//! - one line for each step that has a title, when it ends: its status
//!   (`ok`, `changed`, `skipped`, `failed`), the title, and the duration if
//!   it is above one second. A step whose guard is false has no title,
//!   because the title is evaluated after the guard (execution.md, section
//!   2); it is only counted;
//! - the text of `message`, as it is;
//! - for a failed step, a block with the code, the position, the message and
//!   the end of the standard error of a process;
//! - for an error inside a module, the module invocations that led to it;
//! - at the end of a run, each handler that was notified and did not run,
//!   with its name, its position and its machine;
//! - a last line that counts the steps by status and gives the duration;
//! - with `--verbose`, the output of processes while they run, as it is.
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

use super::{Event, Position, RunError, RunStatus, Sink, StepInfo};
use crate::value::Value;

/// How many lines of the standard error a failure block shows.
const STDERR_LINES: usize = 10;

/// The width of the status column.
const STATUS_WIDTH: usize = 8;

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
    Skipped,
    Failed,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Changed => "changed",
            Status::Skipped => "skipped",
            Status::Failed => "failed",
        }
    }

    fn color(self) -> &'static str {
        match self {
            Status::Ok => "32",
            Status::Changed => "33",
            Status::Skipped => "36",
            Status::Failed => "1;31",
        }
    }

    fn of(result: &Value) -> Status {
        let field = |name| result.as_record().and_then(|r| r.field(name).cloned());
        match field("status").as_ref().and_then(Value::as_str) {
            Some("skipped") => Status::Skipped,
            Some("failed") => Status::Failed,
            _ if field("changed") == Some(Value::TRUE) => Status::Changed,
            _ => Status::Ok,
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

/// The sink for a person.
pub struct Text<W: Write + Send> {
    out: W,
    style: Style,
    /// A running step is shown on the last line, without a line end.
    pending: bool,
    counts: [u64; 4],
    /// The failure that a block already showed: its code and position.
    shown: Option<(String, Position)>,
    /// The output of processes is shown.
    verbose: bool,
    /// The output of a process ended without a line end.
    open_line: bool,
    /// The handlers that did not run: name, position and machine.
    handlers: Vec<(String, Position, String)>,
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
            counts: [0; 4],
            shown: None,
            verbose: false,
            open_line: false,
            handlers: Vec::new(),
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
        step: &StepInfo<'_>,
        attempt: u32,
        args: &[(&str, Value)],
    ) -> io::Result<()> {
        self.clear()?;
        let indent = "  ".repeat(step.depth);
        if step.operation == "message" {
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

    fn finished(
        &mut self,
        step: &StepInfo<'_>,
        result: &Value,
        error_at: Option<&Position>,
    ) -> io::Result<()> {
        self.clear()?;
        let status = Status::of(result);
        self.counts[status as usize] += 1;
        let indent = "  ".repeat(step.depth);
        let field = |name| result.as_record().and_then(|r| r.field(name).cloned());
        let duration = field("duration")
            .as_ref()
            .and_then(Value::as_duration)
            .unwrap_or(0);
        let failed = matches!(status, Status::Failed);
        let label = match step.title {
            Some(d) => d,
            None if failed => step.operation,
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
            let error = field("error");
            let error = error.as_ref().and_then(Value::as_record);
            let text = |name| {
                error
                    .and_then(|e| e.field(name).and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default()
            };
            let (code, name, message) = (text("code"), text("name"), text("message"));
            let stderr = field("stderr");
            let at = error_at.unwrap_or(step.at);
            self.block(&indent, &code, &name, Some(at), &message, stderr.as_ref())?;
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
        stderr: Option<&Value>,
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
        let stderr = stderr.and_then(Value::as_str).unwrap_or_default();
        let lines: Vec<&str> = stderr.lines().collect();
        if !lines.is_empty() {
            writeln!(self.out, "{inner}stderr:")?;
            let skip = lines.len().saturating_sub(STDERR_LINES);
            if skip > 0 {
                writeln!(self.out, "{inner}  ... {skip} lines before")?;
            }
            for line in &lines[skip..] {
                writeln!(self.out, "{inner}  {line}")?;
            }
        }
        Ok(())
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
            if !same {
                let word = self.paint(Status::Failed.color(), "error");
                writeln!(self.out, "{word}")?;
                self.block("", &code, e.code.name(), e.at.as_ref(), &e.message, None)?;
            }
            for frame in &e.frames {
                writeln!(self.out, "  in the module invoked at {frame}")?;
            }
        }
        for (name, at, machine) in std::mem::take(&mut self.handlers) {
            let word = self.paint(Status::Changed.color(), "pending");
            writeln!(self.out, "{word} handler {name} at {at} on {machine}")?;
        }
        let [ok, changed, skipped, failed] = self.counts;
        let word = match status {
            RunStatus::Success => self.paint("1;32", "Success:"),
            RunStatus::Failed => self.paint("1;31", "Failed:"),
        };
        writeln!(
            self.out,
            "{word} {ok} ok, {changed} changed, {skipped} skipped, {failed} failed in {}",
            elapsed(duration)
        )?;
        self.out.flush()
    }

    fn write(&mut self, event: &Event<'_>) -> io::Result<()> {
        match event {
            Event::Started {
                step,
                attempt,
                args,
                ..
            } => self.started(step, *attempt, args),
            Event::Finished {
                step,
                result,
                error_at,
                ..
            } => self.finished(step, result, *error_at),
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
            Event::Waiting { .. } | Event::Opening { .. } | Event::Closed { .. } => Ok(()),
        }
    }
}

impl<W: Write + Send> Sink for Text<W> {
    fn event(&mut self, event: &Event<'_>) {
        let _ = self.write(event);
    }

    fn wants_output(&self) -> bool {
        self.verbose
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

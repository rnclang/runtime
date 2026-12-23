//! The report of a dry run for a person (dry-run.md, section 9.3).
//!
//! The first line names the tags of `--tags` and `--skip-tags`, if the run
//! has them. Then it holds, in the order of the events:
//!
//! - each step in the state planned or unknown: its state, its position,
//!   its operation, its machine, its title and its `changed`;
//! - under a step, the diff of each `file` in the unified format. Content
//!   that is not text, or that is larger than [`DIFF_LIMIT`], is shown as
//!   its size and its SHA-256 in the place of a diff;
//! - under a planned operation that is a module, such as
//!   `package.upgrade`, its output: a line for each field that is not
//!   empty. A list that does not fit on a line has a line for each element,
//!   and without `--verbose` it ends after [`ELEMENTS`] of them. An unknown
//!   value and one that is not public say so;
//! - under a step, the failure that the dry run let pass, with its code;
//! - each handler that may run. A handler that would run is there as its
//!   steps;
//! - a last line that counts the planned operations and the unknown steps.
//!
//! The report collects its text while the run goes on, and the tool writes
//! it to standard output at the end (tool.md, section "Dry run"). The
//! progress goes to standard error, so the two do not mix. No content that
//! is not public gets here: the engine gives it no diff, and redacts it in
//! the result.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use super::{DryEnd, Event, Sink, StepInfo, StepState, unified};
use crate::engine::Diff;
use crate::engine::tags::TagOptions;
use crate::message::REDACTED;
use crate::ops;
use crate::value::{Kind, Value, notation};

/// The size in bytes above which a content has no unified diff: 1 MiB.
pub const DIFF_LIMIT: usize = 1 << 20;

/// How many elements of a long list the report shows without `--verbose`.
pub const ELEMENTS: usize = 20;

/// The number of characters above which a list of an output has a line for
/// each element.
const WIDTH: usize = 80;

/// The sink that collects the report.
#[derive(Debug, Default)]
pub struct Report {
    text: String,
    planned: u64,
    unknown: u64,
    /// Long lists are shown whole.
    verbose: bool,
}

impl Report {
    /// The report of a dry run with the selection `tags`, before its steps.
    pub fn new(tags: &TagOptions) -> Report {
        let mut report = Report::default();
        let given = [("--tags", &tags.tags), ("--skip-tags", &tags.skip_tags)];
        let given: Vec<String> = given
            .iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(option, names)| format!("{option}={}", names.join(",")))
            .collect();
        if !given.is_empty() {
            let _ = writeln!(report.text, "Selection: {}", given.join(" "));
        }
        report
    }

    /// The same report, with every element of a long list or not: the option
    /// `--verbose`.
    #[must_use]
    pub fn verbose(mut self, on: bool) -> Report {
        self.verbose = on;
        self
    }

    /// The text of the report, with its last line.
    pub fn finish(mut self) -> String {
        let count = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let _ = writeln!(
            self.text,
            "Dry run: {} planned, {} unknown",
            count(self.planned, "operation"),
            count(self.unknown, "step")
        );
        self.text
    }

    fn step(&mut self, state: StepState, step: &StepInfo<'_>, result: &Value, dry: &DryEnd<'_>) {
        match state {
            // A group and a module invocation are planned by their steps.
            StepState::Planned if step.group || step.module.is_some() => {}
            StepState::Planned => self.planned += 1,
            StepState::Unknown => self.unknown += 1,
        }
        let out = &mut self.text;
        let _ = write!(out, "{:<8}{} ", state.as_str(), step.at);
        if let Some(name) = dry.handler {
            let _ = writeln!(out, "handler {name}: may run");
            return;
        }
        out.push_str(step.operation);
        match (step.key, step.index) {
            (Some(key), _) => {
                let _ = write!(out, "[{}]", notation::write(key));
            }
            (None, Some(index)) => {
                let _ = write!(out, "[{index}]");
            }
            (None, None) => {}
        }
        if let Some(machine) = step.machine {
            let _ = write!(out, " on {machine}");
        }
        if let Some(title) = step.title {
            let _ = write!(out, ": {title}");
        }
        let _ = writeln!(out, " (changed: {})", changed(result));
        for d in dry.diff.into_iter().chain(dry.diffs) {
            d.write(out);
        }
        if step.composed
            && let Some(v) = result.as_record().and_then(|r| r.field("output"))
        {
            output(out, v, self.verbose);
        }
        if let Some(failure) = dry.failure {
            let _ = writeln!(
                out,
                "  fails without the work that was left out: {} {}",
                failure.code,
                failure.code.name()
            );
            for line in failure.message.lines() {
                let _ = writeln!(out, "    {line}");
            }
            if let Some(inside) = &failure.inside {
                let _ = writeln!(out, "    inside the operation at {inside}");
            }
        }
    }
}

impl Sink for Report {
    fn event(&mut self, event: &Event<'_>) {
        if let Event::Finished {
            step, result, dry, ..
        } = event
            && let Some(state) = dry.state
            && !step.wrapper
        {
            self.step(state, step, result, dry);
        }
    }
}

/// The field `changed` of a result, for a person. A step in the state
/// unknown has a result that is unknown as a whole.
fn changed(result: &Value) -> String {
    let field = result.as_record().and_then(|r| r.field("changed"));
    match field {
        Some(v) if v.kind() != Kind::Unknown => notation::write(v),
        _ => "unknown".to_owned(),
    }
}

/// The output of an operation that is a module, indented under its step. An
/// output that is no record has one line with the name `output`.
fn output(out: &mut String, value: &Value, whole: bool) {
    match value.as_record() {
        Some(record) => {
            for (name, field) in record.present() {
                entry(out, name, field, whole);
            }
        }
        None => entry(out, "output", value, whole),
    }
}

/// A field of an output, if it is not empty.
fn entry(out: &mut String, name: &str, value: &Value, whole: bool) {
    let line = shown(value);
    if value.is_missing() || matches!(line.as_str(), "null" | "[]" | "{}" | "\"\"") {
        return;
    }
    let elements = match value.as_list() {
        Some(elements) if line.chars().count() > WIDTH => elements,
        _ => {
            let _ = writeln!(out, "  {name}: {line}");
            return;
        }
    };
    let _ = writeln!(out, "  {name}:");
    let count = if whole { elements.len() } else { ELEMENTS };
    for element in elements.iter().take(count) {
        let _ = writeln!(out, "    {}", shown(element));
    }
    if elements.len() > count {
        let left = elements.len() - count;
        let _ = writeln!(out, "    and {left} more, which --verbose shows");
    }
}

/// A value for a person, on one line, as a scenario writes it.
fn shown(value: &Value) -> String {
    let mut parts = Vec::new();
    let (open, close) = match value.kind() {
        Kind::List => {
            parts.extend(value.as_list().unwrap_or_default().iter().map(shown));
            ('[', ']')
        }
        Kind::Record => {
            for (name, v) in value.as_record().expect("a record").present() {
                parts.push(format!("{name}: {}", shown(v)));
            }
            ('{', '}')
        }
        Kind::Map => {
            for (key, v) in value.as_map().expect("a map").iter() {
                parts.push(format!(
                    "{}: {}",
                    notation::write(&Value::str(key)),
                    shown(v)
                ));
            }
            ('{', '}')
        }
        Kind::Unknown => return "unknown".to_owned(),
        Kind::NotKept => return REDACTED.to_owned(),
        Kind::Float | Kind::Duration | Kind::Datetime => {
            return ops::text(value).unwrap_or_default();
        }
        _ => return notation::write(value),
    };
    format!("{open}{}{close}", parts.join(", "))
}

/// The difference of a file, each line indented under its step. Only
/// [`Diff`] names this function.
pub(crate) fn diff(out: &mut String, d: &Diff) {
    let large = |content: &[u8]| content.len() > DIFF_LIMIT;
    let text = match d.texts() {
        Some((before, after)) if !d.before.as_deref().is_some_and(large) && !large(&d.after) => {
            let hunks = unified::hunks(before.unwrap_or_default(), after);
            format!("--- {}\n+++ {}\n{hunks}", name(d), d.path)
        }
        _ => format!(
            "--- {}{}\n+++ {}{}\n",
            name(d),
            d.before.as_deref().map(digest).unwrap_or_default(),
            d.path,
            digest(&d.after)
        ),
    };
    // A carriage return is part of a line, so that a change of the line ends
    // shows.
    for line in text.split_terminator('\n') {
        let _ = writeln!(out, "  {line}");
    }
}

/// The name of the old side: a run creates a file that does not exist.
fn name(d: &Diff) -> &str {
    if d.before.is_some() {
        &d.path
    } else {
        "/dev/null"
    }
}

/// The size and the SHA-256 of a content that has no unified diff.
fn digest(content: &[u8]) -> String {
    let mut text = format!(" {} bytes, SHA-256 ", content.len());
    for b in Sha256::digest(content) {
        let _ = write!(text, "{b:02x}");
    }
    text
}

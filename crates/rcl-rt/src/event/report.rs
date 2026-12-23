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
//! - under a step, the failure that the dry run let pass, with its code;
//! - each handler that may run. A handler that would run is there as its
//!   steps;
//! - a last line that counts the planned operations and the unknown steps.
//!
//! The report collects its text while the run goes on, and the tool writes
//! it to standard output at the end (tool.md, section "Dry run"). The
//! progress goes to standard error, so the two do not mix. No content that
//! is not public gets here: the engine gives it no diff.

use std::fmt::Write;

use sha2::{Digest, Sha256};

use super::{DryEnd, Event, Sink, StepInfo, StepState, unified};
use crate::engine::Diff;
use crate::engine::tags::TagOptions;
use crate::value::{Kind, Value, notation};

/// The size in bytes above which a content has no unified diff: 1 MiB.
pub const DIFF_LIMIT: usize = 1 << 20;

/// The sink that collects the report.
#[derive(Debug, Default)]
pub struct Report {
    text: String,
    planned: u64,
    unknown: u64,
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

//! The sink of JSON lines: the event stream of events.md, version 1.
//!
//! Each event is one JSON object on one line, followed by a line feed. A
//! value of the scenario is written in the notation of values.md, section
//! 16, so a value that is not kept is `{"$redacted": true}`. The tool
//! selects this sink with `--events json` (tool.md, "What a tool writes"):
//! the stream then takes the place of the progress, and the error of a
//! failed run is its last event.
//!
//! An error of the output is ignored, as for the progress: the stream never
//! ends a run.

use std::io::{self, Write};

use super::{
    Around, DryEnd, Event, FailedProcess, Managed, Outcome, Position, RunError, Sink, StepInfo,
    inside, process,
};
use crate::clock::Timestamp;
use crate::engine::Diff;
use crate::engine::tags::TagOptions;
use crate::value::{Kind, Value, format_datetime, format_duration, json, notation};

/// The version of the format of the stream.
pub const VERSION: u32 = 1;

/// The sink of JSON lines.
pub struct Json<W: Write + Send> {
    out: W,
    /// The output of processes is reported as `output` events.
    verbose: bool,
    /// The selection of the run, for the event `end`.
    tags: TagOptions,
}

impl<W: Write + Send> Json<W> {
    /// A sink that writes to `out`.
    pub fn new(out: W) -> Json<W> {
        Json {
            out,
            verbose: false,
            tags: TagOptions::default(),
        }
    }

    /// The same sink, reporting the output of processes or not: the
    /// option `--verbose`.
    #[must_use]
    pub fn verbose(mut self, on: bool) -> Json<W> {
        self.verbose = on;
        self
    }

    /// The same sink for a run with the selection `tags`, which the event
    /// `end` names.
    #[must_use]
    pub fn tags(mut self, tags: TagOptions) -> Json<W> {
        self.tags = tags;
        self
    }

    /// The output.
    pub fn into_inner(self) -> W {
        self.out
    }
}

impl<W: Write + Send> Sink for Json<W> {
    fn event(&mut self, event: &Event<'_>) {
        // The stream has no event for these (events.md, section 2).
        if matches!(event, Event::Hosts { .. } | Event::Detail { .. }) {
            return;
        }
        let mut text = line(event, &self.tags);
        text.push('\n');
        let _ = self
            .out
            .write_all(text.as_bytes())
            .and_then(|()| self.out.flush());
    }

    fn wants_output(&self) -> bool {
        self.verbose
    }
}

/// The time of an event: RFC 3339 in UTC, with microseconds.
pub(super) fn time(t: Timestamp) -> String {
    let base = format_datetime(t.secs, 0);
    let base = base.strip_suffix('Z').unwrap_or(&base);
    format!("{base}.{:06}Z", t.nanos / 1000)
}

/// An object written key by key.
pub(crate) struct Object {
    text: String,
}

impl Object {
    pub(crate) fn new() -> Object {
        Object {
            text: String::from("{"),
        }
    }

    pub(super) fn key(&mut self, key: &str) -> &mut String {
        if self.text.len() > 1 {
            self.text.push(',');
        }
        json::write_str(&mut self.text, key);
        self.text.push(':');
        &mut self.text
    }

    pub(crate) fn str(&mut self, key: &str, value: &str) {
        let out = self.key(key);
        json::write_str(out, value);
    }

    pub(crate) fn raw(&mut self, key: &str, value: &str) {
        self.key(key).push_str(value);
    }

    /// The fields `tags` and `skipTags` of a run with a selection.
    pub(super) fn tags(&mut self, tags: &TagOptions) {
        for (key, names) in [("tags", &tags.tags), ("skipTags", &tags.skip_tags)] {
            if !names.is_empty() {
                self.strs(key, names);
            }
        }
    }

    /// A list of texts.
    pub(crate) fn strs(&mut self, key: &str, texts: &[String]) {
        let out = self.key(key);
        out.push('[');
        for (i, text) in texts.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::write_str(out, text);
        }
        out.push(']');
    }

    pub(crate) fn end(mut self) -> String {
        self.text.push('}');
        self.text
    }
}

/// The common fields of events.md, section 2.
fn head(kind: &str, t: Timestamp, at: Option<&Position>) -> Object {
    let mut o = Object::new();
    o.raw("version", &VERSION.to_string());
    o.str("event", kind);
    o.str("time", &time(t));
    if let Some(at) = at {
        o.str("at", &at.to_string());
    }
    o
}

/// The start of an event of a step.
fn of_step(kind: &str, t: Timestamp, s: &StepInfo<'_>, attempt: u32) -> Object {
    let mut o = head(kind, t, None);
    step(&mut o, s, attempt);
    o
}

/// The field `path` (events.md, section 2), which is absent if nothing is
/// around the step.
fn path(o: &mut Object, path: &[Around]) {
    if path.is_empty() {
        return;
    }
    let entries: Vec<String> = path.iter().map(entry).collect();
    o.raw("path", &format!("[{}]", entries.join(",")));
}

fn entry(around: &Around) -> String {
    let mut o = Object::new();
    o.str("at", &around.at.to_string());
    iteration(&mut o, around.index, around.key.as_ref());
    if let Some(attempt) = around.attempt {
        o.raw("attempt", &attempt.to_string());
    }
    o.end()
}

/// The fields of an iteration.
fn iteration(o: &mut Object, index: Option<usize>, key: Option<&Value>) {
    if let Some(index) = index {
        o.raw("index", &index.to_string());
    }
    if let Some(key) = key {
        notation::write_to(o.key("key"), key);
    }
}

/// The fields of a step, events.md, section 3, from `at`.
pub(super) fn step(o: &mut Object, step: &StepInfo<'_>, attempt: u32) {
    o.str("at", &step.at.to_string());
    path(o, step.path);
    o.raw("depth", &step.depth().to_string());
    if !step.operation.is_empty() {
        o.str("operation", step.operation);
    }
    if let Some(module) = step.module {
        o.str("module", module);
    }
    if step.group {
        o.raw("group", "true");
    }
    if let Some(title) = step.title {
        o.str("title", title);
    }
    iteration(o, step.index, step.key);
    // A step that was skipped, or that failed before its operation
    // started, made no try.
    if attempt > 0 {
        o.raw("attempt", &attempt.to_string());
    }
    if let Some(machine) = step.machine {
        o.str("machine", machine);
    }
}

/// The result of a step. `error` of an operation that is a module also has
/// the place inside it and the process that failed there, which belong to
/// the event and not to the result (events.md, section 3).
fn result(out: &mut String, step: &StepInfo<'_>, result: &Value, error: Option<&RunError>) {
    let (Some(inside), Some(record)) = (inside(step, error), result.as_record()) else {
        return notation::write_to(out, result);
    };
    let mut o = Object::new();
    for (name, value) in record.present() {
        let out = o.key(name);
        notation::write_to(out, value);
        if name == "error" && value.kind() == Kind::Record {
            out.pop();
            out.push_str(",\"inside\":");
            json::write_str(out, &inside.to_string());
            if let Some(process) = process(step, error) {
                out.push_str(",\"process\":");
                out.push_str(&failed_process(process));
            }
            out.push('}');
        }
    }
    out.push_str(&o.end());
}

/// The field `process` of the error of an operation that is a module.
fn failed_process(process: &FailedProcess) -> String {
    let mut o = Object::new();
    if let Some(machine) = &process.machine {
        o.str("machine", machine);
    }
    for (name, value) in [
        ("cmd", &process.cmd),
        ("exitCode", &process.exit_code),
        ("stdout", &process.stdout),
        ("stderr", &process.stderr),
    ] {
        if !value.is_missing() {
            notation::write_to(o.key(name), value);
        }
    }
    o.end()
}

/// The fields of the outcome of a host (events.md, section 8), as in the
/// line of the record.
pub(super) fn host(o: &mut Object, name: &str, outcome: Outcome, error: Option<&RunError>) {
    o.str("name", name);
    o.str("outcome", outcome.as_str());
    if let Some(e) = error {
        let mut code = Object::new();
        code.str("code", &e.code.to_string());
        o.raw("error", &code.end());
    }
}

/// The field `diff` of a dry run, or an element of `diffs` with its `path`.
/// `None` for content that is not text, which has no diff (operations.md,
/// section 4.5).
fn diff(diff: &Diff, path: bool) -> Option<String> {
    let (before, after) = diff.texts()?;
    let mut o = Object::new();
    if path {
        o.str("path", &diff.path);
    }
    match before {
        Some(before) => o.str("before", before),
        None => o.raw("before", "null"),
    }
    o.str("after", after);
    Some(o.end())
}

/// What a dry run adds to the event `finished` (dry-run.md, section 9.1).
fn dry_end(o: &mut Object, dry: &DryEnd<'_>) {
    if let Some(state) = dry.state {
        o.str("state", state.as_str());
    }
    if let Some(d) = dry.diff.and_then(|d| diff(d, false)) {
        o.raw("diff", &d);
    }
    let diffs: Vec<String> = dry.diffs.iter().filter_map(|d| diff(d, true)).collect();
    if !diffs.is_empty() {
        o.raw("diffs", &format!("[{}]", diffs.join(",")));
    }
    if let Some(failure) = dry.failure {
        o.raw("failure", &failed(failure).end());
    }
    if let Some(handler) = dry.handler {
        o.str("handler", handler);
    }
}

/// The field `failure` of a dry run and the start of the error of a run:
/// `code`, `message`, `at` and `inside`.
fn failed(e: &RunError) -> Object {
    let mut o = Object::new();
    o.str("code", &e.code.to_string());
    o.str("message", &e.message);
    if let Some(at) = &e.at {
        o.str("at", &at.to_string());
    }
    if let Some(inside) = &e.inside {
        o.str("inside", &inside.to_string());
    }
    o
}

/// The error of the event `end` and of the last line of a record: the
/// fields of [`failed`], and `frames` for a failure inside a module.
pub(super) fn error(e: &RunError) -> String {
    let mut o = failed(e);
    if !e.frames.is_empty() {
        let out = o.key("frames");
        for (i, frame) in e.frames.iter().enumerate() {
            out.push(if i == 0 { '[' } else { ',' });
            json::write_str(out, &frame.to_string());
        }
        out.push(']');
    }
    o.end()
}

/// One object of the field `manages`.
fn managed(thing: &Managed<'_>) -> String {
    let mut o = Object::new();
    o.str("kind", thing.kind);
    let out = o.key("key");
    out.push('[');
    for (i, value) in thing.key.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        notation::write_to(out, value);
    }
    out.push(']');
    if thing.part {
        o.raw("part", "true");
    }
    o.end()
}

/// The line of one event, without its line feed.
fn line(event: &Event<'_>, tags: &TagOptions) -> String {
    match event {
        Event::Started {
            time,
            step: s,
            attempt,
            args,
            manages,
        } => {
            let mut o = of_step("started", *time, s, *attempt);
            // A group has no arguments.
            if !s.group {
                let mut map = Object::new();
                for (name, value) in args.iter() {
                    notation::write_to(map.key(name), value);
                }
                o.raw("args", &map.end());
            }
            if !manages.is_empty() {
                let out = o.key("manages");
                for (i, thing) in manages.iter().enumerate() {
                    out.push(if i == 0 { '[' } else { ',' });
                    out.push_str(&managed(thing));
                }
                out.push(']');
            }
            o.end()
        }
        Event::Waiting {
            time,
            step: s,
            attempt,
            wait,
            session,
            remaining,
        } => {
            let mut o = of_step("waiting", *time, s, *attempt);
            o.str("wait", &format_duration(*wait));
            if let Some(session) = session {
                o.str("session", session);
            }
            if let Some(remaining) = remaining {
                o.str("remaining", &format_duration(*remaining));
            }
            o.end()
        }
        Event::Queued {
            time,
            step: s,
            limit,
        } => {
            let mut o = of_step("queued", *time, s, 0);
            o.raw("limit", &limit.to_string());
            o.end()
        }
        Event::Output {
            time,
            step: s,
            attempt,
            stream,
            text,
        } => {
            let mut o = of_step("output", *time, s, *attempt);
            o.str("stream", stream.as_str());
            o.str("text", text);
            o.end()
        }
        Event::Finished {
            time,
            step: s,
            attempt,
            result: value,
            dry,
            error,
        } => {
            let mut o = of_step("finished", *time, s, *attempt);
            result(o.key("result"), s, value, *error);
            dry_end(&mut o, dry);
            o.end()
        }
        Event::Opening {
            time,
            at,
            path: around,
            session,
            machine,
        } => {
            let mut o = head("opening", *time, Some(at));
            path(&mut o, around);
            o.str("session", session);
            o.str("machine", machine);
            o.end()
        }
        Event::Closed {
            time,
            session,
            machine,
            error,
        } => {
            let mut o = head("closed", *time, None);
            o.str("session", session);
            o.str("machine", machine);
            if let Some(message) = error {
                let mut e = Object::new();
                e.str("message", message);
                o.raw("error", &e.end());
            }
            o.end()
        }
        Event::Handler {
            time,
            at,
            path: around,
            name,
            state,
            machine,
        } => {
            let mut o = head("handler", *time, Some(at));
            path(&mut o, around);
            o.str("name", name);
            o.str("state", state);
            o.str("machine", machine);
            o.end()
        }
        Event::Host {
            time,
            name,
            outcome,
            error,
        } => {
            let mut o = head("host", *time, None);
            host(&mut o, name, *outcome, *error);
            o.end()
        }
        Event::Hosts { .. } | Event::Detail { .. } => String::new(),
        Event::Warning { time, message } | Event::Unwritten { time, message } => {
            let mut o = head("warning", *time, None);
            o.str("message", message);
            o.end()
        }
        Event::End {
            time,
            status,
            duration,
            error: e,
            left,
        } => {
            let mut o = head("end", *time, None);
            o.str("status", status.as_str());
            o.str("duration", &format_duration(*duration));
            if let Some(e) = e {
                o.raw("error", &error(e));
            }
            if let Some(left) = left {
                let mut counts = Object::new();
                counts.raw("planned", &left.planned.to_string());
                counts.raw("changed", &left.changed.to_string());
                counts.raw("unknown", &left.unknown.to_string());
                o.raw("left", &counts.end());
            }
            o.tags(tags);
            o.end()
        }
    }
}

/// The sink of JSON lines on standard error.
impl Json<io::Stderr> {
    /// The sink on standard error.
    pub fn stderr() -> Json<io::Stderr> {
        Json::new(io::stderr())
    }
}

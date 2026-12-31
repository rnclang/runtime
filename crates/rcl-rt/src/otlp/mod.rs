//! The export of a run to a collector of OpenTelemetry (otlp.md).
//!
//! [`Export`] is a sink before the one of the report. It passes every event
//! on, makes spans and log records of the events, and gives them to a lane
//! for each signal (`send`). At the end of the run it waits for the lanes
//! before it passes the event `end` on.

mod config;
mod encode;
mod send;

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

pub use config::{Config, PRIVATE};
use encode::{Attr, Attrs, Common, Moment, Record, Severity, Span};
use send::{Lane, Lost};

use crate::cli::Labels;
use crate::clock::{Clock, Timestamp};
use crate::engine::RunInfo;
use crate::engine::tags::TagOptions;
use crate::event::{Around, Event, Position, RunError, RunStatus, Sink, StepInfo, Stream};
use crate::message::{Shown, public};
use crate::value::{Value, format_duration, notation};

/// What the root span says about the run.
#[derive(Clone, Copy, Debug)]
pub struct Root<'a> {
    /// The id and the start time.
    pub run: &'a RunInfo,
    /// The path of the entry file, or another name of the program.
    pub entry: &'a str,
    /// Whether the run is a dry run.
    pub dry_run: bool,
    /// The selection of the run.
    pub tags: &'a TagOptions,
    /// What `--run-label` gave.
    pub labels: &'a Labels,
}

/// A step: the positions around it and its own, each with the place of an
/// iteration.
type Key = Vec<(Position, Option<usize>)>;

/// The sink of the export.
pub struct Export<'a> {
    sink: &'a mut dyn Sink,
    clock: &'a dyn Clock,
    spans: Option<Lane<Span>>,
    logs: Option<Lane<Record>>,
    /// How long the end of the run waits for each lane.
    wait: Duration,
    ids: Ids,
    root: Span,
    /// The steps that have started and not ended.
    open: HashMap<Key, Span>,
    /// The requests to cancel the run that came before it was over.
    requests: Option<u64>,
}

impl<'a> Export<'a> {
    /// The export of a run whose report goes to `sink`. A new cancellation on
    /// `clock` ends the wait for the collector.
    pub fn start(
        sink: &'a mut dyn Sink,
        clock: &'a dyn Clock,
        config: Config,
        root: &Root<'_>,
    ) -> Export<'a> {
        let mut ids = Ids::new(&root.run.id);
        let own = config::hex::<16>(&root.run.id.replace('-', "")).filter(|id| *id != [0; 16]);
        let trace = match &config.parent {
            Some(parent) => parent.trace,
            None => own.unwrap_or_else(|| {
                let (a, b) = (ids.next(), ids.next());
                std::array::from_fn(|i| if i < 8 { a[i] } else { b[i - 8] })
            }),
        };
        let common = Common {
            trace,
            resource: config.resource,
        };
        let mut attrs: Attrs = vec![("runcil.run.id".into(), Attr::Str(root.run.id.clone()))];
        if root.dry_run {
            attrs.push(("runcil.dry_run".into(), Attr::Bool(true)));
        }
        for (name, tags) in [
            ("runcil.tags", &root.tags.tags),
            ("runcil.skip_tags", &root.tags.skip_tags),
        ] {
            if !tags.is_empty() {
                attrs.push((name.into(), Attr::List(tags.clone())));
            }
        }
        for (key, value) in root.labels {
            let name = format!("runcil.label.{key}");
            attrs.push((name.into(), Attr::Str(value.clone())));
        }
        let start = nanos(root.run.started);
        let entry = root.entry.rsplit('/').next().unwrap_or(root.entry);
        let targets = [&config.traces, &config.logs];
        let wait = targets.into_iter().flatten().map(|t| t.timeout).max();
        Export {
            sink,
            clock,
            wait: wait.unwrap_or_default(),
            root: Span {
                id: ids.next(),
                parent: config.parent.as_ref().map(|p| p.span),
                remote: config.parent.is_some(),
                state: config.parent.map(|p| p.state).unwrap_or_default(),
                name: entry.to_owned(),
                start,
                end: start,
                attrs,
                events: Vec::new(),
                error: None,
            },
            spans: config.traces.map(|t| Lane::start(t, common.clone())),
            logs: config.logs.map(|t| Lane::start(t, common)),
            ids,
            open: HashMap::new(),
            requests: None,
        }
    }

    /// The span of the innermost step of `path` that has not ended, or the
    /// root.
    fn around(&mut self, path: &[Around]) -> &mut Span {
        let mut key = around(path);
        while !key.is_empty() && !self.open.contains_key(&key) {
            key.pop();
        }
        self.open.get_mut(&key).unwrap_or(&mut self.root)
    }

    /// The span of a step, or the one around it if the step has none.
    fn of(&mut self, step: &StepInfo<'_>) -> &mut Span {
        let key = key(step);
        if self.open.contains_key(&key) {
            return self.open.get_mut(&key).expect("an open span");
        }
        self.around(step.path)
    }

    /// The span of a step that starts at `time`.
    fn begin(&mut self, time: Timestamp, step: &StepInfo<'_>) -> Span {
        let mut attrs: Attrs = vec![(
            "runcil.operation".into(),
            Attr::Str(step.operation.to_owned()),
        )];
        let texts = [
            ("runcil.module", step.module),
            ("runcil.host", step.host),
            ("runcil.machine", step.machine),
        ];
        attrs.extend(
            texts
                .into_iter()
                .filter_map(|(name, text)| Some((name.into(), Attr::Str(text?.to_owned())))),
        );
        if let Some(index) = step.index {
            attrs.push(("runcil.index".into(), number(index)));
        }
        if let Some(key) = step.key.filter(|key| shown(key)) {
            attrs.push(("runcil.key".into(), Attr::Str(notation::write(key))));
        }
        attrs.push(("code.file.path".into(), Attr::Str(step.at.file.to_string())));
        attrs.push(("code.line.number".into(), Attr::Int(step.at.line.into())));
        attrs.push((
            "code.column.number".into(),
            Attr::Int(step.at.column.into()),
        ));
        let parent = self.around(step.path);
        let (parent, start) = (parent.id, nanos(time).max(parent.start));
        Span {
            id: self.ids.next(),
            parent: Some(parent),
            remote: false,
            state: self.root.state.clone(),
            name: step.title.unwrap_or(step.operation).to_owned(),
            start,
            end: start,
            attrs,
            events: Vec::new(),
            error: None,
        }
    }

    fn finish(&mut self, span: Span) {
        if let Some(lane) = &self.spans {
            lane.put(span);
        }
    }

    fn log(&self, time: Timestamp, severity: Severity, body: &str, attrs: Attrs, span: [u8; 8]) {
        if let Some(lane) = &self.logs {
            lane.put(Record {
                time: nanos(time),
                severity,
                body: body.to_owned(),
                attrs,
                span,
            });
        }
    }

    fn started(
        &mut self,
        time: Timestamp,
        step: &StepInfo<'_>,
        attempt: u32,
        args: &[(&str, Value)],
    ) {
        let key = key(step);
        match self.open.get_mut(&key) {
            Some(span) => span.events.push(Moment {
                time: nanos(time),
                name: "runcil.attempt",
                attrs: vec![("runcil.attempt".into(), Attr::Int(attempt.into()))],
            }),
            None => {
                let span = self.begin(time, step);
                self.open.insert(key, span);
            }
        }
        if step.operation == "message" && step.module.is_none() {
            let text = args.iter().find(|(name, _)| *name == "text");
            if let Some(text) = text.and_then(|(_, value)| value.as_str()) {
                let span = self.of(step).id;
                self.log(time, Severity::Info, text, Vec::new(), span);
            }
        }
    }

    fn ended(
        &mut self,
        time: Timestamp,
        step: &StepInfo<'_>,
        attempt: u32,
        result: &Value,
        state: Option<&'static str>,
    ) {
        let field = |name| result.as_record().and_then(|r| r.field(name));
        let status = field("status").and_then(Value::as_str);
        let mut span = match self.open.remove(&key(step)) {
            Some(span) => span,
            None if status == Some("skipped") && state.is_none() => return,
            // A step that failed before its start, or that a dry run leaves
            // out.
            None => self.begin(time, step),
        };
        span.end = nanos(time).max(span.start);
        if let Some(status) = status {
            span.attrs
                .push(("runcil.status".into(), Attr::Str(status.to_owned())));
        }
        if let Some(changed) = field("changed").and_then(Value::as_bool) {
            span.attrs
                .push(("runcil.changed".into(), Attr::Bool(changed)));
        }
        if attempt > 1 {
            span.attrs
                .push(("runcil.attempts".into(), Attr::Int(attempt.into())));
        }
        if let Some(state) = state {
            span.attrs
                .push(("runcil.state".into(), Attr::Str(state.to_owned())));
        }
        if status == Some("failed") {
            let error = field("error").and_then(Value::as_record);
            let text = |name| {
                let value = error.and_then(|e| e.field(name)).and_then(Value::as_str);
                value.map(str::to_owned)
            };
            if let Some(code) = text("code") {
                span.attrs.push(("error.type".into(), Attr::Str(code)));
            }
            span.error = Some(text("message").unwrap_or_default());
        }
        self.finish(span);
    }

    /// Ends the root, sends what is left, and says what is lost.
    fn close(&mut self, time: Timestamp, status: RunStatus, error: Option<&RunError>) {
        let end = nanos(time).max(self.root.start);
        // Every step ends before the run.
        for (_, mut span) in std::mem::take(&mut self.open) {
            span.end = end.max(span.start);
            self.finish(span);
        }
        let mut root = self.root.clone();
        root.end = end;
        if status == RunStatus::Failed {
            root.error = Some(error.map(|e| e.message.to_string()).unwrap_or_default());
        }
        if let Some(error) = error {
            let code = ("error.type".into(), Attr::Str(error.code.to_string()));
            root.attrs.push(code.clone());
            self.log(time, Severity::Error, &error.message, vec![code], root.id);
        }
        self.finish(root);
        let until = Instant::now() + self.wait;
        // A signal that came during the run does not end this wait, and any
        // that came later does.
        let before = self.requests.unwrap_or_else(|| self.clock.requests());
        let stop = || self.clock.requests() != before;
        // Both lanes send at the same time.
        if let Some(lane) = &self.spans {
            lane.close(until);
        }
        if let Some(lane) = &self.logs {
            lane.close(until);
        }
        let lost = [
            self.spans.as_ref().map(|lane| part(lane, &stop)),
            self.logs.as_ref().map(|lane| part(lane, &stop)),
        ];
        let lost: Vec<_> = lost.into_iter().flatten().flatten().collect();
        if lost.is_empty() {
            return;
        }
        let what: Vec<&str> = lost.iter().map(|(what, _)| what.as_str()).collect();
        let what = what.join(" and ");
        let why = lost.iter().find_map(|(_, reason)| reason.as_deref());
        let why = why.unwrap_or("it did not answer in time");
        let text = format!("the collector of OpenTelemetry did not get {what}: {why}");
        let message = &Shown::from(public(text));
        self.sink.event(&Event::Warning { time, message });
    }
}

/// The number of the lost items of a lane with their noun, and the reason.
fn part<T: encode::Signal>(
    lane: &Lane<T>,
    stop: &dyn Fn() -> bool,
) -> Option<(String, Option<String>)> {
    let Lost { count, reason } = lane.finish(stop);
    (count > 0).then(|| (format!("{count} {}", T::noun(count)), reason))
}

impl Sink for Export<'_> {
    fn event(&mut self, event: &Event<'_>) {
        if let Event::End {
            time,
            status,
            error,
            ..
        } = event
        {
            self.close(*time, *status, *error);
        }
        self.sink.event(event);
        match event {
            Event::Started {
                time,
                step,
                attempt,
                args,
                ..
            } => self.started(*time, step, *attempt, args),
            Event::Output {
                time,
                step,
                stream,
                text,
                ..
            } => {
                let stream = match stream {
                    Stream::Stdout => "stdout",
                    Stream::Stderr => "stderr",
                };
                let attrs = vec![("log.iostream".into(), Attr::Str(stream.to_owned()))];
                let span = self.of(step).id;
                self.log(*time, Severity::Info, text, attrs, span);
            }
            Event::Waiting {
                time,
                step,
                wait,
                session,
                ..
            } => {
                let mut attrs = vec![("runcil.wait".into(), Attr::Str(format_duration(*wait)))];
                if let Some(session) = session {
                    attrs.push(("runcil.session".into(), Attr::Str((*session).to_owned())));
                }
                self.of(step).events.push(Moment {
                    time: nanos(*time),
                    name: "runcil.waiting",
                    attrs,
                });
            }
            Event::Queued { time, step, limit } => {
                let attrs = vec![("runcil.limit".into(), number(*limit))];
                self.of(step).events.push(Moment {
                    time: nanos(*time),
                    name: "runcil.queued",
                    attrs,
                });
            }
            // An event of a handler that may run belongs to no operation.
            Event::Finished { step, .. } if step.operation.is_empty() => {}
            Event::Finished {
                time,
                step,
                attempt,
                result,
                dry,
                ..
            } => {
                let state = dry.state.map(|state| state.as_str());
                self.ended(*time, step, *attempt, result, state);
            }
            Event::Opening {
                time,
                path,
                session,
                machine,
                ..
            } => self.around(path).events.push(Moment {
                time: nanos(*time),
                name: "runcil.opening",
                attrs: named(session, machine),
            }),
            Event::Closed {
                time,
                session,
                machine,
                error: Some(error),
            } => {
                let root = self.root.id;
                self.log(*time, Severity::Warn, error, named(session, machine), root);
            }
            Event::Warning { time, message } | Event::Unwritten { time, message } => {
                self.log(*time, Severity::Warn, message, Vec::new(), self.root.id);
            }
            Event::Handler { time, name, .. } => {
                let text = format!("the handler {name} was notified and did not run");
                self.log(*time, Severity::Warn, &text, Vec::new(), self.root.id);
            }
            _ => {}
        }
    }

    fn wants_output(&self) -> bool {
        self.sink.wants_output()
    }

    fn beat(&mut self, now: Timestamp) {
        self.sink.beat(now);
    }

    fn over(&mut self) {
        self.requests = Some(self.clock.requests());
    }
}

fn named(session: &str, machine: &str) -> Attrs {
    vec![
        ("runcil.session".into(), Attr::Str(session.to_owned())),
        ("runcil.machine".into(), Attr::Str(machine.to_owned())),
    ]
}

fn around(path: &[Around]) -> Key {
    path.iter().map(|a| (a.at.clone(), a.index)).collect()
}

fn key(step: &StepInfo<'_>) -> Key {
    let mut key = around(step.path);
    key.push((step.at.clone(), step.index));
    key
}

fn number(n: usize) -> Attr {
    Attr::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// Whether a key can be shown (secrets.md, section 7).
fn shown(key: &Value) -> bool {
    *key != Value::NOT_KEPT
}

fn nanos(time: Timestamp) -> u64 {
    let secs = u64::try_from(time.secs).unwrap_or(0);
    secs.saturating_mul(1_000_000_000)
        .saturating_add(time.nanos.into())
}

/// The ids of spans.
struct Ids(u64);

impl Ids {
    /// Ids that start at a random number. Without a source of randomness they
    /// come from the id of the run.
    fn new(run: &str) -> Ids {
        let mut seed = [0; 8];
        if crate::secure::random(&mut seed).is_ok() {
            return Ids(u64::from_le_bytes(seed));
        }
        let mut hasher = DefaultHasher::new();
        run.hash(&mut hasher);
        Ids(hasher.finish())
    }

    /// The next id, which is not zero (SplitMix64).
    fn next(&mut self) -> [u8; 8] {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)).max(1).to_be_bytes()
    }
}

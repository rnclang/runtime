//! The record of a run (tool.md, "The record of a run"): an audit log of
//! who ran what, how it ended and what it changed.
//!
//! A run appends JSON lines to a file of its own while it goes on, one
//! write for each line. The lines are then in the file if the program is
//! killed; the file is flushed to the disk once, after the last line. A
//! line holds no result and no output of an operation. The values come
//! from the events, where a value that is not public is redacted already.
//!
//! A failure to write is a warning and never ends or fails the run.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::json::{Object, error, host, step, time};
use super::{Event, RunError, RunStatus, Sink, StepInfo, inside};
use crate::cli::{Labels, exit};
use crate::clock::Timestamp;
use crate::engine::RunInfo;
use crate::engine::tags::TagOptions;
use crate::message::{Shown, public};
use crate::value::{Value, format_datetime, notation, parse_datetime};

/// The version of the format of the record.
const VERSION: u32 = 1;

const EXTENSION: &str = ".jsonl";

/// The files of the project that a program was built from, and the tool that
/// built it. The generator writes them into the table of the program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    /// The path of the entry file from the root of the project. Empty for
    /// a program whose generator does not give it.
    pub entry: String,
    /// The name and the version of the tool. Empty as `entry`.
    pub tool: String,
    /// The path of each file with the SHA-256 of its bytes.
    pub files: Vec<(String, [u8; 32])>,
}

impl Sources {
    /// The object `program` of a record and of a description.
    pub(crate) fn object(&self) -> String {
        let mut program = Object::new();
        if !self.entry.is_empty() {
            program.str("entry", &self.entry);
        }
        if !self.tool.is_empty() {
            program.str("tool", &self.tool);
        }
        let mut files = Object::new();
        for (path, digest) in &self.files {
            let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
            files.str(path, &hex);
        }
        program.raw("files", &files.end());
        program.end()
    }
}

/// What the first line of a record says.
#[derive(Clone, Copy, Debug)]
pub struct Start<'a> {
    /// The id and the start time.
    pub run: &'a RunInfo,
    /// The program.
    pub sources: &'a Sources,
    /// The values that the command line and the argument file gave, by the
    /// names of the parameters. A secret is not one of them.
    pub args: &'a [(&'a str, &'a Value)],
    /// What `--tags` and `--skip-tags` gave.
    pub tags: &'a TagOptions,
    /// What `--run-label` gave.
    pub labels: &'a Labels,
    /// The name or the id of the user that runs the program.
    pub user: &'a str,
    /// The host name of the machine that runs the program.
    pub machine: &'a str,
}

impl Start<'_> {
    fn line(&self) -> String {
        let mut o = Object::new();
        o.str("record", "start");
        o.raw("version", &VERSION.to_string());
        o.str("id", &self.run.id);
        o.str("started", &time(self.run.started));
        o.raw("program", &self.sources.object());
        let mut args = Object::new();
        for (name, value) in self.args {
            notation::write_to(args.key(name), value);
        }
        o.raw("args", &args.end());
        o.tags(self.tags);
        if !self.labels.is_empty() {
            let mut labels = Object::new();
            for (key, value) in self.labels {
                labels.str(key, value);
            }
            o.raw("labels", &labels.end());
        }
        o.str("user", self.user);
        o.str("machine", self.machine);
        o.end()
    }
}

/// The name of the file of a record: the start time in UTC and the id.
fn file_name(run: &RunInfo) -> String {
    let stamp: String = format_datetime(run.started.secs, 0)
        .chars()
        .filter(|c| !matches!(c, '-' | ':'))
        .collect();
    format!("{stamp}-{}{EXTENSION}", run.id)
}

/// The start time, in seconds since 1970, that the name of the file of a
/// record gives. `None` for a name of another form.
fn started(name: &str) -> Option<i64> {
    let (stamp, id) = name.strip_suffix(EXTENSION)?.split_once('-')?;
    let id_byte = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    if stamp.len() != 16
        || !stamp.is_ascii()
        || !(1..=64).contains(&id.len())
        || id.starts_with('-')
        || !id.bytes().all(id_byte)
    {
        return None;
    }
    let text = format!(
        "{}-{}-{}:{}:{}",
        &stamp[..4],
        &stamp[4..6],
        &stamp[6..11],
        &stamp[11..13],
        &stamp[13..]
    );
    parse_datetime(&text).map(|(secs, _)| secs)
}

/// The open file of a record.
struct Record {
    file: File,
    path: PathBuf,
}

impl Record {
    /// Creates the directory, the file and its first line. The error names
    /// the path and the reason.
    fn create(dir: &Path, start: &Start<'_>) -> Result<Record, String> {
        let fail = |path: &Path, e: io::Error| {
            format!(
                "the record of the run cannot be written: {}: {e}",
                path.display()
            )
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| fail(dir, e))?;
        let path = dir.join(file_name(start.run));
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| fail(&path, e))?;
        let mut record = Record { file, path };
        if let Err(e) = record.append(start.line()) {
            // A file without its first line is no record.
            let _ = fs::remove_file(&record.path);
            return Err(e);
        }
        Ok(record)
    }

    fn append(&mut self, mut line: String) -> Result<(), String> {
        line.push('\n');
        self.checked(|file| file.write_all(line.as_bytes()))
    }

    fn sync(&mut self) -> Result<(), String> {
        self.checked(|file| file.sync_all())
    }

    fn checked(&mut self, f: impl FnOnce(&mut File) -> io::Result<()>) -> Result<(), String> {
        f(&mut self.file).map_err(|e| {
            format!(
                "the record of the run cannot be written: {}: {e}",
                self.path.display()
            )
        })
    }

    /// Removes the records next to this one that started more than `days`
    /// days before `now`. Gives one warning for all that stay.
    fn remove_old(&self, now: Timestamp, days: u64) -> Option<String> {
        let dir = self.path.parent()?;
        let age = i64::try_from(days)
            .unwrap_or(i64::MAX)
            .saturating_mul(86_400);
        let oldest = now.secs.saturating_sub(age);
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                return Some(format!(
                    "old records cannot be removed: {}: {e}",
                    dir.display()
                ));
            }
        };
        let mut left: Option<(PathBuf, io::Error)> = None;
        let mut count = 0;
        for entry in entries.flatten() {
            let old = entry
                .file_name()
                .to_str()
                .and_then(started)
                .is_some_and(|secs| secs < oldest);
            // A run can be longer than the days, so its own file can be old.
            if !old || entry.path() == self.path || !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => {}
                // Another run that ended removed it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    count += 1;
                    left.get_or_insert((entry.path(), e));
                }
            }
        }
        left.map(|(path, e)| {
            let more = match count {
                1 => String::new(),
                n => format!(" (and {} more)", n - 1),
            };
            format!(
                "an old record cannot be removed: {}: {e}{more}",
                path.display()
            )
        })
    }
}

/// How the steps of a run ended.
#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    ok: u64,
    changed: u64,
    failed: u64,
    skipped: u64,
}

/// A sink that writes the record of the run and passes every event on.
pub struct Recorded<'a> {
    sink: &'a mut dyn Sink,
    /// `None` once a line could not be written: the run goes on without
    /// the record.
    record: Option<Record>,
    /// The age in days from which a record is removed at the end; 0 keeps
    /// every record.
    days: u64,
    counts: Counts,
    /// The output of the program is lost ([`Event::Unwritten`]).
    unwritten: bool,
}

impl<'a> Recorded<'a> {
    /// Creates the record in `dir` with its first line. Adds a failure to
    /// `warnings`: the caller reports it once every sink is there.
    pub fn start(
        sink: &'a mut dyn Sink,
        dir: &Path,
        days: u64,
        start: &Start<'_>,
        warnings: &mut Vec<Shown>,
    ) -> Recorded<'a> {
        let record = match Record::create(dir, start) {
            Ok(record) => Some(record),
            Err(message) => {
                warnings.push(Shown::from(public(message)));
                None
            }
        };
        Recorded {
            sink,
            record,
            days,
            counts: Counts::default(),
            unwritten: false,
        }
    }

    /// The line of a step that ended, if it has one.
    fn finished(
        &mut self,
        t: Timestamp,
        s: &StepInfo<'_>,
        result: &Value,
        cause: Option<&RunError>,
    ) -> Option<String> {
        let null = Value::NULL;
        let field = |name| result.as_record().and_then(|r| r.field(name));
        let status = field("status").and_then(Value::as_str);
        let changed = field("changed").unwrap_or(&null);
        let failed = status == Some("failed");
        let count = match status {
            Some("skipped") => &mut self.counts.skipped,
            _ if failed => &mut self.counts.failed,
            _ if *changed == Value::FALSE => &mut self.counts.ok,
            _ => &mut self.counts.changed,
        };
        *count += 1;
        if status == Some("skipped") || (!failed && *changed == Value::FALSE) {
            return None;
        }
        let mut o = Object::new();
        o.str("record", "step");
        o.str("time", &time(t));
        // The number of the try is not a field of the record.
        step(&mut o, s, 0);
        o.str("status", if failed { "failed" } else { "success" });
        notation::write_to(o.key("changed"), changed);
        if failed && let Some(e) = field("error").and_then(Value::as_record) {
            let mut error = Object::new();
            for name in ["code", "message"] {
                let value = e.field(name).unwrap_or(&null);
                notation::write_to(error.key(name), value);
            }
            if let Some(inside) = inside(s, cause) {
                error.str("inside", &inside.to_string());
            }
            o.raw("error", &error.end());
        }
        Some(o.end())
    }

    /// The time and the line of an event, if it has a line.
    fn line(&mut self, event: &Event<'_>) -> Option<(Timestamp, String)> {
        match event {
            // A step of the wrapper of a run over an inventory has no line.
            Event::Finished { step, .. } if step.wrapper => None,
            Event::Host {
                time: t,
                name,
                outcome,
                error,
            } => {
                let mut o = Object::new();
                o.str("record", "host");
                o.str("time", &time(*t));
                host(&mut o, name, *outcome, *error);
                Some((*t, o.end()))
            }
            Event::Finished {
                time,
                step,
                result,
                error,
                ..
            } => Some((*time, self.finished(*time, step, result, *error)?)),
            Event::Handler {
                time: t,
                at,
                name,
                machine,
                ..
            } => {
                let mut o = Object::new();
                o.str("record", "handler");
                o.str("time", &time(*t));
                o.str("at", &at.to_string());
                o.str("name", name);
                o.str("machine", machine);
                Some((*t, o.end()))
            }
            Event::End {
                time: t,
                status,
                error: e,
                ..
            } => {
                let mut o = Object::new();
                o.str("record", "end");
                o.str("ended", &time(*t));
                o.str("status", status.as_str());
                let exit = match status {
                    RunStatus::Success if !self.unwritten => exit::SUCCESS,
                    RunStatus::Success => exit::FAILED,
                    RunStatus::Failed => exit::failed(e.map(|e| e.code)),
                };
                o.raw("exitStatus", &exit.to_string());
                if let Some(e) = e {
                    o.raw("error", &error(e));
                }
                let mut steps = Object::new();
                for (name, count) in [
                    ("ok", self.counts.ok),
                    ("changed", self.counts.changed),
                    ("failed", self.counts.failed),
                    ("skipped", self.counts.skipped),
                ] {
                    steps.raw(name, &count.to_string());
                }
                o.raw("steps", &steps.end());
                Some((*t, o.end()))
            }
            _ => None,
        }
    }

    /// Writes the line of an event. After the last line, flushes the file
    /// and removes old records.
    fn write(&mut self, event: &Event<'_>) {
        if self.record.is_none() {
            return;
        }
        let line = self.line(event);
        let (Some((time, line)), Some(record)) = (line, &mut self.record) else {
            return;
        };
        let last = matches!(event, Event::End { .. });
        let mut written = record.append(line);
        if last {
            written = written.and_then(|()| record.sync());
        }
        let warning = match written {
            Err(message) => {
                self.record = None;
                Some(message)
            }
            Ok(()) if last && self.days > 0 => record.remove_old(time, self.days),
            Ok(()) => None,
        };
        if let Some(message) = warning {
            let message = &Shown::from(public(message));
            self.sink.event(&Event::Warning { time, message });
        }
    }
}

impl Sink for Recorded<'_> {
    /// The line comes first, so that a warning about it comes before the
    /// event `end`, which stays the last one (events.md, section 7).
    fn event(&mut self, event: &Event<'_>) {
        self.unwritten |= matches!(event, Event::Unwritten { .. });
        if let Event::End { .. } = event {
            self.sink.over();
        }
        self.write(event);
        self.sink.event(event);
    }

    fn wants_output(&self) -> bool {
        self.sink.wants_output()
    }

    fn beat(&mut self, now: Timestamp) {
        self.sink.beat(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Position;
    use crate::event::json::Json;

    #[test]
    fn a_line_that_cannot_be_written_is_one_warning_and_the_run_goes_on() {
        let path = std::env::temp_dir().join(format!("rcl-record-unit-{}", std::process::id()));
        fs::write(&path, "").unwrap();
        // A file that is open for reading refuses every write.
        let record = Record {
            file: File::open(&path).unwrap(),
            path: path.clone(),
        };
        let mut json = Json::new(Vec::new());
        let mut sink = Recorded {
            sink: &mut json,
            record: Some(record),
            days: 90,
            counts: Counts::default(),
            unwritten: false,
        };
        let at = Position::new("main.rcl", 1, 1);
        let time = Timestamp::default();
        for _ in 0..2 {
            sink.event(&Event::Handler {
                time,
                at: &at,
                path: &[],
                name: "restart",
                state: "pending",
                machine: "local",
            });
        }
        sink.event(&Event::End {
            time,
            status: RunStatus::Success,
            duration: 0,
            error: None,
            left: None,
        });
        let text = String::from_utf8(json.into_inner()).unwrap();
        let _ = fs::remove_file(&path);
        let kinds: Vec<&str> = text.lines().filter_map(|l| l.split('"').nth(5)).collect();
        assert_eq!(kinds, ["warning", "handler", "handler", "end"], "{text}");
        assert!(text.contains(path.to_str().unwrap()), "{text}");
    }

    #[test]
    fn the_name_of_a_file_gives_the_start_time() {
        let run = RunInfo {
            started: Timestamp {
                secs: 1_798_017_243,
                nanos: 218_044_000,
            },
            id: "63602871-b334-45a5-8984-62b452e2f92a".to_owned(),
        };
        let name = file_name(&run);
        assert_eq!(
            name,
            "20261223T091403Z-63602871-b334-45a5-8984-62b452e2f92a.jsonl"
        );
        let long = format!("20261223T091403Z-{}.jsonl", "a".repeat(64));
        let too_long = format!("20261223T091403Z-{}.jsonl", "a".repeat(65));
        let rows = [
            (name.as_str(), Some(1_798_017_243)),
            ("20261223T091403Z-1.jsonl", Some(1_798_017_243)),
            (&long, Some(1_798_017_243)),
            (&too_long, None),
            ("20261223T091403Z-.jsonl", None),
            ("20261223T091403Z--1.jsonl", None),
            ("20261223T091403Z-A.jsonl", None),
            ("20261223T091403Z-1.json", None),
            ("20261223T091403Z.jsonl", None),
            ("20261323T091403Z-1.jsonl", None),
            ("20261223 091403Z-1.jsonl", None),
            ("2026-12-23T09:14:03Z-1.jsonl", None),
            ("éééééééé-1.jsonl", None),
            ("notes.txt", None),
        ];
        for (name, want) in rows {
            assert_eq!(started(name), want, "{name}");
        }
    }
}

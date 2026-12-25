//! A run over an inventory (inventory.md, sections 5 to 7).
//!
//! `runcil run` compiles a wrapper around the entry scenario: a scenario
//! with two groups over the hosts, the check of every host and the run on
//! every host that passed. The program is that of any scenario. This module
//! gives the parameters of the wrapper their values, and turns the events of
//! the two groups into the outcome of each host.
//!
//! A person sees the entry scenario and the hosts, never the wrapper: no
//! error has a position in it, and a step of it is marked, so that only the
//! event stream shows it.

use super::history::Surroundings;
use super::{ArgError, Origin, OverHosts, Parameter, Selected, Selection, base, inventory};
use crate::clock::Timestamp;
use crate::diag::Code;
use crate::engine::{Body, Level, Program, Step};
use crate::event::{Event, Outcome, Position, RunError, Sink, StepInfo};
use crate::func::conversion;
use crate::message::{Quote, Shown, public};
use crate::say;
use crate::value::{Type, Value};

/// The group and the module invocation of the wrapper around a step of the
/// entry scenario: they do not count for its depth.
const DEPTH: usize = 2;

/// The code of a run over hosts.
#[derive(Debug)]
pub(super) struct Wrapper;

impl OverHosts for Wrapper {
    fn read(
        &self,
        ty: &Type,
        path: Option<&str>,
        text: &str,
        limit: Option<&str>,
    ) -> Result<(Value, Selection), Vec<ArgError>> {
        inventory::read(ty, path, text, limit)
    }

    fn shown(&self, params: &[Parameter]) -> Option<Vec<Parameter>> {
        let rows = params.iter().find_map(|p| match &p.origin {
            Origin::Given(rows) => Some(rows),
            _ => None,
        })?;
        Some([rows.as_slice(), params].concat())
    }

    fn limit(
        &self,
        params: &[Parameter],
        option: &str,
        value: Option<&str>,
        values: &mut [Option<Value>],
    ) -> Result<(), ArgError> {
        let index = params.iter().position(|p| match p.origin {
            Origin::Forks => option == "forks",
            Origin::MaxFailures => option == "max-failures",
            _ => false,
        });
        // A scenario that takes the hosts itself has no such option.
        let index = index.ok_or_else(|| ArgError::new(format!("unknown option --{option}")))?;
        if values[index].is_some() {
            let message = format!("the option --{option} is given twice");
            return Err(ArgError::new(message));
        }
        let n = value.and_then(|v| v.parse().ok()).filter(|n| *n >= 1);
        let n = n.ok_or_else(|| {
            ArgError::new(format!(
                "the option --{option} takes an integer of at least 1"
            ))
        })?;
        values[index] = Some(Value::int(n));
        Ok(())
    }

    fn arguments(
        &self,
        params: &[Parameter],
        mut values: Vec<Option<Value>>,
    ) -> Vec<Option<Value>> {
        let mut own = values.split_off(values.len() - params.len());
        for (p, own) in params.iter().zip(&mut own) {
            match &p.origin {
                Origin::Given(rows) => {
                    let given = rows.iter().zip(&values);
                    let given = given.filter_map(|(p, v)| Some((Value::str(&p.name), v.clone()?)));
                    *own = Some(Value::map(given.collect()).expect("a name stands once"));
                }
                Origin::User => *own = Some(Value::string(Surroundings::system().user_name())),
                _ => {}
            }
        }
        own
    }

    fn given<'p, 'v>(
        &self,
        params: &'p [Parameter],
        args: &'v [Option<Value>],
    ) -> Option<(&'p [Parameter], &'v Value)> {
        params.iter().zip(args).find_map(|(p, v)| match &p.origin {
            Origin::Given(rows) => Some((rows.as_slice(), v.as_ref()?)),
            _ => None,
        })
    }

    fn sink<'a>(
        &self,
        program: &Program,
        params: &'a [Parameter],
        given: Value,
        selection: Selection,
        sink: &'a mut dyn Sink,
    ) -> Box<dyn Sink + 'a> {
        Box::new(Hosts::new(program, params, given, selection, sink))
    }
}

/// A host of the run and what is known about it.
struct Host {
    row: Selected,
    /// Whether the check of the host succeeded.
    passed: bool,
    outcome: Option<Outcome>,
    error: Option<RunError>,
}

/// The sink of [`OverHosts::sink`].
struct Hosts<'a> {
    sink: &'a mut dyn Sink,
    /// The parameters of the entry scenario.
    params: &'a [Parameter],
    /// The values that the command line gave them, a map.
    given: Value,
    /// The heads of the groups that check the hosts and run on them.
    check: Position,
    run: Position,
    hosts: Vec<Host>,
}

impl<'a> Hosts<'a> {
    fn new(
        program: &Program,
        params: &'a [Parameter],
        given: Value,
        selection: Selection,
        sink: &'a mut dyn Sink,
    ) -> Hosts<'a> {
        let mut groups = program.scenario.seq.steps.iter().filter_map(|s| match s {
            Step::Invoke(inv) if matches!(inv.body, Body::Group(_)) => program.position(inv.pos),
            _ => None,
        });
        let (check, run) = (groups.next(), groups.next());
        let hosts = selection.hosts.into_iter().map(|row| Host {
            row,
            passed: false,
            outcome: None,
            error: None,
        });
        Hosts {
            sink,
            params,
            given,
            check: check.expect("the group of the check").clone(),
            run: run.expect("the group of the run").clone(),
            hosts: hosts.collect(),
        }
    }

    /// Whether a position is in the wrapper.
    fn inside(&self, at: &Position) -> bool {
        at.file == self.check.file
    }

    /// The index of the host of an iteration of one of the two groups.
    fn host(&self, step: &StepInfo<'_>) -> Option<usize> {
        let index = step.index?;
        if *step.at == self.check {
            return Some(index);
        }
        if *step.at != self.run {
            return None;
        }
        // The second group has the hosts that passed, in their order.
        let mut passed = (0..self.hosts.len()).filter(|&i| self.hosts[i].passed);
        passed.nth(index)
    }

    /// Passes the event of a step on, with the step as the other sinks see
    /// it.
    fn pass<'e>(&'e mut self, mut event: Event<'e>) {
        if let Event::Started { step, .. }
        | Event::Output { step, .. }
        | Event::Waiting { step, .. }
        | Event::Finished { step, .. } = &mut event
        {
            step.wrapper = self.inside(step.at);
            step.outer = if step.wrapper { 0 } else { DEPTH };
            let host = self.host(step);
            step.host = host.map(|i| self.hosts[i].row.name.as_str());
        }
        self.sink.event(&event);
    }

    /// The end of an iteration of one of the two groups: the check of a
    /// host, or the run on it.
    fn finished(
        &mut self,
        time: Timestamp,
        step: &StepInfo<'_>,
        result: &Value,
        error: Option<&RunError>,
    ) {
        let checking = *step.at == self.check;
        let Some(host) = self.host(step) else { return };
        let field = |name| result.as_record().and_then(|r| r.field(name));
        if field("status").and_then(Value::as_str) != Some("failed") {
            if checking {
                self.hosts[host].passed = true;
                if self.sink.wants_output() {
                    self.sources(time, host);
                }
                return;
            }
            let outcome = match field("changed") {
                Some(changed) if *changed == Value::FALSE => Outcome::Unchanged,
                _ => Outcome::Changed,
            };
            return self.known(time, host, outcome, None);
        }
        let error = error.expect("a failed step has an error");
        let outcome = match error.code {
            // The run was canceled before an operation of the scenario
            // started on the host.
            Code::CANCELED
                if checking || field("outcome").and_then(Value::as_str) == Some("notStarted") =>
            {
                return;
            }
            Code::HOST_UNREACHABLE
            | Code::HOST_KEY_REJECTED
            | Code::AUTHENTICATION_FAILED
            | Code::ELEVATION_FAILED
                if checking =>
            {
                Outcome::NotReached
            }
            _ => Outcome::Failed,
        };
        let error = self.placed(host, error.clone());
        self.known(time, host, outcome, Some(error));
    }

    /// The error of a host with its position: that in the entry scenario,
    /// or a place in the inventory file.
    fn placed(&self, host: usize, mut error: RunError) -> RunError {
        error.frames.retain(|at| !self.inside(at));
        if error.at.as_ref().is_some_and(|at| !self.inside(at)) {
            return error;
        }
        error.frames.clear();
        let row = &self.hosts[host].row;
        error.at = Some(row.at.clone());
        if error.code == Code::INVALID_EXTERNAL_DATA
            && let Some((place, message)) = self.unfit(row)
        {
            error.at = Some(place);
            error.message = message;
        }
        error
    }

    /// The parameters of the scenario that a host does not fill itself.
    fn rows(&self) -> impl Iterator<Item = &'a Parameter> + use<'a> {
        let host = |ty: &Type| matches!(ty, Type::Record(r, _) if r.name() == inventory::HOST);
        self.params.iter().filter(move |p| !host(&p.ty))
    }

    /// Says for each parameter where its value on a host comes from.
    fn sources(&mut self, time: Timestamp, host: usize) {
        let row = &self.hosts[host].row;
        let given = self.given.as_map().expect("the values are a map");
        let source = |p: &Parameter| {
            let var = row.vars.iter().find(|v| v.name == p.name);
            let source = match (given.get(&p.name), var.map(|v| &v.group)) {
                (Some(_), _) => "the command line".to_owned(),
                (None, Some(Some(group))) => format!("the group {group}"),
                (None, Some(None)) => "the host".to_owned(),
                (None, None) => "the default".to_owned(),
            };
            format!("{} from {source}", p.name)
        };
        let sources: Vec<String> = self.rows().map(source).collect();
        if !sources.is_empty() {
            // The names of parameters and groups, and no value.
            let text = say!("{}: {}", public(&row.name), public(sources.join(", ")));
            let text = &text.shown(Level::Public);
            self.sink.event(&Event::Detail { time, text });
        }
    }

    /// The first parameter that has no value on a host, or whose value in
    /// `vars` does not fit: the place and the message.
    fn unfit(&self, row: &Selected) -> Option<(Position, Shown)> {
        let given = self.given.as_map()?;
        for p in self.rows().filter(|p| given.get(&p.name).is_none()) {
            let Some(var) = row.vars.iter().find(|v| v.name == p.name) else {
                if p.required() {
                    let message = say!(
                        "the parameter {} has no value: give it with an option, or in vars of {} \
                         or of a group of it",
                        public(&p.name),
                        public(&row.name)
                    );
                    return Some((row.at.clone(), message.shown(Level::Public)));
                }
                continue;
            };
            if let Err(e) = conversion::bind(&var.value, &p.ty) {
                let quote = match base(&p.ty) {
                    Type::String if e.at.is_empty() => ": put the value in quotes",
                    _ => "",
                };
                let within = match e.at.as_str() {
                    "" => String::new(),
                    at => format!(" at {at}"),
                };
                let message = say!(
                    "the parameter {}{}: {}{}",
                    public(&p.name),
                    public(within),
                    Quote::new(e.message, !p.secret),
                    public(quote)
                );
                return Some((var.at.clone(), message.shown(Level::Public)));
            }
        }
        None
    }

    /// The outcome of a host is known: it is reported once.
    fn known(&mut self, time: Timestamp, host: usize, outcome: Outcome, error: Option<RunError>) {
        let host = &mut self.hosts[host];
        host.outcome = Some(outcome);
        host.error = error;
        self.sink.event(&Event::Host {
            time,
            name: &host.row.name,
            outcome,
            error: host.error.as_ref(),
        });
    }

    /// Reports the hosts by outcome. The hosts of the run are in ascending
    /// order of their names.
    fn list(&mut self) {
        let of = |outcome| {
            self.hosts
                .iter()
                .filter(move |h| h.outcome == Some(outcome))
        };
        let hosts: Vec<_> = Outcome::ALL
            .into_iter()
            .flat_map(|outcome| {
                of(outcome).map(move |h| (&*h.row.name, outcome, h.error.as_ref().map(|e| e.code)))
            })
            .collect();
        let left = self.hosts.iter().filter(|h| {
            let done = [Some(Outcome::Changed), Some(Outcome::Unchanged)];
            !done.contains(&h.outcome)
        });
        let left: Vec<&str> = left.map(|h| &*h.row.name).collect();
        let limit = left.join(",");
        self.sink.event(&Event::Hosts {
            hosts: &hosts,
            limit: (!left.is_empty()).then_some(&limit),
        });
    }

    /// The end of the run. Its error is that of the first host that failed.
    /// A host that asks for a restart of the machine of the program comes
    /// after every other one, and after a cancellation (execution.md, section
    /// 8.1). If the run was canceled and no other host failed, its place is
    /// the step of the entry scenario, or a host (inventory.md, section 7.2).
    fn end(&mut self, event: &Event<'_>) {
        let Event::End {
            time,
            status,
            duration,
            error,
            left,
        } = *event
        else {
            return;
        };
        for host in 0..self.hosts.len() {
            if self.hosts[host].outcome.is_none() {
                self.known(time, host, Outcome::NotStarted, None);
            }
        }
        self.list();
        let failed = || self.hosts.iter().filter_map(|h| h.error.as_ref());
        let asks = |e: &RunError| e.code == Code::RESTART_NEEDED;
        let first = failed()
            .find(|e| !asks(e))
            .or_else(|| failed().next().filter(|_| error.is_none_or(asks)))
            .cloned();
        let error = first.or_else(|| {
            let mut error = error?.clone();
            error.frames.retain(|at| !self.inside(at));
            if error.at.as_ref().is_none_or(|at| self.inside(at)) {
                let waiting = |h: &&Host| h.outcome == Some(Outcome::NotStarted);
                let host = self.hosts.iter().find(waiting).or(self.hosts.first());
                error.at = host.map(|h| h.row.at.clone());
            }
            Some(error)
        });
        self.sink.event(&Event::End {
            time,
            status,
            duration,
            error: error.as_ref(),
            left,
        });
    }
}

impl Sink for Hosts<'_> {
    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::End { .. } => self.end(event),
            Event::Finished {
                time,
                step,
                result,
                error,
                ..
            } => {
                // The step `fail` of the wrapper only ends the run.
                if self.inside(step.at) && step.operation == "fail" {
                    return;
                }
                self.pass(*event);
                self.finished(*time, step, result, *error);
            }
            Event::Started { step, .. }
            | Event::Output { step, .. }
            | Event::Waiting { step, .. } => {
                if self.inside(step.at) && step.operation == "fail" {
                    return;
                }
                self.pass(*event);
            }
            _ => self.sink.event(event),
        }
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
    use std::sync::Arc;

    use super::*;
    use crate::Pos;
    use crate::engine::{Invocation, Scenario, Sequence};
    use crate::event::json::Json;
    use crate::event::{DryEnd, RunStatus};
    use crate::value::{RecordType, StrRef};

    static RESULT_FIELDS: [StrRef; 3] = [
        StrRef::new("status"),
        StrRef::new("outcome"),
        StrRef::new("changed"),
    ];
    static RESULT: RecordType = RecordType::new("result", &RESULT_FIELDS);

    const TIME: Timestamp = Timestamp { secs: 0, nanos: 0 };

    /// The wrapper: the group of the check and the group of the run.
    fn wrapper() -> Program {
        let group = |pos| {
            let inner = Arc::new(Sequence::new(0, Vec::new()));
            Step::Invoke(Invocation::group(inner, Pos(pos)))
        };
        Program {
            positions: [1, 9]
                .map(|line| Position::new("<inventory>", line, 1))
                .to_vec(),
            scenario: Scenario {
                params: Vec::new(),
                seq: Sequence::new(0, vec![group(0), group(1)]),
            },
        }
    }

    /// The end of the iteration `index` of the group at `at`.
    struct End<'a> {
        at: &'a Position,
        index: usize,
        outcome: &'static str,
        error: Option<&'a RunError>,
    }

    /// The lines of the hosts and of the end of the run over web1 and web2.
    fn lines(ends: &[End<'_>], error: &RunError) -> String {
        let hosts = [("web1", 4), ("web2", 5)].map(|(name, line)| Selected {
            name: name.to_owned(),
            at: Position::new("hosts.yaml", line, 3),
            vars: Vec::new(),
        });
        let selection = Selection {
            hosts: hosts.to_vec(),
        };
        let mut json = Json::new(Vec::new());
        let given = Value::map(Vec::new()).unwrap();
        let mut sink = Hosts::new(&wrapper(), &[], given, selection, &mut json);
        for end in ends {
            let (status, changed) = match end.error {
                Some(_) => ("failed", Value::NULL),
                None => ("success", Value::TRUE),
            };
            let result = vec![Value::str(status), Value::str(end.outcome), changed];
            sink.event(&Event::Finished {
                time: TIME,
                step: StepInfo {
                    index: Some(end.index),
                    ..StepInfo::new(end.at, "group", &[])
                },
                attempt: 1,
                result: &Value::record(&RESULT, result),
                error: end.error,
                dry: DryEnd::default(),
            });
        }
        sink.event(&Event::End {
            time: TIME,
            status: RunStatus::Failed,
            duration: 0,
            error: Some(error),
            left: None,
        });
        let text = String::from_utf8(json.into_inner()).unwrap();
        let start = r#"{"version":1,"event":""#;
        let time = r#"","time":"1970-01-01T00:00:00.000000Z","#;
        text.lines()
            .filter(|l| !l.contains(r#""event":"finished""#))
            .map(|l| l.strip_prefix(start).unwrap().replacen(time, " ", 1) + "\n")
            .collect()
    }

    /// The outcomes and the error of a run that was canceled (inventory.md,
    /// sections 7.1 and 7.2).
    #[test]
    fn a_canceled_run() {
        let (check, run) = (
            Position::new("<inventory>", 1, 1),
            Position::new("<inventory>", 9, 1),
        );
        let site = Position::new("site.rcl", 2, 1);
        let canceled = |at: &Position, frames: &[&Position]| RunError {
            code: Code::CANCELED,
            message: "the run was canceled".into(),
            at: Some(at.clone()),
            frames: frames.iter().map(|at| (*at).clone()).collect(),
            inside: None,
            process: None,
        };
        let passed = |index| End {
            at: &check,
            index,
            outcome: "completed",
            error: None,
        };
        let in_check = canceled(&check, &[]);
        let in_site = canceled(&site, &[&run]);
        let in_run = canceled(&run, &[]);
        let restart = RunError {
            code: Code::RESTART_NEEDED,
            ..canceled(&site, &[&run])
        };
        let end = |at: &str| {
            format!(
                r#"end "status":"failed","duration":"0s","error":{{"code":"RCL5004","message":"the run was canceled","at":"{at}"}}}}"#
            )
        };
        let rows = [
            (
                "during the check of the first host",
                vec![End {
                    outcome: "unknown",
                    error: Some(&in_check),
                    ..passed(0)
                }],
                &in_check,
                [
                    r#"host "name":"web1","outcome":"notStarted"}"#.to_owned(),
                    r#"host "name":"web2","outcome":"notStarted"}"#.to_owned(),
                    end("hosts.yaml:4:3"),
                ],
            ),
            (
                "before the first operation on a host",
                vec![
                    passed(0),
                    passed(1),
                    End {
                        at: &run,
                        index: 0,
                        outcome: "notStarted",
                        error: Some(&in_site),
                    },
                ],
                &in_site,
                [
                    r#"host "name":"web1","outcome":"notStarted"}"#.to_owned(),
                    r#"host "name":"web2","outcome":"notStarted"}"#.to_owned(),
                    end("site.rcl:2:1"),
                ],
            ),
            (
                "during an operation",
                vec![
                    passed(0),
                    passed(1),
                    End {
                        at: &run,
                        index: 0,
                        outcome: "unknown",
                        error: Some(&in_site),
                    },
                ],
                &in_site,
                [
                    r#"host "name":"web1","outcome":"failed","error":{"code":"RCL5004"}}"#
                        .to_owned(),
                    r#"host "name":"web2","outcome":"notStarted"}"#.to_owned(),
                    end("site.rcl:2:1"),
                ],
            ),
            (
                "between two hosts",
                vec![
                    passed(0),
                    passed(1),
                    End {
                        at: &run,
                        ..passed(0)
                    },
                ],
                &in_run,
                [
                    r#"host "name":"web1","outcome":"changed"}"#.to_owned(),
                    r#"host "name":"web2","outcome":"notStarted"}"#.to_owned(),
                    end("hosts.yaml:5:3"),
                ],
            ),
            (
                "between two hosts, after a request for a restart",
                vec![
                    passed(0),
                    passed(1),
                    End {
                        at: &run,
                        error: Some(&restart),
                        ..passed(0)
                    },
                ],
                &in_run,
                [
                    r#"host "name":"web1","outcome":"failed","error":{"code":"RCL5010"}}"#
                        .to_owned(),
                    r#"host "name":"web2","outcome":"notStarted"}"#.to_owned(),
                    end("hosts.yaml:5:3"),
                ],
            ),
            (
                "after the last host",
                vec![
                    passed(0),
                    passed(1),
                    End {
                        at: &run,
                        ..passed(0)
                    },
                    End {
                        at: &run,
                        ..passed(1)
                    },
                ],
                &in_run,
                [
                    r#"host "name":"web1","outcome":"changed"}"#.to_owned(),
                    r#"host "name":"web2","outcome":"changed"}"#.to_owned(),
                    end("hosts.yaml:4:3"),
                ],
            ),
        ];
        for (name, ends, error, want) in rows {
            assert_eq!(lines(&ends, error), want.join("\n") + "\n", "{name}");
        }
    }
}

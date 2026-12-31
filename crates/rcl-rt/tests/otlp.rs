//! The export of a run to a collector of OpenTelemetry (otlp.md): the
//! variables that name it, the spans and log records of a run, and what
//! happens if the collector does not take them.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Timestamp};
use rcl_rt::engine::RunInfo;
use rcl_rt::engine::tags::TagOptions;
use rcl_rt::event::json::Json;
use rcl_rt::event::{
    Around, DryEnd, Event, Position, RunError, RunStatus, Sink, StepInfo, StepState, Stream,
};
use rcl_rt::otlp::{Config, Export, Root};
use rcl_rt::value::json::{self, Json as Doc};
use rcl_rt::value::{RecordType, StrRef, Value};

const RUN: &str = "63602871-b334-45a5-8984-62b452e2f92a";
const TRACE: &str = "63602871b33445a5898462b452e2f92a";

/// A request that the collector got.
#[derive(Clone, Debug)]
struct Request {
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// How the collector answers a request: the status, more lines of the head,
/// and the body. `None` closes the connection without an answer.
type Reply = Option<(u16, &'static str, &'static str)>;

struct Collector {
    port: u16,
    got: Arc<Mutex<Vec<Request>>>,
}

impl Collector {
    /// A collector that answers the first requests with `replies` and every
    /// other one with 200.
    fn new(replies: Vec<Reply>) -> Collector {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let own = Arc::clone(&got);
        let replies = Arc::new(Mutex::new(replies.into_iter()));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (own, replies) = (Arc::clone(&own), Arc::clone(&replies));
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let request = read(&mut stream);
                    let reply = {
                        own.lock().unwrap().push(request);
                        let next = replies.lock().unwrap().next();
                        next.unwrap_or(Some((200, "", "")))
                    };
                    if let Some((status, head, body)) = reply {
                        let size = body.len();
                        let _ = write!(
                            stream,
                            "HTTP/1.1 {status} X\r\nContent-Length: {size}\r\n{head}\r\n{body}"
                        );
                    }
                });
            }
        });
        Collector { port, got }
    }

    fn requests(&self, path: &str) -> Vec<Request> {
        let got = self.got.lock().unwrap();
        got.iter().filter(|r| r.path == path).cloned().collect()
    }

    /// The variables that name this collector, with `more`.
    fn config(&self, more: &[(&str, &str)]) -> Config {
        let endpoint = format!("http://127.0.0.1:{}", self.port);
        let mut vars = vec![
            ("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint.as_str()),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json"),
        ];
        vars.extend(more);
        config(&vars).unwrap()
    }
}

fn read(stream: &mut TcpStream) -> Request {
    let mut from = BufReader::new(stream);
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    let path = line.split(' ').nth(1).unwrap().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        from.read_line(&mut line).unwrap();
        let Some((name, value)) = line.trim_end().split_once(": ") else {
            break;
        };
        headers.insert(name.to_ascii_lowercase(), value.to_owned());
    }
    let mut body = vec![0; headers["content-length"].parse().unwrap()];
    from.read_exact(&mut body).unwrap();
    Request {
        path,
        headers,
        body,
    }
}

fn config(vars: &[(&str, &str)]) -> Result<Config, Vec<String>> {
    let var = |name: &str| {
        let var = vars.iter().rev().find(|(n, _)| *n == name);
        var.map(|(_, value)| OsString::from(value))
    };
    Config::read(&var, &|path| match path {
        "ca.pem" => {
            let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]);
            Ok(made.unwrap().cert.pem())
        }
        "empty.pem" => Ok("PEM".to_owned()),
        _ => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
    })
}

fn at(secs: i64) -> Timestamp {
    Timestamp {
        secs: 1_000 + secs,
        nanos: 5,
    }
}

/// Runs `events` through an export, and gives the lines of the event stream
/// behind it.
fn export(config: Config, events: &dyn Fn(&mut dyn Sink)) -> String {
    export_on(&SystemClock::new(), config, events)
}

fn export_on(clock: &dyn Clock, config: Config, events: &dyn Fn(&mut dyn Sink)) -> String {
    let run = RunInfo {
        started: at(0),
        id: RUN.to_owned(),
    };
    let tags = TagOptions {
        tags: vec!["web".to_owned()],
        ..TagOptions::default()
    };
    let labels = [("revision".to_owned(), "3f1c0a7".to_owned())].into();
    let mut stream = Json::new(Vec::new()).verbose(true);
    let root = Root {
        run: &run,
        entry: "deploy/site.rcl",
        dry_run: false,
        tags: &tags,
        labels: &labels,
    };
    let mut sink = Export::start(&mut stream, clock, config, &root);
    assert!(sink.wants_output());
    events(&mut sink);
    String::from_utf8(stream.into_inner()).unwrap()
}

static ERROR_FIELDS: [StrRef; 2] = [StrRef::new("code"), StrRef::new("message")];
static ERROR: RecordType = RecordType::new("Error", &ERROR_FIELDS);
static RESULT_FIELDS: [StrRef; 3] = [
    StrRef::new("status"),
    StrRef::new("changed"),
    StrRef::new("error"),
];
static RESULT: RecordType = RecordType::new("result", &RESULT_FIELDS);

fn success(changed: bool) -> Value {
    let changed = if changed { Value::TRUE } else { Value::FALSE };
    Value::record(&RESULT, vec![Value::str("success"), changed, Value::NULL])
}

fn end(sink: &mut dyn Sink, secs: i64) {
    sink.event(&Event::End {
        time: at(secs),
        status: RunStatus::Success,
        duration: 1,
        error: None,
        left: None,
    });
}

fn started(sink: &mut dyn Sink, secs: i64, step: StepInfo<'_>, attempt: u32) {
    sink.event(&Event::Started {
        time: at(secs),
        step,
        attempt,
        args: &[],
        manages: &[],
    });
}

fn finished(sink: &mut dyn Sink, secs: i64, step: StepInfo<'_>, attempt: u32, result: &Value) {
    sink.event(&Event::Finished {
        time: at(secs),
        step,
        attempt,
        result,
        error: None,
        dry: DryEnd::default(),
    });
}

/// A run with one step.
fn small(sink: &mut dyn Sink) {
    let place = Position::new("deploy/site.rcl", 1, 1);
    let step = StepInfo::new(&place, "exec", &[]);
    started(sink, 1, step, 1);
    finished(sink, 2, step, 1, &success(true));
    end(sink, 3);
}

/// The steps of a loop, without the end of the run.
fn many(sink: &mut dyn Sink, count: usize) {
    let place = Position::new("deploy/site.rcl", 1, 1);
    for number in 0..count {
        let index = [Around {
            at: place.clone(),
            index: Some(number),
            key: None,
            attempt: None,
        }];
        let step = StepInfo::new(&place, "exec", &index);
        started(sink, 1, step, 1);
        finished(sink, 2, step, 1, &success(true));
    }
}

fn get<'a>(doc: &'a Doc, path: &str) -> &'a Doc {
    path.split('.').fold(doc, |doc, name| match doc {
        Doc::Object(members) => {
            let member = members.iter().find(|(key, _)| key == name);
            &member.unwrap_or_else(|| panic!("no {name} in {doc:?}")).1
        }
        Doc::Array(items) => &items[name.parse::<usize>().unwrap()],
        _ => panic!("no {name} in {doc:?}"),
    })
}

fn text(doc: &Doc) -> &str {
    match doc {
        Doc::String(text) | Doc::Number(text) => text,
        _ => panic!("{doc:?} is no text"),
    }
}

fn list(doc: &Doc) -> &[Doc] {
    match doc {
        Doc::Array(items) => items,
        _ => panic!("{doc:?} is no list"),
    }
}

/// The attributes as `name=value`, with a list in brackets.
fn attrs(doc: &Doc) -> Vec<String> {
    let value = |value: &Doc| match value {
        Doc::Object(members) => match &members[0] {
            (name, Doc::String(text)) if name == "stringValue" || name == "intValue" => {
                text.clone()
            }
            (name, Doc::Bool(on)) if name == "boolValue" => on.to_string(),
            (name, list) if name == "arrayValue" => format!("{:?}", get(list, "values")),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let pairs = list(get(doc, "attributes")).iter();
    pairs
        .map(|pair| format!("{}={}", text(get(pair, "key")), value(get(pair, "value"))))
        .collect()
}

/// The items of all requests of a signal.
fn items(requests: &[Request], path: &str) -> Vec<Doc> {
    let docs = requests.iter().map(|request| {
        let body = std::str::from_utf8(&request.body).unwrap();
        list(get(&json::parse(body).unwrap(), path)).to_vec()
    });
    docs.flatten().collect()
}

const SPANS: &str = "resourceSpans.0.scopeSpans.0.spans";
const LOGS: &str = "resourceLogs.0.scopeLogs.0.logRecords";

fn named<'a>(spans: &'a [Doc], name: &str) -> &'a Doc {
    let mut found = spans.iter().filter(|s| text(get(s, "name")) == name);
    let span = found.next().unwrap_or_else(|| panic!("no span {name}"));
    assert!(found.next().is_none(), "two spans {name}");
    span
}

fn has(doc: &Doc, name: &str) -> bool {
    matches!(doc, Doc::Object(members) if members.iter().any(|(key, _)| key == name))
}

#[test]
fn a_run_is_a_tree_of_spans() {
    let collector = Collector::new(Vec::new());
    let place = |line| Position::new("deploy/site.rcl", line, 5);
    let (group, exec, message, hook) = (place(1), place(2), place(3), place(4));
    let within = |index| {
        vec![Around {
            at: group.clone(),
            index: Some(index),
            key: None,
            attempt: None,
        }]
    };
    let failure = Value::record(
        &ERROR,
        vec![Value::str("RCL5101"), Value::str("it ended with 1")],
    );
    let failed = Value::record(&RESULT, vec![Value::str("failed"), Value::NULL, failure]);
    let stream = export(collector.config(&[]), &|sink| {
        sink.event(&Event::Opening {
            time: at(0),
            at: &exec,
            path: &[],
            session: "web",
            machine: "web1",
        });
        for index in [0, 1] {
            let secs = 10 * i64::try_from(index).unwrap();
            let around = within(index);
            let group = StepInfo {
                group: true,
                title: Some(["First", "Second"][index]),
                index: Some(index),
                ..StepInfo::new(&group, "group", &[])
            };
            started(sink, secs + 1, group, 1);
            let step = StepInfo {
                machine: Some("web1"),
                ..StepInfo::new(&exec, "exec", &around)
            };
            started(sink, secs + 2, step, 1);
            if index == 1 {
                sink.event(&Event::Waiting {
                    time: at(secs + 3),
                    step,
                    attempt: 1,
                    wait: 1_500_000_000,
                    session: None,
                    remaining: None,
                });
                started(sink, secs + 4, step, 2);
                sink.event(&Event::Output {
                    time: at(secs + 4),
                    step,
                    attempt: 2,
                    stream: Stream::Stderr,
                    text: "no such file\n",
                });
                let mut in_hook = around.clone();
                in_hook.push(Around {
                    at: exec.clone(),
                    index: None,
                    key: None,
                    attempt: None,
                });
                let step = StepInfo::new(&hook, "sleep", &in_hook);
                started(sink, secs + 5, step, 1);
                finished(sink, secs + 6, step, 1, &success(false));
            }
            let result = if index == 1 { &failed } else { &success(true) };
            finished(
                sink,
                secs + 7,
                step,
                1 + u32::try_from(index).unwrap(),
                result,
            );
            finished(sink, secs + 8, group, 1, &success(true));
        }
        let step = StepInfo::new(&message, "message", &[]);
        for hidden in [false, true] {
            let text = if hidden {
                Value::NOT_KEPT
            } else {
                Value::str("done")
            };
            sink.event(&Event::Started {
                time: at(20),
                step,
                attempt: 1,
                args: &[("text", text)],
                manages: &[],
            });
            finished(sink, 21, step, 1, &success(false));
        }
        sink.event(&Event::Closed {
            time: at(22),
            session: "web",
            machine: "web1",
            error: Some(&"the machine is gone".into()),
        });
        let message = "RCL5101: it ended with 1".into();
        sink.event(&Event::Warning {
            time: at(22),
            message: &message,
        });
        sink.event(&Event::End {
            time: at(23),
            status: RunStatus::Failed,
            duration: 1,
            error: Some(&RunError {
                code: Code(5101),
                message: "it ended with 1".into(),
                at: Some(exec.clone()),
                frames: Vec::new(),
                inside: None,
                process: None,
            }),
            left: None,
        });
    });
    // Nothing was lost, and the stream has what it had without the export.
    assert_eq!(
        stream.matches("\"event\":\"warning\"").count(),
        1,
        "{stream}"
    );
    assert!(stream.trim_end().ends_with('}') && stream.contains("\"event\":\"end\""));

    let requests = collector.requests("/v1/traces");
    assert_eq!(requests[0].headers["content-type"], "application/json");
    let spans = items(&requests, SPANS);
    assert_eq!(spans.len(), 8);
    for span in &spans {
        assert_eq!(text(get(span, "traceId")), TRACE);
        assert_eq!(text(get(span, "spanId")).len(), 16);
        assert_eq!(text(get(span, "kind")), "1");
        assert_eq!(text(get(span, "flags")), "257");
    }
    let root = named(&spans, "site.rcl");
    assert!(!has(root, "parentSpanId"));
    assert_eq!(text(get(root, "startTimeUnixNano")), "1000000000005");
    assert_eq!(text(get(root, "endTimeUnixNano")), "1023000000005");
    assert_eq!(text(get(root, "status.code")), "2");
    assert_eq!(text(get(root, "status.message")), "it ended with 1");
    assert_eq!(attrs(root)[0], format!("runcil.run.id={RUN}"));
    assert!(attrs(root)[1].starts_with("runcil.tags=") && attrs(root)[1].contains("web"));
    assert_eq!(attrs(root)[2], "runcil.label.revision=3f1c0a7");
    assert_eq!(attrs(root)[3], "error.type=RCL5101");
    // The step that needs a session has not started when it is opened.
    let opened = get(root, "events.0");
    assert_eq!(text(get(opened, "name")), "runcil.opening");
    assert_eq!(attrs(opened), ["runcil.session=web", "runcil.machine=web1"]);

    let id = |span: &Doc| text(get(span, "spanId")).to_owned();
    let parent = |span: &Doc| text(get(span, "parentSpanId")).to_owned();
    let (first, second) = (named(&spans, "First"), named(&spans, "Second"));
    assert_eq!((parent(first), parent(second)), (id(root), id(root)));
    assert_eq!(
        attrs(second),
        [
            "runcil.operation=group",
            "runcil.index=1",
            "code.file.path=deploy/site.rcl",
            "code.line.number=1",
            "code.column.number=5",
            "runcil.status=success",
            "runcil.changed=true",
        ]
    );
    assert!(!has(second, "status"));
    let execs: Vec<&Doc> = spans
        .iter()
        .filter(|s| text(get(s, "name")) == "exec")
        .collect();
    assert_eq!(parent(execs[0]), id(first));
    assert_eq!(parent(execs[1]), id(second));
    assert_eq!(text(get(execs[1], "status.message")), "it ended with 1");
    let own = attrs(execs[1]);
    assert_eq!(own[1], "runcil.machine=web1");
    let last = [
        "runcil.status=failed",
        "runcil.attempts=2",
        "error.type=RCL5101",
    ];
    assert_eq!(own[own.len() - 3..], last);
    let events = list(get(execs[1], "events"));
    assert_eq!(text(get(&events[0], "name")), "runcil.waiting");
    assert_eq!(attrs(&events[0]), ["runcil.wait=1s500ms"]);
    assert_eq!(text(get(&events[1], "name")), "runcil.attempt");
    assert_eq!(attrs(&events[1]), ["runcil.attempt=2"]);
    assert_eq!(parent(named(&spans, "sleep")), id(execs[1]));

    let logs = items(&collector.requests("/v1/logs"), LOGS);
    let seen: Vec<_> = logs
        .iter()
        .map(|log| {
            assert_eq!(text(get(log, "traceId")), TRACE);
            (
                text(get(log, "severityText")),
                text(get(log, "severityNumber")),
                text(get(log, "body.stringValue")),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("INFO", "9", "no such file\n"),
            ("INFO", "9", "done"),
            ("WARN", "13", "the machine is gone"),
            ("WARN", "13", "RCL5101: it ended with 1"),
            ("ERROR", "17", "it ended with 1"),
        ]
    );
    assert_eq!(text(get(&logs[0], "spanId")), id(execs[1]));
    assert_eq!(attrs(&logs[0]), ["log.iostream=stderr"]);
    assert_eq!(text(get(&logs[4], "spanId")), id(root));
}

/// A step that a dry run leaves out has no start, and one that is skipped
/// has no span.
#[test]
fn a_step_without_a_start_has_a_span_only_if_it_was_not_skipped() {
    let collector = Collector::new(Vec::new());
    let place = Position::new("site.rcl", 1, 1);
    export(collector.config(&[]), &|sink| {
        let skipped = Value::record(
            &RESULT,
            vec![Value::str("skipped"), Value::NULL, Value::NULL],
        );
        finished(sink, 1, StepInfo::new(&place, "exec", &[]), 0, &skipped);
        sink.event(&Event::Finished {
            time: at(2),
            step: StepInfo::new(&place, "file", &[]),
            attempt: 0,
            result: &skipped,
            error: None,
            dry: DryEnd {
                state: Some(StepState::Planned),
                ..DryEnd::default()
            },
        });
        end(sink, 3);
    });
    let spans = items(&collector.requests("/v1/traces"), SPANS);
    assert_eq!(spans.len(), 2);
    let file = attrs(named(&spans, "file"));
    assert_eq!(file.last().unwrap(), "runcil.state=planned");
}

#[test]
fn the_variables_name_the_collector_and_the_trace() {
    let collector = Collector::new(Vec::new());
    let logs = format!("http://127.0.0.1:{}/other?x=1", collector.port);
    export(
        collector.config(&[
            (
                "OTEL_EXPORTER_OTLP_HEADERS",
                "authorization=Basic%20abc=, x-team = web",
            ),
            ("OTEL_EXPORTER_OTLP_LOGS_HEADERS", "x-team=logs"),
            ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", &logs),
            ("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "http/protobuf"),
            ("OTEL_SERVICE_NAME", "deploys"),
            ("OTEL_RESOURCE_ATTRIBUTES", "service.name=no,team=a%2Cb"),
            (
                "TRACEPARENT",
                "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00",
            ),
            ("TRACESTATE", "vendor=1"),
        ]),
        &|sink| {
            let message = "careful".into();
            let time = at(1);
            sink.event(&Event::Warning {
                time,
                message: &message,
            });
            small(sink);
        },
    );
    let requests = collector.requests("/v1/traces");
    assert_eq!(requests[0].headers["authorization"], "Basic abc=");
    assert_eq!(requests[0].headers["x-team"], "web");
    let body = std::str::from_utf8(&requests[0].body).unwrap();
    let doc = json::parse(body).unwrap();
    let resource = get(&doc, "resourceSpans.0.resource");
    assert_eq!(attrs(resource), ["service.name=deploys", "team=a,b"]);
    let spans = items(&requests, SPANS);
    let root = named(&spans, "site.rcl");
    assert_eq!(
        text(get(root, "traceId")),
        "0af7651916cd43dd8448eb211c80319c"
    );
    assert_eq!(text(get(root, "parentSpanId")), "b7ad6b7169203331");
    assert_eq!(text(get(root, "traceState")), "vendor=1");
    assert_eq!(text(get(root, "flags")), "769");

    let logs = collector.requests("/other?x=1");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].headers["x-team"], "logs");
    assert!(!logs[0].headers.contains_key("authorization"));
    assert_eq!(logs[0].headers["content-type"], "application/x-protobuf");
}

#[test]
fn a_signal_can_be_turned_off() {
    let collector = Collector::new(Vec::new());
    let config = collector.config(&[("OTEL_TRACES_EXPORTER", "none")]);
    let stream = export(config, &small);
    assert!(collector.got.lock().unwrap().is_empty(), "{stream}");
}

#[test]
fn a_variable_that_cannot_be_used_is_an_error() {
    let error = |vars: &[(&str, &str)]| config(vars).unwrap_err().join("\n");
    for (name, value, message) in [
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "collector:4318",
            "is not usable",
        ),
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "http://c/?x=1",
            "has no query",
        ),
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "http://a:b@c",
            "has a user name",
        ),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc", "not \"grpc\""),
        ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "0", "milliseconds"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "10s", "milliseconds"),
        (
            "OTEL_EXPORTER_OTLP_CERTIFICATE",
            "none.pem",
            "cannot be read",
        ),
        (
            "OTEL_EXPORTER_OTLP_CLIENT_KEY",
            "key.pem",
            "no client certificate",
        ),
        ("OTEL_TRACES_EXPORTER", "console", "not \"console\""),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=b,s3cret", "the entry 2"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a b=s3cret", "the entry 1"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "a=s3cret%0a", "the entry 1"),
        ("OTEL_RESOURCE_ATTRIBUTES", "a=%zz", "the entry 1"),
        (
            "OTEL_EXPORTER_OTLP_CERTIFICATE",
            "empty.pem",
            "empty.pem has no usable certificate",
        ),
    ] {
        let error = error(&[(name, value)]);
        assert!(
            error.starts_with(name) && error.contains(message),
            "{error}"
        );
        assert_eq!(error.lines().count(), 1, "{error}");
        assert!(!error.contains("s3cret"), "{error}");
    }
    // An empty variable is not set, and a parent that is not valid is none.
    config(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", ""),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", ""),
        ("OTEL_EXPORTER_OTLP_CERTIFICATE", "ca.pem"),
        ("TRACEPARENT", "00-0-0-0"),
    ])
    .unwrap();
}

/// An answer that asks for patience is no loss.
#[test]
fn a_collector_that_is_busy_gets_the_batch_again() {
    let busy = Some((503, "Retry-After: 1\r\n", ""));
    let collector = Collector::new(vec![busy, None]);
    let config = collector.config(&[("OTEL_LOGS_EXPORTER", "none")]);
    let stream = export(config, &small);
    assert!(!stream.contains("warning"), "{stream}");
    let requests = collector.requests("/v1/traces");
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|r| r.body == requests[0].body));
}

/// The pauses grow also if the collector asks for none.
#[test]
fn a_collector_that_asks_for_no_pause_gets_few_requests() {
    let busy = Some((503, "Retry-After: 0\r\n", ""));
    let collector = Collector::new(vec![busy; 1000]);
    let config = collector.config(&[
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "2000"),
    ]);
    let stream = export(config, &small);
    assert!(stream.contains("did not get 2 spans"), "{stream}");
    assert_eq!(collector.requests("/v1/traces").len(), 2);
}

/// A full batch is not a reason to ask again before the collector wants it.
#[test]
fn a_pause_that_is_longer_than_the_time_of_a_batch_holds() {
    let busy = Some((503, "Retry-After: 60\r\n", ""));
    let collector = Collector::new(vec![busy; 1000]);
    let config = collector.config(&[("OTEL_LOGS_EXPORTER", "none")]);
    let stream = export(config, &|sink| {
        many(sink, 600);
        std::thread::sleep(Duration::from_millis(1500));
        // The end of the run asks once more, for the first batch.
        assert_eq!(collector.requests("/v1/traces").len(), 1);
        end(sink, 3);
    });
    assert_eq!(collector.requests("/v1/traces").len(), 2);
    assert!(stream.contains("did not get 601 spans"), "{stream}");
}

/// The end of the run ends a pause, and the batch is sent once more
/// (rnclang/runtime#372).
#[test]
fn a_pause_ends_with_the_run() {
    let busy = Some((503, "Retry-After: 30\r\n", ""));
    let collector = Collector::new(vec![busy; 1000]);
    let config = collector.config(&[
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_EXPORTER_OTLP_TIMEOUT", "50000"),
    ]);
    let begin = Instant::now();
    let stream = export(config, &|sink| {
        many(sink, 600);
        let start = Instant::now();
        while collector.requests("/v1/traces").is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20), "no request");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The answer is on its way.
        std::thread::sleep(Duration::from_millis(300));
        end(sink, 3);
    });
    assert!(
        begin.elapsed() < Duration::from_secs(25),
        "{:?}",
        begin.elapsed()
    );
    assert_eq!(collector.requests("/v1/traces").len(), 2);
    assert!(stream.contains("did not get 601 spans"), "{stream}");
}

#[test]
fn what_is_lost_is_one_warning() {
    let more = "{\"partialSuccess\":{\"rejectedSpans\":\"18446744073709551615\"}}";
    let refused = "{\"partialSuccess\":{\"rejectedSpans\":\"1\",\"errorMessage\":\"too\\nold\"}}";
    for (reply, warning) in [
        (
            Some((400, "", "")),
            "did not get 2 spans: the collector answered with the status 400",
        ),
        (
            Some((200, "", refused)),
            "did not get 1 span: the collector refused them: tooold",
        ),
        // No collector refuses more than it got.
        (
            Some((200, "", more)),
            "did not get 2 spans: the collector refused them",
        ),
    ] {
        let collector = Collector::new(vec![reply]);
        let config = collector.config(&[("OTEL_LOGS_EXPORTER", "none")]);
        let stream = export(config, &small);
        let lines: Vec<&str> = stream.lines().collect();
        assert_eq!(collector.requests("/v1/traces").len(), 1);
        assert!(lines[2].contains("\"event\":\"warning\""), "{stream}");
        assert!(lines[2].contains(warning), "{stream}");
        assert!(lines[3].contains("\"event\":\"end\""), "{stream}");
        assert_eq!(lines.len(), 4);
    }
}

/// Nobody listens, or the collector does not answer: the end of the run waits
/// for the time that the variable gives, and a cancellation ends the wait.
#[test]
fn a_collector_that_is_away_does_not_hold_the_run() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let endpoint = format!("http://127.0.0.1:{port}");
    let vars = |timeout| {
        [
            ("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint.as_str()),
            ("OTEL_EXPORTER_OTLP_TIMEOUT", timeout),
        ]
    };
    let begin = Instant::now();
    let stream = export(config(&vars("300")).unwrap(), &small);
    assert!(begin.elapsed() >= Duration::from_millis(300));
    assert!(begin.elapsed() < Duration::from_secs(5));
    assert!(stream.contains("did not get 2 spans"), "{stream}");

    // Also if the run and its cleanup were canceled before.
    for before in [0, 1, 2, 3] {
        let clock = SystemClock::new();
        let canceler = clock.canceler();
        (0..before).for_each(|_| canceler.request());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            canceler.request();
        });
        let begin = Instant::now();
        let stream = export_on(&clock, config(&vars("60000")).unwrap(), &small);
        let took = begin.elapsed();
        assert!(took >= Duration::from_millis(250), "{before}: {took:?}");
        assert!(took < Duration::from_secs(20), "{before}: {took:?}");
        assert!(stream.contains("did not get 2 spans"), "{stream}");
        assert!(stream.contains("\"event\":\"end\""), "{stream}");
    }

    drop(silent);
    let stream = export(config(&vars("300")).unwrap(), &small);
    assert!(stream.contains("was not reached"), "{stream}");
}

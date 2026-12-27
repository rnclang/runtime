//! Secrets: redaction by the marks of the tables, and the sources of a
//! program (secrets.md, sections 3, 7 and 8; design/runtime.md, section 8).

use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use rcl_rt::cli::secrets::{self, Outside, Source};
use rcl_rt::cli::{self, ArgError, Bound, Input, Origin, Parameter};
use rcl_rt::clock::{ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Level, Match, Module, Param, Part, Program, Scenario, Sequence,
    Settings, Step,
};
use rcl_rt::event::Position;
use rcl_rt::event::json::Json;
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::Posix;
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine, Stream};
use rcl_rt::op::{EXEC, FAIL, FILE, HTTP_GET};
use rcl_rt::secure::Wiped;
use rcl_rt::value::{Type, Value};
use rcl_rt::{Code, Pos};

const SECRET: &str = "s3cr3t-Value-42";

/// A machine that keeps every process that it starts and answers with an
/// output that repeats the secret, as a program that got it can do.
#[derive(Default)]
struct Recorder {
    requests: Mutex<Vec<ExecRequest>>,
}

impl Machine for Recorder {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        _: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.requests.lock().unwrap().push(request.clone());
        let stdout = format!("token={SECRET}\n").into_bytes();
        let stderr = format!("warning: {SECRET}\n").into_bytes();
        output(Stream::Stdout, &stdout);
        output(Stream::Stderr, &stderr);
        Ok(ExecResult {
            exit: Exit::Code(0),
            stdout,
            stderr,
            stopped: None,
            alone: false,
            fate: rcl_rt::host::Fate::Ended,
        })
    }
}

/// An argument that reads the slot `slot` of the frame around the frame of
/// its step: the secret of the scenario or of the module.
fn secret(pos: u32, slot: usize, level: Level) -> Expr {
    Expr::new(Pos(pos), move |_, frame| Ok(frame.get(1, slot).clone())).level(level)
}

fn constant(pos: u32, value: Value) -> Expr {
    Expr::new(Pos(pos), move |_, _| Ok(value.clone()))
}

fn program(steps: Vec<Step>) -> Program {
    Program {
        positions: (1..=8).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![Param::secret("token", 0)],
            seq: Sequence::new(1, steps),
        },
    }
}

/// Runs the program with the secret bound and gives the JSON events.
fn events(program: &Program, machine: &dyn Machine) -> (String, Option<Code>) {
    let clock = ManualClock::new(Timestamp::default());
    let mut out = Vec::new();
    let result = {
        let mut sink = Json::new(&mut out).verbose(true);
        rcl_rt::engine::run(
            program,
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![Some(Value::str(SECRET))],
        )
    };
    (
        String::from_utf8(out).unwrap(),
        result.error.map(|e| e.code),
    )
}

/// `exec ["tool", "--login"]` with the secret in `env` and in `stdin`. The
/// output of the process is sensitive, because it got the secret.
fn exec_with_secret() -> Step {
    let cmd = Value::list(vec![Value::str("tool"), Value::str("--login")]);
    let env = Expr::new(Pos(3), |_, frame| {
        Value::map(vec![
            (Value::str("LANG"), Value::str("C")),
            (Value::str("TOKEN"), frame.get(1, 0).clone()),
        ])
        .map_err(|_| unreachable!("two keys"))
    })
    .level(Level::Sensitive);
    let stdin = Expr::new(Pos(4), |_, frame| {
        let text = frame.get(1, 0).as_str().unwrap().to_owned();
        Ok(Value::bytes(text.into_bytes()))
    })
    .level(Level::Sensitive);
    Step::Invoke(
        Invocation::new(&EXEC, Pos(0))
            .arg("cmd", constant(1, cmd))
            .unwrap()
            .arg("env", env)
            .unwrap()
            .parts(vec![Part::Key("TOKEN".to_owned())])
            .arg("stdin", stdin)
            .unwrap()
            .sensitive(vec!["stdout".into(), "stderr".into(), "text".into()]),
    )
}

#[test]
fn a_secret_in_env_and_stdin_is_in_no_argument_and_no_event() {
    let machine = Recorder::default();
    let (events, error) = events(&program(vec![exec_with_secret()]), &machine);
    assert_eq!(error, None, "{events}");
    let requests = machine.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    // The secret reached the process, through its environment and its
    // input, and through nothing else.
    assert!(request.cmd.iter().all(|word| !word.contains(SECRET)));
    assert!(
        request
            .env
            .contains(&("TOKEN".to_owned(), SECRET.to_owned()))
    );
    assert_eq!(request.stdin, SECRET.as_bytes());
    assert!(!events.contains(SECRET), "{events}");
    assert!(
        events.contains(r#""env":{"$map":{"LANG":"C","TOKEN":{"$redacted":true}}}"#),
        "{events}"
    );
    assert!(events.contains(r#""stdin":{"$redacted":true}"#), "{events}");
    assert!(
        events.contains(r#""stdout":{"$redacted":true}"#),
        "{events}"
    );
    // No piece of a sensitive stream is reported.
    assert!(!events.contains(r#""event":"output""#), "{events}");
}

#[test]
fn a_list_written_in_place_is_redacted_part_by_part() {
    let cmd = Expr::new(Pos(1), |_, frame| {
        Ok(Value::list(vec![
            Value::str("tool"),
            Value::str("--token"),
            frame.get(1, 0).clone(),
        ]))
    })
    .level(Level::Marked);
    let step = Step::Invoke(
        Invocation::new(&EXEC, Pos(0))
            .arg("cmd", cmd)
            .unwrap()
            .parts(vec![Part::Index(2)]),
    );
    let machine = Recorder::default();
    let (events, _) = events(&program(vec![step]), &machine);
    assert!(
        events.contains(r#""cmd":["tool","--token",{"$redacted":true}]"#),
        "{events}"
    );
    // The output of a step without sensitive fields is public: the
    // checker decides that, and the engine does not search it.
    assert!(events.contains(r#""event":"output""#), "{events}");
}

#[test]
fn an_error_of_a_sensitive_value_quotes_nothing() {
    let failing = |level: Level| {
        Expr::new(Pos(2), |_, frame| {
            let text = frame.get(0, 0).as_str().unwrap();
            Err(rcl_rt::engine::Stop::Error(rcl_rt::EvalError::new(
                Code(4001),
                Pos(2),
                format!("{text:?} is not an int"),
            )))
        })
        .level(level)
    };
    for (level, quoted) in [(Level::Public, true), (Level::Sensitive, false)] {
        let step = Step::Value {
            slot: 0,
            expr: failing(level),
        };
        let mut p = program(vec![step]);
        p.scenario.seq.slots = 1;
        let (events, error) = events(&p, &Recorder::default());
        assert_eq!(error, Some(Code(4001)));
        assert_eq!(events.contains(SECRET), quoted, "{level:?}: {events}");
    }
}

/// A message that a step makes itself names a public value and leaves out
/// one that is not public.
#[test]
fn a_message_names_only_a_public_value() {
    let matching = |level: Level| {
        Step::Match(Match {
            pos: Pos(0),
            subject: secret(1, 0, level),
            cases: vec![(
                constant(2, Value::str("other")),
                Arc::new(Sequence::new(0, vec![])),
            )],
            otherwise: None,
            slot: None,
        })
    };
    // A map whose name is the secret and `more`, as `json.decode` can give
    // it for a text that is a secret.
    let named = |more: &'static str, level: Level| {
        Expr::new(Pos(2), move |_, frame| {
            let name = format!("{}{more}", frame.get(1, 0).as_str().unwrap());
            Value::map(vec![(Value::string(name), Value::str("x"))])
                .map_err(|_| unreachable!("one key"))
        })
        .level(level)
    };
    let env = |level: Level| {
        let cmd = Value::list(vec![Value::str("true")]);
        Step::Invoke(
            Invocation::new(&EXEC, Pos(0))
                .arg("cmd", constant(1, cmd))
                .unwrap()
                .arg("env", named("=", level))
                .unwrap(),
        )
    };
    let headers = |level: Level| {
        Step::Invoke(
            Invocation::new(&HTTP_GET, Pos(0))
                .arg("url", constant(1, Value::str("http://127.0.0.1:1/")))
                .unwrap()
                .arg("headers", named(" x", level))
                .unwrap(),
        )
    };
    type Make<'a> = &'a dyn Fn(Level) -> Step;
    let rows: [(Make<'_>, Code, &str, &str); 3] = [
        (
            &matching,
            Code::NO_MATCHING_CASE,
            "no case fits the subject \"s3cr3t-Value-42\"",
            "no case fits the subject <redacted>",
        ),
        (
            &env,
            Code::INVALID_ARGUMENT,
            "the name \"s3cr3t-Value-42=\" of env contains = or U+0000",
            "the name <redacted> of env contains = or U+0000",
        ),
        (
            &headers,
            Code::INVALID_ARGUMENT,
            "headers of http.get has the name \"s3cr3t-Value-42 x\", which HTTP does not allow",
            "headers of http.get has the name <redacted>, which HTTP does not allow",
        ),
    ];
    for (make, code, public, sensitive) in rows {
        for (level, text) in [
            (Level::Public, public),
            (Level::Marked, sensitive),
            (Level::Sensitive, sensitive),
        ] {
            let (events, error) = events(&program(vec![make(level)]), &Recorder::default());
            assert_eq!(error, Some(code), "{events}");
            let message = text.replace('"', "\\\"");
            assert!(events.contains(&message), "{level:?}, {text}: {events}");
            assert_eq!(
                events.contains(SECRET),
                level == Level::Public,
                "{level:?}, {text}: {events}"
            );
        }
    }
}

/// The output of a step has the level of the expression that gives it. The
/// tables name no sensitive field for a group (rnclang/runtime#252), so the
/// event has to look at the expression. Each iteration has its own event.
#[test]
fn the_output_in_an_event_has_the_level_of_its_expression() {
    // group: steps: exec ["cat"] as read, stdin: token; output: read.stdout
    let steps = |level: Level| {
        let cmd = Value::list(vec![Value::str("cat")]);
        let read = Invocation::new(&EXEC, Pos(1))
            .arg("cmd", constant(2, cmd))
            .unwrap()
            .sensitive(vec!["stdout".into(), "stderr".into(), "text".into()])
            .slot(0);
        let output = Expr::new(Pos(3), |_, frame| {
            let read = frame.get(0, 0).as_record().unwrap();
            Ok(read.field("stdout").unwrap().clone())
        });
        Arc::new(Sequence::new(1, vec![Step::Invoke(read)]).output(output.level(level)))
    };
    let module = |level: Level, operation: bool| {
        Arc::new(Module {
            name: "work".to_owned(),
            file: "work.rcl".to_owned(),
            params: vec![],
            seq: steps(level),
            operation,
            timeout: None,
            once: false,
            manages: None,
        })
    };
    let names = || constant(4, Value::list(vec![Value::str("a"), Value::str("b")]));
    let own = |level: Level| Expr::new(Pos(5), |_, _| Ok(Value::str("own"))).level(level);
    type Make<'a> = &'a dyn Fn(Level) -> Invocation;
    let group = |level| Invocation::group(steps(level), Pos(0));
    let rows: [(&str, Make<'_>, usize, &str); 5] = [
        ("group", &group, 1, "token=s3cr3t-Value-42\\n"),
        (
            "group with each",
            &|level| group(level).each(names()),
            2,
            "token=s3cr3t-Value-42\\n",
        ),
        (
            "module",
            &|level| Invocation::module(module(level, false), Pos(0)),
            1,
            "token=s3cr3t-Value-42\\n",
        ),
        (
            "operation that is a module",
            &|level| Invocation::module(module(level, true), Pos(0)),
            1,
            "token=s3cr3t-Value-42\\n",
        ),
        // Its own output takes the place of the one of the module.
        (
            "module with its own output",
            &|level| Invocation::module(module(Level::Sensitive, false), Pos(0)).output(own(level)),
            1,
            "own",
        ),
    ];
    for (name, make, count, value) in rows {
        for level in [Level::Public, Level::Marked, Level::Sensitive] {
            let program = program(vec![Step::Invoke(make(level))]);
            let (events, error) = events(&program, &Recorder::default());
            assert_eq!(error, None, "{name}: {events}");
            let shown = format!("\"output\":\"{value}\"");
            let hidden = "\"output\":{\"$redacted\":true}";
            let want = if level == Level::Public {
                [count, 0]
            } else {
                [0, count]
            };
            let got = [
                events.matches(&shown).count(),
                events.matches(hidden).count(),
            ];
            assert_eq!(got, want, "{name}, {level:?}: {events}");
        }
    }
}

/// An argument of a module and a default have the level of their
/// expression, also if the parameter is not a secret.
#[test]
fn an_argument_of_a_module_has_the_level_of_its_expression() {
    for (level, count) in [(Level::Public, 2), (Level::Sensitive, 0)] {
        let default = Expr::new(Pos(2), |_, _| Ok(Value::str(SECRET))).level(level);
        let module = Arc::new(Module {
            name: "deploy".to_owned(),
            file: "deploy.rcl".to_owned(),
            params: vec![
                Param::new("given", 0),
                Param::new("other", 1).default(default, vec![]),
            ],
            seq: Arc::new(Sequence::new(2, vec![])),
            operation: false,
            timeout: None,
            once: false,
            manages: None,
        });
        let step = Invocation::module(module, Pos(0))
            .arg("given", secret(1, 0, level))
            .unwrap();
        let (events, error) = events(&program(vec![Step::Invoke(step)]), &Recorder::default());
        assert_eq!(error, None, "{events}");
        assert_eq!(events.matches(SECRET).count(), count, "{level:?}: {events}");
    }
}

/// The machine of the program, and one behind a shell.
fn on_both(check: impl Fn(&str, &dyn Machine)) {
    check("local", &Local);
    check("posix", &Posix::new("web", Arc::new(Spawn::new())));
}

/// How a test marks what a message could quote.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    /// Every value is public.
    None,
    /// The level of the value.
    Value(Level),
    /// Only the result fields are marked.
    Fields,
    /// The step has `sensitive: true`.
    Step,
    /// The step is inside an operation that is a module, such as
    /// `file.line`, and the operation has `sensitive: true`.
    Around,
}

impl Mark {
    fn level(self) -> Level {
        match self {
            Mark::Value(level) => level,
            _ => Level::Public,
        }
    }

    /// The step `inv`, or the operation around it. `fields` are the fields
    /// of its result that `sensitive: true` covers.
    fn step(self, inv: Invocation, fields: &[&str]) -> Step {
        let fields = || fields.iter().map(|f| (*f).to_owned()).collect();
        match self {
            Mark::None | Mark::Value(_) => Step::Invoke(inv),
            Mark::Fields => Step::Invoke(inv.sensitive(fields())),
            Mark::Step => Step::Invoke(inv.sensitive(fields()).private()),
            Mark::Around => {
                let module = Module {
                    name: "file.line".to_owned(),
                    file: "std/prelude/file-line.rcl".to_owned(),
                    params: vec![Param::new("token", 0)],
                    seq: Arc::new(Sequence::new(1, vec![Step::Invoke(inv)])),
                    operation: true,
                    timeout: None,
                    once: false,
                    manages: None,
                };
                Step::Invoke(
                    Invocation::module(Arc::new(module), Pos(6))
                        .arg("token", secret(7, 0, Level::Public))
                        .unwrap()
                        .sensitive(vec!["output".to_owned()])
                        .private(),
                )
            }
        }
    }
}

/// The command of `validate` can quote the new content, so its standard
/// error is in the message only if everything that it knows is public. What
/// the author needs stays: the program and how it ended
/// (operations.md, section 4.2; secrets.md, section 7).
#[test]
fn a_refused_file_quotes_standard_error_only_if_all_is_public() {
    let dir = std::env::temp_dir().join(format!("rcl-secrets-validate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.conf");
    let refused =
        |quote: &str| format!("sh refused the new file: it ended with the exit code 1: {quote}");
    let shown = refused(SECRET);
    let hidden = refused("<redacted>");
    let private = hidden.replacen("sh refused", "the command of validate refused", 1);
    on_both(|name, machine| {
        for (content, validate, mark, text) in [
            (Level::Public, Level::Public, Mark::None, &shown),
            (Level::Marked, Level::Public, Mark::None, &hidden),
            (Level::Sensitive, Level::Public, Mark::None, &hidden),
            (Level::Public, Level::Sensitive, Mark::None, &hidden),
            (Level::Public, Level::Public, Mark::Fields, &hidden),
            (Level::Public, Level::Public, Mark::Step, &private),
            (Level::Public, Level::Public, Mark::Around, &private),
        ] {
            let command = ["sh", "-c", "cat \"$1\" >&2; exit 1", "check"];
            let command = Value::list(command.map(Value::str).to_vec());
            // The first word is written in place and stays public.
            let parts = match validate {
                Level::Public => vec![],
                _ => vec![Part::Index(3)],
            };
            let inv = Invocation::new(&FILE, Pos(0))
                .arg("path", constant(1, Value::str(path.to_str().unwrap())))
                .unwrap()
                .arg("content", secret(2, 0, content))
                .unwrap()
                .arg("validate", constant(3, command).level(validate))
                .unwrap()
                .parts(parts);
            let what = format!("{name}, {content:?}, {validate:?}, {mark:?}");
            let (events, error) = events(&program(vec![mark.step(inv, &["output"])]), machine);
            assert_eq!(error, Some(Code::VALIDATION_FAILED), "{what}: {events}");
            // The whole message, so that nothing can follow the quote.
            let message = format!("\"message\":\"{text}\"");
            assert!(events.contains(&message), "{what}: {events}");
            assert!(!path.exists(), "{what}");
        }
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A message names a program only if its word is public. The word stays in
/// the message when only another argument or the result is marked.
#[test]
fn a_message_names_a_program_only_if_its_word_is_public() {
    let output = ["stdout", "stderr", "text"];
    on_both(|name, machine| {
        for (mark, parts, named) in [
            (Mark::None, vec![], true),
            (Mark::Value(Level::Marked), vec![Part::Index(0)], false),
            (Mark::Value(Level::Marked), vec![Part::Index(1)], true),
            (Mark::Value(Level::Sensitive), vec![], false),
            (Mark::Fields, vec![], true),
            (Mark::Step, vec![], false),
            (Mark::Around, vec![], false),
        ] {
            let cmd = Expr::new(Pos(1), |_, frame| {
                Ok(Value::list(vec![frame.get(1, 0).clone(), Value::str("-v")]))
            })
            .level(mark.level());
            let inv = Invocation::new(&EXEC, Pos(0))
                .arg("cmd", cmd)
                .unwrap()
                .parts(parts.clone());
            let what = format!("{name}, {mark:?}, {parts:?}");
            let (events, error) = events(&program(vec![mark.step(inv, &output)]), machine);
            assert_eq!(error, Some(Code::PROGRAM_NOT_FOUND), "{what}: {events}");
            let message = if named {
                format!("\"message\":\"{SECRET} is not in PATH\"")
            } else {
                "\"message\":\"the program is not in PATH\"".to_owned()
            };
            assert!(events.contains(&message), "{what}: {events}");
        }
    });
}

#[test]
fn the_reason_for_a_file_failure_survives_a_private_path() {
    let dir = std::env::temp_dir().join(format!("rcl-missing-parent-{}", std::process::id()));
    assert!(!dir.exists());
    let path = dir.join("account-marker.conf");
    on_both(|name, machine| {
        for mark in [Mark::None, Mark::Fields, Mark::Step, Mark::Around] {
            let inv = Invocation::new(&FILE, Pos(0))
                .arg("path", constant(1, Value::str(path.to_str().unwrap())))
                .unwrap()
                .arg("content", constant(2, Value::str("text")))
                .unwrap();
            let step = mark.step(inv, &["output"]);
            let (events, error) = events(&program(vec![step]), machine);
            let visible = matches!(mark, Mark::None | Mark::Fields);
            let what = format!("{name}, {mark:?}: {events}");
            assert_eq!(error, Some(Code::FILE_NOT_FOUND), "{what}");
            assert_eq!(events.contains("account-marker"), visible, "{what}");
            assert!(events.contains("does not exist"), "{what}");
        }
    });
}

/// A script of a machine can name what it found in a file, such as the
/// interpreter in the first line of a program. That is a quote too.
#[test]
fn a_message_names_an_interpreter_only_if_all_is_public() {
    let dir = std::env::temp_dir().join(format!("rcl-secrets-script-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tool");
    std::fs::write(&path, format!("#!/no/{SECRET}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = path.to_str().unwrap();
    on_both(|name, machine| {
        for mark in [Mark::None, Mark::Step] {
            let cmd = Value::list(vec![Value::str(path)]);
            let inv = Invocation::new(&EXEC, Pos(0))
                .arg("cmd", constant(1, cmd))
                .unwrap();
            let step = mark.step(inv, &["stdout", "stderr", "text"]);
            let (events, error) = events(&program(vec![step]), machine);
            assert_eq!(
                error,
                Some(Code::START_FAILED),
                "{name}, {mark:?}: {events}"
            );
            assert_eq!(events.contains(path), mark == Mark::None, "{events}");
            let called = if mark == Mark::None {
                path
            } else {
                "the program"
            };
            let text = format!("{called} cannot be started: its interpreter ");
            assert!(events.contains(&text), "{name}, {mark:?}: {events}");
            // This machine does not say which interpreter it is.
            let shown = mark == Mark::None && name == "posix";
            assert_eq!(events.contains(SECRET), shown, "{name}, {mark:?}: {events}");
        }
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The key of an iteration has the level of the collection, and the index
/// tells the iterations apart (events.md, section 3).
#[test]
fn the_key_of_an_iteration_over_a_secret_map_is_redacted() {
    for (level, key) in [
        (Level::Public, format!("{SECRET:?}")),
        (Level::Sensitive, r#"{"$redacted":true}"#.to_owned()),
    ] {
        let each = Expr::new(Pos(1), |_, frame| {
            Value::map(vec![(frame.get(1, 0).clone(), Value::str("x"))])
                .map_err(|_| unreachable!("one key"))
        })
        .level(level);
        let step = Step::Invoke(
            Invocation::new(&EXEC, Pos(0))
                .arg("cmd", constant(2, Value::list(vec![Value::str("true")])))
                .unwrap()
                .sensitive(vec!["stdout".into(), "stderr".into(), "text".into()])
                .each(each),
        );
        let (events, error) = events(&program(vec![step]), &Recorder::default());
        assert_eq!(error, None, "{events}");
        for event in ["started", "finished"] {
            let line = events
                .lines()
                .find(|l| {
                    l.contains(&format!(r#""event":"{event}""#)) && l.contains(r#""index":0"#)
                })
                .unwrap_or_else(|| panic!("no {event}: {events}"));
            assert!(
                line.contains(&format!(r#""index":0,"key":{key}"#)),
                "{line}"
            );
        }
        assert_eq!(events.contains(SECRET), level.is_public(), "{events}");
    }
}

/// The lines of `events` with the event `event`.
fn lines<'a>(events: &'a str, event: &str) -> Vec<&'a str> {
    let event = format!(r#""event":"{event}""#);
    events.lines().filter(|l| l.contains(&event)).collect()
}

/// `sensitive: true` hides every argument and the key of an iteration,
/// although their expressions are public (secrets.md, section 7.1).
#[test]
fn a_private_step_shows_no_argument_and_no_key() {
    let each = Expr::new(Pos(1), |_, frame| {
        Value::map(vec![(frame.get(1, 0).clone(), Value::str("x"))])
            .map_err(|_| unreachable!("one key"))
    });
    let cmd = Expr::new(Pos(2), |_, frame| {
        Ok(Value::list(vec![
            Value::str("tool"),
            frame.get(1, 0).clone(),
        ]))
    });
    let step = Invocation::new(&EXEC, Pos(0))
        .title(constant(3, Value::str("Setting the password")))
        .arg("cmd", cmd)
        .unwrap()
        .sensitive(vec!["stdout".into(), "stderr".into(), "text".into()])
        .private()
        .each(each);
    let machine = Recorder::default();
    let (events, error) = events(&program(vec![Step::Invoke(step)]), &machine);
    assert_eq!(error, None, "{events}");
    assert_eq!(machine.requests.lock().unwrap()[0].cmd[1], SECRET);
    assert!(!events.contains(SECRET), "{events}");
    let started = lines(&events, "started")[0];
    for part in [
        r#""index":0,"key":{"$redacted":true}"#,
        r#""args":{"cmd":{"$redacted":true}}"#,
        r#""title":"Setting the password""#,
    ] {
        assert!(started.contains(part), "{part}: {started}");
    }
}

/// The steps inside a module that is invoked with `sensitive: true` show
/// nothing either: no argument, no key around them, no output, no field of
/// a result and no text of a failure. A hook of the invocation does.
#[test]
fn a_private_module_hides_the_steps_inside_it() {
    let read = |pos| Expr::new(Pos(pos), |_, frame| Ok(frame.get(1, 0).clone()));
    let words = |pos| {
        Expr::new(Pos(pos), |_, frame| {
            Ok(Value::list(vec![
                Value::str("tool"),
                frame.get(1, 0).clone(),
            ]))
        })
    };
    let run = Invocation::new(&EXEC, Pos(4)).arg("cmd", words(5)).unwrap();
    let fail = Invocation::new(&FAIL, Pos(6)).arg("text", read(7)).unwrap();
    let module = Module {
        name: "account".to_owned(),
        file: "account.rcl".to_owned(),
        params: vec![Param::new("password", 0)],
        seq: Arc::new(Sequence::new(
            1,
            vec![Step::Invoke(run), Step::Invoke(fail)],
        )),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    };
    let hook = Invocation::new(&EXEC, Pos(2))
        .arg(
            "cmd",
            constant(3, Value::list(vec![Value::str("clean-up")])),
        )
        .unwrap();
    let each = Expr::new(Pos(1), |_, frame| {
        Value::map(vec![(frame.get(1, 0).clone(), Value::str("x"))])
            .map_err(|_| unreachable!("one key"))
    });
    let step = Invocation::module(Arc::new(module), Pos(0))
        .arg("password", read(1))
        .unwrap()
        .sensitive(vec!["output".into()])
        .private()
        .each(each)
        .always(Arc::new(Sequence::new(0, vec![Step::Invoke(hook)])));
    let machine = Recorder::default();
    let (events, error) = events(&program(vec![Step::Invoke(step)]), &machine);
    assert_eq!(error, Some(Code::EXPLICIT_FAILURE), "{events}");
    let before = events.split("clean-up").next().unwrap();
    assert!(!before.contains(SECRET), "{events}");
    let started = lines(&events, "started");
    assert_eq!(started.len(), 4, "{events}");
    assert!(started[0].contains(r#""args":{"password":{"$redacted":true}}"#));
    assert!(started[1].contains(r#""args":{"cmd":{"$redacted":true}}"#));
    assert!(started[1].contains(r#""index":0,"key":{"$redacted":true}"#));
    assert!(started[2].contains(r#""args":{"text":{"$redacted":true}}"#));
    assert!(
        started[3].contains(r#""cmd":["clean-up"]"#),
        "{}",
        started[3]
    );
    // Only the output of the hook is reported.
    let output = lines(&events, "output");
    assert_eq!(output.len(), 2, "{events}");
    assert!(
        output.iter().all(|l| l.contains(r#""at":"main.rcl:3:1""#)),
        "{events}"
    );
    // The common fields of a result stay.
    let ran = lines(&events, "finished")[0];
    assert!(ran.contains(r#""status":"success""#), "{ran}");
    assert!(ran.contains(r#""stdout":{"$redacted":true}"#), "{ran}");
}

/// The mode of a new file follows the level of its content, which the
/// property `sensitive` does not change (secrets.md, section 7.1).
#[test]
fn a_private_file_gets_the_usual_mode() {
    let dir = std::env::temp_dir().join(format!("rcl-secrets-mode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.conf");
    on_both(|name, machine| {
        for (level, mode) in [(Level::Public, 0o644), (Level::Sensitive, 0o600)] {
            let step = Invocation::new(&FILE, Pos(0))
                .arg("path", constant(1, Value::str(path.to_str().unwrap())))
                .unwrap()
                .arg("content", secret(2, 0, level))
                .unwrap()
                .sensitive(vec!["output".into()])
                .private();
            let (events, error) = events(&program(vec![Step::Invoke(step)]), machine);
            assert_eq!(error, None, "{name}: {events}");
            assert!(!events.contains(SECRET), "{name}: {events}");
            assert!(!events.contains("app.conf"), "{name}: {events}");
            let found = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(found & 0o777, mode, "{name}, {level:?}");
            std::fs::remove_file(&path).unwrap();
        }
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_secret_of_a_module_is_redacted_in_its_invocation() {
    let inner = Step::Invoke(
        Invocation::new(&EXEC, Pos(5))
            .arg("cmd", constant(6, Value::list(vec![Value::str("login")])))
            .unwrap()
            .arg(
                "stdin",
                Expr::new(Pos(7), |_, frame| {
                    let text = frame.get(1, 1).as_str().unwrap().to_owned();
                    Ok(Value::bytes(text.into_bytes()))
                })
                .level(Level::Sensitive),
            )
            .unwrap()
            .sensitive(vec!["stdout".into(), "stderr".into(), "text".into()]),
    );
    let module = Arc::new(Module {
        name: "login".to_owned(),
        file: "login.rcl".to_owned(),
        params: vec![Param::new("user", 0), Param::secret("password", 1)],
        seq: Arc::new(Sequence::new(2, vec![inner])),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    });
    let step = Step::Invoke(
        Invocation::module(module, Pos(0))
            .arg("user", constant(1, Value::str("admin")))
            .unwrap()
            .arg("password", secret(2, 0, Level::Sensitive))
            .unwrap(),
    );
    let (events, error) = events(&program(vec![step]), &Recorder::default());
    assert_eq!(error, None, "{events}");
    assert!(
        events.contains(r#""args":{"user":"admin","password":{"$redacted":true}}"#),
        "{events}"
    );
    assert!(!events.contains(SECRET), "{events}");
}

/// What a test gives as the outside of a program.
#[derive(Default)]
struct Fake {
    vars: Vec<(&'static str, &'static str)>,
    files: Vec<(&'static str, &'static [u8])>,
    fds: Vec<(i32, &'static [u8])>,
    terminal: Option<&'static str>,
    prompts: RefCell<Vec<String>>,
}

impl Outside for Fake {
    fn var(&self, name: &str) -> Option<OsString> {
        self.vars
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| OsString::from(v))
    }

    fn file(&self, path: &str) -> io::Result<Wiped> {
        self.files
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, b)| Wiped(b.to_vec()))
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn fd(&self, fd: i32) -> io::Result<Wiped> {
        self.fds
            .iter()
            .find(|(n, _)| *n == fd)
            .map(|(_, b)| Wiped(b.to_vec()))
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBADF))
    }

    fn prompt(&self, question: &str) -> Option<io::Result<Wiped>> {
        let answer = self.terminal?;
        self.prompts.borrow_mut().push(question.to_owned());
        Some(Ok(Wiped(answer.as_bytes().to_vec())))
    }
}

fn params() -> Vec<Parameter> {
    vec![
        Parameter::new("release", Type::String),
        Parameter::secret("token", Type::String),
        Parameter::secret("key", Type::Bytes),
    ]
}

fn argv(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

/// The error for the option `--name` of the secret `name`.
fn no_option(name: &str) -> String {
    format!("--{name}: {name} is a secret: give it with --secret-env, --secret-file or --secret-fd")
}

/// Binds the arguments and obtains the secrets: the value of each secret
/// as text, or the errors.
fn obtain(words: &[&str], outside: &Fake) -> Result<Vec<String>, Vec<String>> {
    let params = params();
    let read = |_: Input<'_>| Err(io::Error::from(io::ErrorKind::NotFound));
    let mut all = vec!["--release=1".to_owned()];
    all.extend(words.iter().map(|w| (*w).to_owned()));
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let options = match cli::bind(&params, &argv(&all), &read) {
        Ok(Bound::Run(_, options)) => options,
        Ok(_) => panic!("not a run"),
        Err(errors) => return Err(errors.into_iter().map(|e| e.message).collect()),
    };
    secrets::obtain(&params, &options.secrets, options.more_secrets, outside)
        .map(|values| {
            values
                .into_iter()
                .map(|(i, v)| match v.as_str() {
                    Some(s) => format!("{}={s}", params[i].name),
                    None => format!("{}={:?}", params[i].name, v.as_bytes().unwrap()),
                })
                .collect()
        })
        .map_err(|errors| {
            errors
                .into_iter()
                .map(|ArgError { message }| message)
                .collect()
        })
}

/// A row: its name, the options, the outside, and the values or errors.
type SourceRow = (
    &'static str,
    &'static [&'static str],
    Fake,
    Result<Vec<String>, Vec<String>>,
);

#[test]
fn the_first_source_that_applies_gives_the_value() {
    let ok = |v: &[&str]| Ok(v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    let rows: Vec<SourceRow> = vec![
        (
            "options of the three kinds",
            &["--secret-env", "token=TOKEN", "--secret-fd=key=3"],
            Fake {
                vars: vec![("TOKEN", "from-env")],
                fds: vec![(3, b"\x00\xff\n")],
                ..Fake::default()
            },
            ok(&["token=from-env", "key=[0, 255, 10]"]),
        ),
        (
            "a file gives a string without one line end",
            &["--secret-file", "token=t.txt", "--secret-file=key=k.bin"],
            Fake {
                files: vec![("t.txt", b"line\r\n\n"), ("k.bin", b"ab\r\n")],
                ..Fake::default()
            },
            ok(&["token=line\r\n", "key=[97, 98, 13, 10]"]),
        ),
        (
            "an option wins over the variable, the variable over the prompt",
            &["--secret-env=token=MINE"],
            Fake {
                vars: vec![
                    ("MINE", "mine"),
                    ("RUNCIL_SECRET_token", "variable"),
                    ("RUNCIL_SECRET_key", "text"),
                ],
                terminal: Some("typed"),
                ..Fake::default()
            },
            ok(&["token=mine", "key=[116, 101, 120, 116]"]),
        ),
        (
            "a prompt on the terminal",
            &[],
            Fake {
                terminal: Some("typed"),
                ..Fake::default()
            },
            ok(&["token=typed", "key=[116, 121, 112, 101, 100]"]),
        ),
        (
            "an empty value is a value",
            &[],
            Fake {
                vars: vec![("RUNCIL_SECRET_token", ""), ("RUNCIL_SECRET_key", "")],
                ..Fake::default()
            },
            ok(&["token=", "key=[]"]),
        ),
        (
            "all secrets that cannot be obtained are reported together",
            &["--secret-env=token=UNSET"],
            Fake::default(),
            Err(vec![
                "the secret token: the variable UNSET is not set".to_owned(),
                "the secret key: no source gives it: use --secret-env, --secret-file or \
                 --secret-fd, set RUNCIL_SECRET_key, or run the program on a terminal"
                    .to_owned(),
            ]),
        ),
        (
            "a descriptor that is not open, a file that is missing",
            &["--secret-fd=token=9", "--secret-file=key=nope"],
            Fake::default(),
            Err(vec![
                format!(
                    "the secret token: the file descriptor 9 cannot be read: {}",
                    io::Error::from_raw_os_error(libc::EBADF)
                ),
                format!(
                    "the secret key: the file nope cannot be read: {}",
                    io::Error::from(io::ErrorKind::NotFound)
                ),
            ]),
        ),
        (
            "a string that is not UTF-8",
            &["--secret-fd=token=3"],
            Fake {
                fds: vec![(3, b"\xff")],
                vars: vec![("RUNCIL_SECRET_key", "k")],
                ..Fake::default()
            },
            Err(vec![
                "the secret token: the value is not valid UTF-8".to_owned(),
            ]),
        ),
        (
            "several secrets from one descriptor",
            &["--secrets-fd=3"],
            Fake {
                fds: vec![(3, br#"{"key": {"$bytes": "AP8="}, "token": "a\nb\n"}"#)],
                vars: vec![("RUNCIL_SECRET_token", "variable")],
                ..Fake::default()
            },
            ok(&["token=a\nb\n", "key=[0, 255]"]),
        ),
        (
            "an option for one secret wins over the object, the object over the variable",
            &["--secrets-fd", "3", "--secret-env=token=MINE"],
            Fake {
                fds: vec![(3, br#"{"token": "object"}"#)],
                vars: vec![("MINE", "mine"), ("RUNCIL_SECRET_key", "text")],
                ..Fake::default()
            },
            ok(&["token=mine", "key=[116, 101, 120, 116]"]),
        ),
        (
            "an object with a wrong name and wrong values, without the values",
            &["--secrets-fd=3"],
            Fake {
                fds: vec![(3, br#"{"other": "hush", "token": 71, "key": "hush"}"#)],
                ..Fake::default()
            },
            Err(vec![
                "the option --secrets-fd: the scenario has no secret \"other\"".to_owned(),
                "the secret token: --secrets-fd gives no string".to_owned(),
                "the secret key: --secrets-fd gives no {\"$bytes\": \"…\"} with a text in base64"
                    .to_owned(),
            ]),
        ),
        (
            "an object that is not complete",
            &["--secrets-fd=3"],
            Fake {
                fds: vec![(3, br#"{"token": "hush", "ke"#)],
                vars: vec![("RUNCIL_SECRET_token", "t"), ("RUNCIL_SECRET_key", "k")],
                ..Fake::default()
            },
            Err(vec![
                "the option --secrets-fd: the text is not one complete JSON object".to_owned(),
            ]),
        ),
        (
            "a descriptor for several secrets that is not open",
            &["--secrets-fd=9"],
            Fake {
                vars: vec![("RUNCIL_SECRET_token", "t"), ("RUNCIL_SECRET_key", "k")],
                ..Fake::default()
            },
            Err(vec![format!(
                "the option --secrets-fd: the file descriptor 9 cannot be read: {}",
                io::Error::from_raw_os_error(libc::EBADF)
            )]),
        ),
        (
            "errors of the options",
            &[
                "--secret-env=release=X",
                "--secret-env",
                "token",
                "--secret-fd=key=-1",
                "--secret-env=token=A",
                "--secret-file=token=B",
            ],
            Fake::default(),
            Err(vec![
                "--secret-env: the scenario has no secret \"release\"".to_owned(),
                "the option --secret-env needs a value name=source".to_owned(),
                "--secret-fd: \"-1\" is not the number of a file descriptor".to_owned(),
                "--secret-file: the secret token is given twice".to_owned(),
            ]),
        ),
        // No message shows what can be the value of a secret.
        (
            "a secret is no option",
            &["--token=hunter2"],
            Fake::default(),
            Err(vec![no_option("token")]),
        ),
        (
            "a secret as an option with the value after it",
            &["--token", "hunter2"],
            Fake::default(),
            Err(vec![no_option("token")]),
        ),
        (
            "a secret as an option twice",
            &["--token", "hunter2", "--token=hunter3", "--key", "-hunter4"],
            Fake::default(),
            Err(vec![
                no_option("token"),
                no_option("token"),
                no_option("key"),
            ]),
        ),
        (
            "a value with spaces",
            &["--token", "hunter2", "hunter3"],
            Fake::default(),
            Err(vec![no_option("token")]),
        ),
        (
            "a secret as an option without a value",
            &["--token"],
            Fake::default(),
            Err(vec![no_option("token")]),
        ),
        (
            "an option without a name",
            &["--=x"],
            Fake::default(),
            Err(vec!["unknown option --".to_owned()]),
        ),
    ];
    for (name, words, fake, want) in rows {
        assert_eq!(obtain(words, &fake), want, "{name}");
    }
}

/// A person who gives a secret like a parameter gets the value back in no
/// message, with a primary parameter and in every spelling of the name.
#[test]
fn no_error_of_an_option_shows_a_secret() {
    let mut size = Parameter::new("size", Type::Int);
    size.primary = true;
    let params = [size, Parameter::secret("apiToken", Type::String)];
    let read = |_: Input<'_>| Err(io::Error::from(io::ErrorKind::NotFound));
    for name in ["--apiToken", "--api-token", "--api_token", "--apitoken"] {
        let inline = format!("{name}=hunter2");
        let rows: [&[&str]; 5] = [
            &["1", &inline],
            &["1", name, "hunter2"],
            &[name, "hunter2", "1"],
            &["--size=1", name, "hunter2", "hunter3"],
            &["1", name, "--hunter2"],
        ];
        for words in rows {
            let errors = cli::bind(&params, &argv(words), &read).unwrap_err();
            let errors: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            let want = no_option("apiToken").replace("--apiToken", name);
            assert_eq!(errors, [want], "{words:?}");
        }
    }
}

#[test]
fn the_prompt_names_the_secret() {
    let fake = Fake {
        terminal: Some("typed"),
        ..Fake::default()
    };
    obtain(&[], &fake).unwrap();
    assert_eq!(*fake.prompts.borrow(), ["Secret token", "Secret key"]);
}

/// The program that starts this one can have asked the question already.
#[test]
fn a_secret_that_is_asked_for_can_come_from_the_object() {
    let mut password = Parameter::secret("password", Type::String);
    password.origin = Origin::Prompt;
    password.doc = Some("Password for the login".into());
    let params = [password];
    let fake = |terminal| Fake {
        fds: vec![(3, br#"{"password": "sent"}"#), (4, b"{}")],
        vars: vec![("RUNCIL_SECRET_password", "variable")],
        terminal,
        ..Fake::default()
    };
    let got = |fd, fake: &Fake| {
        let values = secrets::obtain(&params, &[], Some(fd), fake);
        values.map(|v| v[0].1.as_str().unwrap().to_owned())
    };
    let away = fake(None);
    assert_eq!(got(3, &away).unwrap(), "sent");
    assert_eq!(
        got(4, &away).unwrap_err()[0].message,
        "Password for the login: the program has no terminal to ask on"
    );
    let here = fake(Some("typed"));
    assert_eq!(got(3, &here).unwrap(), "sent");
    assert!(here.prompts.borrow().is_empty());
    assert_eq!(got(4, &here).unwrap(), "typed");
}

#[test]
fn an_argument_file_gives_no_secret() {
    let params = params();
    let read = |_: Input<'_>| Ok("release: \"1\"\ntoken: x\n".to_owned());
    let errors = cli::bind(&params, &argv(&["--args-file", "a.yaml"]), &read).unwrap_err();
    assert_eq!(
        errors[0].message,
        "the argument file a.yaml: /token: token is a secret: give it with --secret-env, \
         --secret-file or --secret-fd"
    );
}

#[test]
fn help_names_the_secrets_without_values() {
    let mut params = params();
    params[1].doc = Some("The token of the registry.".to_owned());
    let text = cli::help("app", &params);
    assert!(
        text.contains(
            "\nSecrets:\n  token <string>\n      The token of the registry.\n  key <bytes>\n"
        ),
        "{text}"
    );
    assert!(text.contains("--secret-fd <name>=<n>"), "{text}");
    assert!(text.contains("--secrets-fd <n>"), "{text}");
    assert!(!text.contains("--token"), "{text}");
}

#[test]
fn a_secret_that_cannot_be_obtained_ends_the_program_with_status_2() {
    let params = params();
    let p = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![
                Param::new("release", 0),
                Param::secret("token", 1),
                Param::secret("key", 2),
            ],
            seq: Sequence::new(3, vec![]),
        },
    };
    let machine = Recorder::default();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let status = cli::run_with(
        "app",
        &p,
        &params,
        &argv(&["--release=1"]),
        &machine,
        &Fake::default(),
        &mut out,
        &mut err,
        rcl_rt::event::text::Style::default(),
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(status, cli::exit::USAGE, "{err}");
    assert_eq!(err.matches("app: the secret ").count(), 2, "{err}");
    assert!(machine.requests.lock().unwrap().is_empty());
}

#[test]
fn source_options_name_their_kind() {
    let params = params();
    let read = |_: Input<'_>| Err(io::Error::from(io::ErrorKind::NotFound));
    let words = argv(&[
        "--release=1",
        "--secret-env=token=T",
        "--secret-file",
        "key=/k",
    ]);
    let Ok(Bound::Run(_, options)) = cli::bind(&params, &words, &read) else {
        panic!("not a run");
    };
    assert_eq!(
        options.secrets,
        [
            (1, Source::Env("T".to_owned())),
            (2, Source::File("/k".to_owned()))
        ]
    );
}

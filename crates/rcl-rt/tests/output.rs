//! The output of processes while they run: `output` events for a sink that
//! asks for them (events.md, section 3), and the text sink with
//! `--verbose`.

use std::sync::Mutex;

use rcl_rt::Pos;
use rcl_rt::clock::{ManualClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{Env, Expr, Invocation, Program, Scenario, Sequence, Settings, Step, run};
use rcl_rt::event::text::{Style, Text};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::host::{ExecRequest, ExecResult, Exit, Failure, Machine, Stream};
use rcl_rt::op::EXEC;
use rcl_rt::value::{Value, notation};

/// A machine whose process prints the pieces of a script, in their order.
struct Printing {
    pieces: Vec<(Stream, &'static [u8])>,
}

impl Machine for Printing {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        _: &ExecRequest,
        _: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for (stream, bytes) in &self.pieces {
            output(*stream, bytes);
            match stream {
                Stream::Stdout => stdout.extend_from_slice(bytes),
                Stream::Stderr => stderr.extend_from_slice(bytes),
            }
        }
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

/// Records events as lines, and asks for the output or not.
struct Recorder {
    wants: bool,
    lines: Vec<String>,
    /// The texts of the output events of each stream, joined.
    joined: [String; 2],
    /// The result fields `stdout` and `stderr` of the last finished step.
    fields: [String; 2],
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started { step, attempt, .. } => {
                format!("started {} try {attempt}", step.operation)
            }
            Event::Output {
                step,
                attempt,
                stream,
                text,
                ..
            } => {
                let i = usize::from(*stream == Stream::Stderr);
                self.joined[i].push_str(text);
                format!(
                    "output {} try {attempt} {} {}",
                    step.operation,
                    stream.as_str(),
                    notation::write(&Value::str(text))
                )
            }
            Event::Finished { step, result, .. } => {
                let record = result.as_record().unwrap();
                for (i, name) in ["stdout", "stderr"].into_iter().enumerate() {
                    let field = record.field(name).unwrap();
                    self.fields[i] = field.as_str().unwrap_or_default().to_owned();
                }
                format!("finished {}", step.operation)
            }
            _ => return,
        };
        self.lines.push(line);
    }

    fn wants_output(&self) -> bool {
        self.wants
    }
}

fn exec_program(title: Option<&'static str>) -> Program {
    let cmd = Value::list(vec![Value::str("build")]);
    let mut inv = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(0), move |_, _| Ok(cmd.clone())))
        .unwrap();
    if let Some(t) = title {
        inv = inv.title(Expr::new(Pos(0), move |_, _| Ok(Value::str(t))));
    }
    Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![],
            seq: Sequence {
                slots: 0,
                steps: vec![Step::Invoke(inv)],
                handlers: Vec::new(),
                output: None,
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

/// The name of a row, whether the sink asks for output, the pieces that
/// the process prints, and the events.
type Row = (
    &'static str,
    bool,
    Vec<(Stream, &'static [u8])>,
    &'static [&'static str],
);

#[test]
fn output_events_come_between_start_and_end_and_join_to_the_fields() {
    use Stream::{Stderr, Stdout};
    let rows: [Row; 5] = [
        (
            "a sink that does not ask gets no output event",
            false,
            vec![(Stdout, b"hello\n")],
            &["started exec try 1", "finished exec"],
        ),
        (
            "pieces of both streams keep their order",
            true,
            vec![(Stdout, b"hello\n"), (Stderr, b"warn"), (Stdout, b"bye")],
            &[
                "started exec try 1",
                r#"output exec try 1 stdout "hello\n""#,
                r#"output exec try 1 stderr "warn""#,
                r#"output exec try 1 stdout "bye""#,
                "finished exec",
            ],
        ),
        (
            "a character split over two pieces is one text",
            true,
            vec![(Stdout, b"caf\xc3"), (Stdout, b"\xa9!")],
            &[
                "started exec try 1",
                r#"output exec try 1 stdout "caf""#,
                r#"output exec try 1 stdout "é!""#,
                "finished exec",
            ],
        ),
        (
            "a byte that is not UTF-8 becomes U+FFFD at once",
            true,
            vec![(Stdout, b"a\xff"), (Stdout, b"b")],
            &[
                "started exec try 1",
                "output exec try 1 stdout \"a\u{fffd}\"",
                r#"output exec try 1 stdout "b""#,
                "finished exec",
            ],
        ),
        (
            "a character that the process never completes ends the try as U+FFFD",
            true,
            vec![(Stderr, b"x\xe2\x82")],
            &[
                "started exec try 1",
                r#"output exec try 1 stderr "x""#,
                "output exec try 1 stderr \"\u{fffd}\"",
                "finished exec",
            ],
        ),
    ];
    for (name, wants, pieces, events) in rows {
        let machine = Printing { pieces };
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Recorder {
            wants,
            lines: Vec::new(),
            joined: [String::new(), String::new()],
            fields: [String::new(), String::new()],
        };
        let result = run(
            &exec_program(None),
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: &machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![],
        );
        assert!(result.error.is_none(), "{name}");
        assert_eq!(sink.lines, events, "{name}");
        if wants {
            assert_eq!(sink.joined, sink.fields, "{name}");
        }
    }
}

#[test]
fn the_text_sink_shows_the_output_with_verbose_only() {
    let rows = [
        ("without --verbose", false, "changed? Build\n"),
        (
            "with --verbose",
            true,
            "compiling\nwarning: unused\nchanged? Build\n",
        ),
    ];
    for (name, verbose, want) in rows {
        let machine = Scripted::new(
            "local",
            vec![ExecEntry::exit(
                &["build"],
                0,
                "compiling\n",
                "warning: unused",
            )],
        );
        let clock = ManualClock::new(Timestamp::default());
        let mut sink = Text::new(Vec::new(), Style::default()).verbose(verbose);
        run(
            &exec_program(Some("Build")),
            &mut Env {
                clock: &clock,
                sink: &mut sink,
                mode: &Run,
                target: &machine,
                provider: &rcl_rt::session::Direct::default(),
                settings: Settings::default(),
                terminal: &rcl_rt::terminal::NoTerminal,
                run: rcl_rt::engine::RunInfo::default(),
            },
            vec![],
        );
        let text = String::from_utf8(sink.into_inner()).unwrap();
        let steps = text.split("Success:").next().unwrap();
        assert_eq!(steps, want, "{name}");
    }
}

#[test]
fn local_gives_the_pieces_while_the_process_runs() {
    let clock = ManualClock::new(Timestamp::default());
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let script = "printf a; sleep 0.2; printf b >&2; sleep 0.2; printf c";
    let request = ExecRequest {
        cmd: vec!["sh".into(), "-c".into(), script.into()],
        ..ExecRequest::default()
    };
    let pieces = Mutex::new(Vec::new());
    let r = rcl_rt::host::local::Local
        .exec(&request, &watch, &mut |stream, bytes| {
            pieces
                .lock()
                .unwrap()
                .push((stream, String::from_utf8_lossy(bytes).into_owned()));
        })
        .unwrap();
    assert_eq!(
        pieces.into_inner().unwrap(),
        [
            (Stream::Stdout, "a".to_owned()),
            (Stream::Stderr, "b".to_owned()),
            (Stream::Stdout, "c".to_owned()),
        ]
    );
    assert_eq!(r.stdout, b"ac");
    assert_eq!(r.stderr, b"b");
}

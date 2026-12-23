//! `prompt` and `prompt.secret` (operations.md, section 5.1), driven
//! through a pseudo terminal: a thread stands for the person, waits for
//! each question on the master side and types the answer. The rows follow
//! the prompt cases of conformance/run/secrets.yaml.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rcl_rt::clock::{Clock, ManualClock, SystemClock, Timestamp, Watch};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Env, Expr, Invocation, Policy, Program, RunInfo, Scenario, Sequence, Settings, Step,
};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::op::{PROMPT, PROMPT_SECRET};
use rcl_rt::terminal::{NoTerminal, Terminal, Tty};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos};

/// A pseudo terminal. The slave stays open for the whole test, so that the
/// terminal does not hang up when a dialog closes its file.
struct Pty {
    master: File,
    _slave: File,
    path: String,
}

fn pty() -> Pty {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty(3) writes two descriptors; the name, the settings and
    // the size are null, so it reads and writes nothing else.
    let status = unsafe {
        libc::openpty(
            &raw mut master,
            &raw mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, 0, "openpty: {}", std::io::Error::last_os_error());
    let mut name = [0u8; 256];
    // SAFETY: ttyname_r(3) writes a C string of at most the given length.
    let status = unsafe { libc::ttyname_r(slave, name.as_mut_ptr().cast(), name.len()) };
    assert_eq!(status, 0, "ttyname_r");
    let end = name.iter().position(|b| *b == 0).unwrap();
    // SAFETY: openpty gave both descriptors, and nothing else owns them.
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    Pty {
        master,
        _slave: slave,
        path: String::from_utf8(name[..end].to_vec()).unwrap(),
    }
}

/// Stands for the person: for each line of `script`, waits until the
/// terminal has shown `question` once more, then types `answer` and a line
/// feed. Gives everything that the terminal showed.
fn person(master: &File, script: &[(&str, &[u8])]) -> thread::JoinHandle<String> {
    let mut master = master.try_clone().unwrap();
    let script: Vec<(String, Vec<u8>)> = script
        .iter()
        .map(|(q, a)| ((*q).to_owned(), a.to_vec()))
        .collect();
    thread::spawn(move || {
        let mut shown = Vec::new();
        let mut buf = [0u8; 256];
        for (i, (question, answer)) in script.iter().enumerate() {
            // The times that the question was answered before.
            let answered = script[..i].iter().filter(|(q, _)| q == question).count();
            let count = |shown: &[u8]| {
                String::from_utf8_lossy(shown)
                    .matches(question.as_str())
                    .count()
            };
            while count(&shown) <= answered {
                let n = master.read(&mut buf).unwrap();
                shown.extend_from_slice(&buf[..n]);
            }
            master.write_all(answer).unwrap();
            master.write_all(b"\n").unwrap();
        }
        String::from_utf8_lossy(&shown).into_owned()
    })
}

/// Keeps the result of the last `finished` event.
#[derive(Default)]
struct Last(Option<Value>);

impl Sink for Last {
    fn event(&mut self, event: &Event<'_>) {
        if let Event::Finished { result, .. } = event {
            self.0 = Some((*result).clone());
        }
    }
}

fn lit(v: Value) -> Expr {
    Expr::new(Pos(1), move |_, _| Ok(v.clone()))
}

/// The fields of a result that the rows compare.
fn summary(result: &Value) -> String {
    let record = result.as_record().unwrap();
    ["status", "outcome", "changed", "output"]
        .iter()
        .filter_map(|n| {
            let v = record.field(n).unwrap();
            (!v.is_missing()).then(|| format!("{n}={}", notation::write(v)))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs `inv` as the one step of a scenario with `terminal`. Gives the code
/// of the error of the run and the summary of the result.
fn ask(inv: Invocation, clock: &dyn Clock, terminal: &dyn Terminal) -> (Option<Code>, String) {
    let program = Program {
        positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(inv)]),
        },
    };
    let target = Scripted::new("local", vec![]);
    let mut sink = Last::default();
    let result = rcl_rt::engine::run(
        &program,
        &mut Env {
            clock,
            sink: &mut sink,
            mode: &Run,
            target: &target,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal,
            run: RunInfo::default(),
        },
        vec![],
    );
    (
        result.error.map(|e| e.code),
        summary(&sink.0.expect("a finished event")),
    )
}

fn prompt(op: &'static dyn rcl_rt::engine::Operation, args: &[(&str, Value)]) -> Invocation {
    args.iter()
        .fold(Invocation::new(op, Pos(0)), |inv, (n, v)| {
            inv.arg(n, lit(v.clone())).unwrap()
        })
}

struct Row {
    name: &'static str,
    args: Vec<(&'static str, Value)>,
    script: Vec<(&'static str, &'static [u8])>,
    result: &'static str,
}

#[test]
fn prompt_gives_the_line_that_was_typed() {
    let site = || ("text", Value::str("Name of the new site"));
    let rows = [
        Row {
            name: "the line that was typed",
            args: vec![site(), ("default", Value::str("www"))],
            script: vec![("Name of the new site [www]: ", b"shop")],
            result: r#"status="success" outcome="completed" changed=false output="shop""#,
        },
        Row {
            name: "an empty line gives the default",
            args: vec![site(), ("default", Value::str("www"))],
            script: vec![("[www]: ", b"")],
            result: r#"status="success" outcome="completed" changed=false output="www""#,
        },
        Row {
            name: "an empty line without a default asks again",
            args: vec![site()],
            script: vec![("site: ", b""), ("site: ", b"shop")],
            result: r#"status="success" outcome="completed" changed=false output="shop""#,
        },
        Row {
            name: "an empty line is an answer with allowEmpty",
            args: vec![site(), ("allowEmpty", Value::TRUE)],
            script: vec![("site: ", b"")],
            result: r#"status="success" outcome="completed" changed=false output="""#,
        },
        Row {
            name: "bytes that are not UTF-8 become U+FFFD",
            args: vec![site()],
            script: vec![("site: ", b"f\xff")],
            result: "status=\"success\" outcome=\"completed\" changed=false output=\"f\u{FFFD}\"",
        },
    ];
    for row in rows {
        let pty = pty();
        let typist = person(&pty.master, &row.script);
        let clock = ManualClock::new(Timestamp::default());
        let (error, result) = ask(
            prompt(&PROMPT, &row.args),
            &clock,
            &Tty::at(pty.path.clone()),
        );
        typist.join().unwrap();
        assert_eq!(error, None, "{}", row.name);
        assert_eq!(result, row.result, "{}", row.name);
    }
}

/// What is typed for `prompt.secret` is not shown, and `confirm` asks both
/// questions again when the two answers differ.
#[test]
fn prompt_secret_hides_what_is_typed_and_confirms() {
    let pty = pty();
    let typist = person(
        &pty.master,
        &[
            ("administrator: ", b"first"),
            ("(again): ", b"second"),
            ("administrator: ", b"s3cr3t"),
            ("(again): ", b"s3cr3t"),
        ],
    );
    let clock = ManualClock::new(Timestamp::default());
    let (error, result) = ask(
        prompt(
            &PROMPT_SECRET,
            &[
                ("text", Value::str("Password of the administrator")),
                ("confirm", Value::TRUE),
                ("default", Value::str("kept")),
            ],
        ),
        &clock,
        &Tty::at(pty.path.clone()),
    );
    let shown = typist.join().unwrap();
    assert_eq!(error, None);
    assert_eq!(
        result,
        r#"status="success" outcome="completed" changed=false output="s3cr3t""#
    );
    assert!(shown.contains("differ"), "{shown:?}");
    for typed in ["first", "second", "s3cr3t", "kept"] {
        assert!(!shown.contains(typed), "{typed} was shown: {shown:?}");
    }
}

/// An operation, its arguments, the code of the error of the run, and the
/// summary of the result.
type NoTerminalRow = (
    &'static dyn rcl_rt::engine::Operation,
    Vec<(&'static str, Value)>,
    Option<Code>,
    &'static str,
);

/// Without a terminal the output is `default`; without `default` the
/// operation fails with `RCL5009` before it starts.
#[test]
fn a_program_without_a_terminal() {
    let missing = Tty::at("/nonexistent/tty");
    let terminals: [(&str, &dyn Terminal); 2] = [("none", &NoTerminal), ("missing", &missing)];
    for (name, terminal) in terminals {
        let clock = ManualClock::new(Timestamp::default());
        let text = ("text", Value::str("Name of the new site"));
        let rows: [NoTerminalRow; 3] = [
            (
                &PROMPT,
                vec![text.clone(), ("default", Value::str("www"))],
                None,
                r#"status="success" outcome="completed" changed=false output="www""#,
            ),
            (
                &PROMPT,
                vec![text.clone()],
                Some(Code::NO_TERMINAL),
                r#"status="failed" outcome="notStarted" changed=false"#,
            ),
            (
                &PROMPT_SECRET,
                vec![text.clone()],
                Some(Code::NO_TERMINAL),
                r#"status="failed" outcome="notStarted" changed=false"#,
            ),
        ];
        for (op, args, code, want) in rows {
            let (error, result) = ask(prompt(op, &args), &clock, terminal);
            assert_eq!(error, code, "{name} {}", op.info().name);
            assert_eq!(result, want, "{name} {}", op.info().name);
        }
    }
}

/// A deadline ends the wait for the person with `RCL5003`, and the echo is
/// on again after a hidden question.
#[test]
fn a_deadline_ends_the_wait() {
    let pty = pty();
    let clock = ManualClock::new(Timestamp::default());
    let question = "Password of the administrator";
    let inv = prompt(&PROMPT_SECRET, &[("text", Value::str(question))])
        .policy(Policy::Timeout, lit(Value::duration(1)));
    let (error, result) = thread::scope(|scope| {
        // The deadline passes when the terminal shows the question.
        scope.spawn(|| {
            let mut master = &pty.master;
            let (mut shown, mut buf) = (Vec::new(), [0u8; 256]);
            while !String::from_utf8_lossy(&shown).contains(question) {
                let n = master.read(&mut buf).unwrap();
                shown.extend_from_slice(&buf[..n]);
            }
            clock.advance(1);
        });
        ask(inv, &clock, &Tty::at(pty.path.clone()))
    });
    assert_eq!(error, Some(Code::TIMEOUT));
    assert_eq!(result, r#"status="failed" outcome="unknown" changed=false"#);
    // SAFETY: a termios is plain data, for which all zeros is a value.
    let mut now: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: tcgetattr(3) fills the structure, which lives for the call.
    let status = unsafe { libc::tcgetattr(pty._slave.as_raw_fd(), &raw mut now) };
    assert_eq!(status, 0);
    assert_ne!(now.c_lflag & libc::ECHO, 0, "the echo stayed off");
}

/// The questions of prompts at the same time do not mix: a second dialog
/// waits until the first is done, and its wait ends at its deadline.
#[test]
fn one_prompt_has_the_terminal_at_a_time() {
    let tty = Tty::at("/nonexistent/tty");
    let clock = SystemClock::new();
    let free = Watch {
        clock: &clock,
        deadline: None,
    };
    let first = tty.take(&free).unwrap();
    let past = Watch {
        clock: &clock,
        deadline: Some(clock.elapsed()),
    };
    let Err(failure) = tty.take(&past) else {
        panic!("a second dialog took the terminal");
    };
    assert_eq!(failure.code, Code::TIMEOUT);
    let (sent, got) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let watch = Watch {
                clock: &clock,
                deadline: None,
            };
            let _second = tty.take(&watch).unwrap();
            sent.send(()).unwrap();
        });
        assert!(got.recv_timeout(Duration::from_millis(200)).is_err());
        drop(first);
        got.recv_timeout(Duration::from_secs(60)).unwrap();
    });
}

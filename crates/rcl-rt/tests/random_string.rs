//! `random.string` (operations.md, section 5.2): the choice of the
//! characters, the limits of the arguments, and a value kept in a file on
//! `local` and on `posix` through the machine call `create`. Two runs give
//! the same value, and the second reports no change.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{Env, Expr, Invocation, Program, RunInfo, Scenario, Sequence, Settings, Step};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::Machine;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::local::{Local, Os, Step as WriteStep, System, Traced};
use rcl_rt::host::posix::Posix;
use rcl_rt::op::RANDOM_STRING;
use rcl_rt::op::random::choose;
use rcl_rt::terminal::NoTerminal;
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos};

/// A directory of its own for a test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rcl-random-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir.canonicalize().unwrap())
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    /// The names in the directory, to find a new file that was left.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

/// What one run gave: the code and the line of its error, the fields that
/// the rows compare, and the output.
struct Ran {
    error: Option<(Code, u32)>,
    summary: String,
    output: Value,
}

/// Runs `random.string` with `args` as the one step of a scenario. Each
/// argument has the line of its index plus 2, and the operation line 1.
fn run(machine: &dyn Machine, args: &[(&str, Value)]) -> Ran {
    run_in(&Run, machine, args)
}

fn run_in(mode: &dyn Mode, machine: &dyn Machine, args: &[(&str, Value)]) -> Ran {
    let mut inv = Invocation::new(&RANDOM_STRING, Pos(0));
    for (i, (name, value)) in args.iter().enumerate() {
        let value = value.clone();
        let pos = Pos(u32::try_from(i).unwrap() + 1);
        inv = inv
            .arg(name, Expr::new(pos, move |_, _| Ok(value.clone())))
            .unwrap();
    }
    let program = Program {
        positions: (1..=9).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(inv)]),
        },
    };
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Last::default();
    let ended = rcl_rt::engine::run(
        &program,
        &mut Env {
            clock: &clock,
            sink: &mut sink,
            mode,
            target: machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &NoTerminal,
            run: RunInfo::default(),
        },
        vec![],
    );
    let result = sink.0.expect("a finished event");
    let record = result.as_record().unwrap();
    let summary = ["status", "outcome", "changed"]
        .iter()
        .map(|n| format!("{n}={}", notation::write(record.field(n).unwrap())))
        .collect::<Vec<_>>()
        .join(" ");
    Ran {
        error: ended
            .error
            .map(|e| (e.code, e.at.expect("a position").line)),
        summary,
        output: record.field("output").unwrap().clone(),
    }
}

const CHANGED: &str = r#"status="success" outcome="completed" changed=true"#;
const KEPT: &str = r#"status="success" outcome="completed" changed=false"#;

/// A number above the largest multiple of the size of the alphabet is
/// drawn again, so that every character has the same chance.
#[test]
fn every_character_has_the_same_chance() {
    // 2^32 / 3 * 3 = 0xFFFF_FFFF: that word is drawn again.
    let words: [u32; 4] = [0xFFFF_FFFF, 4, 0xFFFF_FFFF, 8];
    let mut source = |buf: &mut [u8]| -> io::Result<()> {
        for (chunk, word) in buf
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(words.iter().cycle())
        {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Ok(())
    };
    assert_eq!(choose(2, &['a', 'b', 'c'], &mut source).unwrap(), "bc");
    let mut source = |buf: &mut [u8]| -> io::Result<()> {
        buf.fill(0xFF);
        Ok(())
    };
    // One character: every number counts.
    assert_eq!(choose(3, &['x'], &mut source).unwrap(), "xxx");
}

#[test]
fn a_value_without_path_uses_no_machine() {
    let machine = rcl_rt::host::scripted::Scripted::new("local", vec![]);
    let ran = run(&machine, &[("length", Value::int(24))]);
    assert_eq!(ran.error, None);
    assert_eq!(ran.summary, KEPT);
    let value = ran.output.as_str().unwrap();
    assert_eq!(value.chars().count(), 24);
    assert!(value.chars().all(|c| c.is_ascii_alphanumeric()), "{value}");

    let ran = run(
        &machine,
        &[("length", Value::int(64)), ("alphabet", Value::str("äb"))],
    );
    let value = ran.output.as_str().unwrap();
    assert_eq!(value.chars().count(), 64);
    assert!(value.chars().all(|c| c == 'ä' || c == 'b'), "{value}");
}

/// A name, the arguments, and the line of the error.
type LimitRow = (&'static str, Vec<(&'static str, Value)>, u32);

/// Arguments outside their limits fail before the operation starts:
/// `RCL4005` at the value, or at the operation for arguments that only go
/// with `path`.
#[test]
fn arguments_outside_their_limits() {
    let machine = rcl_rt::host::scripted::Scripted::new("local", vec![]);
    let rows: [LimitRow; 6] = [
        ("length 0", vec![("length", Value::int(0))], 2),
        ("length 4097", vec![("length", Value::int(4097))], 2),
        (
            "an empty alphabet",
            vec![("length", Value::int(8)), ("alphabet", Value::str(""))],
            3,
        ),
        (
            "a character twice",
            vec![("length", Value::int(8)), ("alphabet", Value::str("abca"))],
            3,
        ),
        (
            "owner without path",
            vec![("length", Value::int(8)), ("owner", Value::str("app"))],
            1,
        ),
        (
            "mode without path",
            vec![("length", Value::int(8)), ("mode", Value::int(0o640))],
            1,
        ),
    ];
    for (name, args, line) in rows {
        let ran = run(&machine, &args);
        assert_eq!(ran.error, Some((Code::INVALID_ARGUMENT, line)), "{name}");
        assert_eq!(
            ran.summary, r#"status="failed" outcome="notStarted" changed=false"#,
            "{name}"
        );
    }
}

/// The machines that keep a value: `local`, and `posix` with the shell
/// `sh` of this machine.
fn machines() -> Vec<(&'static str, Box<dyn Machine>)> {
    vec![
        ("local", Box::new(Local)),
        (
            "posix",
            Box::new(Posix::new("posix", Arc::new(Spawn::new()))),
        ),
    ]
}

fn mode_of(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// Two runs give the same value: the first makes the file, with the value,
/// a line feed and the mode `0o600`; the second reads it and reports no
/// change.
#[test]
fn two_runs_give_the_same_value() {
    for (name, machine) in machines() {
        let dir = Scratch::new(&format!("twice-{name}"));
        let path = dir.path("db.password");
        let args = [("length", Value::int(32)), ("path", Value::str(&path))];
        let first = run(&*machine, &args);
        assert_eq!(first.error, None, "{name}");
        assert_eq!(first.summary, CHANGED, "{name}");
        let value = first.output.as_str().unwrap().to_owned();
        assert_eq!(value.chars().count(), 32, "{name}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{value}\n"),
            "{name}"
        );
        assert_eq!(mode_of(&path), 0o600, "{name}");

        let second = run(&*machine, &args);
        assert_eq!(second.error, None, "{name}");
        assert_eq!(second.summary, KEPT, "{name}");
        assert_eq!(second.output.as_str(), Some(value.as_str()), "{name}");
        assert_eq!(dir.names(), ["db.password"], "{name}: a new file was left");

        // `mode` sets the mode of a new file, and a file that exists keeps
        // its own.
        let other = dir.path("token");
        let args = [
            ("length", Value::int(8)),
            ("path", Value::str(&other)),
            ("mode", Value::int(0o640)),
        ];
        assert_eq!(run(&*machine, &args).summary, CHANGED, "{name}");
        assert_eq!(mode_of(&other), 0o640, "{name}");
        fs::set_permissions(&other, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(run(&*machine, &args).summary, KEPT, "{name}");
        assert_eq!(mode_of(&other), 0o644, "{name}");
    }
}

/// A dry run reads a file that exists, and writes none where nothing is:
/// the output is then unknown.
#[test]
fn a_dry_run_writes_no_file() {
    for (name, machine) in machines() {
        let dir = Scratch::new(&format!("dry-{name}"));
        let args = [
            ("length", Value::int(32)),
            ("path", Value::str(&dir.path("db.password"))),
        ];
        let ran = run_in(&DryRun, &*machine, &args);
        assert_eq!(ran.error, None, "{name}");
        assert_eq!(ran.summary, CHANGED, "{name}");
        assert_eq!(
            notation::write(&ran.output),
            r#"{"$unknown":true}"#,
            "{name}"
        );
        assert_eq!(dir.names(), Vec::<String>::new(), "{name}");

        fs::write(dir.path("db.password"), "kept\n").unwrap();
        let ran = run_in(&DryRun, &*machine, &args);
        assert_eq!(ran.error, None, "{name}");
        assert_eq!(ran.summary, KEPT, "{name}");
        assert_eq!(ran.output.as_str(), Some("kept"), "{name}");
    }
}

/// A file that exists gives its value; what is not a file with a value
/// fails before the link and leaves no new file.
#[test]
fn what_the_path_names() {
    struct Row {
        name: &'static str,
        setup: fn(&Path),
        path: &'static str,
        error: Option<Code>,
        output: Option<&'static str>,
    }
    let rows = [
        Row {
            name: "a file without a line feed",
            setup: |d| fs::write(d.join("f"), "kept").unwrap(),
            path: "f",
            error: None,
            output: Some("kept"),
        },
        Row {
            name: "only one line feed is taken off",
            setup: |d| fs::write(d.join("f"), "kept\n\n").unwrap(),
            path: "f",
            error: None,
            output: Some("kept\n"),
        },
        Row {
            name: "a link to a file",
            setup: |d| {
                fs::write(d.join("f"), "linked\n").unwrap();
                symlink("f", d.join("l")).unwrap();
            },
            path: "l",
            error: None,
            output: Some("linked"),
        },
        Row {
            name: "an empty file",
            setup: |d| fs::write(d.join("f"), "").unwrap(),
            path: "f",
            error: Some(Code::FILE_ERROR),
            output: None,
        },
        Row {
            name: "a file with only a line feed",
            setup: |d| fs::write(d.join("f"), "\n").unwrap(),
            path: "f",
            error: Some(Code::FILE_ERROR),
            output: None,
        },
        Row {
            name: "content that is not UTF-8",
            setup: |d| fs::write(d.join("f"), b"\xff\xfe\n").unwrap(),
            path: "f",
            error: Some(Code::NOT_TEXT),
            output: None,
        },
        Row {
            name: "a directory",
            setup: |d| fs::create_dir(d.join("f")).unwrap(),
            path: "f",
            error: Some(Code::WRONG_FILE_KIND),
            output: None,
        },
        Row {
            name: "a link that leads nowhere",
            setup: |d| symlink("gone", d.join("l")).unwrap(),
            path: "l",
            error: Some(Code::WRONG_FILE_KIND),
            output: None,
        },
        Row {
            name: "a directory that does not exist",
            setup: |_| {},
            path: "missing/f",
            error: Some(Code::FILE_NOT_FOUND),
            output: None,
        },
    ];
    for (machine_name, machine) in machines() {
        for (i, row) in rows.iter().enumerate() {
            let name = format!("{machine_name}: {}", row.name);
            let dir = Scratch::new(&format!("kinds-{machine_name}-{i}"));
            (row.setup)(&dir.0);
            let before = dir.names();
            let ran = run(
                &*machine,
                &[
                    ("length", Value::int(16)),
                    ("path", Value::str(&dir.path(row.path))),
                ],
            );
            assert_eq!(ran.error.map(|(c, _)| c), row.error, "{name}");
            if let Some(output) = row.output {
                assert_eq!(ran.summary, KEPT, "{name}");
                assert_eq!(ran.output.as_str(), Some(output), "{name}");
            } else {
                assert_eq!(ran.error.map(|(_, l)| l), Some(1), "{name}");
                assert!(ran.output.is_missing(), "{name}");
            }
            assert_eq!(dir.names(), before, "{name}: the directory changed");
        }
    }
}

/// Another run makes the file between the look and the link: the link
/// fails, and the value of that file counts.
#[test]
fn a_file_that_another_run_made_first() {
    struct Racer;
    impl System for Racer {
        fn before(&self, step: WriteStep, path: &Path) -> io::Result<()> {
            if step == WriteStep::Link {
                let target = path.parent().unwrap().join("db.password");
                fs::write(target, "theirs\n")?;
            }
            Ok(())
        }
        fn selinux(&self) -> bool {
            Os.selinux()
        }
        fn label(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
            Os.label(path)
        }
        fn set_label(&self, file: &File, label: &[u8]) -> io::Result<()> {
            Os.set_label(file, label)
        }
        fn restorecon(&self, path: &Path) -> io::Result<()> {
            Os.restorecon(path)
        }
    }
    let dir = Scratch::new("race");
    let ran = run(
        &Traced(Arc::new(Racer)),
        &[
            ("length", Value::int(16)),
            ("path", Value::str(&dir.path("db.password"))),
        ],
    );
    assert_eq!(ran.error, None);
    assert_eq!(ran.summary, KEPT);
    assert_eq!(ran.output.as_str(), Some("theirs"));
    assert_eq!(dir.names(), ["db.password"], "a new file was left");
}

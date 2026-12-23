//! A program that starts with a closed standard input, output or error
//! writes nothing of its own into the files that it opens, and a secret
//! never comes from a closed descriptor (secrets.md, section 8).
//!
//! The test runs itself as the program: with the argument `--program`, this
//! binary closes the descriptors that the next argument names, as the caller
//! of a built program can, because the start code of Rust opened them again.
//! Then it runs a scenario through `rcl_rt::cli::main` and looks at its
//! descriptors. The file has no test harness, because the program changes
//! them while it has one thread.

use std::ffi::OsString;
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use rcl_rt::Pos;
use rcl_rt::cli::Parameter;
use rcl_rt::engine::{Expr, Invocation, Param, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::host::local::Local;
use rcl_rt::op::MESSAGE;
use rcl_rt::value::{Type, Value};

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        program(args[2].to_str().unwrap(), Path::new(&args[3]), &args[4..]);
        return;
    }
    a_closed_descriptor_is_the_empty_device();
    println!("test a_closed_descriptor_is_the_empty_device ... ok");
    no_secret_comes_from_a_closed_descriptor();
    println!("test no_secret_comes_from_a_closed_descriptor ... ok");
}

/// Runs `message "Hello"` with the secrets `token` and `key`, and writes
/// into `report` the exit status and what the descriptors are after the run.
fn program(closed: &str, report: &Path, argv: &[OsString]) {
    for fd in closed.bytes().map(|b| i32::from(b - b'0')) {
        // SAFETY: the program has one thread and holds no file of its own
        // for the number.
        assert_eq!(unsafe { libc::close(fd) }, 0);
    }
    let hello = Expr::new(Pos(0), |_, _| Ok(Value::str("Hello")));
    let message = Invocation::new(&MESSAGE, Pos(0))
        .arg("text", hello)
        .unwrap();
    let program = Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params: vec![Param::secret("token", 0), Param::secret("key", 1)],
            seq: Sequence::new(2, vec![Step::Invoke(message)]),
        },
    };
    let params = ["token", "key"].map(|name| Parameter::secret(name, Type::String));
    let sources = Sources::default();
    let status = rcl_rt::cli::main("closed", &program, &sources, &params, argv, &Local);

    let null = fs::metadata("/dev/null").unwrap().rdev();
    let mut text = format!("{status}");
    for fd in 0..=2 {
        // SAFETY: the descriptor is open after the run, and the file is not
        // dropped, so it does not close it.
        let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
        text.push_str(match file.metadata() {
            Ok(m) if m.rdev() == null => " null",
            Ok(_) => " given",
            Err(_) => " closed",
        });
    }
    let next = File::open("/dev/null").unwrap();
    text.push_str(if next.as_raw_fd() > 2 { "" } else { " taken" });
    fs::write(report, text).unwrap();
}

/// A directory for the files of a test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-closed-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir
}

/// Runs the program with the descriptors `closed` closed. Its standard input
/// is a file with the text `input`. Gives its outputs and its report.
fn run(dir: &Path, closed: &str, input: &str, args: &[&str]) -> (Output, String) {
    let (stdin, report) = (dir.join("stdin"), dir.join("report"));
    fs::write(&stdin, input).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--program", closed])
        .arg(&report)
        .args(args)
        .env_remove("RUNCIL_SECRET_token")
        .env_remove("RUNCIL_SECRET_key")
        .stdin(File::open(&stdin).unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let report = fs::read_to_string(&report).unwrap();
    (out, report)
}

/// The sets of descriptors: none, each alone, and together.
const SETS: [&str; 8] = ["", "0", "1", "2", "01", "02", "12", "012"];

/// The record of the run has the same lines as with open descriptors, and
/// what the program writes to a closed one is lost.
fn a_closed_descriptor_is_the_empty_device() {
    let dir = scratch("record");
    for (n, closed) in SETS.into_iter().enumerate() {
        let history = dir.join(format!("history-{n}"));
        let option = format!("--history={}", history.display());
        let env = ["--secret-env=token=PATH", "--secret-env=key=PATH", &option];
        let (out, report) = run(&dir, closed, "", &env);
        let mut want = "0".to_owned();
        for fd in ["0", "1", "2"] {
            want.push_str(if closed.contains(fd) {
                " null"
            } else {
                " given"
            });
        }
        assert_eq!(report, want, "closed: {closed:?}");
        let shown = String::from_utf8(out.stderr).unwrap();
        assert_eq!(shown.contains("Hello\n"), !closed.contains('2'), "{shown}");

        let files: Vec<PathBuf> = fs::read_dir(&history)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        let [record] = files.as_slice() else {
            panic!("closed: {closed:?}: the records {files:?}");
        };
        let record = fs::read_to_string(record).unwrap();
        assert!(
            record.lines().all(|l| l.starts_with(r#"{"record":"#)),
            "closed: {closed:?}: {record}"
        );
        assert!(record.contains(r#""end""#), "closed: {closed:?}: {record}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// A secret can come from the standard input. A closed one is an error, as
/// every descriptor that is not open, and so is a second secret from it.
fn no_secret_comes_from_a_closed_descriptor() {
    let dir = scratch("secret");
    let error = "closed: the secret KEY: the file descriptor 0 cannot be read: ";
    let token = "--secret-fd=token=0";
    let rows = [
        ("", [token, "--secret-env=key=PATH"], "0 null", None),
        (
            "0",
            [token, "--secret-env=key=PATH"],
            "2 null",
            Some("token"),
        ),
        ("", [token, "--secret-fd=key=0"], "2 null", Some("key")),
    ];
    for (closed, args, want, wrong) in rows {
        let args = [&args[..], &["--no-history"]].concat();
        let (out, report) = run(&dir, closed, "hunter2\n", &args);
        let shown = String::from_utf8(out.stderr).unwrap();
        assert_eq!(report, format!("{want} given given"), "{args:?}: {shown}");
        assert_eq!(
            shown.matches("cannot be read").count(),
            usize::from(wrong.is_some())
        );
        if let Some(name) = wrong {
            assert!(
                shown.contains(&error.replace("KEY", name)),
                "{args:?}: {shown}"
            );
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

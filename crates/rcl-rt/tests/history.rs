//! The record of a run of a built program (tool.md, "The record of a
//! run"): the options and the environment that choose its place, the exit
//! status if it cannot be written, and what a killed program leaves.
//!
//! The test runs itself as the program: with the argument `--program`,
//! this binary runs a scenario through `rcl_rt::cli::main`. The file has no
//! test harness, because the program starts its signal thread while it has
//! one thread.

use std::ffi::OsString;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use rcl_rt::Pos;
use rcl_rt::cli::Parameter;
use rcl_rt::engine::{Expr, Invocation, Param, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::op::EXEC;
use rcl_rt::value::json::{self, Json};
use rcl_rt::value::{Type, Value};

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|a| a == "--program") {
        std::process::exit(program(&args[2..]));
    }
    let tests: [(&str, fn()); 4] = [
        ("the_place_of_the_record", the_place_of_the_record),
        ("a_run_without_a_record", a_run_without_a_record),
        (
            "a_failure_to_write_keeps_the_exit_status",
            a_failure_to_write_keeps_the_exit_status,
        ),
        (
            "a_killed_program_leaves_the_lines_it_wrote",
            a_killed_program_leaves_the_lines_it_wrote,
        ),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
}

/// Three steps `sh -c`: `exit 0`, `exit 0` and the parameter `last`. The
/// secret `token` is in no step.
fn program(argv: &[OsString]) -> i32 {
    let sh = |pos: u32, script: Expr| {
        Step::Invoke(Invocation::new(&EXEC, Pos(pos)).arg("cmd", script).unwrap())
    };
    let cmd =
        |script: &str| Value::list(vec![Value::str("sh"), Value::str("-c"), Value::str(script)]);
    let done = move |pos: u32| Expr::new(Pos(pos), move |_, _| Ok(cmd("exit 0")));
    let last = Expr::new(Pos(2), move |_, f| {
        Ok(cmd(f.get(1, 0).as_str().unwrap_or_default()))
    });
    let program = Program {
        positions: (1..=3).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![
                Param::new("last", 0)
                    .default(Expr::new(Pos(0), |_, _| Ok(Value::str("exit 0"))), vec![]),
                Param::secret("token", 1),
            ],
            seq: Sequence::new(2, vec![sh(0, done(0)), sh(1, done(1)), sh(2, last)]),
        },
    };
    let mut parameter = Parameter::new("last", Type::String);
    parameter.default = Some("\"exit 0\"".to_owned());
    let sources = Sources {
        entry: "main.rcl".to_owned(),
        files: vec![("main.rcl".to_owned(), [0xab; 32])],
    };
    rcl_rt::cli::main(
        "history",
        &program,
        &sources,
        &[parameter, Parameter::secret("token", Type::String)],
        argv,
    )
}

/// A directory for a test, which is removed at its end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let path = std::env::temp_dir().join(format!("rcl-history-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Dir(path)
    }

    /// Every file below the directory, as paths from it.
    fn files(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.0, &mut out);
        out
    }

    /// The program with the home directory here and none of the variables
    /// that choose the place.
    fn program(&self, env: &[(&str, &str)], args: &[&str]) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--program")
            .args(args)
            .current_dir(&self.0)
            .env("HOME", self.0.join("home"))
            .env("RUNCIL_SECRET_token", "s3cr3t")
            .env_remove("XDG_STATE_HOME")
            .env_remove("RUNCIL_HISTORY")
            .env_remove("RUNCIL_HISTORY_DAYS")
            .stdin(Stdio::null());
        for (name, value) in env {
            command.env(name, value.replace("{dir}", self.0.to_str().unwrap()));
        }
        command
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The lines of a record as `record` and, for a step, its position.
fn kinds(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains("s3cr3t"), "{text}");
    text.lines()
        .map(|line| {
            let Json::Object(fields) = json::parse(line).unwrap() else {
                panic!("{line}")
            };
            let field = |name: &str| {
                fields.iter().find_map(|(k, v)| match v {
                    Json::String(text) if k == name => Some(text.clone()),
                    _ => None,
                })
            };
            match field("at") {
                Some(at) => format!("{} {at}", field("record").unwrap()),
                None => field("record").unwrap(),
            }
        })
        .collect()
}

const STEPS: [&str; 3] = [
    "step main.rcl:1:1",
    "step main.rcl:2:1",
    "step main.rcl:3:1",
];

/// The name of a case, the variables and the arguments of the program, and
/// what the case expects.
type Row<T> = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
    T,
);

fn the_place_of_the_record() {
    let rows: [Row<Option<&str>>; 9] = [
        ("an option", &[], &["--history=a"], Some("a")),
        (
            "an option with a separate value",
            &[],
            &["--history", "a/b"],
            Some("a/b"),
        ),
        (
            "the option wins over the variable",
            &[("RUNCIL_HISTORY", "off"), ("XDG_STATE_HOME", "{dir}/state")],
            &["--history", "a"],
            Some("a"),
        ),
        (
            "the variable wins over the state directory",
            &[
                ("RUNCIL_HISTORY", "{dir}/v"),
                ("XDG_STATE_HOME", "{dir}/state"),
            ],
            &[],
            Some("v"),
        ),
        (
            "an empty variable names no directory",
            &[("RUNCIL_HISTORY", ""), ("XDG_STATE_HOME", "{dir}/state")],
            &[],
            Some("state/runcil/history"),
        ),
        (
            "a state directory that is not absolute",
            &[("XDG_STATE_HOME", "state")],
            &[],
            Some("home/.local/state/runcil/history"),
        ),
        (
            "the home directory",
            &[],
            &[],
            Some("home/.local/state/runcil/history"),
        ),
        (
            "the variable is off",
            &[("RUNCIL_HISTORY", "off")],
            &[],
            None,
        ),
        (
            "--no-history wins over everything",
            &[("RUNCIL_HISTORY", "{dir}/v")],
            &["--no-history"],
            None,
        ),
    ];
    for (name, env, args, want) in rows {
        // Root has a directory of its own in the place of the home.
        if root() && want.is_some_and(|w| w.starts_with("home/")) {
            continue;
        }
        let dir = Dir::new("place");
        let out = dir.program(env, args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let files = dir.files();
        let Some(want) = want else {
            assert!(files.is_empty(), "{name}: {files:?}");
            continue;
        };
        assert_eq!(files.len(), 1, "{name}: {files:?}");
        assert_eq!(files[0].parent(), Some(&*dir.0.join(want)), "{name}");
        let [a, b, c] = STEPS;
        assert_eq!(kinds(&files[0]), ["start", a, b, c, "end"], "{name}");
        let text = fs::read_to_string(&files[0]).unwrap();
        let program = format!(
            r#""program":{{"entry":"main.rcl","files":{{"main.rcl":"{}"}}}},"args":{{}},"user":""#,
            "ab".repeat(32)
        );
        assert!(text.contains(&program), "{name}: {text}");
    }
}

fn a_run_without_a_record() {
    let rows: [(&[&str], i32); 4] = [
        (&["--dry-run"], 0),
        (&["--help"], 0),
        (&["--version"], 0),
        (&["--nope"], 2),
    ];
    for (args, status) in rows {
        let dir = Dir::new("none");
        let out = dir.program(&[], args).args(["--history", "a"]).output();
        let out = out.unwrap();
        assert_eq!(
            out.status.code(),
            Some(status),
            "{args:?}: {}",
            stderr(&out)
        );
        assert!(dir.files().is_empty(), "{args:?}: {:?}", dir.files());
    }
}

fn a_failure_to_write_keeps_the_exit_status() {
    let rows: [Row<i32>; 4] = [
        ("a run that succeeds", &[], &["--history=file/a"], 0),
        (
            "a run that fails",
            &[],
            &["--history=file/a", "--last=exit 3"],
            1,
        ),
        (
            "the event stream",
            &[],
            &["--history=file/a", "--events=json"],
            0,
        ),
        (
            "days that are no number",
            &[("RUNCIL_HISTORY_DAYS", "1.5")],
            &["--history=a"],
            0,
        ),
    ];
    for (name, env, args, status) in rows {
        let dir = Dir::new("failure");
        fs::write(dir.0.join("file"), "").unwrap();
        let out = dir.program(env, args).output().unwrap();
        let text = stderr(&out);
        assert_eq!(out.status.code(), Some(status), "{name}: {text}");
        let count = text.matches("warning").count();
        assert_eq!(count, 1, "{name}: {text}");
        if args.contains(&"--events=json") {
            assert!(
                text.lines().all(|l| json::parse(l).is_ok()),
                "{name}: {text}"
            );
            let last = text.lines().last().unwrap_or_default();
            assert!(last.contains(r#""event":"end""#), "{name}: {text}");
        }
    }
}

fn a_killed_program_leaves_the_lines_it_wrote() {
    let dir = Dir::new("killed");
    let mut child = dir
        .program(&[], &["--history=a", "--last=echo $$ > pid; exec sleep 60"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let sleep = loop {
        if let Ok(text) = fs::read_to_string(dir.0.join("pid"))
            && let Ok(pid) = text.trim().parse::<libc::pid_t>()
        {
            break pid;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no process id");
        std::thread::sleep(Duration::from_millis(10));
    };
    child.kill().unwrap();
    let status = child.wait().unwrap();
    // SAFETY: kill(2) takes plain integers. The process is the `sleep` that
    // the killed program left.
    unsafe { libc::kill(sleep, libc::SIGKILL) };
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    let files: Vec<PathBuf> = dir
        .files()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(kinds(&files[0]), ["start", STEPS[0], STEPS[1]]);
}

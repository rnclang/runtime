//! The run cases of `abi-test --variant test`: the program of
//! `crates/rcl-rt-pack/tests/world.ll`, linked against a test pack, runs on
//! a scripted host. The task stands for the harness of the conformance
//! suite (conformance/README.md, "Built programs"): it starts the program
//! with `RUNCIL_WORLD=fd:3,4`, answers its requests, and compares the exit
//! status, the standard output, the requests and the event `end`.

use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rcl_rt::value::json::{self, Json};
use rcl_rt::value::{Type, Value, notation};

use crate::Result;

const SECOND: i64 = 1_000_000_000;

/// The call of every try of the program.
const CALL: &str = r#"{"request":"call","machine":"local","operation":"exec","args":{"cmd":["systemctl","restart","app"],"okCodes":[0],"readOnly":false}}"#;

/// The time that a run may take before the task ends it.
const LIMIT: Duration = Duration::from_secs(30);

/// The call of the program on the machine of its session `sudo`.
const SUDO_CALL: &str = r#"{"request":"call","machine":"local-root","operation":"exec","args":{"cmd":["systemctl","restart","app"],"okCodes":[0],"readOnly":false}}"#;

/// The try to open the session `sudo` through the machine of the program.
const SUDO_OPEN: &str = r#"{"request":"open","type":"sudo","settings":{"user":"root","connectTimeout":{"$duration":"30s"}},"via":"local"}"#;

/// The closing of the session `sudo`.
const SUDO_CLOSE: &str = r#"{"request":"close","machine":"local-root"}"#;

/// A run case: the number of the scenario in the program, the answers to the
/// requests `open` and `call` in their order, `cancelAt` in seconds, and
/// what the run must give.
struct Case {
    name: &'static str,
    scenario: usize,
    answers: &'static [&'static str],
    cancel_at: Option<i64>,
    status: i32,
    stdout: &'static str,
    /// The requests, with `sleep N` for a request `sleep` of N seconds.
    requests: &'static [&'static str],
    /// The event `end`: its status, its duration, and the code and the
    /// place of its error.
    end: (
        &'static str,
        &'static str,
        Option<(&'static str, &'static str)>,
    ),
}

const OK_1S: &str =
    r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"1s"}}"#;
const FAILED_2S: &str = r#"{"result":{"exitCode":1,"stdout":"","stderr":"Job failed\n"},"duration":{"$duration":"2s"}}"#;
const OK_3S: &str =
    r#"{"result":{"exitCode":0,"stdout":"","stderr":""},"duration":{"$duration":"3s"}}"#;
const NOT_FOUND: &str = r#"{"failure":{"code":"RCL5102","message":"systemctl: not found"}}"#;

const OPENED: &str = r#"{"machine":"local-root"}"#;
const REFUSED: &str = r#"{"machine":"local-root","failure":{"code":"RCL5305"}}"#;

const CASES: [Case; 7] = [
    Case {
        name: "success on the first try",
        scenario: 0,
        answers: &[OK_1S],
        cancel_at: None,
        status: 0,
        stdout: "1\n",
        requests: &[CALL, "sleep 1"],
        end: ("success", "1s", None),
    },
    // The example of conformance/README.md.
    Case {
        name: "second try after a wait",
        scenario: 0,
        answers: &[FAILED_2S, OK_3S],
        cancel_at: None,
        status: 0,
        stdout: "2\n",
        requests: &[CALL, "sleep 2", "sleep 5", CALL, "sleep 3"],
        end: ("success", "10s", None),
    },
    Case {
        name: "both tries fail",
        scenario: 0,
        answers: &[FAILED_2S, FAILED_2S],
        cancel_at: None,
        status: 1,
        stdout: "",
        requests: &[CALL, "sleep 2", "sleep 5", CALL, "sleep 2"],
        end: ("failed", "9s", Some(("RCL5101", "main.rcl:1:1"))),
    },
    Case {
        name: "canceled during a call",
        scenario: 0,
        answers: &[OK_3S],
        cancel_at: Some(1),
        status: 1,
        stdout: "",
        requests: &[CALL, "sleep 3"],
        end: ("failed", "1s", Some(("RCL5004", "main.rcl:1:1"))),
    },
    // A failure that did not start the process is tried again.
    Case {
        name: "the harness fails the call",
        scenario: 0,
        answers: &[NOT_FOUND, NOT_FOUND],
        cancel_at: None,
        status: 1,
        stdout: "",
        requests: &[CALL, "sleep 5", CALL],
        end: ("failed", "5s", Some(("RCL5102", "main.rcl:1:1"))),
    },
    Case {
        name: "a session of the harness",
        scenario: 1,
        answers: &[OPENED, OK_1S],
        cancel_at: None,
        status: 0,
        stdout: "",
        requests: &[SUDO_OPEN, SUDO_CALL, "sleep 1", SUDO_CLOSE],
        end: ("success", "1s", None),
    },
    // A session that did not open is not closed.
    Case {
        name: "the harness fails the opening",
        scenario: 1,
        answers: &[REFUSED],
        cancel_at: None,
        status: 1,
        stdout: "",
        requests: &[SUDO_OPEN],
        end: ("failed", "0s", Some(("RCL5305", "main.rcl:1:1"))),
    },
];

/// Runs every case with the program, and the program with a value of
/// `RUNCIL_WORLD` that names no descriptors.
pub fn run(mode: &str, program: &Path) -> Result<()> {
    let mut failed = Vec::new();
    for case in &CASES {
        if let Err(e) = run_case(program, case) {
            failed.push(format!("{mode}: the run case {:?}: {e}", case.name));
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("\n\n"));
    }
    println!(
        "ok   {mode}: the test program passes {} run cases on the scripted host",
        CASES.len()
    );
    Ok(())
}

/// Starts a program of a test pack with an invalid `RUNCIL_WORLD` and
/// checks that it reads the variable: the status 2 and a message.
pub fn run_invalid(mode: &str, program: &Path, stdin: &str) -> Result<()> {
    let mut child = Command::new(program)
        .arg0("world")
        .args(["--events", "json"])
        .env("RUNCIL_WORLD", "fd:3")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    if let Some(mut input) = child.stdin.take() {
        // A program that ends before it reads its input closes the pipe.
        let _ = input.write_all(stdin.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() != Some(2) || !stderr.contains("world: RUNCIL_WORLD: ") {
        return Err(format!(
            "{mode}: {} with RUNCIL_WORLD=fd:3: {}, stderr {stderr:?}",
            program.display(),
            out.status
        ));
    }
    println!(
        "ok   {mode}: {} reads RUNCIL_WORLD",
        program.file_name().unwrap_or_default().to_string_lossy()
    );
    Ok(())
}

fn run_case(program: &Path, case: &'static Case) -> Result<()> {
    let (requests, requests_w) = io::pipe().map_err(|e| e.to_string())?;
    let (answers_r, answers) = io::pipe().map_err(|e| e.to_string())?;
    let (r, w) = (answers_r.as_raw_fd(), requests_w.as_raw_fd());
    let mut command = Command::new(program);
    command
        .arg0("world")
        .args(["--events", "json"])
        .env("RUNCIL_WORLD", "fd:3,4")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the child between fork and exec and calls
    // only fcntl(2) and dup2(2), which are async-signal-safe. It first
    // copies both descriptors above 9, so that neither dup2 closes the
    // other; the copies close at exec, and 3 and 4 stay open.
    unsafe {
        command.pre_exec(move || {
            let r = libc::fcntl(r, libc::F_DUPFD_CLOEXEC, 10);
            let w = libc::fcntl(w, libc::F_DUPFD_CLOEXEC, 10);
            if r < 0 || w < 0 || libc::dup2(r, 3) < 0 || libc::dup2(w, 4) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    // The harness sees the end of the requests only when no copy of their
    // writing end is left but the one of the program.
    drop((answers_r, requests_w));
    let harness = thread::spawn(move || serve(case, BufReader::new(requests), answers));
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(format!(r#"{{"case":{},"args":{{}}}}"#, case.scenario).as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = wait(child)?;
    let (seen, error) = harness
        .join()
        .map_err(|_| "the harness panicked".to_owned())?;

    let mut problems = Vec::new();
    if let Some(e) = error {
        problems.push(format!("the harness: {e}"));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status.code() != Some(case.status) {
        problems.push(format!("status {}, want {}", out.status, case.status));
    }
    if stdout != case.stdout {
        problems.push(format!("stdout {stdout:?}, want {:?}", case.stdout));
    }
    let want: Vec<String> = case.requests.iter().map(|r| request(r)).collect();
    if seen != want {
        problems.push(format!("requests {seen:#?}, want {want:#?}"));
    }
    let want_end = want_end(case);
    match end(&stderr) {
        Some(got) if got == want_end => {}
        got => problems.push(format!("the event end {got:?}, want {want_end:?}")),
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{}\nstderr: {stderr}", problems.join("\n")))
    }
}

/// The line of a request of [`Case::requests`].
fn request(text: &str) -> String {
    match text.strip_prefix("sleep ") {
        Some(secs) => format!(r#"{{"request":"sleep","duration":{{"$duration":"{secs}s"}}}}"#),
        None => text.to_owned(),
    }
}

/// Waits for the program, and kills it after [`LIMIT`].
fn wait(child: std::process::Child) -> Result<Output> {
    let pid = child.id();
    let (done, finished) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let out = child.wait_with_output();
        let _ = done.send(());
        out
    });
    if finished.recv_timeout(LIMIT).is_err() {
        // SAFETY: kill(2) with the id of a child that has not been waited
        // for, so the id still names that process.
        unsafe { libc::kill(pid.cast_signed(), libc::SIGKILL) };
    }
    let out = waiter
        .join()
        .map_err(|_| "the waiting thread panicked".to_owned())?
        .map_err(|e| e.to_string())?;
    if out.status.code().is_none() {
        return Err(format!("the program did not end by itself: {}", out.status));
    }
    Ok(out)
}

/// Answers the requests of the program until it ends. Gives the requests
/// and why the harness stopped early, if it did.
fn serve(
    case: &Case,
    mut requests: impl BufRead,
    mut answers: impl Write,
) -> (Vec<String>, Option<String>) {
    let mut seen = Vec::new();
    let mut calls = case.answers.iter();
    let mut clock = 0;
    let mut canceled = false;
    let mut line = String::new();
    loop {
        line.clear();
        match requests.read_line(&mut line) {
            Ok(0) => return (seen, None),
            Ok(_) => {}
            Err(e) => return (seen, Some(e.to_string())),
        }
        let text = line.trim_end().to_owned();
        seen.push(text.clone());
        let Ok(Json::Object(members)) = json::parse(&text) else {
            return (seen, Some(format!("not a JSON object: {text}")));
        };
        let get = |key: &str| members.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        let answer = match get("request") {
            Some(Json::String(kind)) if kind == "close" => "{}".to_owned(),
            Some(Json::String(kind)) if kind == "call" || kind == "open" => match calls.next() {
                Some(answer) => (*answer).to_owned(),
                None => return (seen, Some(format!("no answer is left for {text}"))),
            },
            Some(Json::String(kind)) if kind == "sleep" => {
                let duration = get("duration")
                    .and_then(|d| notation::from_json(d, &Type::Duration).ok())
                    .and_then(|d| d.as_duration())
                    .filter(|d| *d > 0);
                let Some(duration) = duration else {
                    return (
                        seen,
                        Some(format!("a sleep without a duration above 0s: {text}")),
                    );
                };
                clock += duration;
                let mut tail = "";
                if let Some(at) = case.cancel_at.map(|s| s * SECOND)
                    && !canceled
                    && clock >= at
                {
                    clock = at;
                    canceled = true;
                    tail = r#","canceled":true"#;
                }
                format!(
                    r#"{{"clock":{}{tail}}}"#,
                    notation::write(&Value::duration(clock))
                )
            }
            _ => return (seen, Some(format!("an unexpected request: {text}"))),
        };
        if writeln!(answers, "{answer}").is_err() {
            return (seen, Some("the program closed its answers".to_owned()));
        }
    }
}

/// The event `end` as a case gives it: its status, its duration, and the
/// code and the place of its error.
type End = (String, String, Option<(String, String)>);

/// The event `end` of a case.
fn want_end(case: &Case) -> End {
    let (status, duration, error) = case.end;
    (
        status.to_owned(),
        duration.to_owned(),
        error.map(|(code, at)| (code.to_owned(), at.to_owned())),
    )
}

/// The event `end` on standard error.
fn end(stderr: &str) -> Option<End> {
    let line = stderr.lines().find(|l| l.contains(r#""event":"end""#))?;
    let doc: serde_json::Value = serde_json::from_str(line).ok()?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("?").to_owned();
    let error = match &doc["error"] {
        serde_json::Value::Null => None,
        e => Some((text(&e["code"]), text(&e["at"]))),
    };
    Some((text(&doc["status"]), text(&doc["duration"]), error))
}

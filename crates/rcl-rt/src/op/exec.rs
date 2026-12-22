//! `exec`: runs a program and waits for it (operations.md, section 3).
//!
//! No shell is involved. The machine of the session starts the process; this
//! operation checks the arguments, applies `okCodes` and `readOnly`, decodes
//! the outputs and makes the result fields. The compiler encodes a text
//! input as UTF-8 before the operation receives it. A process that the
//! machine ended at the deadline fails with `RCL5003`, and one that it ended
//! at a cancellation with `RCL5004`; both keep what the process printed
//! until then (operations.md, section 3.5).
//!
//! `sh` has no code here: the plan holds the `exec` of section 3.7.

use crate::diag::Code;
use crate::engine::op::{ArgError, DEFAULT_TIMEOUT};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{ExecRequest, Exit, Failure, Machine, Progress};
use crate::value::{Kind, Value};

crate::result_type!(
    EXEC_RESULT,
    "exec",
    ["stdout", "stderr", "exitCode", "text"]
);

pub(crate) const CMD: usize = 0;
pub(crate) const ENV: usize = 1;
pub(crate) const WORKDIR: usize = 2;
pub(crate) const READ_ONLY: usize = 3;
const OK_CODES: usize = 4;
pub(crate) const STDIN: usize = 5;
pub(crate) const CREATES: usize = 6;
pub(crate) const REMOVES: usize = 7;

/// The facts of `exec`.
pub static EXEC_INFO: OpInfo = OpInfo {
    contract: "core",
    name: "exec",
    args: &[
        "cmd", "env", "workdir", "readOnly", "okCodes", "stdin", "creates", "removes",
    ],
    host: true,
    result: &EXEC_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: None,
};

/// The operation `exec`.
#[derive(Debug)]
pub struct Exec;

/// The operation `exec`.
pub static EXEC: Exec = Exec;

fn bad(index: usize, message: impl Into<String>) -> Result<(), ArgError> {
    Err(ArgError {
        index,
        message: message.into(),
    })
}

/// The white space of the language: tab, line feed, form feed, carriage
/// return and space.
fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' ')
}

fn strings(v: &Value) -> Vec<String> {
    v.as_list()
        .unwrap_or_default()
        .iter()
        .map(|s| s.as_str().unwrap_or_default().to_owned())
        .collect()
}

impl Operation for Exec {
    fn info(&self) -> &'static OpInfo {
        &EXEC_INFO
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let Some(cmd) = args.get(CMD).as_list() else {
            return bad(CMD, "cmd is required");
        };
        match cmd.first().and_then(Value::as_str) {
            None => return bad(CMD, "cmd has no element"),
            Some("") => return bad(CMD, "the first element of cmd is empty"),
            Some(_) => {}
        }
        if cmd
            .iter()
            .any(|s| s.as_str().unwrap_or_default().contains('\0'))
        {
            return bad(CMD, "an element of cmd contains U+0000");
        }
        if let Some(env) = args.get(ENV).as_map() {
            for (name, value) in env.iter() {
                if name.is_empty() {
                    return bad(ENV, "a name of env is empty");
                }
                if name.contains(['=', '\0']) {
                    return bad(
                        ENV,
                        format!("the name {name:?} of env contains = or U+0000"),
                    );
                }
                if value.as_str().unwrap_or_default().contains('\0') {
                    return bad(ENV, format!("the value of {name} in env contains U+0000"));
                }
            }
        }
        if let Some(dir) = args.get(WORKDIR).as_str()
            && (dir.is_empty() || dir.contains('\0'))
        {
            return bad(WORKDIR, "workdir is empty or contains U+0000");
        }
        if !matches!(args.get(STDIN).kind(), Kind::Missing | Kind::Bytes) {
            return bad(STDIN, "stdin must be bytes");
        }
        for index in [CREATES, REMOVES] {
            let path = args.get(index);
            if !path.is_missing()
                && !path
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
            {
                return bad(
                    index,
                    format!(
                        "{} needs a nonempty path without U+0000",
                        EXEC_INFO.args[index]
                    ),
                );
            }
        }
        Ok(())
    }

    fn should_skip(&self, machine: &dyn Machine, args: &Args) -> Result<bool, Failure> {
        if let Some(path) = args.get(CREATES).as_str()
            && machine.stat(path)?.is_some()
        {
            return Ok(true);
        }
        if let Some(path) = args.get(REMOVES).as_str() {
            return Ok(machine.stat(path)?.is_none());
        }
        Ok(false)
    }

    fn read_only(&self, args: &Args) -> bool {
        args.get(READ_ONLY).as_bool().unwrap_or(false)
    }

    /// A process that only reads, or that `creates` or `removes` guards, is
    /// safe to repeat after an unknown outcome.
    fn safe_to_repeat(&self, args: &Args) -> bool {
        self.read_only(args) || !args.get(CREATES).is_missing() || !args.get(REMOVES).is_missing()
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let ok_codes: Vec<i64> = match args.get(OK_CODES).kind() {
            Kind::List => args
                .get(OK_CODES)
                .as_list()
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_int)
                .collect(),
            _ => vec![0],
        };
        let read_only = self.read_only(args);
        process(cx, args, read_only, &|code| ok_codes.contains(&code))
    }
}

/// Performs the process of `exec` with the arguments of `exec`: `accepts`
/// says which exit codes succeed, and `read_only` makes `changed` false.
pub(crate) fn process(
    cx: &mut OpCx<'_>,
    args: &Args,
    read_only: bool,
    accepts: &dyn Fn(i64) -> bool,
) -> Outcome {
    let cmd = strings(args.get(CMD));
    let request = ExecRequest {
        cmd,
        env: args
            .get(ENV)
            .as_map()
            .map(|env| {
                env.iter()
                    .map(|(k, v)| (k.to_owned(), v.as_str().unwrap_or_default().to_owned()))
                    .collect()
            })
            .unwrap_or_default(),
        workdir: args.get(WORKDIR).as_str().map(str::to_owned),
        stdin: args.get(STDIN).as_bytes().unwrap_or_default().to_vec(),
    };
    let changed = if read_only { Some(false) } else { None };

    let watch = cx.watch();
    let result = match cx.machine.exec(&request, &watch, cx.output) {
        Ok(result) => result,
        Err(failure) => {
            let changed = match failure.progress {
                Progress::NotStarted => Some(false),
                _ => changed,
            };
            return Outcome::failure(failure, changed);
        }
    };
    let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    let text = stdout.trim_end_matches(is_space).to_owned();
    let name = &request.cmd[0];
    let (exit_code, failure) = match result.exit {
        exit if result.stopped.is_some() => (
            match exit {
                Exit::Code(code) => Value::int(code.into()),
                Exit::Signal(_) | Exit::Unknown => Value::NULL,
            },
            result.stopped.map(|code| {
                let why = match code {
                    Code::CANCELED => "the run was canceled while it ran",
                    Code::CONNECTION_LOST => "the connection to its machine was lost",
                    _ => "it did not end before its deadline",
                };
                let mut message = format!("{name} was ended: {why}");
                if result.alone {
                    message.push_str(
                        "; the machine could end only the process, \
                         and what it started can go on",
                    );
                }
                Failure::new(code, Progress::Unknown, message)
            }),
        ),
        Exit::Code(code) if accepts(code.into()) => (Value::int(code.into()), None),
        Exit::Code(code) => (
            Value::int(code.into()),
            Some(Failure::new(
                Code::UNACCEPTED_EXIT_CODE,
                Progress::Completed,
                format!("{name} ended with the exit code {code}"),
            )),
        ),
        Exit::Signal(signal) => (
            Value::NULL,
            Some(Failure::new(
                Code::ENDED_BY_SIGNAL,
                Progress::Completed,
                format!("{name} was ended by the signal {signal}"),
            )),
        ),
        // A machine that breaks its contract: only a stopped call has it.
        Exit::Unknown => (
            Value::NULL,
            Some(Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                format!("{name} did not report how it ended"),
            )),
        ),
    };
    Outcome {
        failure,
        changed,
        fields: vec![
            Value::string(stdout),
            Value::string(stderr),
            exit_code,
            Value::string(text),
        ],
    }
}

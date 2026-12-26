//! `exec`: runs a program and waits for it (operations.md, section 3).
//!
//! No shell is involved. The machine of the session starts the process; this
//! operation checks the arguments, applies `okCodes` and `readOnly`, decodes
//! the outputs and makes the result fields. The input is a `string`, given
//! as UTF-8, `bytes`, or a stream (network.md, section 10). A process that the
//! machine ended at the deadline fails with `RCL5003`, and one that it ended
//! at a cancellation with `RCL5004`; both keep what the process printed
//! until then (operations.md, section 3.5).
//!
//! `sh` has no code here: the plan holds the `exec` of section 3.7.

use std::time::Duration;

use crate::clock::Watch;
use crate::diag::Code;
use crate::engine::op::{ArgError, SystemSession};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{ExecRequest, Exit, Failure, Fate, Keep, Machine, Progress};
use crate::message::{Message, public};
use crate::op::contract::EXEC as EXEC_INFO;
pub(crate) use crate::op::contract::exec::{
    CMD, CREATES, ENV, OK_CODES, READ_ONLY, REMOVES, STDIN, WORKDIR,
};
use crate::op::fs::{as_bytes, check_stream};
use crate::say;
use crate::value::{Kind, Value};

/// The operation `exec`.
#[derive(Debug)]
pub struct Exec;

/// The operation `exec`.
pub static EXEC: Exec = Exec;

/// How much longer than the engine waits for a machine the machine keeps a
/// process that ended: the engine sees a loss later than the machine can.
const HOLD: Duration = Duration::from_secs(60);

fn bad(index: usize, message: impl Into<Message>) -> Result<(), ArgError> {
    Err(ArgError::new(index, message))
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
                        say!(
                            "the name {} of env contains = or U+0000",
                            args.quote_name(ENV, name)
                        ),
                    );
                }
                if value.as_str().unwrap_or_default().contains('\0') {
                    return bad(
                        ENV,
                        say!(
                            "the value of {} in env contains U+0000",
                            args.quote_name(ENV, name)
                        ),
                    );
                }
            }
        }
        if let Some(dir) = args.get(WORKDIR).as_str()
            && (dir.is_empty() || dir.contains('\0'))
        {
            return bad(WORKDIR, "workdir is empty or contains U+0000");
        }
        check_stream(&EXEC_INFO, args, STDIN)?;
        for index in [CREATES, REMOVES] {
            let path = args.get(index);
            if !path.is_missing()
                && !path
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
            {
                return bad(
                    index,
                    say!(
                        "{} needs a nonempty path without U+0000",
                        public(EXEC_INFO.args[index])
                    ),
                );
            }
        }
        Ok(())
    }

    fn should_skip(
        &self,
        machine: &dyn Machine,
        args: &Args,
        watch: &Watch<'_>,
    ) -> Result<bool, Failure> {
        if let Some(path) = args.get(CREATES).as_str()
            && machine.stat(path, watch)?.is_some()
        {
            return Ok(true);
        }
        if let Some(path) = args.get(REMOVES).as_str() {
            return Ok(machine.stat(path, watch)?.is_none());
        }
        Ok(false)
    }

    fn checks_machine(&self, args: &Args) -> bool {
        !args.get(CREATES).is_missing() || !args.get(REMOVES).is_missing()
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
    let name = args.quote_item(CMD, 0).or("the program");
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
        stdin: as_bytes(args.get(STDIN)).unwrap_or_default().to_vec(),
        name: Some(name.clone()),
        without: cx.without,
        // A process that only reads runs again after a loss, and a part of
        // an input would look like all of it (sessions.md, section 5.4).
        keep: cx
            .session
            .filter(|_| !read_only && args.get(STDIN).is_missing())
            .and_then(SystemSession::patience)
            .map(|patience| Keep {
                hold: patience + HOLD,
                private: cx.sensitive,
            }),
    };
    let changed = if read_only { Some(false) } else { None };

    let watch = cx.watch();
    let mut result = match args.get(STDIN).as_stream() {
        None => cx.machine.exec(&request, &watch, cx.output),
        Some(stream) => cx
            .streams
            .open(stream)
            .map_err(Failure::before_start)
            .and_then(|input| cx.machine.exec_from(&request, input, &watch, cx.output)),
    };
    // The connection was lost, and the machine keeps the process: the try
    // goes on when it is back, however often that happens.
    while let Ok(lost) = &mut result
        && let Fate::Kept(kept) = &mut lost.fate
        && let Some(session) = cx.session
    {
        let kept = std::mem::take(&mut **kept);
        result = session.resume(kept, cx.deadline, cx.output);
    }
    if let (Ok(result), Some(session)) = (&result, cx.session)
        && matches!(result.fate, Fate::Away(_) | Fate::Gone | Fate::Short)
    {
        session.unseen();
    }
    let result = match result {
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
    let (exit_code, failure) = match result.exit {
        exit if result.stopped.is_some() => (
            match exit {
                Exit::Code(code) => Value::int(code.into()),
                Exit::Signal(_) | Exit::Unknown => Value::NULL,
            },
            result.stopped.map(|code| {
                match &result.fate {
                    Fate::Ended | Fate::Kept(_) => {}
                    Fate::Away(why) => {
                        let message = say!(
                            "the connection to the machine of {} was lost, and the machine did not come back: {}; {} can go on there",
                            name, why, name
                        );
                        return Failure::new(code, Progress::Unknown, message);
                    }
                    Fate::Gone => {
                        let message = say!(
                            "the connection to the machine of {} was lost, and {} is not there any longer: nobody knows how it ended",
                            name, name
                        );
                        return Failure::new(code, Progress::Unknown, message);
                    }
                    Fate::Short => {
                        let message = say!(
                            "the connection to the machine of {} was lost, and {} ended meanwhile, but the machine could not keep all of its output",
                            name, name
                        );
                        return Failure::new(code, Progress::Unknown, message);
                    }
                }
                let why = match code {
                    Code::CANCELED => "the run was canceled while it ran",
                    Code::CONNECTION_LOST => "the connection to its machine was lost",
                    _ => "it did not end before its deadline",
                };
                let alone = if result.alone {
                    "; the machine could end only the process, \
                     and what it started can go on"
                } else {
                    ""
                };
                let message = say!("{} was ended: {}{}", name, public(why), public(alone));
                Failure::new(code, Progress::Unknown, message)
            }),
        ),
        Exit::Code(code) if accepts(code.into()) => (Value::int(code.into()), None),
        Exit::Code(code) => (
            Value::int(code.into()),
            Some(Failure::new(
                Code::UNACCEPTED_EXIT_CODE,
                Progress::Completed,
                say!("{} ended with the exit code {}", name, code),
            )),
        ),
        Exit::Signal(signal) => (
            Value::NULL,
            Some(Failure::new(
                Code::ENDED_BY_SIGNAL,
                Progress::Completed,
                say!("{} was ended by the signal {}", name, signal),
            )),
        ),
        // A machine that breaks its contract: only a stopped call has it.
        Exit::Unknown => (
            Value::NULL,
            Some(Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                say!("{} did not report how it ended", name),
            )),
        ),
    };
    let fields = vec![
        Value::string(stdout),
        Value::string(stderr),
        exit_code,
        Value::string(text),
    ];
    match failure {
        None => Outcome::success(changed, fields),
        Some(failure) => Outcome {
            fields,
            ..Outcome::failure(failure, changed)
        },
    }
}

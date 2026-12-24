//! A machine that answers from a script, for tests and test harnesses.
//!
//! The script stands for the machine, not for the engine: it returns what a
//! machine observes, such as the exit code of a process. The engine under
//! test applies `okCodes` and `readOnly` and decides how the run goes on.
//! A call is answered by the first entry that was not used before and that
//! has its arguments. A call without such an entry fails with `RCL5006`.
//!
//! An entry can take time: the call sleeps on the clock of the run for its
//! duration, so a scripted clock moves forward at once. If the deadline of
//! the execution or the cancellation of the run comes first, the call
//! sleeps until that moment and gives the result of a process that the
//! machine ended there. A process that
//! ends gives each of its outputs as one piece, if it is not empty.

use std::sync::Mutex;

use super::{ExecRequest, ExecResult, Exit, Failure, Fate, Machine, Stream};
use crate::clock::{Waited, Watch};
use crate::diag::Code;

/// An entry of the script for `exec`.
#[derive(Clone, Debug)]
pub struct ExecEntry {
    /// The command that the call must have.
    pub cmd: Vec<String>,
    /// The environment that the call must have, if it is compared.
    pub env: Option<Vec<(String, String)>>,
    /// The working directory that the call must have, if it is compared.
    pub workdir: Option<String>,
    /// The answer of the machine.
    pub answer: Result<ExecResult, Failure>,
    /// How long the call takes, in nanoseconds of the clock of the run.
    /// `i64::MAX` stands for a process that never ends.
    pub duration: i64,
}

impl ExecEntry {
    /// An entry for `cmd` that ends with `code` and the two outputs.
    pub fn exit(cmd: &[&str], code: i32, stdout: &str, stderr: &str) -> ExecEntry {
        ExecEntry {
            cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
            env: None,
            workdir: None,
            answer: Ok(ExecResult {
                exit: Exit::Code(code),
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
                stopped: None,
                alone: false,
                fate: Fate::Ended,
            }),
            duration: 0,
        }
    }

    /// An entry for `cmd` that the machine answers with a failure.
    pub fn failure(cmd: &[&str], failure: Failure) -> ExecEntry {
        ExecEntry {
            cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
            env: None,
            workdir: None,
            answer: Err(failure),
            duration: 0,
        }
    }

    /// The same entry, taking `nanos` nanoseconds.
    #[must_use]
    pub fn taking(mut self, nanos: i64) -> ExecEntry {
        self.duration = nanos;
        self
    }

    fn matches(&self, request: &ExecRequest) -> bool {
        self.cmd == request.cmd
            && self.env.as_ref().is_none_or(|env| *env == request.env)
            && self
                .workdir
                .as_ref()
                .is_none_or(|w| request.workdir.as_ref() == Some(w))
    }
}

#[derive(Debug, Default)]
struct State {
    entries: Vec<(ExecEntry, bool)>,
    calls: Vec<ExecRequest>,
}

/// A scripted machine.
#[derive(Debug)]
pub struct Scripted {
    name: String,
    kernel: Option<String>,
    state: Mutex<State>,
}

impl Scripted {
    /// A machine with the name `name` and the entries of a script.
    pub fn new(name: &str, entries: Vec<ExecEntry>) -> Scripted {
        Scripted {
            name: name.to_owned(),
            kernel: None,
            state: Mutex::new(State {
                entries: entries.into_iter().map(|e| (e, false)).collect(),
                calls: Vec::new(),
            }),
        }
    }

    /// The machine with the name of its kernel, as a session type that
    /// reads it gives it.
    #[must_use]
    pub fn with_kernel(mut self, kernel: &str) -> Scripted {
        self.kernel = Some(kernel.to_owned());
        self
    }

    /// The calls of `exec` that the machine received, in their order.
    pub fn calls(&self) -> Vec<ExecRequest> {
        self.state.lock().expect("the script").calls.clone()
    }

    /// The entries that no call used.
    pub fn unused(&self) -> Vec<ExecEntry> {
        let state = self.state.lock().expect("the script");
        state
            .entries
            .iter()
            .filter(|(_, used)| !used)
            .map(|(e, _)| e.clone())
            .collect()
    }
}

impl Machine for Scripted {
    fn name(&self) -> &str {
        &self.name
    }

    fn kernel(&self) -> Option<&str> {
        self.kernel.as_deref()
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let (answer, duration) = {
            let mut state = self.state.lock().expect("the script");
            state.calls.push(request.clone());
            let entry = state
                .entries
                .iter_mut()
                .find(|(e, used)| !used && e.matches(request));
            match entry {
                Some((e, used)) => {
                    *used = true;
                    (e.answer.clone(), e.duration)
                }
                None => {
                    return Err(Failure::new(
                        Code::OPERATION_FAILED,
                        super::Progress::NotStarted,
                        format!("the script has no entry for exec {:?}", request.cmd),
                    ));
                }
            }
        };
        let stopped = match watch.wait(duration) {
            Waited::Done => {
                if let Ok(r) = &answer {
                    for (stream, bytes) in
                        [(Stream::Stdout, &r.stdout), (Stream::Stderr, &r.stderr)]
                    {
                        if !bytes.is_empty() {
                            output(stream, bytes);
                        }
                    }
                }
                return answer;
            }
            Waited::Deadline => Code::TIMEOUT,
            Waited::Canceled => Code::CANCELED,
        };
        // The machine ends the process at the deadline or at the
        // cancellation: it has no exit code and printed nothing.
        Ok(ExecResult {
            exit: Exit::Signal(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
            stopped: Some(stopped),
            alone: false,
            fate: Fate::Ended,
        })
    }
}

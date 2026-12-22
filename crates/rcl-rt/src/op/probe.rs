//! `probe`: runs a program that only reads (operations.md, section 3.8).
//!
//! A probe performs an `exec` with `readOnly: true` that accepts every exit
//! code, and adds `ok`. Its events name `exec`, as its calls in a
//! conformance case do (contracts/README.md, `formOf`). It is safe to
//! repeat after an unknown outcome (execution.md, section 3.2).

use crate::engine::op::{ArgError, DEFAULT_TIMEOUT};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Machine};
use crate::op::exec::{
    CMD, CREATES, ENV, EXEC, EXEC_INFO, READ_ONLY, REMOVES, STDIN, WORKDIR, process,
};
use crate::value::Value;

crate::result_type!(
    PROBE_RESULT,
    "probe",
    ["stdout", "stderr", "exitCode", "text", "ok"]
);

/// The arguments of `probe`, and the index of each in the arguments of
/// `exec`.
const PROBE_ARGS: [(&str, usize); 6] = [
    ("cmd", CMD),
    ("env", ENV),
    ("workdir", WORKDIR),
    ("stdin", STDIN),
    ("creates", CREATES),
    ("removes", REMOVES),
];

/// The facts of `probe`.
pub static PROBE_INFO: OpInfo = OpInfo {
    contract: "core",
    name: "probe",
    args: &["cmd", "env", "workdir", "stdin", "creates", "removes"],
    host: true,
    result: &PROBE_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: false,
    form_of: Some("exec"),
};

/// The operation `probe`.
#[derive(Debug)]
pub struct Probe;

/// The operation `probe`.
pub static PROBE: Probe = Probe;

/// The arguments of the `exec` that a probe performs: its own, and
/// `readOnly: true`.
fn exec_args(args: &Args) -> Args {
    let mut exec = Args::new(EXEC_INFO.args.len());
    for (index, (_, to)) in PROBE_ARGS.iter().enumerate() {
        exec.set(*to, args.get(index).clone());
    }
    exec.set(READ_ONLY, Value::bool(true));
    exec
}

impl Operation for Probe {
    fn info(&self) -> &'static OpInfo {
        &PROBE_INFO
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        EXEC.check(&exec_args(args)).map_err(|e| ArgError {
            index: PROBE_ARGS
                .iter()
                .position(|(_, to)| *to == e.index)
                .unwrap_or(0),
            message: e.message,
        })
    }

    fn should_skip(&self, machine: &dyn Machine, args: &Args) -> Result<bool, Failure> {
        EXEC.should_skip(machine, &exec_args(args))
    }

    fn read_only(&self, _: &Args) -> bool {
        true
    }

    fn safe_to_repeat(&self, _: &Args) -> bool {
        true
    }

    /// Every exit code succeeds. A process that ended with a code has `ok`,
    /// true for 0; one without a code has none.
    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let mut outcome = process(cx, &exec_args(args), true, &|_| true);
        if !outcome.fields.is_empty() {
            let ok = outcome.fields[2]
                .as_int()
                .map_or(Value::MISSING, |code| Value::bool(code == 0));
            outcome.fields.push(ok);
        }
        outcome
    }
}

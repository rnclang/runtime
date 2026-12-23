//! `probe`: runs a program that only reads (operations.md, section 3.8).
//!
//! A probe performs an `exec` with `readOnly: true` that accepts every exit
//! code, and adds `ok`. Its events name `exec`, as its calls in a
//! conformance case do (contracts/README.md, `formOf`). It is safe to
//! repeat after an unknown outcome (execution.md, section 3.2).

use crate::clock::Watch;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Machine};
use crate::op::contract::{EXEC as EXEC_INFO, PROBE as PROBE_INFO, probe};
use crate::op::exec::{CMD, CREATES, ENV, EXEC, READ_ONLY, REMOVES, STDIN, WORKDIR, process};
use crate::value::Value;

/// The arguments of `probe`, by their index, and the index of each in the
/// arguments of `exec`.
const PROBE_ARGS: [(usize, usize); 6] = [
    (probe::CMD, CMD),
    (probe::ENV, ENV),
    (probe::WORKDIR, WORKDIR),
    (probe::STDIN, STDIN),
    (probe::CREATES, CREATES),
    (probe::REMOVES, REMOVES),
];

/// The operation `probe`.
#[derive(Debug)]
pub struct Probe;

/// The operation `probe`.
pub static PROBE: Probe = Probe;

/// The arguments of the `exec` that a probe performs: its own, and
/// `readOnly: true`.
fn exec_args(args: &Args) -> Args {
    let mut exec = Args::new(EXEC_INFO.args.len());
    for (from, to) in PROBE_ARGS {
        exec.take(to, args, from);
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
                .find(|(_, to)| *to == e.index)
                .map_or(0, |(from, _)| *from),
            message: e.message,
        })
    }

    fn should_skip(
        &self,
        machine: &dyn Machine,
        args: &Args,
        watch: &Watch<'_>,
    ) -> Result<bool, Failure> {
        EXEC.should_skip(machine, &exec_args(args), watch)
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

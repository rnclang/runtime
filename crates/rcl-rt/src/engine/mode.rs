//! Modes: what "perform" means in a run and in a dry run.
//!
//! Everything that differs between these runs is behind this interface
//! (design/runtime.md, section 3.2). The state machine of the engine asks the
//! mode and has no branch of its own. A run has [`Run`], a dry run
//! (dry-run.md) has [`DryRun`].

use crate::diag::Code;
use crate::engine::op::{OpInfo, Planning};

/// What the engine does with an operation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Perform it.
    Perform,
    /// Compare the machine with what the operation would make it.
    Compare,
    /// Leave it out and publish the result of a left-out operation.
    LeaveOut,
}

/// A mode of a run.
pub trait Mode: Send + Sync {
    /// Whether this is a dry run. An operation that the mode performs, such
    /// as `sleep`, can do its work differently in one. No expression sees
    /// it (dry-run.md, section 1).
    fn dry_run(&self) -> bool {
        false
    }

    /// What to do with an operation whose arguments are known. `read_only`
    /// tells whether the invocation only reads, as `exec` with `readOnly:
    /// true` does.
    fn action(&self, op: &OpInfo, read_only: bool) -> Action {
        let _ = (op, read_only);
        Action::Perform
    }

    /// Whether an expression may read an unknown value. Only a dry run has
    /// unknown values. The engine then applies the table of dry-run.md,
    /// section 3.3.
    fn unknown_values(&self) -> bool {
        false
    }

    /// Whether the failure with `code` of the operation `op` lets the run
    /// go on: the step becomes planned and carries the failure. `after`
    /// tells whether the step follows left-out work (dry-run.md, section 6).
    fn lets_pass(&self, op: &OpInfo, code: Code, after: bool) -> bool {
        let _ = (op, code, after);
        false
    }
}

/// A run: every operation is performed, and the policies decide whether a
/// failure ends the run.
#[derive(Clone, Copy, Debug, Default)]
pub struct Run;

impl Mode for Run {}

/// A dry run (dry-run.md): the engine performs what only reads, compares
/// what has a form for a dry run, and leaves out every other operation.
#[derive(Clone, Copy, Debug, Default)]
pub struct DryRun;

impl Mode for DryRun {
    fn dry_run(&self) -> bool {
        true
    }

    /// The capabilities `planning` and `application` of the contract
    /// decide (dry-run.md, section 2).
    fn action(&self, op: &OpInfo, read_only: bool) -> Action {
        match op.planning {
            Planning::Yes if op.application => Action::Compare,
            Planning::Yes => Action::Perform,
            Planning::Conditional if read_only => Action::Perform,
            Planning::Conditional | Planning::No => Action::LeaveOut,
        }
    }

    fn unknown_values(&self) -> bool {
        true
    }

    /// A failure of an operation of `host` after left-out work, other than
    /// a cancellation, can come from the changes that were left out.
    fn lets_pass(&self, op: &OpInfo, code: Code, after: bool) -> bool {
        after && op.host && code != Code::CANCELED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::op::contract::{EXEC, FAIL, FILE, FS_READ, MESSAGE, REBOOT};

    #[test]
    fn a_dry_run_acts_by_the_capabilities() {
        let rows: [(&OpInfo, bool, Action); 7] = [
            (&MESSAGE, false, Action::Perform),
            (&FS_READ, false, Action::Perform),
            (&FILE, false, Action::Compare),
            (&EXEC, false, Action::LeaveOut),
            (&EXEC, true, Action::Perform),
            (&REBOOT, false, Action::LeaveOut),
            (&REBOOT, true, Action::LeaveOut),
        ];
        for (op, read_only, want) in rows {
            assert_eq!(DryRun.action(op, read_only), want, "{}", op.name);
            assert_eq!(Run.action(op, read_only), Action::Perform, "{}", op.name);
        }
    }

    #[test]
    fn a_dry_run_lets_a_failure_of_a_machine_pass_after_left_out_work() {
        let rows: [(&OpInfo, Code, bool, bool); 5] = [
            (&FS_READ, Code::FILE_NOT_FOUND, true, true),
            (&FS_READ, Code::FILE_NOT_FOUND, false, false),
            (&FS_READ, Code::CANCELED, true, false),
            (&FS_READ, Code::TIMEOUT, true, true),
            (&FAIL, Code::EXPLICIT_FAILURE, true, false),
        ];
        for (op, code, after, want) in rows {
            assert_eq!(
                DryRun.lets_pass(op, code, after),
                want,
                "{} {code}",
                op.name
            );
            assert!(!Run.lets_pass(op, code, after));
        }
    }
}

//! Modes: what "perform" means in a run, a dry run and a resumed run.
//!
//! Everything that differs between these runs is behind this interface
//! (design/runtime.md, section 3.2). The state machine of the engine asks the
//! mode and has no branch of its own. This part has one mode, [`Run`].

use crate::engine::op::OpInfo;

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
    /// Whether this is a dry run. Expressions can see it.
    fn dry_run(&self) -> bool {
        false
    }

    /// What to do with an operation.
    fn action(&self, op: &OpInfo) -> Action {
        let _ = op;
        Action::Perform
    }
}

/// A run: every operation is performed, and the policies decide whether a
/// failure ends the run.
#[derive(Clone, Copy, Debug, Default)]
pub struct Run;

impl Mode for Run {}

//! `reboot`: restarts the system of the target and waits until it is back
//! (operations.md, section 5.3).
//!
//! The operation works on the session of its try and not only on a machine:
//! the restart ends the connection, and only the engine can open it again
//! ([`SystemSession`]). The boot id, a value that the system makes new at
//! every start, tells whether the system has started again. Every five
//! seconds the operation makes one try to open the session, or reads the
//! boot id if the session is open.
//!
//! From the start of the reboot on, no failure has the outcome
//! `notStarted`, also not that of an opening: another try would restart the
//! system once more.

use crate::clock::Waited;
use crate::diag::Code;
use crate::engine::op::SystemSession;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress};

/// The time from one try to reach the system to the next, in nanoseconds.
const EVERY: i64 = 5_000_000_000;

/// The operation `reboot`.
#[derive(Debug)]
pub struct Reboot;

/// The operation `reboot`.
pub static REBOOT: Reboot = Reboot;

impl Operation for Reboot {
    fn info(&self) -> &'static OpInfo {
        &crate::op::contract::REBOOT
    }

    fn refuses_program(&self) -> bool {
        true
    }

    fn perform(&self, cx: &mut OpCx<'_>, _: &Args) -> Outcome {
        let Some(session) = cx.session else {
            return Outcome::failure(
                Failure::new(
                    Code::RESTART_NEEDED,
                    Progress::NotStarted,
                    "the machine that runs the program has to be restarted: restart it and run \
                     the program again",
                ),
                Some(false),
            );
        };
        // Until the reboot starts, a failure changed nothing.
        let before = match session.boot_id() {
            Ok(id) => id,
            Err(failure) => return Outcome::failure(failure.before_change(), Some(false)),
        };
        if let Err(failure) = session.restart() {
            let changed = (failure.progress == Progress::NotStarted).then_some(false);
            return Outcome::failure(failure, changed);
        }
        match back(cx, session, &before) {
            Ok(()) => {}
            Err(failure) => return Outcome::failure(started(failure), None),
        }
        // The system has restarted, whatever happens to the sessions that
        // worked through this one.
        match session.reopen() {
            Ok(()) => Outcome::success(Some(true), Vec::new()),
            Err(failure) => Outcome::failure(started(failure), Some(true)),
        }
    }
}

/// The failure `failure` of a call after the start of the reboot.
fn started(failure: Failure) -> Failure {
    Failure {
        progress: Progress::Unknown,
        ..failure
    }
}

/// Waits until the system has another boot id than `before`.
fn back(cx: &OpCx<'_>, session: &dyn SystemSession, before: &str) -> Result<(), Failure> {
    let watch = cx.watch();
    let mut last = cx.clock.elapsed();
    loop {
        // A try that took longer than the interval is followed at once by
        // the next one.
        let wait = (last + EVERY - cx.clock.elapsed()).max(0);
        match watch.wait(wait) {
            Waited::Done if !watch.passed() => {}
            Waited::Done | Waited::Deadline => {
                return Err(Failure::new(
                    Code::TIMEOUT,
                    Progress::Unknown,
                    "the system did not restart before the deadline",
                ));
            }
            Waited::Canceled => {
                return Err(Failure::new(
                    Code::CANCELED,
                    Progress::Unknown,
                    "the run was canceled while reboot waited for the system",
                ));
            }
        }
        last = cx.clock.elapsed();
        if session.is_open() {
            match session.boot_id() {
                Ok(id) if id != before => return Ok(()),
                // The system has not restarted yet.
                Ok(_) => {}
                // The shutdown ended the connection or the shell of the
                // call, or the deadline ended the call: the wait above
                // tells.
                Err(failure) if failure.progress != Progress::Completed => {}
                Err(failure) => return Err(failure),
            }
        } else {
            match session.open() {
                Ok(()) => {}
                Err(failure) if failure.code == Code::HOST_UNREACHABLE => {}
                // A stop during the opening: the wait above tells.
                Err(failure) if matches!(failure.code, Code::TIMEOUT | Code::CANCELED) => {}
                Err(failure) => return Err(failure),
            }
        }
    }
}

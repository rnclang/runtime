//! `sleep`: waits for a duration (operations.md, section 5).
//!
//! The wait is a wait on the clock of the run, so a scripted clock moves at
//! once. `sleep` has no default deadline (`timeout: none`); its step can
//! give one. The deadline ends the wait with `RCL5003`, and a cancellation
//! with `RCL5004`. A dry run performs it without waiting.

use crate::clock::Waited;
use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress};

crate::result_type!(SLEEP_RESULT, "sleep", []);

/// The facts of `sleep`.
pub static SLEEP_INFO: OpInfo = OpInfo {
    contract: "core",
    name: "sleep",
    args: &["duration"],
    host: false,
    result: &SLEEP_RESULT,
    timeout: None,
    reconciliation: true,
    form_of: None,
};

/// The operation `sleep`.
#[derive(Debug)]
pub struct Sleep;

/// The operation `sleep`.
pub static SLEEP: Sleep = Sleep;

impl Operation for Sleep {
    fn info(&self) -> &'static OpInfo {
        &SLEEP_INFO
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        match args.get(0).as_duration() {
            Some(d) if d >= 0 => Ok(()),
            Some(_) => Err(ArgError {
                index: 0,
                message: "the duration of sleep must not be negative".to_owned(),
            }),
            None => Err(ArgError {
                index: 0,
                message: "sleep needs a duration".to_owned(),
            }),
        }
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        if cx.dry_run {
            return Outcome::success(Some(false), Vec::new());
        }
        let duration = args.get(0).as_duration().unwrap_or(0);
        let failure = match cx.watch().wait(duration) {
            Waited::Done => return Outcome::success(Some(false), Vec::new()),
            Waited::Deadline => Failure::new(
                Code::TIMEOUT,
                Progress::Unknown,
                "the deadline passed while sleep waited",
            ),
            Waited::Canceled => Failure::new(
                Code::CANCELED,
                Progress::Unknown,
                "the run was canceled while sleep waited",
            ),
        };
        Outcome::failure(failure, Some(false))
    }
}

//! `message`: reports its text as an event (operations.md, section 5).
//!
//! The text is the argument `text` of the event `Started`, and a sink shows
//! it. The operation always succeeds and changes nothing.

use crate::engine::op::DEFAULT_TIMEOUT;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};

crate::result_type!(MESSAGE_RESULT, "message", []);

/// The facts of `message`.
pub static MESSAGE_INFO: OpInfo = OpInfo {
    contract: "core",
    name: "message",
    args: &["text"],
    host: false,
    result: &MESSAGE_RESULT,
    timeout: Some(DEFAULT_TIMEOUT),
    reconciliation: true,
    form_of: None,
};

/// The operation `message`.
#[derive(Debug)]
pub struct Message;

/// The operation `message`.
pub static MESSAGE: Message = Message;

impl Operation for Message {
    fn info(&self) -> &'static OpInfo {
        &MESSAGE_INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        Outcome::success(Some(false), Vec::new())
    }
}

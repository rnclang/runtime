//! `message`: reports its text as an event (operations.md, section 5).
//!
//! The text is the argument `text` of the event `Started`, and a sink shows
//! it. The operation always succeeds and changes nothing.

use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};

/// The operation `message`.
#[derive(Debug)]
pub struct Message;

/// The operation `message`.
pub static MESSAGE: Message = Message;

impl Operation for Message {
    fn info(&self) -> &'static OpInfo {
        &crate::op::contract::MESSAGE
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        Outcome::success(Some(false), Vec::new())
    }
}

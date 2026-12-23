//! `fail`: fails with a text (operations.md, section 5).
//!
//! The failure has the code `RCL5001`, or the code of the argument `code`
//! that only a module of `std/` can give, the outcome `completed`, and the
//! text as its message. It is never tried again (execution.md, section
//! 3.2). A dry run performs it too.

use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress};
use crate::message::Quote;
use crate::say;

use crate::op::contract::fail::{CODE, TEXT};

/// The operation `fail`.
#[derive(Debug)]
pub struct Fail;

/// The operation `fail`.
pub static FAIL: Fail = Fail;

/// The code that `text` names: `RCL4xxx` or `RCL5xxx` with a name in
/// diagnostics.yaml.
fn code(text: &str) -> Option<Code> {
    let digits = text.strip_prefix("RCL")?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code = Code(digits.parse().ok()?);
    (matches!(code.0 / 1000, 4 | 5) && !code.name().is_empty()).then_some(code)
}

impl Operation for Fail {
    fn info(&self) -> &'static OpInfo {
        &crate::op::contract::FAIL
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let given = args.get(CODE);
        if given.is_missing() || given.as_str().and_then(code).is_some() {
            return Ok(());
        }
        Err(ArgError::new(
            CODE,
            "code must name a code RCL4xxx or RCL5xxx of the language",
        ))
    }

    fn perform(&self, _: &mut OpCx<'_>, args: &Args) -> Outcome {
        let code = args
            .get(CODE)
            .as_str()
            .and_then(code)
            .unwrap_or(Code::EXPLICIT_FAILURE);
        let text = args.get(TEXT).as_str().unwrap_or_default();
        let message = say!("{}", Quote::new(text, args.public(TEXT)));
        let failure = Failure::new(code, Progress::Completed, message).explicit();
        Outcome::failure(failure, Some(false))
    }
}

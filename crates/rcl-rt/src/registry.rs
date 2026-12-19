//! A table from contract names to operations (design/runtime.md, section 2).
//!
//! Only the build of the runtime that `runcil` links for `runcil run` has
//! this module, as the cargo feature `registry`. A pack never has it: a
//! built program refers to each operation by its symbol, and the link keeps
//! only the operations that its scenario uses.

use crate::engine::Operation;
use crate::op;

/// Every operation of the runtime, by its contract name.
pub const OPERATIONS: [(&str, &dyn Operation); 2] =
    [("exec", &op::EXEC), ("message", &op::MESSAGE)];

/// The operation with the contract name `name`.
pub fn operation(name: &str) -> Option<&'static dyn Operation> {
    OPERATIONS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, op)| *op)
}

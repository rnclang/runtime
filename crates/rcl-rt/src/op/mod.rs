//! The primitive operations of the runtime.
//!
//! Each operation is a static value that implements
//! [`Operation`](crate::engine::Operation), with the constant of its facts
//! next to it. A program refers to an operation by its symbol, so a program
//! holds only the operations that its scenario uses. `sh` is not an
//! operation of the runtime: the plan holds the `exec` that it is
//! (operations.md, section 3.7). `probe` is a form of `exec` that the
//! engine performs (section 3.8).

pub mod exec;
pub mod fail;
pub mod message;
pub mod probe;
pub mod sleep;

pub use exec::EXEC;
pub use fail::FAIL;
pub use message::MESSAGE;
pub use probe::PROBE;
pub use sleep::SLEEP;

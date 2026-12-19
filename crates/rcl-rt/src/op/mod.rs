//! The primitive operations of the runtime.
//!
//! Each operation is a static value that implements
//! [`Operation`](crate::engine::Operation), with the constant of its facts
//! next to it. A program refers to an operation by its symbol, so a program
//! holds only the operations that its scenario uses. `sh` and `probe` are
//! not operations of the runtime: the checker turns both into `exec`.

pub mod exec;
pub mod message;

pub use exec::EXEC;
pub use message::MESSAGE;

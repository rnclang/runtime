//! The runtime of Runcil.
//!
//! Both `runcil run` and `runcil build` link a native program against a
//! runtime pack through the C interface of `rcl-rt-pack`. See
//! design/runtime.md in the specification repository for the modules.

pub mod abi;
pub mod cli;
pub mod clock;
pub mod engine;
pub mod event;
pub mod host;
pub mod message;
pub mod net;
pub mod op;
pub mod otlp;
pub mod secure;
pub mod session;
pub mod terminal;
#[cfg(feature = "world")]
pub mod world;
// The engine and the checker use the same value types and operations.
pub use rcl_value::{Code, EvalError, Kind, Pos, Value, diag, func, ops, table, text, value};

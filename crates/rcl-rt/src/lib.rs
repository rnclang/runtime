//! The runtime of Runcil.
//!
//! Both `runcil run` and `runcil build` link a native program against a
//! runtime pack through the C interface of `rcl-rt-pack`. See
//! design/runtime.md in the specification repository for the modules.

pub mod abi;
pub mod cli;
pub mod clock;
pub mod diag;
pub mod engine;
pub mod event;
pub mod func;
pub mod host;
pub mod op;
pub mod ops;
pub mod text;
pub mod value;

pub use diag::{Code, EvalError, Pos};
pub use value::{Kind, Value};

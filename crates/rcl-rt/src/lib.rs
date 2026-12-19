//! The runtime of Runcil.
//!
//! `runcil run` links this crate as an ordinary Rust library. `runcil build`
//! links it into every program as LLVM bitcode, through the C interface of the
//! crate `rcl-rt-pack`. design/runtime.md in the specification repository
//! describes its modules.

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
#[cfg(feature = "registry")]
pub mod registry;
pub mod value;

pub use diag::{Code, EvalError, Pos};
pub use value::{Kind, Value};

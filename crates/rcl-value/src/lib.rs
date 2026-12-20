//! Pure Runcil values and expressions shared by the compiler and runtime.
//! Evaluation needs only values, checked types and source positions.

pub mod diag;
pub mod func;
pub mod layout;
pub mod ops;
pub mod text;
pub mod value;

pub use diag::{Code, EvalError, Pos};
pub use value::{Kind, Value};

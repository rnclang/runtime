//! The static library of the Runcil runtime.
//!
//! Building this crate with `--emit=llvm-bc` gives the bitcode of a pack: the
//! runtime, the crates that it uses, and the parts of the Rust standard
//! library that they reach. `xtask pack` does that for every target.

pub use rcl_rt;

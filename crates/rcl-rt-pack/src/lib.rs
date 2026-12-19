//! The static library of the Runcil runtime.
//!
//! A pack holds the bitcode of this crate as a static library, built with
//! fat link-time optimization and `--emit=llvm-bc`. With fat LTO, rustc
//! merges the runtime, the crates that it uses and the parts of the Rust
//! standard library that they reach into that one file
//! (design/architecture.md, section 7.1). The task `xtask pack` that does
//! this arrives with rnclang/runtime#10.

//! The exported functions are those of the module `abi` of `rcl-rt`
//! (docs/abi.md). They have C linkage, so linking this crate keeps them.

pub use rcl_rt;

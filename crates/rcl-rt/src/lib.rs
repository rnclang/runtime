//! The runtime of Runcil.
//!
//! `runcil run` links this crate as an ordinary Rust library. `runcil build`
//! links it into every program as LLVM bitcode, through the C interface of the
//! crate `rcl-rt-pack`. design/runtime.md in the specification repository
//! describes its modules.

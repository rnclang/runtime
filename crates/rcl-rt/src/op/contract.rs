//! The facts of the operations of `contracts/core.yaml`.
//!
//! The build script writes this module from the pinned contract file
//! (design/runtime.md, section 3.3): the record types of the contract, such
//! as [`FILE_INFO_TYPE`], an [`OpInfo`] for every operation, with its result
//! type, and a module of argument indexes in the order of the contract, such
//! as [`file::CONTENT`]. An operation of the runtime takes its
//! facts from here and adds only its work.

use crate::engine::op::{Changed, DEFAULT_TIMEOUT, OpInfo, Planning, Sensitive};
use crate::value::{RecordType, StrRef};

include!(concat!(env!("OUT_DIR"), "/core.rs"));

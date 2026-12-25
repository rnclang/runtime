//! The facts of the operations of `contracts/core.yaml` and
//! `contracts/net.yaml`, and of the session type of `contracts/ssh.yaml`.
//!
//! The build script writes this module from the pinned contract files
//! (design/runtime.md, section 3.3): the record types of the contract, such
//! as [`FILE_INFO_TYPE`], an [`OpInfo`] for every operation, with its result
//! type, and a module of argument indexes in the order of the contract, such
//! as [`file::CONTENT`]. An operation of the runtime takes its
//! facts from here and adds only its work. Each session type of the
//! contract has a [`SessionInfo`], such as [`SESSION_SUDO`], and a module of
//! setting indexes, such as [`session_sudo::USER`].

use std::borrow::Cow;

use crate::engine::op::{Changed, DEFAULT_TIMEOUT, Manages, OpInfo, Planning, Sensitive};
use crate::session::{Constant, Profile, SessionInfo, Setting, SettingType};
use crate::value::{RecordType, StrRef};

include!(concat!(env!("OUT_DIR"), "/core.rs"));
include!(concat!(env!("OUT_DIR"), "/net.rs"));
include!(concat!(env!("OUT_DIR"), "/ssh.rs"));

//! The session type `local`: the machine that runs the program
//! (sessions.md, section 4.1).
//!
//! A session of this type has the profile `build`. It is ready at once,
//! reports no event and is never closed: the engine gives the machine of
//! the program for it, and never calls `open`.

use super::{Below, Means, Opened, SessionInfo, SessionType, Settings};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Failure, Progress};

/// The session type `local`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Local;

/// The session type `local`, as its symbol names it.
pub static LOCAL: Local = Local;

impl SessionType for Local {
    fn info(&self) -> &'static SessionInfo {
        &super::SESSION_LOCAL
    }

    fn open(&self, _: &Settings, below: Below<'_>, _: &Watch<'_>, _: &Means) -> Opened {
        Opened::failed(
            below.machine_name().unwrap_or("local"),
            Failure::new(
                Code::OPERATION_FAILED,
                Progress::NotStarted,
                "a session of the type local is the machine of the program and is never opened",
            ),
        )
    }
}

//! What the engine gives to `reboot`: the session of the try, to end it with
//! its system and to open it again (design/runtime.md, section 13.18).

use std::sync::{Arc, Mutex};

use super::op::SystemSession;
use super::run::Engine;
use super::session::{Need, Ready, Session, TRIES, lock};
use crate::diag::Code;
use crate::host::{Failure, Progress};
use crate::message::public;
use crate::say;

/// The session of a try, as `reboot` uses it.
pub(super) struct Target<'a, 'e, 'r> {
    engine: &'a Engine<'e, 'r>,
    session: &'a Arc<Session>,
    need: Need<'a>,
    /// The sessions that worked through the connection when the restart
    /// began.
    through: Mutex<Vec<Arc<Session>>>,
}

impl<'a, 'e, 'r> Target<'a, 'e, 'r> {
    /// The session `session` of a try with the limits `need`.
    pub fn new(
        engine: &'a Engine<'e, 'r>,
        session: &'a Arc<Session>,
        need: Need<'a>,
    ) -> Target<'a, 'e, 'r> {
        Target {
            engine,
            session,
            need,
            through: Mutex::new(Vec::new()),
        }
    }

    /// The connection that the session has now.
    fn current(&self) -> Result<Ready, Failure> {
        self.session.current().ok_or_else(|| {
            Failure::new(
                Code::CONNECTION_LOST,
                Progress::NotStarted,
                say!(
                    "the connection of the session {} was lost",
                    public(&self.session.name)
                ),
            )
        })
    }
}

impl SystemSession for Target<'_, '_, '_> {
    fn boot_id(&self) -> Result<String, Failure> {
        let ready = self.current()?;
        let result = ready
            .machine(self.engine.env.target)
            .boot_id(&self.need.watch);
        if let Err(failure) = &result
            && failure.code == Code::CONNECTION_LOST
        {
            self.session.lose(&ready);
        }
        result
    }

    fn restart(&self) -> Result<(), Failure> {
        let ready = self.current()?;
        *lock(&self.through) = ready.through();
        let result = ready
            .machine(self.engine.env.target)
            .reboot(&self.need.watch);
        match result {
            Err(failure)
                if failure.code != Code::CONNECTION_LOST
                    || failure.progress == Progress::NotStarted =>
            {
                Err(failure)
            }
            _ => {
                self.session.lose_system(&ready);
                Ok(())
            }
        }
    }

    fn is_open(&self) -> bool {
        self.session.current().is_some()
    }

    fn open(&self) -> Result<(), Failure> {
        self.engine
            .ready_in(self.session, &self.need, 1)
            .map(|_| ())
    }

    fn reopen(&self) -> Result<(), Failure> {
        for session in std::mem::take(&mut *lock(&self.through)) {
            self.engine.ready_in(&session, &self.need, TRIES)?;
        }
        Ok(())
    }
}

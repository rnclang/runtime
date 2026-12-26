//! The session type `sudo`: the machine of another session, used as
//! another user (sessions.md, section 4.3; design/runtime.md, section 4.5).
//!
//! One try makes a [`Sudo`] transport over the transport of the session
//! below and tests it once. The connection is [`Posix`] over that
//! transport, and a `sudo` that works through this session wraps it again.
//! Over the machine of the program the transport below is a local process
//! ([`Spawn`]). The name of the machine is the user, `@` and the machine
//! below, such as `root@web01` (design/runtime.md, section 13.23).

use std::sync::Arc;
use std::time::Duration;

use super::{Below, Connection, Means, Opened, SessionInfo, SessionType, Settings, unusable};
use crate::clock::Watch;
use crate::host::Machine;
use crate::host::local::spawn::Spawn;
use crate::host::posix::{Posix, Transport};
use crate::host::sudo::Sudo;
use crate::op::contract::session_sudo;

/// The session type `sudo`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SudoType;

/// The session type `sudo`, as its symbol names it.
pub static SUDO: SudoType = SudoType;

/// A `sudo` session that is open: `posix` over the transport of `sudo`.
struct Elevated {
    machine: Posix,
    transport: Arc<dyn Transport>,
}

impl Connection for Elevated {
    fn machine(&self) -> &dyn Machine {
        &self.machine
    }

    fn transport(&self) -> Option<Arc<dyn Transport>> {
        Some(Arc::clone(&self.transport))
    }
}

impl SessionType for SudoType {
    fn info(&self) -> &'static SessionInfo {
        &super::SESSION_SUDO
    }

    fn open(
        &self,
        settings: &Settings,
        below: Below<'_>,
        watch: &Watch<'_>,
        means: &Means,
    ) -> Opened {
        let user = settings.text(session_sudo::USER).unwrap_or("root");
        let below_name = below.machine_name().unwrap_or("local");
        let machine = format!("{user}@{below_name}");
        let via: Arc<dyn Transport> = match below {
            Below::Program(_) => Arc::new(Spawn::new().without(means.without())),
            Below::Open(connection) => match connection.transport() {
                Some(transport) => transport,
                None => return Opened::failed(&machine, unusable("sudo", below_name)),
            },
            Below::None => return Opened::failed(&machine, unusable("sudo", below_name)),
        };
        let password = settings.get(session_sudo::PASSWORD);
        let password = password
            .as_str()
            .map(str::as_bytes)
            .or_else(|| password.as_bytes());
        let limit = settings
            .get(session_sudo::CONNECT_TIMEOUT)
            .as_duration()
            .and_then(|d| u64::try_from(d).ok())
            .map_or(Duration::from_secs(30), Duration::from_nanos);
        let opened = Sudo::new(via, user, password, limit).and_then(|sudo| {
            sudo.test(watch)?;
            let transport: Arc<dyn Transport> = Arc::new(sudo);
            let connection: Arc<dyn Connection> = Arc::new(Elevated {
                machine: Posix::new(&machine, Arc::clone(&transport)),
                transport,
            });
            Ok(connection)
        });
        Opened {
            machine,
            connection: opened,
        }
    }
}

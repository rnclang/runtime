//! The session type `ssh`: a machine reached over SSH (sessions.md,
//! section 4.2; design/runtime.md, sections 4.4 and 13.19).
//!
//! One try is one call of [`Driver::open_once`](crate::host::ssh::Driver):
//! the engine makes the tries and the waits between them. The connection
//! is [`Posix`] over the SSH connection, which is also the transport that a
//! `sudo` session through this one takes, and an `ssh` session whose `via`
//! names this one opens a channel of it. The name of the machine is the
//! setting `host` (design/runtime.md, section 13.23).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use zeroize::Zeroizing;

use super::{Below, Connection, Means, Opened, SessionInfo, SessionType, Settings, unusable};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::posix::{Posix, Transport};
use crate::host::ssh::{self, Driver, Verify};
use crate::host::{Failure, Machine, Progress};
use crate::op::contract::session_ssh;

/// The session type `ssh`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SshType;

/// The session type `ssh`, as its symbol names it.
pub static SSH: SshType = SshType;

/// An `ssh` session that is open: `posix` over the connection.
struct Remote {
    machine: Posix,
    connection: ssh::Connection,
}

impl Connection for Remote {
    fn machine(&self) -> &dyn Machine {
        &self.machine
    }

    fn transport(&self) -> Option<Arc<dyn Transport>> {
        Some(Arc::new(self.connection.clone()))
    }

    fn ssh(&self) -> Option<&ssh::Connection> {
        Some(&self.connection)
    }

    fn lost(&self) -> bool {
        self.connection.is_closed()
    }
}

impl SessionType for SshType {
    fn info(&self) -> &'static SessionInfo {
        &super::SESSION_SSH
    }

    fn reconnect_timeout(&self, settings: &Settings) -> Option<i64> {
        let timeout = settings.get(session_ssh::RECONNECT_TIMEOUT);
        Some(timeout.as_duration().unwrap_or(0))
    }

    fn open(
        &self,
        settings: &Settings,
        below: Below<'_>,
        watch: &Watch<'_>,
        means: &Means,
    ) -> Opened {
        let host = settings.text(session_ssh::HOST).unwrap_or_default();
        let via = match below {
            Below::None => None,
            Below::Open(connection) => match connection.ssh() {
                Some(via) => Some(via),
                None => {
                    let name = connection.machine().name();
                    return Opened::failed(host, unusable("ssh", name));
                }
            },
            Below::Program(machine) => {
                return Opened::failed(host, unusable("ssh", machine.name()));
            }
        };
        let opened = convert(settings).and_then(|ssh| {
            let connection = means.part(Driver::new).open_once(&ssh, via, watch)?;
            let transport: Arc<dyn Transport> = Arc::new(connection.clone());
            let remote: Arc<dyn Connection> = Arc::new(Remote {
                // The driver read the kernel in the try, within
                // connectTimeout; the engine compares it.
                machine: Posix::new(host, transport).with_kernel(connection.kernel()),
                connection,
            });
            Ok(remote)
        });
        Opened {
            machine: host.to_owned(),
            connection: opened,
        }
    }
}

/// The settings of the transport from the bound settings of the session.
/// A file of known hosts is needed only without `hostKey`.
fn convert(settings: &Settings) -> Result<ssh::Settings, Failure> {
    let text = |index| settings.text(index).map(str::to_owned);
    let secret = |index| {
        let value = settings.get(index);
        value
            .as_str()
            .map(str::as_bytes)
            .or_else(|| value.as_bytes())
            .map(|bytes| Zeroizing::new(bytes.to_vec()))
    };
    let duration = |index, default| {
        settings
            .get(index)
            .as_duration()
            .and_then(|d| u64::try_from(d).ok())
            .map_or(default, Duration::from_nanos)
    };
    let host_key = text(session_ssh::HOST_KEY);
    let known_hosts = match text(session_ssh::KNOWN_HOSTS) {
        Some(path) => PathBuf::from(path),
        None => match ssh::default_known_hosts() {
            Some(path) => path,
            None if host_key.is_some() => PathBuf::new(),
            None => {
                return Err(Failure::new(
                    Code::HOST_KEY_REJECTED,
                    Progress::NotStarted,
                    "the key of the machine cannot be checked: neither hostKey nor knownHosts is given, and HOME is not set",
                ));
            }
        },
    };
    let host = text(session_ssh::HOST).unwrap_or_default();
    let user = text(session_ssh::USER).unwrap_or_default();
    let mut ssh = ssh::Settings::new(&host, &user, known_hosts);
    ssh.port = settings
        .get(session_ssh::PORT)
        .as_int()
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(22);
    ssh.identity = secret(session_ssh::IDENTITY);
    ssh.passphrase = secret(session_ssh::PASSPHRASE);
    ssh.password = secret(session_ssh::PASSWORD);
    ssh.agent = settings.get(session_ssh::AGENT).as_bool() == Some(true);
    ssh.agent_socket = ssh.agent.then(ssh::agent_socket).flatten();
    if settings.text(session_ssh::VERIFY) == Some("new") {
        ssh.verify = Verify::New;
    }
    ssh.host_key = host_key;
    ssh.connect_timeout = duration(session_ssh::CONNECT_TIMEOUT, Duration::from_secs(30));
    ssh.keep_alive = duration(session_ssh::KEEP_ALIVE, Duration::from_secs(30));
    Ok(ssh)
}

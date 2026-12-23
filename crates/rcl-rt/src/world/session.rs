//! The sessions of a case (design/runtime.md, section 13.19): the world is
//! the provider of the run. Every try to open a session is a request `open`,
//! and the closing of an open one is a request `close`.
//!
//! The harness names the machine that a try reaches, so the names of the
//! events are those of the case. It answers with a kernel for a machine
//! that names its system. The engine compares it with the profile of the
//! session, as for every type, and gives the connection up after a
//! difference: dropping a [`Session`] sends nothing, because the session was
//! never open (conformance/README.md, "The world protocol").

use std::sync::Arc;

use super::channel::{self, Request};
use super::{Machine, World, progress};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{self, Failure, Progress};
use crate::session::{Below, Connection, Opened, Provider, SessionType, Settings};
use crate::value::json::Json;

/// An open session of the case: the machine that the answer to `open`
/// named.
struct Session {
    machine: Machine,
}

impl Connection for Session {
    fn machine(&self) -> &dyn host::Machine {
        &self.machine
    }

    fn close(&self) -> Result<(), String> {
        self.machine.close()
    }
}

impl Provider for World {
    /// The request `open` with the type, the settings that have a value,
    /// and the machine below, if the session works through one.
    fn open(
        &self,
        ty: &'static dyn SessionType,
        settings: &Settings,
        below: Below<'_>,
        _: &Watch<'_>,
    ) -> Opened {
        let info = ty.info();
        let ty = info.name;
        let values = info
            .settings
            .iter()
            .enumerate()
            .map(|(index, setting)| (setting.name, settings.get(index)));
        let mut request = Request::new("open")
            .text("type", ty)
            .object("settings", values);
        if let Some(via) = below.machine_name() {
            request = request.text("via", via);
        }
        // Without an answer that names it, the machine has no name.
        let failed = |machine: &str, message: String| {
            Opened::failed(
                machine,
                Failure::new(Code::OPERATION_FAILED, Progress::NotStarted, message),
            )
        };
        let Some(answer) = self.channel.request(request) else {
            return failed(
                "",
                format!("the harness did not answer the opening of a session {ty}"),
            );
        };
        let Some(Json::String(name)) = answer.get("machine") else {
            return failed(
                "",
                format!("the harness answered the opening of a session {ty} without a machine"),
            );
        };
        if let Some(doc) = answer.get("failure") {
            let Some((code, message)) = channel::failure(doc) else {
                return failed(
                    name,
                    format!("the failure of the opening of {name} has no code RCLnnnn"),
                );
            };
            let message = if message.is_empty() {
                format!("the session {ty} to {name} did not open: {}", code.name())
            } else {
                message
            };
            return Opened::failed(name, Failure::new(code, progress(code), message));
        }
        let mut machine = self.machine(name);
        if let Some(Json::String(kernel)) = answer.get("kernel") {
            machine.kernel = Some(kernel.clone());
        }
        Opened {
            machine: name.clone(),
            connection: Ok(Arc::new(Session { machine })),
        }
    }
}

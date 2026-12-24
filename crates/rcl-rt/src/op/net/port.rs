//! `net.check`: whether something accepts a TCP connection at a port
//! (network.md, section 6.2).

use std::time::Duration;

use super::{CONNECT_TIMEOUT, unanswered};
use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::local::Local;
use crate::host::{Failure, Network, Route};
use crate::message::public;
use crate::op::contract::{self, net_check};
use crate::op::fs::check_range;
use crate::say;

/// The operation `net.check`.
#[derive(Debug)]
pub struct Port;

/// The operation `net.check`.
pub static NET_CHECK: Port = Port;

/// The argument `host`.
fn host(args: &Args) -> &str {
    args.get(net_check::HOST).as_str().unwrap_or_default()
}

/// The argument `port`. [`Operation::check`] saw that it is one.
fn port(args: &Args) -> u16 {
    let port = args.get(net_check::PORT).as_int().unwrap_or_default();
    u16::try_from(port).unwrap_or_default()
}

/// Opens the connection and closes it.
fn connect(cx: &OpCx<'_>, args: &Args) -> Result<(), Failure> {
    let network: &dyn Network = match cx.machine.network()? {
        Route::Program => &Local,
        Route::Session(network) => network,
        #[cfg(feature = "world")]
        Route::Answered(script) => return super::scripted::port(script, args, &cx.watch()),
    };
    let limit = args
        .get(net_check::CONNECT_TIMEOUT)
        .as_duration()
        .unwrap_or(CONNECT_TIMEOUT);
    let limit = Duration::from_nanos(limit.unsigned_abs());
    let (host, port) = (host(args), port(args));
    network
        .connect(host, port, limit, &cx.watch())
        .map(drop)
        .map_err(|failure| {
            if matches!(failure.code, Code::TIMEOUT | Code::CANCELED) {
                return failure;
            }
            // The brackets separate an IPv6 address from the port.
            let place = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            Failure {
                message: say!("{} was not reached: {}", public(place), failure.message),
                ..failure
            }
        })
}

impl Operation for Port {
    fn info(&self) -> &'static OpInfo {
        &contract::NET_CHECK
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        if host(args).is_empty() {
            return Err(ArgError::new(net_check::HOST, "host of net.check is empty"));
        }
        check_range(self.info(), args, net_check::PORT, 1..=65535)?;
        if args
            .get(net_check::CONNECT_TIMEOUT)
            .as_duration()
            .is_some_and(|limit| limit < 1)
        {
            return Err(ArgError::new(
                net_check::CONNECT_TIMEOUT,
                "connectTimeout of net.check must be above 0s",
            ));
        }
        Ok(())
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        match connect(cx, args) {
            Ok(()) => Outcome::success(Some(false), Vec::new()),
            Err(failure) => unanswered(failure, Some(false)),
        }
    }
}

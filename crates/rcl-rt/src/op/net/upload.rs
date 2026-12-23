//! `net.upload`: sends a file of the machine to a URL (network.md,
//! section 8).

use super::{Got, Requests, check, unanswered};
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress};
use crate::net::Content;
use crate::op::contract::{self, net_upload};
use crate::op::fs::{check_enum, check_path};
use crate::value::Value;

/// The operation `net.upload`.
#[derive(Debug)]
pub struct Upload;

/// The operation `net.upload`.
pub static NET_UPLOAD: Upload = Upload;

/// The values of `method`. The first one is the default.
const METHODS: [&str; 2] = ["PUT", "POST"];

/// The argument `method`.
pub(super) fn method(args: &Args) -> &str {
    args.get(net_upload::METHOD).as_str().unwrap_or(METHODS[0])
}

fn upload(cx: &OpCx<'_>, args: &Args) -> Result<Got, Failure> {
    #[cfg(feature = "world")]
    if let crate::host::Route::Answered(script) = cx.machine.network()? {
        return super::scripted::upload(script, args);
    }
    let path = args.get(net_upload::PATH).as_str().unwrap_or_default();
    // Nothing was sent yet, so a file that cannot be opened stops the
    // operation before it starts.
    let (size, mut file) = cx.machine.open(path).map_err(|f| Failure {
        progress: Progress::NotStarted,
        ..f
    })?;
    let mut requests = Requests::new(cx, &contract::NET_UPLOAD, args, "to")?;
    let mut url = requests.first.clone();
    url.complete(path.rsplit('/').next().unwrap_or_default());
    let answer = requests.send(method(args), &url, Content::Sized(size, &mut file))?;
    Ok(Got {
        status: answer.status.into(),
        ..Got::default()
    })
}

impl Operation for Upload {
    fn info(&self) -> &'static OpInfo {
        &contract::NET_UPLOAD
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, net_upload::PATH)?;
        check(self.info(), args, "to")?;
        check_enum(self.info(), args, net_upload::METHOD, &METHODS)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        match upload(cx, args) {
            Ok(got) => Outcome {
                failure: got.judge(self.info(), args),
                ..Outcome::success(None, vec![Value::int(got.status)])
            },
            Err(failure) => unanswered(failure, None),
        }
    }
}

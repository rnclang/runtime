//! `http.get`, `http.post`, `http.put`, `http.patch` and `http.delete`
//! (network.md, section 5), and `http.check` (section 6).

use std::io::Read;

use super::{Got, Requests, arg, check, redirects, unanswered};
use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Progress, Source};
use crate::net::Content;
use crate::op::contract;
use crate::op::fs::{as_bytes, check_stream};
use crate::say;
use crate::value::Value;

/// `maxBody` without the argument: 1 MiB.
const MAX_BODY: i64 = 1 << 20;

/// An operation that sends one request and gives its answer. The facts of
/// its contract say which arguments and result fields it has.
#[derive(Debug)]
pub struct Http {
    info: &'static OpInfo,
    method: &'static str,
}

/// The operation `http.get`.
pub static HTTP_GET: Http = Http {
    info: &contract::HTTP_GET,
    method: "GET",
};

/// The operation `http.post`.
pub static HTTP_POST: Http = Http {
    info: &contract::HTTP_POST,
    method: "POST",
};

/// The operation `http.put`.
pub static HTTP_PUT: Http = Http {
    info: &contract::HTTP_PUT,
    method: "PUT",
};

/// The operation `http.patch`.
pub static HTTP_PATCH: Http = Http {
    info: &contract::HTTP_PATCH,
    method: "PATCH",
};

/// The operation `http.delete`.
pub static HTTP_DELETE: Http = Http {
    info: &contract::HTTP_DELETE,
    method: "DELETE",
};

/// The operation `http.check`. It keeps the status of the answer alone.
pub static HTTP_CHECK: Http = Http {
    info: &contract::HTTP_CHECK,
    method: "GET",
};

impl Http {
    /// The argument `maxBody`, or `None` for `http.check`, whose result has
    /// no body.
    pub(super) fn max_body(&self, args: &Args) -> Option<i64> {
        self.info.arg_index("maxBody")?;
        Some(arg(self.info, args, "maxBody").as_int().unwrap_or(MAX_BODY))
    }

    /// Sends the request and reads what the result needs of the answer.
    fn request(&self, cx: &OpCx<'_>, args: &Args) -> Result<Got, Failure> {
        #[cfg(feature = "world")]
        if let crate::host::Route::Answered(script) = cx.machine.network()? {
            return super::scripted::request(script, self, cx, args);
        }
        let mut requests = Requests::new(cx, self.info, args, "url")?;
        let (answer, stayed) = if self.method == "GET" {
            requests.get(redirects(self.info, args))?
        } else {
            // The program holds the client, so it reads a file of the
            // machine too. Only the size of that one is known before
            // (network.md, section 5).
            let body = arg(self.info, args, "body");
            let mut reader: Box<dyn Read + Send>;
            let body = match (body.as_stream(), as_bytes(body)) {
                (Some(stream), _) => {
                    match cx.streams.open(stream).map_err(Failure::before_start)? {
                        Source::File(path) => {
                            let (size, file) = cx
                                .machine
                                .open(&path, &cx.watch())
                                .map_err(Failure::before_start)?;
                            reader = file;
                            Content::Sized(size, &mut *reader)
                        }
                        Source::Reader(from) => {
                            reader = from;
                            Content::Stream(&mut *reader)
                        }
                    }
                }
                (None, Some(bytes)) => Content::Bytes(bytes),
                // A method that can have a body says that it has none
                // (RFC 9110, section 8.6).
                (None, None) if self.info.arg_index("body").is_some() => Content::Bytes(b""),
                (None, None) => Content::None,
            };
            let url = requests.first.clone();
            (requests.send(self.method, &url, body)?, None)
        };
        let mut body = Vec::new();
        if let Some(max) = self.max_body(args) {
            let max = u64::try_from(max).unwrap_or(0);
            answer
                .body
                .take(max.saturating_add(1))
                .read_to_end(&mut body)
                .map_err(|e| {
                    Failure::from_io(e).unwrap_or_else(|e| {
                        Failure::new(
                            Code::TRANSFER_INTERRUPTED,
                            Progress::Unknown,
                            say!("the answer cannot be read: {}", e),
                        )
                    })
                })?;
        }
        Ok(Got {
            status: answer.status.into(),
            headers: answer.headers,
            body,
            stayed,
        })
    }
}

impl Operation for Http {
    fn info(&self) -> &'static OpInfo {
        self.info
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check(self.info, args, "url")?;
        match self.info.arg_index("body") {
            Some(index) => check_stream(self.info, args, index),
            None => Ok(()),
        }
    }

    fn read_only(&self, args: &Args) -> bool {
        arg(self.info, args, "readOnly").as_bool().unwrap_or(false)
    }

    /// A request that only reads can be sent again, as can one that HTTP
    /// defines so.
    fn safe_to_repeat(&self, args: &Args) -> bool {
        self.info.reconciliation || self.read_only(args)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let only_reads = self.method == "GET" || self.read_only(args);
        let changed = only_reads.then_some(false);
        let got = match self.request(cx, args) {
            Ok(got) => got,
            Err(failure) => return unanswered(failure, changed),
        };
        let mut failure = got.judge(self.info, args);
        let mut fields = vec![Value::int(got.status)];
        if let Some(max) = self.max_body(args) {
            fields.push(got.headers());
            if got.body.len() as u64 > max.unsigned_abs() {
                // The result cannot hold the answer, whatever its status is.
                fields.push(Value::MISSING);
                failure = Some(Failure::new(
                    Code::DATA_TOO_LARGE,
                    Progress::Completed,
                    say!("the answer has more than {} bytes, the limit maxBody", max),
                ));
            } else {
                fields.push(Value::string(
                    String::from_utf8_lossy(&got.body).into_owned(),
                ));
            }
        }
        Outcome {
            failure,
            ..Outcome::success(changed, fields)
        }
    }
}

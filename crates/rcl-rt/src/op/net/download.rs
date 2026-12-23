//! `net.download`: makes a file of the machine have the content of a URL
//! (network.md, section 7).
//!
//! The write of the machine does what `file` does: it checks the target,
//! puts the content into a new file next to it, compares the two, and lets
//! the new file take the place of the target. It reads the content from
//! [`Fetch`], which sends the request when the first byte is asked for, so
//! a target that cannot be written costs no request.

use std::io::{self, Read};

use ring::digest::{Context, SHA256};

use super::{Requests, arg, check, redirects, unaccepted};
use crate::clock::Watch;
use crate::diag::Code;
use crate::engine::op::{ArgError, Diff};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, Machine, Progress, Source, WriteRequest};
use crate::message::{Message, public};
use crate::net::{Answer, Body};
use crate::op::contract::{self, net_download};
use crate::op::fs::{check_path, failed};
use crate::say;

/// The operation `net.download`.
#[derive(Debug)]
pub struct Download;

/// The operation `net.download`.
pub static NET_DOWNLOAD: Download = Download;

/// The size of the pieces in which a file is read for its digest.
const PIECE: usize = 64 * 1024;

/// The argument `to`.
fn to(args: &Args) -> &str {
    args.get(net_download::TO).as_str().unwrap_or_default()
}

/// The argument `sha256` in lower case, or an empty text.
pub(super) fn wanted(args: &Args) -> String {
    let digest = args.get(net_download::SHA256).as_str();
    digest.unwrap_or_default().to_ascii_lowercase()
}

/// A digest as hexadecimal digits in lower case.
fn hex(digest: Context) -> String {
    let digest = digest.finish();
    data_encoding::HEXLOWER.encode(digest.as_ref())
}

/// What a write makes of the target: everything but the content.
fn target(args: &Args) -> WriteRequest {
    WriteRequest {
        path: to(args).to_owned(),
        mode: args
            .get(net_download::MODE)
            .as_int()
            .and_then(|m| u32::try_from(m).ok()),
        ..WriteRequest::default()
    }
}

/// The reader of the target, or `None` if nothing has the path. Another
/// kind of entry and a file that may not be read are the failures that they
/// are for `file`.
fn open(machine: &dyn Machine, args: &Args) -> Result<Option<Box<dyn Read + Send>>, Failure> {
    match machine.read(to(args)) {
        Ok(file) => Ok(Some(file)),
        Err(f) if f.code == Code::FILE_NOT_FOUND => Ok(None),
        Err(f) => Err(f),
    }
}

/// The digest of the target, read through the machine, or `None` if nothing
/// has the path.
fn digest(
    machine: &dyn Machine,
    args: &Args,
    watch: &Watch<'_>,
) -> Result<Option<String>, Failure> {
    let Some(mut file) = open(machine, args)? else {
        return Ok(None);
    };
    let mut digest = Context::new(&SHA256);
    let mut piece = vec![0; PIECE];
    loop {
        if let Some(code) = watch.stop() {
            return Err(Failure::new(
                code,
                Progress::Completed,
                say!("{} was not read to its end in time", public(to(args))),
            ));
        }
        match file.read(&mut piece) {
            Ok(0) => return Ok(Some(hex(digest))),
            Ok(n) => digest.update(&piece[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(Failure::from_io(e).unwrap_or_else(|e| {
                    Failure::new(
                        Code::FILE_ERROR,
                        Progress::Completed,
                        say!("cannot read {}: {}", public(to(args)), e),
                    )
                }));
            }
        }
    }
}

/// The content of the URL as a reader. Its errors are made from a
/// [`Failure`].
struct Fetch<'a> {
    requests: Requests<'a>,
    redirects: i64,
    body: Option<Body<'a>>,
    digest: Context,
    /// The digest that the content must have, or an empty text.
    wanted: String,
}

impl Fetch<'_> {
    fn step(&mut self, buf: &mut [u8]) -> Result<usize, Failure> {
        let body = match &mut self.body {
            Some(body) => body,
            None => {
                let (answer, stayed) = self.requests.get(self.redirects)?;
                let Answer { status, body, .. } = answer;
                if !(200..=299).contains(&status) {
                    return Err(unaccepted(status.into(), stayed));
                }
                self.body.insert(body)
            }
        };
        let n = body.read(buf).map_err(|e| {
            Failure::from_io(e).unwrap_or_else(|e| {
                Failure::new(
                    Code::TRANSFER_INTERRUPTED,
                    Progress::Completed,
                    say!("the content cannot be read: {}", e),
                )
            })
        })?;
        self.digest.update(&buf[..n]);
        if n == 0 && !buf.is_empty() && !self.wanted.is_empty() {
            let found = hex(self.digest.clone());
            if found != self.wanted {
                return Err(Failure::new(
                    Code::DIGEST_MISMATCH,
                    Progress::Completed,
                    say!(
                        "the content has the SHA-256 digest {}, not {}",
                        public(&found),
                        public(&self.wanted)
                    ),
                ));
            }
        }
        Ok(n)
    }
}

impl Read for Fetch<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.step(buf).map_err(io::Error::from)
    }
}

/// Performs the download. Gives the end of the write, with the fact of a
/// change.
fn download(cx: &OpCx<'_>, args: &Args) -> Result<Outcome, Failure> {
    #[cfg(feature = "world")]
    if let crate::host::Route::Answered(script) = cx.machine.network()? {
        let changed = super::scripted::download(script, args, false)?;
        return Ok(Outcome::success(changed, Vec::new()));
    }
    let wanted = wanted(args);
    let request = target(args);
    let watch = cx.watch();
    let digest = || digest(cx.machine, args, &watch).map_err(Failure::before_change);
    let written = if !wanted.is_empty() && digest()? == Some(wanted.clone()) {
        cx.machine.write(&request, &watch)?
    } else {
        let info = &contract::NET_DOWNLOAD;
        let fetch = Fetch {
            requests: Requests::new(cx, info, args, "url")?,
            redirects: redirects(info, args),
            body: None,
            digest: Context::new(&SHA256),
            wanted,
        };
        cx.machine
            .write_from(&request, Source::Reader(Box::new(fetch)), &watch)?
    };
    Ok(Outcome {
        warnings: written.warnings.into_iter().map(Message::from).collect(),
        ..Outcome::success(Some(written.changed), Vec::new())
    })
}

/// Compares the target with the arguments, for a dry run (network.md,
/// section 9.3). `None` if only the content of the URL can tell.
fn compare(cx: &OpCx<'_>, args: &Args) -> Result<Option<bool>, Failure> {
    #[cfg(feature = "world")]
    if let crate::host::Route::Answered(script) = cx.machine.network()? {
        return super::scripted::download(script, args, true);
    }
    let watch = cx.watch();
    let request = WriteRequest {
        compare: true,
        ..target(args)
    };
    // A comparison with some content applies the rules for the target.
    cx.machine.write(
        &WriteRequest {
            content: Some(Vec::new()),
            ..request.clone()
        },
        &watch,
    )?;
    let wanted = wanted(args);
    if wanted.is_empty() {
        return Ok(open(cx.machine, args)?.is_none().then_some(true));
    }
    if digest(cx.machine, args, &watch)? != Some(wanted) {
        return Ok(Some(true));
    }
    cx.machine
        .write(&request, &watch)
        .map(|written| Some(written.changed))
}

/// No failure leaves a changed target, so only a lost session leaves the
/// outcome unknown (network.md, section 7).
fn known(failure: Failure) -> Failure {
    match failure.progress {
        Progress::Unknown if failure.code != Code::CONNECTION_LOST => Failure {
            progress: Progress::Completed,
            ..failure
        },
        _ => failure,
    }
}

impl Operation for Download {
    fn info(&self) -> &'static OpInfo {
        &contract::NET_DOWNLOAD
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let info = self.info();
        check(info, args, "url")?;
        check_path(info, args, net_download::TO)?;
        if arg(info, args, "sha256")
            .as_str()
            .is_some_and(|d| d.len() != 64 || !d.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(ArgError::new(
                net_download::SHA256,
                "sha256 of net.download must have 64 hexadecimal digits",
            ));
        }
        Ok(())
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        download(cx, args).unwrap_or_else(|f| failed(known(f)))
    }

    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let outcome = match compare(cx, args) {
            Ok(changed) => Outcome::success(changed, Vec::new()),
            Err(f) => failed(known(f)),
        };
        (outcome, None)
    }
}

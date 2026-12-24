//! The network operations on a scripted machine (conformance/README.md): a
//! call has the name of the operation and the arguments that reach a
//! machine. The script stands for the machine and the server together. The
//! operation judges what it answers.

use super::download::wanted;
use super::request::Http;
use super::{CONNECT_TIMEOUT, Got, arg, redirects, upload};
use crate::clock::Watch;
use crate::diag::Code;
use crate::engine::{Args, OpCx, OpInfo, Operation};
use crate::host::{Answers, Failure, Progress};
use crate::op::contract;
use crate::value::{Type, Value};
use crate::world::stream_argument;

/// The arguments that every network operation has.
fn common(info: &OpInfo, args: &Args, url: &'static str) -> Vec<(&'static str, Value)> {
    let or = |name, default: Value| {
        let value = arg(info, args, name);
        if value.is_missing() {
            default
        } else {
            value.clone()
        }
    };
    let no_headers = Value::map(Vec::new()).unwrap_or(Value::NULL);
    vec![
        (url, or(url, Value::MISSING)),
        ("headers", or("headers", no_headers)),
        ("user", or("user", Value::str(""))),
        ("password", or("password", Value::NULL)),
        ("ca", or("ca", Value::str(""))),
        (
            "connectTimeout",
            or("connectTimeout", Value::duration(CONNECT_TIMEOUT)),
        ),
    ]
}

/// The status of an answer.
fn status(value: &Value) -> Result<i64, Failure> {
    value.as_int().ok_or_else(|| {
        Failure::new(
            Code::OPERATION_FAILED,
            Progress::Unknown,
            "the answer of the script has no statusCode",
        )
    })
}

/// A request, or `http.check`, whose result has the status alone.
pub(super) fn request(
    script: &dyn Answers,
    op: &Http,
    cx: &OpCx<'_>,
    args: &Args,
) -> Result<Got, Failure> {
    let info = op.info();
    let mut sent = common(info, args, "url");
    sent.push(("redirects", Value::int(redirects(info, args))));
    let mut fields = vec![("statusCode", Type::Int)];
    if let Some(max) = op.max_body(args) {
        let body = arg(info, args, "body");
        let body = match body.as_stream() {
            None => body.clone(),
            Some(stream) => {
                let source = cx.streams.open(stream).map_err(Failure::before_start)?;
                stream_argument(source, Progress::Unknown)?
            }
        };
        sent.push(("body", body));
        sent.push(("maxBody", Value::int(max)));
        fields.push(("headers", Type::Map(Box::new(Type::String))));
        fields.push(("body", Type::Any));
    }
    let answer = script.answer(&sent, &fields, &cx.watch())?;
    let missing = Value::MISSING;
    let field = |i: usize| answer.get(i).unwrap_or(&missing);
    let body = field(2);
    Ok(Got {
        status: status(field(0))?,
        headers: field(1)
            .as_map()
            .map(|headers| {
                headers
                    .iter()
                    .map(|(name, value)| {
                        let value = value.as_str().unwrap_or_default();
                        (name.to_owned(), value.to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default(),
        body: body
            .as_bytes()
            .or(body.as_str().map(str::as_bytes))
            .unwrap_or_default()
            .to_vec(),
        // The script gives the last answer and says nothing about it.
        stayed: None,
    })
}

/// `net.check`. The answer has no fields.
pub(super) fn port(script: &dyn Answers, args: &Args, watch: &Watch<'_>) -> Result<(), Failure> {
    let info = &contract::NET_CHECK;
    let limit = arg(info, args, "connectTimeout").as_duration();
    let limit = Value::duration(limit.unwrap_or(CONNECT_TIMEOUT));
    let sent = [
        ("host", arg(info, args, "host").clone()),
        ("port", arg(info, args, "port").clone()),
        ("connectTimeout", limit),
    ];
    script.answer(&sent, &[], watch).map(drop)
}

/// `net.download`. In a dry run the call has `dryRun: true`, and the answer
/// can leave open whether the file changes.
pub(super) fn download(
    script: &dyn Answers,
    args: &Args,
    dry_run: bool,
    watch: &Watch<'_>,
) -> Result<Option<bool>, Failure> {
    let info = &contract::NET_DOWNLOAD;
    let mode = arg(info, args, "mode");
    let mut sent = common(info, args, "url");
    sent.extend([
        ("to", arg(info, args, "to").clone()),
        ("sha256", Value::string(wanted(args))),
        (
            "mode",
            if mode.is_missing() {
                Value::NULL
            } else {
                mode.clone()
            },
        ),
        ("redirects", Value::int(redirects(info, args))),
    ]);
    if dry_run {
        sent.push(("dryRun", Value::bool(true)));
    }
    let changed = Type::Nullable(Box::new(Type::Bool));
    let answer = script.answer(&sent, &[("changed", changed)], watch)?;
    Ok(answer.first().and_then(Value::as_bool))
}

/// `net.upload`. A file that cannot be read stops it before it starts.
pub(super) fn upload(script: &dyn Answers, args: &Args, watch: &Watch<'_>) -> Result<Got, Failure> {
    let info = &contract::NET_UPLOAD;
    let mut sent = common(info, args, "to");
    sent.extend([
        ("path", arg(info, args, "path").clone()),
        ("method", Value::str(upload::method(args))),
    ]);
    let answer = script
        .answer(&sent, &[("statusCode", Type::Int)], watch)
        .map_err(|f| match f.code {
            Code::FILE_NOT_FOUND | Code::PERMISSION_DENIED | Code::WRONG_FILE_KIND => Failure {
                progress: Progress::NotStarted,
                ..f
            },
            _ => f,
        })?;
    Ok(Got {
        status: status(answer.first().unwrap_or(&Value::MISSING))?,
        ..Got::default()
    })
}

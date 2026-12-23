//! The operations that read files: `fs.read`, `fs.bytes`, `fs.stat` and
//! `fs.list` (operations.md, sections 4.1, 4.3, 4.4 and 4.6), `fs.stream`,
//! which only names one (network.md, section 10.1), and what the operations
//! on files share.
//!
//! The machine checks the kind of the entry and fails with the codes of
//! chapter 4. These operations check their arguments, decode what the
//! machine gives and make the output. None of them changes anything, and a
//! dry run performs them.

use std::io::Read;

use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, FileInfo, FileKind, Progress};
use crate::message::public;
use crate::op::contract::{self, FILE_INFO_TYPE, fs_bytes, fs_list};
use crate::say;
use crate::value::{Kind, Value};

/// Checks an argument of the type `stream`: a string, bytes or a stream
/// (network.md, section 10.2). A Missing argument is not checked.
pub(crate) fn check_stream(info: &OpInfo, args: &Args, index: usize) -> Result<(), ArgError> {
    match args.get(index).kind() {
        Kind::Missing | Kind::String | Kind::Bytes | Kind::Stream => Ok(()),
        _ => Err(ArgError::new(
            index,
            say!(
                "{} of {} must be a string, bytes or a stream",
                public(info.args[index]),
                public(info.name)
            ),
        )),
    }
}

/// The bytes of a string, as UTF-8, or of a `bytes` value.
pub(crate) fn as_bytes(value: &Value) -> Option<&[u8]> {
    value.as_bytes().or(value.as_str().map(str::as_bytes))
}

/// Checks a path argument: text that is not empty and has no U+0000
/// (operations.md, section 2). A Missing argument is not checked.
pub(crate) fn check_path(info: &OpInfo, args: &Args, index: usize) -> Result<(), ArgError> {
    let value = args.get(index);
    if value.is_missing()
        || value
            .as_str()
            .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
    {
        return Ok(());
    }
    Err(ArgError::new(
        index,
        say!(
            "{} of {} must be a path that is not empty and has no U+0000",
            public(info.args[index]),
            public(info.name)
        ),
    ))
}

/// Checks a `string` argument against the strings of its `enum`.
pub(crate) fn check_enum(
    info: &OpInfo,
    args: &Args,
    index: usize,
    allowed: &[&str],
) -> Result<(), ArgError> {
    let value = args.get(index);
    if value.is_missing() || value.as_str().is_some_and(|s| allowed.contains(&s)) {
        return Ok(());
    }
    Err(ArgError::new(
        index,
        say!(
            "{} of {} must be one of {}",
            public(info.args[index]),
            public(info.name),
            public(allowed.join(", "))
        ),
    ))
}

/// Checks an `int` argument against its `minimum` and `maximum`.
pub(crate) fn check_range(
    info: &OpInfo,
    args: &Args,
    index: usize,
    range: std::ops::RangeInclusive<i64>,
) -> Result<(), ArgError> {
    let value = args.get(index);
    if value.is_missing() || value.as_int().is_some_and(|n| range.contains(&n)) {
        return Ok(());
    }
    Err(ArgError::new(
        index,
        say!(
            "{} of {} must be from {} to {}",
            public(info.args[index]),
            public(info.name),
            range.start(),
            range.end()
        ),
    ))
}

/// The name of a kind of entry in a `FileInfo`.
pub(crate) fn kind_name(kind: FileKind) -> &'static str {
    match kind {
        FileKind::File => "file",
        FileKind::Directory => "directory",
        FileKind::Link => "link",
        FileKind::Other => "other",
    }
}

/// A `FileInfo` of the contract (operations.md, section 4.3).
pub fn file_info(info: &FileInfo) -> Value {
    Value::record(
        &FILE_INFO_TYPE,
        vec![
            Value::str(&info.name),
            Value::str(&info.path),
            Value::from_static(kind_name(info.kind)),
            Value::int(i64::try_from(info.size).unwrap_or(i64::MAX)),
            Value::datetime(info.modified, 0).unwrap_or(Value::NULL),
            Value::int(info.mode.into()),
        ],
    )
}

/// A failure of a file operation: no change unless the machine made one.
pub(crate) fn failed(failure: Failure) -> Outcome {
    let changed = failure.changed;
    Outcome::failure(failure, Some(changed))
}

/// A read that failed after the machine opened the file.
fn read_error(path: &str, e: &std::io::Error) -> Failure {
    Failure::new(
        Code::FILE_ERROR,
        Progress::Completed,
        say!("cannot read {}: {}", public(path), e),
    )
}

/// Reads a regular file through the machine, at most `limit` bytes and
/// one more.
pub(crate) fn read(cx: &OpCx<'_>, path: &str, limit: Option<u64>) -> Result<Vec<u8>, Failure> {
    let reader = cx.machine.read(path)?;
    let mut content = Vec::new();
    match limit {
        Some(limit) => reader
            .take(limit.saturating_add(1))
            .read_to_end(&mut content),
        None => { reader }.read_to_end(&mut content),
    }
    .map_err(|e| read_error(path, &e))?;
    Ok(content)
}

/// The operation `fs.read`: the content of a file as text.
#[derive(Debug)]
pub struct FsRead;

/// The operation `fs.read`.
pub static FS_READ: FsRead = FsRead;

impl Operation for FsRead {
    fn info(&self) -> &'static OpInfo {
        &contract::FS_READ
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, contract::fs_read::PATH)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args
            .get(contract::fs_read::PATH)
            .as_str()
            .unwrap_or_default();
        let content = match read(cx, path, None) {
            Ok(content) => content,
            Err(f) => return failed(f),
        };
        match String::from_utf8(content) {
            Ok(text) => Outcome::output(Value::string(text)),
            Err(_) => failed(Failure::new(
                Code::NOT_TEXT,
                Progress::Completed,
                say!("{} holds bytes that are not valid UTF-8", public(path)),
            )),
        }
    }
}

/// The operation `fs.bytes`: the content of a file as bytes, up to a
/// limit.
#[derive(Debug)]
pub struct FsBytes;

/// The operation `fs.bytes`.
pub static FS_BYTES: FsBytes = FsBytes;

/// The limit of `fs.bytes` without the argument: 1 MiB.
const DEFAULT_LIMIT: i64 = 1 << 20;

impl Operation for FsBytes {
    fn info(&self) -> &'static OpInfo {
        &contract::FS_BYTES
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, fs_bytes::PATH)?;
        check_range(self.info(), args, fs_bytes::LIMIT, 0..=i64::MAX)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args.get(fs_bytes::PATH).as_str().unwrap_or_default();
        let limit = args.get(fs_bytes::LIMIT).as_int().unwrap_or(DEFAULT_LIMIT);
        let limit = u64::try_from(limit).unwrap_or(0);
        match read(cx, path, Some(limit)) {
            Ok(content) if content.len() as u64 > limit => failed(Failure::new(
                Code::DATA_TOO_LARGE,
                Progress::Completed,
                say!("{} holds more than {} bytes", public(path), limit),
            )),
            Ok(content) => Outcome::output(Value::bytes(content)),
            Err(f) => failed(f),
        }
    }
}

/// The operation `fs.stream`: a reference to a file, for an operation that
/// reads it. It touches no machine, so it does not need its session ready.
#[derive(Debug)]
pub struct FsStream;

/// The operation `fs.stream`.
pub static FS_STREAM: FsStream = FsStream;

impl Operation for FsStream {
    fn info(&self) -> &'static OpInfo {
        &contract::FS_STREAM
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, contract::fs_stream::PATH)
    }

    fn needs_session(&self) -> bool {
        false
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args
            .get(contract::fs_stream::PATH)
            .as_str()
            .unwrap_or_default();
        Outcome::output(cx.streams.stream(path))
    }
}

/// The operation `fs.stat`: what a path names, or null.
#[derive(Debug)]
pub struct FsStat;

/// The operation `fs.stat`.
pub static FS_STAT: FsStat = FsStat;

impl Operation for FsStat {
    fn info(&self) -> &'static OpInfo {
        &contract::FS_STAT
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, contract::fs_stat::PATH)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args
            .get(contract::fs_stat::PATH)
            .as_str()
            .unwrap_or_default();
        match cx.machine.stat(path) {
            Ok(found) => Outcome::output(found.as_ref().map_or(Value::NULL, file_info)),
            Err(f) => failed(f),
        }
    }
}

/// The operation `fs.list`: the entries of a directory.
#[derive(Debug)]
pub struct FsList;

/// The operation `fs.list`.
pub static FS_LIST: FsList = FsList;

/// The values of the argument `kind` of `fs.list` and of the field `kind`
/// of a `FileInfo`.
const KINDS: [&str; 4] = ["file", "directory", "link", "other"];

impl Operation for FsList {
    fn info(&self) -> &'static OpInfo {
        &contract::FS_LIST
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, fs_list::PATH)?;
        check_enum(self.info(), args, fs_list::KIND, &KINDS)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args.get(fs_list::PATH).as_str().unwrap_or_default();
        let kind = args.get(fs_list::KIND).as_str();
        match cx.machine.list(path) {
            Ok(entries) => Outcome::output(Value::list(
                entries
                    .iter()
                    .filter(|e| kind.is_none_or(|k| kind_name(e.kind) == k))
                    .map(file_info)
                    .collect(),
            )),
            Err(f) => failed(f),
        }
    }
}

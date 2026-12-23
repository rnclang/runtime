//! `file`: makes a file have a content, owner, group and mode, or makes it
//! absent (operations.md, section 4.2).
//!
//! The machine does the work: `write` replaces the file in the order of
//! design/runtime.md, section 6, with `validate` and the copy for `backup`
//! among its steps, and `remove` removes a file or a link. This operation
//! checks the arguments, makes the two `fs.stat` calls that decide whether
//! a copy is made, and passes on the warnings of `write`.
//!
//! The content is a `string`, written as UTF-8, or `bytes`. A stream comes
//! with the type `stream` (rnclang/runtime#36).

use crate::diag::Code;
use crate::engine::op::{ArgError, Diff};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{Failure, FileKind, Progress, Removal, WriteRequest};
use crate::op::contract::{self, file};
use crate::op::fs::{check_enum, check_path, check_range, failed, read};
use crate::value::Kind;

/// The operation `file`.
#[derive(Debug)]
pub struct File;

/// The operation `file`.
pub static FILE: File = File;

/// The values of `state` of `file` and `directory`.
pub(crate) const STATES: [&str; 2] = ["present", "absent"];

/// Arguments that do not go together: the try fails when it starts, before
/// any call of the machine, at the operation and with the outcome
/// `notStarted` (operations.md, section 1.3). The failure is one of the
/// binding, so no other try is made (execution.md, section 3.2).
pub(crate) fn invalid(message: impl Into<String>) -> Outcome {
    failed(Failure::new(
        Code::INVALID_ARGUMENT,
        Progress::NotStarted,
        message,
    ))
}

/// Whether the argument at `index` is given.
fn given(args: &Args, index: usize) -> bool {
    !args.get(index).is_missing()
}

/// The text of the argument at `index`, if it is given.
fn text(args: &Args, index: usize) -> Option<&str> {
    args.get(index).as_str()
}

/// Whether `state` is `"absent"`. Without the argument it is `"present"`.
pub(crate) fn absent(args: &Args, index: usize) -> bool {
    text(args, index) == Some("absent")
}

/// The content as bytes: a string as UTF-8, or bytes as they are.
fn content(args: &Args) -> Option<Vec<u8>> {
    let value = args.get(file::CONTENT);
    value
        .as_bytes()
        .or_else(|| value.as_str().map(str::as_bytes))
        .map(<[u8]>::to_vec)
}

/// The combinations of arguments that fail before the operation starts.
fn combinations(args: &Args) -> Result<(), String> {
    if absent(args, file::STATE) {
        let others = (0..contract::FILE.args.len())
            .filter(|&i| i != file::PATH && i != file::STATE && given(args, i))
            .map(|i| contract::FILE.args[i])
            .collect::<Vec<_>>();
        if !others.is_empty() {
            return Err(format!(
                "file with state \"absent\" takes no {}",
                others.join(", ")
            ));
        }
        return Ok(());
    }
    if !given(args, file::CONTENT) {
        for index in [file::VALIDATE, file::BACKUP] {
            if given(args, index) {
                return Err(format!(
                    "file without content takes no {}",
                    contract::FILE.args[index]
                ));
            }
        }
    }
    // `/etc/./app` and `/etc//app` name `/etc/app` as well. A link that
    // leads from one to the other is found by the machine.
    if let (Some(backup), Some(path)) = (text(args, file::BACKUP), text(args, file::PATH))
        && std::path::Path::new(backup)
            .components()
            .eq(std::path::Path::new(path).components())
    {
        return Err("backup of file must not be its path".to_owned());
    }
    Ok(())
}

/// Rules 2 and 3 of `backup`: the copy is made only for a regular file or
/// a link at `path`, and never through what is not a regular file at
/// `backup`. Gives the path of the copy, if one is made.
fn backup<'a>(
    cx: &OpCx<'_>,
    path: &str,
    backup: Option<&'a str>,
) -> Result<Option<&'a str>, Failure> {
    let Some(backup) = backup else {
        return Ok(None);
    };
    match cx.machine.stat(path)? {
        Some(found) if matches!(found.kind, FileKind::File | FileKind::Link) => {}
        _ => return Ok(None),
    }
    match cx.machine.stat(backup)? {
        Some(found) if found.kind != FileKind::File => Err(Failure::new(
            Code::WRONG_FILE_KIND,
            Progress::Completed,
            format!("backup {backup} is not a regular file; a copy is never written through it"),
        )),
        _ => Ok(Some(backup)),
    }
}

impl Operation for File {
    fn info(&self) -> &'static OpInfo {
        &contract::FILE
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let info = self.info();
        check_path(info, args, file::PATH)?;
        check_path(info, args, file::BACKUP)?;
        check_range(info, args, file::MODE, 0..=0o7777)?;
        check_enum(info, args, file::STATE, &STATES)?;
        if !matches!(
            args.get(file::CONTENT).kind(),
            Kind::Missing | Kind::String | Kind::Bytes
        ) {
            return Err(ArgError {
                index: file::CONTENT,
                message: "content of file must be a string or bytes".to_owned(),
            });
        }
        if let Some(cmd) = args.get(file::VALIDATE).as_list() {
            let words: Vec<&str> = cmd.iter().map(|w| w.as_str().unwrap_or_default()).collect();
            if words.first().is_none_or(|w| w.is_empty()) || words.iter().any(|w| w.contains('\0'))
            {
                return Err(ArgError {
                    index: file::VALIDATE,
                    message: "validate of file needs a program, and no word with U+0000".to_owned(),
                });
            }
        }
        Ok(())
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        if let Err(message) = combinations(args) {
            return invalid(message);
        }
        let path = text(args, file::PATH).unwrap_or_default();
        if absent(args, file::STATE) {
            return match cx.machine.remove(path, Removal::File) {
                Ok(changed) => Outcome::success(Some(changed), Vec::new()),
                Err(f) => failed(f),
            };
        }
        let backup = match backup(cx, path, text(args, file::BACKUP)) {
            Ok(backup) => backup,
            Err(f) => return failed(f),
        };
        let request = WriteRequest {
            path: path.to_owned(),
            content: content(args),
            owner: text(args, file::OWNER).map(str::to_owned),
            group: text(args, file::GROUP).map(str::to_owned),
            mode: args
                .get(file::MODE)
                .as_int()
                .and_then(|m| u32::try_from(m).ok()),
            sensitive: !args.public(file::CONTENT),
            validate: args.get(file::VALIDATE).as_list().map(|cmd| {
                cmd.iter()
                    .map(|w| w.as_str().unwrap_or_default().to_owned())
                    .collect()
            }),
            backup: backup.map(str::to_owned),
            compare: false,
        };
        match cx.machine.write(&request, &cx.watch()) {
            Ok(written) => Outcome {
                warnings: written.warnings,
                ..Outcome::success(Some(written.changed), Vec::new())
            },
            Err(f) => failed(f),
        }
    }

    /// Reads and compares with `fs.stat` and `fs.read` (operations.md,
    /// section 4.5). The first row of its table that fits decides.
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let (outcome, diff) = compare(cx, args);
        // Content that is not public has no diff, only the fact of a change
        // (operations.md, section 4.5).
        (outcome, diff.filter(|_| args.public(file::CONTENT)))
    }
}

/// The comparison of a dry run (operations.md, section 4.5), with the diff
/// of any content.
fn compare(cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
    if let Err(message) = combinations(args) {
        return (invalid(message), None);
    }
    let path = text(args, file::PATH).unwrap_or_default();
    let changed = |c: Option<bool>| Outcome::success(c, Vec::new());
    let found = match cx.machine.stat(path) {
        Ok(found) => found,
        Err(f) => return (failed(f), None),
    };
    let wrong_kind = || {
        failed(Failure::new(
            Code::WRONG_FILE_KIND,
            Progress::Completed,
            format!("{path} is neither a regular file nor a symbolic link"),
        ))
    };
    if absent(args, file::STATE) {
        return match found.map(|f| f.kind) {
            None => (changed(Some(false)), None),
            Some(FileKind::File | FileKind::Link) => (changed(Some(true)), None),
            Some(_) => (wrong_kind(), None),
        };
    }
    let new = content(args);
    let created = |new: &[u8]| {
        let after = String::from_utf8(new.to_vec()).ok();
        (
            changed(Some(true)),
            after.map(|after| Diff {
                before: None,
                after,
            }),
        )
    };
    let Some(found) = found else {
        return match &new {
            Some(new) => created(new),
            None => (
                failed(Failure::new(
                    Code::FILE_NOT_FOUND,
                    Progress::Completed,
                    format!("nothing has the path {path}"),
                )),
                None,
            ),
        };
    };
    if !matches!(found.kind, FileKind::File | FileKind::Link) {
        return (wrong_kind(), None);
    }
    if let Some(new) = &new {
        match read(cx, path, None) {
            Ok(old) if old == *new => {}
            Ok(old) => {
                let diff = match (String::from_utf8(old), String::from_utf8(new.clone())) {
                    (Ok(before), Ok(after)) => Some(Diff {
                        before: Some(before),
                        after,
                    }),
                    _ => None,
                };
                return (changed(Some(true)), diff);
            }
            Err(f) if f.code == Code::FILE_NOT_FOUND => return created(new),
            Err(f) if f.code == Code::NOT_TEXT => return (changed(Some(true)), None),
            Err(f) => return (failed(f), None),
        }
    }
    let owner = given(args, file::OWNER) || given(args, file::GROUP);
    let mode = args.get(file::MODE).as_int();
    let result = if found.kind == FileKind::Link && (owner || mode.is_some()) {
        None
    } else if mode.is_some_and(|m| m != i64::from(found.mode)) {
        Some(true)
    } else if owner {
        None
    } else {
        Some(false)
    };
    (changed(result), None)
}

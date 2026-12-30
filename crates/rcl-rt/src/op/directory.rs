//! `directory`: a directory with an owner, a group and a mode, or its
//! absence (operations.md, section 4.7).
//!
//! The calls `directory` and `remove` of the machine do the work and check
//! the kind of the entry. A dry run compares with one `fs.stat`.

use crate::diag::Code;
use crate::engine::op::{ArgError, Diff};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::{DirectoryRequest, Failure, FileKind, Progress, Removal, Written};
use crate::message::{public, subject};
use crate::op::contract::{self, directory};
use crate::op::file::{STATES, absent, invalid, made};
use crate::op::fs::{check_enum, check_path, check_range, failed};
use crate::say;

pub(crate) fn wrong_kind(path: &str, wanted: &str) -> Outcome {
    failed(Failure::new(
        Code::WRONG_FILE_KIND,
        Progress::Completed,
        say!("{} is not {}", subject(path), public(wanted)),
    ))
}

pub(crate) fn changed(changed: Option<bool>) -> (Outcome, Option<Diff>) {
    (Outcome::success(changed, Vec::new()), None)
}

/// The operation `directory`.
#[derive(Debug)]
pub struct Directory;

/// The operation `directory`.
pub static DIRECTORY: Directory = Directory;

/// Validate the same combination before either a preview or a change.
fn request(args: &Args) -> Result<DirectoryRequest, &'static str> {
    let ordinary = args.get(directory::MODE).as_int();
    let full = args.get(directory::FULL_MODE).as_int();
    if ordinary.is_some() && full.is_some() {
        return Err("directory takes either mode or fullMode");
    }
    let text = |index: usize| args.get(index).as_str().map(str::to_owned);
    let request = DirectoryRequest {
        path: text(directory::PATH).unwrap_or_default(),
        owner: text(directory::OWNER),
        group: text(directory::GROUP),
        mode: full.or(ordinary).and_then(|m| u32::try_from(m).ok()),
        full_mode: full.is_some(),
    };
    if absent(args, directory::STATE)
        && (request.owner.is_some() || request.group.is_some() || request.mode.is_some())
    {
        return Err("directory with state \"absent\" takes no owner, group or mode");
    }
    Ok(request)
}

/// Some kernels silently drop set-group-ID when the caller does not belong
/// to the directory's group. Check the result of an explicit fullMode write.
fn verify_mode(cx: &OpCx<'_>, request: &DirectoryRequest) -> Result<(), Failure> {
    let path = &request.path;
    let found = cx.machine.stat(path, &cx.watch())?;
    let Some(found) = found.filter(|entry| entry.kind == FileKind::Directory) else {
        return Err(Failure::new(
            Code::FILE_ERROR,
            Progress::Completed,
            say!(
                "{} is no longer a directory after the change",
                subject(path)
            ),
        ));
    };
    if Some(found.mode & request.mode_bits()) != request.mode {
        return Err(Failure::new(
            Code::PERMISSION_DENIED,
            Progress::Completed,
            say!(
                "{} did not retain the requested permission bits",
                subject(path)
            ),
        ));
    }
    Ok(())
}

impl Operation for Directory {
    fn info(&self) -> &'static OpInfo {
        &contract::DIRECTORY
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let info = self.info();
        check_path(info, args, directory::PATH)?;
        check_range(info, args, directory::MODE, 0..=0o777)?;
        check_range(info, args, directory::FULL_MODE, 0..=0o7777)?;
        check_enum(info, args, directory::STATE, &STATES)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let request = match request(args) {
            Ok(request) => request,
            Err(reason) => return invalid(reason),
        };
        let done = if absent(args, directory::STATE) {
            cx.machine
                .remove(&request.path, Removal::Directory, &cx.watch())
                .map(Written::from)
        } else {
            cx.machine.directory(&request, &cx.watch())
        };
        match done {
            Ok(done) => {
                if request.full_mode
                    && done.changed
                    && let Err(f) = verify_mode(cx, &request)
                {
                    return Outcome {
                        warnings: done.warnings,
                        ..failed(f.after_change(true))
                    };
                }
                made(done)
            }
            Err(f) => failed(f),
        }
    }

    /// Compares with one `fs.stat` (operations.md, section 4.7). The first
    /// row of its table that fits decides.
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let request = match request(args) {
            Ok(request) => request,
            Err(reason) => return (invalid(reason), None),
        };
        let path = request.path.as_str();
        let removing = absent(args, directory::STATE);
        let found = match cx.machine.stat(path, &cx.watch()) {
            Ok(found) => found,
            Err(f) => return (failed(f), None),
        };
        let Some(found) = found else {
            return changed(Some(!removing));
        };
        if found.kind != FileKind::Directory {
            return (wrong_kind(path, "a directory"), None);
        }
        if removing {
            return changed(Some(true));
        }
        if request
            .mode
            .is_some_and(|m| m != found.mode & request.mode_bits())
        {
            return changed(Some(true));
        }
        if request.owner.is_some() || request.group.is_some() {
            return changed(None);
        }
        changed(Some(false))
    }
}

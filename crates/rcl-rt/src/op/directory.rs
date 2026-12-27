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

impl Operation for Directory {
    fn info(&self) -> &'static OpInfo {
        &contract::DIRECTORY
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let info = self.info();
        check_path(info, args, directory::PATH)?;
        check_range(info, args, directory::MODE, 0..=0o777)?;
        check_enum(info, args, directory::STATE, &STATES)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args.get(directory::PATH).as_str().unwrap_or_default();
        let text = |index: usize| args.get(index).as_str().map(str::to_owned);
        let mode = args.get(directory::MODE);
        let done = if absent(args, directory::STATE) {
            if [directory::OWNER, directory::GROUP, directory::MODE]
                .iter()
                .any(|&i| !args.get(i).is_missing())
            {
                return invalid("directory with state \"absent\" takes no owner, group or mode");
            }
            cx.machine
                .remove(path, Removal::Directory, &cx.watch())
                .map(Written::from)
        } else {
            let request = DirectoryRequest {
                path: path.to_owned(),
                owner: text(directory::OWNER),
                group: text(directory::GROUP),
                mode: mode.as_int().and_then(|m| u32::try_from(m).ok()),
            };
            cx.machine.directory(&request, &cx.watch())
        };
        match done {
            Ok(done) => made(done),
            Err(f) => failed(f),
        }
    }

    /// Compares with one `fs.stat` (operations.md, section 4.7). The first
    /// row of its table that fits decides.
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let path = args.get(directory::PATH).as_str().unwrap_or_default();
        let removing = absent(args, directory::STATE);
        if removing
            && [directory::OWNER, directory::GROUP, directory::MODE]
                .iter()
                .any(|&i| !args.get(i).is_missing())
        {
            return (
                invalid("directory with state \"absent\" takes no owner, group or mode"),
                None,
            );
        }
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
        let mode = args.get(directory::MODE).as_int();
        if mode.is_some_and(|m| m != i64::from(found.mode & 0o777)) {
            return changed(Some(true));
        }
        if !args.get(directory::OWNER).is_missing() || !args.get(directory::GROUP).is_missing() {
            return changed(None);
        }
        changed(Some(false))
    }
}

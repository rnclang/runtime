//! `link`: a symbolic link (operations.md, section 4.8).
//!
//! The call `link` of the machine does the work and checks the kind of the
//! entry. A dry run compares with one `fs.stat`.

use crate::engine::op::{ArgError, Diff};
use crate::engine::{Args, OpCx, OpInfo, Operation, Outcome};
use crate::host::FileKind;
use crate::op::contract::{self, link};
use crate::op::directory::{changed, wrong_kind};
use crate::op::fs::{check_path, failed};

/// The operation `link`.
#[derive(Debug)]
pub struct Link;

/// The operation `link`.
pub static LINK: Link = Link;

impl Operation for Link {
    fn info(&self) -> &'static OpInfo {
        &contract::LINK
    }

    fn check(&self, args: &Args) -> Result<(), ArgError> {
        check_path(self.info(), args, link::PATH)?;
        // What the link holds is no path of the machine, but it has the
        // same limits (operations.md, section 4.8).
        check_path(self.info(), args, link::TO)
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let path = args.get(link::PATH).as_str().unwrap_or_default();
        let to = args.get(link::TO).as_str().unwrap_or_default();
        match cx.machine.link(path, to, &cx.watch()) {
            Ok(changed) => Outcome::success(Some(changed), Vec::new()),
            Err(f) => failed(f),
        }
    }

    /// Compares with one `fs.stat`: `fs.stat` does not say where a link
    /// points, so a link that is there gives an unknown change.
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let path = args.get(link::PATH).as_str().unwrap_or_default();
        match cx.machine.stat(path, &cx.watch()) {
            Ok(None) => changed(Some(true)),
            Ok(Some(found)) if found.kind == FileKind::Link => changed(None),
            Ok(Some(_)) => (wrong_kind(path, "a symbolic link"), None),
            Err(f) => (failed(f), None),
        }
    }
}

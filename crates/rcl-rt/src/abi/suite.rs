//! Run a test module independently of the scenario entry point.

use std::io::Write;

use super::{RclPosition, RclTest, tables};
use crate::engine::{Cx, Frame, Stop};

/// # Safety
///
/// The rows have the lifetime, strings and functions of `rcl_run_tests`.
pub(super) unsafe fn run(rows: &[RclPosition], tests: &[RclTest], writer: &mut impl Write) -> i32 {
    // SAFETY: the module supplies constant file names.
    let positions = unsafe { tables::positions(rows) };
    let mut failed = false;
    for test in tests {
        let expr = tables::wrap(test.pos, test.check);
        let result = (expr.thunk)(&mut Cx::new(false), &Frame::root(0));
        if matches!(&result, Ok(value) if value.as_bool() == Some(true)) {
            continue;
        }
        failed = true;
        // SAFETY: the test name is constant UTF-8.
        let name = unsafe { tables::text(test.name, test.name_len) }.expect("a test has a name");
        let at = &positions[test.pos];
        // Report as many failures as possible even if a write fails.
        let _ = writeln!(writer, "{at}: test {name:?} failed");
        match result {
            Err(Stop::Error(error)) => {
                let origin = positions.get(error.pos.0 as usize).unwrap_or(at);
                let code = error.code;
                let message = crate::engine::error_message(error, &positions);
                let _ = writeln!(writer, "{origin}: {code}: {message}");
            }
            Err(Stop::Unknown) => {
                let _ = writeln!(writer, "{at}: the comparison has no known value");
            }
            Ok(_) => {}
        }
    }
    i32::from(failed)
}

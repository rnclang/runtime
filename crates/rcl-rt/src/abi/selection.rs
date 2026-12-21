//! Evaluate only the chosen arm of a match value (language.md 8.9).

#[cfg(test)]
mod tests;

use crate::engine::{Cx, Frame};
use crate::ops;
use crate::value::Value;

use super::{Thunk, position, slice};

/// Choose a value using a subject the caller evaluated once. Alternatives
/// in one arm refer to the same callback. The callback sees the caller's
/// frame. An error or Unknown leaves the output untouched.
///
/// # Safety
///
/// `ctx`, `frame` and `subject` stay live for the call. `name` points to
/// `name_len` UTF-8 bytes. `patterns` and `arms` each contain `count`
/// initialized elements. A zero-length array may be null. Callbacks take
/// this context, a borrowed frame and a fresh output slot. `out` points
/// to an initialized value that does not alias any input.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_match(
    ctx: *mut Cx,
    pos: i32,
    frame: *const Frame<'_>,
    subject: *const Value,
    name: *const u8,
    name_len: i64,
    patterns: *const Value,
    arms: *const Thunk,
    count: i64,
    fallback: Option<Thunk>,
    out: *mut Value,
) -> i32 {
    // SAFETY: the subject and the parallel arrays are live for this call.
    let (subject, patterns, arms) =
        unsafe { (&*subject, slice(patterns, count), slice(arms, count)) };
    let selected = patterns.iter().position(|v| v == subject).map(|i| arms[i]);
    let Some(arm) = selected.or(fallback) else {
        // SAFETY: the caller supplies the name bytes and an exclusive context.
        let name = unsafe { slice(name, name_len) };
        let label = std::str::from_utf8(name)
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or("subject");
        let error = ops::no_matching_case(position(pos), label, subject);
        // SAFETY: no callback is running and ctx is live.
        unsafe { (*ctx).fail(error) };
        return 1;
    };

    let mut value = Value::MISSING;
    // SAFETY: the frame is live and the selected arm gets exclusive use of
    // the context and its own initialized result slot.
    let status = unsafe { arm(ctx, frame, &mut value) };
    if status == 0 {
        // SAFETY: the caller supplied a separate initialized slot.
        unsafe { *out = value };
    }
    status
}

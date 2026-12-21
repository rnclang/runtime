//! Match dispatch through the same function pointers as generated programs.

use std::ptr::null;

use super::*;
use crate::{Code, Pos, diag::EvalError};

unsafe extern "C" fn read_slot(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the tests bind a string to slot 0 of the caller's frame.
    unsafe { *out = (*frame).get(0, 0).clone() };
    0
}

unsafe extern "C" fn reject(ctx: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the caller passes two distinct live slots to the callback.
    unsafe {
        *out = Value::str("partial");
        (*ctx).fail(EvalError::new(Code::INVALID_ARGUMENT, Pos(17), "in arm"));
    }
    1
}

unsafe extern "C" fn unknown(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the temporary slot lives for the call.
    unsafe { *out = Value::str("partial") };
    2
}

fn select(
    subject: Value,
    patterns: &[Value],
    arms: &[Thunk],
    fallback: Option<Thunk>,
) -> (i32, Value, Option<EvalError>) {
    assert_eq!(patterns.len(), arms.len());
    let mut ctx = Cx::new(false);
    let mut frame = Frame::root(1);
    frame.set(0, Value::str("chosen"));
    let mut out = Value::str("old");
    // SAFETY: both arrays have the same length and the caller's frame
    // and values live until after the selected callback returns.
    let status = unsafe {
        rcl_match(
            &mut ctx,
            4,
            &frame,
            &subject,
            b"system".as_ptr(),
            6,
            patterns.as_ptr(),
            arms.as_ptr(),
            patterns.len() as i64,
            fallback,
            &mut out,
        )
    };
    (status, out, ctx.take_error())
}

#[test]
fn match_selects_one_arm_in_the_enclosing_frame() {
    for (subject, other) in [
        (Value::string("rocky".to_owned()), Value::str("debian")),
        (Value::int(i64::MIN), Value::int(42)),
        (Value::FALSE, Value::TRUE),
    ] {
        let patterns = [other.clone(), subject.clone()];
        let (status, value, error) = select(
            subject.clone(),
            &patterns,
            &[reject, read_slot],
            Some(reject),
        );
        assert_eq!((status, value), (0, Value::str("chosen")));
        assert!(error.is_none());
        let (status, value, error) = select(subject.clone(), &[other], &[reject], Some(read_slot));
        assert_eq!((status, value), (0, Value::str("chosen")));
        assert!(error.is_none());
        let (status, value, error) = select(subject, &patterns, &[read_slot, read_slot], None);
        assert_eq!((status, value), (0, Value::str("chosen")));
        assert!(error.is_none());
    }
}

#[test]
fn match_returns_the_selected_status_without_a_partial_result() {
    let (status, value, error) = select(Value::TRUE, &[Value::TRUE], &[reject], Some(read_slot));
    assert_eq!((status, value), (1, Value::str("old")));
    let error = error.unwrap();
    assert_eq!((error.code, error.pos), (Code::INVALID_ARGUMENT, Pos(17)));
    let (status, value, error) = select(Value::TRUE, &[Value::FALSE], &[read_slot], Some(unknown));
    assert_eq!((status, value), (2, Value::str("old")));
    assert!(error.is_none());
}

#[test]
fn match_without_a_fallback_reports_the_subject() {
    for (value, label) in [
        (Value::str("a\nb"), "\"a\\nb\""),
        (Value::int(-1), "-1"),
        (Value::FALSE, "false"),
    ] {
        let (status, old, error) = select(value, &[], &[], None);
        assert_eq!((status, old), (1, Value::str("old")));
        let error = error.unwrap();
        assert_eq!((error.code, error.pos), (Code::NO_MATCHING_CASE, Pos(4)));
        assert_eq!(error.message, format!("no case matches system = {label}"));
    }

    let mut ctx = Cx::new(false);
    let mut out = Value::MISSING;
    // SAFETY: the optional label and both arrays have length zero.
    let status = unsafe {
        rcl_match(
            &mut ctx,
            9,
            &Frame::root(0),
            &Value::NOT_KEPT,
            null(),
            0,
            null(),
            null(),
            0,
            None,
            &mut out,
        )
    };
    assert_eq!(status, 1);
    let error = ctx.take_error().unwrap();
    assert_eq!(error.message, "no case matches subject = <redacted>");
    assert!(out.is_missing());
}

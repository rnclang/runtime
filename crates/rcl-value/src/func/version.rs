//! The functions of the group "Versions" of `functions.yaml` (values.md,
//! section 15.1).
//!
//! A version is one or more decimal numbers separated by dots. The numbers
//! are compared from left to right as whole numbers of any size, so they
//! are compared as text: without leading zeros, a longer number is larger,
//! and numbers of one length compare digit by digit. A version with fewer
//! numbers is continued with zeros.

use std::cmp::Ordering;

use crate::diag::{Code, EvalError, Pos};
use crate::value::Value;

/// Validate every component before comparison. A malformed suffix is an
/// error even when the first two numbers already decide the order.
fn version<'a>(
    pos: Pos,
    v: &'a Value,
    function: &str,
) -> Result<impl Iterator<Item = &'a str>, EvalError> {
    let text = v
        .as_str()
        .unwrap_or_else(|| panic!("{function} needs a string, got {:?}", v.kind()));
    let parts = text.split('.');
    if parts
        .clone()
        .any(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            format!("{text:?} is not a version: numbers separated by dots"),
        ));
    }
    Ok(parts.map(|n| n.trim_start_matches('0')))
}

/// The order of the versions `a` and `b`, or `RCL4005` at `pos` if one of
/// them is not a version.
fn compare(pos: Pos, a: &Value, b: &Value, function: &str) -> Result<Ordering, EvalError> {
    let mut a = version(pos, a, function)?;
    let mut b = version(pos, b, function)?;
    loop {
        let pair = (a.next(), b.next());
        if pair == (None, None) {
            return Ok(Ordering::Equal);
        }
        // A missing component and a component of all zeros both compare
        // as an empty string after trimming the leading zeros.
        let (x, y) = (pair.0.unwrap_or(""), pair.1.unwrap_or(""));
        let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
        if order.is_ne() {
            return Ok(order);
        }
    }
}

/// `version.lt(a, b)`. Text that is not a version is `RCL4005` at `pos`.
pub fn lt(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    compare(pos, a, b, "version.lt").map(|o| Value::bool(o.is_lt()))
}

/// `version.le(a, b)`. Text that is not a version is `RCL4005` at `pos`.
pub fn le(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    compare(pos, a, b, "version.le").map(|o| Value::bool(o.is_le()))
}

/// `version.eq(a, b)`. Text that is not a version is `RCL4005` at `pos`.
pub fn eq(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    compare(pos, a, b, "version.eq").map(|o| Value::bool(o.is_eq()))
}

/// `version.ge(a, b)`. Text that is not a version is `RCL4005` at `pos`.
pub fn ge(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    compare(pos, a, b, "version.ge").map(|o| Value::bool(o.is_ge()))
}

/// `version.gt(a, b)`. Text that is not a version is `RCL4005` at `pos`.
pub fn gt(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    compare(pos, a, b, "version.gt").map(|o| Value::bool(o.is_gt()))
}

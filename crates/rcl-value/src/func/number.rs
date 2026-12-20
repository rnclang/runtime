//! `floor`, `ceil` and `round` of the group "Numeric" of `functions.yaml`
//! (values.md, section 4).

use crate::diag::{Code, EvalError, Pos};
use crate::value::Value;

/// 2^63, the first float above the range of `int`.
const LIMIT: f64 = 9_223_372_036_854_775_808.0;

fn to_int(pos: Pos, x: f64, r: f64, function: &str) -> Result<Value, EvalError> {
    // `r` is a whole number, and every whole float in [-2^63, 2^63) is an
    // int, so the cast is exact.
    if (-LIMIT..LIMIT).contains(&r) {
        return Ok(Value::int(r as i64));
    }
    Err(EvalError::new(
        Code::INTEGER_OVERFLOW,
        pos,
        format!("{function}({x:?}) is outside the range of int"),
    ))
}

fn float(v: &Value, function: &str) -> f64 {
    v.as_float()
        .unwrap_or_else(|| panic!("{function} needs a float, got {:?}", v.kind()))
}

/// `floor(x)`: the largest integer that is not greater than `x`. A result
/// outside the range of `int` is `RCL4001` at `pos`.
pub fn floor(pos: Pos, x: &Value) -> Result<Value, EvalError> {
    let x = float(x, "floor");
    to_int(pos, x, x.floor(), "floor")
}

/// `ceil(x)`: the smallest integer that is not less than `x`. A result
/// outside the range of `int` is `RCL4001` at `pos`.
pub fn ceil(pos: Pos, x: &Value) -> Result<Value, EvalError> {
    let x = float(x, "ceil");
    to_int(pos, x, x.ceil(), "ceil")
}

/// `round(x)`: the nearest integer; a tie goes away from zero. A result
/// outside the range of `int` is `RCL4001` at `pos`.
pub fn round(pos: Pos, x: &Value) -> Result<Value, EvalError> {
    let x = float(x, "round");
    to_int(pos, x, x.round(), "round")
}

//! Operators of the language: equality, order and membership, the logical
//! operators, the arithmetic of language.md, section 8.5, with the results
//! and errors of values.md, sections 3 to 6, string concatenation, the read
//! of a field and of an index, also on a value of the type `any` (values.md,
//! section 11.2), a map from its entries, and the text form of a value in
//! an insertion.
//!
//! The checker knows the type of every operand, so a caller picks the
//! function for that type: `int_add` for two integers, `str_concat` for two
//! strings, `duration_mul` for a duration and an integer in either order. A function that gets a kind that the checker does not allow
//! panics: that is a bug of the checker or of the generated code, not an
//! error of the scenario.
//!
//! `and` and `or` evaluate their right operand only when they need it, so
//! they are branches of the caller, not functions here. `truth` gives the
//! value that such a branch tests.

mod predicate;

pub use predicate::{Shape, TestType, is_type, narrow};

use std::cmp::Ordering;
use std::collections::BTreeSet;

use crate::diag::{Code, EvalError, Pos};
use crate::value::{Kind, Value, format_datetime, format_duration, format_float};

/// Report an unmatched subject at the expression that produced it.
/// Only the three scalar kinds accepted by match can supply a value
/// for the message. Keep a redacted value redacted.
pub fn no_matching_case(pos: Pos, name: &str, subject: &Value) -> EvalError {
    let shown = if let Some(text) = subject.as_str() {
        format!("{text:?}")
    } else if let Some(n) = subject.as_int() {
        n.to_string()
    } else if let Some(b) = subject.as_bool() {
        b.to_string()
    } else {
        "<redacted>".to_owned()
    };
    EvalError::new(
        Code::NO_MATCHING_CASE,
        pos,
        format!("no case matches {name} = {shown}"),
    )
}

fn expect_int(v: &Value, op: &str) -> i64 {
    v.as_int()
        .unwrap_or_else(|| panic!("{op} needs an int, got {:?}", v.kind()))
}

fn expect_str<'a>(v: &'a Value, op: &str) -> &'a str {
    v.as_str()
        .unwrap_or_else(|| panic!("{op} needs a string, got {:?}", v.kind()))
}

/// The truth value of a `bool`, for `and`, `or`, `not`, a guard and
/// `if … else`.
///
/// # Panics
///
/// If the value is not a `bool`.
pub fn truth(v: &Value) -> bool {
    v.as_bool()
        .unwrap_or_else(|| panic!("a condition needs a bool, got {:?}", v.kind()))
}

/// `a == b`: whether two values are equal by the rules of the language.
///
/// Values of different kinds are not equal. Under `any`, the integer `1` and
/// the float `1.0` are therefore different. `null` equals `null`. Lists are
/// equal element by element, records field by field, and a missing field
/// equals a missing field only.
pub fn eq(a: &Value, b: &Value) -> Value {
    Value::bool(a == b)
}

/// `a != b`.
pub fn ne(a: &Value, b: &Value) -> Value {
    Value::bool(a != b)
}

/// `not a`.
pub fn not(a: &Value) -> Value {
    Value::bool(!truth(a))
}

/// `a + b` for two integers. A result outside the range of `int` is
/// `RCL4001` at `pos`, the position of the operator.
pub fn int_add(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_int(a, "+"), expect_int(b, "+"));
    x.checked_add(y).map(Value::int).ok_or_else(|| {
        EvalError::new(
            Code::INTEGER_OVERFLOW,
            pos,
            format!("{x} + {y} is outside the range of int"),
        )
    })
}

/// `a + b` for two strings: the text of `a`, then the text of `b`.
pub fn str_concat(a: &Value, b: &Value) -> Value {
    let (x, y) = (expect_str(a, "+"), expect_str(b, "+"));
    if x.is_empty() {
        return b.clone();
    }
    if y.is_empty() {
        return a.clone();
    }
    let mut s = String::with_capacity(x.len() + y.len());
    s.push_str(x);
    s.push_str(y);
    Value::string(s)
}

fn expect_float(v: &Value, op: &str) -> f64 {
    v.as_float()
        .unwrap_or_else(|| panic!("{op} needs a float, got {:?}", v.kind()))
}

fn expect_duration(v: &Value, op: &str) -> i64 {
    v.as_duration()
        .unwrap_or_else(|| panic!("{op} needs a duration, got {:?}", v.kind()))
}

fn expect_datetime(v: &Value, op: &str) -> (i64, u32) {
    v.as_datetime()
        .unwrap_or_else(|| panic!("{op} needs a datetime, got {:?}", v.kind()))
}

fn overflow(pos: Pos, what: String) -> EvalError {
    EvalError::new(Code::INTEGER_OVERFLOW, pos, what)
}

fn division_by_zero(pos: Pos, what: String) -> EvalError {
    EvalError::new(Code::DIVISION_BY_ZERO, pos, what)
}

/// `a - b` for two integers. A result outside the range of `int` is
/// `RCL4001` at `pos`.
pub fn int_sub(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_int(a, "-"), expect_int(b, "-"));
    x.checked_sub(y)
        .map(Value::int)
        .ok_or_else(|| overflow(pos, format!("{x} - {y} is outside the range of int")))
}

/// `a * b` for two integers. A result outside the range of `int` is
/// `RCL4001` at `pos`.
pub fn int_mul(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_int(a, "*"), expect_int(b, "*"));
    x.checked_mul(y)
        .map(Value::int)
        .ok_or_else(|| overflow(pos, format!("{x} * {y} is outside the range of int")))
}

/// `a / b` for two integers: the quotient, rounded toward zero. A divisor
/// of 0 is `RCL4002`, and the smallest integer divided by -1 is `RCL4001`,
/// both at `pos`.
pub fn int_div(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_int(a, "/"), expect_int(b, "/"));
    if y == 0 {
        return Err(division_by_zero(pos, format!("{x} / 0")));
    }
    x.checked_div(y)
        .map(Value::int)
        .ok_or_else(|| overflow(pos, format!("{x} / {y} is outside the range of int")))
}

/// `a % b` for two integers: `a - (a / b) * b`, with the sign of `a`. A
/// divisor of 0 is `RCL4002` at `pos`. The smallest integer modulo -1 is 0.
pub fn int_rem(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_int(a, "%"), expect_int(b, "%"));
    if y == 0 {
        return Err(division_by_zero(pos, format!("{x} % 0")));
    }
    Ok(Value::int(x.wrapping_rem(y)))
}

/// `-a` for an integer. The smallest integer is `RCL4001` at `pos`.
pub fn int_neg(pos: Pos, a: &Value) -> Result<Value, EvalError> {
    let x = expect_int(a, "-");
    x.checked_neg()
        .map(Value::int)
        .ok_or_else(|| overflow(pos, format!("-({x}) is outside the range of int")))
}

/// A float result: `RCL4003` at `pos` if it is not finite. Negative zero
/// becomes zero.
fn float_result(pos: Pos, x: f64, what: impl FnOnce() -> String) -> Result<Value, EvalError> {
    Value::float(x).ok_or_else(|| {
        EvalError::new(
            Code::NOT_FINITE,
            pos,
            format!("{} is not a finite number", what()),
        )
    })
}

/// `a + b` for two floats, rounded to the nearest float. A result that is
/// not finite is `RCL4003` at `pos`.
pub fn float_add(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_float(a, "+"), expect_float(b, "+"));
    float_result(pos, x + y, || format!("{x:?} + {y:?}"))
}

/// `a - b` for two floats. A result that is not finite is `RCL4003` at
/// `pos`.
pub fn float_sub(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_float(a, "-"), expect_float(b, "-"));
    float_result(pos, x - y, || format!("{x:?} - {y:?}"))
}

/// `a * b` for two floats. A result that is not finite is `RCL4003` at
/// `pos`.
pub fn float_mul(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_float(a, "*"), expect_float(b, "*"));
    float_result(pos, x * y, || format!("{x:?} * {y:?}"))
}

/// `a / b` for two floats. A divisor of zero is `RCL4002`, also for
/// `0.0 / 0.0`, and a result that is not finite is `RCL4003`, both at
/// `pos`.
pub fn float_div(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_float(a, "/"), expect_float(b, "/"));
    if y == 0.0 {
        return Err(division_by_zero(pos, format!("{x:?} / 0.0")));
    }
    float_result(pos, x / y, || format!("{x:?} / {y:?}"))
}

/// `-a` for a float. Zero stays zero.
pub fn float_neg(a: &Value) -> Value {
    Value::float(-expect_float(a, "-")).expect("the negation of a float is finite")
}

/// `a + b` for two durations. A result outside the range is `RCL4001` at
/// `pos`.
pub fn duration_add(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_duration(a, "+"), expect_duration(b, "+"));
    x.checked_add(y)
        .map(Value::duration)
        .ok_or_else(|| overflow(pos, "the sum is outside the range of duration".to_owned()))
}

/// `a - b` for two durations. A result outside the range is `RCL4001` at
/// `pos`.
pub fn duration_sub(pos: Pos, a: &Value, b: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_duration(a, "-"), expect_duration(b, "-"));
    x.checked_sub(y).map(Value::duration).ok_or_else(|| {
        overflow(
            pos,
            "the difference is outside the range of duration".to_owned(),
        )
    })
}

/// `d * n` and `n * d`: a duration times an integer. A result outside the
/// range is `RCL4001` at `pos`.
pub fn duration_mul(pos: Pos, d: &Value, n: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_duration(d, "*"), expect_int(n, "*"));
    x.checked_mul(y).map(Value::duration).ok_or_else(|| {
        overflow(
            pos,
            "the product is outside the range of duration".to_owned(),
        )
    })
}

/// `d / n`: a duration divided by an integer, rounded toward zero. A
/// divisor of 0 is `RCL4002`, and a result outside the range `RCL4001`,
/// both at `pos`.
pub fn duration_div(pos: Pos, d: &Value, n: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_duration(d, "/"), expect_int(n, "/"));
    if y == 0 {
        return Err(division_by_zero(pos, "a duration / 0".to_owned()));
    }
    x.checked_div(y).map(Value::duration).ok_or_else(|| {
        overflow(
            pos,
            "the quotient is outside the range of duration".to_owned(),
        )
    })
}

/// `d / e`: the quotient of two durations as an `int`, rounded toward zero.
/// A divisor of `0s` is `RCL4002` at `pos`. The one quotient outside the
/// range of `int`, the smallest duration divided by `-1ns`, is `RCL4001`.
pub fn duration_ratio(pos: Pos, d: &Value, e: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_duration(d, "/"), expect_duration(e, "/"));
    if y == 0 {
        return Err(division_by_zero(pos, "a duration / 0s".to_owned()));
    }
    x.checked_div(y)
        .map(Value::int)
        .ok_or_else(|| overflow(pos, "the quotient is outside the range of int".to_owned()))
}

/// `-d` for a duration. The smallest duration is `RCL4001` at `pos`.
pub fn duration_neg(pos: Pos, d: &Value) -> Result<Value, EvalError> {
    let x = expect_duration(d, "-");
    x.checked_neg().map(Value::duration).ok_or_else(|| {
        overflow(
            pos,
            "the negation is outside the range of duration".to_owned(),
        )
    })
}

const NANOS: i128 = 1_000_000_000;

/// The nanoseconds of an instant since 1970.
fn instant(t: (i64, u32)) -> i128 {
    i128::from(t.0) * NANOS + i128::from(t.1)
}

/// The datetime of `nanos` nanoseconds since 1970, or `RCL4001` at `pos`.
fn datetime_at(pos: Pos, nanos: i128) -> Result<Value, EvalError> {
    let secs = i64::try_from(nanos.div_euclid(NANOS)).ok();
    let sub = u32::try_from(nanos.rem_euclid(NANOS)).expect("below one second");
    secs.and_then(|secs| Value::datetime(secs, sub))
        .ok_or_else(|| {
            overflow(
                pos,
                "the result is outside the range of datetime".to_owned(),
            )
        })
}

/// `t + d` and `d + t`: a datetime moved by a duration. A result outside
/// the range of `datetime` is `RCL4001` at `pos`.
pub fn datetime_add(pos: Pos, t: &Value, d: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_datetime(t, "+"), expect_duration(d, "+"));
    datetime_at(pos, instant(x) + i128::from(y))
}

/// `t - d`: a datetime moved back by a duration. A result outside the range
/// of `datetime` is `RCL4001` at `pos`.
pub fn datetime_sub(pos: Pos, t: &Value, d: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_datetime(t, "-"), expect_duration(d, "-"));
    datetime_at(pos, instant(x) - i128::from(y))
}

/// `t - u`: the duration from `u` to `t`. A result outside the range of
/// `duration` is `RCL4001` at `pos`.
pub fn datetime_diff(pos: Pos, t: &Value, u: &Value) -> Result<Value, EvalError> {
    let (x, y) = (expect_datetime(t, "-"), expect_datetime(u, "-"));
    i64::try_from(instant(x) - instant(y))
        .map(Value::duration)
        .map_err(|_| {
            overflow(
                pos,
                "the difference is outside the range of duration".to_owned(),
            )
        })
}

/// The order of two values of one ordered type (language.md, section 4.8):
/// numbers by value, strings by code point (values.md, section 2.2),
/// durations by length and datetimes by instant.
///
/// # Panics
///
/// If the values have different kinds, or a kind that has no order.
pub fn compare(a: &Value, b: &Value) -> Ordering {
    assert_eq!(a.kind(), b.kind(), "only values of one type are ordered");
    match a.kind() {
        Kind::Int => a.as_int().cmp(&b.as_int()),
        Kind::Duration => a.as_duration().cmp(&b.as_duration()),
        Kind::String => a.as_str().cmp(&b.as_str()),
        Kind::Datetime => a.as_datetime().cmp(&b.as_datetime()),
        Kind::Float => {
            let (x, y) = (expect_float(a, "<"), expect_float(b, "<"));
            x.partial_cmp(&y).expect("a float is finite")
        }
        kind => panic!("a value of the kind {kind:?} has no order"),
    }
}

/// `a < b` for two values of one ordered type.
pub fn lt(a: &Value, b: &Value) -> Value {
    Value::bool(compare(a, b).is_lt())
}

/// `a <= b` for two values of one ordered type.
pub fn le(a: &Value, b: &Value) -> Value {
    Value::bool(compare(a, b).is_le())
}

/// `a > b` for two values of one ordered type.
pub fn gt(a: &Value, b: &Value) -> Value {
    Value::bool(compare(a, b).is_gt())
}

/// `a >= b` for two values of one ordered type.
pub fn ge(a: &Value, b: &Value) -> Value {
    Value::bool(compare(a, b).is_ge())
}

/// `x in c` for a list: whether an element equals `x`. `x not in c` is its
/// negation.
///
/// # Panics
///
/// If `c` is not a list.
pub fn in_list(x: &Value, c: &Value) -> Value {
    let items = c
        .as_list()
        .unwrap_or_else(|| panic!("in needs a list, got {:?}", c.kind()));
    Value::bool(items.contains(x))
}

/// `x in c` for a map: whether `x` is a key. `x not in c` is its negation.
///
/// # Panics
///
/// If `c` is not a map or `x` is not a string.
pub fn in_map(x: &Value, c: &Value) -> Value {
    let map = c
        .as_map()
        .unwrap_or_else(|| panic!("in needs a map, got {:?}", c.kind()));
    Value::bool(map.get(expect_str(x, "in")).is_some())
}

/// The field at `index` of a record, or Missing if the field is absent.
///
/// # Panics
///
/// If the value is not a record, or the type of the record has no field at
/// `index`.
pub fn field(record: &Value, index: usize) -> Value {
    let r = record
        .as_record()
        .unwrap_or_else(|| panic!("a field read needs a record, got {:?}", record.kind()));
    r.get(index)
        .unwrap_or_else(|| panic!("the type {} has no field {index}", r.ty().name()))
        .clone()
}

/// A string that a template inserts beside other text of a line. A line feed or
/// a carriage return in it is `RCL4014` at `pos`, the dollar sign. The message
/// does not show the value, which can be a secret.
///
/// # Panics
///
/// If `x` is not a string.
pub fn one_line(pos: Pos, x: &Value) -> Result<Value, EvalError> {
    let text = x
        .as_str()
        .unwrap_or_else(|| panic!("a line of a template needs a string, got {:?}", x.kind()));
    if text.contains(['\n', '\r']) {
        return Err(EvalError::new(
            Code::LINE_BREAK_IN_VALUE,
            pos,
            "the value has a line break, and its line in the template has other text",
        ));
    }
    Ok(x.clone())
}

/// `x[i]` for a list: the element at the index. An index below 0, or not
/// below the length, is `RCL4004` at `pos`, the opening bracket. `at(x, i)`
/// gives Missing instead.
///
/// # Panics
///
/// If `x` is not a list or `i` is not an int.
pub fn list_index(pos: Pos, x: &Value, i: &Value) -> Result<Value, EvalError> {
    let items = x
        .as_list()
        .unwrap_or_else(|| panic!("an index needs a list, got {:?}", x.kind()));
    let i = expect_int(i, "an index");
    usize::try_from(i)
        .ok()
        .and_then(|n| items.get(n))
        .cloned()
        .ok_or_else(|| {
            EvalError::new(
                Code::INDEX_OUT_OF_RANGE,
                pos,
                format!("the list has {} elements and no index {i}", items.len()),
            )
        })
}

/// `x[key]` for a map: the value of the key, or Missing if the map has no
/// such key.
///
/// # Panics
///
/// If `x` is not a map or `key` is not a string.
pub fn map_index(x: &Value, key: &Value) -> Value {
    let map = x
        .as_map()
        .unwrap_or_else(|| panic!("an index needs a map, got {:?}", x.kind()));
    map.get(expect_str(key, "a key"))
        .cloned()
        .unwrap_or(Value::MISSING)
}

fn mismatch(pos: Pos, v: &Value, needs: &str) -> EvalError {
    EvalError::new(
        Code::DYNAMIC_TYPE_MISMATCH,
        pos,
        format!("the value is {}, not {needs}", describe(v)),
    )
}

fn describe(v: &Value) -> &'static str {
    match v.kind() {
        Kind::Bool => "a bool",
        Kind::Int => "an int",
        Kind::Float => "a float",
        Kind::Duration => "a duration",
        Kind::Datetime => "a datetime",
        Kind::String => "a string",
        Kind::Bytes => "bytes",
        Kind::List => "a list",
        Kind::Map => "a map",
        _ => "another value",
    }
}

/// `v.name` and `v["name"]` for a value of the type `any` (values.md,
/// section 11.2): the entry of a map, or Missing if the map has no such
/// key or `v` is missing or null. Any other value is `RCL4009` at `pos`,
/// the dot or the opening bracket.
///
/// # Panics
///
/// If `name` is not a string.
pub fn any_field(pos: Pos, v: &Value, name: &Value) -> Result<Value, EvalError> {
    match v.kind() {
        Kind::Map => Ok(map_index(v, name)),
        Kind::Missing | Kind::Null => Ok(Value::MISSING),
        _ => Err(mismatch(pos, v, "a map")),
    }
}

/// `v[i]` for a value of the type `any` (values.md, section 11.2): the
/// element of a list, or Missing if the index is outside the list or `v` is
/// missing or null. Any other value, a map too, is `RCL4009` at `pos`, the
/// opening bracket.
///
/// # Panics
///
/// If `i` is not an int.
pub fn any_index(pos: Pos, v: &Value, i: &Value) -> Result<Value, EvalError> {
    let i = expect_int(i, "an index");
    match v.kind() {
        Kind::List => Ok(usize::try_from(i)
            .ok()
            .and_then(|n| v.as_list().unwrap_or_default().get(n))
            .cloned()
            .unwrap_or(Value::MISSING)),
        Kind::Missing | Kind::Null => Ok(Value::MISSING),
        _ => Err(mismatch(pos, v, "a list")),
    }
}

/// A map from the entries of a map literal: each a key, which is a string,
/// and its value, with `positions` holding the position of each key. A key
/// is an expression, so two keys can be equal only while the program runs.
/// The first key that equals an earlier one is then `RCL4007` at its
/// position, and no map is made.
///
/// # Panics
///
/// If a key is not a string, or `positions` does not have one position for
/// each entry.
pub fn map_new(entries: Vec<(Value, Value)>, positions: &[Pos]) -> Result<Value, EvalError> {
    assert_eq!(
        entries.len(),
        positions.len(),
        "a map needs one position for each key"
    );
    checked_map(entries, positions.iter().copied())
}

/// Publish a collected map after evaluating its entries. Every key
/// comes from the same expression.
///
/// # Errors
///
/// Report the first repeated key at the key expression.
///
/// # Panics
///
/// All keys must be strings.
pub fn collected_map(entries: Vec<(Value, Value)>, pos: Pos) -> Result<Value, EvalError> {
    checked_map(entries, std::iter::repeat(pos))
}

fn checked_map(
    entries: Vec<(Value, Value)>,
    positions: impl Iterator<Item = Pos>,
) -> Result<Value, EvalError> {
    let mut seen = BTreeSet::new();
    for ((key, _), pos) in entries.iter().zip(positions) {
        let key = expect_str(key, "a key of a map");
        if !seen.insert(key) {
            return Err(EvalError::new(
                Code::DUPLICATE_KEY,
                pos,
                format!("the map has the key {key:?} twice"),
            ));
        }
    }
    Ok(Value::map(entries).expect("the keys are distinct"))
}

/// Appends the text form of a value to `out`, as an insertion and
/// `convert[string]` give it: a string as it is, an integer in decimal digits
/// with `-` for a negative number, `true` or `false`, and the text form of a
/// duration. Returns `false`, and appends nothing, for a kind that has no
/// text form.
pub fn write_text(out: &mut String, v: &Value) -> bool {
    match v.kind() {
        Kind::String => out.push_str(v.as_str().unwrap_or_default()),
        Kind::Int => out.push_str(&v.as_int().unwrap_or_default().to_string()),
        Kind::Bool => out.push_str(if truth(v) { "true" } else { "false" }),
        Kind::Float => out.push_str(&format_float(v.as_float().expect("a float"))),
        Kind::Duration => out.push_str(&format_duration(v.as_duration().unwrap_or_default())),
        Kind::Datetime => {
            let (secs, nanos) = v.as_datetime().expect("a datetime");
            out.push_str(&format_datetime(secs, nanos));
        }
        _ => return false,
    }
    true
}

/// The text form of a value, or `None` for a kind that has none.
pub fn text(v: &Value) -> Option<String> {
    let mut out = String::new();
    write_text(&mut out, v).then_some(out)
}

/// A string with insertions: the text forms of `parts`, one after the other.
/// The literal pieces of the string are parts too.
///
/// # Panics
///
/// If a part has no text form. The checker allows only scalars that have one.
pub fn str_build(parts: &[Value]) -> Value {
    if let [only] = parts
        && only.kind() == Kind::String
    {
        return only.clone();
    }
    let mut out = String::new();
    for part in parts {
        if !write_text(&mut out, part) {
            panic!(
                "an insertion needs a scalar with a text form, got {:?}",
                part.kind()
            );
        }
    }
    Value::string(out)
}

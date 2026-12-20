//! Operators of the language, for slice 1: equality, the logical operators,
//! integer addition, string concatenation, the read of a field, a map from
//! its entries, and the text form of a value in an insertion.
//!
//! The checker knows the type of every operand, so a caller picks the
//! function for that type: `int_add` for two integers, `str_concat` for two
//! strings. A function that gets a kind that the checker does not allow
//! panics: that is a bug of the checker or of the generated code, not an
//! error of the scenario.
//!
//! `and` and `or` evaluate their right operand only when they need it, so
//! they are branches of the caller, not functions here. `truth` gives the
//! value that such a branch tests.

use std::collections::BTreeSet;

use crate::diag::{Code, EvalError, Pos};
use crate::value::{Kind, Value, format_duration};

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
    let mut seen = BTreeSet::new();
    for ((key, _), pos) in entries.iter().zip(positions) {
        let key = expect_str(key, "a key of a map");
        if !seen.insert(key) {
            return Err(EvalError::new(
                Code::DUPLICATE_KEY,
                *pos,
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
        Kind::Duration => out.push_str(&format_duration(v.as_duration().unwrap_or_default())),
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

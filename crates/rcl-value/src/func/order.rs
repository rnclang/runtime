//! The functions of the group "Ordering" of `functions.yaml`, and `min` and
//! `max` of the group "Numeric" (values.md, section 8.5).
//!
//! The values of an ordered type are compared by `ops::compare`. The
//! checker knows the type of every argument, so a function that gets
//! another kind panics: that is a bug of the checker or of the generated
//! code, not an error of the scenario.

use std::cmp::Ordering;

use crate::diag::{Code, EvalError, Pos};
use crate::ops::compare;
use crate::value::{Type, Value};

fn list<'a>(v: &'a Value, function: &str) -> &'a [Value] {
    v.as_list()
        .unwrap_or_else(|| panic!("{function} needs a list, got {:?}", v.kind()))
}

/// `sort(items)`: the elements in ascending order. Equal elements are the
/// same value, so their order does not matter.
pub fn sort(items: &Value) -> Value {
    let mut out = list(items, "sort").to_vec();
    out.sort_by(compare);
    Value::list(out)
}

/// `sortBy(items, field)`: the records in ascending order of the named
/// field. The sort is stable: records with equal fields keep their input
/// order.
///
/// `item` is the element type `T` of the call. The field must be a field of
/// `T` that has an ordered type and is neither optional nor nullable; if
/// it is not, the call is `RCL4005` at `pos`. The checker already checks a
/// field whose name is a constant.
///
/// # Panics
///
/// If `item` is not a record type, or a record lacks a field that `T`
/// declares as required.
pub fn sort_by(pos: Pos, items: &Value, field: &Value, item: &Type) -> Result<Value, EvalError> {
    let Type::Record(rt, fields) = item else {
        panic!("sortBy needs a record type, got {item}");
    };
    let name = field
        .as_str()
        .unwrap_or_else(|| panic!("sortBy needs a field name, got {:?}", field.kind()));
    let usable = rt
        .index(name)
        .map(|i| &fields[i])
        .is_some_and(|f| !f.optional && f.ty.is_ordered());
    if !usable {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            format!(
                "{} has no field {name:?} of an ordered type that is always present and never null",
                rt.name()
            ),
        ));
    }
    let key = |v: &Value| -> Value {
        let r = v
            .as_record()
            .unwrap_or_else(|| panic!("sortBy needs records, got {:?}", v.kind()));
        let value = r
            .field(name)
            .filter(|f| !f.is_missing())
            .unwrap_or_else(|| panic!("a record of {} lacks the field {name}", r.ty().name()));
        value.clone()
    };
    let mut keyed: Vec<(Value, Value)> = list(items, "sortBy")
        .iter()
        .map(|v| (key(v), v.clone()))
        .collect();
    keyed.sort_by(|(a, _), (b, _)| compare(a, b));
    Ok(Value::list(keyed.into_iter().map(|(_, v)| v).collect()))
}

fn extreme(values: &[Value], keep: Ordering) -> Option<&Value> {
    values
        .iter()
        .reduce(|best, v| if compare(v, best) == keep { v } else { best })
}

fn of_list(pos: Pos, items: &Value, keep: Ordering, function: &str) -> Result<Value, EvalError> {
    extreme(list(items, function), keep)
        .cloned()
        .ok_or_else(|| {
            EvalError::new(
                Code::INVALID_ARGUMENT,
                pos,
                format!("{function} of an empty list"),
            )
        })
}

/// `min(items)`: the smallest element of a list. An empty list is `RCL4005`
/// at `pos`.
pub fn min_list(pos: Pos, items: &Value) -> Result<Value, EvalError> {
    of_list(pos, items, Ordering::Less, "min")
}

/// `max(items)`: the largest element of a list. An empty list is `RCL4005`
/// at `pos`.
pub fn max_list(pos: Pos, items: &Value) -> Result<Value, EvalError> {
    of_list(pos, items, Ordering::Greater, "max")
}

/// `min(first, others…)`: the smallest of the arguments.
///
/// # Panics
///
/// If there is no argument. The contract requires one.
pub fn min(values: &[Value]) -> Value {
    extreme(values, Ordering::Less)
        .expect("min has an argument")
        .clone()
}

/// `max(first, others…)`: the largest of the arguments.
///
/// # Panics
///
/// If there is no argument. The contract requires one.
pub fn max(values: &[Value]) -> Value {
    extreme(values, Ordering::Greater)
        .expect("max has an argument")
        .clone()
}

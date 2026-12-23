//! Scalar parsing, checked conversions and binding (values.md, section 10).

use std::collections::BTreeMap;

use super::document::{DecodeError, Path, map, record};
use crate::diag::{Code, EvalError, Pos};
use crate::ops;
use crate::value::{
    ContainerId, Kind, Type, Value, parse_datetime, parse_duration, parse_float, parse_int,
};

/// `parse[T](text)`. Invalid text never appears in the diagnostic.
pub fn parse(pos: Pos, text: &str, ty: &Type) -> Result<Value, EvalError> {
    parse_scalar(text, ty).ok_or_else(|| {
        EvalError::new(
            Code::CONVERSION_FAILED,
            pos,
            format!("the text is not a value of type {ty}"),
        )
    })
}

/// Parse a scalar without producing a diagnostic, as for a command-line option.
pub fn parse_scalar(text: &str, ty: &Type) -> Option<Value> {
    match ty {
        Type::String => Some(Value::str(text)),
        Type::Int => parse_int(text).map(Value::int),
        Type::Float => parse_float(text).and_then(Value::float),
        Type::Bool => text.parse().ok().map(Value::bool),
        Type::Datetime => parse_datetime(text).and_then(|(secs, ns)| Value::datetime(secs, ns)),
        Type::Duration => parse_duration(text).map(Value::duration),
        _ => None,
    }
}

// Use a wider integer for the comparison. Converting back to i64 would
// saturate at i64::MAX and accept 2^63 as an exact conversion of 2^63 - 1.
fn exact_float(i: i64) -> Option<Value> {
    let x = i as f64;
    if x as i128 != i128::from(i) {
        return None;
    }
    Value::float(x)
}

fn exact_int(x: f64) -> Option<Value> {
    let n = i64::try_from(x as i128).ok()?;
    (n as f64 == x).then(|| Value::int(n))
}

fn scalar(value: &Value, ty: &Type) -> Option<Value> {
    match (value.kind(), ty) {
        (Kind::Bool, Type::Bool)
        | (Kind::Int, Type::Int)
        | (Kind::Float, Type::Float)
        | (Kind::Duration, Type::Duration)
        | (Kind::Datetime, Type::Datetime)
        | (Kind::Bytes, Type::Bytes)
        | (Kind::String, Type::String) => Some(value.clone()),
        (Kind::Int, Type::Float) => exact_float(value.as_int()?),
        _ => None,
    }
}

/// `convert[T](value)`. Only explicit conversions between types are
/// allowed here. Parsing text and applying field defaults are separate.
pub fn convert(pos: Pos, value: &Value, ty: &Type) -> Result<Value, EvalError> {
    let result = match ty {
        Type::Any => return Ok(dynamic(value)),
        Type::Nullable(_) if value.is_null() => Some(Value::NULL),
        Type::Nullable(inner) => return convert(pos, value, inner),
        Type::List(item) => {
            if let Some(items) = value.as_list() {
                let out = items
                    .iter()
                    .map(|v| convert(pos, v, item))
                    .collect::<Result<_, _>>()?;
                return Ok(Value::list(out));
            } else {
                None
            }
        }
        Type::Map(item) => {
            if let Some(m) = value.as_map() {
                let entries = m
                    .entries()
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), convert(pos, v, item)?)))
                    .collect::<Result<_, EvalError>>()?;
                return Ok(Value::map(entries).expect("a map has unique keys"));
            } else {
                None
            }
        }
        Type::Record(rt, _) => value
            .as_record()
            .filter(|r| r.ty() == *rt)
            .map(|_| value.clone()),
        Type::Int if let Some(x) = value.as_float() => exact_int(x),
        Type::Bytes if let Some(s) = value.as_str() => Some(Value::bytes(s.as_bytes().to_vec())),
        Type::String if let Some(b) = value.as_bytes() => {
            std::str::from_utf8(b).ok().map(Value::str)
        }
        Type::String => ops::text(value).map(Value::string),
        _ => scalar(value, ty),
    };
    result.ok_or_else(|| {
        EvalError::new(
            Code::CONVERSION_FAILED,
            pos,
            format!("cannot convert a value of kind {:?} to {ty}", value.kind()),
        )
    })
}

/// Assignment to `any` drops record names and missing fields at every
/// depth, preserving scalar kinds, including bytes, datetimes and durations.
pub fn dynamic(value: &Value) -> Value {
    Dynamic::default().value(value)
}

/// Memoize replacements within one conversion. The inputs stay alive for
/// the entire walk, so two different objects cannot reuse a key.
#[derive(Default)]
pub(crate) struct Dynamic<'a> {
    replacements: BTreeMap<ContainerId<'a>, Option<Value>>,
}

impl<'a> Dynamic<'a> {
    /// Share a converted container, or the original if it has no records.
    pub(crate) fn value(&mut self, input: &'a Value) -> Value {
        self.replace(input).unwrap_or_else(|| input.clone())
    }

    fn replace(&mut self, value: &'a Value) -> Option<Value> {
        let key = value.container_id()?;
        if let Some(result) = self.replacements.get(&key) {
            return result.clone();
        }
        let result = if let Some(r) = value.as_record() {
            let entries = r
                .present()
                .map(|(k, v)| (Value::from_static(k), self.value(v)))
                .collect();
            Some(Value::map(entries).expect("record fields have unique names"))
        } else if let Some(map) = value.as_map() {
            let entries = map.entries();
            let mut out = None;
            for (i, (_, child)) in entries.iter().enumerate() {
                if let Some(new) = self.replace(child) {
                    out.get_or_insert_with(|| entries.to_vec())[i].1 = new;
                }
            }
            out.map(|rows| Value::map(rows).expect("a map has unique keys"))
        } else {
            let items = value.as_list()?;
            let mut out = None;
            for (i, child) in items.iter().enumerate() {
                if let Some(new) = self.replace(child) {
                    out.get_or_insert_with(|| items.to_vec())[i] = new;
                }
            }
            out.map(Value::list)
        };
        self.replacements.insert(key, result.clone());
        result
    }
}

/// `bind[T](value)`. Walk the decoded data with the destination type so a
/// wrong value points to the exact field or index that does not fit.
pub fn bind(value: &Value, ty: &Type) -> Result<Value, DecodeError> {
    bind_at(value, ty, Path::Root(""))
}

fn bind_at(value: &Value, ty: &Type, at: Path<'_>) -> Result<Value, DecodeError> {
    let bad = || {
        DecodeError::new(
            Code::INVALID_EXTERNAL_DATA,
            at,
            format!("expected {ty}, found {:?}", value.kind()),
        )
    };
    match ty {
        Type::Any => Ok(dynamic(value)),
        Type::Nullable(_) if value.is_null() => Ok(Value::NULL),
        Type::Nullable(inner) => bind_at(value, inner, at),
        Type::List(item) => value
            .as_list()
            .ok_or_else(bad)?
            .iter()
            .enumerate()
            .map(|(i, v)| bind_at(v, item, Path::Index(&at, i)))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::list),
        Type::Map(item) => {
            if let Some(m) = value.as_map() {
                let entries = m.entries().iter();
                map(entries.map(|(k, v)| (k.clone(), v)), item, at, &mut bind_at)
            } else if let Some(r) = value.as_record() {
                let fields = r.present();
                map(
                    fields.map(|(k, v)| (Value::from_static(k), v)),
                    item,
                    at,
                    &mut bind_at,
                )
            } else {
                Err(bad())
            }
        }
        Type::Record(rt, fields) => {
            if let Some(m) = value.as_map() {
                record(m.iter(), rt, fields, at, &mut bind_at)
            } else if let Some(r) = value.as_record() {
                record(r.present(), rt, fields, at, &mut bind_at)
            } else {
                Err(bad())
            }
        }
        _ => scalar(value, ty).ok_or_else(bad),
    }
}

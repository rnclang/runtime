//! Exact runtime type tests and the record view used by a guarded read.
//! A test never parses, converts numbers or supplies a field default.

use crate::value::{Kind, Type, Value};

/// Test every member of a dynamic value against a checked type
/// (language.md, section 8.8). Missing fails even the test for `any`.
pub fn is_type(value: &Value, ty: &Type) -> bool {
    if value.is_missing() {
        return false;
    }
    match ty {
        Type::Any => true,
        Type::Nullable(inner) => value.is_null() || is_type(value, inner),
        Type::Bool => value.kind() == Kind::Bool,
        Type::Int => value.kind() == Kind::Int,
        Type::Float => value.kind() == Kind::Float,
        Type::Duration => value.kind() == Kind::Duration,
        Type::Datetime => value.kind() == Kind::Datetime,
        Type::String => value.kind() == Kind::String,
        Type::Bytes => value.kind() == Kind::Bytes,
        Type::List(item) => value
            .as_list()
            .is_some_and(|list| list.iter().all(|v| is_type(v, item))),
        Type::Map(item) => value
            .as_map()
            .is_some_and(|map| map.iter().all(|(_, v)| is_type(v, item))),
        Type::Record(layout, fields) => {
            if fields.len() != layout.len() {
                return false;
            }
            // A nullable record can already have its checked layout.
            if let Some(record) = value.as_record() {
                return record.ty() == *layout
                    && record.fields().iter().zip(fields).all(|(v, f)| {
                        if v.is_missing() {
                            f.optional
                        } else {
                            is_type(v, &f.ty)
                        }
                    });
            }
            let Some(map) = value.as_map() else {
                return false;
            };
            let mut seen = 0;
            for (key, field) in layout.fields().iter().zip(fields) {
                match map.get(key.as_str()) {
                    Some(v) if is_type(v, &field.ty) => seen += 1,
                    None if field.optional => {}
                    _ => return false,
                }
            }
            // Every input key must belong to the declaration.
            seen == map.len()
        }
    }
}

/// Return a value with the tested layout for use in a guarded branch.
/// The input remains unchanged. A mismatch gives `None`.
pub fn narrow(value: &Value, ty: &Type) -> Option<Value> {
    if !is_type(value, ty) {
        return None;
    }
    view(value, ty)
}

// Scalars and containers without record members already have the correct
// representation. Only rebuild paths from a container to a record.
fn view(value: &Value, ty: &Type) -> Option<Value> {
    if value.is_null() || !has_record(ty) {
        return Some(value.clone());
    }
    match ty {
        Type::Nullable(inner) => view(value, inner),
        Type::List(item) => value
            .as_list()?
            .iter()
            .map(|v| view(v, item))
            .collect::<Option<Vec<_>>>()
            .map(Value::list),
        Type::Map(item) => {
            let entries = value
                .as_map()?
                .entries()
                .iter()
                .map(|(key, v)| Some((key.clone(), view(v, item)?)))
                .collect::<Option<Vec<_>>>()?;
            Value::map(entries).ok()
        }
        Type::Record(layout, fields) => {
            let record = value.as_record();
            let map = value.as_map();
            let mut values = Vec::with_capacity(layout.len());
            for (i, (key, field)) in layout.fields().iter().zip(fields).enumerate() {
                let v = match &record {
                    Some(record) => record.get(i),
                    None => map?.get(key.as_str()),
                };
                values.push(match v {
                    Some(v) if !v.is_missing() => view(v, &field.ty)?,
                    _ => Value::MISSING,
                });
            }
            Some(Value::record(layout, values))
        }
        _ => Some(value.clone()),
    }
}

fn has_record(mut ty: &Type) -> bool {
    while let Type::List(inner) | Type::Map(inner) | Type::Nullable(inner) = ty {
        ty = inner;
    }
    matches!(ty, Type::Record(..))
}

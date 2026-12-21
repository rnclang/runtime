//! Exact runtime type tests and record layouts for guarded reads and assignments.
//! A test never parses, converts numbers or supplies a field default.

use std::collections::BTreeMap;

use crate::func::conversion::Dynamic;
use crate::value::{Kind, Map, Record, RecordType, Type, Value};

// The test and the guarded read must agree about field positions. Only a
// record with a different layout needs an index of its present fields.
enum Members<'a> {
    Map(Map<'a>),
    Same(Record<'a>),
    Other(BTreeMap<&'static str, &'a Value>),
}

impl<'a> Members<'a> {
    fn new(value: &'a Value, layout: &RecordType) -> Option<Self> {
        if let Some(map) = value.as_map() {
            return Some(Self::Map(map));
        }
        let record = value.as_record()?;
        Some(if record.ty() == layout {
            Self::Same(record)
        } else {
            Self::Other(record.present().collect())
        })
    }

    fn len(&self) -> usize {
        match self {
            Self::Map(map) => map.len(),
            Self::Same(record) => record.present().count(),
            Self::Other(fields) => fields.len(),
        }
    }

    fn get(&self, index: usize, name: &str) -> Option<&'a Value> {
        match self {
            Self::Map(map) => map.get(name),
            Self::Same(record) => record.get(index).filter(|v| !v.is_missing()),
            Self::Other(fields) => fields.get(name).copied(),
        }
    }
}

/// A borrowed data type used by a predicate. Look up only the children
/// reached by the input value, even for a graph of shared record layouts.
pub trait TestType: Copy {
    /// Describe the current node. Invalid descriptors give `None`.
    fn shape(self) -> Option<Shape<Self>>;

    /// A record field's type and optional flag at its declared index.
    fn member(self, index: usize) -> Option<(Self, bool)>;
}

/// One level of a type test. The record's members stay in the source.
pub enum Shape<T> {
    /// Every present value, including null.
    Any,
    /// An exact scalar kind or bytes.
    Exact(Kind),
    /// An explicit null or a value of the inner type.
    Nullable(T),
    /// A list with this element type.
    List(T),
    /// A map with this value type.
    Map(T),
    /// A record with these field names.
    Record(&'static RecordType),
}

impl TestType for &Type {
    fn shape(self) -> Option<Shape<Self>> {
        Some(match self {
            Type::Any => Shape::Any,
            Type::Bool => Shape::Exact(Kind::Bool),
            Type::Int => Shape::Exact(Kind::Int),
            Type::Float => Shape::Exact(Kind::Float),
            Type::Duration => Shape::Exact(Kind::Duration),
            Type::Datetime => Shape::Exact(Kind::Datetime),
            Type::String => Shape::Exact(Kind::String),
            Type::Bytes => Shape::Exact(Kind::Bytes),
            Type::Nullable(inner) => Shape::Nullable(inner),
            Type::List(item) => Shape::List(item),
            Type::Map(item) => Shape::Map(item),
            Type::Record(layout, fields) if fields.len() == layout.len() => Shape::Record(layout),
            Type::Record(..) => return None,
        })
    }

    fn member(self, index: usize) -> Option<(Self, bool)> {
        let Type::Record(_, fields) = self else {
            return None;
        };
        fields.get(index).map(|field| (&field.ty, field.optional))
    }
}

/// Test every member of a dynamic value against a checked type
/// (language.md, section 8.8). Missing fails even the test for `any`.
pub fn is_type(value: &Value, ty: impl TestType) -> bool {
    if value.is_missing() {
        return false;
    }
    let Some(shape) = ty.shape() else {
        return false;
    };
    match shape {
        Shape::Any => true,
        Shape::Exact(kind) => value.kind() == kind,
        Shape::Nullable(inner) => value.is_null() || is_type(value, inner),
        Shape::List(item) => value
            .as_list()
            .is_some_and(|list| list.iter().all(|v| is_type(v, item))),
        Shape::Map(item) => value
            .as_map()
            .is_some_and(|map| map.iter().all(|(_, v)| is_type(v, item))),
        Shape::Record(layout) => {
            let Some(members) = Members::new(value, layout) else {
                return false;
            };
            let mut seen = 0;
            for (i, key) in layout.fields().iter().enumerate() {
                let Some((child, optional)) = ty.member(i) else {
                    return false;
                };
                match members.get(i, key.as_str()) {
                    Some(v) if is_type(v, child) => seen += 1,
                    None if optional => {}
                    _ => return false,
                }
            }
            // Every input key must belong to the declaration.
            seen == members.len()
        }
    }
}

/// Return a value with the tested layout. At each `any` position, expose
/// records as maps of present fields, including records in containers.
/// The input remains unchanged. A mismatch gives `None`.
pub fn narrow(value: &Value, ty: impl TestType) -> Option<Value> {
    if !is_type(value, ty) {
        return None;
    }
    view(value, ty, &mut Dynamic::default())
}

// Paths to records can change field order. Paths to `any` can hide
// records at any depth. Containers of exact scalars can share storage.
fn view<'a>(value: &'a Value, ty: impl TestType, dynamic: &mut Dynamic<'a>) -> Option<Value> {
    if value.is_null() || !needs_view(ty) {
        return Some(value.clone());
    }
    match ty.shape()? {
        Shape::Any => Some(dynamic.value(value)),
        Shape::Nullable(inner) => view(value, inner, dynamic),
        Shape::List(item) => value
            .as_list()?
            .iter()
            .map(|v| view(v, item, dynamic))
            .collect::<Option<Vec<_>>>()
            .map(Value::list),
        Shape::Map(item) => {
            let entries = value
                .as_map()?
                .entries()
                .iter()
                .map(|(key, v)| Some((key.clone(), view(v, item, dynamic)?)))
                .collect::<Option<Vec<_>>>()?;
            Value::map(entries).ok()
        }
        Shape::Record(layout) => {
            let members = Members::new(value, layout)?;
            let mut values = Vec::with_capacity(layout.len());
            for (i, key) in layout.fields().iter().enumerate() {
                values.push(match members.get(i, key.as_str()) {
                    Some(v) => view(v, ty.member(i)?.0, dynamic)?,
                    None => Value::MISSING,
                });
            }
            Some(Value::record(layout, values))
        }
        _ => Some(value.clone()),
    }
}

fn needs_view(mut ty: impl TestType) -> bool {
    loop {
        match ty.shape() {
            Some(Shape::List(inner) | Shape::Map(inner) | Shape::Nullable(inner)) => ty = inner,
            Some(Shape::Record(_) | Shape::Any) => return true,
            _ => return false,
        }
    }
}

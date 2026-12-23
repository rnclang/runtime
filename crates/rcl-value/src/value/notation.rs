//! The typed notation of values in data files (values.md, section 16).
//!
//! Conformance cases, plans and events hold values in JSON. The notation
//! keeps the type of every value and is safe for a reader whose numbers are
//! floats.
//!
//! | Value | Notation |
//! |---|---|
//! | `null`, `bool`, `string` | `null`, `true`, `false`, a string |
//! | `int` | A number if its size is at most 2^53 - 1; otherwise `{"$int": "…"}` |
//! | `float` | `{"$float": "…"}` with the text form |
//! | `duration` | `{"$duration": "…"}` with the text form |
//! | `datetime` | `{"$datetime": "…"}` with the text form |
//! | `bytes` | `{"$bytes": "…"}` in base64 |
//! | List | An array |
//! | Map | `{"$map": {…}}` with the entries, in ascending order of the keys |
//! | Record | An object with the fields that are present |
//! | Missing, on its own | `{"$missing": true}` |
//! | Not kept | `{"$redacted": true}` |
//! | Stream | `{"$stream": {"file": "…", "session": "…"}}` (network.md, section 10.5) |
//! | Unknown | `{"$unknown": true}` |
//!
//! A marker is an object with exactly one key, which is one of the keys of
//! markers. Every other object is a record. A record field whose name starts
//! with `$` is written with one more `$` in front. The keys of a map stand in
//! `$map` as they are.
//!
//! A reader accepts the text of `$float`, `$duration` and `$datetime` in the
//! form of `parse[T]` (values.md, section 10.1). A float is never a bare
//! number, and an integer is never `$float`.
//!
//! The notation gives the fields of a record but not their order, so a reader
//! needs the type of what it reads.

use std::fmt;

use super::json::{self, Json};
use super::{
    Kind, Type, Value, base64, format_datetime, format_duration, format_float, parse_datetime,
    parse_duration, parse_float, parse_int,
};
use crate::diag::Code;

/// The largest size of an integer that is written as a bare number.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

const MARKERS: [&str; 10] = [
    "$int",
    "$float",
    "$duration",
    "$datetime",
    "$bytes",
    "$map",
    "$missing",
    "$redacted",
    "$unknown",
    "$stream",
];

/// Writes a value in the notation, without white space.
pub fn write(value: &Value) -> String {
    let mut out = String::new();
    write_to(&mut out, value);
    out
}

/// Appends a value in the notation to `out`.
pub fn write_to(out: &mut String, value: &Value) {
    match value.kind() {
        Kind::Missing => out.push_str("{\"$missing\":true}"),
        Kind::Null => out.push_str("null"),
        Kind::Bool => out.push_str(if value.as_bool() == Some(true) {
            "true"
        } else {
            "false"
        }),
        Kind::Int => {
            let n = value.as_int().unwrap_or_default();
            if n.unsigned_abs() <= MAX_SAFE_INTEGER.unsigned_abs() {
                out.push_str(&n.to_string());
            } else {
                out.push_str("{\"$int\":\"");
                out.push_str(&n.to_string());
                out.push_str("\"}");
            }
        }
        Kind::Float => marker_text(
            out,
            "$float",
            &format_float(value.as_float().unwrap_or_default()),
        ),
        Kind::Duration => marker_text(
            out,
            "$duration",
            &format_duration(value.as_duration().unwrap_or_default()),
        ),
        Kind::Datetime => {
            let (secs, nanos) = value.as_datetime().unwrap_or_default();
            marker_text(out, "$datetime", &format_datetime(secs, nanos));
        }
        Kind::Bytes => marker_text(
            out,
            "$bytes",
            &base64::encode(value.as_bytes().unwrap_or_default()),
        ),
        Kind::String => json::write_str(out, value.as_str().unwrap_or_default()),
        Kind::List => {
            out.push('[');
            for (i, item) in value.as_list().unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_to(out, item);
            }
            out.push(']');
        }
        Kind::Map => {
            out.push_str("{\"$map\":{");
            for (i, (key, item)) in value.as_map().expect("a map").iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json::write_str(out, key);
                out.push(':');
                write_to(out, item);
            }
            out.push_str("}}");
        }
        Kind::Record => {
            out.push('{');
            let record = value.as_record().expect("a record");
            for (i, (name, field)) in record.present().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if name.starts_with('$') {
                    json::write_str(out, &format!("${name}"));
                } else {
                    json::write_str(out, name);
                }
                out.push(':');
                write_to(out, field);
            }
            out.push('}');
        }
        Kind::Unknown => out.push_str("{\"$unknown\":true}"),
        Kind::NotKept => out.push_str("{\"$redacted\":true}"),
        Kind::Stream => {
            let stream = value.as_stream().expect("a stream");
            out.push_str("{\"$stream\":{\"file\":");
            json::write_str(out, stream.file());
            if !stream.session().is_empty() {
                out.push_str(",\"session\":");
                json::write_str(out, stream.session());
            }
            out.push_str("}}");
        }
    }
}

/// Appends a marker whose value is a text, such as `{"$float":"1.5"}`.
fn marker_text(out: &mut String, key: &str, text: &str) {
    out.push_str("{\"");
    out.push_str(key);
    out.push_str("\":");
    json::write_str(out, text);
    out.push('}');
}

/// An error of the reader of the notation.
#[derive(Clone, Debug, PartialEq)]
pub struct NotationError {
    /// `RCL6101` or `RCL6102` for text that is not JSON, `RCL6103` for a
    /// value that does not fit its type.
    pub code: Code,
    /// The place of the value as a JSON Pointer. Empty for the whole document.
    pub pointer: String,
    /// A text for people.
    pub message: String,
}

impl fmt::Display for NotationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.pointer.is_empty() {
            write!(f, "{}: {}", self.code, self.message)
        } else {
            write!(f, "{} at {}: {}", self.code, self.pointer, self.message)
        }
    }
}

impl std::error::Error for NotationError {}

/// Reads a value of the type `ty` from its notation.
pub fn read(text: &str, ty: &Type) -> Result<Value, NotationError> {
    let doc = json::parse(text).map_err(|e| NotationError {
        code: e.code,
        pointer: String::new(),
        message: format!("{} (byte {})", e.message, e.offset),
    })?;
    from_json(&doc, ty)
}

/// Reads a value of the type `ty` from a JSON document in the notation.
pub fn from_json(doc: &Json, ty: &Type) -> Result<Value, NotationError> {
    let mut pointer = String::new();
    value(doc, ty, &mut pointer)
}

fn mismatch(pointer: &str, ty: &Type, found: &str) -> NotationError {
    NotationError {
        code: Code::INVALID_EXTERNAL_DATA,
        pointer: pointer.to_owned(),
        message: format!("expected {ty}, found {found}"),
    }
}

fn describe(doc: &Json) -> &'static str {
    match doc {
        Json::Null => "null",
        Json::Bool(_) => "a bool",
        Json::Number(_) => "a number",
        Json::String(_) => "a string",
        Json::Array(_) => "an array",
        Json::Object(m) => match marker(m) {
            Some(_) => "a marker",
            None => "an object",
        },
    }
}

/// The key and the value of a marker, if the members are one.
fn marker(members: &[(String, Json)]) -> Option<(&str, &Json)> {
    match members {
        [(key, value)] if MARKERS.contains(&key.as_str()) => Some((key.as_str(), value)),
        _ => None,
    }
}

fn value(doc: &Json, ty: &Type, pointer: &mut String) -> Result<Value, NotationError> {
    if let Json::Object(members) = doc
        && let Some((key, inner)) = marker(members)
    {
        return marked(key, inner, ty, pointer);
    }
    match (ty, doc) {
        (Type::Nullable(_) | Type::Any, Json::Null) => Ok(Value::NULL),
        (Type::Nullable(inner), _) => value(doc, inner, pointer),
        (Type::Bool | Type::Any, Json::Bool(b)) => Ok(Value::bool(*b)),
        (Type::Int | Type::Any, Json::Number(text)) => integer(text)
            .map(Value::int)
            .ok_or_else(|| mismatch(pointer, ty, "a number that is not an int")),
        (Type::String | Type::Any, Json::String(s)) => Ok(Value::str(s)),
        (Type::List(item), Json::Array(items)) => list(items, item, pointer),
        (Type::Any, Json::Array(items)) => list(items, &Type::Any, pointer),
        (Type::Record(rt, types), Json::Object(members)) => {
            let mut fields = vec![Value::MISSING; rt.len()];
            for (key, member) in members {
                let name = match key.strip_prefix('$') {
                    Some(rest) if rest.starts_with('$') => rest,
                    Some(_) => {
                        return Err(NotationError {
                            code: Code::INVALID_EXTERNAL_DATA,
                            pointer: pointer.clone(),
                            message: format!("{key:?} is neither a marker nor a field"),
                        });
                    }
                    None => key.as_str(),
                };
                let Some(index) = rt.index(name) else {
                    return Err(NotationError {
                        code: Code::INVALID_EXTERNAL_DATA,
                        pointer: pointer.clone(),
                        message: format!("the type {} has no field {name:?}", rt.name()),
                    });
                };
                let len = pointer.len();
                push_token(pointer, key);
                fields[index] = value(member, &types[index].ty, pointer)?;
                pointer.truncate(len);
            }
            Ok(Value::record(rt, fields))
        }
        _ => Err(mismatch(pointer, ty, describe(doc))),
    }
}

fn list(items: &[Json], item: &Type, pointer: &mut String) -> Result<Value, NotationError> {
    let mut out = Vec::with_capacity(items.len());
    for (i, doc) in items.iter().enumerate() {
        let len = pointer.len();
        pointer.push('/');
        pointer.push_str(&i.to_string());
        out.push(value(doc, item, pointer)?);
        pointer.truncate(len);
    }
    Ok(Value::list(out))
}

fn marked(
    key: &str,
    inner: &Json,
    ty: &Type,
    pointer: &mut String,
) -> Result<Value, NotationError> {
    let invalid = |message: String| NotationError {
        code: Code::INVALID_EXTERNAL_DATA,
        pointer: pointer.clone(),
        message,
    };
    let flag = || match inner {
        Json::Bool(true) => Ok(()),
        _ => Err(invalid(format!(
            "the marker {key} must have the value true"
        ))),
    };
    let text = || match inner {
        Json::String(s) => Ok(s.as_str()),
        _ => Err(invalid(format!("the marker {key} must have a string"))),
    };
    let base = match ty {
        Type::Nullable(inner) => inner.as_ref(),
        other => other,
    };
    let any = matches!(base, Type::Any);
    let not_a = |what: &str| mismatch(pointer, ty, &format!("a {key} that is not {what}"));
    match key {
        "$missing" => flag().map(|()| Value::MISSING),
        "$unknown" => flag().map(|()| Value::UNKNOWN),
        "$redacted" => flag().map(|()| Value::NOT_KEPT),
        "$int" if any || matches!(base, Type::Int) => parse_int(text()?)
            .map(Value::int)
            .ok_or_else(|| not_a("an integer")),
        "$float" if any || matches!(base, Type::Float) => parse_float(text()?)
            .and_then(Value::float)
            .ok_or_else(|| not_a("a float")),
        "$duration" if any || matches!(base, Type::Duration) => parse_duration(text()?)
            .map(Value::duration)
            .ok_or_else(|| not_a("a duration")),
        "$datetime" if any || matches!(base, Type::Datetime) => parse_datetime(text()?)
            .and_then(|(secs, nanos)| Value::datetime(secs, nanos))
            .ok_or_else(|| not_a("a datetime")),
        "$bytes" if any || matches!(base, Type::Bytes) => base64::decode(text()?)
            .map(Value::bytes)
            .ok_or_else(|| not_a("base64")),
        "$map" if any || matches!(base, Type::Map(_)) => {
            let item = match base {
                Type::Map(item) => item.as_ref(),
                _ => &Type::Any,
            };
            let Json::Object(members) = inner else {
                return Err(invalid("the marker $map must have an object".to_owned()));
            };
            let len = pointer.len();
            push_token(pointer, key);
            let mut entries = Vec::with_capacity(members.len());
            for (name, member) in members {
                let at = pointer.len();
                push_token(pointer, name);
                entries.push((Value::str(name), value(member, item, pointer)?));
                pointer.truncate(at);
            }
            pointer.truncate(len);
            // The reader of JSON has rejected a key that occurs twice.
            Ok(Value::map(entries).expect("unique keys"))
        }
        _ => Err(mismatch(pointer, ty, key)),
    }
}

/// The integer of a JSON number without fraction and exponent.
fn integer(text: &str) -> Option<i64> {
    if text.contains(['.', 'e', 'E']) {
        return None;
    }
    text.parse().ok()
}

fn push_token(pointer: &mut String, key: &str) {
    pointer.push('/');
    for c in key.chars() {
        match c {
            '~' => pointer.push_str("~0"),
            '/' => pointer.push_str("~1"),
            c => pointer.push(c),
        }
    }
}

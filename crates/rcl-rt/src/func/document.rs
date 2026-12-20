//! From a document to a value (values.md, section 12.3).
//!
//! A JSON or YAML document is read into a [`Node`] first. The node is then
//! converted to the target type. A YAML plain scalar keeps its text until
//! then, because its meaning depends on the target (section 13.2).

use std::fmt;

use crate::diag::Code;
use crate::value::json::Json;
use crate::value::{Type, Value, parse_duration};

/// A node of a document.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A JSON number, as its text.
    Number(String),
    /// A string: a JSON string, or a YAML scalar that is quoted, a block, or
    /// tagged as a string.
    Str(String),
    /// A YAML plain scalar, resolved by the core schema when it is converted.
    Plain(String),
    /// An array or a sequence.
    Array(Vec<Node>),
    /// An object or a mapping, in the order of the document.
    Object(Vec<(String, Node)>),
}

impl From<Json> for Node {
    fn from(doc: Json) -> Node {
        match doc {
            Json::Null => Node::Null,
            Json::Bool(b) => Node::Bool(b),
            Json::Number(n) => Node::Number(n),
            Json::String(s) => Node::Str(s),
            Json::Array(items) => Node::Array(items.into_iter().map(Node::from).collect()),
            Json::Object(members) => Node::Object(
                members
                    .into_iter()
                    .map(|(k, v)| (k, Node::from(v)))
                    .collect(),
            ),
        }
    }
}

/// An error of reading or converting a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    /// The code: `RCL6101` to `RCL6105`, or `RCL4012`.
    pub code: Code,
    /// The place of the value as a JSON Pointer, or the place in the text
    /// for an error of the syntax.
    pub at: String,
    /// A text for people.
    pub message: String,
}

impl DecodeError {
    /// An error.
    pub fn new(code: Code, at: impl Into<String>, message: impl Into<String>) -> DecodeError {
        DecodeError {
            code,
            at: at.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.at.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.at, self.message)
        }
    }
}

impl std::error::Error for DecodeError {}

/// Appends a reference token to a JSON Pointer (RFC 6901).
pub fn pointer(base: &str, token: &str) -> String {
    let mut out = String::with_capacity(base.len() + token.len() + 1);
    out.push_str(base);
    out.push('/');
    for c in token.chars() {
        match c {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            c => out.push(c),
        }
    }
    out
}

/// What a plain scalar means by the core schema of YAML 1.2.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resolved {
    /// Null.
    Null,
    /// A truth value.
    Bool(bool),
    /// An integer, which may be outside the range of `int`.
    Int,
    /// A number with a fraction or an exponent.
    Float,
    /// A string.
    Str,
}

fn digits(s: &str, radix: u32) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_digit(radix))
}

/// Resolves a plain scalar by the core schema (values.md, section 13.2).
pub fn resolve(text: &str) -> Resolved {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Resolved::Null,
        "true" | "True" | "TRUE" => return Resolved::Bool(true),
        "false" | "False" | "FALSE" => return Resolved::Bool(false),
        _ => {}
    }
    if let Some(oct) = text.strip_prefix("0o") {
        return if digits(oct, 8) {
            Resolved::Int
        } else {
            Resolved::Str
        };
    }
    if let Some(hex) = text.strip_prefix("0x") {
        return if digits(hex, 16) {
            Resolved::Int
        } else {
            Resolved::Str
        };
    }
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    if digits(unsigned, 10) {
        return Resolved::Int;
    }
    // [-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(i) => (&unsigned[..i], Some(&unsigned[i + 1..])),
        None => (unsigned, None),
    };
    let mantissa_ok = match mantissa.split_once('.') {
        Some(("", frac)) => digits(frac, 10),
        Some((int, frac)) => digits(int, 10) && (frac.is_empty() || digits(frac, 10)),
        None => digits(mantissa, 10),
    };
    let exponent_ok = exponent.is_none_or(|e| digits(e.strip_prefix(['-', '+']).unwrap_or(e), 10));
    if mantissa_ok && exponent_ok {
        Resolved::Float
    } else {
        Resolved::Str
    }
}

/// The value of a plain scalar that resolves to an integer.
fn plain_int(text: &str) -> Option<i64> {
    if let Some(oct) = text.strip_prefix("0o") {
        return i64::from_str_radix(oct, 8).ok();
    }
    if let Some(hex) = text.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16).ok();
    }
    text.parse().ok()
}

/// The value of a JSON number for the target `int`: no fraction, no
/// exponent, and in the range.
fn json_int(text: &str) -> Option<i64> {
    if text.contains(['.', 'e', 'E']) {
        return None;
    }
    text.parse().ok()
}

fn found(node: &Node) -> &'static str {
    match node {
        Node::Null => "null",
        Node::Bool(_) => "a bool",
        Node::Number(_) => "a number",
        Node::Str(_) => "a string",
        Node::Plain(text) => match resolve(text) {
            Resolved::Null => "null",
            Resolved::Bool(_) => "a bool",
            Resolved::Int | Resolved::Float => "a number",
            Resolved::Str => "a string",
        },
        Node::Array(_) => "an array",
        Node::Object(_) => "an object",
    }
}

fn mismatch(at: &str, ty: &Type, node: &Node) -> DecodeError {
    DecodeError::new(
        Code::INVALID_EXTERNAL_DATA,
        at,
        format!("expected {ty}, found {}", found(node)),
    )
}

fn is_null(node: &Node) -> bool {
    match node {
        Node::Null => true,
        Node::Plain(text) => resolve(text) == Resolved::Null,
        _ => false,
    }
}

/// Converts a node to a value of the type `ty`. `at` is the JSON Pointer of
/// the node.
pub fn to_value(node: &Node, ty: &Type, at: &str) -> Result<Value, DecodeError> {
    if let Type::Nullable(inner) = ty {
        return if is_null(node) {
            Ok(Value::NULL)
        } else {
            to_value(node, inner, at)
        };
    }
    let bad = || mismatch(at, ty, node);
    match ty {
        Type::Nullable(_) => unreachable!("handled above"),
        Type::Bool => match node {
            Node::Bool(b) => Ok(Value::bool(*b)),
            Node::Plain(text) => match resolve(text) {
                Resolved::Bool(b) => Ok(Value::bool(b)),
                _ => Err(bad()),
            },
            _ => Err(bad()),
        },
        Type::Int => {
            let n = match node {
                Node::Number(text) => json_int(text),
                Node::Plain(text) if resolve(text) == Resolved::Int => {
                    let n = plain_int(text);
                    if n.is_none() {
                        return Err(DecodeError::new(
                            Code::INVALID_EXTERNAL_DATA,
                            at,
                            format!("{text} is outside the range of int"),
                        ));
                    }
                    n
                }
                _ => None,
            };
            n.map(Value::int).ok_or_else(bad)
        }
        Type::String => match node {
            Node::Str(s) => Ok(Value::str(s)),
            Node::Plain(text) if !is_null(node) => Ok(Value::str(text)),
            _ => Err(bad()),
        },
        Type::Duration => {
            let text = match node {
                Node::Str(s) => s,
                Node::Plain(text) if !is_null(node) => text,
                _ => return Err(bad()),
            };
            parse_duration(text).map(Value::duration).ok_or_else(|| {
                DecodeError::new(
                    Code::INVALID_EXTERNAL_DATA,
                    at,
                    format!("{text:?} is not a duration"),
                )
            })
        }
        Type::List(element) => match node {
            Node::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, item)| to_value(item, element, &pointer(at, &i.to_string())))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::list),
            _ => Err(bad()),
        },
        Type::Any => match node {
            Node::Null => Ok(Value::NULL),
            Node::Bool(b) => Ok(Value::bool(*b)),
            Node::Str(s) => Ok(Value::str(s)),
            Node::Number(text) => json_int(text).map(Value::int).ok_or_else(|| {
                DecodeError::new(
                    Code::INVALID_EXTERNAL_DATA,
                    at,
                    "this runtime cannot decode a float yet",
                )
            }),
            Node::Plain(text) => match resolve(text) {
                Resolved::Null => Ok(Value::NULL),
                Resolved::Bool(b) => Ok(Value::bool(b)),
                Resolved::Int => plain_int(text).map(Value::int).ok_or_else(|| {
                    DecodeError::new(
                        Code::INVALID_EXTERNAL_DATA,
                        at,
                        format!("{text} is outside the range of int"),
                    )
                }),
                Resolved::Float => Err(DecodeError::new(
                    Code::INVALID_EXTERNAL_DATA,
                    at,
                    "this runtime cannot decode a float yet",
                )),
                Resolved::Str => Ok(Value::str(text)),
            },
            Node::Array(items) => items
                .iter()
                .enumerate()
                .map(|(i, item)| to_value(item, ty, &pointer(at, &i.to_string())))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::list),
            Node::Object(_) => Err(DecodeError::new(
                Code::INVALID_EXTERNAL_DATA,
                at,
                "this runtime cannot decode a map yet",
            )),
        },
        Type::Float | Type::Datetime | Type::Bytes | Type::Map(_) => Err(DecodeError::new(
            Code::INVALID_EXTERNAL_DATA,
            at,
            format!("this runtime cannot decode a value of the type {ty} yet"),
        )),
        Type::Record(rt, fields) => match node {
            Node::Object(members) => {
                let mut values = vec![Value::MISSING; rt.len()];
                for (key, value) in members {
                    let at = pointer(at, key);
                    let Some(index) = rt.index(key) else {
                        return Err(DecodeError::new(
                            Code::INVALID_EXTERNAL_DATA,
                            at,
                            format!("{} has no field {key:?}", rt.name()),
                        ));
                    };
                    values[index] = to_value(value, &fields[index].ty, &at)?;
                }
                if let Some(i) = values
                    .iter()
                    .zip(fields)
                    .position(|(value, field)| value.is_missing() && !field.optional)
                {
                    return Err(DecodeError::new(
                        Code::INVALID_EXTERNAL_DATA,
                        at,
                        format!("the field {} is required", rt.fields()[i].as_str()),
                    ));
                }
                Ok(Value::record(rt, values))
            }
            _ => Err(bad()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_core_schema() {
        let rows = [
            ("", Resolved::Null),
            ("~", Resolved::Null),
            ("NULL", Resolved::Null),
            ("nULL", Resolved::Str),
            ("True", Resolved::Bool(true)),
            ("yes", Resolved::Str),
            ("off", Resolved::Str),
            ("010", Resolved::Int),
            ("+12", Resolved::Int),
            ("-0", Resolved::Int),
            ("0o17", Resolved::Int),
            ("0o18", Resolved::Str),
            ("0x1F", Resolved::Int),
            ("0X1F", Resolved::Str),
            ("1.20", Resolved::Float),
            (".5", Resolved::Float),
            ("5.", Resolved::Float),
            ("1e3", Resolved::Float),
            ("1e", Resolved::Str),
            (".inf", Resolved::Str),
            (".nan", Resolved::Str),
            ("1_000", Resolved::Str),
            ("-", Resolved::Str),
        ];
        for (text, want) in rows {
            assert_eq!(resolve(text), want, "{text:?}");
        }
    }

    #[test]
    fn pointers_escape_tokens() {
        assert_eq!(pointer("", "a/b~c"), "/a~1b~0c");
        assert_eq!(pointer("/x", "0"), "/x/0");
    }
}

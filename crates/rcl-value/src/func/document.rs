//! From a document to a value (values.md, section 12.3).
//!
//! A JSON or YAML document is read into a [`Node`] first. The node is then
//! converted to the target type. A YAML plain scalar keeps its text until
//! then, because its meaning depends on the target (section 13.2).

use std::fmt;

use super::conversion::parse_scalar;
use crate::diag::Code;
use crate::ops;
use crate::value::json::Json;
use crate::value::{Field, Kind, RecordType, Type, Value, base64};

/// Scalars have the same form in both documents except for string quoting.
pub(super) fn write_scalar(out: &mut String, value: &Value, write_str: fn(&mut String, &str)) {
    match value.kind() {
        Kind::Null => out.push_str("null"),
        Kind::String => write_str(out, value.as_str().expect("a string")),
        Kind::Bytes => write_str(out, &base64::encode(value.as_bytes().expect("bytes"))),
        Kind::Duration | Kind::Datetime => write_str(out, &ops::text(value).expect("a time")),
        Kind::Int | Kind::Float | Kind::Bool => {
            assert!(ops::write_text(out, value));
        }
        other => panic!("a value of kind {other:?} has no document form"),
    }
}

/// Visit entries in the order required by both writers. Only a list
/// element has no key.
pub(super) fn entries(value: &Value, mut visit: impl FnMut(Option<&str>, &Value)) {
    if let Some(list) = value.as_list() {
        for v in list {
            visit(None, v);
        }
    } else if let Some(map) = value.as_map() {
        for (k, v) in map.iter() {
            visit(Some(k), v);
        }
    } else if let Some(record) = value.as_record() {
        for (k, v) in record.present() {
            visit(Some(k), v);
        }
    } else {
        unreachable!("only a collection has entries");
    }
}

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

/// A place in the text of a document.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Place {
    /// The line, from 1.
    pub line: u32,
    /// The column in code points, from 1.
    pub column: u32,
}

impl Place {
    /// The start of the text.
    pub const START: Place = Place { line: 1, column: 1 };
}

/// A document with the place of every value and of every key of an object.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    /// The document.
    pub(super) node: Node,
    /// The places in the order of the document: of a node, then of what is
    /// in it, a key before its value.
    pub(super) places: Vec<Place>,
}

impl Placed {
    /// The outermost node.
    pub fn root(&self) -> Located<'_> {
        Located {
            node: &self.node,
            places: &self.places,
        }
    }
}

/// A node of a [`Placed`] document.
#[derive(Clone, Copy, Debug)]
pub struct Located<'a> {
    /// The node.
    pub node: &'a Node,
    /// The places from that of the node on.
    places: &'a [Place],
}

impl<'a> Located<'a> {
    /// The place where the node starts.
    pub fn place(self) -> Place {
        self.places[0]
    }

    /// The elements of an array. Empty for another node.
    pub fn items(self) -> impl Iterator<Item = Located<'a>> {
        let items = match self.node {
            Node::Array(items) => items.as_slice(),
            _ => &[],
        };
        let mut rest = &self.places[1..];
        items.iter().map(move |node| {
            let places = rest;
            rest = &rest[places_of(node)..];
            Located { node, places }
        })
    }

    /// The members of an object: the key, its place, and the value. Empty
    /// for another node.
    pub fn members(self) -> impl Iterator<Item = (&'a str, Place, Located<'a>)> {
        let members = match self.node {
            Node::Object(members) => members.as_slice(),
            _ => &[],
        };
        let mut rest = &self.places[1..];
        members.iter().map(move |(key, node)| {
            let (at, places) = (rest[0], &rest[1..]);
            rest = &places[places_of(node)..];
            (key.as_str(), at, Located { node, places })
        })
    }
}

/// The number of places of a node: its own, and those of what is in it.
fn places_of(node: &Node) -> usize {
    match node {
        Node::Array(items) => items.iter().fold(1, |n, item| n + places_of(item)),
        Node::Object(members) => members.iter().fold(1, |n, (_, v)| n + 1 + places_of(v)),
        _ => 1,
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
    /// The place in the text, for an error of the syntax.
    pub place: Option<Place>,
    /// A text for people.
    pub message: String,
}

impl DecodeError {
    /// An error.
    pub fn new(code: Code, at: impl Into<String>, message: impl Into<String>) -> DecodeError {
        DecodeError {
            code,
            at: at.into(),
            place: None,
            message: message.into(),
        }
    }

    /// An error of the syntax at `place`.
    pub fn placed(code: Code, place: Place, message: impl Into<String>) -> DecodeError {
        let at = format!("line {}, column {}", place.line, place.column);
        DecodeError {
            place: Some(place),
            ..DecodeError::new(code, at, message)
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

/// Whether the whole string is a JSON Pointer (RFC 6901). A valid
/// reference token need not select a key or be a valid array index.
pub fn valid_pointer(at: &str) -> bool {
    at.is_empty()
        || at.starts_with('/')
            && at
                .split('~')
                .skip(1)
                .all(|suffix| suffix.starts_with(['0', '1']))
}

fn token(raw: &str) -> Option<String> {
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        text.push(match c {
            '~' => match chars.next()? {
                '0' => '~',
                '1' => '/',
                _ => return None,
            },
            c => c,
        });
    }
    Some(text)
}

fn select<'a>(mut node: &'a Node, at: &str) -> Option<&'a Node> {
    if at.is_empty() {
        return Some(node);
    }
    for raw in at.strip_prefix('/')?.split('/') {
        let key = token(raw)?;
        node = match node {
            Node::Object(members) => &members.iter().find(|(k, _)| k == &key)?.1,
            Node::Array(items) => {
                if (key.len() > 1 && key.starts_with('0')) || !digits(&key, 10) {
                    return None;
                }
                items.get(key.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(node)
}

/// Selection happens after parsing the whole document, including the
/// duplicate key checks, and before applying the target type.
pub(super) fn decode_at(root: &Node, ty: &Type, at: &str) -> Result<Value, DecodeError> {
    // A missing key must not hide a malformed escape in a later token.
    if !valid_pointer(at) {
        return Err(DecodeError::new(
            Code::INVALID_ARGUMENT,
            at,
            "invalid JSON Pointer",
        ));
    }
    let node = select(root, at).ok_or_else(|| {
        DecodeError::new(Code::PATH_NOT_FOUND, at, "the pointer selects no value")
    })?;
    to_value(node, ty, at)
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

/// Build records in declaration order. The source iterator keeps document
/// order so that the first bad value wins, even for an unsorted mapping.
pub(super) fn record<'k, 'v, T: 'v>(
    members: impl Iterator<Item = (&'k str, &'v T)>,
    rt: &'static RecordType,
    fields: &[Field],
    at: &str,
    decode: fn(&T, &Type, &str) -> Result<Value, DecodeError>,
) -> Result<Value, DecodeError> {
    let mut values = vec![Value::MISSING; rt.len()];
    for (key, value) in members {
        let path = pointer(at, key);
        let Some(index) = rt.index(key) else {
            return Err(DecodeError::new(
                Code::INVALID_EXTERNAL_DATA,
                path,
                format!("expected {}, found an undeclared field {key:?}", rt.name()),
            ));
        };
        let field = &fields[index];
        let value = decode(value, &field.ty, &path)?;
        if !field.admits(&value) {
            // The message does not quote the number, which can be a secret.
            return Err(DecodeError::new(
                Code::INVALID_EXTERNAL_DATA,
                path,
                format!(
                    "expected {}, found a value outside the limits",
                    field.expected()
                ),
            ));
        }
        values[index] = value;
    }
    for (i, (v, field)) in values.iter_mut().zip(fields).enumerate() {
        if v.is_missing() {
            if let Some(default) = &field.default {
                *v = default.clone();
            } else if !field.optional {
                let key = rt.fields()[i].as_str();
                return Err(DecodeError::new(
                    Code::INVALID_EXTERNAL_DATA,
                    pointer(at, key),
                    format!("expected {}, the field {key} is missing", field.ty),
                ));
            }
        }
    }
    Ok(Value::record(rt, values))
}

/// Check map items before sorting them by key.
pub(super) fn map<'k, 'v, T: 'v>(
    members: impl Iterator<Item = (&'k str, &'v T)>,
    item: &Type,
    at: &str,
    decode: fn(&T, &Type, &str) -> Result<Value, DecodeError>,
) -> Result<Value, DecodeError> {
    let entries = members
        .map(|(key, value)| {
            let v = decode(value, item, &pointer(at, key))?;
            Ok((Value::str(key), v))
        })
        .collect::<Result<_, DecodeError>>()?;
    Value::map(entries).map_err(|key| {
        DecodeError::new(
            Code::DUPLICATE_DOCUMENT_KEY,
            pointer(at, key.as_str().expect("a string key")),
            "duplicate key",
        )
    })
}

// YAML permits octal and hexadecimal integers, including integers too
// large for i64. Keep the leading 53 bits, the rounding bit and whether
// any later bit is set. This rounds once, even across a midpoint.
fn radix_float(digits: &str, width: u32) -> Option<f64> {
    let mut top = 0u64;
    let mut shift = 0;
    let mut sticky = false;
    for digit in digits.chars() {
        let bits = digit.to_digit(1 << width)?;
        for n in (0..width).rev() {
            let bit = (bits >> n) & 1;
            if top < (1 << 53) {
                top = (top << 1) | u64::from(bit);
            } else {
                sticky |= bit != 0;
                shift += 1;
                if shift > 970 {
                    return None;
                }
            }
        }
    }
    if top < (1 << 53) {
        return Some(top as f64);
    }
    let round_up = top & 1 != 0 && (sticky || top & 2 != 0);
    Some(((top >> 1) + u64::from(round_up)) as f64 * 2f64.powi(shift + 1))
}

fn plain_float(text: &str) -> Option<f64> {
    if let Some(oct) = text.strip_prefix("0o") {
        radix_float(oct, 3)
    } else if let Some(hex) = text.strip_prefix("0x") {
        radix_float(hex, 4)
    } else {
        text.parse().ok()
    }
}

fn is_non_finite(text: &str) -> bool {
    matches!(
        text.strip_prefix(['+', '-']).unwrap_or(text),
        ".inf" | ".Inf" | ".INF"
    ) || matches!(text, ".nan" | ".NaN" | ".NAN")
}

fn number(text: &str, ty: &Type, plain: bool) -> Option<Value> {
    let integer = if plain {
        match resolve(text) {
            Resolved::Int => true,
            Resolved::Float => false,
            _ => return None,
        }
    } else {
        !text.contains(['.', 'e', 'E'])
    };
    match ty {
        Type::Int | Type::Any if integer => plain_int(text).map(Value::int),
        Type::Float | Type::Any => plain_float(text).and_then(Value::float),
        _ => None,
    }
}

/// Converts a selected node to the requested type. The path always starts
/// at the root of the original document.
pub fn to_value(node: &Node, ty: &Type, at: &str) -> Result<Value, DecodeError> {
    if let Type::Nullable(inner) = ty {
        return if is_null(node) {
            Ok(Value::NULL)
        } else {
            to_value(node, inner, at)
        };
    }
    let bad = || mismatch(at, ty, node);
    match (node, ty) {
        (Node::Plain(s), _) if is_non_finite(s) => Err(DecodeError::new(
            Code::INVALID_EXTERNAL_DATA,
            at,
            format!("expected {ty}, found a non-finite number"),
        )),
        (Node::Null, Type::Any) => Ok(Value::NULL),
        (Node::Bool(b), Type::Bool | Type::Any) => Ok(Value::bool(*b)),
        (Node::Number(n), _) => number(n, ty, false).ok_or_else(bad),
        (Node::Str(s), Type::String | Type::Any) => Ok(Value::str(s)),
        (Node::Plain(s), Type::Any | Type::Bool | Type::Int | Type::Float) => match resolve(s) {
            Resolved::Null if matches!(ty, Type::Any) => Ok(Value::NULL),
            Resolved::Bool(b) if matches!(ty, Type::Bool | Type::Any) => Ok(Value::bool(b)),
            Resolved::Str if matches!(ty, Type::Any) => Ok(Value::str(s)),
            Resolved::Int | Resolved::Float => number(s, ty, true).ok_or_else(bad),
            _ => Err(bad()),
        },
        (
            Node::Plain(s) | Node::Str(s),
            Type::String | Type::Duration | Type::Datetime | Type::Bytes,
        ) if !is_null(node) => {
            if matches!(ty, Type::Bytes) {
                base64::decode(s).map(Value::bytes).ok_or_else(bad)
            } else {
                parse_scalar(s, ty).ok_or_else(bad)
            }
        }
        (Node::Array(items), Type::List(_) | Type::Any) => {
            let item = if let Type::List(item) = ty {
                item.as_ref()
            } else {
                ty
            };
            items
                .iter()
                .enumerate()
                .map(|(i, v)| to_value(v, item, &pointer(at, &i.to_string())))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::list)
        }
        (Node::Object(members), Type::Map(_) | Type::Any) => {
            let item = if let Type::Map(item) = ty {
                item.as_ref()
            } else {
                ty
            };
            map(
                members.iter().map(|(k, v)| (k.as_str(), v)),
                item,
                at,
                to_value,
            )
        }
        (Node::Object(members), Type::Record(rt, fields)) => record(
            members.iter().map(|(k, v)| (k.as_str(), v)),
            rt,
            fields,
            at,
            to_value,
        ),
        _ => Err(bad()),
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

//! JSON: `json(value)` and `json.decode[T]` (values.md, section 12).

use super::document::{DecodeError, Node, to_value};
use crate::value::json::{self as reader, write_str};
use crate::value::{Kind, Type, Value, format_duration};

/// Writes `value` as JSON, by values.md, section 12.1: no white space, the
/// fields of a record in their order, a missing field left out.
///
/// # Panics
///
/// For a value of a kind that this runtime cannot write yet. The checker
/// only lets values of the types of slice 1 reach it.
pub fn encode(value: &Value) -> String {
    let mut out = String::new();
    write(&mut out, value);
    out
}

fn write(out: &mut String, value: &Value) {
    match value.kind() {
        Kind::Null => out.push_str("null"),
        Kind::Bool => out.push_str(if value.as_bool() == Some(true) {
            "true"
        } else {
            "false"
        }),
        Kind::Int => out.push_str(&value.as_int().unwrap_or_default().to_string()),
        Kind::Duration => write_str(
            out,
            &format_duration(value.as_duration().unwrap_or_default()),
        ),
        Kind::String => write_str(out, value.as_str().unwrap_or_default()),
        Kind::List => {
            out.push('[');
            for (i, item) in value.as_list().unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(out, item);
            }
            out.push(']');
        }
        Kind::Record => {
            out.push('{');
            let record = value.as_record().expect("a record");
            for (i, (name, field)) in record.present().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(out, name);
                out.push(':');
                write(out, field);
            }
            out.push('}');
        }
        kind => panic!("json() of a value of the kind {kind:?} is not supported yet"),
    }
}

/// Reads a JSON document into a node.
pub fn parse(text: &str) -> Result<Node, DecodeError> {
    reader::parse(text)
        .map(Node::from)
        .map_err(|e| DecodeError::new(e.code, format!("byte {}", e.offset), e.message))
}

/// `json.decode[T](text)`: reads a document and converts it to `ty`.
pub fn decode(text: &str, ty: &Type) -> Result<Value, DecodeError> {
    to_value(&parse(text)?, ty, "")
}

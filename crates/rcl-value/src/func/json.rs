//! JSON: `json(value)` and `json.decode[T]` (values.md, section 12).

use super::document::{self, DecodeError, Node, Place, Placed};
use crate::diag::{Code, EvalError, Pos};
use crate::value::json::{self as reader, write_str};
use crate::value::{Kind, Type, Value};

/// Compact JSON with no trailing newline.
pub fn encode(value: &Value) -> String {
    encode_with(value, 0)
}

/// `json(value, indent: n)` for a computed indentation.
pub fn encode_indent(pos: Pos, value: &Value, indent: i64) -> Result<String, EvalError> {
    if !(0..=16).contains(&indent) {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            "json indent must be from 0 to 16",
        ));
    }
    Ok(encode_with(value, indent as usize))
}

fn encode_with(value: &Value, indent: usize) -> String {
    let mut out = String::new();
    write(&mut out, value, indent, 0);
    out
}

fn newline(out: &mut String, spaces: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', spaces));
}

fn write(out: &mut String, value: &Value, indent: usize, depth: usize) {
    match value.kind() {
        Kind::List | Kind::Map | Kind::Record => {
            let array = value.kind() == Kind::List;
            out.push(if array { '[' } else { '{' });
            let mut first = true;
            let mut entry = |key: Option<&str>, item: &Value| {
                if !first {
                    out.push(',');
                }
                first = false;
                if indent != 0 {
                    newline(out, depth + indent);
                }
                if let Some(key) = key {
                    write_str(out, key);
                    out.push_str(if indent == 0 { ":" } else { ": " });
                }
                write(out, item, indent, depth + indent);
            };
            document::entries(value, &mut entry);
            if indent != 0 && !first {
                newline(out, depth);
            }
            out.push(if array { ']' } else { '}' });
        }
        _ => document::write_scalar(out, value, write_str),
    }
}

/// Reads a JSON document into a node.
pub fn parse(text: &str) -> Result<Node, DecodeError> {
    reader::parse(text)
        .map(Node::from)
        .map_err(|e| DecodeError::new(e.code, format!("byte {}", e.offset), e.message))
}

/// [`parse`] with the place of every value and key, also in the error.
pub fn parse_placed(text: &str) -> Result<Placed, DecodeError> {
    let mut places = Places::new(text);
    match reader::parse_placed(text) {
        Ok((doc, offsets)) => Ok(Placed {
            node: doc.into(),
            places: offsets.into_iter().map(|o| places.at(o)).collect(),
        }),
        Err(e) => Err(DecodeError::placed(e.code, places.at(e.offset), e.message)),
    }
}

/// The places of offsets that only grow, so that the text is read once.
struct Places<'a> {
    rest: std::str::CharIndices<'a>,
    place: Place,
}

impl<'a> Places<'a> {
    fn new(text: &'a str) -> Places<'a> {
        Places {
            rest: text.char_indices(),
            place: Place::START,
        }
    }

    fn at(&mut self, offset: usize) -> Place {
        while self.rest.offset() < offset
            && let Some((_, c)) = self.rest.next()
        {
            if c == '\n' {
                self.place.line = self.place.line.saturating_add(1);
                self.place.column = 1;
            } else {
                self.place.column = self.place.column.saturating_add(1);
            }
        }
        self.place
    }
}

/// `json.decode[T](text)`: reads a document and converts it to `ty`.
pub fn decode(text: &str, ty: &Type) -> Result<Value, DecodeError> {
    decode_at(text, ty, "")
}

/// Read the whole document, then decode the value at a JSON Pointer.
pub fn decode_at(text: &str, ty: &Type, at: &str) -> Result<Value, DecodeError> {
    document::decode_at(&parse(text)?, ty, at)
}

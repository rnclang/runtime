//! YAML: `yaml(value)` and `yaml.decode[T]` (values.md, section 13).
//!
//! The text is read with the event parser of the crate `saphyr-parser`,
//! which implements YAML 1.2. This module builds the nodes and applies the
//! rules of the section: one document, the core schema for plain scalars, a
//! fixed list of tags, aliases as copies, keys that are scalars and appear
//! once. The copies share their nodes, so the limit on nodes limits the
//! memory too.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use saphyr_parser::{Event, Marker, Parser, ScalarStyle, ScanError, Span, Tag};

use super::document::{self, DecodeError, Node, Place, Placed};
use crate::diag::Code;
use crate::value::json::{MAX_DEPTH, write_quoted};
use crate::value::{Kind, Type, Value};

/// The largest number of nodes a document can have, aliases counted with
/// the nodes that they copy. A larger document is `RCL4012`.
pub const MAX_NODES: usize = 1_000_000;

/// Canonical YAML in block style, including the final line feed.
pub fn encode(value: &Value) -> String {
    let mut out = String::new();
    write(&mut out, value, 0);
    out.push('\n');
    out
}

fn write_str(out: &mut String, text: &str) {
    const RESERVED: [&str; 10] = [
        "null", "true", "false", "yes", "no", "on", "off", "y", "n", "nan",
    ];
    if text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        && !RESERVED.iter().any(|w| text.eq_ignore_ascii_case(w))
    {
        out.push_str(text);
    } else {
        write_quoted(out, text, true);
    }
}

fn block(value: &Value) -> bool {
    match value.kind() {
        Kind::Map => !value.as_map().expect("a map").is_empty(),
        Kind::List => !value.as_list().expect("a list").is_empty(),
        Kind::Record => value
            .as_record()
            .expect("a record")
            .present()
            .next()
            .is_some(),
        _ => false,
    }
}

fn next_line(out: &mut String, depth: usize) {
    out.push('\n');
    out.extend(std::iter::repeat_n(' ', depth));
}

// The caller starts the first line. A list item can then start a nested
// collection on the same line as its dash, even when it is a list itself.
fn write(out: &mut String, value: &Value, depth: usize) {
    if !block(value) {
        match value.kind() {
            Kind::List => out.push_str("[]"),
            Kind::Map | Kind::Record => out.push_str("{}"),
            _ => document::write_scalar(out, value, write_str),
        }
        return;
    }
    let mut first = true;
    document::entries(value, |key, item| {
        if !first {
            next_line(out, depth);
        }
        first = false;
        if let Some(key) = key {
            write_str(out, key);
            out.push(':');
            if block(item) {
                next_line(out, depth + 2);
            } else {
                out.push(' ');
            }
        } else {
            out.push_str("- ");
        }
        write(out, item, depth + 2);
    });
}

fn malformed(e: &ScanError) -> DecodeError {
    // The parser has a limit of nesting of its own, below MAX_DEPTH. It is a
    // limit, not a document that is not valid.
    let code = if e.info().contains("recursion limit") {
        Code::LIMIT_EXCEEDED
    } else {
        Code::MALFORMED_DOCUMENT
    };
    DecodeError::placed(code, place(e.marker()), e.info().to_owned())
}

/// The place of a marker, which counts characters and columns from 0.
fn place(marker: &Marker) -> Place {
    let number = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Place {
        line: number(marker.line()),
        column: number(marker.col()).saturating_add(1),
    }
}

/// An error at the start of a node.
fn error(code: Code, span: &Span, message: impl Into<String>) -> DecodeError {
    DecodeError::placed(code, place(&span.start), message)
}

/// What a tag allows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tagged {
    None,
    /// `!` or `!!str`: the scalar is a string.
    Str,
    /// `!!null`, `!!bool`, `!!int`, `!!float`: the scalar is resolved.
    Scalar,
    Seq,
    Map,
}

fn tag(tag: Option<&Cow<'_, Tag>>, span: &Span) -> Result<Tagged, DecodeError> {
    let Some(tag) = tag else {
        return Ok(Tagged::None);
    };
    // The parser gives the non-specific tag `!` as the suffix `!`, and a
    // verbatim tag `!<...>` as a suffix without a handle.
    if (tag.handle.is_empty() && tag.suffix == "!") || (tag.handle == "!" && tag.suffix.is_empty())
    {
        return Ok(Tagged::Str);
    }
    let core = if tag.is_yaml_core_schema() {
        Some(tag.suffix.as_str())
    } else if tag.handle.is_empty() {
        tag.suffix.strip_prefix("tag:yaml.org,2002:")
    } else {
        None
    };
    if let Some(core) = core {
        match core {
            "str" => return Ok(Tagged::Str),
            "null" | "bool" | "int" | "float" => return Ok(Tagged::Scalar),
            "seq" => return Ok(Tagged::Seq),
            "map" => return Ok(Tagged::Map),
            _ => {}
        }
    }
    Err(error(
        Code::UNSUPPORTED_DOCUMENT,
        span,
        format!("the tag {tag} is not supported"),
    ))
}

// Check the copied subtree at the new location before the copy. The copy
// shares its nodes, and each of them becomes a value of its own.
// A mapping has one node for each key as well as one for each value.
fn expanded_size(node: &Node, depth: usize) -> Option<usize> {
    if depth > MAX_DEPTH {
        return None;
    }
    match node {
        Node::Array(items) => items.iter().try_fold(1, |total, item| {
            Some(total + expanded_size(item, depth + 1)?)
        }),
        Node::Object(members) => members.iter().try_fold(1, |total, (_, item)| {
            Some(total + 1 + expanded_size(item, depth + 1)?)
        }),
        _ => Some(1),
    }
}

fn too_deep(span: &Span) -> DecodeError {
    error(
        Code::LIMIT_EXCEEDED,
        span,
        format!("the document is nested deeper than {MAX_DEPTH} levels"),
    )
}

struct Builder<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    /// The node of each anchor and the range of its places. The parser
    /// numbers the anchors from 1.
    anchors: Vec<Option<(Node, Range<usize>)>>,
    nodes: usize,
    /// The place of every node and key, as [`Placed`] holds them.
    places: Vec<Place>,
}

impl<'a> Builder<'a> {
    fn next(&mut self) -> Result<(Event<'a>, Span), DecodeError> {
        match self.parser.next_event() {
            Some(Ok(e)) => Ok(e),
            Some(Err(e)) => Err(malformed(&e)),
            None => Err(DecodeError::new(
                Code::MALFORMED_DOCUMENT,
                "",
                "the document ends early",
            )),
        }
    }

    fn count(&mut self, n: usize, span: &Span) -> Result<(), DecodeError> {
        self.nodes += n;
        if self.nodes > MAX_NODES {
            return Err(error(
                Code::LIMIT_EXCEEDED,
                span,
                format!("the document has more than {MAX_NODES} nodes"),
            ));
        }
        Ok(())
    }

    /// Keeps a node with an anchor. Its places start at `first`.
    fn anchor(&mut self, id: usize, node: &Node, first: usize) {
        if id != 0 {
            if self.anchors.len() <= id {
                self.anchors.resize_with(id + 1, || None);
            }
            self.anchors[id] = Some((node.clone(), first..self.places.len()));
        }
    }

    /// Reads the node that starts with `event`.
    fn node(&mut self, event: Event<'a>, span: Span, depth: usize) -> Result<Node, DecodeError> {
        if depth > MAX_DEPTH {
            return Err(too_deep(&span));
        }
        self.count(1, &span)?;
        let first = self.places.len();
        self.places.push(place(&span.start));
        match event {
            Event::Scalar(text, style, anchor, t) => {
                let tagged = tag(t.as_ref(), &span)?;
                if matches!(tagged, Tagged::Seq | Tagged::Map) {
                    return Err(error(
                        Code::UNSUPPORTED_DOCUMENT,
                        &span,
                        "a scalar has the tag of a collection",
                    ));
                }
                let node = if style == ScalarStyle::Plain && tagged != Tagged::Str {
                    Node::Plain(Arc::new(text.into_owned()))
                } else {
                    Node::Str(Arc::new(text.into_owned()))
                };
                self.anchor(anchor, &node, first);
                Ok(node)
            }
            Event::Alias(id) => {
                let anchor = self.anchors.get_mut(id).and_then(Option::take);
                let (node, places) = anchor.ok_or_else(|| {
                    error(Code::MALFORMED_DOCUMENT, &span, "an alias to no anchor")
                })?;
                let size = expanded_size(&node, depth).ok_or_else(|| too_deep(&span))?;
                self.count(size - 1, &span)?;
                let copy = node.clone();
                // The copy itself stands at the alias, and what is in it
                // where the document writes it.
                self.places.extend_from_within(places.start + 1..places.end);
                self.anchors[id] = Some((node, places));
                Ok(copy)
            }
            Event::SequenceStart(anchor, t) => {
                if !matches!(tag(t.as_ref(), &span)?, Tagged::None | Tagged::Seq) {
                    return Err(error(
                        Code::UNSUPPORTED_DOCUMENT,
                        &span,
                        "a sequence has the tag of another kind",
                    ));
                }
                let mut items = Vec::new();
                loop {
                    let (event, span) = self.next()?;
                    if matches!(event, Event::SequenceEnd) {
                        break;
                    }
                    items.push(self.node(event, span, depth + 1)?);
                }
                let node = Node::Array(Arc::new(items));
                self.anchor(anchor, &node, first);
                Ok(node)
            }
            Event::MappingStart(anchor, t) => {
                if !matches!(tag(t.as_ref(), &span)?, Tagged::None | Tagged::Map) {
                    return Err(error(
                        Code::UNSUPPORTED_DOCUMENT,
                        &span,
                        "a mapping has the tag of another kind",
                    ));
                }
                let mut members = Vec::new();
                let mut keys = BTreeSet::new();
                loop {
                    let (event, key_span) = self.next()?;
                    if matches!(event, Event::MappingEnd) {
                        break;
                    }
                    let key = match self.node(event, key_span, depth + 1)? {
                        Node::Plain(text) | Node::Str(text) => text,
                        _ => {
                            return Err(error(
                                Code::UNSUPPORTED_DOCUMENT,
                                &key_span,
                                "the key of a mapping is not a scalar",
                            ));
                        }
                    };
                    if !keys.insert(key.clone()) {
                        return Err(error(
                            Code::DUPLICATE_DOCUMENT_KEY,
                            &key_span,
                            format!("the key {key:?} appears twice"),
                        ));
                    }
                    let (event, span) = self.next()?;
                    let value = self.node(event, span, depth + 1)?;
                    members.push((key, value));
                }
                let node = Node::Object(Arc::new(members));
                self.anchor(anchor, &node, first);
                Ok(node)
            }
            other => Err(error(
                Code::MALFORMED_DOCUMENT,
                &span,
                format!("unexpected {other:?}"),
            )),
        }
    }
}

/// Reads a YAML stream of one document into a node. An empty stream is
/// null.
pub fn parse(text: &str) -> Result<Node, DecodeError> {
    Ok(parse_placed(text)?.node)
}

/// [`parse`] with the place of every node and key.
pub fn parse_placed(text: &str) -> Result<Placed, DecodeError> {
    let mut b = Builder {
        parser: Parser::new_from_str(text),
        anchors: Vec::new(),
        nodes: 0,
        places: Vec::new(),
    };
    let mut doc = None;
    loop {
        let (event, span) = b.next()?;
        match event {
            Event::StreamStart | Event::DocumentEnd | Event::Nothing => {}
            Event::StreamEnd => break,
            Event::DocumentStart(_) => {
                if doc.is_some() {
                    return Err(error(
                        Code::UNSUPPORTED_DOCUMENT,
                        &span,
                        "the stream holds more than one document",
                    ));
                }
                let (event, span) = b.next()?;
                doc = Some(b.node(event, span, 0)?);
            }
            other => {
                return Err(error(
                    Code::MALFORMED_DOCUMENT,
                    &span,
                    format!("unexpected {other:?}"),
                ));
            }
        }
    }
    if b.places.is_empty() {
        b.places.push(Place::START);
    }
    Ok(Placed {
        node: doc.unwrap_or(Node::Null),
        places: b.places,
    })
}

/// `yaml.decode[T](text)`: reads a document and converts it to `ty`.
pub fn decode(text: &str, ty: &Type) -> Result<Value, DecodeError> {
    decode_at(text, ty, "")
}

/// Read the whole document, then decode the value at a JSON Pointer.
pub fn decode_at(text: &str, ty: &Type, at: &str) -> Result<Value, DecodeError> {
    document::decode_at(&parse(text)?, ty, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_mappings_count_their_keys_and_values() {
        let doc = parse("a: [1, 2]\nb: {c: 3}\n").unwrap();
        assert_eq!(expanded_size(&doc, 0), Some(9));
        assert_eq!(expanded_size(&doc, MAX_DEPTH - 1), None);
    }
}

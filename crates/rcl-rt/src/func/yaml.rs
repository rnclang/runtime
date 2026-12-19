//! Reading YAML: `yaml.decode[T]` (values.md, section 13.2).
//!
//! The text is read with the event parser of the crate `saphyr-parser`,
//! which implements YAML 1.2. This module builds the nodes and applies the
//! rules of the section: one document, the core schema for plain scalars, a
//! fixed list of tags, aliases as copies, keys that are scalars and appear
//! once.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use saphyr_parser::{Event, Parser, ScalarStyle, ScanError, Span, Tag};

use super::document::{DecodeError, Node, to_value};
use crate::diag::Code;
use crate::value::json::MAX_DEPTH;
use crate::value::{Type, Value};

/// The largest number of nodes a document can have, aliases counted with
/// the nodes that they copy. A larger document is `RCL4012`.
pub const MAX_NODES: usize = 1_000_000;

fn malformed(e: &ScanError) -> DecodeError {
    let m = e.marker();
    // The parser has a limit of nesting of its own, below MAX_DEPTH. It is a
    // limit, not a document that is not valid.
    let code = if e.info().contains("recursion limit") {
        Code::LIMIT_EXCEEDED
    } else {
        Code::MALFORMED_DOCUMENT
    };
    DecodeError::new(
        code,
        format!("line {}, column {}", m.line(), m.col() + 1),
        e.info().to_owned(),
    )
}

fn at_span(span: &Span) -> String {
    format!(
        "line {}, column {}",
        span.start.line(),
        span.start.col() + 1
    )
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
    Err(DecodeError::new(
        Code::UNSUPPORTED_DOCUMENT,
        at_span(span),
        format!("the tag {tag} is not supported"),
    ))
}

fn size(node: &Node) -> usize {
    match node {
        Node::Array(items) => 1 + items.iter().map(size).sum::<usize>(),
        Node::Object(members) => 1 + members.iter().map(|(_, v)| size(v)).sum::<usize>(),
        _ => 1,
    }
}

struct Builder<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    anchors: HashMap<usize, Node>,
    nodes: usize,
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
            return Err(DecodeError::new(
                Code::LIMIT_EXCEEDED,
                at_span(span),
                format!("the document has more than {MAX_NODES} nodes"),
            ));
        }
        Ok(())
    }

    fn anchor(&mut self, id: usize, node: &Node) {
        if id != 0 {
            self.anchors.insert(id, node.clone());
        }
    }

    /// Reads the node that starts with `event`.
    fn node(&mut self, event: Event<'a>, span: Span, depth: usize) -> Result<Node, DecodeError> {
        if depth > MAX_DEPTH {
            return Err(DecodeError::new(
                Code::LIMIT_EXCEEDED,
                at_span(&span),
                format!("the document is nested deeper than {MAX_DEPTH} levels"),
            ));
        }
        self.count(1, &span)?;
        match event {
            Event::Scalar(text, style, anchor, t) => {
                let tagged = tag(t.as_ref(), &span)?;
                if matches!(tagged, Tagged::Seq | Tagged::Map) {
                    return Err(DecodeError::new(
                        Code::UNSUPPORTED_DOCUMENT,
                        at_span(&span),
                        "a scalar has the tag of a collection",
                    ));
                }
                let node = if style == ScalarStyle::Plain && tagged != Tagged::Str {
                    Node::Plain(text.into_owned())
                } else {
                    Node::Str(text.into_owned())
                };
                self.anchor(anchor, &node);
                Ok(node)
            }
            Event::Alias(id) => {
                let node = self.anchors.get(&id).cloned().ok_or_else(|| {
                    DecodeError::new(
                        Code::MALFORMED_DOCUMENT,
                        at_span(&span),
                        "an alias to no anchor",
                    )
                })?;
                self.count(size(&node) - 1, &span)?;
                Ok(node)
            }
            Event::SequenceStart(anchor, t) => {
                if !matches!(tag(t.as_ref(), &span)?, Tagged::None | Tagged::Seq) {
                    return Err(DecodeError::new(
                        Code::UNSUPPORTED_DOCUMENT,
                        at_span(&span),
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
                let node = Node::Array(items);
                self.anchor(anchor, &node);
                Ok(node)
            }
            Event::MappingStart(anchor, t) => {
                if !matches!(tag(t.as_ref(), &span)?, Tagged::None | Tagged::Map) {
                    return Err(DecodeError::new(
                        Code::UNSUPPORTED_DOCUMENT,
                        at_span(&span),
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
                            return Err(DecodeError::new(
                                Code::UNSUPPORTED_DOCUMENT,
                                at_span(&key_span),
                                "the key of a mapping is not a scalar",
                            ));
                        }
                    };
                    if !keys.insert(key.clone()) {
                        return Err(DecodeError::new(
                            Code::DUPLICATE_DOCUMENT_KEY,
                            at_span(&key_span),
                            format!("the key {key:?} appears twice"),
                        ));
                    }
                    let (event, span) = self.next()?;
                    let value = self.node(event, span, depth + 1)?;
                    members.push((key, value));
                }
                let node = Node::Object(members);
                self.anchor(anchor, &node);
                Ok(node)
            }
            other => Err(DecodeError::new(
                Code::MALFORMED_DOCUMENT,
                at_span(&span),
                format!("unexpected {other:?}"),
            )),
        }
    }
}

/// Reads a YAML stream of one document into a node. An empty stream is
/// null.
pub fn parse(text: &str) -> Result<Node, DecodeError> {
    let mut b = Builder {
        parser: Parser::new_from_str(text),
        anchors: HashMap::new(),
        nodes: 0,
    };
    let mut doc = None;
    loop {
        let (event, span) = b.next()?;
        match event {
            Event::StreamStart | Event::DocumentEnd | Event::Nothing => {}
            Event::StreamEnd => break,
            Event::DocumentStart(_) => {
                if doc.is_some() {
                    return Err(DecodeError::new(
                        Code::UNSUPPORTED_DOCUMENT,
                        at_span(&span),
                        "the stream holds more than one document",
                    ));
                }
                let (event, span) = b.next()?;
                doc = Some(b.node(event, span, 0)?);
            }
            other => {
                return Err(DecodeError::new(
                    Code::MALFORMED_DOCUMENT,
                    at_span(&span),
                    format!("unexpected {other:?}"),
                ));
            }
        }
    }
    Ok(doc.unwrap_or(Node::Null))
}

/// `yaml.decode[T](text)`: reads a document and converts it to `ty`.
pub fn decode(text: &str, ty: &Type) -> Result<Value, DecodeError> {
    to_value(&parse(text)?, ty, "")
}

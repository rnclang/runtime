//! The messages of OTLP, written as Protobuf or as JSON.
//!
//! Both forms come from one tree: a field has its number for Protobuf and
//! its name for JSON. The numbers are those of opentelemetry-proto 1.

use std::borrow::Cow;

use crate::value::json;

/// The value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Attr {
    Str(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
}

/// The attributes of something, by name.
pub(super) type Attrs = Vec<(Cow<'static, str>, Attr)>;

/// A span that has ended.
#[derive(Clone, Debug)]
pub(super) struct Span {
    pub(super) id: [u8; 8],
    /// The span around it, unless it is the first of its trace.
    pub(super) parent: Option<[u8; 8]>,
    /// Whether the parent belongs to another program.
    pub(super) remote: bool,
    pub(super) state: String,
    pub(super) name: String,
    pub(super) start: u64,
    pub(super) end: u64,
    pub(super) attrs: Attrs,
    pub(super) events: Vec<Moment>,
    /// The message of a span that failed.
    pub(super) error: Option<String>,
}

/// An event of a span.
#[derive(Clone, Debug)]
pub(super) struct Moment {
    pub(super) time: u64,
    pub(super) name: &'static str,
    pub(super) attrs: Attrs,
}

/// A log record.
#[derive(Clone, Debug)]
pub(super) struct Record {
    pub(super) time: u64,
    pub(super) severity: Severity,
    pub(super) body: String,
    pub(super) attrs: Attrs,
    pub(super) span: [u8; 8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Severity {
    Info = 9,
    Warn = 13,
    Error = 17,
}

/// What all batches of a run have in common.
#[derive(Clone, Debug)]
pub(super) struct Common {
    pub(super) trace: [u8; 16],
    pub(super) resource: Vec<(String, String)>,
}

/// The value of a field.
enum Node {
    Str(String),
    /// The bytes of an id, which JSON writes in hexadecimal digits.
    Id(Vec<u8>),
    Bool(bool),
    Int(i64),
    /// A number of 32 bits, or the number of a name.
    Small(u32),
    Fixed32(u32),
    Fixed64(u64),
    Message(Vec<Field>),
    /// A field that is repeated.
    List(Vec<Node>),
}

struct Field(u32, &'static str, Node);

/// A type whose batches a collector takes.
pub(super) trait Signal: Send + 'static {
    /// The noun of messages, for a number of them.
    fn noun(n: u64) -> &'static str;

    /// The bytes of its texts: about what it needs in memory.
    fn size(&self) -> usize;

    /// The field `resourceSpans` or `resourceLogs` with `batch`.
    fn request(common: &Common, batch: &[Self]) -> Vec<u8>
    where
        Self: Sized;

    /// The same as JSON.
    fn request_json(common: &Common, batch: &[Self]) -> Vec<u8>
    where
        Self: Sized;
}

/// The bytes of the texts of `attrs`.
fn size(attrs: &Attrs) -> usize {
    let one = |attr: &Attr| match attr {
        Attr::Str(text) => text.len(),
        Attr::List(texts) => texts.iter().map(String::len).sum(),
        Attr::Int(_) | Attr::Bool(_) => 0,
    };
    attrs
        .iter()
        .map(|(name, attr)| name.len() + one(attr))
        .sum()
}

impl Signal for Span {
    fn noun(n: u64) -> &'static str {
        if n == 1 { "span" } else { "spans" }
    }

    fn size(&self) -> usize {
        let events: usize = self.events.iter().map(|e| size(&e.attrs)).sum();
        let error = self.error.as_ref().map_or(0, String::len);
        self.state.len() + self.name.len() + size(&self.attrs) + events + error
    }

    fn request(common: &Common, batch: &[Span]) -> Vec<u8> {
        binary(&spans(common, batch))
    }

    fn request_json(common: &Common, batch: &[Span]) -> Vec<u8> {
        text(spans(common, batch))
    }
}

impl Signal for Record {
    fn noun(n: u64) -> &'static str {
        if n == 1 { "log record" } else { "log records" }
    }

    fn size(&self) -> usize {
        self.body.len() + size(&self.attrs)
    }

    fn request(common: &Common, batch: &[Record]) -> Vec<u8> {
        binary(&records(common, batch))
    }

    fn request_json(common: &Common, batch: &[Record]) -> Vec<u8> {
        text(records(common, batch))
    }
}

/// The bits of `flags`: the span is sampled, and it is known whether its
/// parent is of another program.
const SAMPLED: u32 = 0x1;
const REMOTE_KNOWN: u32 = 0x100;
const REMOTE: u32 = 0x200;

fn spans(common: &Common, batch: &[Span]) -> Vec<Field> {
    let one = |span: &Span| {
        let mut fields = vec![
            Field(1, "traceId", Node::Id(common.trace.to_vec())),
            Field(2, "spanId", Node::Id(span.id.to_vec())),
        ];
        if !span.state.is_empty() {
            fields.push(Field(3, "traceState", Node::Str(span.state.clone())));
        }
        if let Some(parent) = span.parent {
            fields.push(Field(4, "parentSpanId", Node::Id(parent.to_vec())));
        }
        fields.push(Field(5, "name", Node::Str(span.name.clone())));
        // INTERNAL
        fields.push(Field(6, "kind", Node::Small(1)));
        fields.push(Field(7, "startTimeUnixNano", Node::Fixed64(span.start)));
        fields.push(Field(8, "endTimeUnixNano", Node::Fixed64(span.end)));
        fields.push(Field(9, "attributes", attributes(&span.attrs)));
        let events = span.events.iter().map(|moment| {
            Node::Message(vec![
                Field(1, "timeUnixNano", Node::Fixed64(moment.time)),
                Field(2, "name", Node::Str(moment.name.to_owned())),
                Field(3, "attributes", attributes(&moment.attrs)),
            ])
        });
        fields.push(Field(11, "events", Node::List(events.collect())));
        if let Some(error) = &span.error {
            let status = vec![
                Field(2, "message", Node::Str(error.clone())),
                // ERROR
                Field(3, "code", Node::Small(2)),
            ];
            fields.push(Field(15, "status", Node::Message(status)));
        }
        let remote = if span.remote { REMOTE } else { 0 };
        let flags = SAMPLED | REMOTE_KNOWN | remote;
        fields.push(Field(16, "flags", Node::Fixed32(flags)));
        Node::Message(fields)
    };
    let list = batch.iter().map(one).collect();
    wrap(
        common,
        "resourceSpans",
        "scopeSpans",
        Field(2, "spans", Node::List(list)),
    )
}

fn records(common: &Common, batch: &[Record]) -> Vec<Field> {
    let one = |record: &Record| {
        let severity = match record.severity {
            Severity::Info => "INFO",
            Severity::Warn => "WARN",
            Severity::Error => "ERROR",
        };
        Node::Message(vec![
            Field(1, "timeUnixNano", Node::Fixed64(record.time)),
            Field(2, "severityNumber", Node::Small(record.severity as u32)),
            Field(3, "severityText", Node::Str(severity.to_owned())),
            Field(5, "body", string(&record.body)),
            Field(6, "attributes", attributes(&record.attrs)),
            Field(8, "flags", Node::Fixed32(SAMPLED)),
            Field(9, "traceId", Node::Id(common.trace.to_vec())),
            Field(10, "spanId", Node::Id(record.span.to_vec())),
            Field(11, "observedTimeUnixNano", Node::Fixed64(record.time)),
        ])
    };
    let list = batch.iter().map(one).collect();
    wrap(
        common,
        "resourceLogs",
        "scopeLogs",
        Field(2, "logRecords", Node::List(list)),
    )
}

/// The resource and the scope around the items of a request.
fn wrap(
    common: &Common,
    resources: &'static str,
    scopes: &'static str,
    items: Field,
) -> Vec<Field> {
    let pairs = common
        .resource
        .iter()
        .map(|(key, value)| pair(key, string(value)));
    let scope = vec![
        Field(1, "name", Node::Str("runcil".to_owned())),
        Field(
            2,
            "version",
            Node::Str(env!("CARGO_PKG_VERSION").to_owned()),
        ),
    ];
    let scope = vec![Field(1, "scope", Node::Message(scope)), items];
    let resource = vec![Field(1, "attributes", Node::List(pairs.collect()))];
    let resource = vec![
        Field(1, "resource", Node::Message(resource)),
        Field(2, scopes, Node::List(vec![Node::Message(scope)])),
    ];
    vec![Field(
        1,
        resources,
        Node::List(vec![Node::Message(resource)]),
    )]
}

fn attributes(attrs: &Attrs) -> Node {
    let one = |(key, value): &(Cow<'static, str>, Attr)| {
        let value = match value {
            Attr::Str(text) => string(text),
            Attr::Bool(on) => Node::Message(vec![Field(2, "boolValue", Node::Bool(*on))]),
            Attr::Int(n) => Node::Message(vec![Field(3, "intValue", Node::Int(*n))]),
            Attr::List(texts) => {
                let values = Node::List(texts.iter().map(|text| string(text)).collect());
                let list = Node::Message(vec![Field(1, "values", values)]);
                Node::Message(vec![Field(5, "arrayValue", list)])
            }
        };
        pair(key, value)
    };
    Node::List(attrs.iter().map(one).collect())
}

fn pair(key: &str, value: Node) -> Node {
    Node::Message(vec![
        Field(1, "key", Node::Str(key.to_owned())),
        Field(2, "value", value),
    ])
}

/// A text as an `AnyValue`.
fn string(text: &str) -> Node {
    Node::Message(vec![Field(1, "stringValue", Node::Str(text.to_owned()))])
}

/// The fields of a message as Protobuf.
fn binary(fields: &[Field]) -> Vec<u8> {
    let mut out = Vec::new();
    for Field(number, _, node) in fields {
        match node {
            // An element of a repeated field is a field of its own.
            Node::List(nodes) => nodes.iter().for_each(|node| put(&mut out, *number, node)),
            node => put(&mut out, *number, node),
        }
    }
    out
}

fn put(out: &mut Vec<u8>, number: u32, node: &Node) {
    let tag = |out: &mut Vec<u8>, wire: u32| varint(out, u64::from(number << 3 | wire));
    let bytes = |out: &mut Vec<u8>, bytes: &[u8]| {
        varint(out, bytes.len() as u64);
        out.extend_from_slice(bytes);
    };
    match node {
        Node::Str(text) => {
            tag(out, 2);
            bytes(out, text.as_bytes());
        }
        Node::Id(id) => {
            tag(out, 2);
            bytes(out, id);
        }
        Node::Message(fields) => {
            tag(out, 2);
            bytes(out, &binary(fields));
        }
        Node::Bool(on) => {
            tag(out, 0);
            varint(out, u64::from(*on));
        }
        Node::Int(n) => {
            tag(out, 0);
            varint(out, n.cast_unsigned());
        }
        Node::Small(n) => {
            tag(out, 0);
            varint(out, u64::from(*n));
        }
        Node::Fixed32(n) => {
            tag(out, 5);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Node::Fixed64(n) => {
            tag(out, 1);
            out.extend_from_slice(&n.to_le_bytes());
        }
        Node::List(_) => unreachable!("a list is a field of a message"),
    }
}

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// The fields of a message as JSON.
fn text(fields: Vec<Field>) -> Vec<u8> {
    let mut out = String::new();
    write(&mut out, &Node::Message(fields));
    out.into_bytes()
}

fn write(out: &mut String, node: &Node) {
    match node {
        Node::Str(text) => json::write_str(out, text),
        Node::Id(id) => {
            out.push('"');
            for byte in id {
                out.push_str(&format!("{byte:02x}"));
            }
            out.push('"');
        }
        Node::Bool(on) => out.push_str(if *on { "true" } else { "false" }),
        // JSON writes a number of 64 bits as a string.
        Node::Int(n) => out.push_str(&format!("\"{n}\"")),
        Node::Fixed64(n) => out.push_str(&format!("\"{n}\"")),
        Node::Small(n) | Node::Fixed32(n) => out.push_str(&n.to_string()),
        Node::Message(fields) => {
            out.push('{');
            for (i, Field(_, name, node)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json::write_str(out, name);
                out.push(':');
                write(out, node);
            }
            out.push('}');
        }
        Node::List(nodes) => {
            out.push('[');
            for (i, node) in nodes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(out, node);
            }
            out.push(']');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn common() -> Common {
        Common {
            trace: *b"0123456789abcdef",
            resource: vec![("service.name".to_owned(), "runcil".to_owned())],
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Every kind of field in Protobuf, after the resource and the scope with
    /// its version. `protoc` decoded the same bytes with the schemas of
    /// opentelemetry-proto.
    #[test]
    fn a_span_in_protobuf() {
        let span = Span {
            id: *b"01234567",
            parent: Some(*b"89abcdef"),
            remote: true,
            state: "a=b".to_owned(),
            name: "n".to_owned(),
            start: 1,
            end: 2,
            attrs: vec![
                ("i".into(), Attr::Int(-1)),
                ("b".into(), Attr::Bool(true)),
                ("l".into(), Attr::List(vec!["x".to_owned(), "y".to_owned()])),
            ],
            events: vec![Moment {
                time: 3,
                name: "e",
                attrs: vec![("s".into(), Attr::Str("t".to_owned()))],
            }],
            error: Some("m".to_owned()),
        };
        let got = Span::request(&common(), &[span]);
        let got = hex(&got);
        assert!(got.ends_with(SPAN), "{got}");
    }

    const SPAN: &str = concat!(
        "1295010a1030313233343536373839616263646566120830313233343536371a03613d62",
        "220838396162636465662a016e30013901000000000000004102000000000000004a100a",
        "0169120b18ffffffffffffffffff014a070a0162120210014a110a016c120c2a0a0a030a",
        "01780a030a01795a160903000000000000001201651a080a017312030a01747a0512016d",
        "1802850101030000",
    );

    #[test]
    fn a_log_record_in_protobuf() {
        let record = Record {
            time: 1,
            severity: Severity::Warn,
            body: "b".to_owned(),
            attrs: Vec::new(),
            span: *b"01234567",
        };
        let got = Record::request(&common(), &[record]);
        let got = hex(&got);
        assert!(got.ends_with(RECORD), "{got}");
    }

    const RECORD: &str = concat!(
        "1240090100000000000000100d1a045741524e2a030a016245010000004a103031323334",
        "353637383961626364656652083031323334353637590100000000000000",
    );
}

//! A strict reader of JSON documents and the writer of JSON strings
//! (values.md, sections 12.1 and 12.2).
//!
//! The reader accepts RFC 8259 and nothing more: no comments, no comma after
//! the last element, no byte order mark, no `NaN`. An object with the same
//! key twice is `RCL6102`. A document that is not valid is `RCL6101`. The
//! reader keeps the text of every number and the order of every object, so
//! that a later step can apply the rules of the target type.

use std::collections::BTreeSet;
use std::fmt;

use crate::diag::Code;

/// The deepest nesting of arrays and objects that the reader accepts. A
/// deeper document is `RCL4012`.
pub const MAX_DEPTH: usize = 256;

/// A JSON document.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number, as its text in the document.
    Number(String),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Json>),
    /// An object, with its members in the order of the document.
    Object(Vec<(String, Json)>),
}

/// An error of the reader: the code, the offset in bytes from the start of
/// the text, and a message.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonError {
    /// `RCL6101`, `RCL6102` or `RCL4012`.
    pub code: Code,
    /// The offset of the error in the text, in bytes.
    pub offset: usize,
    /// A text for people.
    pub message: String,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}: {}", self.code, self.offset, self.message)
    }
}

impl std::error::Error for JsonError {}

/// Reads a JSON document.
pub fn parse(text: &str) -> Result<Json, JsonError> {
    Ok(parse_placed(text)?.0)
}

/// [`parse`] with the offset in bytes of every value and of every key of an
/// object, in the order of the document: of a value, then of what is in it.
pub fn parse_placed(text: &str) -> Result<(Json, Vec<usize>), JsonError> {
    let mut reader = Reader {
        text: text.as_bytes(),
        at: 0,
        places: Vec::new(),
    };
    reader.space();
    let doc = reader.value(0)?;
    reader.space();
    if reader.at != reader.text.len() {
        return Err(reader.error("text after the document"));
    }
    Ok((doc, reader.places))
}

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    places: Vec<usize>,
}

impl Reader<'_> {
    fn error(&self, message: &str) -> JsonError {
        JsonError {
            code: Code::MALFORMED_DOCUMENT,
            offset: self.at,
            message: message.to_owned(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.at += 1;
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, JsonError> {
        if self.text[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(value)
        } else {
            Err(self.error("not a JSON value"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.places.push(self.at);
        match self.peek() {
            None => Err(self.error("the document ends where a value is expected")),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'"') => Ok(Json::String(self.string()?)),
            Some(b'[' | b'{') if depth >= MAX_DEPTH => Err(JsonError {
                code: Code::LIMIT_EXCEEDED,
                offset: self.at,
                message: format!("the document is nested deeper than {MAX_DEPTH} levels"),
            }),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.object(depth),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.error("not a JSON value")),
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.at += 1;
        let mut items = Vec::new();
        self.space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Json::Array(items));
        }
        loop {
            self.space();
            items.push(self.value(depth + 1)?);
            self.space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(self.error("expected , or ] in an array")),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.at += 1;
        let mut members = Vec::new();
        let mut keys = BTreeSet::new();
        self.space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Json::Object(members));
        }
        loop {
            self.space();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected a key in an object"));
            }
            let key_at = self.at;
            self.places.push(key_at);
            let key = self.string()?;
            if !keys.insert(key.clone()) {
                return Err(JsonError {
                    code: Code::DUPLICATE_DOCUMENT_KEY,
                    offset: key_at,
                    message: format!("the key {key:?} occurs twice"),
                });
            }
            self.space();
            if self.peek() != Some(b':') {
                return Err(self.error("expected : after a key"));
            }
            self.at += 1;
            self.space();
            let value = self.value(depth + 1)?;
            members.push((key, value));
            self.space();
            match self.peek() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Json::Object(members));
                }
                _ => return Err(self.error("expected , or } in an object")),
            }
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.at;
        while let Some(b'0'..=b'9') = self.peek() {
            self.at += 1;
        }
        self.at - start
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.at;
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.at += 1;
                if let Some(b'0'..=b'9') = self.peek() {
                    return Err(self.error("a number has a leading zero"));
                }
            }
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(self.error("not a number")),
        }
        if self.peek() == Some(b'.') {
            self.at += 1;
            if self.digits() == 0 {
                return Err(self.error("a fraction has no digits"));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.at += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.at += 1;
            }
            if self.digits() == 0 {
                return Err(self.error("an exponent has no digits"));
            }
        }
        let text = std::str::from_utf8(&self.text[start..self.at]).expect("ASCII digits");
        Ok(Json::Number(text.to_owned()))
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let Some(digits) = self.text.get(self.at..self.at + 4) else {
            return Err(self.error("a \\u escape needs four hexadecimal digits"));
        };
        let mut n = 0;
        for &d in digits {
            let v = match d {
                b'0'..=b'9' => d - b'0',
                b'a'..=b'f' => d - b'a' + 10,
                b'A'..=b'F' => d - b'A' + 10,
                _ => return Err(self.error("a \\u escape needs four hexadecimal digits")),
            };
            n = n * 16 + u32::from(v);
        }
        self.at += 4;
        Ok(n)
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.at += 1;
        let mut out = String::new();
        loop {
            let start = self.at;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.at += 1;
            }
            // The text is a `str`, and the stop bytes are ASCII, so the run
            // ends on a character boundary.
            out.push_str(std::str::from_utf8(&self.text[start..self.at]).expect("UTF-8"));
            match self.peek() {
                None => return Err(self.error("a string has no end")),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.at += 1;
                    let Some(e) = self.peek() else {
                        return Err(self.error("a string has no end"));
                    };
                    self.at += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => out.push(self.escaped_char()?),
                        _ => {
                            self.at -= 1;
                            return Err(self.error("not an escape of JSON"));
                        }
                    }
                }
                Some(_) => return Err(self.error("a control character in a string")),
            }
        }
    }

    fn escaped_char(&mut self) -> Result<char, JsonError> {
        let first = self.hex4()?;
        let code = match first {
            0xD800..=0xDBFF => {
                if !self.text[self.at..].starts_with(b"\\u") {
                    return Err(self.error("half of a surrogate pair"));
                }
                self.at += 2;
                let second = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&second) {
                    return Err(self.error("half of a surrogate pair"));
                }
                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
            }
            0xDC00..=0xDFFF => return Err(self.error("half of a surrogate pair")),
            _ => first,
        };
        char::from_u32(code).ok_or_else(|| self.error("not a character"))
    }
}

/// Appends `s` as a JSON string, with the escapes of values.md, section 12.1.
pub fn write_str(out: &mut String, s: &str) {
    write_quoted(out, s, false);
}

/// YAML uses JSON escapes with a few extra code points (section 13.1).
pub(crate) fn write_quoted(out: &mut String, s: &str, yaml: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' '
                || (yaml
                    && matches!(
                        c,
                        '\u{7f}'
                            ..='\u{9f}'
                                | '\u{2028}'
                                | '\u{2029}'
                                | '\u{feff}'
                                | '\u{fffe}'
                                | '\u{ffff}'
                    )) =>
            {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_documents() {
        let rows: [(&str, Json); 8] = [
            ("null", Json::Null),
            (" true ", Json::Bool(true)),
            ("-0", Json::Number("-0".into())),
            ("1.5e-3", Json::Number("1.5e-3".into())),
            ("\"a\\u00e9\\ud83d\\ude00\"", Json::String("aé😀".into())),
            ("[]", Json::Array(vec![])),
            (
                "{\"b\":1,\"a\":[null]}",
                Json::Object(vec![
                    ("b".into(), Json::Number("1".into())),
                    ("a".into(), Json::Array(vec![Json::Null])),
                ]),
            ),
            (
                "\"\\/\\b\\f\\n\\r\\t\"",
                Json::String("/\u{8}\u{c}\n\r\t".into()),
            ),
        ];
        for (text, doc) in rows {
            assert_eq!(parse(text), Ok(doc), "{text}");
        }
    }

    #[test]
    fn rejects_documents() {
        let rows = [
            ("", 6101),
            ("\u{feff}null", 6101),
            ("[1,]", 6101),
            ("{\"a\":1,}", 6101),
            ("01", 6101),
            ("+1", 6101),
            ("1.", 6101),
            ("NaN", 6101),
            ("'a'", 6101),
            ("\"\\ud800\"", 6101),
            ("\"\\udc00\"", 6101),
            ("\"a\nb\"", 6101),
            ("\"\\x\"", 6101),
            ("null null", 6101),
            ("// c\nnull", 6101),
            ("{\"a\":1,\"a\":2}", 6102),
            ("[{\"x\":{\"k\":1,\"k\":1}}]", 6102),
        ];
        for (text, code) in rows {
            let err = parse(text).expect_err(text);
            assert_eq!(err.code, Code(code), "{text}: {err}");
        }
    }

    #[test]
    fn limits_the_depth() {
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(parse(&deep).unwrap_err().code, Code::LIMIT_EXCEEDED);
        let fine = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(parse(&fine).is_ok());
    }

    #[test]
    fn writes_strings() {
        let rows = [
            ("plain", "\"plain\""),
            ("q\"b\\", "\"q\\\"b\\\\\""),
            ("\u{8}\u{c}\n\r\t", "\"\\b\\f\\n\\r\\t\""),
            ("\u{1}\u{1f}", "\"\\u0001\\u001f\""),
            (
                "/<>&\u{7f}\u{2028}\u{2029}é",
                "\"/<>&\u{7f}\u{2028}\u{2029}é\"",
            ),
        ];
        for (text, json) in rows {
            let mut out = String::new();
            write_str(&mut out, text);
            assert_eq!(out, json);
            assert_eq!(parse(json), Ok(Json::String(text.into())));
        }
    }
}

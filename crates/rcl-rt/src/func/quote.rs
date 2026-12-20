//! The functions of the group "Quoting and escaping" of `functions.yaml`
//! (values.md, section 15.2).

use std::fmt::Write;

use crate::diag::{Code, EvalError, Pos};
use crate::value::Value;

fn text<'a>(v: &'a Value, function: &str) -> &'a str {
    v.as_str()
        .unwrap_or_else(|| panic!("{function} needs a string, got {:?}", v.kind()))
}

/// `quote.sh(text)`: the text in single quotes for a POSIX shell, with every
/// `'` written as `'\''`. A text with U+0000 is `RCL4005` at `pos`, because
/// no shell word can hold it.
pub fn sh(pos: Pos, s: &Value) -> Result<Value, EvalError> {
    let t = text(s, "quote.sh");
    if t.contains('\0') {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            "the text of quote.sh contains U+0000",
        ));
    }
    let mut out = String::with_capacity(t.len() + 2);
    out.push('\'');
    out.push_str(&t.replace('\'', r"'\''"));
    out.push('\'');
    Ok(Value::string(out))
}

/// `quote.rcl(text)`: a Runcil string in double quotes that evaluates to
/// the text. `\`, `"`, line feed, carriage return and tab are written as
/// `\\`, `\"`, `\n`, `\r` and `\t`, `$` as `$$`, and the other characters
/// below U+0020 and U+007F as `\u` with four lowercase hexadecimal digits.
pub fn rcl(s: &Value) -> Value {
    let t = text(s, "quote.rcl");
    let mut out = String::with_capacity(t.len() + 2);
    out.push('"');
    for c in t.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '$' => out.push_str("$$"),
            '\0'..='\x1F' | '\x7F' => {
                write!(out, "\\u{:04x}", u32::from(c)).expect("a String takes any text");
            }
            c => out.push(c),
        }
    }
    out.push('"');
    Value::string(out)
}

fn entities(s: &Value, function: &str, apostrophe: &str) -> Value {
    let t = text(s, function);
    let mut out = String::with_capacity(t.len());
    for c in t.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str(apostrophe),
            c => out.push(c),
        }
    }
    Value::string(out)
}

/// `escape.html(text)`: `&`, `<`, `>`, `"` and `'` as `&amp;`, `&lt;`,
/// `&gt;`, `&quot;` and `&#39;`.
pub fn html(s: &Value) -> Value {
    entities(s, "escape.html", "&#39;")
}

/// `escape.xml(text)`: `&`, `<`, `>`, `"` and `'` as `&amp;`, `&lt;`,
/// `&gt;`, `&quot;` and `&apos;`.
pub fn xml(s: &Value) -> Value {
    entities(s, "escape.xml", "&apos;")
}

/// `escape.url(text)`: every byte of the UTF-8 encoding as `%` and two
/// uppercase hexadecimal digits, except the letters, the digits, `-`, `.`,
/// `_` and `~`.
pub fn url(s: &Value) -> Value {
    let t = text(s, "escape.url");
    let mut out = String::with_capacity(t.len());
    for b in t.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").expect("a String takes any text");
        }
    }
    Value::string(out)
}

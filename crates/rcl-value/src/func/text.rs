//! The functions of the group "Strings" of `functions.yaml`: white space,
//! case, splitting, joining and search (values.md, section 2).
//!
//! The checker knows the type of every argument, so a function that gets
//! another kind panics: that is a bug of the checker or of the generated
//! code, not an error of the scenario.

use crate::diag::{Code, EvalError, Pos};
use crate::value::Value;

/// The white space of values.md, section 2.3: tab, line feed, form feed,
/// carriage return and space.
pub fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
}

fn text<'a>(v: &'a Value, function: &str) -> &'a str {
    v.as_str()
        .unwrap_or_else(|| panic!("{function} needs a string, got {:?}", v.kind()))
}

fn strings(items: Vec<&str>) -> Value {
    Value::list(items.into_iter().map(Value::str).collect())
}

/// `trim(text)`: the text without white space at both ends.
pub fn trim(s: &Value) -> Value {
    let t = text(s, "trim");
    let trimmed = t.trim_matches(is_space);
    if trimmed.len() == t.len() {
        s.clone()
    } else {
        Value::str(trimmed)
    }
}

/// `lower(text)`: `A` to `Z` become `a` to `z`; nothing else changes.
pub fn lower(s: &Value) -> Value {
    Value::string(text(s, "lower").to_ascii_lowercase())
}

/// `upper(text)`: `a` to `z` become `A` to `Z`; nothing else changes.
pub fn upper(s: &Value) -> Value {
    Value::string(text(s, "upper").to_ascii_uppercase())
}

/// `lines(text)`: the parts between line feeds. A carriage return directly
/// before a line feed goes with it, and a line feed at the end adds no
/// empty part.
pub fn lines(s: &Value) -> Value {
    let t = text(s, "lines");
    let body = t.strip_suffix('\n').unwrap_or(t);
    if t.is_empty() {
        return Value::list(Vec::new());
    }
    let mut parts: Vec<&str> = body.split('\n').collect();
    // Every part but the last was followed by a line feed, and so was the
    // last if the text ends with one.
    let ended = body.len() < t.len();
    let count = parts.len();
    for (i, part) in parts.iter_mut().enumerate() {
        if i + 1 < count || ended {
            *part = part.strip_suffix('\r').unwrap_or(part);
        }
    }
    strings(parts)
}

/// `split(text, separator)`: the parts between the occurrences of the
/// separator, from left to right without overlap. An empty separator is
/// `RCL4005` at `pos`.
pub fn split(pos: Pos, s: &Value, separator: &Value) -> Result<Value, EvalError> {
    let separator = text(separator, "split");
    if separator.is_empty() {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            "the separator of split is empty",
        ));
    }
    Ok(strings(text(s, "split").split(separator).collect()))
}

/// `join(items, separator)`: the elements with the separator between them.
pub fn join(items: &Value, separator: &Value) -> Value {
    let items = items
        .as_list()
        .unwrap_or_else(|| panic!("join needs a list, got {:?}", items.kind()));
    let parts: Vec<&str> = items.iter().map(|v| text(v, "join")).collect();
    Value::string(parts.join(text(separator, "join")))
}

/// `replace(text, old, new)`: every occurrence of `old`, from left to right
/// without overlap, replaced by `new`. An empty `old` is `RCL4005` at
/// `pos`.
pub fn replace(pos: Pos, s: &Value, old: &Value, new: &Value) -> Result<Value, EvalError> {
    let old = text(old, "replace");
    if old.is_empty() {
        return Err(EvalError::new(
            Code::INVALID_ARGUMENT,
            pos,
            "the text that replace looks for is empty",
        ));
    }
    let t = text(s, "replace");
    if !t.contains(old) {
        return Ok(s.clone());
    }
    Ok(Value::string(t.replace(old, text(new, "replace"))))
}

/// `contains(text, part)`.
pub fn contains(s: &Value, part: &Value) -> Value {
    Value::bool(text(s, "contains").contains(text(part, "contains")))
}

/// `startsWith(text, prefix)`.
pub fn starts_with(s: &Value, prefix: &Value) -> Value {
    Value::bool(text(s, "startsWith").starts_with(text(prefix, "startsWith")))
}

/// `endsWith(text, suffix)`.
pub fn ends_with(s: &Value, suffix: &Value) -> Value {
    Value::bool(text(s, "endsWith").ends_with(text(suffix, "endsWith")))
}

//! Descriptions of types, for reading values from data and from a command
//! line.
//!
//! The checker has the full types of the language. The runtime needs a type
//! only where it reads a value from text: the typed notation, an argument
//! file and an option of the command line.

use std::fmt;

use super::RecordType;

/// A type of the language, as far as the runtime reads values of it.
#[derive(Clone, Debug, PartialEq)]
pub enum Type {
    /// `any`.
    Any,
    /// `bool`.
    Bool,
    /// `int`.
    Int,
    /// `float`.
    Float,
    /// `duration`.
    Duration,
    /// `datetime`.
    Datetime,
    /// `string`.
    String,
    /// `bytes`.
    Bytes,
    /// `T?`: `null` or a value of `T`.
    Nullable(Box<Type>),
    /// `list[T]`.
    List(Box<Type>),
    /// `map[T]`: a map from strings to values of `T`.
    Map(Box<Type>),
    /// A record type, with the type of each field in its order.
    Record(&'static RecordType, Vec<Type>),
}

impl Type {
    /// Parses a type in the grammar of the language: a scalar name,
    /// `list[T]`, `map[T]`, or `T?`. Record types have no text here. Returns
    /// `None` for a type that this runtime cannot read.
    pub fn parse(text: &str) -> Option<Type> {
        if let Some(inner) = text.strip_suffix('?') {
            let inner = Type::parse(inner)?;
            if matches!(inner, Type::Nullable(_) | Type::Any) {
                return None;
            }
            return Some(Type::Nullable(Box::new(inner)));
        }
        if let Some(inner) = text.strip_prefix("list[").and_then(|t| t.strip_suffix(']')) {
            return Some(Type::List(Box::new(Type::parse(inner)?)));
        }
        if let Some(inner) = text.strip_prefix("map[").and_then(|t| t.strip_suffix(']')) {
            return Some(Type::Map(Box::new(Type::parse(inner)?)));
        }
        Some(match text {
            "any" => Type::Any,
            "bool" => Type::Bool,
            "int" => Type::Int,
            "float" => Type::Float,
            "duration" => Type::Duration,
            "datetime" => Type::Datetime,
            "string" => Type::String,
            "bytes" => Type::Bytes,
            _ => return None,
        })
    }

    /// Whether `null` is a value of the type.
    pub fn accepts_null(&self) -> bool {
        matches!(self, Type::Nullable(_) | Type::Any)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Any => f.write_str("any"),
            Type::Bool => f.write_str("bool"),
            Type::Int => f.write_str("int"),
            Type::Float => f.write_str("float"),
            Type::Duration => f.write_str("duration"),
            Type::Datetime => f.write_str("datetime"),
            Type::String => f.write_str("string"),
            Type::Bytes => f.write_str("bytes"),
            Type::Nullable(t) => write!(f, "{t}?"),
            Type::List(t) => write!(f, "list[{t}]"),
            Type::Map(t) => write!(f, "map[{t}]"),
            Type::Record(r, _) => f.write_str(r.name()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_display() {
        let rows = [
            ("int", true),
            ("string?", true),
            ("list[bool]", true),
            ("list[list[int?]]?", true),
            ("any", true),
            ("duration", true),
            ("float", true),
            ("datetime?", true),
            ("bytes", true),
            ("map[string]", true),
            ("list[map[any]]?", true),
            ("map[list[float?]]", true),
            ("int??", false),
            ("any?", false),
            ("list[int", false),
            ("map[]", false),
            ("map(string)", false),
            ("", false),
        ];
        for (text, ok) in rows {
            let parsed = Type::parse(text);
            assert_eq!(parsed.is_some(), ok, "{text}");
            if let Some(t) = parsed {
                assert_eq!(t.to_string(), text);
            }
        }
    }
}

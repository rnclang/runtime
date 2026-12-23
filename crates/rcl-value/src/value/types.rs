//! Descriptions of types, for reading values from data and from a command
//! line.
//!
//! The runtime uses types to decode values and to check a field name
//! computed at run time, including on an empty list passed to `sortBy`.

use std::fmt;

use super::{RecordType, Value, format_duration};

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
    /// A record type, with each field in its order.
    Record(&'static RecordType, Vec<Field>),
}

/// A field of a record type, including its rule for missing data.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    /// The type of the field.
    pub ty: Type,
    /// Whether the field is optional, `name?: T`, so that a record can lack
    /// it (language.md, section 5.1).
    pub optional: bool,
    /// The checked default. An explicit null in the data blocks it.
    pub default: Option<Value>,
    /// The least value of an `int` or a `duration`, in nanoseconds for a
    /// duration (contracts/README.md, section "Types").
    pub minimum: Option<i64>,
    /// The greatest value of an `int` or a `duration`.
    pub maximum: Option<i64>,
}

impl Field {
    /// Whether a value of the type of the field is within its limits.
    pub(crate) fn admits(&self, value: &Value) -> bool {
        let number = value.as_int().or_else(|| value.as_duration());
        number.is_none_or(|n| {
            self.minimum.is_none_or(|min| n >= min) && self.maximum.is_none_or(|max| n <= max)
        })
    }

    /// The type with the limits, for a message.
    pub(crate) fn expected(&self) -> String {
        let limit = |n| match self.ty {
            Type::Duration => format_duration(n),
            Type::Nullable(ref ty) if **ty == Type::Duration => format_duration(n),
            _ => n.to_string(),
        };
        let ty = &self.ty;
        match (self.minimum, self.maximum) {
            (Some(min), Some(max)) => format!("{ty} from {} to {}", limit(min), limit(max)),
            (Some(min), None) => format!("{ty} of at least {}", limit(min)),
            (None, Some(max)) => format!("{ty} of at most {}", limit(max)),
            (None, None) => ty.to_string(),
        }
    }
}

/// A field that is not optional.
impl From<Type> for Field {
    fn from(ty: Type) -> Field {
        Field {
            ty,
            optional: false,
            default: None,
            minimum: None,
            maximum: None,
        }
    }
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

    /// Whether the type is ordered (language.md, section 4.8): `int`,
    /// `float`, `string`, `duration` or `datetime`. A nullable type is not.
    pub fn is_ordered(&self) -> bool {
        matches!(
            self,
            Type::Int | Type::Float | Type::String | Type::Duration | Type::Datetime
        )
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

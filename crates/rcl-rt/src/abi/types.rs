//! Structural type descriptions used by parameter binding and generic functions.

use super::tables::{items, text};
use crate::Kind;
use crate::ops::{Shape, TestType};
use crate::value::{Field, RecordType, Type, notation};

crate::table! {
    /// A node of the checked type of a value.
    pub struct RclType as rcl_type {
        /// The tag from [`TYPE_KINDS`].
        pub kind: usize,
        /// The inner type of a list, map or nullable value.
        optional inner: *const RclType,
        /// The name and field names of a record.
        optional record: *const RecordType,
        /// One member for each field of the record, in the same order.
        optional members: *const RclMember,
    }
}

crate::table! {
    /// The binding rules of one record field.
    pub struct RclMember as rcl_member {
        /// The field type.
        pub ty: *const RclType,
        /// One for an optional field, zero for a required field or a field with a default.
        pub optional: usize,
        /// The UTF-8 bytes of a constant default in the typed value notation.
        optional default_value: *const u8,
        /// The number of bytes of the default.
        optional default_len: usize,
        /// The least value of an `int`, or of a `duration` in nanoseconds.
        /// A pointer and not the number, because zero is a limit too.
        optional minimum: *const i64,
        /// The greatest value.
        optional maximum: *const i64,
    }
}

// The same names and numbers drive the decoder, abi.json and
// docs/abi-reference.md.
macro_rules! kinds {
    ($($tag:ident = $n:literal as $key:literal),+ $(,)?) => {
        $(const $tag: usize = $n;)+
        /// Type tags by name. A compiler reads these from `abi.json`.
        pub const TYPE_KINDS: &[(&str, usize)] = &[$(($key, $tag)),+];
    };
}

kinds! {
    ANY = 0 as "any",
    NULLABLE = 1 as "nullable",
    BOOL = 2 as "bool",
    INT = 3 as "int",
    FLOAT = 4 as "float",
    DURATION = 5 as "duration",
    DATETIME = 6 as "datetime",
    STRING = 7 as "string",
    BYTES = 8 as "bytes",
    LIST = 9 as "list",
    MAP = 10 as "map",
    RECORD = 11 as "record",
}

// The constructor establishes the pointer invariants. Each child inherits
// the descriptor lifetime. A type test never reads field defaults.
#[derive(Clone, Copy)]
struct Predicate<'a>(&'a RclType);

/// Borrow a checked type graph without expanding shared children.
///
/// # Safety
///
/// The complete acyclic graph must remain valid for the lifetime of
/// `row`. Record layouts and their names must have static storage.
pub(super) unsafe fn predicate(row: &RclType) -> impl TestType + '_ {
    Predicate(row)
}

impl TestType for Predicate<'_> {
    fn shape(self) -> Option<Shape<Self>> {
        Some(match self.0.kind {
            ANY => Shape::Any,
            BOOL => Shape::Exact(Kind::Bool),
            INT => Shape::Exact(Kind::Int),
            FLOAT => Shape::Exact(Kind::Float),
            DURATION => Shape::Exact(Kind::Duration),
            DATETIME => Shape::Exact(Kind::Datetime),
            STRING => Shape::Exact(Kind::String),
            BYTES => Shape::Exact(Kind::Bytes),
            LIST | MAP | NULLABLE => {
                // SAFETY: these descriptor kinds have a live inner node.
                let inner = Self(unsafe { &*self.0.inner });
                match self.0.kind {
                    LIST => Shape::List(inner),
                    MAP => Shape::Map(inner),
                    _ => Shape::Nullable(inner),
                }
            }
            // SAFETY: the constructor requires a static layout for each record.
            RECORD => Shape::Record(unsafe { &*self.0.record }),
            _ => return None,
        })
    }

    fn member(self, index: usize) -> Option<(Self, bool)> {
        let Shape::Record(layout) = self.shape()? else {
            return None;
        };
        // SAFETY: the record has one rule per field in declaration order.
        let rows = unsafe { items(self.0.members, layout.len()) };
        let row = rows.get(index)?;
        // SAFETY: each member points into the same checked graph.
        Some((Self(unsafe { &*row.ty }), row.optional != 0))
    }
}

/// The compiler emits finite types. Only a record's name and field names
/// are borrowed by the decoded type. The other descriptions are copied.
///
/// # Safety
///
/// `row` and all children must be valid descriptions of checked, acyclic
/// types. Record names and constant data must live for the whole program.
pub(super) unsafe fn decode(row: *const RclType) -> Type {
    // SAFETY: the module supplies a complete row for each type.
    let row = unsafe { &*row };
    match row.kind {
        ANY => Type::Any,
        BOOL => Type::Bool,
        INT => Type::Int,
        FLOAT => Type::Float,
        DURATION => Type::Duration,
        DATETIME => Type::Datetime,
        STRING => Type::String,
        BYTES => Type::Bytes,
        LIST | MAP | NULLABLE => {
            // SAFETY: these kinds have an inner type.
            let inner = Box::new(unsafe { decode(row.inner) });
            match row.kind {
                LIST => Type::List(inner),
                MAP => Type::Map(inner),
                _ => Type::Nullable(inner),
            }
        }
        RECORD => {
            // SAFETY: a record points to a static type and has one rule per field.
            let record = unsafe { &*row.record };
            // SAFETY: the rows follow the field order of this record.
            let rows = unsafe { items(row.members, record.len()) };
            let mut fields = Vec::with_capacity(rows.len());
            for member in rows {
                // SAFETY: each member points to its checked type.
                let ty = unsafe { decode(member.ty) };
                // SAFETY: defaults are constant UTF-8 or absent.
                let default = unsafe { text(member.default_value, member.default_len) }
                    .map(|s| notation::read(s, &ty).expect("a checked constant field default"));
                fields.push(Field {
                    ty,
                    optional: member.optional != 0,
                    default,
                    // SAFETY: a limit is a constant or absent.
                    minimum: unsafe { member.minimum.as_ref() }.copied(),
                    // SAFETY: as above.
                    maximum: unsafe { member.maximum.as_ref() }.copied(),
                });
            }
            Type::Record(record, fields)
        }
        kind => panic!("unknown type kind {kind}"),
    }
}

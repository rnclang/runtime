//! Values of Runcil.
//!
//! A value is 16 bytes: a tag word and a payload word
//! (design/architecture.md, section 5.2). Generated code treats a value as
//! opaque, except that it may write the immediate kinds itself.
//!
//! | Tag | Kind | Payload |
//! |---|---|---|
//! | 0 | Missing | |
//! | 1 | Null | |
//! | 2 | `bool` | 0 or 1 |
//! | 3 | `int` | The integer |
//! | 4 | `float` | The bits of the double |
//! | 5 | `duration` | Nanoseconds |
//! | 6 | `datetime` | Seconds since 1970; the nanoseconds stand in the tag word |
//! | 7 | `string` | A pointer |
//! | 8 | `bytes` | A pointer |
//! | 9 | List | A pointer |
//! | 10 | Map | A pointer |
//! | 11 | Record, also a result | A pointer |
//! | 12 | Stream | A pointer |
//! | 13 | Unknown, in a dry run | |
//! | 14 | Not kept, in a resumed run | |
//!
//! The low byte of the tag word is the tag. Bit 8 marks a string or binary
//! value in static storage. Its payload points to the bytes and bits 16 to
//! 63 of the tag word hold the length. It needs no allocation or reference
//! count. Other pointers refer to immutable objects with reference counts,
//! so values can be shared between threads without a lock.
//!
//! A `float` is finite and never negative zero. A `datetime` holds the
//! nanoseconds of its second, 0 to 999,999,999, in bits 32 to 63 of the tag
//! word; its instant is in the range of values.md, section 6. A map is an
//! array of keys and values, sorted by key (module `map`).
//!
//! A stream is a reference to a file on a machine (module `stream`). It
//! holds no byte of the file.

pub mod base64;
mod datetime;
mod duration;
pub mod json;
mod map;
pub mod notation;
mod number;
mod record;
mod stream;
mod types;

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use datetime::datetime_in_range;
pub use datetime::{MAX_DATETIME_SECS, MIN_DATETIME_SECS, format_datetime, parse_datetime};
pub use duration::{format_duration, parse_duration};
pub use map::Map;
pub use number::{format_float, parse_float, parse_int};
pub use record::{Record, RecordType, StrRef};
pub use stream::Stream;
pub use types::{Field, Type};

/// The kind of a value: the low byte of its tag word.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    /// A missing value.
    Missing = 0,
    /// `null`.
    Null = 1,
    /// `bool`.
    Bool = 2,
    /// `int`.
    Int = 3,
    /// `float`.
    Float = 4,
    /// `duration`.
    Duration = 5,
    /// `datetime`.
    Datetime = 6,
    /// `string`.
    String = 7,
    /// `bytes`.
    Bytes = 8,
    /// A list.
    List = 9,
    /// A map.
    Map = 10,
    /// A record, also the result of an operation.
    Record = 11,
    /// A stream.
    Stream = 12,
    /// A value that is not known in a dry run.
    Unknown = 13,
    /// A value that the record of a resumed run does not hold.
    NotKept = 14,
}

impl Kind {
    /// The kind of a tag, or `None` for a tag that no kind has.
    pub fn from_tag(tag: u8) -> Option<Kind> {
        Some(match tag {
            0 => Kind::Missing,
            1 => Kind::Null,
            2 => Kind::Bool,
            3 => Kind::Int,
            4 => Kind::Float,
            5 => Kind::Duration,
            6 => Kind::Datetime,
            7 => Kind::String,
            8 => Kind::Bytes,
            9 => Kind::List,
            10 => Kind::Map,
            11 => Kind::Record,
            12 => Kind::Stream,
            13 => Kind::Unknown,
            14 => Kind::NotKept,
            _ => return None,
        })
    }
}

const KIND_MASK: u64 = 0xff;
const STATIC: u64 = 1 << 8;
const LEN_SHIFT: u32 = 16;
const MAX_STATIC_LEN: usize = (1 << 48) - 1;
const NANOS_SHIFT: u32 = 32;

/// The object behind a record value.
struct RecordObj {
    ty: &'static RecordType,
    fields: Box<[Value]>,
}

/// A value of Runcil. See the module documentation for its layout.
///
/// `Clone` counts a reference and `Drop` releases one. A value never changes
/// after it is made.
#[repr(C)]
pub struct Value {
    tag: u64,
    payload: u64,
}

// SAFETY: a value is either an immediate, a pointer to static memory that
// never changes, or a counted pointer to an object that never changes after
// it is made. The count is atomic (`Arc`). So a value can move to another
// thread and be shared between threads.
unsafe impl Send for Value {}
// SAFETY: see `Send`. Nothing in a value can be changed through `&Value`.
unsafe impl Sync for Value {}

/// Identity of a shared container, valid only while its allocation is live.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ContainerId<'a>(u64, std::marker::PhantomData<&'a Value>);

impl Value {
    /// A missing value. All bits are zero, so zeroed memory is Missing.
    pub const MISSING: Value = Value { tag: 0, payload: 0 };
    /// `null`.
    pub const NULL: Value = Value::immediate(Kind::Null, 0);
    /// `true`.
    pub const TRUE: Value = Value::immediate(Kind::Bool, 1);
    /// `false`.
    pub const FALSE: Value = Value::immediate(Kind::Bool, 0);
    /// A value that is not known in a dry run.
    pub const UNKNOWN: Value = Value::immediate(Kind::Unknown, 0);
    /// A value that the record of a resumed run does not hold.
    pub const NOT_KEPT: Value = Value::immediate(Kind::NotKept, 0);

    const fn immediate(kind: Kind, payload: u64) -> Value {
        Value {
            tag: kind as u64,
            payload,
        }
    }

    /// A `bool`.
    pub const fn bool(b: bool) -> Value {
        Value::immediate(Kind::Bool, b as u64)
    }

    /// An `int`.
    pub const fn int(n: i64) -> Value {
        Value::immediate(Kind::Int, n as u64)
    }

    /// A `duration` of `nanos` nanoseconds.
    pub const fn duration(nanos: i64) -> Value {
        Value::immediate(Kind::Duration, nanos as u64)
    }

    /// A `float`. Negative zero becomes zero. Returns `None` for NaN and
    /// for an infinity, which are not floats of the language.
    pub fn float(x: f64) -> Option<Value> {
        if !x.is_finite() {
            return None;
        }
        let x = if x == 0.0 { 0.0 } else { x };
        Some(Value::immediate(Kind::Float, x.to_bits()))
    }

    /// A `datetime`: `secs` seconds since 1970-01-01T00:00:00Z and `nanos`
    /// nanoseconds. Returns `None` if the instant is outside the range of
    /// `datetime` or `nanos` is not below 1,000,000,000.
    pub fn datetime(secs: i64, nanos: u32) -> Option<Value> {
        datetime_in_range(secs, nanos).then_some(Value {
            tag: Kind::Datetime as u64 | (u64::from(nanos) << NANOS_SHIFT),
            payload: secs as u64,
        })
    }

    /// A string whose bytes stay where they are. It allocates nothing and is
    /// not counted.
    pub fn from_static(s: &'static str) -> Value {
        // SAFETY: `s` is valid UTF-8 and lives for the whole program.
        unsafe { Value::from_static_bytes(s.as_ptr(), s.len()) }
    }

    /// A string that points to `len` bytes at `ptr` and copies nothing.
    ///
    /// # Safety
    ///
    /// The bytes must be valid UTF-8, must not change, and must stay valid
    /// while any copy of the value exists. Constants of a generated module and
    /// `'static` strings meet this.
    pub unsafe fn from_static_bytes(ptr: *const u8, len: usize) -> Value {
        // SAFETY: the caller guarantees valid UTF-8 for all copies.
        unsafe { Self::constant(Kind::String, ptr, len) }
    }

    /// Borrow a binary constant. Embedded zeroes and non-UTF-8 bytes
    /// retain their values.
    pub fn static_binary(bytes: &'static [u8]) -> Value {
        // SAFETY: the shared slice is valid for the entire program.
        unsafe { Self::constant(Kind::Bytes, bytes.as_ptr(), bytes.len()) }
    }

    // SAFETY: the caller guarantees a String or Bytes tag, a valid
    // immutable slice for all copies, and UTF-8 for String.
    unsafe fn constant(kind: Kind, ptr: *const u8, len: usize) -> Value {
        assert!(len <= MAX_STATIC_LEN, "a static value is too long");
        Value {
            tag: kind as u64 | STATIC | ((len as u64) << LEN_SHIFT),
            payload: ptr.expose_provenance() as u64,
        }
    }

    /// A string, copied from `s`. The empty string allocates nothing.
    pub fn str(s: &str) -> Value {
        if s.is_empty() {
            return Value::from_static("");
        }
        Value::string(s.to_owned())
    }

    /// A string that takes `s`. The empty string allocates nothing.
    pub fn string(s: String) -> Value {
        if s.is_empty() {
            return Value::from_static("");
        }
        Value::shared(Arc::new(s))
    }

    /// A string that shares `s` with its other owners.
    pub fn shared(s: Arc<String>) -> Value {
        if s.is_empty() {
            return Value::from_static("");
        }
        Value::heap(Kind::String, Arc::into_raw(s))
    }

    /// A `bytes` value that takes `bytes`.
    pub fn bytes(bytes: Vec<u8>) -> Value {
        Value::heap(Kind::Bytes, Arc::into_raw(Arc::new(bytes)))
    }

    /// A list of `items`.
    pub fn list(items: Vec<Value>) -> Value {
        Value::heap(Kind::List, Arc::into_raw(Arc::new(items)))
    }

    /// A map of `entries`, each a key and a value. The entries can come in
    /// any order; the map sorts them by key. If a key occurs twice, the
    /// result is that key as the error.
    ///
    /// # Panics
    ///
    /// If a key is not a string.
    pub fn map(mut entries: Vec<(Value, Value)>) -> Result<Value, Value> {
        for (k, _) in &entries {
            assert_eq!(k.kind(), Kind::String, "a key of a map is a string");
        }
        entries.sort_by(|(a, _), (b, _)| map::key(a).cmp(map::key(b)));
        if let Some(pair) = entries
            .windows(2)
            .find(|pair| map::key(&pair[0].0) == map::key(&pair[1].0))
        {
            return Err(pair[0].0.clone());
        }
        Ok(Value::heap(Kind::Map, Arc::into_raw(Arc::new(entries))))
    }

    /// A record of the type `ty`. `fields` holds one value for each field of
    /// the type, in its order; a field that is absent is Missing.
    ///
    /// # Panics
    ///
    /// If the number of values differs from the number of fields.
    pub fn record(ty: &'static RecordType, fields: Vec<Value>) -> Value {
        assert_eq!(
            fields.len(),
            ty.len(),
            "a record of the type {} needs {} fields",
            ty.name(),
            ty.len()
        );
        let obj = RecordObj {
            ty,
            fields: fields.into_boxed_slice(),
        };
        Value::heap(Kind::Record, Arc::into_raw(Arc::new(obj)))
    }

    /// A stream.
    pub fn stream(stream: Stream) -> Value {
        Value::heap(Kind::Stream, Arc::into_raw(Arc::new(stream)))
    }

    fn heap<T>(kind: Kind, ptr: *const T) -> Value {
        Value {
            tag: kind as u64,
            payload: ptr.expose_provenance() as u64,
        }
    }

    /// The kind of the value.
    ///
    /// # Panics
    ///
    /// If the tag is not a tag of the table. Only generated code that breaks
    /// the interface can write such a tag.
    pub fn kind(&self) -> Kind {
        match Kind::from_tag((self.tag & KIND_MASK) as u8) {
            Some(kind) => kind,
            None => panic!(
                "a value has the tag {}, which no kind has",
                self.tag & KIND_MASK
            ),
        }
    }

    /// Whether the value is Missing.
    pub fn is_missing(&self) -> bool {
        self.kind() == Kind::Missing
    }

    /// Whether the value is `null`.
    pub fn is_null(&self) -> bool {
        self.kind() == Kind::Null
    }

    /// Whether all of the value is known: neither the value nor an element,
    /// an entry or a field inside it is Unknown.
    pub fn is_known(&self) -> bool {
        self.is_known_beside(&mut BTreeSet::new())
    }

    /// `seen` holds the lists, maps and records that were looked at. Values
    /// share them, so the same one can be inside a value many times. The
    /// search ends at the first Unknown, so a second look finds nothing.
    fn is_known_beside(&self, seen: &mut BTreeSet<u64>) -> bool {
        let kind = self.kind();
        if matches!(kind, Kind::List | Kind::Map | Kind::Record) && !seen.insert(self.payload) {
            return true;
        }
        match kind {
            Kind::Unknown => false,
            Kind::List => self
                .as_list()
                .unwrap_or_default()
                .iter()
                .all(|v| v.is_known_beside(seen)),
            Kind::Map => self
                .as_map()
                .is_none_or(|m| m.iter().all(|(_, v)| v.is_known_beside(seen))),
            Kind::Record => self
                .as_record()
                .is_none_or(|r| r.fields().iter().all(|v| v.is_known_beside(seen))),
            _ => true,
        }
    }

    /// The truth value of a `bool`.
    pub fn as_bool(&self) -> Option<bool> {
        (self.kind() == Kind::Bool).then_some(self.payload != 0)
    }

    /// The number of an `int`.
    pub fn as_int(&self) -> Option<i64> {
        (self.kind() == Kind::Int).then_some(self.payload as i64)
    }

    /// The nanoseconds of a `duration`.
    pub fn as_duration(&self) -> Option<i64> {
        (self.kind() == Kind::Duration).then_some(self.payload as i64)
    }

    /// The number of a `float`.
    pub fn as_float(&self) -> Option<f64> {
        (self.kind() == Kind::Float).then(|| f64::from_bits(self.payload))
    }

    /// The seconds since 1970-01-01T00:00:00Z and the nanoseconds of a
    /// `datetime`.
    pub fn as_datetime(&self) -> Option<(i64, u32)> {
        (self.kind() == Kind::Datetime)
            .then_some((self.payload as i64, (self.tag >> NANOS_SHIFT) as u32))
    }

    /// The text of a `string`.
    pub fn as_str(&self) -> Option<&str> {
        if self.kind() != Kind::String {
            return None;
        }
        if self.tag & STATIC != 0 {
            let len = (self.tag >> LEN_SHIFT) as usize;
            let ptr = std::ptr::with_exposed_provenance::<u8>(self.payload as usize);
            // SAFETY: a static string was made by `from_static_bytes`, whose
            // caller promised valid UTF-8 that outlives every copy.
            return Some(unsafe {
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len))
            });
        }
        // SAFETY: a string without the static bit points to a `String` made
        // by `Value::string`, and this value holds a count of it.
        Some(unsafe { &*self.ptr::<String>() })
    }

    /// The octets of a `bytes` value.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if self.kind() != Kind::Bytes {
            return None;
        }
        if self.tag & STATIC != 0 {
            let len = (self.tag >> LEN_SHIFT) as usize;
            let ptr = std::ptr::with_exposed_provenance::<u8>(self.payload as usize);
            // SAFETY: static_binary stored a slice valid for the whole program.
            return Some(unsafe { std::slice::from_raw_parts(ptr, len) });
        }
        // SAFETY: a counted `bytes` value points to a `Vec<u8>` made by
        // `Value::bytes`, and this value holds a count of it.
        Some(unsafe { &*self.ptr::<Vec<u8>>() })
    }

    /// The elements of a list.
    pub fn as_list(&self) -> Option<&[Value]> {
        if self.kind() != Kind::List {
            return None;
        }
        // SAFETY: a list points to a `Vec<Value>` made by `Value::list`, and
        // this value holds a count of it.
        Some(unsafe { &*self.ptr::<Vec<Value>>() })
    }

    /// The entries of a map.
    pub fn as_map(&self) -> Option<Map<'_>> {
        if self.kind() != Kind::Map {
            return None;
        }
        // SAFETY: a map points to a `Vec<(Value, Value)>` made by
        // `Value::map`, and this value holds a count of it.
        Some(Map::new(unsafe { &*self.ptr::<Vec<(Value, Value)>>() }))
    }

    /// The fields of a record.
    pub fn as_record(&self) -> Option<Record<'_>> {
        if self.kind() != Kind::Record {
            return None;
        }
        // SAFETY: a record points to a `RecordObj` made by `Value::record`,
        // and this value holds a count of it.
        let obj = unsafe { &*self.ptr::<RecordObj>() };
        Some(Record::new(obj.ty, &obj.fields))
    }

    /// The file that a stream refers to.
    pub fn as_stream(&self) -> Option<&Stream> {
        if self.kind() != Kind::Stream {
            return None;
        }
        // SAFETY: a stream points to a `Stream` made by `Value::stream`, and
        // this value holds a count of it.
        Some(unsafe { &*self.ptr::<Stream>() })
    }

    /// Lists, maps and records each own a nonempty Arc allocation, even
    /// when the array inside is empty. Clones have the same address.
    pub(crate) fn container_id(&self) -> Option<ContainerId<'_>> {
        matches!(self.kind(), Kind::List | Kind::Map | Kind::Record)
            .then_some(ContainerId(self.payload, std::marker::PhantomData))
    }

    fn ptr<T>(&self) -> *const T {
        std::ptr::with_exposed_provenance::<T>(self.payload as usize)
    }

    /// Whether the value holds a count of an object.
    fn counted(&self) -> bool {
        match self.kind() {
            Kind::String | Kind::Bytes => self.tag & STATIC == 0,
            Kind::List | Kind::Map | Kind::Record | Kind::Stream => true,
            _ => false,
        }
    }
}

impl Clone for Value {
    fn clone(&self) -> Value {
        if self.counted() {
            // SAFETY: a counted value points to an object made by
            // `Arc::into_raw` of the type that its kind names, and holds one
            // count, so the object is alive. The new value takes a count.
            unsafe {
                match self.kind() {
                    Kind::String => Arc::increment_strong_count(self.ptr::<String>()),
                    Kind::Bytes => Arc::increment_strong_count(self.ptr::<Vec<u8>>()),
                    Kind::List => Arc::increment_strong_count(self.ptr::<Vec<Value>>()),
                    Kind::Map => Arc::increment_strong_count(self.ptr::<Vec<(Value, Value)>>()),
                    Kind::Record => Arc::increment_strong_count(self.ptr::<RecordObj>()),
                    Kind::Stream => Arc::increment_strong_count(self.ptr::<Stream>()),
                    _ => unreachable!(),
                }
            }
        }
        Value {
            tag: self.tag,
            payload: self.payload,
        }
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        if self.counted() {
            // SAFETY: as in `clone`. This value gives back its own count.
            unsafe {
                match self.kind() {
                    Kind::String => Arc::decrement_strong_count(self.ptr::<String>()),
                    Kind::Bytes => Arc::decrement_strong_count(self.ptr::<Vec<u8>>()),
                    Kind::List => Arc::decrement_strong_count(self.ptr::<Vec<Value>>()),
                    Kind::Map => Arc::decrement_strong_count(self.ptr::<Vec<(Value, Value)>>()),
                    Kind::Record => Arc::decrement_strong_count(self.ptr::<RecordObj>()),
                    Kind::Stream => Arc::decrement_strong_count(self.ptr::<Stream>()),
                    _ => unreachable!(),
                }
            }
        }
    }
}

impl Default for Value {
    fn default() -> Value {
        Value::MISSING
    }
}

/// Equality of the language (spec/language.md): two values of the same kind
/// with the same content. Strings compare their code points, bytes their
/// octets, lists their elements, maps their entries, records their fields by
/// name. A missing field equals a missing field and nothing else. Floats
/// have no NaN and no negative zero, so equal floats have equal bits; a
/// `datetime` keeps its nanoseconds in the tag word, which is compared too.
/// The language compares no streams; here a stream equals its own copies.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        if self.kind() != other.kind() {
            return false;
        }
        match self.kind() {
            Kind::String => self.as_str() == other.as_str(),
            Kind::Bytes => self.as_bytes() == other.as_bytes(),
            Kind::List => self.as_list() == other.as_list(),
            Kind::Map => self.as_map().map(|m| m.entries()) == other.as_map().map(|m| m.entries()),
            Kind::Record => {
                let (Some(a), Some(b)) = (self.as_record(), other.as_record()) else {
                    return false;
                };
                a == b
            }
            _ => self.tag == other.tag && self.payload == other.payload,
        }
    }
}

impl Eq for Value {}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&notation::write(self))
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::bool(b)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::int(n)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::str(s)
    }
}

impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::string(s)
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Value {
        Value::list(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_the_table_of_the_interface() {
        let rows = [
            (Value::MISSING, 0),
            (Value::NULL, 1),
            (Value::TRUE, 2),
            (Value::int(-1), 3),
            (Value::float(1.5).unwrap(), 4),
            (Value::duration(5), 5),
            (Value::datetime(0, 5).unwrap(), 6),
            (Value::str("x"), 7),
            (Value::from_static("x"), 7),
            (Value::bytes(vec![1]), 8),
            (Value::list(vec![]), 9),
            (Value::map(vec![]).unwrap(), 10),
            (Value::stream(Stream::new("/a", "", Arc::new(()))), 12),
            (Value::UNKNOWN, 13),
            (Value::NOT_KEPT, 14),
        ];
        for (value, tag) in rows {
            assert_eq!(value.tag & KIND_MASK, tag, "{value:?}");
        }
        assert_eq!(Value::int(-1).payload, u64::MAX);
        assert_eq!(Value::TRUE.payload, 1);
        assert_eq!(Value::float(1.5).unwrap().payload, 1.5f64.to_bits());
    }

    #[test]
    fn a_datetime_keeps_seconds_in_the_payload_and_nanoseconds_in_the_tag() {
        let v = Value::datetime(-1, 999_999_999).unwrap();
        assert_eq!(v.payload, u64::MAX);
        assert_eq!(v.tag, 6 | (999_999_999 << 32));
        assert!(!v.counted());
    }

    #[test]
    fn a_static_string_keeps_its_pointer_and_length() {
        let text: &'static str = "hello";
        let v = Value::from_static(text);
        assert_eq!(v.tag >> LEN_SHIFT, 5);
        assert_eq!(v.payload as usize, text.as_ptr() as usize);
        assert!(!v.counted());
    }
}

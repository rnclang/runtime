//! Records and the descriptions of their types.
//!
//! A record holds its fields by index, in the order of its type. The checker
//! turns every field name into an index. A record points to the description
//! of its type, which gives the names of the fields for JSON and for events.
//! A generated module holds such descriptions as constants, so their layout
//! is fixed: every field has the size of a pointer.

use std::fmt;

use super::Value;

crate::table! {
    @declare(pub(self))
    /// A piece of UTF-8 text that is never freed. A generated module
    /// uses this layout for the name of each record field.
    #[derive(Clone, Copy)]
    pub struct StrRef as rcl_field {
        required ptr: *const u8,
        required len: usize,
    }
}

// SAFETY: a `StrRef` points to text that never changes and is never freed,
// as its constructors require. Reading it from any thread is safe.
unsafe impl Send for StrRef {}
// SAFETY: see `Send`.
unsafe impl Sync for StrRef {}

impl StrRef {
    /// Text of the program.
    pub const fn new(s: &'static str) -> StrRef {
        StrRef {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Text at `ptr` with `len` bytes.
    ///
    /// # Safety
    ///
    /// The bytes must be valid UTF-8, must not change and must never be
    /// freed. A constant of a generated module meets this.
    pub const unsafe fn from_raw(ptr: *const u8, len: usize) -> StrRef {
        StrRef { ptr, len }
    }

    /// The text.
    pub fn as_str(&self) -> &'static str {
        if self.len == 0 {
            return "";
        }
        // SAFETY: the constructors guarantee valid UTF-8 that is never freed.
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.ptr, self.len)) }
    }
}

impl fmt::Debug for StrRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

crate::table! {
    @declare(pub(self))
    /// The name of a record type and the names of its fields in order.
    pub struct RecordType as rcl_record {
        required name: *const u8,
        required name_len: usize,
        required fields: *const StrRef,
        required count: usize,
    }
}

// SAFETY: a `RecordType` holds only pointers to text and to an array that
// never change and are never freed, as its constructors require.
unsafe impl Send for RecordType {}
// SAFETY: see `Send`.
unsafe impl Sync for RecordType {}

impl RecordType {
    /// A record type of the program.
    pub const fn new(name: &'static str, fields: &'static [StrRef]) -> RecordType {
        RecordType {
            name: name.as_ptr(),
            name_len: name.len(),
            fields: fields.as_ptr(),
            count: fields.len(),
        }
    }

    /// A record type built at run time, for example by a test that
    /// supplies a plan. It is never freed.
    pub fn leak(name: &str, fields: &[&str]) -> &'static RecordType {
        let name: &'static str = Box::leak(name.into());
        let fields: Vec<StrRef> = fields
            .iter()
            .map(|f| StrRef::new(Box::leak((*f).into())))
            .collect();
        let fields: &'static [StrRef] = Box::leak(fields.into_boxed_slice());
        Box::leak(Box::new(RecordType::new(name, fields)))
    }

    /// The name of the type, for messages.
    pub fn name(&self) -> &'static str {
        StrRef {
            ptr: self.name,
            len: self.name_len,
        }
        .as_str()
    }

    /// The names of the fields, in their order.
    pub fn fields(&self) -> &'static [StrRef] {
        if self.count == 0 {
            return &[];
        }
        // SAFETY: the constructors take a `'static` array of `count` names.
        unsafe { std::slice::from_raw_parts(self.fields, self.count) }
    }

    /// The number of fields.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether the type has no field.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The index of the field `name`.
    pub fn index(&self, name: &str) -> Option<usize> {
        self.fields().iter().position(|f| f.as_str() == name)
    }
}

/// Two descriptions are equal when they have the same name and the same
/// fields in the same order.
impl PartialEq for RecordType {
    fn eq(&self, other: &RecordType) -> bool {
        std::ptr::eq(self, other)
            || (self.name() == other.name()
                && self.len() == other.len()
                && self
                    .fields()
                    .iter()
                    .zip(other.fields())
                    .all(|(a, b)| a.as_str() == b.as_str()))
    }
}

impl fmt::Debug for RecordType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordType")
            .field("name", &self.name)
            .field("fields", &self.fields())
            .finish()
    }
}

/// A view of the fields of a record value.
#[derive(Clone, Copy)]
pub struct Record<'a> {
    ty: &'static RecordType,
    fields: &'a [Value],
}

impl<'a> Record<'a> {
    pub(super) fn new(ty: &'static RecordType, fields: &'a [Value]) -> Record<'a> {
        Record { ty, fields }
    }

    /// The type of the record.
    pub fn ty(&self) -> &'static RecordType {
        self.ty
    }

    /// The fields, in the order of the type. An absent field is Missing.
    pub fn fields(&self) -> &'a [Value] {
        self.fields
    }

    /// The field at `index`, or `None` if the type has fewer fields.
    pub fn get(&self, index: usize) -> Option<&'a Value> {
        self.fields.get(index)
    }

    /// The field with the name `name`, or `None` if the type has no such field.
    pub fn field(&self, name: &str) -> Option<&'a Value> {
        self.ty.index(name).map(|i| &self.fields[i])
    }

    /// The names and the values of the fields that are present, in the order
    /// of the type.
    pub fn present(&self) -> impl Iterator<Item = (&'static str, &'a Value)> + '_ {
        self.ty
            .fields()
            .iter()
            .zip(self.fields)
            .filter(|(_, v)| !v.is_missing())
            .map(|(n, v)| (n.as_str(), v))
    }
}

/// Two records are equal when every field is missing in both or present in
/// both with equal values. The order of the fields does not matter.
impl PartialEq for Record<'_> {
    fn eq(&self, other: &Record<'_>) -> bool {
        if std::ptr::eq(self.ty, other.ty) {
            return self.fields == other.fields;
        }
        let mine = self.present().count();
        let theirs = other.present().count();
        mine == theirs
            && self
                .present()
                .all(|(name, v)| other.field(name).is_some_and(|w| w == v))
    }
}

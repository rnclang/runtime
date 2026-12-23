//! Word-sized table layouts shared by records and runtime bindings.

use std::mem::{align_of, size_of};

/// Whether a field type is a word: the size and the alignment of a pointer.
pub const fn is_word<T>() -> bool {
    size_of::<T>() == size_of::<usize>() && align_of::<T>() == align_of::<usize>()
}

/// The name of a field as `abi.json` gives it: a raw identifier such as
/// `r#type` without its prefix, so that a field can have the name of a
/// keyword of Rust.
pub const fn field_name(name: &'static str) -> &'static str {
    match name.as_bytes() {
        [b'r', b'#', ..] => match std::str::from_utf8(name.as_bytes().split_at(2).1) {
            Ok(rest) => rest,
            Err(_) => panic!("a field name is UTF-8"),
        },
        _ => name,
    }
}

/// A table as `abi.json` of a pack describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    /// The name of the table, such as `rcl_step`.
    pub name: &'static str,
    /// The fields, in their order.
    pub fields: &'static [Field],
}

/// A field of a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    /// The name of the field, by which the generator finds it.
    pub name: &'static str,
    /// Whether all bits zero is a valid value of the field, meaning none or
    /// absent. A generator that does not know an optional field leaves it
    /// zero; a required field that it does not know is an error of the
    /// build.
    pub optional: bool,
}

/// Declares a table of the C interface: a `#[repr(C)]` struct whose fields
/// must all be words, with the name of the table after `as`. A field that is
/// not a word is an error of the compilation.
///
/// Every field is public. A field that starts with `optional` instead of
/// `pub` is optional: all bits zero is a valid value of it, meaning none or
/// absent. The constant `TABLE` of the struct describes it for `abi.json`.
///
/// ```
/// rcl_value::table! {
///     /// A table for the example.
///     pub struct Example as rcl_example {
///         /// Always given.
///         pub count: usize,
///         /// Zero for none.
///         optional items: *const u8,
///         /// A field with the name of a keyword of Rust.
///         optional r#type: *const u8,
///     }
/// }
/// assert_eq!(Example::WORDS, 3);
/// assert_eq!(Example::TABLE.name, "rcl_example");
/// assert!(Example::TABLE.fields[1].optional);
/// assert_eq!(Example::TABLE.fields[2].name, "type");
/// ```
#[macro_export]
macro_rules! table {
    (@optional pub) => { false };
    (@optional optional) => { true };
    (@optional required) => { false };
    (
        $(#[$meta:meta])*
        pub struct $name:ident as $table:ident { $($fields:tt)* }
    ) => {
        $crate::table! {
            @declare(pub)
            $(#[$meta])*
            #[derive(Clone, Copy, Debug)]
            pub struct $name as $table { $($fields)* }
        }
    };
    // A type such as RecordType needs private fields to keep safe
    // constructors in charge of the lifetime of the bytes it borrows.
    (
        @declare($visibility:vis)
        $(#[$meta:meta])*
        pub struct $name:ident as $table:ident {
            $( $(#[$fmeta:meta])* $kind:ident $field:ident : $ty:ty, )*
        }
    ) => {
        $(#[$meta])*
        #[repr(C)]
        pub struct $name {
            $( $(#[$fmeta])* $visibility $field: $ty, )*
        }

        impl $name {
            /// The names of the fields that are not words. Always empty:
            /// the compilation fails otherwise.
            pub fn fields_not_words() -> ::std::vec::Vec<&'static str> {
                let mut bad = ::std::vec::Vec::new();
                $( if !$crate::layout::is_word::<$ty>() { bad.push(stringify!($field)); } )*
                bad
            }

            /// The number of words of the table.
            pub const WORDS: usize = Self::TABLE.fields.len();

            /// The table as `abi.json` describes it.
            pub const TABLE: $crate::layout::Table = $crate::layout::Table {
                name: stringify!($table),
                fields: &[$(
                    $crate::layout::Field {
                        name: $crate::layout::field_name(stringify!($field)),
                        optional: $crate::table!(@optional $kind),
                    },
                )*],
            };
        }

        const _: () = {
            $( assert!($crate::layout::is_word::<$ty>(), concat!(stringify!($name), ".", stringify!($field), " is not of pointer size")); )*
            assert!(::core::mem::size_of::<$name>() == $name::WORDS * ::core::mem::size_of::<usize>());
        };
    };
}

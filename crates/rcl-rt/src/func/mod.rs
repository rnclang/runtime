//! The standard functions, one submodule for each group of
//! `functions.yaml`.
//!
//! This part has the strings and the regular expressions (values.md,
//! sections 2 and 14), collections, maps, order, numbers, versions, quoting
//! and encodings (sections 4, 8 and 15), and `default` and `expose` below.
//! It also has what the command line of a scenario needs: reading JSON and
//! YAML documents into values of the types of slice 1 (values.md, sections
//! 12 and 13), and writing a value as JSON. rnclang/runtime#14 adds
//! conversion and the rest of the documents.

pub mod collections;
pub mod document;
pub mod encoding;
pub mod json;
pub mod number;
pub mod order;
pub mod quote;
pub mod regex;
pub mod text;
pub mod version;
pub mod yaml;

use crate::value::Value;

/// `default(value, fallback)`: the value, or the fallback when the value is
/// missing. A `null` stays `null`. The fallback is evaluated only when it
/// is used, and an error of the value is never replaced by it (values.md,
/// section 11.1), so the caller evaluates the value first and passes the
/// fallback as a function.
pub fn default<E>(value: Value, fallback: impl FnOnce() -> Result<Value, E>) -> Result<Value, E> {
    if value.is_missing() {
        fallback()
    } else {
        Ok(value)
    }
}

/// `expose(value)`: the value as it is. Sensitivity is not in a value but a
/// fact of the source (design/architecture.md, section 5.2): the checker
/// gives the result of `expose` the mark of language.md, section 24.4, and
/// the tables of the program carry it.
pub fn expose(value: Value) -> Value {
    value
}

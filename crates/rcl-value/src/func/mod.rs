//! The standard functions, one submodule for each group of
//! `functions.yaml`.
//!
//! These include conversion and documents (values.md, sections 10 to 13).

pub mod checked;
pub mod collections;
pub mod conversion;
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

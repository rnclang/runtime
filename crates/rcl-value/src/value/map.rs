//! Maps: arrays of key and value, sorted by key (values.md, section 8.2).
//!
//! A key is a string value, so a key that is a literal of the scenario is
//! not copied. The keys are sorted by code points, which is the order of
//! their UTF-8 bytes and the order of `str` in Rust. Every traversal of a
//! map therefore goes through its keys in ascending order.

use super::Value;

/// A view of the entries of a map value.
#[derive(Clone, Copy)]
pub struct Map<'a> {
    entries: &'a [(Value, Value)],
}

impl<'a> Map<'a> {
    pub(super) fn new(entries: &'a [(Value, Value)]) -> Map<'a> {
        Map { entries }
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the map has no entry.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries in ascending order of their keys. Each key is a string.
    pub fn entries(&self) -> &'a [(Value, Value)] {
        self.entries
    }

    /// The keys and the values, in ascending order of the keys.
    pub fn iter(&self) -> impl Iterator<Item = (&'a str, &'a Value)> + 'a {
        self.entries.iter().map(|(k, v)| (key(k), v))
    }

    /// The value of the key `name`, or `None` if the map has no such key.
    pub fn get(&self, name: &str) -> Option<&'a Value> {
        self.entries
            .binary_search_by(|(k, _)| key(k).cmp(name))
            .ok()
            .map(|i| &self.entries[i].1)
    }
}

/// The text of a key.
pub(super) fn key(k: &Value) -> &str {
    k.as_str().expect("a key of a map is a string")
}

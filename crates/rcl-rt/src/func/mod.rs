//! The standard functions, one submodule for each group.
//!
//! This part has what the command line of a scenario needs: reading JSON and
//! YAML documents into values of the types of slice 1 (values.md, sections
//! 12 and 13), and writing a value as JSON. rnclang/runtime#12 to #14 add the
//! rest.

pub mod document;
pub mod json;
pub mod yaml;

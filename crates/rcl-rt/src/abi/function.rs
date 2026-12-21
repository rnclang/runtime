//! Direct pack exports for eager standard functions. Each symbol references
//! one adapter so the linker can drop every other function and its data.

#[cfg(test)]
mod tests;

use super::{Cx, RclType, Value, position, slice, store, types};
use crate::func::checked;

macro_rules! descriptor {
    (plain, $types:ident) => {
        None
    };
    (typed, $types:ident) => {{
        // SAFETY: this export requires a single checked type description.
        Some(unsafe { types::decode($types) })
    }};
}

macro_rules! export {
    ($($symbol:literal, $name:ident, $adapter:ident, $mode:ident;)*) => {
        $(
            #[doc = concat!("Call the `", $symbol, "` adapter with checked arguments.")]
            ///
            /// # Safety
            ///
            /// The context must live through the call. Arguments are borrowed,
            /// checked values in parameter order, or null for zero arguments.
            /// A typed call takes one valid type descriptor. The output is a
            /// distinct, initialized value.
            #[cfg_attr(feature = "pack-exports", unsafe(export_name = $symbol))]
            pub unsafe extern "C" fn $name(
                ctx: *mut Cx,
                pos: i32,
                _types: *const RclType,
                args: *const Value,
                count: i64,
                out: *mut Value,
            ) -> i32 {
                let ty = descriptor!($mode, _types);
                // SAFETY: args points to count checked values, or count is zero.
                let values = unsafe { slice(args, count) };
                let result = checked::$adapter(position(pos), values, ty.as_ref());
                // SAFETY: the caller supplies the context and exclusive output.
                unsafe { store(ctx, result, out) }
            }
        )*

        #[cfg(test)]
        const EXPORTS: &[(&str, tests::Export)] = &[$(($symbol, $name),)*];
    };
}

export! {
    // Text
    "rcl_fn_trim", rcl_fn_trim, trim, plain;
    "rcl_fn_lower", rcl_fn_lower, lower, plain;
    "rcl_fn_upper", rcl_fn_upper, upper, plain;
    "rcl_fn_split", rcl_fn_split, split, plain;
    "rcl_fn_join", rcl_fn_join, join, plain;
    "rcl_fn_lines", rcl_fn_lines, lines, plain;
    "rcl_fn_replace", rcl_fn_replace, replace, plain;
    "rcl_fn_startsWith", rcl_fn_starts_with, starts_with, plain;
    "rcl_fn_endsWith", rcl_fn_ends_with, ends_with, plain;
    "rcl_fn_contains", rcl_fn_contains, contains, plain;

    // Regular expressions
    "rcl_fn_regex_matches", rcl_fn_regex_matches, regex_matches, plain;
    "rcl_fn_regex_find", rcl_fn_regex_find, regex_find, plain;
    "rcl_fn_regex_findAll", rcl_fn_regex_find_all, regex_find_all, plain;
    "rcl_fn_regex_replace", rcl_fn_regex_replace, regex_replace, plain;
    "rcl_fn_regex_split", rcl_fn_regex_split, regex_split, plain;
    "rcl_fn_regex_escape", rcl_fn_regex_escape, regex_escape, plain;

    // Collections
    "rcl_fn_len", rcl_fn_len, len, plain;
    "rcl_fn_at", rcl_fn_at, at, plain;
    "rcl_fn_first", rcl_fn_first, first, plain;
    "rcl_fn_last", rcl_fn_last, last, plain;
    "rcl_fn_flatten", rcl_fn_flatten, flatten, plain;
    "rcl_fn_concat", rcl_fn_concat, concat, plain;
    "rcl_fn_unique", rcl_fn_unique, unique, plain;
    "rcl_fn_reverse", rcl_fn_reverse, reverse, plain;
    "rcl_fn_take", rcl_fn_take, take, plain;
    "rcl_fn_drop", rcl_fn_drop, drop, plain;
    "rcl_fn_chunk", rcl_fn_chunk, chunk, plain;
    "rcl_fn_keys", rcl_fn_keys, keys, plain;
    "rcl_fn_values", rcl_fn_values, values, plain;
    "rcl_fn_merge", rcl_fn_merge, merge, plain;
    "rcl_fn_pick", rcl_fn_pick, pick, plain;
    "rcl_fn_omit", rcl_fn_omit, omit, plain;
    "rcl_fn_emptyMap", rcl_fn_empty_map, empty_map, plain;

    // Ordering and numbers
    "rcl_fn_sort", rcl_fn_sort, sort, plain;
    "rcl_fn_sortBy", rcl_fn_sort_by, sort_by, typed;
    "rcl_fn_min", rcl_fn_min, min, plain;
    "rcl_fn_max", rcl_fn_max, max, plain;
    "rcl_fn_floor", rcl_fn_floor, floor, plain;
    "rcl_fn_ceil", rcl_fn_ceil, ceil, plain;
    "rcl_fn_round", rcl_fn_round, round, plain;

    // Conversion and documents
    "rcl_fn_parse", rcl_fn_parse, parse, typed;
    "rcl_fn_convert", rcl_fn_convert, convert, typed;
    "rcl_fn_bind", rcl_fn_bind, bind, typed;
    "rcl_fn_json", rcl_fn_json, json, plain;
    "rcl_fn_yaml", rcl_fn_yaml, yaml, plain;
    "rcl_fn_json_decode", rcl_fn_json_decode, json_decode, typed;
    "rcl_fn_yaml_decode", rcl_fn_yaml_decode, yaml_decode, typed;

    // Quoting and escaping
    "rcl_fn_quote_rcl", rcl_fn_quote_rcl, quote_rcl, plain;
    "rcl_fn_quote_sh", rcl_fn_quote_sh, quote_sh, plain;
    "rcl_fn_escape_html", rcl_fn_escape_html, escape_html, plain;
    "rcl_fn_escape_xml", rcl_fn_escape_xml, escape_xml, plain;
    "rcl_fn_escape_url", rcl_fn_escape_url, escape_url, plain;

    // Version comparison
    "rcl_fn_version_lt", rcl_fn_version_lt, version_lt, plain;
    "rcl_fn_version_le", rcl_fn_version_le, version_le, plain;
    "rcl_fn_version_eq", rcl_fn_version_eq, version_eq, plain;
    "rcl_fn_version_ge", rcl_fn_version_ge, version_ge, plain;
    "rcl_fn_version_gt", rcl_fn_version_gt, version_gt, plain;

    // Encoding and digests
    "rcl_fn_base64_encode", rcl_fn_base64_encode, base64_encode, plain;
    "rcl_fn_base64_decode", rcl_fn_base64_decode, base64_decode, plain;
    "rcl_fn_hex_encode", rcl_fn_hex_encode, hex_encode, plain;
    "rcl_fn_hex_decode", rcl_fn_hex_decode, hex_decode, plain;
    "rcl_fn_sha256", rcl_fn_sha256, sha256, plain;

    // Sensitivity
    "rcl_fn_expose", rcl_fn_expose, expose, plain;
}

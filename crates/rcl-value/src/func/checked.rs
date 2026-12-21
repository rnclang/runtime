//! Adapt checked standard-function calls for the compiler and native code.
//! Each pack export calls only its own adapter. Only the compiler looks up
//! a function by name, so a native program can discard unused functions.

use super::{
    collections, conversion, document::DecodeError, encoding, json, number, order, quote, regex,
    text, version, yaml,
};
use crate::{Code, EvalError, Pos, Value, value::Type};

/// A checked eager call with a source position, arguments in parameter
/// order and, when needed, the target or record element type.
pub type Call = fn(Pos, &[Value], Option<&Type>) -> Result<Value, EvalError>;

fn invalid(pos: Pos) -> EvalError {
    EvalError::new(
        Code::INVALID_ARGUMENT,
        pos,
        "invalid arguments to a standard function",
    )
}

fn string(pos: Pos, value: &Value) -> Result<&str, EvalError> {
    value.as_str().ok_or_else(|| invalid(pos))
}

fn decode_error(pos: Pos, error: DecodeError) -> EvalError {
    EvalError::new(error.code, pos, error.to_string())
}

macro_rules! functions {
    ($($name:literal => $call:ident($pos:ident, $ty:ident, $pattern:pat) $body:block)*) => {
        /// Select the same adapter that the corresponding ABI symbol calls.
        pub fn lookup(name: &str) -> Option<Call> {
            match name {
                $($name => Some($call),)*
                _ => None,
            }
        }

        $(
            #[doc = concat!("Evaluate a checked call of `", $name, "`.")]
            ///
            /// # Errors
            ///
            /// Return the evaluation error at the supplied position.
            ///
            /// # Panics
            ///
            /// Arguments must have the types selected by the checker.
            pub fn $call($pos: Pos, args: &[Value], $ty: Option<&Type>) -> Result<Value, EvalError> {
                let $pattern = args else { return Err(invalid($pos)); };
                $body
            }
        )*
    };
}

functions! {
    // Text
    "trim" => trim(pos, _ty, [a]) { Ok(text::trim(a)) }
    "lower" => lower(pos, _ty, [a]) { Ok(text::lower(a)) }
    "upper" => upper(pos, _ty, [a]) { Ok(text::upper(a)) }
    "split" => split(pos, _ty, [a, b]) { text::split(pos, a, b) }
    "join" => join(pos, _ty, [a, b]) { Ok(text::join(a, b)) }
    "lines" => lines(pos, _ty, [a]) { Ok(text::lines(a)) }
    "replace" => replace(pos, _ty, [a, b, c]) { text::replace(pos, a, b, c) }
    "startsWith" => starts_with(pos, _ty, [a, b]) { Ok(text::starts_with(a, b)) }
    "endsWith" => ends_with(pos, _ty, [a, b]) { Ok(text::ends_with(a, b)) }
    "contains" => contains(pos, _ty, [a, b]) { Ok(text::contains(a, b)) }

    // Regular expressions
    "regex.matches" => regex_matches(pos, _ty, [a, b]) { regex::matches(pos, a, b) }
    "regex.find" => regex_find(pos, _ty, [a, b]) { regex::find(pos, a, b) }
    "regex.findAll" => regex_find_all(pos, _ty, [a, b]) { regex::find_all(pos, a, b) }
    "regex.replace" => regex_replace(pos, _ty, [a, b, c]) { regex::replace(pos, a, b, c) }
    "regex.split" => regex_split(pos, _ty, [a, b]) { regex::split(pos, a, b) }
    "regex.escape" => regex_escape(pos, _ty, [a]) { Ok(regex::escape(a)) }

    // Collections
    "len" => len(pos, _ty, [a]) { Ok(collections::len(a)) }
    "at" => at(pos, _ty, [a, b]) {
        Ok(if a.as_list().is_some() {
            collections::at_index(a, b)
        } else {
            collections::at_key(a, b)
        })
    }
    "first" => first(pos, _ty, [a]) { Ok(collections::first(a)) }
    "last" => last(pos, _ty, [a]) { Ok(collections::last(a)) }
    "flatten" => flatten(pos, _ty, [a]) { Ok(collections::flatten(a)) }
    "concat" => concat(pos, _ty, all @ [_, _, ..]) { Ok(collections::concat(all)) }
    "unique" => unique(pos, _ty, [a]) { Ok(collections::unique(a)) }
    "reverse" => reverse(pos, _ty, [a]) { Ok(collections::reverse(a)) }
    "take" => take(pos, _ty, [a, b]) { collections::take(pos, a, b) }
    "drop" => drop(pos, _ty, [a, b]) { collections::drop(pos, a, b) }
    "chunk" => chunk(pos, _ty, [a, b]) { collections::chunk(pos, a, b) }
    "keys" => keys(pos, _ty, [a]) { Ok(collections::keys(a)) }
    "values" => values(pos, _ty, [a]) { Ok(collections::values(a)) }
    "merge" => merge(pos, _ty, all @ [_, ..]) { Ok(collections::merge(all)) }
    "pick" => pick(pos, _ty, [a, b]) { Ok(collections::pick(a, b)) }
    "omit" => omit(pos, _ty, [a, b]) { Ok(collections::omit(a, b)) }
    "emptyMap" => empty_map(pos, _ty, []) { Ok(collections::empty_map()) }

    // Ordering and numbers
    "sort" => sort(pos, _ty, [a]) { Ok(order::sort(a)) }
    "sortBy" => sort_by(pos, ty, [a, b]) {
        order::sort_by(pos, a, b, ty.ok_or_else(|| invalid(pos))?)
    }
    "min" => min(pos, _ty, all @ [_, ..]) {
        if let [list] = all && list.as_list().is_some() {
            order::min_list(pos, list)
        } else {
            Ok(order::min(all))
        }
    }
    "max" => max(pos, _ty, all @ [_, ..]) {
        if let [list] = all && list.as_list().is_some() {
            order::max_list(pos, list)
        } else {
            Ok(order::max(all))
        }
    }
    "floor" => floor(pos, _ty, [a]) { number::floor(pos, a) }
    "ceil" => ceil(pos, _ty, [a]) { number::ceil(pos, a) }
    "round" => round(pos, _ty, [a]) { number::round(pos, a) }

    // Conversion and documents
    "parse" => parse(pos, ty, [a]) {
        conversion::parse(pos, string(pos, a)?, ty.ok_or_else(|| invalid(pos))?)
    }
    "convert" => convert(pos, ty, [a]) {
        conversion::convert(pos, a, ty.ok_or_else(|| invalid(pos))?)
    }
    "bind" => bind(pos, ty, [a]) {
        conversion::bind(a, ty.ok_or_else(|| invalid(pos))?)
            .map_err(|e| decode_error(pos, e))
    }
    "json" => json(pos, _ty, [a, b]) {
        json::encode_indent(pos, a, b.as_int().ok_or_else(|| invalid(pos))?).map(Value::string)
    }
    "yaml" => yaml(pos, _ty, [a]) { Ok(Value::string(yaml::encode(a))) }
    "json.decode" => json_decode(pos, ty, [a, b]) {
        json::decode_at(string(pos, a)?, ty.ok_or_else(|| invalid(pos))?, string(pos, b)?)
            .map_err(|e| decode_error(pos, e))
    }
    "yaml.decode" => yaml_decode(pos, ty, [a, b]) {
        yaml::decode_at(string(pos, a)?, ty.ok_or_else(|| invalid(pos))?, string(pos, b)?)
            .map_err(|e| decode_error(pos, e))
    }

    // Quoting and escaping
    "quote.rcl" => quote_rcl(pos, _ty, [a]) { Ok(quote::rcl(a)) }
    "quote.sh" => quote_sh(pos, _ty, [a]) { quote::sh(pos, a) }
    "escape.html" => escape_html(pos, _ty, [a]) { Ok(quote::html(a)) }
    "escape.xml" => escape_xml(pos, _ty, [a]) { Ok(quote::xml(a)) }
    "escape.url" => escape_url(pos, _ty, [a]) { Ok(quote::url(a)) }

    // Version comparison
    "version.lt" => version_lt(pos, _ty, [a, b]) { version::lt(pos, a, b) }
    "version.le" => version_le(pos, _ty, [a, b]) { version::le(pos, a, b) }
    "version.eq" => version_eq(pos, _ty, [a, b]) { version::eq(pos, a, b) }
    "version.ge" => version_ge(pos, _ty, [a, b]) { version::ge(pos, a, b) }
    "version.gt" => version_gt(pos, _ty, [a, b]) { version::gt(pos, a, b) }

    // Encoding and digests
    "base64.encode" => base64_encode(pos, _ty, [a]) { Ok(encoding::base64_encode(a)) }
    "base64.decode" => base64_decode(pos, _ty, [a]) { encoding::base64_decode(pos, a) }
    "hex.encode" => hex_encode(pos, _ty, [a]) { Ok(encoding::hex_encode(a)) }
    "hex.decode" => hex_decode(pos, _ty, [a]) { encoding::hex_decode(pos, a) }
    "sha256" => sha256(pos, _ty, [a]) { Ok(encoding::sha256(a)) }

    // Sensitivity
    "expose" => expose(pos, _ty, [a]) { Ok(super::expose(a.clone())) }
}

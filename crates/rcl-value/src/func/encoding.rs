//! The functions of the group "Encodings and digests" of `functions.yaml`
//! (values.md, section 15.3).
//!
//! Base64 is the one form of bytes of values.md, section 7, which documents
//! use as well (module `value::base64`).

use sha2::{Digest, Sha256};

use crate::diag::{Code, EvalError, Pos};
use crate::value::{Kind, Value, base64};

fn bytes<'a>(v: &'a Value, function: &str) -> &'a [u8] {
    v.as_bytes()
        .unwrap_or_else(|| panic!("{function} needs bytes, got {:?}", v.kind()))
}

fn text<'a>(v: &'a Value, function: &str) -> &'a str {
    v.as_str()
        .unwrap_or_else(|| panic!("{function} needs a string, got {:?}", v.kind()))
}

fn not_valid(pos: Pos, why: String) -> EvalError {
    EvalError::new(Code::CONVERSION_FAILED, pos, why)
}

/// `base64.encode(data)`: the alphabet of RFC 4648, section 4, with padding
/// and without line breaks.
pub fn base64_encode(data: &Value) -> Value {
    Value::string(base64::encode(bytes(data, "base64.encode")))
}

/// `base64.decode(text)`: the bytes whose base64 form is the text. Any
/// other text is `RCL4006` at `pos`: white space, the alphabet for URLs, a
/// missing padding, and padding bits that are not zero.
pub fn base64_decode(pos: Pos, s: &Value) -> Result<Value, EvalError> {
    let t = text(s, "base64.decode");
    base64::decode(t)
        .map(Value::bytes)
        .ok_or_else(|| not_valid(pos, format!("{t:?} is not the base64 form of bytes")))
}

/// `hex.encode(data)`: two lowercase hexadecimal digits for each byte.
pub fn hex_encode(data: &Value) -> Value {
    Value::string(hex(bytes(data, "hex.encode")))
}

fn hex(data: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

/// `hex.decode(text)`: the bytes of two hexadecimal digits each, in upper
/// or lower case. An odd length, or a character that is not a digit, is
/// `RCL4006` at `pos`.
pub fn hex_decode(pos: Pos, s: &Value) -> Result<Value, EvalError> {
    let t = text(s, "hex.decode");
    let digit = |c: u8| char::from(c).to_digit(16);
    let b = t.as_bytes();
    if !b.len().is_multiple_of(2) {
        return Err(not_valid(
            pos,
            format!("{t:?} has an odd number of characters"),
        ));
    }
    b.chunks(2)
        .map(|pair| Some(u8::try_from(digit(pair[0])? << 4 | digit(pair[1])?).expect("a byte")))
        .collect::<Option<Vec<u8>>>()
        .map(Value::bytes)
        .ok_or_else(|| {
            not_valid(
                pos,
                format!("{t:?} has a character that is not a hexadecimal digit"),
            )
        })
}

/// `sha256(data)`: the SHA-256 digest of bytes, or of the UTF-8 encoding of
/// a string, as 64 lowercase hexadecimal digits.
pub fn sha256(data: &Value) -> Value {
    let input = match data.kind() {
        Kind::String => data.as_str().unwrap_or_default().as_bytes(),
        Kind::Bytes => data.as_bytes().unwrap_or_default(),
        kind => panic!("sha256 needs a string or bytes, got {kind:?}"),
    };
    Value::string(hex(&Sha256::digest(input)))
}

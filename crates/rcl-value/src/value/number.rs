//! The text forms of `int` and `float` and their parsers (values.md,
//! sections 3, 4, 9.1 and 10.1).

/// Parses the text of `parse[int]`: an optional minus sign and decimal
/// digits. Leading zeros are accepted. Returns `None` for any other text and
/// for a number outside the range of `int`.
pub fn parse_int(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Parses the text of `parse[float]`: an optional minus sign, digits, an
/// optional fraction and an optional exponent. The result is the nearest
/// float; a tie goes to the float with an even last bit. Negative zero
/// becomes zero. Returns `None` for any other text and for a number that
/// rounds to infinity. A number that rounds to zero is zero.
pub fn parse_float(text: &str) -> Option<f64> {
    let b = text.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    i += digits(&b[i..])?;
    if b.get(i) == Some(&b'.') {
        i += 1;
        i += digits(&b[i..])?;
    }
    if let Some(b'e' | b'E') = b.get(i) {
        i += 1;
        if let Some(b'+' | b'-') = b.get(i) {
            i += 1;
        }
        i += digits(&b[i..])?;
    }
    if i != b.len() {
        return None;
    }
    // The text has the grammar above, which the parser of Rust reads
    // exactly and rounds correctly.
    let x: f64 = text.parse().ok()?;
    if !x.is_finite() {
        return None;
    }
    Some(if x == 0.0 { 0.0 } else { x })
}

/// The number of ASCII digits at the start of `b`, or `None` if there is
/// none.
fn digits(b: &[u8]) -> Option<usize> {
    let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
    (n > 0).then_some(n)
}

/// The text form of a float (values.md, section 9.1): the shortest digits
/// that read back as the same float, laid out as `Number::toString` of
/// ECMAScript does it, with `.0` after a number that would otherwise look
/// like an integer. Zero is `0.0`.
///
/// # Panics
///
/// If `x` is NaN or infinite. A float value is always finite.
pub fn format_float(x: f64) -> String {
    assert!(x.is_finite(), "a float is finite, not {x}");
    if x == 0.0 {
        return "0.0".to_owned();
    }
    let (digits, n) = shortest(x.abs());
    let k = i32::try_from(digits.len()).expect("at most 17 digits");
    let mut out = String::with_capacity(digits.len() + 26);
    if x < 0.0 {
        out.push('-');
    }
    if k <= n && n <= 21 {
        out.push_str(&digits);
        push_zeros(&mut out, n - k);
        out.push_str(".0");
    } else if 0 < n && n < k {
        let (whole, fraction) = digits.split_at(n.unsigned_abs() as usize);
        out.push_str(whole);
        out.push('.');
        out.push_str(fraction);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        push_zeros(&mut out, -n);
        out.push_str(&digits);
    } else {
        let (first, rest) = digits.split_at(1);
        out.push_str(first);
        if !rest.is_empty() {
            out.push('.');
            out.push_str(rest);
        }
        out.push('e');
        out.push(if n - 1 < 0 { '-' } else { '+' });
        out.push_str(&(n - 1).unsigned_abs().to_string());
    }
    out
}

/// The shortest digits `d1 d2 … dk` and the exponent `n` with
/// `0.d1d2…dk × 10^n` nearest to `x`, which is positive and finite. Of two
/// that are equally near, the one with an even last digit.
fn shortest(x: f64) -> (String, i32) {
    // `{:e}` writes the shortest digits that read back as `x`, and of
    // several such the nearest: `d.ddde<exp>`, without zeros at the end.
    // When `x` lies exactly in the middle between two of them, it takes the
    // larger one. values.md takes the even one, as ECMAScript does.
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').expect("the form of {:e}");
    let exp: i32 = exp.parse().expect("the exponent of {:e}");
    let digits = mantissa.replace('.', "");
    let n = exp + 1;
    let d: u64 = digits.parse().expect("at most 17 digits");
    if d.is_multiple_of(2) {
        return (digits, n);
    }
    // The neighbors of `d` with k digits are d - 1 and d + 1. `x` is in the
    // middle between `d` and one of them if it is c × 10^(n-k-1) with
    // c = (2d ± 1) × 5. Both are then 5x/c away from `x`.
    let scale = n - i32::try_from(digits.len()).expect("at most 17 digits") - 1;
    for other in [d - 1, d + 1] {
        let c = (d + other) * 5;
        if !is_exactly(x, c, scale) {
            continue;
        }
        // Below a power of two the floats are twice as dense: half the gap
        // to the float below is x × 2^-54. The neighbor below reads back as
        // `x` only if 5x/c is not more than that.
        let bits = x.to_bits();
        if other < d && bits & FRACTION == 0 && bits >> 52 > 1 && c < 5 << 54 {
            break;
        }
        let text = other.to_string();
        let trimmed = text.trim_end_matches('0');
        // A carry, as from 99 to 100, adds a digit before the point.
        let n = n + i32::from(text.len() > digits.len());
        return (trimmed.to_owned(), n);
    }
    (digits, n)
}

/// The bits of the fraction of a float.
const FRACTION: u64 = (1 << 52) - 1;

/// Whether `x`, positive and finite, is exactly `c × 10^q`.
fn is_exactly(x: f64, c: u64, q: i32) -> bool {
    // Write both sides as an odd number times a power of two and compare
    // the two parts. x = m × 2^e; c × 10^q = c × 5^q × 2^q.
    let bits = x.to_bits();
    let biased = i32::try_from(bits >> 52).expect("a positive float");
    let fraction = bits & FRACTION;
    let (m, e) = if biased == 0 {
        (fraction, -1074)
    } else {
        (fraction | 1 << 52, biased - 1075)
    };
    let e = e + i32::try_from(m.trailing_zeros()).expect("at most 52");
    let m = u128::from(m >> m.trailing_zeros());
    let twos = i32::try_from(c.trailing_zeros()).expect("at most 63");
    let c = u128::from(c >> c.trailing_zeros());
    let pow5 = |p: i32| 5u128.checked_pow(p.unsigned_abs());
    if q >= 0 {
        // m × 2^e = c × 5^q × 2^(q + twos)
        e == q + twos && pow5(q).and_then(|f| f.checked_mul(c)) == Some(m)
    } else {
        // m × 5^p × 2^(e + p) = c × 2^twos, with p = -q
        e - q == twos && pow5(q).and_then(|f| f.checked_mul(m)) == Some(c)
    }
}

fn push_zeros(out: &mut String, count: i32) {
    for _ in 0..count {
        out.push('0');
    }
}

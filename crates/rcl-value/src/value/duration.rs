//! The text form of a `duration` and its parser (values.md, sections 5.3
//! and 10.1).

const UNITS: [(&str, i128); 6] = [
    ("h", 3_600_000_000_000),
    ("m", 60_000_000_000),
    ("s", 1_000_000_000),
    ("ms", 1_000_000),
    ("us", 1_000),
    ("ns", 1),
];

/// The text form of a duration of `nanos` nanoseconds: whole numbers and
/// units from `h` down to `ns`, without the parts that are zero. Zero is `0s`.
pub fn format_duration(nanos: i64) -> String {
    if nanos == 0 {
        return "0s".to_owned();
    }
    let mut out = String::new();
    if nanos < 0 {
        out.push('-');
    }
    let mut rest = i128::from(nanos).abs();
    for (unit, size) in UNITS {
        let n = rest / size;
        rest %= size;
        if n != 0 {
            out.push_str(&n.to_string());
            out.push_str(unit);
        }
    }
    out
}

/// Parses the text of `parse[duration]`: an optional minus sign, then one or
/// more parts of a decimal number and a unit. Every part must be a whole
/// number of nanoseconds, and the sum must be in the range. Returns `None`
/// for any other text.
pub fn parse_duration(text: &str) -> Option<i64> {
    let (negative, mut rest) = match text.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, text),
    };
    if rest.is_empty() {
        return None;
    }
    let mut sum: i128 = 0;
    while !rest.is_empty() {
        let whole_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if whole_len == 0 {
            return None;
        }
        let whole = &rest[..whole_len];
        rest = &rest[whole_len..];
        let mut fraction = "";
        if let Some(r) = rest.strip_prefix('.') {
            let len = r.bytes().take_while(u8::is_ascii_digit).count();
            if len == 0 {
                return None;
            }
            fraction = &r[..len];
            rest = &r[len..];
        }
        let unit_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let size = match &rest[..unit_len] {
            "h" => 3_600_000_000_000i128,
            "m" => 60_000_000_000,
            "s" => 1_000_000_000,
            "ms" => 1_000_000,
            "us" => 1_000,
            "ns" => 1,
            _ => return None,
        };
        rest = &rest[unit_len..];
        let mut part = digits(whole)?.checked_mul(size)?;
        if !fraction.is_empty() {
            let scale = 10i128.checked_pow(u32::try_from(fraction.len()).ok()?)?;
            let numerator = digits(fraction)?.checked_mul(size)?;
            if numerator % scale != 0 {
                return None;
            }
            part = part.checked_add(numerator / scale)?;
        }
        sum = sum.checked_add(part)?;
    }
    if negative {
        sum = -sum;
    }
    i64::try_from(sum).ok()
}

fn digits(text: &str) -> Option<i128> {
    text.bytes().try_fold(0i128, |acc, b| {
        acc.checked_mul(10)?.checked_add(i128::from(b - b'0'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    #[test]
    fn text_form() {
        let rows = [
            (90 * 60 * S, "1h30m"),
            (1500 * 1_000_000, "1s500ms"),
            (S / 4, "250ms"),
            (100 * 3600 * S, "100h"),
            (-30 * S, "-30s"),
            (3600 * S + 5 * S, "1h5s"),
            (0, "0s"),
            (1, "1ns"),
            (i64::MIN, "-2562047h47m16s854ms775us808ns"),
        ];
        for (nanos, text) in rows {
            assert_eq!(format_duration(nanos), text, "{nanos}");
            assert_eq!(parse_duration(text), Some(nanos), "{text}");
        }
    }

    #[test]
    fn parse() {
        let rows = [
            ("90m", Some(90 * 60 * S)),
            ("30m1h", Some(90 * 60 * S)),
            ("0.25s", Some(S / 4)),
            ("1.5ns", None),
            ("3000000h", None),
            ("", None),
            ("-", None),
            ("5", None),
            ("5x", None),
            ("1.s", None),
            (".5s", None),
            ("+1s", None),
            (" 1s", None),
            ("1s ", None),
            ("1d", None),
        ];
        for (text, nanos) in rows {
            assert_eq!(parse_duration(text), nanos, "{text:?}");
        }
    }
}

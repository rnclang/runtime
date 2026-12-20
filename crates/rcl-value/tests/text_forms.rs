//! The text forms and the parsers of values.md, sections 3 to 10, with the
//! rows of its tables.

use rcl_value::value::{
    Kind, MAX_DATETIME_SECS, MIN_DATETIME_SECS, Value, base64, format_datetime, format_float,
    parse_datetime, parse_float, parse_int,
};

/// A generator of pseudo-random numbers (SplitMix64), so that the tests
/// see the same numbers on every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

#[test]
fn integers_parse_in_decimal_within_the_range() {
    let rows = [
        ("0", Some(0)),
        ("-0", Some(0)),
        ("007", Some(7)),
        ("-42", Some(-42)),
        ("9223372036854775807", Some(i64::MAX)),
        ("-9223372036854775808", Some(i64::MIN)),
        ("00000000000000000000000001", Some(1)),
        ("9223372036854775808", None),
        ("-9223372036854775809", None),
        ("", None),
        ("-", None),
        ("+1", None),
        (" 1", None),
        ("1 ", None),
        ("0o7", None),
        ("0x1F", None),
        ("1_000", None),
        ("--1", None),
        ("1.0", None),
        ("1e3", None),
    ];
    for (text, n) in rows {
        assert_eq!(parse_int(text), n, "{text:?}");
    }
}

#[test]
fn a_float_is_finite_and_never_negative_zero() {
    assert_eq!(Value::float(f64::NAN), None);
    assert_eq!(Value::float(f64::INFINITY), None);
    assert_eq!(Value::float(f64::NEG_INFINITY), None);
    let zero = Value::float(-0.0).unwrap();
    assert_eq!(zero.as_float().map(f64::to_bits), Some(0));
    assert_eq!(zero, Value::float(0.0).unwrap());
    let tiny = Value::float(f64::from_bits(1)).unwrap();
    assert_eq!(tiny.as_float(), Some(5e-324));
    assert_eq!(tiny.kind(), Kind::Float);
    assert_ne!(Value::float(1.0).unwrap(), Value::int(1));
}

#[test]
fn floats_parse_to_the_nearest_float() {
    let rows = [
        ("0", Some(0.0)),
        ("-0", Some(0.0)),
        ("-0.0", Some(0.0)),
        ("3", Some(3.0)),
        ("0.1", Some(0.1)),
        ("-2.5", Some(-2.5)),
        ("1e3", Some(1000.0)),
        ("1E3", Some(1000.0)),
        ("1e+3", Some(1000.0)),
        ("15e-8", Some(1.5e-7)),
        ("007.50", Some(7.5)),
        // A tie goes to the float with an even last bit.
        ("9007199254740993", Some(9_007_199_254_740_992.0)),
        ("9007199254740995", Some(9_007_199_254_740_996.0)),
        ("1.7976931348623157e308", Some(f64::MAX)),
        ("4.9406564584124654e-324", Some(5e-324)),
        // Too small is the nearest float, which can be zero.
        ("2.4703282292062327e-324", Some(0.0)),
        ("2.4703282292062328e-324", Some(5e-324)),
        ("1e-400", Some(0.0)),
        ("-1e-400", Some(0.0)),
        // Too large is an error.
        ("1.7976931348623159e308", None),
        ("1e400", None),
        ("", None),
        ("-", None),
        (".5", None),
        ("5.", None),
        ("+1", None),
        (" 1", None),
        ("1 ", None),
        ("1.5e", None),
        ("1e+", None),
        ("1.e3", None),
        ("1_0", None),
        ("0x10", None),
        ("0x1p3", None),
        ("inf", None),
        ("Infinity", None),
        ("NaN", None),
        ("1.5f", None),
    ];
    for (text, x) in rows {
        let got = parse_float(text);
        assert_eq!(got.map(f64::to_bits), x.map(f64::to_bits), "{text:?}");
    }
}

#[test]
fn the_text_of_a_float() {
    let rows = [
        // The table of values.md, section 9.1.
        (1.0, "1.0"),
        (0.1, "0.1"),
        (1.0 / 3.0, "0.3333333333333333"),
        (123_456_789.125, "123456789.125"),
        (1e20, "100000000000000000000.0"),
        (1e21, "1e+21"),
        (0.000_001, "0.000001"),
        (0.000_000_15, "1.5e-7"),
        (f64::MAX, "1.7976931348623157e+308"),
        (5e-324, "5e-324"),
        // More rows.
        (0.0, "0.0"),
        (-0.0, "0.0"),
        (-1.5, "-1.5"),
        (100.0, "100.0"),
        (1e16, "10000000000000000.0"),
        (12_345_678_901_234_567_890.0, "12345678901234567000.0"),
        (1e-7, "1e-7"),
        (-1.23e-18, "-1.23e-18"),
        (1.5e300, "1.5e+300"),
        (0.000_123, "0.000123"),
        (2.5, "2.5"),
        // Exactly in the middle between two shortest texts: the even one.
        // Each sum is exact.
        (-(2_249_082_146_819_912.0 + 0.25), "-2249082146819912.2"),
        (247_796_919_343_770.0 + 0.125, "247796919343770.12"),
        (2f64.powi(-25), "2.9802322387695312e-8"),
        // Below a power of two the floats are denser, so the even text
        // would read back as another float.
        (2f64.powi(-24), "5.960464477539063e-8"),
    ];
    for (x, text) in rows {
        assert_eq!(format_float(x), text, "{x:e}");
        let back = parse_float(text).unwrap_or_else(|| panic!("{text} does not parse"));
        let normal = if x == 0.0 { 0.0 } else { x };
        assert_eq!(back.to_bits(), normal.to_bits(), "{text}");
    }
}

#[test]
fn the_shortest_text_of_a_float_round_trips() {
    let mut random = Random(0x5eed);
    let mut checked = 0;
    while checked < 1_000_000 {
        let x = f64::from_bits(random.next());
        let Some(value) = Value::float(x) else {
            continue;
        };
        let x = value.as_float().unwrap();
        let text = format_float(x);
        let back = parse_float(&text);
        assert_eq!(back.map(f64::to_bits), Some(x.to_bits()), "{text}");
        checked += 1;
    }
}

#[test]
fn a_datetime_is_an_instant_in_the_range() {
    let rows = [
        (0, 0, true),
        (-1, 999_999_999, true),
        (MIN_DATETIME_SECS, 0, true),
        (MAX_DATETIME_SECS, 999_999_999, true),
        (MIN_DATETIME_SECS - 1, 999_999_999, false),
        (MAX_DATETIME_SECS + 1, 0, false),
        (0, 1_000_000_000, false),
    ];
    for (secs, nanos, ok) in rows {
        let v = Value::datetime(secs, nanos);
        assert_eq!(v.is_some(), ok, "{secs} {nanos}");
        if let Some(v) = v {
            assert_eq!(v.kind(), Kind::Datetime);
            assert_eq!(v.as_datetime(), Some((secs, nanos)));
        }
    }
    assert_ne!(Value::datetime(0, 1), Value::datetime(0, 2));
    assert_eq!(Value::datetime(5, 1), Value::datetime(5, 1));
}

#[test]
fn datetimes_parse_and_have_a_text_form() {
    let rows = [
        // The table of values.md, section 6.2.
        ("2026-03-01T13:00:00+01:00", "2026-03-01T12:00:00Z"),
        ("2026-03-01T12:00:00.500000000Z", "2026-03-01T12:00:00.5Z"),
        // More rows.
        ("1970-01-01T00:00:00Z", "1970-01-01T00:00:00Z"),
        (
            "1969-12-31T23:59:59.999999999Z",
            "1969-12-31T23:59:59.999999999Z",
        ),
        ("2026-03-01T12:00:00.12Z", "2026-03-01T12:00:00.12Z"),
        (
            "2026-03-01T12:00:00.000000001Z",
            "2026-03-01T12:00:00.000000001Z",
        ),
        ("2026-03-01T12:00:00.0Z", "2026-03-01T12:00:00Z"),
        ("2026-03-01T00:30:00+01:00", "2026-02-28T23:30:00Z"),
        ("2024-03-01T00:30:00+01:00", "2024-02-29T23:30:00Z"),
        ("2026-12-31T23:00:00-01:00", "2027-01-01T00:00:00Z"),
        ("2026-03-01T12:00:00-00:00", "2026-03-01T12:00:00Z"),
        ("2026-03-01T12:00:00+23:59", "2026-02-28T12:01:00Z"),
        ("2024-02-29T00:00:00Z", "2024-02-29T00:00:00Z"),
        ("2000-02-29T00:00:00Z", "2000-02-29T00:00:00Z"),
        ("0001-01-01T00:00:00Z", "0001-01-01T00:00:00Z"),
        (
            "9999-12-31T23:59:59.999999999Z",
            "9999-12-31T23:59:59.999999999Z",
        ),
        // A local time outside the range, at an instant inside it.
        ("0000-12-31T23:59:59-00:01", "0001-01-01T00:00:59Z"),
        ("10000-01-01T00:00:00Z", ""),
    ];
    for (text, form) in rows {
        let parsed = parse_datetime(text);
        if form.is_empty() {
            assert_eq!(parsed, None, "{text}");
            continue;
        }
        let (secs, nanos) = parsed.unwrap_or_else(|| panic!("{text} does not parse"));
        assert_eq!(format_datetime(secs, nanos), form, "{text}");
        assert_eq!(parse_datetime(form), Some((secs, nanos)), "{form}");
    }
    assert_eq!(parse_datetime("1970-01-01T00:00:00Z"), Some((0, 0)));
    assert_eq!(
        parse_datetime("0001-01-01T00:00:00Z"),
        Some((MIN_DATETIME_SECS, 0))
    );
    assert_eq!(
        parse_datetime("9999-12-31T23:59:59.999999999Z"),
        Some((MAX_DATETIME_SECS, 999_999_999))
    );
}

#[test]
fn datetimes_reject_other_text() {
    let rows = [
        "",
        "2026-03-01",
        "2026-03-01T12:00:00",
        "2026-03-01 12:00:00Z",
        "2026-03-01t12:00:00Z",
        "2026-03-01T12:00:00z",
        "2026-03-01T12:00Z",
        "2026-3-01T12:00:00Z",
        "26-03-01T12:00:00Z",
        "+2026-03-01T12:00:00Z",
        "2026-03-01T12:00:00.Z",
        "2026-03-01T12:00:00.1234567890Z",
        "2026-03-01T12:00:00,5Z",
        "2026-03-01T12:00:00+0100",
        "2026-03-01T12:00:00+01",
        "2026-03-01T12:00:00+01:00:00",
        "2026-03-01T12:00:00Z ",
        " 2026-03-01T12:00:00Z",
        "2026-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-00-01T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-01-32T00:00:00Z",
        "2026-03-01T24:00:00Z",
        "2026-03-01T12:60:00Z",
        "2026-03-01T12:00:60Z",
        "2026-03-01T12:00:00+24:00",
        "2026-03-01T12:00:00+01:60",
        "2026-03-01T12:00:00UTC",
        "2026-03-01T12:00:00＋01:00",
        // The instant is outside the range.
        "0001-01-01T00:00:00+00:01",
        "0000-12-31T23:59:59Z",
        "9999-12-31T23:59:59-00:01",
    ];
    for text in rows {
        assert_eq!(parse_datetime(text), None, "{text}");
    }
}

#[test]
fn the_text_of_a_datetime_round_trips() {
    let mut random = Random(0xda7e);
    let span = (MAX_DATETIME_SECS - MIN_DATETIME_SECS + 1).unsigned_abs();
    for _ in 0..100_000 {
        let secs = MIN_DATETIME_SECS + (random.next() % span) as i64;
        let nanos = match random.next() % 3 {
            0 => 0,
            1 => (random.next() % 1000) as u32 * 1_000_000,
            _ => (random.next() % 1_000_000_000) as u32,
        };
        let text = format_datetime(secs, nanos);
        assert_eq!(parse_datetime(&text), Some((secs, nanos)), "{text}");
    }
}

#[test]
fn bytes_are_equal_by_their_octets() {
    let a = Value::bytes(vec![1, 2, 3]);
    assert_eq!(a.kind(), Kind::Bytes);
    assert_eq!(a.as_bytes(), Some(&[1u8, 2, 3][..]));
    assert_eq!(a, Value::bytes(vec![1, 2, 3]));
    assert_ne!(a, Value::bytes(vec![1, 2]));
    assert_ne!(Value::bytes(b"a".to_vec()), Value::str("a"));
    assert_eq!(Value::bytes(vec![]).as_bytes(), Some(&[][..]));
}

#[test]
fn base64_has_padding_and_one_text_for_each_value() {
    let rows: [(&[u8], &str); 9] = [
        (b"", ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
        (&[0xfb, 0xff], "+/8="),
        (&[0, 0, 0], "AAAA"),
    ];
    for (bytes, text) in rows {
        assert_eq!(base64::encode(bytes), text);
        assert_eq!(base64::decode(text).as_deref(), Some(bytes), "{text}");
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(base64::decode(&base64::encode(&all)), Some(all));
    let rejected = [
        "Zg", "Zg=", "Zm8", "Z===", "====", "Zh==", "Zm9=", "Zg==Zg==", "Zm9v\n", "Zm 9v", "-_8=",
        "Zm9v=", "Zm=v",
    ];
    for text in rejected {
        assert_eq!(base64::decode(text), None, "{text:?}");
    }
}

fn entries(keys: &[&str]) -> Vec<(Value, Value)> {
    keys.iter()
        .enumerate()
        .map(|(i, k)| (Value::str(k), Value::int(i as i64)))
        .collect()
}

#[test]
fn maps_go_through_their_keys_in_the_order_of_code_points() {
    let keys = ["b", "\u{10000}", "a", "é", "B", "\u{e000}", "", "ab"];
    let map = Value::map(entries(&keys)).unwrap();
    assert_eq!(map.kind(), Kind::Map);
    let m = map.as_map().unwrap();
    let order: Vec<&str> = m.iter().map(|(k, _)| k).collect();
    // U+10000 comes after U+E000, as in UTF-8 and unlike UTF-16.
    assert_eq!(
        order,
        ["", "B", "a", "ab", "b", "é", "\u{e000}", "\u{10000}"]
    );
    assert_eq!(m.len(), 8);
    assert_eq!(m.get("é"), Some(&Value::int(3)));
    assert_eq!(m.get(""), Some(&Value::int(6)));
    assert_eq!(m.get("c"), None);
    assert!(Value::map(vec![]).unwrap().as_map().unwrap().is_empty());
}

#[test]
fn maps_are_equal_by_their_entries() {
    let a = Value::map(vec![
        (Value::from_static("x"), Value::int(1)),
        (Value::str("y"), Value::int(2)),
    ])
    .unwrap();
    let b = Value::map(vec![
        (Value::str("y"), Value::int(2)),
        (Value::str("x"), Value::int(1)),
    ])
    .unwrap();
    assert_eq!(a, b);
    let c = Value::map(vec![(Value::str("x"), Value::int(1))]).unwrap();
    assert_ne!(a, c);
    let d = Value::map(vec![
        (Value::str("x"), Value::int(1)),
        (Value::str("y"), Value::int(3)),
    ])
    .unwrap();
    assert_ne!(a, d);
}

#[test]
fn a_key_occurs_once() {
    let err = Value::map(entries(&["a", "b", "a"])).unwrap_err();
    assert_eq!(err.as_str(), Some("a"));
}

#[test]
#[should_panic(expected = "a key of a map is a string")]
fn a_key_is_a_string() {
    let _ = Value::map(vec![(Value::int(1), Value::NULL)]);
}

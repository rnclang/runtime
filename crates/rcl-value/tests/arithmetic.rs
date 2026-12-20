//! Arithmetic, order and membership (language.md, sections 8.5 and 8.8;
//! values.md, sections 3 to 6), with the rows of the evaluate cases
//! `operators.yaml`.

use rcl_value::ops;
use rcl_value::value::{Value, parse_datetime, parse_duration};
use rcl_value::{Code, EvalError, Pos};

const AT: Pos = Pos(9);

fn int(n: i64) -> Value {
    Value::int(n)
}

fn float(x: f64) -> Value {
    Value::float(x).unwrap()
}

fn dur(text: &str) -> Value {
    Value::duration(parse_duration(text).unwrap_or_else(|| panic!("{text}")))
}

fn dt(text: &str) -> Value {
    let (secs, nanos) = parse_datetime(text).unwrap_or_else(|| panic!("{text}"));
    Value::datetime(secs, nanos).unwrap()
}

type Row = (&'static str, Result<Value, EvalError>, Result<Value, Code>);

fn check(rows: Vec<Row>) {
    for (name, got, want) in rows {
        match (got, want) {
            (Ok(got), Ok(want)) => assert_eq!(got, want, "{name}"),
            (Err(e), Err(code)) => assert_eq!((e.code, e.pos), (code, AT), "{name}: {e}"),
            (got, want) => panic!("{name}: got {got:?}, want {want:?}"),
        }
    }
}

#[test]
fn integers() {
    let (a, b) = (int(-7), int(2));
    let min = int(i64::MIN);
    let max = int(i64::MAX);
    check(vec![
        // operators.yaml, "integer arithmetic"
        ("a + b", ops::int_add(AT, &a, &b), Ok(int(-5))),
        ("a - b", ops::int_sub(AT, &a, &b), Ok(int(-9))),
        ("a * b", ops::int_mul(AT, &a, &b), Ok(int(-14))),
        ("a / b", ops::int_div(AT, &a, &b), Ok(int(-3))),
        ("a % b", ops::int_rem(AT, &a, &b), Ok(int(-1))),
        ("-a", ops::int_neg(AT, &a), Ok(int(7))),
        ("7 / 2", ops::int_div(AT, &int(7), &int(2)), Ok(int(3))),
        ("7 % -2", ops::int_rem(AT, &int(7), &int(-2)), Ok(int(1))),
        // values.md, section 3
        ("-7 / 2", ops::int_div(AT, &int(-7), &int(2)), Ok(int(-3))),
        ("-7 % 2", ops::int_rem(AT, &int(-7), &int(2)), Ok(int(-1))),
        ("min % -1", ops::int_rem(AT, &min, &int(-1)), Ok(int(0))),
        ("max - max", ops::int_sub(AT, &max, &max), Ok(int(0))),
        ("min * 1", ops::int_mul(AT, &min, &int(1)), Ok(min.clone())),
        ("-max", ops::int_neg(AT, &max), Ok(int(-i64::MAX))),
        // The errors.
        (
            "min - 1",
            ops::int_sub(AT, &min, &int(1)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "-1 * min",
            ops::int_mul(AT, &int(-1), &min),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "max * 2",
            ops::int_mul(AT, &max, &int(2)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "min / -1",
            ops::int_div(AT, &min, &int(-1)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        ("-min", ops::int_neg(AT, &min), Err(Code::INTEGER_OVERFLOW)),
        (
            "1 / 0",
            ops::int_div(AT, &int(1), &int(0)),
            Err(Code::DIVISION_BY_ZERO),
        ),
        (
            "1 % 0",
            ops::int_rem(AT, &int(1), &int(0)),
            Err(Code::DIVISION_BY_ZERO),
        ),
        (
            "min / 0",
            ops::int_div(AT, &min, &int(0)),
            Err(Code::DIVISION_BY_ZERO),
        ),
    ]);
}

#[test]
fn floats() {
    let (a, b) = (float(0.1), float(0.2));
    let zero = float(0.0);
    check(vec![
        // operators.yaml, "float arithmetic"
        (
            "a + b",
            ops::float_add(AT, &a, &b),
            Ok(float(0.30000000000000004)),
        ),
        ("a - b", ops::float_sub(AT, &a, &b), Ok(float(-0.1))),
        (
            "a * b",
            ops::float_mul(AT, &a, &b),
            Ok(float(0.020000000000000004)),
        ),
        ("a / b", ops::float_div(AT, &a, &b), Ok(float(0.5))),
        ("-a", Ok(ops::float_neg(&a)), Ok(float(-0.1))),
        // "there is no negative zero"
        ("-zero", Ok(ops::float_neg(&zero)), Ok(zero.clone())),
        (
            "zero * -1.0",
            ops::float_mul(AT, &zero, &float(-1.0)),
            Ok(zero.clone()),
        ),
        (
            "-1.0 + 1.0",
            ops::float_add(AT, &float(-1.0), &float(1.0)),
            Ok(zero.clone()),
        ),
        // A result that is too small is the nearest float.
        (
            "5e-324 / 2.0",
            ops::float_div(AT, &float(5e-324), &float(2.0)),
            Ok(zero.clone()),
        ),
        // The errors.
        (
            "1e308 * 10.0",
            ops::float_mul(AT, &float(1e308), &float(10.0)),
            Err(Code::NOT_FINITE),
        ),
        (
            "max + max",
            ops::float_add(AT, &float(f64::MAX), &float(f64::MAX)),
            Err(Code::NOT_FINITE),
        ),
        (
            "-max - max",
            ops::float_sub(AT, &float(-f64::MAX), &float(f64::MAX)),
            Err(Code::NOT_FINITE),
        ),
        (
            "1e300 / 1e-300",
            ops::float_div(AT, &float(1e300), &float(1e-300)),
            Err(Code::NOT_FINITE),
        ),
        (
            "0.0 / 0.0",
            ops::float_div(AT, &zero, &zero),
            Err(Code::DIVISION_BY_ZERO),
        ),
        (
            "1.0 / 0.0",
            ops::float_div(AT, &float(1.0), &zero),
            Err(Code::DIVISION_BY_ZERO),
        ),
    ]);
    // A negative zero has the bits of zero.
    let negative = ops::float_mul(AT, &zero, &float(-1.0)).unwrap();
    assert_eq!(negative.as_float().map(f64::to_bits), Some(0));
}

#[test]
fn durations() {
    let d = dur("1m30s");
    let smallest = Value::duration(i64::MIN);
    check(vec![
        // operators.yaml, "durations"
        (
            "d + 30s",
            ops::duration_add(AT, &d, &dur("30s")),
            Ok(dur("2m")),
        ),
        (
            "d - 2m",
            ops::duration_sub(AT, &d, &dur("2m")),
            Ok(dur("-30s")),
        ),
        ("d * 2", ops::duration_mul(AT, &d, &int(2)), Ok(dur("3m"))),
        (
            "d / 7",
            ops::duration_div(AT, &d, &int(7)),
            Ok(dur("12s857ms142us857ns")),
        ),
        ("-d", ops::duration_neg(AT, &d), Ok(dur("-1m30s"))),
        // "duration divided by duration"
        (
            "1m30s500ms / 1s",
            ops::duration_ratio(AT, &dur("1m30s500ms"), &dur("1s")),
            Ok(int(90)),
        ),
        (
            "-(1m30s500ms) / 1m",
            ops::duration_ratio(AT, &dur("-1m30s500ms"), &dur("1m")),
            Ok(int(-1)),
        ),
        // The errors.
        (
            "2562047h + 1h",
            ops::duration_add(AT, &dur("2562047h"), &dur("1h")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "smallest - 1ns",
            ops::duration_sub(AT, &smallest, &dur("1ns")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "2562047h * 2",
            ops::duration_mul(AT, &dur("2562047h"), &int(2)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "smallest / -1",
            ops::duration_div(AT, &smallest, &int(-1)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "-smallest",
            ops::duration_neg(AT, &smallest),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "smallest / -1ns",
            ops::duration_ratio(AT, &smallest, &dur("-1ns")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "d / 0",
            ops::duration_div(AT, &d, &int(0)),
            Err(Code::DIVISION_BY_ZERO),
        ),
        (
            "d / 0s",
            ops::duration_ratio(AT, &d, &dur("0s")),
            Err(Code::DIVISION_BY_ZERO),
        ),
    ]);
}

#[test]
fn datetimes() {
    let t = dt("2026-03-01T12:00:00Z");
    let u = dt("2024-02-28T23:59:59.5Z");
    let v = dt("2026-03-01T13:00:00.25Z");
    check(vec![
        // operators.yaml, "datetimes"
        (
            "t + 24h",
            ops::datetime_add(AT, &t, &dur("24h")),
            Ok(dt("2026-03-02T12:00:00Z")),
        ),
        (
            "1ns + u",
            ops::datetime_add(AT, &u, &dur("1ns")),
            Ok(dt("2024-02-28T23:59:59.500000001Z")),
        ),
        (
            "t - 60h",
            ops::datetime_sub(AT, &t, &dur("60h")),
            Ok(dt("2026-02-27T00:00:00Z")),
        ),
        // "difference of datetimes"
        ("t - v", ops::datetime_diff(AT, &t, &v), Ok(dur("-1h250ms"))),
        ("v - t", ops::datetime_diff(AT, &v, &t), Ok(dur("1h250ms"))),
        ("t - t", ops::datetime_diff(AT, &t, &t), Ok(dur("0s"))),
        // Across a second and before 1970.
        (
            "u + 500ms",
            ops::datetime_add(AT, &u, &dur("500ms")),
            Ok(dt("2024-02-29T00:00:00Z")),
        ),
        (
            "1969-12-31T23:59:59.75Z - 1s",
            ops::datetime_sub(AT, &dt("1969-12-31T23:59:59.75Z"), &dur("1s")),
            Ok(dt("1969-12-31T23:59:58.75Z")),
        ),
        (
            "0001-01-01T00:00:00Z + 1ns",
            ops::datetime_add(AT, &dt("0001-01-01T00:00:00Z"), &dur("1ns")),
            Ok(dt("0001-01-01T00:00:00.000000001Z")),
        ),
        // The errors.
        (
            "t - 1600-01-01T00:00:00Z",
            ops::datetime_diff(AT, &t, &dt("1600-01-01T00:00:00Z")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "9999-12-31T23:59:59Z + 1s",
            ops::datetime_add(AT, &dt("9999-12-31T23:59:59Z"), &dur("1s")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "0001-01-01T00:00:00Z - 1ns",
            ops::datetime_sub(AT, &dt("0001-01-01T00:00:00Z"), &dur("1ns")),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "9800-01-01T00:00:00Z + the largest duration",
            ops::datetime_add(AT, &dt("9800-01-01T00:00:00Z"), &Value::duration(i64::MAX)),
            Err(Code::INTEGER_OVERFLOW),
        ),
        (
            "t - the smallest duration",
            ops::datetime_sub(AT, &t, &Value::duration(i64::MIN)),
            Ok(dt("2318-06-11T11:47:16.854775808Z")),
        ),
    ]);
}

#[test]
fn order() {
    let s = |t: &str| Value::str(t);
    // The left operand, the right one, and a < b, a <= b, a > b, a >= b.
    let rows: Vec<(Value, Value, [bool; 4])> = vec![
        // operators.yaml, "comparison"
        (int(2), int(3), [true, true, false, false]),
        (int(2), int(2), [false, true, false, true]),
        (s("b"), s("a"), [false, false, true, true]),
        (s("b"), s("B"), [false, false, true, true]),
        // "strings are ordered by code point"
        (s("\u{FFFD}"), s("\u{1F600}"), [true, true, false, false]),
        (s("Z"), s("a"), [true, true, false, false]),
        (s("a"), s("aa"), [true, true, false, false]),
        (s(""), s(""), [false, true, false, true]),
        // The other ordered types.
        (float(-0.5), float(0.25), [true, true, false, false]),
        (float(1e-300), float(0.0), [false, false, true, true]),
        (dur("1m"), dur("60s"), [false, true, false, true]),
        (dur("-1ns"), dur("0s"), [true, true, false, false]),
        (
            dt("2026-03-01T12:00:00.5Z"),
            dt("2026-03-01T12:00:00Z"),
            [false, false, true, true],
        ),
        (
            dt("1969-12-31T23:59:59.9Z"),
            dt("1970-01-01T00:00:00Z"),
            [true, true, false, false],
        ),
    ];
    for (a, b, [lt, le, gt, ge]) in rows {
        let got = [
            ops::lt(&a, &b),
            ops::le(&a, &b),
            ops::gt(&a, &b),
            ops::ge(&a, &b),
        ];
        let want = [lt, le, gt, ge].map(Value::bool);
        assert_eq!(got, want, "{a:?} and {b:?}");
    }
    // A datetime compares by instant, so one from another offset is equal.
    assert_eq!(
        ops::eq(
            &dt("2026-03-01T13:00:00+01:00"),
            &dt("2026-03-01T12:00:00Z")
        ),
        Value::TRUE
    );
    assert_eq!(ops::eq(&dur("1m"), &dur("60s")), Value::TRUE);
}

#[test]
#[should_panic(expected = "has no order")]
fn bool_has_no_order() {
    ops::lt(&Value::TRUE, &Value::FALSE);
}

#[test]
fn membership() {
    let list = |items: Vec<Value>| Value::list(items);
    let a = list(vec![int(1), int(2)]);
    let m = Value::map(vec![(Value::str("x"), int(1))]).unwrap();
    let n = list(vec![Value::NULL, Value::str("b")]);
    let floats = list(vec![float(1.0), float(2.5)]);
    // operators.yaml, "membership" and "integer literals next to in"
    let rows: Vec<(&str, Value, bool)> = vec![
        ("1 in a", ops::in_list(&int(1), &a), true),
        ("3 in a", ops::in_list(&int(3), &a), false),
        ("x in m", ops::in_map(&Value::str("x"), &m), true),
        ("y in m", ops::in_map(&Value::str("y"), &m), false),
        ("null in n", ops::in_list(&Value::NULL, &n), true),
        ("a in n", ops::in_list(&Value::str("a"), &n), false),
        ("1.0 in floats", ops::in_list(&float(1.0), &floats), true),
        ("2.0 in floats", ops::in_list(&float(2.0), &floats), false),
        ("1 in []", ops::in_list(&int(1), &list(vec![])), false),
        // Under any, 1 and 1.0 are different values.
        (
            "1 in [1.0]",
            ops::in_list(&int(1), &list(vec![float(1.0)])),
            false,
        ),
        (
            "[1] in [[1], []]",
            ops::in_list(
                &list(vec![int(1)]),
                &list(vec![list(vec![int(1)]), list(vec![])]),
            ),
            true,
        ),
    ];
    for (name, got, want) in rows {
        assert_eq!(got, Value::bool(want), "{name}");
    }
}

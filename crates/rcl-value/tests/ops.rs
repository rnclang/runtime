//! The operators of slice 1, by the tables of the language
//! (gdx.md, sections 8.5, 8.8 and 10.4, and values.md, sections 3 and 9,
//! of the specification that Runcil ports).

use rcl_value::ops;
use rcl_value::value::{RecordType, StrRef, Value};
use rcl_value::{Code, Pos};

static PAIR_FIELDS: [StrRef; 2] = [StrRef::new("a"), StrRef::new("b")];
static PAIR: RecordType = RecordType::new("Pair", &PAIR_FIELDS);

fn pair(a: Value, b: Value) -> Value {
    Value::record(&PAIR, vec![a, b])
}

fn list(items: &[i64]) -> Value {
    Value::list(items.iter().map(|&n| Value::int(n)).collect())
}

#[test]
fn equality() {
    let rows: Vec<(&str, Value, Value, bool)> = vec![
        ("same int", Value::int(3), Value::int(3), true),
        ("other int", Value::int(3), Value::int(-3), false),
        ("true and true", Value::TRUE, Value::TRUE, true),
        ("true and false", Value::TRUE, Value::FALSE, false),
        (
            "same string",
            Value::str("web01"),
            Value::str("web01"),
            true,
        ),
        (
            "static and counted string",
            Value::from_static("ab"),
            Value::str("ab"),
            true,
        ),
        ("case differs", Value::str("a"), Value::str("A"), false),
        (
            "no normalization",
            Value::str("\u{e9}"),
            Value::str("e\u{301}"),
            false,
        ),
        (
            "empty strings",
            Value::str(""),
            Value::from_static(""),
            true,
        ),
        ("null and null", Value::NULL, Value::NULL, true),
        ("null and a value of T?", Value::NULL, Value::int(0), false),
        ("null and false", Value::NULL, Value::FALSE, false),
        ("int and string", Value::int(1), Value::str("1"), false),
        ("same list", list(&[1, 2]), list(&[1, 2]), true),
        ("other order", list(&[1, 2]), list(&[2, 1]), false),
        ("other length", list(&[1, 2]), list(&[1, 2, 3]), false),
        ("empty lists", list(&[]), list(&[]), true),
        (
            "nested lists",
            Value::list(vec![list(&[1]), list(&[])]),
            Value::list(vec![list(&[1]), list(&[])]),
            true,
        ),
        (
            "same record",
            pair(Value::int(1), Value::str("x")),
            pair(Value::int(1), Value::str("x")),
            true,
        ),
        (
            "missing in both",
            pair(Value::int(1), Value::MISSING),
            pair(Value::int(1), Value::MISSING),
            true,
        ),
        (
            "missing and null",
            pair(Value::int(1), Value::MISSING),
            pair(Value::int(1), Value::NULL),
            false,
        ),
        (
            "other field",
            pair(Value::int(1), Value::str("x")),
            pair(Value::int(2), Value::str("x")),
            false,
        ),
    ];
    for (name, a, b, equal) in rows {
        assert_eq!(ops::eq(&a, &b), Value::bool(equal), "{name}: ==");
        assert_eq!(ops::eq(&b, &a), Value::bool(equal), "{name}: == swapped");
        assert_eq!(ops::ne(&a, &b), Value::bool(!equal), "{name}: !=");
    }
}

#[test]
fn logical_operators() {
    assert_eq!(ops::not(&Value::TRUE), Value::FALSE);
    assert_eq!(ops::not(&Value::FALSE), Value::TRUE);
    assert!(ops::truth(&Value::TRUE));
    assert!(!ops::truth(&Value::FALSE));
}

#[test]
#[should_panic(expected = "needs a bool")]
fn no_truthiness() {
    ops::truth(&Value::int(1));
}

#[test]
fn integer_addition() {
    let at = Pos(7);
    let rows: Vec<(i64, i64, Result<i64, Code>)> = vec![
        (1, 2, Ok(3)),
        (-7, 2, Ok(-5)),
        (0, 0, Ok(0)),
        (i64::MAX, 0, Ok(i64::MAX)),
        (i64::MAX - 1, 1, Ok(i64::MAX)),
        (i64::MIN, 0, Ok(i64::MIN)),
        (i64::MAX, -1, Ok(i64::MAX - 1)),
        (i64::MIN, i64::MAX, Ok(-1)),
        (i64::MAX, 1, Err(Code::INTEGER_OVERFLOW)),
        (1, i64::MAX, Err(Code::INTEGER_OVERFLOW)),
        (i64::MIN, -1, Err(Code::INTEGER_OVERFLOW)),
        (i64::MIN, i64::MIN, Err(Code::INTEGER_OVERFLOW)),
    ];
    for (a, b, want) in rows {
        let got = ops::int_add(at, &Value::int(a), &Value::int(b));
        match want {
            Ok(sum) => assert_eq!(got, Ok(Value::int(sum)), "{a} + {b}"),
            Err(code) => {
                let err = got.expect_err("an overflow");
                assert_eq!((err.code, err.pos), (code, at), "{a} + {b}");
                assert_eq!(err.code.to_string(), "RCL4001");
                assert_eq!(err.code.name(), "IntegerOverflow");
            }
        }
    }
}

#[test]
fn string_concatenation() {
    let rows = [
        ("web", "01", "web01"),
        ("", "x", "x"),
        ("x", "", "x"),
        ("", "", ""),
        ("é", "😀", "é😀"),
    ];
    for (a, b, want) in rows {
        let got = ops::str_concat(&Value::str(a), &Value::str(b));
        assert_eq!(got.as_str(), Some(want), "{a:?} + {b:?}");
    }
}

#[test]
fn text_forms() {
    let rows: Vec<(Value, Option<&str>)> = vec![
        (Value::str("web01"), Some("web01")),
        (Value::str(""), Some("")),
        (Value::int(8080), Some("8080")),
        (Value::int(0), Some("0")),
        (Value::int(-5), Some("-5")),
        (Value::int(i64::MIN), Some("-9223372036854775808")),
        (Value::TRUE, Some("true")),
        (Value::FALSE, Some("false")),
        (Value::duration(5_400_000_000_000), Some("1h30m")),
        (Value::NULL, None),
        (Value::MISSING, None),
        (list(&[1]), None),
    ];
    for (v, want) in rows {
        assert_eq!(ops::text(&v).as_deref(), want, "{v:?}");
    }
}

#[test]
fn strings_with_insertions() {
    let rows: Vec<(Vec<Value>, &str)> = vec![
        (
            vec![
                Value::from_static("Hello, "),
                Value::str("World"),
                Value::from_static("!"),
            ],
            "Hello, World!",
        ),
        (vec![Value::from_static("port "), Value::int(22)], "port 22"),
        (vec![Value::from_static("ok="), Value::TRUE], "ok=true"),
        (vec![Value::str("only")], "only"),
        (vec![], ""),
    ];
    for (parts, want) in rows {
        assert_eq!(ops::str_build(&parts).as_str(), Some(want));
    }
}

#[test]
fn field_reads() {
    let r = pair(Value::int(1), Value::MISSING);
    assert_eq!(ops::field(&r, 0), Value::int(1));
    assert!(ops::field(&r, 1).is_missing());
}

/// A map literal: its keys are sorted, and the first key that equals an
/// earlier one is RCL4007 at its own position.
#[test]
fn maps_from_entries() {
    let entry = |k: &str, v: i64| (Value::str(k), Value::int(v));
    // The entries, the positions of the keys, and the map or the position
    // of the error.
    type Row = (Vec<(Value, Value)>, Vec<u32>, Result<&'static str, u32>);
    let rows: Vec<Row> = vec![
        (vec![], vec![], Ok(r#"{"$map":{}}"#)),
        (
            vec![entry("b", 2), entry("a", 1)],
            vec![4, 5],
            Ok(r#"{"$map":{"a":1,"b":2}}"#),
        ),
        (vec![entry("a", 1), entry("a", 2)], vec![4, 5], Err(5)),
        (
            vec![entry("a", 1), entry("b", 2), entry("b", 3), entry("a", 4)],
            vec![4, 5, 6, 7],
            Err(6),
        ),
    ];
    for (entries, positions, want) in rows {
        let positions: Vec<Pos> = positions.into_iter().map(Pos).collect();
        match (ops::map_new(entries, &positions), want) {
            (Ok(map), Ok(want)) => assert_eq!(rcl_value::value::notation::write(&map), want),
            (Err(e), Err(at)) => {
                assert_eq!(e.code, Code::DUPLICATE_KEY);
                assert_eq!(e.code.name(), "DuplicateKey");
                assert_eq!(e.pos, Pos(at));
            }
            (got, want) => panic!("got {got:?}, want {want:?}"),
        }
    }
}

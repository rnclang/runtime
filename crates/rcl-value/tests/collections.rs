//! Collections, maps, order, numbers and `default` (values.md, sections 4,
//! 8 and 11.1), with the rows of the evaluate cases `collections.yaml` and
//! of `additions.yaml` for `concat`.

use rcl_value::func::{self, collections as c, number, order};
use rcl_value::value::{Field, RecordType, Type, Value, notation, parse_datetime};
use rcl_value::{Code, EvalError, Pos};

const AT: Pos = Pos(11);

fn int(n: i64) -> Value {
    Value::int(n)
}

fn ints(items: &[i64]) -> Value {
    Value::list(items.iter().map(|&n| Value::int(n)).collect())
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|&s| Value::str(s)).collect())
}

fn float(x: f64) -> Value {
    Value::float(x).unwrap()
}

fn map(entries: &[(&str, Value)]) -> Value {
    Value::map(
        entries
            .iter()
            .map(|(k, v)| (Value::str(k), v.clone()))
            .collect(),
    )
    .unwrap()
}

fn error(got: Result<Value, EvalError>, code: Code) {
    let e = got.expect_err("an error");
    assert_eq!((e.code, e.pos), (code, AT), "{e}");
}

#[test]
fn functions_on_lists() {
    // collections.yaml, "functions on lists"
    let a = ints(&[3, 1, 2, 1]);
    let e = ints(&[]);
    let list = |items: Vec<Value>| Value::list(items);
    assert_eq!(c::len(&a), int(4));
    assert_eq!(c::unique(&a), ints(&[3, 1, 2]));
    assert_eq!(c::reverse(&a), ints(&[1, 2, 1, 3]));
    assert_eq!(order::sort(&a), ints(&[1, 1, 2, 3]));
    for (n, want) in [(2, ints(&[3, 1])), (9, a.clone()), (0, e.clone())] {
        assert_eq!(c::take(AT, &a, &int(n)), Ok(want), "take {n}");
    }
    for (n, want) in [(2, ints(&[2, 1])), (9, e.clone()), (0, a.clone())] {
        assert_eq!(c::drop(AT, &a, &int(n)), Ok(want), "drop {n}");
    }
    assert_eq!(
        c::flatten(&list(vec![a.clone(), e.clone(), ints(&[5])])),
        ints(&[3, 1, 2, 1, 5])
    );
    assert_eq!(
        c::chunk(AT, &a, &int(3)),
        Ok(list(vec![ints(&[3, 1, 2]), ints(&[1])]))
    );
    assert_eq!(c::chunk(AT, &e, &int(3)), Ok(list(vec![])));
    assert_eq!(c::chunk(AT, &a, &int(100)), Ok(list(vec![a.clone()])));
    assert_eq!(order::min_list(AT, &a), Ok(int(1)));
    assert_eq!(order::max_list(AT, &a), Ok(int(3)));
    assert_eq!(order::min(&[int(4), int(3), int(5)]), int(3));
    assert_eq!(order::max(&[int(4), int(3), int(5)]), int(5));
    assert_eq!(order::max(&[float(1.0), float(1.5)]), float(1.5));
    assert_eq!(order::min(&[Value::str("b")]), Value::str("b"));
}

#[test]
fn optional_access_to_a_list() {
    // collections.yaml, "optional access to a list"
    let a = ints(&[3, 1]);
    assert_eq!(c::first(&a), int(3));
    assert_eq!(c::last(&a), int(1));
    assert_eq!(c::at_index(&a, &int(1)), int(1));
    assert!(c::at_index(&a, &int(-1)).is_missing());
    assert!(c::at_index(&a, &int(2)).is_missing());
    assert!(c::at_index(&a, &int(i64::MIN)).is_missing());
    assert!(c::at_index(&a, &int(i64::MAX)).is_missing());
    let none = c::drop(AT, &a, &int(2)).unwrap();
    assert!(c::first(&none).is_missing());
    assert!(c::last(&none).is_missing());
}

#[test]
fn functions_on_maps() {
    // collections.yaml, "functions on maps"
    let m = map(&[("b", int(2)), ("a", int(1)), ("Z", int(3))]);
    let names = strs(&["a", "x"]);
    assert_eq!(c::len(&m), int(3));
    assert_eq!(c::keys(&m), strs(&["Z", "a", "b"]));
    assert_eq!(c::values(&m), ints(&[3, 1, 2]));
    let picked = c::pick(&m, &names);
    assert_eq!(picked, map(&[("a", int(1))]));
    assert_eq!(c::merge(&[m.clone(), picked, c::empty_map()]), m);
    assert_eq!(c::omit(&m, &names), map(&[("Z", int(3)), ("b", int(2))]));
    assert_eq!(c::at_key(&m, &Value::str("a")), int(1));
    assert!(c::at_key(&m, &Value::str("x")).is_missing());
    assert_eq!(notation::write(&c::empty_map()), r#"{"$map":{}}"#);
    assert_eq!(c::len(&c::empty_map()), int(0));
    assert_eq!(c::keys(&c::empty_map()), strs(&[]));
    // "merge takes the last entry"
    let a = map(&[("x", int(1)), ("y", int(2))]);
    let b = map(&[("y", int(3))]);
    assert_eq!(
        c::merge(&[a.clone(), b.clone()]),
        map(&[("x", int(1)), ("y", int(3))])
    );
    assert_eq!(c::merge(&[b, a.clone()]), a);
    assert_eq!(c::merge(std::slice::from_ref(&a)), a);
    assert_eq!(
        c::merge(&[
            map(&[("k", int(1))]),
            map(&[("k", int(2))]),
            map(&[("j", int(0)), ("k", int(3))]),
        ]),
        map(&[("j", int(0)), ("k", int(3))])
    );
    // "keys are in the order of code points"
    let m = map(&[("\u{FFFD}", int(1)), ("\u{1F600}", int(2)), ("a", int(3))]);
    assert_eq!(c::values(&m), ints(&[3, 1, 2]));
}

#[test]
fn len_counts_code_points_octets_elements_and_entries() {
    let rows = [
        // text.yaml, "code points"
        (Value::str("\u{E9}"), 1),
        (Value::str("e\u{301}"), 2),
        (Value::str("\u{1F600}"), 1),
        (Value::str(""), 0),
        (Value::bytes("h\u{E9}".as_bytes().to_vec()), 3),
        (Value::bytes(Vec::new()), 0),
        (strs(&["a", "b"]), 2),
    ];
    for (v, want) in rows {
        assert_eq!(c::len(&v), int(want), "{v:?}");
    }
}

#[test]
fn concat() {
    // additions.yaml, the cases of concat
    let x = strs(&["x"]);
    let y = strs(&["y", "x"]);
    let none = strs(&[]);
    let rows: Vec<(Vec<Value>, Value)> = vec![
        (vec![ints(&[1, 2]), ints(&[3])], ints(&[1, 2, 3])),
        (
            vec![y.clone(), none.clone(), x.clone(), y.clone()],
            strs(&["y", "x", "x", "y", "x"]),
        ),
        (vec![ints(&[]), ints(&[])], ints(&[])),
        (vec![ints(&[]), ints(&[1]), ints(&[])], ints(&[1])),
        (vec![ints(&[1, 1]), ints(&[1])], ints(&[1, 1, 1])),
        (vec![ints(&[1]), ints(&[2])], ints(&[1, 2])),
    ];
    for (lists, want) in rows {
        assert_eq!(c::concat(&lists), want, "{lists:?}");
    }
    // Lists of records.
    let server = RecordType::leak("Server", &["name", "port"]);
    let web = |name: &str, port: i64| Value::record(server, vec![Value::str(name), int(port)]);
    assert_eq!(
        c::concat(&[
            Value::list(vec![web("web01", 22)]),
            Value::list(vec![web("web02", 80), web("web01", 22)]),
        ]),
        Value::list(vec![web("web01", 22), web("web02", 80), web("web01", 22)])
    );
}

#[test]
fn unique_keeps_the_first_of_equal_values() {
    let server = RecordType::leak("Server", &["name", "port"]);
    let other = RecordType::leak("Other", &["port", "name", "region"]);
    let a = Value::record(server, vec![Value::str("a"), int(1)]);
    let same = Value::record(other, vec![int(1), Value::str("a"), Value::MISSING]);
    let b = Value::record(server, vec![Value::str("b"), int(1)]);
    let rows: Vec<(Value, Value)> = vec![
        (ints(&[]), ints(&[])),
        (strs(&["b", "a", "b", "a"]), strs(&["b", "a"])),
        (
            Value::list(vec![float(1.0), float(1.5), float(1.0)]),
            Value::list(vec![float(1.0), float(1.5)]),
        ),
        // Under any, 1 and 1.0 differ, and null is a value.
        (
            Value::list(vec![int(1), float(1.0), Value::NULL, int(1), Value::NULL]),
            Value::list(vec![int(1), float(1.0), Value::NULL]),
        ),
        (
            Value::list(vec![ints(&[1, 2]), ints(&[2, 1]), ints(&[1, 2])]),
            Value::list(vec![ints(&[1, 2]), ints(&[2, 1])]),
        ),
        (
            Value::list(vec![
                map(&[("a", int(1))]),
                map(&[("a", int(2))]),
                map(&[("a", int(1))]),
            ]),
            Value::list(vec![map(&[("a", int(1))]), map(&[("a", int(2))])]),
        ),
        // Records are equal by their fields, whatever their types.
        (
            Value::list(vec![a.clone(), b.clone(), same]),
            Value::list(vec![a, b]),
        ),
    ];
    for (items, want) in rows {
        assert_eq!(c::unique(&items), want, "{items:?}");
    }
}

#[test]
fn arguments_outside_the_domain() {
    let a = ints(&[1]);
    // collections.yaml, "arguments outside the domain of a function" and
    // "minimum of an empty list"
    error(c::chunk(AT, &a, &int(0)), Code::INVALID_ARGUMENT);
    error(c::chunk(AT, &a, &int(-1)), Code::INVALID_ARGUMENT);
    error(order::min_list(AT, &ints(&[])), Code::INVALID_ARGUMENT);
    error(order::max_list(AT, &ints(&[])), Code::INVALID_ARGUMENT);
    error(c::take(AT, &a, &int(-1)), Code::INVALID_ARGUMENT);
    error(c::drop(AT, &a, &int(i64::MIN)), Code::INVALID_ARGUMENT);
}

#[test]
fn sort_orders_every_ordered_type() {
    let dt = |t: &str| {
        let (secs, nanos) = parse_datetime(t).unwrap();
        Value::datetime(secs, nanos).unwrap()
    };
    let rows: Vec<(Value, Value)> = vec![
        (ints(&[]), ints(&[])),
        (
            strs(&["b", "\u{1F600}", "B", "\u{FFFD}", "a"]),
            strs(&["B", "a", "b", "\u{FFFD}", "\u{1F600}"]),
        ),
        (
            Value::list(vec![float(2.5), float(-1.0), float(0.0)]),
            Value::list(vec![float(-1.0), float(0.0), float(2.5)]),
        ),
        (
            Value::list(vec![Value::duration(5), Value::duration(-5)]),
            Value::list(vec![Value::duration(-5), Value::duration(5)]),
        ),
        (
            Value::list(vec![
                dt("2026-01-01T00:00:00.5Z"),
                dt("2026-01-01T00:00:00Z"),
                dt("1969-01-01T00:00:00Z"),
            ]),
            Value::list(vec![
                dt("1969-01-01T00:00:00Z"),
                dt("2026-01-01T00:00:00Z"),
                dt("2026-01-01T00:00:00.5Z"),
            ]),
        ),
    ];
    for (items, want) in rows {
        assert_eq!(order::sort(&items), want, "{items:?}");
    }
}

#[test]
fn sort_by_a_field() {
    let item = RecordType::leak("Item", &["name", "size", "note", "tag", "flag"]);
    let ty = Type::Record(
        item,
        vec![
            Type::String.into(),
            Type::Int.into(),
            Field {
                ty: Type::String,
                optional: true,
                default: None,
            },
            Type::Nullable(Box::new(Type::String)).into(),
            Type::Bool.into(),
        ],
    );
    let make = |name: &str, size: i64| {
        Value::record(
            item,
            vec![
                Value::str(name),
                int(size),
                Value::MISSING,
                Value::str("t"),
                Value::TRUE,
            ],
        )
    };
    let names = |v: &Value| -> Vec<String> {
        v.as_list()
            .unwrap()
            .iter()
            .map(|r| {
                r.as_record()
                    .unwrap()
                    .field("name")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    // collections.yaml, "sortBy is stable"
    let items = Value::list(vec![make("b", 1), make("a", 2), make("c", 1)]);
    let by = |field: &str| order::sort_by(AT, &items, &Value::str(field), &ty);
    assert_eq!(names(&by("size").unwrap()), ["b", "c", "a"]);
    assert_eq!(names(&by("name").unwrap()), ["a", "b", "c"]);
    let empty = Value::list(vec![]);
    assert_eq!(
        order::sort_by(AT, &empty, &Value::str("size"), &ty),
        Ok(empty.clone())
    );
    // "sortBy with a computed field": no such field, and fields that are
    // optional, nullable or not ordered. The type decides, also for an
    // empty list.
    for field in ["other", "note", "tag", "flag", ""] {
        error(by(field), Code::INVALID_ARGUMENT);
        error(
            order::sort_by(AT, &empty, &Value::str(field), &ty),
            Code::INVALID_ARGUMENT,
        );
    }
}

#[test]
fn rounding() {
    // collections.yaml, "rounding"
    let rows = [
        (2.5, [2, 3, 3]),
        (-2.5, [-3, -2, -3]),
        (1.2, [1, 2, 1]),
        (-1.2, [-2, -1, -1]),
        (0.5, [0, 1, 1]),
        (-0.5, [-1, 0, -1]),
        (0.49999999999999994, [0, 1, 0]),
        (-9223372036854775808.0, [i64::MIN, i64::MIN, i64::MIN]),
        (9223372036854774784.0, [9223372036854774784; 3]),
    ];
    for (x, [f, c, r]) in rows {
        let x = float(x);
        assert_eq!(number::floor(AT, &x), Ok(int(f)), "floor {x:?}");
        assert_eq!(number::ceil(AT, &x), Ok(int(c)), "ceil {x:?}");
        assert_eq!(number::round(AT, &x), Ok(int(r)), "round {x:?}");
    }
    // "rounding outside the range"
    for x in [1e19, 9223372036854775808.0, -9223372036854777856.0, -1e300] {
        let x = float(x);
        error(number::floor(AT, &x), Code::INTEGER_OVERFLOW);
        error(number::ceil(AT, &x), Code::INTEGER_OVERFLOW);
        error(number::round(AT, &x), Code::INTEGER_OVERFLOW);
    }
    // -2^63 - 0.5 is not a float; the float below -2^63 is 2048 away.
    error(
        number::floor(AT, &float(-9223372036854775808.0 - 2048.0)),
        Code::INTEGER_OVERFLOW,
    );
}

#[test]
fn default_and_expose() {
    // collections.yaml, "missing and null"
    let fallback = || Ok::<_, EvalError>(Value::str("d"));
    assert_eq!(func::default(Value::MISSING, fallback), Ok(Value::str("d")));
    assert_eq!(
        func::default(Value::str("x"), fallback),
        Ok(Value::str("x"))
    );
    assert_eq!(func::default(Value::NULL, fallback), Ok(Value::NULL));
    // The fallback runs only when it is used, and its error is the error of
    // the call.
    let failing = || Err(EvalError::new(Code::DIVISION_BY_ZERO, AT, "1 / 0"));
    assert_eq!(func::default(int(0), failing), Ok(int(0)));
    error(
        func::default(Value::MISSING, failing),
        Code::DIVISION_BY_ZERO,
    );
    assert_eq!(func::expose(Value::str("s")), Value::str("s"));
}

//! Tests of the value type through its public interface.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use rcl_value::value::{Kind, RecordType, StrRef, Stream, Type, Value, notation};

/// Counts the allocations of the current thread, so that a test can show
/// that something allocates nothing.
struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is the contract of `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is the contract of `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations() -> usize {
    ALLOCATIONS.with(Cell::get)
}

static HOST_FIELDS: [StrRef; 3] = [
    StrRef::new("name"),
    StrRef::new("port"),
    StrRef::new("$tag"),
];
static HOST: RecordType = RecordType::new("Host", &HOST_FIELDS);

fn float(x: f64) -> Value {
    Value::float(x).unwrap()
}

fn host_type() -> Type {
    Type::Record(
        &HOST,
        vec![
            Type::String.into(),
            Type::Int.into(),
            Type::Nullable(Box::new(Type::String)).into(),
        ],
    )
}

#[test]
fn a_value_is_two_words_and_can_be_shared() {
    fn shared<T: Send + Sync>() {}
    shared::<Value>();
    assert_eq!(size_of::<Value>(), 16);
    assert_eq!(align_of::<Value>(), 8);
}

#[test]
fn a_static_string_allocates_nothing() {
    let before = allocations();
    let v = Value::from_static("a literal of the scenario");
    let copy = v.clone();
    assert_eq!(copy.as_str(), Some("a literal of the scenario"));
    drop(v);
    drop(copy);
    let empty = Value::str("");
    assert_eq!(empty.as_str(), Some(""));
    drop(empty);
    assert_eq!(allocations(), before);
}

#[test]
fn copies_share_one_object() {
    let v = Value::str("text");
    let before = allocations();
    let copies: Vec<Value> = (0..10).map(|_| v.clone()).collect();
    assert_eq!(allocations(), before + 1, "only the vector allocates");
    assert!(copies.iter().all(|c| c.as_str() == Some("text")));
}

#[test]
fn values_cross_threads() {
    let list = Value::list(vec![Value::str("a"), Value::int(2)]);
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let mine = list.clone();
            std::thread::spawn(move || mine.as_list().map(<[Value]>::len))
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), Some(2));
    }
}

#[test]
fn accessors_check_the_kind() {
    let rows = [
        (Value::MISSING, Kind::Missing),
        (Value::NULL, Kind::Null),
        (Value::TRUE, Kind::Bool),
        (Value::int(7), Kind::Int),
        (Value::float(0.5).unwrap(), Kind::Float),
        (Value::duration(1), Kind::Duration),
        (Value::datetime(1, 2).unwrap(), Kind::Datetime),
        (Value::str("s"), Kind::String),
        (Value::bytes(vec![0]), Kind::Bytes),
        (Value::list(vec![]), Kind::List),
        (Value::map(vec![]).unwrap(), Kind::Map),
        (Value::UNKNOWN, Kind::Unknown),
        (Value::NOT_KEPT, Kind::NotKept),
    ];
    for (v, kind) in rows {
        assert_eq!(v.kind(), kind);
        assert_eq!(v.as_bool().is_some(), kind == Kind::Bool);
        assert_eq!(v.as_int().is_some(), kind == Kind::Int);
        assert_eq!(v.as_float().is_some(), kind == Kind::Float);
        assert_eq!(v.as_duration().is_some(), kind == Kind::Duration);
        assert_eq!(v.as_datetime().is_some(), kind == Kind::Datetime);
        assert_eq!(v.as_str().is_some(), kind == Kind::String);
        assert_eq!(v.as_bytes().is_some(), kind == Kind::Bytes);
        assert_eq!(v.as_list().is_some(), kind == Kind::List);
        assert_eq!(v.as_map().is_some(), kind == Kind::Map);
        assert!(v.as_record().is_none());
    }
}

/// Each level holds the level below twice, so the value has 2^60 leaves in
/// 60 objects. `is_known` looks at each object once.
#[test]
fn a_shared_part_is_searched_for_unknown_values_once() {
    static FIELDS: [StrRef; 2] = [StrRef::new("a"), StrRef::new("b")];
    static PAIR: RecordType = RecordType::new("Pair", &FIELDS);
    let mut value = Value::int(1);
    for _ in 0..20 {
        value = Value::list(vec![value.clone(), value]);
        value = Value::record(&PAIR, vec![value.clone(), value]);
        let entries = ["a", "b"].map(|key| (Value::str(key), value.clone()));
        value = Value::map(entries.into()).unwrap();
    }
    assert!(value.is_known());
    assert!(!Value::list(vec![value, Value::UNKNOWN]).is_known());
}

#[test]
fn bytes_and_maps_are_counted_and_shared() {
    let map = Value::map(vec![
        (Value::from_static("k"), Value::bytes(vec![1, 2])),
        (Value::str("l"), Value::list(vec![Value::str("x")])),
    ])
    .unwrap();
    let before = allocations();
    let copies: Vec<Value> = (0..10).map(|_| map.clone()).collect();
    assert_eq!(allocations(), before + 1, "only the vector allocates");
    drop(map);
    let handles: Vec<_> = copies
        .into_iter()
        .map(|mine| {
            std::thread::spawn(move || {
                let m = mine.as_map().unwrap();
                (
                    m.len(),
                    m.get("k").and_then(Value::as_bytes).map(<[u8]>::len),
                )
            })
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap(), (2, Some(2)));
    }
}

#[test]
fn records_hold_fields_by_index() {
    let r = Value::record(
        &HOST,
        vec![Value::str("web01"), Value::int(22), Value::MISSING],
    );
    let rec = r.as_record().unwrap();
    assert_eq!(rec.ty().name(), "Host");
    assert_eq!(rec.get(1), Some(&Value::int(22)));
    assert_eq!(rec.field("name"), Some(&Value::str("web01")));
    assert_eq!(rec.field("$tag"), Some(&Value::MISSING));
    assert_eq!(rec.field("nope"), None);
    let present: Vec<&str> = rec.present().map(|(n, _)| n).collect();
    assert_eq!(present, ["name", "port"]);
}

#[test]
fn records_of_other_types_are_equal_by_field_names() {
    let other = RecordType::leak("Other", &["port", "name", "extra"]);
    let a = Value::record(&HOST, vec![Value::str("w"), Value::int(1), Value::MISSING]);
    let b = Value::record(other, vec![Value::int(1), Value::str("w"), Value::MISSING]);
    assert_eq!(a, b);
    let c = Value::record(other, vec![Value::int(1), Value::str("w"), Value::NULL]);
    assert_ne!(a, c);
}

#[test]
#[should_panic(expected = "needs 3 fields")]
fn a_record_needs_every_field() {
    let _ = Value::record(&HOST, vec![Value::NULL]);
}

#[test]
fn the_notation_round_trips_every_kind() {
    let list_of_int = Type::List(Box::new(Type::Int));
    let rows: Vec<(Value, Type, &str)> = vec![
        (Value::MISSING, Type::Int, r#"{"$missing":true}"#),
        (Value::NULL, Type::Nullable(Box::new(Type::Int)), "null"),
        (Value::TRUE, Type::Bool, "true"),
        (Value::FALSE, Type::Bool, "false"),
        (Value::int(0), Type::Int, "0"),
        (Value::int(-42), Type::Int, "-42"),
        (
            Value::int(9_007_199_254_740_991),
            Type::Int,
            "9007199254740991",
        ),
        (
            Value::int(-9_007_199_254_740_991),
            Type::Int,
            "-9007199254740991",
        ),
        (
            Value::int(9_007_199_254_740_992),
            Type::Int,
            r#"{"$int":"9007199254740992"}"#,
        ),
        (
            Value::int(i64::MIN),
            Type::Int,
            r#"{"$int":"-9223372036854775808"}"#,
        ),
        (
            Value::duration(90_000_000_000),
            Type::Duration,
            r#"{"$duration":"1m30s"}"#,
        ),
        (Value::str(""), Type::String, r#""""#),
        (
            Value::str("a \"q\" \n é"),
            Type::String,
            r#""a \"q\" \n é""#,
        ),
        (Value::list(vec![]), list_of_int.clone(), "[]"),
        (
            Value::list(vec![Value::int(1), Value::MISSING, Value::int(3)]),
            list_of_int,
            r#"[1,{"$missing":true},3]"#,
        ),
        (
            Value::record(
                &HOST,
                vec![Value::str("web"), Value::int(22), Value::str("x")],
            ),
            host_type(),
            r#"{"name":"web","port":22,"$$tag":"x"}"#,
        ),
        (
            Value::record(&HOST, vec![Value::str("web"), Value::MISSING, Value::NULL]),
            host_type(),
            r#"{"name":"web","$$tag":null}"#,
        ),
        (
            Value::list(vec![Value::record(
                &HOST,
                vec![Value::MISSING, Value::MISSING, Value::MISSING],
            )]),
            Type::List(Box::new(host_type())),
            "[{}]",
        ),
        (Value::UNKNOWN, Type::String, r#"{"$unknown":true}"#),
        (Value::NOT_KEPT, Type::String, r#"{"$redacted":true}"#),
        (
            Value::list(vec![
                Value::NULL,
                Value::TRUE,
                Value::str("s"),
                Value::int(1),
            ]),
            Type::Any,
            r#"[null,true,"s",1]"#,
        ),
        (float(1.0), Type::Float, r#"{"$float":"1.0"}"#),
        (float(-0.1), Type::Float, r#"{"$float":"-0.1"}"#),
        (float(1e21), Type::Float, r#"{"$float":"1e+21"}"#),
        (float(5e-324), Type::Float, r#"{"$float":"5e-324"}"#),
        (
            Value::datetime(1_772_366_400, 500_000_000).unwrap(),
            Type::Datetime,
            r#"{"$datetime":"2026-03-01T12:00:00.5Z"}"#,
        ),
        (Value::bytes(vec![]), Type::Bytes, r#"{"$bytes":""}"#),
        (
            Value::bytes(b"foobar".to_vec()),
            Type::Bytes,
            r#"{"$bytes":"Zm9vYmFy"}"#,
        ),
        (
            Value::map(vec![]).unwrap(),
            Type::Map(Box::new(Type::Int)),
            r#"{"$map":{}}"#,
        ),
        (
            Value::map(vec![
                (Value::str("b"), Value::int(2)),
                (Value::str("$int"), Value::int(1)),
                (Value::str("a"), Value::MISSING),
            ])
            .unwrap(),
            Type::Map(Box::new(Type::Int)),
            r#"{"$map":{"$int":1,"a":{"$missing":true},"b":2}}"#,
        ),
        (
            Value::map(vec![(
                Value::str("h"),
                Value::record(&HOST, vec![Value::str("w"), Value::MISSING, Value::NULL]),
            )])
            .unwrap(),
            Type::Nullable(Box::new(Type::Map(Box::new(host_type())))),
            r#"{"$map":{"h":{"name":"w","$$tag":null}}}"#,
        ),
        (
            Value::list(vec![
                float(2.5),
                Value::duration(1),
                Value::datetime(0, 0).unwrap(),
                Value::bytes(vec![0xff]),
                Value::map(vec![(
                    Value::str("m"),
                    Value::map(vec![(Value::str("x"), Value::list(vec![]))]).unwrap(),
                )])
                .unwrap(),
            ]),
            Type::Any,
            concat!(
                r#"[{"$float":"2.5"},{"$duration":"1ns"},"#,
                r#"{"$datetime":"1970-01-01T00:00:00Z"},{"$bytes":"/w=="},"#,
                r#"{"$map":{"m":{"$map":{"x":[]}}}}]"#,
            ),
        ),
    ];
    for (value, ty, text) in rows {
        assert_eq!(notation::write(&value), text);
        let back = notation::read(text, &ty).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(back, value, "{text}");
        assert_eq!(back.kind(), value.kind(), "{text}");
    }
}

#[test]
fn the_reader_accepts_other_spellings_of_the_same_value() {
    let rows: Vec<(&str, Type, Value)> = vec![
        (r#"{"$int":"5"}"#, Type::Int, Value::int(5)),
        (r#"{"$int":"-0"}"#, Type::Int, Value::int(0)),
        ("-0", Type::Int, Value::int(0)),
        (r#" { "port" : 1 , "name" : "a" } "#, host_type(), {
            Value::record(&HOST, vec![Value::str("a"), Value::int(1), Value::MISSING])
        }),
        (
            r#"{"$duration":"90s"}"#,
            Type::Duration,
            Value::duration(90_000_000_000),
        ),
        (r#"{"$float":"3"}"#, Type::Float, float(3.0)),
        (r#"{"$float":"-0"}"#, Type::Float, float(0.0)),
        (r#"{"$float":"15E-8"}"#, Type::Float, float(1.5e-7)),
        (
            r#"{"$datetime":"2026-03-01T13:00:00+01:00"}"#,
            Type::Datetime,
            Value::datetime(1_772_366_400, 0).unwrap(),
        ),
        (
            r#"{"$map":{"b":1,"a":2}}"#,
            Type::Map(Box::new(Type::Int)),
            Value::map(vec![
                (Value::str("a"), Value::int(2)),
                (Value::str("b"), Value::int(1)),
            ])
            .unwrap(),
        ),
        (
            r#"{"$map":{"n":{"$int":"5"}}}"#,
            Type::Any,
            Value::map(vec![(Value::str("n"), Value::int(5))]).unwrap(),
        ),
    ];
    for (text, ty, value) in rows {
        assert_eq!(notation::read(text, &ty), Ok(value), "{text}");
    }
}

#[test]
fn the_reader_rejects_values_that_do_not_fit() {
    let rows: Vec<(&str, Type, u16, &str)> = vec![
        ("1.0", Type::Int, 6103, ""),
        ("1e3", Type::Int, 6103, ""),
        ("\"1\"", Type::Int, 6103, ""),
        ("null", Type::Int, 6103, ""),
        ("9223372036854775808", Type::Int, 6103, ""),
        (r#"{"$int":"1.5"}"#, Type::Int, 6103, ""),
        (r#"{"$int":5}"#, Type::Int, 6103, ""),
        (r#"{"$missing":false}"#, Type::Int, 6103, ""),
        (r#"{"$float":"1.0"}"#, Type::Int, 6103, ""),
        ("[1,\"a\"]", Type::List(Box::new(Type::Int)), 6103, "/1"),
        (r#"{"name":1}"#, host_type(), 6103, "/name"),
        (r#"{"other":1}"#, host_type(), 6103, ""),
        (r#"{"$tag":"x","name":"a"}"#, host_type(), 6103, ""),
        (r#"{"a":1}"#, Type::Any, 6103, ""),
        ("[1,]", Type::Any, 6101, ""),
        (r#"{"name":"a","name":"b"}"#, host_type(), 6102, ""),
        ("1.5", Type::Float, 6103, ""),
        ("1", Type::Float, 6103, ""),
        ("1.5", Type::Any, 6103, ""),
        (r#"{"$int":"1"}"#, Type::Float, 6103, ""),
        (r#"{"$float":"1.0"}"#, Type::Any, 0, ""),
        (r#"{"$float":1.5}"#, Type::Float, 6103, ""),
        (r#"{"$float":"1e400"}"#, Type::Float, 6103, ""),
        (r#"{"$float":"NaN"}"#, Type::Float, 6103, ""),
        (r#"{"$float":".5"}"#, Type::Float, 6103, ""),
        (
            r#"{"$datetime":"2026-02-29T00:00:00Z"}"#,
            Type::Datetime,
            6103,
            "",
        ),
        (
            r#"{"$datetime":"2026-03-01 12:00:00Z"}"#,
            Type::Datetime,
            6103,
            "",
        ),
        (
            r#"{"$datetime":"2026-03-01T12:00:00Z"}"#,
            Type::String,
            6103,
            "",
        ),
        (r#"{"$bytes":"Zg"}"#, Type::Bytes, 6103, ""),
        (r#"{"$bytes":"Zh=="}"#, Type::Bytes, 6103, ""),
        (r#""Zg==""#, Type::Bytes, 6103, ""),
        (r#"{"$map":[]}"#, Type::Map(Box::new(Type::Int)), 6103, ""),
        (
            r#"{"$map":{"a":"x"}}"#,
            Type::Map(Box::new(Type::Int)),
            6103,
            "/$map/a",
        ),
        (r#"{"$map":{"a/b":[1,"x"]}}"#, Type::Any, 0, ""),
        (
            r#"{"$map":{"a/b":[1,"x"]}}"#,
            Type::Map(Box::new(Type::List(Box::new(Type::Int)))),
            6103,
            "/$map/a~1b/1",
        ),
        (r#"{"$map":{"a":1}}"#, Type::Int, 6103, ""),
        (r#"{"a":1}"#, Type::Map(Box::new(Type::Int)), 6103, ""),
        (
            r#"{"$map":{"a":1,"a":2}}"#,
            Type::Map(Box::new(Type::Int)),
            6102,
            "",
        ),
    ];
    for (text, ty, code, pointer) in rows {
        if code == 0 {
            assert!(notation::read(text, &ty).is_ok(), "{text}");
            continue;
        }
        let err = notation::read(text, &ty).expect_err(text);
        assert_eq!(err.code.0, code, "{text}: {err}");
        assert_eq!(err.pointer, pointer, "{text}: {err}");
    }
}

/// A stream is written with its file and its session, or without the
/// session where a call names the machine. It equals its copies alone and
/// frees what it carries with the last of them. The notation reads none.
#[test]
fn a_stream_names_a_file_and_carries_its_source() {
    let source = Arc::new(7);
    let stream = |session| Value::stream(Stream::new("/a \"b\"", session, source.clone()));
    let v = stream("web");
    assert_eq!(
        notation::write(&v),
        r#"{"$stream":{"file":"/a \"b\"","session":"web"}}"#
    );
    assert_eq!(
        notation::write(&stream("")),
        r#"{"$stream":{"file":"/a \"b\""}}"#
    );
    let copy = v.clone();
    assert_eq!(copy, v);
    assert_ne!(v, stream("web"));
    let found = copy.as_stream().unwrap();
    assert_eq!((found.file(), found.session()), ("/a \"b\"", "web"));
    assert_eq!(found.source().downcast_ref::<i32>(), Some(&7));
    drop(v);
    assert_eq!(Arc::strong_count(&source), 2);
    drop(copy);
    assert_eq!(Arc::strong_count(&source), 1);
    assert!(Value::str("a").as_stream().is_none());
    assert!(notation::read(r#"{"$stream":{"file":"/a"}}"#, &Type::Any).is_err());
}

//! Tests of the value type through its public interface.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use rcl_rt::value::{Kind, RecordType, StrRef, Type, Value, notation};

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

fn host_type() -> Type {
    Type::Record(
        &HOST,
        vec![
            Type::String,
            Type::Int,
            Type::Nullable(Box::new(Type::String)),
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
        (Value::duration(1), Kind::Duration),
        (Value::str("s"), Kind::String),
        (Value::list(vec![]), Kind::List),
        (Value::UNKNOWN, Kind::Unknown),
        (Value::NOT_KEPT, Kind::NotKept),
    ];
    for (v, kind) in rows {
        assert_eq!(v.kind(), kind);
        assert_eq!(v.as_bool().is_some(), kind == Kind::Bool);
        assert_eq!(v.as_int().is_some(), kind == Kind::Int);
        assert_eq!(v.as_str().is_some(), kind == Kind::String);
        assert_eq!(v.as_list().is_some(), kind == Kind::List);
        assert!(v.as_record().is_none());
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
    ];
    for (text, ty, code, pointer) in rows {
        let err = notation::read(text, &ty).expect_err(text);
        assert_eq!(err.code.0, code, "{text}: {err}");
        assert_eq!(err.pointer, pointer, "{text}: {err}");
    }
}

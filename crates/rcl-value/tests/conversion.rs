//! Conversion and binding (values.md, sections 10 and 11).

use rcl_value::func::conversion::{bind, convert, dynamic, parse};
use rcl_value::func::json;
use rcl_value::value::{Field, RecordType, Type, Value};
use rcl_value::{Code, Pos};

const AT: Pos = Pos(17);

#[test]
fn scalar_text_round_trips() {
    for (ty, text, canonical) in [
        (Type::String, " 7 ", " 7 "),
        (Type::Bool, "true", "true"),
        (Type::Bool, "false", "false"),
        (Type::Int, "007", "7"),
        (Type::Int, "-9223372036854775808", "-9223372036854775808"),
        (Type::Float, "3", "3.0"),
        (Type::Float, "-0.0", "0.0"),
        (Type::Float, "1e-999", "0.0"),
        (Type::Float, "25e+1", "250.0"),
        (Type::Duration, "-90s", "-1m30s"),
        (
            Type::Datetime,
            "2026-03-01T13:00:00+01:00",
            "2026-03-01T12:00:00Z",
        ),
    ] {
        let v = parse(AT, text, &ty).unwrap();
        let s = convert(AT, &v, &Type::String).unwrap();
        assert_eq!(s.as_str(), Some(canonical), "{text}");
        assert_eq!(parse(AT, canonical, &ty).unwrap(), v);
    }
}

#[test]
fn parse_accepts_only_the_language_spelling() {
    for (ty, text) in [
        (Type::Int, " 1"),
        (Type::Int, "1 "),
        (Type::Int, "+1"),
        (Type::Int, "1_0"),
        (Type::Int, "1e3"),
        (Type::Int, "0x80"),
        (Type::Int, "9223372036854775808"),
        (Type::Float, ".2"),
        (Type::Float, "2."),
        (Type::Float, "nan"),
        (Type::Float, "1e999"),
        (Type::Bool, "True"),
        (Type::Bool, "yes"),
        (Type::Duration, "1d"),
        (Type::Datetime, "2026-03-01"),
    ] {
        let e = parse(AT, text, &ty).unwrap_err();
        assert_eq!((e.code, e.pos), (Code::CONVERSION_FAILED, AT), "{text}");
    }
}

#[test]
fn numeric_conversions_are_lossless_on_both_sides_of_the_boundary() {
    for i in [0, -1, 1 << 53, (1 << 53) + 2, i64::MIN, i64::MAX - 1023] {
        let x = convert(AT, &Value::int(i), &Type::Float).unwrap();
        assert_eq!(convert(AT, &x, &Type::Int).unwrap(), Value::int(i));
    }
    for i in [(1 << 53) + 1, -(1 << 53) - 1, i64::MAX, i64::MIN + 1] {
        let e = convert(AT, &Value::int(i), &Type::Float).unwrap_err();
        assert_eq!((e.code, e.pos), (Code::CONVERSION_FAILED, AT));
    }
    for x in [0.25, -1.5, 9223372036854775808.0, -1e20, 1e99] {
        let e = convert(AT, &Value::float(x).unwrap(), &Type::Int).unwrap_err();
        assert_eq!(e.code, Code::CONVERSION_FAILED, "{x}");
    }
}

#[test]
fn convert_checks_each_value_and_uses_utf8_for_bytes() {
    let source = json::decode(r#"{"k":["ž","a",null]}"#, &Type::Any).unwrap();
    let target = Type::parse("map[list[bytes?]]").unwrap();
    let bytes = convert(AT, &source, &target).unwrap();
    assert_eq!(json::encode(&bytes), r#"{"k":["xb4=","YQ==",null]}"#);
    assert_eq!(
        convert(AT, &bytes, &Type::parse("map[list[string?]]").unwrap()).unwrap(),
        source
    );
    for (v, t) in [
        (Value::bytes(vec![0xff]), Type::String),
        (Value::str("7"), Type::Int),
        (Value::NULL, Type::String),
        (source, Type::parse("map[list[bytes]]").unwrap()),
    ] {
        assert_eq!(
            convert(AT, &v, &t).unwrap_err().code,
            Code::CONVERSION_FAILED
        );
    }
}

#[test]
fn binding_uses_defaults_only_for_missing_fields() {
    let rt = RecordType::leak("Endpoint", &["port", "note", "weight", "group"]);
    let target = Type::Record(
        rt,
        vec![
            Field {
                default: Some(Value::int(22)),
                ..Type::Int.into()
            },
            Field {
                default: Some(Value::str("default")),
                ..Type::parse("string?").unwrap().into()
            },
            Type::Float.into(),
            Field {
                optional: true,
                ..Type::String.into()
            },
        ],
    );
    let value = json::decode(r#"{"note":null,"weight":2}"#, &Type::Any).unwrap();
    let record = bind(&value, &target).unwrap();
    assert_eq!(
        json::encode(&record),
        r#"{"port":22,"note":null,"weight":2.0}"#
    );
    assert_eq!(bind(&record, &target).unwrap(), record);
    let list = Value::list(vec![record.clone()]);
    let untyped = dynamic(&list);
    assert_eq!(
        json::encode(&untyped),
        r#"[{"note":null,"port":22,"weight":2.0}]"#
    );
    assert_eq!(
        bind(&untyped, &Type::List(Box::new(target.clone()))).unwrap(),
        list
    );
    let map = bind(&record, &Type::Map(Box::new(Type::Any))).unwrap();
    assert_eq!(map, dynamic(&record));
    let input = json::decode(r#"{"weight":1}"#, &Type::Any).unwrap();
    assert_eq!(
        json::encode(&bind(&input, &target).unwrap()),
        r#"{"port":22,"note":"default","weight":1.0}"#
    );
}

#[test]
fn binding_keeps_the_full_source_path_and_does_not_parse() {
    let rt = RecordType::leak("P", &["a"]);
    let item = Type::Record(rt, vec![Type::Int.into()]);
    let target = Type::Map(Box::new(Type::List(Box::new(item))));
    for (data, path) in [
        (r#"{"a":1,"b":1}"#, "/env~1~0/0/b"),
        ("{}", "/env~1~0/0/a"),
        (r#"{"a":null}"#, "/env~1~0/0/a"),
        (r#"{"a":"1"}"#, "/env~1~0/0/a"),
        (r#"{"a":1.0}"#, "/env~1~0/0/a"),
    ] {
        let data = json::decode(&format!(r#"{{"env/~":[{data}]}}"#), &Type::Any).unwrap();
        let e = bind(&data, &target).unwrap_err();
        assert_eq!((e.code, e.at.as_str()), (Code::INVALID_EXTERNAL_DATA, path));
    }
    let field = Type::Record(rt, vec![Type::Float.into()]);
    let data = json::decode(r#"{"a":9007199254740993}"#, &Type::Any).unwrap();
    let e = bind(&data, &field).unwrap_err();
    assert_eq!((e.code, e.at.as_str()), (Code::INVALID_EXTERNAL_DATA, "/a"));
}

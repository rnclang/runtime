//! Reading JSON and YAML documents into values (values.md, sections 12.3
//! and 13.2), and writing values as JSON (section 12.1).

use rcl_value::Code;
use rcl_value::func::document::{Located, Node, Placed};
use rcl_value::func::{json, yaml};
use rcl_value::value::{Field, RecordType, Type, Value, notation};

fn ty(text: &str) -> Type {
    Type::parse(text).unwrap()
}

#[test]
fn yaml_by_the_target_type() {
    let rows = [
        ("1.20", "string", r#""1.20""#),
        ("true", "string", r#""true""#),
        ("yes", "string", r#""yes""#),
        ("'true'", "string", r#""true""#),
        ("yes", "string?", r#""yes""#),
        ("~", "string?", "null"),
        ("", "string?", "null"),
        ("Null", "int?", "null"),
        ("'null'", "string?", r#""null""#),
        ("True", "bool", "true"),
        ("FALSE", "bool", "false"),
        ("010", "int", "10"),
        ("+5", "int", "5"),
        ("0o17", "int", "15"),
        ("0x1F", "int", "31"),
        (
            "-9223372036854775808",
            "int",
            r#"{"$int":"-9223372036854775808"}"#,
        ),
        ("1m30s", "duration", r#"{"$duration":"1m30s"}"#),
        ("[1, 2]", "list[int]", "[1,2]"),
        ("- a\n- 'b'\n", "list[string]", r#"["a","b"]"#),
        ("|\n  line\n", "string", r#""line\n""#),
        ("!!str 12", "string", r#""12""#),
        ("! true", "string", r#""true""#),
        ("!!int 12", "int", "12"),
        ("!<tag:yaml.org,2002:str> 12", "string", r#""12""#),
        ("--- 5\n...\n", "int", "5"),
        ("[a, 1, true, ~, '2']", "any", r#"["a",1,true,null,"2"]"#),
        ("- &x a\n- *x\n", "list[string]", r#"["a","a"]"#),
        ("- &x [1, 2]\n- *x\n", "list[list[int]]", "[[1,2],[1,2]]"),
    ];
    for (text, t, want) in rows {
        let got = yaml::decode(text, &ty(t)).unwrap_or_else(|e| panic!("{text:?} as {t}: {e}"));
        assert_eq!(notation::write(&got), want, "{text:?} as {t}");
    }
}

#[test]
fn yaml_errors() {
    let rows = [
        ("yes", "bool", Code::INVALID_EXTERNAL_DATA, ""),
        ("1.0", "int", Code::INVALID_EXTERNAL_DATA, ""),
        (
            "9223372036854775808",
            "int",
            Code::INVALID_EXTERNAL_DATA,
            "",
        ),
        ("'5'", "int", Code::INVALID_EXTERNAL_DATA, ""),
        ("~", "string", Code::INVALID_EXTERNAL_DATA, ""),
        ("[1, x]", "list[int]", Code::INVALID_EXTERNAL_DATA, "/1"),
        ("[a", "string", Code::MALFORMED_DOCUMENT, ""),
        (
            "a: 1\na: 2\n",
            "any",
            Code::DUPLICATE_DOCUMENT_KEY,
            "line 2, column 1",
        ),
        (
            "? [a]\n: 1\n",
            "any",
            Code::UNSUPPORTED_DOCUMENT,
            "line 1, column 3",
        ),
        (
            "--- 1\n--- 2\n",
            "int",
            Code::UNSUPPORTED_DOCUMENT,
            "line 2, column 1",
        ),
        (
            "!!binary aGk=",
            "string",
            Code::UNSUPPORTED_DOCUMENT,
            "line 1, column 1",
        ),
        (
            "!custom x",
            "string",
            Code::UNSUPPORTED_DOCUMENT,
            "line 1, column 1",
        ),
        (
            "!!seq x",
            "string",
            Code::UNSUPPORTED_DOCUMENT,
            "line 1, column 1",
        ),
        ("*x", "string", Code::MALFORMED_DOCUMENT, ""),
    ];
    for (text, t, code, at) in rows {
        let e = yaml::decode(text, &ty(t)).expect_err(text);
        assert_eq!(e.code, code, "{text:?}: {e}");
        if !at.is_empty() {
            assert_eq!(e.at, at, "{text:?}: {e}");
        }
    }
}

#[test]
fn yaml_limits() {
    let deep = format!("{}1{}", "[".repeat(300), "]".repeat(300));
    let e = yaml::decode(&deep, &Type::Any).unwrap_err();
    assert_eq!(e.code, Code::LIMIT_EXCEEDED, "{e}");

    // Each level doubles the size: the aliases would make 2^30 nodes.
    let mut laughs = String::from("a0: &a0 [x, x]\n");
    for i in 1..30 {
        laughs.push_str(&format!("a{i}: &a{i} [*a{}, *a{}]\n", i - 1, i - 1));
    }
    let e = yaml::parse(&laughs).unwrap_err();
    assert_eq!(e.code, Code::LIMIT_EXCEEDED, "{e}");
}

#[test]
fn the_merge_key_is_an_ordinary_key() {
    let node = yaml::parse("base: &b {a: 1}\nother:\n  <<: *b\n").unwrap();
    let rcl_value::func::document::Node::Object(members) = node else {
        panic!("not an object");
    };
    let rcl_value::func::document::Node::Object(other) = &members[1].1 else {
        panic!("not an object");
    };
    assert_eq!(other[0].0, "<<");
}

#[test]
fn json_by_the_target_type() {
    let point = RecordType::leak("Point", &["x", "label"]);
    let rows: Vec<(&str, Type, &str)> = vec![
        ("1", ty("int"), "1"),
        ("-0", ty("int"), "0"),
        ("null", ty("int?"), "null"),
        (r#""1m""#, ty("duration"), r#"{"$duration":"1m"}"#),
        (r#"["a"]"#, ty("list[string]"), r#"["a"]"#),
        (
            r#"{"label": "p", "x": 2}"#,
            Type::Record(point, vec![Type::Int.into(), Type::String.into()]),
            r#"{"x":2,"label":"p"}"#,
        ),
    ];
    for (text, t, want) in rows {
        let got = json::decode(text, &t).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(notation::write(&got), want, "{text}");
    }
    let errors: Vec<(&str, Type, Code, &str)> = vec![
        ("1.0", ty("int"), Code::INVALID_EXTERNAL_DATA, ""),
        ("1e3", ty("int"), Code::INVALID_EXTERNAL_DATA, ""),
        ("true", ty("string"), Code::INVALID_EXTERNAL_DATA, ""),
        (r#"{"a":1,}"#, ty("any"), Code::MALFORMED_DOCUMENT, "byte 7"),
        (
            r#"{"a":1,"a":2}"#,
            ty("any"),
            Code::DUPLICATE_DOCUMENT_KEY,
            "",
        ),
        (
            r#"{"x": 1, "y": 2}"#,
            Type::Record(point, vec![Type::Int.into(), Type::String.into()]),
            Code::INVALID_EXTERNAL_DATA,
            "/y",
        ),
        (
            r#"{"x": 1}"#,
            Type::Record(point, vec![Type::Int.into(), Type::String.into()]),
            Code::INVALID_EXTERNAL_DATA,
            "",
        ),
        (
            r#"[[1, "a/b"]]"#,
            ty("list[list[int]]"),
            Code::INVALID_EXTERNAL_DATA,
            "/0/1",
        ),
    ];
    for (text, t, code, at) in errors {
        let e = json::decode(text, &t).expect_err(text);
        assert_eq!(e.code, code, "{text}: {e}");
        if !at.is_empty() {
            assert_eq!(e.at, at, "{text}: {e}");
        }
    }
}

#[test]
fn decoding_distinguishes_optional_fields_from_nullable_fields() {
    let record = RecordType::leak("Endpoint", &["label", "port"]);
    let endpoint = Type::Record(
        record,
        vec![
            Field {
                ty: Type::String,
                optional: true,
                default: None,
            },
            ty("int?").into(),
        ],
    );
    for decode in [json::decode, yaml::decode] {
        let value = decode(r#"{"port":null}"#, &endpoint).expect("label is optional");
        assert_eq!(
            value,
            Value::record(record, vec![Value::MISSING, Value::NULL])
        );
        let error = decode("{}", &endpoint).expect_err("port is required");
        assert_eq!(error.code, Code::INVALID_EXTERNAL_DATA);
        assert!(error.to_string().contains("port"), "{error}");
        let error = decode(r#"{"label":null,"port":80}"#, &endpoint)
            .expect_err("a present label must be a string");
        assert_eq!(error.code, Code::INVALID_EXTERNAL_DATA);
        assert_eq!(error.at, "/label");
    }
}

#[test]
fn json_text_of_values() {
    let rt = RecordType::leak("R", &["a", "b", "c"]);
    let rows = [
        (Value::NULL, "null"),
        (Value::int(-3), "-3"),
        (Value::int(i64::MAX), "9223372036854775807"),
        (
            Value::str("a\"\\\n\u{1}/<>&\u{2028}"),
            "\"a\\\"\\\\\\n\\u0001/<>&\u{2028}\"",
        ),
        (Value::duration(90_000_000_000), r#""1m30s""#),
        (
            Value::list(vec![Value::TRUE, Value::list(vec![])]),
            "[true,[]]",
        ),
        (
            Value::record(rt, vec![Value::int(1), Value::MISSING, Value::NULL]),
            r#"{"a":1,"c":null}"#,
        ),
    ];
    for (value, want) in rows {
        assert_eq!(json::encode(&value), want);
    }
}

/// Every key and every scalar of a document as `text@line:column`, in order.
fn places(document: &Placed) -> String {
    fn walk(node: Located<'_>, out: &mut Vec<String>) {
        if let Node::Str(text) | Node::Plain(text) = node.node {
            let at = node.place();
            out.push(format!("{text}@{}:{}", at.line, at.column));
        }
        for item in node.items() {
            walk(item, out);
        }
        for (key, at, value) in node.members() {
            out.push(format!("{key}@{}:{}", at.line, at.column));
            walk(value, out);
        }
    }
    let mut out = Vec::new();
    walk(document.root(), &mut out);
    out.join(" ")
}

#[test]
fn every_value_has_its_place() {
    let yaml_rows = [
        (
            "a: x\nb:\n  - y\n  - [z, w]\nc: v\n",
            "a@1:1 x@1:4 b@2:1 y@3:5 z@4:6 w@4:9 c@5:1 v@5:4",
        ),
        // A column counts code points.
        ("{é: ü, b: 'x'}", "é@1:2 ü@1:5 b@1:8 x@1:11"),
        // An alias repeats the places of its anchor, also within another.
        (
            "a: &a [x, y]\nb: &b {k: *a}\nc: [*b, z]\n",
            "a@1:1 x@1:8 y@1:11 b@2:1 k@2:8 x@1:8 y@1:11 c@3:1 k@2:8 x@1:8 y@1:11 z@3:9",
        ),
    ];
    for (text, want) in yaml_rows {
        assert_eq!(places(&yaml::parse_placed(text).unwrap()), want, "{text:?}");
    }
    let text =
        "{\"a\": \"x\",\n \"é\": [\"ü\", {\"b\":\"y\"}, \"z\"],\r\n \"c\": {}, \"d\": \"w\"}";
    let want = "a@1:2 x@1:7 é@2:2 ü@2:8 b@2:14 y@2:18 z@2:24 c@3:2 d@3:11 w@3:16";
    assert_eq!(places(&json::parse_placed(text).unwrap()), want);
}

#[test]
fn an_error_of_the_syntax_has_its_place() {
    let place = |e: rcl_value::func::document::DecodeError| {
        let at = e.place.expect("a place");
        (e.code, at.line, at.column)
    };
    let rows = [
        ("a: 1\na: 2\n", (Code(6102), 2, 1)),
        ("a: 1\n---\nb: 2\n", (Code(6105), 2, 1)),
    ];
    for (text, want) in rows {
        assert_eq!(
            place(yaml::parse_placed(text).unwrap_err()),
            want,
            "{text:?}"
        );
    }
    let error = json::parse_placed("{\"a\": 1,\n \"a\": 2}").unwrap_err();
    assert_eq!(place(error), (Code(6102), 2, 2));
}

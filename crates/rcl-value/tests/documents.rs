//! The document examples in conformance/evaluate/documents.yaml.

use std::sync::Arc;

use rcl_value::func::document::Node;
use rcl_value::func::{conversion, json, yaml};
use rcl_value::value::{Field, RecordType, Type, Value};
use rcl_value::{Code, Pos};

fn ty(text: &str) -> Type {
    Type::parse(text).expect("a standard type")
}

#[test]
fn dynamic_documents_keep_the_number_kind_and_sort_map_keys() {
    let v = json::decode(
        r#"[1, -0, 1.0, 1e3, "a", true, null, {"b": [], "a": {}}]"#,
        &Type::Any,
    )
    .unwrap();
    assert_eq!(
        json::encode(&v),
        r#"[1,0,1.0,1000.0,"a",true,null,{"a":{},"b":[]}]"#
    );
    let v = yaml::decode(r#"[null, ~, Null, true, FALSE, yes, off, 10, 010, +5, -3, 0o17, 0xfF, 1.5, .5, 5., 1e3, +1.5E-1, 1_000, 0b1, 2026-03-01, 12:30, "1", 'true', tRue]"#, &Type::Any).unwrap();
    assert_eq!(
        json::encode(&v),
        r#"[null,null,null,true,false,"yes","off",10,10,5,-3,15,255,1.5,0.5,5.0,1000.0,0.15,"1_000","0b1","2026-03-01","12:30","1","true","tRue"]"#
    );
}

#[test]
fn floats_can_round_but_integers_and_any_are_exact() {
    for decode in [json::decode, yaml::decode] {
        assert_eq!(
            decode("9007199254740993", &Type::Any).unwrap(),
            Value::int(9_007_199_254_740_993)
        );
        assert_eq!(
            decode("9007199254740993", &Type::Float).unwrap().as_float(),
            Some(9_007_199_254_740_992.0)
        );
        assert_eq!(
            decode("9223372036854775808", &Type::Float)
                .unwrap()
                .as_float(),
            Some(9223372036854775808.0)
        );
        for text in ["9223372036854775808", "-9223372036854775809", "1e999"] {
            assert_eq!(
                decode(text, &Type::Any).unwrap_err().code,
                Code::INVALID_EXTERNAL_DATA
            );
        }
        for text in ["1.0", "1e3", "\"1\""] {
            assert_eq!(
                decode(text, &Type::Int).unwrap_err().code,
                Code::INVALID_EXTERNAL_DATA
            );
        }
    }
    for text in [".inf", "-.Inf", "+.INF", ".NaN", ".nan"] {
        assert_eq!(
            yaml::decode(text, &Type::Any).unwrap_err().code,
            Code::INVALID_EXTERNAL_DATA,
            "{text}"
        );
    }
    assert_eq!(
        yaml::decode("'.inf'", &Type::Any).unwrap(),
        Value::str(".inf")
    );
}

#[test]
fn documents_decode_datetime_and_base64_only_for_those_targets() {
    let rt = RecordType::leak("All", &["b", "t", "n", "f"]);
    let types = Type::Record(
        rt,
        vec![
            Type::Bytes.into(),
            Type::Datetime.into(),
            ty("int?").into(),
            Type::Float.into(),
        ],
    );
    let text = r#"{"b":"AQI=","t":"2026-03-01T13:00:00+01:00","n":null,"f":1e2}"#;
    for decode in [json::decode, yaml::decode] {
        let v = decode(text, &types).unwrap();
        assert_eq!(
            json::encode(&v),
            r#"{"b":"AQI=","t":"2026-03-01T12:00:00Z","n":null,"f":100.0}"#
        );
        let dynamic = decode(text, &Type::Any).unwrap();
        assert_eq!(
            dynamic.as_map().unwrap().get("b"),
            Some(&Value::str("AQI="))
        );
        assert_eq!(
            decode("\"AQI\"", &Type::Bytes).unwrap_err().code,
            Code::INVALID_EXTERNAL_DATA
        );
        assert_eq!(
            decode("\"yesterday\"", &Type::Datetime).unwrap_err().code,
            Code::INVALID_EXTERNAL_DATA
        );
    }
}

fn server() -> Type {
    fn default(ty: Type, value: Value) -> Field {
        Field {
            default: Some(value),
            ..ty.into()
        }
    }
    let check = Type::Record(
        RecordType::leak("Check", &["path", "interval"]),
        vec![
            Type::String.into(),
            default(Type::Duration, Value::duration(30_000_000_000)),
        ],
    );
    Type::Record(
        RecordType::leak(
            "Server",
            &["name", "port", "weight", "labels", "checks", "note"],
        ),
        vec![
            Type::String.into(),
            default(Type::Int, Value::int(22)),
            Field {
                optional: true,
                ..Type::Float.into()
            },
            ty("map[string]").into(),
            Type::List(Box::new(check)).into(),
            default(ty("string?"), Value::NULL),
        ],
    )
}

#[test]
fn the_two_writers_preserve_record_order_and_defaults_and_sort_maps() {
    let t = server();
    let v = json::decode(r#"{"labels":{"b":"2","a":"1"},"name":"web\u0001\"<é>\u007f","weight":2,"checks":[{"path":"/health","interval":"90s"},{"path":"/"}]}"#,&t).unwrap();
    let compact = concat!(
        r#"{"name":"web\u0001\"<é>"#,
        "\u{7f}",
        r#"","port":22,"weight":2.0,"labels":{"a":"1","b":"2"},"checks":[{"path":"/health","interval":"1m30s"},{"path":"/","interval":"30s"}],"note":null}"#
    );
    assert_eq!(json::encode(&v), compact);
    assert_eq!(json::encode_indent(Pos(2), &v, 0).unwrap(), compact);
    let pretty = json::encode_indent(Pos(2), &v, 2).unwrap();
    assert_eq!(
        pretty,
        r#"{
  "name": "web\u0001\"<é>DEL",
  "port": 22,
  "weight": 2.0,
  "labels": {
    "a": "1",
    "b": "2"
  },
  "checks": [
    {
      "path": "/health",
      "interval": "1m30s"
    },
    {
      "path": "/",
      "interval": "30s"
    }
  ],
  "note": null
}"#
        .replace("DEL", "\u{7f}")
    );
    let block = yaml::encode(&v);
    assert_eq!(
        block,
        r#"name: "web\u0001\"<é>\u007f"
port: 22
weight: 2.0
labels:
  a: "1"
  b: "2"
checks:
  - path: "/health"
    interval: "1m30s"
  - path: "/"
    interval: "30s"
note: null
"#
    );
    assert_eq!(json::decode(&pretty, &t).unwrap(), v);
    assert_eq!(yaml::decode(&block, &t).unwrap(), v);

    let v = yaml::decode(
        "name: 1.20\nport: 0x50\nlabels: {a: yes, b: 010, c: true}\nchecks: []\nnote: ~\n",
        &t,
    )
    .unwrap();
    assert_eq!(
        json::encode(&v),
        r#"{"name":"1.20","port":80,"labels":{"a":"yes","b":"010","c":"true"},"checks":[],"note":null}"#
    );
    let e = json::decode(r#"{"name":"a","port":null,"labels":{},"checks":[]}"#, &t).unwrap_err();
    assert_eq!(
        (e.code, e.at.as_str()),
        (Code::INVALID_EXTERNAL_DATA, "/port")
    );
}

#[test]
fn indentation_bounds_and_empty_collections() {
    let v = Value::list(vec![Value::int(1)]);
    for n in [-1, 17, i64::MAX, i64::MIN] {
        let e = json::encode_indent(Pos(33), &v, n).unwrap_err();
        assert_eq!((e.pos, e.code), (Pos(33), Code::INVALID_ARGUMENT));
    }
    assert_eq!(
        json::encode_indent(Pos(33), &v, 16).unwrap(),
        "[\n                1\n]"
    );
    let data = json::decode("[[],{}]", &Type::Any).unwrap();
    assert_eq!(
        json::encode_indent(Pos(0), &data, 1).unwrap(),
        "[\n [],\n {}\n]"
    );
    let empty = Value::record(
        RecordType::leak("Empty", &["optional"]),
        vec![Value::MISSING],
    );
    assert_eq!(json::encode_indent(Pos(0), &empty, 2).unwrap(), "{}");
    assert_eq!(yaml::encode(&empty), "{}\n");
}

#[test]
fn yaml_quotes_words_and_escapes_control_characters_in_strings_and_keys() {
    let words = [
        "true",
        "No",
        "web-1.2_a",
        "1a",
        "",
        "a b",
        "null",
        "~",
        "-a",
        "é",
        "nan",
        "y",
        "a:b",
        "line\nline",
        "\u{2028}\u{feff}\u{fffe}",
        "x",
    ];
    let v = Value::list(words.into_iter().map(Value::str).collect());
    let text = yaml::encode(&v);
    assert_eq!(
        text,
        r#"- "true"
- "No"
- web-1.2_a
- "1a"
- ""
- "a b"
- "null"
- "~"
- "-a"
- "é"
- "nan"
- "y"
- "a:b"
- "line\nline"
- "\u2028\ufeff\ufffe"
- x
"#
    );
    assert_eq!(yaml::decode(&text, &Type::Any).unwrap(), v);
    let special = Value::str("\u{7f}\u{85}\u{9f}\u{2029}\u{ffff}");
    assert_eq!(
        yaml::encode(&special),
        "\"\\u007f\\u0085\\u009f\\u2029\\uffff\"\n"
    );
    assert_eq!(
        json::encode(&special),
        "\"\u{7f}\u{85}\u{9f}\u{2029}\u{ffff}\""
    );
    let v = json::decode(
        r#"[[1,[2,[]]],{"x":{},"y":[{"a":1,"b":[3]}]},[]]"#,
        &Type::Any,
    )
    .unwrap();
    let text = yaml::encode(&v);
    assert_eq!(
        text,
        "- - 1\n  - - 2\n    - []\n- x: {}\n  \"y\":\n    - a: 1\n      b:\n        - 3\n- []\n"
    );
    assert_eq!(yaml::decode(&text, &Type::Any).unwrap(), v);
}

#[test]
fn pointers_select_after_parsing_and_keep_the_original_path_on_error() {
    let source = r#"{"a/b":[0,{"m~n":7}],"":"empty","~1":42,"01":5}"#;
    for decode in [json::decode_at, yaml::decode_at] {
        assert_eq!(
            decode(source, &Type::Int, "/a~1b/1/m~0n").unwrap(),
            Value::int(7)
        );
        assert_eq!(
            decode(source, &Type::String, "/").unwrap(),
            Value::str("empty")
        );
        assert_eq!(decode(source, &Type::Int, "/~01").unwrap(), Value::int(42));
        assert_eq!(decode(source, &Type::Int, "/01").unwrap(), Value::int(5));
        for path in [
            "no slash",
            "/~2",
            "/~",
            "/unknown/a~",
            "/a~1b/0/~9",
            "/~00/~x",
        ] {
            let e = decode(source, &Type::Any, path).unwrap_err();
            assert_eq!((e.code, e.at.as_str()), (Code::INVALID_ARGUMENT, path));
        }
        for path in [
            "/a~1b/",
            "/a~1b/-",
            "/a~1b/01",
            "/a~1b/+1",
            "/a~1b/0/key",
            "/a~1b/2",
            "/unknown",
            "/unknown/~01",
            "/unknown//",
            "/~0~1",
            "/a~1b/9999999999999999999999",
        ] {
            let e = decode(source, &Type::Any, path).unwrap_err();
            assert_eq!((e.code, e.at.as_str()), (Code::PATH_NOT_FOUND, path));
        }
        let e = decode(source, &ty("map[bool]"), "/a~1b/1").unwrap_err();
        assert_eq!(
            (e.code, e.at.as_str()),
            (Code::INVALID_EXTERNAL_DATA, "/a~1b/1/m~0n")
        );
        assert!(e.message.contains("bool"), "{e}");
        let e = decode(r#"{"x":1,"others":{"a":1,"a":2}}"#, &Type::Int, "/~bad").unwrap_err();
        assert_eq!(e.code, Code::DUPLICATE_DOCUMENT_KEY);
        let e = decode(r#"{"x":1,"others":{"a":1,"a":2}}"#, &Type::Int, "/x").unwrap_err();
        assert_eq!(e.code, Code::DUPLICATE_DOCUMENT_KEY);
        let e = decode(r#"{"z":true,"a":"x"}"#, &ty("map[int]"), "").unwrap_err();
        assert_eq!(e.at, "/z", "the first error is in document order");
    }
    let text = "a:\n  - 1\n  - 80: 1.0\n";
    assert_eq!(
        yaml::decode_at(text, &Type::String, "/a/1/80").unwrap(),
        Value::str("1.0")
    );
}

#[test]
fn yaml_mappings_anchors_and_tags() {
    let v = yaml::decode(
        "a: |\n  x\n  y\nb: >-\n  x\n  y\nc: &c [1]\nd: *c\n<<: {e: 1}\n80: p\ntrue: q\n",
        &Type::Any,
    )
    .unwrap();
    assert_eq!(
        json::encode(&v),
        r#"{"80":"p","<<":{"e":1},"a":"x\ny\n","b":"x y","c":[1],"d":[1],"true":"q"}"#
    );
    let v = yaml::decode("- !!str 5\n- ! 6\n- !!int 7\n- &a ! 8\n", &ty("list[any]")).unwrap();
    assert_eq!(json::encode(&v), r#"["5","6",7,"8"]"#);
    for text in ["", "# just a comment"] {
        assert_eq!(yaml::decode(text, &Type::Any).unwrap(), Value::NULL);
        assert_eq!(yaml::decode(text, &ty("string?")).unwrap(), Value::NULL);
    }
}

#[test]
fn large_radix_numbers_round_only_once() {
    for (s, x) in [
        ("0o17", 15.0),
        ("0x20000000000001", 9_007_199_254_740_992.0),
        ("0x20000000000003", 9_007_199_254_740_996.0),
        ("0x8000000000000401", 9_223_372_036_854_777_856.0),
        ("0x10000000000000000", 18_446_744_073_709_551_616.0),
    ] {
        assert_eq!(
            yaml::decode(s, &Type::Float).unwrap().as_float(),
            Some(x),
            "{s}"
        );
    }
    let max = format!("0x{}{}", "fffffffffffff8", "0".repeat(242));
    assert_eq!(
        yaml::decode(&max, &Type::Float).unwrap().as_float(),
        Some(f64::MAX)
    );
    let huge = "0x1".to_string() + &"0".repeat(256);
    assert_eq!(
        yaml::decode(&huge, &Type::Float).unwrap_err().code,
        Code::INVALID_EXTERNAL_DATA
    );
}

#[test]
fn one_hundred_levels_are_supported() {
    let doc = format!("{}1{}", "[".repeat(100), "]".repeat(100));
    for decode in [yaml::decode, json::decode] {
        let v = decode(&doc, &Type::Any).unwrap();
        assert_eq!(json::encode(&v), doc);
    }
}

#[test]
fn the_depth_limit_counts_expanded_aliases() {
    // Every line is shallow. The last alias would still exceed the
    // nesting limit, even though these copies fit in the node budget.
    let mut source = String::from("a0: &a0 1\n");
    for i in 1..=260 {
        source.push_str(&format!("a{i}: &a{i} [*a{}]\n", i - 1));
    }
    assert_eq!(
        yaml::parse(&source).err().map(|e| e.code),
        Some(Code::LIMIT_EXCEEDED)
    );
}

/// A field with limits (values.md, section 12.3), such as `port` of `Host`.
/// A limit of zero is a limit, and `null` has none.
#[test]
fn a_value_outside_the_limits_of_a_field_does_not_fit() {
    let limited = |ty: Type, minimum, maximum| Field {
        minimum,
        maximum,
        ..ty.into()
    };
    let names = &["port", "weight", "wait"];
    let host = Type::Record(
        RecordType::leak("Host", names),
        vec![
            limited(Type::Int, Some(1), Some(65535)),
            limited(ty("int?"), Some(0), None),
            Field {
                default: Some(Value::duration(0)),
                ..limited(Type::Duration, None, Some(60_000_000_000))
            },
        ],
    );
    let hosts = Type::List(Box::new(host));
    let rows = [
        (r#"[{"port": 1, "weight": 0, "wait": "60s"}]"#, Ok(())),
        (r#"[{"port": 65535, "weight": null}]"#, Ok(())),
        (
            r#"[{"port": 1, "weight": 0}, {"port": 0, "weight": -1}]"#,
            Err(("/1/port", "int from 1 to 65535")),
        ),
        (
            r#"[{"weight": -1, "port": 65536}]"#,
            Err(("/0/weight", "int? of at least 0")),
        ),
        (
            r#"[{"port": 22, "weight": 1, "wait": "61s"}]"#,
            Err(("/0/wait", "duration of at most 1m")),
        ),
    ];
    for (text, want) in rows {
        let want = want.map_err(|(at, expected)| {
            let message = format!("expected {expected}, found a value outside the limits");
            (Code::INVALID_EXTERNAL_DATA, at.to_owned(), message)
        });
        let dynamic = json::decode(text, &Type::Any).unwrap();
        for (name, got) in [
            ("json", json::decode(text, &hosts)),
            ("yaml", yaml::decode(text, &hosts)),
            ("bind", conversion::bind(&dynamic, &hosts)),
        ] {
            // For `bind`, a string is no duration, and a map is in the
            // order of its keys and not of the document.
            if name == "bind" && (text.contains("wait") || text.contains(r#"-1, "port"#)) {
                continue;
            }
            let got = got.map(|_| ()).map_err(|e| (e.code, e.at, e.message));
            assert_eq!(got, want, "{name}: {text}");
        }
    }
}

#[test]
fn aliases_share_the_memory_of_their_anchor() {
    // The memory of a copied text would be the product of its length and of
    // the number of aliases (values.md, section 18).
    let address = |v: &Value| {
        v.as_str()
            .map(|s| s.as_ptr().addr())
            .or_else(|| v.as_bytes().map(|b| b.as_ptr().addr()))
    };
    let rows = [
        ("- &a plain text\n- *a\n", "list[any]"),
        ("- &a plain text\n- *a\n", "list[string]"),
        ("- &a 'a quoted text'\n- *a\n", "list[string?]"),
        ("- &a aGVsbG8=\n- *a\n", "list[bytes]"),
    ];
    for (text, of) in rows {
        let v = yaml::decode(text, &ty(of)).unwrap();
        let items = v.as_list().unwrap();
        assert_eq!(items[0], items[1], "{text}");
        assert!(address(&items[0]).is_some(), "{text}");
        assert_eq!(address(&items[0]), address(&items[1]), "{text}");
    }
    // Two mappings with the same text as their key.
    let v = yaml::decode("- &k key\n- {*k : 1}\n- {*k : 2}\n", &Type::Any).unwrap();
    let items = v.as_list().unwrap();
    let keys: Vec<_> = items[1..]
        .iter()
        .map(|v| address(&v.as_map().unwrap().entries()[0].0))
        .collect();
    assert_eq!(keys, [address(&items[0]); 2]);
    // An anchor keeps its node, so with nested anchors every node would have
    // as many copies as there are levels.
    let node = yaml::parse("- &a [[1], {k: 2}]\n- *a\n").unwrap();
    let Node::Array(items) = &node else {
        panic!("{node:?}");
    };
    let (Node::Array(first), Node::Array(second)) = (&items[0], &items[1]) else {
        panic!("{node:?}");
    };
    assert!(Arc::ptr_eq(first, second));
}

#[test]
fn an_error_in_a_copy_names_the_first_place() {
    let text = "a: &a [1, x]\nb: *a\n";
    let e = yaml::decode(text, &ty("map[list[int]]")).unwrap_err();
    assert_eq!(e.at, "/a/1");
    // The same node fits one of its two types.
    let rt = RecordType::leak("Pair", &["a", "b"]);
    let fields = vec![ty("list[any]").into(), ty("list[int]").into()];
    let pair = Type::Record(rt, fields);
    let e = yaml::decode(text, &pair).unwrap_err();
    assert_eq!(e.at, "/b/1");
}

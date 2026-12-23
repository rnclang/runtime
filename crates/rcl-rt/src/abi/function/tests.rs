//! Cross the ABI boundary with the same argument vectors used by native programs.

use super::*;
use crate::{
    Code, Pos,
    abi::RclMember,
    value::{RecordType, Type},
};
use std::{collections::BTreeSet, ptr::null};

pub(super) type Export =
    unsafe extern "C" fn(*mut Cx, i32, *const RclType, *const Value, i64, *mut Value) -> i32;

fn descriptor(kind: usize) -> RclType {
    RclType {
        kind,
        inner: null(),
        record: null(),
        members: null(),
    }
}

fn invoke(f: Export, args: &[Value], ty: Option<&RclType>) -> Result<Value, Code> {
    let mut ctx = Cx::new(false);
    let mut out = Value::str("old");
    let values = if args.is_empty() {
        null()
    } else {
        args.as_ptr()
    };
    // SAFETY: the tests supply typed arguments and, for a typed function, a
    // valid descriptor. All inputs live through the call and out is exclusive.
    let status = unsafe {
        f(
            &mut ctx,
            8,
            ty.map_or(null(), std::ptr::from_ref),
            values,
            args.len() as i64,
            &mut out,
        )
    };
    if status == 0 {
        assert!(ctx.take_error().is_none());
        Ok(out)
    } else {
        assert_eq!(status, 1);
        assert_eq!(out.as_str(), Some("old"));
        let error = ctx.take_error().unwrap();
        assert_eq!(error.pos, Pos(8));
        Err(error.code)
    }
}

#[test]
fn eager_symbols_and_checked_calls_agree() {
    let int = descriptor(3);
    let field = RclMember {
        ty: &int,
        optional: 0,
        default_value: null(),
        default_len: 0,
        minimum: null(),
        maximum: null(),
    };
    let record = RecordType::leak("Item", &["key"]);
    let item = RclType {
        record,
        members: &field,
        ..descriptor(11)
    };
    let mut seen = BTreeSet::new();
    let mut run = |name: &str, values: Vec<Value>, ty: Option<&RclType>| {
        let symbol = format!("rcl_fn_{}", name.replace('.', "_"));
        let (_, f) = EXPORTS
            .iter()
            .find(|(s, _)| *s == symbol)
            .unwrap_or_else(|| panic!("{name}"));
        seen.insert(symbol);
        let got = invoke(*f, &values, ty).unwrap_or_else(|e| panic!("{name}: {e}"));
        // SAFETY: all descriptors refer to live fields and a static layout.
        let target = ty.map(|p| unsafe { types::decode(p) });
        let expected = checked::lookup(name).unwrap()(Pos(8), &values, target.as_ref()).unwrap();
        assert_eq!(got, expected, "{name}");
        got
    };
    let s = Value::str;
    let n = Value::int;
    let list = || Value::list(vec![n(2), n(1), n(2)]);
    let map = || Value::map(vec![(s("b"), n(2)), (s("a"), n(1))]).unwrap();
    for name in [
        "trim",
        "lower",
        "upper",
        "lines",
        "len",
        "quote.rcl",
        "quote.sh",
        "escape.html",
        "escape.xml",
        "escape.url",
        "regex.escape",
        "sha256",
        "expose",
    ] {
        run(name, vec![s(" A\nz? ")], None);
    }
    for name in [
        "split",
        "startsWith",
        "endsWith",
        "contains",
        "regex.matches",
        "regex.find",
        "regex.findAll",
        "regex.split",
    ] {
        run(name, vec![s("banana"), s("a")], None);
    }
    for name in ["replace", "regex.replace"] {
        assert_eq!(run(name, vec![s("aba"), s("a"), s("z")], None), s("zbz"));
    }
    assert_eq!(
        run(
            "join",
            vec![Value::list(vec![s("x"), s("y")]), s("/")],
            None
        ),
        s("x/y")
    );
    for name in ["first", "last", "unique", "reverse", "sort", "min", "max"] {
        run(name, vec![list()], None);
    }
    for name in ["take", "drop", "chunk", "at"] {
        run(name, vec![list(), n(2)], None);
    }
    assert_eq!(run("at", vec![map(), s("a")], None), n(1));
    assert!(run("at", vec![map(), s("no")], None).is_missing());
    run("flatten", vec![Value::list(vec![list(), list()])], None);
    run("concat", vec![list(), list(), list()], None);
    for name in ["keys", "values"] {
        run(name, vec![map()], None);
    }
    for name in ["pick", "omit"] {
        run(name, vec![map(), Value::list(vec![s("b")])], None);
    }
    run("merge", vec![map(), map()], None);
    assert_eq!(run("emptyMap", vec![], None).as_map().unwrap().len(), 0);
    run("sortBy", vec![Value::list(vec![]), s("key")], Some(&item));
    assert_eq!(run("max", vec![n(1), n(3), n(2)], None), n(3));
    assert_eq!(run("min", vec![n(7)], None), n(7));
    for name in ["floor", "ceil", "round"] {
        run(name, vec![Value::float(-1.5).unwrap()], None);
    }
    for name in [
        "version.lt",
        "version.le",
        "version.eq",
        "version.ge",
        "version.gt",
    ] {
        run(name, vec![s("1.2"), s("1.10")], None);
    }
    for name in ["base64.encode", "hex.encode", "sha256"] {
        run(name, vec![Value::bytes(vec![0, 255])], None);
    }
    for name in ["base64.decode", "hex.decode"] {
        run(name, vec![s("aabb")], None);
    }
    assert_eq!(run("json", vec![map(), n(0)], None), s(r#"{"a":1,"b":2}"#));
    run("yaml", vec![map()], None);
    for name in ["json.decode", "yaml.decode"] {
        assert_eq!(
            run(name, vec![s(r#"{"a":42}"#), s("/a")], Some(&int)),
            n(42)
        );
    }
    assert_eq!(run("parse", vec![s("42")], Some(&int)), n(42));
    assert_eq!(
        run("convert", vec![Value::float(42.0).unwrap()], Some(&int)),
        n(42)
    );
    assert_eq!(run("bind", vec![n(42)], Some(&int)), n(42));
    assert_eq!(seen.len(), EXPORTS.len());
    assert_eq!(seen.len(), 63);
    assert!(checked::lookup("unknown").is_none());
}

#[test]
fn errors_keep_the_destination_and_the_call_position() {
    let s = Value::str;
    let int = descriptor(3);
    assert_eq!(
        invoke(rcl_fn_split, &[s("a"), s("")], None),
        Err(Code::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(rcl_fn_max, &[Value::list(vec![])], None),
        Err(Code::INVALID_ARGUMENT)
    );
    assert_eq!(
        invoke(
            rcl_fn_json_decode,
            &[s(r#"{"x":"no"}"#), s("/x")],
            Some(&int)
        ),
        Err(Code::INVALID_EXTERNAL_DATA)
    );
    for decode in [rcl_fn_json_decode as Export, rcl_fn_yaml_decode] {
        assert_eq!(
            invoke(decode, &[s("{}"), s("/missing/~2")], Some(&int)),
            Err(Code::INVALID_ARGUMENT)
        );
        assert_eq!(
            invoke(decode, &[s("{}"), s("/missing/~0")], Some(&int)),
            Err(Code::PATH_NOT_FOUND)
        );
    }
    assert_eq!(
        invoke(rcl_fn_hex_decode, &[s("x")], None),
        Err(Code::CONVERSION_FAILED)
    );
    assert_eq!(
        invoke(rcl_fn_regex_find, &[s("ab"), s("(")], None),
        Err(Code::INVALID_COMPUTED_PATTERN)
    );
    assert!(checked::lookup("json").unwrap()(Pos(9), &[], None).is_err());
    assert!(checked::lookup("parse").unwrap()(Pos(9), &[s("7")], None).is_err());
    assert!(checked::lookup("convert").unwrap()(Pos(9), &[s("abc")], Some(&Type::Float)).is_err());
}

//! Type tests and guarded reads of dynamic data (language.md, section 8.8).

use rcl_value::ops::{is_type, narrow};
use rcl_value::value::{Field, RecordType, StrRef, Type, Value};

static PAIR_FIELDS: [StrRef; 2] = [StrRef::new("b"), StrRef::new("a")];
static PAIR: RecordType = RecordType::new("Pair", &PAIR_FIELDS);

fn pair() -> Type {
    Type::Record(
        &PAIR,
        vec![
            Field {
                ty: Type::List(Box::new(Type::Nullable(Box::new(Type::String)))),
                optional: true,
                default: None,
            },
            Type::Int.into(),
        ],
    )
}

fn map(rows: Vec<(&str, Value)>) -> Value {
    Value::map(rows.into_iter().map(|(k, v)| (Value::str(k), v)).collect()).unwrap()
}

#[test]
fn scalar_tests_are_exact_and_missing_never_matches() {
    let rows = [
        (Type::Bool, Value::TRUE),
        (Type::Int, Value::int(1)),
        (Type::Float, Value::float(1.0).unwrap()),
        (Type::Duration, Value::duration(1)),
        (Type::Datetime, Value::datetime(1, 0).unwrap()),
        (Type::String, Value::str("1")),
        (Type::Bytes, Value::bytes(vec![49])),
    ];
    for (ty, v) in &rows {
        for (tested, _) in &rows {
            assert_eq!(is_type(v, tested), ty == tested, "{ty:?} is {tested:?}");
        }
        let nullable = Type::Nullable(Box::new(ty.clone()));
        assert!(is_type(v, &Type::Any));
        assert!(is_type(v, &nullable));
        assert!(is_type(&Value::NULL, &nullable));
        assert!(!is_type(&Value::NULL, ty));
        assert!(!is_type(&Value::MISSING, &nullable));
    }
    assert!(is_type(&Value::NULL, &Type::Any));
    assert!(!is_type(&Value::MISSING, &Type::Any));
    assert_eq!(narrow(&Value::MISSING, &Type::Any), None);
}

#[test]
fn every_element_must_match() {
    for (ty, empty, mixed, other) in [
        (
            Type::List(Box::new(Type::Int)),
            Value::list(vec![]),
            Value::list(vec![Value::int(0), Value::str("1")]),
            map(vec![]),
        ),
        (
            Type::Map(Box::new(Type::Int)),
            map(vec![]),
            map(vec![("a", Value::int(1)), ("b", Value::NULL)]),
            Value::list(vec![]),
        ),
    ] {
        assert!(is_type(&empty, &ty));
        assert_eq!(narrow(&empty, &ty), Some(empty));
        assert!(!is_type(&mixed, &ty));
        assert!(!is_type(&other, &ty));
        assert_eq!(narrow(&mixed, &ty), None);
    }
}

#[test]
fn record_tests_require_exact_keys_and_do_not_apply_defaults() {
    let mut defaults = pair();
    let Type::Record(_, fields) = &mut defaults else {
        unreachable!()
    };
    fields[1].default = Some(Value::int(1));
    for v in [
        map(vec![]),
        map(vec![("a", Value::NULL)]),
        map(vec![("a", Value::str("1"))]),
        map(vec![("a", Value::int(1)), ("c", Value::int(1))]),
        map(vec![("a", Value::int(1)), ("b", Value::NULL)]),
        map(vec![
            ("a", Value::int(1)),
            ("b", Value::list(vec![Value::str("ok"), Value::TRUE])),
        ]),
        Value::record(&PAIR, vec![Value::MISSING, Value::MISSING]),
        Value::NULL,
    ] {
        assert!(!is_type(&v, &defaults), "{v:?}");
        assert_eq!(narrow(&v, &defaults), None);
    }
    let v = map(vec![("a", Value::int(1))]);
    assert!(is_type(&v, &defaults));
    assert_eq!(
        narrow(&v, &defaults),
        Some(Value::record(&PAIR, vec![Value::MISSING, Value::int(1)]))
    );
}

#[test]
fn guarded_reads_match_structural_records_by_name() {
    static SOURCE_FIELDS: [StrRef; 3] = [StrRef::new("a"), StrRef::new("b"), StrRef::new("tag")];
    static SOURCE: RecordType = RecordType::new("Source", &SOURCE_FIELDS);
    let b = Value::list(vec![Value::str("x")]);
    let input = |tag| Value::record(&SOURCE, vec![Value::int(9), b.clone(), tag]);
    let v = input(Value::MISSING);
    assert!(is_type(&v, &pair()));
    assert_eq!(
        narrow(&v, &pair()),
        Some(Value::record(&PAIR, vec![b.clone(), Value::int(9)]))
    );
    assert!(!is_type(&input(Value::NULL), &pair()));
    assert_eq!(narrow(&input(Value::str("extra")), &pair()), None);
}

#[test]
fn any_materializes_present_record_fields_recursively() {
    let source = Value::record(&PAIR, vec![Value::MISSING, Value::NULL]);
    let expected = map(vec![("a", Value::NULL)]);
    let rows = |v| map(vec![("rows", Value::list(vec![Value::NULL, v]))]);
    let data = rows(source.clone());
    let ty = Type::Map(Box::new(Type::List(Box::new(Type::Any))));
    for target in [&Type::Any, &ty] {
        assert!(is_type(&data, target));
        assert_eq!(narrow(&data, target), Some(rows(expected.clone())));
    }
    assert_eq!(narrow(&source, &Type::Any), Some(expected));
    assert_eq!(data, rows(source.clone()));
    assert_eq!(narrow(&source, &Type::Map(Box::new(Type::Any))), None);
}

#[test]
fn a_reordered_record_view_materializes_only_the_dynamic_fields() {
    static FIELDS: [StrRef; 2] = [StrRef::new("a"), StrRef::new("b")];
    static SOURCE: RecordType = RecordType::new("Source", &FIELDS);
    let child = Value::record(&PAIR, vec![Value::MISSING, Value::int(42)]);
    let input = Value::record(&SOURCE, vec![child.clone(), child.clone()]);
    let ty = Type::Record(&PAIR, vec![Type::Any.into(), pair().into()]);
    let expected = Value::record(&PAIR, vec![map(vec![("a", Value::int(42))]), child]);
    assert!(is_type(&input, &ty));
    assert_eq!(narrow(&input, &ty), Some(expected));
}

#[test]
fn dynamic_views_preserve_shared_subtrees() {
    const DEPTH: usize = 30;
    fn tree(mut leaf: Value) -> Value {
        for _ in 0..DEPTH {
            leaf = Value::list(vec![leaf.clone(), leaf]);
        }
        leaf
    }

    let record = Value::record(&PAIR, vec![Value::MISSING, Value::int(42)]);
    let row = map(vec![("child", record.clone()), ("same", record)]);
    let input = tree(row);
    for ty in [Type::Any, Type::List(Box::new(Type::Any))] {
        let result = narrow(&input, &ty).unwrap();
        let mut node = &result;
        for _ in 0..DEPTH - 1 {
            let pair = node.as_list().unwrap();
            assert!(std::ptr::eq(
                pair[0].as_list().unwrap(),
                pair[1].as_list().unwrap()
            ));
            node = &pair[0];
        }
        let pair = node.as_list().unwrap();
        let entries = pair[0].as_map().unwrap();
        assert!(std::ptr::eq(
            entries.entries(),
            pair[1].as_map().unwrap().entries()
        ));
        let child = entries.get("child").unwrap().as_map().unwrap();
        let same = entries.get("same").unwrap().as_map().unwrap();
        assert!(std::ptr::eq(child.entries(), same.entries()));
        assert_eq!(child.get("a"), Some(&Value::int(42)));
        assert_eq!(child.get("b"), None);
    }
    let plain = tree(Value::int(0));
    let out = narrow(&plain, &Type::Any).unwrap();
    assert!(std::ptr::eq(
        plain.as_list().unwrap(),
        out.as_list().unwrap()
    ));
}

#[test]
fn shared_type_children_are_visited_only_for_present_fields() {
    use rcl_value::ops::{Shape, TestType};
    use std::cell::Cell;

    // Both fields lead to the same next level. Count visited nodes so
    // this check is independent of CPU speed and memory limits.
    #[derive(Clone, Copy)]
    struct Node<'a>(u32, &'a Cell<usize>);
    impl TestType for Node<'_> {
        fn shape(self) -> Option<Shape<Self>> {
            self.1.set(self.1.get() + 1);
            Some(if self.0 == 0 {
                Shape::Any
            } else {
                Shape::Record(&PAIR)
            })
        }

        fn member(self, index: usize) -> Option<(Self, bool)> {
            assert!(index < 2);
            Some((Node(self.0 - 1, self.1), true))
        }
    }

    let visits = Cell::new(0);
    let root = Node(24, &visits);
    assert!(!is_type(&Value::MISSING, root));
    assert_eq!(narrow(&Value::MISSING, root), None);
    assert_eq!(visits.get(), 0);
    let empty = map(vec![]);
    assert!(is_type(&empty, root));
    assert_eq!(visits.replace(0), 1);
    let got = narrow(&empty, root).unwrap();
    assert_eq!(
        got,
        Value::record(&PAIR, vec![Value::MISSING, Value::MISSING])
    );
    assert!(visits.replace(0) <= 3);
    assert!(is_type(&map(vec![("a", empty)]), root));
    assert_eq!(visits.get(), 2);
}

#[test]
fn nested_reads_follow_the_declaration_and_leave_the_map_unchanged() {
    let b = Value::list(vec![Value::str("x"), Value::NULL]);
    let row = map(vec![("a", Value::int(42)), ("b", b.clone())]);
    let input = |v| map(vec![("rows", Value::list(vec![Value::NULL, v]))]);
    let data = input(row.clone());
    let ty = Type::Map(Box::new(Type::List(Box::new(Type::Nullable(Box::new(
        pair(),
    ))))));
    let expected = input(Value::record(&PAIR, vec![b, Value::int(42)]));
    assert!(is_type(&data, &ty));
    assert_eq!(narrow(&data, &ty), Some(expected.clone()));
    assert_eq!(narrow(&expected, &ty), Some(expected));
    assert_eq!(data, input(row));
}

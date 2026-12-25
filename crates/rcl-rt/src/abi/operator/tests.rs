//! Exercise the exported functions with initialized slots and a real context.

use super::*;
use crate::{Code, Pos};

type Checked = unsafe extern "C" fn(*mut Cx, i32, *const Value, *const Value, *mut Value) -> i32;

fn checked(op: Checked, left: Value, right: i64, want: Result<i64, Code>) {
    let mut ctx = Cx::new(false);
    let mut out = Value::str("old");
    // SAFETY: operands have the types required by op. No slot aliases the output.
    let status = unsafe { op(&mut ctx, 8, &left, &Value::int(right), &mut out) };
    match want {
        Ok(value) => {
            assert_eq!(status, 0);
            assert_eq!(out.as_int(), Some(value));
            assert!(ctx.take_error().is_none());
        }
        Err(code) => {
            assert_eq!(status, 1);
            let e = ctx.take_error().unwrap();
            assert_eq!((e.code, e.pos), (code, Pos(8)));
            assert_eq!(out.as_str(), Some("old"));
        }
    }
}

#[test]
fn any_view_exposes_records_as_maps() {
    use crate::value::{RecordType, StrRef};
    use std::ptr::null;

    static FIELDS: [StrRef; 2] = [StrRef::new("missing"), StrRef::new("present")];
    static ROW: RecordType = RecordType::new("Row", &FIELDS);
    let ty = RclType {
        kind: 0,
        record: null(),
        members: null(),
        inner: null(),
    };
    let input = Value::record(&ROW, vec![Value::MISSING, Value::NULL]);
    let mut out = Value::str("old");
    // SAFETY: the scalar descriptor and the distinct initialized slots are live.
    unsafe { rcl_narrow(&input, &ty, &mut out) };
    assert_eq!(
        out,
        Value::map(vec![(Value::str("present"), Value::NULL)]).unwrap()
    );
    assert!(input.as_record().is_some());
}

#[test]
fn predicates_borrow_a_shared_type_graph() {
    use crate::abi::RclMember;
    use crate::value::{RecordType, StrRef};
    use std::ptr::null;

    static FIELDS: [StrRef; 2] = [StrRef::new("left"), StrRef::new("right")];
    static NODE: RecordType = RecordType::new("Node", &FIELDS);

    // Keep every level's two edges and its shared child alive until both
    // ABI calls return. The program supplies an empty record at the root.
    fn level(child: &RclType, depth: usize) {
        let optional = || RclMember {
            ty: child,
            optional: 1,
            default_value: null(),
            default_len: 0,
            minimum: null(),
            maximum: null(),
        };
        let fields = [optional(), optional()];
        let root = RclType {
            kind: 11,
            record: &NODE,
            members: fields.as_ptr(),
            inner: null(),
        };
        if depth > 1 {
            return level(&root, depth - 1);
        }
        let empty = Value::map(Vec::new()).unwrap();
        let mut flag = Value::str("old");
        let mut view = Value::str("old");
        // SAFETY: all descriptors are live, the layout is static, and
        // both output slots are initialized and exclusive.
        unsafe {
            rcl_is_type(&empty, &root, &mut flag);
            rcl_narrow(&empty, &root, &mut view);
        }
        assert_eq!(flag, Value::TRUE);
        assert_eq!(
            view,
            Value::record(&NODE, vec![Value::MISSING, Value::MISSING])
        );
        // SAFETY: the same inputs and slots remain valid.
        unsafe {
            rcl_is_type(&Value::MISSING, &root, &mut flag);
            rcl_narrow(&Value::MISSING, &root, &mut view);
        }
        assert_eq!(flag, Value::FALSE);
        assert_eq!(view, Value::MISSING);
    }
    let int = RclType {
        kind: 3,
        inner: null(),
        record: null(),
        members: null(),
    };
    level(&int, 14);
}

#[test]
fn datetime_literals_replace_a_live_slot_only_for_valid_instants() {
    use crate::abi::rcl_v_datetime;
    use crate::value::{MAX_DATETIME_SECS, MIN_DATETIME_SECS};

    let mut slot = Value::str("old");
    for (seconds, nanos) in [
        (MIN_DATETIME_SECS - 1, 0),
        (MAX_DATETIME_SECS + 1, 0),
        (0, 1_000_000_000),
        (-1, u32::MAX),
    ] {
        // SAFETY: slot is initialized and exclusive.
        unsafe { rcl_v_datetime(seconds, nanos, &mut slot) };
        assert_eq!(slot.as_str(), Some("old"));
    }
    for (seconds, nanos) in [
        (MIN_DATETIME_SECS, 0),
        (-1, 999_999_999),
        (0, 1),
        (MAX_DATETIME_SECS, 999_999_999),
    ] {
        // SAFETY: slot remains initialized and exclusive across calls.
        unsafe { rcl_v_datetime(seconds, nanos, &mut slot) };
        assert_eq!(slot.as_datetime(), Some((seconds, nanos)));
    }
}

#[test]
fn literal_slots_and_negation() {
    use crate::abi::{rcl_v_duration, rcl_v_float};

    let mut ctx = Cx::new(false);
    let mut value = Value::str("old");
    let mut result = Value::NULL;
    // SAFETY: all slots are initialized and each output is exclusive.
    unsafe {
        rcl_v_float(1.25_f64.to_bits(), &mut value);
        assert_eq!(value.as_float(), Some(1.25));
        for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            rcl_v_float(n.to_bits(), &mut value);
            assert_eq!(value.as_float(), Some(1.25));
        }
        rcl_float_neg(&value, &mut result);
        assert_eq!(result.as_float(), Some(-1.25));
        rcl_v_duration(123, &mut value);
        assert_eq!(rcl_duration_neg(&mut ctx, 8, &value, &mut result), 0);
        assert_eq!(result.as_duration(), Some(-123));
        rcl_v_duration(i64::MIN, &mut value);
        assert_eq!(rcl_duration_neg(&mut ctx, 9, &value, &mut result), 1);
    }
    let error = ctx.take_error().unwrap();
    assert_eq!((error.code, error.pos), (Code::INTEGER_OVERFLOW, Pos(9)));
    assert_eq!(result.as_duration(), Some(-123));
}

#[test]
fn arithmetic_failures_keep_the_position_and_leave_the_destination_intact() {
    let float = |n| Value::float(n).unwrap();
    let failures = [
        (
            rcl_float_mul as Checked,
            float(f64::MAX),
            float(2.0),
            Code::NOT_FINITE,
        ),
        (
            rcl_float_div,
            float(1.0),
            float(0.0),
            Code::DIVISION_BY_ZERO,
        ),
        (
            rcl_duration_mul,
            Value::duration(i64::MAX),
            Value::int(2),
            Code::INTEGER_OVERFLOW,
        ),
        (
            rcl_duration_div,
            Value::duration(1),
            Value::int(0),
            Code::DIVISION_BY_ZERO,
        ),
        (
            rcl_duration_ratio,
            Value::duration(1),
            Value::duration(0),
            Code::DIVISION_BY_ZERO,
        ),
        (
            rcl_datetime_diff,
            Value::datetime(12_000_000_000, 0).unwrap(),
            Value::datetime(0, 0).unwrap(),
            Code::INTEGER_OVERFLOW,
        ),
    ];
    for (op, a, b, want) in failures {
        let mut ctx = Cx::new(false);
        let mut out = Value::str("old");
        // SAFETY: a and b have the declared types and out is a separate slot.
        assert_eq!(unsafe { op(&mut ctx, 3, &a, &b, &mut out) }, 1);
        let error = ctx.take_error().unwrap();
        assert_eq!((error.code, error.pos), (want, Pos(3)));
        assert_eq!(out.as_str(), Some("old"));
    }
}

#[test]
fn signed_arithmetic_and_errors() {
    checked(rcl_int_sub, Value::int(2), 3, Ok(-1));
    checked(rcl_int_div, Value::int(-7), 3, Ok(-2));
    checked(rcl_int_rem, Value::int(-7), 3, Ok(-1));
    checked(rcl_int_rem, Value::int(i64::MIN), -1, Ok(0));
    checked(
        rcl_int_sub,
        Value::int(i64::MIN),
        1,
        Err(Code::INTEGER_OVERFLOW),
    );
    checked(
        rcl_int_div,
        Value::int(i64::MIN),
        -1,
        Err(Code::INTEGER_OVERFLOW),
    );
    checked(rcl_int_div, Value::int(1), 0, Err(Code::DIVISION_BY_ZERO));
    checked(rcl_int_rem, Value::int(1), 0, Err(Code::DIVISION_BY_ZERO));
    let mut ctx = Cx::new(false);
    let mut out = Value::NULL;
    // SAFETY: these live integer slots and the exclusive output are distinct.
    unsafe {
        assert_eq!(rcl_int_neg(&mut ctx, 3, &Value::int(-7), &mut out), 0);
        assert_eq!(out.as_int(), Some(7));
        assert_eq!(rcl_int_neg(&mut ctx, 4, &Value::int(i64::MIN), &mut out), 1);
    }
    let error = ctx.take_error().unwrap();
    assert_eq!((error.code, error.pos), (Code::INTEGER_OVERFLOW, Pos(4)));
    assert_eq!(out.as_int(), Some(7));
}

#[test]
fn ordered_comparisons_and_membership() {
    let a = Value::str("aa");
    let b = Value::str("ab");
    let mut out = Value::MISSING;
    // SAFETY: each function sees checked operands and a distinct output slot.
    unsafe {
        rcl_lt(&a, &b, &mut out);
        assert_eq!(out.as_bool(), Some(true));
        rcl_le(&a, &a, &mut out);
        assert_eq!(out.as_bool(), Some(true));
        rcl_gt(&a, &a, &mut out);
        assert_eq!(out.as_bool(), Some(false));
        rcl_ge(&a, &b, &mut out);
        assert_eq!(out.as_bool(), Some(false));
        let list = Value::list(vec![a.clone()]);
        rcl_in_list(&a, &list, &mut out);
        assert_eq!(out.as_bool(), Some(true));
        rcl_in_list(&b, &list, &mut out);
        assert_eq!(out.as_bool(), Some(false));
    }
}

#[test]
fn dynamic_reads_distinguish_absence_null_and_wrong_containers() {
    let list = Value::list(vec![Value::int(42)]);
    let map = Value::map(vec![(Value::str("a"), Value::NULL)]).unwrap();
    let mut ctx = Cx::new(false);
    let mut out = Value::str("old");
    for (op, value, key, want) in [
        (
            rcl_any_index as Checked,
            &list,
            Value::int(0),
            Value::int(42),
        ),
        (rcl_any_index, &list, Value::int(-1), Value::MISSING),
        (rcl_any_index, &list, Value::int(1), Value::MISSING),
        (rcl_any_index, &Value::NULL, Value::int(0), Value::MISSING),
        (
            rcl_any_index,
            &Value::MISSING,
            Value::int(0),
            Value::MISSING,
        ),
        (rcl_any_field, &map, Value::str("a"), Value::NULL),
        (rcl_any_field, &map, Value::str("b"), Value::MISSING),
        (rcl_any_field, &Value::NULL, Value::str("a"), Value::MISSING),
        (
            rcl_any_field,
            &Value::MISSING,
            Value::str("a"),
            Value::MISSING,
        ),
    ] {
        // SAFETY: operands have the required types and out is exclusive.
        assert_eq!(unsafe { op(&mut ctx, 3, value, &key, &mut out) }, 0);
        assert_eq!(out, want);
        assert!(ctx.take_error().is_none());
    }
    checked(rcl_any_index, map, 0, Err(Code::DYNAMIC_TYPE_MISMATCH));
    out = Value::str("old");
    // SAFETY: the left operand can be any value and the key is a string.
    let status = unsafe { rcl_any_field(&mut ctx, 9, &list, &Value::str("x"), &mut out) };
    assert_eq!(status, 1);
    let error = ctx.take_error().unwrap();
    assert_eq!(
        (error.code, error.pos),
        (Code::DYNAMIC_TYPE_MISMATCH, Pos(9))
    );
    assert_eq!(out.as_str(), Some("old"));
}

#[test]
fn a_line_of_a_template_takes_no_line_break() {
    let mut ctx = Cx::new(false);
    let mut out = Value::MISSING;
    let line = |ctx: &mut Cx, text: &str, out: &mut Value| {
        // SAFETY: the operand is a string and out is exclusive.
        unsafe { rcl_one_line(ctx, 7, &Value::str(text), out) }
    };
    assert_eq!(line(&mut ctx, "a \u{2028}\tb", &mut out), 0);
    assert_eq!(out.as_str(), Some("a \u{2028}\tb"));
    for text in ["app\n", "a\rb", "\n"] {
        assert_eq!(line(&mut ctx, text, &mut out), 1);
        let error = ctx.take_error().unwrap();
        assert_eq!((error.code, error.pos), (Code::LINE_BREAK_IN_VALUE, Pos(7)));
        assert!(!error.message.contains("app"));
        assert_eq!(out.as_str(), Some("a \u{2028}\tb"));
    }
}

#[test]
fn indexes_and_absence_distinguish_null_from_missing() {
    let items = || Value::list(vec![Value::int(9)]);
    checked(rcl_list_index, items(), 0, Ok(9));
    checked(rcl_list_index, items(), -1, Err(Code::INDEX_OUT_OF_RANGE));
    checked(rcl_list_index, items(), 1, Err(Code::INDEX_OUT_OF_RANGE));
    let map = Value::map(vec![(Value::str("a"), Value::NULL)]).unwrap();
    let mut value = Value::str("old");
    let mut flag = Value::MISSING;
    for (name, present) in [("a", true), ("b", false)] {
        let key = Value::str(name);
        // SAFETY: the string key, map, output and flag live in distinct slots.
        unsafe {
            rcl_in_map(&key, &map, &mut flag);
            assert_eq!(flag.as_bool(), Some(present));
            rcl_map_index(&map, &key, &mut value);
            rcl_is_missing(&value, &mut flag);
            assert_eq!(flag.as_bool(), Some(!present));
            rcl_is_null(&value, &mut flag);
            assert_eq!(flag.as_bool(), Some(present));
        }
    }
}

#[test]
fn only_a_dry_run_reads_an_unknown_value() {
    use crate::value::{RecordType, StrRef};
    static FIELDS: [StrRef; 2] = [StrRef::new("exitCode"), StrRef::new("stdout")];
    static RESULT: RecordType = RecordType::new("Result", &FIELDS);
    let result = |stdout| Value::record(&RESULT, vec![Value::int(0), stdout]);
    let map = |v| Value::map(vec![(Value::str("a"), v)]).unwrap();
    // Each row: a value, and the statuses in a dry run for a read of the
    // value alone and of all of it.
    let rows = [
        (Value::MISSING, 0, 0),
        (Value::str("text"), 0, 0),
        (result(Value::str("text")), 0, 0),
        (result(Value::MISSING), 0, 0),
        (Value::UNKNOWN, 2, 2),
        (result(Value::UNKNOWN), 0, 2),
        (Value::list(vec![Value::int(1), Value::UNKNOWN]), 0, 2),
        (map(Value::UNKNOWN), 0, 2),
        (Value::list(vec![map(result(Value::UNKNOWN))]), 0, 2),
    ];
    for (value, alone, whole) in rows {
        for (dry_run, want) in [(false, (0, 0)), (true, (alone, whole))] {
            let ctx = Cx::new(dry_run);
            // SAFETY: the context and the value live through the calls.
            let got = unsafe { (rcl_v_known(&ctx, &value, 0), rcl_v_known(&ctx, &value, 1)) };
            assert_eq!(got, want, "{value:?}, dry run: {dry_run}");
        }
    }
    let mut value = Value::str("before");
    // SAFETY: the slot is valid.
    unsafe { crate::abi::rcl_v_unknown(&mut value) };
    assert_eq!(value.kind(), Kind::Unknown);
}

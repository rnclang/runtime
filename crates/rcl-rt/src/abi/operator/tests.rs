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

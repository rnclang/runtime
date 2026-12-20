//! Exercise generated callbacks with live frames and context.

use std::ptr::null;

use super::*;
use crate::{Code, Pos};

unsafe extern "C" fn key(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the tests supply the child of a live frame and a result slot.
    unsafe { *out = (*frame).get(0, 0).clone() };
    0
}

unsafe extern "C" fn item(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: slot 1 is the element of the collection.
    unsafe { *out = (*frame).get(0, 1).clone() };
    0
}

unsafe extern "C" fn parent(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: slot 0 of the enclosing frame holds a string.
    unsafe { *out = (*frame).get(1, 0).clone() };
    0
}

unsafe extern "C" fn unknown(_: *mut Cx, _: *const Frame<'_>, _: *mut Value) -> i32 {
    2
}

unsafe extern "C" fn fail_second(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the frame holds an index and the other pointers are valid.
    unsafe {
        if (*frame).get(0, 0) == &Value::int(1) {
            crate::abi::rcl_int_add(ctx, 3, &Value::int(i64::MAX), &Value::int(1), out)
        } else {
            *out = Value::TRUE;
            0
        }
    }
}

fn collect(
    ctx: &mut Cx,
    source: Option<&Value>,
    when: Option<Thunk>,
    key: Option<Thunk>,
    item: Thunk,
) -> (i32, Value) {
    let mut outer = Frame::root(1);
    outer.set(0, Value::str("outer"));
    let mut out = Value::MISSING;
    // SAFETY: all inputs and the initialized result outlive the callbacks.
    let status = unsafe {
        rcl_collect(
            ctx,
            7,
            &outer,
            source.map_or(null(), std::ptr::from_ref),
            when,
            key,
            item,
            &mut out,
        )
    };
    (status, out)
}

#[test]
fn the_guard_sees_the_element_and_the_index_keeps_its_original_number() {
    let mut ctx = Cx::new(false);
    let list = Value::list(vec![Value::FALSE, Value::TRUE, Value::TRUE]);
    assert_eq!(
        collect(&mut ctx, Some(&list), Some(item), None, key),
        (0, Value::list(vec![Value::int(1), Value::int(2)]))
    );
    assert_eq!(
        collect(&mut ctx, None, None, None, parent),
        (0, Value::list(vec![Value::str("outer")]))
    );
    assert_eq!(
        collect(
            &mut ctx,
            Some(&Value::list(vec![Value::FALSE])),
            Some(item),
            Some(unknown),
            unknown
        ),
        (0, Value::map(Vec::new()).unwrap())
    );
}

#[test]
fn the_map_visits_sorted_keys_and_publishes_only_after_success() {
    let mut ctx = Cx::new(true);
    let map = Value::map(vec![
        (Value::str("z"), Value::int(1)),
        (Value::str("a"), Value::int(2)),
    ])
    .unwrap();
    assert_eq!(
        collect(&mut ctx, Some(&map), None, None, item),
        (0, Value::list(vec![Value::int(2), Value::int(1)]))
    );
    assert_eq!(
        collect(&mut ctx, Some(&map), None, Some(key), item),
        (0, map.clone())
    );
    assert_eq!(
        collect(&mut ctx, Some(&map), None, Some(parent), item),
        (1, Value::MISSING)
    );
    let err = ctx.take_error().unwrap();
    assert_eq!((err.code, err.pos), (Code::DUPLICATE_KEY, Pos(7)));
    let input = Value::list(vec![Value::TRUE, Value::TRUE, Value::FALSE]);
    for (guard, action) in [
        (Some(fail_second as Thunk), item as Thunk),
        (None, fail_second as Thunk),
    ] {
        assert_eq!(
            collect(&mut ctx, Some(&input), guard, None, action),
            (1, Value::MISSING)
        );
        assert_eq!(ctx.take_error().unwrap().pos, Pos(3));
    }
    for (guard, name, action) in [
        (Some(unknown as Thunk), None, item as Thunk),
        (None, Some(unknown as Thunk), item as Thunk),
        (None, None, unknown as Thunk),
    ] {
        assert_eq!(
            collect(&mut ctx, Some(&map), guard, name, action),
            (2, Value::MISSING)
        );
        assert!(ctx.take_error().is_none());
    }
}

#[test]
fn the_block_keeps_the_contents_and_indents_only_nonempty_lines() {
    let row = |index, line_feed, separator| RclFragment {
        index,
        indent: b"  ".as_ptr(),
        indent_len: 2,
        line_feed,
        separator,
    };
    let values = [
        Value::int(3),
        Value::str(":\n"),
        Value::list(vec![Value::str("a\n\nb\n"), Value::str("$name")]),
        Value::str(",\n"),
        Value::list(vec![]),
        Value::str("end\n"),
        Value::list(vec![]),
    ];
    let fragments = [row(2, 1, 1), row(4, 1, 0), row(6, 0, 0)];
    let mut out = Value::MISSING;
    // SAFETY: each list and optional separator is at its declared index.
    unsafe {
        rcl_block_build(
            values.as_ptr(),
            values.len() as i64,
            fragments.as_ptr(),
            3,
            &mut out,
        );
    }
    assert_eq!(out, Value::str("3:\n  a\n\n  b,\n  $name\nend"));
    // SAFETY: both arrays are empty.
    unsafe {
        rcl_block_build(null(), 0, null(), 0, &mut out);
    }
    assert_eq!(out, Value::str(""));
}

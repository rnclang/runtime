//! Typed operations on borrowed inputs. Fallible operations leave the
//! previous output intact until the value library succeeds.

#[cfg(test)]
mod tests;

use super::{Cx, RclType, Value, ops, position, store, types};
use crate::value::Kind;

macro_rules! checked {
    ($name:ident, $op:ident, $doc:literal) => {
        #[doc = $doc]
        ///
        /// # Safety
        ///
        /// The context and both operands live through the call. The operands
        /// have the declared types and `out` is a distinct initialized slot.
        #[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name(
            ctx: *mut Cx,
            pos: i32,
            a: *const Value,
            b: *const Value,
            out: *mut Value,
        ) -> i32 {
            // SAFETY: the module supplies checked values and an exclusive output.
            unsafe { store(ctx, ops::$op(position(pos), &*a, &*b), out) }
        }
    };
}

checked!(
    rcl_int_add,
    int_add,
    "Add two integers and check for overflow."
);
checked!(
    rcl_int_sub,
    int_sub,
    "Subtract two integers and check for overflow."
);
checked!(
    rcl_int_mul,
    int_mul,
    "Multiply two integers and check for overflow."
);
checked!(
    rcl_int_div,
    int_div,
    "Divide integers toward zero, checking overflow and a zero divisor."
);
checked!(
    rcl_int_rem,
    int_rem,
    "Take the signed remainder of two integers, checking a zero divisor."
);
checked!(
    rcl_float_add,
    float_add,
    "Add finite binary64 numbers and check the result."
);
checked!(
    rcl_float_sub,
    float_sub,
    "Subtract finite binary64 numbers and check the result."
);
checked!(
    rcl_float_mul,
    float_mul,
    "Multiply finite binary64 numbers and check the result."
);
checked!(
    rcl_float_div,
    float_div,
    "Divide finite binary64 numbers and check the divisor and result."
);
checked!(
    rcl_duration_add,
    duration_add,
    "Add two signed nanosecond intervals and check for overflow."
);
checked!(
    rcl_duration_sub,
    duration_sub,
    "Subtract signed nanosecond intervals and check for overflow."
);
checked!(
    rcl_duration_mul,
    duration_mul,
    "Scale a duration by an integer factor and check for overflow."
);
checked!(
    rcl_duration_div,
    duration_div,
    "Divide a duration by an integer, rounding toward zero."
);
checked!(
    rcl_duration_ratio,
    duration_ratio,
    "Divide two durations and return an integer rounded toward zero."
);
checked!(
    rcl_datetime_add,
    datetime_add,
    "Move an instant forward by a signed duration."
);
checked!(
    rcl_datetime_sub,
    datetime_sub,
    "Move an instant back by a signed duration."
);
checked!(
    rcl_datetime_diff,
    datetime_diff,
    "Return the signed duration between two instants and check for overflow."
);
checked!(
    rcl_any_field,
    any_field,
    "Read a dynamic map by string key, propagating absence."
);
checked!(
    rcl_any_index,
    any_index,
    "Read a dynamic list by index, propagating absence."
);
checked!(
    rcl_list_index,
    list_index,
    "Read an element of a list at an integer index."
);

/// Negate an integer. The smallest integer reports RCL4001.
///
/// # Safety
///
/// `ctx` is live, `a` points to an integer and `out` is a distinct initialized slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_int_neg(
    ctx: *mut Cx,
    pos: i32,
    a: *const Value,
    out: *mut Value,
) -> i32 {
    // SAFETY: the caller keeps the integer and context live and the output exclusive.
    unsafe { store(ctx, ops::int_neg(position(pos), &*a), out) }
}

/// Copy a string that a template inserts beside other text of a line. A line
/// feed or a carriage return in it reports RCL4014.
///
/// # Safety
///
/// `ctx` is live, `a` points to a string and `out` is a distinct initialized slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_one_line(
    ctx: *mut Cx,
    pos: i32,
    a: *const Value,
    out: *mut Value,
) -> i32 {
    // SAFETY: the caller keeps the string and context live and the output exclusive.
    unsafe { store(ctx, ops::one_line(position(pos), &*a), out) }
}

/// Negate a signed nanosecond interval. The minimum reports RCL4001.
///
/// # Safety
///
/// `ctx` is live, `a` holds a duration and `out` is a distinct initialized slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_duration_neg(
    ctx: *mut Cx,
    pos: i32,
    a: *const Value,
    out: *mut Value,
) -> i32 {
    // SAFETY: the caller provides distinct live slots and a context.
    unsafe { store(ctx, ops::duration_neg(position(pos), &*a), out) }
}

/// Negate a finite binary64 number.
///
/// # Safety
///
/// `a` holds a float and `out` is a distinct initialized slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_float_neg(a: *const Value, out: *mut Value) {
    // SAFETY: the caller supplies distinct live slots.
    unsafe { *out = ops::float_neg(&*a) };
}

macro_rules! infallible {
    ($name:ident, $op:ident, $doc:literal) => {
        #[doc = $doc]
        ///
        /// # Safety
        ///
        /// Both input slots hold values of the specified types and
        /// `out` points to a distinct initialized value.
        #[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name(a: *const Value, b: *const Value, out: *mut Value) {
            // SAFETY: the caller guarantees the lifetimes and types of the slots.
            unsafe { *out = ops::$op(&*a, &*b) };
        }
    };
}

infallible!(
    rcl_lt,
    lt,
    "Compare two values of one ordered type with `<`."
);
infallible!(
    rcl_le,
    le,
    "Compare two values of one ordered type with `<=`."
);
infallible!(
    rcl_gt,
    gt,
    "Compare two values of one ordered type with `>`."
);
infallible!(
    rcl_ge,
    ge,
    "Compare two values of one ordered type with `>=`."
);
infallible!(
    rcl_in_list,
    in_list,
    "Test whether the list in `b` contains `a`."
);
infallible!(
    rcl_in_map,
    in_map,
    "Test whether the map in `b` contains the string key in `a`."
);
infallible!(
    rcl_map_index,
    map_index,
    "Read the map in `a` at the string key in `b`, or return Missing."
);

/// Test an input against a checked data type without converting it.
///
/// # Safety
///
/// The descriptor and its children are valid, acyclic types with static
/// record layouts and constants. The input and the exclusive output are
/// distinct initialized values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_is_type(value: *const Value, ty: *const RclType, out: *mut Value) {
    // SAFETY: the caller supplies the checked type and distinct live slots.
    unsafe { *out = Value::bool(ops::is_type(&*value, types::predicate(&*ty))) };
}

/// Use the checked layout for a read or assignment. A mismatch gives Missing.
/// At `any` positions, records become maps of their present fields.
///
/// # Safety
///
/// The descriptor and its children are valid, acyclic types with static
/// record layouts and constants. The input and the exclusive output are
/// distinct initialized values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_narrow(value: *const Value, ty: *const RclType, out: *mut Value) {
    // SAFETY: the caller supplies the checked type and distinct live slots.
    unsafe { *out = ops::narrow(&*value, types::predicate(&*ty)).unwrap_or(Value::MISSING) };
}

/// Test whether a slot is Missing. An explicit null is present.
///
/// # Safety
///
/// Both slots are initialized and the output is exclusive.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_is_missing(value: *const Value, out: *mut Value) {
    // SAFETY: the slots stay initialized and distinct through the call.
    unsafe { *out = Value::bool((*value).is_missing()) };
}

/// Return 2 if a dry run reads an unknown value here, and 0 otherwise. With
/// `whole` 1 the caller reads all of the value, so an unknown part counts.
/// With 0 it reads the value alone, before it selects one part.
///
/// # Safety
///
/// `ctx` is the context that the engine passed to the function. `value`
/// points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_known(ctx: *const Cx, value: *const Value, whole: i32) -> i32 {
    // SAFETY: by the contract of the function.
    let (ctx, value) = unsafe { (&*ctx, &*value) };
    let known = !ctx.dry_run()
        || if whole == 0 {
            value.kind() != Kind::Unknown
        } else {
            value.is_known()
        };
    if known { 0 } else { 2 }
}

/// Test for an explicit null. A missing slot is not null.
///
/// # Safety
///
/// Both slots are initialized and the output is exclusive.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_is_null(value: *const Value, out: *mut Value) {
    // SAFETY: the slots stay initialized and distinct through the call.
    unsafe { *out = Value::bool((*value).is_null()) };
}

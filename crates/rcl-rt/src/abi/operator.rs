//! Typed operations on borrowed inputs. Fallible operations leave the
//! previous output intact until the value library succeeds.

#[cfg(test)]
mod tests;

use super::{Cx, Value, ops, position, store};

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

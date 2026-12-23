//! Calling a template from a module or a test function.

use super::{Thunk, position, tables};
use crate::engine::{Cx, Frame};
use crate::value::Value;

crate::table! {
    /// An initializer for a slot of the template frame.
    pub struct RclBinding as rcl_binding {
        /// The slot that receives the result of the initializer.
        pub slot: usize,
        /// A default, a local value or a section.
        pub init: Thunk,
        /// The defaults that a default reads, as indexes into the same
        /// array.
        optional reads: *const usize,
        /// Their number.
        optional read_count: usize,
    }
}

crate::table! {
    /// The frame layout and functions for one template.
    pub struct RclTemplate as rcl_template {
        /// The first slots hold the parameters in declaration order.
        pub param_count: usize,
        /// The total number of parameters, values and sections.
        pub slots: usize,
        /// Defaults first, in the order of their declaration, then values
        /// and sections, in dependency order.
        optional bindings: *const RclBinding,
        /// The number of initializers.
        optional binding_count: usize,
        /// The function that computes the result.
        pub body: Thunk,
    }
}

/// Render a template in a fresh frame. The module has evaluated the
/// supplied arguments in source order. The template sees them by slot.
///
/// # Safety
///
/// `ctx` is the current context. `template` and every binding and thunk it
/// names are valid. Every slot is in bounds. `args` has one valid value
/// per parameter or is null for zero parameters. `out` is a separate
/// writable value. The module uses a negative position for an implicit
/// render at the top of a test.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_render(
    ctx: *mut Cx,
    pos: i32,
    template: *const RclTemplate,
    args: *const Value,
    out: *mut Value,
) -> i32 {
    // SAFETY: the module supplies a complete template and the two arrays.
    let spec = unsafe { &*template };
    // SAFETY: the caller passes one slot per parameter.
    let args = unsafe { tables::items(args, spec.param_count) };
    // SAFETY: the count and pointer come from the same valid template.
    let bindings = unsafe { tables::items(spec.bindings, spec.binding_count) };
    let mut frame = Frame::root(spec.slots);
    for (slot, value) in args.iter().enumerate() {
        frame.set(slot, value.clone());
    }
    let mut done = vec![false; bindings.len()];
    for index in 0..bindings.len() {
        // SAFETY: the caller guarantees the context and every binding.
        let status = unsafe {
            initialize(
                ctx,
                bindings,
                index,
                spec.param_count,
                &mut frame,
                &mut done,
            )
        };
        if status != 0 {
            // SAFETY: no function still borrows the context.
            return finish(unsafe { &mut *ctx }, pos, status);
        }
    }
    // SAFETY: the body has the same calling convention as an initializer.
    let status = unsafe { (spec.body)(ctx, &frame, out) };
    // SAFETY: no function still borrows the context.
    finish(unsafe { &mut *ctx }, pos, status)
}

/// Fills the slot of the binding `index`, after the defaults that it reads
/// (language.md, section 22.7). A parameter that the call gave keeps its
/// value, and nothing is evaluated for it.
///
/// # Safety
///
/// `ctx` is the current context, and every binding and function that it
/// names is valid.
unsafe fn initialize(
    ctx: *mut Cx,
    bindings: &[RclBinding],
    index: usize,
    param_count: usize,
    frame: &mut Frame<'_>,
    done: &mut [bool],
) -> i32 {
    let binding = &bindings[index];
    // Marked first: the checker refuses a cycle, and a table with one
    // cannot loop.
    if std::mem::replace(&mut done[index], true)
        || binding.slot < param_count && !frame.get(0, binding.slot).is_missing()
    {
        return 0;
    }
    // SAFETY: the count and pointer come from the same valid binding.
    for &read in unsafe { tables::items(binding.reads, binding.read_count) } {
        // SAFETY: as for this call.
        let status = unsafe { initialize(ctx, bindings, read, param_count, frame, done) };
        if status != 0 {
            return status;
        }
    }
    let mut value = Value::MISSING;
    // SAFETY: each function receives the current context and the live
    // frame, and writes to a separate initialized value.
    let status = unsafe { (binding.init)(ctx, frame, &mut value) };
    if status == 0 {
        frame.set(binding.slot, value);
    }
    status
}

fn finish(ctx: &mut Cx, pos: i32, status: i32) -> i32 {
    if status == 1 && pos >= 0 {
        let mut error = ctx.take_error().expect("a failed template stored an error");
        error.render_calls.push(position(pos));
        ctx.fail(error);
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::rcl_int_mul;
    use crate::diag::{Code, Pos};

    unsafe extern "C" fn copy_first(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
        // SAFETY: the tests always supply a live frame with at least one slot.
        unsafe { *out = (*frame).get(0, 0).clone() };
        0
    }

    unsafe extern "C" fn unknown(_: *mut Cx, _: *const Frame<'_>, _: *mut Value) -> i32 {
        2
    }

    unsafe extern "C" fn overflow(ctx: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
        // SAFETY: the operands live until the call returns.
        unsafe { rcl_int_mul(ctx, 7, &Value::int(i64::MAX), &Value::int(2), out) }
    }

    fn render(
        ctx: &mut Cx,
        args: &[Value],
        locals: usize,
        bindings: &[RclBinding],
        body: Thunk,
    ) -> (i32, Value) {
        let template = RclTemplate {
            param_count: args.len(),
            slots: args.len() + locals,
            bindings: bindings.as_ptr(),
            binding_count: bindings.len(),
            body,
        };
        let mut out = Value::MISSING;
        // SAFETY: the arrays and callbacks are live throughout the call.
        let status = unsafe { rcl_render(ctx, 3, &template, args.as_ptr(), &mut out) };
        (status, out)
    }

    fn binding(slot: usize, init: Thunk, reads: &[usize]) -> RclBinding {
        RclBinding {
            slot,
            init,
            reads: reads.as_ptr(),
            read_count: reads.len(),
        }
    }

    /// Fails with the number of the slot of the parameter as the position.
    unsafe extern "C" fn fail<const SLOT: i32>(
        ctx: *mut Cx,
        _: *const Frame<'_>,
        out: *mut Value,
    ) -> i32 {
        // SAFETY: the operands live until the call returns.
        unsafe { rcl_int_mul(ctx, SLOT, &Value::int(i64::MAX), &Value::int(2), out) }
    }

    unsafe extern "C" fn one(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
        // SAFETY: the caller passes a valid value.
        unsafe { *out = Value::int(1) };
        0
    }

    // Three parameters: the default of the first reads the second, and the
    // default of the second reads the third.
    #[test]
    fn a_default_comes_after_the_omitted_parameters_that_it_reads() {
        for (second, third, first_error) in [
            (Value::MISSING, Value::MISSING, 2),
            (Value::int(5), Value::MISSING, 0),
            (Value::MISSING, Value::int(5), 0),
        ] {
            let mut ctx = Cx::new(false);
            let bindings = [
                binding(0, fail::<0>, &[1]),
                binding(1, one, &[2]),
                binding(2, fail::<2>, &[]),
            ];
            let args = [Value::MISSING, second, third];
            let (status, _) = render(&mut ctx, &args, 0, &bindings, copy_first);
            assert_eq!(status, 1);
            let error = ctx.take_error().expect("overflow");
            assert_eq!(error.pos, Pos(first_error));
        }
    }

    #[test]
    fn null_skips_a_default_and_an_omission_propagates_unknown() {
        let mut ctx = Cx::new(true);
        let bindings = [binding(0, unknown, &[])];
        assert_eq!(
            render(&mut ctx, &[Value::NULL], 0, &bindings, copy_first),
            (0, Value::NULL)
        );
        assert_eq!(
            render(&mut ctx, &[Value::MISSING], 0, &bindings, copy_first),
            (2, Value::MISSING)
        );
        assert!(ctx.take_error().is_none());
    }

    #[test]
    fn a_failing_unused_local_stops_evaluation_before_the_body() {
        let mut ctx = Cx::new(false);
        let bindings = [binding(1, overflow, &[])];
        let (status, result) = render(&mut ctx, &[Value::int(8)], 1, &bindings, copy_first);
        assert_eq!(status, 1);
        assert!(result.is_missing());
        let error = ctx.take_error().expect("overflow");
        assert_eq!(error.code, Code::INTEGER_OVERFLOW);
        assert_eq!(error.pos, Pos(7));
        assert_eq!(error.render_calls, [Pos(3)]);
    }

    #[test]
    fn a_template_without_arguments_can_fail_in_the_body() {
        let mut ctx = Cx::new(false);
        let (status, result) = render(&mut ctx, &[], 0, &[], overflow);
        assert_eq!(status, 1);
        assert!(result.is_missing());
        assert_eq!(ctx.take_error().expect("overflow").render_calls, [Pos(3)]);
    }
}

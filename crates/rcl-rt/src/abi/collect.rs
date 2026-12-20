//! The loops for collect and template sections (language.md §§11.5–7 and 22).
//! The generated module supplies expressions and the runtime owns iteration.

#[cfg(test)]
mod tests;

use crate::engine::{Cx, Frame};
use crate::value::Value;

use super::{Thunk, position, slice, store, tables};

crate::table! {
    /// One fragment line in the value array of a block or template file.
    pub struct RclFragment as rcl_fragment {
        /// The zero-based index of a list of strings.
        pub index: usize,
        /// The spaces between the margin and the insertion.
        pub indent: *const u8,
        /// The number of bytes of indentation.
        pub indent_len: usize,
        /// One if the source line keeps a line feed.
        pub line_feed: usize,
        /// One if a separator string follows the list in the value array.
        pub separator: usize,
    }
}

/// Render text and fragment lines after evaluating the values in source
/// order. Nothing in a value is treated as source text.
///
/// # Safety
///
/// `values` and `fragments` are arrays of their respective lengths. The
/// fragment rows refer to distinct, ordered lists of strings, each followed
/// by a string when specified. Indentation points to static UTF-8. All
/// other values have a scalar text form. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_block_build(
    values: *const Value,
    count: i64,
    fragments: *const RclFragment,
    fragment_count: i64,
    out: *mut Value,
) {
    // SAFETY: the module supplies the array lengths.
    let values = unsafe { slice(values, count) };
    // SAFETY: the module supplies the array lengths.
    let fragments = unsafe { slice(fragments, fragment_count) };
    let mut block = crate::text::Block::default();
    let mut start = 0;
    for row in fragments {
        for value in &values[start..row.index] {
            block.scalar(value);
        }
        // SAFETY: the caller supplies a constant UTF-8 string.
        let indent =
            unsafe { tables::text(row.indent, row.indent_len) }.expect("a fragment indent");
        let separator = (row.separator != 0).then(|| &values[row.index + 1]);
        block.fragments(indent, &values[row.index], separator, row.line_feed != 0);
        start = row.index + 1 + usize::from(separator.is_some());
    }
    for value in &values[start..] {
        block.scalar(value);
    }
    // SAFETY: the result slot is live and initialized.
    unsafe { *out = block.finish() };
}

/// Collect a list or map. A null source represents one iteration of a
/// section without `each`. The two child slots hold the index or key and
/// the element. A null key selects list output.
///
/// # Safety
///
/// `ctx` and `parent` are live during all callbacks. A non-null `source`
/// is a checked list or map. Each callback reads the child and writes
/// a separate value of its checked type. `out` is a valid result slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_collect(
    ctx: *mut Cx,
    pos: i32,
    parent: *const Frame<'_>,
    source: *const Value,
    when: Option<Thunk>,
    key: Option<Thunk>,
    item: Thunk,
    out: *mut Value,
) -> i32 {
    // SAFETY: the caller retains the enclosing frame and source.
    let mut frame = Frame::child(unsafe { &*parent }, 2);
    // SAFETY: a non-null input is valid for this call.
    let source = unsafe { source.as_ref() };
    let mut list = Vec::new();
    let mut entries = Vec::new();
    let mut visit = |index: Value, value: Value| -> Result<(), i32> {
        frame.set(0, index);
        frame.set(1, value);
        let eval = |f: Thunk| {
            let mut slot = Value::MISSING;
            // SAFETY: the child and its parent stay live. Each callback
            // gets exclusive use of the context and a fresh result slot.
            let status = unsafe { f(ctx, &frame, &mut slot) };
            if status == 0 { Ok(slot) } else { Err(status) }
        };
        if let Some(guard) = when
            && !eval(guard)?.as_bool().expect("a bool guard")
        {
            return Ok(());
        }
        if let Some(key) = key {
            let name = eval(key)?;
            entries.push((name, eval(item)?));
        } else {
            list.push(eval(item)?);
        }
        Ok(())
    };
    let status = match source {
        None => visit(Value::MISSING, Value::MISSING),
        Some(source) => match source.as_list() {
            Some(items) => items
                .iter()
                .enumerate()
                .try_for_each(|(i, v)| visit(Value::int(i as i64), v.clone())),
            None => source
                .as_map()
                .expect("a map or list")
                .entries()
                .iter()
                .try_for_each(|(k, v)| visit(k.clone(), v.clone())),
        },
    };
    if let Err(status) = status {
        return status;
    }
    let result = if key.is_some() {
        crate::ops::collected_map(entries, position(pos))
    } else {
        Ok(Value::list(list))
    };
    // SAFETY: the callbacks have returned and the context and slot are valid.
    unsafe { store(ctx, result, out) }
}

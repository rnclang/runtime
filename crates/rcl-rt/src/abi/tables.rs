//! The tables of a generated module, and how the engine reads them.
//!
//! Every field of a table has the size and the alignment of a pointer, so
//! a layout is a count of words and holds on 32-bit targets too. A string
//! is two fields, its pointer and its length. The macro [`table!`] checks
//! this when the crate is compiled.
//!
//! The engine does not read these tables while it runs. [`load`] turns them
//! into the tables of the engine once, wrapping each generated function in
//! a closure, so that a built program and `runcil run` drive the same
//! engine.

use std::mem::{align_of, size_of};

use crate::cli::Parameter;
use crate::engine::{self, Cx, Expr, Frame, Invocation, Program, Scenario, Step, Stop};
use crate::event::Position;
use crate::value::{Type, Value};

use super::OpRef;

/// The function of an expression: `i32 (ptr ctx, ptr frame, ptr out)`. It
/// returns 0 for a value, 1 for an error that it stored in the context, 2
/// for Unknown.
pub type Thunk =
    unsafe extern "C" fn(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32;

/// Whether a field type is a word: the size and the alignment of a pointer.
pub const fn is_word<T>() -> bool {
    size_of::<T>() == size_of::<usize>() && align_of::<T>() == align_of::<usize>()
}

/// Declares a table: a `#[repr(C)]` struct whose fields must all be words.
/// A field that is not is an error of the compilation.
macro_rules! table {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            $( $(#[$fmeta:meta])* pub $field:ident : $ty:ty, )*
        }
    ) => {
        $(#[$meta])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct $name {
            $( $(#[$fmeta])* pub $field: $ty, )*
        }

        impl $name {
            /// The names of the fields that are not words. Always empty:
            /// the compilation fails otherwise.
            pub fn fields_not_words() -> Vec<&'static str> {
                let mut bad = Vec::new();
                $( if !is_word::<$ty>() { bad.push(stringify!($field)); } )*
                bad
            }

            /// The number of words of the table.
            pub const WORDS: usize = 0 $( + { let _ = stringify!($field); 1 } )*;
        }

        const _: () = {
            $( assert!(is_word::<$ty>(), concat!(stringify!($name), ".", stringify!($field), " is not of pointer size")); )*
            assert!(size_of::<$name>() == $name::WORDS * size_of::<usize>());
        };
    };
}

table! {
    /// A position of the source: `file:line:column`.
    pub struct RclPosition {
        /// The bytes of the file name, from the root of the project.
        pub file: *const u8,
        /// The length of the file name.
        pub file_len: usize,
        /// The line, from 1.
        pub line: usize,
        /// The column in code points, from 1.
        pub column: usize,
    }
}

table! {
    /// An argument of an invocation, by the name of the contract.
    pub struct RclArg {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The index of the position of the value.
        pub pos: usize,
        /// The function of the value.
        pub thunk: Thunk,
    }
}

table! {
    /// A step: an entry of `values` (kind 0) or an invocation (kind 1).
    pub struct RclStep {
        /// 0 for an entry of `values`, 1 for an invocation.
        pub kind: usize,
        /// An invocation: the address of the symbol of the operation, such
        /// as `@rcl_op_exec`. An entry of `values`: null.
        pub op: *const OpRef,
        /// The index of the position of the head of the step.
        pub pos: usize,
        /// An entry of `values`: its slot. An invocation: the slot of its
        /// result plus 1, or 0 for none.
        pub slot: usize,
        /// The guard, or null.
        pub guard: Option<Thunk>,
        /// The description, or null.
        pub description: Option<Thunk>,
        /// The arguments, in the order of the source.
        pub args: *const RclArg,
        /// The number of arguments.
        pub arg_count: usize,
        /// An entry of `values`: its expression. An invocation: its output,
        /// or null.
        pub expr: Option<Thunk>,
    }
}

table! {
    /// A parameter of the entry scenario: what the engine binds and what
    /// the command line shows.
    pub struct RclParam {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The bytes of the option, without `--`.
        pub option: *const u8,
        /// The length of the option.
        pub option_len: usize,
        /// The bytes of the type, as the source writes it: `list[string]`.
        pub ty: *const u8,
        /// The length of the type.
        pub ty_len: usize,
        /// The bytes of the default as the source writes it, or null for a
        /// required parameter.
        pub default_text: *const u8,
        /// The length of the default text.
        pub default_len: usize,
        /// The bytes of the documentation comment, or null.
        pub doc: *const u8,
        /// The length of the documentation comment.
        pub doc_len: usize,
        /// 1 for the primary parameter, 0 otherwise.
        pub primary: usize,
        /// The slot of the frame of the scenario.
        pub slot: usize,
        /// The function of the default, or null for a required parameter.
        pub default: Option<Thunk>,
    }
}

table! {
    /// A program: the positions, the parameters and the steps of its entry
    /// scenario.
    pub struct RclProgram {
        /// The table of positions. A position index points into it.
        pub positions: *const RclPosition,
        /// The number of positions.
        pub position_count: usize,
        /// The parameters, in the order in which their defaults are
        /// evaluated.
        pub params: *const RclParam,
        /// The number of parameters.
        pub param_count: usize,
        /// The number of slots of the frame of the scenario.
        pub slots: usize,
        /// The steps.
        pub steps: *const RclStep,
        /// The number of steps.
        pub step_count: usize,
        /// The output of the scenario, or null.
        pub output: Option<Thunk>,
    }
}

/// Wraps a generated function in a closure of the engine.
fn wrap(pos: usize, f: Thunk) -> Expr {
    Expr::new(pos_of(pos), move |cx: &mut Cx, frame: &Frame<'_>| {
        let mut out = Value::MISSING;
        // SAFETY: the function comes from the program table, whose contract
        // is to receive the context, the frame and a valid value.
        let status = unsafe { f(cx, frame, &mut out) };
        match status {
            0 => Ok(out),
            1 => Err(Stop::Error(cx.take_error().expect(
                "a generated function returned 1 without an error in the context",
            ))),
            2 => Err(Stop::Unknown),
            other => panic!("a generated function returned the status {other}"),
        }
    })
}

fn pos_of(pos: usize) -> crate::diag::Pos {
    crate::diag::Pos(u32::try_from(pos).expect("a position index fits in 32 bits"))
}

/// # Safety
///
/// `ptr` points to `len` bytes of UTF-8 that live for the whole program, or
/// is null.
unsafe fn text(ptr: *const u8, len: usize) -> Option<&'static str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: by the contract of the function.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(std::str::from_utf8(bytes).expect("a string of the module is UTF-8"))
}

/// # Safety
///
/// `ptr` points to `count` items, or `count` is 0.
unsafe fn items<'a, T>(ptr: *const T, count: usize) -> &'a [T] {
    if count == 0 {
        return &[];
    }
    // SAFETY: by the contract of the function.
    unsafe { std::slice::from_raw_parts(ptr, count) }
}

/// Reads a program table into the tables of the engine and of the command
/// line.
///
/// # Panics
///
/// If the table is not one that the generator writes: a type that does not
/// parse, an argument name that the contract does not have, a step kind
/// that does not exist.
///
/// # Safety
///
/// The table and everything it points to are valid and live for the whole
/// program, and its functions have the signature [`Thunk`].
pub unsafe fn load(table: &RclProgram) -> (Program, Vec<Parameter>) {
    // SAFETY: by the contract of the function, for every read below.
    unsafe {
        let positions = items(table.positions, table.position_count)
            .iter()
            .map(|p| {
                Position::new(
                    text(p.file, p.file_len).unwrap_or_default(),
                    u32::try_from(p.line).unwrap_or(u32::MAX),
                    u32::try_from(p.column).unwrap_or(u32::MAX),
                )
            })
            .collect();

        let mut params = Vec::new();
        let mut cli = Vec::new();
        for p in items(table.params, table.param_count) {
            let name = text(p.name, p.name_len).expect("a parameter has a name");
            let ty = text(p.ty, p.ty_len).expect("a parameter has a type");
            params.push(engine::Param {
                name: name.to_owned(),
                slot: p.slot,
                default: p.default.map(|f| wrap(0, f)),
            });
            cli.push(Parameter {
                name: name.to_owned(),
                option: text(p.option, p.option_len)
                    .expect("a parameter has an option")
                    .to_owned(),
                ty: Type::parse(ty).unwrap_or_else(|| panic!("the type {ty:?} does not parse")),
                default: text(p.default_text, p.default_len).map(str::to_owned),
                doc: text(p.doc, p.doc_len).map(str::to_owned),
                primary: p.primary != 0,
            });
        }

        let mut steps = Vec::new();
        for s in items(table.steps, table.step_count) {
            match s.kind {
                0 => steps.push(Step::Value {
                    slot: s.slot,
                    expr: wrap(s.pos, s.expr.expect("an entry of values has an expression")),
                }),
                1 => {
                    let op: OpRef = *s.op;
                    let mut inv = Invocation::new(op, pos_of(s.pos));
                    for a in items(s.args, s.arg_count) {
                        let name = text(a.name, a.name_len).expect("an argument has a name");
                        inv = inv
                            .arg(name, wrap(a.pos, a.thunk))
                            .unwrap_or_else(|e| panic!("{e}"));
                    }
                    if let Some(f) = s.guard {
                        inv = inv.guard(wrap(s.pos, f));
                    }
                    if let Some(f) = s.description {
                        inv = inv.description(wrap(s.pos, f));
                    }
                    if let Some(f) = s.expr {
                        inv = inv.output(wrap(s.pos, f));
                    }
                    if s.slot > 0 {
                        inv = inv.slot(s.slot - 1);
                    }
                    steps.push(Step::Invoke(inv));
                }
                other => panic!("a step of the kind {other}"),
            }
        }

        let program = Program {
            positions,
            scenario: Scenario {
                params,
                slots: table.slots,
                steps,
                output: table.output.map(|f| wrap(0, f)),
            },
        };
        (program, cli)
    }
}

/// The tables and their sizes in words, for tests and for docs/abi.md.
pub fn layouts() -> Vec<(&'static str, usize, Vec<&'static str>)> {
    vec![
        (
            "rcl_position",
            RclPosition::WORDS,
            RclPosition::fields_not_words(),
        ),
        ("rcl_arg", RclArg::WORDS, RclArg::fields_not_words()),
        ("rcl_step", RclStep::WORDS, RclStep::fields_not_words()),
        ("rcl_param", RclParam::WORDS, RclParam::fields_not_words()),
        (
            "rcl_program",
            RclProgram::WORDS,
            RclProgram::fields_not_words(),
        ),
    ]
}

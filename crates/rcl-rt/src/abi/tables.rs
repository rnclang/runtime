//! The tables of a generated module, and how the engine reads them.
//!
//! Every field of a table has the size and the alignment of a pointer, so
//! a layout is a count of words and holds on 32-bit targets too. A string
//! is two fields, its pointer and its length. The macro
//! [`table!`](crate::table) checks this when the crate is compiled, and
//! describes each table for `abi.json` of a pack: the generator finds a
//! field by its name.
//!
//! Record values borrow their type tables. [`load`] turns the other tables
//! into the tables of the engine once, wrapping each generated function in
//! a closure, so that a built program and `runcil run` drive the same
//! engine. It evaluates nothing while it loads.

pub use rcl_value::layout::{Field, Table, is_word};

use crate::cli::Parameter;
use crate::engine::{self, Cx, Expr, Frame, Invocation, Policy, Program, Scenario, Step, Stop};
use crate::event::Position;
use crate::value::{RecordType, StrRef, Value};

use super::{OpRef, RclBinding, RclFragment, RclMember, RclTemplate, RclType, types};

/// The function of an expression: `i32 (ptr ctx, ptr frame, ptr out)`. It
/// returns 0 for a value, 1 for an error that it stored in the context, 2
/// for Unknown.
pub type Thunk =
    unsafe extern "C" fn(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32;

/// The step kinds of [`RclStep::kind`] by name.
pub const KINDS: [(&str, usize); 2] = [("value", KIND_VALUE), ("invocation", KIND_INVOCATION)];

/// The kind of a step that is an entry of `values`.
pub const KIND_VALUE: usize = 0;

/// The kind of a step that is an invocation.
pub const KIND_INVOCATION: usize = 1;

/// The keys of [`RclProp::key`] by name: the optional parts of an
/// invocation, as the source spells them.
pub const PROPERTIES: [(&str, usize); 9] = [
    ("when", PROP_WHEN),
    ("description", PROP_DESCRIPTION),
    ("output", PROP_OUTPUT),
    ("policy.timeout", PROP_TIMEOUT),
    ("policy.attempts", PROP_ATTEMPTS),
    ("policy.delay", PROP_DELAY),
    ("policy.allowFail", PROP_ALLOW_FAIL),
    ("policy.changedWhen", PROP_CHANGED_WHEN),
    ("policy.failedWhen", PROP_FAILED_WHEN),
];

const PROP_WHEN: usize = 0;
const PROP_DESCRIPTION: usize = 1;
const PROP_OUTPUT: usize = 2;
const PROP_TIMEOUT: usize = 3;
const PROP_ATTEMPTS: usize = 4;
const PROP_DELAY: usize = 5;
const PROP_ALLOW_FAIL: usize = 6;
const PROP_CHANGED_WHEN: usize = 7;
const PROP_FAILED_WHEN: usize = 8;

crate::table! {
    /// A position of the source: `file:line:column`.
    pub struct RclPosition as rcl_position {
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

crate::table! {
    /// An argument of an invocation, by the name of the contract.
    pub struct RclArg as rcl_arg {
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

crate::table! {
    /// An optional part of an invocation: its key from [`PROPERTIES`], the
    /// position of its value, and the function of the value.
    pub struct RclProp as rcl_prop {
        /// The key, a number of `properties` in `abi.json`.
        pub key: usize,
        /// The index of the position of the value.
        pub pos: usize,
        /// The function of the value.
        pub thunk: Thunk,
    }
}

crate::table! {
    /// A step: an entry of `values` (kind 0) or an invocation (kind 1).
    pub struct RclStep as rcl_step {
        /// 0 for an entry of `values`, 1 for an invocation.
        pub kind: usize,
        /// An invocation: the address of the symbol of the operation, such
        /// as `@rcl_op_exec`. An entry of `values`: null.
        optional op: *const OpRef,
        /// The index of the position of the head of the step.
        pub pos: usize,
        /// An entry of `values`: its slot. An invocation: the slot of its
        /// result plus 1, or 0 for none.
        pub slot: usize,
        /// The arguments, in the order of the source.
        optional args: *const RclArg,
        /// The number of arguments.
        optional arg_count: usize,
        /// The properties of an invocation, in the order of the source.
        optional props: *const RclProp,
        /// The number of properties.
        optional prop_count: usize,
        /// An entry of `values`: its expression. An invocation: null.
        optional expr: Option<Thunk>,
    }
}

crate::table! {
    /// A parameter of the entry scenario: what the engine binds and what
    /// the command line shows.
    pub struct RclParam as rcl_param {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The bytes of the option, without `--`.
        pub option: *const u8,
        /// The length of the option.
        pub option_len: usize,
        /// The description used for argument binding.
        pub type_ref: *const RclType,
        /// The display text of the type, for help only.
        pub ty: *const u8,
        /// The length of the type.
        pub ty_len: usize,
        /// The bytes of the default as the source writes it, or null for a
        /// required parameter.
        optional default_text: *const u8,
        /// The length of the default text.
        optional default_len: usize,
        /// The bytes of the documentation comment, or null.
        optional doc: *const u8,
        /// The length of the documentation comment.
        optional doc_len: usize,
        /// 1 for the primary parameter, 0 otherwise.
        pub primary: usize,
        /// The slot of the frame of the scenario.
        pub slot: usize,
        /// The function of the default, or null for a required parameter.
        optional default: Option<Thunk>,
    }
}

crate::table! {
    /// A program: the positions, the parameters and the steps of its entry
    /// scenario.
    pub struct RclProgram as rcl_program {
        /// The table of positions. A position index points into it.
        pub positions: *const RclPosition,
        /// The number of positions.
        pub position_count: usize,
        /// The parameters, in the order in which their defaults are
        /// evaluated.
        optional params: *const RclParam,
        /// The number of parameters.
        optional param_count: usize,
        /// The number of slots of the frame of the scenario.
        pub slots: usize,
        /// The steps.
        optional steps: *const RclStep,
        /// The number of steps.
        optional step_count: usize,
        /// The output of the scenario, or null.
        optional output: Option<Thunk>,
    }
}

crate::table! {
    /// A named template check in a test program.
    pub struct RclTest as rcl_test {
        /// The index of the position of the `test` keyword.
        pub pos: usize,
        /// The UTF-8 bytes of the test name.
        pub name: *const u8,
        /// The length of the name in bytes.
        pub name_len: usize,
        /// The function that renders and compares the values.
        pub check: Thunk,
    }
}

/// Wraps a generated function in a closure of the engine.
pub(super) fn wrap(pos: usize, f: Thunk) -> Expr {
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
pub(super) unsafe fn text(ptr: *const u8, len: usize) -> Option<&'static str> {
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
pub(super) unsafe fn items<'a, T>(ptr: *const T, count: usize) -> &'a [T] {
    if count == 0 {
        return &[];
    }
    // SAFETY: by the contract of the function.
    unsafe { std::slice::from_raw_parts(ptr, count) }
}

/// Read the positions shared by scenario and test programs.
///
/// # Safety
///
/// Every row points to a file name that lives for the whole program.
pub(super) unsafe fn positions(rows: &[RclPosition]) -> Vec<Position> {
    rows.iter()
        .map(|p| {
            // SAFETY: the caller supplies the file names as constant UTF-8.
            let file = unsafe { text(p.file, p.file_len) }.unwrap_or_default();
            Position::new(
                file,
                u32::try_from(p.line).unwrap_or(u32::MAX),
                u32::try_from(p.column).unwrap_or(u32::MAX),
            )
        })
        .collect()
}

/// Reads a program table into the tables of the engine and of the command
/// line. `rcl_run` calls it once, and the program holds one sequence, the
/// entry scenario; a module invoked in several places will be loaded once,
/// by the address of its table. Nothing is evaluated while it loads.
///
/// # Panics
///
/// If the table is not one that the generator writes: an invalid type
/// description, an argument name that the contract does not have, a step kind
/// that does not exist.
///
/// # Safety
///
/// The table and everything it points to are valid and live for the whole
/// program, its type descriptions are complete and acyclic, and its
/// functions have the signature [`Thunk`].
pub unsafe fn load(table: &RclProgram) -> (Program, Vec<Parameter>) {
    // SAFETY: by the contract of the function, for every read below.
    unsafe {
        let positions = positions(items(table.positions, table.position_count));

        let mut params = Vec::new();
        let mut cli = Vec::new();
        for p in items(table.params, table.param_count) {
            let name = text(p.name, p.name_len).expect("a parameter has a name");
            let display_type = text(p.ty, p.ty_len).expect("a parameter has a display type");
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
                ty: types::decode(p.type_ref),
                display_type: display_type.to_owned(),
                default: text(p.default_text, p.default_len).map(str::to_owned),
                doc: text(p.doc, p.doc_len).map(str::to_owned),
                primary: p.primary != 0,
            });
        }

        let mut steps = Vec::new();
        for s in items(table.steps, table.step_count) {
            match s.kind {
                KIND_VALUE => {
                    assert_eq!(s.prop_count, 0, "an entry of values has no properties");
                    steps.push(Step::Value {
                        slot: s.slot,
                        expr: wrap(s.pos, s.expr.expect("an entry of values has an expression")),
                    });
                }
                KIND_INVOCATION => {
                    let op: OpRef = *s.op;
                    let mut inv = Invocation::new(op, pos_of(s.pos));
                    for a in items(s.args, s.arg_count) {
                        let name = text(a.name, a.name_len).expect("an argument has a name");
                        inv = inv
                            .arg(name, wrap(a.pos, a.thunk))
                            .unwrap_or_else(|e| panic!("{e}"));
                    }
                    assert!(
                        s.expr.is_none(),
                        "an invocation has its output as a property"
                    );
                    let mut seen = Vec::new();
                    for p in items(s.props, s.prop_count) {
                        assert!(
                            !seen.contains(&p.key),
                            "the property {} is given twice",
                            p.key
                        );
                        seen.push(p.key);
                        let expr = wrap(p.pos, p.thunk);
                        inv = match p.key {
                            PROP_WHEN => inv.guard(expr),
                            PROP_DESCRIPTION => inv.description(expr),
                            PROP_OUTPUT => inv.output(expr),
                            PROP_TIMEOUT => inv.policy(Policy::Timeout, expr),
                            PROP_ATTEMPTS => inv.policy(Policy::Attempts, expr),
                            PROP_DELAY => inv.policy(Policy::Delay, expr),
                            PROP_ALLOW_FAIL => inv.policy(Policy::AllowFail, expr),
                            PROP_CHANGED_WHEN => inv.policy(Policy::ChangedWhen, expr),
                            PROP_FAILED_WHEN => inv.policy(Policy::FailedWhen, expr),
                            other => panic!("a property with the key {other}"),
                        };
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

/// The tables, in the order of docs/abi.md.
pub const TABLES: [Table; 14] = [
    RclPosition::TABLE,
    RclArg::TABLE,
    RclProp::TABLE,
    RclStep::TABLE,
    RclParam::TABLE,
    RclProgram::TABLE,
    RclTest::TABLE,
    StrRef::TABLE,
    RecordType::TABLE,
    RclType::TABLE,
    RclMember::TABLE,
    RclBinding::TABLE,
    RclTemplate::TABLE,
    RclFragment::TABLE,
];

/// The tables and their sizes in words, for tests and for docs/abi.md.
pub fn layouts() -> Vec<(&'static str, usize, Vec<&'static str>)> {
    vec![
        (
            RclPosition::TABLE.name,
            RclPosition::WORDS,
            RclPosition::fields_not_words(),
        ),
        (
            RclArg::TABLE.name,
            RclArg::WORDS,
            RclArg::fields_not_words(),
        ),
        (
            RclProp::TABLE.name,
            RclProp::WORDS,
            RclProp::fields_not_words(),
        ),
        (
            RclStep::TABLE.name,
            RclStep::WORDS,
            RclStep::fields_not_words(),
        ),
        (
            RclParam::TABLE.name,
            RclParam::WORDS,
            RclParam::fields_not_words(),
        ),
        (
            RclProgram::TABLE.name,
            RclProgram::WORDS,
            RclProgram::fields_not_words(),
        ),
        (
            RclTest::TABLE.name,
            RclTest::WORDS,
            RclTest::fields_not_words(),
        ),
        (
            StrRef::TABLE.name,
            StrRef::WORDS,
            StrRef::fields_not_words(),
        ),
        (
            RecordType::TABLE.name,
            RecordType::WORDS,
            RecordType::fields_not_words(),
        ),
        (
            RclType::TABLE.name,
            RclType::WORDS,
            RclType::fields_not_words(),
        ),
        (
            RclMember::TABLE.name,
            RclMember::WORDS,
            RclMember::fields_not_words(),
        ),
        (
            RclBinding::TABLE.name,
            RclBinding::WORDS,
            RclBinding::fields_not_words(),
        ),
        (
            RclTemplate::TABLE.name,
            RclTemplate::WORDS,
            RclTemplate::fields_not_words(),
        ),
        (
            RclFragment::TABLE.name,
            RclFragment::WORDS,
            RclFragment::fields_not_words(),
        ),
    ]
}

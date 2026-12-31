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
//! engine. It evaluates nothing while it loads, and it resolves every
//! address of a session row, as it resolves every `notify`.

pub use rcl_value::layout::{Field, Table, is_word};

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cli::{Origin, Parameter};
use crate::engine::tags::{self, ProgramTags, Read, Sel, SelStep};
use crate::engine::{
    self, Binding, Body, Cx, Expr, Frame, Invocation, Level, Manages, Match, Module, Notify, Part,
    Policy, Program, Scenario, Sequence, SessionAddr, SessionKind, SessionRow, Step, Stop,
};
use crate::event::Position;
use crate::event::record::Sources;
use crate::host::Machine;
use crate::session::SettingType;
use crate::value::{RecordType, StrRef, Value};

use super::{OpRef, RclBinding, RclFragment, RclMember, RclTemplate, RclType, SessionRef, types};

/// The function of an expression: `i32 (ptr ctx, ptr frame, ptr out)`. It
/// returns 0 for a value, 1 for an error that it stored in the context, 2
/// for Unknown.
pub type Thunk =
    unsafe extern "C" fn(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32;

/// The step kinds of [`RclStep::kind`] by name.
pub const KINDS: [(&str, usize); 5] = [
    ("value", KIND_VALUE),
    ("invocation", KIND_INVOCATION),
    ("group", KIND_GROUP),
    ("match", KIND_MATCH),
    ("session", KIND_SESSION),
];

/// The kind of a step that is an entry of `values`.
pub const KIND_VALUE: usize = 0;

/// The kind of a step that is an invocation of an operation or a module.
pub const KIND_INVOCATION: usize = 1;

/// The kind of a step that is a group.
pub const KIND_GROUP: usize = 2;

/// The kind of a step that is a `match` step.
pub const KIND_MATCH: usize = 3;

/// The kind of a step that binds the settings of a managed session.
pub const KIND_SESSION: usize = 4;

/// The numbers of [`RclParam::origin`] by name. A scenario has parameters of
/// the first one only; the others are for the wrapper of a run over an
/// inventory (inventory.md, section 5.3).
pub const ORIGINS: [(&str, usize); 8] = [
    ("option", ORIGIN_OPTION),
    ("default", ORIGIN_DEFAULT),
    ("given", ORIGIN_GIVEN),
    ("forks", ORIGIN_FORKS),
    ("maxFailures", ORIGIN_MAX_FAILURES),
    ("user", ORIGIN_USER),
    ("prompt", ORIGIN_PROMPT),
    ("plays", ORIGIN_PLAYS),
];

const ORIGIN_OPTION: usize = 0;
const ORIGIN_DEFAULT: usize = 1;
const ORIGIN_GIVEN: usize = 2;
const ORIGIN_FORKS: usize = 3;
const ORIGIN_MAX_FAILURES: usize = 4;
const ORIGIN_USER: usize = 5;
const ORIGIN_PROMPT: usize = 6;
const ORIGIN_PLAYS: usize = 7;

/// The kinds of [`RclSession::kind`] by name (design/runtime.md, section
/// 13.15).
pub const SESSION_KINDS: [(&str, usize); 3] = [
    ("managed", SESSION_MANAGED),
    ("required", SESSION_REQUIRED),
    ("undeclared", SESSION_UNDECLARED),
];

/// An entry of a `sessions` block.
pub const SESSION_MANAGED: usize = 0;

/// `session name: T` of a module.
pub const SESSION_REQUIRED: usize = 1;

/// The name of a session type that stands for a session.
pub const SESSION_UNDECLARED: usize = 2;

/// The keys of [`RclProp::key`] by name: the optional parts of a step, as
/// the source spells them, and the sequences that a step holds
/// (design/runtime.md, section 13.2).
pub const PROPERTIES: [(&str, usize); 24] = [
    ("when", PROP_WHEN),
    ("title", PROP_TITLE),
    ("output", PROP_OUTPUT),
    ("policy.timeout", PROP_TIMEOUT),
    ("policy.attempts", PROP_ATTEMPTS),
    ("policy.delay", PROP_DELAY),
    ("policy.allowFail", PROP_ALLOW_FAIL),
    ("policy.changedWhen", PROP_CHANGED_WHEN),
    ("policy.failedWhen", PROP_FAILED_WHEN),
    ("steps", PROP_STEPS),
    ("on failure", PROP_ON_FAILURE),
    ("always", PROP_ALWAYS),
    ("subject", PROP_SUBJECT),
    ("case", PROP_CASE),
    ("else", PROP_ELSE),
    ("notify", PROP_NOTIFY),
    ("each", PROP_EACH),
    ("concurrency", PROP_CONCURRENCY),
    ("maxFailures", PROP_MAX_FAILURES),
    ("on", PROP_ON),
    ("target", PROP_TARGET),
    ("using", PROP_USING),
    ("deferHandlers", PROP_DEFER_HANDLERS),
    ("sharedLimit", PROP_SHARED_LIMIT),
];

const PROP_WHEN: usize = 0;
const PROP_TITLE: usize = 1;
const PROP_OUTPUT: usize = 2;
const PROP_TIMEOUT: usize = 3;
const PROP_ATTEMPTS: usize = 4;
const PROP_DELAY: usize = 5;
const PROP_ALLOW_FAIL: usize = 6;
const PROP_CHANGED_WHEN: usize = 7;
const PROP_FAILED_WHEN: usize = 8;
const PROP_STEPS: usize = 9;
const PROP_ON_FAILURE: usize = 10;
const PROP_ALWAYS: usize = 11;
const PROP_SUBJECT: usize = 12;
const PROP_CASE: usize = 13;
const PROP_ELSE: usize = 14;
const PROP_NOTIFY: usize = 15;
const PROP_EACH: usize = 16;
const PROP_CONCURRENCY: usize = 17;
const PROP_MAX_FAILURES: usize = 18;
const PROP_ON: usize = 19;
const PROP_TARGET: usize = 20;
const PROP_USING: usize = 21;
const PROP_DEFER_HANDLERS: usize = 22;
const PROP_SHARED_LIMIT: usize = 23;

/// The keys that a step of each kind can have.
fn allowed(kind: usize) -> &'static [usize] {
    match kind {
        KIND_INVOCATION => &[
            PROP_WHEN,
            PROP_TITLE,
            PROP_OUTPUT,
            PROP_TIMEOUT,
            PROP_ATTEMPTS,
            PROP_DELAY,
            PROP_ALLOW_FAIL,
            PROP_CHANGED_WHEN,
            PROP_FAILED_WHEN,
            PROP_ON_FAILURE,
            PROP_ALWAYS,
            PROP_NOTIFY,
            PROP_EACH,
            PROP_CONCURRENCY,
            PROP_MAX_FAILURES,
            PROP_TARGET,
            PROP_USING,
            PROP_DEFER_HANDLERS,
            PROP_SHARED_LIMIT,
        ],
        KIND_GROUP => &[
            PROP_WHEN,
            PROP_TITLE,
            PROP_TIMEOUT,
            PROP_ATTEMPTS,
            PROP_DELAY,
            PROP_ALLOW_FAIL,
            PROP_STEPS,
            PROP_ON_FAILURE,
            PROP_ALWAYS,
            PROP_EACH,
            PROP_CONCURRENCY,
            PROP_MAX_FAILURES,
            PROP_ON,
            PROP_DEFER_HANDLERS,
            PROP_SHARED_LIMIT,
        ],
        KIND_MATCH => &[PROP_SUBJECT, PROP_CASE, PROP_ELSE],
        KIND_SESSION => &[],
        _ => &[],
    }
}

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
    /// An argument of an invocation, by the name of the contract or of the
    /// parameter of the module.
    pub struct RclArg as rcl_arg {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The index of the position of the value.
        pub pos: usize,
        /// The function of the value.
        pub thunk: Thunk,
        /// The level of the value: 0 public, 1 marked, 2 sensitive.
        optional level: usize,
        /// The parts that are not public of a list or a block written in
        /// place, or null to redact the whole value.
        optional parts: *const RclPart,
        /// The number of parts.
        optional part_count: usize,
    }
}

crate::table! {
    /// A part of an argument whose value is not public: an element of a
    /// list by its index, or a value of a block or a map by its key.
    pub struct RclPart as rcl_part {
        /// The index of the element of a list. Ignored with a key.
        pub index: usize,
        /// The bytes of the key, or null for an element of a list.
        optional key: *const u8,
        /// The length of the key.
        optional key_len: usize,
    }
}

crate::table! {
    /// An optional part of a step: its key from [`PROPERTIES`], the
    /// position of its value, and the function of the value, a sequence,
    /// or both.
    pub struct RclProp as rcl_prop {
        /// The key, a number of `properties` in `abi.json`.
        pub key: usize,
        /// The index of the position of the value.
        pub pos: usize,
        /// The function of the value.
        optional thunk: Option<Thunk>,
        /// The sequence: the steps of a group, a hook or a case, or the
        /// table of the handler that `notify` names.
        optional seq: *const RclSeq,
        /// The level of the value of the function: 0 public, 1 marked, 2
        /// sensitive.
        optional level: usize,
        /// The session of `on`, `target` and `using`: a row of a table of
        /// sessions. Null for the target of the scope.
        optional session: *const RclSession,
    }
}

crate::table! {
    /// A step: an entry of `values`, an invocation, a group or a `match`
    /// step.
    pub struct RclStep as rcl_step {
        /// A number of `kinds` in `abi.json`.
        pub kind: usize,
        /// An invocation of an operation: the address of the symbol of the
        /// operation, such as `@rcl_op_exec`. Otherwise null.
        optional op: *const OpRef,
        /// The index of the position of the head of the step.
        pub pos: usize,
        /// An entry of `values`: its slot. Another step: the slot of its
        /// result plus 1, or 0 for none.
        pub slot: usize,
        /// The arguments, in the order of the source.
        optional args: *const RclArg,
        /// The number of arguments.
        optional arg_count: usize,
        /// The properties, in the order of the source.
        optional props: *const RclProp,
        /// The number of properties.
        optional prop_count: usize,
        /// An entry of `values`: its expression. Otherwise null.
        optional expr: Option<Thunk>,
        /// An invocation of a module: its table. Otherwise null.
        optional module: *const RclModule,
        /// An entry of `values`: the level of its expression, 0 public, 1
        /// marked, 2 sensitive.
        optional level: usize,
        /// An invocation: the names of the fields of the result that are
        /// sensitive.
        optional sensitive: *const StrRef,
        /// The number of such fields.
        optional sensitive_count: usize,
        /// An invocation: 1 if no event shows its arguments, the key of an
        /// iteration and the values of the steps inside it, as `sensitive:
        /// true` says.
        optional private: usize,
    }
}

crate::table! {
    /// A parameter of the entry scenario or of a module: what the engine
    /// binds and what the command line shows.
    pub struct RclParam as rcl_param {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The bytes of the option, without `--`. Only the command line
        /// reads it.
        optional option: *const u8,
        /// The length of the option.
        optional option_len: usize,
        /// The description used for argument binding.
        optional type_ref: *const RclType,
        /// The display text of the type, for help only.
        optional ty: *const u8,
        /// The length of the type.
        optional ty_len: usize,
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
        /// The slot of the frame of the scenario or the module.
        pub slot: usize,
        /// The function of the default, or null for a required parameter.
        optional default: Option<Thunk>,
        /// The parameters that the default reads, as indexes into the same
        /// table.
        optional reads: *const usize,
        /// The number of such parameters.
        optional read_count: usize,
        /// 1 for a secret, 0 otherwise. A secret has no default. The entry
        /// scenario gets its value from the sources of the program, a
        /// module from an argument of the invocation.
        optional secret: usize,
        /// Where the value comes from, a number of [`ORIGINS`].
        optional origin: usize,
        /// For the origin `given`: the parameters of the scenario that the
        /// wrapper runs. Their slots, defaults and secrets are not read.
        optional given: *const RclParam,
        /// The number of these parameters.
        optional given_count: usize,
    }
}

crate::table! {
    /// A program: the positions, and the parameters, the steps, the output
    /// and the handlers of its entry scenario.
    pub struct RclProgram as rcl_program {
        /// The table of positions. A position index points into it.
        pub positions: *const RclPosition,
        /// The number of positions.
        pub position_count: usize,
        /// The parameters, in the order of their declarations.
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
        /// The handlers of the entry scenario, in the order of their
        /// declarations.
        optional handlers: *const RclHandler,
        /// The number of handlers.
        optional handler_count: usize,
        /// The sessions of the entry scenario.
        optional sessions: *const RclSession,
        /// The number of sessions.
        optional session_count: usize,
        /// The bytes of the path of the entry file, from the root of the
        /// project.
        optional entry: *const u8,
        /// The length of the path.
        optional entry_len: usize,
        /// The files of the project that the program was built from, for
        /// the record of a run.
        optional sources: *const RclSource,
        /// The number of files.
        optional source_count: usize,
        /// The data of the selection for the steps of the entry scenario.
        optional sel: *const RclSel,
        /// The tags of the program, each once, in ascending order of the
        /// bytes of their names.
        optional tags: *const RclTag,
        /// The number of tags.
        optional tag_count: usize,
        /// The modules where the selection starts, for the wrapper of a run
        /// over an inventory. Null: the selection starts at the program.
        optional select: *const *const RclModule,
        /// The number of these modules.
        optional select_count: usize,
        /// The symbol `rcl_selection`, for a program with tags.
        optional selection: *const Selection,
        /// The bytes of the name and the version of the tool that built the
        /// program, as in `runcil 0.3.1`.
        optional tool: *const u8,
        /// The length of that text.
        optional tool_len: usize,
    }
}

crate::table! {
    /// A file of the project that a program was built from.
    pub struct RclSource as rcl_source {
        /// The bytes of the path, from the root of the project.
        pub file: *const u8,
        /// The length of the path.
        pub file_len: usize,
        /// The 32 bytes of the SHA-256 of the file.
        pub sha256: *const [u8; 32],
    }
}

crate::table! {
    /// A sequence: the steps of a module, a group, a hook, a case or a
    /// handler. Its address names it.
    pub struct RclSeq as rcl_seq {
        /// The number of slots of the frame of the sequence.
        pub slots: usize,
        /// The steps.
        optional steps: *const RclStep,
        /// The number of steps.
        optional step_count: usize,
        /// The handlers, in the order of their declarations.
        optional handlers: *const RclHandler,
        /// The number of handlers.
        optional handler_count: usize,
        /// The output, called with the frame of the sequence, or null.
        optional output: Option<Thunk>,
        /// The level of the output: 0 public, 1 marked, 2 sensitive.
        optional output_level: usize,
        /// The sessions of the sequence, in the order of their rows.
        optional sessions: *const RclSession,
        /// The number of sessions.
        optional session_count: usize,
        /// The data of the selection for the steps of the sequence.
        optional sel: *const RclSel,
    }
}

crate::table! {
    /// A tag of a program (design/runtime.md, section 13.25).
    pub struct RclTag as rcl_tag {
        /// The bytes of the name.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
    }
}

crate::table! {
    /// The data of the selection of one sequence: the tags of its steps and
    /// what they read.
    pub struct RclSel as rcl_sel {
        /// One row for each step of the sequence, in their order.
        optional steps: *const RclSelStep,
        /// The symbols of `@unit.tags` of the file, as indexes into the
        /// tags of the program. Only the sequence of a scenario has them.
        optional unit_tags: *const usize,
        /// The number of these symbols.
        optional unit_tag_count: usize,
        /// What the output of the sequence reads.
        optional output_reads: *const RclRead,
        /// The number of these reads.
        optional output_read_count: usize,
    }
}

crate::table! {
    /// The tags of a step and what its functions read.
    pub struct RclSelStep as rcl_sel_step {
        /// The symbols of `@tags` before the step, as indexes into the tags
        /// of the program.
        optional tags: *const usize,
        /// The number of these symbols.
        optional tag_count: usize,
        /// The names of steps and of `values` that the functions of the row
        /// read, each once.
        optional reads: *const RclRead,
        /// The number of these reads.
        optional read_count: usize,
        /// 1 if the argument `readOnly` of the invocation is the constant
        /// `true`. The loader does not read it: only the modes that add
        /// steps to a selection need it.
        optional read_only: usize,
    }
}

crate::table! {
    /// A name that the functions of a row read.
    pub struct RclRead as rcl_read {
        /// The row of `steps` that binds the name: a step with a name after
        /// `as`, or an entry of `values`, of a sequence around the place.
        pub step: *const RclStep,
        /// The index of the position of the name in the expression.
        pub pos: usize,
        /// 1 if the expression reads the output of the result.
        optional output: usize,
    }
}

crate::table! {
    /// A session of a sequence: a managed, a required or an undeclared
    /// session (design/runtime.md, section 13.15). Its address names it.
    pub struct RclSession as rcl_session {
        /// A number of `session_kinds` in `abi.json`.
        pub kind: usize,
        /// The bytes of the name: the field `session` of events.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The address of the symbol of the session type, such as
        /// `@rcl_session_sudo`. Null for a required session.
        optional r#type: *const SessionRef,
        /// The session that the setting of the type that holds a session
        /// names, or null if the setting is not given.
        optional via: *const RclSession,
        /// The bytes of the name of the profile of the session, for a type
        /// that names its profile with a setting.
        optional profile: *const u8,
        /// The length of the profile.
        optional profile_len: usize,
        /// The bytes of the key `kernel` of that profile, or null.
        optional kernel: *const u8,
        /// The length of the kernel.
        optional kernel_len: usize,
    }
}

crate::table! {
    /// A handler of a sequence.
    pub struct RclHandler as rcl_handler {
        /// The bytes of the name, for the event `handler`.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The index of the position of the name in the declaration.
        pub pos: usize,
        /// Its steps. No other handler has this table.
        pub seq: *const RclSeq,
    }
}

crate::table! {
    /// A module, as the head of an invocation names it.
    pub struct RclModule as rcl_module {
        /// The bytes of the name: the field `operation` of events.
        pub name: *const u8,
        /// The length of the name.
        pub name_len: usize,
        /// The bytes of the file: the field `module` of events.
        pub file: *const u8,
        /// The length of the file.
        pub file_len: usize,
        /// The parameters, in the order of their declarations.
        optional params: *const RclParam,
        /// The number of parameters.
        optional param_count: usize,
        /// The steps, the handlers and the output of its scenario.
        pub seq: *const RclSeq,
        /// 1 for an operation that is a module, 0 otherwise.
        optional operation: usize,
        /// The default deadline of such an operation, a duration, or null.
        optional timeout: Option<Thunk>,
        /// 1 for `once: session`: the result of an invocation is kept with
        /// the connection of its session. Only an operation without
        /// parameters has it.
        optional once: usize,
        /// The thing that such an operation manages, or null.
        optional manages: *const RclManages,
    }
}

crate::table! {
    /// The thing that an operation manages, the key `manages` of a manifest.
    pub struct RclManages as rcl_manages {
        /// The bytes of the kind.
        pub kind: *const u8,
        /// The length of the kind.
        pub kind_len: usize,
        /// The parameters that name the thing, as indexes into the
        /// parameters of the module.
        optional key: *const usize,
        /// The number of indexes.
        optional key_count: usize,
        /// 1 if other steps can manage the rest of the thing, 0 otherwise.
        optional part: usize,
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
/// line. `rcl_run` calls it once. Every sequence and every module is loaded
/// once, by the address of its table, and every `notify` is resolved to
/// the handler that it names. Nothing is evaluated while it loads.
///
/// # Panics
///
/// If the table is not one that the generator writes: an invalid type
/// description, an argument name that the contract or the module does not
/// have, a step kind that does not exist, a key that the kind of the step
/// does not have or that stands twice, a group without `steps`, an
/// invocation with both or neither of an operation and a module, a
/// `notify` that names no handler of a sequence around the step, two
/// handlers with one table (design/runtime.md, section 13.2), a table of
/// sessions that section 13.15 refuses, or a table of the selection that
/// section 13.25 refuses.
///
/// # Safety
///
/// The table and everything it points to are valid and live for the whole
/// program, its type descriptions are complete and acyclic, and its
/// functions have the signature [`Thunk`].
pub unsafe fn load(table: &RclProgram) -> (Program, Vec<Parameter>) {
    // SAFETY: by the contract of the function.
    let (program, params, _) = unsafe { load_with_machine(table) };
    (program, params)
}

/// Loads a program table as [`load`] does, with the machine of the program
/// that its operations name, or `None` if none of them uses a machine.
///
/// # Safety
///
/// As for [`load`].
pub unsafe fn load_with_machine(
    table: &RclProgram,
) -> (Program, Vec<Parameter>, Option<&'static dyn Machine>) {
    // SAFETY: by the contract of the function, for every read below.
    unsafe {
        let positions = positions(items(table.positions, table.position_count));
        let rows = items(table.params, table.param_count);
        let mut loader = Loader {
            tags: table.tag_count,
            selection: table.selection.as_ref(),
            ..Loader::default()
        };
        let mut seq = loader.parts(
            Parts {
                slots: table.slots,
                steps: items(table.steps, table.step_count),
                handlers: items(table.handlers, table.handler_count),
                output: table.output,
                output_level: 0,
                sessions: items(table.sessions, table.session_count),
                sel: table.sel,
            },
            Role::Program,
            &mut Vec::new(),
        );
        assert!(
            (table.tag_count > 0) == loader.selection.is_some(),
            "a program with tags, and no other, names the code of the selection"
        );
        if let Some(selection) = loader.selection {
            let program = Some((selection.program)(&loader, table));
            seq.sel.get_or_insert_default().program = program;
        }
        let program = Program {
            positions,
            scenario: Scenario {
                params: params(rows),
                seq,
            },
        };
        (program, parameters(rows), loader.machine)
    }
}

/// The parameters of an entry scenario, as the command line binds them.
///
/// # Safety
///
/// The rows are valid, as [`load`] requires.
unsafe fn parameters(rows: &[RclParam]) -> Vec<Parameter> {
    // SAFETY: by the contract of the function, for every read below.
    let one = |p: &RclParam| unsafe {
        let name = text(p.name, p.name_len).expect("a parameter has a name");
        let display_type = text(p.ty, p.ty_len).expect("a parameter has a display type");
        assert!(!p.type_ref.is_null(), "a parameter has a type");
        let secret = p.secret != 0;
        assert!(
            !secret || (p.default.is_none() && p.primary == 0),
            "the secret {name} has no default and is not primary"
        );
        let option = if secret {
            String::new()
        } else {
            text(p.option, p.option_len)
                .expect("a parameter has an option")
                .to_owned()
        };
        Parameter {
            name: name.to_owned(),
            option,
            ty: types::decode(p.type_ref),
            display_type: display_type.to_owned(),
            default: text(p.default_text, p.default_len).map(str::to_owned),
            doc: text(p.doc, p.doc_len).map(str::to_owned),
            primary: p.primary != 0,
            secret,
            origin: origin(p),
        }
    };
    rows.iter().map(one).collect()
}

/// Where the value of a parameter of an entry scenario comes from.
///
/// # Safety
///
/// The row is valid, as [`load`] requires.
unsafe fn origin(p: &RclParam) -> Origin {
    match p.origin {
        ORIGIN_OPTION => Origin::Option,
        ORIGIN_DEFAULT => Origin::Default,
        ORIGIN_GIVEN => {
            // SAFETY: by the contract of the function.
            let mut rows = unsafe { parameters(items(p.given, p.given_count)) };
            for row in &mut rows {
                row.origin = Origin::Host;
            }
            Origin::Given(rows)
        }
        ORIGIN_FORKS => Origin::Forks,
        ORIGIN_MAX_FAILURES => Origin::MaxFailures,
        ORIGIN_USER => Origin::User,
        ORIGIN_PROMPT => Origin::Prompt,
        ORIGIN_PLAYS => Origin::Plays,
        other => panic!("{other} is no origin of a parameter"),
    }
}

/// The files that a program was built from, and the tool, for the record of
/// its run. A generator that does not know the fields leaves them zero, and
/// the record then names no file and no tool.
///
/// # Safety
///
/// As for [`load`].
pub unsafe fn sources(table: &RclProgram) -> Sources {
    // SAFETY: by the contract of the function, for every read below.
    unsafe {
        Sources {
            entry: text(table.entry, table.entry_len)
                .unwrap_or_default()
                .to_owned(),
            tool: text(table.tool, table.tool_len)
                .unwrap_or_default()
                .to_owned(),
            files: items(table.sources, table.source_count)
                .iter()
                .map(|source| {
                    let file = text(source.file, source.file_len).expect("a source has a path");
                    assert!(!source.sha256.is_null(), "the source {file} has a digest");
                    (file.to_owned(), *source.sha256)
                })
                .collect(),
        }
    }
}

/// The parameters of a scenario or a module, as the engine binds them.
///
/// # Safety
///
/// The rows are valid, as [`load`] requires.
unsafe fn params(rows: &[RclParam]) -> Vec<engine::Param> {
    rows.iter()
        .map(|p| {
            // SAFETY: by the contract of the function.
            let (name, reads) = unsafe {
                (
                    text(p.name, p.name_len).expect("a parameter has a name"),
                    items(p.reads, p.read_count),
                )
            };
            assert!(
                reads.iter().all(|&r| r < rows.len()),
                "the default of {name} reads a parameter outside the table"
            );
            engine::Param {
                name: name.to_owned(),
                secret: p.secret != 0,
                slot: p.slot,
                default: p.default.map(|f| wrap(0, f)),
                reads: reads.to_vec(),
            }
        })
        .collect()
}

/// Loads the sequences and modules of a program, each once by its address.
#[derive(Default)]
struct Loader {
    seqs: HashMap<usize, Arc<Sequence>>,
    modules: HashMap<usize, Arc<Module>>,
    /// The tables of the handlers that were seen.
    handlers: HashSet<usize>,
    /// The number of tags of the program.
    tags: usize,
    /// The code of the selection, for a program with tags.
    selection: Option<&'static Selection>,
    /// The machine of the program, from the first operation that names it.
    machine: Option<&'static dyn Machine>,
}

/// A sequence around a step: its steps, its handlers and its sessions.
struct Outer {
    steps: &'static [RclStep],
    handlers: &'static [RclHandler],
    sessions: &'static [RclSession],
    /// How many of the handlers run before what is loaded: those up to the
    /// one that is loaded, and none for a step.
    ran: usize,
}

/// The sequences around a step, from the outermost to the innermost, up to
/// the sequence of the module or the entry scenario.
type Around = Vec<Outer>;

/// The parts of a sequence, from an `rcl_seq` or the `rcl_program`.
struct Parts {
    slots: usize,
    steps: &'static [RclStep],
    handlers: &'static [RclHandler],
    output: Option<Thunk>,
    output_level: usize,
    sessions: &'static [RclSession],
    sel: *const RclSel,
}

/// What a sequence is to its owner: which kinds of session rows its table
/// can hold (design/runtime.md, section 13.15).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// The entry scenario: managed and undeclared rows.
    Program,
    /// The sequence of a module: managed, required and undeclared rows.
    Module,
    /// The `steps` of a group: managed and undeclared rows.
    Steps,
    /// A hook or a handler: undeclared rows.
    Hook,
    /// A case of a `match` step: no row.
    Case,
}

impl Role {
    fn holds(self, kind: SessionKind) -> bool {
        match self {
            Role::Program | Role::Steps => kind != SessionKind::Required,
            Role::Module => true,
            Role::Hook => kind == SessionKind::Undeclared,
            Role::Case => false,
        }
    }
}

impl Loader {
    /// A sequence from its parts. Its handlers and its sessions join
    /// `around` while its steps and handlers are loaded.
    ///
    /// # Safety
    ///
    /// The parts are valid, as [`load`] requires.
    unsafe fn parts(&mut self, parts: Parts, role: Role, around: &mut Around) -> Sequence {
        around.push(Outer {
            steps: parts.steps,
            handlers: parts.handlers,
            sessions: parts.sessions,
            ran: 0,
        });
        let mut seq = Sequence::new(parts.slots, Vec::new());
        // SAFETY: by the contract of the function.
        seq.sessions = unsafe { sessions(parts.sessions, role, around) };
        for (index, h) in parts.handlers.iter().enumerate() {
            around.last_mut().expect("its own row").ran = index + 1;
            assert!(
                self.handlers.insert(h.seq as usize),
                "two handlers have one table"
            );
            // SAFETY: by the contract of the function.
            let (name, inner) = unsafe {
                (
                    text(h.name, h.name_len).expect("a handler has a name"),
                    self.seq(h.seq, Role::Hook, around),
                )
            };
            seq = seq.handler(name, pos_of(h.pos), inner);
        }
        around.last_mut().expect("its own row").ran = 0;
        // The steps of the kind `session` bind the managed rows in their
        // order, among the first rows of values (section 13.15).
        let mut managed = (0..seq.sessions.len())
            .filter(|&i| seq.sessions[i].kind == SessionKind::Managed)
            .collect::<Vec<_>>()
            .into_iter();
        let mut before = true;
        for s in parts.steps {
            if s.kind == KIND_SESSION {
                assert!(
                    before,
                    "a step of the kind session follows a step that is neither a value nor a session"
                );
                assert_eq!(
                    Some(s.slot),
                    managed.next(),
                    "the steps of the kind session bind the managed rows in their order"
                );
                // SAFETY: by the contract of the function.
                let step = unsafe { binding(s, &seq.sessions[s.slot]) };
                seq.steps.push(step);
                continue;
            }
            before &= s.kind == KIND_VALUE;
            // SAFETY: by the contract of the function.
            let step = unsafe { self.step(s, around) };
            seq.steps.push(step);
        }
        assert!(
            managed.next().is_none(),
            "every managed row has a step of the kind session"
        );
        seq.output = parts
            .output
            .map(|f| wrap(0, f).level(level(parts.output_level)));
        if !parts.sel.is_null() {
            let selection = self
                .selection
                .expect("a program without tags has no selection");
            // SAFETY: by the contract of the function.
            seq.sel = Some(unsafe { (selection.sequence)(self, &*parts.sel, role, around) });
        }
        around.pop();
        seq
    }

    /// The sequence at `ptr`, loaded once.
    ///
    /// # Safety
    ///
    /// `ptr` points to a valid table, as [`load`] requires.
    unsafe fn seq(&mut self, ptr: *const RclSeq, role: Role, around: &mut Around) -> Arc<Sequence> {
        assert!(!ptr.is_null(), "a sequence has a table");
        if let Some(seq) = self.seqs.get(&(ptr as usize)) {
            return Arc::clone(seq);
        }
        // SAFETY: by the contract of the function.
        let seq = unsafe {
            let t = &*ptr;
            Arc::new(self.parts(
                Parts {
                    slots: t.slots,
                    steps: items(t.steps, t.step_count),
                    handlers: items(t.handlers, t.handler_count),
                    output: t.output,
                    output_level: t.output_level,
                    sessions: items(t.sessions, t.session_count),
                    sel: t.sel,
                },
                role,
                around,
            ))
        };
        self.seqs.insert(ptr as usize, Arc::clone(&seq));
        seq
    }

    /// The tags of the program, and the modules where their selection starts.
    ///
    /// # Safety
    ///
    /// The table is valid, as [`load`] requires.
    unsafe fn program_tags(&self, table: &RclProgram) -> ProgramTags {
        // SAFETY: by the contract of the function.
        let names: Vec<String> = unsafe { items(table.tags, table.tag_count) }
            .iter()
            .map(|t| {
                // SAFETY: by the contract of the function.
                let name = unsafe { text(t.name, t.name_len) };
                name.expect("a tag has a name").to_owned()
            })
            .collect();
        assert!(
            names.windows(2).all(|pair| pair[0] < pair[1]),
            "the tags of a program are in ascending order"
        );
        // SAFETY: by the contract of the function.
        let start = unsafe { items(table.select, table.select_count) }.iter();
        let start = start.map(|module| {
            let module = self.modules.get(&(*module as usize));
            Arc::clone(module.expect("select names modules that a step invokes"))
        });
        ProgramTags {
            names,
            start: start.collect(),
            pass: tags::pass,
        }
    }

    /// The data of the selection of the innermost sequence of `around`.
    ///
    /// # Safety
    ///
    /// The table is valid, as [`load`] requires.
    unsafe fn sel(&self, sel: &RclSel, role: Role, around: &Around) -> Sel {
        assert!(
            sel.unit_tag_count == 0 || matches!(role, Role::Program | Role::Module),
            "only the sequence of a scenario has the tags of a file"
        );
        let steps = around.last().map_or(&[][..], |outer| outer.steps);
        assert!(
            steps.is_empty() || !sel.steps.is_null(),
            "the selection of a sequence has a row for each step"
        );
        let tags = |rows: &[usize]| {
            assert!(
                rows.iter().all(|&tag| tag < self.tags),
                "a step has a tag outside the tags of the program"
            );
            rows.to_vec()
        };
        let reads = |rows: &[RclRead], before: usize| {
            rows.iter().map(|r| read(around, r, before)).collect()
        };
        // SAFETY: by the contract of the function, for every read below.
        unsafe {
            Sel {
                steps: items(sel.steps, steps.len())
                    .iter()
                    .zip(steps)
                    .enumerate()
                    .map(|(index, (row, step))| {
                        assert!(
                            row.tag_count == 0 || !matches!(step.kind, KIND_VALUE | KIND_SESSION),
                            "a row of the kind {} has no tags",
                            step.kind
                        );
                        SelStep {
                            tags: tags(items(row.tags, row.tag_count)),
                            reads: reads(items(row.reads, row.read_count), index),
                        }
                    })
                    .collect(),
                unit_tags: tags(items(sel.unit_tags, sel.unit_tag_count)),
                output_reads: reads(items(sel.output_reads, sel.output_read_count), steps.len()),
                program: None,
            }
        }
    }

    /// The module at `ptr`, loaded once. A module does not see the
    /// handlers of its caller.
    ///
    /// # Safety
    ///
    /// `ptr` points to a valid table, as [`load`] requires.
    unsafe fn module(&mut self, ptr: *const RclModule) -> Arc<Module> {
        if let Some(module) = self.modules.get(&(ptr as usize)) {
            return Arc::clone(module);
        }
        // SAFETY: by the contract of the function.
        let module = unsafe {
            let m = &*ptr;
            assert!(
                m.once == 0 || (m.operation != 0 && m.param_count == 0),
                "only an operation without parameters has once"
            );
            Arc::new(Module {
                name: text(m.name, m.name_len)
                    .expect("a module has a name")
                    .to_owned(),
                file: text(m.file, m.file_len)
                    .expect("a module has a file")
                    .to_owned(),
                params: params(items(m.params, m.param_count)),
                seq: self.seq(m.seq, Role::Module, &mut Vec::new()),
                operation: m.operation != 0,
                timeout: m.timeout.map(|f| wrap(0, f)),
                once: m.once != 0,
                manages: m.manages.as_ref().map(|thing| {
                    let key = items(thing.key, thing.key_count);
                    assert!(
                        m.operation != 0 && key.iter().all(|&i| i < m.param_count),
                        "only an operation manages a thing, and its parameters name it"
                    );
                    Manages {
                        kind: text(thing.kind, thing.kind_len)
                            .expect("a thing has a kind")
                            .into(),
                        key: key.into(),
                        part: thing.part != 0,
                    }
                }),
            })
        };
        self.modules.insert(ptr as usize, Arc::clone(&module));
        module
    }

    /// A step.
    ///
    /// # Safety
    ///
    /// The row is valid, as [`load`] requires.
    unsafe fn step(&mut self, s: &RclStep, around: &mut Around) -> Step {
        // SAFETY: by the contract of the function.
        let (args, props) = unsafe { (items(s.args, s.arg_count), items(s.props, s.prop_count)) };
        if s.kind == KIND_VALUE {
            assert!(props.is_empty(), "an entry of values has no properties");
            assert!(
                s.op.is_null() && s.module.is_null() && args.is_empty(),
                "an entry of values invokes nothing"
            );
            return Step::Value {
                slot: s.slot,
                expr: wrap(s.pos, s.expr.expect("an entry of values has an expression"))
                    .level(level(s.level)),
            };
        }
        assert!(
            s.expr.is_none(),
            "a step of the kind {} has no expression",
            s.kind
        );
        let allowed = allowed(s.kind);
        assert!(!allowed.is_empty(), "a step of the kind {}", s.kind);
        let mut seen = Vec::new();
        for p in props {
            assert!(
                allowed.contains(&p.key),
                "a step of the kind {} has no property {}",
                s.kind,
                p.key
            );
            assert!(
                matches!(p.key, PROP_CASE | PROP_NOTIFY | PROP_USING) || !seen.contains(&p.key),
                "the property {} is given twice",
                p.key
            );
            seen.push(p.key);
            let session = matches!(p.key, PROP_ON | PROP_TARGET | PROP_USING);
            assert!(
                session || p.session.is_null(),
                "the property {} names no session",
                p.key
            );
            let sequence = matches!(
                p.key,
                PROP_STEPS | PROP_ON_FAILURE | PROP_ALWAYS | PROP_CASE | PROP_ELSE | PROP_NOTIFY
            );
            let function = !session
                && !matches!(
                    p.key,
                    PROP_STEPS
                        | PROP_ON_FAILURE
                        | PROP_ALWAYS
                        | PROP_ELSE
                        | PROP_NOTIFY
                        | PROP_DEFER_HANDLERS
                );
            assert_eq!(
                p.seq.is_null(),
                !sequence,
                "the property {} names a sequence or not",
                p.key
            );
            assert_eq!(
                p.thunk.is_some(),
                function,
                "the property {} has a function or not",
                p.key
            );
        }
        let slot = s.slot.checked_sub(1);
        let pos = pos_of(s.pos);
        if s.kind == KIND_MATCH {
            assert!(
                s.op.is_null() && s.module.is_null() && args.is_empty(),
                "a match step invokes nothing"
            );
            let mut subject = None;
            let mut cases = Vec::new();
            let mut otherwise = None;
            for p in props {
                if p.key == PROP_SUBJECT {
                    subject = p.thunk.map(|f| wrap(p.pos, f).level(level(p.level)));
                    continue;
                }
                // SAFETY: by the contract of the function.
                let seq = unsafe { self.seq(p.seq, Role::Case, around) };
                match p.thunk {
                    Some(pattern) => cases.push((wrap(p.pos, pattern), seq)),
                    None => otherwise = Some(seq),
                }
            }
            return Step::Match(Match {
                pos,
                subject: subject.expect("a match step has a subject"),
                cases,
                otherwise,
                slot,
            });
        }
        let mut inv = if s.kind == KIND_GROUP {
            assert!(
                s.op.is_null() && s.module.is_null() && args.is_empty(),
                "a group invokes nothing"
            );
            let steps = props
                .iter()
                .find(|p| p.key == PROP_STEPS)
                .expect("a group has steps");
            // SAFETY: by the contract of the function.
            let mut inv =
                Invocation::group(unsafe { self.seq(steps.seq, Role::Steps, around) }, pos);
            if let Some(on) = props.iter().find(|p| p.key == PROP_ON) {
                // SAFETY: by the contract of the function.
                let own = unsafe { items((*steps.seq).sessions, (*steps.seq).session_count) };
                let addr = match own.iter().position(|r| std::ptr::eq(r, on.session)) {
                    Some(index) => {
                        let Body::Group(seq) = &inv.body else {
                            unreachable!("a group")
                        };
                        assert_eq!(
                            seq.sessions[index].kind,
                            SessionKind::Managed,
                            "on names a managed row of its own group"
                        );
                        // An undeclared row works through the target of the
                        // steps, so it stands after the row of `on`.
                        assert!(
                            seq.sessions[..index]
                                .iter()
                                .all(|r| r.kind != SessionKind::Undeclared || r.via.is_some()),
                            "an undeclared row of a group stands after the row of its on"
                        );
                        SessionAddr::Own(index)
                    }
                    None => address(around, on.session),
                };
                inv = inv.on(addr);
            }
            inv
        } else {
            assert!(
                s.op.is_null() != s.module.is_null(),
                "an invocation names an operation or a module"
            );
            // Without `each`, only a group has steps that the limits are
            // about (execution.md, section 10).
            assert!(
                props.iter().any(|p| p.key == PROP_EACH)
                    || props
                        .iter()
                        .all(|p| !matches!(p.key, PROP_CONCURRENCY | PROP_MAX_FAILURES)),
                "an invocation without each has no concurrency and no maxFailures"
            );
            let inv = if s.module.is_null() {
                assert!(
                    props
                        .iter()
                        .all(|p| !matches!(p.key, PROP_USING | PROP_DEFER_HANDLERS)),
                    "an operation has no using and no handlers"
                );
                // SAFETY: by the contract of the function.
                let op = unsafe { *s.op };
                self.machine = self.machine.or(op.info().machine);
                Invocation::new(op, pos)
            } else {
                // SAFETY: by the contract of the function.
                let module = unsafe { self.module(s.module) };
                assert!(
                    !module.operation || props.iter().all(|p| p.key != PROP_DEFER_HANDLERS),
                    "an operation that is a module keeps its handlers"
                );
                if !module.operation {
                    assert!(
                        props
                            .iter()
                            .all(|p| !matches!(p.key, PROP_CHANGED_WHEN | PROP_FAILED_WHEN)),
                        "a module invocation has no policy that judges its result"
                    );
                }
                let required = module
                    .seq
                    .sessions
                    .iter()
                    .filter(|r| r.kind == SessionKind::Required)
                    .count();
                assert_eq!(
                    props.iter().filter(|p| p.key == PROP_USING).count(),
                    required,
                    "a module invocation binds each required session of the module once"
                );
                Invocation::module(module, pos)
            };
            let mut inv = inv;
            for a in args {
                // SAFETY: by the contract of the function.
                let (name, parts) = unsafe {
                    (
                        text(a.name, a.name_len).expect("an argument has a name"),
                        items(a.parts, a.part_count),
                    )
                };
                let parts = parts
                    .iter()
                    .map(|p| {
                        // SAFETY: by the contract of the function.
                        match unsafe { text(p.key, p.key_len) } {
                            Some(key) => Part::Key(key.to_owned()),
                            None => Part::Index(p.index),
                        }
                    })
                    .collect();
                inv = inv
                    .arg(name, wrap(a.pos, a.thunk).level(level(a.level)))
                    .unwrap_or_else(|e| panic!("{e}"))
                    .parts(parts);
            }
            inv
        };
        // SAFETY: by the contract of the function.
        let sensitive = unsafe { items(s.sensitive, s.sensitive_count) };
        if !sensitive.is_empty() {
            assert!(
                s.kind == KIND_INVOCATION,
                "only an invocation has sensitive fields"
            );
            inv = inv.sensitive(sensitive.iter().map(|f| f.as_str().to_owned()).collect());
        }
        if s.private != 0 {
            assert!(s.kind == KIND_INVOCATION, "only an invocation is private");
            inv = inv.private();
        }
        for p in props {
            let expr =
                || wrap(p.pos, p.thunk.expect("the property has a function")).level(level(p.level));
            inv = match p.key {
                PROP_WHEN => inv.guard(expr()),
                PROP_TITLE => inv.title(expr()),
                PROP_OUTPUT => inv.output(expr()),
                PROP_TIMEOUT => inv.policy(Policy::Timeout, expr()),
                PROP_ATTEMPTS => inv.policy(Policy::Attempts, expr()),
                PROP_DELAY => inv.policy(Policy::Delay, expr()),
                PROP_ALLOW_FAIL => inv.policy(Policy::AllowFail, expr()),
                PROP_CHANGED_WHEN => inv.policy(Policy::ChangedWhen, expr()),
                PROP_FAILED_WHEN => inv.policy(Policy::FailedWhen, expr()),
                PROP_EACH => inv.each(expr()),
                PROP_CONCURRENCY => inv.concurrency(expr()),
                PROP_MAX_FAILURES => inv.max_failures(expr()),
                PROP_SHARED_LIMIT => inv.shared_limit(expr()),
                // SAFETY: by the contract of the function.
                PROP_ON_FAILURE => inv.on_failure(unsafe { self.seq(p.seq, Role::Hook, around) }),
                // SAFETY: by the contract of the function.
                PROP_ALWAYS => inv.always(unsafe { self.seq(p.seq, Role::Hook, around) }),
                PROP_NOTIFY => {
                    let n = resolve(around, p.seq);
                    inv.notify(n.outward, n.index)
                }
                PROP_TARGET => inv.target(address(around, p.session)),
                PROP_USING => inv.using(address(around, p.session)),
                PROP_DEFER_HANDLERS => inv.defer_handlers(),
                _ => inv,
            };
        }
        if let Some(slot) = slot {
            inv = inv.slot(slot);
        }
        Step::Invoke(inv)
    }
}

/// The level of a value from its number in a table.
fn level(n: usize) -> Level {
    match n {
        0 => Level::Public,
        1 => Level::Marked,
        2 => Level::Sensitive,
        _ => panic!("a level is 0, 1 or 2, not {n}"),
    }
}

/// The handler whose table is `seq`, among the handlers of the sequences
/// around a step, from the innermost outward.
fn resolve(around: &Around, seq: *const RclSeq) -> Notify {
    for (outward, outer) in around.iter().rev().enumerate() {
        if let Some(index) = outer.handlers.iter().position(|h| h.seq == seq) {
            assert!(
                index >= outer.ran,
                "a handler notifies itself or one that runs before it"
            );
            return Notify { outward, index };
        }
    }
    panic!("a notify names no handler of a sequence around the step")
}

/// The row that a read names, among the steps of the sequences around the
/// place, from the innermost outward. In the innermost one the row is before
/// the row `before`.
fn read(around: &Around, r: &RclRead, before: usize) -> Read {
    for (outward, outer) in around.iter().rev().enumerate() {
        let Some(index) = outer.steps.iter().position(|s| std::ptr::eq(s, r.step)) else {
            continue;
        };
        let step = &outer.steps[index];
        assert!(
            step.kind == KIND_VALUE || (step.kind != KIND_SESSION && step.slot > 0),
            "a read names a row that binds no name"
        );
        assert!(
            outward > 0 || index < before,
            "a read names a row after its own"
        );
        return Read {
            outward,
            index,
            pos: pos_of(r.pos),
            output: r.output != 0,
        };
    }
    panic!("a read names no row of a sequence around it")
}

/// The address of the session row at `row`, among the tables of the
/// sequences around a step, from the innermost outward. A null row is the
/// target.
fn address(around: &Around, row: *const RclSession) -> SessionAddr {
    if row.is_null() {
        return SessionAddr::Target;
    }
    for (outward, outer) in around.iter().rev().enumerate() {
        if let Some(index) = outer.sessions.iter().position(|r| std::ptr::eq(r, row)) {
            return SessionAddr::Row { outward, index };
        }
    }
    panic!("an address names no session row of a sequence around the step")
}

/// The session rows of a sequence. `around` ends with the sequence itself.
///
/// # Safety
///
/// The rows are valid, as [`load`] requires.
unsafe fn sessions(rows: &'static [RclSession], role: Role, around: &Around) -> Vec<SessionRow> {
    let mut out = Vec::with_capacity(rows.len());
    for (index, r) in rows.iter().enumerate() {
        let kind = match r.kind {
            SESSION_MANAGED => SessionKind::Managed,
            SESSION_REQUIRED => SessionKind::Required,
            SESSION_UNDECLARED => SessionKind::Undeclared,
            other => panic!("a session row of the kind {other}"),
        };
        assert!(
            role.holds(kind),
            "a session row of the kind {kind:?} in the table of a sequence of the role {role:?}"
        );
        // SAFETY: by the contract of the function.
        let (name, ty, profile, kernel) = unsafe {
            (
                text(r.name, r.name_len).expect("a session row has a name"),
                (!r.r#type.is_null()).then(|| *r.r#type),
                text(r.profile, r.profile_len),
                text(r.kernel, r.kernel_len),
            )
        };
        assert_eq!(
            ty.is_none(),
            kind == SessionKind::Required,
            "a required row has no type, and every other row has one"
        );
        let mut row = SessionRow::new(kind, name, ty);
        if !r.via.is_null() {
            assert!(
                ty.is_some_and(|t| t.info().via.is_some()),
                "the session {name} has no setting that holds a session"
            );
            let addr = address(around, r.via);
            if let SessionAddr::Row {
                outward: 0,
                index: i,
            } = addr
            {
                assert!(i < index, "the via of {name} names an earlier row");
            }
            row = row.via(addr);
        }
        if let Some(profile) = profile {
            row = row.profile(profile, kernel);
        } else {
            assert!(
                kernel.is_none(),
                "the session {name} has a kernel without a profile"
            );
        }
        out.push(row);
    }
    out
}

/// A step of the kind `session` for the managed row `row`.
///
/// # Safety
///
/// The step is valid, as [`load`] requires.
unsafe fn binding(s: &RclStep, row: &SessionRow) -> Step {
    assert!(
        s.op.is_null() && s.module.is_null() && s.expr.is_none() && s.prop_count == 0,
        "a step of the kind session has only its row and its settings"
    );
    let info = row.ty.expect("a managed row has a type").info();
    // SAFETY: by the contract of the function.
    let args = unsafe { items(s.args, s.arg_count) };
    let mut settings = Vec::with_capacity(args.len());
    for a in args {
        // SAFETY: by the contract of the function.
        let name = unsafe { text(a.name, a.name_len) }.expect("a setting has a name");
        let index = info
            .setting_index(name)
            .unwrap_or_else(|| panic!("the session type {} has no setting {name}", info.name));
        assert!(
            info.settings[index].ty != SettingType::Session,
            "the setting {name} that holds a session is the via of the row"
        );
        assert!(a.part_count == 0, "a setting of a session has no path");
        assert!(
            settings.iter().all(|(i, _)| *i != index),
            "the setting {name} is given twice"
        );
        settings.push((index, wrap(a.pos, a.thunk).level(level(a.level))));
    }
    Step::Session(Binding {
        row: s.slot,
        pos: pos_of(s.pos),
        args: settings,
    })
}

/// The symbol `rcl_selection`: the code that a program needs only for its
/// tags. The loader and the command line reach it through the table of the
/// program.
pub struct Selection {
    /// Loads the tags of the program.
    program: unsafe fn(&Loader, &RclProgram) -> ProgramTags,
    /// Loads the tags and the reads of a sequence.
    sequence: unsafe fn(&Loader, &RclSel, Role, &Around) -> Sel,
}

/// The value of the symbol.
pub(super) const SELECTION: Selection = Selection {
    program: Loader::program_tags,
    sequence: Loader::sel,
};

/// The tables, in the order of docs/abi.md.
pub const TABLES: [Table; 25] = [
    RclPosition::TABLE,
    RclArg::TABLE,
    RclPart::TABLE,
    RclProp::TABLE,
    RclStep::TABLE,
    RclParam::TABLE,
    RclProgram::TABLE,
    RclSource::TABLE,
    RclSeq::TABLE,
    RclSession::TABLE,
    RclHandler::TABLE,
    RclModule::TABLE,
    RclManages::TABLE,
    RclTest::TABLE,
    RclTag::TABLE,
    RclSel::TABLE,
    RclSelStep::TABLE,
    RclRead::TABLE,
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
            RclPart::TABLE.name,
            RclPart::WORDS,
            RclPart::fields_not_words(),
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
            RclSource::TABLE.name,
            RclSource::WORDS,
            RclSource::fields_not_words(),
        ),
        (
            RclSeq::TABLE.name,
            RclSeq::WORDS,
            RclSeq::fields_not_words(),
        ),
        (
            RclSession::TABLE.name,
            RclSession::WORDS,
            RclSession::fields_not_words(),
        ),
        (
            RclHandler::TABLE.name,
            RclHandler::WORDS,
            RclHandler::fields_not_words(),
        ),
        (
            RclModule::TABLE.name,
            RclModule::WORDS,
            RclModule::fields_not_words(),
        ),
        (
            RclManages::TABLE.name,
            RclManages::WORDS,
            RclManages::fields_not_words(),
        ),
        (
            RclTest::TABLE.name,
            RclTest::WORDS,
            RclTest::fields_not_words(),
        ),
        (
            RclTag::TABLE.name,
            RclTag::WORDS,
            RclTag::fields_not_words(),
        ),
        (
            RclSel::TABLE.name,
            RclSel::WORDS,
            RclSel::fields_not_words(),
        ),
        (
            RclSelStep::TABLE.name,
            RclSelStep::WORDS,
            RclSelStep::fields_not_words(),
        ),
        (
            RclRead::TABLE.name,
            RclRead::WORDS,
            RclRead::fields_not_words(),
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

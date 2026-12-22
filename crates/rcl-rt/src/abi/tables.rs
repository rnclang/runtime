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

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cli::Parameter;
use crate::engine::{
    self, Cx, Expr, Frame, Invocation, Level, Match, Module, Notify, Part, Policy, Program,
    Scenario, Sequence, Step, Stop,
};
use crate::event::Position;
use crate::value::{RecordType, StrRef, Value};

use super::{OpRef, RclBinding, RclFragment, RclMember, RclTemplate, RclType, types};

/// The function of an expression: `i32 (ptr ctx, ptr frame, ptr out)`. It
/// returns 0 for a value, 1 for an error that it stored in the context, 2
/// for Unknown.
pub type Thunk =
    unsafe extern "C" fn(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32;

/// The step kinds of [`RclStep::kind`] by name.
pub const KINDS: [(&str, usize); 4] = [
    ("value", KIND_VALUE),
    ("invocation", KIND_INVOCATION),
    ("group", KIND_GROUP),
    ("match", KIND_MATCH),
];

/// The kind of a step that is an entry of `values`.
pub const KIND_VALUE: usize = 0;

/// The kind of a step that is an invocation of an operation or a module.
pub const KIND_INVOCATION: usize = 1;

/// The kind of a step that is a group.
pub const KIND_GROUP: usize = 2;

/// The kind of a step that is a `match` step.
pub const KIND_MATCH: usize = 3;

/// The keys of [`RclProp::key`] by name: the optional parts of a step, as
/// the source spells them, and the sequences that a step holds
/// (design/runtime.md, section 13.2).
pub const PROPERTIES: [(&str, usize); 19] = [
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
        ],
        KIND_GROUP => &[
            PROP_WHEN,
            PROP_TITLE,
            PROP_TIMEOUT,
            PROP_ALLOW_FAIL,
            PROP_STEPS,
            PROP_ON_FAILURE,
            PROP_ALWAYS,
            PROP_EACH,
            PROP_CONCURRENCY,
            PROP_MAX_FAILURES,
        ],
        KIND_MATCH => &[PROP_SUBJECT, PROP_CASE, PROP_ELSE],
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
/// `notify` that names no handler of a sequence around the step, or two
/// handlers with one table (design/runtime.md, section 13.2).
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
        let rows = items(table.params, table.param_count);
        let mut cli = Vec::new();
        for p in rows {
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
            cli.push(Parameter {
                name: name.to_owned(),
                option,
                ty: types::decode(p.type_ref),
                display_type: display_type.to_owned(),
                default: text(p.default_text, p.default_len).map(str::to_owned),
                doc: text(p.doc, p.doc_len).map(str::to_owned),
                primary: p.primary != 0,
                secret,
            });
        }
        let mut loader = Loader::default();
        let seq = loader.parts(
            table.slots,
            items(table.steps, table.step_count),
            items(table.handlers, table.handler_count),
            table.output,
            0,
            &mut Vec::new(),
        );
        let program = Program {
            positions,
            scenario: Scenario {
                params: params(rows),
                seq,
            },
        };
        (program, cli)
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
}

/// The handlers of the sequences around a step, from the outermost to the
/// innermost, up to the sequence of the module or the entry scenario.
type Around = Vec<&'static [RclHandler]>;

impl Loader {
    /// A sequence from its parts. Its handlers join `around` while its
    /// steps and handlers are loaded.
    ///
    /// # Safety
    ///
    /// The parts are valid, as [`load`] requires.
    unsafe fn parts(
        &mut self,
        slots: usize,
        steps: &'static [RclStep],
        handlers: &'static [RclHandler],
        output: Option<Thunk>,
        output_level: usize,
        around: &mut Around,
    ) -> Sequence {
        around.push(handlers);
        let mut seq = Sequence::new(slots, Vec::new());
        for h in handlers {
            assert!(
                self.handlers.insert(h.seq as usize),
                "two handlers have one table"
            );
            // SAFETY: by the contract of the function.
            let (name, inner) = unsafe {
                (
                    text(h.name, h.name_len).expect("a handler has a name"),
                    self.seq(h.seq, around),
                )
            };
            seq = seq.handler(name, pos_of(h.pos), inner);
        }
        for s in steps {
            // SAFETY: by the contract of the function.
            let step = unsafe { self.step(s, around) };
            seq.steps.push(step);
        }
        seq.output = output.map(|f| wrap(0, f).level(level(output_level)));
        around.pop();
        seq
    }

    /// The sequence at `ptr`, loaded once.
    ///
    /// # Safety
    ///
    /// `ptr` points to a valid table, as [`load`] requires.
    unsafe fn seq(&mut self, ptr: *const RclSeq, around: &mut Around) -> Arc<Sequence> {
        assert!(!ptr.is_null(), "a sequence has a table");
        if let Some(seq) = self.seqs.get(&(ptr as usize)) {
            return Arc::clone(seq);
        }
        // SAFETY: by the contract of the function.
        let seq = unsafe {
            let t = &*ptr;
            Arc::new(self.parts(
                t.slots,
                items(t.steps, t.step_count),
                items(t.handlers, t.handler_count),
                t.output,
                t.output_level,
                around,
            ))
        };
        self.seqs.insert(ptr as usize, Arc::clone(&seq));
        seq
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
            Arc::new(Module {
                name: text(m.name, m.name_len)
                    .expect("a module has a name")
                    .to_owned(),
                file: text(m.file, m.file_len)
                    .expect("a module has a file")
                    .to_owned(),
                params: params(items(m.params, m.param_count)),
                seq: self.seq(m.seq, &mut Vec::new()),
                operation: m.operation != 0,
                timeout: m.timeout.map(|f| wrap(0, f)),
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
                matches!(p.key, PROP_CASE | PROP_NOTIFY) || !seen.contains(&p.key),
                "the property {} is given twice",
                p.key
            );
            seen.push(p.key);
            let sequence = matches!(
                p.key,
                PROP_STEPS | PROP_ON_FAILURE | PROP_ALWAYS | PROP_CASE | PROP_ELSE | PROP_NOTIFY
            );
            let function = !matches!(
                p.key,
                PROP_STEPS | PROP_ON_FAILURE | PROP_ALWAYS | PROP_ELSE | PROP_NOTIFY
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
                let seq = unsafe { self.seq(p.seq, around) };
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
            Invocation::group(unsafe { self.seq(steps.seq, around) }, pos)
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
                // SAFETY: by the contract of the function.
                Invocation::new(unsafe { *s.op }, pos)
            } else {
                // SAFETY: by the contract of the function.
                let module = unsafe { self.module(s.module) };
                if !module.operation {
                    assert!(
                        props.iter().all(|p| !matches!(
                            p.key,
                            PROP_ATTEMPTS | PROP_DELAY | PROP_CHANGED_WHEN | PROP_FAILED_WHEN
                        )),
                        "a module invocation has only the policies timeout and allowFail"
                    );
                }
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
                // SAFETY: by the contract of the function.
                PROP_ON_FAILURE => inv.on_failure(unsafe { self.seq(p.seq, around) }),
                // SAFETY: by the contract of the function.
                PROP_ALWAYS => inv.always(unsafe { self.seq(p.seq, around) }),
                PROP_NOTIFY => {
                    let n = resolve(around, p.seq);
                    inv.notify(n.outward, n.index)
                }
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
    for (outward, handlers) in around.iter().rev().enumerate() {
        if let Some(index) = handlers.iter().position(|h| h.seq == seq) {
            return Notify { outward, index };
        }
    }
    panic!("a notify names no handler of a sequence around the step")
}

/// The tables, in the order of docs/abi.md.
pub const TABLES: [Table; 18] = [
    RclPosition::TABLE,
    RclArg::TABLE,
    RclPart::TABLE,
    RclProp::TABLE,
    RclStep::TABLE,
    RclParam::TABLE,
    RclProgram::TABLE,
    RclSeq::TABLE,
    RclHandler::TABLE,
    RclModule::TABLE,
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
            RclSeq::TABLE.name,
            RclSeq::WORDS,
            RclSeq::fields_not_words(),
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

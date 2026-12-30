//! The C interface from Rust: the layouts of the tables, and a program
//! table with functions of C linkage that drive the engine through `load`.
//! `cargo xtask abi-test` does the same from LLVM IR.

use std::mem::size_of;
use std::ptr::null;

use rcl_rt::Code;
use rcl_rt::abi::tables::{self, RclArg, RclParam, RclPosition, RclProgram, RclStep, Thunk};
use rcl_rt::abi::*;
use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{Cx, Env, Frame, Settings, run};
use rcl_rt::event::{Discard, Position, RunStatus};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::value::{RecordType, StrRef, Type, Value, notation};

#[test]
fn every_field_of_a_table_is_a_word() {
    let want = [
        ("rcl_position", 4),
        ("rcl_arg", 7),
        ("rcl_part", 3),
        ("rcl_prop", 6),
        ("rcl_step", 14),
        ("rcl_param", 20),
        ("rcl_program", 24),
        ("rcl_source", 3),
        ("rcl_seq", 10),
        ("rcl_session", 9),
        ("rcl_handler", 4),
        ("rcl_module", 11),
        ("rcl_manages", 5),
        ("rcl_test", 4),
        ("rcl_tag", 2),
        ("rcl_sel", 5),
        ("rcl_sel_step", 5),
        ("rcl_read", 3),
        ("rcl_field", 2),
        ("rcl_record", 4),
        ("rcl_type", 4),
        ("rcl_member", 6),
        ("rcl_binding", 4),
        ("rcl_template", 5),
        ("rcl_fragment", 5),
    ];
    let layouts = tables::layouts();
    assert_eq!(layouts.len(), want.len());
    for ((name, words, bad), (want_name, want_words)) in layouts.into_iter().zip(want) {
        assert_eq!(name, want_name);
        assert!(bad.is_empty(), "{name}: {bad:?} are not of pointer size");
        assert_eq!(words, want_words, "{name}");
    }
    assert_eq!(size_of::<RclStep>(), 14 * size_of::<usize>());
    assert_eq!(size_of::<RclParam>(), 20 * size_of::<usize>());
    assert_eq!(size_of::<Value>(), 16);
}

/// The modules of `cargo xtask abi-test` write the layouts by hand. A field
/// that one of them lacks shows there only after a pack is built.
#[test]
fn the_modules_of_the_abi_test_have_the_layouts() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../rcl-rt-pack/tests");
    let layouts = tables::layouts();
    let mut programs = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "ll") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            let Some((name, fields)) = line
                .strip_prefix('%')
                .and_then(|l| l.split_once(" = type {"))
            else {
                continue;
            };
            let table = match name {
                "pos" => "rcl_position".to_owned(),
                name => format!("rcl_{}", name.replace('.', "_")),
            };
            if let Some((_, words, _)) = layouts.iter().find(|(n, ..)| *n == table) {
                let count = fields.split(',').count();
                assert_eq!(count, *words, "%{name} in {}", path.display());
                programs += usize::from(table == "rcl_program");
            }
        }
    }
    assert!(programs > 0, "no module has a program");
}

const FILE: &str = "main.rcl";
const N: &str = "n";
const INT: &str = "int";
const TEXT: &str = "text";
const CMD: &str = "cmd";
const ECHO: &str = "echo";

// default of n: 41
unsafe extern "C" fn default_n(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid value.
    unsafe { rcl_v_int(41, out) };
    0
}

// values: m = n + 1
unsafe extern "C" fn value_m(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    let mut one = Value::MISSING;
    // SAFETY: the engine passes a valid context, frame and value.
    unsafe {
        rcl_v_int(1, &mut one);
        let n = rcl_frame_get(frame, 0, 0);
        rcl_int_add(ctx, 1, n, &one, out)
    }
}

// exec ["echo", "$(m)"]
unsafe extern "C" fn arg_cmd(ctx: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    let mut items = [Value::MISSING, Value::MISSING];
    // SAFETY: the engine passes a valid context, frame and value; the
    // string is a constant.
    unsafe {
        rcl_v_str(ECHO.as_ptr(), ECHO.len() as i64, &mut items[0]);
        // An argument receives the frame of the step: `m` is a slot of
        // the frame of the scenario, one frame outward.
        let m = rcl_frame_get(frame, 1, 1);
        let status = rcl_str_build(ctx, 2, m, 1, &mut items[1]);
        if status != 0 {
            return status;
        }
        rcl_list_new(items.as_ptr(), 2, out);
    }
    0
}

// output: r.text, the field after the common fields, `output`, `stdout`,
// `stderr` and `exitCode`.
unsafe extern "C" fn output(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and value; slot 2 holds the
    // result of exec.
    unsafe {
        let r = rcl_frame_get(frame, 0, 2);
        rcl_rec_get(r, 13, out);
    }
    0
}

/// A table for the scenario `param n: int = 41`, `values: m = n + 1`,
/// `exec ["echo", "$(m)"] as r`, `output r.text`. It is leaked: a table of
/// a module lives for the whole program.
fn table() -> &'static RclProgram {
    table_for_n(INT)
}

fn table_for_n(ty: &'static str) -> &'static RclProgram {
    let positions: &'static [RclPosition] = Box::leak(Box::new([
        RclPosition {
            file: FILE.as_ptr(),
            file_len: FILE.len(),
            line: 1,
            column: 1,
        },
        RclPosition {
            file: FILE.as_ptr(),
            file_len: FILE.len(),
            line: 3,
            column: 9,
        },
        RclPosition {
            file: FILE.as_ptr(),
            file_len: FILE.len(),
            line: 5,
            column: 1,
        },
    ]));
    let int = Box::leak(Box::new(RclType {
        kind: 3,
        inner: null(),
        record: null(),
        members: null(),
    }));
    let type_ref = if ty == "int?" {
        Box::leak(Box::new(RclType {
            kind: 1,
            inner: int,
            record: null(),
            members: null(),
        }))
    } else {
        int
    };
    let params: &'static [RclParam] = Box::leak(Box::new([RclParam {
        name: N.as_ptr(),
        name_len: 1,
        option: N.as_ptr(),
        option_len: 1,
        type_ref,
        ty: ty.as_ptr(),
        ty_len: ty.len(),
        default_text: "41".as_ptr(),
        default_len: 2,
        doc: null(),
        doc_len: 0,
        primary: 0,
        slot: 0,
        default: Some(default_n),
        reads: null(),
        read_count: 0,
        secret: 0,
        origin: 0,
        given: null(),
        given_count: 0,
    }]));
    let args: &'static [RclArg] = Box::leak(Box::new([RclArg {
        name: CMD.as_ptr(),
        name_len: 3,
        pos: 2,
        thunk: arg_cmd,
        level: 0,
        parts: null(),
        part_count: 0,
    }]));
    let steps: &'static [RclStep] = Box::leak(Box::new([
        RclStep {
            kind: tables::KIND_VALUE,
            op: null(),
            pos: 1,
            slot: 1,
            args: null(),
            arg_count: 0,
            props: null(),
            prop_count: 0,
            expr: Some(value_m),
            module: null(),
            level: 0,
            sensitive: null(),
            sensitive_count: 0,
            private: 0,
        },
        RclStep {
            kind: tables::KIND_INVOCATION,
            op: &raw const rcl_op_exec,
            pos: 2,
            slot: 3,
            args: args.as_ptr(),
            arg_count: 1,
            props: null(),
            prop_count: 0,
            expr: None,
            module: null(),
            level: 0,
            sensitive: null(),
            sensitive_count: 0,
            private: 0,
        },
    ]));
    Box::leak(Box::new(RclProgram {
        positions: positions.as_ptr(),
        position_count: positions.len(),
        params: params.as_ptr(),
        param_count: 1,
        slots: 3,
        steps: steps.as_ptr(),
        step_count: 2,
        output: Some(output),
        handlers: null(),
        handler_count: 0,
        sessions: null(),
        session_count: 0,
        entry: null(),
        entry_len: 0,
        sources: null(),
        source_count: 0,
        sel: null(),
        tags: null(),
        tag_count: 0,
        select: null(),
        select_count: 0,
        selection: null(),
        tool: null(),
        tool_len: 0,
    }))
}

fn execute(n: Option<i64>) -> rcl_rt::engine::RunResult {
    // SAFETY: the table is built above and lives for the whole program.
    let (program, params) = unsafe { tables::load(table()) };
    assert_eq!(params[0].option, "n");
    assert_eq!(params[0].default.as_deref(), Some("41"));
    let machine = Scripted::new(
        "local",
        vec![ExecEntry::exit(&["echo", "42"], 0, "42\n", "")],
    );
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Discard;
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &machine,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    run(&program, &mut env, vec![n.map(Value::int)])
}

#[test]
fn the_display_name_does_not_determine_how_a_parameter_binds() {
    // SAFETY: the table uses the same int description as above.
    let (_, params) = unsafe { tables::load(table_for_n("Port")) };
    assert_eq!(params[0].display_type, "Port");
    assert_eq!(params[0].ty, Type::Int);
}

#[test]
fn a_program_table_drives_the_engine() {
    let result = execute(None);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(result.output, Some(Value::str("42")));
}

#[test]
fn an_error_of_a_generated_function_has_its_position() {
    let result = execute(Some(i64::MAX));
    assert_eq!(result.status, RunStatus::Failed);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::INTEGER_OVERFLOW);
    assert_eq!(error.at, Some(Position::new("main.rcl", 3, 9)));
}

#[test]
fn the_value_functions() {
    let mut a = Value::MISSING;
    let mut b = Value::MISSING;
    let mut out = Value::MISSING;
    // SAFETY: every pointer points to a valid value on this stack.
    unsafe {
        rcl_v_null(&mut a);
        assert!(a.is_null());
        rcl_v_bool(7, &mut a);
        assert_eq!(rcl_v_truth(&a), 1);
        rcl_not(&a, &mut out);
        assert_eq!(rcl_v_truth(&out), 0);
        rcl_v_str(TEXT.as_ptr(), 4, &mut a);
        rcl_v_copy(&a, &mut b);
        rcl_eq(&a, &b, &mut out);
        assert_eq!(out, Value::TRUE);
        rcl_ne(&a, &b, &mut out);
        assert_eq!(out, Value::FALSE);
        rcl_str_concat(&a, &b, &mut out);
        assert_eq!(out, Value::str("texttext"));
        let items = [Value::int(1), Value::int(2)];
        rcl_list_new(items.as_ptr(), 2, &mut out);
        assert_eq!(notation::write(&out), "[1,2]");
        rcl_list_new(null(), 0, &mut out);
        assert_eq!(notation::write(&out), "[]");
        rcl_v_drop(&mut out);
        assert!(out.is_missing());
        rcl_abi_1();
    }
}

/// `rcl_list_concat` joins lists in their order.
#[test]
fn joined_lists() {
    let list = |items: &[&str]| Value::list(items.iter().map(|s| Value::str(s)).collect());
    let rows: [(&[Value], &str); 4] = [
        (&[], "[]"),
        (&[list(&["a"])], r#"["a"]"#),
        (
            &[
                list(&["sh", "-c"]),
                list(&[]),
                list(&["x", "y"]),
                list(&["z"]),
            ],
            r#"["sh","-c","x","y","z"]"#,
        ),
        (&[list(&[]), list(&[])], "[]"),
    ];
    for (lists, want) in rows {
        let mut out = Value::MISSING;
        // SAFETY: `lists` holds `len` valid values, and `out` is valid.
        unsafe { rcl_list_concat(lists.as_ptr(), lists.len() as i64, &mut out) };
        assert_eq!(notation::write(&out), want);
    }
}

const KEY_A: &str = "A";
const KEY_B: &str = "B";

// values: m = {B: 2, A: 1}, with the keys at the positions 1 and 2
unsafe extern "C" fn map_distinct(ctx: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    let mut entries = [
        Value::MISSING,
        Value::MISSING,
        Value::MISSING,
        Value::MISSING,
    ];
    let positions = [1, 2];
    // SAFETY: the engine passes a valid context and value; the strings are
    // constants, and the arrays hold two entries.
    unsafe {
        rcl_v_str(KEY_B.as_ptr(), 1, &mut entries[0]);
        rcl_v_int(2, &mut entries[1]);
        rcl_v_str(KEY_A.as_ptr(), 1, &mut entries[2]);
        rcl_v_int(1, &mut entries[3]);
        rcl_map_new(ctx, positions.as_ptr(), entries.as_ptr(), 2, out)
    }
}

// values: m = {A: 1, B: 2, A: 3}, with the keys at the positions 0, 1 and 2
unsafe extern "C" fn map_twice(ctx: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    let mut entries: [Value; 6] = Default::default();
    let positions = [0, 1, 2];
    // SAFETY: the engine passes a valid context and value; the strings are
    // constants, and the arrays hold three entries.
    unsafe {
        rcl_v_str(KEY_A.as_ptr(), 1, &mut entries[0]);
        rcl_v_int(1, &mut entries[1]);
        rcl_v_str(KEY_B.as_ptr(), 1, &mut entries[2]);
        rcl_v_int(2, &mut entries[3]);
        rcl_v_str(KEY_A.as_ptr(), 1, &mut entries[4]);
        rcl_v_int(3, &mut entries[5]);
        rcl_map_new(ctx, positions.as_ptr(), entries.as_ptr(), 3, out)
    }
}

// output: m
unsafe extern "C" fn slot_0(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and value.
    unsafe { rcl_v_copy(rcl_frame_get(frame, 0, 0), out) };
    0
}

/// Runs a program with one entry of `values`, `thunk`, in slot 0, and the
/// entry as its output.
fn run_value(thunk: Thunk) -> rcl_rt::engine::RunResult {
    let position = |line, column| RclPosition {
        file: FILE.as_ptr(),
        file_len: FILE.len(),
        line,
        column,
    };
    let positions: &'static [RclPosition] =
        Box::leak(Box::new([position(2, 5), position(3, 5), position(4, 5)]));
    let steps: &'static [RclStep] = Box::leak(Box::new([RclStep {
        kind: tables::KIND_VALUE,
        op: null(),
        pos: 0,
        slot: 0,
        args: null(),
        arg_count: 0,
        props: null(),
        prop_count: 0,
        expr: Some(thunk),
        module: null(),
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
        private: 0,
    }]));
    let table: &'static RclProgram = Box::leak(Box::new(RclProgram {
        positions: positions.as_ptr(),
        position_count: positions.len(),
        params: null(),
        param_count: 0,
        slots: 1,
        steps: steps.as_ptr(),
        step_count: 1,
        output: Some(slot_0),
        handlers: null(),
        handler_count: 0,
        sessions: null(),
        session_count: 0,
        entry: null(),
        entry_len: 0,
        sources: null(),
        source_count: 0,
        sel: null(),
        tags: null(),
        tag_count: 0,
        select: null(),
        select_count: 0,
        selection: null(),
        tool: null(),
        tool_len: 0,
    }));
    // SAFETY: the table is built above and lives for the whole program.
    let (program, _) = unsafe { tables::load(table) };
    let machine = Scripted::new("local", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Discard;
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &machine,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    run(&program, &mut env, vec![])
}

/// `rcl_map_new` sorts the entries by key. Two equal keys are RCL4007 at
/// the position of the later one, and the run fails there.
#[test]
fn maps_of_a_module() {
    let result = run_value(map_distinct);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        notation::write(&result.output.unwrap()),
        r#"{"$map":{"A":1,"B":2}}"#
    );

    let result = run_value(map_twice);
    assert_eq!(result.status, RunStatus::Failed);
    let error = result.error.unwrap();
    assert_eq!(error.code, Code::DUPLICATE_KEY);
    assert_eq!(error.at, Some(Position::new("main.rcl", 4, 5)));
}

/// `rcl_map_new` returns 1 for two equal keys and leaves `out` as it was.
#[test]
fn a_map_with_a_key_twice_returns_1() {
    unsafe extern "C" fn status(ctx: *mut Cx, f: *const Frame<'_>, out: *mut Value) -> i32 {
        let mut map = Value::MISSING;
        // SAFETY: the engine passes a valid context, frame and value.
        unsafe {
            let status = map_twice(ctx, f, &mut map);
            rcl_v_int(i64::from(status) * 10 + i64::from(map.is_missing()), out);
        }
        0
    }
    let result = run_value(status);
    assert_eq!(result.output, Some(Value::int(11)));
}

#[test]
fn the_supplied_argument_stays_distinct_from_the_bound_parameter() {
    unsafe extern "C" fn read(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
        static FIELDS: [StrRef; 2] = [StrRef::new("supplied"), StrRef::new("bound")];
        static PAIR: RecordType = RecordType::new("Pair", &FIELDS);
        // SAFETY: the engine owns the parent frame. The child outlives
        // both reads. PAIR lives for the program and describes two values.
        unsafe {
            let child = Frame::child(&*frame, 0);
            let mut fields: [Value; 2] = Default::default();
            rcl_frame_arg(&child, 1, 0, &mut fields[0]);
            rcl_v_copy(rcl_frame_get(&child, 1, 0), &mut fields[1]);
            rcl_rec_new(&PAIR, fields.as_ptr(), out);
        }
        0
    }

    let program = Box::leak(Box::new(RclProgram {
        steps: null(),
        step_count: 0,
        output: Some(read),
        ..*table_for_n("int?")
    }));
    // SAFETY: the program and its tables live for the whole test process.
    let (program, _) = unsafe { tables::load(program) };
    let machine = Scripted::new("local", vec![]);
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Discard;
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &machine,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    for (arg, supplied, bound) in [
        (None, Value::MISSING, Value::int(41)),
        (Some(Value::int(41)), Value::int(41), Value::int(41)),
        (Some(Value::NULL), Value::NULL, Value::NULL),
    ] {
        let result = run(&program, &mut env, vec![arg]);
        let output = result.output.unwrap();
        let pair = output.as_record().unwrap();
        assert_eq!(pair.ty().name(), "Pair");
        assert_eq!(pair.fields(), [supplied, bound]);
    }
}

#[test]
fn a_record_without_fields_needs_no_array() {
    static EMPTY: RecordType = RecordType::new("Empty", &[]);
    let mut output = Value::int(1);
    // SAFETY: EMPTY has no fields and output is initialized.
    unsafe { rcl_rec_new(&EMPTY, null(), &mut output) };
    assert!(output.as_record().unwrap().fields().is_empty());
}

/// `rcl_frame_get` counts the depth outward from the frame that it
/// receives: 0 is that frame, 1 the frame around it.
#[test]
fn the_depth_of_a_variable_counts_outward() {
    let mut root = Frame::root(2);
    root.set(1, Value::int(10));
    let mut middle = Frame::child(&root, 1);
    middle.set(0, Value::int(20));
    let mut inner = Frame::child(&middle, 1);
    inner.set(0, Value::int(30));
    // The frame, the depth, the slot, the value.
    let rows: [(&Frame<'_>, i64, i64, i64); 5] = [
        (&inner, 0, 0, 30),
        (&inner, 1, 0, 20),
        (&inner, 2, 1, 10),
        (&middle, 0, 0, 20),
        (&middle, 1, 1, 10),
    ];
    for (frame, depth, slot, want) in rows {
        // SAFETY: the frames live on this stack, and every place exists.
        let got = unsafe { &*rcl_frame_get(frame, depth, slot) };
        assert_eq!(got.as_int(), Some(want), "depth {depth}, slot {slot}");
    }
}

/// The description of the tables for `abi.json`: the names of the fields in
/// their order, and which are optional.
#[test]
fn the_tables_name_their_fields() {
    let want: [(&str, &[&str], &[&str]); tables::TABLES.len()] = [
        ("rcl_position", &["file", "file_len", "line", "column"], &[]),
        (
            "rcl_arg",
            &[
                "name",
                "name_len",
                "pos",
                "thunk",
                "level",
                "parts",
                "part_count",
            ],
            &["level", "parts", "part_count"],
        ),
        (
            "rcl_part",
            &["index", "key", "key_len"],
            &["key", "key_len"],
        ),
        (
            "rcl_prop",
            &["key", "pos", "thunk", "seq", "level", "session"],
            &["thunk", "seq", "level", "session"],
        ),
        (
            "rcl_step",
            &[
                "kind",
                "op",
                "pos",
                "slot",
                "args",
                "arg_count",
                "props",
                "prop_count",
                "expr",
                "module",
                "level",
                "sensitive",
                "sensitive_count",
                "private",
            ],
            &[
                "op",
                "args",
                "arg_count",
                "props",
                "prop_count",
                "expr",
                "module",
                "level",
                "sensitive",
                "sensitive_count",
                "private",
            ],
        ),
        (
            "rcl_param",
            &[
                "name",
                "name_len",
                "option",
                "option_len",
                "type_ref",
                "ty",
                "ty_len",
                "default_text",
                "default_len",
                "doc",
                "doc_len",
                "primary",
                "slot",
                "default",
                "reads",
                "read_count",
                "secret",
                "origin",
                "given",
                "given_count",
            ],
            &[
                "option",
                "option_len",
                "type_ref",
                "ty",
                "ty_len",
                "default_text",
                "default_len",
                "doc",
                "doc_len",
                "default",
                "reads",
                "read_count",
                "secret",
                "origin",
                "given",
                "given_count",
            ],
        ),
        (
            "rcl_program",
            &[
                "positions",
                "position_count",
                "params",
                "param_count",
                "slots",
                "steps",
                "step_count",
                "output",
                "handlers",
                "handler_count",
                "sessions",
                "session_count",
                "entry",
                "entry_len",
                "sources",
                "source_count",
                "sel",
                "tags",
                "tag_count",
                "select",
                "select_count",
                "selection",
                "tool",
                "tool_len",
            ],
            &[
                "params",
                "param_count",
                "steps",
                "step_count",
                "output",
                "handlers",
                "handler_count",
                "sessions",
                "session_count",
                "entry",
                "entry_len",
                "sources",
                "source_count",
                "sel",
                "tags",
                "tag_count",
                "select",
                "select_count",
                "selection",
                "tool",
                "tool_len",
            ],
        ),
        ("rcl_source", &["file", "file_len", "sha256"], &[]),
        (
            "rcl_seq",
            &[
                "slots",
                "steps",
                "step_count",
                "handlers",
                "handler_count",
                "output",
                "output_level",
                "sessions",
                "session_count",
                "sel",
            ],
            &[
                "steps",
                "step_count",
                "handlers",
                "handler_count",
                "output",
                "output_level",
                "sessions",
                "session_count",
                "sel",
            ],
        ),
        (
            "rcl_session",
            &[
                "kind",
                "name",
                "name_len",
                "type",
                "via",
                "profile",
                "profile_len",
                "kernel",
                "kernel_len",
            ],
            &[
                "type",
                "via",
                "profile",
                "profile_len",
                "kernel",
                "kernel_len",
            ],
        ),
        ("rcl_handler", &["name", "name_len", "pos", "seq"], &[]),
        (
            "rcl_module",
            &[
                "name",
                "name_len",
                "file",
                "file_len",
                "params",
                "param_count",
                "seq",
                "operation",
                "timeout",
                "once",
                "manages",
            ],
            &[
                "params",
                "param_count",
                "operation",
                "timeout",
                "once",
                "manages",
            ],
        ),
        (
            "rcl_manages",
            &["kind", "kind_len", "key", "key_count", "part"],
            &["key", "key_count", "part"],
        ),
        ("rcl_test", &["pos", "name", "name_len", "check"], &[]),
        ("rcl_tag", &["name", "name_len"], &[]),
        (
            "rcl_sel",
            &[
                "steps",
                "unit_tags",
                "unit_tag_count",
                "output_reads",
                "output_read_count",
            ],
            &[
                "steps",
                "unit_tags",
                "unit_tag_count",
                "output_reads",
                "output_read_count",
            ],
        ),
        (
            "rcl_sel_step",
            &["tags", "tag_count", "reads", "read_count", "read_only"],
            &["tags", "tag_count", "reads", "read_count", "read_only"],
        ),
        ("rcl_read", &["step", "pos", "output"], &["output"]),
        ("rcl_field", &["ptr", "len"], &[]),
        ("rcl_record", &["name", "name_len", "fields", "count"], &[]),
        (
            "rcl_type",
            &["kind", "inner", "record", "members"],
            &["inner", "record", "members"],
        ),
        (
            "rcl_member",
            &[
                "ty",
                "optional",
                "default_value",
                "default_len",
                "minimum",
                "maximum",
            ],
            &["default_value", "default_len", "minimum", "maximum"],
        ),
        (
            "rcl_binding",
            &["slot", "init", "reads", "read_count"],
            &["reads", "read_count"],
        ),
        (
            "rcl_template",
            &["param_count", "slots", "bindings", "binding_count", "body"],
            &["bindings", "binding_count"],
        ),
        (
            "rcl_fragment",
            &["index", "indent", "indent_len", "line_feed", "separator"],
            &[],
        ),
    ];
    assert_eq!(tables::TABLES.len(), want.len());
    for (table, (name, fields, optional)) in tables::TABLES.iter().zip(want) {
        assert_eq!(table.name, name);
        let got: Vec<&str> = table.fields.iter().map(|f| f.name).collect();
        assert_eq!(got, fields, "{name}");
        let got: Vec<&str> = table
            .fields
            .iter()
            .filter(|f| f.optional)
            .map(|f| f.name)
            .collect();
        assert_eq!(got, optional, "{name}");
    }
    assert_eq!(
        tables::KINDS,
        [
            ("value", 0),
            ("invocation", 1),
            ("group", 2),
            ("match", 3),
            ("session", 4)
        ]
    );
    assert_eq!(
        tables::SESSION_KINDS,
        [("managed", 0), ("required", 1), ("undeclared", 2)]
    );
}

/// The operations of `abi.json`: the symbol, the name as a plan has it,
/// the arguments, and the result fields after the common ones and
/// `output`.
#[test]
fn the_operations_name_their_arguments_and_results() {
    let want: [(&str, &str, &[&str], &[&str]); 26] = [
        ("rcl_op_message", "core/message", &["text"], &[]),
        (
            "rcl_op_exec",
            "core/exec",
            &[
                "cmd", "env", "stdin", "workdir", "okCodes", "readOnly", "creates", "removes",
            ],
            &["stdout", "stderr", "exitCode", "text"],
        ),
        (
            "rcl_op_probe",
            "core/probe",
            &["cmd", "env", "stdin", "workdir", "creates", "removes"],
            &["stdout", "stderr", "exitCode", "text", "ok"],
        ),
        ("rcl_op_sleep", "core/sleep", &["duration"], &[]),
        ("rcl_op_fail", "core/fail", &["text", "code"], &[]),
        ("rcl_op_fs_read", "core/fs.read", &["path"], &[]),
        ("rcl_op_fs_bytes", "core/fs.bytes", &["path", "limit"], &[]),
        ("rcl_op_fs_stream", "core/fs.stream", &["path"], &[]),
        ("rcl_op_fs_stat", "core/fs.stat", &["path"], &[]),
        ("rcl_op_fs_list", "core/fs.list", &["path", "kind"], &[]),
        (
            "rcl_op_file",
            "core/file",
            &[
                "path", "content", "owner", "group", "mode", "state", "validate", "backup",
            ],
            &[],
        ),
        (
            "rcl_op_directory",
            "core/directory",
            &["path", "owner", "group", "mode", "state", "fullMode"],
            &[],
        ),
        ("rcl_op_link", "core/link", &["path", "to"], &[]),
        (
            "rcl_op_prompt",
            "core/prompt",
            &["text", "default", "allowEmpty"],
            &[],
        ),
        (
            "rcl_op_prompt_secret",
            "core/prompt.secret",
            &["text", "default", "confirm"],
            &[],
        ),
        (
            "rcl_op_random_string",
            "core/random.string",
            &["length", "alphabet", "path", "owner", "group", "mode"],
            &[],
        ),
        ("rcl_op_reboot", "core/reboot", &[], &[]),
        (
            "rcl_op_http_get",
            "net/http.get",
            &[
                "url",
                "headers",
                "expect",
                "maxBody",
                "redirects",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode", "headers", "body"],
        ),
        (
            "rcl_op_http_post",
            "net/http.post",
            &[
                "url",
                "headers",
                "body",
                "expect",
                "maxBody",
                "readOnly",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode", "headers", "body"],
        ),
        (
            "rcl_op_http_put",
            "net/http.put",
            &[
                "url",
                "headers",
                "body",
                "expect",
                "maxBody",
                "readOnly",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode", "headers", "body"],
        ),
        (
            "rcl_op_http_patch",
            "net/http.patch",
            &[
                "url",
                "headers",
                "body",
                "expect",
                "maxBody",
                "readOnly",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode", "headers", "body"],
        ),
        (
            "rcl_op_http_delete",
            "net/http.delete",
            &[
                "url",
                "headers",
                "expect",
                "maxBody",
                "readOnly",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode", "headers", "body"],
        ),
        (
            "rcl_op_http_check",
            "net/http.check",
            &[
                "url",
                "headers",
                "expect",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode"],
        ),
        (
            "rcl_op_net_check",
            "net/net.check",
            &["host", "port", "connectTimeout"],
            &[],
        ),
        (
            "rcl_op_net_download",
            "net/net.download",
            &[
                "url",
                "to",
                "sha256",
                "mode",
                "headers",
                "redirects",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &[],
        ),
        (
            "rcl_op_net_upload",
            "net/net.upload",
            &[
                "path",
                "to",
                "method",
                "headers",
                "expect",
                "user",
                "password",
                "ca",
                "connectTimeout",
            ],
            &["statusCode"],
        ),
    ];
    let ops = operations();
    assert_eq!(ops.len(), want.len());
    for ((symbol, info), (want_symbol, name, args, fields)) in ops.into_iter().zip(want) {
        assert_eq!(symbol, want_symbol);
        assert_eq!(info.plan_name(), name);
        assert_eq!(info.args, args);
        let result: Vec<&str> = info.result.fields().iter().map(|f| f.as_str()).collect();
        assert_eq!(&result[..LEADING.len()], LEADING, "{symbol}");
        assert_eq!(&result[LEADING.len()..], fields, "{symbol}");
    }
}

/// The fields with which every result starts: the common fields, from
/// `status` to `error`, then `output`.
const LEADING: [&str; 10] = [
    "status",
    "outcome",
    "succeeded",
    "failed",
    "skipped",
    "changed",
    "attempts",
    "duration",
    "error",
    "output",
];

#[test]
fn binary_constants_are_borrowed_and_len_obeys_the_value_type() {
    static DATA: &[u8] = b"\0\xff\x80";
    let mut raw = Value::bytes(vec![0]);
    let mut copy = Value::MISSING;
    let mut out = Value::MISSING;
    let mut trimmed = Value::MISSING;
    let text = Value::from_static(" \té\u{301}\r\n");
    let list = Value::list(vec![Value::TRUE, Value::FALSE]);
    let map = Value::map(vec![(Value::str("a"), Value::TRUE)]).expect("one key");
    let cx = std::ptr::null_mut();
    // SAFETY: DATA is static and the variables are live value slots.
    // These functions never read a context or type argument.
    unsafe {
        rcl_v_bytes(DATA.as_ptr(), DATA.len() as i64, &mut raw);
        rcl_v_copy(&raw, &mut copy);
        rcl_v_drop(&mut raw);
        assert!(raw.is_missing());
        assert_eq!(copy, Value::bytes(DATA.to_vec()));
        assert!(copy.as_str().is_none());
        assert_eq!(copy.as_bytes().expect("binary").as_ptr(), DATA.as_ptr());
        rcl_v_bytes(null(), 0, &mut raw);
        assert_eq!(raw, Value::bytes(Vec::new()));
        assert_eq!(rcl_fn_trim(cx, 0, null(), &text, 1, &mut trimmed), 0);
        assert_eq!(trimmed, Value::str("é\u{301}"));
        for (arg, want) in [(&raw, 0), (&copy, 3), (&trimmed, 2), (&list, 2), (&map, 1)] {
            assert_eq!(rcl_fn_len(cx, 0, null(), arg, 1, &mut out), 0);
            assert_eq!(out, Value::int(want));
        }
    }
}

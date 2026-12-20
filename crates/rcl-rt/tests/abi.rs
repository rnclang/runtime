//! The C interface from Rust: the layouts of the tables, and a program
//! table with functions of C linkage that drive the engine through `load`.
//! `cargo xtask abi-test` does the same from LLVM IR.

use std::mem::size_of;
use std::ptr::null;

use rcl_rt::Code;
use rcl_rt::abi::tables::{self, RclArg, RclParam, RclPosition, RclProgram, RclStep};
use rcl_rt::abi::*;
use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{Cx, Env, Frame, run};
use rcl_rt::event::{Discard, Position, RunStatus};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::value::{Value, notation};

#[test]
fn every_field_of_a_table_is_a_word() {
    let want = [
        ("rcl_position", 4),
        ("rcl_arg", 4),
        ("rcl_step", 9),
        ("rcl_param", 13),
        ("rcl_program", 8),
    ];
    let layouts = tables::layouts();
    assert_eq!(layouts.len(), want.len());
    for ((name, words, bad), (want_name, want_words)) in layouts.into_iter().zip(want) {
        assert_eq!(name, want_name);
        assert!(bad.is_empty(), "{name}: {bad:?} are not of pointer size");
        assert_eq!(words, want_words, "{name}");
    }
    assert_eq!(size_of::<RclStep>(), 9 * size_of::<usize>());
    assert_eq!(size_of::<RclParam>(), 13 * size_of::<usize>());
    assert_eq!(size_of::<Value>(), 16);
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
        let m = rcl_frame_get(frame, 0, 1);
        let status = rcl_str_build(ctx, 2, m, 1, &mut items[1]);
        if status != 0 {
            return status;
        }
        rcl_list_new(items.as_ptr(), 2, out);
    }
    0
}

// output: r.text
unsafe extern "C" fn output(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and value; slot 2 holds the
    // result of exec.
    unsafe {
        let r = rcl_frame_get(frame, 0, 2);
        rcl_rec_get(r, 12, out);
    }
    0
}

/// A table for the scenario `param n: int = 41`, `values: m = n + 1`,
/// `exec ["echo", "$(m)"] as r`, `output r.text`. It is leaked: a table of
/// a module lives for the whole program.
fn table() -> &'static RclProgram {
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
    let params: &'static [RclParam] = Box::leak(Box::new([RclParam {
        name: N.as_ptr(),
        name_len: 1,
        option: N.as_ptr(),
        option_len: 1,
        ty: INT.as_ptr(),
        ty_len: 3,
        default_text: "41".as_ptr(),
        default_len: 2,
        doc: null(),
        doc_len: 0,
        primary: 0,
        slot: 0,
        default: Some(default_n),
    }]));
    let args: &'static [RclArg] = Box::leak(Box::new([RclArg {
        name: CMD.as_ptr(),
        name_len: 3,
        pos: 2,
        thunk: arg_cmd,
    }]));
    let steps: &'static [RclStep] = Box::leak(Box::new([
        RclStep {
            kind: tables::KIND_VALUE,
            op: null(),
            pos: 1,
            slot: 1,
            guard: None,
            description: None,
            args: null(),
            arg_count: 0,
            expr: Some(value_m),
        },
        RclStep {
            kind: tables::KIND_INVOCATION,
            op: &raw const rcl_op_exec,
            pos: 2,
            slot: 3,
            guard: None,
            description: None,
            args: args.as_ptr(),
            arg_count: 1,
            expr: None,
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
    };
    run(&program, &mut env, vec![n.map(Value::int)])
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
    let want: [(&str, &[&str], &[&str]); 5] = [
        ("rcl_position", &["file", "file_len", "line", "column"], &[]),
        ("rcl_arg", &["name", "name_len", "pos", "thunk"], &[]),
        (
            "rcl_step",
            &[
                "kind",
                "op",
                "pos",
                "slot",
                "guard",
                "description",
                "args",
                "arg_count",
                "expr",
            ],
            &["op", "guard", "description", "args", "arg_count", "expr"],
        ),
        (
            "rcl_param",
            &[
                "name",
                "name_len",
                "option",
                "option_len",
                "ty",
                "ty_len",
                "default_text",
                "default_len",
                "doc",
                "doc_len",
                "primary",
                "slot",
                "default",
            ],
            &["default_text", "default_len", "doc", "doc_len", "default"],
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
            ],
            &["params", "param_count", "steps", "step_count", "output"],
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
    assert_eq!(tables::KINDS, [("value", 0), ("invocation", 1)]);
}

/// The operations of `abi.json`: the symbol, the contract name, the
/// arguments, and the result fields after the common ones.
#[test]
fn the_operations_name_their_arguments_and_results() {
    let want: [(&str, &str, &[&str], &[&str]); 2] = [
        ("rcl_op_message", "message", &["text"], &[]),
        (
            "rcl_op_exec",
            "exec",
            &["cmd", "env", "workdir", "readOnly", "okCodes"],
            &["stdout", "stderr", "exitCode", "text"],
        ),
    ];
    let ops = operations();
    assert_eq!(ops.len(), want.len());
    for ((symbol, info), (want_symbol, name, args, fields)) in ops.into_iter().zip(want) {
        assert_eq!(symbol, want_symbol);
        assert_eq!(info.name, name);
        assert_eq!(info.args, args);
        let names = |t: &rcl_rt::value::RecordType| -> Vec<&str> {
            t.fields().iter().map(|f| f.as_str()).collect()
        };
        let plain = names(info.result);
        let with_output = names(info.result_with_output);
        assert_eq!(&plain[COMMON.len()..], fields, "{symbol}");
        assert_eq!(&plain[..COMMON.len()], COMMON, "{symbol}");
        assert_eq!(&with_output[..COMMON.len()], COMMON, "{symbol}");
        assert_eq!(with_output[COMMON.len()], "output", "{symbol}");
        assert_eq!(&with_output[COMMON.len() + 1..], fields, "{symbol}");
    }
}

/// The common fields of a result, from `status` to `error`.
const COMMON: [&str; 9] = [
    "status",
    "outcome",
    "succeeded",
    "failed",
    "skipped",
    "changed",
    "attempts",
    "duration",
    "error",
];

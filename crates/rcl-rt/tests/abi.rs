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
            kind: 0,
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
            kind: 1,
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

#[cfg(feature = "registry")]
#[test]
fn the_registry_finds_operations_by_contract_name() {
    use rcl_rt::registry::operation;
    assert_eq!(operation("exec").map(|op| op.info().name), Some("exec"));
    assert_eq!(
        operation("message").map(|op| op.info().name),
        Some("message")
    );
    assert!(operation("sh").is_none(), "sh is exec, not an operation");
}

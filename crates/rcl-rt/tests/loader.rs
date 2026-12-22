//! The loader of sequence tables: `rcl_seq`, `rcl_handler`, `rcl_module`
//! and the properties that name sequences (design/runtime.md, section
//! 13.2). The tables are built by hand and leaked, as a table of a module
//! lives for the whole program.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null;
use std::sync::Arc;

use rcl_rt::abi::tables::{
    self, KIND_GROUP, KIND_INVOCATION, PROPERTIES, RclArg, RclHandler, RclModule, RclPosition,
    RclProgram, RclProp, RclSeq, RclStep, Thunk,
};
use rcl_rt::abi::*;
use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{Body, Cx, ELEMENT_SLOT, Env, Frame, Program, Settings, Step, run};
use rcl_rt::event::{Discard, RunStatus};
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::value::Value;

const FILE: &str = "main.rcl";
const CMD: &str = "cmd";

fn leak<T>(items: Vec<T>) -> &'static [T] {
    Box::leak(items.into_boxed_slice())
}

fn key(name: &str) -> usize {
    PROPERTIES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, k)| *k)
        .unwrap()
}

macro_rules! command {
    ($name:ident, $word:literal) => {
        unsafe extern "C" fn $name(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
            // SAFETY: the engine passes a valid value.
            unsafe { *out = Value::list(vec![Value::from_static($word)]) };
            0
        }
    };
}

command!(cmd_inner, "inner");
command!(cmd_after, "after");
command!(cmd_restart, "restart");
command!(cmd_hook, "hook");

/// `[element]`: the element of the iteration, in the frame of the step.
unsafe extern "C" fn cmd_element(_: *mut Cx, frame: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid frame and a valid value.
    unsafe { *out = Value::list(vec![(*frame).get(0, ELEMENT_SLOT).clone()]) };
    0
}

unsafe extern "C" fn servers(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    let names = ["a", "b", "c"].map(Value::str).to_vec();
    // SAFETY: the engine passes a valid value.
    unsafe { *out = Value::list(names) };
    0
}

unsafe extern "C" fn two(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid value.
    unsafe { *out = Value::int(2) };
    0
}

/// A property with a function.
fn with(name: &str, thunk: Thunk) -> RclProp {
    RclProp {
        key: key(name),
        pos: 0,
        thunk: Some(thunk),
        seq: null(),
        level: 0,
    }
}

// policy.changedWhen: true. The result of exec has an unknown `changed`,
// and a step notifies only when it is true.
unsafe extern "C" fn yes(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid value.
    unsafe { *out = Value::TRUE };
    0
}

fn changed_when() -> RclProp {
    RclProp {
        key: key("policy.changedWhen"),
        pos: 0,
        thunk: Some(yes),
        seq: null(),
        level: 0,
    }
}

/// `exec [word]` at line `line`, with `props`.
fn exec(thunk: Thunk, line: usize, props: Vec<RclProp>) -> RclStep {
    let args = leak(vec![RclArg {
        name: CMD.as_ptr(),
        name_len: CMD.len(),
        pos: line - 1,
        thunk,
        level: 0,
        parts: null(),
        part_count: 0,
    }]);
    let props = leak(props);
    RclStep {
        kind: KIND_INVOCATION,
        op: &raw const rcl_op_exec,
        pos: line - 1,
        slot: 0,
        args: args.as_ptr(),
        arg_count: 1,
        props: props.as_ptr(),
        prop_count: props.len(),
        expr: None,
        module: null(),
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
    }
}

/// A group at line `line` with `props`, among them its `steps`.
fn group(line: usize, props: Vec<RclProp>) -> RclStep {
    let props = leak(props);
    RclStep {
        kind: KIND_GROUP,
        op: null(),
        pos: line - 1,
        slot: 0,
        args: null(),
        arg_count: 0,
        props: props.as_ptr(),
        prop_count: props.len(),
        expr: None,
        module: null(),
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
    }
}

/// A property that names a sequence.
fn names(name: &str, seq: *const RclSeq) -> RclProp {
    RclProp {
        key: key(name),
        pos: 0,
        thunk: None,
        seq,
        level: 0,
    }
}

fn sequence(steps: Vec<RclStep>, handlers: Vec<RclHandler>) -> *const RclSeq {
    let steps = leak(steps);
    let handlers = leak(handlers);
    Box::leak(Box::new(RclSeq {
        slots: 0,
        steps: steps.as_ptr(),
        step_count: steps.len(),
        handlers: handlers.as_ptr(),
        handler_count: handlers.len(),
        output: None,
        output_level: 0,
    }))
}

fn handler(name: &'static str, line: usize, seq: *const RclSeq) -> RclHandler {
    RclHandler {
        name: name.as_ptr(),
        name_len: name.len(),
        pos: line - 1,
        seq,
    }
}

fn program(steps: Vec<RclStep>, handlers: Vec<RclHandler>) -> &'static RclProgram {
    let positions = leak(
        (1..=10)
            .map(|line| RclPosition {
                file: FILE.as_ptr(),
                file_len: FILE.len(),
                line,
                column: 1,
            })
            .collect(),
    );
    let steps = leak(steps);
    let handlers = leak(handlers);
    Box::leak(Box::new(RclProgram {
        positions: positions.as_ptr(),
        position_count: positions.len(),
        params: null(),
        param_count: 0,
        slots: 0,
        steps: steps.as_ptr(),
        step_count: steps.len(),
        output: None,
        handlers: handlers.as_ptr(),
        handler_count: handlers.len(),
    }))
}

/// Builds a program table, leaked.
type Build = Box<dyn Fn() -> &'static RclProgram>;

fn load(table: &'static RclProgram) -> Program {
    // SAFETY: the tables are built in this file and leaked.
    unsafe { tables::load(table) }.0
}

/// Whether the loader refuses the table.
fn refused(table: &'static RclProgram) -> bool {
    catch_unwind(AssertUnwindSafe(|| load(table))).is_err()
}

/// A step in a group notifies a handler of the file. The handler runs at
/// the end of the scenario, after the step that follows the group.
#[test]
fn a_step_in_a_group_notifies_a_handler_of_the_file() {
    let restart = sequence(vec![exec(cmd_restart, 9, vec![])], vec![]);
    let body = sequence(
        vec![exec(
            cmd_inner,
            3,
            vec![changed_when(), names("notify", restart)],
        )],
        vec![],
    );
    let table = program(
        vec![
            group(2, vec![names("steps", body)]),
            exec(cmd_after, 5, vec![]),
        ],
        vec![handler("restart", 8, restart)],
    );
    let program = load(table);
    let machine = Scripted::new(
        "local",
        vec![
            ExecEntry::exit(&["inner"], 0, "", ""),
            ExecEntry::exit(&["after"], 0, "", ""),
            ExecEntry::exit(&["restart"], 0, "", ""),
        ],
    );
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Discard;
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &machine,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(&program, &mut env, vec![]);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let calls: Vec<String> = machine.calls().iter().map(|c| c.cmd.join(" ")).collect();
    assert_eq!(calls, ["inner", "after", "restart"]);
}

/// A repeated step through tables: `each` and `concurrency` are functions
/// of the frame of the step, and every iteration reads its element there.
#[test]
fn a_repeated_step_with_workers() {
    let step = exec(
        cmd_element,
        2,
        vec![with("each", servers), with("concurrency", two)],
    );
    let program = load(program(vec![step], vec![]));
    let machine = Scripted::new(
        "local",
        ["a", "b", "c"]
            .iter()
            .map(|name| ExecEntry::exit(&[name], 0, "", ""))
            .collect(),
    );
    let clock = ManualClock::new(Timestamp::default());
    let mut sink = Discard;
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &machine,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(&program, &mut env, vec![]);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let mut calls: Vec<String> = machine.calls().iter().map(|c| c.cmd.join(" ")).collect();
    calls.sort();
    assert_eq!(calls, ["a", "b", "c"]);
}

/// A sequence and a module are loaded once, by the address of their table.
#[test]
fn a_table_named_twice_is_loaded_once() {
    let body = sequence(vec![exec(cmd_inner, 3, vec![])], vec![]);
    let module: &'static RclModule = Box::leak(Box::new(RclModule {
        name: "lib".as_ptr(),
        name_len: 3,
        file: "lib.rcl".as_ptr(),
        file_len: 7,
        params: null(),
        param_count: 0,
        seq: body,
        operation: 0,
        timeout: None,
    }));
    let invoke = |line: usize| RclStep {
        kind: KIND_INVOCATION,
        op: null(),
        pos: line - 1,
        slot: 0,
        args: null(),
        arg_count: 0,
        props: null(),
        prop_count: 0,
        expr: None,
        module,
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
    };
    let table = program(
        vec![invoke(1), invoke(2), group(3, vec![names("steps", body)])],
        vec![],
    );
    let program = load(table);
    let steps = &program.scenario.seq.steps;
    let module_of = |i: usize| match &steps[i] {
        Step::Invoke(inv) => match &inv.body {
            Body::Module(m) => Arc::clone(m),
            _ => panic!("a module invocation"),
        },
        _ => panic!("an invocation"),
    };
    assert!(Arc::ptr_eq(&module_of(0), &module_of(1)));
    let Step::Invoke(inv) = &steps[2] else {
        panic!("a group");
    };
    let Body::Group(seq) = &inv.body else {
        panic!("a group");
    };
    assert!(Arc::ptr_eq(seq, &module_of(0).seq));
}

#[test]
fn the_loader_refuses_a_table_that_the_generator_does_not_write() {
    let restart = || sequence(vec![exec(cmd_restart, 9, vec![])], vec![]);
    let hook = |props| sequence(vec![exec(cmd_hook, 6, props)], vec![]);
    let module = |seq| -> &'static RclModule {
        Box::leak(Box::new(RclModule {
            name: "lib".as_ptr(),
            name_len: 3,
            file: "lib.rcl".as_ptr(),
            file_len: 7,
            params: null(),
            param_count: 0,
            seq,
            operation: 0,
            timeout: None,
        }))
    };
    let rows: Vec<(&str, Build)> = vec![
        (
            "a notify that names no handler",
            Box::new(move || {
                program(
                    vec![exec(cmd_inner, 1, vec![names("notify", restart())])],
                    vec![],
                )
            }),
        ),
        (
            "two handlers with one table",
            Box::new(move || {
                let r = restart();
                program(vec![], vec![handler("a", 8, r), handler("b", 9, r)])
            }),
        ),
        (
            "a group without steps",
            Box::new(|| program(vec![group(1, vec![])], vec![])),
        ),
        (
            "a key that the kind does not have",
            Box::new(move || {
                let mut step = exec(cmd_inner, 1, vec![]);
                step.props = leak(vec![names("else", restart())]).as_ptr();
                step.prop_count = 1;
                program(vec![step], vec![])
            }),
        ),
        (
            "a key twice",
            Box::new(move || {
                let body = restart();
                program(
                    vec![group(1, vec![names("steps", body), names("steps", body)])],
                    vec![],
                )
            }),
        ),
        (
            "an invocation with an operation and a module",
            Box::new(move || {
                let mut step = exec(cmd_inner, 1, vec![]);
                step.module = module(restart());
                step.arg_count = 0;
                program(vec![step], vec![])
            }),
        ),
        (
            "concurrency on an invocation without each",
            Box::new(|| {
                program(
                    vec![exec(cmd_inner, 1, vec![with("concurrency", two)])],
                    vec![],
                )
            }),
        ),
        (
            "an invocation with neither",
            Box::new(|| {
                let mut step = exec(cmd_inner, 1, vec![]);
                step.op = null();
                program(vec![step], vec![])
            }),
        ),
        (
            "a hook of a group that notifies a handler of the group",
            Box::new(move || {
                let r = restart();
                let body = sequence(vec![exec(cmd_inner, 3, vec![])], vec![handler("r", 8, r)]);
                program(
                    vec![group(
                        2,
                        vec![
                            names("steps", body),
                            names("always", hook(vec![names("notify", r)])),
                        ],
                    )],
                    vec![],
                )
            }),
        ),
        (
            "a step of a module that notifies a handler of its caller",
            Box::new(move || {
                let r = restart();
                let inner = sequence(vec![exec(cmd_inner, 3, vec![names("notify", r)])], vec![]);
                let step = RclStep {
                    kind: KIND_INVOCATION,
                    op: null(),
                    pos: 0,
                    slot: 0,
                    args: null(),
                    arg_count: 0,
                    props: null(),
                    prop_count: 0,
                    expr: None,
                    module: module(inner),
                    level: 0,
                    sensitive: null(),
                    sensitive_count: 0,
                };
                program(vec![step], vec![handler("r", 8, r)])
            }),
        ),
    ];
    for (name, table) in &rows {
        assert!(refused(table()), "{name}");
    }
    // The same notify inside the group is accepted.
    let r = restart();
    let body = sequence(
        vec![exec(cmd_inner, 3, vec![names("notify", r)])],
        vec![handler("r", 8, r)],
    );
    assert!(!refused(program(
        vec![group(2, vec![names("steps", body)])],
        vec![]
    )));
}

//! The loader of sequence tables: `rcl_seq`, `rcl_handler`, `rcl_module`,
//! `rcl_session` and the properties that name sequences and sessions
//! (design/runtime.md, sections 13.2 and 13.15). The tables are built by hand and leaked, as a table of a module
//! lives for the whole program.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null;
use std::sync::Arc;

use rcl_rt::abi::tables::{
    self, KIND_GROUP, KIND_INVOCATION, KIND_SESSION, KIND_VALUE, PROPERTIES, RclArg, RclHandler,
    RclManages, RclModule, RclPosition, RclProgram, RclProp, RclRead, RclSel, RclSelStep, RclSeq,
    RclSession, RclSource, RclStep, RclTag, SESSION_MANAGED, SESSION_REQUIRED, SESSION_UNDECLARED,
    Thunk,
};
use rcl_rt::abi::*;
use rcl_rt::clock::{ManualClock, Timestamp};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::tags::{self, Read};
use rcl_rt::engine::{
    Body, Cx, ELEMENT_SLOT, Env, Frame, Program, SessionAddr, SessionKind, Settings, Step, run,
};
use rcl_rt::event::record::Sources;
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
        session: null(),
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
        session: null(),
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
        private: 0,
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
        private: 0,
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
        session: null(),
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
        sessions: null(),
        session_count: 0,
        sel: null(),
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
        provider: &rcl_rt::session::Direct::default(),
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
        provider: &rcl_rt::session::Direct::default(),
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
        once: 0,
        manages: null(),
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
        private: 0,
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
    let notifies = |r| sequence(vec![exec(cmd_hook, 6, vec![names("notify", r)])], vec![]);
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
            once: 0,
            manages: null(),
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
                    private: 0,
                };
                program(vec![step], vec![handler("r", 8, r)])
            }),
        ),
        (
            "a handler that notifies one before it",
            Box::new(move || {
                let r = restart();
                program(
                    vec![],
                    vec![handler("r", 8, r), handler("b", 9, notifies(r))],
                )
            }),
        ),
        (
            "a group in a handler that notifies one before it",
            Box::new(move || {
                let r = restart();
                let nested = sequence(vec![group(3, vec![names("steps", notifies(r))])], vec![]);
                program(vec![], vec![handler("r", 8, r), handler("b", 9, nested)])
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
    // A handler notifies one behind it.
    let r = restart();
    assert!(!refused(program(
        vec![],
        vec![handler("b", 8, notifies(r)), handler("r", 9, r)]
    )));
}

/// A session row, leaked with its table.
fn session(kind: usize, name: &'static str, ty: *const SessionRef) -> RclSession {
    RclSession {
        kind,
        name: name.as_ptr(),
        name_len: name.len(),
        r#type: ty,
        via: null(),
        profile: null(),
        profile_len: 0,
        kernel: null(),
        kernel_len: 0,
    }
}

/// A table of session rows. `via` gives, for a row, the index of an earlier
/// row of the same table.
fn rows(rows: Vec<RclSession>, via: &[(usize, usize)]) -> &'static [RclSession] {
    let rows = leak(rows);
    for &(row, of) in via {
        let at: *const RclSession = &rows[of];
        // SAFETY: the rows are leaked, and nothing else reads them yet.
        unsafe { (*(&raw const rows[row]).cast_mut()).via = at };
    }
    rows
}

/// A property that names a session row, or the target with null.
fn on_row(name: &str, row: *const RclSession) -> RclProp {
    RclProp {
        key: key(name),
        pos: 0,
        thunk: None,
        seq: null(),
        level: 0,
        session: row,
    }
}

/// `"root"` for the setting `user`.
unsafe extern "C" fn root(_: *mut Cx, _: *const Frame<'_>, out: *mut Value) -> i32 {
    // SAFETY: the engine passes a valid value.
    unsafe { *out = Value::from_static("root") };
    0
}

/// A step of the kind `session` for the row `slot`, with the settings
/// `names`.
fn binding(slot: usize, line: usize, names: &[&'static str]) -> RclStep {
    let args = leak(
        names
            .iter()
            .map(|name| RclArg {
                name: name.as_ptr(),
                name_len: name.len(),
                pos: line - 1,
                thunk: root,
                level: 0,
                parts: null(),
                part_count: 0,
            })
            .collect(),
    );
    RclStep {
        kind: KIND_SESSION,
        op: null(),
        pos: line - 1,
        slot,
        args: args.as_ptr(),
        arg_count: args.len(),
        props: null(),
        prop_count: 0,
        expr: None,
        module: null(),
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
        private: 0,
    }
}

/// A sequence with session rows.
fn sequence_with(steps: Vec<RclStep>, sessions: &'static [RclSession]) -> *const RclSeq {
    let steps = leak(steps);
    Box::leak(Box::new(RclSeq {
        slots: 0,
        steps: steps.as_ptr(),
        step_count: steps.len(),
        handlers: null(),
        handler_count: 0,
        output: None,
        output_level: 0,
        sessions: sessions.as_ptr(),
        session_count: sessions.len(),
        sel: null(),
    }))
}

/// A program with session rows.
fn program_with(steps: Vec<RclStep>, sessions: &'static [RclSession]) -> &'static RclProgram {
    let table = program(steps, vec![]);
    Box::leak(Box::new(RclProgram {
        sessions: sessions.as_ptr(),
        session_count: sessions.len(),
        ..*table
    }))
}

/// A module with the sequence `seq`.
fn module_of(seq: *const RclSeq, operation: usize, once: usize) -> &'static RclModule {
    Box::leak(Box::new(RclModule {
        name: "lib".as_ptr(),
        name_len: 3,
        file: "lib.rcl".as_ptr(),
        file_len: 7,
        params: null(),
        param_count: 0,
        seq,
        operation,
        timeout: None,
        once,
        manages: null(),
    }))
}

/// A module without parameters that manages a thing with the key `key`.
fn managing(operation: usize, key: &'static [usize]) -> &'static RclModule {
    let kind = "std/system/hostName";
    let manages = Box::leak(Box::new(RclManages {
        kind: kind.as_ptr(),
        kind_len: kind.len(),
        key: key.as_ptr(),
        key_count: key.len(),
        part: 0,
    }));
    Box::leak(Box::new(RclModule {
        manages,
        ..*module_of(sequence(vec![], vec![]), operation, 0)
    }))
}

/// An invocation of `module` with `props`.
fn invoke(module: &'static RclModule, line: usize, props: Vec<RclProp>) -> RclStep {
    let props = leak(props);
    RclStep {
        kind: KIND_INVOCATION,
        op: null(),
        pos: line - 1,
        slot: 0,
        args: null(),
        arg_count: 0,
        props: props.as_ptr(),
        prop_count: props.len(),
        expr: None,
        module,
        level: 0,
        sensitive: null(),
        sensitive_count: 0,
        private: 0,
    }
}

/// The machine comes from the operations of the program, wherever they are,
/// so that a program without one does not link it.
#[test]
fn the_loader_finds_the_machine_of_the_program() {
    let message = || RclStep {
        op: &raw const rcl_op_message,
        args: null(),
        arg_count: 0,
        ..exec(cmd_inner, 1, Vec::new())
    };
    let steps = |step| sequence(vec![step], Vec::new());
    let on_machine = || steps(exec(cmd_inner, 2, Vec::new()));
    let rows: [(&str, &RclProgram, Option<&str>); 6] = [
        ("no step", program(Vec::new(), Vec::new()), None),
        ("message", program(vec![message()], Vec::new()), None),
        (
            "exec after message",
            program(vec![message(), exec(cmd_inner, 2, Vec::new())], Vec::new()),
            Some("local"),
        ),
        (
            "exec in a group",
            program(
                vec![group(1, vec![names("steps", on_machine())])],
                Vec::new(),
            ),
            Some("local"),
        ),
        (
            "exec in a handler",
            program(vec![message()], vec![handler("restarted", 1, on_machine())]),
            Some("local"),
        ),
        (
            "exec in a module",
            program(
                vec![invoke(module_of(on_machine(), 0, 0), 1, Vec::new())],
                Vec::new(),
            ),
            Some("local"),
        ),
    ];
    for (name, table, want) in rows {
        // SAFETY: the tables are built in this file and leaked.
        let (_, _, machine) = unsafe { tables::load_with_machine(table) };
        assert_eq!(machine.map(|m| m.name()), want, "{name}");
    }
}

/// The loader resolves every address of a session row: `target` of an
/// invocation, `on` of a group, also a row of its own steps, `using` of a
/// module invocation, and `via` of a row, to a number of sequences outward
/// and an index (design/runtime.md, section 13.15).
#[test]
fn the_loader_resolves_the_addresses_of_session_rows() {
    let main = rows(
        vec![
            session(SESSION_UNDECLARED, "local", &raw const rcl_session_local),
            session(SESSION_MANAGED, "admin", &raw const rcl_session_sudo),
        ],
        &[],
    );
    let own = rows(
        vec![session(
            SESSION_MANAGED,
            "root",
            &raw const rcl_session_sudo,
        )],
        &[],
    );
    // SAFETY: the rows are leaked, and nothing else reads them yet.
    unsafe { (*(&raw const own[0]).cast_mut()).via = &main[1] };
    let body = sequence_with(
        vec![
            binding(0, 3, &["user"]),
            exec(cmd_inner, 4, vec![on_row("target", &main[0])]),
        ],
        own,
    );
    let required = rows(vec![session(SESSION_REQUIRED, "backup", null())], &[]);
    let lib = module_of(
        sequence_with(
            vec![exec(cmd_inner, 9, vec![on_row("target", &required[0])])],
            required,
        ),
        0,
        0,
    );
    let table = program_with(
        vec![
            binding(1, 1, &[]),
            exec(cmd_inner, 2, vec![on_row("target", &main[0])]),
            group(3, vec![names("steps", body), on_row("on", &own[0])]),
            invoke(
                lib,
                5,
                vec![on_row("target", &main[1]), on_row("using", null())],
            ),
        ],
        main,
    );
    let program = load(table);
    let seq = &program.scenario.seq;
    let kinds: Vec<(SessionKind, &str)> = seq
        .sessions
        .iter()
        .map(|r| (r.kind, r.name.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            (SessionKind::Undeclared, "local"),
            (SessionKind::Managed, "admin")
        ]
    );
    let Step::Session(b) = &seq.steps[0] else {
        panic!("a step of the kind session");
    };
    assert_eq!((b.row, b.args.len()), (1, 0));
    let Step::Invoke(exec_inv) = &seq.steps[1] else {
        panic!("an invocation");
    };
    assert_eq!(
        exec_inv.target,
        Some(SessionAddr::Row {
            outward: 0,
            index: 0
        })
    );
    let Step::Invoke(g) = &seq.steps[2] else {
        panic!("a group");
    };
    assert_eq!(g.on, Some(SessionAddr::Own(0)));
    let Body::Group(inner) = &g.body else {
        panic!("a group");
    };
    assert_eq!(
        inner.sessions[0].via,
        Some(SessionAddr::Row {
            outward: 1,
            index: 1
        })
    );
    let Step::Session(b) = &inner.steps[0] else {
        panic!("a step of the kind session");
    };
    assert_eq!(
        (b.row, b.args[0].0),
        (0, 1),
        "user is the setting 1 of sudo"
    );
    let Step::Invoke(inside) = &inner.steps[1] else {
        panic!("an invocation");
    };
    assert_eq!(
        inside.target,
        Some(SessionAddr::Row {
            outward: 1,
            index: 0
        })
    );
    let Step::Invoke(m) = &seq.steps[3] else {
        panic!("a module invocation");
    };
    assert_eq!(
        m.target,
        Some(SessionAddr::Row {
            outward: 0,
            index: 1
        })
    );
    assert_eq!(m.using, [SessionAddr::Target]);
    let Body::Module(lib) = &m.body else {
        panic!("a module invocation");
    };
    let Step::Invoke(inside) = &lib.seq.steps[0] else {
        panic!("an invocation");
    };
    assert_eq!(
        inside.target,
        Some(SessionAddr::Row {
            outward: 0,
            index: 0
        })
    );
}

/// A step on an undeclared `local` row works on the machine of the program,
/// which nothing opens.
#[test]
fn a_step_on_a_local_row_runs_on_the_machine_of_the_program() {
    let main = rows(
        vec![session(
            SESSION_UNDECLARED,
            "local",
            &raw const rcl_session_local,
        )],
        &[],
    );
    let program = load(program_with(
        vec![exec(cmd_inner, 1, vec![on_row("target", &main[0])])],
        main,
    ));
    let machine = Scripted::new("local", vec![ExecEntry::exit(&["inner"], 0, "", "")]);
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
    let result = run(&program, &mut env, vec![]);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(machine.calls().len(), 1);
}

#[test]
fn the_loader_refuses_a_table_of_sessions_that_the_generator_does_not_write() {
    let sudo = &raw const rcl_session_sudo;
    let local = &raw const rcl_session_local;
    let one = move |kind| rows(vec![session(kind, "s", sudo)], &[]);
    let rows_list: Vec<(&str, Build)> = vec![
        (
            "a required row in the program",
            Box::new(|| {
                program_with(
                    vec![],
                    rows(vec![session(SESSION_REQUIRED, "r", null())], &[]),
                )
            }),
        ),
        (
            "a managed row without a type",
            Box::new(|| {
                program_with(
                    vec![binding(0, 1, &[])],
                    rows(vec![session(SESSION_MANAGED, "m", null())], &[]),
                )
            }),
        ),
        (
            "a required row with a type",
            Box::new(move || {
                let required = rows(vec![session(SESSION_REQUIRED, "r", sudo)], &[]);
                let lib = module_of(sequence_with(vec![], required), 0, 0);
                program(vec![invoke(lib, 1, vec![on_row("using", null())])], vec![])
            }),
        ),
        (
            "a kind that does not exist",
            Box::new(move || program_with(vec![], one(7))),
        ),
        (
            "a managed row in a hook",
            Box::new(move || {
                let hook = sequence_with(vec![binding(0, 2, &[])], one(SESSION_MANAGED));
                program(
                    vec![exec(cmd_inner, 1, vec![names("always", hook)])],
                    vec![],
                )
            }),
        ),
        (
            "a via that names its own row",
            Box::new(move || {
                program_with(
                    vec![binding(0, 1, &[])],
                    rows(vec![session(SESSION_MANAGED, "m", sudo)], &[(0, 0)]),
                )
            }),
        ),
        (
            "a via on a type without such a setting",
            Box::new(move || {
                program_with(
                    vec![],
                    rows(
                        vec![
                            session(SESSION_UNDECLARED, "sudo", sudo),
                            session(SESSION_UNDECLARED, "local", local),
                        ],
                        &[(1, 0)],
                    ),
                )
            }),
        ),
        (
            "a managed row without a step of the kind session",
            Box::new(move || program_with(vec![], one(SESSION_MANAGED))),
        ),
        (
            "a managed row with two steps of the kind session",
            Box::new(move || {
                program_with(
                    vec![binding(0, 1, &[]), binding(0, 2, &[])],
                    one(SESSION_MANAGED),
                )
            }),
        ),
        (
            "a step of the kind session after an invocation",
            Box::new(move || {
                program_with(
                    vec![exec(cmd_inner, 1, vec![]), binding(0, 2, &[])],
                    one(SESSION_MANAGED),
                )
            }),
        ),
        (
            "a step of the kind session for an undeclared row",
            Box::new(move || program_with(vec![binding(0, 1, &[])], one(SESSION_UNDECLARED))),
        ),
        (
            "a setting that the type does not have",
            Box::new(move || program_with(vec![binding(0, 1, &["bogus"])], one(SESSION_MANAGED))),
        ),
        (
            "the setting that holds a session as an argument",
            Box::new(move || program_with(vec![binding(0, 1, &["via"])], one(SESSION_MANAGED))),
        ),
        (
            "a target that is no row around the step",
            Box::new(move || {
                let elsewhere = one(SESSION_UNDECLARED);
                program(
                    vec![exec(cmd_inner, 1, vec![on_row("target", &elsewhere[0])])],
                    vec![],
                )
            }),
        ),
        (
            "on outside a group",
            Box::new(move || {
                let main = one(SESSION_UNDECLARED);
                program_with(vec![exec(cmd_inner, 1, vec![on_row("on", &main[0])])], main)
            }),
        ),
        (
            "using on an operation",
            Box::new(|| {
                program(
                    vec![exec(cmd_inner, 1, vec![on_row("using", null())])],
                    vec![],
                )
            }),
        ),
        (
            "a binding of using too many",
            Box::new(|| {
                let lib = module_of(sequence(vec![], vec![]), 0, 0);
                program(vec![invoke(lib, 1, vec![on_row("using", null())])], vec![])
            }),
        ),
        (
            "a required row without a binding",
            Box::new(|| {
                let required = rows(vec![session(SESSION_REQUIRED, "r", null())], &[]);
                let lib = module_of(sequence_with(vec![], required), 0, 0);
                program(vec![invoke(lib, 1, vec![])], vec![])
            }),
        ),
        (
            "once on a module that is no operation",
            Box::new(|| {
                let lib = module_of(sequence(vec![], vec![]), 0, 1);
                program(vec![invoke(lib, 1, vec![])], vec![])
            }),
        ),
        (
            "a thing of a module that is no operation",
            Box::new(|| program(vec![invoke(managing(0, &[]), 1, vec![])], vec![])),
        ),
        (
            "a thing named by a parameter that the module does not have",
            Box::new(|| program(vec![invoke(managing(1, &[0]), 1, vec![])], vec![])),
        ),
        (
            "a session on a key without one",
            Box::new(move || {
                let main = one(SESSION_UNDECLARED);
                let mut prop = with("when", two);
                prop.session = &main[0];
                program_with(vec![exec(cmd_inner, 1, vec![prop])], main)
            }),
        ),
    ];
    for (name, table) in &rows_list {
        assert!(refused(table()), "{name}");
    }
    // An operation that is a module may have once, and manage a thing.
    for lib in [module_of(sequence(vec![], vec![]), 1, 1), managing(1, &[])] {
        assert!(!refused(program(vec![invoke(lib, 1, vec![])], vec![])));
    }
}

#[test]
fn the_sources_of_a_program_are_its_files_with_their_digests() {
    let digests: &'static [[u8; 32]; 2] = &[[1; 32], [2; 32]];
    let name = "lib/a.rcl";
    let sources = leak(vec![
        RclSource {
            file: FILE.as_ptr(),
            file_len: FILE.len(),
            sha256: &digests[0],
        },
        RclSource {
            file: name.as_ptr(),
            file_len: name.len(),
            sha256: &digests[1],
        },
    ]);
    const TOOL: &str = "runcil 0.3.1";
    let without = program(vec![], vec![]);
    let with = Box::leak(Box::new(RclProgram {
        entry: FILE.as_ptr(),
        entry_len: FILE.len(),
        sources: sources.as_ptr(),
        source_count: sources.len(),
        tool: TOOL.as_ptr(),
        tool_len: TOOL.len(),
        ..*program(vec![], vec![])
    }));
    let want = Sources {
        entry: FILE.to_owned(),
        tool: TOOL.to_owned(),
        files: vec![(FILE.to_owned(), [1; 32]), (name.to_owned(), [2; 32])],
    };
    // SAFETY: the tables are built in this file and leaked.
    unsafe {
        assert_eq!(tables::sources(without), Sources::default());
        assert_eq!(tables::sources(with), want);
    }
}

/// The tables of a selection before they are linked: a program with a
/// `values` binding, a session, an `exec` that has a name, another `exec`
/// and an invocation of a module.
struct Tagged {
    steps: &'static [RclStep],
    tags: Vec<&'static str>,
    rows: Vec<RclSelStep>,
    unit_tags: Vec<usize>,
    output_reads: Vec<RclRead>,
    select: Vec<*const RclModule>,
    selection: *const tables::Selection,
}

/// What `@tags` before a step names, and what the step reads.
fn selected(tags: Vec<usize>, reads: Vec<RclRead>) -> RclSelStep {
    let (tags, reads) = (leak(tags), leak(reads));
    RclSelStep {
        tags: tags.as_ptr(),
        tag_count: tags.len(),
        reads: reads.as_ptr(),
        read_count: reads.len(),
        read_only: 0,
    }
}

/// A read of `step` at line 7.
fn reads(step: *const RclStep) -> RclRead {
    RclRead {
        step,
        pos: 6,
        output: 0,
    }
}

/// The table of the selection of a sequence.
fn selection(rows: Vec<RclSelStep>, unit_tags: Vec<usize>, output: Vec<RclRead>) -> *const RclSel {
    let (rows, unit_tags, output) = (leak(rows), leak(unit_tags), leak(output));
    Box::leak(Box::new(RclSel {
        steps: if rows.is_empty() {
            null()
        } else {
            rows.as_ptr()
        },
        unit_tags: unit_tags.as_ptr(),
        unit_tag_count: unit_tags.len(),
        output_reads: output.as_ptr(),
        output_read_count: output.len(),
    }))
}

/// The sequence with a table of its selection.
fn with_selection(seq: *const RclSeq, sel: *const RclSel) -> *const RclSeq {
    // SAFETY: the sequence is leaked and nothing changes it.
    let seq = unsafe { &*seq };
    Box::leak(Box::new(RclSeq { sel, ..*seq }))
}

/// The program after `change`, whose last step invokes `lib`.
fn tagged(lib: &'static RclModule, change: &dyn Fn(&mut Tagged)) -> &'static RclProgram {
    let named = RclStep {
        slot: 1,
        ..exec(cmd_inner, 3, vec![])
    };
    let value = RclStep {
        kind: KIND_VALUE,
        op: null(),
        slot: 2,
        args: null(),
        arg_count: 0,
        expr: Some(two),
        ..exec(cmd_inner, 1, vec![])
    };
    let steps = vec![
        value,
        binding(0, 2, &["user"]),
        named,
        exec(cmd_after, 4, vec![]),
        invoke(lib, 5, vec![]),
    ];
    let root = session(SESSION_MANAGED, "root", &raw const rcl_session_sudo);
    let table = program_with(steps, rows(vec![root], &[]));
    // SAFETY: `program` leaked the steps.
    let steps = unsafe { std::slice::from_raw_parts(table.steps, table.step_count) };
    let mut t = Tagged {
        steps,
        tags: vec!["config", "never", "patch"],
        rows: steps.iter().map(|_| selected(vec![], vec![])).collect(),
        unit_tags: vec![],
        output_reads: vec![],
        select: vec![],
        selection: &raw const rcl_selection,
    };
    change(&mut t);
    let tags = leak(
        t.tags
            .iter()
            .map(|name| RclTag {
                name: name.as_ptr(),
                name_len: name.len(),
            })
            .collect(),
    );
    let select = leak(t.select);
    Box::leak(Box::new(RclProgram {
        slots: 2,
        sel: selection(t.rows, t.unit_tags, t.output_reads),
        tags: tags.as_ptr(),
        tag_count: tags.len(),
        select: select.as_ptr(),
        select_count: select.len(),
        selection: t.selection,
        ..*table
    }))
}

/// The module of [`tagged`], with one step in a group.
fn library(group_sel: *const RclSel, sel: *const RclSel) -> &'static RclModule {
    let body = sequence(vec![exec(cmd_inner, 9, vec![])], vec![]);
    let body = with_selection(body, group_sel);
    let steps = sequence(vec![group(8, vec![names("steps", body)])], vec![]);
    module_of(with_selection(steps, sel), 0, 0)
}

/// Every table of the selection reaches the engine: the indexes of the
/// tags, and each read as a number of sequences outward and an index.
#[test]
fn the_loader_resolves_the_tables_of_the_selection() {
    let lib = library(
        null(),
        selection(vec![selected(vec![2], vec![])], vec![0], vec![]),
    );
    let program = load(tagged(lib, &|t| {
        let steps = t.steps;
        t.rows[2] = selected(vec![0, 2], vec![]);
        t.rows[3] = selected(
            vec![1],
            vec![
                reads(&steps[0]),
                RclRead {
                    output: 1,
                    ..reads(&steps[2])
                },
            ],
        );
        t.unit_tags = vec![2];
        t.output_reads = vec![reads(&steps[0])];
        t.select = vec![lib];
    }));
    let seq = &program.scenario.seq;
    let sel = seq.sel.as_ref().unwrap();
    let tags: Vec<&[usize]> = sel.steps.iter().map(|s| &s.tags[..]).collect();
    assert_eq!(tags, [&[][..], &[], &[0, 2], &[1], &[]]);
    let read = |index, output| Read {
        outward: 0,
        index,
        pos: rcl_rt::Pos(6),
        output,
    };
    assert_eq!(sel.steps[3].reads, [read(0, false), read(2, true)]);
    assert_eq!(
        (&sel.unit_tags[..], &sel.output_reads[..]),
        (&[2][..], &[read(0, false)][..])
    );
    let tags = tags::program_tags(&program).unwrap();
    assert_eq!(tags.names, ["config", "never", "patch"]);
    let Step::Invoke(inv) = &seq.steps[4] else {
        panic!("an invocation");
    };
    let Body::Module(module) = &inv.body else {
        panic!("a module");
    };
    let [start] = &tags.start[..] else {
        panic!("one module");
    };
    assert!(Arc::ptr_eq(module, start));
    let sel = module.seq.sel.as_ref().unwrap();
    assert_eq!(
        (&sel.steps[0].tags[..], &sel.unit_tags[..]),
        (&[2][..], &[0][..])
    );
    // A program without the tables has none of this.
    let program = load(program_with(vec![], &[]));
    assert!(program.scenario.seq.sel.is_none());
    assert!(tags::program_tags(&program).is_none());
}

/// The loader refuses the tables of a selection that the generator does not
/// write (docs/abi.md, section `rcl_sel`).
#[test]
fn the_loader_refuses_an_invalid_table_of_the_selection() {
    let plain = || library(null(), null());
    let elsewhere = || &raw const leak(vec![exec(cmd_inner, 1, vec![])])[0];
    type Change = fn(&mut Tagged);
    let changes: [(&str, bool, Change); 17] = [
        ("the tables as they are", false, |_| ()),
        ("a read of a step before", false, |t| {
            t.rows[3] = selected(vec![], vec![reads(&t.steps[2])]);
        }),
        ("no rows for the steps", true, |t| t.rows.clear()),
        ("a tag outside the tags", true, |t| {
            t.rows[0] = selected(vec![3], vec![]);
        }),
        ("a tag of the file outside the tags", true, |t| {
            t.unit_tags = vec![3];
        }),
        ("tags that are not in order", true, |t| {
            t.tags = vec!["never", "config", "patch"];
        }),
        ("a tag twice", true, |t| {
            t.tags = vec!["config", "never", "never"];
        }),
        ("a selection without tags", true, |t| t.tags.clear()),
        ("tags without the symbol", true, |t| t.selection = null()),
        ("tags on a value", true, |t| {
            t.rows[0] = selected(vec![0], vec![]);
        }),
        ("tags on a session", true, |t| {
            t.rows[1] = selected(vec![0], vec![]);
        }),
        ("a read of its own row", true, |t| {
            t.rows[2] = selected(vec![], vec![reads(&t.steps[2])]);
        }),
        ("a read of a row after it", true, |t| {
            t.rows[0] = selected(vec![], vec![reads(&t.steps[2])]);
        }),
        ("a read of a session", true, |t| {
            t.output_reads = vec![reads(&t.steps[1])];
        }),
        ("a read of a step without a name", true, |t| {
            t.output_reads = vec![reads(&t.steps[3])];
        }),
        ("a module that no step invokes", true, |t| {
            t.select = vec![module_of(sequence(vec![], vec![]), 0, 0)];
        }),
        ("a second module that no step invokes", true, |t| {
            let invoked = t.steps[4].module;
            t.select = vec![invoked, module_of(sequence(vec![], vec![]), 0, 0)];
        }),
    ];
    for (name, want, change) in changes {
        assert_eq!(refused(tagged(plain(), &change)), want, "{name}");
    }
    let row = |tags, reads| vec![selected(tags, reads)];
    let libraries = [
        (
            "tags of the file on a group",
            library(selection(row(vec![], vec![]), vec![0], vec![]), null()),
        ),
        (
            "a read of a step that no sequence around it has",
            library(
                selection(row(vec![], vec![reads(elsewhere())]), vec![], vec![]),
                null(),
            ),
        ),
    ];
    for (name, lib) in libraries {
        assert!(refused(tagged(lib, &|_| ())), "{name}");
    }
    // The wrapper of an inventory names the entry scenario also when that
    // has no tags.
    let lib = module_of(sequence(vec![], vec![]), 0, 0);
    let table = program(vec![invoke(lib, 1, vec![])], vec![]);
    let select = leak(vec![&raw const *lib]);
    assert!(!refused(Box::leak(Box::new(RclProgram {
        select: select.as_ptr(),
        select_count: 1,
        ..*table
    }))));
    // A module sees no step of its caller: the read is what is refused.
    let tags = tagged(plain(), &|_| ());
    let calls = |with_read: bool| {
        let named = RclStep {
            slot: 1,
            ..exec(cmd_inner, 1, vec![])
        };
        let steps = Box::leak(Box::new([named, exec(cmd_after, 2, vec![])]));
        let read = with_read.then(|| reads(&steps[0]));
        let caller = selection(row(vec![], read.into_iter().collect()), vec![], vec![]);
        steps[1] = invoke(library(caller, null()), 2, vec![]);
        Box::leak(Box::new(RclProgram {
            slots: 1,
            steps: steps.as_ptr(),
            step_count: steps.len(),
            tags: tags.tags,
            tag_count: tags.tag_count,
            selection: tags.selection,
            ..*program(vec![], vec![])
        }))
    };
    assert!(!refused(calls(false)));
    assert!(refused(calls(true)));
}

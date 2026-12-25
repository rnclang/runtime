//! Tags: which steps a run with `--tags` and `--skip-tags` performs
//! (execution.md, section 11). The tables of the engine are built by hand,
//! with closures in the place of generated functions. The comment of each
//! program shows its source.

mod common;

use std::ffi::OsString;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{SECOND, at, calls, execute, lit, ping};
use rcl_rt::cli::secrets::{Outside, System};
use rcl_rt::cli::{Parameter, case, exit, run_with};
use rcl_rt::engine::notified::Notified;
use rcl_rt::engine::tags::{
    self, LeftOut, ProgramTags, Read, Sel, SelStep, TagOptions, Why, select,
};
use rcl_rt::engine::{
    Binding, Body, Expr, Frame, Invocation, Match, Module, Param, Policy, Program, RunResult,
    Scenario, Sequence, SessionAddr, SessionKind, SessionRow, Step, Stop,
};
use rcl_rt::event::record::Sources;
use rcl_rt::event::text::Style;
use rcl_rt::event::{Position, RunStatus};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::op::EXEC;
use rcl_rt::ops;
use rcl_rt::secure::Wiped;
use rcl_rt::session::sudo::SUDO;
use rcl_rt::value::{Type, Value};
use rcl_rt::{Code, EvalError, Pos};

/// The tags of every program of this file, in the order of their bytes.
const TAGS: [&str; 6] = ["always", "config", "deploy", "never", "patch", "rollback"];

fn indexes(tags: &[&str]) -> Vec<usize> {
    let index = |tag| TAGS.iter().position(|t| t == tag).unwrap();
    tags.iter().map(index).collect()
}

/// A step with its row of the table of the selection.
struct Row {
    step: Step,
    sel: SelStep,
}

impl Row {
    fn of(step: Step) -> Row {
        Row {
            step,
            sel: SelStep::default(),
        }
    }

    /// `@tags(...)` before the step.
    fn tags(mut self, tags: &[&str]) -> Row {
        self.sel.tags = indexes(tags);
        self
    }

    fn read(mut self, read: Read) -> Row {
        self.sel.reads.push(read);
        self
    }

    /// Changes the invocation.
    fn with(mut self, f: impl FnOnce(Invocation) -> Invocation) -> Row {
        self.step = match self.step {
            Step::Invoke(inv) => Step::Invoke(f(inv)),
            other => other,
        };
        self
    }
}

/// `ping name` at a line of main.rcl, which takes one second.
fn op(line: u32, name: &str) -> Row {
    let name = lit(at(line), Value::str(name));
    Row::of(Step::Invoke(ping(at(line), name, 1, false)))
}

/// A `ping` that changed something and notifies a handler.
fn notifies(row: Row, outward: usize, index: usize) -> Row {
    row.with(|inv| {
        let changed = lit(inv.pos, Value::TRUE);
        inv.arg("changed", changed).unwrap().notify(outward, index)
    })
}

fn group(line: u32, steps: Sequence) -> Row {
    Row::of(Step::Invoke(Invocation::group(Arc::new(steps), at(line))))
}

fn call(line: u32, module: &Arc<Module>) -> Row {
    let module = Arc::clone(module);
    Row::of(Step::Invoke(Invocation::module(module, at(line))))
}

/// An entry of `values`.
fn value(line: u32, slot: usize, f: fn(&Frame<'_>) -> Value) -> Row {
    let expr = Expr::new(at(line), move |_, frame| Ok(f(frame)));
    Row::of(Step::Value { slot, expr })
}

/// A sequence with an entry of `values` and no operation.
fn no_operation(line: u32) -> Sequence {
    sequence(1, vec![value(line, 0, |_| Value::int(1))])
}

/// A hook of a step that performs `name`. It shows whether a run enters the
/// step, and it is no operation of the step.
fn shown(row: Row, name: &str) -> Row {
    let hook = Arc::new(sequence(0, vec![op(20, name)]));
    row.with(|inv| inv.always(hook))
}

/// An entry of `values` that nothing can evaluate.
fn never_evaluated(line: u32, slot: usize) -> Row {
    value(line, slot, |_| panic!("a value that no step reads"))
}

/// A read, at a line of main.rcl, of the row `index` of the sequence
/// `outward` sequences around. It reads no output.
fn read(line: u32, outward: usize, index: usize) -> Read {
    Read {
        outward,
        index,
        pos: at(line),
        output: false,
    }
}

/// The same with the output of the result.
fn output(line: u32, outward: usize, index: usize) -> Read {
    Read {
        output: true,
        ..read(line, outward, index)
    }
}

fn sequence(slots: usize, rows: Vec<Row>) -> Sequence {
    let (steps, sel): (Vec<Step>, Vec<SelStep>) = rows.into_iter().map(|r| (r.step, r.sel)).unzip();
    Sequence {
        sel: Some(Sel {
            steps: sel,
            ..Sel::default()
        }),
        ..Sequence::new(slots, steps)
    }
}

/// The sequence with an output that reads `reads`.
fn with_output(mut seq: Sequence, reads: Vec<Read>, f: fn(&Frame<'_>) -> Value) -> Sequence {
    seq.sel.as_mut().unwrap().output_reads = reads;
    seq.output(Expr::new(at(30), move |_, frame| Ok(f(frame))))
}

/// The sequence of a file with `@unit.tags(...)`.
fn with_unit_tags(mut seq: Sequence, tags: &[&str]) -> Sequence {
    seq.sel.as_mut().unwrap().unit_tags = indexes(tags);
    seq
}

fn module(seq: Sequence) -> Arc<Module> {
    Arc::new(Module {
        name: "lib".to_owned(),
        file: "lib.rcl".to_owned(),
        params: Vec::new(),
        seq: Arc::new(seq),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    })
}

/// The program with the entry sequence `seq`, whose selection starts at the
/// modules `start`.
fn program_from(mut seq: Sequence, start: Vec<Arc<Module>>) -> Program {
    seq.sel.as_mut().unwrap().program = Some(ProgramTags {
        names: TAGS.map(str::to_owned).to_vec(),
        start,
        pass: tags::pass,
    });
    common::program(seq)
}

fn program(seq: Sequence) -> Program {
    program_from(seq, Vec::new())
}

/// `--tags=a,b --skip-tags=c`, from the words `a b -c`.
fn options(words: &str) -> TagOptions {
    let mut options = TagOptions::default();
    for word in words.split_whitespace() {
        match word.strip_prefix('-') {
            Some(tag) => options.skip_tags.push(tag.to_owned()),
            None => options.tags.push(word.to_owned()),
        }
    }
    options
}

/// The names of the pings that a run performs, or why it does not start.
fn performed(p: &Program, words: &str) -> Result<String, String> {
    let selected = select(p, &options(words), &Notified::Nothing)?;
    let (result, events) = execute(selected.as_ref().map_or(p, |s| &s.program));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let names: Vec<String> = calls(&events)
        .iter()
        .map(|c| c.trim_start_matches("ping ").to_owned())
        .collect();
    Ok(names.join(" "))
}

/// Runs `p` with each row of options and compares what it performs. A text
/// in capital letters is a part of the error.
fn check(p: &Program, rows: &[(&str, &str)]) {
    for (words, want) in rows {
        let got = performed(p, words);
        match want.strip_prefix("! ") {
            Some(error) => {
                let got = got.expect_err(words);
                assert!(got.contains(error), "{words}: {got}");
            }
            None => assert_eq!(got.as_deref(), Ok(*want), "{words}"),
        }
    }
}

const NOTHING: &str = "! select no operation";

#[test]
fn the_tags_of_a_step_select_it() {
    // @tags(always)           a
    // @tags(patch)            b
    //                         c
    // @tags(never, rollback)  d
    // @tags(patch, config)    e
    let p = program(sequence(
        0,
        vec![
            op(1, "a").tags(&["always"]),
            op(2, "b").tags(&["patch"]),
            op(3, "c"),
            op(4, "d").tags(&["never", "rollback"]),
            op(5, "e").tags(&["patch", "config"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a b c e"),
            ("patch", "a b e"),
            ("config", "a e"),
            ("config patch", "a b e"),
            ("-config", "a b c"),
            ("patch -config", "a b"),
            ("patch -patch", "a"),
            ("patch -always", "b e"),
            ("patch -always -patch", NOTHING),
            ("rollback", "a d"),
            ("never", "a d"),
            ("always", "a"),
            ("rollback -never", "a"),
            ("deploy -always", NOTHING),
            (
                "pach",
                "! the option --tags names the tag pach, and the program has the tags \
                 always, config, deploy, never, patch, rollback",
            ),
            (
                "patch -rebot",
                "! the option --skip-tags names the tag rebot",
            ),
        ],
    );
}

#[test]
fn a_step_inherits_the_tags_around_it() {
    // @tags(deploy)
    // group:
    //     a
    //     @tags(never, rollback)
    //     b
    //     @tags(config)
    //     group:
    //         c
    // d
    let inner = sequence(0, vec![op(6, "c")]);
    let outer = sequence(
        0,
        vec![
            op(2, "a"),
            op(3, "b").tags(&["never", "rollback"]),
            group(5, inner).tags(&["config"]),
        ],
    );
    let p = program(sequence(
        0,
        vec![group(1, outer).tags(&["deploy"]), op(7, "d")],
    ));
    check(
        &p,
        &[
            ("", "a c d"),
            ("deploy", "a c"),
            ("config", "c"),
            // The inherited tag does not open the gate of the step.
            ("deploy rollback", "a b c"),
            ("rollback", "b"),
            ("rollback -deploy", NOTHING),
            ("-deploy", "d"),
            ("deploy -config", "a"),
        ],
    );
}

#[test]
fn a_gate_holds_for_everything_below_it() {
    // @tags(never, rollback)
    // group:
    //     @tags(always)
    //     a
    //     @tags(deploy)
    //     b
    //     @tags(never, config)
    //     c
    // d
    let body = sequence(
        0,
        vec![
            op(2, "a").tags(&["always"]),
            op(3, "b").tags(&["deploy"]),
            op(4, "c").tags(&["never", "config"]),
        ],
    );
    let p = program(sequence(
        0,
        vec![group(1, body).tags(&["never", "rollback"]), op(5, "d")],
    ));
    check(
        &p,
        &[
            ("", "d"),
            ("deploy", NOTHING),
            ("config", NOTHING),
            ("rollback", "a b"),
            ("rollback config", "a b c"),
            ("never", "a b c"),
            ("rollback -deploy", "a"),
        ],
    );
}

/// `match` on the text "one": its cases pass tags as a group does, and the
/// chosen case can hold no step of the run.
#[test]
fn a_match_step_passes_its_tags_to_its_cases() {
    let choose = |line: u32, one: Sequence, other: Sequence| {
        Row::of(Step::Match(Match {
            pos: at(line),
            subject: lit(at(line), Value::str("one")),
            cases: vec![(lit(at(line), Value::str("one")), Arc::new(one))],
            otherwise: Some(Arc::new(other)),
            slot: None,
        }))
    };
    let p = program(sequence(
        0,
        vec![
            choose(
                1,
                sequence(0, vec![op(2, "a"), op(3, "b").tags(&["config"])]),
                sequence(0, vec![op(4, "c").tags(&["patch"])]),
            ),
            choose(
                5,
                sequence(0, vec![op(6, "d")]),
                sequence(0, vec![op(7, "e")]),
            )
            .tags(&["deploy"]),
            op(8, "f").tags(&["patch"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a b d f"),
            ("deploy", "d"),
            ("config", "b"),
            ("patch", "f"),
            ("-config", "a d f"),
        ],
    );
}

/// The invocations of a module share one table, and each gives its own tags
/// to the steps of the module.
#[test]
fn a_module_that_is_shared_is_selected_for_each_invocation() {
    // lib.rcl:
    //     a
    //     @tags(config)
    //     b
    let lib = module(sequence(
        0,
        vec![op(11, "a"), op(12, "b").tags(&["config"])],
    ));
    let p = program(sequence(
        0,
        vec![
            call(1, &lib).tags(&["deploy"]),
            call(2, &lib).tags(&["patch"]),
            call(3, &lib),
            call(4, &lib).tags(&["never", "rollback"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a b a b a b"),
            ("deploy", "a b"),
            ("config", "b b b"),
            ("deploy config", "a b b b"),
            ("rollback", "a b"),
            ("-config", "a a a"),
            ("-deploy", "a b a b"),
            ("rollback -config", "a"),
        ],
    );
}

/// A step that holds no operation is selected by its own tags. A run with
/// only such steps is no selection.
#[test]
fn a_step_without_an_operation_is_selected_by_its_own_tags() {
    // Five groups with `values` and a hook, and e.
    let bare = |line, name| shown(group(line, no_operation(line)), name);
    let p = program(sequence(
        0,
        vec![
            bare(1, "a"),
            bare(2, "b").tags(&["always"]),
            bare(3, "c").tags(&["config"]),
            bare(4, "d").tags(&["never", "rollback"]),
            op(5, "e").tags(&["patch"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a b c e"),
            ("patch", "b e"),
            ("patch config", "b c e"),
            ("patch rollback", "b d e"),
            ("-config", "a b e"),
            ("config", NOTHING),
            ("-patch", NOTHING),
        ],
    );
}

/// A step is entered for a selected step in it that holds no operation,
/// also if the operations beside it are left out.
#[test]
fn a_step_is_entered_for_a_step_without_an_operation() {
    // group, always: a
    //     @tags(config)
    //     group with values, always: b
    //     c
    // @tags(patch)
    // d
    let inner = shown(group(2, no_operation(3)), "b").tags(&["config"]);
    let p = program(sequence(
        0,
        vec![
            shown(group(1, sequence(0, vec![inner, op(4, "c")])), "a"),
            op(5, "d").tags(&["patch"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "b c a d"),
            ("patch", "d"),
            ("patch config", "b a d"),
            ("-config", "c a d"),
        ],
    );
}

/// The tags of its file count for a module without an operation, as they do
/// for an operation in a module.
#[test]
fn the_tags_of_a_file_select_a_module_without_an_operation() {
    let config = module(with_unit_tags(no_operation(11), &["config"]));
    let rollback = module(with_unit_tags(no_operation(12), &["never", "rollback"]));
    let p = program(sequence(
        0,
        vec![
            shown(call(1, &config), "a"),
            shown(call(2, &config), "b").tags(&["never", "deploy"]),
            shown(call(3, &rollback), "c"),
            op(4, "d").tags(&["patch"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a d"),
            ("patch", "d"),
            ("patch config", "a d"),
            ("patch deploy", "b d"),
            ("patch rollback", "c d"),
            ("-config", "d"),
        ],
    );
}

/// The operations of all cases decide for a `match` step. It is selected by
/// its own tags only if no case holds one.
#[test]
fn a_match_step_without_an_operation_is_selected_by_its_own_tags() {
    let choose = |other: Sequence| {
        let one = || lit(at(1), Value::int(1));
        let m = Match {
            pos: at(1),
            subject: one(),
            cases: vec![(one(), Arc::new(no_operation(2)))],
            otherwise: Some(Arc::new(other)),
            slot: Some(0),
        };
        // a, which reads the result of the step.
        let a = op(5, "a").tags(&["patch"]).read(read(5, 0, 0));
        program(sequence(1, vec![Row::of(Step::Match(m)), a]))
    };
    check(
        &choose(no_operation(3)),
        &[
            ("", "a"),
            ("-config", "a"),
            (
                "patch",
                "! at main.rcl:1:1, which it leaves out: it has no tag of --tags",
            ),
        ],
    );
    let on_request = op(4, "b").tags(&["never", "config"]);
    check(
        &choose(sequence(0, vec![on_request])),
        &[
            (
                "",
                "! at main.rcl:1:1, which it leaves out: it holds no operation of the run",
            ),
            ("patch config", "a"),
        ],
    );
}

#[test]
fn the_tags_of_a_file_mark_its_steps() {
    // lib.rcl:
    //     @unit.tags(never, rollback)
    //     a
    //     @tags(config)
    //     b
    let steps = sequence(0, vec![op(11, "a"), op(12, "b").tags(&["config"])]);
    let lib = module(with_unit_tags(steps, &["never", "rollback"]));
    let p = program(with_unit_tags(
        sequence(
            0,
            vec![call(1, &lib), call(2, &lib).tags(&["deploy"]), op(3, "c")],
        ),
        &["patch"],
    ));
    check(
        &p,
        &[
            ("", "c"),
            ("patch", "c"),
            ("deploy", NOTHING),
            ("rollback", "a b a b"),
            ("rollback -deploy", "a b"),
            ("rollback -patch", NOTHING),
            ("config", NOTHING),
        ],
    );
}

/// An operation that is a module is one operation: a tag inside its module
/// plays no part, and the copy holds the module of the program, by which
/// the engine finds the kept result of `once: session`.
#[test]
fn an_operation_that_is_a_module_is_selected_as_a_whole() {
    let steps = sequence(
        0,
        vec![op(11, "a").tags(&["config"]), op(12, "b").tags(&["never"])],
    );
    let facts = Arc::new(Module {
        operation: true,
        ..Module::clone(&module(steps))
    });
    let p = program(sequence(
        0,
        vec![
            op(1, "c"),
            call(2, &facts).tags(&["deploy"]),
            op(3, "d").tags(&["config"]),
        ],
    ));
    let selected = |words| {
        select(&p, &options(words), &Notified::Nothing)
            .unwrap()
            .unwrap()
    };
    let program = selected("deploy").program;
    let steps = &program.scenario.seq.steps;
    assert_eq!(steps.len(), 1);
    assert!(Arc::ptr_eq(&module_at(&program, 0), &facts));
    assert_eq!(selected("config").program.scenario.seq.steps.len(), 1);
}

fn module_at(p: &Program, index: usize) -> Arc<Module> {
    let Step::Invoke(inv) = &p.scenario.seq.steps[index] else {
        panic!("an invocation");
    };
    let Body::Module(module) = &inv.body else {
        panic!("a module");
    };
    Arc::clone(module)
}

/// Each of 60 modules invokes the next one twice, so 2^60 ways lead to the
/// last one. The pass copies each module once for each state that reaches
/// it, also when the output of each reads both invocations.
#[test]
fn a_module_is_copied_once_for_each_state() {
    let last = sequence(
        1,
        vec![
            op(10, "a").with(|inv| inv.slot(0)),
            op(11, "b").tags(&["config"]),
        ],
    );
    let mut lib = module(with_output(last, vec![output(12, 0, 0)], |_| Value::NULL));
    for _ in 0..60 {
        let twice = vec![
            call(20, &lib).tags(&["deploy"]).with(|inv| inv.slot(0)),
            call(21, &lib).with(|inv| inv.slot(1)),
        ];
        let reads = vec![output(22, 0, 0), output(23, 0, 1)];
        lib = module(with_output(sequence(2, twice), reads, |_| Value::NULL));
    }
    let p = program(sequence(0, vec![call(1, &lib), call(2, &lib)]));
    let run = select(&p, &options("config"), &Notified::Nothing)
        .unwrap()
        .unwrap();
    assert_eq!(run.left_out.len(), 1, "{:?}", run.left_out);
    assert!(Arc::ptr_eq(
        &module_at(&run.program, 0),
        &module_at(&run.program, 1)
    ));
    let mut depth = 0;
    let mut module = module_at(&run.program, 0);
    while let [Step::Invoke(first), Step::Invoke(second)] = &module.seq.steps[..] {
        let (Body::Module(a), Body::Module(b)) = (&first.body, &second.body) else {
            panic!("two invocations of a module");
        };
        // Neither tag is asked for or skipped, so both have one state.
        assert!(Arc::ptr_eq(a, b));
        assert!(module.seq.output.is_none(), "it reads the step a");
        let next = Arc::clone(a);
        module = next;
        depth += 1;
    }
    assert_eq!((depth, module.seq.steps.len()), (60, 1));
}

#[test]
fn a_run_without_a_selection_makes_no_copy() {
    let steps = |tags: &[&str]| sequence(0, vec![op(1, "a").tags(tags)]);
    let names = |names: &[&str]| {
        let mut seq = steps(&[]);
        seq.sel.as_mut().unwrap().program = Some(ProgramTags {
            names: names.iter().map(|&n| n.to_owned()).collect(),
            start: Vec::new(),
            pass: tags::pass,
        });
        common::program(seq)
    };
    let none = TagOptions::default();
    let without = common::program(Sequence::new(0, vec![op(1, "a").step]));
    assert!(matches!(
        select(&without, &none, &Notified::Nothing),
        Ok(None)
    ));
    assert!(matches!(
        select(&names(&["patch"]), &none, &Notified::Nothing),
        Ok(None)
    ));
    // A list with `never` leaves its step out of a run without options.
    assert!(matches!(
        select(&names(&["never"]), &none, &Notified::Nothing),
        Ok(Some(_))
    ));
    check(
        &without,
        &[(
            "patch",
            "! the option --tags names the tag patch, and the program has no tags",
        )],
    );
    // Every step is on request: the run performs nothing and succeeds.
    check(
        &program(steps(&["never"])),
        &[("", ""), ("-never", NOTHING)],
    );
}

#[test]
fn handlers_and_hooks_follow_their_step() {
    // handler unused: x
    // handler restart: r
    // handler reload:  s, notify: restart
    // group:
    //     handler inner: i
    //     @tags(config)
    //     a, notify: [reload, inner], always: h
    //     @tags(patch)
    //     b, notify: inner
    // @tags(deploy)
    // c
    let hook = |name| Arc::new(sequence(0, vec![op(20, name)]));
    let a =
        notifies(op(5, "a").tags(&["config"]), 1, 2).with(|inv| inv.notify(0, 0).always(hook("h")));
    let b = notifies(op(6, "b").tags(&["patch"]), 0, 0);
    let body = sequence(0, vec![a, b]).handler("inner", at(21), hook("i"));
    let reload = Arc::new(sequence(0, vec![notifies(op(22, "s"), 1, 1)]));
    let p = program(
        sequence(0, vec![group(4, body), op(7, "c").tags(&["deploy"])])
            .handler("unused", at(23), hook("x"))
            .handler("restart", at(24), hook("r"))
            .handler("reload", at(25), reload),
    );
    check(
        &p,
        &[
            ("", "a h b i c s r"),
            ("config", "a h i s r"),
            ("patch", "b i"),
            ("deploy", "c"),
            ("-config", "b i c"),
        ],
    );
}

#[test]
fn a_read_of_a_step_that_is_left_out_is_refused() {
    // @tags(config)
    // a as x                          1
    // values: v: x.changed            2
    // values: w: v                    3
    // @tags(patch)
    // b when w                        4
    // @tags(deploy)
    // c when x.changed                5
    // @tags(rollback)
    // d                               6
    let named = |row: Row| row.with(|inv| inv.slot(0));
    let changed = |f: &Frame<'_>| common::get(f.get(0, 0), "changed").clone();
    let p = program(sequence(
        3,
        vec![
            named(op(1, "a").tags(&["config"])),
            value(2, 1, changed).read(read(2, 0, 0)),
            value(3, 2, |f| f.get(0, 1).clone()).read(read(3, 0, 1)),
            op(4, "b").tags(&["patch"]).read(read(4, 0, 2)),
            op(5, "c").tags(&["deploy"]).read(read(5, 0, 0)),
            op(6, "d").tags(&["rollback"]),
        ],
    ));
    check(
        &p,
        &[
            ("", "a b c d"),
            ("config patch", "a b"),
            // The position is where the chain of reads starts.
            (
                "patch",
                "! main.rcl:4:1: RCL2012: the run reads the result of the step at main.rcl:1:1, \
                 which it leaves out: it has no tag of --tags",
            ),
            ("deploy", "! main.rcl:5:1: RCL2012"),
            // The first position is reported.
            ("deploy patch", "! main.rcl:4:1: RCL2012"),
            (
                "-config",
                "! main.rcl:4:1: RCL2012: the run reads the result of the step at main.rcl:1:1, \
                 which it leaves out: it has a tag of --skip-tags",
            ),
            // No step of the run reads the two values.
            ("rollback", "d"),
        ],
    );
}

/// The reads of a hook, of a handler and of a handler that a handler
/// notifies are those of the step that they follow.
#[test]
fn a_hook_and_a_handler_read_for_their_step() {
    let reads = |line, name| Arc::new(sequence(0, vec![op(line, name).read(read(line, 1, 0))]));
    let first = || op(1, "a").tags(&["config"]).with(|inv| inv.slot(0));
    let second = Arc::new(sequence(0, vec![notifies(op(11, "s"), 1, 0)]));
    let p = program(
        sequence(
            1,
            vec![
                first(),
                op(2, "b")
                    .tags(&["patch"])
                    .with(|inv| inv.on_failure(reads(12, "h"))),
                notifies(op(3, "c").tags(&["deploy"]), 0, 1),
                op(4, "d").tags(&["rollback"]),
            ],
        )
        .handler("restart", at(9), reads(10, "r"))
        .handler("reload", at(8), second),
    );
    check(
        &p,
        &[
            ("patch", "! main.rcl:12:1: RCL2012"),
            ("deploy", "! main.rcl:10:1: RCL2012"),
            ("rollback", "d"),
            ("config deploy", "a c s r"),
        ],
    );
    // With --run-handlers every handler of an entered sequence reads.
    let error = |words| {
        select(&p, &options(words), &Notified::All)
            .err()
            .unwrap_or_default()
    };
    assert!(error("rollback").contains("main.rcl:10:1: RCL2012"));
    // The handlers of a group that the run does not enter do not.
    let outer = Arc::new(sequence(0, vec![op(10, "r").read(read(10, 2, 0))]));
    let body = sequence(0, vec![op(6, "e").tags(&["deploy"])]).handler("r", at(9), outer);
    let p = program(sequence(
        1,
        vec![first(), group(5, body), op(7, "f").tags(&["patch"])],
    ));
    assert!(select(&p, &options("patch"), &Notified::All).is_ok());
    assert!(select(&p, &options("deploy"), &Notified::Nothing).is_ok());
    assert!(select(&p, &options("deploy"), &Notified::All).is_err());
}

/// A read of the output of a group, of a `match` step and of a module goes
/// on to what that output reads.
#[test]
fn a_read_of_an_output_goes_on_to_what_the_output_reads() {
    let named = |row: Row| row.with(|inv| inv.slot(0));
    // a as x; b; output: x.text
    let inner = || {
        let steps = vec![
            named(op(11, "a").tags(&["config"])),
            op(12, "b").tags(&["patch"]),
        ];
        with_output(sequence(1, steps), vec![output(13, 0, 0)], |f| {
            common::get(f.get(0, 0), "text").clone()
        })
    };
    let choice = Row::of(Step::Match(Match {
        pos: at(1),
        subject: lit(at(1), Value::int(1)),
        cases: vec![(lit(at(1), Value::int(1)), Arc::new(inner()))],
        otherwise: None,
        slot: Some(0),
    }));
    let owners = [
        named(group(1, inner())),
        choice,
        named(call(1, &module(inner()))),
    ];
    for owner in owners {
        let p = program(sequence(
            1,
            vec![
                owner,
                // c when owner.changed
                op(2, "c").tags(&["patch"]).read(read(2, 0, 0)),
                // d owner.output
                op(3, "d").tags(&["deploy", "patch"]).read(output(3, 0, 0)),
            ],
        ));
        check(
            &p,
            &[
                ("", "a b c d"),
                ("patch -deploy", "b c"),
                (
                    "patch",
                    "! main.rcl:3:1: RCL2012: the run reads the result of the step at main.rcl:11:1",
                ),
                (
                    "deploy",
                    "! at main.rcl:1:1, which it leaves out: it has no tag of --tags",
                ),
                ("config patch", "a b c d"),
            ],
        );
    }
}

/// What no step of the run reads is left alone: a value, also between two
/// batches of a group with `concurrency`, and an output.
#[test]
fn what_reads_a_step_that_is_left_out_is_not_evaluated() {
    // group as g:
    //     concurrency: 2
    //     @tags(config)
    //     a as x
    //     @tags(patch)
    //     b
    //     values: v: x.text
    //     @tags(patch)
    //     c
    //     output: v
    // output: g.output
    let body = sequence(
        2,
        vec![
            op(2, "a").tags(&["config"]).with(|inv| inv.slot(0)),
            op(3, "b").tags(&["patch"]),
            never_evaluated(4, 1).read(output(4, 0, 0)),
            op(5, "c").tags(&["patch"]),
        ],
    );
    let body = with_output(body, vec![read(6, 0, 2)], |_| panic!("the output"));
    let steps = sequence(
        1,
        vec![group(1, body).with(|inv| inv.slot(0).concurrency(lit(at(1), Value::int(2))))],
    );
    let p = program(with_output(steps, vec![output(7, 0, 0)], |_| {
        panic!("the output of the scenario")
    }));
    let run = select(&p, &options("patch"), &Notified::Nothing)
        .unwrap()
        .unwrap();
    let warning = "the run writes no output: the output reads the result of the step at main.rcl:2:1, \
                   which the run leaves out";
    assert_eq!(run.warning.as_deref(), Some(warning));
    let (result, events) = execute(&run.program);
    assert_eq!((result.status, result.output), (RunStatus::Success, None));
    // The value still separates the two batches: c starts after b ended.
    assert!(result.duration >= 2 * SECOND, "{events:#?}");
    assert_eq!(calls(&events), ["ping b", "ping c"]);
}

#[test]
fn a_result_of_an_entered_step_counts_what_ran() {
    let body = sequence(
        0,
        vec![
            op(2, "a")
                .tags(&["config"])
                .with(|inv| inv.arg("changed", lit(at(2), Value::TRUE)).unwrap()),
            op(3, "b").tags(&["patch"]),
        ],
    );
    let steps = sequence(1, vec![group(1, body).with(|inv| inv.slot(0))]);
    let p = program(with_output(steps, vec![read(4, 0, 0)], |f| {
        common::get(f.get(0, 0), "changed").clone()
    }));
    let run = |words: &str| -> RunResult {
        execute(
            &select(&p, &options(words), &Notified::Nothing)
                .unwrap()
                .unwrap()
                .program,
        )
        .0
    };
    assert_eq!(run("patch").output, Some(Value::FALSE));
    assert_eq!(run("config").output, Some(Value::TRUE));
}

/// The guard, the title and the collection of an entered step are its own
/// reads, and the binding of a session is read by the step that uses the
/// session, also through `via`, `on` and `using`.
#[test]
fn a_session_reads_for_the_step_that_uses_it() {
    let row = |index| SessionAddr::Row { outward: 0, index };
    // session first: sudo, user: x.text     at 2
    // session second: sudo via first        at 3
    // session third: sudo                   at 4
    let sessions = |mut seq: Sequence| {
        let session = |name| SessionRow::new(SessionKind::Managed, name, Some(&SUDO));
        seq.sessions = vec![
            session("first"),
            session("second").via(row(0)),
            session("third"),
        ];
        seq
    };
    let binding = |line, row| {
        let args = vec![(0, Expr::new(at(line), |_, _| panic!("the setting")))];
        Row::of(Step::Session(Binding {
            row,
            pos: at(line),
            args,
        }))
    };
    let bindings = |reads: Read| vec![binding(2, 0).read(reads), binding(3, 1), binding(4, 2)];
    let x = || op(1, "a").tags(&["config"]).with(|inv| inv.slot(0));
    let used = |line, addr| op(line, "b").tags(&["patch"]).with(|inv| inv.target(addr));
    let lib = module(sequence(0, vec![op(20, "c")]));
    let users: Vec<Row> = vec![
        used(6, row(0)),
        used(6, row(1)),
        call(6, &lib).tags(&["patch"]).with(|inv| inv.using(row(1))),
        group(6, sequence(0, vec![op(7, "d").tags(&["patch"])])).with(|inv| inv.on(row(0))),
    ];
    for user in users {
        // The steps are those of a group, whose sessions read a step of the
        // file.
        let mut rows = bindings(output(2, 1, 0));
        rows.push(user);
        rows.push(op(8, "e").tags(&["deploy"]));
        rows.push(used(9, row(2)).tags(&["rollback"]));
        let p = program(sequence(
            1,
            vec![x(), group(5, sessions(sequence(0, rows)))],
        ));
        let error = select(&p, &options("patch"), &Notified::Nothing)
            .err()
            .unwrap();
        // The chain of reads starts in the setting.
        assert!(
            error.starts_with("main.rcl:2:1: RCL2012") && error.contains("main.rcl:1:1, "),
            "{error}"
        );
        assert!(select(&p, &options("rollback"), &Notified::Nothing).is_ok());
        // No step of the run uses the session: its settings stay unbound.
        let run = select(&p, &options("deploy"), &Notified::Nothing)
            .unwrap()
            .unwrap();
        let Step::Invoke(inv) = &run.program.scenario.seq.steps[0] else {
            panic!("the group");
        };
        let Body::Group(seq) = &inv.body else {
            panic!("the group");
        };
        let bound: Vec<usize> = seq
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Session(b) => Some(b.args.len()),
                _ => None,
            })
            .collect();
        assert_eq!(bound, [0, 1, 1]);
        assert_eq!((seq.sessions.len(), seq.steps.len()), (3, 4));
    }
    // `on` of a group names a session of the group itself.
    let mut rows = bindings(output(2, 1, 0));
    rows.push(op(7, "b").tags(&["patch"]));
    let body = sessions(sequence(0, rows));
    let p = program(sequence(
        1,
        vec![x(), group(5, body).with(|inv| inv.on(SessionAddr::Own(1)))],
    ));
    let error = select(&p, &options("patch"), &Notified::Nothing)
        .err()
        .unwrap();
    assert!(error.starts_with("main.rcl:2:1: RCL2012"), "{error}");
}

/// The settings of the sessions at the top of a module belong to the binding
/// of its invocation. A value does not move into the binding when the step
/// before it is left out, so `allowFail` of the invocation covers it.
#[test]
fn a_value_after_a_step_that_is_left_out_stays_in_its_module() {
    // session root: sudo          (in the second program)
    // @tags(config)
    // a
    // values: x: 9223372036854775807 + 1
    // @tags(patch)
    // b
    for with_session in [false, true] {
        let overflow = Expr::new(at(12), |_, _| {
            ops::int_add(at(12), &Value::int(i64::MAX), &Value::int(1)).map_err(Stop::from)
        });
        let mut rows = vec![
            op(11, "a").tags(&["config"]),
            Row::of(Step::Value {
                slot: 0,
                expr: overflow,
            }),
            op(13, "b").tags(&["patch"]),
        ];
        let mut sessions = Vec::new();
        if with_session {
            sessions.push(SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)));
            let binding = Binding {
                row: 0,
                pos: at(10),
                args: Vec::new(),
            };
            rows.insert(0, Row::of(Step::Session(binding)));
        }
        let mut steps = sequence(1, rows);
        steps.sessions = sessions;
        let allowed = lit(at(1), Value::TRUE);
        let p = program(sequence(
            0,
            vec![
                call(1, &module(steps)).with(|inv| inv.policy(Policy::AllowFail, allowed)),
                op(2, "c").tags(&["patch"]),
            ],
        ));
        check(&p, &[("", "a c"), ("patch", "c")]);
    }
}

/// The list of the steps that are left out names the outermost one, with
/// the tags of its directive and the reason.
#[test]
fn the_steps_that_are_left_out_are_listed_with_the_reason() {
    let body = sequence(0, vec![op(5, "d"), op(6, "e").tags(&["config"])]);
    let empty = sequence(0, vec![op(8, "f").tags(&["never"])]);
    let p = program(sequence(
        0,
        vec![
            op(1, "a").tags(&["patch", "config"]),
            op(2, "b").tags(&["never", "rollback"]),
            op(3, "c"),
            group(4, body),
            group(7, empty).tags(&["patch"]),
            op(9, "g").tags(&["patch"]),
            group(10, no_operation(11)),
        ],
    ));
    let run = select(&p, &options("patch -config"), &Notified::Nothing)
        .unwrap()
        .unwrap();
    let left_out = |line, tags: &[&str], why| LeftOut {
        pos: at(line),
        tags: tags.iter().map(|&t| t.to_owned()).collect(),
        why,
    };
    let want = [
        left_out(1, &["patch", "config"], Why::Skipped),
        left_out(2, &["never", "rollback"], Why::OnRequest),
        left_out(3, &[], Why::NotNamed),
        left_out(4, &[], Why::NotNamed),
        left_out(7, &["patch"], Why::Empty),
        left_out(10, &[], Why::NotNamed),
    ];
    assert_eq!(run.left_out, want);
}

/// A program that a tool writes around an entry scenario: its steps are
/// outside the selection, which starts at the module of `select`.
#[test]
fn the_selection_starts_at_the_entry_scenario() {
    // The entry scenario:
    //     @tags(config)
    //     a as x
    //     @tags(patch)
    //     b
    //     output: x.text
    let entry = sequence(
        1,
        vec![
            op(11, "a").tags(&["config"]).with(|inv| inv.slot(0)),
            op(12, "b").tags(&["patch"]),
        ],
    );
    let entry = module(with_output(entry, vec![output(13, 0, 0)], |f| {
        common::get(f.get(0, 0), "text").clone()
    }));
    // The wrapper:
    //     check
    //     group as ran:
    //         entry as done
    //         output: done.output
    //     end
    //     output: ran.output
    let body = sequence(1, vec![call(3, &entry).with(|inv| inv.slot(0))]);
    let body = with_output(body, vec![output(4, 0, 0)], |f| {
        common::get(f.get(0, 0), "output").clone()
    });
    let steps = sequence(
        1,
        vec![
            op(1, "check"),
            group(2, body).with(|inv| inv.slot(0)),
            op(5, "end"),
        ],
    );
    let steps = with_output(steps, vec![output(6, 0, 1)], |f| {
        common::get(f.get(0, 0), "output").clone()
    });
    let p = program_from(steps, vec![entry]);
    check(
        &p,
        &[
            ("", "check a b end"),
            ("patch", "check b end"),
            ("config", "check a end"),
            ("deploy", NOTHING),
        ],
    );
    let output = |words: &str| {
        let run = select(&p, &options(words), &Notified::Nothing).unwrap();
        execute(run.as_ref().map_or(&p, |r| &r.program)).0.output
    };
    assert_eq!(output("config"), Some(Value::str("a")));
    assert_eq!(output("patch"), None);
}

/// Each play of a playbook is a module of its own, and the tags select in
/// all of them (inventory.md, section 8.4).
#[test]
fn the_selection_starts_at_each_play() {
    // The plays: @tags(config) before a, and @tags(patch) before b; then c.
    let web = module(sequence(0, vec![op(11, "a").tags(&["config"])]));
    let db = sequence(0, vec![op(12, "b").tags(&["patch"]), op(13, "c")]);
    let db = module(db);
    // The wrapper: check; web; db; end.
    let steps = vec![op(1, "check"), call(2, &web), call(3, &db), op(4, "end")];
    let p = program_from(sequence(0, steps), vec![web, db]);
    check(
        &p,
        &[
            ("", "check a b c end"),
            ("config", "check a end"),
            ("patch", "check b end"),
            ("-config", "check b c end"),
            ("deploy", NOTHING),
        ],
    );
}

/// The invocation of the entry scenario is outside the selection, so it has
/// a result also if the run performs no step of the scenario.
#[test]
fn an_entry_scenario_without_a_step_of_the_run_has_a_result() {
    // The entry scenario: @tags(never, rollback) before a.
    let entry = module(sequence(0, vec![op(11, "a").tags(&["never", "rollback"])]));
    // The wrapper: entry as done; end, which reads done.
    let steps = vec![
        call(1, &entry).with(|inv| inv.slot(0)),
        op(2, "end").read(read(2, 0, 0)),
    ];
    let p = program_from(sequence(1, steps), vec![entry]);
    check(&p, &[("", "end"), ("rollback", "a end")]);
}

/// Panics when the program asks for a secret.
struct NoSecret;

impl Outside for NoSecret {
    fn var(&self, _: &str) -> Option<OsString> {
        panic!("a secret is asked for")
    }
    fn file(&self, _: &str) -> std::io::Result<Wiped> {
        panic!("a secret is asked for")
    }
    fn fd(&self, _: i32) -> std::io::Result<Wiped> {
        panic!("a secret is asked for")
    }
    fn prompt(&self, _: &str) -> Option<std::io::Result<Wiped>> {
        panic!("a secret is asked for")
    }
}

/// A program with the secret `token`, whose steps the options below select.
fn with_secret() -> Program {
    // @tags(config)
    // a as x
    // @tags(patch)
    // b when x.changed
    // @tags(deploy)
    // c
    // output: x.text
    let steps = sequence(
        2,
        vec![
            op(1, "a").tags(&["config"]).with(|inv| inv.slot(1)),
            op(2, "b").tags(&["patch"]).read(read(2, 0, 0)),
            op(3, "c").tags(&["deploy"]),
        ],
    );
    let p = program(with_output(steps, vec![output(4, 0, 0)], |f| {
        common::get(f.get(0, 1), "text").clone()
    }));
    Program {
        scenario: Scenario {
            params: vec![Param::secret("token", 0)],
            ..p.scenario
        },
        ..p
    }
}

/// Runs [`with_secret`] as a program of cases, which writes a record into
/// the directory of `--history`.
fn run_case(argv: &[String], outside: &dyn Outside) -> (i32, String, String) {
    let params = || vec![Parameter::secret("token", Type::parse("string").unwrap())];
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = case::run_with(
        "cases",
        1,
        &|_| (Sources::default(), with_secret(), params()),
        &argv,
        &mut &br#"{"case": 0, "args": {}}"#[..],
        &Scripted::new("local", Vec::new()),
        outside,
        &mut stdout,
        &mut stderr,
        Style::default(),
    );
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (status, text(stdout), text(stderr))
}

/// Nothing happens before a refusal: no secret is asked for, no record is
/// written and no event is reported.
#[test]
fn a_selection_that_cannot_run_ends_the_program_before_the_run() {
    let dir = std::env::temp_dir().join(format!("rcl-tags-{}", std::process::id()));
    let history = format!("--history={}", dir.display());
    let rows = [
        (
            "--tags=patch",
            "cases: main.rcl:2:1: RCL2012: the run reads the result of the step at main.rcl:1:1",
        ),
        ("--tags=pach", "cases: the option --tags names the tag pach"),
        (
            "--tags=always",
            "cases: --tags and --skip-tags select no operation\n",
        ),
        ("--tags=patch,", "the option --tags takes tags with commas"),
    ];
    for (option, want) in rows {
        let argv = [
            "--events=json".to_owned(),
            history.clone(),
            option.to_owned(),
        ];
        let (status, stdout, stderr) = run_case(&argv, &NoSecret);
        assert_eq!((status, &*stdout), (exit::USAGE, ""), "{option}: {stderr}");
        assert!(stderr.contains(want), "{option}: {stderr}");
        assert!(!stderr.contains("\"event\""), "{option}: {stderr}");
        assert!(!dir.exists(), "{option}");
    }
    let argv = ["--runcil:check", "--events=json", &history].map(str::to_owned);
    assert_eq!(
        run_case(&argv, &NoSecret),
        (exit::SUCCESS, String::new(), String::new())
    );
    assert!(!dir.exists());
    let (status, stdout, stderr) = run_case(&["--list-tags".to_owned()], &NoSecret);
    assert_eq!((status, &*stderr), (exit::SUCCESS, ""));
    assert_eq!(stdout, "always\nconfig\ndeploy\nnever\npatch\nrollback\n");
}

/// The option with which `runcil run` checks the command line of a program.
#[test]
fn a_check_of_the_command_line_opens_no_session() {
    let opened = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&opened);
    // The setting fails, so no `sudo` of this machine starts.
    let user = Expr::new(at(1), move |_, _| {
        count.fetch_add(1, Ordering::Relaxed);
        let error = EvalError::new(Code(4001), Pos(1), "no user".to_owned());
        Err(Stop::Error(error))
    });
    // session root: sudo, user: error
    // exec ["true"], target: root
    let cmd = Value::list(vec![Value::str("true")]);
    let exec = Invocation::new(&EXEC, at(2))
        .arg("cmd", lit(at(2), cmd))
        .unwrap();
    let mut steps = sequence(
        0,
        vec![
            Row::of(Step::Session(Binding {
                row: 0,
                pos: at(1),
                args: vec![(0, user)],
            })),
            Row::of(Step::Invoke(exec.target(SessionAddr::Row {
                outward: 0,
                index: 0,
            }))),
        ],
    );
    steps.sessions = vec![SessionRow::new(SessionKind::Managed, "root", Some(&SUDO))];
    let p = program(steps);
    let run = |argv: &[&str]| {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let status = run_with(
            "site",
            &p,
            &[],
            &argv,
            &Scripted::new("local", Vec::new()),
            &NoSecret,
            &mut stdout,
            &mut stderr,
            Style::default(),
        );
        (
            status,
            String::from_utf8([stdout, stderr].concat()).unwrap(),
        )
    };
    assert_eq!(run(&["--runcil:check"]), (exit::SUCCESS, String::new()));
    assert_eq!(opened.load(Ordering::Relaxed), 0);
    // The same program without the option gets as far as the session.
    let (status, text) = run(&[]);
    assert_eq!(status, exit::FAILED, "{text}");
    assert_eq!(opened.load(Ordering::Relaxed), 1, "{text}");
}

/// The secret of a run.
struct Token;

impl Outside for Token {
    fn var(&self, name: &str) -> Option<OsString> {
        (name == "RUNCIL_SECRET_token").then(|| "s3cret".into())
    }
    fn file(&self, path: &str) -> std::io::Result<Wiped> {
        System::default().file(path)
    }
    fn fd(&self, fd: i32) -> std::io::Result<Wiped> {
        System::default().fd(fd)
    }
    fn prompt(&self, _: &str) -> Option<std::io::Result<Wiped>> {
        None
    }
}

/// The record and the event `end` name the selection, each tag once and in
/// the order of the bytes. An output that is not written gives a warning.
#[test]
fn a_run_reports_its_selection() {
    let dir = std::env::temp_dir().join(format!("rcl-tags-record-{}", std::process::id()));
    let argv = [
        "--events=json".to_owned(),
        format!("--history={}", dir.display()),
        "--tags=patch,deploy".to_owned(),
        "--skip-tags=rollback,patch,rollback".to_owned(),
        "--tags=deploy".to_owned(),
    ];
    let (status, stdout, stderr) = run_case(&argv, &Token);
    assert_eq!((status, &*stdout), (exit::SUCCESS, ""), "{stderr}");
    let fields = r#""tags":["deploy","patch"],"skipTags":["patch","rollback"]"#;
    let lines: Vec<&str> = stderr.lines().collect();
    let end = lines.last().unwrap();
    assert!(
        end.contains(r#""event":"end""#) && end.contains(fields),
        "{end}"
    );
    let warning = "the run writes no output: the output reads the result of the step at \
                   main.rcl:1:1, which the run leaves out";
    assert!(lines[0].contains(warning), "{stderr}");
    let files: Vec<_> = fs::read_dir(&dir).unwrap().collect();
    assert_eq!(files.len(), 1);
    let record = fs::read_to_string(files[0].as_ref().unwrap().path()).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let start = record.lines().next().unwrap();
    let want = format!(r#""args":{{}},{fields},"user":"#);
    assert!(start.contains(&want), "{start}");
}

#[test]
fn the_report_of_a_dry_run_names_its_selection() {
    let p = program(sequence(0, vec![op(1, "a").tags(&["patch"]), op(2, "b")]));
    let rows = [
        (&["--dry-run"][..], ""),
        (
            &["--dry-run", "--tags=patch,config"],
            "Selection: --tags=config,patch\n",
        ),
        (
            &["--dry-run", "--tags=patch", "--skip-tags=config"],
            "Selection: --tags=patch --skip-tags=config\n",
        ),
    ];
    for (argv, first) in rows {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let status = run_with(
            "site",
            &p,
            &[],
            &argv,
            &Scripted::new("local", Vec::new()),
            &System::default(),
            &mut stdout,
            &mut stderr,
            Style::default(),
        );
        let stdout = String::from_utf8(stdout).unwrap();
        assert_eq!(status, exit::SUCCESS, "{argv:?}");
        let rest = stdout.strip_prefix(first).expect(first);
        assert!(!rest.contains("Selection"), "{argv:?}: {stdout}");
        assert!(
            rest.starts_with("planned main.rcl:1:1"),
            "{argv:?}: {stdout}"
        );
    }
}

/// Of reads in several files, the one whose file comes first is reported.
#[test]
fn the_first_read_is_that_of_the_first_file() {
    let lib = |line| {
        let steps = vec![
            op(line, "x").tags(&["config"]).with(|inv| inv.slot(0)),
            op(line + 1, "y").read(read(line + 1, 0, 0)),
        ];
        module(sequence(1, steps))
    };
    let mut p = program(sequence(0, vec![call(1, &lib(2)), call(1, &lib(5))]));
    let place = |file: &str, line| Position::new(file, line, 1);
    p.positions = vec![
        place("main.rcl", 1),
        place("b.rcl", 1),
        place("b.rcl", 2),
        place("b.rcl", 3),
        place("a.rcl", 8),
        place("a.rcl", 9),
    ];
    let error = select(&p, &options("-config"), &Notified::Nothing)
        .err()
        .unwrap();
    assert!(error.starts_with("a.rcl:9:1: RCL2012"), "{error}");
}

//! Repeated steps and steps of a group at the same time (execution.md,
//! sections 5 and 6.1), driven by step tables that the tests build by
//! hand. The rows follow the run cases of conformance/run/execution.yaml.
//! A virtual clock makes the time of steps that run at the same time
//! visible.

mod common;

use std::sync::Arc;

use common::*;
use rcl_rt::Pos;
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    ELEMENT_SLOT, Env, Expr, FIRST_SLOT, Invocation, Module, Param, Policy, Program, RunResult,
    Sequence, Settings, Step, run,
};
use rcl_rt::event::RunStatus;
use rcl_rt::event::json::Json;
use rcl_rt::host::scripted::Scripted;
use rcl_rt::value::Value;

/// The error of a failed run, as `RCL5101 main.rcl:3:1`.
fn error(result: &RunResult) -> String {
    let e = result.error.as_ref().expect("an error");
    format!("{} {}", e.code, e.at.as_ref().expect("a position"))
}

/// A scenario whose output is the result of its one step.
fn kept(step: Invocation) -> Program {
    program(seq(1, vec![step.slot(0)]).output(var(at(30), 0, 0)))
}

/// `ping element` of a repeated operation, at once.
fn ping_element(pos: Pos) -> Invocation {
    ping_each(pos, 0, |_| 0, |_| false)
}

fn statuses(r: &Value) -> Vec<String> {
    get(r, "iterations")
        .as_list()
        .unwrap()
        .iter()
        .map(|i| text(get(i, "status")))
        .collect()
}

/// Whether a ping whose name holds `name` started at `secs` seconds.
fn started_at(events: &[String], secs: i64, name: &str) -> bool {
    events.iter().any(|e| {
        e.starts_with(&format!("{secs}s started ping")) && e.contains(&format!("name=\"{name}\""))
    })
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

#[test]
fn each_with_an_index() {
    // message "$(index + 1): $server":
    //     each: index, server in servers
    let name = Expr::new(at(1), |_, f| {
        let index = f.get(0, FIRST_SLOT).as_int().unwrap();
        let server = f.get(0, ELEMENT_SLOT).as_str().unwrap();
        Ok(Value::str(&format!("{}: {server}", index + 1)))
    });
    let step = Invocation::new(&PING, at(1))
        .arg("name", name)
        .unwrap()
        .each(lit(at(2), strs(&["a", "b"])));
    let (result, events) = execute(&program(seq(0, vec![step])));
    assert_eq!(result.status, RunStatus::Success);
    assert_eq!(
        events,
        [
            r#"0s started ping main.rcl:1:1 #0 [name="1: a"]"#,
            "0s finished ping main.rcl:1:1 #0 success",
            r#"0s started ping main.rcl:1:1 #1 [name="2: b"]"#,
            "0s finished ping main.rcl:1:1 #1 success",
        ]
    );
}

#[test]
fn a_guard_for_every_element() {
    // exec ["ping", s] as probes:
    //     each: s in servers
    //     when: s != "skip"
    //     output: trim(result.stdout)
    let guard = Expr::new(at(3), |_, f| {
        Ok(Value::bool(f.get(0, ELEMENT_SLOT).as_str() != Some("skip")))
    });
    let step = ping_element(at(1))
        .each(lit(at(2), strs(&["a", "skip", "b"])))
        .guard(guard)
        .output(result_field(at(4), "text"));
    let (result, events) = execute(&kept(step));
    assert_eq!(calls(&events), ["ping a", "ping b"]);
    assert!(
        events.contains(&"0s finished ping main.rcl:1:1 #1 skipped".to_owned()),
        "{events:#?}"
    );
    let r = result.output.expect("an output");
    assert_eq!(text(get(&r, "status")), r#""success""#);
    assert_eq!(text(get(&r, "items")), r#"["a","b"]"#);
    assert_eq!(
        statuses(&r),
        [r#""success""#, r#""skipped""#, r#""success""#]
    );
}

#[test]
fn a_failed_iteration_ends_the_step() {
    // exec ["ping", s]:
    //     each: s in servers
    //
    // message "after"
    let step = ping_each(at(3), 0, |_| 0, |s| s == "b").each(lit(at(4), strs(&["a", "b", "c"])));
    let after = ping(at(6), lit(at(6), Value::str("after")), 0, false);
    let (result, events) = execute(&program(seq(0, vec![step, after])));
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(error(&result), "RCL5101 main.rcl:3:1");
    assert_eq!(calls(&events), ["ping a", "ping b"]);
}

#[test]
fn tolerated_failures_of_iterations() {
    // exec ["ping", s] as probes:
    //     each: s in servers
    //     output: s
    //     policy:
    //         allowFail: true
    let step = ping_each(at(1), 0, |_| 0, |s| s == "b")
        .each(lit(at(2), strs(&["a", "b", "c"])))
        .output(element(at(3)))
        .policy(Policy::AllowFail, lit(at(5), Value::TRUE));
    let (result, events) = execute(&kept(step));
    assert_eq!(calls(&events), ["ping a", "ping b", "ping c"]);
    let r = result.output.expect("an output");
    assert_eq!(text(get(&r, "status")), r#""success""#);
    assert_eq!(text(get(&r, "items")), r#"["a","c"]"#);
    assert_eq!(
        statuses(&r),
        [r#""success""#, r#""failed""#, r#""success""#]
    );
    assert_eq!(text(get(&r, "attempts")), "3");
}

#[test]
fn a_map_in_ascending_order_of_its_keys() {
    // message "$name=$port" as m:
    //     each: name, port in ports
    let ports = Value::map(vec![
        (Value::str("web"), Value::int(80)),
        (Value::str("api"), Value::int(81)),
    ])
    .unwrap();
    let name = Expr::new(at(1), |_, f| {
        let name = f.get(0, FIRST_SLOT).as_str().unwrap();
        let port = f.get(0, ELEMENT_SLOT).as_int().unwrap();
        Ok(Value::str(&format!("{name}={port}")))
    });
    let step = Invocation::new(&PING, at(1))
        .arg("name", name)
        .unwrap()
        .each(lit(at(2), ports));
    let (result, events) = execute(&kept(step));
    assert_eq!(calls(&events), ["ping api=81", "ping web=80"]);
    assert!(events[0].contains(" #0:api "), "{events:#?}");
    assert!(events[2].contains(" #1:web "), "{events:#?}");
    assert_eq!(text(get(&result.output.unwrap(), "status")), r#""success""#);
}

/// A step names the iterations, the groups, the modules and the hooks
/// around it, so that its events can be paired when several iterations run
/// at the same time (events.md, section 2).
#[test]
fn the_path_of_a_step() {
    // group "Deploy":
    //     each: name, port in ports
    //     concurrency: 2
    //     steps:
    //         deploy "$name $h":
    //             each: h in ["a", "b"]
    //             always: ping "$name $h"
    //
    // The text of a copy: `h` is in the frame of the step deploy, which is
    // `up` frames above, and `name` in the one of the group, two above that.
    let copy = |line, up| {
        Expr::new(at(line), move |_, f| {
            let h = f.get(up, ELEMENT_SLOT).as_str().unwrap();
            let name = f.get(up + 2, FIRST_SLOT).as_str().unwrap();
            Ok(Value::str(&format!("{name} {h}")))
        })
    };
    let module = Arc::new(Module {
        name: "deploy".into(),
        file: "deploy.rcl".into(),
        params: vec![Param::new("copy", 0)],
        seq: Arc::new(seq(1, vec![ping(at(20), var(at(20), 1, 0), 1, false)])),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    });
    let hook = ping(at(7), copy(7, 2), 1, false);
    let deploy = Invocation::module(module, at(5))
        .arg("copy", copy(5, 0))
        .unwrap()
        .each(lit(at(6), strs(&["a", "b"])))
        .always(Arc::new(seq(0, vec![hook])));
    let ports = vec![
        (Value::str("api"), Value::int(81)),
        (Value::str("web"), Value::int(80)),
    ];
    let group = Invocation::group(Arc::new(seq(0, vec![deploy])), at(1))
        .each(lit(at(2), Value::map(ports).unwrap()))
        .concurrency(lit(at(3), Value::int(2)));
    let mut sink = Json::new(Vec::new());
    let mut env = Env {
        clock: &Virtual::new(),
        sink: &mut sink,
        mode: &Run,
        target: &Scripted::new("web", vec![]),
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(&program(seq(0, vec![group])), &mut env, vec![]);
    assert_eq!(result.status, RunStatus::Success);
    let text = String::from_utf8(sink.into_inner()).unwrap();
    // The place and the path of each step that an event of a kind names,
    // and the text of its copy in the field `from`, if it has one.
    let places = |event: &str, from: &str| {
        let event = format!(r#""event":"{event}""#);
        let from = format!(r#""{from}":""#);
        let lines = text.lines().filter(|l| l.contains(&event));
        let places = lines.filter_map(|l| {
            let place = &l[l.find(r#""at":"#)?..];
            let (place, rest) = place.split_once(r#","operation""#)?;
            let copy = rest.split_once(&from).and_then(|(_, r)| r.split_once('"'));
            Some(format!("{} {place}", copy.map_or("", |(copy, _)| copy)))
        });
        sorted(places.collect())
    };
    let mut want = vec![r#" "at":"main.rcl:1:1","depth":0"#.to_owned(); 2];
    for (i, key) in [(0, "api"), (1, "web")] {
        let group = format!(r#"{{"at":"main.rcl:1:1","index":{i},"key":"{key}"}}"#);
        for (j, h) in [(0, "a"), (1, "b")] {
            let deploy = format!(r#"{{"at":"main.rcl:5:1","index":{j}}}"#);
            for line in [7, 20] {
                want.push(format!(
                    r#"{key} {h} "at":"main.rcl:{line}:1","path":[{group},{deploy}],"depth":2"#
                ));
            }
            want.push(format!(
                r#" "at":"main.rcl:5:1","path":[{group}],"depth":1"#
            ));
        }
    }
    let want = sorted(want);
    // A ping has the text as its argument and in its result.
    assert_eq!(places("started", "name"), want, "{text}");
    assert_eq!(places("finished", "text"), want, "{text}");
}

#[test]
fn an_empty_collection() {
    let step = ping_element(at(1))
        .each(lit(at(2), strs(&[])))
        .output(element(at(3)));
    let (result, events) = execute(&kept(step));
    assert!(events.is_empty(), "{events:#?}");
    let r = result.output.expect("an output");
    let fields: Vec<String> = ["status", "outcome", "changed", "items", "iterations"]
        .iter()
        .map(|n| text(get(&r, n)))
        .collect();
    assert_eq!(
        fields,
        [r#""success""#, r#""completed""#, "false", "[]", "[]"]
    );
}

#[test]
fn every_element_skipped() {
    let step = ping_element(at(1))
        .each(lit(at(2), strs(&["a", "b", "c"])))
        .guard(lit(at(3), Value::FALSE));
    let (result, _) = execute(&kept(step));
    let r = result.output.expect("an output");
    assert_eq!(text(get(&r, "status")), r#""skipped""#);
    assert_eq!(text(get(&r, "outcome")), r#""notStarted""#);
    // One of the three flags is true, by the status.
    assert_eq!(text(get(&r, "succeeded")), "false");
    assert_eq!(text(get(&r, "failed")), "false");
    assert_eq!(text(get(&r, "skipped")), "true");
    assert_eq!(get(&r, "iterations").as_list().unwrap().len(), 3);
    assert_eq!(text(get(&r, "attempts")), "0");
    // A step without an output has no items.
    assert!(get(&r, "items").is_missing());
}

#[test]
fn a_guard_that_cannot_be_evaluated_for_an_element() {
    // message s:
    //     each: s in servers
    //     when: parse[int](s) > 0
    //     policy:
    //         allowFail: true
    //     always:
    //         message "hook"
    let hook = ping(at(11), lit(at(11), Value::str("hook")), 0, false);
    let step = ping_element(at(4))
        .each(lit(at(5), strs(&["1", "x", "2"])))
        .guard(broken_for(at(6), "x"))
        .policy(Policy::AllowFail, lit(at(9), Value::TRUE))
        .always(Arc::new(seq(0, vec![hook])));
    let (result, events) = execute(&program(seq(0, vec![step])));
    assert_eq!(error(&result), "RCL4005 main.rcl:6:1");
    assert_eq!(calls(&events), ["ping 1", "ping hook"]);
}

#[test]
fn two_failures_allowed_before_the_end() {
    let step = ping_each(at(4), 0, |_| 0, |s| s == "a" || s == "c")
        .each(lit(at(5), strs(&["a", "b", "c", "d"])))
        .max_failures(lit(at(6), Value::int(2)));
    let (result, events) = execute(&program(seq(0, vec![step])));
    assert_eq!(error(&result), "RCL5101 main.rcl:4:1");
    assert_eq!(calls(&events), ["ping a", "ping b", "ping c"]);
}

/// With a limit, `allowFail` tolerates fewer failures than the limit. When as
/// many iterations have failed, no further one starts, and the step fails with
/// the first of them. Other failures count with the tolerated ones.
#[test]
fn a_limit_for_tolerated_failures() {
    // exec ["ping", s] as probes, for a, b, c and d, where a and c fail:
    //     maxFailures: limit
    //     policy.allowFail: true, or s == "c"
    let all = ["ping a", "ping b", "ping c", "ping d"];
    let step = |limit: Option<i64>, only_c: bool| {
        let covered = Expr::new(at(7), move |_, f| {
            let name = f.get(0, ELEMENT_SLOT).as_str().unwrap_or_default();
            Ok(Value::bool(!only_c || name == "c"))
        });
        let step = ping_each(at(4), 0, |_| 0, |s| s == "a" || s == "c")
            .each(lit(at(5), strs(&["a", "b", "c", "d"])))
            .policy(Policy::AllowFail, covered);
        match limit {
            Some(n) => step.max_failures(lit(at(6), Value::int(n))),
            None => step,
        }
    };
    for (limit, only_c, ran, status) in [
        (None, false, 4, RunStatus::Success),
        (Some(3), false, 4, RunStatus::Success),
        (Some(2), false, 3, RunStatus::Failed),
        (Some(1), false, 1, RunStatus::Failed),
        // The failure of a is not tolerated, so the step fails anyway.
        (Some(3), true, 4, RunStatus::Failed),
        (Some(2), true, 3, RunStatus::Failed),
    ] {
        let (result, events) = execute(&program(seq(0, vec![step(limit, only_c)])));
        assert_eq!(result.status, status, "{limit:?} {only_c}");
        assert_eq!(calls(&events), all[..ran], "{limit:?} {only_c}");
        if status == RunStatus::Failed {
            assert_eq!(error(&result), "RCL5101 main.rcl:4:1");
            let message = result.error.expect("an error").message;
            assert_eq!(
                message.to_string(),
                "no answer from a",
                "{limit:?} {only_c}"
            );
        }
    }
}

#[test]
fn a_limit_outside_its_range() {
    // concurrency: n with n = 0, maxFailures: 0, and a concurrency of -1
    // for the steps of a group.
    type Limit = fn(Invocation, Expr) -> Invocation;
    let repeated = |limit: Limit| {
        limit(
            ping_element(at(3)).each(lit(at(4), strs(&["a"]))),
            lit(at(5), Value::int(0)),
        )
    };
    let group = Invocation::group(Arc::new(seq(0, vec![ping_element(at(8))])), at(6))
        .concurrency(lit(at(7), Value::int(-1)));
    let rows: [(&str, Invocation, u32); 3] = [
        ("concurrency", repeated(Invocation::concurrency), 5),
        ("maxFailures", repeated(Invocation::max_failures), 5),
        ("group", group, 7),
    ];
    for (name, step, line) in rows {
        let (result, events) = execute(&program(seq(0, vec![step])));
        assert_eq!(
            error(&result),
            format!("RCL4005 main.rcl:{line}:1"),
            "{name}"
        );
        assert!(calls(&events).is_empty(), "{name}: {events:#?}");
    }
}

#[test]
fn running_iterations_go_on_after_a_failure() {
    // group "Check":
    //     each: s in servers
    //     concurrency: 2
    //     steps:
    //         exec ["ping", s]     # a fails after 1s, b takes 5s
    //         message s
    let body = seq(
        0,
        vec![
            ping_each(at(9), 2, |s| if s == "b" { 5 } else { 1 }, |s| s == "a"),
            say(at(10), 2, |s| format!("{s} answered")),
        ],
    );
    let group = Invocation::group(Arc::new(body), at(4))
        .each(lit(at(5), strs(&["a", "b", "c"])))
        .concurrency(lit(at(6), Value::int(2)));
    let (result, events) = execute(&program(seq(0, vec![group])));
    assert_eq!(error(&result), "RCL5101 main.rcl:9:1");
    assert_eq!(
        sorted(calls(&events)),
        ["ping a", "ping b", "ping b answered"]
    );
    assert!(started_at(&events, 5, "b answered"), "{events:#?}");
    assert_eq!(result.duration, 5 * SECOND);
}

#[test]
fn a_window_of_running_iterations() {
    // exec ["ping", s] as x:
    //     each: s in servers
    //     concurrency: 2
    //     output: s
    let step = ping_each(at(4), 0, |s| if s == "a" { 5 } else { 1 }, |_| false)
        .each(lit(at(5), strs(&["a", "b", "c"])))
        .concurrency(lit(at(6), Value::int(2)))
        .output(element(at(7)));
    let (result, events) = execute(&kept(step));
    // c starts when b has ended, while a still runs.
    assert!(started_at(&events, 0, "a"), "{events:#?}");
    assert!(started_at(&events, 0, "b"), "{events:#?}");
    assert!(started_at(&events, 1, "c"), "{events:#?}");
    assert_eq!(result.duration, 5 * SECOND);
    let r = result.output.expect("an output");
    assert_eq!(text(get(&r, "items")), r#"["a","b","c"]"#);
    assert_eq!(get(&r, "duration").as_duration(), Some(5 * SECOND));
}

#[test]
fn steps_at_the_same_time() {
    // group "Both" as both:
    //     concurrency: 2
    //     steps:
    //         exec ["a"] as a      # 2s
    //         exec ["b"] as b      # 1s
    //         values:
    //             text: a.stdout + b.stdout
    //         message text
    //     output: text
    let joined = Expr::new(at(9), |_, f| {
        let text = |slot| {
            get(f.get(0, slot), "text")
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        Ok(Value::str(&(text(0) + &text(1))))
    });
    let body = Sequence::new(
        3,
        vec![
            Step::Invoke(ping(at(5), lit(at(5), Value::str("A")), 2, false).slot(0)),
            Step::Invoke(ping(at(6), lit(at(6), Value::str("B")), 1, false).slot(1)),
            Step::Value {
                slot: 2,
                expr: joined,
            },
            Step::Invoke(
                Invocation::new(&PING, at(11))
                    .arg("name", var(at(11), 1, 2))
                    .unwrap(),
            ),
        ],
    )
    .output(var(at(13), 0, 2));
    let group = Invocation::group(Arc::new(body), at(1)).concurrency(lit(at(2), Value::int(2)));
    let both = Expr::new(at(15), |_, f| Ok(get(f.get(0, 0), "output").clone()));
    let (result, events) = execute(&program(seq(1, vec![group.slot(0)]).output(both)));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(text(&result.output.unwrap()), r#""AB""#);
    assert!(
        started_at(&events, 0, "A") && started_at(&events, 0, "B"),
        "{events:#?}"
    );
    assert!(started_at(&events, 2, "AB"), "{events:#?}");
}

#[test]
fn the_first_failed_step_of_a_batch_in_the_order_of_the_source() {
    // group "Both":
    //     concurrency: 2
    //     maxFailures: 2
    //     steps:
    //         exec ["a"]   # fails after 2s
    //         exec ["b"]   # fails after 1s
    //         exec ["c"]
    let body = seq(
        0,
        vec![
            ping(at(6), lit(at(6), Value::str("a")), 2, true),
            ping(at(7), lit(at(7), Value::str("b")), 1, true),
            ping(at(8), lit(at(8), Value::str("c")), 1, false),
        ],
    );
    let group = Invocation::group(Arc::new(body), at(1))
        .concurrency(lit(at(2), Value::int(2)))
        .max_failures(lit(at(3), Value::int(2)));
    let (result, events) = execute(&program(seq(0, vec![group])));
    assert_eq!(error(&result), "RCL5101 main.rcl:6:1");
    assert_eq!(sorted(calls(&events)), ["ping a", "ping b", "ping c"]);
    assert!(started_at(&events, 1, "c"), "{events:#?}");
}

#[test]
fn no_batch_after_a_failed_one() {
    // group "Both":
    //     concurrency: 2
    //     steps:
    //         exec ["a"]   # 2s
    //         exec ["b"]   # fails after 1s
    //         values:
    //             x: 1
    //         message "$x"
    let body = Sequence::new(
        1,
        vec![
            Step::Invoke(ping(at(5), lit(at(5), Value::str("a")), 2, false)),
            Step::Invoke(ping(at(6), lit(at(6), Value::str("b")), 1, true)),
            Step::Value {
                slot: 0,
                expr: lit(at(9), Value::int(1)),
            },
            Step::Invoke(ping(at(11), lit(at(11), Value::str("x")), 0, false)),
        ],
    );
    let group = Invocation::group(Arc::new(body), at(1)).concurrency(lit(at(2), Value::int(2)));
    let (result, events) = execute(&program(seq(0, vec![group])));
    assert_eq!(error(&result), "RCL5101 main.rcl:6:1");
    assert_eq!(sorted(calls(&events)), ["ping a", "ping b"]);
    // The group waits for the step that still runs.
    assert_eq!(result.duration, 2 * SECOND);
}

#[test]
fn concurrency_of_one_at_run_time() {
    let body = seq(
        0,
        vec![
            ping(at(7), lit(at(7), Value::str("a")), 0, false),
            ping(at(8), lit(at(8), Value::str("b")), 0, true),
            ping(at(9), lit(at(9), Value::str("c")), 0, false),
        ],
    );
    let group = Invocation::group(Arc::new(body), at(3)).concurrency(lit(at(4), Value::int(1)));
    let (result, events) = execute(&program(seq(0, vec![group])));
    assert_eq!(error(&result), "RCL5101 main.rcl:8:1");
    assert_eq!(calls(&events), ["ping a", "ping b"]);
}

#[test]
fn groups_in_batches() {
    // group "Rolling update":
    //     each: batch in chunk(servers, 2)
    //     steps:
    //         group "Batch":
    //             each: s in batch
    //             concurrency: 2
    //             steps:
    //                 exec ["update", s]   # a 2s, b and c 1s
    //         exec ["check", batch[0]]
    let update = Expr::new(at(12), |_, f| {
        Ok(Value::str(&format!(
            "update {}",
            f.get(2, ELEMENT_SLOT).as_str().unwrap()
        )))
    });
    let time = Expr::new(at(12), |_, f| {
        let secs = if f.get(2, ELEMENT_SLOT).as_str() == Some("a") {
            2
        } else {
            1
        };
        Ok(Value::duration(secs * SECOND))
    });
    let inner_body = seq(
        0,
        vec![
            Invocation::new(&PING, at(12))
                .arg("name", update)
                .unwrap()
                .arg("time", time)
                .unwrap(),
        ],
    );
    // The collection of the inner group reads the element of the outer
    // iteration: the frame of the step, the frame of the outer group, the
    // frame of the outer iteration.
    let inner = Invocation::group(Arc::new(inner_body), at(8))
        .each(var(at(9), 2, ELEMENT_SLOT))
        .concurrency(lit(at(10), Value::int(2)));
    let check = Expr::new(at(14), |_, f| {
        let batch = f.get(2, ELEMENT_SLOT).as_list().unwrap();
        Ok(Value::str(&format!("check {}", batch[0].as_str().unwrap())))
    });
    let outer_body = seq(
        0,
        vec![
            inner,
            Invocation::new(&PING, at(14)).arg("name", check).unwrap(),
        ],
    );
    let batches = Value::list(vec![strs(&["a", "b"]), strs(&["c"])]);
    let outer = Invocation::group(Arc::new(outer_body), at(4)).each(lit(at(5), batches));
    let (result, events) = execute(&program(seq(0, vec![outer])));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let calls = calls(&events);
    assert_eq!(
        sorted(calls[..2].to_vec()),
        ["ping update a", "ping update b"]
    );
    assert_eq!(
        calls[2..],
        ["ping check a", "ping update c", "ping check c"]
    );
    assert!(started_at(&events, 2, "check a"), "{events:#?}");
    assert!(started_at(&events, 3, "check c"), "{events:#?}");
}

#[test]
fn a_hook_that_fails_in_an_iteration_that_succeeded() {
    // exec ["a"] as x:
    //     each: n in [1, 2, 3]
    //     policy:
    //         allowFail: true
    //     always:
    //         fail "hook $n":
    //             when: n == 2
    //     output: n
    let hook_guard = Expr::new(at(9), |_, f| {
        // The frame of the hook step, of the hook, of the iteration.
        Ok(Value::bool(f.get(2, ELEMENT_SLOT).as_int() == Some(2)))
    });
    let hook = ping(at(8), lit(at(8), Value::str("hook 2")), 0, true).guard(hook_guard);
    let ints = Value::list(vec![Value::int(1), Value::int(2), Value::int(3)]);
    let step = ping(at(1), lit(at(1), Value::str("a")), 0, false)
        .each(lit(at(2), ints))
        .policy(Policy::AllowFail, lit(at(5), Value::TRUE))
        .always(Arc::new(seq(0, vec![hook])))
        .output(element(at(11)));
    let (result, events) = execute(&program(seq(0, vec![step])));
    assert_eq!(error(&result), "RCL5101 main.rcl:8:1");
    assert_eq!(calls(&events), ["ping a", "ping a", "ping hook 2"]);
}

#[test]
fn the_deadline_of_every_iteration() {
    // exec ["ping", s] as x:
    //     each: s in servers
    //     policy:
    //         timeout: 3s
    //         allowFail: true
    let step = ping_each(at(4), 0, |s| if s == "b" { 4 } else { 2 }, |_| false)
        .each(lit(at(5), strs(&["a", "b", "c"])))
        .policy(Policy::Timeout, lit(at(8), Value::duration(3 * SECOND)))
        .policy(Policy::AllowFail, lit(at(9), Value::TRUE));
    let (result, _) = execute(&kept(step));
    let r = result.output.expect("an output");
    assert_eq!(
        statuses(&r),
        [r#""success""#, r#""failed""#, r#""success""#]
    );
    assert_eq!(result.duration, 7 * SECOND);
}

#[test]
fn iterations_at_the_same_time_notify_a_handler_once() {
    // group "Deploy":
    //     steps:
    //         exec ["deploy", s]:
    //             each: s in servers
    //             concurrency: 3
    //             notify: restart
    //     handlers:
    //         restart:
    //             message "restart"
    let step = ping_each(at(3), 0, |_| 1, |_| false)
        .arg("changed", lit(at(3), Value::TRUE))
        .unwrap()
        .each(lit(at(4), strs(&["a", "b", "c"])))
        .concurrency(lit(at(5), Value::int(3)))
        .notify(0, 0);
    let restart = ping(at(9), lit(at(9), Value::str("restart")), 0, false);
    let body = seq(0, vec![step]).handler("restart", at(8), Arc::new(seq(0, vec![restart])));
    let group = Invocation::group(Arc::new(body), at(1));
    let (result, events) = execute(&program(seq(0, vec![group])));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    let calls = calls(&events);
    assert_eq!(sorted(calls[..3].to_vec()), ["ping a", "ping b", "ping c"]);
    assert_eq!(calls[3..], ["ping restart"]);
    assert!(started_at(&events, 1, "restart"), "{events:#?}");
}

/// A worker that panics still tells the clock that it ended, so a sibling
/// that sleeps on the virtual clock goes on and the panic reaches the
/// caller.
#[test]
fn a_worker_that_panics() {
    let step = ping_each(
        at(1),
        0,
        |_| 10,
        |s| {
            assert_ne!(s, "boom", "the element boom");
            false
        },
    )
    .each(lit(at(2), strs(&["slow", "boom"])))
    .concurrency(lit(at(3), Value::int(2)));
    let p = program(seq(0, vec![step]));
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| execute(&p)));
        let _ = sender.send(ended.is_err());
    });
    assert_eq!(
        receiver.recv_timeout(std::time::Duration::from_secs(60)),
        Ok(true),
        "the run did not end with the panic of its worker"
    );
}

/// Iterations at the same time give their deferred handlers in the order of
/// the collection, whichever of them ends first. Steps of a group at the same
/// time give them in the order of the source.
#[test]
fn deferred_handlers_come_in_the_order_of_the_collection() {
    let module = |concurrency: Option<i64>| {
        // param name
        // handler restart: ping name
        // ping name (a takes 3 s, b 2 s, c 1 s): notify: restart
        let name = |depth| var(at(20), depth, 0);
        let slow = Expr::new(at(21), |_, f| {
            let secs = match f.get(1, 0).as_str() {
                Some("a") => 3,
                Some("b") => 2,
                _ => 1,
            };
            Ok(Value::duration(secs * SECOND))
        });
        let write = Invocation::new(&PING, at(21))
            .arg("name", name(1))
            .and_then(|i| i.arg("time", slow))
            .and_then(|i| i.arg("changed", lit(at(21), Value::TRUE)))
            .unwrap()
            .notify(0, 0);
        let restart = ping(at(23), name(2), 0, false);
        let body = seq(1, vec![write]).handler("restart", at(22), Arc::new(seq(0, vec![restart])));
        let module = Module {
            name: "web".into(),
            file: "web.rcl".into(),
            params: vec![Param::new("name", 0)],
            seq: Arc::new(body),
            operation: false,
            timeout: None,
            once: false,
            manages: None,
        };
        let of = Invocation::module(Arc::new(module), at(1)).defer_handlers();
        match concurrency {
            Some(n) => of.concurrency(lit(at(2), Value::int(n))),
            None => of,
        }
    };
    let all = strs(&["a", "b", "c"]);
    let each = |n| {
        let step = module(Some(n)).arg("name", element(at(3))).unwrap();
        vec![step.each(lit(at(4), all.clone()))]
    };
    let steps = ["a", "b", "c"]
        .map(|name| {
            module(None)
                .arg("name", lit(at(3), Value::str(name)))
                .unwrap()
        })
        .to_vec();
    let group = Invocation::group(Arc::new(seq(0, steps)), at(5))
        .concurrency(lit(at(6), Value::int(3)))
        .defer_handlers();
    for steps in [each(1), each(3), vec![group]] {
        let (result, events) = execute(&program(seq(0, steps)));
        assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
        let mut pings = calls(&events);
        pings.retain(|call| call.starts_with("ping"));
        assert_eq!(pings.len(), 6, "{pings:#?}");
        assert_eq!(pings[3..], ["ping a", "ping b", "ping c"]);
    }
}

//! Many iterations on many workers: the results stay in the order of the
//! collection, no more workers run than `concurrency` allows, the events of
//! one execution stay in their order, and a handler that every iteration
//! notifies runs once. CI also runs this file under the thread sanitizer.
//!
//! The file has one test, because the operation counts the executions that
//! run at the same time in statics.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::*;
use rcl_rt::engine::{ELEMENT_SLOT, Expr, Invocation, Policy};
use rcl_rt::event::RunStatus;
use rcl_rt::value::Value;

const COUNT: i64 = 200;
const WORKERS: i64 = 16;

fn numbers() -> Value {
    Value::list((0..COUNT).map(Value::int).collect())
}

/// The element of the iteration `depth` frames out.
fn number(f: &rcl_rt::engine::Frame<'_>, depth: usize) -> i64 {
    f.get(depth, ELEMENT_SLOT).as_int().unwrap()
}

/// `ping "n<i>"` that takes `i % modulo + 1` seconds and fails if `fail(i)`.
fn ping_number(line: u32, depth: usize, modulo: i64, fail: fn(i64) -> bool) -> Invocation {
    let pos = at(line);
    Invocation::new(&PING, pos)
        .arg(
            "name",
            Expr::new(pos, move |_, f| {
                Ok(Value::str(&format!("n{}", number(f, depth))))
            }),
        )
        .unwrap()
        .arg(
            "time",
            Expr::new(pos, move |_, f| {
                Ok(Value::duration((number(f, depth) % modulo + 1) * SECOND))
            }),
        )
        .unwrap()
        .arg(
            "fail",
            Expr::new(pos, move |_, f| Ok(Value::bool(fail(number(f, depth))))),
        )
        .unwrap()
}

#[test]
fn many_iterations_on_many_workers() {
    // A repeated group: every iteration pings, notifies the handler of the
    // scenario, then says that it is done.
    let body = seq(
        0,
        vec![
            ping_number(6, 2, 7, |_| false)
                .arg("changed", lit(at(6), Value::TRUE))
                .unwrap()
                .notify(1, 0),
            say(at(7), 2, |n| format!("n{n} done")),
        ],
    )
    .output(var(at(8), 1, ELEMENT_SLOT));
    let group = Invocation::group(Arc::new(body), at(1))
        .each(lit(at(2), numbers()))
        .concurrency(lit(at(3), Value::int(WORKERS)))
        .slot(0);
    let restart = ping(at(21), lit(at(21), Value::str("restart")), 0, false);
    let scenario = seq(1, vec![group])
        .handler("restart", at(20), Arc::new(seq(0, vec![restart])))
        .output(var(at(30), 0, 0));
    let (result, events) = execute(&program(scenario));
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    assert_eq!(
        MOST.load(Ordering::SeqCst),
        usize::try_from(WORKERS).unwrap()
    );
    let r = result.output.expect("an output");
    assert_eq!(text(get(&r, "items")), text(&numbers()));
    assert_eq!(get(&r, "iterations").as_list().unwrap().len(), 200);

    let calls = calls(&events);
    assert_eq!(calls.len(), 2 * 200 + 1, "{calls:#?}");
    assert_eq!(calls.last().unwrap(), "ping restart");
    for i in 0..COUNT {
        let ping = calls.iter().position(|c| *c == format!("ping n{i}"));
        let done = calls.iter().position(|c| *c == format!("ping n{i} done"));
        assert!(ping.unwrap() < done.unwrap(), "iteration {i}");
    }
    let started = events.iter().filter(|e| e.contains(" started ")).count();
    let finished = events.iter().filter(|e| e.contains(" finished ")).count();
    assert_eq!(started, finished);

    // maxFailures with workers: no iteration starts after the third
    // failure, and the iterations that run go on to their end.
    MOST.store(0, Ordering::SeqCst);
    let step = ping_number(1, 0, 5, |i| i % 10 == 9)
        .each(lit(at(2), numbers()))
        .concurrency(lit(at(3), Value::int(WORKERS)))
        .max_failures(lit(at(4), Value::int(3)))
        .policy(Policy::AllowFail, lit(at(5), Value::FALSE));
    let scenario = seq(0, vec![step]);
    let (result, events) = execute(&program(scenario));
    assert_eq!(result.status, RunStatus::Failed);
    let error = result.error.unwrap();
    assert_eq!(error.code.to_string(), "RCL5101");
    // The iterations that started, as (index, second of the start). The
    // events of executions that start at the same moment can come in any
    // order.
    let mut reached: Vec<(i64, i64)> = events
        .iter()
        .filter(|e| e.contains(" started "))
        .map(|e| {
            let secs = e.split('s').next().unwrap().parse().unwrap();
            let name = e.split("name=\"n").nth(1).unwrap();
            (name.split('"').next().unwrap().parse().unwrap(), secs)
        })
        .collect();
    reached.sort_unstable();
    let count = i64::try_from(reached.len()).unwrap();
    let indexes: Vec<i64> = reached.iter().map(|(i, _)| *i).collect();
    assert_eq!(indexes, (0..count).collect::<Vec<_>>(), "a prefix");
    assert!(
        reached.windows(2).all(|w| w[0].1 <= w[1].1),
        "started in the order of the collection: {reached:?}"
    );
    let failed = indexes.iter().filter(|&&i| i % 10 == 9).count();
    assert!(
        (3..3 + 16).contains(&failed),
        "{failed} failures in {count}"
    );
    assert!(count < COUNT);
}

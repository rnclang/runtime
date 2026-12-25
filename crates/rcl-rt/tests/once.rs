//! Operations with `once: session` that wait for each other
//! (design/runtime.md, section 13.18): one of them can invoke another one,
//! and a wait ends at the deadline and at the cancellation of the operation
//! that waits (execution.md, sections 3.5 and 8).

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use common::*;
use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock};
use rcl_rt::engine::{
    Args, Changed, Invocation, Module, OpCx, OpInfo, Operation, Outcome, Planning, Policy, Program,
    Sequence,
};
use rcl_rt::value::Value;

/// Longer than any wait of these tests takes on a slow machine.
const HANG: Duration = Duration::from_secs(60);

rcl_rt::result_type!(NO_RESULT, "test", []);

/// An operation of the test without arguments.
const fn info(name: &'static str) -> OpInfo {
    OpInfo {
        sensitive: &[],
        changed: Changed::Computed,
        planning: Planning::No,
        application: false,
        cancellation: false,
        diff: false,
        contract: "test",
        name,
        args: &[],
        host: false,
        machine: None,
        result: &NO_RESULT,
        timeout: None,
        reconciliation: false,
        form_of: None,
        manages: None,
    }
}

fn module(name: &str, seq: Sequence) -> Arc<Module> {
    Arc::new(Module {
        name: name.into(),
        file: format!("{name}.rcl"),
        params: vec![],
        seq: Arc::new(seq),
        operation: true,
        timeout: None,
        once: true,
        manages: None,
    })
}

/// Runs the program that `make` gives, and gives the output. A run that
/// does not end fails the test.
fn output_of(make: fn() -> Program, clock: fn() -> Box<dyn Clock>) -> String {
    let (to, from) = mpsc::channel();
    std::thread::spawn(move || {
        let (result, events) = execute_on(&make(), &*clock());
        let output = result.output.as_ref().map(text);
        let _ = to.send(output.unwrap_or_else(|| format!("{:?} {events:#?}", result.error)));
    });
    from.recv_timeout(3 * HANG).expect("the end of the run")
}

/// How often the operation [`Count`] ran.
static COUNTED: AtomicUsize = AtomicUsize::new(0);

struct Count;

static COUNT: Count = Count;

impl Operation for Count {
    fn info(&self) -> &'static OpInfo {
        static INFO: OpInfo = info("count");
        &INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        COUNTED.fetch_add(1, Ordering::SeqCst);
        Outcome::success(Some(false), vec![])
    }
}

/// `release` starts with `facts`, and both have `once: session`.
#[test]
fn an_operation_invokes_another_one() {
    let make = || {
        let count = |line| Invocation::new(&COUNT, at(line));
        let facts = module("facts", seq(0, vec![count(1)]));
        let invoke = |m: &Arc<Module>, line| Invocation::module(Arc::clone(m), at(line));
        let release = module("release", seq(0, vec![invoke(&facts, 5), count(6)]));
        let steps = vec![
            invoke(&release, 10),
            invoke(&facts, 11),
            invoke(&release, 12),
        ];
        program(seq(0, steps).output(lit(at(13), Value::str("done"))))
    };
    let done = output_of(make, || Box::new(Virtual::new()));
    assert_eq!(done, "\"done\"");
    assert_eq!(COUNTED.load(Ordering::SeqCst), 2);
}

/// Whether [`Hold`] runs, so that its invocation holds the session.
static HELD: AtomicBool = AtomicBool::new(false);

/// Whether the operation that waited has ended.
static ENDED: AtomicBool = AtomicBool::new(false);

/// Waits until `flag` is set, or until only a hang explains that it is not.
/// Gives whether it is set.
fn wait_for(flag: &AtomicBool) -> bool {
    let start = Instant::now();
    while !flag.load(Ordering::SeqCst) && start.elapsed() < HANG {
        std::thread::sleep(Duration::from_millis(5));
    }
    flag.load(Ordering::SeqCst)
}

/// Ends when the operation that waits for it has ended.
struct Hold;

static HOLD: Hold = Hold;

impl Operation for Hold {
    fn info(&self) -> &'static OpInfo {
        static INFO: OpInfo = info("hold");
        &INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        HELD.store(true, Ordering::SeqCst);
        Outcome::success(Some(!wait_for(&ENDED)), vec![])
    }
}

/// Ends when [`Hold`] runs.
struct AfterHold;

static AFTER_HOLD: AfterHold = AfterHold;

impl Operation for AfterHold {
    fn info(&self) -> &'static OpInfo {
        static INFO: OpInfo = info("afterHold");
        &INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        Outcome::success(Some(!wait_for(&HELD)), vec![])
    }
}

/// Tells [`Hold`] that the operation before it has ended.
struct End;

static END: End = End;

impl Operation for End {
    fn info(&self) -> &'static OpInfo {
        static INFO: OpInfo = info("end");
        &INFO
    }

    fn perform(&self, _: &mut OpCx<'_>, _: &Args) -> Outcome {
        ENDED.store(true, Ordering::SeqCst);
        Outcome::success(Some(false), vec![])
    }
}

#[test]
fn a_wait_for_the_same_operation_ends_at_the_deadline() {
    let make = || {
        let facts = module("facts", seq(0, vec![Invocation::new(&HOLD, at(1))]));
        let first = Invocation::module(Arc::clone(&facts), at(10));
        // The second invocation starts when the first one holds the session.
        let after = Invocation::new(&AFTER_HOLD, at(20));
        let second = Invocation::module(facts, at(21))
            .policy(Policy::Timeout, lit(at(22), Value::duration(SECOND / 5)))
            .policy(Policy::AllowFail, lit(at(23), Value::TRUE))
            .slot(0);
        let waits =
            seq(1, vec![after, second, Invocation::new(&END, at(24))]).output(var(at(25), 0, 0));
        let both = seq(
            1,
            vec![first, Invocation::group(Arc::new(waits), at(19)).slot(0)],
        )
        .output(var(at(26), 0, 0));
        let both = Invocation::group(Arc::new(both), at(9))
            .concurrency(lit(at(9), Value::int(2)))
            .slot(0);
        program(
            seq(1, vec![both]).output(rcl_rt::engine::Expr::new(at(27), |_, f| {
                let waits = get(f.get(0, 0), "output");
                let second = get(waits, "output");
                Ok(Value::str(&format!(
                    "{} {}",
                    get(second, "outcome").as_str().unwrap_or_default(),
                    get(get(second, "error"), "code")
                        .as_str()
                        .unwrap_or_default()
                )))
            })),
        )
    };
    let done = output_of(make, || Box::new(SystemClock::new()));
    assert!(ENDED.load(Ordering::SeqCst));
    assert_eq!(done, format!("\"notStarted {}\"", Code::TIMEOUT));
}

//! The outcome of a sequence in which more than one failure happened
//! (language.md, section 13.14, and execution.md, sections 3.2, 5.3 and 6).

mod common;

use std::sync::Arc;

use common::*;
use rcl_rt::Code;
use rcl_rt::engine::{
    Args, Changed, Failure, Invocation, Match, Module, OpCx, OpInfo, Operation, Outcome, Planning,
    Policy, Progress, Sequence, Step,
};
use rcl_rt::event::RunStatus;
use rcl_rt::value::Value;

rcl_rt::result_type!(END_RESULT, "end", []);

/// Takes a second and fails with the outcome that its argument names.
struct End;

static END: End = End;

static END_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "end",
    args: &["outcome"],
    host: false,
    machine: None,
    result: &END_RESULT,
    timeout: None,
    reconciliation: false,
    form_of: None,
    manages: None,
};

impl Operation for End {
    fn info(&self) -> &'static OpInfo {
        &END_INFO
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        cx.watch().wait(SECOND);
        let (code, progress) = match args.get(0).as_str() {
            Some("completed") => (Code::UNACCEPTED_EXIT_CODE, Progress::Completed),
            Some("notStarted") => (Code::PROGRAM_NOT_FOUND, Progress::NotStarted),
            Some("restart") => (Code::RESTART_NEEDED, Progress::NotStarted),
            _ => (Code::CONNECTION_LOST, Progress::Unknown),
        };
        Outcome::failure(Failure::new(code, progress, "scripted"), Some(false))
    }
}

/// `end outcome`.
fn end(line: u32, outcome: &str) -> Invocation {
    Invocation::new(&END, at(line))
        .arg("outcome", lit(at(line), Value::str(outcome)))
        .unwrap()
}

/// `end` for every element of `outcomes`.
fn ends(outcomes: &[&str], concurrency: i64, max_failures: i64) -> Invocation {
    Invocation::new(&END, at(5))
        .arg("outcome", element(at(5)))
        .unwrap()
        .each(lit(at(6), strs(outcomes)))
        .concurrency(lit(at(7), Value::int(concurrency)))
        .max_failures(lit(at(8), Value::int(max_failures)))
}

/// The result of a step whose failure is tolerated.
fn result_of(step: Invocation) -> Value {
    let step = step.policy(Policy::AllowFail, lit(at(29), Value::TRUE));
    let p = program(seq(1, vec![step.slot(0)]).output(var(at(30), 0, 0)));
    let (result, _) = execute(&p);
    assert_eq!(result.status, RunStatus::Success, "{:?}", result.error);
    result.output.expect("the result of the step")
}

fn outcome(result: &Value) -> String {
    text(get(result, "outcome"))
}

#[test]
fn a_sequence_remembers_a_failure_with_an_unknown_outcome() {
    let one = |step: Invocation| Sequence::new(0, vec![Step::Invoke(step)]);
    // Iterations: their outcomes, `concurrency`, `maxFailures`, and the
    // outcome of every sequence around them.
    let rows: [(&[&str], i64, i64, &str); 6] = [
        (&["completed", "unknown"], 1, 2, "unknown"),
        (&["completed", "unknown"], 2, 1, "unknown"),
        (&["notStarted", "unknown"], 1, 2, "unknown"),
        (&["unknown", "completed"], 1, 2, "unknown"),
        (&["completed", "notStarted"], 1, 2, "completed"),
        (&["notStarted", "notStarted"], 1, 2, "notStarted"),
    ];
    let mut bodies: Vec<(String, Sequence, &str)> = Vec::new();
    for (outcomes, concurrency, max, want) in rows {
        let name = format!("{outcomes:?} concurrency={concurrency} maxFailures={max}");
        let step = || ends(outcomes, concurrency, max);
        bodies.push((name.clone(), one(step()), want));
        let around = Match {
            pos: at(3),
            subject: lit(at(3), Value::int(1)),
            cases: vec![(lit(at(4), Value::int(1)), Arc::new(one(step())))],
            otherwise: None,
            slot: None,
        };
        bodies.push((
            format!("a case with {name}"),
            Sequence::new(0, vec![Step::Match(around)]),
            want,
        ));
    }
    let batch = Invocation::group(
        Arc::new(seq(0, vec![end(5, "completed"), end(6, "unknown")])),
        at(3),
    )
    .concurrency(lit(at(4), Value::int(2)));
    bodies.push(("the steps of a batch".to_owned(), one(batch), "unknown"));
    let hook = end(5, "completed").on_failure(Arc::new(seq(0, vec![end(7, "unknown")])));
    bodies.push(("a step of a hook".to_owned(), one(hook), "unknown"));
    let tolerated = end(5, "unknown").policy(Policy::AllowFail, lit(at(6), Value::TRUE));
    bodies.push((
        "a tolerated failure before".to_owned(),
        seq(0, vec![tolerated, end(7, "completed")]),
        "completed",
    ));

    for (name, body, want) in bodies {
        let body = Arc::new(body);
        let want = format!("\"{want}\"");
        let group = Invocation::group(Arc::clone(&body), at(1));
        assert_eq!(outcome(&result_of(group)), want, "a group: {name}");

        // The engine tries a sequence again only if no operation in it can
        // still run, also after a tolerated failure.
        let module = |operation| {
            Invocation::module(
                Arc::new(Module {
                    name: "deploy".into(),
                    file: "deploy.rcl".into(),
                    params: vec![],
                    seq: Arc::clone(&body),
                    operation,
                    timeout: None,
                    once: false,
                    manages: None,
                }),
                at(1),
            )
        };
        let result = result_of(module(false));
        assert_eq!(outcome(&result), want, "a module: {name}");
        let attempts = match want == "\"unknown\"" || name == "a tolerated failure before" {
            true => "1",
            false => "3",
        };
        for tried in [
            Invocation::group(Arc::clone(&body), at(1)),
            module(false),
            module(true),
        ] {
            let tried = tried.policy(Policy::Attempts, lit(at(2), Value::int(3)));
            let result = result_of(tried);
            assert_eq!(outcome(&result), want, "with tries: {name}");
            assert_eq!(text(get(&result, "attempts")), attempts, "{name}");
        }
    }
}

/// The error of a run is the first of its requests for a restart, also when
/// both hooks of a step ask, or a step and its `always` hook.
#[test]
fn the_first_request_for_a_restart_stays() {
    let hook = |line| Arc::new(seq(0, vec![end(line, "restart")]));
    for (outcome, want) in [("completed", 10), ("restart", 5)] {
        let step = end(5, outcome)
            .on_failure(hook(10))
            .always(hook(11))
            .policy(Policy::AllowFail, lit(at(29), Value::TRUE));
        let (result, events) = execute(&program(seq(0, vec![step])));
        let error = result.error.expect("a request");
        assert_eq!(error.code, Code::RESTART_NEEDED, "{events:#?}");
        assert_eq!(error.at.expect("a place").line, want, "{events:#?}");
    }
}

/// After a request for a restart no further iteration or step starts, and
/// every other failure comes before it (execution.md, section 8.1).
#[test]
fn a_request_for_a_restart_ends_the_run_and_yields_to_a_failure() {
    let batch = |outcomes: [&str; 2]| {
        let steps = vec![end(5, outcomes[0]), end(6, outcomes[1])];
        Invocation::group(Arc::new(seq(0, steps)), at(3)).concurrency(lit(at(4), Value::int(2)))
    };
    // The step, the error of the run, and how many steps `end` started.
    let rows: [(Invocation, Code, usize); 8] = [
        (end(5, "restart"), Code::RESTART_NEEDED, 1),
        (
            ends(&["restart", "completed"], 1, 3),
            Code::RESTART_NEEDED,
            1,
        ),
        (
            ends(&["completed", "restart", "completed"], 1, 3),
            Code::UNACCEPTED_EXIT_CODE,
            2,
        ),
        (
            ends(&["restart", "completed"], 2, 3),
            Code::UNACCEPTED_EXIT_CODE,
            2,
        ),
        (ends(&["restart", "restart"], 2, 3), Code::RESTART_NEEDED, 2),
        (batch(["restart", "restart"]), Code::RESTART_NEEDED, 2),
        (
            batch(["restart", "completed"]),
            Code::UNACCEPTED_EXIT_CODE,
            2,
        ),
        (
            batch(["completed", "restart"]),
            Code::UNACCEPTED_EXIT_CODE,
            2,
        ),
    ];
    for (i, (step, code, count)) in rows.into_iter().enumerate() {
        // Only a request for a restart passes a policy `allowFail`.
        let tolerated = code == Code::RESTART_NEEDED;
        let step = step.policy(
            Policy::AllowFail,
            lit(at(29), if tolerated { Value::TRUE } else { Value::FALSE }),
        );
        let (result, events) = execute(&program(seq(0, vec![step, end(20, "completed")])));
        assert_eq!(result.error.map(|e| e.code), Some(code), "row {i}");
        let started = events.iter().filter(|e| e.contains(" started end"));
        assert_eq!(started.count(), count, "row {i}: {events:#?}");
    }
}

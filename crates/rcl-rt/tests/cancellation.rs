//! The cancellation of a run (execution.md, section 8): what it stops,
//! the cleanup that it starts, its error, and the abort by a second
//! request. The rows follow the run cases of conformance/run/execution.yaml
//! and deadlines.yaml that have `cancelAt`, on a virtual clock. The abort
//! and the end of local processes run on the clock of the system.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use rcl_rt::clock::SystemClock;
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    ELEMENT_SLOT, Env, Invocation, Module, Policy, Program, RunResult, Sequence, Settings,
};
use rcl_rt::event::{Position, RunStatus};
use rcl_rt::host::local::Local;
use rcl_rt::op::{EXEC, MESSAGE, SLEEP};
use rcl_rt::value::Value;
use rcl_rt::{Code, Pos};

/// The error of a failed run, as `RCL5004 main.rcl:1:1 []`, with the
/// invocations that it left.
fn error(result: &RunResult) -> String {
    let e = result.error.as_ref().expect("an error");
    let frames: Vec<String> = e.frames.iter().map(ToString::to_string).collect();
    format!(
        "{} {} [{}]",
        e.code,
        e.at.as_ref().expect("a position"),
        frames.join(" ")
    )
}

/// The operations that started with their arguments, as
/// `sleep duration=10s`. Groups and modules are left out.
fn ops(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            let (_, rest) = e.split_once(" started ")?;
            let (op, rest) = rest.split_once(' ')?;
            if op == "group" || op == "lib" {
                return None;
            }
            let args = rest.split_once('[')?.1.trim_end_matches(']');
            let args = args.replace("{\"$duration\":\"", "").replace("\"}", "");
            Some(format!("{op} {args}"))
        })
        .collect()
}

fn sleep(pos: Pos, secs: i64) -> Invocation {
    Invocation::new(&SLEEP, pos)
        .arg("duration", lit(pos, Value::duration(secs * SECOND)))
        .unwrap()
}

fn message(pos: Pos, text: &str) -> Invocation {
    Invocation::new(&MESSAGE, pos)
        .arg("text", lit(pos, Value::str(text)))
        .unwrap()
}

fn hook(steps: Vec<Invocation>) -> Arc<Sequence> {
    Arc::new(seq(0, steps))
}

fn canceled_at(secs: i64) -> Virtual {
    Virtual::new().canceling_at(secs * SECOND)
}

#[test]
fn a_canceled_run() {
    // sleep 10s:
    //     always:
    //         message "Cleaning up"
    //
    // message "after"
    let step = sleep(at(1), 10).always(hook(vec![message(at(3), "Cleaning up")]));
    let p = program(seq(0, vec![step, message(at(5), "after")]));
    let (result, events) = execute_on(&p, &canceled_at(3));
    assert_eq!(result.status, RunStatus::Failed);
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert_eq!(
        ops(&events),
        ["sleep duration=10s", r#"message text="Cleaning up""#]
    );
    assert_eq!(result.duration, 3 * SECOND);
}

#[test]
fn a_cancellation_is_not_tolerated() {
    // exec ["slow"]:            # 9s
    //     policy:
    //         attempts: 3
    //         allowFail: true
    //
    // message "never"
    let step = ping(at(1), lit(at(1), Value::str("slow")), 9, false)
        .policy(Policy::Attempts, lit(at(3), Value::int(3)))
        .policy(Policy::AllowFail, lit(at(4), Value::TRUE));
    let p = program(seq(0, vec![step, message(at(6), "never")]));
    let (result, events) = execute_on(&p, &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert_eq!(ops(&events), [r#"ping name="slow" time=9s fail=false"#]);
}

#[test]
fn a_cancellation_during_a_wait() {
    // exec ["flaky"]:
    //     policy:
    //         attempts: 3
    //         delay: 5s
    let step = ping(at(1), lit(at(1), Value::str("flaky")), 0, true)
        .policy(Policy::Attempts, lit(at(3), Value::int(3)))
        .policy(Policy::Delay, lit(at(4), Value::duration(5 * SECOND)));
    let (result, events) = execute_on(&program(seq(0, vec![step])), &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert_eq!(ops(&events), [r#"ping name="flaky" time=0s fail=true"#]);
    assert_eq!(result.duration, 3 * SECOND);
}

#[test]
fn a_cancellation_with_nested_hooks() {
    // main.rcl:
    //     group "outer":
    //         steps:
    //             lib:
    //                 on failure:
    //                     message "invocation"
    //             message "never"
    //         always:
    //             exec ["unlock"]       # 5s
    // lib.rcl:
    //     sleep 10s:
    //         always:
    //             message "module"
    //     message "never"
    let lib = |line: u32| Pos(29 + line);
    let module = Arc::new(Module {
        name: "lib".to_owned(),
        file: "lib.rcl".to_owned(),
        params: vec![],
        seq: hook(vec![
            sleep(lib(1), 10).always(hook(vec![message(lib(3), "module")])),
            message(lib(5), "never"),
        ]),
        operation: false,
        timeout: None,
        once: false,
    });
    let invoke =
        Invocation::module(module, at(5)).on_failure(hook(vec![message(at(7), "invocation")]));
    let unlock = ping(at(12), lit(at(12), Value::str("unlock")), 5, false);
    let outer = Invocation::group(
        Arc::new(seq(0, vec![invoke, message(at(9), "never")])),
        at(3),
    )
    .always(hook(vec![unlock]));
    let mut p = program(seq(0, vec![outer]));
    p.positions
        .extend((1..=10).map(|l| Position::new("lib.rcl", l, 1)));
    let (result, events) = execute_on(&p, &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 lib.rcl:1:1 [main.rcl:5:1]");
    assert_eq!(
        ops(&events),
        [
            "sleep duration=10s",
            r#"message text="module""#,
            r#"message text="invocation""#,
            r#"ping name="unlock" time=5s fail=false"#
        ]
    );
    // The cleanup is not ended by the cancellation that started it.
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("8s finished ping") && e.ends_with("success")),
        "{events:#?}"
    );
}

#[test]
fn a_cancellation_of_iterations_at_the_same_time() {
    // exec ["ping", s]:          # 9s each
    //     each: s in servers
    //     concurrency: 2
    //     always:
    //         message s
    let say = Invocation::new(&MESSAGE, at(9))
        .arg("text", var(at(9), 2, ELEMENT_SLOT))
        .unwrap();
    let step = ping_each(at(4), 0, |_| 9, |_| false)
        .each(lit(at(5), strs(&["a", "b", "c"])))
        .concurrency(lit(at(6), Value::int(2)))
        .always(hook(vec![say]));
    let (result, events) = execute_on(&program(seq(0, vec![step])), &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:4:1 []");
    let mut ran = ops(&events);
    ran.sort();
    assert_eq!(
        ran,
        [
            r#"message text="a""#,
            r#"message text="b""#,
            r#"ping name="a" time=9s fail=false"#,
            r#"ping name="b" time=9s fail=false"#
        ]
    );
}

#[test]
fn the_time_for_the_cleanup_of_a_canceled_run() {
    // group "g":
    //     steps:
    //         sleep 10s:
    //             always:
    //                 sleep 20s
    //                 message "in time"
    //                 sleep 20s
    //                 message "never"
    //     always:
    //         message "never"
    let inner = sleep(at(3), 10).always(hook(vec![
        sleep(at(5), 20),
        message(at(6), "in time"),
        sleep(at(7), 20),
        message(at(8), "never"),
    ]));
    let group = Invocation::group(Arc::new(seq(0, vec![inner])), at(1))
        .always(hook(vec![message(at(11), "never")]));
    let (result, events) = execute_on(&program(seq(0, vec![group])), &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:3:1 []");
    assert_eq!(
        ops(&events),
        [
            "sleep duration=10s",
            "sleep duration=20s",
            r#"message text="in time""#,
            "sleep duration=20s"
        ]
    );
    assert_eq!(result.duration, 33 * SECOND);
}

#[test]
fn a_cancellation_during_the_cleanup_after_a_deadline_gives_no_more_time() {
    // group "g":
    //     policy.timeout: 1m
    //     steps:
    //         exec ["first"]:            # 2m
    //             always:
    //                 sleep 15s
    //                 sleep 30s:
    //                     always:
    //                         sleep 5s
    //                         message "in time"
    //                         sleep 10s
    //                         message "never"
    let inner_hook = hook(vec![
        sleep(at(10), 5),
        message(at(11), "in time"),
        sleep(at(12), 10),
        message(at(13), "never"),
    ]);
    let first = ping(at(5), lit(at(5), Value::str("first")), 120, false).always(hook(vec![
        sleep(at(7), 15),
        sleep(at(8), 30).always(inner_hook),
    ]));
    let group = Invocation::group(Arc::new(seq(0, vec![first])), at(1))
        .policy(Policy::Timeout, lit(at(2), Value::duration(60 * SECOND)));
    let (result, events) = execute_on(&program(seq(0, vec![group])), &canceled_at(80));
    assert_eq!(error(&result), "RCL5004 main.rcl:8:1 []");
    assert_eq!(
        ops(&events),
        [
            r#"ping name="first" time=2m fail=false"#,
            "sleep duration=15s",
            "sleep duration=30s",
            "sleep duration=5s",
            r#"message text="in time""#,
            "sleep duration=10s"
        ]
    );
    assert_eq!(result.duration, 90 * SECOND);
}

/// Runs `p` on the clock of the system, with the requests to cancel at
/// the moments of `requests` after the start.
fn run_requested(p: &Program, requests: &[Duration]) -> (RunResult, Duration) {
    let clock = SystemClock::new();
    let canceler = clock.canceler();
    let requests = requests.to_vec();
    let requester = std::thread::spawn(move || {
        let start = Instant::now();
        for at in requests {
            std::thread::sleep(at.saturating_sub(start.elapsed()));
            canceler.request();
        }
    });
    let mut sink = Recorder::default();
    let mut env = Env {
        clock: &clock,
        sink: &mut sink,
        mode: &Run,
        target: &Local,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let start = Instant::now();
    let result = rcl_rt::engine::run(p, &mut env, vec![]);
    clock.finish();
    let took = start.elapsed();
    requester.join().unwrap();
    (result, took)
}

#[test]
fn a_second_request_ends_the_cleanup_at_once() {
    // sleep 1m:
    //     always:
    //         sleep 1m
    //         message "never"
    let step = sleep(at(1), 60).always(hook(vec![sleep(at(3), 60), message(at(4), "never")]));
    let p = program(seq(0, vec![step]));
    let (result, took) =
        run_requested(&p, &[Duration::from_millis(50), Duration::from_millis(150)]);
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// The process id that a shell wrote to `path`, once it is there.
fn pid_in(path: &std::path::Path) -> libc::pid_t {
    for _ in 0..500 {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse()
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no process id in {}", path.display());
}

fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: the signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A cancellation ends a local process with SIGTERM, and a process that
/// ignores SIGTERM with SIGKILL five seconds later. The program waits for
/// that before it ends.
#[test]
fn a_cancellation_ends_local_processes() {
    let dir = std::env::temp_dir().join(format!("rcl-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rows = [
        ("sleep", "exec sleep 60", Duration::from_secs(2)),
        (
            "stubborn",
            "trap '' TERM; while :; do sleep 1; done",
            Duration::from_secs(8),
        ),
    ];
    for (name, script, within) in rows {
        let pidfile = dir.join(name);
        let _ = std::fs::remove_file(&pidfile);
        let line = format!("echo $$ > '{}'; {script}", pidfile.display());
        let cmd = Value::list(vec![Value::str("sh"), Value::str("-c"), Value::str(&line)]);
        let exec = Invocation::new(&EXEC, at(1))
            .arg("cmd", lit(at(1), cmd))
            .unwrap();
        let p = program(seq(0, vec![exec]));
        let watcher = {
            let pidfile = pidfile.clone();
            std::thread::spawn(move || pid_in(&pidfile))
        };
        let (result, took) = run_requested(&p, &[Duration::from_millis(300)]);
        let pid = watcher.join().unwrap();
        assert_eq!(
            result.error.as_ref().unwrap().code,
            Code::CANCELED,
            "{name}"
        );
        assert!(took < within, "{name}: {took:?}");
        assert!(!alive(pid), "{name}: the process {pid} is still there");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// No try starts after the cancellation, also without a wait between the
/// tries.
#[test]
fn no_try_starts_after_the_cancellation() {
    // exec ["flaky"]:         # fails after 3s
    //     policy:
    //         attempts: 3
    let step = ping(at(1), lit(at(1), Value::str("flaky")), 3, true)
        .policy(Policy::Attempts, lit(at(3), Value::int(3)));
    let (result, events) = execute_on(&program(seq(0, vec![step])), &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert_eq!(ops(&events), [r#"ping name="flaky" time=3s fail=true"#]);
}

#[test]
fn a_canceled_hook_step_after_another_failed_hook() {
    // exec ["broken"]:          # fails after 1s
    //     on failure:
    //         exec ["oops"]     # fails at once
    //     always:
    //         sleep 10s
    let step = ping(at(1), lit(at(1), Value::str("broken")), 1, true)
        .on_failure(hook(vec![ping(
            at(3),
            lit(at(3), Value::str("oops")),
            0,
            true,
        )]))
        .always(hook(vec![sleep(at(5), 10)]));
    let (result, _) = execute_on(&program(seq(0, vec![step])), &canceled_at(3));
    assert_eq!(error(&result), "RCL5004 main.rcl:5:1 []");
}

#[test]
fn a_canceled_hook_step_keeps_the_end_of_its_cleanup() {
    // group "outer":
    //     steps:
    //         group "inner":
    //             policy.timeout: 20s
    //             steps:
    //                 sleep 60s:
    //                     always:
    //                         sleep 60s
    //     always:
    //         sleep 60s
    let inner_step = sleep(at(6), 60).always(hook(vec![sleep(at(8), 60)]));
    let inner = Invocation::group(Arc::new(seq(0, vec![inner_step])), at(3))
        .policy(Policy::Timeout, lit(at(4), Value::duration(20 * SECOND)));
    let outer = Invocation::group(Arc::new(seq(0, vec![inner])), at(1))
        .always(hook(vec![sleep(at(10), 60)]));
    let (result, events) = execute_on(&program(seq(0, vec![outer])), &canceled_at(40));
    assert_eq!(error(&result), "RCL5004 main.rcl:8:1 []");
    assert_eq!(
        ops(&events),
        [
            "sleep duration=1m",
            "sleep duration=1m",
            "sleep duration=1m"
        ]
    );
    // The cleanup after the deadline ends at 50s, and the cancellation at
    // 40s gives the hooks of the outer group no more time.
    assert_eq!(result.duration, 50 * SECOND);
}

/// An operation whose check of the paths of its contract takes 300 ms
/// of real time. It counts its tries.
struct SlowCheck;

static SLOW_CHECK_TRIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

rcl_rt::result_type!(SLOW_CHECK_RESULT, "slowCheck", []);

static SLOW_CHECK_INFO: rcl_rt::engine::OpInfo = rcl_rt::engine::OpInfo {
    contract: "test",
    name: "slowCheck",
    args: &[],
    host: false,
    machine: None,
    sensitive: &[],
    result: &SLOW_CHECK_RESULT,
    timeout: None,
    changed: rcl_rt::engine::Changed::Computed,
    planning: rcl_rt::engine::Planning::No,
    application: false,
    reconciliation: false,
    cancellation: false,
    diff: false,
    form_of: None,
};

impl rcl_rt::engine::Operation for SlowCheck {
    fn info(&self) -> &'static rcl_rt::engine::OpInfo {
        &SLOW_CHECK_INFO
    }

    fn should_skip(
        &self,
        _machine: &dyn rcl_rt::host::Machine,
        _args: &rcl_rt::engine::Args,
        _watch: &rcl_rt::clock::Watch<'_>,
    ) -> Result<bool, rcl_rt::engine::Failure> {
        std::thread::sleep(Duration::from_millis(300));
        Ok(false)
    }

    fn perform(
        &self,
        _cx: &mut rcl_rt::engine::OpCx<'_>,
        _args: &rcl_rt::engine::Args,
    ) -> rcl_rt::engine::Outcome {
        SLOW_CHECK_TRIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        rcl_rt::engine::Outcome::success(Some(false), Vec::new())
    }
}

static SLOW_CHECK: SlowCheck = SlowCheck;

/// A cancellation during the check of the paths starts no try.
#[test]
fn no_try_starts_after_a_cancellation_during_the_check() {
    let p = program(seq(0, vec![Invocation::new(&SLOW_CHECK, at(1))]));
    let (result, _) = run_requested(&p, &[Duration::from_millis(100)]);
    assert_eq!(error(&result), "RCL5004 main.rcl:1:1 []");
    assert_eq!(
        SLOW_CHECK_TRIES.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

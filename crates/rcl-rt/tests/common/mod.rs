//! What the tests of repetition and of steps at the same time share: a
//! clock that moves when no thread of the run can go on, an operation that
//! takes time, and a sink that records the events as short lines.

// Each test file uses a part of this module.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use rcl_rt::clock::{Cancellation, Clock, Timestamp, Waited};
use rcl_rt::engine::mode::Run;
use rcl_rt::engine::{
    Args, ELEMENT_SLOT, Env, Expr, FIRST_SLOT, Failure, Invocation, OpCx, OpInfo, Operation,
    Outcome, Program, Progress, RESULT_SLOT, RunResult, Scenario, Sequence, Settings, Step, Stop,
};
use rcl_rt::engine::{Changed, Planning};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::Machine;
use rcl_rt::host::scripted::Scripted;
use rcl_rt::message::Quote;
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, EvalError, Pos};

pub const SECOND: i64 = 1_000_000_000;

/// A clock of virtual time for runs with threads. A thread that sleeps
/// waits until the clock reaches the end of its sleep. The clock moves to
/// the earliest end when no thread of the run can go on: every thread
/// sleeps, waits for its workers, or has ended (design/runtime.md, section
/// 13.7).
pub struct Virtual {
    state: Mutex<State>,
    moved: Condvar,
    /// The moment of the cancellation of the run, or `None`.
    cancel_at: Option<i64>,
}

struct State {
    now: i64,
    /// The threads of the run that can go on. The thread of the run counts
    /// from the start.
    running: usize,
    /// The ends of the sleeps that are not over.
    sleepers: Vec<i64>,
}

impl Virtual {
    pub fn new() -> Virtual {
        Virtual {
            state: Mutex::new(State {
                now: 0,
                running: 1,
                sleepers: Vec::new(),
            }),
            moved: Condvar::new(),
            cancel_at: None,
        }
    }

    /// The same clock, on which the run is canceled at `nanos`.
    pub fn canceling_at(mut self, nanos: i64) -> Virtual {
        self.cancel_at = Some(nanos);
        self
    }

    /// Waits until the clock reaches `end`.
    fn wait_until(&self, end: i64) {
        let mut state = self.lock();
        if end <= state.now {
            return;
        }
        state.sleepers.push(end);
        state.running -= 1;
        self.settle(&mut state);
        while state.now < end {
            state = self
                .moved
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves the clock while no thread can go on and a sleep is not over.
    fn settle(&self, state: &mut State) {
        while state.running == 0 {
            let Some(&next) = state.sleepers.iter().min() else {
                break;
            };
            state.now = next;
            let before = state.sleepers.len();
            state.sleepers.retain(|&end| end > next);
            state.running += before - state.sleepers.len();
            self.moved.notify_all();
        }
    }
}

impl Clock for Virtual {
    fn elapsed(&self) -> i64 {
        self.lock().now
    }

    fn now(&self) -> Timestamp {
        let now = self.lock().now;
        Timestamp {
            secs: now.div_euclid(SECOND),
            nanos: u32::try_from(now.rem_euclid(SECOND)).unwrap(),
        }
    }

    fn sleep(&self, nanos: i64) -> bool {
        let now = self.elapsed();
        let end = now + nanos.max(0);
        match self.cancel_at {
            // A wait that ends at the moment of the cancellation keeps its
            // result.
            Some(at) if at < end => {
                self.wait_until(at);
                false
            }
            _ => {
                self.wait_until(end);
                true
            }
        }
    }

    fn sleep_in_cleanup(&self, nanos: i64) -> bool {
        let now = self.elapsed();
        self.wait_until(now + nanos.max(0));
        true
    }

    fn canceled(&self) -> bool {
        self.cancellation() != Cancellation::Running
    }

    fn cancellation(&self) -> Cancellation {
        match self.cancel_at {
            Some(at) if self.elapsed() >= at => Cancellation::Canceled(at),
            _ => Cancellation::Running,
        }
    }

    fn worker(&self, started: bool) {
        let mut state = self.lock();
        if started {
            state.running += 1;
        } else {
            state.running -= 1;
            self.settle(&mut state);
        }
    }

    fn waiting(&self, waiting: bool) {
        let mut state = self.lock();
        if waiting {
            state.running -= 1;
            self.settle(&mut state);
        } else {
            state.running += 1;
        }
    }
}

rcl_rt::result_type!(PING_RESULT, "ping", ["text"]);

/// Takes the time of its argument `time`, then succeeds with its argument
/// `name` as the result field `text`, or fails with RCL5101 if its argument
/// `fail` is true. Its argument `changed` gives `changed`. A deadline ends
/// it with RCL5003.
pub struct Ping;

pub static PING: Ping = Ping;

static PING_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "ping",
    args: &["name", "time", "fail", "changed"],
    host: false,
    machine: None,
    result: &PING_RESULT,
    timeout: None,
    reconciliation: false,
    form_of: None,
    manages: None,
};

/// The pings that run now, and the most that ran at the same time.
pub static RUNNING: AtomicUsize = AtomicUsize::new(0);
pub static MOST: AtomicUsize = AtomicUsize::new(0);

impl Operation for Ping {
    fn info(&self) -> &'static OpInfo {
        &PING_INFO
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        let now = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
        MOST.fetch_max(now, Ordering::SeqCst);
        let waited = cx.watch().wait(args.get(1).as_duration().unwrap_or(0));
        RUNNING.fetch_sub(1, Ordering::SeqCst);
        let changed = Some(args.get(3).as_bool().unwrap_or(false));
        let stop = match waited {
            Waited::Done => None,
            Waited::Deadline => Some(Code::TIMEOUT),
            Waited::Canceled => Some(Code::CANCELED),
        };
        if let Some(code) = stop {
            return Outcome::failure(
                Failure::new(code, Progress::Unknown, "ended before its time passed"),
                changed,
            );
        }
        if args.get(2).as_bool() == Some(true) {
            let name = Quote::new(args.get(0).as_str().unwrap_or_default(), true);
            return Outcome::failure(
                Failure::new(
                    Code::UNACCEPTED_EXIT_CODE,
                    Progress::Completed,
                    rcl_rt::say!("no answer from {}", name),
                ),
                changed,
            );
        }
        Outcome::success(changed, vec![args.get(0).clone()])
    }
}

/// Records the start and the end of every execution as a short line.
#[derive(Default)]
pub struct Recorder {
    pub lines: Vec<String>,
}

fn place(index: Option<usize>, key: Option<&str>) -> String {
    match (index, key) {
        (Some(i), Some(k)) => format!(" #{i}:{k}"),
        (Some(i), None) => format!(" #{i}"),
        _ => String::new(),
    }
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Started {
                time, step, args, ..
            } => {
                let args: Vec<String> = args
                    .iter()
                    .filter(|(_, v)| !v.is_missing())
                    .map(|(n, v)| format!("{n}={}", notation::write(v)))
                    .collect();
                format!(
                    "{}s started {} {}{} [{}]",
                    time.secs,
                    step.operation,
                    step.at,
                    place(step.index, step.key.and_then(Value::as_str)),
                    args.join(" ")
                )
            }
            Event::Finished {
                time, step, result, ..
            } => {
                let status = result
                    .as_record()
                    .and_then(|r| r.field("status"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                format!(
                    "{}s finished {} {}{} {status}",
                    time.secs,
                    step.operation,
                    step.at,
                    place(step.index, step.key.and_then(Value::as_str)),
                )
            }
            _ => return,
        };
        self.lines.push(line);
    }
}

/// The names of the pings and the texts of the notes that started, in
/// their order: `ping a`.
pub fn calls(events: &[String]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            let (_, rest) = e.split_once(" started ")?;
            let (op, rest) = rest.split_once(' ')?;
            let name = rest.split_once("name=\"").or(rest.split_once("text=\""))?.1;
            Some(format!(
                "{op} {}",
                name.split('"').next().unwrap_or_default()
            ))
        })
        .collect()
}

/// The position of a line of main.rcl.
pub fn at(line: u32) -> Pos {
    Pos(line - 1)
}

pub fn lit(pos: Pos, v: Value) -> Expr {
    Expr::new(pos, move |_, _| Ok(v.clone()))
}

/// A variable at a depth and a slot.
pub fn var(pos: Pos, depth: usize, slot: usize) -> Expr {
    Expr::new(pos, move |_, f| Ok(f.get(depth, slot).clone()))
}

/// The element of the iteration, read with the frame of its step.
pub fn element(pos: Pos) -> Expr {
    var(pos, 0, ELEMENT_SLOT)
}

/// The index or the key of the iteration.
pub fn first(pos: Pos) -> Expr {
    var(pos, 0, FIRST_SLOT)
}

/// A field of `result` in a property of the step.
pub fn result_field(pos: Pos, name: &'static str) -> Expr {
    Expr::new(pos, move |_, f| {
        Ok(f.get(0, RESULT_SLOT)
            .as_record()
            .and_then(|r| r.field(name).cloned())
            .unwrap_or(Value::MISSING))
    })
}

/// An expression that fails with RCL4005 at `pos` when `when` holds for
/// the element of the iteration.
pub fn broken_for(pos: Pos, when: &'static str) -> Expr {
    Expr::new(pos, move |_, f| {
        if f.get(0, ELEMENT_SLOT).as_str() == Some(when) {
            Err(Stop::Error(EvalError::new(
                Code::INVALID_ARGUMENT,
                pos,
                "broken",
            )))
        } else {
            Ok(Value::TRUE)
        }
    })
}

pub fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

/// `ping name` that takes `secs` seconds and fails if `fail` holds.
pub fn ping(pos: Pos, name: Expr, secs: i64, fail: bool) -> Invocation {
    Invocation::new(&PING, pos)
        .arg("name", name)
        .unwrap()
        .arg("time", lit(pos, Value::duration(secs * SECOND)))
        .unwrap()
        .arg("fail", lit(pos, Value::bool(fail)))
        .unwrap()
}

/// `ping element` for every element, where the element is `depth` frames
/// out: 0 for a repeated operation, 2 for a step of a repeated group. The
/// element takes `secs(element)` seconds and fails if `fail(element)`.
pub fn ping_each(
    pos: Pos,
    depth: usize,
    secs: fn(&str) -> i64,
    fail: fn(&str) -> bool,
) -> Invocation {
    let name = var(pos, depth, ELEMENT_SLOT);
    let time = Expr::new(pos, move |_, f| {
        let name = f.get(depth, ELEMENT_SLOT).as_str().unwrap_or_default();
        Ok(Value::duration(secs(name) * SECOND))
    });
    let failed = Expr::new(pos, move |_, f| {
        let name = f.get(depth, ELEMENT_SLOT).as_str().unwrap_or_default();
        Ok(Value::bool(fail(name)))
    });
    Invocation::new(&PING, pos)
        .arg("name", name)
        .unwrap()
        .arg("time", time)
        .unwrap()
        .arg("fail", failed)
        .unwrap()
}

/// `ping` with a name made from the element `depth` frames out.
pub fn say(pos: Pos, depth: usize, make: fn(&str) -> String) -> Invocation {
    let name = Expr::new(pos, move |_, f| {
        let element = f.get(depth, ELEMENT_SLOT);
        let element = match element.as_str() {
            Some(s) => s.to_owned(),
            None => notation::write(element),
        };
        Ok(Value::str(&make(&element)))
    });
    Invocation::new(&PING, pos).arg("name", name).unwrap()
}

pub fn seq(slots: usize, steps: Vec<Invocation>) -> Sequence {
    Sequence::new(slots, steps.into_iter().map(Step::Invoke).collect())
}

pub fn program(seq: Sequence) -> Program {
    Program {
        positions: (1..=30).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq,
        },
    }
}

/// Runs `p` with a virtual clock. Gives the result and the events.
pub fn execute(p: &Program) -> (RunResult, Vec<String>) {
    execute_on(p, &Virtual::new())
}

/// Runs `p` with `clock`.
pub fn execute_on(p: &Program, clock: &dyn Clock) -> (RunResult, Vec<String>) {
    execute_with(p, clock, &Scripted::new("web", vec![]))
}

/// Runs `p` with `clock` on `machine`.
pub fn execute_with(
    p: &Program,
    clock: &dyn Clock,
    machine: &dyn Machine,
) -> (RunResult, Vec<String>) {
    let mut sink = Recorder::default();
    let mut env = Env {
        clock,
        sink: &mut sink,
        mode: &Run,
        target: machine,
        provider: &rcl_rt::session::Direct::default(),
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = run(p, &mut env);
    (result, sink.lines)
}

fn run(p: &Program, env: &mut Env<'_>) -> RunResult {
    rcl_rt::engine::run(p, env, vec![None; p.scenario.params.len()])
}

/// A field of a record.
pub fn get<'v>(v: &'v Value, name: &str) -> &'v Value {
    v.as_record()
        .and_then(|r| r.field(name))
        .unwrap_or_else(|| panic!("no field {name} in {}", notation::write(v)))
}

pub fn text(v: &Value) -> String {
    notation::write(v)
}

//! Sessions in the engine (design/runtime.md, sections 13.17 to 13.20):
//! the target, the opening at the first need with up to three tries, one
//! opening for operations that wait, a lost connection, the closing in the
//! reverse order of the rows, the settings and `once: session`. A provider
//! of the test opens the sessions: it names the machine of each try and
//! fails the tries that a row of the test scripts.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use common::*;
use rcl_rt::clock::{Clock, Waited, Watch};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{
    Args, Binding, Changed, Env, Expr, Invocation, Match, Module, OpCx, OpInfo, Operation, Outcome,
    Planning, Policy, Program, RunResult, Sensitive, Sequence, SessionAddr, SessionKind,
    SessionRow, Settings, Step, Stop,
};
use rcl_rt::event::json::Json;
use rcl_rt::event::{Event, RunStatus, Sink};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::host::{ExecRequest, ExecResult, Failure, FileInfo, Machine, Progress, Stream};
use rcl_rt::op::{EXEC, REBOOT, SLEEP};
use rcl_rt::session::sudo::SUDO;
use rcl_rt::session::{
    Below, Connection, Constant, Means, Opened, Profile, Provider, SessionInfo, SessionType,
    Setting, SettingType, Settings as Bound,
};
use rcl_rt::value::Value;
use rcl_rt::{Code, EvalError, say};

/// A type that reaches its machine by the setting `host`, as `ssh` does.
/// It waits for a machine for the time of its second part.
struct Remote(&'static SessionInfo, Option<i64>);

/// The settings of the types of the test.
const SETTINGS: &[Setting] = &[
    Setting {
        name: "host",
        ty: SettingType::String,
        sensitive: Sensitive::Reject,
        default: None,
        minimum: None,
        maximum: None,
        choices: &[],
    },
    Setting {
        name: "port",
        ty: SettingType::Int,
        sensitive: Sensitive::Reject,
        default: Some(Constant::Int(22)),
        minimum: Some(1),
        maximum: Some(65535),
        choices: &[],
    },
];

static REMOTE_INFO: SessionInfo = SessionInfo {
    contract: "test",
    name: "remote",
    settings: SETTINGS,
    via: None,
    // A session of the type names its profile with a setting, as `ssh`
    // does: it is never the machine of the program.
    profile: Profile::Argument(0),
    reconnect: true,
    concurrent: true,
};

/// A type without the capabilities `reconnect` and `concurrentOperations`.
static SERIAL_INFO: SessionInfo = SessionInfo {
    contract: "test",
    name: "serial",
    settings: SETTINGS,
    via: None,
    profile: Profile::Argument(0),
    reconnect: false,
    concurrent: false,
};

static REMOTE: Remote = Remote(&REMOTE_INFO, None);
static PATIENT: Remote = Remote(&REMOTE_INFO, Some(20 * SECOND));
static SERIAL: Remote = Remote(&SERIAL_INFO, None);

impl SessionType for Remote {
    fn info(&self) -> &'static SessionInfo {
        self.0
    }

    fn open(&self, _: &Bound, _: Below<'_>, _: &Watch<'_>, _: &Means) -> Opened {
        unreachable!("the provider of the test opens every session")
    }

    fn reconnect_timeout(&self, _: &Bound) -> Option<i64> {
        self.1
    }
}

/// What the provider does.
#[derive(Default)]
struct Lab {
    /// The failures of the next tries, by machine, in their order. `None`
    /// lets a try succeed.
    script: Mutex<Vec<(&'static str, Option<Code>)>>,
    /// The kernels that the next connections report, by machine, in
    /// their order. A connection without an entry reports none.
    kernels: Mutex<Vec<(&'static str, &'static str)>>,
    /// How long a try takes.
    takes: i64,
    /// The tries and the closings, in their order.
    log: Arc<Mutex<Vec<String>>>,
    /// How often a machine was restarted: the boot id of all machines.
    boots: Arc<AtomicUsize>,
    /// What the closing of a connection fails with.
    closing: Option<&'static str>,
}

impl Lab {
    fn failing(script: &[(&'static str, Code)]) -> Lab {
        Lab {
            script: Mutex::new(script.iter().map(|(m, c)| (*m, Some(*c))).collect()),
            ..Lab::default()
        }
    }

    fn log(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Provider for Lab {
    fn open(
        &self,
        ty: &'static dyn SessionType,
        settings: &Bound,
        below: Below<'_>,
        watch: &Watch<'_>,
    ) -> Opened {
        let info = ty.info();
        let machine = if info.name == "sudo" {
            format!(
                "{}@{}",
                settings.text(1).unwrap_or("root"),
                below.machine_name().unwrap_or("?")
            )
        } else {
            settings.text(0).unwrap_or("?").to_owned()
        };
        if self.takes > 0 && watch.wait(self.takes) != Waited::Done {
            return Opened::failed(
                &machine,
                Failure::new(Code::HOST_UNREACHABLE, Progress::NotStarted, "timed out"),
            );
        }
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        log.push(format!("open {machine}"));
        drop(log);
        let mut script = self.script.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = script.iter().position(|(m, _)| *m == machine) {
            let (_, code) = script.remove(i);
            if let Some(code) = code {
                let message = say!("scripted for {}", machine);
                return Opened::failed(&machine, Failure::new(code, Progress::NotStarted, message));
            }
        }
        drop(script);
        let mut kernels = self.kernels.lock().unwrap_or_else(PoisonError::into_inner);
        let mut scripted = Scripted::new(&machine, vec![]);
        if let Some(i) = kernels.iter().position(|(m, _)| *m == machine) {
            scripted = scripted.with_kernel(kernels.remove(i).1);
        }
        Opened {
            machine: machine.clone(),
            connection: Ok(Arc::new(Lane {
                machine: System {
                    scripted,
                    boots: Arc::clone(&self.boots),
                },
                log: Arc::clone(&self.log),
                closing: self.closing,
            })),
        }
    }
}

/// A scripted machine that can restart.
struct System {
    scripted: Scripted,
    boots: Arc<AtomicUsize>,
}

impl Machine for System {
    fn name(&self) -> &str {
        self.scripted.name()
    }

    fn kernel(&self) -> Option<&str> {
        self.scripted.kernel()
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.scripted.exec(request, watch, output)
    }

    fn stat(&self, _: &str, _: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        Err(Failure::new(
            Code::CONNECTION_LOST,
            Progress::Unknown,
            "scripted",
        ))
    }

    fn boot_id(&self, _: &Watch<'_>) -> Result<String, Failure> {
        Ok(self.boots.load(Ordering::SeqCst).to_string())
    }

    fn reboot(&self, _: &Watch<'_>) -> Result<(), Failure> {
        self.boots.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A connection of the provider of the test.
struct Lane {
    machine: System,
    log: Arc<Mutex<Vec<String>>>,
    closing: Option<&'static str>,
}

impl Connection for Lane {
    fn machine(&self) -> &dyn Machine {
        &self.machine
    }

    fn close(&self) -> Result<(), String> {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("close {}", self.machine.name()));
        self.closing.map_or(Ok(()), |why| Err(why.to_owned()))
    }
}

rcl_rt::result_type!(WHERE_RESULT, "where", []);

/// An operation of `host`: its output is the name of its machine. It fails
/// with the code of its argument `fail`, after `time`, and says that it
/// changed something if `changed` is true.
struct Where;

static WHERE: Where = Where;

static WHERE_INFO: OpInfo = OpInfo {
    sensitive: &[],
    changed: Changed::Computed,
    planning: Planning::No,
    application: false,
    cancellation: false,
    diff: false,
    contract: "test",
    name: "where",
    args: &["fail", "time", "changed"],
    host: true,
    machine: None,
    result: &WHERE_RESULT,
    timeout: None,
    reconciliation: false,
    form_of: None,
    manages: None,
};

impl Operation for Where {
    fn info(&self) -> &'static OpInfo {
        &WHERE_INFO
    }

    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome {
        if let Some(time) = args.get(1).as_duration() {
            cx.watch().wait(time);
        }
        if let Some(code) = args.get(0).as_int() {
            return Outcome::failure(
                Failure::new(
                    Code(u16::try_from(code).unwrap()),
                    Progress::Unknown,
                    "scripted",
                ),
                None,
            );
        }
        let changed = args.get(2).as_bool().unwrap_or(false);
        let mut outcome = Outcome::success(Some(changed), Vec::new());
        outcome.output = Value::str(cx.machine.name());
        outcome
    }
}

/// An operation of `host` that only reads, so that a dry run performs it.
/// Its output is the name of its machine.
struct Look;

static LOOK: Look = Look;

static LOOK_INFO: OpInfo = OpInfo {
    planning: Planning::Yes,
    name: "look",
    args: &[],
    manages: None,
    ..WHERE_INFO
};

impl Operation for Look {
    fn info(&self) -> &'static OpInfo {
        &LOOK_INFO
    }

    fn perform(&self, cx: &mut OpCx<'_>, _: &Args) -> Outcome {
        let mut outcome = Outcome::success(Some(false), Vec::new());
        outcome.output = Value::str(cx.machine.name());
        outcome
    }
}

/// `where` at `line`.
fn here(line: u32) -> Invocation {
    Invocation::new(&WHERE, at(line))
}

/// `where` at `line` that fails with `code`.
fn failing(line: u32, code: Code) -> Invocation {
    here(line)
        .arg("fail", lit(at(line), Value::int(code.0.into())))
        .unwrap()
}

/// A row of `sessions` named `name` that reaches `host`.
fn remote(name: &str) -> SessionRow {
    SessionRow::new(SessionKind::Managed, name, Some(&REMOTE))
}

/// The step that binds the row `row` with `host`.
fn bind(row: usize, line: u32, host: &str) -> Step {
    Step::Session(Binding {
        row,
        pos: at(line),
        args: vec![(0, lit(at(line), Value::str(host)))],
    })
}

/// A row of this sequence.
fn row(index: usize) -> SessionAddr {
    SessionAddr::Row { outward: 0, index }
}

/// A row of the sequence around this one.
fn outer(index: usize) -> SessionAddr {
    SessionAddr::Row { outward: 1, index }
}

/// A sequence with session rows and steps.
fn steps(rows: Vec<SessionRow>, steps: Vec<Step>) -> Sequence {
    let mut seq = Sequence::new(0, steps);
    seq.sessions = rows;
    seq
}

/// The events of sessions and the machines of steps, as short lines.
#[derive(Default)]
struct Lines(Vec<String>);

impl Sink for Lines {
    fn event(&mut self, event: &Event<'_>) {
        let line = match event {
            Event::Opening {
                time,
                at,
                session,
                machine,
                ..
            } => format!("{}s opening {session} {machine} {at}", time.secs),
            Event::Closed {
                time,
                session,
                machine,
                error,
            } => format!(
                "{}s closed {session} {machine}{}",
                time.secs,
                error.map(|e| format!(" {e}")).unwrap_or_default()
            ),
            Event::Waiting {
                time,
                session: Some(session),
                wait,
                ..
            } => format!("{}s waiting {session} {}s", time.secs, wait / SECOND),
            Event::Started { time, step, .. } => format!(
                "{}s started {} {} {}",
                time.secs,
                step.operation,
                step.at,
                step.machine.unwrap_or("-")
            ),
            Event::Finished {
                time, step, result, ..
            } => {
                let field = |name| {
                    result
                        .as_record()
                        .and_then(|r| r.field(name))
                        .map(rcl_rt::value::notation::write)
                        .unwrap_or_default()
                };
                format!(
                    "{}s finished {} {} {} {} {}",
                    time.secs,
                    step.operation,
                    step.at,
                    step.machine.unwrap_or("-"),
                    field("status"),
                    field("outcome"),
                )
            }
            _ => return,
        };
        self.0.push(line);
    }
}

/// Runs `p` with the provider `lab`, on the machine of the program
/// `local`. Gives the result and the lines.
fn go(p: &Program, lab: &Lab, clock: &dyn Clock) -> (RunResult, Vec<String>) {
    go_in(p, lab, clock, &Run)
}

/// Runs `p` in the mode `mode`.
fn go_in(p: &Program, lab: &Lab, clock: &dyn Clock, mode: &dyn Mode) -> (RunResult, Vec<String>) {
    let target = Scripted::new("local", vec![]);
    let mut sink = Lines::default();
    let mut env = Env {
        clock,
        sink: &mut sink,
        mode,
        target: &target,
        provider: lab,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = rcl_rt::engine::run(p, &mut env, Vec::new());
    (result, sink.0)
}

fn error(result: &RunResult) -> (Code, String) {
    let e = result.error.as_ref().expect("the run failed");
    (
        e.code,
        e.at.as_ref().map(ToString::to_string).unwrap_or_default(),
    )
}

/// An operation works on the session before its head, and on the target
/// without one. The session opens at its first need, once, and closes when
/// the run of its sequence ends (sessions.md, sections 2.2 and 2.4).
#[test]
fn an_operation_works_on_the_session_before_its_head() {
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(here(2)),
            Step::Invoke(here(3).target(row(0))),
            Step::Invoke(here(4).target(row(0))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "0s started where main.rcl:2:1 local",
            "0s finished where main.rcl:2:1 local \"success\" \"completed\"",
            "0s opening web web01 main.rcl:3:1",
            "0s started where main.rcl:3:1 web01",
            "0s finished where main.rcl:3:1 web01 \"success\" \"completed\"",
            "0s started where main.rcl:4:1 web01",
            "0s finished where main.rcl:4:1 web01 \"success\" \"completed\"",
            "0s closed web web01",
        ]
    );
    assert_eq!(lab.log(), ["open web01", "close web01"]);
}

/// A session that is never needed is never opened and never closed.
#[test]
fn a_session_that_no_step_needs_stays_idle() {
    let p = program(steps(
        vec![remote("web")],
        vec![bind(0, 1, "web01"), Step::Invoke(here(2))],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success);
    assert!(lines.iter().all(|l| !l.contains("web01")), "{lines:#?}");
    assert!(lab.log().is_empty());
}

/// `sudo` works through the target without `via`, and through the row of
/// `via` with it. The session below opens first, and the sessions close in
/// the reverse order of the rows. The machine of `sudo` is the user and the
/// machine below.
#[test]
fn a_session_opens_through_the_session_below_and_closes_before_it() {
    let p = program(steps(
        vec![
            remote("web"),
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
            SessionRow::new(SessionKind::Undeclared, "sudo", Some(&SUDO)),
        ],
        vec![
            bind(0, 1, "web01"),
            Step::Session(Binding {
                row: 1,
                pos: at(2),
                args: vec![],
            }),
            Step::Invoke(here(3).target(row(1))),
            Step::Invoke(here(4).target(row(2))),
            Step::Invoke(here(5).target(row(0))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    let sessions: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("opening") || l.contains("closed"))
        .collect();
    assert_eq!(
        sessions,
        [
            "0s opening web web01 main.rcl:3:1",
            "0s opening root root@web01 main.rcl:3:1",
            "0s opening sudo root@local main.rcl:4:1",
            "0s closed sudo root@local",
            "0s closed root root@web01",
            "0s closed web web01",
        ]
    );
}

/// Only `RCL5301` leads to a further try to open, after one second and
/// then three, each with a `waiting` event of the session. A try that
/// opens nothing has no `started`; its failure has the outcome
/// `notStarted` (sessions.md, sections 6.1 and 6.3).
#[test]
fn an_unreachable_machine_is_tried_three_times() {
    let rows = [
        (
            vec![Code::HOST_UNREACHABLE, Code::HOST_UNREACHABLE],
            Ok(4),
            vec![
                "0s opening web web01 main.rcl:2:1",
                "0s waiting web 1s",
                "1s opening web web01 main.rcl:2:1",
                "1s waiting web 3s",
                "4s opening web web01 main.rcl:2:1",
                "4s started where main.rcl:2:1 web01",
                "4s finished where main.rcl:2:1 web01 \"success\" \"completed\"",
                "4s closed web web01",
            ],
        ),
        (
            vec![Code::HOST_UNREACHABLE; 3],
            Err(Code::HOST_UNREACHABLE),
            vec![
                "0s opening web web01 main.rcl:2:1",
                "0s waiting web 1s",
                "1s opening web web01 main.rcl:2:1",
                "1s waiting web 3s",
                "4s opening web web01 main.rcl:2:1",
                "4s finished where main.rcl:2:1 - \"failed\" \"notStarted\"",
            ],
        ),
        (
            vec![Code::AUTHENTICATION_FAILED],
            Err(Code::AUTHENTICATION_FAILED),
            vec![
                "0s opening web web01 main.rcl:2:1",
                "0s finished where main.rcl:2:1 - \"failed\" \"notStarted\"",
            ],
        ),
    ];
    for (script, want, lines_want) in rows {
        let p = program(steps(
            vec![remote("web")],
            vec![bind(0, 1, "web01"), Step::Invoke(here(2).target(row(0)))],
        ));
        let script: Vec<(&str, Code)> = script.into_iter().map(|c| ("web01", c)).collect();
        let lab = Lab::failing(&script);
        let (result, lines) = go(&p, &lab, &Virtual::new());
        assert_eq!(lines, lines_want, "{script:?}");
        match want {
            Ok(_) => assert_eq!(result.status, RunStatus::Success),
            Err(code) => assert_eq!(error(&result), (code, "main.rcl:2:1".to_owned())),
        }
    }
}

/// A failed opening is a try of the operation: `attempts` tries it again,
/// unless the code is never tried again (execution.md, section 3.2).
#[test]
fn a_failed_opening_is_a_try_of_the_operation() {
    let rows = [
        (Code::HOST_UNREACHABLE, 4, true),
        (Code::HOST_KEY_REJECTED, 1, false),
        (Code::AUTHENTICATION_FAILED, 1, false),
        (Code::ELEVATION_FAILED, 1, false),
    ];
    for (code, opened, ok) in rows {
        let p = program(steps(
            vec![remote("web")],
            vec![
                bind(0, 1, "web01"),
                Step::Invoke(
                    here(2)
                        .target(row(0))
                        .policy(Policy::Attempts, lit(at(2), Value::int(2))),
                ),
            ],
        ));
        let lab = Lab::failing(&[("web01", code), ("web01", code), ("web01", code)]);
        let (result, lines) = go(&p, &lab, &Virtual::new());
        let tries = lab.log().iter().filter(|l| l.starts_with("open")).count();
        assert_eq!(tries, opened, "{code:?}: {lines:#?}");
        assert_eq!(result.status == RunStatus::Success, ok, "{code:?}");
    }
}

/// A module with `sensitive: true` gives its session a private value, which
/// no setting declares as sensitive. Neither the failure of the opening nor
/// that of the closing quotes it (secrets.md, section 7.1).
#[test]
fn the_messages_of_a_session_inside_a_private_module_quote_nothing() {
    for (private, script) in [
        (false, vec![("web01", Code::AUTHENTICATION_FAILED)]),
        (true, vec![("web01", Code::AUTHENTICATION_FAILED)]),
        (false, vec![]),
        (true, vec![]),
    ] {
        let module = Module {
            name: "deploy".to_owned(),
            file: "deploy.rcl".to_owned(),
            params: vec![],
            seq: Arc::new(steps(
                vec![remote("web")],
                vec![bind(0, 1, "web01"), Step::Invoke(here(2).target(row(0)))],
            )),
            operation: false,
            timeout: None,
            once: false,
            manages: None,
        };
        let mut step = Invocation::module(Arc::new(module), at(3));
        if private {
            step = step.private();
        }
        let lab = Lab {
            closing: Some("web01 hung up"),
            ..Lab::failing(&script)
        };
        let p = program(steps(vec![], vec![Step::Invoke(step)]));
        let (result, lines) = go(&p, &lab, &Virtual::new());
        let shown = match &result.error {
            Some(error) => error.message.to_string(),
            None => {
                let closed = lines.iter().find(|l| l.contains(" closed "));
                closed.expect("the closing").clone()
            }
        };
        let want = match (script.is_empty(), private) {
            (false, false) => "scripted for web01",
            (false, true) => "scripted for <redacted>",
            (true, false) => "0s closed web web01 web01 hung up",
            (true, true) => "0s closed web web01 <redacted>",
        };
        assert_eq!(shown, want, "{lines:#?}");
    }
}

/// A call that fails with `RCL5304` loses the connection: nothing closes
/// it, and the next operation that needs the session opens it again. A
/// session that works through it is lost with it. The loss of a `sudo`
/// session is that of the session below it (rnclang/runtime#224), and so is
/// that of its opening.
#[test]
fn a_lost_connection_is_opened_again_at_the_next_need() {
    let lost = Code::CONNECTION_LOST;
    let check = || {
        let cmd = Value::list(vec![Value::str("true")]);
        Invocation::new(&EXEC, at(4))
            .arg("cmd", lit(at(4), cmd))
            .unwrap()
            .arg("creates", lit(at(4), Value::str("/lost")))
            .unwrap()
    };
    let twice = |i: Invocation| i.policy(Policy::Attempts, lit(at(4), Value::int(2)));
    let rows: [(&str, Lab, Invocation); 5] = [
        (
            "a call on ssh",
            Lab::default(),
            failing(4, lost).target(row(0)),
        ),
        (
            "a call on sudo",
            Lab::default(),
            failing(4, lost).target(row(1)),
        ),
        ("a check on ssh", Lab::default(), check().target(row(0))),
        ("a check on sudo", Lab::default(), check().target(row(1))),
        (
            "the opening of sudo",
            Lab::failing(&[("root@web01", lost)]),
            twice(here(4).target(row(1))),
        ),
    ];
    for (name, lab, step) in rows {
        // The opening of the last row fails at its own step.
        let first = if name == "the opening of sudo" { 0 } else { 1 };
        let p = program(steps(
            vec![
                remote("web"),
                SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
            ],
            vec![
                bind(0, 1, "web01"),
                Step::Session(Binding {
                    row: 1,
                    pos: at(2),
                    args: vec![],
                }),
                Step::Invoke(here(3).target(row(first))),
                Step::Invoke(step.policy(Policy::AllowFail, lit(at(4), Value::TRUE))),
                Step::Invoke(here(5).target(row(1))),
            ],
        ));
        let (result, lines) = go(&p, &lab, &Virtual::new());
        assert_eq!(result.status, RunStatus::Success, "{name}: {lines:#?}");
        assert_eq!(
            lab.log(),
            [
                "open web01",
                "open root@web01",
                "open web01",
                "open root@web01",
                "close root@web01",
                "close web01",
            ],
            "{name}"
        );
    }
}

/// A type without `reconnect`, as `local`, loses no connection by a call of
/// the `sudo` session above it: only `sudo` opens again.
#[test]
fn a_loss_on_sudo_leaves_a_session_that_cannot_connect_again() {
    let p = program(steps(
        vec![
            SessionRow::new(SessionKind::Managed, "tty", Some(&SERIAL)),
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
        ],
        vec![
            bind(0, 1, "tty0"),
            Step::Session(Binding {
                row: 1,
                pos: at(2),
                args: vec![],
            }),
            Step::Invoke(
                failing(3, Code::CONNECTION_LOST)
                    .target(row(1))
                    .policy(Policy::AllowFail, lit(at(3), Value::TRUE)),
            ),
            Step::Invoke(here(4).target(row(1))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lab.log(),
        [
            "open tty0",
            "open root@tty0",
            "open root@tty0",
            "close root@tty0",
            "close tty0"
        ]
    );
}

/// A loss that is reported late leaves a new connection as it is: the call
/// on `root` runs for three seconds, and `web` opens again after one.
#[test]
fn an_old_loss_does_not_reach_a_new_connection() {
    let lost = |line, seconds, session| {
        failing(line, Code::CONNECTION_LOST)
            .arg("time", lit(at(line), Value::duration(seconds * SECOND)))
            .unwrap()
            .target(session)
            .policy(Policy::AllowFail, lit(at(line), Value::TRUE))
    };
    let web = SessionAddr::Row {
        outward: 2,
        index: 0,
    };
    let again = steps(
        vec![],
        vec![
            Step::Invoke(lost(5, 1, web)),
            Step::Invoke(here(6).target(web)),
        ],
    );
    let group = steps(
        vec![],
        vec![
            Step::Invoke(lost(4, 3, outer(1))),
            Step::Invoke(Invocation::group(Arc::new(again), at(7))),
        ],
    );
    let p = program(steps(
        vec![
            remote("web"),
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
        ],
        vec![
            bind(0, 1, "web01"),
            Step::Session(Binding {
                row: 1,
                pos: at(2),
                args: vec![],
            }),
            Step::Invoke(here(3).target(row(1))),
            Step::Invoke(
                Invocation::group(Arc::new(group), at(8)).concurrency(lit(at(8), Value::int(2))),
            ),
            Step::Invoke(here(9).target(row(0))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lab.log(),
        ["open web01", "open root@web01", "open web01", "close web01"],
        "{lines:#?}"
    );
}

/// A row that expects the kernel `Linux` of the profile `linux`.
fn linux(name: &str) -> SessionRow {
    remote(name).profile("linux", Some("Linux"))
}

impl Lab {
    /// A lab whose next connections report the kernels of `kernels`.
    fn reporting(kernels: &[(&'static str, &'static str)]) -> Lab {
        Lab {
            kernels: Mutex::new(kernels.to_vec()),
            ..Lab::default()
        }
    }
}

/// A machine that reports another kernel than the profile of its session
/// fails the opening with `RCL5307` and the outcome notStarted. Neither
/// the tries of the opening nor `attempts` try it again, the connection
/// is given up without a `closed` event, and the message names the
/// machine, both kernels, the profile and the setting that names it
/// (sessions.md, section 4.2; design/runtime.md, section 13.18).
#[test]
fn a_machine_of_another_system_fails_the_opening_with_5307() {
    let p = program(steps(
        vec![linux("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                here(2)
                    .target(row(0))
                    .policy(Policy::Attempts, lit(at(2), Value::int(3))),
            ),
        ],
    ));
    let lab = Lab::reporting(&[("web01", "Darwin")]);
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::SYSTEM_MISMATCH, "main.rcl:2:1".to_owned())
    );
    let message = &result.error.as_ref().unwrap().message;
    for part in ["web01", "Darwin", "linux", "Linux", "setting host"] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert_eq!(
        lines,
        [
            "0s opening web web01 main.rcl:2:1",
            "0s finished where main.rcl:2:1 - \"failed\" \"notStarted\"",
        ]
    );
    assert_eq!(lab.log(), ["open web01"]);
}

/// `allowFail` covers `RCL5307`, and the next operation that needs the
/// session opens it again and verifies it again, as after a lost
/// connection (design/runtime.md, section 13.18).
#[test]
fn each_opening_verifies_the_system_again() {
    let p = program(steps(
        vec![linux("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                here(2)
                    .target(row(0))
                    .policy(Policy::AllowFail, lit(at(2), Value::TRUE)),
            ),
            Step::Invoke(here(3).target(row(0))),
            Step::Invoke(
                failing(4, Code::CONNECTION_LOST)
                    .target(row(0))
                    .policy(Policy::AllowFail, lit(at(4), Value::TRUE)),
            ),
            Step::Invoke(here(5).target(row(0))),
        ],
    ));
    let lab = Lab::reporting(&[("web01", "Darwin"), ("web01", "Linux"), ("web01", "Darwin")]);
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::SYSTEM_MISMATCH, "main.rcl:5:1".to_owned()),
        "{lines:#?}"
    );
    assert_eq!(
        lab.log(),
        ["open web01", "open web01", "open web01"],
        "{lines:#?}"
    );
    assert!(!lines.iter().any(|l| l.contains("closed")), "{lines:#?}");
}

/// Only a row with a kernel and a machine that gives one are compared, and
/// the same names agree. A dry run verifies every session that it opens
/// (dry-run.md, section 8).
#[test]
fn the_system_is_compared_only_when_both_name_one() {
    let p = program(steps(
        vec![linux("a"), remote("b"), linux("c")],
        vec![
            bind(0, 1, "a01"),
            bind(1, 2, "b01"),
            bind(2, 3, "c01"),
            Step::Invoke(Invocation::new(&LOOK, at(4)).target(row(0))),
            Step::Invoke(Invocation::new(&LOOK, at(5)).target(row(1))),
            Step::Invoke(Invocation::new(&LOOK, at(6)).target(row(2))),
        ],
    ));
    for mode in [&Run as &dyn Mode, &DryRun] {
        let lab = Lab::reporting(&[("b01", "Darwin"), ("c01", "Linux")]);
        let (result, lines) = go_in(&p, &lab, &Virtual::new(), mode);
        assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
        let lab = Lab::reporting(&[("c01", "Darwin")]);
        let (result, lines) = go_in(&p, &lab, &Virtual::new(), mode);
        assert_eq!(
            error(&result),
            (Code::SYSTEM_MISMATCH, "main.rcl:6:1".to_owned()),
            "{lines:#?}"
        );
    }
}

/// A type without the capability `reconnect` does not open a lost session
/// again: the next operation fails with `RCL5304` before it starts.
#[test]
fn a_lost_session_without_reconnect_stays_lost() {
    let p = program(steps(
        vec![SessionRow::new(SessionKind::Managed, "line", Some(&SERIAL))],
        vec![
            bind(0, 1, "tty0"),
            Step::Invoke(
                failing(2, Code::CONNECTION_LOST)
                    .target(row(0))
                    .policy(Policy::AllowFail, lit(at(2), Value::TRUE)),
            ),
            Step::Invoke(here(3).target(row(0))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::CONNECTION_LOST, "main.rcl:3:1".to_owned())
    );
    assert_eq!(
        lines.last().unwrap(),
        "0s finished where main.rcl:3:1 - \"failed\" \"notStarted\""
    );
    assert_eq!(lab.log(), ["open tty0"]);
}

/// A row of `sessions` named `name` that waits for its machine for 20s.
fn patient(name: &str) -> SessionRow {
    SessionRow::new(SessionKind::Managed, name, Some(&PATIENT))
}

/// A script for `web01`: the first opening succeeds, and `away` tries fail.
fn away(tries: usize) -> Lab {
    let failures = vec![("web01", Some(Code::HOST_UNREACHABLE)); tries];
    Lab {
        script: Mutex::new([vec![("web01", None)], failures].concat()),
        ..Lab::default()
    }
}

/// `where` at `line` that loses the connection of the row `session`.
fn losing(line: u32, session: SessionAddr) -> Step {
    let step = failing(line, Code::CONNECTION_LOST).target(session);
    Step::Invoke(step.policy(Policy::AllowFail, lit(at(line), Value::TRUE)))
}

/// Only the lines of openings and waits.
fn openings(lines: &[String]) -> Vec<&str> {
    let of_session = |l: &&str| l.contains("opening") || l.contains("waiting");
    lines
        .iter()
        .map(String::as_str)
        .filter(of_session)
        .collect()
}

/// Operations at the same time wait for one opening after a loss, and the
/// timeout of each of them stands still meanwhile (sessions.md, section 6.3;
/// execution.md, section 3.5).
#[test]
fn timeouts_stand_still_while_a_lost_session_opens_again() {
    let limited = |line| {
        let limit = lit(at(line), Value::duration(2 * SECOND));
        let time = lit(at(line), Value::duration(SECOND));
        let step = here(line).arg("time", time).unwrap().target(outer(0));
        Step::Invoke(step.policy(Policy::Timeout, limit))
    };
    let group = steps(vec![], (3..=5).map(limited).collect());
    let p = program(steps(
        vec![patient("web")],
        vec![
            bind(0, 1, "web01"),
            losing(2, row(0)),
            Step::Invoke(
                Invocation::group(Arc::new(group), at(6)).concurrency(lit(at(6), Value::int(3))),
            ),
        ],
    ));
    let lab = away(3);
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(lab.log().len(), 1 + 4 + 1, "{lines:#?}");
    let started = lines.iter().filter(|l| l.starts_with("14s started where"));
    assert_eq!(started.count(), 3, "{lines:#?}");
}

/// After a loss the tries go on every ten seconds until the time is over.
/// Then an opening makes three tries, as a first one does. An opening that
/// a deadline around the operation ended does not count as one that failed.
#[test]
fn a_session_waits_for_a_lost_machine_until_its_time_is_over() {
    let inside = |line| {
        let group = steps(vec![], vec![Step::Invoke(here(line).target(outer(0)))]);
        let limit = lit(at(line), Value::duration(2 * SECOND));
        Invocation::group(Arc::new(group), at(line)).policy(Policy::Timeout, limit)
    };
    let tolerated =
        |i: Invocation, line| Step::Invoke(i.policy(Policy::AllowFail, lit(at(line), Value::TRUE)));
    let three = [
        "0s opening web web01",
        "0s waiting web 1s",
        "1s opening web web01",
    ];
    let rows: [(&str, Vec<Step>, Vec<&str>); 2] = [
        (
            "two operations",
            vec![
                tolerated(here(3).target(row(0)), 3),
                tolerated(here(4).target(row(0)), 4),
            ],
            vec![
                "1s waiting web 3s",
                "4s opening web web01",
                "4s waiting web 10s",
                "14s opening web web01",
                "14s opening web web01",
                "14s waiting web 1s",
                "15s opening web web01",
                "15s waiting web 3s",
                "18s opening web web01",
            ],
        ),
        (
            "a deadline around the first one",
            vec![
                tolerated(inside(3), 3),
                tolerated(here(4).target(row(0)), 4),
            ],
            vec![
                "1s waiting web 3s",
                "2s opening web web01",
                "2s waiting web 1s",
                "3s opening web web01",
                "3s waiting web 3s",
                "6s opening web web01",
                "6s waiting web 10s",
                "16s opening web web01",
            ],
        ),
    ];
    for (name, after, want) in rows {
        let mut all = vec![bind(0, 1, "web01"), losing(2, row(0))];
        all.extend(after);
        let p = program(steps(vec![patient("web")], all));
        let (_, lines) = go(&p, &away(20), &Virtual::new());
        let shown: Vec<String> = openings(&lines)
            .iter()
            .skip(1)
            .map(|l| l.split(" main.rcl").next().unwrap_or(l).to_owned())
            .collect();
        assert_eq!(shown, [&three[..], &want[..]].concat(), "{name}");
    }
}

/// Operations on several threads that need one session wait for one
/// opening (sessions.md, section 6.3).
#[test]
fn operations_at_the_same_time_wait_for_one_opening() {
    let group = steps(
        vec![],
        (2..=4)
            .map(|line| Step::Invoke(here(line).target(outer(0))))
            .collect(),
    );
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                Invocation::group(Arc::new(group), at(5)).concurrency(lit(at(5), Value::int(3))),
            ),
        ],
    ));
    let lab = Lab {
        takes: 2 * SECOND,
        ..Lab::default()
    };
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(lab.log(), ["open web01", "close web01"]);
    let started: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("started where"))
        .collect();
    assert_eq!(started.len(), 3);
    assert!(started.iter().all(|l| l.starts_with("2s ")), "{started:#?}");
}

/// `reboot` opens the session with one try at a time. An operation that
/// waited for such a try opens the session with tries of its own: here the
/// try of `reboot` takes the seconds 7 to 9 and fails, and the operation
/// that needs the session at 8 opens it from 9 to 11.
#[test]
fn an_operation_does_not_fail_with_the_single_try_of_reboot() {
    let sleep = Invocation::new(&SLEEP, at(3))
        .arg("duration", lit(at(3), Value::duration(8 * SECOND)))
        .unwrap();
    let later = steps(
        vec![],
        vec![
            Step::Invoke(sleep),
            Step::Invoke(here(4).target(SessionAddr::Row {
                outward: 2,
                index: 0,
            })),
        ],
    );
    let group = steps(
        vec![],
        vec![
            Step::Invoke(Invocation::new(&REBOOT, at(2)).target(outer(0))),
            Step::Invoke(Invocation::group(Arc::new(later), at(5))),
        ],
    );
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                Invocation::group(Arc::new(group), at(6)).concurrency(lit(at(6), Value::int(2))),
            ),
        ],
    ));
    let lab = Lab {
        takes: 2 * SECOND,
        script: Mutex::new(vec![
            ("web01", None),
            ("web01", Some(Code::HOST_UNREACHABLE)),
        ]),
        ..Lab::default()
    };
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    let of_web: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains(" web") && !l.contains("group"))
        .collect();
    assert_eq!(
        of_web,
        [
            "2s opening web web01 main.rcl:2:1",
            "2s started reboot main.rcl:2:1 web01",
            "9s opening web web01 main.rcl:2:1",
            "11s opening web web01 main.rcl:4:1",
            "11s started where main.rcl:4:1 web01",
            "11s finished where main.rcl:4:1 web01 \"success\" \"completed\"",
            "12s finished reboot main.rcl:2:1 web01 \"success\" \"completed\"",
            "12s closed web web01",
        ],
        "{lines:#?}"
    );
}

/// The deadline of an operation covers the tries to open its session. A
/// stop ends the opening with the code of the control and the outcome
/// `notStarted` (design/runtime.md, section 13.20).
#[test]
fn a_deadline_ends_the_opening() {
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                here(2)
                    .target(row(0))
                    .policy(Policy::Timeout, lit(at(2), Value::duration(SECOND))),
            ),
        ],
    ));
    let lab = Lab {
        takes: 5 * SECOND,
        ..Lab::default()
    };
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(error(&result), (Code::TIMEOUT, "main.rcl:2:1".to_owned()));
    assert_eq!(
        lines,
        [
            "1s opening web web01 main.rcl:2:1",
            "1s finished where main.rcl:2:1 - \"failed\" \"notStarted\"",
        ]
    );
}

/// The steps, the handlers and the hooks of a group with `on` work on its
/// session. A managed session of the group closes after its hooks, an
/// undeclared one when its steps end (sessions.md, section 2.4).
#[test]
fn a_group_runs_on_the_session_of_on() {
    let hook = steps(vec![], vec![Step::Invoke(here(6))]);
    let group = steps(
        vec![
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)),
            SessionRow::new(SessionKind::Undeclared, "sudo", Some(&SUDO)),
        ],
        vec![
            Step::Session(Binding {
                row: 0,
                pos: at(2),
                args: vec![(1, lit(at(2), Value::str("admin")))],
            }),
            Step::Invoke(here(3)),
            Step::Invoke(here(4).target(row(1))),
        ],
    );
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(
                Invocation::group(Arc::new(group), at(5))
                    .on(SessionAddr::Own(0))
                    .always(Arc::new(hook)),
            ),
            Step::Invoke(here(7)),
        ],
    ));
    // The group works through the target around it: the machine of the
    // program, not `web`.
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    let machines: Vec<&String> = lines
        .iter()
        .filter(|l| !l.contains("finished") || l.contains("group"))
        .filter(|l| !l.contains("started group"))
        .collect();
    assert_eq!(
        machines,
        [
            "0s opening root admin@local main.rcl:3:1",
            "0s started where main.rcl:3:1 admin@local",
            "0s opening sudo root@admin@local main.rcl:4:1",
            "0s started where main.rcl:4:1 root@admin@local",
            "0s closed sudo root@admin@local",
            "0s started where main.rcl:6:1 admin@local",
            "0s closed root admin@local",
            "0s finished group main.rcl:5:1 - \"success\" \"completed\"",
            "0s started where main.rcl:7:1 local",
        ]
    );
}

/// An operation that needs a session whose settings were not bound fails
/// with `RCL5006` before it starts. A failure of the title of a group runs
/// its hooks before its steps bind the session of `on` (rnclang#269).
#[test]
fn an_unbound_session_fails_with_5006() {
    let hook = steps(vec![], vec![Step::Invoke(here(4))]);
    let group = steps(
        vec![remote("web")],
        vec![bind(0, 2, "web01"), Step::Invoke(here(3))],
    );
    let broken = Expr::new(at(1), |_, _| {
        Err(Stop::Error(EvalError::new(
            Code::INVALID_ARGUMENT,
            at(1),
            "broken",
        )))
    });
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::group(Arc::new(group), at(1))
                .title(broken)
                .on(SessionAddr::Own(0))
                .always(Arc::new(hook)),
        )],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::INVALID_ARGUMENT, "main.rcl:1:1".to_owned())
    );
    assert_eq!(
        lines[0],
        "0s finished where main.rcl:4:1 - \"failed\" \"notStarted\""
    );
    assert!(lab.log().is_empty());
}

/// A setting outside the limits of the contract fails with `RCL4005` at
/// its value. The group fails as with a failure of its binding, which
/// `allowFail` does not cover and nothing tries again (sessions.md,
/// section 2.1).
#[test]
fn a_failed_setting_fails_the_group_as_its_binding() {
    let group = steps(
        vec![remote("web")],
        vec![
            Step::Session(Binding {
                row: 0,
                pos: at(2),
                args: vec![
                    (0, lit(at(2), Value::str("web01"))),
                    (1, lit(at(3), Value::int(0))),
                ],
            }),
            Step::Invoke(here(4).target(row(0))),
        ],
    );
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::group(Arc::new(group), at(1))
                .policy(Policy::AllowFail, lit(at(1), Value::TRUE))
                .policy(Policy::Timeout, lit(at(1), Value::duration(60 * SECOND))),
        )],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::INVALID_ARGUMENT, "main.rcl:3:1".to_owned())
    );
    assert!(lines.iter().all(|l| !l.contains("where")), "{lines:#?}");
    assert!(lab.log().is_empty());
}

/// A module runs on the session of the `target` row of its invocation, and
/// its required row is the session that `using` binds: the same session as
/// the caller's, not a copy. The module closes neither.
#[test]
fn a_module_runs_on_its_target_and_borrows_its_required_sessions() {
    let body = steps(
        vec![SessionRow::new(SessionKind::Required, "backup", None)],
        vec![
            Step::Invoke(here(10)),
            Step::Invoke(here(11).target(row(0))),
        ],
    );
    let module = Arc::new(Module {
        name: "archive".into(),
        file: "archive.rcl".into(),
        params: vec![],
        seq: Arc::new(body),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    });
    let p = program(steps(
        vec![remote("web"), remote("store")],
        vec![
            bind(0, 1, "web01"),
            bind(1, 2, "backup01"),
            Step::Invoke(
                Invocation::module(Arc::clone(&module), at(3))
                    .target(row(0))
                    .using(row(1)),
            ),
            Step::Invoke(Invocation::module(module, at(4)).using(SessionAddr::Target)),
            Step::Invoke(here(5).target(row(1))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    let started: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("started where") || l.contains("opening") || l.contains("closed"))
        .collect();
    assert_eq!(
        started,
        [
            "0s opening web web01 main.rcl:10:1",
            "0s started where main.rcl:10:1 web01",
            "0s opening store backup01 main.rcl:11:1",
            "0s started where main.rcl:11:1 backup01",
            "0s started where main.rcl:10:1 local",
            "0s started where main.rcl:11:1 local",
            "0s started where main.rcl:5:1 backup01",
            "0s closed store backup01",
            "0s closed web web01",
        ]
    );
}

/// The connection of a session keeps the result of an invocation with
/// `once: session`, and a session opened again starts without it.
#[test]
fn once_keeps_the_result_with_the_connection() {
    let facts = Arc::new(Module {
        name: "facts".into(),
        file: "facts.rcl".into(),
        params: vec![],
        seq: Arc::new(Sequence::new(0, vec![Step::Invoke(here(10))])),
        operation: true,
        timeout: None,
        once: true,
        manages: None,
    });
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(Invocation::module(Arc::clone(&facts), at(2)).target(row(0))),
            Step::Invoke(Invocation::module(Arc::clone(&facts), at(3)).target(row(0))),
            Step::Invoke(
                failing(4, Code::CONNECTION_LOST)
                    .target(row(0))
                    .policy(Policy::AllowFail, lit(at(4), Value::TRUE)),
            ),
            Step::Invoke(Invocation::module(Arc::clone(&facts), at(5)).target(row(0))),
            Step::Invoke(Invocation::module(facts, at(6))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    // The steps inside an operation that is a module report nothing, so
    // the openings show when its sequence ran on `web`.
    assert_eq!(
        lab.log(),
        ["open web01", "open web01", "close web01"],
        "{lines:#?}"
    );
    let openings: Vec<&String> = lines.iter().filter(|l| l.contains("opening")).collect();
    assert_eq!(
        openings,
        [
            "0s opening web web01 main.rcl:2:1",
            "0s opening web web01 main.rcl:5:1",
        ]
    );
}

/// Inside an operation that is a module, the events of a session name the
/// invocation of that operation with its iteration, and nothing of the
/// module (design/runtime.md, section 13.20).
#[test]
fn a_session_that_opens_inside_an_operation_names_the_operation() {
    let group = Invocation::group(
        Arc::new(Sequence::new(0, vec![Step::Invoke(here(11))])),
        at(10),
    );
    let install = Module {
        name: "package".into(),
        file: "package.rcl".into(),
        params: vec![],
        seq: Arc::new(Sequence::new(0, vec![Step::Invoke(group)])),
        operation: true,
        timeout: None,
        once: false,
        manages: None,
    };
    let mut invoke = Invocation::module(Arc::new(install), at(3))
        .target(outer(0))
        .each(lit(at(3), Value::list(vec![Value::int(7)])));
    invoke.title = Some(lit(at(3), Value::str("Installing")));
    let around = Invocation::group(
        Arc::new(Sequence::new(0, vec![Step::Invoke(invoke)])),
        at(2),
    );
    let p = program(steps(
        vec![remote("web")],
        vec![bind(0, 1, "web01"), Step::Invoke(around)],
    ));
    let lab = Lab::failing(&[("web01", Code::HOST_UNREACHABLE)]);
    let mut sink = Json::new(Vec::new());
    let mut env = Env {
        clock: &Virtual::new(),
        sink: &mut sink,
        mode: &Run,
        target: &Scripted::new("local", vec![]),
        provider: &lab,
        settings: Settings::default(),
        terminal: &rcl_rt::terminal::NoTerminal,
        run: rcl_rt::engine::RunInfo::default(),
    };
    let result = rcl_rt::engine::run(&p, &mut env, Vec::new());
    assert_eq!(result.status, RunStatus::Success);
    let text = String::from_utf8(sink.into_inner()).unwrap();
    let place = r#""at":"main.rcl:3:1","path":[{"at":"main.rcl:2:1"}],"#;
    let opening = format!(r#"{place}"session":"web","machine":"web01"}}"#);
    let waiting = format!(
        r#"{place}"depth":1,"operation":"package","title":"Installing","index":0,"attempt":1,"wait":"1s","session":"web"}}"#
    );
    let got: Vec<&str> = text
        .lines()
        .filter(|l| l.contains(r#""event":"opening""#) || l.contains(r#""event":"waiting""#))
        .map(|l| &l[l.find(r#""at":"#).unwrap()..])
        .collect();
    assert_eq!(got, [&opening, &waiting, &opening], "{text}");
}

/// A type without the capability `concurrentOperations` lets one try at a
/// time use the session; a type with it lets them run at the same time
/// (sessions.md, section 2.3).
#[test]
fn a_session_without_concurrent_operations_runs_one_try_at_a_time() {
    for (ty, ends) in [(&SERIAL, ["2s", "4s"]), (&REMOTE, ["2s", "2s"])] {
        let slow = |line: u32| {
            Step::Invoke(
                here(line)
                    .arg("time", lit(at(line), Value::duration(2 * SECOND)))
                    .unwrap()
                    .target(outer(0)),
            )
        };
        let group = steps(vec![], vec![slow(2), slow(3)]);
        let p = program(steps(
            vec![SessionRow::new(SessionKind::Managed, "line", Some(ty))],
            vec![
                bind(0, 1, "tty0"),
                Step::Invoke(
                    Invocation::group(Arc::new(group), at(4))
                        .concurrency(lit(at(4), Value::int(2))),
                ),
            ],
        ));
        let lab = Lab::default();
        let (result, lines) = go(&p, &lab, &Virtual::new());
        assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
        let finished: Vec<&str> = lines
            .iter()
            .filter(|l| l.contains("finished where"))
            .map(|l| l.split_once(' ').unwrap().0)
            .collect();
        assert_eq!(finished, ends, "{}", ty.0.name);
    }
}

/// A dry run opens a session for an operation that it performs, and not
/// for one that it leaves out (dry-run.md, section 8).
#[test]
fn a_dry_run_opens_a_session_only_for_an_operation_that_it_performs() {
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(here(2).target(row(0))),
            Step::Invoke(Invocation::new(&LOOK, at(3)).target(row(0))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go_in(&p, &lab, &Virtual::new(), &DryRun);
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "0s started where main.rcl:2:1 -",
            "0s finished where main.rcl:2:1 - \"success\" \"completed\"",
            "0s opening web web01 main.rcl:3:1",
            "0s started look main.rcl:3:1 web01",
            "0s finished look main.rcl:3:1 web01 \"success\" \"completed\"",
            "0s closed web web01",
        ]
    );
    assert_eq!(lab.log(), ["open web01", "close web01"]);
}

/// A dry run does not open a session whose setting is unknown, and leaves
/// out the operations that name it or a session above it (dry-run.md,
/// section 3.3).
#[test]
fn a_dry_run_leaves_out_an_operation_whose_session_has_an_unknown_setting() {
    let p = program(steps(
        vec![
            remote("web"),
            SessionRow::new(SessionKind::Managed, "root", Some(&SUDO)).via(row(0)),
        ],
        vec![
            Step::Session(Binding {
                row: 0,
                pos: at(1),
                args: vec![(0, lit(at(1), Value::UNKNOWN))],
            }),
            Step::Session(Binding {
                row: 1,
                pos: at(2),
                args: Vec::new(),
            }),
            Step::Invoke(Invocation::new(&LOOK, at(3)).target(row(0))),
            Step::Invoke(Invocation::new(&LOOK, at(4)).target(row(1))),
            Step::Invoke(Invocation::new(&LOOK, at(5))),
        ],
    ));
    let lab = Lab::default();
    let (result, lines) = go_in(&p, &lab, &Virtual::new(), &DryRun);
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "0s started look main.rcl:3:1 -",
            "0s finished look main.rcl:3:1 - \"success\" \"completed\"",
            "0s started look main.rcl:4:1 -",
            "0s finished look main.rcl:4:1 - \"success\" \"completed\"",
            "0s started look main.rcl:5:1 local",
            "0s finished look main.rcl:5:1 local \"success\" \"completed\"",
        ]
    );
    assert!(lab.log().is_empty());
}

/// In a dry run, a session that cannot be opened for an operation after
/// left-out work lets the run go on: the operation is tried once and
/// carries the failure (dry-run.md, section 6).
#[test]
fn a_dry_run_lets_a_failed_opening_pass_after_left_out_work() {
    let p = program(steps(
        vec![remote("web")],
        vec![
            bind(0, 1, "web01"),
            Step::Invoke(here(2)),
            Step::Invoke(
                Invocation::new(&LOOK, at(3))
                    .target(row(0))
                    .policy(Policy::Attempts, lit(at(3), Value::int(3))),
            ),
        ],
    ));
    let lab = Lab::failing(&[("web01", Code::AUTHENTICATION_FAILED)]);
    let (result, lines) = go_in(&p, &lab, &Virtual::new(), &DryRun);
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(lab.log(), ["open web01"]);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("0s finished look main.rcl:3:1 - \"success\" \"completed\""),
        "{lines:#?}"
    );
}

/// The session rows at the top of a module belong to the binding of its
/// invocation: they run once, before `started`, with the `value` rows
/// between them. A setting that fails is a failure of the binding: no
/// `started`, no further try, and `allowFail` does not cover it
/// (design/runtime.md, section 13.18).
#[test]
fn the_session_rows_of_a_module_belong_to_the_binding_of_its_invocation() {
    let body = |port: i64| {
        let mut seq = steps(
            vec![remote("db")],
            vec![
                Step::Value {
                    slot: 0,
                    expr: lit(at(10), Value::str("db01")),
                },
                Step::Session(Binding {
                    row: 0,
                    pos: at(11),
                    args: vec![(0, var(at(11), 0, 0)), (1, lit(at(12), Value::int(port)))],
                }),
                Step::Invoke(here(13).target(row(0))),
            ],
        );
        seq.slots = 1;
        Arc::new(Module {
            name: "migrate".into(),
            file: "migrate.rcl".into(),
            params: vec![],
            seq: Arc::new(seq),
            operation: false,
            timeout: None,
            once: false,
            manages: None,
        })
    };
    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(Invocation::module(body(5432), at(1)))],
    ));
    let lab = Lab::default();
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "0s started migrate main.rcl:1:1 -",
            "0s opening db db01 main.rcl:13:1",
            "0s started where main.rcl:13:1 db01",
            "0s finished where main.rcl:13:1 db01 \"success\" \"completed\"",
            "0s closed db db01",
            "0s finished migrate main.rcl:1:1 - \"success\" \"completed\"",
        ]
    );

    let p = program(Sequence::new(
        0,
        vec![Step::Invoke(
            Invocation::module(body(0), at(1))
                .policy(Policy::AllowFail, lit(at(1), Value::TRUE))
                .policy(Policy::Attempts, lit(at(1), Value::int(3))),
        )],
    ));
    let (result, lines) = go(&p, &lab, &Virtual::new());
    assert_eq!(
        error(&result),
        (Code::INVALID_ARGUMENT, "main.rcl:12:1".to_owned())
    );
    assert_eq!(
        lines,
        ["0s finished migrate main.rcl:1:1 - \"failed\" \"notStarted\""]
    );
}

/// The scope that runs a deferred handler closes the sessions that the
/// handler can use: those of its own scope, and the one that a group lent to a
/// module as its target. A scope inside another is closed first. A scope that
/// gives no handler closes its sessions at its end.
#[test]
fn the_sessions_of_deferred_handlers_stay_open_until_they_ran() {
    for notifies in [true, false] {
        let of = |line: u32| {
            let step = here(line)
                .arg("changed", lit(at(line), Value::bool(notifies)))
                .unwrap();
            step.notify(0, 0)
        };
        // A module: a step on its target notifies a handler on its target.
        let module = Arc::new(Module {
            name: "web".into(),
            file: "web.rcl".into(),
            params: vec![],
            seq: Arc::new(steps(vec![], vec![Step::Invoke(of(20))]).handler(
                "restart",
                at(21),
                Arc::new(steps(vec![], vec![Step::Invoke(here(22))])),
            )),
            operation: false,
            timeout: None,
            once: false,
            manages: None,
        });
        // A group with a session of its own, in a case inside another such
        // group. The module works on the session of the inner group, and a
        // handler of that group on the session of the outer one.
        let group = steps(
            vec![remote("inner")],
            vec![
                bind(0, 10, "inner01"),
                Step::Invoke(
                    Invocation::module(module, at(11))
                        .target(row(0))
                        .defer_handlers(),
                ),
                Step::Invoke(of(12).target(SessionAddr::Row {
                    outward: 2,
                    index: 0,
                })),
            ],
        )
        .handler(
            "reload",
            at(13),
            Arc::new(steps(
                vec![],
                vec![Step::Invoke(here(14).target(SessionAddr::Row {
                    outward: 3,
                    index: 0,
                }))],
            )),
        );
        let case = steps(
            vec![],
            vec![Step::Invoke(
                Invocation::group(Arc::new(group), at(6)).defer_handlers(),
            )],
        );
        let choice = Match {
            pos: at(3),
            subject: lit(at(3), Value::int(1)),
            cases: vec![(lit(at(4), Value::int(1)), Arc::new(case))],
            otherwise: None,
            slot: None,
        };
        let outer = steps(
            vec![remote("outer")],
            vec![bind(0, 5, "outer01"), Step::Match(choice)],
        );
        let p = program(steps(
            vec![],
            vec![
                Step::Invoke(Invocation::group(Arc::new(outer), at(1)).defer_handlers()),
                Step::Invoke(here(7)),
            ],
        ));
        let (result, lines) = go(&p, &Lab::default(), &Virtual::new());
        assert_eq!(result.status, RunStatus::Success, "{lines:#?}");
        let short: Vec<&str> = lines
            .iter()
            .filter(|l| l.contains("started where") || l.contains("closed"))
            .map(|l| l.trim_start_matches("0s "))
            .collect();
        let want: &[&str] = if notifies {
            &[
                "started where main.rcl:20:1 inner01",
                "started where main.rcl:12:1 outer01",
                "started where main.rcl:7:1 local",
                "started where main.rcl:22:1 inner01",
                "started where main.rcl:14:1 outer01",
                "closed inner inner01",
                "closed outer outer01",
            ]
        } else {
            &[
                "started where main.rcl:20:1 inner01",
                "started where main.rcl:12:1 outer01",
                "closed inner inner01",
                "closed outer outer01",
                "started where main.rcl:7:1 local",
            ]
        };
        assert_eq!(short, want, "{notifies}");
    }
}

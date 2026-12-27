//! A run over an inventory (inventory.md, sections 5 to 7): the values of
//! the parameters of the wrapper, the outcome of every host, the error of
//! the run and the record. The program has the shape that the generator
//! gives the wrapper: a group that checks the hosts, and a group that
//! invokes the scenario on those that passed, or one for each play.

mod common;

use std::ffi::OsString;
use std::fs;
use std::os::fd::IntoRawFd;
use std::sync::Arc;

use common::{PING, seq, var};
use rcl_rt::cli::secrets::System;
use rcl_rt::cli::{Origin, Parameter, case, exit, run_with, with_inventory};
use rcl_rt::engine::{
    ELEMENT_SLOT, Expr, Frame, Invocation, Module, Param, Policy, Program, Scenario, Sequence,
    Step, Stop,
};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::event::text::Style;
use rcl_rt::host::scripted::Scripted;
use rcl_rt::op::fail::FAIL;
use rcl_rt::op::reboot::REBOOT;
use rcl_rt::value::{Field, Kind, RecordType, Type, Value};
use rcl_rt::{Code, EvalError, Pos};

const CHECK: Pos = Pos(0);
const CHECKED: Pos = Pos(1);
const RUN: Pos = Pos(2);
const ENTRY: Pos = Pos(3);
const END: Pos = Pos(4);
const STEP: Pos = Pos(5);
const RESTART: Pos = Pos(6);
const RUN_SECOND: Pos = Pos(7);
const ENTRY_SECOND: Pos = Pos(8);

/// The slots of the frame of the wrapper.
const HOSTS: usize = 0;
const GIVEN: usize = 1;
const FORKS: usize = 2;
const LIMIT: usize = 3;
const USER: usize = 4;
const FAILED: usize = 5;
const READY: usize = 6;
const RESULT: usize = 7;
const PLAYS: usize = 8;

fn inventory() -> Type {
    let field = |ty: &str, optional: bool| Field {
        optional,
        ..Type::parse(ty).unwrap().into()
    };
    let names = &["name", "address", "port", "user", "groups", "vars"];
    let host = Type::Record(
        RecordType::leak("core/Host", names),
        vec![
            field("string", false),
            field("string", true),
            field("int", false),
            field("string", true),
            field("list[string]", false),
            field("map[any]", false),
        ],
    );
    Type::Record(
        RecordType::leak("core/Inventory", &["hosts"]),
        vec![Type::List(Box::new(host)).into()],
    )
}

fn parameter(name: &str, ty: &str, default: Option<&str>, origin: Origin) -> Parameter {
    Parameter {
        default: default.map(str::to_owned),
        origin,
        ..Parameter::new(name, Type::parse(ty).unwrap())
    }
}

/// The parameters of the wrapper of a scenario with a required parameter
/// `release` and a parameter `keep`.
fn params() -> Vec<Parameter> {
    let rows = vec![
        parameter("release", "string", None, Origin::Host),
        parameter("keep", "int", Some("3"), Origin::Host),
    ];
    with_inventory(vec![
        Parameter::new("inventory", inventory()),
        parameter("given", "map[any]", None, Origin::Given(rows)),
        parameter("parallel", "int", Some("5"), Origin::Forks),
        parameter("failureLimit", "int", Some("1"), Origin::MaxFailures),
        parameter("localUser", "string", None, Origin::User),
    ])
}

/// An entry of `vars` of a host.
fn entry(host: &Value, name: &str) -> Option<Value> {
    let vars = host.as_record()?.field("vars")?.as_map()?;
    vars.get(name).cloned()
}

/// `name: expr` of a `values` block.
fn value(slot: usize, expr: impl Fn(&Frame<'_>) -> Value + Send + Sync + 'static) -> Step {
    Step::Value {
        slot,
        expr: Expr::new(CHECKED, move |_, f| Ok(expr(f))),
    }
}

/// The check of a host fails with the code that its variable `check` gives,
/// or with RCL6103 without a release that fits.
fn check(f: &Frame<'_>) -> Result<Value, Stop> {
    let host = f.get(1, ELEMENT_SLOT);
    let fail = |code, text: &str| Err(Stop::Error(EvalError::new(code, CHECKED, text)));
    if let Some(code) = entry(host, "check").and_then(|v| v.as_int()) {
        return fail(Code(u16::try_from(code).unwrap()), "the check failed");
    }
    let given = f.get(2, GIVEN).as_map().unwrap().get("release").cloned();
    match given.or_else(|| entry(host, "release")) {
        Some(v) if v.kind() == Kind::String => Ok(host.clone()),
        _ => fail(Code::INVALID_EXTERNAL_DATA, "a text about the wrapper"),
    }
}

/// The scenario: one step that does what the variable `run` of its host
/// says.
fn site() -> Module {
    let says = |word: &'static str| {
        Expr::new(STEP, move |_, f| {
            let run = entry(f.get(1, 0), "run");
            Ok(Value::bool(
                run.and_then(|v| Some(v.as_str()? == word)) == Some(true),
            ))
        })
    };
    let name = Expr::new(STEP, |_, f| {
        Ok(f.get(1, 0)
            .as_record()
            .unwrap()
            .field("name")
            .unwrap()
            .clone())
    });
    let mut step = Invocation::new(&PING, STEP).arg("name", name).unwrap();
    step = step.arg("fail", says("fail")).unwrap();
    step = step.arg("changed", says("change")).unwrap();
    step.title = Some(Expr::new(STEP, |_, _| Ok(Value::str("Ping"))));
    let mut reboot = Invocation::new(&REBOOT, RESTART);
    reboot.guard = Some(says("restart"));
    Module {
        name: "entry".to_owned(),
        file: "site.rcl".to_owned(),
        params: vec![param("host", 0, None)],
        seq: Arc::new(seq(1, vec![step, reboot])),
        operation: false,
        timeout: None,
        once: false,
        manages: None,
    }
}

fn param(name: &str, slot: usize, default: Option<i64>) -> Param {
    Param {
        name: name.to_owned(),
        secret: false,
        slot,
        default: default.map(|n| Expr::new(CHECK, move |_, _| Ok(Value::int(n)))),
        reads: Vec::new(),
    }
}

fn items(f: &Frame<'_>, slot: usize) -> Value {
    f.get(0, slot)
        .as_record()
        .unwrap()
        .field("items")
        .unwrap()
        .clone()
}

fn len(v: &Value) -> i64 {
    i64::try_from(v.as_list().unwrap().len()).unwrap()
}

fn wrapper() -> Program {
    let hosts = |f: &Frame<'_>, depth| {
        f.get(depth, HOSTS)
            .as_record()
            .unwrap()
            .field("hosts")
            .unwrap()
            .clone()
    };
    let each = Expr::new(CHECK, move |_, f| Ok(hosts(f, 1)));
    let checked = Sequence::new(
        1,
        vec![Step::Value {
            slot: 0,
            expr: Expr::new(CHECKED, |_, f| check(f)),
        }],
    )
    .output(var(CHECKED, 0, 0));
    let checking = Invocation::group(Arc::new(checked), CHECK)
        .each(each)
        .concurrency(var(CHECK, 1, FORKS))
        .policy(Policy::AllowFail, Expr::new(CHECK, |_, _| Ok(Value::TRUE)))
        .slot(RESULT);
    let host = var(ENTRY, 2, ELEMENT_SLOT);
    let invoke = Invocation::module(Arc::new(site()), ENTRY)
        .arg("host", host)
        .unwrap();
    let running = Invocation::group(Arc::new(seq(0, vec![invoke])), RUN)
        .each(var(RUN, 1, READY))
        .concurrency(var(RUN, 1, FORKS))
        .max_failures(Expr::new(RUN, |_, f| {
            let left = f.get(1, LIMIT).as_int().unwrap() - f.get(1, FAILED).as_int().unwrap();
            Ok(Value::int(left.max(1)))
        }));
    let mut end = Invocation::new(&FAIL, END)
        .arg(
            "text",
            Expr::new(END, |_, _| Ok(Value::str("Hosts failed the check"))),
        )
        .unwrap();
    end.guard = Some(Expr::new(END, |_, f| {
        Ok(Value::bool(f.get(1, FAILED).as_int().unwrap() > 0))
    }));
    let steps = vec![
        Step::Invoke(checking),
        value(FAILED, move |f| {
            Value::int(len(&hosts(f, 0)) - len(&items(f, RESULT)))
        }),
        value(READY, |f| {
            match f.get(0, FAILED).as_int() < f.get(0, LIMIT).as_int() {
                true => items(f, RESULT),
                false => Value::list(Vec::new()),
            }
        }),
        Step::Invoke(running),
        Step::Invoke(end),
    ];
    let positions = [1, 3, 9, 11, 20].map(|line| Position::new("<inventory>", line, 1));
    let user = Expr::new(CHECK, |_, f| {
        assert!(!f.get(0, USER).as_str().unwrap().is_empty());
        Ok(f.get(0, GIVEN).clone())
    });
    Program {
        positions: [
            &positions[..],
            &[2, 4].map(|line| Position::new("site.rcl", line, 1)),
        ]
        .concat(),
        scenario: Scenario {
            params: vec![
                param("inventory", HOSTS, None),
                param("given", GIVEN, None),
                param("parallel", FORKS, Some(5)),
                param("failureLimit", LIMIT, Some(1)),
                param("localUser", USER, None),
            ],
            seq: Sequence::new(8, steps).output(user),
        },
    }
}

/// The wrapper of a playbook with two plays, and its parameters. Both plays
/// do what `site` does.
fn two_plays() -> (Program, Vec<Parameter>) {
    let mut program = wrapper();
    let lines = [30, 32].map(|line| Position::new("<inventory>", line, 1));
    program.positions.extend(lines);
    let scenario = &mut program.scenario;
    scenario.params.push(param("plays", PLAYS, None));
    scenario.seq.slots += 1;
    let of_play = |pos, play: usize| {
        Expr::new(pos, move |_, f| {
            let name = f.get(0, ELEMENT_SLOT).as_record().unwrap().field("name");
            let hosts = &f.get(1, PLAYS).as_list().unwrap()[play];
            let names = hosts.as_list().unwrap();
            Ok(Value::bool(names.contains(name.unwrap())))
        })
    };
    let host = var(ENTRY_SECOND, 2, ELEMENT_SLOT);
    let invoke = Invocation::module(Arc::new(site()), ENTRY_SECOND)
        .arg("host", host)
        .unwrap();
    let mut second = Invocation::group(Arc::new(seq(0, vec![invoke])), RUN_SECOND)
        .each(var(RUN_SECOND, 1, READY))
        .concurrency(var(RUN_SECOND, 1, FORKS));
    second.guard = Some(of_play(RUN_SECOND, 1));
    let Step::Invoke(first) = &mut scenario.seq.steps[3] else {
        panic!("the group of the run");
    };
    first.guard = Some(of_play(RUN, 0));
    scenario.seq.steps.insert(4, Step::Invoke(second));
    let mut params = params();
    params.push(parameter(
        "plays",
        "list[list[string]]",
        None,
        Origin::Plays,
    ));
    (program, params)
}

/// The exit status, standard output and standard error of a run over the
/// inventory `file` with the options `argv`.
fn run(file: &str, argv: &[&str]) -> (i32, String, String) {
    let id = std::thread::current().id();
    let dir = std::env::temp_dir().join(format!("rcl-hosts-{}-{id:?}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hosts.yaml");
    fs::write(&path, file).unwrap();
    let argv: Vec<OsString> = [format!("--inventory={}", path.display()).into()]
        .into_iter()
        .chain(argv.iter().map(OsString::from))
        .collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = run_with(
        "site",
        &wrapper(),
        &params(),
        &argv,
        &Scripted::new("local", Vec::new()),
        &System::default(),
        &mut stdout,
        &mut stderr,
        Style::default(),
    );
    fs::remove_dir_all(&dir).unwrap();
    let text = |bytes| {
        let text = String::from_utf8(bytes).unwrap();
        text.replace(&format!("{}/", dir.display()), "")
    };
    (status, text(stdout), text(stderr))
}

/// Runs the wrapper over an inventory that `runcil` converted, the open file
/// `inventory`.
fn run_converted(inventory: &fs::File, argv: &[&str]) -> (i32, String, String) {
    run_program(&wrapper(), &params(), inventory, argv)
}

/// Runs the wrapper `program` with the parameters `params`.
fn run_program(
    program: &Program,
    params: &[Parameter],
    inventory: &fs::File,
    argv: &[&str],
) -> (i32, String, String) {
    let number = inventory.try_clone().unwrap().into_raw_fd();
    let argv: Vec<OsString> = [format!("--runcil:inventory={number}").into()]
        .into_iter()
        .chain(argv.iter().map(OsString::from))
        .collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = run_with(
        "site",
        program,
        params,
        &argv,
        &Scripted::new("local", Vec::new()),
        &System::default(),
        &mut stdout,
        &mut stderr,
        Style::default(),
    );
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (status, text(stdout), text(stderr))
}

/// The part of the progress from the list of the hosts on, without the last
/// line, which has a time.
fn list(stderr: &str) -> &str {
    let from = stderr
        .find("Hosts:\n")
        .unwrap_or_else(|| panic!("no list: {stderr}"));
    let to = stderr.trim_end().rfind('\n').unwrap();
    &stderr[from..=to]
}

const OK: &str = "release: \"1\"";

#[test]
fn every_selected_host_is_in_the_list() {
    let file = format!(
        "hosts:
  a: {{vars: {{{OK}, run: change}}}}
  b: {{vars: {{{OK}}}}}
  c: {{vars: {{{OK}, run: fail}}}}
  d: {{vars: {{{OK}, check: 5301}}}}
  e: {{vars: {{{OK}, check: 5307}}}}
  f: {{vars: {{{OK}}}}}
"
    );
    // Two hosts fail the check, so the third failure ends the run.
    let (status, _, stderr) = run(&file, &["--max-failures=3", "--forks=1"]);
    assert_eq!(status, exit::FAILED);
    let want = "Hosts:
  changed      a
  unchanged    b
  failed       c (RCL5101)
  failed       e (RCL5307)
  not reached  d (RCL5301)
  not started  f
Run again on the rest: --limit=c,d,e,f
";
    assert_eq!(list(&stderr), want, "{stderr}");
    let (status, _, stderr) = run(&file, &["--max-failures=3", "--limit=b,a"]);
    assert_eq!(status, exit::SUCCESS, "{stderr}");
    let want = "Hosts:\n  changed      a\n  unchanged    b\n";
    assert_eq!(list(&stderr), want, "{stderr}");
}

/// A host that asks for a restart of the machine of the program ends the
/// run with a status of its own, unless another host failed (inventory.md,
/// section 7.2).
#[test]
fn a_host_can_ask_for_a_restart_of_the_machine_of_the_program() {
    let argv = ["--max-failures=3", "--forks=1"];
    let file = format!(
        "hosts:
  a: {{vars: {{{OK}, run: restart}}}}
  b: {{vars: {{{OK}}}}}
"
    );
    let (status, _, stderr) = run(&file, &argv);
    assert_eq!(status, exit::RESTART, "{stderr}");
    let want = "Hosts:
  failed       a (RCL5010)
  not started  b
Run again on the rest: --limit=a,b
";
    assert_eq!(list(&stderr), want, "{stderr}");
    let file = format!("{file}  c: {{vars: {{{OK}, check: 5301}}}}\n");
    let (status, _, stderr) = run(&file, &[&argv[..], &["--events=json"]].concat());
    assert_eq!(status, exit::FAILED, "{stderr}");
    let last = stderr.lines().last().unwrap();
    assert!(last.contains(r#""error":{"code":"RCL5301""#), "{last}");
}

/// Every selected host has one event with its outcome (events.md, section
/// 8). The hosts that did not start come before the end of the run.
#[test]
fn every_selected_host_has_an_event() {
    let file = format!(
        "hosts:
  a: {{vars: {{{OK}, run: change}}}}
  b: {{vars: {{{OK}}}}}
  c: {{vars: {{{OK}, run: fail}}}}
  d: {{vars: {{{OK}, check: 5301}}}}
  e: {{vars: {{{OK}}}}}
"
    );
    let argv = ["--events=json", "--max-failures=2", "--forks=1"];
    let (status, _, stderr) = run(&file, &argv);
    assert_eq!(status, exit::FAILED);
    // The last lines: the host that did not start, and the end of the run.
    let last: Vec<&str> = stderr.lines().rev().take(2).collect();
    assert!(last[0].contains(r#""event":"end""#), "{stderr}");
    assert!(last[1].contains(r#""name":"e""#), "{stderr}");
    let hosts = stderr.lines().filter_map(|l| {
        let (head, fields) = l.split_once(r#","name":"#)?;
        // The common fields, and no position.
        let head = head.strip_prefix(r#"{"version":1,"event":"host","time":"#)?;
        assert!(!head.contains(','), "{l}");
        Some(fields)
    });
    let want = [
        r#""d","outcome":"notReached","error":{"code":"RCL5301"}}"#,
        r#""a","outcome":"changed"}"#,
        r#""b","outcome":"unchanged"}"#,
        r#""c","outcome":"failed","error":{"code":"RCL5101"}}"#,
        r#""e","outcome":"notStarted"}"#,
    ];
    assert_eq!(hosts.collect::<Vec<_>>(), want, "{stderr}");
}

/// The path of a step of the scenario begins with the wrapper, so that the
/// steps of two hosts can be told apart. The depth does not count the
/// wrapper (events.md, section 2).
#[test]
fn the_steps_of_two_hosts_have_different_paths() {
    let file = format!("hosts:\n  a: {{vars: {{{OK}}}}}\n  b: {{vars: {{{OK}}}}}\n");
    let (status, _, stderr) = run(&file, &["--events=json", "--forks=1"]);
    assert_eq!(status, exit::SUCCESS, "{stderr}");
    let steps = stderr.lines().filter_map(|l| {
        let (_, step) = l.split_once(r#""event":"finished","#)?;
        let (_, step) = step.split_once(r#""at":"site.rcl:2:1","path":"#)?;
        Some(step.split_once(r#","operation""#)?.0)
    });
    let want = [0, 1].map(|host| {
        let wrapper = r#"{"at":"<inventory>:11:1"}"#;
        format!(r#"[{{"at":"<inventory>:9:1","index":{host}}},{wrapper}],"depth":0"#)
    });
    assert_eq!(steps.collect::<Vec<_>>(), want, "{stderr}");
}

#[test]
fn no_host_changes_when_as_many_fail_the_check_as_the_limit_allows() {
    let file = format!(
        "hosts:
  a: {{vars: {{{OK}, run: change}}}}
  b: {{vars: {{{OK}, check: 5303}}}}
  c: {{vars: {{{OK}, run: change}}}}
"
    );
    for argv in [&[][..], &["--max-failures=1"], &["--forks=1"]] {
        let (status, _, stderr) = run(&file, argv);
        assert_eq!(status, exit::FAILED);
        let want = "Hosts:
  not reached  b (RCL5303)
  not started  a
  not started  c
Run again on the rest: --limit=a,b,c
";
        assert_eq!(list(&stderr), want, "{argv:?}: {stderr}");
        let block =
            "not reached b\n  RCL5303 AuthenticationFailed at hosts.yaml:3:3\n  the check failed\n";
        assert!(stderr.contains(block), "{stderr}");
        assert!(!stderr.contains("Ping"), "{stderr}");
    }
}

/// The error of the run is that of the first host that failed, in the
/// order of the names, with its place outside the wrapper.
#[test]
fn the_error_of_the_run_is_that_of_the_first_host() {
    let rows = [
        // A host that failed the check has the place of its name.
        (
            format!("  a: {{vars: {{{OK}}}}}\n  b: {{vars: {{{OK}, check: 5302}}}}\n"),
            r#""error":{"code":"RCL5302","message":"the check failed","at":"hosts.yaml:3:3"}"#,
        ),
        // A value that does not fit has its own place.
        (
            "  a: {vars: {release: 1.20}}\n".to_owned(),
            r#""error":{"code":"RCL6103","message":"the parameter release: expected string, found Float: put the value in quotes","at":"hosts.yaml:2:23"}"#,
        ),
        (
            "  a: {groups: [g]}\ngroups:\n  g: {vars: {release: 7}}\n".to_owned(),
            r#""error":{"code":"RCL6103","message":"the parameter release: expected string, found Int: put the value in quotes","at":"hosts.yaml:4:23"}"#,
        ),
        // So has a host without a value for a required parameter.
        (
            "  a: {}\n".to_owned(),
            r#""error":{"code":"RCL6103","message":"the parameter release has no value: give it with an option, or in vars of a or of a group of it","at":"hosts.yaml:2:3"}"#,
        ),
        // A failure of the scenario keeps its place, and the invocation by
        // the wrapper is no frame.
        (
            format!("  a: {{vars: {{{OK}, run: fail}}}}\n  b: {{vars: {{{OK}, check: 5301}}}}\n"),
            r#""error":{"code":"RCL5101","message":"no answer from a","at":"site.rcl:2:1"}"#,
        ),
    ];
    for (hosts, want) in rows {
        let file = format!("hosts:\n{hosts}");
        let argv = ["--events=json", "--max-failures=2"];
        let (status, _, stderr) = run(&file, &argv);
        assert_eq!(status, exit::FAILED);
        let last = stderr.lines().last().unwrap();
        assert!(last.contains(want), "{hosts}: {last}");
        let fail = stderr.lines().find(|l| l.contains(r#""operation":"fail""#));
        assert_eq!(fail, None);
    }
}

#[test]
fn the_values_of_the_command_line_reach_the_scenario() {
    let file = "hosts:\n  a: {vars: {release: 1.20}}\n";
    // An option wins over vars. A default stays out.
    let (status, stdout, stderr) = run(file, &["--release=2"]);
    assert_eq!(
        (status, &*stdout),
        (exit::SUCCESS, "{\"release\":\"2\"}\n"),
        "{stderr}"
    );
    let (_, stdout, _) = run(file, &["--release", "2", "--keep=4"]);
    assert_eq!(stdout, "{\"keep\":4,\"release\":\"2\"}\n");
}

#[test]
fn a_check_of_the_command_line_runs_no_host() {
    let file = "hosts:\n  a: {vars: {release: \"1\"}}\n";
    let nothing = (exit::SUCCESS, String::new(), String::new());
    assert_eq!(run(file, &["--runcil:check"]), nothing);
    let (status, stdout, stderr) = run(file, &["--runcil:check", "--limit=b", "--forks=x"]);
    assert_eq!((status, &*stdout), (exit::USAGE, ""), "{stderr}");
    assert!(
        stderr.contains("--limit") && stderr.contains("--forks"),
        "{stderr}"
    );
}

/// The errors of the hosts have places in the files of Ansible (inventory.md,
/// section 8.1).
#[test]
fn a_run_over_a_converted_inventory() {
    let id = std::thread::current().id();
    let path = std::env::temp_dir().join(format!("rcl-converted-{}-{id:?}", std::process::id()));
    let text = r#"hosts:\n  a:\n    vars:\n      release: 7\n  b: {}\n  c: {}\n"#;
    let places = r#"[2,"hosts.ini",3],[4,"group_vars/all.yml",8],[5,"hosts.ini",4]"#;
    let object = format!(
        r#"{{"path":"hosts.ini","text":"{text}","places":[{places}],"hosts":["a","b"],"local":[],"plays":[]}}"#
    );
    fs::write(&path, object).unwrap();
    let file = fs::File::open(&path).unwrap();
    fs::remove_file(&path).unwrap();
    // The check and the run get the same open file.
    let nothing = (exit::SUCCESS, String::new(), String::new());
    assert_eq!(run_converted(&file, &["--runcil:check"]), nothing);
    let rows = [("a", "group_vars/all.yml:8:1"), ("b", "hosts.ini:4:1")];
    for (host, at) in rows {
        let limit = format!("--limit={host}");
        let (status, _, stderr) = run_converted(&file, &["--events=json", &limit]);
        assert_eq!(status, exit::FAILED, "{stderr}");
        let last = stderr.lines().last().unwrap();
        assert!(last.contains(&format!(r#""at":"{at}""#)), "{last}");
    }
    let (status, _, stderr) = run_converted(&file, &["--events=json", "--release=1"]);
    assert_eq!(status, exit::SUCCESS, "{stderr}");
    let hosts = stderr.lines().filter(|l| l.contains(r#""event":"host""#));
    assert_eq!(hosts.count(), 2, "{stderr}");
}

/// A host has one outcome for all plays that have it, and a play runs on its
/// own hosts only (inventory.md, section 8.4).
#[test]
fn a_run_of_several_plays() {
    let (program, params) = two_plays();
    // The outcomes of a run over a, which both plays have, b, which the first
    // one has, and c, which the second one has. `does` is what a play does on
    // a host.
    let outcomes = |does: [(&str, &str); 3], argv: &[&str]| {
        let id = std::thread::current().id();
        let file = format!("rcl-plays-{}-{id:?}", std::process::id());
        let path = std::env::temp_dir().join(file);
        let host = |(name, run)| format!(r"  {name}: {{vars: {{release: x, run: {run}}}}}\n");
        let text = does.map(host).concat();
        let first = r#"{"hosts":["a","b"],"params":["release"]}"#;
        let second = r#"{"hosts":["a","c"],"params":["keep"]}"#;
        let object = format!(
            r#"{{"path":"hosts.yaml","text":"hosts:\n{text}","places":[],"hosts":["a","b","c"],"local":[],"plays":[{first},{second}]}}"#
        );
        fs::write(&path, object).unwrap();
        let file = fs::File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let argv = [&["--events=json", "--forks=1"], argv].concat();
        let (status, _, stderr) = run_program(&program, &params, &file, &argv);
        let mut outcomes = Vec::new();
        for line in stderr.lines().filter(|l| l.contains(r#""event":"host""#)) {
            let field = |name: &str| {
                let from = line.split_once(&format!(r#""{name}":""#)).unwrap().1;
                from.split_once('"').unwrap().0.to_owned()
            };
            outcomes.push(format!("{} {}", field("name"), field("outcome")));
        }
        // The pings of the plays, the evidence of what ran.
        let pings = stderr
            .lines()
            .filter(|l| l.contains(r#""event":"finished""#) && l.contains(r#""title":"Ping""#));
        (status, outcomes.join(", "), pings.count())
    };
    let ok = |hosts: &str, pings| (exit::SUCCESS, hosts.to_owned(), pings);
    // b is done after the first play, a and c after the second one.
    let changes = [("a", "change"), ("b", "nothing"), ("c", "change")];
    let got = outcomes(changes, &[]);
    assert_eq!(got, ok("b unchanged, a changed, c changed", 4));
    let got = outcomes(changes, &["--limit=c"]);
    assert_eq!(got, ok("c changed", 1));
    // The second play does not start after a host failed in the first one.
    let fails = [("a", "change"), ("b", "fail"), ("c", "change")];
    let want = "b failed, a notStarted, c notStarted".to_owned();
    assert_eq!(outcomes(fails, &[]), (exit::FAILED, want, 2));
}

#[test]
fn with_verbose_the_run_says_where_the_values_come_from() {
    let file = "hosts:
  a: {vars: {release: \"1\", keep: 5}}
  b: {groups: [g]}
groups:
  g: {vars: {release: \"2\"}}
";
    let from = |argv: &[&str]| {
        let (status, _, stderr) = run(file, argv);
        assert_eq!(status, exit::SUCCESS, "{stderr}");
        let lines = stderr.lines().filter(|l| l.contains(" from "));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let want = [
        "a: release from the host, keep from the host",
        "b: release from the group g, keep from the default",
    ];
    assert_eq!(from(&["--verbose", "--forks=1"]), want);
    let want = ["b: release from the command line, keep from the default"];
    assert_eq!(from(&["--verbose", "--limit=b", "--release=3"]), want);
    assert_eq!(from(&[]), [""; 0]);
    assert_eq!(from(&["--verbose", "--events=json"]), [""; 0]);
}

#[test]
fn the_options_of_the_wrapper() {
    let file = "hosts:\n  a: {}\n";
    let limit = |name| format!("site: the option --{name} takes an integer of at least 1\n");
    let rows = [
        ("--forks=0", limit("forks")),
        ("--forks=x", limit("forks")),
        ("--forks", limit("forks")),
        ("--max-failures=-1", limit("max-failures")),
        // No name of the wrapper is an option.
        (
            "--parallel=2",
            "site: unknown option --parallel\n".to_owned(),
        ),
        ("--given=x", "site: unknown option --given\n".to_owned()),
        (
            "--local-user=x",
            "site: unknown option --local-user\n".to_owned(),
        ),
        (
            "--keep=x",
            "site: --keep: \"x\" is not a value of the type int\n".to_owned(),
        ),
    ];
    for (option, want) in rows {
        let (status, _, stderr) = run(file, &[option]);
        let want = format!("{want}Run site --help for the options.\n");
        assert_eq!((status, stderr), (exit::USAGE, want), "{option}");
    }
    let (_, stdout, _) = run(file, &["--help"]);
    for line in [
        "  --release <string>  (required here or in vars of each host)\n",
        "  --keep <int>  (default: 3)\n",
        "  --inventory <path>  (required)\n",
        "  --forks <n>         How many hosts work at the same time\n",
        "  --max-failures <n>  After how many failed hosts no new host starts\n",
    ] {
        assert!(stdout.contains(line), "{line:?} in {stdout}");
    }
    assert!(!stdout.contains("given"), "{stdout}");
}

#[test]
fn a_case_of_the_wrapper() {
    let dir = std::env::temp_dir().join(format!("rcl-hosts-case-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("hosts.yaml");
    fs::write(&path, "hosts:\n  a: {}\n").unwrap();
    let argv = [
        OsString::from(format!("--inventory={}", path.display())),
        "--forks=1".into(),
    ];
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = case::run_with(
        "cases",
        1,
        &|_| (Sources::default(), wrapper(), params()),
        &argv,
        &mut br#"{"case": 0, "args": {"release": "2"}}"#.as_slice(),
        &Scripted::new("local", Vec::new()),
        &System::default(),
        &mut stdout,
        &mut stderr,
        Style::default(),
    );
    fs::remove_dir_all(&dir).unwrap();
    let stderr = String::from_utf8(stderr).unwrap();
    assert_eq!(status, exit::SUCCESS, "{stderr}");
    assert_eq!(stdout, b"{\"$map\":{\"release\":\"2\"}}\n");
}

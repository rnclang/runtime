//! A walk over every operation of the contracts with secret arguments: no
//! output of a run holds the secret (secrets.md, section 7).
//!
//! The contract files say which operations exist and which of their
//! arguments accept a secret. The walk gives each of them one in every form
//! that its type has, on the machine of the program and on one behind a
//! shell, and lets every call to the machine fail once with a message that
//! quotes the secret. An operation or an argument that the walk does not
//! know fails it, so that nobody has to remember to add a new one. The same
//! machine must not show the secret in a step with public arguments and
//! `sensitive: true`, on the step or on an operation around it.

mod servers;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rcl_rt::cli::{self, secrets};
use rcl_rt::clock::{SystemClock, Timestamp, Watch};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::tags::TagOptions;
use rcl_rt::engine::{
    Binding, Env, Expr, Invocation, Level, Match, Module, Operation, Part, Policy, Program,
    RunInfo, Scenario, Sensitive, Sequence, SessionAddr, SessionKind, SessionRow, Settings, Step,
    Stop,
};
use rcl_rt::event::json::Json;
use rcl_rt::event::record::{Recorded, Sources, Start};
use rcl_rt::event::text::Style;
use rcl_rt::event::{Both, Position};
use rcl_rt::func::document::{Node, Text};
use rcl_rt::func::yaml;
use rcl_rt::host::local::{Local, spawn::Spawn};
use rcl_rt::host::posix::Posix;
use rcl_rt::host::{
    Connection, CreateRequest, Created, DirectoryRequest, ExecRequest, ExecResult, Failure,
    FileInfo, Machine, NetSettings, Network, Progress, Removal, Route, Source, Stream,
    WriteRequest, Written,
};
use rcl_rt::op;
use rcl_rt::secure::Wiped;
use rcl_rt::session::{Below, Direct, Opened, Provider, SessionType, ssh::SSH, sudo::SUDO};
use rcl_rt::terminal::{Dialog, Terminal};
use rcl_rt::value::Value;
use rcl_rt::{Code, EvalError, Pos};
use servers::{Server, answer, closed_port};

const SECRET: &str = "s3cr3t-Value-42";
/// The parts of the secret that no output holds. The second one is in
/// Base64, as `Authorization` has it.
const TRACES: [&str; 2] = ["s3cr3t", "czNjcjN0"];

// ---- the forms of a secret ----

/// The value of an argument, and what of it is not public: `None` for a
/// public value, no parts for a value that is secret as a whole.
#[derive(Clone)]
struct Given(Value, Option<Vec<Part>>);

fn list(items: &[&str]) -> Value {
    Value::list(items.iter().map(|s| Value::str(s)).collect())
}

fn map(name: &str, value: &str) -> Value {
    Value::map(vec![(Value::str(name), Value::str(value))]).unwrap()
}

/// The forms in which an argument of the type `ty` gets the secret. Nothing
/// listens on the port `closed`.
fn forms(arg: &str, ty: &str, server: u16, closed: u16) -> Vec<Given> {
    let whole = |value| Given(value, Some(vec![]));
    let s = |text: &str| text.replace('$', SECRET);
    match (arg, ty) {
        ("url" | "to", "string") => [
            "$".to_owned(),
            "$://127.0.0.1/".to_owned(),
            "http://127.0.0.1:$/".to_owned(),
            "http://$.invalid/".to_owned(),
            "http://a:b:$@127.0.0.1/".to_owned(),
            "http://127.0.0.1/\n$".to_owned(),
            format!("http://127.0.0.1:{closed}/$"),
            format!("https://$@127.0.0.1:{server}/$"),
            format!("http://127.0.0.1:{server}/$?$"),
        ]
        .iter()
        .map(|url| whole(Value::string(s(url))))
        .collect(),
        (_, "string") => ["$", "$\n", "$\0", "a:$"]
            .iter()
            .map(|text| whole(Value::string(s(text))))
            .collect(),
        (_, "stream") => vec![
            whole(Value::str(SECRET)),
            whole(Value::bytes(format!("{SECRET}\0\u{ff}").into_bytes())),
        ],
        (_, "list[string]") => {
            let fails = "printf '%s' \"$1\" >&2; printf '%s' \"$1\"; exit 3";
            let mut out = Vec::new();
            for (items, index) in [
                (vec![SECRET], 0),
                (vec![SECRET, "--flag"], 0),
                (vec!["sh", "-c", fails, "sh", SECRET], 4),
                (vec!["true", "s3cr3t\0"], 1),
                (vec!["s3cr3t\0"], 0),
                (vec!["s3cr3t=\n"], 0),
            ] {
                out.push(whole(list(&items)));
                out.push(Given(list(&items), Some(vec![Part::Index(index)])));
            }
            out
        }
        (_, "map[string]") => {
            let mut out: Vec<Given> = ["$", "$=", "$ x", "$\0", "$\n", "1$"]
                .iter()
                .map(|name| whole(map(&s(name), "x")))
                .collect();
            for value in ["$", "$\n", "$\0"] {
                let value = map("TOKEN", &s(value));
                out.push(whole(value.clone()));
                out.push(Given(value, Some(vec![Part::Key("TOKEN".to_owned())])));
            }
            out
        }
        _ => panic!("the walk has no secret for {arg} of the type {ty}"),
    }
}

fn expr(pos: u32, Given(value, hidden): &Given) -> (Expr, Vec<Part>) {
    let value = value.clone();
    let expr = Expr::new(Pos(pos), move |_, _| Ok(value.clone()));
    match hidden {
        None => (expr, vec![]),
        // Every sink of the contracts that accepts a secret also accepts
        // one that `expose` marked.
        Some(parts) => (expr.level(Level::Marked), parts.clone()),
    }
}

// ---- the operations ----

/// The public arguments of a call.
type Args = Vec<(&'static str, Value)>;

/// The operations that accept a secret, each with the public arguments of
/// the calls that get one. `$DIR` is the directory of the case and `$URL`
/// the server.
fn operations() -> Vec<(&'static dyn Operation, Args)> {
    let print = "printf '%s' \"$TOKEN\" >&2; printf '%s' \"$TOKEN\"; cat; cat >&2; exit 3";
    let exec = vec![("cmd", list(&["sh", "-c", print]))];
    let url = || ("url", Value::str("$URL"));
    let refuse = "cat \"$1\" >&2; cat \"$1\"; exit 1";
    vec![
        (&op::EXEC, exec.clone()),
        (&op::PROBE, exec),
        (
            &op::FILE,
            vec![
                ("path", Value::str("$DIR/app.conf")),
                ("content", Value::str("a = 1\n")),
                ("validate", list(&["sh", "-c", refuse, "check"])),
            ],
        ),
        (&op::PROMPT_SECRET, vec![("text", Value::str("Token"))]),
        (&op::HTTP_GET, vec![url()]),
        (&op::HTTP_POST, vec![url()]),
        (&op::HTTP_PUT, vec![url()]),
        (&op::HTTP_PATCH, vec![url()]),
        (&op::HTTP_DELETE, vec![url()]),
        (&op::HTTP_CHECK, vec![url()]),
        (
            &op::NET_DOWNLOAD,
            vec![
                url(),
                ("to", Value::str("$DIR/got")),
                ("sha256", Value::string("0".repeat(64))),
            ],
        ),
        (
            &op::NET_UPLOAD,
            vec![
                ("path", Value::str("$DIR/send")),
                ("to", Value::str("$URL")),
            ],
        ),
    ]
}

/// What the contract files say of an operation that the walk needs: its
/// name, the name and the type of each argument that accepts a secret, and
/// whether its output is always sensitive.
struct Contract {
    name: String,
    secrets: Vec<(String, String)>,
    output: bool,
}

fn get<'a>(node: &'a Node, key: &str) -> Option<&'a Node> {
    let Node::Object(members) = node else {
        return None;
    };
    members.iter().find(|(k, _)| **k == key).map(|(_, v)| v)
}

fn members<'a>(node: &'a Node, path: &[&str]) -> &'a [(Text, Node)] {
    let found = path.iter().try_fold(node, |node, key| get(node, key));
    match found {
        Some(Node::Object(members)) => members,
        _ => &[],
    }
}

/// The operations of the contracts, or their session types.
fn contracts(kind: &[&[&str]]) -> Vec<Contract> {
    let mut found = Vec::new();
    for file in ["core", "net", "ssh"] {
        let path = rcl_spec::dir().join(format!("spec/contracts/{file}.yaml"));
        let node = yaml::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        for (name, facts) in kind.iter().flat_map(|path| members(&node, path)) {
            let secrets = members(facts, &["arguments"])
                .iter()
                .filter(|(_, arg)| {
                    matches!(
                        get(arg, "sensitive"),
                        Some(Node::Plain(mark)) if matches!(mark.as_str(), "accept" | "expose")
                    )
                })
                .map(|(name, arg)| match get(arg, "type") {
                    Some(Node::Plain(ty) | Node::Str(ty)) => (name.to_string(), ty.to_string()),
                    ty => panic!("{name} has the type {ty:?}"),
                })
                .collect();
            let output = members(facts, &["result", "output"]);
            found.push(Contract {
                name: name.to_string(),
                secrets,
                output: output.iter().any(|(key, _)| **key == "sensitive"),
            });
        }
    }
    found
}

/// A call of an operation with a secret in one argument.
struct Case {
    op: &'static dyn Operation,
    name: String,
    args: Vec<(String, Given)>,
    /// The fields of the result that are sensitive.
    fields: Vec<String>,
}

impl Case {
    /// The step, with the marks that the compiler gives it.
    fn step(&self) -> Step {
        let mut inv = Invocation::new(self.op, Pos(0));
        for (pos, (name, given)) in (1..).zip(&self.args) {
            let (expr, parts) = expr(pos, given);
            inv = inv.arg(name, expr).unwrap().parts(parts);
        }
        Step::Invoke(inv.sensitive(self.fields.clone()))
    }
}

/// The public arguments `base` of an operation, with the directory and the
/// server of the case.
fn public(base: &[(&'static str, Value)], dir: &Path, server: u16) -> Vec<(String, Given)> {
    base.iter()
        .map(|(name, value)| {
            let value = value.as_str().map_or_else(
                || value.clone(),
                |text| {
                    Value::string(
                        text.replace("$DIR", dir.to_str().unwrap())
                            .replace("$URL", &format!("http://127.0.0.1:{server}/x")),
                    )
                },
            );
            ((*name).to_owned(), Given(value, None))
        })
        .collect()
}

/// Every operation that accepts a secret with every form of it.
fn cases(dir: &Path, server: u16, closed: u16) -> Vec<Case> {
    let known = operations();
    let mut cases = Vec::new();
    for contract in contracts(&[&["commands"], &["interfaces", "host", "commands"]]) {
        // The compiler makes an `exec` of `sh` (operations.md, section 3.7).
        if contract.secrets.is_empty() || contract.name == "sh" {
            continue;
        }
        let (op, base) = known
            .iter()
            .find(|(op, _)| op.info().name == contract.name)
            .unwrap_or_else(|| panic!("the walk does not know {}", contract.name));
        let info = op.info();
        // What a process prints is sensitive if the process got a secret
        // (secrets.md, section 5).
        let fields: &[&str] = match info.event_name() {
            "exec" => &["stdout", "stderr", "text"],
            _ if contract.output => &["output"],
            _ => &[],
        };
        for (arg, ty) in &contract.secrets {
            assert_ne!(
                info.sensitive[info.arg_index(arg).unwrap()],
                Sensitive::Reject,
                "{arg} of {}",
                info.name
            );
            for (i, form) in forms(arg, ty, server, closed).into_iter().enumerate() {
                let mut args = public(base, dir, server);
                args.retain(|(name, _)| name != arg);
                args.push((arg.clone(), form));
                cases.push(Case {
                    op: *op,
                    name: format!("{} {arg} {i}", info.name),
                    args,
                    fields: fields.iter().map(|f| (*f).to_owned()).collect(),
                });
            }
        }
    }
    cases
}

// ---- the machines ----

/// The machine of the program, whose call `at` fails with a message that
/// quotes the secret, as a careless machine would do it. Its warnings always
/// quote it.
struct Careless {
    at: usize,
    calls: AtomicUsize,
}

impl Careless {
    fn new(at: usize) -> Careless {
        Careless {
            at,
            calls: AtomicUsize::new(0),
        }
    }

    fn call(&self) -> Result<(), Failure> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == self.at {
            return Err(failure());
        }
        Ok(())
    }
}

fn failure() -> Failure {
    Failure::new(
        Code::OPERATION_FAILED,
        Progress::Completed,
        format!("cannot work with {SECRET}"),
    )
}

fn careless(written: Written) -> Written {
    Written {
        warnings: vec![format!("{SECRET} was not flushed").into()],
        ..written
    }
}

impl Machine for Careless {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.call()?;
        Local.exec(request, watch, output)
    }

    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.call()?;
        Local.exec_from(request, input, watch, output)
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        self.call()?;
        Local.stat(path, watch)
    }

    fn list(&self, path: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        self.call()?;
        Local.list(path, watch)
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        self.call()?;
        Local.read(path, watch)
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        self.call()?;
        Local.open(path, watch)
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        self.call()?;
        Local.write(request, watch).map(careless)
    }

    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        self.call()?;
        Local.write_from(request, content, watch).map(careless)
    }

    fn directory(&self, request: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        self.call()?;
        Local.directory(request, watch)
    }

    fn remove(&self, path: &str, removal: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        self.call()?;
        Local.remove(path, removal, watch)
    }

    fn link(&self, path: &str, target: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        self.call()?;
        Local.link(path, target, watch)
    }

    fn create(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        self.call()?;
        Local.create(request, watch)
    }

    fn existing(&self, path: &str, watch: &Watch<'_>) -> Result<Option<Vec<u8>>, Failure> {
        self.call()?;
        Local.existing(path, watch)
    }

    fn network(&self) -> Result<Route<'_>, Failure> {
        self.call()?;
        Ok(Route::Session(self))
    }
}

impl Network for Careless {
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        self.call()?;
        Local.connect(host, port, limit, watch)
    }

    fn settings(&self, _: &Watch<'_>) -> Result<NetSettings, Failure> {
        self.call()?;
        Ok(NetSettings::default())
    }
}

/// A terminal whose person types the secret, or that fails with it.
struct Typed(bool);

impl Terminal for Typed {
    fn take<'t>(&'t self, _: &Watch<'_>) -> Result<Box<dyn Dialog + 't>, Failure> {
        Ok(Box::new(Typed(self.0)))
    }
}

impl Dialog for Typed {
    fn ask(&mut self, _: &str, _: bool, _: &Watch<'_>) -> Result<Option<Wiped>, Failure> {
        if self.0 {
            return Err(failure());
        }
        Ok(Some(Wiped(SECRET.as_bytes().to_vec())))
    }

    fn say(&mut self, _: &str) -> Result<(), Failure> {
        Ok(())
    }
}

// ---- the outputs ----

/// A new directory, which is removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("rcl-walk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir.canonicalize().unwrap())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn program(steps: Vec<Step>, sessions: Vec<SessionRow>) -> Program {
    let mut seq = Sequence::new(1, steps);
    seq.sessions = sessions;
    Program {
        positions: (1..=12).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq,
        },
    }
}

/// Who answers the calls of a run.
struct World<'a> {
    machine: &'a dyn Machine,
    provider: &'a dyn Provider,
    terminal: &'a dyn Terminal,
}

/// Every output of a run: the events as JSON with all details, the record
/// and the error of the run.
fn outputs(program: &Program, mode: &dyn Mode, world: &World<'_>, dir: &Path) -> String {
    let records = dir.join("records");
    let mut json = Vec::new();
    let mut unused = Vec::new();
    let clock = SystemClock::new();
    let info = RunInfo {
        started: Timestamp::default(),
        id: "id".to_owned(),
    };
    let sources = Sources {
        entry: "main.rcl".to_owned(),
        tool: String::new(),
        files: vec![],
    };
    let start = Start {
        run: &info,
        sources: &sources,
        args: &[],
        tags: &TagOptions::default(),
        labels: &Default::default(),
        user: "u",
        machine: "m",
    };
    let error = {
        let mut events = Json::new(&mut json).verbose(true);
        let mut inner = Json::new(&mut unused);
        let mut record = Recorded::start(&mut inner, &records, 0, &start, &mut Vec::new());
        rcl_rt::engine::run(
            program,
            &mut Env {
                clock: &clock,
                sink: &mut Both(&mut events, &mut record),
                mode,
                target: world.machine,
                provider: world.provider,
                settings: Settings::default(),
                terminal: world.terminal,
                run: info.clone(),
            },
            vec![],
        )
        .error
    };
    // The answer of a server is public until the author marks it (secrets.md,
    // section 3), and the server of the walk answers with what it got. The
    // fields of the answer are the last ones of an event.
    let json = String::from_utf8(json).unwrap();
    let mut text: String = json
        .lines()
        .map(|line| {
            line.split(",\"statusCode\":")
                .next()
                .unwrap_or(line)
                .to_owned()
                + "\n"
        })
        .collect();
    for entry in fs::read_dir(&records).unwrap() {
        text.push_str(&fs::read_to_string(entry.unwrap().path()).unwrap());
    }
    fs::remove_dir_all(&records).unwrap();
    text.push_str(&format!("{error:?}\n"));
    text
}

/// What a program prints: the text for a person with all details, the
/// report of a dry run and the output of the scenario.
fn printed(program: &Program, machine: &dyn Machine, dry_run: bool) -> String {
    let mut argv = vec!["--verbose".into()];
    if dry_run {
        argv.push("--dry-run".into());
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    cli::run_with(
        "walk",
        program,
        &[],
        &argv,
        machine,
        &secrets::System::default(),
        &mut out,
        &mut err,
        Style::detect(false, None),
    );
    out.extend(err);
    String::from_utf8_lossy(&out).into_owned()
}

#[track_caller]
fn assert_no_trace(name: &str, text: &str) {
    for trace in TRACES {
        assert!(!text.contains(trace), "{name} shows a secret:\n{text}");
    }
}

/// The directory of a case has the file that `net.upload` sends.
fn prepare(dir: &Path) {
    fs::write(dir.join("send"), "x").unwrap();
    let _ = fs::remove_file(dir.join("app.conf"));
    let _ = fs::remove_file(dir.join("got"));
}

/// A server that answers with everything that it got, and whose status no
/// request expects.
fn echo() -> Server {
    Server::new(None, |got| answer(500, &[("X-Got", &got.line)], &got.body))
}

/// Runs every case on `machine` in both modes and looks at every output.
fn walk(name: &str, machine: &dyn Machine) {
    let dir = Dir::new(name);
    let server = echo();
    let closed = closed_port();
    let cases = cases(&dir.0, server.port, closed.port);
    assert!(cases.len() > 100, "{} cases", cases.len());
    for case in &cases {
        let program = program(vec![case.step()], vec![]);
        for (dry_run, mode) in [(false, &Run as &dyn Mode), (true, &DryRun)] {
            prepare(&dir.0);
            let world = World {
                machine,
                provider: &Direct::default(),
                terminal: &Typed(false),
            };
            let what = format!("{} on {name}, dry run {dry_run}", case.name);
            assert_no_trace(&what, &outputs(&program, mode, &world, &dir.0));
            prepare(&dir.0);
            assert_no_trace(&what, &printed(&program, machine, dry_run));
        }
    }
}

#[test]
fn no_output_shows_a_secret_on_the_machine_of_the_program() {
    walk("local", &Local);
}

#[test]
fn no_output_shows_a_secret_on_a_machine_behind_a_shell() {
    walk("posix", &Posix::new("web", Arc::new(Spawn::new())));
}

/// Lets every call to the machine in the program of `step` fail once with a
/// message that quotes the secret, in both modes. Gives the number of the
/// calls that failed.
fn quoted(name: &str, step: impl Fn() -> Step, dir: &Path) -> usize {
    let program = program(vec![step()], vec![]);
    let mut failed = 0;
    for (dry_run, mode) in [(false, &Run as &dyn Mode), (true, &DryRun)] {
        for at in 0.. {
            prepare(dir);
            let machine = Careless::new(at);
            let world = World {
                machine: &machine,
                provider: &Direct::default(),
                terminal: &Typed(true),
            };
            let what = format!("{name}, call {at}, dry run {dry_run}");
            assert_no_trace(&what, &outputs(&program, mode, &world, dir));
            if machine.calls.load(Ordering::SeqCst) <= at {
                break;
            }
            failed += 1;
        }
    }
    failed
}

/// A message of a machine is redacted in a step that got a secret, whatever
/// call it comes from.
#[test]
fn no_output_shows_a_secret_that_a_machine_quotes() {
    let dir = Dir::new("careless");
    let server = echo();
    let closed = closed_port();
    let failed: usize = cases(&dir.0, server.port, closed.port)
        .iter()
        .map(|case| quoted(&case.name, || case.step(), &dir.0))
        .sum();
    assert!(failed > 100, "{failed} calls failed");
}

/// The author can know more than the levels say: with `sensitive: true` a
/// message quotes nothing, although every argument is public. The property
/// of an operation that is a module, such as `file.line`, counts for every
/// step inside it.
#[test]
fn no_output_shows_what_a_machine_quotes_in_a_sensitive_operation() {
    let dir = Dir::new("sensitive");
    let server = echo();
    for (op, base) in operations() {
        let info = op.info();
        let plain = || {
            let mut inv = Invocation::new(op, Pos(0));
            for (pos, (name, given)) in (1..).zip(&public(&base, &dir.0, server.port)) {
                inv = inv.arg(name, expr(pos, given).0).unwrap();
            }
            inv
        };
        // The property covers the output and the fields of the contract.
        let fields = || match info.event_name() {
            "exec" => ["stdout", "stderr", "text"].map(String::from).to_vec(),
            _ => vec!["output".to_owned()],
        };
        let around = |body: Step| {
            let module = Module {
                name: "file.line".to_owned(),
                file: "std/prelude/file-line.rcl".to_owned(),
                params: vec![],
                seq: Arc::new(Sequence::new(0, vec![body])),
                operation: true,
                timeout: None,
                once: false,
                manages: None,
            };
            Invocation::module(Arc::new(module), Pos(8))
                .sensitive(vec!["output".to_owned()])
                .private()
        };
        let own = || Step::Invoke(plain().sensitive(fields()).private());
        let outer = || Step::Invoke(around(Step::Invoke(plain())));
        // The steps of a group run on threads of their own.
        let deeper = || {
            let group = Sequence::new(0, vec![Step::Invoke(plain())]);
            let each = Value::list(vec![Value::str("a"), Value::str("b")]);
            let group = Invocation::group(Arc::new(group), Pos(9))
                .each(Expr::new(Pos(10), move |_, _| Ok(each.clone())))
                .concurrency(Expr::new(Pos(11), |_, _| Ok(Value::int(2))));
            Step::Invoke(around(Step::Invoke(group)))
        };
        let steps: [(&str, &dyn Fn() -> Step); 3] =
            [("its own", &own), ("around", &outer), ("threads", &deeper)];
        for (place, step) in steps {
            let name = format!("{}, sensitive {place}", info.name);
            let failed = quoted(&name, step, &dir.0);
            assert!(failed > 0 || info.machine.is_none(), "{name}");
        }
    }
}

// ---- the scripts ----

/// The first word of `text`, a piece of a shell script, and what follows it.
/// A double quote inside `$(...)` does not end the word.
fn word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    let quote = text.chars().next().filter(|c| matches!(c, '\'' | '"'));
    let Some(quote) = quote else {
        return text.split_at(text.find([' ', ';']).unwrap_or(text.len()));
    };
    let mut depth = 0;
    for (i, c) in text.char_indices().skip(1) {
        match c {
            '(' if quote == '"' && text[..i].ends_with('$') => depth += 1,
            ')' if depth > 0 => depth -= 1,
            c if c == quote && depth == 0 => return (&text[..=i], &text[i + 1..]),
            _ => {}
        }
    }
    panic!("the word does not end: {text}")
}

/// The names of the variables and of the commands that a word inserts.
fn inserted(word: &str) -> Vec<&str> {
    let pieces = word.split('$').skip(1);
    let names = pieces.map(|piece| {
        let name = piece.trim_start_matches(['{', '(']);
        // A parameter of a function has one digit.
        let end = match name.starts_with(|c: char| c.is_ascii_digit()) {
            true => Some(1),
            false => name.find(|c: char| !c.is_ascii_alphanumeric() && c != '_'),
        };
        &name[..end.unwrap_or(name.len())]
    });
    names.collect()
}

/// The runtime states the text of a script as public, because it cannot see
/// what the script put into it. So a text inserts only what is on this list:
/// a path, a setting, or words of the script. What a tool said or a file
/// holds is the third argument of `rcl_fail`, which is a quote.
#[test]
fn the_text_of_a_script_inserts_only_public_values() {
    // The path of the call, and the words for a kind of file.
    const EVERYWHERE: [&str; 2] = ["rcl_p", "rcl_kind"];
    const IN_ONE_FILE: [(&str, &str); 8] = [
        ("bootid.sh", "rcl_i"),
        ("exec.sh", "rcl_in"),
        // One of the texts that `rcl_search` sets.
        ("exec.sh", "rcl_w"),
        // The name of an owner or a group, and the start of a text.
        ("prelude.sh", "1"),
        ("prelude.sh", "2"),
        ("receive.sh", "rcl_from"),
        ("write.sh", "rcl_bk"),
        ("write.sh", "rcl_how"),
    ];
    let mut texts = 0;
    for entry in fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/host/posix")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "sh") {
            continue;
        }
        let file = path.file_name().unwrap().to_str().unwrap();
        let script = fs::read_to_string(&path).unwrap();
        for line in script.lines().filter(|l| !l.trim_start().starts_with('#')) {
            // Both take the text as the second argument.
            for call in ["rcl_fail ", "rcl_absent "] {
                for args in line.split(call).skip(1) {
                    let (text, _) = word(word(args).1);
                    texts += 1;
                    for name in inserted(text) {
                        let known =
                            EVERYWHERE.contains(&name) || IN_ONE_FILE.contains(&(file, name));
                        assert!(known, "{file} puts {name} into a text: {text}");
                    }
                }
            }
        }
    }
    assert!(texts > 50, "{texts} texts");
}

// ---- the outputs of steps ----

/// Every shape of a step that can give an output, with a secret in it. The
/// tables mark the expression alone, as they do for a group.
#[test]
fn no_output_shows_a_secret_that_a_step_gives() {
    const FAILED: &str = "a step that failed";
    let output = || {
        Expr::new(Pos(1), |_, _| {
            let fields = vec![(Value::str("token"), Value::str(SECRET))];
            Value::map(fields).map_err(|_| unreachable!("one key"))
        })
        .level(Level::Sensitive)
    };
    let exec = || {
        Invocation::new(&op::EXEC, Pos(2))
            .arg("cmd", expr(3, &Given(list(&["true"]), None)).0)
            .unwrap()
    };
    let steps = |step: Invocation| Sequence::new(1, vec![Step::Invoke(step)]);
    let with_output = || Arc::new(steps(exec()).output(output()));
    let module = |seq: Arc<Sequence>, operation: bool| {
        let module = Module {
            name: "work".to_owned(),
            file: "work.rcl".to_owned(),
            params: vec![],
            seq,
            operation,
            timeout: None,
            once: false,
            manages: None,
        };
        Invocation::module(Arc::new(module), Pos(4))
    };
    let group = |seq: Arc<Sequence>| Invocation::group(seq, Pos(5));
    let each = |inv: Invocation| {
        inv.each(expr(6, &Given(list(&["a", "b"]), None)).0)
            .concurrency(expr(7, &Given(Value::int(2), None)).0)
    };
    let matching = |step: Invocation| {
        Step::Match(Match {
            pos: Pos(8),
            subject: expr(8, &Given(Value::str("a"), None)).0,
            cases: vec![(
                expr(9, &Given(Value::str("a"), None)).0,
                Arc::new(steps(step).output(output())),
            )],
            otherwise: None,
            slot: Some(0),
        })
    };
    let shapes: Vec<(&str, Step)> = vec![
        ("an operation", Step::Invoke(exec().output(output()))),
        ("a group", Step::Invoke(group(with_output()))),
        ("a repeated group", Step::Invoke(each(group(with_output())))),
        ("a module", Step::Invoke(module(with_output(), false))),
        (
            "an operation that is a module",
            Step::Invoke(module(with_output(), true)),
        ),
        (
            "a repeated module",
            Step::Invoke(each(module(with_output(), false))),
        ),
        (
            "a group in a module",
            Step::Invoke(module(Arc::new(steps(group(with_output()))), false)),
        ),
        ("a match", matching(group(with_output()))),
        (
            "a hook",
            Step::Invoke(exec().always(Arc::new(steps(group(with_output()))))),
        ),
        // A step that failed has no output, whatever its steps gave.
        (
            FAILED,
            Step::Invoke(group(Arc::new(
                steps(
                    group(with_output())
                        .policy(Policy::FailedWhen, expr(10, &Given(Value::TRUE, None)).0),
                )
                .output(output()),
            ))),
        ),
    ];
    let dir = Dir::new("outputs");
    for (name, step) in shapes {
        let program = program(vec![step], vec![]);
        for (dry_run, mode) in [(false, &Run as &dyn Mode), (true, &DryRun)] {
            let world = World {
                machine: &Local,
                provider: &Direct::default(),
                terminal: &Typed(false),
            };
            let what = format!("{name}, dry run {dry_run}");
            let text = outputs(&program, mode, &world, &dir.0);
            assert_no_trace(&what, &text);
            // In a dry run, a public output that is not known stands there.
            if !dry_run {
                let hidden = text.matches("\"output\":{\"$redacted\":true}").count();
                let all = text.matches("\"output\":").count();
                assert_eq!(all, hidden, "{what}: {text}");
                assert_eq!(hidden > 0, name != FAILED, "{what}: {text}");
            }
            assert_no_trace(&what, &printed(&program, &Local, dry_run));
        }
    }
}

// ---- the settings of sessions ----

/// A provider whose sessions do not open, with a message that quotes the
/// secret.
struct Closed;

impl Provider for Closed {
    fn open(
        &self,
        _: &'static dyn SessionType,
        _: &rcl_rt::session::Settings,
        _: Below<'_>,
        _: &Watch<'_>,
    ) -> Opened {
        Opened::failed("web", failure())
    }
}

/// Every setting of a session that accepts a secret, with a type that works
/// and with one that quotes everything.
#[test]
fn no_output_shows_a_secret_setting_of_a_session() {
    let dir = Dir::new("sessions");
    let types: [&'static dyn SessionType; 2] = [&SUDO, &SSH];
    let closed = closed_port();
    let known = dir.0.join("known");
    let mut checked = 0;
    for contract in contracts(&[&["sessions"]]) {
        if contract.secrets.is_empty() {
            continue;
        }
        let ty = types
            .into_iter()
            .find(|ty| ty.info().name == contract.name)
            .unwrap_or_else(|| panic!("the walk does not know {}", contract.name));
        let info = ty.info();
        let public = [
            ("host", Value::str("127.0.0.1")),
            ("port", Value::int(closed.port.into())),
            ("verify", Value::str("new")),
            ("knownHosts", Value::str(known.to_str().unwrap())),
        ];
        for (arg, kind) in &contract.secrets {
            for (i, form) in forms(arg, kind, 0, closed.port).iter().enumerate() {
                let index = |name: &str| info.setting_index(name);
                let mut args: Vec<(usize, Expr)> = public
                    .iter()
                    .filter_map(|(name, value)| {
                        Some((index(name)?, expr(1, &Given(value.clone(), None)).0))
                    })
                    .collect();
                args.push((index(arg).unwrap(), expr(2, form).0));
                let row = SessionRow::new(SessionKind::Managed, "web", Some(ty));
                let session = Step::Session(Binding {
                    row: 0,
                    pos: Pos(0),
                    args,
                });
                let step = Invocation::new(&op::EXEC, Pos(3))
                    .arg("cmd", expr(4, &Given(list(&["true"]), None)).0)
                    .unwrap()
                    .target(SessionAddr::Row {
                        outward: 0,
                        index: 0,
                    });
                let program = program(vec![session, Step::Invoke(step)], vec![row]);
                let direct = Direct::default();
                let providers: [(&str, &dyn Provider); 2] =
                    [("direct", &direct), ("closed", &Closed)];
                for (name, provider) in providers {
                    let world = World {
                        machine: &NoSudo,
                        provider,
                        terminal: &Typed(false),
                    };
                    let what = format!("{} {arg} {i}, {name}", contract.name);
                    let text = outputs(&program, &Run, &world, &dir.0);
                    assert!(text.contains("\"error\""), "{what}: {text}");
                    assert_no_trace(&what, &text);
                }
                checked += 1;
            }
        }
    }
    assert!(checked >= 8, "{checked} settings");
}

/// A machine without `sudo`: a test must not ask the one of its machine.
struct NoSudo;

impl Machine for NoSudo {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        Err(Failure::new(
            Code::PROGRAM_NOT_FOUND,
            Progress::NotStarted,
            format!("{request:?} {SECRET}"),
        ))
    }
}

// ---- the expressions and the other steps ----

/// An expression that is not public and whose error quotes its value.
fn failing(pos: u32) -> Expr {
    Expr::new(Pos(pos), |_, _| {
        Err(Stop::Error(EvalError::new(
            Code(4001),
            Pos(1),
            format!("{SECRET} is not an int"),
        )))
    })
    .level(Level::Sensitive)
}

/// A `match` without a case that fits names the value that it compared
/// (execution.md, section 2.6), and an error of an expression can quote it.
#[test]
fn no_output_shows_a_secret_of_an_expression() {
    let dir = Dir::new("expressions");
    let public = |value: Value| expr(2, &Given(value, None)).0;
    let secret = |value: Value| expr(1, &Given(value, Some(vec![]))).0;
    let exec = || {
        Invocation::new(&op::EXEC, Pos(0))
            .arg("cmd", public(list(&["true"])))
            .unwrap()
    };
    let matching = |subject: Expr, case: Expr| {
        Step::Match(Match {
            pos: Pos(0),
            subject,
            cases: vec![(case, Arc::new(Sequence::new(0, vec![])))],
            otherwise: None,
            slot: None,
        })
    };
    let other = || public(Value::str("other"));
    let rows = [
        (
            "a subject",
            matching(secret(Value::str(SECRET)), other()),
            Code::NO_MATCHING_CASE,
        ),
        (
            "a subject that is a list",
            matching(secret(list(&["a", SECRET])), other()),
            Code::NO_MATCHING_CASE,
        ),
        (
            "an error of a subject",
            matching(failing(1), other()),
            Code(4001),
        ),
        (
            "an error of a case",
            matching(secret(Value::str("a")), failing(1)),
            Code(4001),
        ),
        (
            "an error of a value",
            Step::Value {
                slot: 0,
                expr: failing(1),
            },
            Code(4001),
        ),
        (
            "an error of an argument",
            Step::Invoke(exec().arg("stdin", failing(1)).unwrap()),
            Code(4001),
        ),
        (
            "an error of an output",
            Step::Invoke(exec().output(failing(1))),
            Code(4001),
        ),
        (
            "an error of a collection",
            Step::Invoke(exec().each(failing(1))),
            Code(4001),
        ),
    ];
    for (name, step, code) in rows {
        let program = program(vec![step], vec![]);
        let world = World {
            machine: &Local,
            provider: &Direct::default(),
            terminal: &Typed(false),
        };
        let text = outputs(&program, &Run, &world, &dir.0);
        assert!(text.contains(&code.to_string()), "{name}: {text}");
        assert_no_trace(name, &text);
        assert_no_trace(name, &printed(&program, &Local, false));
    }
}

//! What a rule has of the machine under test: a directory of its own there,
//! the operations through the engine, and a look at the entries that does
//! not use the calls on files under test.

use std::time::{Duration, Instant};

use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{
    Env, Expr, Invocation, Operation, Policy, Program, RunInfo, Scenario, Sequence, Settings, Step,
};
use rcl_rt::event::{Event, Position, Sink};
use rcl_rt::host::{ExecRequest, Exit, Machine};
use rcl_rt::value::{Value, notation};
use rcl_rt::{Code, Pos};

use crate::machines::{Dir, Opened, watch};

pub const SECOND: i64 = 1_000_000_000;

/// The arguments of an operation, by the names of its contract.
pub type Args<'a> = &'a [(&'a str, Value)];

pub fn s(text: &str) -> Value {
    Value::str(text)
}

pub fn n(number: i64) -> Value {
    Value::int(number)
}

pub fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|i| s(i)).collect())
}

pub fn env(entries: &[(&str, &str)]) -> Value {
    Value::map(entries.iter().map(|(k, v)| (s(k), s(v))).collect()).unwrap()
}

/// The machine of a test, with a directory that the test owns.
pub struct On {
    pub machine: Box<dyn Machine>,
    /// See [`Opened::root`].
    pub root: Option<Box<dyn Machine>>,
    /// The directory, without a symbolic link in it.
    pub dir: String,
    /// The user and the group of the session.
    pub uid: u32,
    pub gid: u32,
    /// Whether the machine is `local`, which needs no shell.
    pub local: bool,
    /// Removed after the last call: `sh` is a link in it.
    _host: Option<Dir>,
}

/// An entry of the machine, as `stat` and `cat` there show it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub inode: u64,
    /// The content of a regular file.
    pub content: Vec<u8>,
}

impl Found {
    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.content).unwrap()
    }
}

/// The result of an operation, and what the engine reported with it.
pub struct Ran {
    pub result: Value,
    pub warnings: Vec<String>,
}

impl Ran {
    pub fn field(&self, name: &str) -> &Value {
        let record = self.result.as_record().unwrap();
        record.field(name).unwrap()
    }

    /// The code of the failure, or an empty text.
    pub fn code(&self) -> String {
        self.failure("code")
    }

    pub fn message(&self) -> String {
        self.failure("message")
    }

    fn failure(&self, name: &str) -> String {
        let field = |e: &Value| e.as_record()?.field(name)?.as_str().map(str::to_owned);
        field(self.field("error")).unwrap_or_default()
    }

    /// The fields `names` in notation; `-` for one that is missing.
    pub fn show(&self, names: &[&str]) -> String {
        let show = |v: &Value| match v {
            v if v.is_missing() => "-".to_owned(),
            v => notation::write(v),
        };
        let fields: Vec<String> = names
            .iter()
            .map(|name| format!("{name}={}", show(self.field(name))))
            .collect();
        fields.join(" ")
    }
}

/// Keeps the end of the step and the warnings.
struct Last<'a> {
    result: Option<Value>,
    warnings: Vec<String>,
    on_output: &'a (dyn Fn() + Sync),
}

impl Sink for Last<'_> {
    fn wants_output(&self) -> bool {
        true
    }

    fn event(&mut self, event: &Event<'_>) {
        match event {
            Event::Output { .. } => (self.on_output)(),
            Event::Finished { result, .. } => self.result = Some((*result).clone()),
            Event::Warning { message, .. } => self.warnings.push(message.to_string()),
            _ => {}
        }
    }
}

impl On {
    pub fn new(opened: Opened, rule: &str) -> On {
        let Opened { machine, root, dir } = opened;
        // The name of a directory has at most 255 bytes, and some rules make
        // names of that length below it, so the path stays short. On macOS, a
        // new directory gets the group of /tmp, and only a member of the
        // group of a file can set its set-group-ID bit.
        let short: String = rule.chars().take(12).collect();
        let script = "d=$(mktemp -d \"/tmp/rcl-$1.XXXXXX\") && cd \"$d\" && chgrp \"$(id -g)\" . && chmod 755 . \
                      && pwd -P && id -u && id -g";
        let out = output(&*machine, script, &[&short], b"");
        let out = String::from_utf8(out).unwrap();
        let mut lines = out.lines();
        let mut line = || lines.next().unwrap().to_owned();
        On {
            local: machine.name() == "local",
            machine,
            root,
            dir: line(),
            uid: line().parse().unwrap(),
            gid: line().parse().unwrap(),
            _host: dir,
        }
    }

    pub fn is_root(&self) -> bool {
        self.uid == 0
    }

    /// The path of the entry `name` of the directory.
    pub fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }

    /// The path as a value.
    pub fn at(&self, name: &str) -> Value {
        s(&self.path(name))
    }

    /// The output of a script on the machine, which has to succeed. It runs
    /// in the directory of the test.
    pub fn sh(&self, script: &str, args: &[&str]) -> String {
        let script = format!("cd '{}' || exit; {script}", self.dir);
        String::from_utf8(output(&*self.machine, &script, args, b"")).unwrap()
    }

    /// The same as root, if the test can be root there.
    pub fn sh_as_root(&self, script: &str, args: &[&str]) -> Option<String> {
        if self.is_root() {
            return Some(self.sh(script, args));
        }
        let script = format!("cd '{}' || exit; {script}", self.dir);
        let root = self.root.as_deref()?;
        Some(String::from_utf8(output(root, &script, args, b"")).unwrap())
    }

    /// Makes the regular file `name`.
    pub fn put(&self, name: &str, content: impl AsRef<[u8]>, mode: u32) {
        let mode = format!("{mode:o}");
        let script = "rm -f \"$1\" && cat >\"$1\" && chmod \"$2\" \"$1\"";
        let path = self.path(name);
        output(&*self.machine, script, &[&path, &mode], content.as_ref());
    }

    /// The entry `name`, or `None` if nothing is there.
    pub fn found(&self, name: &str) -> Option<Found> {
        const SCRIPT: &str = "\
            [ -e \"$1\" ] || [ -L \"$1\" ] || exit 0
            stat -c '%a %u %g %i' \"$1\" 2>/dev/null || stat -f '%Mp%Lp %u %g %i' \"$1\"
            if [ -f \"$1\" ] && [ ! -L \"$1\" ]; then cat \"$1\"; fi";
        let out = output(&*self.machine, SCRIPT, &[&self.path(name)], b"");
        if out.is_empty() {
            return None;
        }
        let end = out.iter().position(|b| *b == b'\n').unwrap();
        let line = std::str::from_utf8(&out[..end]).unwrap();
        let fields: Vec<&str> = line.split(' ').collect();
        Some(Found {
            mode: u32::from_str_radix(fields[0], 8).unwrap(),
            uid: fields[1].parse().unwrap(),
            gid: fields[2].parse().unwrap(),
            inode: fields[3].parse().unwrap(),
            content: out[end + 1..].to_vec(),
        })
    }

    /// The entry `name`, which has to be there.
    #[track_caller]
    pub fn get(&self, name: &str) -> Found {
        self.found(name)
            .unwrap_or_else(|| panic!("nothing has the path {}", self.path(name)))
    }

    /// Where the link `name` points.
    pub fn target(&self, name: &str) -> String {
        self.sh("readlink -n \"$1\"", &[name])
    }

    /// The names in the directory `name`, sorted. A new file or link that an
    /// operation left behind is one of them.
    pub fn names(&self, name: &str) -> Vec<String> {
        let out = self.sh("ls -A \"$1\"", &[name]);
        let mut names: Vec<String> = out.lines().map(str::to_owned).collect();
        names.sort();
        names
    }

    /// Performs an operation as the only step of a run.
    pub fn run(&self, op: &'static dyn Operation, args: Args<'_>) -> Ran {
        self.perform(&Run, &SystemClock::new(), &|| {}, None, op, args)
    }

    pub fn dry_run(&self, op: &'static dyn Operation, args: Args<'_>) -> Ran {
        self.perform(&DryRun, &SystemClock::new(), &|| {}, None, op, args)
    }

    /// Performs an operation whose deadline passes when its first output
    /// comes, however long the machine needs to start a process.
    pub fn run_until_output(&self, op: &'static dyn Operation, args: Args<'_>) -> Ran {
        let clock = ManualClock::new(SystemClock::new().now());
        let pass = || clock.advance(SECOND);
        self.perform(&Run, &clock, &pass, Some(SECOND), op, args)
    }

    /// Performs an operation, and calls `stop` when the entry `started`
    /// is there, which the operation makes when it is under way.
    pub fn run_and_stop(
        &self,
        started: &str,
        clock: &dyn Clock,
        timeout: Option<i64>,
        stop: &(dyn Fn() + Sync),
        op: &'static dyn Operation,
        args: Args<'_>,
    ) -> Ran {
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let until = Instant::now() + Duration::from_secs(30);
                while self.found(started).is_none() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(20));
                }
                stop();
            });
            self.perform(&Run, clock, &|| {}, timeout, op, args)
        })
    }

    fn perform(
        &self,
        mode: &dyn Mode,
        clock: &dyn Clock,
        on_output: &(dyn Fn() + Sync),
        timeout: Option<i64>,
        op: &'static dyn Operation,
        args: Args<'_>,
    ) -> Ran {
        let lit = |v: &Value| {
            let v = v.clone();
            Expr::new(Pos(0), move |_, _| Ok(v.clone()))
        };
        let mut step = Invocation::new(op, Pos(0));
        for (name, value) in args {
            step = step.arg(name, lit(value)).unwrap();
        }
        if let Some(timeout) = timeout {
            step = step.policy(Policy::Timeout, lit(&Value::duration(timeout)));
        }
        let program = Program {
            positions: vec![Position::new("main.rcl", 1, 1)],
            scenario: Scenario {
                params: vec![],
                seq: Sequence::new(0, vec![Step::Invoke(step)]),
            },
        };
        let mut last = Last {
            result: None,
            warnings: Vec::new(),
            on_output,
        };
        let mut env = Env {
            clock,
            sink: &mut last,
            mode,
            target: &*self.machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: RunInfo::default(),
        };
        let _ = rcl_rt::engine::run(&program, &mut env, vec![]);
        Ran {
            result: last.result.expect("the step ended"),
            warnings: last.warnings,
        }
    }

    /// An operation that succeeds and changes nothing. Gives its result.
    #[track_caller]
    pub fn keeps(&self, row: &str, op: &'static dyn Operation, args: Args<'_>) -> Ran {
        let ran = self.run(op, args);
        self.succeeded(row, &ran, false);
        ran
    }

    /// A state operation that has something to do: it changes the machine
    /// the first time and nothing the second time.
    #[track_caller]
    pub fn changes(&self, row: &str, op: &'static dyn Operation, args: Args<'_>) -> Ran {
        let first = self.run(op, args);
        self.succeeded(row, &first, true);
        let second = self.run(op, args);
        self.succeeded(&format!("{row}, a second time"), &second, false);
        first
    }

    #[track_caller]
    fn succeeded(&self, row: &str, ran: &Ran, changed: bool) {
        assert_eq!(
            ran.show(&["status", "outcome", "changed"]),
            format!("status=\"success\" outcome=\"completed\" changed={changed}"),
            "{row}: {} {}",
            ran.code(),
            ran.message()
        );
        assert!(ran.warnings.is_empty(), "{row}: {:?}", ran.warnings);
    }

    /// An operation that fails with `code` and changes nothing.
    #[track_caller]
    pub fn refuses(
        &self,
        row: &str,
        op: &'static dyn Operation,
        args: Args<'_>,
        code: Code,
    ) -> Ran {
        let ran = self.run(op, args);
        let outcome = match code {
            Code::PROGRAM_NOT_FOUND | Code::START_FAILED | Code::INVALID_ARGUMENT => "notStarted",
            _ => "completed",
        };
        assert_eq!(
            format!(
                "{} {}",
                ran.show(&["status", "outcome", "changed"]),
                ran.code()
            ),
            format!("status=\"failed\" outcome=\"{outcome}\" changed=false {code}"),
            "{row}: {}",
            ran.message()
        );
        ran
    }
}

impl Drop for On {
    fn drop(&mut self) {
        // What root made in the directory needs root to go.
        let script = "chmod -R u+rwx \"$1\" 2>/dev/null; rm -rf \"$1\"";
        let machine = self.root.as_deref().unwrap_or(&*self.machine);
        let _ = exec(machine, script, &[&self.dir], b"");
    }
}

fn exec(
    machine: &dyn Machine,
    script: &str,
    args: &[&str],
    stdin: &[u8],
) -> Result<rcl_rt::host::ExecResult, rcl_rt::host::Failure> {
    let mut cmd: Vec<String> = ["sh", "-c", script, "sh"].map(str::to_owned).to_vec();
    cmd.extend(args.iter().map(|a| (*a).to_owned()));
    let request = ExecRequest {
        cmd,
        stdin: stdin.to_vec(),
        ..ExecRequest::default()
    };
    let clock = SystemClock::new();
    machine.exec(&request, &watch(&clock, 60), &mut |_, _| {})
}

/// The output of a script that has to succeed.
#[track_caller]
fn output(machine: &dyn Machine, script: &str, args: &[&str], stdin: &[u8]) -> Vec<u8> {
    let result = exec(machine, script, args, stdin).unwrap();
    assert_eq!(
        (result.exit, result.stopped),
        (Exit::Code(0), None),
        "{script}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

/// A watch without a deadline.
pub fn endless(clock: &dyn Clock) -> Watch<'_> {
    Watch {
        clock,
        deadline: None,
    }
}
